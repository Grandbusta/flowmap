//! The index model. On disk it is postcard-encoded behind a small header (see
//! `build::save_index`); `flowmap export` prints it as JSON with camelCase fields.
//!
//! Maps are `BTreeMap` so the written index (and every ranking tie-break that
//! iterates it) is deterministic.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Bumped whenever the model changes shape: older index files are rebuilt, never misread.
pub const INDEX_VERSION: u32 = 9;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeNode {
    pub id: String,
    /// Qualified display name, e.g. `UserService.updateProfile`.
    pub name: String,
    /// `function` | `method` | `object` | `anonymous`
    pub kind: String,
    /// Path relative to the indexed root.
    pub file: String,
    pub start: u32,
    pub end: u32,
    pub signature: String,
    /// `route` | `middleware` | `controller` | `validation` | `service` | `data` | `util` | `other`
    pub layer: String,
    pub concerns: Vec<String>,
    /// Ids this node calls or references, in source order.
    pub calls: Vec<String>,
    /// Normalised search terms from the name and file path.
    pub name_terms: Vec<String>,
    /// Normalised terms from identifiers used in the body (weaker signal).
    pub body_terms: Vec<String>,
    /// Flow ids this node appears in.
    pub flows: Vec<String>,
    /// Precomputed for queries (see `query::prepare`): normalised terms of
    /// `concerns`, of the symbol's own (last) name segment, and whether it lives
    /// in a test file. Empty/false in indexes written before they existed.
    #[serde(default)]
    pub concern_terms: Vec<String>,
    #[serde(default)]
    pub own_terms: Vec<String>,
    #[serde(default)]
    pub test_file: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowStep {
    pub id: String,
    pub depth: u32,
    /// `middleware` | `arg` | `handler` | `call`
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Flow {
    pub id: String,
    pub kind: String,
    pub method: String,
    pub path: String,
    pub file: String,
    pub line: u32,
    pub steps: Vec<FlowStep>,
    /// term -> weight, used for ranking flows against a query.
    pub terms: BTreeMap<String, f64>,
}

/// Term counts of one source file (path + contents), for the BM25 file prior.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileTerms {
    pub len: usize,
    pub tf: BTreeMap<String, u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureIndex {
    pub version: u32,
    pub root: String,
    pub generated_at: String,
    pub nodes: BTreeMap<String, CodeNode>,
    pub flows: Vec<Flow>,
    #[serde(default)]
    pub files: BTreeMap<String, FileTerms>,
    /// Corpus statistics the ranking needs, computed once at index time.
    #[serde(default)]
    pub stats: Option<IndexStats>,
}

/// Document frequencies, precomputed so a query doesn't rescan every symbol and file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexStats {
    /// term -> number of symbols whose name or concern terms contain it.
    pub name_df: BTreeMap<String, u32>,
    /// term -> number of files containing it (BM25).
    pub file_df: BTreeMap<String, u32>,
    /// Mean file length in terms (BM25).
    pub file_avg_len: f64,
}
