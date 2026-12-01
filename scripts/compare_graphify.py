#!/usr/bin/env python3
"""Head-to-head: flowmap vs Graphify on the same real commits.

For each commit (already mined by flowmap-eval into a results JSON), export the
parent's `<sub>/src` with `git archive`, index it with both tools (Graphify:
`graphify update .`, code-only, no LLM; flowmap: `flowmap index`), ask each tool
the commit subject, and score what the agent would see: does the answer contain
a file the commit changed, and how early (files in order of first appearance)?

  python3 scripts/compare_graphify.py eval/results/rank-final-holdout.json eval/results/rank-final-test.json \
      --out eval/results/graphify-vs-flowmap.json
"""
import argparse, json, os, re, shutil, statistics as st, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FLOWMAP = ROOT / "target" / "release" / "flowmap"
SOURCE = re.compile(r"\.(ts|tsx|mts|cts|js|mjs|cjs)$")
TEST = re.compile(r"(\.test\.|\.spec\.|__tests__/|__mocks__/|\.d\.ts$|/test/|/tests/)")
GRAPHIFY_SRC = re.compile(r"src=([^\s\]]+)")
FLOWMAP_LOC = re.compile(r"(src/[^\s:]+\.(?:ts|tsx|js|mjs|cjs|mts|cts)):\d")


def timed(cmd, cwd, env=None, stdin=None):
    t0 = time.perf_counter()
    p = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, env=env, input=stdin)
    return time.perf_counter() - t0, p


def files_in_order(paths):
    seen, out = set(), []
    for p in paths:
        p = p.lstrip("./")
        if SOURCE.search(p) and not TEST.search(p) and p not in seen:
            seen.add(p)
            out.append(p)
    return out


def score(files, truth):
    rank = next((i + 1 for i, f in enumerate(files) if f in truth), None)
    return {"rank": rank, "in_answer": rank is not None, "files_in_answer": len(files)}


def one(repo, sub, case):
    tmp = Path(tempfile.mkdtemp(prefix="fm-vs-gf-"))
    try:
        parent = subprocess.run(["git", "-C", repo, "rev-parse", case["sha"] + "^"], capture_output=True, text=True, check=True).stdout.strip()
        tar = subprocess.run(["git", "-C", repo, "archive", "--format=tar", parent, "--", f"{sub}/src", f"{sub}/package.json"], capture_output=True, check=True).stdout
        subprocess.run(["tar", "-x", "-C", str(tmp)], input=tar, check=True)
        root = tmp / sub
        truth = set(case["truthFiles"])
        env = dict(os.environ, GRAPHIFY_BACKEND="none", GRAPHIFY_QUERY_LOG_DISABLE="1")

        gi, gp = timed(["graphify", "update", "."], root, env)
        gq, gr = timed(["graphify", "query", case["query"]], root, env)
        g_text = gr.stdout
        g = {"index_s": gi, "query_s": gq, "tokens": len(g_text) // 4, "exit": gr.returncode, **score(files_in_order(GRAPHIFY_SRC.findall(g_text)), truth)}

        fi, _ = timed([str(FLOWMAP), "index"], root)
        fq, fr = timed([str(FLOWMAP), "find", case["query"]], root)
        f_text = fr.stdout.rsplit("\n\n(~", 1)[0]
        f = {"index_s": fi, "query_s": fq, "tokens": len(f_text) // 4, "exit": fr.returncode, **score(files_in_order(FLOWMAP_LOC.findall(f_text)), truth)}
        return {"sha": case["sha"][:9], "query": case["query"], "truth": sorted(truth), "graphify": g, "flowmap": f, "graphify_index_ok": gp.returncode == 0}
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cases", nargs="+")
    ap.add_argument("--repo", default="eval/repos/directus")
    ap.add_argument("--sub", default="api")
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--out", default="eval/results/graphify-vs-flowmap.json")
    a = ap.parse_args()
    cases = [c for f in a.cases for c in json.load(open(f))]
    done = []
    with ThreadPoolExecutor(a.jobs) as ex:
        for i, r in enumerate(ex.map(lambda c: one(a.repo, a.sub, c), cases), 1):
            done.append(r)
            print(f"[{i}/{len(cases)}] {r['sha']} graphify rank={r['graphify']['rank']} ({r['graphify']['tokens']} tok) flowmap rank={r['flowmap']['rank']} ({r['flowmap']['tokens']} tok)", file=sys.stderr, flush=True)
    Path(a.out).write_text(json.dumps(done, indent=1))

    n = len(done)
    print(f"\n{n} commits (each tool indexed every commit's parent)\n")
    print("| | Graphify 0.9.124 | flowmap |")
    print("|---|---|---|")
    for label, fn in [
        ("changed file anywhere in the answer", lambda t: f"{sum(r[t]['in_answer'] for r in done) / n:.0%}"),
        ("... as the 1st file", lambda t: f"{sum(r[t]['rank'] == 1 for r in done) / n:.0%}"),
        ("... within the first 5 files", lambda t: f"{sum((r[t]['rank'] or 99) <= 5 for r in done) / n:.0%}"),
        ("answer size (median tokens)", lambda t: f"{st.median(r[t]['tokens'] for r in done):,.0f}"),
        ("files named in the answer (median)", lambda t: f"{st.median(r[t]['files_in_answer'] for r in done):.0f}"),
        ("index time (median, whole process)", lambda t: f"{st.median(r[t]['index_s'] for r in done):.2f} s"),
        ("query time (median, whole process)", lambda t: f"{st.median(r[t]['query_s'] for r in done) * 1000:.0f} ms"),
    ]:
        print(f"| {label} | {fn('graphify')} | {fn('flowmap')} |")
    print(f"\ngraphify query non-zero exits (no match / ambiguous): {sum(r['graphify']['exit'] != 0 for r in done)}")


if __name__ == "__main__":
    main()
