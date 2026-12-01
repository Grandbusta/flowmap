//! Per-file extraction with oxc. Runs in parallel: each file produces owned facts
//! (no AST references survive), which `resolve` then links across files.
//!
//! There is no type checker here. Instead we record the syntactic facts that let a
//! resolver follow the common patterns: imports/exports, class fields typed by
//! annotations or constructor parameter properties, and variables created with `new X()`.

use crate::classify::{classify_layer, detect_concerns};
use crate::text::terms;
use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{walk, Visit};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::scope::ScopeFlags;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// A call target as written, resolved later.
#[derive(Clone, Debug)]
pub enum Callee {
    Ident(String),
    /// this.m()
    This(String),
    /// this.field.m()
    ThisField(String, String),
    /// obj.m()
    Member(String, String),
    /// new X()
    New(String),
    /// <call>.m(): f().m(), new X().m(), (await f()).m()
    CallMember(Box<Callee>, String),
    /// a.b.m(), a.b.c.m(): a namespace path (`api.users.update` with CommonJS modules)
    Path(String, Vec<String>, String),
}

#[derive(Clone, Debug)]
pub enum ArgDesc {
    /// Inline function, by its span start.
    Inline(u32),
    Ref(Callee),
    /// Wrapper/factory call: asyncHandler(fn), validateBody(Schema)
    Call(Callee, Vec<ArgDesc>),
}

#[derive(Debug, Clone)]
pub struct Registration {
    pub receiver: String,
    pub verb: String,
    pub path: Option<String>,
    pub args: Vec<ArgDesc>,
    pub pos: u32,
    pub line: u32,
    /// An inline `(req, res) => ...` among the handlers: a route, whatever the receiver is.
    pub req_res_inline: bool,
    /// The function (local node) whose parameter the receiver is: a Fastify plugin
    /// `async (server) => { server.route(...) }`. Its routes take the prefix it's registered with.
    pub scope: Option<usize>,
}

/// `server.register(plugin, { prefix: '/v1' })`
#[derive(Debug, Clone)]
pub struct Mount {
    pub receiver: String,
    pub scope: Option<usize>,
    pub target: ArgDesc,
    pub prefix: Option<String>,
}

pub enum Import {
    Named(String, String), // source, imported
    Default(String),
    Namespace(String),
    /// `const x = require('./a')`: a's `module.exports` (its default if it assigned one, else the module).
    Cjs(String),
}

#[derive(Default)]
pub struct ClassInfo {
    pub methods: HashMap<String, usize>,
    pub fields: HashMap<String, String>,
    pub ctor: Option<usize>,
    pub extends: Option<String>,
    /// Data-only class with decorated properties (a DTO or entity): the class itself is a node.
    pub node: Option<usize>,
}

/// A decorator that can put code in front of a NestJS handler.
#[derive(Clone, Debug)]
pub enum Deco {
    /// A class handed to `@UseGuards(...)`, `@UseInterceptors(...)`, `@UsePipes(...)`.
    Class(Callee),
    /// Any other decorator call, e.g. a project's own `@Authenticated()`.
    Call(Callee),
}

/// `@Controller('users')` on a class.
#[derive(Debug)]
pub struct NestController {
    pub class: String,
    pub prefix: Option<String>,
    pub decorators: Vec<Deco>,
}

/// `@Get(':id')` on a controller method.
#[derive(Debug)]
pub struct NestRoute {
    pub class: String,
    pub method: String,
    pub verb: String,
    pub path: Option<String>,
    pub decorators: Vec<Deco>,
    /// Types of `@Body()` / `@Query()` / `@Param()` parameters (DTOs).
    pub inputs: Vec<String>,
    pub line: u32,
}

pub struct RawNode {
    pub name: String,
    pub kind: &'static str,
    pub start: u32,
    pub end: u32,
    pub signature: String,
    pub layer: &'static str,
    pub concerns: Vec<String>,
    pub name_terms: Vec<String>,
    pub body_terms: Vec<String>,
    pub calls: Vec<Callee>,
    /// Object nodes list their method nodes here (local indices).
    pub members: Vec<usize>,
    pub class: Option<String>,
    pub local_types: HashMap<String, String>,
    /// const x = f() / await f(): x's type is f's return type, resolved later
    pub local_init_calls: HashMap<String, Callee>,
    /// Declared return type (Promise<T> unwrapped), or the class of a lone `return new X(`.
    pub ret_type: Option<String>,
    /// Functions declared inside this one: name -> local node index.
    pub local_fns: HashMap<String, usize>,
    /// Identifier parameter names (a Fastify plugin's `server`, an Express setup's `app`).
    pub params: Vec<String>,
    /// `return { getProjects, remove: removeProject }`: what a factory's result exposes.
    pub ret_members: HashMap<String, String>,
    /// Enclosing function node (local index): its locals are visible here too.
    pub parent: Option<usize>,
}

#[derive(Default)]
pub struct FileFacts {
    pub rel: String,
    pub nodes: Vec<RawNode>,
    pub imports: HashMap<String, Import>,
    pub exports: HashMap<String, String>,
    pub reexports: Vec<(String, String, String)>, // exported, source, imported
    pub star_reexports: Vec<String>,
    pub top: HashMap<String, usize>,
    pub classes: HashMap<String, ClassInfo>,
    pub var_types: HashMap<String, String>,
    pub var_init_calls: HashMap<String, Callee>,
    pub module_vars: HashSet<String>,
    pub span_to_node: HashMap<u32, usize>,
    pub registrations: Vec<Registration>,
    pub nest_controllers: Vec<NestController>,
    pub nest_routes: Vec<NestRoute>,
    /// Functions (local node index) that register a route on a non-literal path:
    /// `router.get(name, ...)`, `router[verb](name, ...)`. Value: the literal verb, or "".
    pub route_helpers: HashMap<usize, String>,
    /// Calls that may go through such a helper: `setupApiRoute(router, 'put', '/x', [mw], handler)`.
    /// `verb` holds a verb-looking string argument, or "".
    pub helper_calls: Vec<(Callee, Registration)>,
    pub mounts: Vec<Mount>,
    /// `server.decorate("services", { project: projectService })`: (name, key, value identifier, enclosing node)
    pub decorations: Vec<(String, String, String, Option<usize>)>,
    /// `middleware.ts`: the exported `middleware` function's local name and its `config.matcher`
    /// strings (applied to Next.js routes only when every matcher is a plain path pattern).
    pub next_middleware: Option<(String, Vec<String>)>,
    /// `app.setGlobalPrefix('api')`
    pub global_prefix: Option<String>,
    /// `new Router({ prefix: '/api' })`: router variable -> its own prefix
    pub router_prefixes: HashMap<String, String>,
    /// Names bound to an Express app or router: `express()`, `Router()`, `express.Router()`,
    /// or a parameter typed `Router` / `Express` / `Application`.
    pub router_vars: HashSet<String>,
    /// Full text, for BM25 file terms.
    pub text_len: usize,
    pub parse_errors: usize,
}

const ROUTER_TYPES: &[&str] = &["Router", "IRouter", "Express", "Application"];
const FASTIFY_HOOKS: &[&str] = &["onRequest", "preParsing", "preValidation", "preHandler"];

fn is_router_type(t: &str) -> bool {
    ROUTER_TYPES.contains(&t) || t.starts_with("Fastify")
}

const ROUTER_CLASSES: &[&str] = &["Hono", "OpenAPIHono", "Router", "KoaRouter", "Koa"];

/// `express()`, `Router()`, `express.Router()`, `Router({ mergeParams: true })`, `new Hono()`,
/// `new Router({ prefix })` (koa-router), `new Hono().basePath('/api')`
fn creates_router(e: &Expression) -> bool {
    match unwrap_await(e) {
        Expression::CallExpression(c) => {
            matches!(to_callee(&c.callee), Some(Callee::Ident(n)) if n == "express" || n == "Router")
                || matches!(to_callee(&c.callee), Some(Callee::Member(_, m) | Callee::CallMember(_, m)) if m == "Router")
                // new Hono().basePath('/api')
                || matches!(c.callee.get_inner_expression(), Expression::StaticMemberExpression(m) if m.property.name == "basePath" && creates_router(&m.object))
        }
        Expression::NewExpression(n) => matches!(n.callee.get_inner_expression(), Expression::Identifier(id) if ROUTER_CLASSES.contains(&id.name.as_str())),
        _ => false,
    }
}

/// A router's own prefix: `new Router({ prefix: '/api' })`, `new Hono().basePath('/api')`
fn router_prefix(e: &Expression) -> Option<String> {
    match unwrap_await(e) {
        Expression::NewExpression(n) => match n.arguments.first().and_then(|a| a.as_expression()).map(|e| e.get_inner_expression()) {
            Some(Expression::ObjectExpression(o)) => o.properties.iter().find_map(|p| match p {
                ObjectPropertyKind::ObjectProperty(p) if p.key.static_name().as_deref() == Some("prefix") => string_value(p.value.get_inner_expression()),
                _ => None,
            }),
            _ => None,
        },
        Expression::CallExpression(c) => match c.callee.get_inner_expression() {
            Expression::StaticMemberExpression(m) if m.property.name == "basePath" => {
                let own = c.arguments.first().and_then(|a| a.as_expression()).and_then(string_value).unwrap_or_default();
                Some(format!("{}/{}", router_prefix(&m.object).unwrap_or_default(), own))
            }
            _ => None,
        },
        _ => None,
    }
}

/// An inline handler with at least `(req, res)`, directly or inside a wrapper/array.
fn has_req_res(e: &Expression) -> bool {
    match e.get_inner_expression() {
        Expression::ArrowFunctionExpression(a) => a.params.items.len() >= 2,
        Expression::FunctionExpression(f) => f.params.items.len() >= 2,
        Expression::CallExpression(c) => c.arguments.iter().filter_map(|a| a.as_expression()).any(has_req_res),
        Expression::ArrayExpression(a) => a.elements.iter().filter_map(|e| e.as_expression()).any(has_req_res),
        _ => false,
    }
}

const REGISTRARS: &[&str] = &["get", "post", "put", "patch", "delete", "all", "options", "head", "use"];

const HTTP_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

/// What a file is to Next.js, from its path.
#[derive(Clone, Debug, PartialEq)]
enum NextFile {
    /// `app/**/route.ts`: exported GET/POST/... handlers
    AppRoute(String),
    /// `pages/api/**.ts`: the default export, methods from `req.method` checks
    PagesApi(String),
    Middleware,
    None,
}

/// `(marketing)/users/[id]/[...slug]` -> `/users/:id/:slug*`
fn next_path(dir: &str) -> String {
    let segs: Vec<String> = dir
        .split('/')
        .filter(|s| !s.is_empty() && !(s.starts_with('(') && s.ends_with(')')) && !s.starts_with('@'))
        .map(|s| {
            if let Some(n) = s.strip_prefix("[[...").and_then(|x| x.strip_suffix("]]")) {
                format!(":{n}*")
            } else if let Some(n) = s.strip_prefix("[...").and_then(|x| x.strip_suffix(']')) {
                format!(":{n}*")
            } else if let Some(n) = s.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
                format!(":{n}")
            } else {
                s.to_string()
            }
        })
        .collect();
    format!("/{}", segs.join("/"))
}

fn next_file(rel: &str) -> NextFile {
    static R: OnceLock<(Regex, Regex, Regex)> = OnceLock::new();
    let (app, pages, mw) = R.get_or_init(|| {
        (
            Regex::new(r"(?:^|/)app/((?:.*/)?)route\.(?:ts|tsx|js|jsx|mts|mjs)$").unwrap(),
            Regex::new(r"(?:^|/)pages/(api(?:/.*)?)\.(?:ts|tsx|js|jsx|mts|mjs)$").unwrap(),
            Regex::new(r"^(?:src/)?middleware\.(?:ts|js|mts|mjs)$").unwrap(),
        )
    });
    if let Some(c) = app.captures(rel) {
        return NextFile::AppRoute(next_path(&c[1]));
    }
    if let Some(c) = pages.captures(rel) {
        let p = c[1].strip_suffix("/index").or_else(|| c[1].strip_suffix("index")).unwrap_or(&c[1]);
        return NextFile::PagesApi(next_path(p));
    }
    if mw.is_match(rel) {
        return NextFile::Middleware;
    }
    NextFile::None
}

/// Methods a Pages Router handler accepts: `req.method === "POST"`, `case "GET":`; else ALL.
fn pages_methods(src: &str) -> Vec<String> {
    static R: OnceLock<Regex> = OnceLock::new();
    let re = R.get_or_init(|| Regex::new(r#"(?:method\s*[!=]==?\s*|case\s+|includes\(\s*)["'`](GET|POST|PUT|PATCH|DELETE)["'`]|\[\s*["'`](GET|POST|PUT|PATCH|DELETE)["'`]"#).unwrap());
    let mut out: Vec<String> = re.captures_iter(src).map(|c| c.get(1).or(c.get(2)).unwrap().as_str().to_lowercase()).collect();
    out.sort();
    out.dedup();
    if out.is_empty() {
        out.push("all".into());
    }
    out
}

const NEST_VERBS: &[&str] = &["Get", "Post", "Put", "Patch", "Delete", "All", "Options", "Head", "Search"];
const NEST_INPUTS: &[&str] = &["Body", "Query", "Param"];

/// `@Name(args)` or `@Name` -> (callee, args)
fn deco_parts<'b, 'a>(d: &'b Decorator<'a>) -> Option<(Callee, Vec<&'b Expression<'a>>)> {
    match d.expression.get_inner_expression() {
        Expression::CallExpression(c) => Some((to_callee(&c.callee)?, c.arguments.iter().filter_map(|a| a.as_expression()).collect())),
        e => Some((to_callee(e)?, vec![])),
    }
}

fn callee_name(c: &Callee) -> &str {
    match c {
        Callee::Ident(n) | Callee::Member(_, n) => n,
        _ => "",
    }
}

/// First path in `'users'`, `['a', 'b']` or `{ path: 'users' }`.
fn deco_path(args: &[&Expression]) -> Option<String> {
    match args.first()?.get_inner_expression() {
        Expression::ArrayExpression(a) => a.elements.iter().filter_map(|e| e.as_expression()).find_map(string_value),
        Expression::ObjectExpression(o) => o.properties.iter().find_map(|p| match p {
            ObjectPropertyKind::ObjectProperty(p) if p.key.static_name().as_deref() == Some("path") => match p.value.get_inner_expression() {
                Expression::ArrayExpression(a) => a.elements.iter().filter_map(|e| e.as_expression()).find_map(string_value),
                v => string_value(v),
            },
            _ => None,
        }),
        e => string_value(e),
    }
}

/// Decorators that may run code before a handler: guard/interceptor/pipe classes and
/// any other decorator call (only those that resolve to project code end up in a flow).
fn nest_decos(ds: &[Decorator]) -> Vec<Deco> {
    let mut out = vec![];
    for d in ds {
        let Some((callee, args)) = deco_parts(d) else { continue };
        let name = callee_name(&callee);
        if NEST_VERBS.contains(&name) || name == "Controller" {
            continue;
        }
        if matches!(name, "UseGuards" | "UseInterceptors" | "UsePipes" | "UseFilters") {
            for a in args {
                match a.get_inner_expression() {
                    Expression::NewExpression(n) => {
                        if let Expression::Identifier(id) = n.callee.get_inner_expression() {
                            out.push(Deco::Class(Callee::Ident(id.name.to_string())));
                        }
                    }
                    Expression::CallExpression(c) => out.extend(to_callee(&c.callee).map(Deco::Call)),
                    e => out.extend(to_callee(e).map(Deco::Class)),
                }
            }
        } else {
            out.push(Deco::Call(callee));
        }
    }
    out
}

fn ident_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"[A-Za-z_$][A-Za-z0-9_$]*").unwrap())
}

fn sig_re() -> &'static (Regex, Regex) {
    static R: OnceLock<(Regex, Regex)> = OnceLock::new();
    R.get_or_init(|| (Regex::new(r"\s*(\{|=>\s*\{?)\s*$").unwrap(), Regex::new(r"^export\s+(default\s+)?").unwrap()))
}

fn type_ref_name(ann: &Option<oxc_allocator::Box<'_, TSTypeAnnotation<'_>>>) -> Option<String> {
    ts_type_name(&ann.as_ref()?.type_annotation)
}

/// `Foo` -> Foo, `Promise<Foo>` -> Foo
fn ts_type_name(t: &TSType) -> Option<String> {
    match t {
        TSType::TSTypeReference(r) => match &r.type_name {
            TSTypeName::IdentifierReference(id) if id.name == "Promise" => ts_type_name(r.type_arguments.as_ref()?.params.first()?),
            TSTypeName::IdentifierReference(id) => Some(id.name.to_string()),
            _ => None,
        },
        _ => None,
    }
}

fn unwrap_await<'b, 'a>(e: &'b Expression<'a>) -> &'b Expression<'a> {
    match e.get_inner_expression() {
        Expression::AwaitExpression(a) => a.argument.get_inner_expression(),
        other => other,
    }
}

/// `f()`, `this.x.f()`, `new X()` used as a value: the callee whose result it is.
fn result_callee(e: &Expression) -> Option<Callee> {
    match unwrap_await(e) {
        Expression::CallExpression(c) => to_callee(&c.callee),
        Expression::NewExpression(n) => match n.callee.get_inner_expression() {
            Expression::Identifier(id) => Some(Callee::New(id.name.to_string())),
            _ => None,
        },
        _ => None,
    }
}

fn new_class_name(e: &Expression) -> Option<String> {
    let e = match e.get_inner_expression() {
        Expression::AwaitExpression(a) => a.argument.get_inner_expression(),
        other => other,
    };
    if let Expression::NewExpression(n) = e {
        if let Expression::Identifier(id) = n.callee.get_inner_expression() {
            return Some(id.name.to_string());
        }
    }
    None
}

pub fn to_callee(e: &Expression) -> Option<Callee> {
    match e.get_inner_expression() {
        Expression::Identifier(id) => Some(Callee::Ident(id.name.to_string())),
        Expression::StaticMemberExpression(m) => {
            let prop = m.property.name.as_str();
            if matches!(prop, "bind" | "call" | "apply") {
                return to_callee(&m.object);
            }
            match m.object.get_inner_expression() {
                Expression::ThisExpression(_) => Some(Callee::This(prop.to_string())),
                Expression::Identifier(o) => Some(Callee::Member(o.name.to_string(), prop.to_string())),
                Expression::StaticMemberExpression(m2) if matches!(m2.object.get_inner_expression(), Expression::ThisExpression(_)) => {
                    Some(Callee::ThisField(m2.property.name.to_string(), prop.to_string()))
                }
                Expression::StaticMemberExpression(_) => member_path(&m.object).map(|(root, mids)| Callee::Path(root, mids, prop.to_string())),
                other => result_callee(other).map(|inner| Callee::CallMember(Box::new(inner), prop.to_string())),
            }
        }
        _ => None,
    }
}

/// `a.b.c` -> ("a", ["b", "c"]); None unless rooted at a plain identifier.
fn member_path(e: &Expression) -> Option<(String, Vec<String>)> {
    match e.get_inner_expression() {
        Expression::Identifier(id) => Some((id.name.to_string(), vec![])),
        Expression::StaticMemberExpression(m) => {
            let (root, mut mids) = member_path(&m.object)?;
            mids.push(m.property.name.to_string());
            Some((root, mids))
        }
        _ => None,
    }
}

/// `require('./a')` -> "./a"
fn require_src(e: &Expression) -> Option<String> {
    match e.get_inner_expression() {
        Expression::CallExpression(c) if matches!(c.callee.get_inner_expression(), Expression::Identifier(id) if id.name == "require") => {
            c.arguments.first().and_then(|a| a.as_expression()).and_then(string_value)
        }
        _ => None,
    }
}

/// `module.exports`, `exports`
fn is_module_exports(e: &Expression) -> bool {
    match e.get_inner_expression() {
        Expression::Identifier(id) => id.name == "exports",
        Expression::StaticMemberExpression(m) => m.property.name == "exports" && matches!(m.object.get_inner_expression(), Expression::Identifier(o) if o.name == "module"),
        _ => false,
    }
}

fn is_fn(e: &Expression) -> bool {
    matches!(e.get_inner_expression(), Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_))
}

fn string_value(e: &Expression) -> Option<String> {
    match e {
        Expression::StringLiteral(s) => Some(s.value.to_string()),
        Expression::TemplateLiteral(t) if t.expressions.is_empty() => t.quasi().map(|q| q.to_string()),
        _ => None,
    }
}

struct Ex<'s> {
    src: &'s str,
    line_starts: Vec<u32>,
    f: FileFacts,
    fn_stack: Vec<usize>,
    class_stack: Vec<String>,
    /// span start of a function -> (name, kind, owner span) assigned by its parent
    names: HashMap<u32, (String, &'static str, Span)>,
    /// span start of an anonymous function passed to a route registration -> label
    route_cb: HashMap<u32, String>,
    /// `const Users = module.exports`: assignments to `Users.x` export `x`.
    exports_alias: HashSet<String>,
    next: NextFile,
    /// `'use server'` at the top: every exported function is a server action (an entry point).
    server_actions: bool,
    /// Parameters of top-level functions: `module.exports = function (User) { User.x = ... }`
    /// adds `x` to the module it is applied to (`require('./data')(User)`).
    top_params: HashSet<String>,
    synth: usize,
}

impl<'s> Ex<'s> {
    fn line(&self, pos: u32) -> u32 {
        match self.line_starts.binary_search(&pos) {
            Ok(i) => i as u32 + 1,
            Err(i) => i as u32,
        }
    }

    fn signature(&self, owner: Span) -> String {
        let text = &self.src[owner.start as usize..owner.end as usize];
        let first = text.lines().next().unwrap_or("").trim();
        let (a, b) = sig_re();
        let cut = a.replace(first, "");
        let cut = b.replace(&cut, "").to_string();
        if cut.chars().count() > 110 {
            format!("{}...", cut.chars().take(107).collect::<String>())
        } else {
            cut
        }
    }

    fn add_node(&mut self, name: String, kind: &'static str, owner: Span, body: Span) -> usize {
        let body_text = &self.src[body.start as usize..body.end as usize];
        let file_stem = self.f.rel.rsplit_once('.').map(|(a, _)| a).unwrap_or(&self.f.rel).to_string();
        let name_terms = terms(&format!("{name} {file_stem}"));
        let (concerns, body_terms) = if kind == "object" {
            (vec![], vec![])
        } else {
            let mut seen = HashSet::new();
            let words: Vec<&str> = ident_re().find_iter(body_text).map(|m| m.as_str()).filter(|w| seen.insert(*w)).collect();
            let bt: Vec<String> = terms(&words.join(" ")).into_iter().filter(|t| !name_terms.contains(t)).collect();
            (detect_concerns(body_text), bt)
        };
        let node = RawNode {
            layer: classify_layer(&self.f.rel, &name),
            start: self.line(owner.start),
            end: self.line(owner.end.saturating_sub(1).max(owner.start)),
            signature: self.signature(owner),
            name,
            kind,
            concerns,
            name_terms,
            body_terms,
            calls: vec![],
            members: vec![],
            class: self.class_stack.last().cloned(),
            local_types: HashMap::new(),
            local_init_calls: HashMap::new(),
            ret_type: None,
            local_fns: HashMap::new(),
            params: vec![],
            ret_members: HashMap::new(),
            parent: self.fn_stack.last().copied(),
        };
        self.f.nodes.push(node);
        self.f.nodes.len() - 1
    }

    /// Decide whether a function becomes a node; returns its index if so.
    fn enter_fn(&mut self, span: Span, decl_name: Option<String>, params: &FormalParameters, ret: Option<String>) -> Option<usize> {
        if self.fn_stack.is_empty() {
            for p in &params.items {
                if let BindingPatternKind::BindingIdentifier(id) = &p.pattern.kind {
                    self.top_params.insert(id.name.to_string());
                }
            }
        }
        let idx = if let Some((name, kind, owner)) = self.names.remove(&span.start) {
            Some(self.add_node(name, kind, owner, span))
        } else if let Some(n) = decl_name {
            Some(self.add_node(n, "function", span, span))
        } else if self.fn_stack.is_empty() || self.route_cb.contains_key(&span.start) {
            let label = self.route_cb.get(&span.start).cloned().unwrap_or_else(|| "anon".into());
            let name = format!("{label}@L{}", self.line(span.start));
            Some(self.add_node(name, "anonymous", span, span))
        } else {
            None // folded into the enclosing callable
        };
        if let Some(i) = idx {
            self.f.span_to_node.insert(span.start, i);
            self.f.nodes[i].ret_type = ret.or_else(|| {
                // un-annotated factory: a single distinct `return new X(` in the body
                static R: OnceLock<Regex> = OnceLock::new();
                let re = R.get_or_init(|| Regex::new(r"return\s+new\s+([A-Z][A-Za-z0-9_$]*)\s*\(").unwrap());
                let body = &self.src[span.start as usize..span.end as usize];
                let found: HashSet<&str> = re.captures_iter(body).map(|c| c.get(1).unwrap().as_str()).collect();
                (found.len() == 1).then(|| found.into_iter().next().unwrap().to_string())
            });
            for p in &params.items {
                if let BindingPatternKind::BindingIdentifier(id) = &p.pattern.kind {
                    self.f.nodes[i].params.push(id.name.to_string());
                    if type_ref_name(&p.pattern.type_annotation).is_some_and(|t| is_router_type(&t)) {
                        self.f.router_vars.insert(id.name.to_string());
                    }
                    if let Some(t) = type_ref_name(&p.pattern.type_annotation) {
                        self.f.nodes[i].local_types.insert(id.name.to_string(), t);
                    }
                }
            }
            self.fn_stack.push(i);
        }
        idx
    }

    /// A function returning an object literal (`return { getUser, async create() {} }`,
    /// `(log) => ({ ... })`) is a factory: record what its result exposes, and make inline
    /// methods their own nodes (`flowService.create`) instead of one giant function.
    fn factory_object(&mut self, o: &ObjectExpression) -> Vec<(usize, String, u32)> {
        let Some(&top) = self.fn_stack.last() else { return vec![] };
        let owner = self.f.nodes[top].name.clone();
        let mut pending = vec![];
        for p in &o.properties {
            if let ObjectPropertyKind::ObjectProperty(p) = p {
                let Some(k) = p.key.static_name() else { continue };
                match p.value.get_inner_expression() {
                    Expression::Identifier(v) => {
                        self.f.nodes[top].ret_members.insert(k.to_string(), v.name.to_string());
                    }
                    v if is_fn(v) => {
                        let name = format!("{owner}.{k}");
                        self.names.insert(v.span().start, (name.clone(), "method", p.span));
                        self.f.nodes[top].ret_members.insert(k.to_string(), name.clone());
                        pending.push((top, name, v.span().start));
                    }
                    _ => {}
                }
            }
        }
        pending
    }

    fn link_factory_methods(&mut self, pending: Vec<(usize, String, u32)>) {
        for (top, name, start) in pending {
            if let Some(&i) = self.f.span_to_node.get(&start) {
                self.f.nodes[top].local_fns.insert(name, i);
            }
        }
    }

    /// A Next.js entry point (route handler or server action) as a registration on `__next`.
    fn next_entry(&mut self, verb: &str, path: &str, args: Vec<ArgDesc>, pos: u32) {
        let line = self.line(pos);
        self.f.router_vars.insert("__next".into());
        self.f.registrations.push(Registration { receiver: "__next".into(), verb: verb.to_string(), path: Some(path.to_string()), args, pos, line, req_res_inline: true, scope: None });
    }

    /// An exported name in a Next.js file: a route handler (`GET`, ...) or a server action.
    fn next_export(&mut self, exported: &str, value: Option<&Expression>, local: &str, pos: u32) {
        let entry = match &self.next {
            NextFile::AppRoute(path) if HTTP_METHODS.contains(&exported) => Some((exported.to_lowercase(), path.clone())),
            _ if self.server_actions => Some(("action".to_string(), exported.to_string())),
            _ => None,
        };
        let Some((verb, path)) = entry else { return };
        // a server action is a function, or a wrapper around one (`actionClient.action(async ...)`)
        fn wraps_fn(e: &Expression) -> bool {
            match e.get_inner_expression() {
                Expression::CallExpression(c) => c.arguments.iter().filter_map(|a| a.as_expression()).any(|a| is_fn(a) || wraps_fn(a)),
                e => is_fn(e),
            }
        }
        if verb == "action" && value.is_some_and(|e| !wraps_fn(e)) {
            return;
        }
        let label = format!("{} {path}", verb.to_uppercase());
        let args = match value {
            Some(e) if !is_fn(e) => self.arg_desc(e, &label, 0),
            _ => vec![ArgDesc::Ref(Callee::Ident(local.to_string()))],
        };
        self.next_entry(&verb, &path, args, pos);
    }

    /// The innermost enclosing function that has `name` as a parameter.
    fn param_scope(&self, name: &str) -> Option<usize> {
        self.fn_stack.iter().rev().copied().find(|&i| self.f.nodes[i].params.iter().any(|p| p == name))
    }

    /// Fastify route options: `{ onRequest, preHandler, ..., handler }` -> hooks first, then the handler.
    fn route_options(&mut self, o: &ObjectExpression, label: &str) -> Vec<ArgDesc> {
        let mut hooks = vec![];
        let mut handler = vec![];
        for p in &o.properties {
            if let ObjectPropertyKind::ObjectProperty(p) = p {
                match p.key.static_name().as_deref() {
                    Some(k) if FASTIFY_HOOKS.contains(&k) => hooks.extend(self.arg_desc(&p.value, label, 0)),
                    Some("handler") => handler.extend(self.arg_desc(&p.value, label, 0)),
                    _ => {}
                }
            }
        }
        hooks.extend(handler);
        hooks
    }

    /// An inline `require('./x')` used as a value: bind it to a synthetic local import.
    fn synth_require(&mut self, src: String) -> String {
        self.synth += 1;
        let name = format!("__require{}", self.synth);
        self.f.imports.insert(name.clone(), Import::Cjs(src));
        name
    }

    /// `module.exports.k = v`, `exports.k = v`, `Alias.k = v`, `{ k: v }` in `module.exports = {...}`:
    /// record what `k` exports. Functions are named before the walk and linked after it.
    fn export_value(&mut self, key: &str, v: &Expression, node_name: &str, owner: Span) -> Option<(String, u32)> {
        let v = v.get_inner_expression();
        if let Some(src) = require_src(v) {
            let local = self.synth_require(src);
            self.f.exports.insert(key.to_string(), local);
        } else if let Expression::Identifier(id) = v {
            self.f.exports.insert(key.to_string(), id.name.to_string());
        } else if is_fn(v) {
            self.names.insert(v.span().start, (node_name.to_string(), "function", owner));
            self.f.exports.insert(key.to_string(), node_name.to_string());
            return Some((node_name.to_string(), v.span().start));
        }
        None
    }

    fn push_call(&mut self, c: Callee) {
        if let Some(&top) = self.fn_stack.last() {
            self.f.nodes[top].calls.push(c);
        }
    }

    fn arg_desc(&mut self, e: &Expression, label: &str, depth: u8) -> Vec<ArgDesc> {
        let e = e.get_inner_expression();
        match e {
            Expression::ArrowFunctionExpression(a) => {
                self.route_cb.insert(a.span.start, label.to_string());
                vec![ArgDesc::Inline(a.span.start)]
            }
            Expression::FunctionExpression(f) => {
                self.route_cb.insert(f.span.start, label.to_string());
                vec![ArgDesc::Inline(f.span.start)]
            }
            Expression::CallExpression(_) if require_src(e).is_some() => {
                let local = self.synth_require(require_src(e).unwrap());
                vec![ArgDesc::Ref(Callee::Ident(local))]
            }
            Expression::CallExpression(c) if depth == 0 => {
                let Some(callee) = to_callee(&c.callee) else { return vec![] };
                let inner = c.arguments.iter().filter_map(|a| a.as_expression()).flat_map(|a| self.arg_desc(a, label, 1)).collect();
                vec![ArgDesc::Call(callee, inner)]
            }
            Expression::ObjectExpression(o) if depth == 0 => self.route_options(o, label),
            Expression::ArrayExpression(arr) if depth == 0 => arr
                .elements
                .iter()
                .filter_map(|el| el.as_expression())
                .flat_map(|el| self.arg_desc(el, label, 0))
                .collect(),
            _ => to_callee(e).map(ArgDesc::Ref).into_iter().collect(),
        }
    }
}

impl<'a, 's> Visit<'a> for Ex<'s> {
    fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
        let source = it.source.value.to_string();
        for s in it.specifiers.iter().flatten() {
            match s {
                ImportDeclarationSpecifier::ImportSpecifier(s) => {
                    self.f.imports.insert(s.local.name.to_string(), Import::Named(source.clone(), s.imported.name().to_string()));
                }
                ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => {
                    self.f.imports.insert(s.local.name.to_string(), Import::Default(source.clone()));
                }
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => {
                    self.f.imports.insert(s.local.name.to_string(), Import::Namespace(source.clone()));
                }
            }
        }
    }

    fn visit_export_named_declaration(&mut self, it: &ExportNamedDeclaration<'a>) {
        if self.next != NextFile::None || self.server_actions {
            match &it.declaration {
                Some(Declaration::FunctionDeclaration(f)) => {
                    if let Some(id) = &f.id {
                        let n = id.name.to_string();
                        if self.next == NextFile::Middleware && n == "middleware" {
                            self.f.next_middleware.get_or_insert_with(|| (n.clone(), vec![])).0 = n.clone();
                        }
                        self.next_export(&n, None, &n, it.span.start);
                    }
                }
                Some(Declaration::VariableDeclaration(v)) => {
                    for d in &v.declarations {
                        if let BindingPatternKind::BindingIdentifier(id) = &d.id.kind {
                            let n = id.name.to_string();
                            if self.next == NextFile::Middleware && n == "config" {
                                if let Some(Expression::ObjectExpression(o)) = d.init.as_ref().map(|e| e.get_inner_expression()) {
                                    let matchers: Vec<String> = o.properties.iter().filter_map(|p| match p {
                                        ObjectPropertyKind::ObjectProperty(p) if p.key.static_name().as_deref() == Some("matcher") => Some(match p.value.get_inner_expression() {
                                            Expression::ArrayExpression(a) => a.elements.iter().filter_map(|e| e.as_expression()).map(|e| string_value(e).unwrap_or_else(|| "(complex)".into())).collect::<Vec<_>>(),
                                            e => vec![string_value(e).unwrap_or_else(|| "(complex)".into())],
                                        }),
                                        _ => None,
                                    }).flatten().collect();
                                    self.f.next_middleware.get_or_insert_with(|| (String::new(), vec![])).1 = matchers;
                                }
                            } else if self.next == NextFile::Middleware && n == "middleware" {
                                self.f.next_middleware.get_or_insert_with(|| (n.clone(), vec![])).0 = n.clone();
                            } else {
                                let init = d.init.as_ref();
                                self.next_export(&n, init.map(|e| e.get_inner_expression()), &n, it.span.start);
                            }
                        }
                    }
                }
                None => {
                    for sp in &it.specifiers {
                        if it.source.is_none() {
                            let (local, exported) = (sp.local.name().to_string(), sp.exported.name().to_string());
                            self.next_export(&exported, None, &local, it.span.start);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(d) = &it.declaration {
            match d {
                Declaration::FunctionDeclaration(f) => {
                    if let Some(id) = &f.id {
                        self.f.exports.insert(id.name.to_string(), id.name.to_string());
                    }
                }
                Declaration::ClassDeclaration(c) => {
                    if let Some(id) = &c.id {
                        self.f.exports.insert(id.name.to_string(), id.name.to_string());
                    }
                }
                Declaration::VariableDeclaration(v) => {
                    for d in &v.declarations {
                        if let BindingPatternKind::BindingIdentifier(id) = &d.id.kind {
                            self.f.exports.insert(id.name.to_string(), id.name.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
        for s in &it.specifiers {
            let (local, exported) = (s.local.name().to_string(), s.exported.name().to_string());
            match &it.source {
                Some(src) => self.f.reexports.push((exported, src.value.to_string(), local)),
                None => {
                    self.f.exports.insert(exported, local);
                }
            }
        }
        walk::walk_export_named_declaration(self, it);
    }

    fn visit_export_all_declaration(&mut self, it: &ExportAllDeclaration<'a>) {
        if it.exported.is_none() {
            self.f.star_reexports.push(it.source.value.to_string());
        }
    }

    fn visit_export_default_declaration(&mut self, it: &ExportDefaultDeclaration<'a>) {
        if let NextFile::PagesApi(path) = self.next.clone() {
            let label = format!("ALL {path}");
            let args = match &it.declaration {
                ExportDefaultDeclarationKind::FunctionDeclaration(f) => vec![ArgDesc::Ref(Callee::Ident(f.id.as_ref().map(|i| i.name.to_string()).unwrap_or_else(|| "default".into())))],
                ExportDefaultDeclarationKind::Identifier(id) => vec![ArgDesc::Ref(Callee::Ident(id.name.to_string()))],
                ExportDefaultDeclarationKind::ArrowFunctionExpression(_) => vec![ArgDesc::Ref(Callee::Ident("default".into()))],
                other => match other.as_expression() {
                    Some(e) => self.arg_desc(e, &label, 0),
                    None => vec![],
                },
            };
            for verb in pages_methods(self.src) {
                self.next_entry(&verb, &path, args.clone(), it.span.start);
            }
        }
        match &it.declaration {
            ExportDefaultDeclarationKind::Identifier(id) => {
                self.f.exports.insert("default".into(), id.name.to_string());
            }
            ExportDefaultDeclarationKind::FunctionDeclaration(f) => {
                let n = f.id.as_ref().map(|i| i.name.to_string()).unwrap_or_else(|| "default".into());
                if f.id.is_none() {
                    self.names.insert(f.span.start, ("default".into(), "function", it.span));
                }
                self.f.exports.insert("default".into(), n);
            }
            ExportDefaultDeclarationKind::ClassDeclaration(c) => {
                let n = c.id.as_ref().map(|i| i.name.to_string()).unwrap_or_else(|| "default".into());
                self.f.exports.insert("default".into(), n);
            }
            ExportDefaultDeclarationKind::ArrowFunctionExpression(a) => {
                self.names.insert(a.span.start, ("default".into(), "function", it.span));
                self.f.exports.insert("default".into(), "default".into());
            }
            _ => {}
        }
        walk::walk_export_default_declaration(self, it);
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        let decl = if it.is_declaration() { it.id.as_ref().map(|i| i.name.to_string()) } else { None };
        let top_level = self.fn_stack.is_empty();
        let pushed = self.enter_fn(it.span, decl.clone(), &it.params, type_ref_name(&it.return_type));
        walk::walk_function(self, it, flags);
        if let Some(i) = pushed {
            self.fn_stack.pop();
            let n = self.f.nodes[i].name.clone();
            if top_level {
                self.f.top.entry(n).or_insert(i);
            } else if let (Some(&outer), Some(_)) = (self.fn_stack.last(), &decl) {
                self.f.nodes[outer].local_fns.insert(n, i);
            }
        }
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        let pushed = self.enter_fn(it.span, None, &it.params, type_ref_name(&it.return_type));
        // (log) => ({ ... }): a factory with an expression body
        let pending = match (pushed, it.expression, it.body.statements.first()) {
            (Some(_), true, Some(Statement::ExpressionStatement(e))) => match e.expression.get_inner_expression() {
                Expression::ObjectExpression(o) => self.factory_object(o),
                _ => vec![],
            },
            _ => vec![],
        };
        walk::walk_arrow_function_expression(self, it);
        self.link_factory_methods(pending);
        if pushed.is_some() {
            self.fn_stack.pop();
        }
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        let name = it.id.as_ref().map(|i| i.name.to_string()).unwrap_or_else(|| "AnonymousClass".into());
        let info = self.f.classes.entry(name.clone()).or_default();
        if let Some(Expression::Identifier(s)) = it.super_class.as_ref().map(|e| e.get_inner_expression()) {
            info.extends = Some(s.name.to_string());
        }
        for d in &it.decorators {
            if let Some((c, args)) = deco_parts(d) {
                if callee_name(&c) == "Controller" {
                    self.f.nest_controllers.push(NestController { class: name.clone(), prefix: deco_path(&args), decorators: nest_decos(&it.decorators) });
                }
            }
        }
        self.class_stack.push(name.clone());
        walk::walk_class(self, it);
        self.class_stack.pop();
        // DTOs and entities: no methods, decorated properties (`@IsEmail() email: string`).
        let data_only = it.body.body.iter().all(|e| !matches!(e, ClassElement::MethodDefinition(m) if m.kind != MethodDefinitionKind::Constructor));
        let decorated = it.body.body.iter().any(|e| matches!(e, ClassElement::PropertyDefinition(p) if !p.decorators.is_empty()));
        if data_only && decorated && self.fn_stack.is_empty() {
            let i = self.add_node(name.clone(), "class", it.span, it.span);
            self.f.classes.entry(name).or_default().node = Some(i);
        }
    }

    fn visit_method_definition(&mut self, it: &MethodDefinition<'a>) {
        let cls = self.class_stack.last().cloned().unwrap_or_default();
        let is_ctor = it.kind == MethodDefinitionKind::Constructor;
        let key = if is_ctor { Some("constructor".to_string()) } else { it.key.static_name().map(|s| s.to_string()) };
        let Some(key) = key else {
            walk::walk_method_definition(self, it);
            return;
        };
        if is_ctor {
            // constructor(private readonly users: UsersService) -> field `users: UsersService`
            for p in &it.value.params.items {
                if p.accessibility.is_some() || p.readonly {
                    if let (BindingPatternKind::BindingIdentifier(id), Some(t)) = (&p.pattern.kind, type_ref_name(&p.pattern.type_annotation)) {
                        self.f.classes.entry(cls.clone()).or_default().fields.insert(id.name.to_string(), t);
                    }
                }
            }
        }
        for d in &it.decorators {
            let Some((c, args)) = deco_parts(d) else { continue };
            let verb = callee_name(&c);
            if NEST_VERBS.contains(&verb) {
                let inputs = it
                    .value
                    .params
                    .items
                    .iter()
                    .filter(|p| p.decorators.iter().any(|d| deco_parts(d).is_some_and(|(c, _)| NEST_INPUTS.contains(&callee_name(&c)))))
                    .filter_map(|p| type_ref_name(&p.pattern.type_annotation))
                    .collect();
                self.f.nest_routes.push(NestRoute {
                    class: cls.clone(),
                    method: key.clone(),
                    verb: verb.to_lowercase(),
                    path: deco_path(&args),
                    decorators: nest_decos(&it.decorators),
                    inputs,
                    line: self.line(it.span.start),
                });
                break;
            }
        }
        self.names.insert(it.value.span.start, (format!("{cls}.{key}"), "method", it.span));
        walk::walk_method_definition(self, it);
        if let Some(&i) = self.f.span_to_node.get(&it.value.span.start) {
            let info = self.f.classes.entry(cls).or_default();
            if is_ctor {
                info.ctor = Some(i);
            } else {
                info.methods.insert(key, i);
            }
        }
    }

    fn visit_property_definition(&mut self, it: &PropertyDefinition<'a>) {
        let cls = self.class_stack.last().cloned().unwrap_or_default();
        let key = it.key.static_name().map(|s| s.to_string());
        if let Some(key) = &key {
            let t = type_ref_name(&it.type_annotation).or_else(|| it.value.as_ref().and_then(new_class_name));
            if let Some(t) = t {
                self.f.classes.entry(cls.clone()).or_default().fields.insert(key.clone(), t);
            }
            if let Some(v) = &it.value {
                if is_fn(v) {
                    self.names.insert(v.get_inner_expression().span().start, (format!("{cls}.{key}"), "method", it.span));
                }
            }
        }
        walk::walk_property_definition(self, it);
        if let (Some(key), Some(v)) = (key, &it.value) {
            if let Some(&i) = self.f.span_to_node.get(&v.get_inner_expression().span().start) {
                self.f.classes.entry(cls).or_default().methods.insert(key, i);
            }
        }
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        // CommonJS: const { a, b: c } = require('./x')
        if let (BindingPatternKind::ObjectPattern(o), Some(src)) = (&it.id.kind, it.init.as_ref().and_then(require_src)) {
            for p in &o.properties {
                if let (Some(key), BindingPatternKind::BindingIdentifier(local)) = (p.key.static_name(), &p.value.kind) {
                    self.f.imports.insert(local.name.to_string(), Import::Named(src.clone(), key.to_string()));
                }
            }
            return;
        }
        // const { setupApiRoute } = routeHelpers, where routeHelpers = require('./helpers')
        if let (BindingPatternKind::ObjectPattern(o), Some(Expression::Identifier(src_var))) = (&it.id.kind, it.init.as_ref().map(|e| e.get_inner_expression())) {
            if let Some(Import::Cjs(src) | Import::Default(src)) = self.f.imports.get(src_var.name.as_str()) {
                let src = src.clone();
                for p in &o.properties {
                    if let (Some(key), BindingPatternKind::BindingIdentifier(local)) = (p.key.static_name(), &p.value.kind) {
                        self.f.imports.insert(local.name.to_string(), Import::Named(src.clone(), key.to_string()));
                    }
                }
                return;
            }
        }
        let BindingPatternKind::BindingIdentifier(id) = &it.id.kind else {
            walk::walk_variable_declarator(self, it);
            return;
        };
        if let Some(init) = &it.init {
            // const x = require('./a'); const y = require('./a').y; const Users = module.exports
            if let Some(src) = require_src(init) {
                self.f.imports.insert(id.name.to_string(), Import::Cjs(src));
                return;
            }
            if let Expression::StaticMemberExpression(m) = init.get_inner_expression() {
                if let Some(src) = require_src(&m.object) {
                    self.f.imports.insert(id.name.to_string(), Import::Named(src, m.property.name.to_string()));
                    return;
                }
            }
            if is_module_exports(init) {
                self.exports_alias.insert(id.name.to_string());
                return;
            }
        }
        let name = id.name.to_string();
        let module_level = self.fn_stack.is_empty();
        if it.init.as_ref().is_some_and(creates_router) || type_ref_name(&it.id.type_annotation).is_some_and(|t| is_router_type(&t)) {
            self.f.router_vars.insert(name.clone());
            if let Some(p) = it.init.as_ref().and_then(router_prefix) {
                self.f.router_prefixes.insert(name.clone(), p);
            }
        }
        let ty = type_ref_name(&it.id.type_annotation).or_else(|| it.init.as_ref().and_then(new_class_name));
        if let Some(t) = ty {
            match self.fn_stack.last() {
                Some(&top) => {
                    self.f.nodes[top].local_types.insert(name.clone(), t);
                }
                None => {
                    self.f.var_types.insert(name.clone(), t);
                }
            }
        }

        if let Some(c) = it.init.as_ref().filter(|_| !it.id.type_annotation.is_some()).and_then(|e| match unwrap_await(e) {
            Expression::CallExpression(_) => result_callee(e),
            _ => None,
        }) {
            match self.fn_stack.last() {
                Some(&top) => {
                    self.f.nodes[top].local_init_calls.insert(name.clone(), c);
                }
                None => {
                    self.f.var_init_calls.insert(name.clone(), c);
                }
            }
        }

        let mut object_node = None;
        let mut member_spans = vec![];
        match it.init.as_ref().map(|e| e.get_inner_expression()) {
            Some(init) if is_fn(init) => {
                self.names.insert(init.span().start, (name.clone(), "function", it.span));
            }
            Some(Expression::ObjectExpression(obj)) => {
                // { profile: require('./profile') }: `name.profile` is that module
                for p in &obj.properties {
                    if let ObjectPropertyKind::ObjectProperty(p) = p {
                        if let (Some(k), Some(src)) = (p.key.static_name(), require_src(&p.value)) {
                            self.f.imports.insert(format!("{name}.{k}"), Import::Cjs(src));
                        }
                    }
                }
                let fn_props: Vec<(String, u32, Span)> = obj
                    .properties
                    .iter()
                    .filter_map(|p| match p {
                        ObjectPropertyKind::ObjectProperty(p) if is_fn(&p.value) => {
                            p.key.static_name().map(|k| (k.to_string(), p.value.get_inner_expression().span().start, p.span))
                        }
                        _ => None,
                    })
                    .collect();
                if !fn_props.is_empty() {
                    let i = self.add_node(name.clone(), "object", it.span, it.span);
                    object_node = Some(i);
                    for (k, start, span) in fn_props {
                        self.names.insert(start, (format!("{name}.{k}"), "method", span));
                        member_spans.push((k, start));
                    }
                }
            }
            _ => {}
        }

        walk::walk_variable_declarator(self, it);

        if !module_level {
            if let (Some(&outer), Some(init)) = (self.fn_stack.last(), &it.init) {
                if let Some(&i) = self.f.span_to_node.get(&init.get_inner_expression().span().start) {
                    self.f.nodes[outer].local_fns.insert(name.clone(), i);
                }
            }
        }
        if module_level {
            if let Some(init) = &it.init {
                if let Some(&i) = self.f.span_to_node.get(&init.get_inner_expression().span().start) {
                    self.f.top.insert(name.clone(), i);
                }
            }
            if let Some(o) = object_node {
                self.f.top.insert(name.clone(), o);
            }
            if !self.f.top.contains_key(&name) {
                self.f.module_vars.insert(name.clone());
            }
        }
        if let Some(o) = object_node {
            for (k, start) in member_spans {
                if let Some(&m) = self.f.span_to_node.get(&start) {
                    self.f.nodes[o].members.push(m);
                    self.f.top.insert(format!("{name}.{k}"), m);
                }
            }
        }
    }

    fn visit_return_statement(&mut self, it: &ReturnStatement<'a>) {
        let pending = match it.argument.as_ref().map(|e| e.get_inner_expression()) {
            Some(Expression::ObjectExpression(o)) => self.factory_object(o),
            _ => vec![],
        };
        walk::walk_return_statement(self, it);
        self.link_factory_methods(pending);
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        let mut pending: Vec<(String, u32)> = vec![];
        if let AssignmentTarget::StaticMemberExpression(m) = &it.left {
            let key = m.property.name.to_string();
            let obj = m.object.get_inner_expression();
            let rhs = it.right.get_inner_expression();
            if is_module_exports(&m.object) && !matches!(obj, Expression::Identifier(_)) || matches!(obj, Expression::Identifier(id) if id.name == "exports") {
                // module.exports.k = v / exports.k = v
                pending.extend(self.export_value(&key, rhs, &key, it.span));
            } else if key == "exports" && matches!(obj, Expression::Identifier(id) if id.name == "module") {
                // module.exports = v
                match rhs {
                    Expression::ObjectExpression(o) => {
                        for p in &o.properties {
                            if let ObjectPropertyKind::ObjectProperty(p) = p {
                                if let Some(k) = p.key.static_name() {
                                    pending.extend(self.export_value(&k, &p.value, &k, p.span));
                                }
                            }
                        }
                    }
                    Expression::NewExpression(_) => {
                        if let Some(t) = new_class_name(rhs) {
                            self.f.var_types.insert("__module_exports".into(), t);
                            self.f.exports.insert("default".into(), "__module_exports".into());
                        }
                    }
                    Expression::ClassExpression(c) => {
                        let n = c.id.as_ref().map(|i| i.name.to_string()).unwrap_or_else(|| "AnonymousClass".into());
                        self.f.exports.insert("default".into(), n);
                    }
                    _ => {
                        if let Some(src) = require_src(rhs) {
                            self.f.star_reexports.push(src.clone());
                            self.f.reexports.push(("default".into(), src, "default".into()));
                        } else {
                            pending.extend(self.export_value("default", rhs, "default", it.span));
                        }
                    }
                }
            } else if let (Expression::Identifier(o), true) = (obj, is_fn(rhs)) {
                // Users.x = async (req, res) => ...: a named function, exported via an alias of
                // module.exports or a mixin parameter.
                let name = format!("{}.{key}", o.name);
                self.names.insert(rhs.span().start, (name.clone(), "function", it.span));
                pending.push((name.clone(), rhs.span().start));
                if self.exports_alias.contains(o.name.as_str()) || (!self.fn_stack.is_empty() && self.top_params.contains(o.name.as_str())) {
                    self.f.exports.insert(key, name);
                }
            } else if let Expression::Identifier(o) = obj {
                if self.exports_alias.contains(o.name.as_str()) {
                    pending.extend(self.export_value(&key, rhs, &format!("{}.{key}", o.name), it.span));
                }
            }
        }
        walk::walk_assignment_expression(self, it);
        for (name, start) in pending {
            if let Some(&i) = self.f.span_to_node.get(&start) {
                self.f.top.entry(name).or_insert(i);
            }
        }
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        // require('./data')(User) with `User = module.exports`: data.js adds members to this module.
        if let (Some(src), Some(Expression::Identifier(arg))) = (require_src(&it.callee), it.arguments.first().and_then(|a| a.as_expression()).map(|e| e.get_inner_expression())) {
            if self.exports_alias.contains(arg.name.as_str()) {
                self.f.star_reexports.push(src);
            }
        }
        if let Some(c) = to_callee(&it.callee) {
            self.push_call(c);
        }
        for a in &it.arguments {
            if let Some(e) = a.as_expression() {
                if matches!(e.get_inner_expression(), Expression::Identifier(_) | Expression::StaticMemberExpression(_)) {
                    if let Some(c) = to_callee(e) {
                        self.push_call(c);
                    }
                }
            }
        }

        // A route helper: inside a function, `recv.get(name, ...)` / `recv[verb](name, ...)` with a
        // path that isn't a literal.
        if let Some(&top) = self.fn_stack.last() {
            let (recv, verb) = match it.callee.get_inner_expression() {
                Expression::StaticMemberExpression(m) if REGISTRARS.contains(&m.property.name.as_str()) && m.property.name != "use" => (Some(&m.object), m.property.name.to_string()),
                Expression::ComputedMemberExpression(m) if !matches!(m.expression.get_inner_expression(), Expression::StringLiteral(_) | Expression::NumericLiteral(_)) => (Some(&m.object), String::new()),
                _ => (None, String::new()),
            };
            let first = it.arguments.first().and_then(|a| a.as_expression()).map(|e| e.get_inner_expression());
            let dynamic_path = matches!(first, Some(Expression::Identifier(_) | Expression::TemplateLiteral(_))) && first.and_then(string_value).is_none();
            if let (Some(r), true, true) = (recv, dynamic_path, it.arguments.len() >= 2) {
                if matches!(r.get_inner_expression(), Expression::Identifier(_)) {
                    let outer = self.fn_stack.first().copied().unwrap_or(top);
                    for n in [top, outer] {
                        let e = self.f.route_helpers.entry(n).or_insert_with(|| verb.clone());
                        if *e != verb {
                            e.clear();
                        }
                    }
                }
            }
        }

        // Maybe a call to a route helper: `setupPageRoute(app, '/login', [mw], controllers.login)`.
        // Kept only if the callee turns out to be one (checked when linking).
        if let (Some(callee), Some(Expression::Identifier(recv))) = (to_callee(&it.callee), it.arguments.first().and_then(|a| a.as_expression()).map(|e| e.get_inner_expression())) {
            let exprs: Vec<&Expression> = it.arguments.iter().filter_map(|a| a.as_expression()).collect();
            if let Some(pi) = exprs.iter().take(4).position(|e| string_value(e.get_inner_expression()).is_some_and(|p| p.starts_with('/'))) {
                let path = string_value(exprs[pi].get_inner_expression());
                let verb = exprs[..pi].iter().filter_map(|e| string_value(e.get_inner_expression())).find(|v| REGISTRARS.contains(&v.to_lowercase().as_str())).map(|v| v.to_lowercase()).unwrap_or_default();
                let label = format!("{} {}", if verb.is_empty() { "GET" } else { &verb }, path.clone().unwrap_or_default()).to_uppercase();
                let rest = &exprs[pi + 1..];
                if !rest.is_empty() {
                    let req_res_inline = rest.iter().any(|e| has_req_res(e));
                    let args = rest.iter().flat_map(|e| self.arg_desc(e, &label, 0)).collect();
                    let line = self.line(it.span.start);
                    let scope = self.param_scope(recv.name.as_str());
                    self.f.helper_calls.push((callee, Registration { receiver: recv.name.to_string(), verb, path, args, pos: it.span.start, line, req_res_inline, scope }));
                }
            }
        }

        // Express-style registration: recv.get('/path', ...handlers) / recv.use(...)
        if let Expression::StaticMemberExpression(m) = it.callee.get_inner_expression() {
            let verb = m.property.name.as_str();
            if verb == "setGlobalPrefix" {
                self.f.global_prefix = it.arguments.first().and_then(|a| a.as_expression()).and_then(string_value);
            }
            if let Expression::Identifier(recv) = m.object.get_inner_expression() {
                let scope = self.param_scope(recv.name.as_str());
                let args: Vec<&Expression> = it.arguments.iter().filter_map(|a| a.as_expression()).collect();
                let line = self.line(it.span.start);
                match (verb, args.first().map(|e| e.get_inner_expression())) {
                    // server.route({ method: 'GET', url: '/x', onRequest, handler }) (Fastify; hapi uses `path`)
                    ("route", Some(Expression::ObjectExpression(o))) => {
                        let prop = |k: &str| o.properties.iter().find_map(|p| match p {
                            ObjectPropertyKind::ObjectProperty(p) if p.key.static_name().as_deref() == Some(k) => Some(p.value.get_inner_expression()),
                            _ => None,
                        });
                        let path = prop("url").or_else(|| prop("path")).and_then(string_value).filter(|p| p.starts_with('/'));
                        let methods: Vec<String> = match prop("method") {
                            Some(Expression::ArrayExpression(a)) => a.elements.iter().filter_map(|e| e.as_expression()).filter_map(string_value).collect(),
                            Some(e) => string_value(e).into_iter().collect(),
                            None => vec![],
                        };
                        if let (Some(path), false) = (path, methods.is_empty()) {
                            for m in methods {
                                let verb = m.to_lowercase();
                                let label = format!("{} {path}", verb.to_uppercase());
                                let args = self.route_options(o, &label);
                                self.f.registrations.push(Registration { receiver: recv.name.to_string(), verb, path: Some(path.clone()), args, pos: it.span.start, line, req_res_inline: true, scope });
                            }
                        }
                    }
                    // Hono: app.route('/api', sub) mounts `sub` like Express's app.use('/api', sub)
                    ("route", Some(e)) if string_value(e).is_some_and(|p| p.starts_with('/')) && args.len() == 2 => {
                        let args_d: Vec<ArgDesc> = to_callee(args[1]).map(ArgDesc::Ref).into_iter().collect();
                        self.f.registrations.push(Registration { receiver: recv.name.to_string(), verb: "use".into(), path: string_value(e), args: args_d, pos: it.span.start, line, req_res_inline: false, scope });
                    }
                    // server.register(plugin, { prefix: '/v1' })
                    ("register", Some(_)) => {
                        let prefix = args.get(1).and_then(|o| match o.get_inner_expression() {
                            Expression::ObjectExpression(o) => o.properties.iter().find_map(|p| match p {
                                ObjectPropertyKind::ObjectProperty(p) if p.key.static_name().as_deref() == Some("prefix") => string_value(p.value.get_inner_expression()),
                                _ => None,
                            }),
                            _ => None,
                        });
                        let target = match args[0].get_inner_expression() {
                            // an inline plugin becomes its own node, so its routes can take the prefix
                            Expression::ArrowFunctionExpression(a) => {
                                self.route_cb.insert(a.span.start, "plugin".into());
                                Some(ArgDesc::Inline(a.span.start))
                            }
                            Expression::FunctionExpression(f) => {
                                self.route_cb.insert(f.span.start, "plugin".into());
                                Some(ArgDesc::Inline(f.span.start))
                            }
                            e => to_callee(e).map(ArgDesc::Ref),
                        };
                        if let Some(target) = target {
                            self.f.mounts.push(Mount { receiver: recv.name.to_string(), scope, target, prefix });
                        }
                    }
                    // server.addHook('onRequest', fn): middleware for the plugin's routes
                    ("addHook", Some(e)) if string_value(e).is_some_and(|h| FASTIFY_HOOKS.contains(&h.as_str())) => {
                        let rest: Vec<ArgDesc> = args[1..].iter().flat_map(|e| self.arg_desc(e, "hook", 0)).collect();
                        self.f.registrations.push(Registration { receiver: recv.name.to_string(), verb: "use".into(), path: None, args: rest, pos: it.span.start, line, req_res_inline: false, scope });
                    }
                    // server.decorate("services", { project: projectService })
                    ("decorate", Some(e)) => {
                        if let (Some(name), Some(Expression::ObjectExpression(o))) = (string_value(e), args.get(1).map(|e| e.get_inner_expression())) {
                            for p in &o.properties {
                                if let ObjectPropertyKind::ObjectProperty(p) = p {
                                    if let (Some(k), Expression::Identifier(v)) = (p.key.static_name(), p.value.get_inner_expression()) {
                                        self.f.decorations.push((name.clone(), k.to_string(), v.name.to_string(), self.fn_stack.last().copied()));
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if let (true, Expression::Identifier(recv)) = (REGISTRARS.contains(&verb), m.object.get_inner_expression()) {
                let first = it.arguments.first().and_then(|a| a.as_expression()).and_then(string_value);
                let ok = verb == "use" || first.as_deref().is_some_and(|p| p.starts_with('/'));
                if ok {
                    let label = format!("{} {}", verb.to_uppercase(), first.clone().unwrap_or_default()).trim().to_string();
                    let rest: Vec<&Expression> = it.arguments.iter().filter_map(|a| a.as_expression()).skip(usize::from(first.is_some())).collect();
                    let req_res_inline = rest.iter().any(|e| has_req_res(e));
                    let args = rest.into_iter().flat_map(|e| self.arg_desc(e, &label, 0)).collect();
                    let line = self.line(it.span.start);
                    let scope = self.param_scope(recv.name.as_str());
                    self.f.registrations.push(Registration { receiver: recv.name.to_string(), verb: verb.to_string(), path: first, args, pos: it.span.start, line, req_res_inline, scope });
                }
            }
        }
        walk::walk_call_expression(self, it);
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        if let Expression::Identifier(id) = it.callee.get_inner_expression() {
            self.push_call(Callee::New(id.name.to_string()));
        }
        walk::walk_new_expression(self, it);
    }
}

pub fn extract_file(rel: &str, src: &str) -> FileFacts {
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(rel).unwrap_or_else(|_| SourceType::ts());
    let ret = Parser::new(&allocator, src, source_type).parse();
    let mut line_starts = vec![0u32];
    for (i, b) in src.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(i as u32 + 1);
        }
    }
    let mut ex = Ex {
        src,
        line_starts,
        f: FileFacts { rel: rel.to_string(), text_len: src.len(), parse_errors: ret.errors.len(), ..Default::default() },
        fn_stack: vec![],
        class_stack: vec![],
        names: HashMap::new(),
        route_cb: HashMap::new(),
        exports_alias: HashSet::new(),
        next: next_file(rel),
        server_actions: ret.program.directives.iter().any(|d| d.directive == "use server"),
        top_params: HashSet::new(),
        synth: 0,
    };
    ex.visit_program(&ret.program);
    ex.f
}
