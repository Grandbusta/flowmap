//! Cross-file linking, Express routes, flow tracing and JSON output in the same
//! format (FeatureIndex v2) that `flowmap find` reads.

use crate::extract::{ArgDesc, Callee, FileFacts, Import};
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
        Linker { files, by_path: files.iter().enumerate().map(|(i, f)| (f.rel.clone(), i)).collect(), offsets, names: vec![], name_ids: HashMap::new(), call_depth: 0 }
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

    fn resolve_module(&self, from: usize, spec: &str) -> Option<usize> {
        if !spec.starts_with('.') {
            return None; // package import: outside the index
        }
        let dir = Path::new(&self.files[from].rel).parent().unwrap_or(Path::new(""));
        let base = normalize_path(&dir.join(spec));
        static JS_EXT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let stripped = JS_EXT.get_or_init(|| Regex::new(r"\.(m|c)?js$").unwrap()).replace(&base, "").to_string();
        let mut cands = vec![base.clone()];
        for e in EXTS {
            cands.push(format!("{stripped}.{e}"));
        }
        for e in EXTS {
            cands.push(format!("{stripped}/index.{e}"));
        }
        cands.into_iter().find_map(|c| self.by_path.get(&c).copied())
    }

    fn resolve_export(&mut self, file: usize, name: &str, depth: u8) -> Option<Sym> {
        if depth > 8 {
            return None;
        }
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
            Sym::Var(..) => None,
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
        // Locals of this function and every enclosing one (inner scopes win).
        let mut class = None;
        let mut local_types = HashMap::new();
        let mut init_calls = HashMap::new();
        let mut local_fns = HashMap::new();
        let mut cur = ctx;
        let mut hops = 0;
        while let (Some(l), true) = (cur, hops < 12) {
            let n = &self.files[file].nodes[l];
            if class.is_none() {
                class = n.class.clone();
            }
            for (k, v) in &n.local_types {
                local_types.entry(k.clone()).or_insert_with(|| v.clone());
            }
            for (k, v) in &n.local_init_calls {
                init_calls.entry(k.clone()).or_insert_with(|| v.clone());
            }
            for (k, v) in &n.local_fns {
                local_fns.entry(k.clone()).or_insert(*v);
            }
            cur = n.parent;
            hops += 1;
        }
        match c {
            Callee::CallMember(inner, m) => {
                let s = self.call_type(file, ctx, inner)?;
                self.method_of(s, m)
            }
            Callee::Ident(n) => {
                if let Some(&l) = local_fns.get(n) {
                    return Some(self.gid(file, l));
                }
                if local_types.contains_key(n) || init_calls.contains_key(n) {
                    return None;
                }
                match self.resolve_local(file, n, 0)? {
                    Sym::Node(i) => Some(i),
                    s @ Sym::Class(..) => self.method_of(s, "constructor"),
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
            Callee::Member(o, m) => {
                if let Some(t) = local_types.get(o) {
                    let s = self.resolve_type(file, &t.clone(), 0)?;
                    return self.method_of(s, m);
                }
                if let Some(ic) = init_calls.get(o) {
                    let s = self.call_type(file, ctx, ic)?;
                    return self.method_of(s, m);
                }
                let s = self.resolve_local(file, o, 0)?;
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
            let ret = self.files[nf].nodes[nl].ret_type.clone()?;
            self.resolve_type(nf, &ret, 0)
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
    let routes = express_routes(files, &mut lk, &kinds);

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

fn express_routes(files: &[FileFacts], lk: &mut Linker, kinds: &[&str]) -> Vec<Route> {
    // router key = (file, interned var name)
    let mut mounts: HashMap<(usize, usize), (String, Option<(usize, usize)>)> = HashMap::new();
    let mut router_mw: HashMap<(usize, usize), Vec<(usize, u32, Vec<ChainItem>)>> = HashMap::new();
    let mut regs = vec![];

    for (fi, f) in files.iter().enumerate() {
        for r in &f.registrations {
            let key = lk.resolve_var(fi, &Callee::Ident(r.receiver.clone())).or_else(|| Some((fi, lk.intern(&format!("{}::{}", f.rel, r.receiver)))));
            if r.verb == "use" {
                if let Some(prefix) = &r.path {
                    for a in &r.args {
                        if let ArgDesc::Ref(c) = a {
                            if let Some(v) = lk.resolve_var(fi, c) {
                                mounts.insert(v, (prefix.clone(), key));
                            }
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
                regs.push((fi, r, key));
            }
        }
    }

    fn full_prefix(key: Option<(usize, usize)>, mounts: &HashMap<(usize, usize), (String, Option<(usize, usize)>)>, seen: &mut HashSet<(usize, usize)>) -> String {
        let Some(k) = key else { return String::new() };
        if !seen.insert(k) {
            return String::new();
        }
        match mounts.get(&k) {
            Some((p, parent)) => join_path(&full_prefix(*parent, mounts, seen), p),
            None => String::new(),
        }
    }

    regs.into_iter()
        .map(|(fi, r, key)| {
            let mut chain: Vec<ChainItem> = key
                .and_then(|k| router_mw.get(&k))
                .map(|list| {
                    list.iter()
                        .filter(|(f, pos, _)| *f == fi && *pos < r.pos)
                        .flat_map(|(_, _, items)| items.iter().map(|i| ChainItem { node: i.node, role: i.role, depth: i.depth, inline: i.inline }))
                        .collect()
                })
                .unwrap_or_default();
            chain.extend(handler_items(fi, &r.args, lk, kinds));
            Route {
                method: r.verb.to_uppercase(),
                path: join_path(&full_prefix(key, &mounts, &mut HashSet::new()), r.path.as_deref().unwrap_or("/")),
                file: files[fi].rel.clone(),
                line: r.line,
                chain,
            }
        })
        .collect()
}

fn flow_id(r: &Route, names: &[String], kinds: &[&str], taken: &mut HashSet<String>) -> String {
    static API: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let api = API.get_or_init(|| Regex::new(r"(?i)^(api|v\d+)$").unwrap());
    let all: Vec<&str> = r.path.split('/').filter(|s| !s.is_empty() && !api.is_match(s)).collect();
    let pos = all.iter().position(|s| !s.starts_with(':'));
    let resource = pos.map(|p| all[p]).unwrap_or("root");
    let rest: Vec<String> = pos.map(|p| all[p + 1..].iter().map(|s| s.trim_start_matches(':').trim_end_matches('?').to_string()).collect()).unwrap_or_default();
    let handler = r.chain.iter().find(|c| c.role == "handler");
    let mut action = match handler {
        Some(h) if kinds[h.node] != "anonymous" => names[h.node].rsplit('.').next().unwrap_or("").to_string(),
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
