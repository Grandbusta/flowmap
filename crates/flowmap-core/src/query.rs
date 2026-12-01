//! Turning a task description into ranked edit points and flows.
//!
//! Rankings and scores are pinned by the golden tests in `tests/golden.rs`.

use crate::bm25::bm25;
use crate::model::{CodeNode, FeatureIndex, Flow};
use crate::text::terms;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// How the final symbol score mixes signals (each normalised to 0..1 first):
///  - name: symbol-name / concern match (precise, low recall)
///  - file: BM25 of the symbol's file (high recall: words in bodies and paths count)
///  - body: share of query words used inside the symbol, scaled by the file score,
///    so the right function *within* a relevant file rises to the top
#[derive(Debug, Clone, Copy)]
pub struct RankWeights {
    pub name: f64,
    pub file: f64,
    pub body: f64,
}

pub const RANKERS: &[(&str, RankWeights)] = &[
    ("names", RankWeights { name: 1.0, file: 0.0, body: 0.0 }),
    ("hybrid", RankWeights { name: 0.45, file: 0.35, body: 0.2 }),
    ("hybrid-file", RankWeights { name: 0.3, file: 0.45, body: 0.25 }),
];

pub const DEFAULT_RANKER: &str = "hybrid";

pub fn ranker(name: &str) -> Option<RankWeights> {
    RANKERS.iter().find(|(n, _)| *n == name).map(|(_, w)| *w)
}

pub fn is_test_file(path: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(\.test\.|\.spec\.|__tests__/|__mocks__/|/tests?/)").unwrap()).is_match(path)
}

#[derive(Debug, Clone)]
pub struct ScoredNode<'a> {
    pub node: &'a CodeNode,
    pub score: f64,
    pub matched: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ScoredFlow<'a> {
    pub flow: &'a Flow,
    pub score: f64,
    pub matched: Vec<String>,
}

#[derive(Debug)]
pub struct QueryResult<'a> {
    pub query: String,
    pub terms: Vec<String>,
    pub hotspots: Vec<ScoredNode<'a>>,
    pub flows: Vec<ScoredFlow<'a>>,
    /// Node ids marked as likely edit points.
    pub starred: HashSet<String>,
    /// Every node with a positive score, best first.
    pub ranked: Vec<ScoredNode<'a>>,
}

#[derive(Debug, Clone, Copy)]
pub struct QueryOptions<'r> {
    pub top_flows: usize,
    pub top_nodes: usize,
    pub ranker: &'r str,
}

impl Default for QueryOptions<'_> {
    fn default() -> Self {
        QueryOptions { top_flows: 3, top_nodes: 5, ranker: DEFAULT_RANKER }
    }
}

/// Inverse document frequency over node name + concern terms: a context word like
/// "user" that appears all over the codebase counts for less than "email".
struct Idf {
    df: HashMap<String, usize>,
    n: f64,
}

impl Idf {
    fn of(&self, t: &str) -> f64 {
        (1.0 + self.n / (1.0 + *self.df.get(t).unwrap_or(&0) as f64)).ln()
    }
}

/// How well a single node matches the query by name: name > concern > body.
fn score_name(node: &CodeNode, concern_terms: &[String], q: &[String], idf: &Idf) -> (f64, Vec<String>) {
    let own: HashSet<&str> = node.name_terms.iter().map(String::as_str).collect();
    let body: HashSet<&str> = node.body_terms.iter().map(String::as_str).collect();
    let mut score = 0.0;
    let mut matched = vec![];
    for t in q {
        let mut s: f64 = 0.0;
        if own.contains(t.as_str()) {
            s = 2.0;
        }
        if concern_terms.contains(t) {
            s = s.max(1.0);
        }
        if s == 0.0 && body.contains(t.as_str()) {
            s = 0.5;
        }
        if s > 0.0 {
            matched.push(t.clone());
        }
        score += s * idf.of(t);
    }
    // Several request words in the symbol's *own* name ("isValidEmail" for "email
    // validation") is the strongest single signal we have lexically.
    let own_name = terms(node.name.rsplit('.').next().unwrap_or(&node.name));
    let in_own: Vec<&String> = q.iter().filter(|t| own_name.contains(t)).collect();
    if in_own.len() >= 2 {
        score += in_own.iter().map(|t| idf.of(t)).sum::<f64>();
    }
    // Prefer nodes that cover more of the request (softly), and real code over containers.
    score *= 0.5 + (0.5 * matched.len() as f64) / (q.len().max(1) as f64);
    if node.kind == "object" {
        score *= 0.6;
    }
    (score, matched)
}

fn max_or_tiny(it: impl Iterator<Item = f64>) -> f64 {
    it.fold(1e-9, f64::max)
}

pub fn run_query<'a>(index: &'a FeatureIndex, query: &str, opts: QueryOptions) -> QueryResult<'a> {
    let q = terms(query);
    let w = ranker(opts.ranker).unwrap_or_else(|| ranker(DEFAULT_RANKER).unwrap());

    // Per-node concern terms are used twice (idf + scoring): compute once.
    let nodes: Vec<&CodeNode> = index.nodes.values().collect();
    let concern_terms: Vec<Vec<String>> = nodes.iter().map(|n| terms(&n.concerns.join(" "))).collect();

    let mut df: HashMap<String, usize> = HashMap::new();
    for (n, ct) in nodes.iter().zip(&concern_terms) {
        let uniq: HashSet<&String> = n.name_terms.iter().chain(ct.iter()).collect();
        for t in uniq {
            *df.entry(t.clone()).or_insert(0) += 1;
        }
    }
    let idf = Idf { df, n: nodes.len() as f64 };

    let name_scores: Vec<(f64, Vec<String>)> = nodes.iter().zip(&concern_terms).map(|(n, ct)| score_name(n, ct, &q, &idf)).collect();
    let max_name = max_or_tiny(name_scores.iter().map(|s| s.0));

    let file_scores = if w.file > 0.0 || w.body > 0.0 { bm25(&index.files, &q) } else { HashMap::new() };
    let max_file = max_or_tiny(file_scores.values().copied());

    let mut node_scores: Vec<ScoredNode<'a>> = Vec::with_capacity(nodes.len());
    let mut score_by_id: HashMap<&str, f64> = HashMap::with_capacity(nodes.len());
    for (node, (name_score, name_matched)) in nodes.iter().zip(name_scores) {
        let f = file_scores.get(&node.file).copied().unwrap_or(0.0) / max_file;
        let used: Vec<&String> = q.iter().filter(|t| node.body_terms.contains(t) || node.name_terms.contains(t)).collect();
        let body_cov = used.len() as f64 / q.len().max(1) as f64;
        let mut score = w.name * (name_score / max_name) + w.file * f + w.body * f * body_cov;
        if is_test_file(&node.file) {
            score *= 0.3;
        }
        if node.kind == "object" {
            score *= 0.6;
        }
        let mut matched = name_matched;
        for t in used {
            if !matched.contains(t) {
                matched.push(t.clone());
            }
        }
        score_by_id.insert(node.id.as_str(), score);
        node_scores.push(ScoredNode { node, score, matched });
    }

    // ---- flows: route words count a little, the best code they contain counts most.
    let route_scores: Vec<(f64, Vec<String>)> = index
        .flows
        .iter()
        .map(|flow| {
            let mut s = 0.0;
            let mut matched = vec![];
            for t in &q {
                let tw = flow.terms.get(t).copied().unwrap_or(0.0);
                if tw > 0.0 {
                    matched.push(t.clone());
                }
                s += tw * idf.of(t);
            }
            (s * (matched.len() as f64 / q.len().max(1) as f64), matched)
        })
        .collect();
    let max_route = max_or_tiny(route_scores.iter().map(|r| r.0));
    let max_node = max_or_tiny(node_scores.iter().map(|s| s.score));

    let mut flows: Vec<ScoredFlow<'a>> = index
        .flows
        .iter()
        .zip(route_scores)
        .map(|(flow, (route, matched))| {
            let mut seen = HashSet::new();
            let mut step_scores: Vec<f64> = flow
                .steps
                .iter()
                .filter(|st| seen.insert(st.id.as_str()))
                .map(|st| score_by_id.get(st.id.as_str()).copied().unwrap_or(0.0) / max_node)
                .collect();
            step_scores.sort_by(|a, b| b.total_cmp(a));
            let best = step_scores.first().copied().unwrap_or(0.0);
            let next = step_scores.get(1).copied().unwrap_or(0.0) + step_scores.get(2).copied().unwrap_or(0.0);
            ScoredFlow { flow, score: 0.3 * (route / max_route) + best + next * 0.25, matched }
        })
        .filter(|f| f.score > 0.05)
        .collect();
    flows.sort_by(|a, b| b.score.total_cmp(&a.score));
    flows.truncate(opts.top_flows);

    // ---- hotspots: best nodes anywhere, so code outside traced flows still surfaces.
    let mut ranked: Vec<ScoredNode<'a>> = node_scores.into_iter().filter(|s| s.score > 0.0).collect();
    ranked.sort_by(|a, b| b.score.total_cmp(&a.score)); // stable: ties keep index (id) order
    let top = ranked.first().map(|s| s.score).unwrap_or(0.0);
    let mut per_file: HashMap<&str, usize> = HashMap::new();
    let mut hotspots = vec![];
    for s in &ranked {
        if hotspots.len() >= opts.top_nodes || s.score < top * 0.5 {
            break;
        }
        let count = per_file.entry(s.node.file.as_str()).or_insert(0);
        // At most 2 edit points per file, so the list spreads over the likely files.
        if s.node.kind == "object" || *count >= 2 {
            continue;
        }
        *count += 1;
        hotspots.push(s.clone());
    }
    let starred = hotspots.iter().map(|h| h.node.id.clone()).collect();

    QueryResult { query: query.to_string(), terms: q, hotspots, flows, starred, ranked }
}
