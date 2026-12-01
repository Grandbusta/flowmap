//! Compare storage formats for the index: size, write time, full-load time,
//! and (SQLite) point lookups and per-file updates.
//!
//!   cargo run --release -p flowmap-bench -- <.flowmap/index.bin or exported .json> [--scale N]
//!
//! `--scale N` makes a synthetic index N times larger by cloning every node,
//! flow and file under `copyK/` prefixes (monorepo-sized stress test).

use flowmap_core::model::{CodeNode, FeatureIndex, FileTerms, Flow, FlowStep, IndexStats};
use flowmap_core::query::{QueryOptions, prepare, run_query};
use rusqlite::{Connection, params};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn scaled(ix: &FeatureIndex, n: usize) -> FeatureIndex {
    if n <= 1 {
        let mut ix = ix.clone();
        prepare(&mut ix);
        return ix;
    }
    let p = |k: usize, s: &str| format!("copy{k}/{s}");
    let mut out = FeatureIndex { version: ix.version, root: ix.root.clone(), generated_at: ix.generated_at.clone(), nodes: BTreeMap::new(), flows: vec![], files: BTreeMap::new(), stats: None };
    for k in 0..n {
        for (id, node) in &ix.nodes {
            let mut c = node.clone();
            c.id = p(k, id);
            c.file = p(k, &node.file);
            c.calls = node.calls.iter().map(|x| p(k, x)).collect();
            c.flows = node.flows.iter().map(|x| p(k, x)).collect();
            out.nodes.insert(c.id.clone(), c);
        }
        for f in &ix.flows {
            let mut c = f.clone();
            c.id = p(k, &f.id);
            c.file = p(k, &f.file);
            c.steps = f.steps.iter().map(|s| FlowStep { id: p(k, &s.id), ..s.clone() }).collect();
            out.flows.push(c);
        }
        for (f, t) in &ix.files {
            out.files.insert(p(k, f), t.clone());
        }
    }
    prepare(&mut out);
    out
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

fn time<T>(runs: usize, mut f: impl FnMut() -> T) -> (Duration, T) {
    let mut times = vec![];
    let mut last = None;
    for _ in 0..runs {
        let t0 = Instant::now();
        let r = f();
        times.push(t0.elapsed());
        last = Some(r);
    }
    (median(times), last.unwrap())
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

fn mb(bytes: u64) -> String {
    format!("{:.2} MB", bytes as f64 / 1e6)
}

// ------------------------------------------------------------------ serde formats

struct Fmt {
    name: &'static str,
    enc: fn(&FeatureIndex) -> Vec<u8>,
    dec: fn(&[u8]) -> FeatureIndex,
}

fn zstd_enc(b: Vec<u8>) -> Vec<u8> {
    zstd::encode_all(&b[..], 3).unwrap()
}
fn zstd_dec(b: &[u8]) -> Vec<u8> {
    zstd::decode_all(b).unwrap()
}

const FORMATS: &[Fmt] = &[
    Fmt { name: "JSON (current)", enc: |ix| serde_json::to_vec(ix).unwrap(), dec: |b| serde_json::from_slice(b).unwrap() },
    Fmt { name: "JSON + zstd", enc: |ix| zstd_enc(serde_json::to_vec(ix).unwrap()), dec: |b| serde_json::from_slice(&zstd_dec(b)).unwrap() },
    Fmt { name: "MessagePack", enc: |ix| rmp_serde::to_vec_named(ix).unwrap(), dec: |b| rmp_serde::from_slice(b).unwrap() },
    Fmt { name: "bincode", enc: |ix| bincode::serialize(ix).unwrap(), dec: |b| bincode::deserialize(b).unwrap() },
    Fmt { name: "postcard", enc: |ix| postcard::to_stdvec(ix).unwrap(), dec: |b| postcard::from_bytes(b).unwrap() },
    Fmt { name: "postcard + zstd", enc: |ix| zstd_enc(postcard::to_stdvec(ix).unwrap()), dec: |b| postcard::from_bytes(&zstd_dec(b)).unwrap() },
];

// ------------------------------------------------------------------ SQLite

const SCHEMA: &str = "
CREATE TABLE meta  (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE nodes (id TEXT PRIMARY KEY, name TEXT, kind TEXT, file TEXT, start INT, end INT, signature TEXT,
                    layer TEXT, concerns BLOB, calls BLOB, name_terms BLOB, body_terms BLOB, flows BLOB,
                    concern_terms BLOB, own_terms BLOB, test_file INT);
CREATE INDEX nodes_file ON nodes(file);
CREATE INDEX nodes_name ON nodes(name);
CREATE TABLE flows (id TEXT PRIMARY KEY, pos INT, data BLOB);
CREATE TABLE files (path TEXT PRIMARY KEY, len INT, tf BLOB);
";

/// List columns are stored as postcard blobs: compact, and far faster to decode than JSON text.
fn blob<T: serde::Serialize>(v: &T) -> Vec<u8> {
    postcard::to_stdvec(v).unwrap()
}
fn unblob<T: serde::de::DeserializeOwned>(b: &[u8]) -> T {
    postcard::from_bytes(b).unwrap()
}

fn insert_node(tx: &rusqlite::Transaction, n: &CodeNode) {
    tx.prepare_cached("INSERT OR REPLACE INTO nodes VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)")
        .unwrap()
        .execute(params![
            n.id, n.name, n.kind, n.file, n.start, n.end, n.signature, n.layer, blob(&n.concerns), blob(&n.calls), blob(&n.name_terms), blob(&n.body_terms), blob(&n.flows),
            blob(&n.concern_terms), blob(&n.own_terms), n.test_file
        ])
        .unwrap();
}

fn sqlite_write(ix: &FeatureIndex, path: &Path) {
    let _ = std::fs::remove_file(path);
    let mut db = Connection::open(path).unwrap();
    db.execute_batch("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;").unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let tx = db.transaction().unwrap();
    tx.execute("INSERT INTO meta VALUES ('version', ?1), ('root', ?2), ('generatedAt', ?3)", params![ix.version.to_string(), ix.root, ix.generated_at]).unwrap();
    tx.execute("CREATE TABLE stats (data BLOB)", []).unwrap();
    tx.execute("INSERT INTO stats VALUES (?1)", [blob(&ix.stats)]).unwrap();
    for n in ix.nodes.values() {
        insert_node(&tx, n);
    }
    for (i, f) in ix.flows.iter().enumerate() {
        tx.prepare_cached("INSERT INTO flows VALUES (?1,?2,?3)").unwrap().execute(params![f.id, i as i64, blob(f)]).unwrap();
    }
    for (p, t) in &ix.files {
        tx.prepare_cached("INSERT INTO files VALUES (?1,?2,?3)").unwrap().execute(params![p, t.len as i64, blob(&t.tf)]).unwrap();
    }
    tx.commit().unwrap();
}

fn sqlite_read_all(path: &Path) -> FeatureIndex {
    let db = Connection::open(path).unwrap();
    let meta = |k: &str| db.query_row("SELECT value FROM meta WHERE key=?1", [k], |r| r.get::<_, String>(0)).unwrap();
    let mut nodes = BTreeMap::new();
    let mut st = db.prepare("SELECT * FROM nodes").unwrap();
    let rows = st
        .query_map([], |r| {
            Ok(CodeNode {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
                file: r.get(3)?,
                start: r.get(4)?,
                end: r.get(5)?,
                signature: r.get(6)?,
                layer: r.get(7)?,
                concerns: unblob(&r.get::<_, Vec<u8>>(8)?),
                calls: unblob(&r.get::<_, Vec<u8>>(9)?),
                name_terms: unblob(&r.get::<_, Vec<u8>>(10)?),
                body_terms: unblob(&r.get::<_, Vec<u8>>(11)?),
                flows: unblob(&r.get::<_, Vec<u8>>(12)?),
                concern_terms: unblob(&r.get::<_, Vec<u8>>(13)?),
                own_terms: unblob(&r.get::<_, Vec<u8>>(14)?),
                test_file: r.get(15)?,
            })
        })
        .unwrap();
    for n in rows {
        let n = n.unwrap();
        nodes.insert(n.id.clone(), n);
    }
    let flows: Vec<Flow> = db.prepare("SELECT data FROM flows ORDER BY pos").unwrap().query_map([], |r| Ok(unblob::<Flow>(&r.get::<_, Vec<u8>>(0)?))).unwrap().map(Result::unwrap).collect();
    let files: BTreeMap<String, FileTerms> = db
        .prepare("SELECT path, len, tf FROM files")
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, String>(0)?, FileTerms { len: r.get::<_, i64>(1)? as usize, tf: unblob(&r.get::<_, Vec<u8>>(2)?) })))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let stats: Option<IndexStats> = unblob(&db.query_row("SELECT data FROM stats", [], |r| r.get::<_, Vec<u8>>(0)).unwrap());
    FeatureIndex { version: meta("version").parse().unwrap(), root: meta("root"), generated_at: meta("generatedAt"), nodes, flows, files, stats }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let src = PathBuf::from(&args[1]);
    let scale: usize = args.iter().position(|a| a == "--scale").and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(1);
    let raw = std::fs::read(&src).unwrap();
    let base: FeatureIndex = flowmap_core::build::decode_index(&raw).unwrap_or_else(|| serde_json::from_slice(&raw).expect("not a flowmap index (.bin) or exported JSON"));
    let ix = scaled(&base, scale);
    let dir = std::env::temp_dir().join(format!("flowmap-store-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let runs = if scale > 4 { 3 } else { 7 };

    let (q_time, _) = time(runs, || run_query(&ix, "fix TFA enforcement to use effective permissions", QueryOptions::default()).ranked.len());
    let (tok_time, _) = time(runs, || {
        ix.nodes.values().map(|n| flowmap_core::text::terms(&n.concerns.join(" ")).len() + flowmap_core::text::terms(n.name.rsplit('.').next().unwrap_or("")).len()).sum::<usize>()
    });
    println!("re-tokenising every symbol's concerns + name (precomputed at index time since v0.2; queries no longer pay this): {}", ms(tok_time));
    println!("index: {} nodes, {} flows, {} files (scale ×{scale}); one `find` query on the loaded index: {}\n", ix.nodes.len(), ix.flows.len(), ix.files.len(), ms(q_time));
    println!("| format | size | write | load (read file + decode) |");
    println!("|---|---|---|---|");

    for f in FORMATS {
        let path = dir.join("index.bin");
        let (w, bytes) = time(runs, || (f.enc)(&ix));
        std::fs::write(&path, &bytes).unwrap();
        let (r, back) = time(runs, || (f.dec)(&std::fs::read(&path).unwrap()));
        assert_eq!(back.nodes.len(), ix.nodes.len());
        println!("| {} | {} | {} | {} |", f.name, mb(bytes.len() as u64), ms(w), ms(r));
    }

    // SQLite: full write/load, plus what it uniquely enables.
    let db_path = dir.join("index.sqlite");
    let (w, _) = time(runs.min(3), || sqlite_write(&ix, &db_path));
    let size = std::fs::metadata(&db_path).unwrap().len();
    let (r, back) = time(runs, || sqlite_read_all(&db_path));
    assert_eq!(back.nodes.len(), ix.nodes.len());
    println!("| SQLite (lists as postcard blobs) | {} | {} | {} |", mb(size), ms(w), ms(r));

    let db = Connection::open(&db_path).unwrap();
    let some_id = ix.nodes.keys().nth(ix.nodes.len() / 2).unwrap().clone();
    let (lookup, _) = time(200, || {
        let db = Connection::open(&db_path).unwrap();
        db.query_row("SELECT signature FROM nodes WHERE id=?1", [&some_id], |r| r.get::<_, String>(0)).unwrap()
    });
    let busiest_file = {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for n in ix.nodes.values() {
            *counts.entry(n.file.as_str()).or_default() += 1;
        }
        counts.into_iter().max_by_key(|(_, c)| *c).unwrap()
    };
    let file_nodes: Vec<CodeNode> = ix.nodes.values().filter(|n| n.file == busiest_file.0).cloned().collect();
    let (update, _) = time(20, || {
        let mut db = Connection::open(&db_path).unwrap();
        let tx = db.transaction().unwrap();
        tx.execute("DELETE FROM nodes WHERE file=?1", [busiest_file.0]).unwrap();
        for n in &file_nodes {
            insert_node(&tx, n);
        }
        tx.commit().unwrap();
    });
    drop(db);
    println!(
        "\nSQLite extras: open + fetch one symbol by id {}; replace the {} symbols of the busiest file ({}) {}.",
        ms(lookup),
        busiest_file.1,
        busiest_file.0,
        ms(update)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
