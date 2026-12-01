//! Drives `flowmap mcp` over real stdio, the way an MCP client does.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name();
        if name == ".flowmap" {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to.join(&name));
        } else {
            std::fs::copy(e.path(), to.join(&name)).unwrap();
        }
    }
}

/// A private copy of the fixture app, so the test can edit it.
fn fixture_copy(tag: &str) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/express-app");
    let dst = std::env::temp_dir().join(format!("flowmap-mcp-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dst);
    copy_dir(&src, &dst);
    dst
}

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Client {
    fn start(root: &Path) -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_flowmap"))
            .args(["mcp", "--root"])
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Client { child, stdin, stdout, next_id: 0 }
    }

    fn send(&mut self, msg: &Value) {
        writeln!(self.stdin, "{msg}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad reply {line:?}: {e}"));
        assert_eq!(reply["id"], id, "reply id");
        reply
    }

    /// Call a tool; returns (text, is_error).
    fn tool(&mut self, name: &str, args: Value) -> (String, bool) {
        let r = self.request("tools/call", json!({ "name": name, "arguments": args }));
        let result = &r["result"];
        (result["content"][0]["text"].as_str().unwrap().to_string(), result["isError"].as_bool().unwrap_or(false))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[test]
fn speaks_mcp_and_answers_every_tool() {
    let root = fixture_copy("tools");
    let mut c = Client::start(&root);

    let init = c.request("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } }));
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "flowmap");
    assert!(init["result"]["instructions"].as_str().unwrap().contains("find"));
    c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })); // no reply expected

    // An unknown protocol version falls back to the newest one we speak.
    let old = c.request("initialize", json!({ "protocolVersion": "1999-01-01" }));
    assert_eq!(old["result"]["protocolVersion"], "2025-06-18");

    assert_eq!(c.request("ping", json!({}))["result"], json!({}));

    let tools = c.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["find", "expand", "who_uses", "show_flow", "list_flows"]);

    let (text, err) = c.tool("find", json!({ "task": "fix the user email validation" }));
    assert!(!err);
    assert!(text.contains("EDIT POINTS") && text.contains("isValidEmail") && text.contains("users.update"), "{text}");

    let (text, err) = c.tool("expand", json!({ "symbol": "UserService.updateProfile" }));
    assert!(!err && text.contains("called by (1):") && text.contains("37 |     return this.repo.update(id, patch);"), "{text}");

    let (text, err) = c.tool("expand", json!({ "symbol": "parse" }));
    assert!(err && text.contains("matches 3 symbols"), "ambiguous names list candidates: {text}");

    let (text, err) = c.tool("who_uses", json!({ "symbol": "isValidEmail" }));
    assert!(!err && text.contains("users.create  POST /api/users") && text.contains("users.update  PATCH /api/users/:id"), "{text}");

    let (text, err) = c.tool("show_flow", json!({ "id": "orders.cancelOrder" }));
    assert!(!err && text.starts_with("orders.cancelOrder  DELETE /api/orders/:id"), "{text}");

    let (text, err) = c.tool("show_flow", json!({ "id": "orders.cancel" }));
    assert!(err && text.contains("Did you mean: orders.cancelOrder"), "{text}");

    let (text, _) = c.tool("list_flows", json!({ "filter": "orders" }));
    assert!(text.starts_with("3 flows"), "{text}");

    // Argument names an agent guesses before seeing the schema all work.
    for args in [json!({ "query": "fix the user email validation" }), json!({ "prompt": "fix the user email validation" }), json!({ "whatever": "fix the user email validation" })] {
        let (text, err) = c.tool("find", args.clone());
        assert!(!err && text.contains("isValidEmail"), "{args}: {text}");
    }
    let (text, err) = c.tool("expand", json!({ "name": "UserService.updateProfile", "include_code": false }));
    assert!(!err && text.starts_with("UserService.updateProfile"), "{text}");
    let (text, err) = c.tool("show_flow", json!({ "flow_id": "orders.cancelOrder" }));
    assert!(!err && text.starts_with("orders.cancelOrder"), "{text}");

    let (text, err) = c.tool("find", json!({}));
    assert!(err && text.contains("as `query`"), "{text}");

    let unknown = c.request("resources/list", json!({}));
    assert_eq!(unknown["error"]["code"], -32601);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn reindexes_when_source_changes() {
    let root = fixture_copy("fresh");
    let mut c = Client::start(&root);
    c.request("initialize", json!({ "protocolVersion": "2025-06-18" }));

    let (before, _) = c.tool("list_flows", json!({ "filter": "DELETE" }));
    assert!(!before.contains("/api/users/:id"), "{before}");

    let routes = root.join("src/routes/user.routes.ts");
    let mut text = std::fs::read_to_string(&routes).unwrap();
    text.push_str("userRouter.delete('/:id', requireAuth, userController.getById);\n");
    std::fs::write(&routes, text).unwrap();

    let (after, _) = c.tool("list_flows", json!({ "filter": "DELETE" }));
    assert!(after.contains("DELETE /api/users/:id"), "new route should appear without restarting: {after}");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rejects_garbage_with_a_parse_error() {
    let root = fixture_copy("garbage");
    let mut c = Client::start(&root);
    writeln!(c.stdin, "{{not json").unwrap();
    c.stdin.flush().unwrap();
    let mut line = String::new();
    c.stdout.read_line(&mut line).unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["error"]["code"], -32700);
    let _ = std::fs::remove_dir_all(&root);
}
