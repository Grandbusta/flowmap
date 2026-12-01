//! Looking around a single symbol: what it is, what it calls, who calls it, and
//! which flows a change to it would touch.

use crate::format::{layer_abbr, loc};
use crate::model::{CodeNode, FeatureIndex};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

/// Reverse call graph: node id -> ids of nodes that call or reference it.
pub fn callers_of(index: &FeatureIndex) -> HashMap<&str, Vec<&str>> {
    let mut rev: HashMap<&str, Vec<&str>> = HashMap::new();
    for n in index.nodes.values() {
        for c in &n.calls {
            rev.entry(c.as_str()).or_default().push(n.id.as_str());
        }
    }
    rev
}

pub enum Lookup<'a> {
    Found(&'a CodeNode),
    Ambiguous(Vec<&'a CodeNode>),
    NotFound,
}

/// Find a symbol by id (`src/a.ts#Foo.bar`), qualified name (`Foo.bar`), or bare
/// name (`bar`). Several matches for a bare name come back as `Ambiguous`.
pub fn lookup<'a>(index: &'a FeatureIndex, q: &str) -> Lookup<'a> {
    let q = q.trim();
    if let Some(n) = index.nodes.get(q) {
        return Lookup::Found(n);
    }
    let by = |pred: &dyn Fn(&CodeNode) -> bool| -> Vec<&'a CodeNode> { index.nodes.values().filter(|n| pred(n)).collect() };
    for matches in [
        by(&|n| n.name == q),
        by(&|n| n.name.rsplit('.').next() == Some(q)),
        by(&|n| n.name.eq_ignore_ascii_case(q) || n.name.rsplit('.').next().is_some_and(|s| s.eq_ignore_ascii_case(q))),
    ] {
        match matches.len() {
            0 => continue,
            1 => return Lookup::Found(matches[0]),
            _ => return Lookup::Ambiguous(matches),
        }
    }
    // `UsersService.updateOne` where the method is inherited (defined on a base
    // class): fall back to the method name and let the caller pick.
    if let Some((_, method)) = q.rsplit_once('.') {
        let matches = by(&|n| n.name.rsplit('.').next() == Some(method) && n.name.contains('.'));
        if !matches.is_empty() {
            return Lookup::Ambiguous(matches);
        }
    }
    Lookup::NotFound
}

pub fn format_lookup_failure(q: &str, l: &Lookup) -> String {
    match l {
        Lookup::Ambiguous(ms) => {
            let exact = ms.iter().any(|n| n.name == q || n.name.rsplit('.').next() == Some(q));
            let mut out = if exact {
                format!("\"{q}\" matches {} symbols; pass one of these ids:\n", ms.len())
            } else {
                format!("No symbol \"{q}\" (the method may be inherited); same-named methods:\n")
            };
            for n in ms.iter().take(15) {
                out.push_str(&format!("  {}  ({} {})\n", n.id, layer_abbr(&n.layer).trim(), loc(n)));
            }
            if ms.len() > 15 {
                out.push_str(&format!("  … {} more\n", ms.len() - 15));
            }
            out.trim_end().to_string()
        }
        _ => format!("No symbol \"{q}\". Use `find` with a task description, or a qualified name like `UserService.update`."),
    }
}

fn line(n: &CodeNode) -> String {
    format!("{} {:<34} {}", layer_abbr(&n.layer), n.name, loc(n))
}

/// The source lines of `n`, numbered, capped at `max_lines`.
pub fn code_span(root: &Path, n: &CodeNode, max_lines: usize) -> Option<String> {
    let text = std::fs::read_to_string(root.join(&n.file)).ok()?;
    let lines: Vec<&str> = text.lines().skip(n.start.saturating_sub(1) as usize).take((n.end + 1).saturating_sub(n.start) as usize).collect();
    let width = (n.end as usize).to_string().len();
    let mut out: Vec<String> = lines.iter().take(max_lines).enumerate().map(|(i, l)| format!("{:>width$} | {l}", n.start as usize + i)).collect();
    if lines.len() > max_lines {
        out.push(format!("… {} more lines (to {}:{})", lines.len() - max_lines, n.file, n.end));
    }
    Some(out.join("\n"))
}

/// One symbol in context: signature, where it sits, what it calls, who calls it,
/// and (optionally) its code.
pub fn format_expand(index: &FeatureIndex, root: &Path, n: &CodeNode, include_code: bool, max_lines: usize) -> String {
    let rev = callers_of(index);
    let mut out = vec![format!("{}  [{}] {}", n.name, n.layer, loc(n)), n.signature.clone()];
    if !n.concerns.is_empty() {
        out.push(format!("concerns: {}", n.concerns.join(", ")));
    }
    if !n.flows.is_empty() {
        out.push(format!("in flows: {}", n.flows.join(", ")));
    }
    let callees: Vec<&CodeNode> = n.calls.iter().filter_map(|c| index.nodes.get(c)).collect();
    if !callees.is_empty() {
        out.push(format!("calls ({}):", callees.len()));
        out.extend(callees.iter().map(|c| format!("  {}", line(c))));
    }
    let callers: Vec<&CodeNode> = rev.get(n.id.as_str()).map(|v| v.iter().filter_map(|id| index.nodes.get(*id)).collect()).unwrap_or_default();
    if !callers.is_empty() {
        out.push(format!("called by ({}):", callers.len()));
        out.extend(callers.iter().take(25).map(|c| format!("  {}", line(c))));
        if callers.len() > 25 {
            out.push(format!("  … {} more (who_uses for the full picture)", callers.len() - 25));
        }
    }
    if include_code {
        if let Some(code) = code_span(root, n, max_lines) {
            out.push("code:".into());
            out.push(code);
        }
    }
    out.join("\n")
}

/// Impact of changing `n`: callers up to `depth` levels out, and every flow that
/// reaches `n` or one of those callers.
pub fn format_who_uses(index: &FeatureIndex, n: &CodeNode, depth: usize) -> String {
    let rev = callers_of(index);
    let mut out = vec![format!("{}  {}", n.name, loc(n))];
    let mut seen: HashSet<&str> = HashSet::from([n.id.as_str()]);
    let mut queue: VecDeque<(&str, usize)> = VecDeque::from([(n.id.as_str(), 0)]);
    let mut rows = vec![];
    while let Some((id, d)) = queue.pop_front() {
        if d >= depth {
            continue;
        }
        for c in rev.get(id).into_iter().flatten() {
            if seen.insert(c) {
                rows.push((d + 1, *c));
                queue.push_back((c, d + 1));
            }
        }
    }
    if rows.is_empty() {
        out.push("no callers in the index (entry point, unused, or called dynamically)".into());
    } else {
        out.push(format!("callers (up to {depth} levels, {} total):", rows.len()));
        for (d, id) in rows.iter().take(60) {
            if let Some(c) = index.nodes.get(*id) {
                out.push(format!("  {}{}", "  ".repeat(d - 1), line(c)));
            }
        }
        if rows.len() > 60 {
            out.push(format!("  … {} more", rows.len() - 60));
        }
    }
    let mut flows: Vec<&str> = seen.iter().filter_map(|id| index.nodes.get(*id)).flat_map(|c| c.flows.iter().map(String::as_str)).collect();
    flows.sort_unstable();
    flows.dedup();
    if !flows.is_empty() {
        let by_id: HashMap<&str, _> = index.flows.iter().map(|f| (f.id.as_str(), f)).collect();
        out.push(format!("affected flows ({}):", flows.len()));
        for id in flows.iter().take(40) {
            if let Some(f) = by_id.get(id) {
                out.push(format!("  {id}  {} {}", f.method, f.path));
            }
        }
        if flows.len() > 40 {
            out.push(format!("  … {} more", flows.len() - 40));
        }
    }
    out.join("\n")
}
