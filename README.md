# flowmap

Give your coding agent a map of your codebase. flowmap indexes a TypeScript/JavaScript project by **feature flow** (route → middleware → controller → validation → service → data), so when you ask Claude to "fix the user email validation" it starts from the right lines instead of grepping and reading whole files. On real commits it reaches the code that changed with **~35–40% fewer tokens** than search-and-read (see [Evaluation](#evaluation)).

## Quick start

**1. Install** (macOS, Linux):

```bash
curl -fsSL https://raw.githubusercontent.com/Grandbusta/flowmap/main/install.sh | sh
```

**2. Index your project:**

```bash
cd your-project
flowmap index        # writes .flowmap/index.bin (~0.35 s for 1,300 files)
```

Add `.flowmap/` to your `.gitignore`.

**3. Connect Claude Code:**

```bash
claude mcp add flowmap -- flowmap mcp --root .
```

That's it: ask Claude for changes as usual. It reads the index first (`find`), then only the spans it points to.

**4. Recommended: automatic context.** Let flowmap add candidate starting points to your prompts before Claude starts. In a real-agent A/B this is where the savings came from; the MCP tools alone made no measurable difference (see [Automatic context](#automatic-context-hook)):

```bash
flowmap hook --print-config     # paste into .claude/settings.json
```

**Keeping the index current:** re-run `flowmap index` whenever you like. You don't have to: the MCP server, the hook and the CLI all use the saved index while it's newer than your source files, and rebuild it automatically when it isn't.

## What Claude sees

For "fix the user email validation", `find` returns pointers, never code bodies:

```
EDIT POINTS (start here)
★ src/utils/validators.ts:3-5   function isValidEmail(email: string): boolean [validation]  in users.create, users.update
★ src/dto/user.dto.ts:20-26     UpdateUserSchema.parse  parse(input) [validation,errors]  in users.update
...
FLOWS (entry → data; first in full, rest focused on ★)
users.update  PATCH /api/users/:id  (src/routes/user.routes.ts:11)
  mw  mw:requireAuth               src/middleware/auth.ts:4-12
  mw  mw:validateBody              src/middleware/validate.ts:5-16
  val   arg:UpdateUserSchema       src/dto/user.dto.ts:19-27
★ val     UpdateUserSchema.parse   src/dto/user.dto.ts:20-26
★ val       isValidEmail           src/utils/validators.ts:3-5
  ctl H:UserController.update      src/controllers/user.controller.ts:18-20
  svc   UserService.updateProfile  src/services/user.service.ts:26-38
```

### MCP tools

| Tool | What it returns |
|---|---|
| `find(query)` | Edit points (file:line + signature) and the flows they sit on, for a task in plain words. The server tells the agent to call this before searching or reading files. |
| `expand(symbol)` | One symbol in context: signature, layer, flows, callees, callers and its numbered source lines (`include_code`, `max_lines`). Replaces reading whole files. |
| `who_uses(symbol, depth)` | Callers up to `depth` levels and every flow that reaches the symbol: what a change could break. |
| `show_flow(id)` | The full ordered skeleton of one flow. |
| `list_flows(filter)` | Every flow, one line each: a cheap overview of what the app does. |

Symbols can be ids from `find` (`src/services/users.ts#UsersService.updateOne`), qualified names (`UsersService.updateOne`) or bare names; ambiguous or inherited names come back as a list of candidates. Other MCP clients: command `flowmap`, arguments `mcp --root <project>`.

## Automatic context (hook)

Claude Code runs `flowmap hook` on every prompt. When the prompt looks like a code task with a matching symbol, flowmap adds the candidate edit points and the top flow (~800 tokens) to the prompt's context, framed as candidates to confirm before editing. For anything else (chat, slash commands, `commit and push`, `run the tests`, general questions) it adds nothing.

Why a hook and not just the MCP tools: in the [agent A/B](#with-a-real-agent), pointers returned by the `find` tool were treated as a hint and the agent explored as much as without them; the same pointers arriving with the prompt changed its plan.

Enable it per project in `.claude/settings.json` (or `~/.claude/settings.json` for every project):

```json
{
  "hooks": {
    "UserPromptSubmit": [
      { "hooks": [{ "type": "command", "command": "flowmap hook", "timeout": 15 }] }
    ]
  }
}
```

It only runs in folders with a `package.json`/`tsconfig.json`/`jsconfig.json`, never blocks or fails a prompt, and takes ~50 ms with a saved index. `FLOWMAP_HOOK=off` disables it; `FLOWMAP_HOOK_DEBUG=1` logs each decision to stderr.

On Directus (1,300 files): it fired on 92% of 120 real commit messages, and in ~70–75% of those the injected edit points included a file the commit actually changed. It stayed silent on 30/30 workflow and chat prompts it was tuned on, and on 21/25 unseen ones; the misses were repo-maintenance requests like "delete node_modules".

The wording is deliberately hedged ("about 1 in 4 times the best match is plausible but wrong; confirm before editing"). With plainer wording, a wrong-but-plausible pointer sometimes got edited without checking. Confidence signals (`flowmap find --json` → `signals`) separate right from wrong matches only moderately (AUC ≈ 0.7), so the hook doesn't try to silence itself on them.

## Other ways to install

- **Windows:** download `flowmap-x86_64-pc-windows-msvc.zip` from the [latest release](https://github.com/Grandbusta/flowmap/releases/latest) and put `flowmap.exe` on your `PATH`.
- **Pin a version or change the folder:** `FLOWMAP_VERSION=v0.2.0 FLOWMAP_INSTALL_DIR=/usr/local/bin sh install.sh`. The installer verifies each download's SHA-256 checksum; Linux builds are static and run on any distribution.
- **From source** (Rust 1.85+): `cargo install --locked --git https://github.com/Grandbusta/flowmap flowmap`

## CLI (inspect and script)

You don't need these for day-to-day use; they show exactly what the agent sees, and suit scripts and agents without MCP.

```bash
flowmap index                        # build .flowmap/index.bin for the current folder
flowmap export [--pretty]            # the index as JSON (jq, diffing, other tools)
flowmap find "<task>" [--json] [--top N] [--ranker names|hybrid|hybrid-file]
flowmap expand UserService.updateProfile [--no-code]
flowmap who-uses isValidEmail [--depth N]
flowmap show users.update
flowmap flows                        # one line per flow
flowmap stats
flowmap mcp                          # the MCP server (stdio)
flowmap hook                         # the Claude Code hook (JSON on stdin)
```

Every command takes `--root DIR` (default: the current folder). Try it on the bundled fixture: `flowmap find "orders can be cancelled by other users" --root fixtures/express-app`.

## Layout

```
crates/
  flowmap-core/   library: extract → resolve/trace → index model → query → format
  flowmap-cli/    the `flowmap` binary
  flowmap-mcp/    MCP server behind `flowmap mcp`
  flowmap-eval/   `flowmap-eval`: git-history replay evaluation
  flowmap-bench/  storage-format benchmark (not in the default build: `cargo run -p flowmap-bench`)
fixtures/express-app/   small Express + TS app used by tests and demos
eval/                   cloned repos and results (git-ignored)
```

## How it works

| Stage | Module | What it does |
|---|---|---|
| Extract | `flowmap-core/src/extract.rs` | [oxc](https://oxc.rs) parses every file in parallel. Records named callables (functions, methods, arrow-function class fields, object-literal methods such as schema objects), anonymous route callbacks, calls, imports/exports, class field types, local variable types, return types, and Express registrations. Anonymous callbacks fold into their enclosing function. |
| Link | `flowmap-core/src/resolve.rs` | Resolves call sites across files without a type checker (table below). |
| Entry points | `flowmap-core/src/resolve.rs` | Express `app/router.<verb>('/path', ...handlers)`, mount prefixes from `app.use('/api/users', userRouter)`, router-level `router.use(mw)`, middleware factories like `validateBody(Schema)` (factory + schema), and wrappers like `asyncHandler(fn)` (the wrapped fn is the handler). |
| Trace | `flowmap-core/src/resolve.rs` | DFS from each handler chain (depth ≤ 6, ≤ 60 steps). Infrastructure hubs (loggers, metrics, env, DB handles, constructors) are hidden; other widely shared code (e.g. permission checks) appears as a one-line leaf. Flow ids like `users.update`. |
| Classify | `flowmap-core/src/classify.rs` | Layer from symbol name and path; concerns (`validation`, `auth`, `persistence`, `notification`, `crypto`, `errors`) from body text. |
| Normalise | `flowmap-core/src/text.rs` | camelCase/path splitting, light stemming, synonym groups (`validation`≈`validator`≈`schema`, `cancel`≈`delete`, `401`→`auth`), applied identically to code and queries. |
| Query | `flowmap-core/src/query.rs` | Hybrid score per symbol: IDF-weighted name/concern match + BM25 of the symbol's file (term counts stored in the index) + how many query words the body uses within that file. Max 2 edit points per file; flows ranked by the best symbols they contain. |
| Store | `flowmap-core/src/build.rs` | `.flowmap/index.bin`: an 8-byte `FLOWMAP` header, the format version, then the [postcard](https://docs.rs/postcard)-encoded index. Query data (each symbol's concern and own-name terms, symbol and file document frequencies) is precomputed here, so a query only reads it. A missing, older or foreign file is rebuilt, never misread; writes go through a temp file and rename. |
| Format | `flowmap-core/src/format.rs` | Top flow in full; lower flows collapsed to the entry chain plus the path to each ★. |
| Navigate | `flowmap-core/src/navigate.rs` | Symbol lookup by id, qualified or bare name; reverse call graph for callers; `expand` and `who_uses` views. |
| Serve | `flowmap-mcp/src/lib.rs` | MCP over stdio (JSON-RPC 2.0): `initialize`, `ping`, `tools/list`, `tools/call`; answers from the saved index, rebuilt when sources change. |
| Hook | `flowmap-cli/src/hook.rs` | Claude Code `UserPromptSubmit` hook: ignores workflow/chat words, requires several matching words (or one rare word plus change intent like "fix"/"add"), then injects `find` output as `additionalContext`. |

### Call resolution without a type checker

| Pattern | Resolved via |
|---|---|
| `foo()` | top-level declarations, then imports → target file's exports (incl. `export default`, `export { a as b } from`, `export *`) |
| `this.method()` | the enclosing class (and its `extends` chain) |
| `this.users.register()` | field type from `constructor(private users: UsersService)`, `users: UsersService`, or `users = new UsersService()` |
| `service.readMany()` | local `const service = new ItemsService(...)` or a typed parameter |
| `userController.update` | module variable `= new UserController(...)` |
| `Schema.parse` / `ns.fn()` | object-literal methods; `import * as ns` |
| `getManager().init()`, `const m = getManager(); m.init()` | the callee's declared return type (`Promise<T>` unwrapped), or a lone `return new X(` in its body |
| `new Url(x).isAbsolute()` | the constructed class |
| closures using outer locals | each function also sees its enclosing functions' locals and inner functions |

Not handled yet: fully inferred types (no annotation, no `new`), generics, tsconfig path aliases, handlers stored in maps.

## Evaluation

```bash
git clone --filter=blob:none --sparse https://github.com/directus/directus.git eval/repos/directus
git -C eval/repos/directus sparse-checkout set api
./target/release/flowmap-eval --repo eval/repos/directus --sub api --ref be1c30679 --limit 60 [--skip 60] [--jobs 4] --out eval/results/run.json
```

Each commit becomes a case: its cleaned subject is the query; the parent-side lines it changed in non-test source files are the ground truth. For each case `flowmap-eval` exports the parent's source with `git archive` (your checkout is never touched), indexes it, runs every ranker, and compares against a BM25 whole-file baseline (≈ smart grep). `--ref` pins the history so case sets are reproducible. Commits touching more than 5 source files, dependency bumps, releases and refactors are skipped. 60 cases take ~25–45 s.

Directus `api/`, history pinned at `be1c30679`. Three windows of 60 qualifying commits: **dev** (newest; ranking tuned here), **held-out** (checked, not tuned on) and **test** (only scored once, at the end):

| set | ranker | hit@1 | hit@5 | hit@10 | MRR | tokens to first hit* |
|---|---|---|---|---|---|---|
| dev | **flowmap · hybrid** | 43% | **80%** | 83% | **0.59** | **1,361** |
| | BM25 whole files | 45% | 67% | 83% | 0.56 | 2,009 |
| held-out | **flowmap · hybrid** | 37% | **72%** | **78%** | **0.53** | **1,734** |
| | BM25 whole files | 38% | 63% | 68% | 0.51 | 3,293 |
| test | **flowmap · hybrid** | **37%** | **70%** | **75%** | **0.50** | **1,782** |
| | BM25 whole files | 30% | 58% | 70% | 0.45 | 3,414 |

\* median over cases both systems reached within 10 reads; flowmap = its own output plus each pointed-at span read in order, BM25 = whole files read in order. Files are ranked in the order an agent would open them: edit points first, then further ranked symbols; flow steps (often generic middleware) last.

On unseen commits flowmap puts a changed file in its top 5 **7–12 points more often** than BM25 and reaches it with **~half the tokens**, because it points at function-sized spans. What moved hit@5 from 68/67% (v0.2) to 72/70% on the unseen sets: no longer stop-listing language keywords, which also live inside identifiers (`ExportService`, `defaultValue`) and requests ("Directus exports"); and the open-order above. A migration-file penalty and rank fusion with BM25 helped on dev only and were dropped. Most remaining misses can't be matched lexically (dependency bumps, brand-new names, behaviour described in words the code doesn't use).

### With a real agent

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

Takeaways: the hook pays off when retrieval is right, so retrieval quality is the main lever; most of a run's cost is the fixed context re-read each turn, so cost falls less than exploration; one codebase, one model, small n.

## Develop

Rust 1.85 (pinned in `rust-toolchain.toml`).

```bash
cargo build --release          # target/release/flowmap
cargo test --release
```

`crates/flowmap-core/tests/golden` pins ranking and output on a frozen fixture index: for each query and ranker, the query terms, edit points, flows, top-40 symbols with scores, and the exact `flowmap find` text. When a change is intentional, re-bless and review the diff:

```bash
FLOWMAP_BLESS=1 cargo test -p flowmap-core --release --test golden
```

### Releasing

Bump `version` in `Cargo.toml`, commit, then tag and push:

```bash
git tag v0.1.0 && git push origin v0.1.0
```

`.github/workflows/release.yml` builds macOS (arm64, x86_64), Linux (x86_64, arm64; static musl) and Windows (x86_64) with `scripts/package.sh`, smoke-tests each binary, and publishes a GitHub Release with the archives, `.sha256` files, `SHA256SUMS` and `install.sh`.

## Known limits / next steps

- **Lexical ranking only** — no LLM yet; ambiguous queries can put a near miss first (e.g. `verifyEmail` for "email validation"). Next: a cached LLM summary per flow, optionally rerank the top ~10.
- **Flows don't help ranking yet** — hit rates are similar on and off traced flows; their value today is the ordered chain in the output.
- **Express only** — next adapters: NestJS decorators, Next.js route files, tRPC, queue consumers, cron. `router.route('/x').get()` chains aren't handled.
- **Deep flows** — tracing can still wander into cross-cutting checks (e.g. license checks); stop at domain-layer boundaries.
- **Full re-index on change** — fast enough today (~0.35 s); incremental indexing only if larger repos need it.
- **Inherited methods** — `Class.method` for a method defined on a base class resolves to a candidate list, not the base method directly.
- **Hook gating is heuristic** — tuned on Directus; may fire on repo-maintenance requests and skip terse prompts with only common words.
- **Eval measures pointing, not agents** — the token model is a proxy; a real agent A/B (same task with/without flowmap) is the stronger test.
