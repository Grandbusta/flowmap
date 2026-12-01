//! `flowmap hook`: a Claude Code `UserPromptSubmit` hook.
//!
//! Claude Code runs it on every prompt with JSON on stdin
//! (`{"prompt": "...", "cwd": "...", ...}`). When the prompt looks like a code
//! task and the index has a confident match, it prints
//! `{"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": "..."}}`
//! so the agent starts from the edit points instead of exploring. Otherwise it
//! prints nothing. It never fails the prompt: every error path exits 0 silently.
//!
//! Environment: `FLOWMAP_HOOK=off` disables it; `FLOWMAP_HOOK_DEBUG=1` logs the
//! decision to stderr.

use flowmap_core::build::{get_index, scan_dir, source_files};
use flowmap_core::format::format_query_with;
use flowmap_core::model::FeatureIndex;
use flowmap_core::query::{QueryOptions, run_query};
use flowmap_core::text::terms;
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Don't index folders that aren't JS/TS projects, or that are huge (e.g. a
/// home directory), just because a prompt was typed there.
const PROJECT_MARKERS: &[&str] = &["package.json", "tsconfig.json", "jsconfig.json", "deno.json"];
const MAX_FILES: usize = 20_000;

// Wording matters: in an agent A/B, unhedged pointers were sometimes edited
// without checking (plausible-but-wrong match -> wrong file), while the same
// pointers returned by the `find` tool were verified first. Measured on
// Directus, about 1 in 4 injected results did not contain the right file.
const PREAMBLE: &str = "flowmap (automatic, from a static index of this repo): candidate starting points for this request. \
They are usually right but not always: about 1 in 4 times the best match is plausible but wrong. \
Before editing a candidate, confirm it actually implements the behaviour the request describes \
(read it, and search for the request's key terms if unsure); if none fits, ignore these and explore as you normally would.";

const EPILOGUE: &str = "(Candidates only. `expand`, `who_uses` and `show_flow` give more detail on any of them.)";

pub const CONFIG_SNIPPET: &str = r#"{
  "hooks": {
    "UserPromptSubmit": [
      {
        "hooks": [
          { "type": "command", "command": "flowmap hook", "timeout": 15 }
        ]
      }
    ]
  }
}"#;

#[derive(Debug, PartialEq)]
pub enum Decision {
    Inject(String),
    Skip(&'static str),
}

/// Words about the conversation or the dev workflow rather than the code
/// itself ("commit and push", "run the tests", "what did you change?"). They
/// match plenty of symbols in a large codebase, so they must not count as
/// evidence that a prompt is a code task.
const WORKFLOW_WORDS: &[&str] = &[
    "commit", "commits", "push", "pull", "pr", "prs", "merge", "rebase", "branch", "diff", "review", "reviews",
    "run", "rerun", "test", "tests", "testing", "lint", "linter", "format", "formatting", "build", "ci", "pipeline",
    "change", "changes", "changed", "did", "done", "show", "write", "message", "same", "one", "last", "previous",
    "explain", "mean", "means", "meaning", "error", "file", "files", "code", "project", "repo", "readme", "docs",
    "thanks", "thank", "ok", "okay", "yes", "no", "continue", "go", "ahead", "stop", "undo", "revert", "looks", "good",
];

/// Words that signal "change the code". With one of these, a single rare
/// matching word is enough evidence; without, we need several matches.
const TASK_WORDS: &[&str] = &[
    "fix", "fixes", "fixed", "add", "adds", "implement", "support", "handle", "remove", "delete", "refactor", "rename",
    "update", "bug", "broken", "fail", "fails", "failing", "crash", "crashes", "wrong", "incorrect", "missing", "allow",
    "prevent", "validate", "enforce", "harden", "block",
];

fn has_task_intent(prompt: &str) -> bool {
    flowmap_core::text::split_words(prompt).iter().any(|w| TASK_WORDS.contains(&w.as_str()))
}

/// The prompt with workflow words removed (camelCase split, lowercased).
fn task_words(prompt: &str) -> String {
    flowmap_core::text::split_words(prompt).into_iter().filter(|w| !WORKFLOW_WORDS.contains(&w.as_str())).collect::<Vec<_>>().join(" ")
}

/// Pure decision for one prompt against an index (unit-testable).
pub fn decide(prompt: &str, index: &FeatureIndex) -> Decision {
    let p = prompt.trim();
    if p.is_empty() {
        return Decision::Skip("empty prompt");
    }
    if p.starts_with('/') || p.starts_with('!') || p.starts_with('#') {
        return Decision::Skip("slash command, shell or memory shortcut");
    }
    let intent = has_task_intent(p);
    let p = task_words(p);
    let p = p.as_str();
    let q = terms(p);
    if q.len() < 2 {
        return Decision::Skip("too few searchable words");
    }
    let r = run_query(index, p, QueryOptions { top_flows: 1, ..Default::default() });
    let Some(best) = r.hotspots.first() else { return Decision::Skip("no matching code") };
    // Confidence: the best symbol must match several of the request's words.
    // Scores are normalised per query, so they can't tell a strong match from a
    // weak one; matched-term counts can.
    // A single matched word is enough for a short change request when that word
    // is rare in the codebase ("password" in "fix the password strength rules").
    let need = if q.len() <= 5 { 2 } else { 3 };
    let rare_limit = (index.nodes.len() / 100).max(3);
    let is_rare = |t: &String| index.nodes.values().filter(|n| n.name_terms.contains(t)).count() <= rare_limit;
    let confident = best.matched.len() >= need || (intent && q.len() <= 4 && best.matched.iter().any(is_rare));
    if !confident {
        return Decision::Skip("weak match");
    }
    Decision::Inject(format!("{PREAMBLE}\n\n{}\n\n{EPILOGUE}", format_query_with(index, &r, true)))
}

fn debug(msg: &str) {
    if std::env::var("FLOWMAP_HOOK_DEBUG").is_ok_and(|v| !v.is_empty() && v != "0") {
        eprintln!("flowmap hook: {msg}");
    }
}

fn is_project(root: &Path) -> bool {
    PROJECT_MARKERS.iter().any(|m| root.join(m).is_file())
}

/// Read the hook input, decide, and print the hook output. Always returns
/// normally; problems are logged in debug mode only.
pub fn run(explicit_root: Option<PathBuf>) {
    if std::env::var("FLOWMAP_HOOK").is_ok_and(|v| v.eq_ignore_ascii_case("off") || v == "0") {
        return debug("disabled by FLOWMAP_HOOK");
    }
    let mut raw = String::new();
    if std::io::stdin().read_to_string(&mut raw).is_err() {
        return debug("could not read stdin");
    }
    let input: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => return debug(&format!("bad input JSON: {e}")),
    };
    let prompt = input.get("prompt").and_then(Value::as_str).unwrap_or("");
    let root = explicit_root
        .or_else(|| std::env::var_os("CLAUDE_PROJECT_DIR").map(PathBuf::from))
        .or_else(|| input.get("cwd").and_then(Value::as_str).map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));

    if !is_project(&root) {
        return debug(&format!("{} has no package.json/tsconfig.json: skipping", root.display()));
    }
    if source_files(&scan_dir(&root)).len() > MAX_FILES {
        return debug("too many source files: skipping");
    }
    let index = match get_index(&root) {
        Ok(ix) => ix,
        Err(e) => return debug(&format!("indexing failed: {e:#}")),
    };
    match decide(prompt, &index) {
        Decision::Skip(why) => debug(&format!("skip ({why})")),
        Decision::Inject(context) => {
            debug(&format!("inject ~{} tokens", flowmap_core::format::approx_tokens(&context)));
            let out = json!({ "hookSpecificOutput": { "hookEventName": "UserPromptSubmit", "additionalContext": context } });
            println!("{out}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> FeatureIndex {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../flowmap-core/tests/golden/fixture.index.json");
        serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
    }

    #[test]
    fn injects_for_code_tasks() {
        let ix = fixture();
        for task in ["fix the user email validation", "orders can be cancelled by other users", "fix the password strength rules"] {
            match decide(task, &ix) {
                Decision::Inject(ctx) => assert!(ctx.contains("EDIT POINTS"), "{task}: {ctx}"),
                Decision::Skip(why) => panic!("{task}: skipped ({why})"),
            }
        }
    }

    #[test]
    fn stays_quiet_otherwise() {
        let ix = fixture();
        for prompt in [
            "", "thanks!", "/compact", "!ls", "# remember to use pnpm", "yes", "what time is it in Tokyo", "write a haiku about autumn",
            "commit and push", "run the tests", "show me the diff", "what did you change?", "write a commit message for these changes",
            "password strength", "what model are you", "translate this to Spanish",
        ] {
            assert!(matches!(decide(prompt, &ix), Decision::Skip(_)), "should skip {prompt:?}");
        }
    }
}
