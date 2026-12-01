//! `flowmap` — map a codebase's feature flows so agents read only what a task needs.

mod hook;

use anyhow::{Result, bail};
use flowmap_core::build::{build_index, get_index, save_index};
use flowmap_core::format::{approx_tokens, format_flow, format_flow_list, format_query};
use flowmap_core::navigate::{Lookup, format_expand, format_lookup_failure, format_who_uses, lookup};
use flowmap_core::query::{QueryOptions, RANKERS, run_query};
use serde_json::json;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

const USAGE: &str = "flowmap — map feature flows so agents read only what a task needs

  flowmap index [--root DIR]                 build DIR/.flowmap/index.bin
  flowmap export [--root DIR] [--pretty]     print the index as JSON (for jq, diffing, other tools)
  flowmap flows [--root DIR]                 list every flow (cheapest overview)
  flowmap find \"<task>\" [--root DIR] [--json] [--top N] [--ranker NAME]
                                        where to start for a task
  flowmap show <flowId> [--root DIR]         full flow skeleton
  flowmap expand <symbol> [--root DIR] [--no-code]
                                        a symbol's signature, callees, callers and code
  flowmap who-uses <symbol> [--root DIR] [--depth N]
                                        callers and flows a change would affect
  flowmap stats [--root DIR]                 index size and token estimates
  flowmap mcp [--root DIR]                   serve the tools above over MCP (stdio)
  flowmap hook [--root DIR]                  Claude Code UserPromptSubmit hook (reads JSON on stdin)
  flowmap hook --print-config                settings.json snippet that enables the hook
  flowmap --version

rankers: names, hybrid (default), hybrid-file";

struct Args {
    positional: Vec<String>,
    root: PathBuf,
    json: bool,
    top: Option<usize>,
    ranker: String,
    depth: usize,
    code: bool,
    root_set: bool,
    print_config: bool,
    pretty: bool,
}

fn parse_args() -> Result<Args> {
    let mut a = Args { positional: vec![], root: PathBuf::from("."), json: false, top: None, ranker: "hybrid".into(), depth: 2, code: true, root_set: false, print_config: false, pretty: false };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--root" => {
                a.root = PathBuf::from(it.next().unwrap_or_default());
                a.root_set = true;
            }
            "--print-config" => a.print_config = true,
            "--pretty" => a.pretty = true,
            "--json" => a.json = true,
            "--top" => a.top = it.next().and_then(|v| v.parse().ok()),
            "--ranker" => a.ranker = it.next().unwrap_or_default(),
            "--depth" => a.depth = it.next().and_then(|v| v.parse().ok()).unwrap_or(2),
            "--no-code" => a.code = false,
            "-h" | "--help" => a.positional = vec!["help".into()],
            "-V" | "--version" => a.positional = vec!["version".into()],
            _ => a.positional.push(arg),
        }
    }
    if !RANKERS.iter().any(|(n, _)| *n == a.ranker) {
        bail!("unknown ranker {:?}; one of: {}", a.ranker, RANKERS.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", "));
    }
    Ok(a)
}

fn main() -> Result<()> {
    let a = parse_args()?;
    let (cmd, rest) = a.positional.split_first().map(|(c, r)| (c.as_str(), r)).unwrap_or(("help", &[]));

    match cmd {
        "index" => {
            let t0 = Instant::now();
            let (index, s) = build_index(&a.root)?;
            let file = save_index(&a.root, &index)?;
            println!(
                "Indexed {} symbols, {} flows in {}ms → {}",
                index.nodes.len(),
                index.flows.len(),
                t0.elapsed().as_millis(),
                file.display()
            );
            eprintln!(
                "  {} files · read {:?} · parse {:?} · link+trace {:?} · {} call sites → {} edges ({} unresolved) · {} parse errors",
                s.files, s.read, s.parse, s.link, s.call_sites, s.edges, s.unresolved, s.parse_errors
            );
        }
        "flows" => println!("{}", format_flow_list(&get_index(&a.root)?)),
        "export" => {
            let index = get_index(&a.root)?;
            let mut json = if a.pretty { serde_json::to_vec_pretty(&index)? } else { serde_json::to_vec(&index)? };
            json.push(b'\n');
            // `flowmap export | head` closes the pipe early: that's not an error.
            match std::io::Write::write_all(&mut std::io::stdout().lock(), &json) {
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
                other => other?,
            }
        }
        "find" => {
            let query = rest.join(" ");
            if query.is_empty() {
                println!("{USAGE}");
                return Ok(());
            }
            let index = get_index(&a.root)?;
            let opts = QueryOptions { top_flows: a.top.unwrap_or(3), ranker: &a.ranker, ..Default::default() };
            let r = run_query(&index, &query, opts);
            if a.json {
                let round = |x: f64| (x * 100.0).round() / 100.0;
                let out = json!({
                    "terms": r.terms,
                    "signals": r.signals,
                    "editPoints": r.hotspots.iter().map(|h| json!({
                        "id": h.node.id, "file": h.node.file, "start": h.node.start, "end": h.node.end,
                        "signature": h.node.signature, "score": round(h.score),
                    })).collect::<Vec<_>>(),
                    "flows": r.flows.iter().map(|f| json!({
                        "id": f.flow.id,
                        "route": format!("{} {}", f.flow.method, f.flow.path),
                        "score": round(f.score),
                        "steps": f.flow.steps.iter().map(|s| json!({
                            "id": s.id, "depth": s.depth, "role": s.role,
                            "file": index.nodes.get(&s.id).map(|n| n.file.as_str()),
                            "line": index.nodes.get(&s.id).map(|n| n.start),
                        })).collect::<Vec<_>>(),
                    })).collect::<Vec<_>>(),
                });
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                let text = format_query(&index, &r);
                println!("{text}\n\n(~{} tokens)", approx_tokens(&text));
            }
        }
        "show" => {
            let index = get_index(&a.root)?;
            let id = rest.first().map(String::as_str).unwrap_or("");
            match index.flows.iter().find(|f| f.id == id) {
                Some(flow) => println!("{}", format_flow(&index, flow, &HashSet::new(), usize::MAX, false)),
                None => println!("No flow \"{id}\". Try: flowmap flows"),
            }
        }
        "expand" | "who-uses" => {
            let index = get_index(&a.root)?;
            let q = rest.join(" ");
            match lookup(&index, &q) {
                Lookup::Found(n) if cmd == "expand" => println!("{}", format_expand(&index, &a.root.canonicalize()?, n, a.code, 80)),
                Lookup::Found(n) => println!("{}", format_who_uses(&index, n, a.depth.clamp(1, 6))),
                other => println!("{}", format_lookup_failure(&q, &other)),
            }
        }
        "mcp" => flowmap_mcp::serve(&a.root)?,
        "hook" if a.print_config => println!("{}", hook::CONFIG_SNIPPET),
        "hook" => hook::run(a.root_set.then(|| a.root.clone())),
        "version" => println!("flowmap {}", env!("CARGO_PKG_VERSION")),
        "stats" => {
            let index = get_index(&a.root)?;
            let list = format_flow_list(&index);
            let all = index.flows.iter().map(|f| format_flow(&index, f, &HashSet::new(), usize::MAX, false)).collect::<Vec<_>>().join("\n\n");
            println!(
                "symbols: {}\nflows: {}\nflow list: ~{} tokens\nall flow skeletons: ~{} tokens",
                index.nodes.len(),
                index.flows.len(),
                approx_tokens(&list),
                approx_tokens(&all)
            );
        }
        _ => println!("{USAGE}"),
    }
    Ok(())
}
