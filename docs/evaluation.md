# Evaluation

How well flowmap points at the code a real change touched, measured on real commit history, plus an agent A/B and a comparison with Graphify.

## Method

```bash
git clone --filter=blob:none --sparse https://github.com/directus/directus.git eval/repos/directus
git -C eval/repos/directus sparse-checkout set api
./target/release/flowmap-eval --repo eval/repos/directus --sub api --ref be1c30679 --limit 60 [--skip 60] [--jobs 4] --out eval/results/run.json
# a project without src/: list its source folders
./target/release/flowmap-eval --repo eval/repos/papermark --src app,pages,lib,ee,components,context,middleware.ts --ref ed19717e --limit 100
```

Each commit becomes a case: its cleaned subject is the query; the parent-side lines it changed in non-test source files are the ground truth. For each case `flowmap-eval` exports the parent's source with `git archive` (your checkout is never touched), indexes it, runs every ranker, and compares against a BM25 whole-file baseline (≈ smart grep). `--ref` pins the history so case sets are reproducible. Commits touching more than 5 source files, dependency bumps, releases and refactors are skipped. 60 cases take ~25–45 s.

## Results on Directus

Directus `api/`, history pinned at `be1c30679`. Three windows of 60 qualifying commits: **dev** (newest; ranking tuned here), **held-out** (checked, not tuned on) and **test** (only scored once, at the end):

| set | ranker | hit@1 | hit@5 | hit@10 | MRR | tokens to first hit* |
|---|---|---|---|---|---|---|
| dev | **flowmap · hybrid** | 43% | **82%** | 83% | **0.59** | **1,041** |
| | BM25 whole files | 45% | 67% | 83% | 0.56 | 2,009 |
| held-out | **flowmap · hybrid** | 37% | **72%** | **78%** | **0.52** | **1,208** |
| | BM25 whole files | 38% | 63% | 68% | 0.51 | 3,293 |
| test | **flowmap · hybrid** | **37%** | **70%** | **75%** | **0.50** | **1,442** |
| | BM25 whole files | 30% | 58% | 70% | 0.45 | 3,414 |

\* median over cases both systems reached within 10 reads, with the compact `find` output (v0.4); flowmap = its own output plus each pointed-at span read in order, BM25 = whole files read in order. Files are ranked in the order an agent would open them: edit points first, then further ranked symbols; flow steps (often generic middleware) last.

On unseen commits flowmap puts a changed file in its top 5 **7–12 points more often** than BM25 and reaches it with **~half the tokens**, because it points at function-sized spans. What moved hit@5 from 68/67% (v0.2) to 72/70% on the unseen sets: no longer stop-listing language keywords, which also live inside identifiers (`ExportService`, `defaultValue`) and requests ("Directus exports"); and the open-order above. A migration-file penalty and rank fusion with BM25 helped on dev only and were dropped. Most remaining misses can't be matched lexically (dependency bumps, brand-new names, behaviour described in words the code doesn't use).

## Results on codebases it was never tuned on

The ranking was developed on Directus only. To check it generalises, the same eval ran on the newest 100 qualifying commits of six other open-source backends, with no changes to flowmap between runs:

| codebase | framework | commits | hit@1 | hit@5 | hit@10 | MRR | tokens to first hit* |
|---|---|---|---|---|---|---|---|
| [Medplum](https://github.com/medplum/medplum) `packages/server` @ `3a84774bf` | Express | 100 | **58%** vs 45% | **78%** vs 72% | **87%** vs 84% | **0.68** vs 0.58 | **949** vs 5,697 |
| [Immich](https://github.com/immich-app/immich) `server` @ `91d4ccc1a` | NestJS | 100 | **52%** vs 44% | **80%** vs 74% | **89%** vs 84% | **0.64** vs 0.58 | **956** vs 5,000 |
| [Ghostfolio](https://github.com/ghostfolio/ghostfolio) `apps/api` @ `df7b8138` | NestJS | 100 | **47%** vs 38% | **74%** vs 69% | **83%** vs 78% | **0.61** vs 0.52 | **1,381** vs 5,980 |
| [NodeBB](https://github.com/NodeBB/NodeBB) `src` @ `6c8bef2f7` | Express, CommonJS JavaScript | 100 | **42%** vs 24% | **71%** vs 61% | **80%** vs 74% | **0.55** vs 0.41 | **872** vs 5,087 |
| [Activepieces](https://github.com/activepieces/activepieces) `packages/server/api` @ `255b9cda6e` | Fastify | 100 | **30%** vs 23% | **56%** vs 54% | **65%** vs 61% | **0.42** vs 0.37 | **1,179** vs 5,882 |
| [Papermark](https://github.com/mfts/papermark) @ `ed19717e` (`app`, `pages`, `lib`, `ee`, `components`, `context`) | Next.js (App and Pages Router) | 100 | **25%** vs 19% | **55%** vs 47% | **62%** vs 54% | **0.38** vs 0.32 | **1,995** vs 5,566 |

Each cell is flowmap · hybrid vs the BM25 whole-file baseline. \* Same measure as above.

On all six, flowmap is ahead at every cutoff and reaches the changed file with **3–6× fewer tokens** (a larger gap than on Directus, where files are smaller). NodeBB is plain CommonJS JavaScript. Before `require`/`module.exports` support, flowmap linked 1,263 of its call sites and only 3 of the 100 changes lay on a traced flow; with it, 5,943 links and 35 on a flow, which moved hit@1 from 36% to 42%, hit@5 from 67% to 71% and MRR from 0.48 to 0.55, with no change on the ES-module codebases. Recognising NodeBB's own route helpers (`setupApiRoute(router, 'put', '/x', ...)`) then took it from 69 to 317 flows and the changes lying on a traced flow from 35 to 75 of 100; hit rates stayed the same, since ranking scores every symbol whether or not it is on a flow. What it adds is the route → middleware → controller → model chain in the answer for most tasks. Activepieces is the hardest codebase so far for both systems (many commit messages describe configuration and infrastructure rather than code, e.g. "replace the two prewarm variables with AP_ENABLE_PREWARM"): flowmap's lead in hit@5 shrinks to 2 points, though it still reaches the changed file with 3.6× fewer tokens. Fastify support itself barely moved its numbers (hit@5 55% → 56%, tokens 1,758 → 1,654, changes on a traced flow 79 → 83 of 100): its `app.post('/x', opts, async (request, reply) => …)` routes were already found by the Express rules, so the gain is in the flows' contents (prefixes, hooks, and service methods split out of factories) rather than in pointing. Reproduce, e.g.:

```bash
git clone --filter=blob:none --sparse https://github.com/immich-app/immich.git eval/repos/immich
git -C eval/repos/immich sparse-checkout set server
./target/release/flowmap-eval --repo eval/repos/immich --sub server --ref 91d4ccc1a --limit 100 --jobs 4
```

## Compact `find` (v0.4)

Up to v0.3 the top flow was printed in full under the edit points. On Papermark, where Next.js support had just added flows, that grew answers from about 140 to 620 tokens without changing what flowmap pointed at. v0.4 cuts every flow to its entry chain plus the call path to each ★ (the full chain is `flowmap show <id>` / `show_flow`). Same rankings, measured on every set:

| set | answer size (median tokens) | tokens to first hit (median, own hits) |
|---|---|---|
| Directus held-out | 938 → **462** (−51%) | 1,755 → **1,290** (−26%) |
| Directus test | 926 → **440** (−52%) | 1,782 → **1,434** (−20%) |
| Medplum | 790 → **410** (−48%) | 1,354 → **1,044** (−23%) |
| Immich | 885 → **564** (−36%) | 1,308 → **993** (−24%) |
| Ghostfolio | 1,140 → **768** (−33%) | 1,815 → **1,473** (−19%) |
| NodeBB | 704 → **386** (−45%) | 1,145 → **918** (−20%) |
| Activepieces | 982 → **484** (−51%) | 1,844 → **1,375** (−25%) |
| Papermark | 616 → **408** (−34%) | 3,304 → **3,198** (−3%) |

Fewer tokens per answer did not mean a cheaper agent, though: see [v0.4.1](#v041-full-flow-in-the-hook-compact-find) below. The hook keeps the first flow in full; `find` (CLI, MCP) is compact.

## With a real agent

`scripts/agent_ab.py` runs headless Claude Code (Sonnet) on real commits in three arms — no flowmap, MCP tools only, MCP + hook — each in an isolated copy of the parent commit with a fresh git history, only flowmap's MCP server, an explicit tool allowlist and a per-run budget. `scripts/ab_report.py` compares arms per commit (paired) with bootstrap 95% intervals.

30 held-out Directus commits × 3 arms × 2 repeats (180 runs, $21), changes vs no flowmap on the same commit:

| | MCP only | MCP + hook |
|---|---|---|
| **flowmap's top 5 had a changed file (20 commits)** | | |
| cost per task | +1% [−7, +9] | **−8% [−16, −1]** |
| tokens before the first edit | −4% [−18, +10] | **−34% [−46, −23]** |
| tool calls | −2% [−14, +12] | **−23% [−35, −10]** |
| right file edited | −2 pts | +10 pts [0, +25] |
| **it did not (10 commits)** | | |
| cost per task | +4% | +2% |
| right file edited | 0 pts | −20 pts [−50, 0] |

Follow-up with the hedged hook wording (20 of those commits × 2 runs, $4): on right-pointer commits it kept the savings (tokens before first edit −35% [−50, −21], tool calls −27% [−41, −13], cost −6% [−15, +1]); on wrong-pointer commits the quality loss halved to −10 pts [−30, 0] and tool calls fell 20%. The remaining loss is one commit where the agent checked the pointer and still chose it, making a plausible fix in a different file from the real one.

### v0.4.1: full flow in the hook, compact `find`

After `find` went compact in v0.4.0, the hook arm was re-run on the 20 Directus commits of the follow-up above (2 runs each, Sonnet), against the earlier no-flowmap runs on the same commits; then again on the same build with the hook's top flow printed in full, so only the format differed. $8.88 for 80 runs.

| change vs no flowmap, same commit | hook, top flow in full (v0.4.1) | hook, compact (v0.4.0) |
|---|---|---|
| **flowmap's top 5 had a changed file (10 commits)** | | |
| tokens before the first edit | **−41% [−55, −26]** | −26% [−43, −10] |
| tool calls | **−26% [−40, −13]** | −17% [−34, 0] |
| tokens processed | **−21% [−34, −8]** | −12% [−25, −2] |
| cost per task | −8% [−17, 0] | −5% [−16, +4] |
| wall time | **−29% [−37, −21]** | −23% [−33, −14] |
| right file edited | 0 pts | 0 pts |
| **all 20 commits** | | |
| tokens before the first edit | −28% [−43, −10] | −17% [−32, −2] |
| tool calls | −19% [−30, −9] | −9% [−20, +2] |
| right file edited | −5 pts [−15, 0] | −5 pts [−15, 0] |

Paired directly on each commit, the full form used 16% fewer tokens before the first edit [−31, 0] and 7–9% fewer overall, never worse on any measure. The extra ~150–500 tokens show the agent the service, repository and validation steps around the edit point, which saves more searching than they cost. So the hook prints the top flow in full and `find` stays compact. Small n (10 commits per split); one model.

### Second codebase: Immich (NestJS)

The same runner on the 25 newest Immich commits from the eval set, two arms (no flowmap vs MCP + hook) × 2 repeats, Sonnet. 96 of 100 runs completed (the last 4 were lost to a full disk; every commit kept at least one run per arm), $11.50 including a 6-run pilot. The hook fired on 42 of 48 hook runs.

| change vs no flowmap, same commit | all 25 commits | flowmap's top 5 had a changed file (17) | it did not (8) |
|---|---|---|---|
| cost per task | −1% [−7, +5] | +1% [−6, +7] | −3% [−16, +7] |
| tokens processed | −5% [−13, +2] | −7% [−16, 0] | −1% [−16, +12] |
| tokens before the first edit | +3% [−15, +22] | −2% [−25, +23] | +12% [0, +30] |
| tool calls | **−12% [−23, −2]** | −13% [−27, 0] | −10% [−28, +5] |
| right file edited | −2 pts [−8, +4] | −3 pts [−9, 0] | 0 pts [−19, +19] |

**The Directus savings did not replicate.** On Immich the hook trimmed tool calls by about 12% and changed little else: no clear effect on tokens before the first edit, total tokens or cost, and no quality loss. Without flowmap the agent already found Immich's code quickly (median 7 tool calls; Immich's `controllers/`, `services/`, `repositories/` files are named after the feature), so there was less exploration to save.

Takeaways: the hook helps most where finding the code is the expensive part, and it pays off only when retrieval is right, so retrieval quality is the main lever; where a codebase is easy to navigate it is roughly neutral. Most of a run's cost is the fixed context re-read each turn, so cost falls less than exploration. Two codebases, one model, small n.

## Benchmark: flowmap vs Graphify

[Graphify](https://github.com/Graphify-Labs/graphify) builds a knowledge graph of a codebase for agents. `scripts/compare_graphify.py` puts both tools through the same test: for each of the 120 held-out + test Directus commits it exports the parent's `api/src`, indexes it with each tool (Graphify 0.9.124: `graphify update .`, code-only, no LLM; flowmap: `flowmap index`), asks each the commit subject (`graphify query` / `flowmap find`) and scores what an agent would read: does the answer name a file the commit changed, and how early.

| 120 unseen commits | Graphify 0.9.124 | flowmap |
|---|---|---|
| changed file anywhere in the answer | 65% | **76%** |
| … as the 1st file | 14% | **37%** |
| … within the first 5 files | 38% | **70%** |
| answer size (median tokens; flowmap v0.2 output) | 1,624 | **927** |
| index time (median, whole process) | 12.3 s | **0.30 s** |
| query time (median, whole process) | 582 ms | **33 ms** |
| index peak memory | 217 MB | **91 MB** |
| index on disk | 7.7 MB | **4.4 MB** |

```bash
python3 scripts/compare_graphify.py eval/results/rank-final-holdout.json eval/results/rank-final-test.json
```

Caveats: one codebase; Graphify with its defaults and no LLM backend; Graphify's graph also answers broader questions ("how does auth work?") that this test doesn't score. Graphify's own headline numbers (tens of × fewer tokens) compare its answer with reading the *whole* corpus; against an agent that searches, an [independent agent A/B](https://github.com/Graphify-Labs/graphify/issues/5640) measured more total tokens, not fewer.
