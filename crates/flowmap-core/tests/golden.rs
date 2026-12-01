//! Golden tests for ranking and output.
//!
//! `golden/fixture.golden.json` pins, for each query in `fixture.queries.txt` and
//! each ranker: the query terms, edit points, flows, the top-40 ranked symbols
//! (with scores) and the exact `flowmap find` text, all computed on the frozen index
//! `fixture.index.json`.
//!
//! When a ranking/format change is intentional, re-bless:
//!
//!   FLOWMAP_BLESS=1 cargo test -p flowmap-core --release --test golden
//!
//! and review the golden diff. FLOWMAP_GOLDEN_INDEX / FLOWMAP_GOLDEN_FILE point the ignored
//! `external` test at another index/golden pair (e.g. a Directus snapshot).

use flowmap_core::format::{approx_tokens, format_flow_list, format_query};
use flowmap_core::model::FeatureIndex;
use flowmap_core::query::{QueryOptions, RANKERS, run_query};
use serde_json::{Value, json};
use std::path::Path;

fn pairs(v: &Value) -> Vec<(String, f64)> {
    v.as_array().unwrap().iter().map(|p| (p[0].as_str().unwrap().to_string(), p[1].as_f64().unwrap())).collect()
}

fn same(label: &str, ours: &[(String, f64)], theirs: &[(String, f64)], failures: &mut Vec<String>) {
    let ids_ours: Vec<&str> = ours.iter().map(|p| p.0.as_str()).collect();
    let ids_theirs: Vec<&str> = theirs.iter().map(|p| p.0.as_str()).collect();
    if ids_ours != ids_theirs {
        failures.push(format!("{label}: ids differ\n  rust: {ids_ours:?}\n  ts:   {ids_theirs:?}"));
        return;
    }
    for ((id, a), (_, b)) in ours.iter().zip(theirs) {
        if (a - b).abs() > 2e-6 {
            failures.push(format!("{label}: score of {id} differs: rust {a} vs ts {b}"));
        }
    }
}

/// Current output in the golden-file format.
fn render(index: &FeatureIndex, queries: &[String]) -> Value {
    let r6 = |x: f64| (x * 1e6).round() / 1e6;
    let pairs = |v: Vec<(String, f64)>| Value::Array(v.into_iter().map(|(id, s)| json!([id, r6(s)])).collect());
    json!({
        "flowList": format_flow_list(index),
        "queries": queries.iter().map(|query| {
            let rankers: serde_json::Map<String, Value> = RANKERS.iter().map(|(ranker, _)| {
                let r = run_query(index, query, QueryOptions { ranker, ..Default::default() });
                let text = format_query(index, &r);
                (ranker.to_string(), json!({
                    "terms": r.terms,
                    "hotspots": pairs(r.hotspots.iter().map(|h| (h.node.id.clone(), h.score)).collect()),
                    "flows": pairs(r.flows.iter().map(|f| (f.flow.id.clone(), f.score)).collect()),
                    "ranked": pairs(r.ranked.iter().take(40).map(|s| (s.node.id.clone(), s.score)).collect()),
                    "tokens": approx_tokens(&text),
                    "text": text,
                }))
            }).collect();
            json!({ "query": query, "rankers": rankers })
        }).collect::<Vec<_>>(),
    })
}

fn check(index_path: &Path, golden_path: &Path, queries_path: Option<&Path>) {
    let index: FeatureIndex = serde_json::from_slice(&std::fs::read(index_path).unwrap()).unwrap();
    if std::env::var("FLOWMAP_BLESS").is_ok() {
        let queries: Vec<String> = std::fs::read_to_string(queries_path.expect("blessing needs a queries file")).unwrap().lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
        std::fs::write(golden_path, serde_json::to_string_pretty(&render(&index, &queries)).unwrap()).unwrap();
        return;
    }
    let golden: Value = serde_json::from_slice(&std::fs::read(golden_path).unwrap()).unwrap();
    let r6 = |x: f64| (x * 1e6).round() / 1e6;
    let mut failures = vec![];

    if format_flow_list(&index) != golden["flowList"].as_str().unwrap() {
        failures.push("flow list text differs".into());
    }

    for q in golden["queries"].as_array().unwrap() {
        let query = q["query"].as_str().unwrap();
        for (ranker, _) in RANKERS {
            let g = &q["rankers"][*ranker];
            let label = format!("[{ranker}] {query:?}");
            let r = run_query(&index, query, QueryOptions { ranker, ..Default::default() });

            let terms: Vec<&str> = g["terms"].as_array().unwrap().iter().map(|t| t.as_str().unwrap()).collect();
            if r.terms != terms {
                failures.push(format!("{label}: terms {:?} vs {:?}", r.terms, terms));
            }
            let hot: Vec<(String, f64)> = r.hotspots.iter().map(|h| (h.node.id.clone(), r6(h.score))).collect();
            same(&format!("{label} hotspots"), &hot, &pairs(&g["hotspots"]), &mut failures);
            let flows: Vec<(String, f64)> = r.flows.iter().map(|f| (f.flow.id.clone(), r6(f.score))).collect();
            same(&format!("{label} flows"), &flows, &pairs(&g["flows"]), &mut failures);
            let ranked: Vec<(String, f64)> = r.ranked.iter().take(40).map(|s| (s.node.id.clone(), r6(s.score))).collect();
            same(&format!("{label} ranked"), &ranked, &pairs(&g["ranked"]), &mut failures);

            let text = format_query(&index, &r);
            if text != g["text"].as_str().unwrap() {
                failures.push(format!("{label}: text differs\n--- rust\n{text}\n--- ts\n{}", g["text"].as_str().unwrap()));
            }
            if approx_tokens(&text) as u64 != g["tokens"].as_u64().unwrap_or(0) {
                failures.push(format!("{label}: token estimate differs"));
            }
        }
    }
    assert!(failures.is_empty(), "{} golden mismatches (FLOWMAP_BLESS=1 to accept intentional changes):\n{}", failures.len(), failures.join("\n\n"));
}

#[test]
fn fixture() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    check(&dir.join("fixture.index.json"), &dir.join("fixture.golden.json"), Some(&dir.join("fixture.queries.txt")));
}

#[test]
#[ignore = "needs FLOWMAP_GOLDEN_INDEX and FLOWMAP_GOLDEN_FILE (and FLOWMAP_GOLDEN_QUERIES to bless)"]
fn external() {
    let (Ok(index), Ok(golden)) = (std::env::var("FLOWMAP_GOLDEN_INDEX"), std::env::var("FLOWMAP_GOLDEN_FILE")) else {
        panic!("set FLOWMAP_GOLDEN_INDEX and FLOWMAP_GOLDEN_FILE");
    };
    let queries = std::env::var("FLOWMAP_GOLDEN_QUERIES").ok();
    check(Path::new(&index), Path::new(&golden), queries.as_deref().map(Path::new));
}

/// Precomputed query data (`prepare`) must not change a single ranking or score.
fn prepared_equals_unprepared(index_path: &Path, queries: &[String]) {
    let raw: FeatureIndex = serde_json::from_slice(&std::fs::read(index_path).unwrap()).unwrap();
    let mut raw = raw;
    raw.stats = None;
    for n in raw.nodes.values_mut() {
        n.concern_terms.clear();
        n.own_terms.clear();
        n.test_file = false;
    }
    let mut prepared = raw.clone();
    flowmap_core::query::prepare(&mut prepared);
    assert!(prepared.stats.is_some());
    for query in queries {
        for (ranker, _) in RANKERS {
            let opts = QueryOptions { ranker, ..Default::default() };
            let (a, b) = (run_query(&raw, query, opts), run_query(&prepared, query, opts));
            let key = |r: &flowmap_core::query::QueryResult| {
                (
                    r.ranked.iter().map(|s| (s.node.id.clone(), s.score.to_bits())).collect::<Vec<_>>(),
                    r.flows.iter().map(|f| (f.flow.id.clone(), f.score.to_bits())).collect::<Vec<_>>(),
                    r.hotspots.iter().map(|h| h.node.id.clone()).collect::<Vec<_>>(),
                )
            };
            assert!(key(&a) == key(&b), "[{ranker}] {query:?}: prepared index ranks differently");
            assert_eq!(format_query(&raw, &a), format_query(&prepared, &b));
        }
    }
}

#[test]
fn fixture_prepared_equals_unprepared() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let queries: Vec<String> = std::fs::read_to_string(dir.join("fixture.queries.txt")).unwrap().lines().filter(|l| !l.trim().is_empty()).map(String::from).collect();
    prepared_equals_unprepared(&dir.join("fixture.index.json"), &queries);
}

#[test]
#[ignore = "needs FLOWMAP_GOLDEN_INDEX and FLOWMAP_GOLDEN_QUERIES"]
fn external_prepared_equals_unprepared() {
    let index = std::env::var("FLOWMAP_GOLDEN_INDEX").expect("FLOWMAP_GOLDEN_INDEX");
    let queries: Vec<String> = std::fs::read_to_string(std::env::var("FLOWMAP_GOLDEN_QUERIES").expect("FLOWMAP_GOLDEN_QUERIES")).unwrap().lines().filter(|l| !l.trim().is_empty()).map(String::from).collect();
    prepared_equals_unprepared(Path::new(&index), &queries);
}
