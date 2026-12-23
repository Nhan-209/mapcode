//! Field-weighted BM25 + 1-hop dependency/call-graph laser file router.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::dependency::resolve_import_path_with_files;
use crate::parser::{FileInfo, Symbol};
use crate::repo_map::compute_pagerank;
use crate::store::{clean_relative_path, CodeStore};

pub const DEFAULT_LOCATE_LIMIT: usize = 8;

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "from", "that", "this", "into", "your", "have", "been", "will",
    "fix", "add", "update", "change", "file", "files", "code", "bug", "error", "issue", "make",
    "get", "set", "how", "what", "where", "when", "does", "use", "using", "new", "all",
    // Common Vietnamese filler words for mixed Vietnamese+English technical queries
    "của", "các", "trong", "với", "cho", "khi", "này", "để", "lỗi", "sửa", "thêm", "xem", "tìm",
    "chỗ", "phần", "hàm", "không", "được", "như", "từ", "về",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocatedSlice {
    pub label: String,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocatedFile {
    pub path: String,
    pub line_count: usize,
    pub score: f64,
    pub matched_terms: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_neighbor: Option<String>,
    pub slices: Vec<LocatedSlice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocateResult {
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub total_candidates: usize,
    pub files: Vec<LocatedFile>,
}

fn is_stopword(token: &str) -> bool {
    token.len() < 2 || STOPWORDS.contains(&token)
}

/// Splits code identifiers and paths across punctuation, `snake_case`, `kebab-case`,
/// and `camelCase`/`PascalCase`/`HTTPServer` boundaries.
pub fn tokenize_identifier(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut raw_segments = Vec::new();
    let mut current = String::new();

    for ch in text.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            raw_segments.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        raw_segments.push(current);
    }

    for seg in raw_segments {
        let lower_full = seg.to_lowercase();
        let subparts = split_camel_case(&seg);

        if subparts.len() > 1 {
            if !is_stopword(&lower_full) {
                tokens.push(lower_full);
            }
            for sub in subparts {
                let low = sub.to_lowercase();
                if !is_stopword(&low) {
                    tokens.push(low);
                }
            }
        } else if !is_stopword(&lower_full) {
            tokens.push(lower_full);
        }
    }

    tokens
}

fn split_camel_case(segment: &str) -> Vec<String> {
    let chars: Vec<char> = segment.chars().collect();
    if chars.len() <= 1 {
        return vec![segment.to_string()];
    }

    let mut parts = Vec::new();
    let mut start = 0usize;

    for i in 1..chars.len() {
        let prev = chars[i - 1];
        let curr = chars[i];
        let next = chars.get(i + 1).copied();

        let boundary = (prev.is_lowercase() && curr.is_uppercase())
            || (prev.is_uppercase()
                && curr.is_uppercase()
                && next.map(|n| n.is_lowercase()).unwrap_or(false))
            || (prev.is_alphabetic() && curr.is_numeric())
            || (prev.is_numeric() && curr.is_alphabetic());

        if boundary {
            parts.push(chars[start..i].iter().collect());
            start = i;
        }
    }

    parts.push(chars[start..].iter().collect());
    parts
}

/// Tokenizes a user query into deduplicated search terms.
pub fn tokenize_query(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tok in tokenize_identifier(query) {
        if seen.insert(tok.clone()) {
            out.push(tok);
        }
    }
    out
}

struct FileDoc {
    path: String,
    line_count: usize,
    weighted_tf: HashMap<String, f64>,
    doc_len: f64,
}

fn add_weighted_tokens(tf: &mut HashMap<String, f64>, text: &str, weight: f64) -> f64 {
    let mut added = 0.0;
    for tok in tokenize_identifier(text) {
        *tf.entry(tok).or_insert(0.0) += weight;
        added += weight;
    }
    added
}

/// Locates the most relevant files and exact line slices for a query using
/// field-weighted BM25 + 1-hop dependency/call-graph expansion + PageRank tie-breaker.
pub fn locate_files(
    store: &CodeStore,
    query: &str,
    scope: Option<&str>,
    limit: usize,
) -> LocateResult {
    let max_results = if limit == 0 {
        DEFAULT_LOCATE_LIMIT
    } else {
        limit.clamp(1, 20)
    };

    let root = store.root_path();
    let clean_scope = scope
        .map(|s| clean_relative_path(&root, s).trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty() && s != ".");

    let query_terms = tokenize_query(query);
    if query_terms.is_empty() {
        return LocateResult {
            query: query.to_string(),
            scope: clean_scope,
            total_candidates: 0,
            files: Vec::new(),
        };
    }

    let info_map: HashMap<String, FileInfo> = store.get_all_file_info().into_iter().collect();
    let sym_map: HashMap<String, Vec<Symbol>> = store.get_all_file_symbols().into_iter().collect();

    let all_path_set: HashSet<String> = info_map
        .keys()
        .chain(sym_map.keys())
        .cloned()
        .collect();

    let mut candidate_paths: Vec<String> = all_path_set
        .iter()
        .filter(|p| {
            if let Some(ref sc) = clean_scope {
                if sc.starts_with('.') {
                    p.ends_with(sc)
                } else {
                    p.as_str() == sc.as_str() || p.starts_with(&format!("{}/", sc))
                }
            } else {
                true
            }
        })
        .cloned()
        .collect();
    candidate_paths.sort();

    if candidate_paths.is_empty() {
        return LocateResult {
            query: query.to_string(),
            scope: clean_scope,
            total_candidates: 0,
            files: Vec::new(),
        };
    }

    // 1. Build field-weighted term frequencies for each candidate file
    let mut docs: Vec<FileDoc> = Vec::with_capacity(candidate_paths.len());
    let mut df: HashMap<String, usize> = HashMap::new();
    let mut total_dl = 0.0_f64;

    for path in &candidate_paths {
        let mut tf: HashMap<String, f64> = HashMap::new();
        let mut dl = 0.0_f64;

        // Field 1: File path & filename segments (weight = 3.0)
        dl += add_weighted_tokens(&mut tf, path, 3.0);
        if let Some(fname) = Path::new(path).file_stem().and_then(|s| s.to_str()) {
            dl += add_weighted_tokens(&mut tf, fname, 1.5);
        }

        // Field 2: Symbol names (weight = 2.5) + Field 4: signatures & docs (weight = 1.5)
        let syms = sym_map.get(path).map(|v| v.as_slice()).unwrap_or(&[]);
        for sym in syms {
            dl += add_weighted_tokens(&mut tf, &sym.name, 2.5);
            if let Some(ref c) = sym.container_name {
                dl += add_weighted_tokens(&mut tf, c, 2.0);
            }
            if !sym.signature.is_empty() {
                dl += add_weighted_tokens(&mut tf, &sym.signature, 1.5);
            }
            if let Some(ref doc) = sym.doc {
                dl += add_weighted_tokens(&mut tf, doc, 1.5);
            }
        }

        // Field 3: Config/doc highlights (weight = 2.0) & module_doc (weight = 1.5)
        let info = info_map.get(path);
        let line_count = info
            .map(|i| i.line_count)
            .filter(|&l| l > 0)
            .unwrap_or_else(|| syms.iter().map(|s| s.end_line).max().unwrap_or(0));

        if let Some(fi) = info {
            if let Some(ref mdoc) = fi.module_doc {
                dl += add_weighted_tokens(&mut tf, mdoc, 1.5);
            }
            for h in &fi.highlights {
                dl += add_weighted_tokens(&mut tf, &h.label, 2.0);
            }
        }

        for term in tf.keys() {
            *df.entry(term.clone()).or_insert(0) += 1;
        }

        total_dl += dl;
        docs.push(FileDoc {
            path: path.clone(),
            line_count,
            weighted_tf: tf,
            doc_len: dl,
        });
    }

    let n = docs.len() as f64;
    let avgdl = (total_dl / n).max(1.0);
    let k1 = 1.5_f64;
    let b = 0.75_f64;

    // 2. Score each file with BM25
    let mut scores: HashMap<String, f64> = HashMap::new();
    let mut matched_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut line_counts: HashMap<String, usize> = HashMap::new();

    for doc in &docs {
        line_counts.insert(doc.path.clone(), doc.line_count);
        let mut score = 0.0_f64;
        let mut matched = Vec::new();

        for q in &query_terms {
            if let Some(&raw_tf) = doc.weighted_tf.get(q) {
                let doc_freq = *df.get(q).unwrap_or(&0) as f64;
                let idf = ((n - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
                let numer = raw_tf * (k1 + 1.0);
                let denom = raw_tf + k1 * (1.0 - b + b * (doc.doc_len / avgdl));
                score += idf * (numer / denom);
                matched.push(q.clone());
            }
        }

        if score > 0.0 {
            scores.insert(doc.path.clone(), score);
            matched_map.insert(doc.path.clone(), matched);
        }
    }

    if scores.is_empty() {
        return LocateResult {
            query: query.to_string(),
            scope: clean_scope,
            total_candidates: docs.len(),
            files: Vec::new(),
        };
    }

    // 3. 1-Hop Graph Expansion from Top 5 direct BM25 hits
    let mut direct_ranked: Vec<(String, f64)> =
        scores.iter().map(|(k, &v)| (k.clone(), v)).collect();
    direct_ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });
    let top_seeds: Vec<(String, f64)> = direct_ranked.into_iter().take(5).collect();

    // Build undirected 1-hop neighbor graph from internal imports
    let mut neighbors: HashMap<String, HashSet<String>> = HashMap::new();
    for (importer, items) in store.get_all_file_imports() {
        for item in &items {
            if !item.is_external {
                if let Some(target) =
                    resolve_import_path_with_files(&all_path_set, &importer, &item.specifier)
                {
                    if importer != target {
                        neighbors
                            .entry(importer.clone())
                            .or_default()
                            .insert(target.clone());
                        neighbors
                            .entry(target)
                            .or_default()
                            .insert(importer.clone());
                    }
                }
            }
        }
    }

    let candidate_set: HashSet<String> = candidate_paths.iter().cloned().collect();
    let mut via_neighbor: HashMap<String, String> = HashMap::new();

    for (seed_path, seed_score) in &top_seeds {
        if let Some(nbrs) = neighbors.get(seed_path) {
            let boost = 0.25 * seed_score;
            for nbr in nbrs {
                if !candidate_set.contains(nbr) {
                    continue;
                }
                let entry = scores.entry(nbr.clone()).or_insert(0.0);
                // Cap pure neighbor boost below strong direct hits
                let had_direct = matched_map.contains_key(nbr);
                if had_direct {
                    *entry += boost;
                } else {
                    *entry = (*entry + boost).min(seed_score * 0.65);
                    via_neighbor
                        .entry(nbr.clone())
                        .or_insert_with(|| seed_path.clone());
                }
            }
        }
    }

    // 4. Light PageRank prior tie-breaker (+5% max)
    let pr = compute_pagerank(store);
    let max_pr = pr.scores.values().copied().fold(0.0_f64, f64::max).max(1e-9);

    let mut final_list: Vec<(String, f64)> = scores
        .into_iter()
        .map(|(p, s)| {
            let norm_pr = pr.scores.get(&p).copied().unwrap_or(0.0) / max_pr;
            (p, s * (1.0 + 0.05 * norm_pr))
        })
        .collect();

    final_list.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });
    final_list.truncate(max_results);

    // 5. Extract top 1-3 exact StartLine..EndLine slices per file
    let query_set: HashSet<&str> = query_terms.iter().map(|s| s.as_str()).collect();
    let files: Vec<LocatedFile> = final_list
        .into_iter()
        .map(|(path, score)| {
            let slices = extract_matched_slices(
                sym_map.get(&path).map(|v| v.as_slice()).unwrap_or(&[]),
                info_map.get(&path),
                &query_set,
            );
            LocatedFile {
                line_count: line_counts.get(&path).copied().unwrap_or(0),
                score: (score * 100.0).round() / 100.0,
                matched_terms: matched_map.remove(&path).unwrap_or_default(),
                via_neighbor: via_neighbor.remove(&path),
                slices,
                path,
            }
        })
        .collect();

    LocateResult {
        query: query.to_string(),
        scope: clean_scope,
        total_candidates: docs.len(),
        files,
    }
}

fn extract_matched_slices(
    symbols: &[Symbol],
    info: Option<&FileInfo>,
    query_set: &HashSet<&str>,
) -> Vec<LocatedSlice> {
    let mut scored: Vec<(usize, LocatedSlice)> = Vec::new();

    for sym in symbols {
        let mut hits = 0usize;
        for t in tokenize_identifier(&sym.name) {
            if query_set.contains(t.as_str()) {
                hits += 3;
            }
        }
        if let Some(ref c) = sym.container_name {
            for t in tokenize_identifier(c) {
                if query_set.contains(t.as_str()) {
                    hits += 2;
                }
            }
        }
        for t in tokenize_identifier(&sym.signature) {
            if query_set.contains(t.as_str()) {
                hits += 1;
            }
        }
        if hits > 0 {
            let label = match &sym.container_name {
                Some(c) => format!("{}::{}", c, sym.name),
                None => sym.name.clone(),
            };
            scored.push((
                hits,
                LocatedSlice {
                    label,
                    start_line: sym.start_line,
                    end_line: sym.end_line,
                },
            ));
        }
    }

    if scored.is_empty() {
        if let Some(fi) = info {
            for h in &fi.highlights {
                let mut hits = 0usize;
                for t in tokenize_identifier(&h.label) {
                    if query_set.contains(t.as_str()) {
                        hits += 2;
                    }
                }
                if hits > 0 {
                    scored.push((
                        hits,
                        LocatedSlice {
                            label: h.label.clone(),
                            start_line: h.line,
                            end_line: h.line,
                        },
                    ));
                }
            }
        }
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.start_line.cmp(&b.1.start_line)));
    let mut slices: Vec<LocatedSlice> = scored.into_iter().take(3).map(|(_, s)| s).collect();

    // Fallback: if file matched via path or 1-hop neighbor, surface top 2 key symbols/highlights
    if slices.is_empty() {
        if !symbols.is_empty() {
            for sym in symbols.iter().take(2) {
                let label = match &sym.container_name {
                    Some(c) => format!("{}::{}", c, sym.name),
                    None => sym.name.clone(),
                };
                slices.push(LocatedSlice {
                    label,
                    start_line: sym.start_line,
                    end_line: sym.end_line,
                });
            }
        } else if let Some(fi) = info {
            for h in fi.highlights.iter().take(2) {
                slices.push(LocatedSlice {
                    label: h.label.clone(),
                    start_line: h.line,
                    end_line: h.line,
                });
            }
        }
    }

    slices
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use crate::parser::{FileHighlight, FileKind, ImportItem, ParsedFileResult, SymbolKind};

    fn make_sym(name: &str, file: &str, start: usize, end: usize, sig: &str) -> Symbol {
        Symbol {
            name: name.to_string(),
            kind: SymbolKind::Function,
            file_path: file.to_string(),
            start_line: start,
            end_line: end,
            signature: sig.to_string(),
            doc: None,
            container_name: None,
            callees: Vec::new(),
            calls: Vec::new(),
        }
    }

    #[test]
    fn test_tokenizer_splits_camel_snake_and_mixed_vi_en() {
        let t1 = tokenize_query("refreshAuthToken HTTPServer");
        assert!(t1.contains(&"refresh".to_string()));
        assert!(t1.contains(&"auth".to_string()));
        assert!(t1.contains(&"token".to_string()));
        assert!(t1.contains(&"http".to_string()));
        assert!(t1.contains(&"server".to_string()));

        let t2 = tokenize_query("sửa lỗi parse import vòng lặp dependency");
        assert!(t2.contains(&"parse".to_string()));
        assert!(t2.contains(&"import".to_string()));
        assert!(t2.contains(&"dependency".to_string()));
        assert!(!t2.contains(&"lỗi".to_string()));
    }

    #[test]
    fn test_locate_ranks_direct_match_and_promotes_1hop_neighbor() {
        let store = CodeStore::new(PathBuf::from("."));

        store.update_file_result(
            "src/dependency.rs",
            ParsedFileResult {
                symbols: vec![make_sym(
                    "find_cycles_for_node",
                    "src/dependency.rs",
                    80,
                    120,
                    "fn find_cycles_for_node(adj_graph: &HashMap)",
                )],
                imports: vec![ImportItem {
                    source_path: "src/dependency.rs".to_string(),
                    specifier: "crate::store".to_string(),
                    is_external: false,
                    line: 1,
                }],
                line_count: 140,
                module_doc: Some("Import dependency graph and cycle detection".to_string()),
                ..Default::default()
            },
        );

        store.update_file_result(
            "src/store.rs",
            ParsedFileResult {
                symbols: vec![make_sym(
                    "get_all_file_imports",
                    "src/store.rs",
                    200,
                    215,
                    "pub fn get_all_file_imports(&self)",
                )],
                line_count: 300,
                module_doc: Some("In-memory symbol store".to_string()),
                ..Default::default()
            },
        );

        store.update_file_result(
            "src/unrelated.rs",
            ParsedFileResult {
                symbols: vec![make_sym("draw_canvas", "src/unrelated.rs", 1, 20, "fn draw_canvas()")],
                line_count: 25,
                ..Default::default()
            },
        );

        let res = locate_files(&store, "sửa lỗi parse import dependency cycle", None, 5);
        assert!(!res.files.is_empty());
        assert_eq!(res.files[0].path, "src/dependency.rs");
        assert!(res.files.iter().any(|f| f.path == "src/store.rs"));
    }

    #[test]
    fn test_locate_ranks_config_ci_files() {
        let store = CodeStore::new(PathBuf::from("."));

        store.update_non_code_file(
            ".github/workflows/release.yml",
            FileInfo {
                relative_path: ".github/workflows/release.yml".to_string(),
                kind: FileKind::Ci,
                language: "YAML".to_string(),
                line_count: 68,
                module_doc: Some("Release (on: push, workflow_dispatch)".to_string()),
                highlights: vec![FileHighlight {
                    label: "job:build-release".to_string(),
                    line: 12,
                }],
            },
        );
        store.update_file_result(
            "src/main.rs",
            ParsedFileResult {
                symbols: vec![make_sym("main", "src/main.rs", 1, 50, "fn main()")],
                line_count: 60,
                ..Default::default()
            },
        );

        let res = locate_files(&store, "github actions release build", None, 5);
        assert!(!res.files.is_empty());
        assert_eq!(res.files[0].path, ".github/workflows/release.yml");
    }
}
