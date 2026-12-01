# flowmap

**A map of your backend for coding agents.** flowmap indexes a TypeScript/JavaScript backend (Express, NestJS, Fastify, Next.js, Hono or Koa) by *feature flow*, so Claude starts from the right lines instead of searching and reading whole files.

## Why

Ask an agent to "fix the user email validation" and it usually greps, opens a handful of whole files, and follows imports until it finds the spot. That exploration is most of the tokens and time in a typical task.

A backend already has a shape the agent could use: every request runs **route → middleware → controller → validation → service → data**. flowmap traces those chains ahead of time and ranks the functions in them against the task, so the agent gets a short list of `file:line` starting points and the flow they sit on, then reads only those spans.

On 720 real commits from seven open-source backends (Express, NestJS, Fastify and Next.js; TypeScript and JavaScript), flowmap put a file the commit changed in its top 5 picks **55–80% of the time**, ahead of whole-file search on every codebase, and reaching it cost **2.4–6× fewer tokens**. In agent A/B tests with the [hook](#4-recommended-add-context-to-every-prompt) on (v0.4.1), Claude used **41% fewer tokens before its first edit, 26% fewer tool calls and 29% less time on Directus** when flowmap's picks were right, with no loss of quality; on Immich, whose files are already easy to find, the gain was smaller (**about 12% fewer tool calls**, measured with v0.3). Details are in [docs/evaluation.md](docs/evaluation.md).

## Quick start

### 1. Install

macOS or Linux:

```bash
curl -fsSL https://raw.githubusercontent.com/Grandbusta/flowmap/main/install.sh | sh
```

For Windows or building from source, see [other ways to install](docs/cli.md#other-ways-to-install).

### 2. Index your project

```bash
cd your-project
flowmap index
```

This writes `.flowmap/index.bin` in under a second for about 1,000 files. Add `.flowmap/` to `.gitignore`. You don't need to re-run it: every flowmap command rebuilds the index when your source is newer.

### 3. Connect Claude Code

```bash
claude mcp add flowmap -- flowmap mcp --root .
```

Claude now has the [flowmap tools](#mcp-tools) and is told to call `find` before searching. For other MCP clients, use the command `flowmap` with the arguments `mcp --root <project>`.

### 4. Recommended: add context to every prompt

```bash
flowmap hook --print-config     # paste the output into .claude/settings.json
```

On each prompt that looks like a code task, the hook adds flowmap's candidate starting points before Claude begins. Chat, `commit and push`, `run the tests` and similar prompts get nothing. In our A/B tests the savings came from the hook: the MCP tools alone barely changed what Claude did. See [docs/hook.md](docs/hook.md).

## What Claude sees

For "fix the user email validation", `find` returns pointers, never whole files:

```
EDIT POINTS (start here)
★ src/utils/validators.ts:3-5   function isValidEmail(email: string): boolean [validation]  in users.create, users.update
★ src/dto/user.dto.ts:20-26     UpdateUserSchema.parse  parse(input) [validation,errors]  in users.update

FLOWS (entry chain and the path to each ★; full: flowmap show <id>)
users.update  PATCH /api/users/:id  (src/routes/user.routes.ts:11)
  mw  mw:requireAuth               src/middleware/auth.ts:4-12
  mw  mw:validateBody              src/middleware/validate.ts:5-16
★ val     UpdateUserSchema.parse   src/dto/user.dto.ts:20-26
★ val       isValidEmail           src/utils/validators.ts:3-5
  ctl H:UserController.update      src/controllers/user.controller.ts:18-20
  svc   UserService.updateProfile  src/services/user.service.ts:26-38
```

★ marks the likely edit points. The other lines show the chain a request takes through `mw` (middleware), `val` (validation), `ctl` (controller) and `svc` (service), down to the data layer. An answer is usually 400–800 tokens; `show_flow` gives a flow's full chain.

## MCP tools

| Tool | Use it to |
|---|---|
| `find(query)` | Get starting points for a task in plain words: edit points (`file:line` plus signature) and the flows they're on. |
| `expand(symbol)` | See one function in context: signature, callers, callees, flows and its source lines. Use this instead of reading whole files. |
| `who_uses(symbol, depth)` | See what a change could break: callers up to `depth` levels and every flow that reaches the symbol. |
| `show_flow(id)` | Get the full ordered chain of one flow, e.g. `users.update`. |
| `list_flows(filter)` | Get every endpoint, one line each, as a cheap overview of the app. |

Symbols can be ids from `find`, qualified names (`UserService.updateProfile`) or bare names. The same views are available from the command line, e.g. `flowmap find "..."`; see [docs/cli.md](docs/cli.md).

## What it understands

- **Express:** `app.get('/path', ...handlers)` on apps and routers, routers mounted with `app.use('/prefix', router)`, router-level middleware, wrappers such as `asyncHandler(fn)` and `validateBody(Schema)`. Routes registered through your own helpers (`setupApiRoute(router, 'put', '/x', [mw], handler)`) count too. HTTP-client calls and routes registered in tests are ignored.
- **NestJS:** `@Controller` and `@Get`/`@Post`/… routes, `setGlobalPrefix`, guards, interceptors and pipes, your own decorators, `@Body()`/`@Query()` DTOs, and constructor injection.
- **Fastify:** `server.route({ method, url, onRequest, handler })` and `server.get('/x', { preHandler }, handler)`, prefixes from `server.register(plugin, { prefix })` (including inline plugins), `addHook('onRequest' | 'preHandler', …)`, and services reached through `server.decorate('services', {…})` and factory functions that return their inner functions.
- **Next.js:** App Router `route.ts` handlers (`GET`, `POST`, … including wrapped ones like `export const POST = withAuth(async (req) => …)`), Pages Router `pages/api` handlers (methods read from `req.method` checks), server actions (`'use server'` files), and `middleware.ts` when its matchers are plain paths. Paths come from the folders: `[id]` → `:id`, route groups dropped.
- **Hono and Koa:** `new Hono()` apps and `app.route('/prefix', sub)`, `basePath`; `new Router({ prefix })` from koa-router and `router.use('/x', sub.routes())`.
- **TypeScript and JavaScript**, both ES modules and CommonJS (`require`, `module.exports`, `exports.x`), including path aliases from `tsconfig.json`/`jsconfig.json` (`@/*`) or learned from the imports (`src/...`).

flowmap doesn't handle tRPC procedures or GraphQL resolvers yet. Non-route code is still indexed and searchable; it just isn't part of a flow. See [known limits](docs/how-it-works.md#known-limits--next-steps).

## How it compares

On 120 real Directus commits, asking each tool the commit message:

| | [Graphify](https://github.com/Graphify-Labs/graphify) | flowmap |
|---|---|---|
| Changed file within the first 5 files | 38% | **70%** |
| Answer size (median) | 1,624 tokens | **927 tokens** (v0.2; about half that since v0.4) |
| Index time | 12.3 s | **0.3 s** |
| Index size | 7.7 MB | **4.4 MB** |

The method and caveats are in [docs/evaluation.md](docs/evaluation.md#benchmark-flowmap-vs-graphify).

## More

- [docs/hook.md](docs/hook.md): how the prompt hook decides when to add context, and why it's worded as it is
- [docs/cli.md](docs/cli.md): every command, plus other ways to install
- [docs/how-it-works.md](docs/how-it-works.md): parsing, call resolution without a type checker, ranking, the index format, known limits
- [docs/evaluation.md](docs/evaluation.md): commit-history evaluation, the agent A/B and the Graphify benchmark
- [docs/development.md](docs/development.md): building, tests, repository layout and releasing

MIT licensed.
