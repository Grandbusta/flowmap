//! Runs `flowmap hook` the way Claude Code does: hook JSON on stdin, hook JSON
//! (or nothing) on stdout, always exit 0.

use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_name() == ".flowmap" {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

fn temp(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("flowmap-hook-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    p
}

/// Run the hook; returns (stdout, exit code).
fn hook(stdin: &str, env: &[(&str, &str)]) -> (String, i32) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_flowmap"));
    cmd.arg("hook").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).env_remove("CLAUDE_PROJECT_DIR");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (String::from_utf8(out.stdout).unwrap(), out.status.code().unwrap_or(-1))
}

fn input(prompt: &str, cwd: &Path) -> String {
    json!({ "session_id": "t", "hook_event_name": "UserPromptSubmit", "prompt": prompt, "cwd": cwd }).to_string()
}

#[test]
fn injects_context_for_a_code_task() {
    let root = temp("task");
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/express-app"), &root);

    let (out, code) = hook(&input("fix the user email validation", &root), &[]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("not JSON ({e}): {out:?}"));
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
    let ctx = v["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(ctx.starts_with("flowmap (automatic") && ctx.contains("isValidEmail") && ctx.contains("confirm it actually implements"), "{ctx}");

    // CLAUDE_PROJECT_DIR wins over the prompt's cwd.
    let (out, _) = hook(&input("fix the user email validation", Path::new("/")), &[("CLAUDE_PROJECT_DIR", root.to_str().unwrap())]);
    assert!(out.contains("isValidEmail"));

    // Chat and disabled hooks stay silent.
    assert_eq!(hook(&input("commit and push", &root), &[]), (String::new(), 0));
    assert_eq!(hook(&input("fix the user email validation", &root), &[("FLOWMAP_HOOK", "off")]), (String::new(), 0));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn never_breaks_the_prompt() {
    // Not a JS/TS project: silent, and nothing gets written there.
    let plain = temp("plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("notes.txt"), "fix the user email validation").unwrap();
    assert_eq!(hook(&input("fix the user email validation", &plain), &[]), (String::new(), 0));
    assert!(!plain.join(".flowmap").exists());

    // Garbage and empty input: silent, exit 0.
    assert_eq!(hook("{not json", &[]), (String::new(), 0));
    assert_eq!(hook("", &[]), (String::new(), 0));
    let _ = std::fs::remove_dir_all(&plain);
}
