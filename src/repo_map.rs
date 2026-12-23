//! PageRank graph importance and adaptive 2-tier token-budgeted repository map engine.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::architecture::infer_architectural_layer;
use crate::dependency::{get_file_dependencies, resolve_import_path_with_files};
use crate::format::format_outline_concise;
use crate::parser::{truncate_utf8, FileInfo, FileKind, Symbol, SymbolKind};
use crate::store::{clean_relative_path, CodeStore};

pub const DEFAULT_MAP_BUDGET_TOKENS: usize = 1200;
pub const MIN_MAP_BUDGET_TOKENS: usize = 200;
pub const MAX_MAP_BUDGET_TOKENS: usize = 8000;
pub const SMALL_REPO_FILE_THRESHOLD: usize = 40;

/// Deterministic token estimator (~4 bytes per token).
pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoMapMode {
    Small,
    Large,
    DirectoryScope,
    FileZoom,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSummary {
    pub path: String,
    pub kind: FileKind,
    pub language: String,
    pub line_count: usize,
    pub score: f64,
    pub tags: Vec<String>,
    pub summary: String,
    pub key_items: Vec<String>,
    pub in_degree: usize,
    pub out_degree: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectorySummary {
    pub dir: String,
    pub file_count: usize,
    pub layer: String,
    pub top_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileZoomData {
    pub path: String,
    pub kind: FileKind,
    pub language: String,
    pub line_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module_doc: Option<String>,
    pub outline: String,
    pub imports: Vec<String>,
    pub imported_by: Vec<String>,
    pub circular_dependencies: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoMapData {
    pub root_path: String,
    pub mode: RepoMapMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub budget_tokens: usize,
    pub total_files: usize,
    pub configs_and_docs: Vec<FileSummary>,
    pub hubs_and_files: Vec<FileSummary>,
    pub directories: Vec<DirectorySummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_zoom: Option<FileZoomData>,
}

#[derive(Debug, Clone)]
pub struct GraphRankings {
    pub scores: HashMap<String, f64>,
    pub in_degree: HashMap<String, usize>,
    pub out_degree: HashMap<String, usize>,
}

/// Computes deterministic damped PageRank (`d = 0.85`, 20 iterations) over internal file-import
/// edges (weight 1.0) and cross-file call-graph edges (weight 0.5), plus entrypoint & manifest priors.
pub fn compute_pagerank(store: &CodeStore) -> GraphRankings {
    let all_info = store.get_all_file_info();
    let all_syms = store.get_all_file_symbols();

    let mut path_set: HashSet<String> = HashSet::new();
    for (p, _) in &all_info {
        path_set.insert(p.clone());
    }
    for (p, _) in &all_syms {
        path_set.insert(p.clone());
    }

    let mut paths: Vec<String> = path_set.iter().cloned().collect();
    paths.sort();

    let n = paths.len();
    if n == 0 {
        return GraphRankings {
            scores: HashMap::new(),
            in_degree: HashMap::new(),
            out_degree: HashMap::new(),
        };
    }

    let path_to_idx: HashMap<&str, usize> = paths
        .iter()
        .enumerate()
        .map(|(i, p)| (p.as_str(), i))
        .collect();

    // Directed weighted adjacency: u -> (v -> weight)
    let mut adj: Vec<HashMap<usize, f64>> = vec![HashMap::new(); n];
    let mut in_deg: Vec<usize> = vec![0; n];
    let mut out_deg: Vec<usize> = vec![0; n];

    // 1. Internal file import edges (weight 1.0)
    let mut import_pairs: HashSet<(usize, usize)> = HashSet::new();
    for (importer, items) in store.get_all_file_imports() {
        if let Some(&u) = path_to_idx.get(importer.as_str()) {
            for item in &items {
                if !item.is_external {
                    if let Some(target) =
                        resolve_import_path_with_files(&path_set, &importer, &item.specifier)
                    {
                        if let Some(&v) = path_to_idx.get(target.as_str()) {
                            if u != v && import_pairs.insert((u, v)) {
                                *adj[u].entry(v).or_insert(0.0) += 1.0;
                                out_deg[u] += 1;
                                in_deg[v] += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Cross-file call-graph edges (weight 0.5)
    let mut sym_name_to_files: HashMap<&str, Vec<usize>> = HashMap::new();
    for (file_path, syms) in &all_syms {
        if let Some(&idx) = path_to_idx.get(file_path.as_str()) {
            for sym in syms {
                let entry = sym_name_to_files.entry(sym.name.as_str()).or_default();
                if !entry.contains(&idx) {
                    entry.push(idx);
                }
            }
        }
    }

    let mut call_pairs: HashSet<(usize, usize)> = HashSet::new();
    for (caller_file, syms) in &all_syms {
        if let Some(&u) = path_to_idx.get(caller_file.as_str()) {
            for sym in syms {
                for callee in &sym.callees {
                    if let Some(target_files) = sym_name_to_files.get(callee.as_str()) {
                        // Skip overly ambiguous common names defined in >4 files
                        if target_files.len() <= 4 {
                            for &v in target_files {
                                if u != v && call_pairs.insert((u, v)) {
                                    *adj[u].entry(v).or_insert(0.0) += 0.5;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Outgoing weight sums
    let out_weight_sum: Vec<f64> = adj.iter().map(|m| m.values().sum()).collect();

    // 3. Damped PageRank (d = 0.85, 20 iterations)
    let d = 0.85_f64;
    let inv_n = 1.0 / (n as f64);
    let mut rank = vec![inv_n; n];

    for _ in 0..20 {
        let mut next = vec![(1.0 - d) * inv_n; n];
        let mut dangling_sum = 0.0;

        for u in 0..n {
            let total_w = out_weight_sum[u];
            if total_w <= 0.0 {
                dangling_sum += rank[u];
            } else {
                let share = d * rank[u] / total_w;
                for (&v, &w) in &adj[u] {
                    next[v] += share * w;
                }
            }
        }

        if dangling_sum > 0.0 {
            let dangling_contrib = d * dangling_sum * inv_n;
            for r in &mut next {
                *r += dangling_contrib;
            }
        }

        rank = next;
    }

    // 4. Add small deterministic priors for entrypoints & root manifests
    let entrypoint_files: HashSet<String> = store
        .get_all_entrypoints(None)
        .into_iter()
        .map(|e| e.file_path)
        .collect();

    let mut scores = HashMap::with_capacity(n);
    let mut in_degree = HashMap::with_capacity(n);
    let mut out_degree = HashMap::with_capacity(n);

    for (i, path) in paths.into_iter().enumerate() {
        let mut s = rank[i];
        if entrypoint_files.contains(&path) {
            s += 0.15 * inv_n;
        }
        if is_root_manifest(&path) {
            s += 0.12 * inv_n;
        }
        if is_test_or_fixture(&path) {
            s *= 0.30;
        }
        in_degree.insert(path.clone(), in_deg[i]);
        out_degree.insert(path.clone(), out_deg[i]);
        scores.insert(path, s);
    }

    GraphRankings {
        scores,
        in_degree,
        out_degree,
    }
}

fn is_test_or_fixture(rel_path: &str) -> bool {
    let lower = rel_path.to_lowercase();
    lower.starts_with("tests/")
        || lower.starts_with("test/")
        || lower.starts_with("plans/")
        || lower.contains("/tests/")
        || lower.contains("/__tests__/")
        || lower.contains("/fixtures/")
        || lower.contains("/golden/")
        || lower.contains("/mocks/")
}

fn is_root_manifest(rel_path: &str) -> bool {
    if rel_path.contains('/') {
        return false;
    }
    matches!(
        rel_path.to_lowercase().as_str(),
        "readme.md" | "cargo.toml" | "package.json" | "pyproject.toml" | "dockerfile"
    )
}

fn select_top_symbols(symbols: &[Symbol], max_count: usize) -> Vec<String> {
    let mut ranked: Vec<&Symbol> = symbols.iter().collect();
    ranked.sort_by(|a, b| {
        let a_prio = symbol_priority(a);
        let b_prio = symbol_priority(b);
        let a_span = a.end_line.saturating_sub(a.start_line);
        let b_span = b.end_line.saturating_sub(b.start_line);
        b_prio
            .cmp(&a_prio)
            .then(b_span.cmp(&a_span))
            .then(a.start_line.cmp(&b.start_line))
    });

    let mut items = Vec::new();
    let mut total_chars = 0usize;
    for sym in ranked.into_iter().take(max_count) {
        let label = match &sym.container_name {
            Some(c) => format!("{}::{}:{}", c, sym.name, sym.start_line),
            None => format!("{}:{}", sym.name, sym.start_line),
        };
        if !items.is_empty() && total_chars + label.len() + 2 > 120 {
            break;
        }
        total_chars += label.len() + 2;
        items.push(label);
    }
    items
}

fn symbol_priority(sym: &Symbol) -> u8 {
    let is_pub = sym.signature.trim_start().starts_with("pub ")
        || sym.signature.trim_start().starts_with("export ");
    let base = match sym.kind {
        SymbolKind::Struct
        | SymbolKind::Class
        | SymbolKind::Trait
        | SymbolKind::Interface
        | SymbolKind::Enum => 4,
        SymbolKind::Function => 3,
        SymbolKind::Method => 2,
        SymbolKind::TypeAlias | SymbolKind::Module => 1,
    };
    if is_pub {
        base + 2
    } else {
        base
    }
}

#[allow(clippy::too_many_arguments)]
fn summarize_file(
    path: &str,
    info: Option<&FileInfo>,
    symbols: &[Symbol],
    score: f64,
    in_deg: usize,
    out_deg: usize,
    is_hub: bool,
    is_entrypoint: bool,
) -> FileSummary {
    let kind = info.map(|i| i.kind).unwrap_or(FileKind::Code);
    let language = info
        .map(|i| i.language.clone())
        .unwrap_or_else(|| "Code".to_string());
    let line_count = info
        .map(|i| i.line_count)
        .filter(|&l| l > 0)
        .unwrap_or_else(|| symbols.iter().map(|s| s.end_line).max().unwrap_or(0));

    let mut tags = Vec::new();
    if kind == FileKind::Code {
        if is_hub {
            tags.push("hub".to_string());
        }
        if is_entrypoint {
            tags.push("entrypoint".to_string());
        }
    } else {
        let tag = match kind {
            FileKind::Doc => "doc",
            FileKind::Config => "config",
            FileKind::Ci => "ci",
            FileKind::Schema => "schema",
            FileKind::Code => "code",
        };
        tags.push(tag.to_string());
    }

    let summary = if let Some(doc) = info.and_then(|i| i.module_doc.as_deref()) {
        truncate_utf8(doc, 80)
    } else if kind == FileKind::Code {
        let layer = infer_architectural_layer(path);
        if layer != "general" {
            format!("{} ({} layer)", language, layer)
        } else {
            format!("{} module", language)
        }
    } else {
        format!("{} file", language)
    };

    let key_items = if kind == FileKind::Code {
        select_top_symbols(symbols, 5)
    } else if let Some(fi) = info {
        let mut items = Vec::new();
        let mut total_chars = 0usize;
        for h in fi.highlights.iter().take(5) {
            let item = format!("{}:{}", h.label, h.line);
            if !items.is_empty() && total_chars + item.len() + 2 > 120 {
                break;
            }
            total_chars += item.len() + 2;
            items.push(item);
        }
        items
    } else {
        Vec::new()
    };

    FileSummary {
        path: path.to_string(),
        kind,
        language,
        line_count,
        score,
        tags,
        summary,
        key_items,
        in_degree: in_deg,
        out_degree: out_deg,
    }
}

fn path_matches_file_scope(indexed_path: &str, scope: &str) -> bool {
    if indexed_path == scope {
        return true;
    }
    if indexed_path.ends_with(scope) {
        let prefix_len = indexed_path.len() - scope.len();
        if prefix_len > 0 && indexed_path.as_bytes()[prefix_len - 1] == b'/' {
            return true;
        }
    }
    false
}

/// Builds the structured `RepoMapData` using PageRank importance and adaptive 2-tier selection.
pub fn build_repo_map(
    store: &CodeStore,
    scope: Option<&str>,
    budget_tokens: usize,
) -> RepoMapData {
    let clamped_budget = if budget_tokens == 0 {
        DEFAULT_MAP_BUDGET_TOKENS
    } else {
        budget_tokens.clamp(MIN_MAP_BUDGET_TOKENS, MAX_MAP_BUDGET_TOKENS)
    };

    let root = store.root_path();
    let root_str = root.to_string_lossy().replace('\\', "/");

    let info_map: HashMap<String, FileInfo> = store.get_all_file_info().into_iter().collect();
    let sym_map: HashMap<String, Vec<Symbol>> = store.get_all_file_symbols().into_iter().collect();

    let mut all_paths: Vec<String> = info_map
        .keys()
        .chain(sym_map.keys())
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    all_paths.sort();

    let clean_scope = scope
        .map(|s| clean_relative_path(&root, s).trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty() && s != ".");

    // 1. Check for single-file zoom mode
    if let Some(ref sc) = clean_scope {
        if let Some(matched_file) = all_paths
            .iter()
            .find(|p| p.as_str() == sc.as_str())
            .or_else(|| all_paths.iter().find(|p| path_matches_file_scope(p, sc)))
        {
            let info = info_map.get(matched_file);
            let kind = info.map(|i| i.kind).unwrap_or(FileKind::Code);
            let language = info
                .map(|i| i.language.clone())
                .unwrap_or_else(|| "Code".to_string());
            let line_count = info.map(|i| i.line_count).unwrap_or(0);
            let module_doc = info.and_then(|i| i.module_doc.clone());

            let outline = if kind == FileKind::Code {
                match store.get_file_outline(matched_file) {
                    Ok(o) => format_outline_concise(&o),
                    Err(_) => format!("{} | 0 symbols\n", matched_file),
                }
            } else if let Some(fi) = info {
                let mut buf = format!("{} | {} ({}L)\n", matched_file, fi.language, fi.line_count);
                for h in &fi.highlights {
                    buf.push_str(&format!("{:>4}  {}\n", h.line, h.label));
                }
                buf
            } else {
                format!("{} | no outline\n", matched_file)
            };

            let deps = if kind == FileKind::Code {
                get_file_dependencies(store, matched_file)
            } else {
                crate::dependency::DependencyReport {
                    path: matched_file.clone(),
                    imports: Vec::new(),
                    external_imports: Vec::new(),
                    imported_by: Vec::new(),
                    circular_dependencies: Vec::new(),
                }
            };

            return RepoMapData {
                root_path: root_str,
                mode: RepoMapMode::FileZoom,
                scope: Some(matched_file.clone()),
                budget_tokens: clamped_budget,
                total_files: all_paths.len(),
                configs_and_docs: Vec::new(),
                hubs_and_files: Vec::new(),
                directories: Vec::new(),
                file_zoom: Some(FileZoomData {
                    path: matched_file.clone(),
                    kind,
                    language,
                    line_count,
                    module_doc,
                    outline,
                    imports: deps.imports,
                    imported_by: deps.imported_by,
                    circular_dependencies: deps.circular_dependencies,
                }),
            };
        }
    }

    // 2. Compute PageRank scores across entire workspace
    let rankings = compute_pagerank(store);
    let entrypoint_files: HashSet<String> = store
        .get_all_entrypoints(None)
        .into_iter()
        .map(|e| e.file_path)
        .collect();

    // Filter paths if directory scope is specified
    let scoped_paths: Vec<String> = if let Some(ref sc) = clean_scope {
        let prefix = format!("{}/", sc);
        all_paths
            .iter()
            .filter(|p| p.starts_with(&prefix) || p.as_str() == sc.as_str())
            .cloned()
            .collect()
    } else {
        all_paths.clone()
    };

    // Identify top hub threshold (in_degree >= 2 or top 20% PageRank among code files)
    let mut code_scores: Vec<f64> = scoped_paths
        .iter()
        .filter(|p| {
            info_map
                .get(*p)
                .map(|i| i.kind == FileKind::Code)
                .unwrap_or(true)
        })
        .filter_map(|p| rankings.scores.get(p).copied())
        .collect();
    code_scores.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let hub_cutoff = if code_scores.len() >= 5 {
        code_scores[code_scores.len() / 5]
    } else {
        f64::INFINITY
    };

    let mut summaries: Vec<FileSummary> = scoped_paths
        .iter()
        .map(|p| {
            let info = info_map.get(p);
            let syms = sym_map.get(p).map(|v| v.as_slice()).unwrap_or(&[]);
            let score = rankings.scores.get(p).copied().unwrap_or(0.0);
            let in_deg = rankings.in_degree.get(p).copied().unwrap_or(0);
            let out_deg = rankings.out_degree.get(p).copied().unwrap_or(0);
            let is_ep = entrypoint_files.contains(p);
            let is_hub = in_deg >= 2 || (score >= hub_cutoff && in_deg >= 1);
            summarize_file(p, info, syms, score, in_deg, out_deg, is_hub, is_ep)
        })
        .collect();

    // Deterministic sort: score desc, path asc
    summaries.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.path.cmp(&b.path))
    });

    let mode = if clean_scope.is_some() {
        RepoMapMode::DirectoryScope
    } else if scoped_paths.len() <= SMALL_REPO_FILE_THRESHOLD {
        RepoMapMode::Small
    } else {
        RepoMapMode::Large
    };

    let mut configs_and_docs = Vec::new();
    let mut code_summaries = Vec::new();

    for s in summaries {
        if s.kind == FileKind::Code {
            code_summaries.push(s);
        } else {
            configs_and_docs.push(s);
        }
    }

    // Build directory map for Large mode (and metadata for UI)
    let mut dir_groups: BTreeMap<String, Vec<&FileSummary>> = BTreeMap::new();
    for s in &code_summaries {
        let dir = Path::new(&s.path)
            .parent()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let dir_key = if dir.is_empty() || dir == "." {
            ".".to_string()
        } else {
            dir
        };
        dir_groups.entry(dir_key).or_default().push(s);
    }

    let mut directories: Vec<DirectorySummary> = dir_groups
        .into_iter()
        .map(|(dir, mut files)| {
            files.sort_by(|a, b| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.path.cmp(&b.path))
            });
            let top_files: Vec<String> = files
                .iter()
                .take(3)
                .filter_map(|f| {
                    Path::new(&f.path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| s.to_string())
                })
                .collect();
            DirectorySummary {
                layer: infer_architectural_layer(&dir),
                file_count: files.len(),
                dir,
                top_files,
            }
        })
        .collect();
    directories.sort_by(|a, b| b.file_count.cmp(&a.file_count).then(a.dir.cmp(&b.dir)));

    RepoMapData {
        root_path: root_str,
        mode,
        scope: clean_scope,
        budget_tokens: clamped_budget,
        total_files: scoped_paths.len(),
        configs_and_docs,
        hubs_and_files: code_summaries,
        directories,
        file_zoom: None,
    }
}

fn format_summary_line(f: &FileSummary) -> String {
    let tags = if f.tags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", f.tags.join(", "))
    };
    let items = if f.key_items.is_empty() {
        String::new()
    } else {
        format!(" | {}", f.key_items.join(", "))
    };
    format!(
        "{} ({}L){} — {}{}\n",
        f.path, f.line_count, tags, f.summary, items
    )
}

/// Renders `RepoMapData` into a compact, strictly token-budgeted text map.
pub fn format_repo_map_text(map: &RepoMapData) -> String {
    if let Some(ref zoom) = map.file_zoom {
        let mut out = String::new();
        if let Some(ref doc) = zoom.module_doc {
            out.push_str(&format!("# {} ({}L, {}) — {}\n", zoom.path, zoom.line_count, zoom.language, doc));
        } else {
            out.push_str(&format!("# {} ({}L, {})\n", zoom.path, zoom.line_count, zoom.language));
        }
        out.push_str(&zoom.outline);
        if !zoom.imports.is_empty() {
            out.push_str(&format!("Imports: {}\n", zoom.imports.join(", ")));
        }
        if !zoom.imported_by.is_empty() {
            out.push_str(&format!("Imported by: {}\n", zoom.imported_by.join(", ")));
        }
        if !zoom.circular_dependencies.is_empty() {
            out.push_str(&format!("Cycles: {}\n", zoom.circular_dependencies.len()));
        }
        return out;
    }

    let budget = map.budget_tokens.max(MIN_MAP_BUDGET_TOKENS);
    let reserve_footer_tokens = 24usize;
    let soft_limit = budget.saturating_sub(reserve_footer_tokens);

    let mode_label = match map.mode {
        RepoMapMode::Small => "full",
        RepoMapMode::Large => "adaptive-2tier",
        RepoMapMode::DirectoryScope => "scope",
        RepoMapMode::FileZoom => "file",
    };

    let mut out = if let Some(ref sc) = map.scope {
        format!(
            "MapCode Repo Map ({} files, scope: {}, mode: {})\n",
            map.total_files, sc, mode_label
        )
    } else {
        format!(
            "MapCode Repo Map ({} files, mode: {})\n",
            map.total_files, mode_label
        )
    };

    if map.total_files == 0 {
        out.push_str("(no supported files indexed)\n");
        return out;
    }

    let mut shown_files = 0usize;

    match map.mode {
        RepoMapMode::Small | RepoMapMode::DirectoryScope => {
            if !map.configs_and_docs.is_empty() {
                let hdr = "\n[Configs & Docs]\n";
                if estimate_tokens(&out) + estimate_tokens(hdr) < soft_limit {
                    out.push_str(hdr);
                    for f in &map.configs_and_docs {
                        let line = format_summary_line(f);
                        if estimate_tokens(&out) + estimate_tokens(&line) > soft_limit {
                            break;
                        }
                        out.push_str(&line);
                        shown_files += 1;
                    }
                }
            }

            if !map.hubs_and_files.is_empty() {
                let hdr = "\n[Code]\n";
                if estimate_tokens(&out) + estimate_tokens(hdr) < soft_limit {
                    out.push_str(hdr);
                    for f in &map.hubs_and_files {
                        let line = format_summary_line(f);
                        if estimate_tokens(&out) + estimate_tokens(&line) > soft_limit {
                            break;
                        }
                        out.push_str(&line);
                        shown_files += 1;
                    }
                }
            }
        }
        RepoMapMode::Large => {
            // Allocate budget slices cleanly: ~20% configs/docs, ~55% core hubs, ~25% directory map
            let config_cap = (soft_limit * 20) / 100;
            let hubs_cap = (soft_limit * 75) / 100;

            if !map.configs_and_docs.is_empty() {
                let hdr = "\n[Key Configs & Docs]\n";
                if estimate_tokens(&out) + estimate_tokens(hdr) < soft_limit {
                    out.push_str(hdr);
                    for f in &map.configs_and_docs {
                        let line = format_summary_line(f);
                        if estimate_tokens(&out) + estimate_tokens(&line) > config_cap
                            && shown_files >= 3
                        {
                            break;
                        }
                        if estimate_tokens(&out) + estimate_tokens(&line) > soft_limit {
                            break;
                        }
                        out.push_str(&line);
                        shown_files += 1;
                    }
                }
            }

            if !map.hubs_and_files.is_empty() {
                let hdr = "\n[Core Hubs & Entrypoints]\n";
                if estimate_tokens(&out) + estimate_tokens(hdr) < soft_limit {
                    out.push_str(hdr);
                    for f in &map.hubs_and_files {
                        let line = format_summary_line(f);
                        if estimate_tokens(&out) + estimate_tokens(&line) > hubs_cap
                            && shown_files >= 8
                        {
                            break;
                        }
                        if estimate_tokens(&out) + estimate_tokens(&line) > soft_limit {
                            break;
                        }
                        out.push_str(&line);
                        shown_files += 1;
                    }
                }
            }

            if !map.directories.is_empty() {
                let hdr = "\n[Directory Map]\n";
                if estimate_tokens(&out) + estimate_tokens(hdr) < soft_limit {
                    out.push_str(hdr);
                    for d in &map.directories {
                        let line = format!(
                            "{}/ ({} files, {}) — {}\n",
                            d.dir,
                            d.file_count,
                            d.layer,
                            d.top_files.join(", ")
                        );
                        if estimate_tokens(&out) + estimate_tokens(&line) > soft_limit {
                            break;
                        }
                        out.push_str(&line);
                    }
                }
            }
        }
        RepoMapMode::FileZoom => {}
    }

    let remaining = map.total_files.saturating_sub(shown_files);
    if remaining > 0 {
        out.push_str(&format!(
            "... (+{} more files; call get_repo_map(scope) or locate_files(query))\n",
            remaining
        ));
    }

    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppGraphNode {
    pub id: String,
    pub layer: String,
    pub language: String,
    pub line_count: usize,
    pub score: f64,
    pub tags: Vec<String>,
    pub summary: String,
    pub key_items: Vec<String>,
    pub in_degree: usize,
    pub out_degree: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppGraphEdge {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppGraphData {
    pub view: String,
    pub total_files: usize,
    pub clustered: bool,
    pub nodes: Vec<AppGraphNode>,
    pub edges: Vec<AppGraphEdge>,
}

/// Builds graph data for the Antigravity MCP App Side Pane (`app_graph_data`).
/// Auto-clusters by directory when `total_files > 150` so large monorepos stay 60fps.
pub fn build_app_graph_data(store: &CodeStore) -> AppGraphData {
    let map = build_repo_map(store, None, MAX_MAP_BUDGET_TOKENS);
    let mut all_summaries: Vec<FileSummary> = Vec::new();
    all_summaries.extend(map.hubs_and_files);
    all_summaries.extend(map.configs_and_docs);

    let total_files = all_summaries.len();
    let path_set: HashSet<String> = all_summaries.iter().map(|s| s.path.clone()).collect();

    if total_files > 150 {
        let mut dir_nodes: BTreeMap<String, Vec<FileSummary>> = BTreeMap::new();
        for s in all_summaries {
            let dir = Path::new(&s.path)
                .parent()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let key = if dir.is_empty() || dir == "." {
                ".".to_string()
            } else {
                dir
            };
            dir_nodes.entry(key).or_default().push(s);
        }

        let mut nodes = Vec::new();
        for (dir, files) in &dir_nodes {
            let total_lines: usize = files.iter().map(|f| f.line_count).sum();
            let top_items: Vec<String> = files
                .iter()
                .take(5)
                .map(|f| {
                    Path::new(&f.path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&f.path)
                        .to_string()
                })
                .collect();
            let layer = infer_architectural_layer(dir);
            nodes.push(AppGraphNode {
                id: format!("{}/", dir),
                layer,
                language: format!("{} files", files.len()),
                line_count: total_lines,
                score: files.iter().map(|f| f.score).sum(),
                tags: vec!["cluster".to_string()],
                summary: format!("{} files in {}/", files.len(), dir),
                key_items: top_items,
                in_degree: files.iter().map(|f| f.in_degree).sum(),
                out_degree: files.iter().map(|f| f.out_degree).sum(),
            });
        }

        let mut edge_set: HashSet<(String, String)> = HashSet::new();
        for (importer, items) in store.get_all_file_imports() {
            let from_dir = Path::new(&importer)
                .parent()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let from_id = if from_dir.is_empty() || from_dir == "." {
                "./".to_string()
            } else {
                format!("{}/", from_dir)
            };
            for item in &items {
                if !item.is_external {
                    if let Some(target) =
                        resolve_import_path_with_files(&path_set, &importer, &item.specifier)
                    {
                        let to_dir = Path::new(&target)
                            .parent()
                            .map(|p| p.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_default();
                        let to_id = if to_dir.is_empty() || to_dir == "." {
                            "./".to_string()
                        } else {
                            format!("{}/", to_dir)
                        };
                        if from_id != to_id {
                            edge_set.insert((from_id.clone(), to_id));
                        }
                    }
                }
            }
        }

        let mut edges: Vec<AppGraphEdge> = edge_set
            .into_iter()
            .map(|(from, to)| AppGraphEdge { from, to })
            .collect();
        edges.sort_by(|a, b| a.from.cmp(&b.from).then(a.to.cmp(&b.to)));

        return AppGraphData {
            view: "repo_map".to_string(),
            total_files,
            clustered: true,
            nodes,
            edges,
        };
    }

    let nodes: Vec<AppGraphNode> = all_summaries
        .into_iter()
        .map(|s| {
            let layer = if s.kind != FileKind::Code {
                "config".to_string()
            } else if s.tags.iter().any(|t| t == "entrypoint") {
                "entrypoint".to_string()
            } else {
                infer_architectural_layer(&s.path)
            };
            AppGraphNode {
                id: s.path,
                layer,
                language: s.language,
                line_count: s.line_count,
                score: (s.score * 10000.0).round() / 10000.0,
                tags: s.tags,
                summary: s.summary,
                key_items: s.key_items,
                in_degree: s.in_degree,
                out_degree: s.out_degree,
            }
        })
        .collect();

    let mut edge_set: HashSet<(String, String)> = HashSet::new();
    for (importer, items) in store.get_all_file_imports() {
        for item in &items {
            if !item.is_external {
                if let Some(target) =
                    resolve_import_path_with_files(&path_set, &importer, &item.specifier)
                {
                    if importer != target {
                        edge_set.insert((importer.clone(), target));
                    }
                }
            }
        }
    }
    let mut edges: Vec<AppGraphEdge> = edge_set
        .into_iter()
        .map(|(from, to)| AppGraphEdge { from, to })
        .collect();
    edges.sort_by(|a, b| a.from.cmp(&b.from).then(a.to.cmp(&b.to)));

    AppGraphData {
        view: "repo_map".to_string(),
        total_files,
        clustered: false,
        nodes,
        edges,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use crate::parser::{FileHighlight, ImportItem, ParsedFileResult};

    fn make_fn_symbol(name: &str, file: &str, start: usize, end: usize) -> Symbol {
        Symbol {
            name: name.to_string(),
            kind: SymbolKind::Function,
            file_path: file.to_string(),
            start_line: start,
            end_line: end,
            signature: format!("pub fn {}()", name),
            doc: None,
            container_name: None,
            callees: Vec::new(),
            calls: Vec::new(),
        }
    }

    #[test]
    fn test_pagerank_ranks_hub_higher_than_leaf() {
        let store = CodeStore::new(PathBuf::from("."));

        // Hub file `src/core.rs` imported by 4 files
        store.update_file_result(
            "src/core.rs",
            ParsedFileResult {
                symbols: vec![make_fn_symbol("core_engine", "src/core.rs", 1, 40)],
                line_count: 45,
                module_doc: Some("Central engine".to_string()),
                ..Default::default()
            },
        );

        for i in 1..=4 {
            let p = format!("src/leaf_{}.rs", i);
            store.update_file_result(
                &p,
                ParsedFileResult {
                    symbols: vec![make_fn_symbol(&format!("run_{}", i), &p, 1, 10)],
                    imports: vec![ImportItem {
                        source_path: p.clone(),
                        specifier: "crate::core".to_string(),
                        is_external: false,
                        line: 1,
                    }],
                    line_count: 15,
                    ..Default::default()
                },
            );
        }

        let rankings = compute_pagerank(&store);
        let core_score = rankings.scores["src/core.rs"];
        let leaf_score = rankings.scores["src/leaf_1.rs"];
        assert!(
            core_score > leaf_score * 1.5,
            "Expected hub score ({}) > leaf score ({})",
            core_score,
            leaf_score
        );
    }

    #[test]
    fn test_budget_cap_respected_on_200_file_repo() {
        let store = CodeStore::new(PathBuf::from("."));

        store.update_non_code_file(
            "README.md",
            FileInfo {
                relative_path: "README.md".to_string(),
                kind: FileKind::Doc,
                language: "Markdown".to_string(),
                line_count: 80,
                module_doc: Some("Synthetic 200-file repository".to_string()),
                highlights: vec![FileHighlight {
                    label: "# Overview".to_string(),
                    line: 1,
                }],
            },
        );

        for i in 0..200 {
            let dir = format!("src/mod_{}", i % 10);
            let p = format!("{}/file_{:03}.rs", dir, i);
            store.update_file_result(
                &p,
                ParsedFileResult {
                    symbols: vec![make_fn_symbol(&format!("handler_{}", i), &p, 1, 30)],
                    line_count: 40,
                    module_doc: Some(format!("Module {} component implementation", i)),
                    ..Default::default()
                },
            );
        }

        let map = build_repo_map(&store, None, 1000);
        assert_eq!(map.mode, RepoMapMode::Large);
        let text = format_repo_map_text(&map);
        let est_tokens = estimate_tokens(&text);
        assert!(
            est_tokens <= 1050,
            "Rendered map exceeded budget: {} tokens > 1050",
            est_tokens
        );
        assert!(text.contains("README.md"));
        assert!(text.contains("[Directory Map]"));
        assert!(text.contains("more files; call get_repo_map"));
    }

    #[test]
    fn test_single_file_scope_zoom() {
        let store = CodeStore::new(PathBuf::from("."));
        store.update_file_result(
            "src/auth.rs",
            ParsedFileResult {
                symbols: vec![make_fn_symbol("verify_token", "src/auth.rs", 5, 25)],
                line_count: 30,
                module_doc: Some("JWT auth verification".to_string()),
                ..Default::default()
            },
        );

        let map = build_repo_map(&store, Some("auth.rs"), 1200);
        assert_eq!(map.mode, RepoMapMode::FileZoom);
        let text = format_repo_map_text(&map);
        assert!(text.contains("src/auth.rs"));
        assert!(text.contains("verify_token"));
        assert!(text.contains("5-25"));
    }
}
