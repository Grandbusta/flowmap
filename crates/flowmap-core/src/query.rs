//! Turning a task description into ranked edit points and flows.
//!
//! Rankings and scores are pinned by the golden tests in `tests/golden.rs`.

use crate::bm25::{bm25, bm25_with};
use crate::model::{CodeNode, FeatureIndex, Flow, IndexStats};
use crate::text::terms;
use regex::Regex;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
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

// Also tried (Dec 2026, Directus eval): a migration-file penalty and reciprocal-rank
// fusion with the BM25 file ranking. Both gained ~1 commit on the tuning set and
// nothing on held-out commits, so they were dropped.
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
    /// How sure the ranking is (scores are normalised per query, so they can't say).
    pub signals: Signals,
}

/// Query-independent evidence about how trustworthy a result is. Used by the
/// prompt hook to stay quiet when the best match is plausible but likely wrong.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Signals {
    /// Number of normalised query terms.
    pub terms: usize,
    /// Best raw (un-normalised) symbol-name score, and best raw BM25 file score.
    pub max_name_raw: f64,
    pub max_file_raw: f64,
    /// Share of query terms the top edit point matches (name, concerns or body).
    pub top_cover: f64,
    /// Share of query terms matched by any of the edit points.
    pub union_cover: f64,
    /// Top edit point's score over the second's (how clearly it wins).
    pub margin: f64,
    /// Rank of the top edit point's file in the BM25 file ranking (1 = best), or 0 if absent.
    pub top_file_bm25_rank: usize,
    /// Distinct files among the edit points.
    pub hotspot_files: usize,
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

/// The symbol's own name: the last segment of `Class.method`.
fn own_name(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Fill in the query-time data: each symbol's concern terms, own-name terms and
/// test-file flag, plus the corpus statistics (symbol and file document
/// frequencies, mean file length). Called once at index time, so a query only
/// reads them. Queries on an index without them compute the same values on the
/// fly, with identical results.
pub fn prepare(index: &mut FeatureIndex) {
    let mut name_df: BTreeMap<String, u32> = BTreeMap::new();
    for n in index.nodes.values_mut() {
        n.concern_terms = terms(&n.concerns.join(" "));
        n.own_terms = terms(own_name(&n.name));
        n.test_file = is_test_file(&n.file);
        let uniq: HashSet<&String> = n.name_terms.iter().chain(n.concern_terms.iter()).collect();
        for t in uniq {
            *name_df.entry(t.clone()).or_insert(0) += 1;
        }
    }
    let mut file_df: BTreeMap<String, u32> = BTreeMap::new();
    for f in index.files.values() {
        for t in f.tf.keys() {
            *file_df.entry(t.clone()).or_insert(0) += 1;
        }
    }
    let file_avg_len = index.files.values().map(|d| d.len as f64).sum::<f64>() / (index.files.len().max(1) as f64);
    index.stats = Some(IndexStats { name_df, file_df, file_avg_len });
}

/// A node plus its query-time data: borrowed when the index is prepared,
/// computed otherwise.
struct NodeView<'a> {
    node: &'a CodeNode,
    concern_terms: Cow<'a, [String]>,
    own_terms: Cow<'a, [String]>,
    test_file: bool,
}

/// How well a single node matches the query by name: name > concern > body.
/// `idf[i]` is the inverse document frequency of `q[i]`.
fn score_name(v: &NodeView, q: &[String], idf: &[f64]) -> (f64, Vec<String>) {
    let node = v.node;
    let mut score = 0.0;
    let mut matched = vec![];
    for (t, idf_t) in q.iter().zip(idf) {
        let mut s: f64 = 0.0;
        if node.name_terms.contains(t) {
            s = 2.0;
        }
        if v.concern_terms.contains(t) {
            s = s.max(1.0);
        }
        if s == 0.0 && node.body_terms.contains(t) {
            s = 0.5;
        }
        if s > 0.0 {
            matched.push(t.clone());
        }
        score += s * idf_t;
    }
    // Several request words in the symbol's *own* name ("isValidEmail" for "email
    // validation") is the strongest single signal we have lexically.
    let in_own: Vec<f64> = q.iter().zip(idf).filter(|(t, _)| v.own_terms.contains(t)).map(|(_, i)| *i).collect();
    if in_own.len() >= 2 {
        score += in_own.iter().sum::<f64>();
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

    let views: Vec<NodeView<'a>> = match &index.stats {
        Some(_) => index
            .nodes
            .values()
            .map(|n| NodeView { node: n, concern_terms: Cow::Borrowed(&n.concern_terms), own_terms: Cow::Borrowed(&n.own_terms), test_file: n.test_file })
            .collect(),
        None => index
            .nodes
            .values()
            .map(|n| NodeView {
                node: n,
                concern_terms: Cow::Owned(terms(&n.concerns.join(" "))),
                own_terms: Cow::Owned(terms(own_name(&n.name))),
                test_file: is_test_file(&n.file),
            })
            .collect(),
    };

    // Inverse document frequency over symbol name + concern terms: a context word
    // like "user" that appears all over the codebase counts for less than "email".
    let df_of: Box<dyn Fn(&str) -> f64> = match &index.stats {
        Some(st) => Box::new(|t: &str| st.name_df.get(t).copied().unwrap_or(0) as f64),
        None => {
            let mut df: HashMap<&str, u32> = HashMap::new();
            for v in &views {
                let uniq: HashSet<&String> = v.node.name_terms.iter().chain(v.concern_terms.iter()).collect();
                for t in uniq {
                    *df.entry(t.as_str()).or_insert(0) += 1;
                }
            }
            let df: HashMap<String, u32> = df.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
            Box::new(move |t: &str| df.get(t).copied().unwrap_or(0) as f64)
        }
    };
    let n = views.len() as f64;
    let idf: Vec<f64> = q.iter().map(|t| (1.0 + n / (1.0 + df_of(t))).ln()).collect();

    let name_scores: Vec<(f64, Vec<String>)> = views.iter().map(|v| score_name(v, &q, &idf)).collect();
    let max_name = max_or_tiny(name_scores.iter().map(|s| s.0));

    let file_scores = if w.file == 0.0 && w.body == 0.0 {
        HashMap::new()
    } else if let Some(st) = &index.stats {
        bm25_with(&index.files, &q, |t| st.file_df.get(t).copied().unwrap_or(0) as f64, st.file_avg_len)
    } else {
        bm25(&index.files, &q)
    };
    let max_file = max_or_tiny(file_scores.values().copied());

    let mut node_scores: Vec<ScoredNode<'a>> = Vec::with_capacity(views.len());
    let mut score_by_id: HashMap<&str, f64> = HashMap::with_capacity(views.len());
    for (v, (name_score, name_matched)) in views.iter().zip(name_scores) {
        let node = v.node;
        let f = file_scores.get(&node.file).copied().unwrap_or(0.0) / max_file;
        let used: Vec<&String> = q.iter().filter(|t| node.body_terms.contains(t) || node.name_terms.contains(t)).collect();
        let body_cov = used.len() as f64 / q.len().max(1) as f64;
        let mut score = w.name * (name_score / max_name) + w.file * f + w.body * f * body_cov;
        if v.test_file {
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
            for (t, idf_t) in q.iter().zip(&idf) {
                let tw = flow.terms.get(t).copied().unwrap_or(0.0);
                if tw > 0.0 {
                    matched.push(t.clone());
                }
                s += tw * idf_t;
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

    let signals = {
        let qn = q.len().max(1) as f64;
        let mut union: HashSet<&String> = HashSet::new();
        for h in &hotspots {
            union.extend(h.matched.iter());
        }
        let mut bm: Vec<(&String, &f64)> = file_scores.iter().collect();
        bm.sort_by(|a, b| b.1.total_cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let top_file = hotspots.first().map(|h| h.node.file.as_str());
        Signals {
            terms: q.len(),
            max_name_raw: if max_name > 1e-9 { max_name } else { 0.0 },
            max_file_raw: if max_file > 1e-9 { max_file } else { 0.0 },
            top_cover: hotspots.first().map_or(0.0, |h| h.matched.len() as f64 / qn),
            union_cover: union.len() as f64 / qn,
            margin: match (hotspots.first(), hotspots.get(1)) {
                (Some(a), Some(b)) if b.score > 0.0 => a.score / b.score,
                (Some(_), _) => 10.0,
                _ => 0.0,
            },
            top_file_bm25_rank: top_file.and_then(|f| bm.iter().position(|(k, _)| k.as_str() == f)).map_or(0, |i| i + 1),
            hotspot_files: hotspots.iter().map(|h| h.node.file.as_str()).collect::<HashSet<_>>().len(),
        }
    };
    QueryResult { query: query.to_string(), terms: q, hotspots, flows, starred, ranked, signals }
}
