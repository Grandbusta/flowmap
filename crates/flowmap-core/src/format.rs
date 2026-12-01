//! Compact, pointer-only output: file:line ranges and one-line signatures, never
//! code bodies. The reader opens only the spans it needs.
//! Output is pinned by the golden tests in `tests/golden.rs`.

use crate::model::{CodeNode, FeatureIndex, Flow, FlowStep};
use crate::query::QueryResult;
use std::collections::{BTreeSet, HashSet};

pub fn layer_abbr(layer: &str) -> &'static str {
    match layer {
        "route" => "rte",
        "middleware" => "mw ",
        "controller" => "ctl",
        "validation" => "val",
        "service" => "svc",
        "data" => "dat",
        "util" => "utl",
        _ => "·  ",
    }
}

fn role_tag(role: &str) -> &'static str {
    match role {
        "middleware" => "mw",
        "arg" => "arg",
        "handler" => "H",
        _ => "",
    }
}

/// Length in UTF-16 code units (what editors and most tokenizer estimates count),
/// used for padding and token estimates.
fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn pad_end(s: &str, width: usize) -> String {
    let len = js_len(s);
    if len >= width { s.to_string() } else { format!("{s}{}", " ".repeat(width - len)) }
}

pub fn loc(n: &CodeNode) -> String {
    if n.start == n.end { format!("{}:{}", n.file, n.start) } else { format!("{}:{}-{}", n.file, n.start, n.end) }
}

/// Rough token estimate: 4 characters per token.
pub fn approx_tokens(s: &str) -> usize {
    js_len(s).div_ceil(4)
}

/// Keep only the entry chain (depth 0) plus the call path down to each starred
/// node, so a flow costs a few lines, not a full skeleton.
fn focus_steps<'f>(flow: &'f Flow, starred: &HashSet<String>) -> Vec<&'f FlowStep> {
    let mut keep = BTreeSet::new();
    for (i, s) in flow.steps.iter().enumerate() {
        if s.depth == 0 {
            keep.insert(i);
        }
        if !starred.contains(&s.id) {
            continue;
        }
        keep.insert(i);
        let mut want = s.depth as i64 - 1;
        let mut j = i as i64 - 1;
        while j >= 0 && want >= 0 {
            if flow.steps[j as usize].depth as i64 == want {
                keep.insert(j as usize);
                want -= 1;
            }
            j -= 1;
        }
    }
    keep.into_iter().map(|i| &flow.steps[i]).collect()
}

pub fn format_flow(index: &FeatureIndex, flow: &Flow, starred: &HashSet<String>, max_steps: usize, focused: bool) -> String {
    let mut lines = vec![format!("{}  {} {}  ({}:{})", flow.id, flow.method, flow.path, flow.file, flow.line)];
    let visible: Vec<&FlowStep> = if focused { focus_steps(flow, starred) } else { flow.steps.iter().collect() };
    let steps: Vec<&FlowStep> = visible.into_iter().filter(|s| index.nodes.contains_key(&s.id)).take(max_steps).collect();
    let name_width = steps.iter().map(|s| s.depth as usize * 2 + js_len(&index.nodes[&s.id].name)).max().map(|w| (w + 1).min(38)).unwrap_or(0);
    for step in &steps {
        let n = &index.nodes[&step.id];
        let star = if starred.contains(&n.id) { '★' } else { ' ' };
        let tag = role_tag(&step.role);
        let tag = if tag.is_empty() { String::new() } else { format!("{tag}:") };
        let label = format!("{}{}{}", "  ".repeat(step.depth as usize), tag, n.name);
        lines.push(format!("{star} {} {} {}", layer_abbr(&n.layer), pad_end(&label, name_width), loc(n)));
    }
    let hidden = flow.steps.len() - steps.len();
    if hidden > 0 {
        lines.push(format!("  … {hidden} more steps (flowmap show {})", flow.id));
    }
    lines.join("\n")
}

/// `find` for the CLI and MCP: every flow cut to its entry chain plus the path to each ★.
pub fn format_query(index: &FeatureIndex, r: &QueryResult) -> String {
    format_query_with(index, r, false)
}

/// `full_first`: print the top flow in full. The prompt hook uses this: in a same-build agent
/// A/B on Directus the full chain cut tokens before the first edit by 41% vs 26% for the
/// compact form (pointers right), because the agent then searched less around the edit point.
pub fn format_query_with(index: &FeatureIndex, r: &QueryResult, full_first: bool) -> String {
    if r.terms.is_empty() {
        return format!("No searchable terms in \"{}\".", r.query);
    }
    let mut out = vec![format!("q: {}", r.terms.join(" "))];

    if !r.hotspots.is_empty() {
        out.push(String::new());
        out.push("EDIT POINTS (start here)".into());
        for h in &r.hotspots {
            let n = h.node;
            let used = if n.flows.is_empty() {
                String::new()
            } else {
                let more = if n.flows.len() > 4 { format!(" +{}", n.flows.len() - 4) } else { String::new() };
                format!("  in {}{more}", n.flows.iter().take(4).cloned().collect::<Vec<_>>().join(", "))
            };
            let concerns = if n.concerns.is_empty() { String::new() } else { format!(" [{}]", n.concerns.join(",")) };
            let last = n.name.rsplit('.').next().unwrap_or(&n.name);
            let label = if n.signature.contains(last) && !n.signature.starts_with(&format!("{last}(")) {
                n.signature.clone()
            } else {
                format!("{}  {}", n.name, n.signature)
            };
            out.push(format!("★ {}  {label}{concerns}{used}", loc(n)));
        }
    }

    if r.flows.is_empty() {
        out.push(String::new());
        out.push("No matching flows.".into());
    } else {
        out.push(String::new());
        // Compact: each flow's entry chain plus the call path down to each ★; the full chain
        // is one call away (`flowmap show <id>` / show_flow). Full first flows cost ~500 tokens
        // per answer without making pointing better.
        if full_first {
            out.push("FLOWS (entry → data; first in full, rest focused on ★)".into());
        } else {
            out.push("FLOWS (entry chain and the path to each ★; full: flowmap show <id>)".into());
        }
        for (i, f) in r.flows.iter().enumerate() {
            out.push(format_flow(index, f.flow, &r.starred, 25, !(full_first && i == 0)));
            out.push(String::new());
        }
    }
    out.join("\n").trim_end().to_string()
}

pub fn format_flow_list(index: &FeatureIndex) -> String {
    let width = index.flows.iter().map(|f| js_len(&f.id)).max().unwrap_or(0);
    index
        .flows
        .iter()
        .map(|f| format!("{}  {} {}  ({} steps)", pad_end(&f.id, width), pad_end(&f.method, 6), f.path, f.steps.len()))
        .collect::<Vec<_>>()
        .join("\n")
}
