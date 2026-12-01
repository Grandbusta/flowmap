//! Building, saving and loading an index.

use crate::extract::{FileFacts, extract_file};
use crate::model::{FeatureIndex, INDEX_VERSION};
use crate::resolve;
use anyhow::{Context, Result};
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use walkdir::WalkDir;

pub const INDEX_DIR: &str = ".flowmap";

pub fn index_path(root: &Path) -> PathBuf {
    root.join(INDEX_DIR).join("index.bin")
}

/// File header: 8 magic bytes, then the little-endian `INDEX_VERSION`.
const MAGIC: &[u8; 8] = b"FLOWMAP\0";

pub fn encode_index(index: &FeatureIndex) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(4 << 20);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&INDEX_VERSION.to_le_bytes());
    Ok(postcard::to_extend(index, out)?)
}

/// `None` for anything that isn't a current-version flowmap index.
pub fn decode_index(bytes: &[u8]) -> Option<FeatureIndex> {
    let body = bytes.strip_prefix(MAGIC)?;
    let (version, payload) = body.split_first_chunk::<4>()?;
    if u32::from_le_bytes(*version) != INDEX_VERSION {
        return None;
    }
    postcard::from_bytes::<FeatureIndex>(payload).ok().filter(|ix| ix.version == INDEX_VERSION)
}

/// Source files under `dir`, skipping node_modules, dist, dot-dirs and .d.ts.
pub fn source_files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = WalkDir::new(dir)
        .into_iter()
        .filter_entry(|e| {
            let n = e.file_name().to_string_lossy();
            !(e.file_type().is_dir() && (n == "node_modules" || n == "dist" || (n.starts_with('.') && e.depth() > 0)))
        })
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|p| {
            !p.to_string_lossy().ends_with(".d.ts")
                && matches!(p.extension().and_then(|e| e.to_str()), Some("ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs"))
        })
        .collect();
    out.sort();
    out
}

#[derive(Debug, Default, Clone)]
pub struct BuildStats {
    pub files: usize,
    pub read: Duration,
    pub parse: Duration,
    pub link: Duration,
    pub call_sites: usize,
    pub edges: usize,
    pub unresolved: usize,
    pub parse_errors: usize,
}

/// The folder that gets indexed: `root/src` when it exists (where application code lives), else `root`.
pub fn scan_dir(root: &Path) -> PathBuf {
    if root.join("src").is_dir() { root.join("src") } else { root.to_path_buf() }
}

/// Cheap change detector for the indexed files: file count, total size and
/// newest modification time. A few ms even on large repos, so a long-running
/// server can check it before every request instead of watching the filesystem.
pub fn fingerprint(root: &Path) -> (usize, u64, u128) {
    let files = source_files(&scan_dir(root));
    let mut size = 0;
    let mut newest = 0;
    for f in &files {
        if let Ok(m) = std::fs::metadata(f) {
            size += m.len();
            if let Ok(t) = m.modified().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).map_err(std::io::Error::other)) {
                newest = newest.max(t.as_nanos());
            }
        }
    }
    (files.len(), size, newest)
}

/// Index `root`. Scans `root/src` when it exists (where application code lives), else `root`.
pub fn build_index(root: &Path) -> Result<(FeatureIndex, BuildStats)> {
    let root = root.canonicalize().with_context(|| format!("no such directory: {}", root.display()))?;
    let scan = scan_dir(&root);

    let t0 = Instant::now();
    let paths = source_files(&scan);
    let texts: Vec<String> = paths.par_iter().map(|p| std::fs::read_to_string(p).unwrap_or_default()).collect();
    let rels: Vec<String> = paths.iter().map(|p| p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/")).collect();
    let t_read = t0.elapsed();

    let facts: Vec<FileFacts> = rels.par_iter().zip(texts.par_iter()).map(|(rel, src)| extract_file(rel, src)).collect();
    let t_parse = t0.elapsed();

    let built = resolve::build(&facts, &texts, &root.to_string_lossy());
    let t_link = t0.elapsed();

    let stats = BuildStats {
        files: facts.len(),
        read: t_read,
        parse: t_parse - t_read,
        link: t_link - t_parse,
        call_sites: facts.iter().flat_map(|f| &f.nodes).map(|n| n.calls.len()).sum(),
        edges: built.edges,
        unresolved: built.unresolved,
        parse_errors: facts.iter().map(|f| f.parse_errors).sum(),
    };
    let mut index = built.index;
    crate::query::prepare(&mut index);
    Ok((index, stats))
}

pub fn save_index(root: &Path, index: &FeatureIndex) -> Result<PathBuf> {
    let file = index_path(root);
    std::fs::create_dir_all(file.parent().unwrap())?;
    // Write then rename, so a concurrent reader (hook, MCP server) never sees a half-written file.
    let tmp = file.with_extension(format!("bin.tmp{}", std::process::id()));
    std::fs::write(&tmp, encode_index(index)?)?;
    std::fs::rename(&tmp, &file)?;
    // Drop the JSON index written by earlier versions.
    let _ = std::fs::remove_file(root.join(INDEX_DIR).join("index.json"));
    Ok(file)
}

/// Load a saved index; `None` if missing or from another format version (caller rebuilds).
pub fn load_index(root: &Path) -> Result<Option<FeatureIndex>> {
    let file = index_path(root);
    if !file.exists() {
        return Ok(None);
    }
    Ok(decode_index(&std::fs::read(&file)?))
}

/// Load the saved index if it is newer than every indexed source file;
/// otherwise build and save a fresh one.
pub fn get_index(root: &Path) -> Result<FeatureIndex> {
    let saved_at = std::fs::metadata(index_path(root)).and_then(|m| m.modified()).ok();
    let newest_source = fingerprint(root).2;
    let fresh = saved_at
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .is_some_and(|t| t.as_nanos() >= newest_source);
    if fresh {
        if let Some(ix) = load_index(root)? {
            return Ok(ix);
        }
    }
    let (ix, _) = build_index(root)?;
    save_index(root, &ix)?;
    Ok(ix)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/express-app")
    }

    #[test]
    fn index_file_round_trips_and_rejects_foreign_bytes() {
        let (ix, _) = build_index(&fixture_root()).unwrap();
        let bytes = encode_index(&ix).unwrap();
        assert!(bytes.starts_with(b"FLOWMAP\0"));
        let back = decode_index(&bytes).expect("round trip");
        assert_eq!(serde_json::to_value(&back).unwrap(), serde_json::to_value(&ix).unwrap());

        let mut wrong_version = bytes.clone();
        wrong_version[8..12].copy_from_slice(&(INDEX_VERSION + 1).to_le_bytes());
        assert!(decode_index(&wrong_version).is_none(), "other versions are rebuilt, not misread");
        assert!(decode_index(&bytes[..bytes.len() / 2]).is_none(), "truncated file");
        assert!(decode_index(b"{\"version\":2}").is_none(), "old JSON index");
        assert!(decode_index(b"").is_none());
    }

    #[test]
    fn stale_json_index_is_replaced() {
        let root = std::env::temp_dir().join(format!("flowmap-build-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.ts"), "export function hello() { return 1 }").unwrap();
        std::fs::create_dir_all(root.join(INDEX_DIR)).unwrap();
        std::fs::write(root.join(INDEX_DIR).join("index.json"), "{}").unwrap();

        let ix = get_index(&root).unwrap();
        assert!(ix.nodes.keys().any(|k| k.ends_with("#hello")));
        assert!(index_path(&root).exists() && !root.join(INDEX_DIR).join("index.json").exists());
        assert!(load_index(&root).unwrap().is_some_and(|l| l.stats.is_some()), "saved index is prepared");
        let _ = std::fs::remove_dir_all(&root);
    }
}
