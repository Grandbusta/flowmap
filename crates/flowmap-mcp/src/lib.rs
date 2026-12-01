//! MCP server for flowmap, over stdio (newline-delimited JSON-RPC 2.0).
//!
//! Implements the slice of the Model Context Protocol a tool server needs:
//! `initialize`, `ping`, `tools/list` and `tools/call`. It answers from the saved
//! index (`flowmap index`) and rebuilds it automatically (≈0.3 s on a large API)
//! only when the indexed source files change, so agents never query a stale map.
//!
//! Register with Claude Code:
//!
//!   claude mcp add flowmap -- /path/to/flowmap mcp --root /path/to/repo

use anyhow::Result;
use flowmap_core::build::{build_index, fingerprint, get_index, save_index};
use flowmap_core::format::{format_flow, format_query};
use flowmap_core::model::FeatureIndex;
use flowmap_core::navigate::{Lookup, format_expand, format_lookup_failure, format_who_uses, lookup};
use flowmap_core::query::{QueryOptions, RANKERS, run_query};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Protocol revisions this server speaks; the client's choice wins if listed.
const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "flowmap maps this codebase by feature flow (route → middleware → controller → validation → service → data). \
For any task that changes or investigates code, first call `find` with the task in plain words, e.g. find({\"query\": \"fix the user email validation\"}), \
before searching or reading files. It returns file:line ranges: read those ranges (or call expand({\"symbol\": ...})) instead of grepping. \
Call who_uses({\"symbol\": ...}) before changing shared code.";

pub struct Server {
    root: PathBuf,
    index: Option<FeatureIndex>,
    fingerprint: (usize, u64, u128),
}

impl Server {
    pub fn new(root: &Path) -> Result<Self> {
        Ok(Server { root: root.canonicalize()?, index: None, fingerprint: (0, 0, 0) })
    }

    /// The index to answer from. First use: the saved `.flowmap/index.bin` (from
    /// `flowmap index`) if it is newer than the sources, else a fresh build.
    /// Later uses: rebuilt only when an indexed source file is added, removed or
    /// changed.
    fn index(&mut self) -> Result<&FeatureIndex> {
        let fp = fingerprint(&self.root);
        if self.index.is_none() {
            let t0 = Instant::now();
            let ix = get_index(&self.root)?;
            eprintln!("flowmap: loaded {} symbols, {} flows in {}ms", ix.nodes.len(), ix.flows.len(), t0.elapsed().as_millis());
            self.index = Some(ix);
            self.fingerprint = fp;
        } else if fp != self.fingerprint {
            let t0 = Instant::now();
            let (ix, _) = build_index(&self.root)?;
            let _ = save_index(&self.root, &ix); // keep the saved index current for the CLI and hook
            eprintln!("flowmap: sources changed; re-indexed {} symbols, {} flows in {}ms", ix.nodes.len(), ix.flows.len(), t0.elapsed().as_millis());
            self.index = Some(ix);
            self.fingerprint = fp;
        }
        Ok(self.index.as_ref().unwrap())
    }

    /// Handle one JSON-RPC message; `None` for notifications and stray responses.
    pub fn handle(&mut self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str);
        let (Some(id), Some(method)) = (id, method) else { return None };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        let result = match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL_VERSIONS[0]);
                let version = PROTOCOL_VERSIONS.iter().find(|v| **v == asked).copied().unwrap_or(PROTOCOL_VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "flowmap", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": INSTRUCTIONS,
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_definitions() })),
            "tools/call" => Ok(self.call_tool(&params)),
            _ => Err((-32601, format!("method not found: {method}"))),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
        })
    }

    fn call_tool(&mut self, params: &Value) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let args = params.get("arguments").cloned().unwrap_or(json!({}));
        let text = match self.run_tool(name, &args) {
            Ok(t) => t,
            Err(e) => return json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true }),
        };
        json!({ "content": [{ "type": "text", "text": text }] })
    }

    fn run_tool(&mut self, name: &str, args: &Value) -> Result<String> {
        let s = |k: &str| args.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
        // Agents often call a tool before they have seen its schema (Claude Code
        // defers MCP schemas) and guess the argument name: accept the usual
        // guesses, and a lone string argument under any name.
        let lone_string = || {
            let strings: Vec<&str> = args.as_object().into_iter().flatten().filter_map(|(_, v)| v.as_str()).map(str::trim).filter(|v| !v.is_empty()).collect();
            if strings.len() == 1 { Some(strings[0]) } else { None }
        };
        let any = |keys: &[&str]| keys.iter().find_map(|k| s(k)).or_else(lone_string);
        let n = |k: &str, d: usize| args.get(k).and_then(Value::as_u64).map(|v| v as usize).unwrap_or(d);
        let b = |k: &str, d: bool| args.get(k).and_then(Value::as_bool).unwrap_or(d);
        let root = self.root.clone();

        match name {
            "find" => {
                let task = any(&["query", "task", "prompt", "question", "q", "description", "text", "request"])
                    .ok_or_else(|| anyhow::anyhow!("pass the task in plain words as `query`, e.g. {{\"query\": \"fix the user email validation\"}}"))?;
                let ranker = s("ranker").unwrap_or("hybrid").to_string();
                if !RANKERS.iter().any(|(r, _)| *r == ranker) {
                    anyhow::bail!("unknown ranker {ranker:?}");
                }
                let top_flows = n("max_flows", 3).clamp(0, 10);
                let index = self.index()?;
                let r = run_query(index, task, QueryOptions { top_flows, ranker: &ranker, ..Default::default() });
                Ok(format_query(index, &r))
            }
            "show_flow" => {
                let id = any(&["id", "flow", "flow_id", "flowId", "name"]).ok_or_else(|| anyhow::anyhow!("pass the flow id as `id` (from `find` or `list_flows`), e.g. {{\"id\": \"users.update\"}}"))?;
                let index = self.index()?;
                match index.flows.iter().find(|f| f.id == id) {
                    Some(flow) => Ok(format_flow(index, flow, &HashSet::new(), usize::MAX, false)),
                    None => {
                        let close: Vec<&str> = index.flows.iter().filter(|f| f.id.contains(id) || id.contains(f.id.as_str())).map(|f| f.id.as_str()).take(10).collect();
                        anyhow::bail!("No flow \"{id}\".{}", if close.is_empty() { " Use `list_flows`.".to_string() } else { format!(" Did you mean: {}?", close.join(", ")) })
                    }
                }
            }
            "list_flows" => {
                let filter = any(&["filter", "query", "q", "search"]).map(str::to_lowercase);
                let index = self.index()?;
                let rows: Vec<String> = index
                    .flows
                    .iter()
                    .filter(|f| filter.as_ref().is_none_or(|q| f.id.to_lowercase().contains(q) || f.path.to_lowercase().contains(q) || f.method.to_lowercase() == *q))
                    .map(|f| format!("{}  {} {}  ({} steps)", f.id, f.method, f.path, f.steps.len()))
                    .collect();
                Ok(if rows.is_empty() { "No matching flows.".into() } else { format!("{} flows\n{}", rows.len(), rows.join("\n")) })
            }
            "expand" | "who_uses" => {
                let q = any(&["symbol", "name", "id", "symbol_id", "symbolId", "function", "query"])
                    .ok_or_else(|| anyhow::anyhow!("pass the symbol as `symbol`: an id from `find`, `Class.method`, or a function name"))?;
                let index = self.index()?;
                match lookup(index, q) {
                    Lookup::Found(node) if name == "expand" => Ok(format_expand(index, &root, node, b("include_code", true), n("max_lines", 80).max(1))),
                    Lookup::Found(node) => Ok(format_who_uses(index, node, n("depth", 2).clamp(1, 6))),
                    other => anyhow::bail!(format_lookup_failure(q, &other)),
                }
            }
            _ => anyhow::bail!("unknown tool {name:?}"),
        }
    }
}

fn tool_definitions() -> Value {
    let rankers: Vec<&str> = RANKERS.iter().map(|(n, _)| *n).collect();
    json!([
        {
            "name": "find",
            "title": "Find where to start",
            "description": "Start here for any task that changes or investigates code (bug fix, feature, refactor, \"where is X handled?\"). Returns the likely edit points (file:line ranges with signatures) and the request flows they sit on (route → middleware → controller → service → data), as pointers rather than code. Then read only those spans, or call `expand` on a symbol. Call as find({\"query\": \"<the task>\"}).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "The task or question in plain words, e.g. \"fix the user email validation\". (`task` is accepted too.)" },
                    "max_flows": { "type": "integer", "minimum": 0, "maximum": 10, "default": 3, "description": "How many flows to include." },
                    "ranker": { "type": "string", "enum": rankers, "default": "hybrid", "description": "Ranking mode; leave as default unless results look off." }
                },
                "required": ["query"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        },
        {
            "name": "expand",
            "title": "Expand a symbol",
            "description": "One symbol in context: signature, layer, flows it belongs to, what it calls, who calls it, and (by default) its numbered source lines. Use after `find` instead of reading whole files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "symbol": { "type": "string", "description": "Symbol id from `find` (e.g. \"src/services/users.ts#UsersService.updateOne\"), a qualified name (\"UsersService.updateOne\") or a bare name." },
                    "include_code": { "type": "boolean", "default": true },
                    "max_lines": { "type": "integer", "minimum": 1, "default": 80, "description": "Cap on code lines returned." }
                },
                "required": ["symbol"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        },
        {
            "name": "who_uses",
            "title": "Impact of changing a symbol",
            "description": "Callers of a symbol (transitively, up to `depth` levels) and every flow that reaches it: what a change could break.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "symbol": { "type": "string", "description": "Symbol id, qualified name or bare name." },
                    "depth": { "type": "integer", "minimum": 1, "maximum": 6, "default": 2 }
                },
                "required": ["symbol"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        },
        {
            "name": "show_flow",
            "title": "Show a flow",
            "description": "The full ordered skeleton of one flow (entry point → middleware → handler → calls), as file:line pointers.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string", "description": "Flow id, e.g. \"users.update\"." } },
                "required": ["id"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        },
        {
            "name": "list_flows",
            "title": "List flows",
            "description": "Every entry-point flow, one line each (id, method, path, size): a cheap overview of what the app does.",
            "inputSchema": {
                "type": "object",
                "properties": { "filter": { "type": "string", "description": "Optional substring of the flow id or path, or an HTTP method." } }
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        }
    ])
}

/// Serve MCP over stdin/stdout until stdin closes.
pub fn serve(root: &Path) -> Result<()> {
    let mut server = Server::new(root)?;
    eprintln!("flowmap: MCP server for {}", server.root.display());
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Array(batch)) => {
                let replies: Vec<Value> = batch.iter().filter_map(|m| server.handle(m)).collect();
                (!replies.is_empty()).then(|| Value::Array(replies))
            }
            Ok(msg) => server.handle(&msg),
            Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("parse error: {e}") } })),
        };
        if let Some(reply) = reply {
            serde_json::to_writer(&mut stdout, &reply)?;
            stdout.write_all(b"\n")?;
            stdout.flush()?;
        }
    }
    Ok(())
}
