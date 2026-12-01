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
}

#[derive(Clone, Debug)]
pub enum ArgDesc {
    /// Inline function, by its span start.
    Inline(u32),
    Ref(Callee),
    /// Wrapper/factory call: asyncHandler(fn), validateBody(Schema)
    Call(Callee, Vec<ArgDesc>),
}

#[derive(Debug)]
pub struct Registration {
    pub receiver: String,
    pub verb: String,
    pub path: Option<String>,
    pub args: Vec<ArgDesc>,
    pub pos: u32,
    pub line: u32,
}

pub enum Import {
    Named(String, String), // source, imported
    Default(String),
    Namespace(String),
}

#[derive(Default)]
pub struct ClassInfo {
    pub methods: HashMap<String, usize>,
    pub fields: HashMap<String, String>,
    pub ctor: Option<usize>,
    pub extends: Option<String>,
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
    /// Full text, for BM25 file terms.
    pub text_len: usize,
    pub parse_errors: usize,
}

const REGISTRARS: &[&str] = &["get", "post", "put", "patch", "delete", "all", "options", "head", "use"];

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
                other => result_callee(other).map(|inner| Callee::CallMember(Box::new(inner), prop.to_string())),
            }
        }
        _ => None,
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
            parent: self.fn_stack.last().copied(),
        };
        self.f.nodes.push(node);
        self.f.nodes.len() - 1
    }

    /// Decide whether a function becomes a node; returns its index if so.
    fn enter_fn(&mut self, span: Span, decl_name: Option<String>, params: &FormalParameters, ret: Option<String>) -> Option<usize> {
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
                    if let Some(t) = type_ref_name(&p.pattern.type_annotation) {
                        self.f.nodes[i].local_types.insert(id.name.to_string(), t);
                    }
                }
            }
            self.fn_stack.push(i);
        }
        idx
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
            Expression::CallExpression(c) if depth == 0 => {
                let Some(callee) = to_callee(&c.callee) else { return vec![] };
                let inner = c.arguments.iter().filter_map(|a| a.as_expression()).flat_map(|a| self.arg_desc(a, label, 1)).collect();
                vec![ArgDesc::Call(callee, inner)]
            }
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
        walk::walk_arrow_function_expression(self, it);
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
        self.class_stack.push(name);
        walk::walk_class(self, it);
        self.class_stack.pop();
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
        let BindingPatternKind::BindingIdentifier(id) = &it.id.kind else {
            walk::walk_variable_declarator(self, it);
            return;
        };
        let name = id.name.to_string();
        let module_level = self.fn_stack.is_empty();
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

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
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

        // Express-style registration: recv.get('/path', ...handlers) / recv.use(...)
        if let Expression::StaticMemberExpression(m) = it.callee.get_inner_expression() {
            let verb = m.property.name.as_str();
            if let (true, Expression::Identifier(recv)) = (REGISTRARS.contains(&verb), m.object.get_inner_expression()) {
                let first = it.arguments.first().and_then(|a| a.as_expression()).and_then(string_value);
                let ok = verb == "use" || first.as_deref().is_some_and(|p| p.starts_with('/'));
                if ok {
                    let label = format!("{} {}", verb.to_uppercase(), first.clone().unwrap_or_default()).trim().to_string();
                    let rest: Vec<&Expression> = it.arguments.iter().filter_map(|a| a.as_expression()).skip(usize::from(first.is_some())).collect();
                    let args = rest.into_iter().flat_map(|e| self.arg_desc(e, &label, 0)).collect();
                    let line = self.line(it.span.start);
                    self.f.registrations.push(Registration { receiver: recv.name.to_string(), verb: verb.to_string(), path: first, args, pos: it.span.start, line });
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
    };
    ex.visit_program(&ret.program);
    ex.f
}
