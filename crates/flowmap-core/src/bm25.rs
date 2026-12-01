//! Okapi BM25 over per-document term counts: rewards documents that mention the
//! query terms (with diminishing returns), weights rare terms above common ones,
//! and normalises for document length.

use crate::model::FileTerms;
use crate::text::doc_terms;
use std::collections::{BTreeMap, HashMap};

pub const K1: f64 = 1.2;
pub const B: f64 = 0.75;

pub fn file_terms(text: &str) -> FileTerms {
    let (len, tf) = doc_terms(text);
    FileTerms { len, tf: tf.into_iter().collect() }
}

/// Score every document with a positive match. Keys are document ids (file paths).
pub fn bm25(docs: &BTreeMap<String, FileTerms>, query_terms: &[String]) -> HashMap<String, f64> {
    let avg_len = docs.values().map(|d| d.len as f64).sum::<f64>() / (docs.len() as f64).max(1.0);
    bm25_with(docs, query_terms, |t| docs.values().filter(|d| d.tf.contains_key(t)).count() as f64, avg_len)
}

/// BM25 with document frequencies and mean length supplied (precomputed at index time).
pub fn bm25_with(docs: &BTreeMap<String, FileTerms>, query_terms: &[String], df: impl Fn(&str) -> f64, avg_len: f64) -> HashMap<String, f64> {
    let n = docs.len() as f64;
    let idf: Vec<f64> = query_terms
        .iter()
        .map(|t| {
            let df = df(t);
            (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
        })
        .collect();

    let mut scores = HashMap::new();
    for (key, d) in docs {
        let mut s = 0.0;
        for (t, idf) in query_terms.iter().zip(&idf) {
            let Some(&f) = d.tf.get(t) else { continue };
            let f = f as f64;
            s += idf * ((f * (K1 + 1.0)) / (f + K1 * (1.0 - B + (B * d.len as f64) / avg_len)));
        }
        if s > 0.0 {
            scores.insert(key.clone(), s);
        }
    }
    scores
}

/// Rank documents best-first (ties broken by key for determinism).
pub fn rank(docs: &BTreeMap<String, FileTerms>, query_terms: &[String]) -> Vec<String> {
    let scores = bm25(docs, query_terms);
    let mut v: Vec<(&String, &f64)> = scores.iter().collect();
    v.sort_by(|a, b| b.1.total_cmp(a.1).then_with(|| a.0.cmp(b.0)));
    v.into_iter().map(|(k, _)| k.clone()).collect()
}
