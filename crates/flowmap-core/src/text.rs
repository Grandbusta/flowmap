//! Identifier splitting, stemming and synonym groups. The same normalisation is
//! applied to code and to queries, so "validation", "isValidEmail" and
//! "validators.ts" all meet on `valid`.

use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// English filler and request words. Language keywords (`export`, `default`,
/// `type`, `input`, `new`, ...) are deliberately *not* here: they are also parts
/// of identifiers (`ExportService`, `defaultValue`, `UpdateUserInput`) and real
/// words in requests ("Directus exports", "default value"). Where they are just
/// syntax they occur everywhere, and IDF/BM25 already weigh them near zero.
const STOP: &[&str] = &[
    "the", "a", "an", "is", "has", "fix", "bug", "issue", "in", "on", "of", "for", "to", "and", "or", "with", "when",
    "are", "be", "it", "its", "this", "that", "should", "make", "please", "not", "does", "doesnt", "dont", "broken",
    "wrong", "work", "working", "from", "by", "at", "as", "we", "i", "our", "my", "me", "api", "src", "index", "ts",
    "tsx", "js", "id", "how", "where", "what", "why", "can", "do", "so", "into", "other", "others", "some", "again",
    "all", "every", "only", "also", "still", "after", "before", "sometimes", "always", "never", "cannot", "cant",
    "getting", "gets", "happens", "instead",
];

const GROUPS: &[&[&str]] = &[
    &["valid", "validate", "validation", "validator", "validators", "invalid", "validity", "sanitize", "schema", "schemas", "dto", "parse"],
    &["auth", "authenticate", "authentication", "authorization", "authorize", "login", "logout", "signin", "jwt", "token", "tokens", "session", "permission", "permissions", "unauthorized", "forbidden", "protect", "protected", "guard", "admin", "role", "roles"],
    &["create", "add", "insert", "post", "place"],
    &["register", "registration", "signup"],
    &["update", "edit", "modify", "change", "patch", "put", "set"],
    &["delete", "remove", "destroy", "cancel"],
    &["get", "fetch", "retrieve", "read", "find", "list", "show", "lookup", "load"],
    &["email", "emails", "mail", "mailer", "mails"],
    &["data", "db", "database", "repository", "repositories", "repo", "repos", "persist", "persistence", "store", "storage", "query", "sql"],
    &["verify", "verification", "verified"],
    &["notfound", "missing", "nonexistent"],
    &["conflict", "duplicate", "exists", "taken"],
    &["password", "passwords", "pwd", "passwd"],
    &["user", "users", "account", "accounts", "profile", "profiles", "member", "members"],
    &["error", "errors", "err", "exception", "throw"],
    &["notify", "notification", "notifications", "send"],
    &["hash", "hashing", "crypto", "encrypt", "bcrypt"],
];

const SUFFIXES: &[&str] = &["ations", "ation", "ings", "ing", "ions", "ion", "es", "s", "ed", "ly"];

struct Tables {
    stop: HashSet<&'static str>,
    canon: HashMap<&'static str, &'static str>,
    camel1: Regex,
    camel2: Regex,
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut canon = HashMap::new();
        for g in GROUPS {
            for w in *g {
                canon.insert(*w, g[0]);
            }
        }
        Tables {
            stop: STOP.iter().copied().collect(),
            canon,
            camel1: Regex::new(r"([a-z0-9])([A-Z])").unwrap(),
            camel2: Regex::new(r"([A-Z]+)([A-Z][a-z])").unwrap(),
        }
    })
}

fn is_consonant(c: u8) -> bool {
    c.is_ascii_lowercase() && !b"aeiouy".contains(&c)
}

fn stem(w: &str) -> String {
    for s in SUFFIXES {
        if !w.ends_with(s) || w.len() < s.len() + 4 {
            continue;
        }
        if *s == "es" && !["ses", "xes", "zes", "ches", "shes"].iter().any(|e| w.ends_with(e)) {
            continue;
        }
        let mut out = &w[..w.len() - s.len()];
        let b = out.as_bytes();
        if (*s == "ed" || *s == "ing") && b.len() >= 2 && b[b.len() - 1] == b[b.len() - 2] && is_consonant(b[b.len() - 1]) {
            out = &out[..out.len() - 1];
        }
        return out.to_string();
    }
    w.to_string()
}

pub fn split_words(text: &str) -> Vec<String> {
    let t = tables();
    let a = t.camel1.replace_all(text, "$1 $2");
    let b = t.camel2.replace_all(&a, "$1 $2");
    b.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 2)
        .map(str::to_string)
        .collect()
}

pub fn normalize(word: &str) -> Option<String> {
    let t = tables();
    let w = word.to_lowercase();
    match w.as_str() {
        "400" | "422" => return Some("valid".into()),
        "401" | "403" => return Some("auth".into()),
        "404" => return Some("notfound".into()),
        "409" => return Some("conflict".into()),
        _ => {}
    }
    if t.stop.contains(w.as_str()) || w.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let s = stem(&w);
    if let Some(c) = t.canon.get(w.as_str()) {
        return Some(c.to_string());
    }
    if let Some(c) = t.canon.get(s.as_str()) {
        return Some(c.to_string());
    }
    if let Some(c) = t.canon.get(format!("{s}e").as_str()) {
        return Some(c.to_string());
    }
    Some(s)
}

/// Unique normalised terms, in order of first appearance.
pub fn terms(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for w in split_words(text) {
        if let Some(t) = normalize(&w) {
            if seen.insert(t.clone()) {
                out.push(t);
            }
        }
    }
    out
}

/// Term counts for BM25.
pub fn doc_terms(text: &str) -> (usize, HashMap<String, u32>) {
    let mut tf = HashMap::new();
    let mut len = 0;
    for w in split_words(text) {
        if let Some(t) = normalize(&w) {
            *tf.entry(t).or_insert(0) += 1;
            len += 1;
        }
    }
    (len, tf)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalises_terms() {
        assert_eq!(terms("isValidEmail utils/validators"), vec!["valid", "email", "util"]);
        assert_eq!(terms("orders can be cancelled"), vec!["order", "delete"]);
        assert_eq!(terms("routes classes changes"), vec!["route", "class", "update"]);
        assert_eq!(terms("401 on protected routes"), vec!["auth", "route"]);
    }
}
