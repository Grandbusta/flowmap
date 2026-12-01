//! Turn git history into evaluation cases: the commit subject is the task, the
//! parent-side line ranges the commit touched are the ground truth.

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::Serialize;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Hunk {
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct TruthFile {
    /// Path relative to the indexed root (the `sub` folder).
    pub file: String,
    pub hunks: Vec<Hunk>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvalCase {
    pub sha: String,
    pub parent: String,
    pub subject: String,
    pub query: String,
    pub truth: Vec<TruthFile>,
    /// New files in the commit: unknowable from the parent, reported but not scored.
    pub added: Vec<String>,
}

pub fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git").arg("-C").arg(repo).args(args).output().context("running git")?;
    if !out.status.success() {
        bail!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

struct Res {
    source: Regex,
    test: Regex,
    skip: Regex,
    pr: Regex,
    af: Regex,
    conventional: Regex,
    hunk: Regex,
}

fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| Res {
        source: Regex::new(r"\.(ts|tsx|mts|cts|js|mjs|cjs)$").unwrap(),
        test: Regex::new(r"(\.test\.|\.spec\.|__tests__/|__mocks__/|\.d\.ts$|/test/|/tests/)").unwrap(),
        skip: Regex::new(r"(?i)^(bump|dependency|dependencies|deps|update (to )?node|release|merge|revert|version|v?\d+\.\d+|chore|lint|format|typo|prettier|eslint|rename|move|refactor|cleanup|clean up|wip)\b").unwrap(),
        pr: Regex::new(r"\s*\(#\d+\)\s*$").unwrap(),
        af: Regex::new(r"^af\s*←\s*").unwrap(),
        conventional: Regex::new(r"^\w+(\([^)]*\))?!?:\s*").unwrap(),
        hunk: Regex::new(r"^@@ -(\d+)(?:,(\d+))? ").unwrap(),
    })
}

/// Non-test JS/TS source file.
pub fn is_source(p: &str) -> bool {
    res().source.is_match(p) && !res().test.is_match(p)
}

pub fn clean_subject(subject: &str) -> String {
    let r = res();
    let s = r.pr.replace(subject, "");
    let s = r.af.replace(&s, "");
    let s = r.conventional.replace(&s, "");
    s.replace('`', "").trim().to_string()
}

fn parse_hunks(diff: &str) -> Vec<Hunk> {
    diff.lines()
        .filter_map(|l| res().hunk.captures(l))
        .map(|c| {
            let start: u32 = c[1].parse().unwrap();
            let count: u32 = c.get(2).map(|m| m.as_str().parse().unwrap()).unwrap_or(1);
            // Pure insertion after line `start`: count the surrounding lines as the target.
            if count == 0 { Hunk { start, end: start + 1 } } else { Hunk { start, end: start + count - 1 } }
        })
        .collect()
}

pub struct MineOptions<'a> {
    /// Indexed sub-folder of the repo (e.g. `api`), or "" for the repo root.
    pub sub: &'a str,
    /// Source paths inside `sub` (default `src`); e.g. `app,pages,lib` for a Next.js app.
    pub src: &'a [String],
    /// Commit to mine history from (pinned so evals are reproducible).
    pub git_ref: &'a str,
    pub limit: usize,
    pub max_files: usize,
    /// Skip the newest N qualifying commits (to sample a held-out window).
    pub skip: usize,
}

pub fn mine_cases(repo: &Path, o: &MineOptions) -> Result<Vec<EvalCase>> {
    let prefix = if o.sub.is_empty() { String::new() } else { format!("{}/", o.sub.trim_end_matches('/')) };
    let src: Vec<String> = o.src.iter().map(|p| format!("{prefix}{p}")).collect();
    let n = ((o.limit + o.skip) * 12).to_string();
    let log = git(repo, &["log", "--no-merges", "--format=%H%x1f%P%x1f%s", "-n", &n, o.git_ref, "--"].into_iter().chain(src.iter().map(String::as_str)).collect::<Vec<_>>())?;
    let mut cases = vec![];
    let mut skipped = 0;

    for line in log.lines() {
        if cases.len() >= o.limit {
            break;
        }
        let mut parts = line.split('\x1f');
        let (Some(sha), Some(parents), Some(subject)) = (parts.next(), parts.next(), parts.next()) else { continue };
        if parents.is_empty() || parents.contains(' ') {
            continue;
        }
        let query = clean_subject(subject);
        if res().skip.is_match(&query) || query.split_whitespace().count() < 3 {
            continue;
        }

        let status = git(repo, &["diff", "--name-status", "-M", parents, sha, "--"].into_iter().chain(src.iter().map(String::as_str)).collect::<Vec<_>>())?;
        let (mut modified, mut added) = (vec![], vec![]);
        for s in status.lines().filter(|l| !l.is_empty()) {
            let cols: Vec<&str> = s.split('\t').collect();
            let (code, a) = (cols[0], cols.get(1).copied().unwrap_or(""));
            if (code == "M" || code.starts_with('R')) && is_source(a) {
                modified.push(a.to_string());
            } else if code == "A" && is_source(a) {
                added.push(a.to_string());
            }
        }
        if modified.is_empty() || modified.len() > o.max_files || modified.len() + added.len() > o.max_files + 3 {
            continue;
        }
        if skipped < o.skip {
            skipped += 1;
            continue;
        }
        let truth = modified
            .iter()
            .map(|f| Ok(TruthFile { file: f[prefix.len()..].to_string(), hunks: parse_hunks(&git(repo, &["diff", "-U0", parents, sha, "--", f])?) }))
            .collect::<Result<Vec<_>>>()?;
        cases.push(EvalCase {
            sha: sha.to_string(),
            parent: parents.to_string(),
            subject: subject.to_string(),
            query,
            truth,
            added: added.iter().map(|f| f[prefix.len()..].to_string()).collect(),
        });
    }
    Ok(cases)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleans_subjects() {
        assert_eq!(clean_subject("fix(api): count resize width (#28559)"), "count resize width");
        assert_eq!(clean_subject("af ← Add AI Text flow operation (#28487)"), "Add AI Text flow operation");
        assert_eq!(clean_subject("Update `/mcp` to return 405"), "Update /mcp to return 405");
        assert!(is_source("src/a/b.ts") && !is_source("src/a/b.test.ts") && !is_source("src/x.d.ts"));
    }
}
