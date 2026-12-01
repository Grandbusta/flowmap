//! Markdown summary of an eval run.

use crate::{CaseResult, MAX_READ, RankMetrics};

const K: [usize; 4] = [1, 3, 5, 10];

fn pct(x: f64) -> String {
    format!("{}%", (x * 100.0).round() as i64)
}

fn median(mut xs: Vec<usize>) -> String {
    if xs.is_empty() {
        return "–".into();
    }
    xs.sort_unstable();
    xs[xs.len() / 2].to_string()
}

fn mean(xs: impl Iterator<Item = f64>) -> f64 {
    let v: Vec<f64> = xs.collect();
    v.iter().sum::<f64>() / (v.len().max(1) as f64)
}

fn hit_at(rank: Option<usize>, k: usize) -> bool {
    rank.is_some_and(|r| r <= k)
}

/// A ranked system in the report: one flowmap ranker, or the BM25 baseline.
enum System {
    Flowmap(String),
    Bm25,
}

impl System {
    fn of<'r>(&self, r: &'r CaseResult) -> &'r RankMetrics {
        match self {
            System::Flowmap(name) => &r.flowmap[name],
            System::Bm25 => &r.bm25,
        }
    }
}

pub fn summarize(results: &[CaseResult], title: &str) -> String {
    let n = results.len().max(1) as f64;
    let rankers: Vec<String> = results.first().map(|r| r.flowmap.keys().cloned().collect()).unwrap_or_default();
    let mut systems: Vec<(String, System)> = rankers.iter().map(|name| (format!("flowmap · {name}"), System::Flowmap(name.clone()))).collect();
    systems.push(("BM25 whole files".into(), System::Bm25));

    let mut out = vec![
        format!("# Eval: {title}"),
        String::new(),
        format!(
            "{} commits · median index time {}ms · {} with no truth file in the index",
            results.len(),
            median(results.iter().map(|r| r.index_ms as usize).collect()),
            results.iter().filter(|r| !r.in_index).count()
        ),
        String::new(),
        "## Did it point at a file the commit changed?".into(),
        String::new(),
        "| ranker | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | MRR |".into(),
        "|---|---|---|---|---|---|---|".into(),
    ];
    for (name, sel) in &systems {
        let hits: Vec<String> = K.iter().map(|&k| pct(results.iter().filter(|r| hit_at(sel.of(r).rank_of_first, k)).count() as f64 / n)).collect();
        let recall5 = mean(results.iter().map(|r| sel.of(r).recall5));
        let mrr = mean(results.iter().map(|r| sel.of(r).rank_of_first.map_or(0.0, |k| 1.0 / k as f64)));
        out.push(format!("| {name} | {} | {} | {mrr:.2} |", hits.join(" | "), pct(recall5)));
    }

    out.extend([String::new(), "## Did a top-5 edit point overlap the exact changed lines?".into(), String::new()]);
    for name in &rankers {
        let span5 = results.iter().filter(|r| r.flowmap[name].span_hit5 == Some(true)).count() as f64 / n;
        let span10 = results.iter().filter(|r| r.flowmap[name].span_hit10 == Some(true)).count() as f64 / n;
        let part = |rs: Vec<&CaseResult>| {
            if rs.is_empty() {
                "n/a".to_string()
            } else {
                format!("{} (n={})", pct(rs.iter().filter(|r| hit_at(r.flowmap[name].rank_of_first, 5)).count() as f64 / rs.len() as f64), rs.len())
            }
        };
        out.push(format!(
            "- flowmap · {name}: {} (first 10 symbols: {}); hit@5 {} on a traced flow vs {} off-flow",
            pct(span5),
            pct(span10),
            part(results.iter().filter(|r| r.in_flow).collect()),
            part(results.iter().filter(|r| !r.in_flow).collect())
        ));
    }

    // Cost compared on the cases every system reached, so medians are like-for-like.
    let all_reached: Vec<&CaseResult> = results.iter().filter(|r| systems.iter().all(|(_, sel)| sel.of(r).cost_to_first.is_some())).collect();
    out.extend([
        String::new(),
        "## Reading cost to reach the first changed file (tokens)".into(),
        String::new(),
        format!("flowmap = its output + each pointed-at span, read in order; BM25 = each ranked file read in full. A miss = not reached within {MAX_READ} reads."),
        String::new(),
        format!("| system | reached | median cost, cases all reached (n={}) | median cost, own hits |", all_reached.len()),
        "|---|---|---|---|".into(),
    ]);
    for (name, sel) in &systems {
        let reached = results.iter().filter(|r| sel.of(r).cost_to_first.is_some()).count() as f64 / n;
        out.push(format!(
            "| {name} | {} | {} | {} |",
            pct(reached),
            median(all_reached.iter().map(|r| sel.of(r).cost_to_first.unwrap()).collect()),
            median(results.iter().filter_map(|r| sel.of(r).cost_to_first).collect())
        ));
    }
    out.push(String::new());
    out.push(format!(
        "Median flowmap output: {} tokens. Median size of the changed files read in full: {} tokens.",
        rankers.iter().map(|name| format!("{name} {}", median(results.iter().filter_map(|r| r.flowmap[name].output_tokens).collect()))).collect::<Vec<_>>().join(", "),
        median(results.iter().map(|r| r.truth_full_tokens).collect())
    ));

    out.extend([String::new(), "## Cases".into(), String::new()]);
    out.push(format!("| commit | query | {} | BM25 |", rankers.join(" | ")));
    out.push(format!("|---|---|{}---|", "---|".repeat(rankers.len())));
    for r in results {
        let ranks: Vec<String> = rankers.iter().map(|k| r.flowmap[k].rank_of_first.map_or("–".into(), |x| x.to_string())).collect();
        out.push(format!(
            "| {} | {} | {} | {} |",
            r.sha,
            r.query.replace('|', "/").chars().take(80).collect::<String>(),
            ranks.join(" | "),
            r.bm25.rank_of_first.map_or("–".into(), |x| x.to_string())
        ));
    }
    out.join("\n")
}
