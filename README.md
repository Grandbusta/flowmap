# flowmap

flowmap maps a TypeScript/JavaScript codebase by **feature flow** — entry point → middleware → controller → validation → service → data — so an LLM can be pointed straight at the few spans that matter for a task instead of exploring the repo.

```
$ flowmap find "fix the user email validation"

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

Output is pointers only (file:line ranges, one-line signatures, layer tags), never code bodies. A Directus-sized API (1,276 files) indexes in **~0.35 s** using **~85 MB**, and a query takes **~40 ms**.

## Install

macOS and Linux:

```bash
curl -fsSL https://raw.githubusercontent.com/Grandbusta/flowmap/main/install.sh | sh
```

This downloads the right prebuilt binary from [GitHub Releases](https://github.com/Grandbusta/flowmap/releases), verifies its SHA-256 checksum and installs it to `~/.local/bin` (`FLOWMAP_INSTALL_DIR` to change, `FLOWMAP_VERSION=v0.1.0` to pin a release). Linux builds are static, so they run on any distribution.

Windows: download `flowmap-x86_64-pc-windows-msvc.zip` from the [latest release](https://github.com/Grandbusta/flowmap/releases/latest) and put `flowmap.exe` on your `PATH`.

From source (Rust 1.85+): `cargo install --locked --git https://github.com/Grandbusta/flowmap flowmap`

## Use

```bash
cd your-project
flowmap find "fix the user email validation"     # index is built on first use (~0.35 s for 1,300 files)
claude mcp add flowmap -- flowmap mcp --root .     # give Claude Code the tools
```

All commands:

```bash
flowmap index --root path/to/repo        # writes path/to/repo/.flowmap/index.json
flowmap flows --root path/to/repo        # one line per flow (~10 tokens each)
flowmap find "<task>" --root path/to/repo [--json] [--top N] [--ranker names|hybrid|hybrid-file]
flowmap show users.update --root path/to/repo
flowmap expand UserService.updateProfile --root path/to/repo [--no-code]
flowmap who-uses isValidEmail --root path/to/repo [--depth N]
flowmap stats --root path/to/repo
```

Try it on the bundled fixture: `flowmap find "orders can be cancelled by other users" --root fixtures/express-app`.

Commands reuse the saved index while it is newer than every source file and rebuild it otherwise.

## Use it from a coding agent (MCP)

`flowmap mcp` serves the same features as [MCP](https://modelcontextprotocol.io) tools over stdio. Register it with Claude Code from the repo you want mapped:

```bash
claude mcp add flowmap -- flowmap mcp --root .
```

Any other MCP client: command `flowmap`, arguments `mcp --root <repo>`.

| Tool | What it returns |
|---|---|
| `find(task)` | Edit points (file:line + signature) and the flows they sit on, for a task in plain words. The server's instructions tell the agent to call this first. |
| `expand(symbol)` | One symbol in context: signature, layer, flows, callees, callers and its numbered source lines (`include_code`, `max_lines`). |
| `who_uses(symbol, depth)` | Callers up to `depth` levels and every flow that reaches the symbol: what a change could break. |
| `show_flow(id)` | The full ordered skeleton of one flow. |
| `list_flows(filter)` | Every flow, one line each. |

Symbols can be ids from `find` (`src/services/users.ts#UsersService.updateOne`), qualified names (`UsersService.updateOne`) or bare names; ambiguous or inherited names come back as a list of candidates. The index is kept in memory and rebuilt automatically when indexed files change (a fingerprint check of a few ms per call; a rebuild is ~0.35 s on a 1,300-file API).

## Layout

```
crates/
  flowmap-core/   library: extract → resolve/trace → index model → query → format
  flowmap-cli/    the `flowmap` binary
  flowmap-mcp/    MCP server behind `flowmap mcp`
  flowmap-eval/   `flowmap-eval`: git-history replay evaluation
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
| Format | `flowmap-core/src/format.rs` | Top flow in full; lower flows collapsed to the entry chain plus the path to each ★. |
| Navigate | `flowmap-core/src/navigate.rs` | Symbol lookup by id, qualified or bare name; reverse call graph for callers; `expand` and `who_uses` views. |
| Serve | `flowmap-mcp/src/lib.rs` | MCP over stdio (JSON-RPC 2.0): `initialize`, `ping`, `tools/list`, `tools/call`; in-memory index refreshed when sources change. |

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

## Evaluation (git-history replay)

```bash
git clone --filter=blob:none --sparse https://github.com/directus/directus.git eval/repos/directus
git -C eval/repos/directus sparse-checkout set api
./target/release/flowmap-eval --repo eval/repos/directus --sub api --ref be1c30679 --limit 60 [--skip 60] [--jobs 4] --out eval/results/run.json
```

Each commit becomes a case: its cleaned subject is the query; the parent-side lines it changed in non-test source files are the ground truth. For each case `flowmap-eval` exports the parent's source with `git archive` (your checkout is never touched), indexes it, runs every ranker, and compares against a BM25 whole-file baseline (≈ smart grep). `--ref` pins the history so case sets are reproducible. Commits touching more than 5 source files, dependency bumps, releases and refactors are skipped. 60 cases take ~25–45 s.

Directus `api/`, history pinned at `be1c30679`:

| set | ranker | hit@1 | hit@5 | hit@10 | MRR | tokens to first hit* |
|---|---|---|---|---|---|---|
| dev (newest 60; weights tuned here) | **flowmap · hybrid** | 43% | **77%** | 78% | 0.58 | **1,342** |
| | BM25 whole files | 45% | 67% | 83% | 0.56 | 2,140 |
| **held-out (next 60, untouched)** | **flowmap · hybrid** | 38% | **68%** | 70% | **0.52** | **1,527** |
| | BM25 whole files | 37% | 63% | 68% | 0.49 | 2,490 |
| | flowmap · names only | 37% | 62% | 67% | 0.49 | 1,530 |

\* median over cases every system reached within 10 reads; flowmap = its own output plus each pointed-at span read in order, BM25 = whole files read in order.

On unseen commits, hybrid ranking finds the changed file about as often as BM25 (a few points is 2–3 commits, not significant at n=60) but gets there with **~35–40% fewer tokens**, because it points at function-sized spans; in over half of commits a top-5 edit point overlaps the exact lines that changed.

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
- **Eval measures pointing, not agents** — the token model is a proxy; a real agent A/B (same task with/without flowmap) is the stronger test.
