//! Replay git history against the index.
//!
//!   flowmap-eval --repo eval/repos/directus --sub api [--src src] [--ref SHA] [--limit 60] [--skip 0]
//!           [--max-files 5] [--jobs 4] [--out eval/results/run.json]
//!
//! For each mined commit: export its parent's source with `git archive` (the
//! clone's checkout is never touched), index it, ask the commit subject through
//! every ranker in `RANKERS`, and compare what each points at with what the
//! commit changed. A BM25 whole-file baseline (≈ smart grep) runs alongside.

mod mine;
mod summary;

use anyhow::{Context, Result, bail};
use flowmap_core::build::build_index;
use flowmap_core::bm25;
use flowmap_core::format::{approx_tokens, format_query};
use flowmap_core::model::{CodeNode, FeatureIndex, FileTerms};
use flowmap_core::query::{QueryOptions, RANKERS, run_query};
use mine::{EvalCase, git, is_source, mine_cases};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

/// An agent that hasn't found it after this many reads counts as a miss.
pub const MAX_READ: usize = 10;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RankMetrics {
    pub rank_of_first: Option<usize>,
    pub recall5: f64,
    pub recall10: f64,
    pub cost_to_first: Option<usize>,
    pub top: Vec<String>,
    /// flowmap only
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_hit5: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_hit10: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaseResult {
    pub sha: String,
    pub query: String,
    pub truth_files: Vec<String>,
    pub in_index: bool,
    pub in_flow: bool,
    pub flowmap: BTreeMap<String, RankMetrics>,
    pub bm25: RankMetrics,
    pub truth_full_tokens: usize,
    pub index_ms: u128,
}

fn uniq<T: Eq + std::hash::Hash + Clone>(xs: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut seen = HashSet::new();
    xs.into_iter().filter(|x| seen.insert(x.clone())).collect()
}

/// Write `<sub>/<src...>` of `rev` into `dest` without touching the clone's working tree.
fn export_snapshot(repo: &Path, rev: &str, sub: &str, src: &[String], dest: &Path) -> Result<PathBuf> {
    if dest.exists() {
        std::fs::remove_dir_all(dest)?;
    }
    std::fs::create_dir_all(dest)?;
    // only paths that exist at this commit (git archive fails on a missing one)
    let paths: Vec<String> = src
        .iter()
        .map(|p| if sub.is_empty() { p.clone() } else { format!("{sub}/{p}") })
        .filter(|p| Command::new("git").arg("-C").arg(repo).args(["cat-file", "-e", &format!("{rev}:{p}")]).status().is_ok_and(|s| s.success()))
        .collect();
    if paths.is_empty() {
        bail!("none of {src:?} exists at {rev}");
    }
    let path = paths.join(" ");
    let mut archive = Command::new("git").arg("-C").arg(repo).args(["archive", "--format=tar", rev, "--"]).args(&paths).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let tar = Command::new("tar").arg("-x").arg("-C").arg(dest).stdin(archive.stdout.take().unwrap()).status()?;
    let st = archive.wait()?;
    if !st.success() || !tar.success() {
        bail!("git archive {rev} -- {path} failed");
    }
    Ok(if sub.is_empty() { dest.to_path_buf() } else { dest.join(sub) })
}

fn overlaps(n: &CodeNode, start: u32, end: u32) -> bool {
    n.start <= end && start <= n.end
}

fn evaluate(c: &EvalCase, root: &Path) -> Result<CaseResult> {
    let t0 = Instant::now();
    let (index, _) = build_index(root)?;
    let index_ms = t0.elapsed().as_millis();

    let mut cache: HashMap<String, String> = HashMap::new();
    let mut read = |f: &str| -> String { cache.entry(f.to_string()).or_insert_with(|| std::fs::read_to_string(root.join(f)).unwrap_or_default()).clone() };

    let truth_files: Vec<String> = c.truth.iter().map(|t| t.file.clone()).collect();
    let truth_set: HashSet<&str> = truth_files.iter().map(String::as_str).collect();
    let hits_truth_span = |n: &CodeNode| c.truth.iter().any(|t| t.file == n.file && t.hunks.iter().any(|h| overlaps(n, h.start, h.end)));
    let recall = |files: &[String], k: usize| truth_files.iter().filter(|f| files.iter().take(k).any(|x| x == *f)).count() as f64 / truth_files.len() as f64;
    let keep = |n: &&CodeNode| is_source(&n.file);

    let mut flowmap = BTreeMap::new();
    for (ranker, _) in RANKERS {
        let r = run_query(&index, &c.query, QueryOptions { ranker, ..Default::default() });
        let output_tokens = approx_tokens(&format_query(&index, &r));
        // The order an agent would follow: edit points, then further ranked symbols. Flow
        // steps come last: they are context (generic middleware such as `useCollection`
        // sits on many flows), not places an agent opens first.
        let order_ids = uniq(
            r.hotspots
                .iter()
                .map(|h| h.node.id.as_str())
                .chain(r.ranked.iter().map(|s| s.node.id.as_str()))
                .chain(r.flows.iter().flat_map(|f| f.flow.steps.iter().map(|s| s.id.as_str()))),
        );
        let node_order: Vec<&CodeNode> = order_ids.iter().filter_map(|id| index.nodes.get(*id)).filter(keep).collect();
        let files = uniq(node_order.iter().map(|n| n.file.clone()));
        let rank = files.iter().position(|f| truth_set.contains(f.as_str()));

        let mut cost = output_tokens;
        let mut cost_to_first = None;
        for n in node_order.iter().take(MAX_READ) {
            let text = read(&n.file);
            let span: String = text.lines().skip(n.start.saturating_sub(1) as usize).take((n.end + 1 - n.start) as usize).collect::<Vec<_>>().join("\n");
            cost += approx_tokens(&span);
            if truth_set.contains(n.file.as_str()) {
                cost_to_first = Some(cost);
                break;
            }
        }
        let hot: Vec<&CodeNode> = r.hotspots.iter().map(|h| h.node).filter(keep).collect();
        flowmap.insert(
            ranker.to_string(),
            RankMetrics {
                rank_of_first: rank.map(|r| r + 1),
                recall5: recall(&files, 5),
                recall10: recall(&files, 10),
                cost_to_first,
                top: files.iter().take(5).cloned().collect(),
                span_hit5: Some(hot.iter().take(5).any(|n| hits_truth_span(n))),
                span_hit10: Some(node_order.iter().take(10).any(|n| hits_truth_span(n))),
                output_tokens: Some(output_tokens),
            },
        );
    }

    // ---- BM25 baseline over the same source files, built from raw text
    let src_files: Vec<String> = uniq(index.nodes.values().map(|n| n.file.clone())).into_iter().filter(|f| is_source(f)).collect();
    let docs: BTreeMap<String, FileTerms> = src_files.iter().map(|f| (f.clone(), bm25::file_terms(&format!("{f} {}", read(f))))).collect();
    let q = flowmap_core::text::terms(&c.query);
    let bm_files = bm25::rank(&docs, &q);
    let bm_rank = bm_files.iter().position(|f| truth_set.contains(f.as_str()));
    let bm_cost = bm_rank.filter(|&r| r < MAX_READ).map(|r| bm_files.iter().take(r + 1).map(|f| approx_tokens(&read(f))).sum());

    let indexed: HashSet<&str> = src_files.iter().map(String::as_str).collect();
    let flow_files: HashSet<&str> = index.flows.iter().flat_map(|f| f.steps.iter().filter_map(|s| index.nodes.get(&s.id).map(|n| n.file.as_str()))).collect();
    let truth_full_tokens = truth_files.iter().map(|f| approx_tokens(&read(f))).sum();

    Ok(CaseResult {
        sha: c.sha[..9].to_string(),
        query: c.query.clone(),
        in_index: truth_files.iter().any(|f| indexed.contains(f.as_str())),
        in_flow: truth_files.iter().any(|f| flow_files.contains(f.as_str())),
        flowmap,
        bm25: RankMetrics {
            rank_of_first: bm_rank.map(|r| r + 1),
            recall5: recall(&bm_files, 5),
            recall10: recall(&bm_files, 10),
            cost_to_first: bm_cost,
            top: bm_files.iter().take(5).cloned().collect(),
            span_hit5: None,
            span_hit10: None,
            output_tokens: None,
        },
        truth_files,
        truth_full_tokens,
        index_ms,
    })
}

#[allow(dead_code)]
fn _assert_send(_: &FeatureIndex) {}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let repo = PathBuf::from(arg(&args, "--repo").unwrap_or_else(|| "eval/repos/directus".into())).canonicalize().context("--repo")?;
    let sub = arg(&args, "--sub").unwrap_or_default();
    let src: Vec<String> = arg(&args, "--src").unwrap_or_else(|| "src".into()).split(',').map(|p| p.trim().trim_end_matches('/').to_string()).filter(|p| !p.is_empty()).collect();
    let limit: usize = arg(&args, "--limit").map(|v| v.parse()).transpose()?.unwrap_or(40);
    let skip: usize = arg(&args, "--skip").map(|v| v.parse()).transpose()?.unwrap_or(0);
    let max_files: usize = arg(&args, "--max-files").map(|v| v.parse()).transpose()?.unwrap_or(5);
    let jobs: usize = arg(&args, "--jobs").map(|v| v.parse()).transpose()?.unwrap_or(4);
    let repo_name = repo.file_name().unwrap().to_string_lossy().to_string();
    let out = PathBuf::from(arg(&args, "--out").unwrap_or_else(|| format!("eval/results/{repo_name}.json")));
    let work = PathBuf::from(arg(&args, "--work").unwrap_or_else(|| format!("eval/work/{repo_name}")));
    // Pin history: resolve the ref once so the case set can't drift during or between runs.
    let git_ref = git(&repo, &["rev-parse", &arg(&args, "--ref").unwrap_or_else(|| "HEAD".into())])?.trim().to_string();

    let cases = mine_cases(&repo, &mine::MineOptions { sub: &sub, src: &src, git_ref: &git_ref, limit, max_files, skip })?;
    eprintln!("Mined {} cases from {repo_name} at {} (skip {skip})", cases.len(), &git_ref[..9]);

    let pool = rayon::ThreadPoolBuilder::new().num_threads(jobs).build()?;
    let done = std::sync::atomic::AtomicUsize::new(0);
    let total = cases.len();
    let results: Vec<Option<CaseResult>> = pool.install(|| {
        cases
            .par_iter()
            .map(|c| {
                let dest = work.join(&c.sha[..12]);
                let res = export_snapshot(&repo, &c.parent, &sub, &src, &dest).and_then(|root| evaluate(c, &root));
                let _ = std::fs::remove_dir_all(&dest);
                let i = done.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                match res {
                    Ok(r) => {
                        let ranks: Vec<String> = r.flowmap.iter().map(|(k, v)| format!("{k}={}", v.rank_of_first.map_or("–".into(), |x| x.to_string()))).collect();
                        eprintln!("[{i}/{total}] {} {} bm25={} {}", r.sha, ranks.join(" "), r.bm25.rank_of_first.map_or("–".into(), |x| x.to_string()), c.query.chars().take(60).collect::<String>());
                        Some(r)
                    }
                    Err(e) => {
                        eprintln!("[{i}/{total}] {} FAILED: {e:#}", &c.sha[..9]);
                        None
                    }
                }
            })
            .collect()
    });
    // Keep mining order (newest first) regardless of completion order.
    let results: Vec<CaseResult> = results.into_iter().flatten().collect();

    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&out, serde_json::to_vec_pretty(&results)?)?;
    let title = if sub.is_empty() { repo_name } else { format!("{repo_name}/{sub}") };
    let md = summary::summarize(&results, &format!("{title} @ {} (skip {skip})", &git_ref[..9]));
    std::fs::write(out.with_extension("md"), &md)?;
    println!("{}", md.split("\n## Cases").next().unwrap());
    Ok(())
}
