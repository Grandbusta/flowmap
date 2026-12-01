#!/usr/bin/env python3
"""Collect `flowmap find --json` confidence signals for eval queries, each on its
commit's parent, labelled with whether flowmap's top 5 files held a changed file.

  python3 scripts/hook_signals.py --repo eval/repos/directus --sub api \
      eval/results/directus-rs-dev.json eval/results/directus-rs-holdout.json > eval/results/hook-signals.json
"""
import argparse, json, subprocess, tempfile, shutil
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

FLOWMAP = Path(__file__).resolve().parent.parent / "target" / "release" / "flowmap"

def one(repo, sub, c, split):
    tmp = Path(tempfile.mkdtemp(prefix="flowmap-sig-"))
    try:
        parent = subprocess.run(["git", "-C", repo, "rev-parse", c["sha"] + "^"], capture_output=True, text=True, check=True).stdout.strip()
        tar = subprocess.run(["git", "-C", repo, "archive", "--format=tar", parent, "--", f"{sub}/src", f"{sub}/package.json"], capture_output=True, check=True).stdout
        subprocess.run(["tar", "-x", "-C", str(tmp)], input=tar, check=True)
        root = tmp / sub
        out = json.loads(subprocess.run([str(FLOWMAP), "find", c["query"], "--root", str(root), "--json"], capture_output=True, text=True, check=True).stdout)
        hook = subprocess.run([str(FLOWMAP), "hook", "--root", str(root)], input=json.dumps({"prompt": c["query"]}), capture_output=True, text=True).stdout.strip()
        m = c.get("flowmap") or c.get("fi")
        rank = m["hybrid"]["rankOfFirst"]
        return {"sha": c["sha"][:9], "split": split, "query": c["query"], "rank": rank, "good": rank is not None and rank <= 5,
                "hook_fires_now": bool(hook), **out["signals"]}
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

ap = argparse.ArgumentParser()
ap.add_argument("--repo", default="eval/repos/directus")
ap.add_argument("--sub", default="api")
ap.add_argument("files", nargs="+")
a = ap.parse_args()
jobs = [(c, Path(f).stem) for f in a.files for c in json.load(open(f))]
with ThreadPoolExecutor(6) as ex:
    rows = list(ex.map(lambda j: one(a.repo, a.sub, *j), jobs))
print(json.dumps(rows, indent=1))
