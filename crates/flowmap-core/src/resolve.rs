//! Cross-file linking, Express routes, flow tracing and JSON output in the same
//! format (FeatureIndex v2) that `flowmap find` reads.

use crate::extract::{ArgDesc, Callee, Deco, FileFacts, Import};
use crate::text::{doc_terms, terms};
use regex::Regex;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sym {
    Node(usize),
    Class(usize, usize), // file, index into class names (we key by name below)
    Instance(usize, usize),
    Var(usize, usize),
    Namespace(usize),
    /// What a factory returns: `return { getProjects, ... }` (node gid).
    Returned(usize),
}

pub struct Linker<'f> {
    files: &'f [FileFacts],
    by_path: HashMap<String, usize>,
    offsets: Vec<usize>,
    /// interned names so Sym can stay Copy
    names: Vec<String>,
    name_ids: HashMap<String, usize>,
    /// guards recursion through call_type <-> resolve_callee
    call_depth: u8,
    /// Learned non-relative import prefixes (tsconfig `paths`/`baseUrl`): prefix -> replacement.
    aliases: Vec<(String, String)>,
    /// Resolved `server.decorate` entries: (name, key) -> symbol
    decoration_cache: HashMap<(String, String), Option<Sym>>,
    /// (importing file, specifier) -> file
    module_cache: Vec<HashMap<String, Option<usize>>>,
    /// (file, exported name) -> symbol; barrels (`export * from`) make this the hot path
    export_cache: Vec<HashMap<String, Option<Sym>>>,
    /// For `module_named`: file stem -> files, built on first use.
    module_names: Option<HashMap<String, Vec<usize>>>,
    /// `server.decorate("services", { project: projectService })`: (name, key) -> (file, value, enclosing node)
    decorations: HashMap<(String, String), (usize, String, Option<usize>)>,
}

const EXTS: &[&str] = &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"];

fn normalize_path(p: &Path) -> String {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out.to_string_lossy().to_string()
}

impl<'f> Linker<'f> {
    pub fn new(files: &'f [FileFacts]) -> Self {
        let mut offsets = vec![];
        let mut total = 0;
        for f in files {
            offsets.push(total);
            total += f.nodes.len();
        }
        let by_path = files.iter().enumerate().map(|(i, f)| (f.rel.clone(), i)).collect();
        let mut lk = Linker { files, by_path, offsets, names: vec![], name_ids: HashMap::new(), call_depth: 0, aliases: vec![], module_names: None, module_cache: vec![HashMap::new(); files.len()], decoration_cache: HashMap::new(), export_cache: vec![HashMap::new(); files.len()], decorations: HashMap::new() };
        for (fi, f) in files.iter().enumerate() {
            for (name, key, value, ctx) in &f.decorations {
                lk.decorations.entry((name.clone(), key.clone())).or_insert((fi, value.clone(), *ctx));
            }
        }
        lk.aliases = lk.learn_aliases();
        lk
    }

    /// `src/services/x` (baseUrl) and `@app/api/services/x` (paths) style imports. The
    /// tsconfig may sit outside the indexed folder, so learn them from the imports: a
    /// prefix of one or two segments is an alias when at least 3 distinct specifiers use
    /// it and most of them name a file in the index once the prefix is swapped for
    /// `` or `src/`. A package such as `@nestjs/common` fails that test.
    fn learn_aliases(&self) -> Vec<(String, String)> {
        let mut specs: HashSet<&str> = HashSet::new();
        for f in self.files {
            let imported = f.imports.values().map(|i| match i {
                Import::Named(s, _) | Import::Default(s) | Import::Namespace(s) | Import::Cjs(s) => s.as_str(),
            });
            specs.extend(imported.chain(f.reexports.iter().map(|r| r.1.as_str())).chain(f.star_reexports.iter().map(|s| s.as_str())).filter(|s| !s.starts_with('.')));
        }
        let mut by_prefix: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for s in &specs {
            let segs: Vec<&str> = s.split('/').collect();
            for k in 1..=2.min(segs.len() - 1) {
                by_prefix.entry(format!("{}/", segs[..k].join("/"))).or_default().push(s);
            }
        }
        let mut out = vec![];
        for (prefix, list) in by_prefix {
            if list.len() < 3 {
                continue;
            }
            let best = ["", "src/"]
                .iter()
                .map(|r| (r, list.iter().filter(|s| self.lookup(&format!("{r}{}", &s[prefix.len()..])).is_some()).count()))
                .max_by_key(|(_, n)| *n);
            if let Some((r, n)) = best {
                if n * 10 >= list.len() * 6 {
                    out.push((prefix, r.to_string()));
                }
            }
        }
        out.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        out
    }

    /// A module path without extension (or with a .js one) -> file index.
    fn lookup(&self, base: &str) -> Option<usize> {
        static JS_EXT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let stripped = JS_EXT.get_or_init(|| Regex::new(r"\.(m|c)?js$").unwrap()).replace(base, "").to_string();
        if let Some(&i) = self.by_path.get(base) {
            return Some(i);
        }
        EXTS.iter().find_map(|e| self.by_path.get(&format!("{stripped}.{e}")).copied()).or_else(|| EXTS.iter().find_map(|e| self.by_path.get(&format!("{stripped}/index.{e}")).copied()))
    }

    fn intern(&mut self, s: &str) -> usize {
        if let Some(&i) = self.name_ids.get(s) {
            return i;
        }
        self.names.push(s.to_string());
        self.name_ids.insert(s.to_string(), self.names.len() - 1);
        self.names.len() - 1
    }

    pub fn gid(&self, file: usize, local: usize) -> usize {
        self.offsets[file] + local
    }

    fn resolve_module(&mut self, from: usize, spec: &str) -> Option<usize> {
        if let Some(&hit) = self.module_cache[from].get(spec) {
            return hit;
        }
        let hit = self.resolve_module_uncached(from, spec);
        self.module_cache[from].insert(spec.to_string(), hit);
        hit
    }

    fn resolve_module_uncached(&self, from: usize, spec: &str) -> Option<usize> {
        if !spec.starts_with('.') {
            // an alias, or a package import (outside the index)
            let (prefix, repl) = self.aliases.iter().find(|(p, _)| spec.starts_with(p.as_str()))?;
            return self.lookup(&format!("{repl}{}", &spec[prefix.len()..]));
        }
        let dir = Path::new(&self.files[from].rel).parent().unwrap_or(Path::new(""));
        self.lookup(&normalize_path(&dir.join(spec)))
    }

    fn resolve_export(&mut self, file: usize, name: &str, depth: u8) -> Option<Sym> {
        if depth > 8 {
            return None;
        }
        if let Some(&hit) = self.export_cache[file].get(name) {
            return hit;
        }
        let hit = self.resolve_export_uncached(file, name, depth);
        // a miss deep in a chain may only be the depth limit: cache misses from the top only
        if hit.is_some() || depth == 0 {
            self.export_cache[file].insert(name.to_string(), hit);
        }
        hit
    }

    fn resolve_export_uncached(&mut self, file: usize, name: &str, depth: u8) -> Option<Sym> {
        let f = &self.files[file];
        if let Some(local) = f.exports.get(name).cloned() {
            if let Some(s) = self.resolve_local(file, &local, depth + 1) {
                return Some(s);
            }
        }
        for (exported, src, imported) in f.reexports.clone() {
            if exported == name {
                if let Some(t) = self.resolve_module(file, &src) {
                    return self.resolve_export(t, &imported, depth + 1);
                }
            }
        }
        for src in f.star_reexports.clone() {
            if let Some(t) = self.resolve_module(file, &src) {
                if let Some(s) = self.resolve_export(t, name, depth + 1) {
                    return Some(s);
                }
            }
        }
        // Files without explicit exports for this name (e.g. CommonJS): fall back to top-level.
        if f.exports.is_empty() && f.reexports.is_empty() {
            return self.resolve_local(file, name, depth + 1);
        }
        None
    }

    fn resolve_local(&mut self, file: usize, name: &str, depth: u8) -> Option<Sym> {
        if depth > 8 {
            return None;
        }
        let f = &self.files[file];
        if let Some(&i) = f.top.get(name) {
            return Some(Sym::Node(self.gid(file, i)));
        }
        if f.classes.contains_key(name) {
            let n = self.intern(name);
            return Some(Sym::Class(file, n));
        }
        if let Some(t) = f.var_types.get(name).cloned() {
            if let Some(Sym::Class(cf, cn)) = self.resolve_type(file, &t, depth + 1) {
                return Some(Sym::Instance(cf, cn));
            }
        }
        if let Some(c) = f.var_init_calls.get(name).cloned() {
            if let Some(Sym::Class(cf, cn)) = self.call_type(file, None, &c) {
                return Some(Sym::Instance(cf, cn));
            }
        }
        if f.module_vars.contains(name) {
            let n = self.intern(name);
            return Some(Sym::Var(file, n));
        }
        match f.imports.get(name) {
            Some(Import::Named(src, imported)) => {
                let (src, imported) = (src.clone(), imported.clone());
                let t = self.resolve_module(file, &src)?;
                self.resolve_export(t, &imported, depth + 1)
            }
            Some(Import::Default(src)) => {
                let src = src.clone();
                let t = self.resolve_module(file, &src)?;
                self.resolve_export(t, "default", depth + 1)
            }
            Some(Import::Cjs(src)) => {
                let src = src.clone();
                let t = self.resolve_module(file, &src)?;
                self.cjs_module(t, depth + 1)
            }
            Some(Import::Namespace(src)) => {
                let src = src.clone();
                self.resolve_module(file, &src).map(Sym::Namespace)
            }
            None => None,
        }
    }

    fn resolve_type(&mut self, file: usize, ty: &str, depth: u8) -> Option<Sym> {
        match self.resolve_local(file, ty, depth)? {
            s @ Sym::Class(..) => Some(s),
            _ => None,
        }
    }

    fn class_method(&mut self, file: usize, cls: &str, m: &str, depth: u8) -> Option<usize> {
        if depth > 6 {
            return None;
        }
        let info = self.files[file].classes.get(cls)?;
        if m == "constructor" {
            return info.ctor.map(|i| self.gid(file, i));
        }
        if let Some(&i) = info.methods.get(m) {
            return Some(self.gid(file, i));
        }
        let ext = info.extends.clone()?;
        if let Some(Sym::Class(cf, cn)) = self.resolve_type(file, &ext, 0) {
            let cname = self.names[cn].clone();
            return self.class_method(cf, &cname, m, depth + 1);
        }
        None
    }

    fn method_of(&mut self, sym: Sym, m: &str) -> Option<usize> {
        match sym {
            Sym::Class(cf, cn) | Sym::Instance(cf, cn) => {
                let cname = self.names[cn].clone();
                self.class_method(cf, &cname, m, 0)
            }
            Sym::Namespace(t) => match self.resolve_export(t, m, 0)? {
                Sym::Node(i) => Some(i),
                _ => None,
            },
            Sym::Node(g) => {
                // object literal: Obj.m
                let (file, local) = self.locate(g);
                let obj = self.files[file].nodes[local].name.clone();
                self.files[file].top.get(&format!("{obj}.{m}")).map(|&i| self.gid(file, i))
            }
            Sym::Returned(g) => {
                let (f, l) = self.locate(g);
                let n = &self.files[f].nodes[l];
                let local = n.ret_members.get(m)?.clone();
                if let Some(&i) = n.local_fns.get(&local) {
                    return Some(self.gid(f, i));
                }
                match self.resolve_local(f, &local, 1)? {
                    Sym::Node(i) => Some(i),
                    _ => None,
                }
            }
            Sym::Var(f, v) => {
                // const helpers = {}; helpers.m = function () {}
                let key = format!("{}.{m}", self.names[v]);
                self.files[f].top.get(&key).map(|&i| self.gid(f, i))
            }
        }
    }

    /// What `require(t)` evaluates to: `module.exports = X` -> X, otherwise the module's exports.
    fn cjs_module(&mut self, t: usize, depth: u8) -> Option<Sym> {
        let tf = &self.files[t];
        if tf.exports.contains_key("default") || tf.reexports.iter().any(|r| r.0 == "default") {
            self.resolve_export(t, "default", depth)
        } else {
            Some(Sym::Namespace(t))
        }
    }

    /// Modules handed around as parameters (`function (app, middleware, controllers)`): when a
    /// name resolves to nothing else, the one module named after it (`controllers/index.js`,
    /// `controllers.js`), if exactly one.
    fn module_named(&mut self, name: &str) -> Option<Sym> {
        if self.module_names.is_none() {
            // built once: file stem (or folder of an index file) -> files
            static R: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
            let re = R.get_or_init(|| Regex::new(r"(?:^|/)([A-Za-z_$][\w$-]*)(?:/index)?\.(?:ts|tsx|mts|cts|js|jsx|mjs|cjs)$").unwrap());
            let mut m: HashMap<String, Vec<usize>> = HashMap::new();
            for (i, f) in self.files.iter().enumerate() {
                if crate::query::is_test_file(&f.rel) {
                    continue;
                }
                if let Some(c) = re.captures(&f.rel) {
                    m.entry(c[1].to_string()).or_default().push(i);
                }
            }
            self.module_names = Some(m);
        }
        let hits = self.module_names.as_ref().unwrap().get(name)?;
        let t = (hits.len() == 1).then(|| hits[0])?;
        self.cjs_module(t, 0)
    }

    /// A variable's value seen from inside a function: `const x = f()` there (or in an
    /// enclosing function) evaluates to f's result; otherwise whatever the name resolves to.
    fn value_sym(&mut self, file: usize, ctx: Option<usize>, name: &str) -> Option<Sym> {
        let mut cur = ctx;
        while let Some(l) = cur {
            let n = &self.files[file].nodes[l];
            if let Some(ic) = n.local_init_calls.get(name).cloned() {
                return self.call_type(file, Some(l), &ic);
            }
            if let Some(&i) = n.local_fns.get(name) {
                return Some(Sym::Node(self.gid(file, i)));
            }
            cur = n.parent;
        }
        self.resolve_local(file, name, 0)
    }

    /// `a.b` where `a` is a module: its export `b` (`api.users` with `users: require('./users')`).
    fn member_sym(&mut self, s: Sym, p: &str) -> Option<Sym> {
        match s {
            Sym::Namespace(t) => self.resolve_export(t, p, 0),
            // const accounts = { profile: require('./profile') } (a plain or a function-holding object)
            Sym::Var(f, v) => {
                let key = format!("{}.{p}", self.names[v]);
                self.resolve_local(f, &key, 1)
            }
            Sym::Node(g) => {
                let (f, l) = self.locate(g);
                let key = format!("{}.{p}", self.files[f].nodes[l].name);
                self.resolve_local(f, &key, 1)
            }
            _ => None,
        }
    }

    pub fn locate(&self, g: usize) -> (usize, usize) {
        let file = match self.offsets.binary_search(&g) {
            Ok(mut i) => {
                // skip empty files sharing the same offset
                while i + 1 < self.offsets.len() && self.offsets[i + 1] == g && self.files[i].nodes.is_empty() {
                    i += 1;
                }
                i
            }
            Err(i) => i - 1,
        };
        (file, g - self.offsets[file])
    }

    /// Resolve a callee in the context of a node (for `this` and local variable types).
    pub fn resolve_callee(&mut self, file: usize, ctx: Option<usize>, c: &Callee) -> Option<usize> {
        // Locals of this function and every enclosing one (inner scopes win), looked up in
        // place: copying them per call site is quadratic in very large functions.
        let files = self.files;
        let mut chain = vec![];
        let mut cur = ctx;
        while let (Some(l), true) = (cur, chain.len() < 12) {
            chain.push(l);
            cur = files[file].nodes[l].parent;
        }
        let nodes = &files[file].nodes;
        let class = chain.iter().find_map(|&l| nodes[l].class.clone());
        let local_type = |n: &str| chain.iter().find_map(|&l| nodes[l].local_types.get(n)).cloned();
        let init_call = |n: &str| chain.iter().find_map(|&l| nodes[l].local_init_calls.get(n)).cloned();
        let local_fn = |n: &str| chain.iter().find_map(|&l| nodes[l].local_fns.get(n)).copied();
        match c {
            Callee::CallMember(inner, m) => {
                let s = self.call_type(file, ctx, inner)?;
                self.method_of(s, m)
            }
            Callee::Ident(n) => {
                if let Some(l) = local_fn(n) {
                    return Some(self.gid(file, l));
                }
                if local_type(n).is_some() || init_call(n).is_some() {
                    return None;
                }
                match self.resolve_local(file, n, 0)? {
                    Sym::Node(i) => Some(i),
                    s @ Sym::Class(..) => self.method_of(s, "constructor").or_else(|| self.class_node(s)),
                    _ => None,
                }
            }
            Callee::New(x) => match self.resolve_local(file, x, 0)? {
                s @ Sym::Class(..) => self.method_of(s, "constructor"),
                _ => None,
            },
            Callee::This(m) => {
                let cls = class?;
                self.class_method(file, &cls, m, 0)
            }
            Callee::ThisField(field, m) => {
                let cls = class?;
                let ty = self.field_type(file, &cls, field, 0)?;
                let s = self.resolve_type(file, &ty.1, 0).or_else(|| if ty.0 != file { self.resolve_type(ty.0, &ty.1, 0) } else { None })?;
                self.method_of(s, m)
            }
            Callee::Path(root, mids, m) => {
                // server.services.project.getProjects with server.decorate("services", { project: projectService })
                let dkey = (mids.len() >= 2).then(|| (mids[0].clone(), mids[1].clone()));
                if let Some((df, value, dctx)) = dkey.as_ref().and_then(|k| self.decorations.get(k).cloned()) {
                    let k = dkey.unwrap();
                    let cached = self.decoration_cache.get(&k).copied();
                    let resolved = match cached {
                        Some(hit) => hit,
                        None => {
                            let v = self.value_sym(df, dctx, &value);
                            self.decoration_cache.insert(k, v);
                            v
                        }
                    };
                    let mut sym = resolved?;
                    for p in &mids[2..] {
                        sym = self.member_sym(sym, p)?;
                    }
                    return self.method_of(sym, m);
                }
                if local_type(root).is_some() || init_call(root).is_some() {
                    return None;
                }
                let resolved = self.resolve_local(file, root, 0);
                // server.services.project.getProjects with server.decorate("services", { project: projectService })
                let mut rest: &[String] = mids;
                let mut sym = match resolved {
                    Some(s) => s,
                    None => match (mids.len() >= 2).then(|| self.decorations.get(&(mids[0].clone(), mids[1].clone())).cloned()).flatten() {
                        Some((df, value, dctx)) => {
                            rest = &mids[2..];
                            self.value_sym(df, dctx, &value)?
                        }
                        None => self.module_named(root)?,
                    },
                };
                for p in rest {
                    sym = self.member_sym(sym, p)?;
                }
                self.method_of(sym, m)
            }
            Callee::Member(o, m) => {
                if let Some(t) = local_type(o) {
                    let s = self.resolve_type(file, &t.clone(), 0)?;
                    return self.method_of(s, m);
                }
                if let Some(ic) = init_call(o) {
                    let s = self.call_type(file, ctx, &ic)?;
                    return self.method_of(s, m);
                }
                let s = match self.resolve_local(file, o, 0) {
                    Some(s) => s,
                    None => self.module_named(o)?,
                };
                self.method_of(s, m)
            }
        }
    }

    /// The class a call evaluates to: `new X()` -> X, `f()` -> f's return type.
    fn call_type(&mut self, file: usize, ctx: Option<usize>, inner: &Callee) -> Option<Sym> {
        if self.call_depth > 8 {
            return None;
        }
        self.call_depth += 1;
        let out = (|| {
            if let Callee::New(x) = inner {
                return self.resolve_type(file, x, 0);
            }
            let g = self.resolve_callee(file, ctx, inner)?;
            let (nf, nl) = self.locate(g);
            let node = &self.files[nf].nodes[nl];
            let has_members = !node.ret_members.is_empty();
            let typed = node.ret_type.clone().and_then(|ret| self.resolve_type(nf, &ret, 0));
            // const projectService = projectServiceFactory(deps): the object it returns
            typed.or_else(|| has_members.then_some(Sym::Returned(g)))
        })();
        self.call_depth -= 1;
        out
    }

    /// Field type, looking up the inheritance chain. Returns (file where declared, type name).
    fn field_type(&mut self, file: usize, cls: &str, field: &str, depth: u8) -> Option<(usize, String)> {
        if depth > 6 {
            return None;
        }
        let info = self.files[file].classes.get(cls)?;
        if let Some(t) = info.fields.get(field) {
            return Some((file, t.clone()));
        }
        let ext = info.extends.clone()?;
        if let Some(Sym::Class(cf, cn)) = self.resolve_type(file, &ext, 0) {
            let cname = self.names[cn].clone();
            return self.field_type(cf, &cname, field, depth + 1);
        }
        None
    }

    /// The node of a data-only class (DTO, entity).
    fn class_node(&mut self, s: Sym) -> Option<usize> {
        let Sym::Class(cf, cn) = s else { return None };
        let i = self.files[cf].classes.get(&self.names[cn])?.node?;
        Some(self.gid(cf, i))
    }

    /// What a NestJS decorator puts in front of a handler.
    fn nest_deco(&mut self, file: usize, d: &Deco) -> Option<usize> {
        match d {
            Deco::Class(c @ Callee::Ident(n)) => match self.resolve_local(file, n, 0) {
                Some(s @ Sym::Class(..)) => ["canActivate", "intercept", "transform", "use", "catch"].iter().find_map(|m| self.method_of(s, m)),
                _ => self.resolve_callee(file, None, c),
            },
            Deco::Class(c) | Deco::Call(c) => self.resolve_callee(file, None, c),
        }
    }

    /// For route mounting: the variable a reference points to (file, interned name).
    fn resolve_var(&mut self, file: usize, c: &Callee) -> Option<(usize, usize)> {
        match c {
            Callee::Ident(n) => match self.resolve_local(file, n, 0)? {
                Sym::Var(f, v) => Some((f, v)),
                _ => None,
            },
            _ => None,
        }
    }
}

// ---------------------------------------------------------------- output types

use crate::model::{CodeNode, FeatureIndex, FileTerms, Flow, FlowStep, INDEX_VERSION};

// ---------------------------------------------------------------- build

struct ChainItem {
    node: usize,
    role: &'static str,
    depth: u32,
    inline: bool,
}

pub struct Built {
    pub index: FeatureIndex,
    pub edges: usize,
    pub unresolved: usize,
}

pub fn build(files: &[FileFacts], texts: &[String], root: &str) -> Built {
    let mut lk = Linker::new(files);
    // tsconfig/jsconfig `paths` win over learned aliases
    let mut declared = tsconfig_aliases(Path::new(root));
    declared.extend(std::mem::take(&mut lk.aliases));
    lk.aliases = declared;
    let total: usize = files.iter().map(|f| f.nodes.len()).sum();

    // ids: `file#name`, de-duplicated with `@line`
    let mut ids = Vec::with_capacity(total);
    let mut used = HashSet::new();
    for f in files {
        for n in &f.nodes {
            let mut id = format!("{}#{}", f.rel, n.name);
            if used.contains(&id) {
                id = format!("{id}@{}", n.start);
            }
            used.insert(id.clone());
            ids.push(id);
        }
    }

    // calls
    let mut calls: Vec<Vec<usize>> = vec![vec![]; total];
    let mut edges = 0;
    let mut unresolved = 0;
    for (fi, f) in files.iter().enumerate() {
        for (li, n) in f.nodes.iter().enumerate() {
            let g = lk.gid(fi, li);
            let mut out: Vec<usize> = n.members.iter().map(|&m| lk.gid(fi, m)).collect();
            for c in &n.calls {
                match lk.resolve_callee(fi, Some(li), c) {
                    // calling a factory (`flowService(log).create()`) is wiring: the method is the step
                    Some(t) if is_factory(&lk, t) => {}
                    Some(t) if t != g && !out.contains(&t) => {
                        out.push(t);
                        edges += 1;
                    }
                    Some(_) => {}
                    None => unresolved += 1,
                }
            }
            calls[g] = out;
        }
    }

    // flatten node data we need for tracing
    let loc: Vec<(usize, usize)> = (0..total).map(|g| lk.locate(g)).collect();
    let node_ref = |g: usize| {
        let (f, l) = loc[g];
        &files[f].nodes[l]
    };
    let kinds: Vec<&'static str> = (0..total).map(|g| node_ref(g).kind).collect();
    let layers: Vec<&'static str> = (0..total).map(|g| node_ref(g).layer).collect();
    let names: Vec<String> = (0..total).map(|g| node_ref(g).name.clone()).collect();
    let file_of: Vec<String> = (0..total).map(|g| files[loc[g].0].rel.clone()).collect();

    // ---- express routes
    let mut routes = express_routes(files, &mut lk, &kinds);
    routes.extend(nest_routes(files, &mut lk));

    // ---- trace
    let hubs = find_hubs(&calls, &layers, &names, &file_of);
    let mut flows = vec![];
    let mut node_flows: Vec<Vec<String>> = vec![vec![]; total];
    let mut taken = HashSet::new();
    for r in &routes {
        let mut steps: Vec<(usize, u32, &'static str)> = vec![];
        let mut seen = HashSet::new();
        fn dfs(g: usize, depth: u32, calls: &[Vec<usize>], hubs: &HashMap<usize, bool>, names: &[String], seen: &mut HashSet<usize>, steps: &mut Vec<(usize, u32, &'static str)>) {
            if steps.len() >= 60 || depth > 6 {
                return;
            }
            for &c in &calls[g] {
                let noise = names[c].ends_with(".constructor") && calls[c].is_empty();
                if seen.contains(&c) || steps.len() >= 60 || noise || hubs.get(&c) == Some(&true) {
                    continue;
                }
                seen.insert(c);
                steps.push((c, depth, "call"));
                if !hubs.contains_key(&c) {
                    dfs(c, depth + 1, calls, hubs, names, seen, steps);
                }
            }
        }
        for item in &r.chain {
            if !seen.insert(item.node) {
                continue;
            }
            steps.push((item.node, item.depth, item.role));
            dfs(item.node, item.depth + 1, &calls, &hubs, &names, &mut seen, &mut steps);
        }
        let id = flow_id(r, &names, &kinds, &mut taken);
        let mut w: BTreeMap<String, f64> = BTreeMap::new();
        let mut add = |ts: &[String], weight: f64| {
            for t in ts {
                let e = w.entry(t.clone()).or_insert(0.0);
                if weight > *e {
                    *e = weight;
                }
            }
        };
        add(&terms(&r.path), 3.0);
        let verb = match r.method.as_str() {
            "GET" => "get",
            "POST" => "create",
            "PUT" | "PATCH" => "update",
            "DELETE" => "delete",
            m => &m.to_lowercase().leak()[..],
        };
        add(&[verb.to_string()], 2.0);
        for &(g, depth, role) in &steps {
            let n = node_ref(g);
            let weight = if role == "handler" { 3.0 } else if role == "call" { (1.2 - depth as f64 * 0.15).max(0.5) } else { 1.0 };
            add(&n.name_terms, weight);
            add(&terms(&n.concerns.join(" ")), weight.min(1.0));
        }
        for &(g, _, _) in &steps {
            if !node_flows[g].contains(&id) {
                node_flows[g].push(id.clone());
            }
        }
        flows.push(Flow {
            id,
            kind: "http".to_string(),
            method: r.method.clone(),
            path: r.path.clone(),
            file: r.file.clone(),
            line: r.line,
            steps: steps.iter().map(|&(g, depth, role)| FlowStep { id: ids[g].clone(), depth, role: role.to_string() }).collect(),
            terms: w,
        });
    }

    // ---- nodes + files
    let mut nodes = BTreeMap::new();
    for g in 0..total {
        let n = node_ref(g);
        nodes.insert(
            ids[g].clone(),
            CodeNode {
                id: ids[g].clone(),
                name: n.name.clone(),
                kind: n.kind.to_string(),
                file: file_of[g].clone(),
                start: n.start,
                end: n.end,
                signature: n.signature.clone(),
                layer: n.layer.to_string(),
                concerns: n.concerns.clone(),
                calls: calls[g].iter().map(|&c| ids[c].clone()).collect(),
                name_terms: n.name_terms.clone(),
                body_terms: n.body_terms.clone(),
                flows: std::mem::take(&mut node_flows[g]),
                concern_terms: vec![],
                own_terms: vec![],
                test_file: false,
            },
        );
    }
    let out_files = files
        .iter()
        .zip(texts)
        .map(|(f, t)| {
            let (len, tf) = doc_terms(&format!("{} {}", f.rel, t));
            (f.rel.clone(), FileTerms { len, tf: tf.into_iter().collect() })
        })
        .collect();

    Built {
        index: FeatureIndex { version: INDEX_VERSION, root: root.to_string(), generated_at: now_iso(), nodes, flows, files: out_files, stats: None },
        edges,
        unresolved,
    }
}

/// `compilerOptions.paths` (and `baseUrl`) from tsconfig.json / jsconfig.json at the root, as
/// (prefix, replacement) pairs: `"@/*": ["./src/*"]` -> ("@/", "src/"). Comments and trailing
/// commas are tolerated; anything unreadable yields nothing.
fn tsconfig_aliases(root: &Path) -> Vec<(String, String)> {
    for name in ["tsconfig.json", "jsconfig.json"] {
        let Ok(text) = std::fs::read_to_string(root.join(name)) else { continue };
        static C: std::sync::OnceLock<(Regex, Regex)> = std::sync::OnceLock::new();
        let (comments, commas) = C.get_or_init(|| (Regex::new(r#"(?m)("(?:[^"\\]|\\.)*")|//[^\n]*|/\*[\s\S]*?\*/"#).unwrap(), Regex::new(r",(\s*[}\]])").unwrap()));
        let clean = comments.replace_all(&text, "$1");
        let clean = commas.replace_all(&clean, "$1");
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&clean) else { continue };
        let opts = &v["compilerOptions"];
        let base = opts["baseUrl"].as_str().unwrap_or(".").trim_start_matches("./").trim_end_matches('/').to_string();
        let mut out = vec![];
        if let Some(paths) = opts["paths"].as_object() {
            for (k, targets) in paths {
                let Some(t) = targets.as_array().and_then(|a| a.first()).and_then(|t| t.as_str()) else { continue };
                let (Some(prefix), Some(target)) = (k.strip_suffix('*'), t.strip_suffix('*')) else { continue };
                let target = target.trim_start_matches("./");
                let repl = if base.is_empty() || base == "." { target.to_string() } else { format!("{base}/{target}") };
                out.push((prefix.to_string(), repl));
            }
        }
        out.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        return out;
    }
    vec![]
}

fn now_iso() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("unix:{secs}")
}

fn find_hubs(calls: &[Vec<usize>], layers: &[&str], names: &[String], files: &[String]) -> HashMap<usize, bool> {
    let test = Regex::new(r"(\.test\.|\.spec\.|__tests__/|__mocks__/|/tests?/)").unwrap();
    let infra = Regex::new(r"(?i)(logger|log$|metric|counter|^use(Env|Bus|Cache)$|^getDatabase$|^getCache$|^emit|Emitter\.|telemetry|tracer|^mock)").unwrap();
    let mut callers = vec![0usize; calls.len()];
    for (g, cs) in calls.iter().enumerate() {
        if test.is_match(&files[g]) {
            continue;
        }
        for &c in cs {
            callers[c] += 1;
        }
    }
    let threshold = 8.max((calls.len() as f64 * 0.002).round() as usize);
    let mut hubs = HashMap::new();
    for (g, &count) in callers.iter().enumerate() {
        if count < threshold || layers[g] == "service" || layers[g] == "validation" {
            continue;
        }
        // true = hide entirely, false = show as an unexpanded leaf
        hubs.insert(g, infra.is_match(&names[g]) || names[g].ends_with(".constructor"));
    }
    hubs
}

struct Route {
    method: String,
    path: String,
    file: String,
    line: u32,
    chain: Vec<ChainItem>,
}

fn join_path(prefix: &str, p: &str) -> String {
    let joined = format!("/{prefix}/{p}");
    let mut out = String::new();
    let mut last_slash = false;
    for ch in joined.chars() {
        if ch == '/' {
            if !last_slash {
                out.push(ch);
            }
            last_slash = true;
        } else {
            out.push(ch);
            last_slash = false;
        }
    }
    if out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    out
}

fn handler_items(file: usize, args: &[ArgDesc], lk: &mut Linker, kinds: &[&str]) -> Vec<ChainItem> {
    let mut items = vec![];
    let inline_node = |lk: &Linker, s: &u32| lk.files[file].span_to_node.get(s).map(|&l| lk.gid(file, l));
    for a in args {
        match a {
            ArgDesc::Inline(s) => {
                if let Some(g) = inline_node(lk, s) {
                    items.push(ChainItem { node: g, role: "middleware", depth: 0, inline: true });
                }
            }
            ArgDesc::Ref(c) => {
                if let Some(g) = lk.resolve_callee(file, None, c) {
                    items.push(ChainItem { node: g, role: "middleware", depth: 0, inline: false });
                }
            }
            ArgDesc::Call(c, inner) => {
                let factory = lk.resolve_callee(file, None, c);
                let resolved: Vec<(Option<usize>, bool)> = inner
                    .iter()
                    .map(|i| match i {
                        ArgDesc::Inline(s) => (inline_node(lk, s), true),
                        ArgDesc::Ref(c) => {
                            let g = lk.resolve_callee(file, None, c);
                            (g, g.is_some_and(|g| kinds[g] != "object"))
                        }
                        ArgDesc::Call(..) => (None, false),
                    })
                    .collect();
                let wraps_fn = resolved.iter().any(|(g, f)| g.is_some() && *f);
                if let (Some(f), false) = (factory, wraps_fn) {
                    items.push(ChainItem { node: f, role: "middleware", depth: 0, inline: false });
                }
                for (g, is_fn) in resolved {
                    let Some(g) = g else { continue };
                    if is_fn {
                        items.push(ChainItem { node: g, role: "middleware", depth: 0, inline: true });
                    } else {
                        let depth = if factory.is_some() && !wraps_fn { 1 } else { 0 };
                        items.push(ChainItem { node: g, role: "arg", depth, inline: false });
                    }
                }
            }
        }
    }
    let cands: Vec<usize> = (0..items.len()).filter(|&i| items[i].depth == 0 && items[i].role == "middleware").collect();
    let h = cands.iter().rev().find(|&&i| items[i].inline).or(cands.last()).copied();
    if let Some(h) = h {
        items[h].role = "handler";
    }
    items
}

/// A function that returns an object of its own inner functions.
fn is_factory(lk: &Linker, g: usize) -> bool {
    let (f, l) = lk.locate(g);
    let n = &lk.files[f].nodes[l];
    !n.ret_members.is_empty() && n.ret_members.values().any(|v| n.local_fns.contains_key(v))
}

/// Router key for "the instance a plugin function receives": (file, interned `fn:<local>`).
fn plugin_key(lk: &mut Linker, file: usize, local: usize) -> (usize, usize) {
    (file, lk.intern(&format!("fn:{local}")))
}

fn express_routes(files: &[FileFacts], lk: &mut Linker, kinds: &[&str]) -> Vec<Route> {
    // router key = (file, interned var name)
    let mut mounts: HashMap<(usize, usize), (String, Option<(usize, usize)>)> = HashMap::new();
    let mut router_mw: HashMap<(usize, usize), Vec<(usize, u32, Vec<ChainItem>)>> = HashMap::new();
    let mut regs = vec![];

    // Route helpers (functions that register a route on a non-literal path), by global id.
    let mut helpers: HashMap<usize, String> = HashMap::new();
    for (fi, f) in files.iter().enumerate() {
        for (&l, verb) in &f.route_helpers {
            helpers.insert(lk.gid(fi, l), verb.clone());
        }
    }
    // Calls to them become registrations: the verb from the call, else the helper's own, else GET.
    let mut via_helpers: Vec<Vec<crate::extract::Registration>> = vec![vec![]; files.len()];
    for (fi, f) in files.iter().enumerate() {
        for (callee, r) in &f.helper_calls {
            let Some(own) = lk.resolve_callee(fi, None, callee).and_then(|g| helpers.get(&g)) else { continue };
            let mut r = r.clone();
            if r.verb.is_empty() {
                r.verb = if own.is_empty() { "get".into() } else { own.clone() };
            }
            r.req_res_inline = true; // the helper itself shows these are routes
            via_helpers[fi].push(r);
        }
    }

    // Fastify: server.register(plugin, { prefix }) nests the plugin's routes under the caller's.
    for (fi, f) in files.iter().enumerate().filter(|(_, f)| !crate::query::is_test_file(&f.rel)) {
        for m in &f.mounts {
            let parent = match m.scope {
                Some(l) => plugin_key(lk, fi, l),
                None => lk.resolve_var(fi, &Callee::Ident(m.receiver.clone())).unwrap_or_else(|| (fi, lk.intern(&format!("{}::{}", f.rel, m.receiver)))),
            };
            let target = match &m.target {
                ArgDesc::Inline(s) => f.span_to_node.get(s).map(|&l| plugin_key(lk, fi, l)),
                ArgDesc::Ref(c) => lk.resolve_callee(fi, None, c).map(|g| {
                    let (tf, tl) = lk.locate(g);
                    plugin_key(lk, tf, tl)
                }),
                ArgDesc::Call(..) => None,
            };
            if let Some(t) = target {
                mounts.insert(t, (m.prefix.clone().unwrap_or_default(), Some(parent)));
            }
        }
    }

    // Tests register throwaway routes and call `request.get('/x')`: never entry points.
    for (fi, f) in files.iter().enumerate().filter(|(_, f)| !crate::query::is_test_file(&f.rel)) {
        for r in f.registrations.iter().chain(&via_helpers[fi]) {
            let resolved = lk.resolve_var(fi, &Callee::Ident(r.receiver.clone()));
            let key = match r.scope {
                // a plugin's parameter: keyed by the function, so `register(plugin, { prefix })` applies
                Some(l) => Some(plugin_key(lk, fi, l)),
                None => resolved.or_else(|| Some((fi, lk.intern(&format!("{}::{}", f.rel, r.receiver))))),
            };
            if r.verb == "use" {
                if let Some(prefix) = &r.path {
                    for a in &r.args {
                        // a router (Express, Hono) or koa-router's `sub.routes()` / `sub.middleware()`
                        let target = match a {
                            ArgDesc::Ref(c) => Some(c.clone()),
                            ArgDesc::Call(Callee::Member(v, m), _) if m == "routes" || m == "middleware" => Some(Callee::Ident(v.clone())),
                            _ => None,
                        };
                        if let Some(v) = target.and_then(|c| lk.resolve_var(fi, &c)) {
                            mounts.insert(v, (prefix.clone(), key));
                        }
                    }
                }
                let mut items = handler_items(fi, &r.args, lk, kinds);
                for i in &mut items {
                    if i.role == "handler" {
                        i.role = "middleware";
                    }
                }
                if let (Some(k), false) = (key, items.is_empty()) {
                    router_mw.entry(k).or_default().push((fi, r.pos, items));
                }
            } else {
                // Is the receiver an Express app/router (created or typed as one, here or in
                // the file it's imported from)? Otherwise `api.get('/users', opts)` from an HTTP
                // client would look like a route.
                let known = f.router_vars.contains(&r.receiver) || resolved.is_some_and(|(vf, v)| files[vf].router_vars.contains(&lk.names[v]));
                regs.push((fi, r, key, known));
            }
        }
    }

    // routers' own prefixes: `new Router({ prefix: '/api' })`, `new Hono().basePath('/api')`
    let mut own_prefix: HashMap<(usize, usize), String> = HashMap::new();
    for (fi, f) in files.iter().enumerate() {
        for (v, p) in &f.router_prefixes {
            let k = lk.resolve_var(fi, &Callee::Ident(v.clone())).unwrap_or_else(|| (fi, lk.intern(&format!("{}::{}", f.rel, v))));
            own_prefix.insert(k, p.clone());
        }
    }

    fn full_prefix(key: Option<(usize, usize)>, mounts: &HashMap<(usize, usize), (String, Option<(usize, usize)>)>, own: &HashMap<(usize, usize), String>, seen: &mut HashSet<(usize, usize)>) -> String {
        let Some(k) = key else { return String::new() };
        if !seen.insert(k) {
            return String::new();
        }
        let base = match mounts.get(&k) {
            Some((p, parent)) => join_path(&full_prefix(*parent, mounts, own, seen), p),
            None => String::new(),
        };
        match own.get(&k) {
            Some(p) => join_path(&base, p),
            None => base,
        }
    }

    // Next.js middleware.ts: applies to routes its matchers cover (all routes when it has none);
    // a regex matcher we can't read means we don't guess.
    let mut next_mw: Option<(ChainItem, Vec<String>)> = None;
    for (fi, f) in files.iter().enumerate() {
        if let Some((name, matchers)) = &f.next_middleware {
            let simple = matchers.iter().all(|m| m.starts_with('/') && !m.contains('('));
            if let (false, true, Some(g)) = (name.is_empty(), simple, lk.resolve_callee(fi, None, &Callee::Ident(name.clone()))) {
                let prefixes = matchers.iter().map(|m| m.split([':', '*']).next().unwrap_or("").trim_end_matches('/').to_string()).collect();
                next_mw = Some((ChainItem { node: g, role: "middleware", depth: 0, inline: false }, prefixes));
            }
        }
    }

    static ROUTER_NAME: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let router_name = ROUTER_NAME.get_or_init(|| Regex::new(r"(?i)^(app|server|routes?|router)$|(router|routes)$").unwrap());
    regs.into_iter()
        .filter_map(|(fi, r, key, known)| {
            let mut chain: Vec<ChainItem> = key
                .and_then(|k| router_mw.get(&k))
                .map(|list| {
                    list.iter()
                        .filter(|(f, pos, _)| *f == fi && *pos < r.pos)
                        .flat_map(|(_, _, items)| items.iter().map(|i| ChainItem { node: i.node, role: i.role, depth: i.depth, inline: i.inline }))
                        .collect()
                })
                .unwrap_or_default();
            let own = handler_items(fi, &r.args, lk, kinds);
            // Unknown receiver: keep it only with an inline `(req, res) =>` handler, or a
            // router-like name plus a handler that resolves to project code.
            let plausible = r.req_res_inline || (router_name.is_match(&r.receiver) && own.iter().any(|i| kinds[i.node] != "object"));
            if !(known || plausible) {
                return None;
            }
            if let (Some((mw, prefixes)), "__next") = (&next_mw, r.receiver.as_str()) {
                let p = r.path.as_deref().unwrap_or("");
                if prefixes.is_empty() || prefixes.iter().any(|x| x.is_empty() || p == x || p.starts_with(&format!("{x}/"))) {
                    chain.insert(0, ChainItem { node: mw.node, role: mw.role, depth: mw.depth, inline: mw.inline });
                }
            }
            chain.extend(own);
            Some(Route {
                method: r.verb.to_uppercase(),
                path: join_path(&full_prefix(key, &mounts, &own_prefix, &mut HashSet::new()), r.path.as_deref().unwrap_or("/")),
                file: files[fi].rel.clone(),
                line: r.line,
                chain,
            })
        })
        .collect()
}

/// NestJS: `@Controller('users')` class + `@Get(':id')` method. The chain is
/// class-level guards/interceptors, method-level ones, the input DTOs, then the handler.
fn nest_routes(files: &[FileFacts], lk: &mut Linker) -> Vec<Route> {
    let global = files.iter().find_map(|f| f.global_prefix.clone()).unwrap_or_default();
    let mut out = vec![];
    for (fi, f) in files.iter().enumerate() {
        for r in &f.nest_routes {
            let Some(handler) = lk.class_method(fi, &r.class, &r.method, 0) else { continue };
            let ctrl = f.nest_controllers.iter().find(|c| c.class == r.class);
            let mut chain = vec![];
            for d in ctrl.map(|c| &c.decorators[..]).unwrap_or_default().iter().chain(&r.decorators) {
                if let Some(g) = lk.nest_deco(fi, d) {
                    chain.push(ChainItem { node: g, role: "middleware", depth: 0, inline: false });
                }
            }
            for t in &r.inputs {
                if let Some(g) = lk.resolve_type(fi, t, 0).and_then(|s| lk.class_node(s)) {
                    chain.push(ChainItem { node: g, role: "arg", depth: 0, inline: false });
                }
            }
            chain.push(ChainItem { node: handler, role: "handler", depth: 0, inline: false });
            let prefix = join_path(&global, ctrl.and_then(|c| c.prefix.as_deref()).unwrap_or(""));
            out.push(Route {
                method: r.verb.to_uppercase(),
                path: join_path(&prefix, r.path.as_deref().unwrap_or("")),
                file: f.rel.clone(),
                line: r.line,
                chain,
            });
        }
    }
    out
}

fn flow_id(r: &Route, names: &[String], kinds: &[&str], taken: &mut HashSet<String>) -> String {
    static API: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let api = API.get_or_init(|| Regex::new(r"(?i)^(api|v\d+)$").unwrap());
    let all: Vec<&str> = r.path.split('/').filter(|s| !s.is_empty() && !api.is_match(s)).collect();
    let pos = all.iter().position(|s| !s.starts_with(':'));
    let resource = pos.map(|p| all[p]).unwrap_or("root");
    let rest: Vec<String> = pos.map(|p| all[p + 1..].iter().map(|s| s.trim_start_matches(':').trim_end_matches('?').to_string()).collect()).unwrap_or_default();
    let handler = r.chain.iter().find(|c| c.role == "handler");
    // Next.js handlers are all called GET/POST/handler: name those flows by their path
    static GENERIC: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let generic = GENERIC.get_or_init(|| Regex::new(r"^(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS|handler|handle|default)$").unwrap());
    let mut action = match handler {
        Some(h) if kinds[h.node] != "anonymous" && !generic.is_match(names[h.node].rsplit('.').next().unwrap_or("")) => names[h.node].rsplit('.').next().unwrap_or("").to_string(),
        _ => std::iter::once(r.method.to_lowercase()).chain(rest).collect::<Vec<_>>().join("_"),
    };
    action.retain(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let mut id = format!("{resource}.{action}");
    if taken.contains(&id) {
        id = format!("{id}.{}", r.method.to_lowercase());
    }
    let mut n = 2;
    while taken.contains(&id) {
        id = format!("{resource}.{action}.{n}");
        n += 1;
    }
    taken.insert(id.clone());
    id
}
