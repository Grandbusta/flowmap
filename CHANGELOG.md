# Changelog

Upgrading never needs a manual step: when the index format changes, flowmap rebuilds `.flowmap/index.bin` the next time it runs.

## v0.4.1

**The prompt hook shows the top flow in full again; `find` stays compact.** An agent A/B on Directus compared the two forms on the same build. With the full top flow, Claude used 41% fewer tokens before its first edit, against 26% with the compact form, when flowmap's picks were right. Tool calls fell 26% against 17%, and quality was the same. The full chain shows the code around the edit point, so the agent searches less. `find` in the CLI and MCP keeps the compact form.

## v0.4.0

More frameworks, and answers about half the size.

**New frameworks**
- **Fastify:** `server.route({ method, url, onRequest, handler })` and shorthand routes with hook options. Prefixes from `server.register(plugin, { prefix })`, inline plugins included. `addHook('onRequest' | 'preHandler', …)` as middleware.
- **Next.js:**
  - App Router `route.ts` handlers, including wrapped exports like `export const POST = withAuth(async (req) => …)`.
  - Pages Router `pages/api` handlers, with methods read from `req.method` checks.
  - Server actions (`'use server'`).
  - `middleware.ts` when its matchers are plain paths.
  - Paths come from the folder names: `[id]` → `:id`, and route groups are dropped.
- **Hono:** `new Hono()`, `basePath`, `app.route('/x', sub)`.
- **Koa:** `new Router({ prefix })`, `router.use('/x', sub.routes())`.

**Better linking**
- Services reached through a container are followed: `server.services.user.getUser()` via `server.decorate('services', {…})`.
- Factory functions that return their inner functions or inline methods are split up. Each method becomes its own symbol, e.g. `flowService.create`, instead of one large function.
- Path aliases are read from `tsconfig.json` / `jsconfig.json` (`@/*`). Comments and trailing commas are fine.

**Smaller answers**
- `find` (CLI, MCP and the hook) now cuts every flow to its entry chain plus the path to each edit point. `flowmap show <id>` / `show_flow` still gives the full chain.
- Rankings are unchanged. Answers are 33–52% smaller.
- Reaching the changed file takes 19–26% fewer tokens on the backend eval sets.

**Faster indexing**
- Large repos index about 4× faster: a 5,700-file Fastify backend now takes 1.8 s instead of 7.8 s.

**Evaluation**
- Added Activepieces (Fastify) and Papermark (Next.js).
- Across 720 commits from seven open-source backends, a changed file is in the top 5 picks 55–80% of the time, ahead of whole-file search on every codebase. Reaching it costs 2.4–6× fewer tokens.
- `flowmap-eval --src app,pages,lib` handles projects without `src/`.

## v0.3.1

**Frameworks and module systems**
- **CommonJS:**
  - `require` in all its forms.
  - `module.exports` / `exports.x`, including aliases such as `const Users = module.exports`.
  - Mixins (`require('./x')(User)`).
  - Calls through module paths like `api.users.update()`.
- **Route helpers:** routes registered through your own helper functions now count, e.g. `setupApiRoute(router, 'put', '/x', [mw], handler)`.
- **Injected modules:** modules passed into route files as parameters (`function (app, middleware, controllers)`) resolve to the one module named after them.

**Evaluation**
- On NodeBB (CommonJS): linked calls rose 4.7×, hit@1 went from 36% to 42%, and changes lying on a traced flow went from 3 to 75 of 100.
- Agent A/B on a second codebase, Immich: the hook cut tool calls by about 12% there. The token savings measured on Directus did not repeat.

## v0.3.0

**Frameworks**
- **NestJS:**
  - `@Controller` + `@Get`/`@Post` routes under `setGlobalPrefix`.
  - Guards, interceptors and pipes.
  - Your own decorators.
  - `@Body()`/`@Query()` DTOs, which become symbols.
  - Constructor injection.

**Linking**
- Import aliases (`src/...`, `@app/...`) are learned from the imports themselves.

**Route detection**
- Express routes need a real app or router. HTTP-client calls and routes registered in tests no longer show up as flows.

**Docs**
- The README is a short front page. The details moved to `docs/`.
- Added a benchmark against Graphify.

## v0.2.0

**Hook**
- The prompt hook's pointers are now worded as candidates to confirm. In an agent A/B, wrong pointers had been edited without checking.

**Index and queries**
- The index is stored as compact binary (`.flowmap/index.bin`).
- Query data is precomputed at index time, making queries about 3× faster.

**Ranking**
- Ranking improvements: hit@5 on unseen Directus commits went from 68% and 67% to 72% and 70%.

**MCP**
- MCP accepts the argument names agents guess (`query`, `task`, …).
- `find --json` now includes confidence signals.

## v0.1.0

**First release**
- Feature-flow index for Express + TypeScript.
- CLI: `index`, `find`, `show`, `flows`, `expand`, `who-uses`.
- MCP server: `find`, `expand`, `who_uses`, `show_flow`, `list_flows`.
- Claude Code prompt hook (`flowmap hook`).
- GitHub Releases and an install script.
