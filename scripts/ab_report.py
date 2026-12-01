#!/usr/bin/env python3
"""Summarise an agent A/B run (scripts/agent_ab.py output) as Markdown.

Paired by commit: for each commit, average each arm over its repeats, then
compare each flowmap arm with `none` on the same commit. Intervals are 95%
bootstrap intervals over commits.

  python3 scripts/ab_report.py eval/results/agent-ab-full.json \
      --ranks eval/results/directus-rs-holdout.json > eval/results/agent-ab-full.md
"""

import argparse
import json
import random
import statistics as st
from collections import defaultdict

ARMS = ["none", "mcp", "mcp+hook"]
METRICS = [
    ("cost_usd", "cost per task (USD)", "{:.3f}"),
    ("tokens_processed", "tokens processed", "{:,.0f}"),
    ("tokens_before_first_edit", "tokens before first edit", "{:,.0f}"),
    ("tool_calls", "tool calls", "{:.1f}"),
    ("seconds", "wall time (s)", "{:.0f}"),
]


def mean(xs):
    xs = [x for x in xs if x is not None]
    return sum(xs) / len(xs) if xs else None


def boot_ci(values, n=4000, seed=7):
    if len(values) < 2:
        return (None, None)
    rnd = random.Random(seed)
    means = sorted(mean([rnd.choice(values) for _ in values]) for _ in range(n))
    return means[int(0.025 * n)], means[int(0.975 * n)]


def pct(x):
    return "–" if x is None else f"{x * 100:+.0f}%"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("results")
    ap.add_argument("--ranks", help="flowmap-eval results JSON, to split commits by whether flowmap's top 5 had the changed file")
    a = ap.parse_args()
    runs = [r for r in json.load(open(a.results)) if r.get("ok")]
    failed = [r for r in json.load(open(a.results)) if not r.get("ok")]

    # commit -> arm -> list of runs
    by = defaultdict(lambda: defaultdict(list))
    for r in runs:
        by[r["sha"]][r["arm"]].append(r)
    arms_here = [x for x in ARMS if any(r["arm"] == x for r in runs)]  # e.g. a two-arm run
    others = [x for x in arms_here if x != "none"]
    commits = [s for s, arms in by.items() if all(arms.get(x) for x in arms_here)]

    rank = {}
    if a.ranks:
        for c in json.load(open(a.ranks)):
            fm = c.get("flowmap") or c.get("fi") or {}
            rank[c["sha"][:9]] = (fm.get("hybrid") or {}).get("rankOfFirst")

    out = [f"# Agent A/B: {len(commits)} commits, {len(runs)} successful runs", ""]
    if failed:
        out.append(f"{len(failed)} runs failed and are excluded.\n")
    total = sum(r.get("cost_usd") or 0 for r in runs)
    out.append(f"Total spend: ${total:.2f}. Model and settings: see the runner. Each arm averaged over its repeats per commit.\n")

    out += ["## Per arm (mean over commits)", "", "| arm | right file edited | " + " | ".join(m[1] for m in METRICS) + " | called find |", "|---|---|" + "---|" * len(METRICS) + "---|"]
    for arm in arms_here:
        per_commit = {s: by[s][arm] for s in commits}
        hit = mean([mean([1.0 if r["hit"] else 0.0 for r in rs]) for rs in per_commit.values()])
        cells = []
        for key, _, fmt in METRICS:
            v = mean([mean([r.get(key) for r in rs]) for rs in per_commit.values()])
            cells.append("–" if v is None else fmt.format(v))
        find = mean([mean([1.0 if r.get("used_find") else 0.0 for r in rs]) for rs in per_commit.values()])
        out.append(f"| {arm} | {hit * 100:.0f}% | " + " | ".join(cells) + f" | {find * 100:.0f}% |")

    def paired(subset, title):
        lines = [f"### {title} (n={len(subset)} commits)", "", "Change vs `none` on the same commit; 95% bootstrap interval in brackets. Negative = flowmap cheaper/faster.", "", "| metric | " + " | ".join(others) + " |", "|---|" + "---|" * len(others)]
        for key, label, _ in METRICS:
            row = [label]
            for arm in others:
                diffs = []
                for s in subset:
                    base, other = mean([r.get(key) for r in by[s]["none"]]), mean([r.get(key) for r in by[s][arm]])
                    if base and other is not None:
                        diffs.append(other / base - 1)
                lo, hi = boot_ci(diffs)
                row.append(f"{pct(mean(diffs))} [{pct(lo)}, {pct(hi)}]" if diffs else "–")
            lines.append("| " + " | ".join(row) + " |")
        hits = ["right file edited"]
        for arm in others:
            d = [mean([1.0 if r["hit"] else 0.0 for r in by[s][arm]]) - mean([1.0 if r["hit"] else 0.0 for r in by[s]["none"]]) for s in subset]
            lo, hi = boot_ci(d)
            hits.append(f"{mean(d) * 100:+.0f} pts [{lo * 100:+.0f}, {hi * 100:+.0f}]" if d and lo is not None else "–")
        lines.append("| " + " | ".join(hits) + " |")
        return lines

    out += ["", "## Paired comparison", ""] + paired(commits, "All commits")
    if rank:
        good = [s for s in commits if (rank.get(s[:9]) or 999) <= 5]
        weak = [s for s in commits if s not in good]
        out += [""] + paired(good, "Commits where flowmap's top 5 had a changed file")
        out += [""] + paired(weak, "Commits where it did not")

    out += ["", "## Per commit (mean cost; right-file rate)", "", "| commit | flowmap rank | task | " + " | ".join(arms_here) + " |", "|---|---|---|" + "---|" * len(arms_here)]
    for s in commits:
        cells = []
        for arm in arms_here:
            rs = by[s][arm]
            cells.append(f"${mean([r['cost_usd'] for r in rs]):.3f} · {sum(r['hit'] for r in rs)}/{len(rs)}")
        out.append(f"| {s[:9]} | {rank.get(s[:9], '–')} | {by[s]['none'][0]['query'][:60].replace('|', '/')} | " + " | ".join(cells) + " |")
    print("\n".join(out))


if __name__ == "__main__":
    main()
