# How it works

| Stage | Module | What it does |
|---|---|---|
| Extract | `flowmap-core/src/extract.rs` | [oxc](https://oxc.rs) parses every file in parallel. Records named callables (functions, methods, arrow-function class fields, object-literal methods such as schema objects), anonymous route callbacks, calls, imports/exports, class field types, local variable types, return types, Express registrations and NestJS decorators. Data-only classes with decorated properties (class-validator DTOs, ORM entities) become symbols too, since that is where their validation rules live. Anonymous callbacks fold into their enclosing function. |
| Link | `flowmap-core/src/resolve.rs` | Resolves call sites across files without a type checker (table below). |
| Entry points | `flowmap-core/src/resolve.rs` | Express `app/router.<verb>('/path', ...handlers)`, mount prefixes from `app.use('/api/users', userRouter)`, router-level `router.use(mw)`, middleware factories like `validateBody(Schema)` (factory + schema), and wrappers like `asyncHandler(fn)` (the wrapped fn is the handler). A call only counts as a route when its receiver is an Express app or router (made by `express()`/`Router()`, typed `Router`/`Express`/`Application`, or imported from a file that makes one), or failing that has an inline `(req, res) =>` handler, or a router-like name (`app`, `router`, `…Router`) and a handler in your code. Test files never contribute routes. Route helpers: a project function that registers on a non-literal path (`router.get(name, …)`, `router[verb](name, …)`) makes each call to it with a receiver and a `'/path'` argument a route; the verb comes from a `'put'`-style argument, else the helper's own verb, else GET, and the arguments after the path are the middleware and handler. This keeps HTTP-client calls like `api.get('/users')` and routes registered in tests out of the flows. NestJS: `@Controller('users')` + `@Get(':id')` methods under `app.setGlobalPrefix(...)`; the chain is `@UseGuards`/`@UseInterceptors`/`@UsePipes` classes (their `canActivate`/`intercept`/`transform`), the project's own decorators (e.g. `@Authenticated()`), the `@Body()`/`@Query()`/`@Param()` DTOs, then the handler. Fastify: `route({ method, url, onRequest/preParsing/preValidation/preHandler, handler })` (one flow per method; hapi's `path` works too) and shorthand routes whose options object carries those hooks; `register(plugin, { prefix })` nests a plugin's routes (a plugin is keyed by the function whose parameter receives the instance, inline plugins included); `addHook('onRequest' | …, fn)` adds middleware to the plugin's routes; instances typed `Fastify*` count as routers. Next.js: `app/**/route.ts` exports named after HTTP methods, `pages/api/**` default exports (methods from `req.method === 'POST'`-style checks, else ALL), exported functions of `'use server'` files (method ACTION), each with the path from its folders (`[id]` → `:id`, `[...slug]` → `:slug*`, `(group)` and `@slot` dropped); `middleware.ts` is put in front of the routes its `config.matcher` covers when every matcher is a plain path, and left out when one is a regex. Hono: `new Hono()`, `basePath('/api')`, `app.route('/posts', sub)`. Koa: `new Router({ prefix })`, `router.use('/x', sub.routes())`. |
| Trace | `flowmap-core/src/resolve.rs` | DFS from each handler chain (depth ≤ 6, ≤ 60 steps). Infrastructure hubs (loggers, metrics, env, DB handles, constructors) are hidden; other widely shared code (e.g. permission checks) appears as a one-line leaf. Flow ids like `users.update`. |
| Classify | `flowmap-core/src/classify.rs` | Layer from symbol name and path; concerns (`validation`, `auth`, `persistence`, `notification`, `crypto`, `errors`) from body text. |
| Normalise | `flowmap-core/src/text.rs` | camelCase/path splitting, light stemming, synonym groups (`validation`≈`validator`≈`schema`, `cancel`≈`delete`, `401`→`auth`), applied identically to code and queries. |
| Query | `flowmap-core/src/query.rs` | Hybrid score per symbol: IDF-weighted name/concern match + BM25 of the symbol's file (term counts stored in the index) + how many query words the body uses within that file. Max 2 edit points per file; flows ranked by the best symbols they contain. |
| Store | `flowmap-core/src/build.rs` | `.flowmap/index.bin`: an 8-byte `FLOWMAP` header, the format version, then the [postcard](https://docs.rs/postcard)-encoded index. Query data (each symbol's concern and own-name terms, symbol and file document frequencies) is precomputed here, so a query only reads it. A missing, older or foreign file is rebuilt, never misread; writes go through a temp file and rename. |
| Format | `flowmap-core/src/format.rs` | Edit points, then each matching flow cut to its entry chain (middleware, handler) plus the call path down to each ★; `flowmap show <id>` / `show_flow` gives the whole chain. |
| Navigate | `flowmap-core/src/navigate.rs` | Symbol lookup by id, qualified or bare name; reverse call graph for callers; `expand` and `who_uses` views. |
| Serve | `flowmap-mcp/src/lib.rs` | MCP over stdio (JSON-RPC 2.0): `initialize`, `ping`, `tools/list`, `tools/call`; answers from the saved index, rebuilt when sources change. |
| Hook | `flowmap-cli/src/hook.rs` | Claude Code `UserPromptSubmit` hook: ignores workflow/chat words, requires several matching words (or one rare word plus change intent like "fix"/"add"), then injects `find` output as `additionalContext`. |

## Call resolution without a type checker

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
| `import … from '@/lib/x'`, `'src/services/x'`, `'@app/api/services/x'` | `compilerOptions.paths`/`baseUrl` from the root `tsconfig.json` or `jsconfig.json` (comments and trailing commas allowed); otherwise aliases learned from the imports themselves (a prefix used by ≥3 specifiers, most of which name an indexed file once swapped for `` or `src/`), so a tsconfig outside the indexed folder still works |
| `const x = require('./a')`, `const { f } = require('./a')`, `require('./a').f` | CommonJS: `module.exports = X`, `module.exports = { f, g: require('./g') }`, `exports.f = ...`, and `const Users = module.exports; Users.f = ...`. A module that is a function of its exports (`module.exports = function (User) { User.f = ... }`) adds `f` to the module that applies it (`require('./f')(User)`). |
| `api.users.update()`, `controllers.write.users.get` | member paths through modules (`api` exports `users: require('./users')`) |
| `helpers.m()` with `helpers.m = function () {}` | functions assigned onto a module-level object |
| `controllers.users.get` where `controllers` is a function parameter | when nothing else matches, the one module named after it (`controllers/index.js` or `controllers.js`); covers modules passed into route files as arguments |
| `const userService = userServiceFactory(deps); userService.getUser()` | a function that returns an object of its inner functions (`return { getUser, ... }`) or of inline methods (`(log) => ({ async create() {} })`, each its own symbol such as `flowService.create`): calls on its result go to those functions, and calling the factory itself isn't a flow step |
| `server.services.user.getUser()` | `server.decorate('services', { user: userService })` anywhere in the project, then as above |

Not handled yet: fully inferred types (no annotation, no `new`), generics, handlers stored in maps, dynamic `require(variable)`.

## Known limits / next steps

- **Lexical ranking only** — no LLM yet; ambiguous queries can put a near miss first (e.g. `verifyEmail` for "email validation"). Next: a cached LLM summary per flow, optionally rerank the top ~10.
- **Flows don't help ranking yet** — hit rates are similar on and off traced flows; their value today is the ordered chain in the output.
- **Express, NestJS, Fastify, Next.js, Hono and Koa** — next adapters: tRPC, queue consumers, cron. Next.js page components (`page.tsx`) aren't entry points, only API routes and server actions. `router.route('/x').get()` chains, NestJS `RouterModule` prefixes and GraphQL resolvers aren't handled. Routers mounted as a function's return value (`router.use('/api/v3/users', require('./users')())`) lose their mount prefix.
- **Deep flows** — tracing can still wander into cross-cutting checks (e.g. license checks); stop at domain-layer boundaries.
- **Full re-index on change** — fast enough today (~0.35 s); incremental indexing only if larger repos need it.
- **Inherited methods** — `Class.method` for a method defined on a base class resolves to a candidate list, not the base method directly.
- **Hook gating is heuristic** — tuned on Directus; may fire on repo-maintenance requests and skip terse prompts with only common words.
- **Eval measures pointing, not agents** — the token model is a proxy; a real agent A/B (same task with/without flowmap) is the stronger test.
