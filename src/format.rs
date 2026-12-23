use crate::store::{CallGraphResult, DefinitionResult, FileOutline, Symbol};

pub fn format_outline_concise(outline: &FileOutline) -> String {
    let mut out = String::new();
    out.push_str(&format!("{} | {} symbols\n", outline.file_path, outline.total_symbols));

    for sym in &outline.symbols {
        let indent = if sym.container_name.is_some() { "  " } else { "" };
        let kind_str = match sym.kind {
            crate::parser::SymbolKind::Function => "fn",
            crate::parser::SymbolKind::Method => "fn",
            crate::parser::SymbolKind::Struct => "struct",
            crate::parser::SymbolKind::Class => "class",
            crate::parser::SymbolKind::Interface => "interface",
            crate::parser::SymbolKind::Trait => "trait",
            crate::parser::SymbolKind::Enum => "enum",
            crate::parser::SymbolKind::TypeAlias => "type",
            crate::parser::SymbolKind::Module => "mod",
        };

        let sig = if !sym.signature.is_empty() {
            sym.signature.trim()
        } else {
            &sym.name
        };

        out.push_str(&format!(
            "{:>4}-{:<4} {}{} {}\n",
            sym.start_line, sym.end_line, indent, kind_str, sig
        ));
    }

    out
}

pub fn format_call_graph_concise(cg: &CallGraphResult) -> String {
    let mut out = String::new();
    out.push_str(&format!("Call Graph for: {}\n", cg.symbol_name));

    if !cg.definitions.is_empty() {
        out.push_str("Definitions:\n");
        for d in &cg.definitions {
            let cont = d.container_name.as_deref().map(|c| format!("{}::", c)).unwrap_or_default();
            out.push_str(&format!("  - {}{} ({}:{})\n", cont, d.name, d.file_path, d.start_line));
        }
    }

    out.push_str(&format!("Callers ({}):\n", cg.callers.len()));
    if cg.callers.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for c in &cg.callers {
            let cont = c.container_name.as_deref().map(|s| format!("{}::", s)).unwrap_or_default();
            out.push_str(&format!("  - {}{} ({}:{})\n", cont, c.name, c.file_path, c.start_line));
        }
    }

    out.push_str(&format!("Callees ({}):\n", cg.callees.len()));
    if cg.callees.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for c in &cg.callees {
            out.push_str(&format!("  - {}\n", c));
        }
    }

    out
}

pub fn format_symbol_code(sym: &Symbol, code_slice: &str) -> String {
    let mut out = String::new();
    let container = sym.container_name.as_deref().map(|c| format!("{}::", c)).unwrap_or_default();
    out.push_str(&format!(
        "Symbol: {}{} ({}:{}) [{} lines]\n",
        container,
        sym.name,
        sym.file_path,
        sym.start_line,
        sym.end_line - sym.start_line + 1
    ));
    out.push_str("```\n");
    out.push_str(code_slice);
    if !code_slice.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("```\n");
    out
}

/// One line per match: `path:line: text` (definitions tagged), grouped implicitly by file order.
pub fn format_matches(matches: &[crate::search::TextMatch], limit: usize, what: &str) -> String {
    if matches.is_empty() {
        return format!("No {} found.\n", what);
    }
    let cap = if limit == 0 { 50 } else { limit.min(500) };
    let mut out = format!("{} {}", matches.len(), what);
    if matches.len() >= cap {
        out.push_str(&format!(
            " (truncated at limit={}; raise 'limit' or narrow with a file filter)",
            cap
        ));
    }
    out.push('\n');
    for m in matches {
        let tag = if m.is_definition { " [def]" } else { "" };
        out.push_str(&format!("{}:{}:{} {}\n", m.file_path, m.line_number, tag, m.line_text));
    }
    out
}

pub fn format_dependencies_concise(dep: &crate::dependency::DependencyReport) -> String {
    let mut out = format!("Dependencies for {}\n", dep.path);
    if !dep.imports.is_empty() {
        out.push_str(&format!("  Imports ({}): {}\n", dep.imports.len(), dep.imports.join(", ")));
    }
    if !dep.imported_by.is_empty() {
        out.push_str(&format!("  Imported by ({}): {}\n", dep.imported_by.len(), dep.imported_by.join(", ")));
    }
    if !dep.external_imports.is_empty() {
        out.push_str(&format!(
            "  External ({}): {}\n",
            dep.external_imports.len(),
            dep.external_imports.join(", ")
        ));
    }
    if !dep.circular_dependencies.is_empty() {
        out.push_str(&format!("  Circular dependencies ({}):\n", dep.circular_dependencies.len()));
        for cycle in &dep.circular_dependencies {
            out.push_str(&format!("    - {}\n", cycle.join(" -> ")));
        }
    }
    out
}

pub fn format_type_graph_concise(tg: &crate::type_graph::TypeGraphReport) -> String {
    let kind = if tg.is_trait { "trait/interface" } else { "type" };
    let mut out = format!("Type Hierarchy: {} ({})\n", tg.name, kind);
    if !tg.supertypes.is_empty() {
        out.push_str(&format!("  Supertypes: {}\n", tg.supertypes.join(", ")));
    }
    if !tg.subtypes.is_empty() {
        out.push_str(&format!("  Subtypes: {}\n", tg.subtypes.join(", ")));
    }
    if !tg.associated_methods.is_empty() {
        let methods: Vec<String> = tg
            .associated_methods
            .iter()
            .take(12)
            .map(|m| format!("{}:{}", m.name, m.start_line))
            .collect();
        out.push_str(&format!("  Methods ({}): {}\n", tg.associated_methods.len(), methods.join(", ")));
    }
    out
}

pub fn format_impact_concise(
    report: &crate::impact::ImpactReport,
    file_deps: Option<&crate::dependency::DependencyReport>,
) -> String {
    let mut out = format!(
        "Impact Analysis: {} | Risk: {}/100 ({})\n",
        report.target, report.risk_score, report.risk_rating
    );

    out.push_str(&format!("Direct callers ({}):\n", report.direct_callers.len()));
    if report.direct_callers.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for c in report.direct_callers.iter().take(20) {
            let cont = c
                .container_name
                .as_deref()
                .map(|s| format!("{}::", s))
                .unwrap_or_default();
            out.push_str(&format!("  - {}{} ({}:{})\n", cont, c.name, c.file_path, c.start_line));
        }
        if report.direct_callers.len() > 20 {
            out.push_str(&format!("  ... (+{} more)\n", report.direct_callers.len() - 20));
        }
    }

    if !report.transitive_callers.is_empty() {
        out.push_str(&format!("Transitive callers ({}):\n", report.transitive_callers.len()));
        for c in report.transitive_callers.iter().take(15) {
            let cont = c
                .container_name
                .as_deref()
                .map(|s| format!("{}::", s))
                .unwrap_or_default();
            out.push_str(&format!("  - {}{} ({}:{})\n", cont, c.name, c.file_path, c.start_line));
        }
        if report.transitive_callers.len() > 15 {
            out.push_str(&format!("  ... (+{} more)\n", report.transitive_callers.len() - 15));
        }
    }

    if !report.dependent_files.is_empty() {
        out.push_str(&format!(
            "Affected files ({}): {}\n",
            report.dependent_files.len(),
            report.dependent_files.join(", ")
        ));
    }

    if !report.reachable_entrypoints.is_empty() {
        let eps: Vec<String> = report
            .reachable_entrypoints
            .iter()
            .map(|e| format!("{} [{}] ({}:{})", e.name, e.category, e.file_path, e.line))
            .collect();
        out.push_str(&format!("Reachable entrypoints ({}): {}\n", eps.len(), eps.join(", ")));
    }

    if let Some(deps) = file_deps {
        if !deps.imports.is_empty() {
            out.push_str(&format!("File imports: {}\n", deps.imports.join(", ")));
        }
        if !deps.imported_by.is_empty() {
            out.push_str(&format!("File imported by: {}\n", deps.imported_by.join(", ")));
        }
        if !deps.circular_dependencies.is_empty() {
            out.push_str(&format!(
                "Circular dependencies ({}): {}\n",
                deps.circular_dependencies.len(),
                deps.circular_dependencies
                    .iter()
                    .map(|c| c.join(" -> "))
                    .collect::<Vec<_>>()
                    .join(" ; ")
            ));
        }
    }

    out
}

pub fn format_located_files_text(res: &crate::locator::LocateResult) -> String {
    if res.files.is_empty() {
        return format!(
            "No files matched query '{}'. Try get_repo_map() or find_usages().\n",
            res.query
        );
    }

    let mut out = format!(
        "Located {} files for '{}' (of {} indexed):\n",
        res.files.len(),
        res.query,
        res.total_candidates
    );

    for (idx, f) in res.files.iter().enumerate() {
        let mut meta = vec![format!("score {:.1}", f.score)];
        if let Some(ref nbr) = f.via_neighbor {
            meta.push(format!("1-hop dep of {}", nbr));
        }
        if !f.matched_terms.is_empty() {
            meta.push(format!("matched: {}", f.matched_terms.join(", ")));
        }
        out.push_str(&format!(
            "{}. {} ({}L) [{}]\n",
            idx + 1,
            f.path,
            f.line_count,
            meta.join(" | ")
        ));

        if !f.slices.is_empty() {
            let slice_strs: Vec<String> = f
                .slices
                .iter()
                .map(|s| {
                    if s.start_line == s.end_line {
                        format!("{} L{}", s.label, s.start_line)
                    } else {
                        format!("{} L{}-{}", s.label, s.start_line, s.end_line)
                    }
                })
                .collect();
            out.push_str(&format!("   Read: {}\n", slice_strs.join(", ")));
        }
    }

    out
}

/// Concise unified symbol inspector output combining definition, optional source slice,
/// optional call graph, and optional type hierarchy.
pub fn format_inspect_symbol_text(
    def: &DefinitionResult,
    ambiguity_note: Option<&str>,
    code_slice: Option<&str>,
    call_graph: Option<&CallGraphResult>,
    type_graph: Option<&crate::type_graph::TypeGraphReport>,
) -> String {
    let mut out = String::new();
    let container = def
        .container_name
        .as_deref()
        .map(|c| format!("{}::", c))
        .unwrap_or_default();
    let kind_str = format!("{:?}", def.kind).to_lowercase();
    out.push_str(&format!(
        "Symbol: {}{} [{}] ({}:L{}-L{})\n",
        container, def.name, kind_str, def.file_path, def.start_line, def.end_line
    ));
    if !def.signature.is_empty() {
        out.push_str(&format!("Signature: {}\n", def.signature.trim()));
    }
    if let Some(ref doc) = def.doc {
        let first_line = doc.lines().next().unwrap_or("").trim();
        if !first_line.is_empty() {
            out.push_str(&format!("Doc: {}\n", first_line));
        }
    }
    if let Some(note) = ambiguity_note {
        out.push_str(&format!("Note: {}\n", note));
    }

    if let Some(code) = code_slice {
        out.push_str("```\n");
        out.push_str(code);
        if !code.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("```\n");
    }

    if let Some(cg) = call_graph {
        let callers: Vec<String> = cg
            .callers
            .iter()
            .take(15)
            .map(|c| {
                let cont = c
                    .container_name
                    .as_deref()
                    .map(|s| format!("{}::", s))
                    .unwrap_or_default();
                format!("{}{} ({}:{})", cont, c.name, c.file_path, c.start_line)
            })
            .collect();
        if callers.is_empty() {
            out.push_str("Callers (0): none\n");
        } else {
            out.push_str(&format!("Callers ({}): {}\n", cg.callers.len(), callers.join(", ")));
        }

        if !cg.callees.is_empty() {
            let callees: Vec<&str> = cg.callees.iter().take(15).map(|s| s.as_str()).collect();
            out.push_str(&format!("Callees ({}): {}\n", cg.callees.len(), callees.join(", ")));
        }
    }

    if let Some(tg) = type_graph {
        out.push_str(&format_type_graph_concise(tg));
    }

    out
}
