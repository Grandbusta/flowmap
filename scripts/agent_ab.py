#!/usr/bin/env python3
"""Agent A/B: does flowmap make a real coding agent cheaper without making it worse?

For each case (a real commit), copy the parent commit's source into a fresh
workspace (new git history, so the fix can't leak), give Claude Code the commit
subject as the task, and run it headless in each arm:

  none      no flowmap
  mcp       flowmap MCP server connected
  mcp+hook  MCP server + the UserPromptSubmit hook

Isolation: --strict-mcp-config (only the servers we pass), --setting-sources
project (your user settings and hooks don't apply), --permission-mode dontAsk
with an explicit tool allowlist (anything else is denied), --max-budget-usd cap.

  python3 scripts/agent_ab.py --repo eval/repos/directus --sub api \
      --cases eval/results/directus-rs-holdout.json --limit 5 --out eval/results/agent-ab-pilot.json
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FLOWMAP = ROOT / "target" / "release" / "flowmap"
ARMS = ["none", "mcp", "mcp+hook"]
BASE_TOOLS = ["Read", "Edit", "MultiEdit", "Write", "Grep", "Glob", "Bash(git diff:*)", "Bash(git status:*)", "Bash(ls:*)"]
EDIT_TOOLS = {"Edit", "MultiEdit", "Write"}
PROMPT = "{task}\n\nMake this change in this codebase. Edit the code directly; don't run tests, install packages or commit."


def sh(*args, cwd=None, input=None):
    return subprocess.run(args, cwd=cwd, input=input, capture_output=True, text=True, check=True).stdout


def workspace(repo: Path, parent: str, sub: str, dest: Path) -> Path:
    """Parent commit's `sub` folder as a fresh one-commit git repo."""
    dest.mkdir(parents=True)
    archive = subprocess.run(["git", "-C", str(repo), "archive", "--format=tar", parent, "--", sub], capture_output=True, check=True).stdout
    subprocess.run(["tar", "-x", "-C", str(dest)], input=archive, check=True)
    root = dest / sub if sub else dest
    sh("git", "init", "-q", cwd=root)
    sh("git", "add", "-A", cwd=root)
    sh("git", "-c", "user.name=ab", "-c", "user.email=ab@example.invalid", "commit", "-qm", "base", cwd=root)
    return root


def run_arm(case: dict, arm: str, repo: Path, sub: str, work: Path, model: str, budget: float, max_turns: int, transcripts: Path | None = None) -> dict:
    root = workspace(repo, case["parent"], sub, work / f"{case['sha']}-{arm.replace('+', '_')}")
    tools = list(BASE_TOOLS)
    mcp = {"mcpServers": {}}
    settings = {}
    if arm != "none":
        sh(str(FLOWMAP), "index", "--root", str(root))  # a user would have run `flowmap index`
        mcp["mcpServers"]["flowmap"] = {"type": "stdio", "command": str(FLOWMAP), "args": ["mcp", "--root", str(root)]}
        tools.append("mcp__flowmap__*")
    hook_fired = None
    if arm == "mcp+hook":
        settings = {"hooks": {"UserPromptSubmit": [{"hooks": [{"type": "command", "command": f"{FLOWMAP} hook --root {root}", "timeout": 15}]}]}}
        out = sh(str(FLOWMAP), "hook", "--root", str(root), input=json.dumps({"prompt": case["query"], "cwd": str(root)}))
        hook_fired = bool(out.strip())
    (root.parent / "mcp.json").write_text(json.dumps(mcp))
    (root.parent / "settings.json").write_text(json.dumps(settings))

    cmd = [
        "claude", "-p", PROMPT.format(task=case["query"]),
        "--model", model,
        "--output-format", "stream-json", "--verbose",
        "--strict-mcp-config", "--mcp-config", str(root.parent / "mcp.json"),
        "--setting-sources", "project", "--settings", str(root.parent / "settings.json"),
        "--permission-mode", "dontAsk", "--allowedTools", *tools,
        "--max-budget-usd", str(budget), "--max-turns", str(max_turns),
        "--no-session-persistence",
    ]
    t0 = time.time()
    proc = subprocess.run(cmd, cwd=root, capture_output=True, text=True, timeout=1800)
    elapsed = time.time() - t0

    if transcripts:
        transcripts.mkdir(parents=True, exist_ok=True)
        (transcripts / f"{case['sha'][:9]}-{arm.replace('+', '_')}.jsonl").write_text(proc.stdout)
    events = [json.loads(l) for l in proc.stdout.splitlines() if l.strip().startswith("{")]
    result = next((e for e in reversed(events) if e.get("type") == "result"), {})
    # Per model request: context tokens processed (input + cache) and output; tool calls in order.
    seen, requests, tool_calls = set(), [], []
    for e in events:
        if e.get("type") != "assistant":
            continue
        msg = e.get("message", {})
        mid = msg.get("id")
        u = msg.get("usage") or {}
        if mid and mid not in seen:
            seen.add(mid)
            requests.append(u.get("input_tokens", 0) + u.get("cache_read_input_tokens", 0) + u.get("cache_creation_input_tokens", 0) + u.get("output_tokens", 0))
        for block in msg.get("content", []):
            if block.get("type") == "tool_use":
                tool_calls.append((len(requests), block.get("name"), block.get("input", {})))
    first_edit = next((i for i, (_, name, _) in enumerate(tool_calls) if name in EDIT_TOOLS), None)
    tokens_before_edit = sum(requests[: tool_calls[first_edit][0] - 1]) if first_edit is not None else None

    changed = [l for l in sh("git", "diff", "--name-only", cwd=root).splitlines() if l]
    changed += [l for l in sh("git", "ls-files", "--others", "--exclude-standard", cwd=root).splitlines() if l and not l.startswith(".flowmap/")]
    truth = set(case["truthFiles"])
    usage = result.get("usage", {})
    return {
        "sha": case["sha"],
        "query": case["query"],
        "arm": arm,
        "ok": proc.returncode == 0 and result.get("subtype") == "success" and not result.get("is_error"),
        "error": result.get("result") if result.get("is_error") else None,
        "subtype": result.get("subtype"),
        "cost_usd": result.get("total_cost_usd"),
        "turns": result.get("num_turns"),
        "seconds": round(elapsed, 1),
        "tokens_processed": sum(requests),
        "tokens_before_first_edit": tokens_before_edit,
        "input_tokens": usage.get("input_tokens"),
        "cache_read_tokens": usage.get("cache_read_input_tokens"),
        "cache_write_tokens": usage.get("cache_creation_input_tokens"),
        "output_tokens": usage.get("output_tokens"),
        "tool_calls": len(tool_calls),
        "tools": [name for _, name, _ in tool_calls],
        "used_find": any(name == "mcp__flowmap__find" for _, name, _ in tool_calls),
        "hook_fired": hook_fired,
        "changed_files": changed,
        "truth_files": sorted(truth),
        "hit": bool(truth & set(changed)),
        "stderr_tail": proc.stderr[-400:] if proc.returncode else "",
    }


def preflight(model: str):
    """Fail fast (before creating workspaces) if headless Claude Code can't reach the API."""
    out = subprocess.run(["claude", "-p", "Reply with OK.", "--model", model, "--output-format", "json", "--no-session-persistence", "--max-turns", "1"],
                         capture_output=True, text=True, timeout=120)
    try:
        d = json.loads(out.stdout)
    except json.JSONDecodeError:
        sys.exit(f"claude CLI did not return JSON: {out.stderr.strip()[:300]}")
    if d.get("is_error"):
        sys.exit(f"claude CLI can't run headless: {d.get('result')}\nSign in again (run `claude`, then /login) and re-run.")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", default="eval/repos/directus")
    ap.add_argument("--sub", default="api")
    ap.add_argument("--cases", default="eval/results/directus-rs-holdout.json")
    ap.add_argument("--limit", type=int, default=5)
    ap.add_argument("--model", default="sonnet")
    ap.add_argument("--budget", type=float, default=1.0, help="max USD per run")
    ap.add_argument("--max-turns", type=int, default=40)
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--arms", default=",".join(ARMS))
    ap.add_argument("--out", default="eval/results/agent-ab-pilot.json")
    ap.add_argument("--transcripts", help="folder to save each run's stream-json transcript")
    a = ap.parse_args()

    preflight(a.model)
    repo = Path(a.repo).resolve()
    cases = json.load(open(a.cases))[: a.limit]
    for c in cases:
        c["sha"] = sh("git", "-C", str(repo), "rev-parse", c["sha"]).strip()
        c["parent"] = sh("git", "-C", str(repo), "rev-parse", c["sha"] + "^").strip()
    arms = a.arms.split(",")
    work = Path(tempfile.mkdtemp(prefix="flowmap-ab-"))
    jobs = [(c, arm) for c in cases for arm in arms]
    print(f"{len(cases)} cases x {len(arms)} arms = {len(jobs)} runs, model {a.model}, cap ${a.budget}/run, workspaces in {work}", file=sys.stderr)

    results = []
    def go(job):
        c, arm = job
        try:
            r = run_arm(c, arm, repo, a.sub, work, a.model, a.budget, a.max_turns, Path(a.transcripts) if a.transcripts else None)
        except Exception as e:  # keep going; record the failure
            r = {"sha": c["sha"], "query": c["query"], "arm": arm, "ok": False, "error": repr(e)[:400]}
        print(f"  {r['sha'][:9]} {arm:9} ok={r.get('ok')} hit={r.get('hit')} ${r.get('cost_usd')} tokens={r.get('tokens_processed')} tools={r.get('tool_calls')} find={r.get('used_find')}", file=sys.stderr)
        return r
    with ThreadPoolExecutor(a.jobs) as ex:
        results = list(ex.map(go, jobs))
    Path(a.out).parent.mkdir(parents=True, exist_ok=True)
    Path(a.out).write_text(json.dumps(results, indent=2))
    shutil.rmtree(work, ignore_errors=True)
    print(f"wrote {a.out}", file=sys.stderr)


if __name__ == "__main__":
    main()
