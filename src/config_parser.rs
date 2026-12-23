use std::path::Path;

use crate::parser::{truncate_utf8, FileHighlight, FileInfo, FileKind};

/// Maximum file size (256 KB) for non-code config/docs indexing to avoid cache bloat.
pub const MAX_NON_CODE_BYTES: u64 = 256 * 1024;

/// Maximum number of highlights stored per non-code file.
const MAX_HIGHLIGHTS: usize = 12;

/// Determines whether a file is a supported non-code config/docs/CI/schema file.
pub fn is_supported_non_code(path: &Path) -> Option<FileKind> {
    let file_name = path.file_name()?.to_str()?;
    let lower_name = file_name.to_lowercase();
    let norm_path = path.to_string_lossy().replace('\\', "/").to_lowercase();

    // 1. CI & Orchestration YAML
    if (norm_path.contains(".github/workflows/") || norm_path.starts_with(".github/workflows/"))
        && (lower_name.ends_with(".yml") || lower_name.ends_with(".yaml"))
    {
        return Some(FileKind::Ci);
    }
    if (lower_name == "docker-compose.yml"
        || lower_name == "docker-compose.yaml"
        || lower_name == "compose.yml"
        || lower_name == "compose.yaml"
        || (lower_name.starts_with("docker-compose.")
            && (lower_name.ends_with(".yml") || lower_name.ends_with(".yaml"))))
    {
        return Some(FileKind::Ci);
    }

    // 2. Database / Data Schemas
    if lower_name.ends_with(".prisma") || lower_name.ends_with(".sql") {
        return Some(FileKind::Schema);
    }

    // 3. Documentation (Markdown)
    if lower_name.ends_with(".md") {
        return Some(FileKind::Doc);
    }

    // 4. Strictly allowlisted project config / container manifests (never lockfiles)
    if matches!(
        lower_name.as_str(),
        "cargo.toml"
            | "pyproject.toml"
            | "package.json"
            | "tsconfig.json"
            | "plugin.json"
            | "hooks.json"
            | "mcp_config.json"
            | "dockerfile"
    ) || lower_name.starts_with("dockerfile.")
        || lower_name.ends_with(".dockerfile")
    {
        return Some(FileKind::Config);
    }

    None
}

/// Parses a supported non-code file into a deterministic `FileInfo` with summary & highlights.
pub fn parse_non_code_file(rel_path: &str, content: &str, kind: FileKind) -> FileInfo {
    let line_count = if content.is_empty() {
        0
    } else {
        content.lines().count()
    };

    let lower_name = Path::new(rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();

    let (language, module_doc, highlights) = if lower_name.ends_with(".md") {
        parse_markdown(content)
    } else if lower_name.ends_with(".toml") {
        parse_toml(content)
    } else if lower_name.ends_with(".json") {
        parse_json(&lower_name, content)
    } else if lower_name.ends_with(".yml") || lower_name.ends_with(".yaml") {
        parse_yaml(content)
    } else if lower_name == "dockerfile"
        || lower_name.starts_with("dockerfile.")
        || lower_name.ends_with(".dockerfile")
    {
        parse_dockerfile(content)
    } else if lower_name.ends_with(".sql") {
        parse_sql(content)
    } else if lower_name.ends_with(".prisma") {
        parse_prisma(content)
    } else {
        ("Config".to_string(), None, Vec::new())
    };

    FileInfo {
        relative_path: rel_path.to_string(),
        kind,
        language,
        line_count,
        module_doc: module_doc.map(|d| truncate_utf8(&d, 120)),
        highlights,
    }
}

fn parse_markdown(content: &str) -> (String, Option<String>, Vec<FileHighlight>) {
    let mut highlights = Vec::new();
    let mut summary: Option<String> = None;
    let mut in_code_fence = false;
    let mut in_frontmatter = false;
    let mut first_h1: Option<String> = None;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_num = idx + 1;
        let trimmed = raw_line.trim();

        // Skip YAML frontmatter at top of file
        if idx == 0 && trimmed == "---" {
            in_frontmatter = true;
            continue;
        }
        if in_frontmatter {
            if trimmed == "---" {
                in_frontmatter = false;
            }
            continue;
        }

        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence {
            continue;
        }

        if let Some(h1) = trimmed.strip_prefix("# ") {
            let text = h1.trim();
            if !text.is_empty() {
                if first_h1.is_none() {
                    first_h1 = Some(text.to_string());
                }
                if highlights.len() < MAX_HIGHLIGHTS {
                    highlights.push(FileHighlight {
                        label: format!("# {}", truncate_utf8(text, 60)),
                        line: line_num,
                    });
                }
            }
            continue;
        }

        if let Some(h2) = trimmed.strip_prefix("## ") {
            let text = h2.trim();
            if !text.is_empty() && highlights.len() < MAX_HIGHLIGHTS {
                highlights.push(FileHighlight {
                    label: format!("## {}", truncate_utf8(text, 60)),
                    line: line_num,
                });
            }
            continue;
        }

        // Capture first clean prose summary line
        if summary.is_none()
            && !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && !trimmed.starts_with("![")
            && !trimmed.starts_with("[![")
            && !trimmed.starts_with('<')
            && !trimmed.starts_with("---")
            && !trimmed.starts_with("```")
            && !trimmed.starts_with('|')
        {
            let clean = trimmed
                .trim_start_matches("> ")
                .trim_start_matches("- ")
                .trim();
            if clean.len() >= 8 {
                summary = Some(clean.to_string());
            }
        }
    }

    let doc = summary.or(first_h1);
    ("Markdown".to_string(), doc, highlights)
}

fn parse_toml(content: &str) -> (String, Option<String>, Vec<FileHighlight>) {
    let mut highlights = Vec::new();
    let mut section = String::new();
    let mut pkg_name: Option<String> = None;
    let mut pkg_desc: Option<String> = None;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_num = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed.trim_matches(|c| c == '[' || c == ']').trim().to_string();
            if matches!(
                section.as_str(),
                "package"
                    | "project"
                    | "workspace"
                    | "bin"
                    | "lib"
                    | "dependencies"
                    | "project.scripts"
                    | "tool.poetry"
                    | "tool.poetry.scripts"
            ) && highlights.len() < MAX_HIGHLIGHTS
            {
                highlights.push(FileHighlight {
                    label: format!("[{}]", section),
                    line: line_num,
                });
            }
            continue;
        }

        if let Some((key, val)) = trimmed.split_once('=') {
            let k = key.trim();
            let v = val.trim().trim_matches('"').trim_matches('\'');

            if matches!(section.as_str(), "package" | "project" | "tool.poetry") {
                if k == "name" && pkg_name.is_none() {
                    pkg_name = Some(v.to_string());
                } else if k == "description" && pkg_desc.is_none() {
                    pkg_desc = Some(v.to_string());
                }
            } else if section == "bin" && k == "name" && highlights.len() < MAX_HIGHLIGHTS {
                highlights.push(FileHighlight {
                    label: format!("bin:{}", v),
                    line: line_num,
                });
            } else if matches!(section.as_str(), "project.scripts" | "tool.poetry.scripts")
                && highlights.len() < MAX_HIGHLIGHTS
            {
                highlights.push(FileHighlight {
                    label: format!("script:{}", k),
                    line: line_num,
                });
            } else if section == "workspace" && k == "members" && highlights.len() < MAX_HIGHLIGHTS
            {
                highlights.push(FileHighlight {
                    label: format!("members: {}", truncate_utf8(val.trim(), 50)),
                    line: line_num,
                });
            }
        }
    }

    let doc = match (pkg_name, pkg_desc) {
        (Some(n), Some(d)) => Some(format!("{} — {}", n, d)),
        (Some(n), None) => Some(format!("Package {}", n)),
        (None, Some(d)) => Some(d),
        (None, None) => None,
    };

    ("TOML".to_string(), doc, highlights)
}

fn find_json_key_line(content: &str, key: &str) -> usize {
    let needle = format!("\"{}\"", key);
    for (idx, line) in content.lines().enumerate() {
        if line.contains(&needle) {
            return idx + 1;
        }
    }
    1
}

fn parse_json(lower_name: &str, content: &str) -> (String, Option<String>, Vec<FileHighlight>) {
    let mut highlights = Vec::new();
    let parsed: serde_json::Value = match serde_json::from_str(content) {
        Ok(v) => v,
        Err(_) => return ("JSON".to_string(), None, highlights),
    };

    let obj = match parsed.as_object() {
        Some(o) => o,
        None => return ("JSON".to_string(), None, highlights),
    };

    let name = obj
        .get("displayName")
        .or_else(|| obj.get("name"))
        .and_then(|v| v.as_str());
    let desc = obj.get("description").and_then(|v| v.as_str());

    let doc = match (name, desc) {
        (Some(n), Some(d)) => Some(format!("{} — {}", n, d)),
        (Some(n), None) => Some(n.to_string()),
        (None, Some(d)) => Some(d.to_string()),
        (None, None) => {
            if lower_name == "tsconfig.json" {
                Some("TypeScript compiler configuration".to_string())
            } else if lower_name == "hooks.json" {
                Some("Antigravity lifecycle hooks configuration".to_string())
            } else if lower_name == "mcp_config.json" {
                Some("MCP servers configuration".to_string())
            } else {
                None
            }
        }
    };

    if lower_name == "package.json" {
        if let Some(scripts) = obj.get("scripts").and_then(|v| v.as_object()) {
            let mut keys: Vec<&String> = scripts.keys().collect();
            keys.sort();
            for k in keys.into_iter().take(6) {
                if highlights.len() < MAX_HIGHLIGHTS {
                    highlights.push(FileHighlight {
                        label: format!("script:{}", k),
                        line: find_json_key_line(content, k),
                    });
                }
            }
        }

        const KEY_FRAMEWORKS: &[&str] = &[
            "react",
            "next",
            "vue",
            "svelte",
            "express",
            "fastify",
            "@nestjs/core",
            "vite",
            "tailwindcss",
            "typescript",
            "prisma",
            "@modelcontextprotocol/sdk",
        ];

        for dep_section in ["dependencies", "devDependencies"] {
            if let Some(deps) = obj.get(dep_section).and_then(|v| v.as_object()) {
                for fw in KEY_FRAMEWORKS {
                    if deps.contains_key(*fw) && highlights.len() < MAX_HIGHLIGHTS {
                        highlights.push(FileHighlight {
                            label: format!("dep:{}", fw),
                            line: find_json_key_line(content, fw),
                        });
                    }
                }
            }
        }
    } else if lower_name == "mcp_config.json" {
        if let Some(servers) = obj.get("mcpServers").and_then(|v| v.as_object()) {
            let mut keys: Vec<&String> = servers.keys().collect();
            keys.sort();
            for k in keys {
                if highlights.len() < MAX_HIGHLIGHTS {
                    highlights.push(FileHighlight {
                        label: format!("mcp:{}", k),
                        line: find_json_key_line(content, k),
                    });
                }
            }
        }
    } else if lower_name == "hooks.json" {
        if let Some(hooks) = obj.get("hooks").and_then(|v| v.as_object()) {
            let mut keys: Vec<&String> = hooks.keys().collect();
            keys.sort();
            for k in keys {
                if highlights.len() < MAX_HIGHLIGHTS {
                    highlights.push(FileHighlight {
                        label: format!("hook:{}", k),
                        line: find_json_key_line(content, k),
                    });
                }
            }
        }
    } else {
        let mut keys: Vec<&String> = obj.keys().collect();
        keys.sort();
        for k in keys.into_iter().take(MAX_HIGHLIGHTS) {
            highlights.push(FileHighlight {
                label: k.clone(),
                line: find_json_key_line(content, k),
            });
        }
    }

    ("JSON".to_string(), doc, highlights)
}

fn parse_yaml(content: &str) -> (String, Option<String>, Vec<FileHighlight>) {
    let mut highlights = Vec::new();
    let mut workflow_name: Option<String> = None;
    let mut triggers: Vec<String> = Vec::new();
    let mut current_top_section = String::new();
    let mut child_indent: Option<usize> = None;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_num = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let indent = raw_line.len() - raw_line.trim_start().len();

        if indent == 0 {
            child_indent = None;
            if let Some(rest) = trimmed.strip_prefix("name:") {
                let val = rest.trim().trim_matches('"').trim_matches('\'');
                if !val.is_empty() {
                    workflow_name = Some(val.to_string());
                }
                current_top_section.clear();
            } else if let Some(key) = trimmed.split(':').next() {
                current_top_section = key.trim().to_string();
                if current_top_section == "on" {
                    // Handle inline `on: [push, pull_request]` or `on: push`
                    if let Some(rest) = trimmed.strip_prefix("on:") {
                        let rest = rest.trim();
                        if !rest.is_empty() {
                            for t in rest.trim_matches(&['[', ']'][..]).split(',') {
                                let t = t.trim().trim_matches('"').trim_matches('\'');
                                if !t.is_empty() {
                                    triggers.push(t.to_string());
                                }
                            }
                        }
                    }
                }
            }
            continue;
        }

        if current_top_section == "on" {
            let expected = *child_indent.get_or_insert(indent);
            if indent == expected {
                let key = trimmed
                    .trim_start_matches("- ")
                    .split(':')
                    .next()
                    .unwrap_or("")
                    .trim();
                if !key.is_empty() && !triggers.contains(&key.to_string()) {
                    triggers.push(key.to_string());
                }
            }
        } else if current_top_section == "jobs" || current_top_section == "services" {
            let expected = *child_indent.get_or_insert(indent);
            if indent == expected && trimmed.ends_with(':') {
                let key = trimmed.trim_end_matches(':').trim();
                if !key.is_empty() && highlights.len() < MAX_HIGHLIGHTS {
                    let prefix = if current_top_section == "jobs" {
                        "job"
                    } else {
                        "service"
                    };
                    highlights.push(FileHighlight {
                        label: format!("{}:{}", prefix, key),
                        line: line_num,
                    });
                }
            }
        }
    }

    let doc = match (workflow_name, triggers.is_empty()) {
        (Some(name), false) => Some(format!("{} (on: {})", name, triggers.join(", "))),
        (Some(name), true) => Some(name),
        (None, false) => Some(format!("Workflow (on: {})", triggers.join(", "))),
        (None, true) => None,
    };

    ("YAML".to_string(), doc, highlights)
}

fn parse_dockerfile(content: &str) -> (String, Option<String>, Vec<FileHighlight>) {
    let mut highlights = Vec::new();
    let mut base_image: Option<String> = None;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_num = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let upper = trimmed.to_uppercase();
        if upper.starts_with("FROM ") {
            let rest = trimmed[5..].trim();
            if base_image.is_none() {
                base_image = Some(rest.to_string());
            }
            if highlights.len() < MAX_HIGHLIGHTS {
                highlights.push(FileHighlight {
                    label: format!("FROM {}", truncate_utf8(rest, 48)),
                    line: line_num,
                });
            }
        } else if upper.starts_with("EXPOSE ")
            || upper.starts_with("ENTRYPOINT ")
            || upper.starts_with("CMD ")
        {
            if highlights.len() < MAX_HIGHLIGHTS {
                highlights.push(FileHighlight {
                    label: truncate_utf8(trimmed, 60),
                    line: line_num,
                });
            }
        }
    }

    let doc = base_image.map(|img| format!("Docker image from {}", img));
    ("Dockerfile".to_string(), doc, highlights)
}

fn parse_sql(content: &str) -> (String, Option<String>, Vec<FileHighlight>) {
    let mut highlights = Vec::new();
    let mut tables = Vec::new();

    for (idx, raw_line) in content.lines().enumerate() {
        let line_num = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with("--") {
            continue;
        }

        let upper = trimmed.to_uppercase();
        let kind_prefix = if upper.starts_with("CREATE TABLE") {
            Some(("table", "CREATE TABLE"))
        } else if upper.starts_with("CREATE VIEW") || upper.starts_with("CREATE OR REPLACE VIEW") {
            Some(("view", "VIEW"))
        } else if upper.starts_with("ALTER TABLE") {
            Some(("alter", "ALTER TABLE"))
        } else {
            None
        };

        if let Some((tag, marker)) = kind_prefix {
            if let Some(pos) = upper.find(marker) {
                let after = trimmed[pos + marker.len()..].trim();
                let after_upper = after.to_uppercase();
                let name_part = if after_upper.starts_with("IF NOT EXISTS ") {
                    after[14..].trim()
                } else {
                    after
                };
                let ident = name_part
                    .split(|c: char| c.is_whitespace() || c == '(' || c == ';')
                    .next()
                    .unwrap_or("")
                    .trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']');
                if !ident.is_empty() {
                    if tag == "table" {
                        tables.push(ident.to_string());
                    }
                    if highlights.len() < MAX_HIGHLIGHTS {
                        highlights.push(FileHighlight {
                            label: format!("{}:{}", tag, ident),
                            line: line_num,
                        });
                    }
                }
            }
        }
    }

    let doc = if !tables.is_empty() {
        Some(format!("SQL schema ({})", tables.join(", ")))
    } else {
        Some("SQL script".to_string())
    };

    ("SQL".to_string(), doc, highlights)
}

fn parse_prisma(content: &str) -> (String, Option<String>, Vec<FileHighlight>) {
    let mut highlights = Vec::new();
    let mut models = Vec::new();

    for (idx, raw_line) in content.lines().enumerate() {
        let line_num = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }

        for kw in ["model ", "enum ", "datasource ", "generator "] {
            if let Some(rest) = trimmed.strip_prefix(kw) {
                let ident = rest
                    .split(|c: char| c.is_whitespace() || c == '{')
                    .next()
                    .unwrap_or("");
                if !ident.is_empty() {
                    let tag = kw.trim();
                    if tag == "model" {
                        models.push(ident.to_string());
                    }
                    if highlights.len() < MAX_HIGHLIGHTS {
                        highlights.push(FileHighlight {
                            label: format!("{}:{}", tag, ident),
                            line: line_num,
                        });
                    }
                }
            }
        }
    }

    let doc = if !models.is_empty() {
        Some(format!("Prisma schema ({})", models.join(", ")))
    } else {
        Some("Prisma schema".to_string())
    };

    ("Prisma".to_string(), doc, highlights)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_supported_non_code_allowlist() {
        assert_eq!(is_supported_non_code(Path::new("README.md")), Some(FileKind::Doc));
        assert_eq!(is_supported_non_code(Path::new("docs/arch.md")), Some(FileKind::Doc));
        assert_eq!(is_supported_non_code(Path::new("Cargo.toml")), Some(FileKind::Config));
        assert_eq!(is_supported_non_code(Path::new("package.json")), Some(FileKind::Config));
        assert_eq!(is_supported_non_code(Path::new("Dockerfile")), Some(FileKind::Config));
        assert_eq!(
            is_supported_non_code(Path::new(".github/workflows/ci.yml")),
            Some(FileKind::Ci)
        );
        assert_eq!(
            is_supported_non_code(Path::new("docker-compose.yml")),
            Some(FileKind::Ci)
        );
        assert_eq!(
            is_supported_non_code(Path::new("prisma/schema.prisma")),
            Some(FileKind::Schema)
        );
        assert_eq!(
            is_supported_non_code(Path::new("migrations/001_init.sql")),
            Some(FileKind::Schema)
        );

        // Must NOT match lockfiles or arbitrary JSON/YAML
        assert_eq!(is_supported_non_code(Path::new("package-lock.json")), None);
        assert_eq!(is_supported_non_code(Path::new("Cargo.lock")), None);
        assert_eq!(is_supported_non_code(Path::new("random.json")), None);
        assert_eq!(is_supported_non_code(Path::new("data.yaml")), None);
    }

    #[test]
    fn test_parse_markdown() {
        let md = "---\ntitle: Guide\n---\n# MapCode\n\nBlazing-fast in-memory code map for AI.\n\n## Architecture\n```md\n# Fake Heading\n```\n## Usage\n";
        let info = parse_non_code_file("README.md", md, FileKind::Doc);
        assert_eq!(info.language, "Markdown");
        assert_eq!(
            info.module_doc.as_deref(),
            Some("Blazing-fast in-memory code map for AI.")
        );
        let labels: Vec<&str> = info.highlights.iter().map(|h| h.label.as_str()).collect();
        assert_eq!(labels, vec!["# MapCode", "## Architecture", "## Usage"]);
    }

    #[test]
    fn test_parse_cargo_toml() {
        let toml = "[package]\nname = \"mapcode\"\ndescription = \"Fast code map\"\n\n[[bin]]\nname = \"mapcode\"\n";
        let info = parse_non_code_file("Cargo.toml", toml, FileKind::Config);
        assert_eq!(info.language, "TOML");
        assert_eq!(info.module_doc.as_deref(), Some("mapcode — Fast code map"));
        assert!(info.highlights.iter().any(|h| h.label == "bin:mapcode"));
    }

    #[test]
    fn test_parse_package_json() {
        let json = r#"{
  "name": "web-app",
  "description": "Demo dashboard",
  "scripts": {
    "build": "vite build",
    "dev": "vite"
  },
  "dependencies": {
    "react": "^18.0.0",
    "vite": "^5.0.0"
  }
}"#;
        let info = parse_non_code_file("package.json", json, FileKind::Config);
        assert_eq!(info.module_doc.as_deref(), Some("web-app — Demo dashboard"));
        assert!(info.highlights.iter().any(|h| h.label == "script:build"));
        assert!(info.highlights.iter().any(|h| h.label == "dep:react"));
    }

    #[test]
    fn test_parse_github_workflow_yaml() {
        let yml = "name: CI\n\non:\n  push:\n    branches: [main]\n  pull_request:\n\njobs:\n  check-and-test:\n    runs-on: ubuntu-latest\n  lint:\n    runs-on: ubuntu-latest\n";
        let info = parse_non_code_file(".github/workflows/ci.yml", yml, FileKind::Ci);
        assert_eq!(info.language, "YAML");
        assert_eq!(
            info.module_doc.as_deref(),
            Some("CI (on: push, pull_request)")
        );
        let labels: Vec<&str> = info.highlights.iter().map(|h| h.label.as_str()).collect();
        assert_eq!(labels, vec!["job:check-and-test", "job:lint"]);
        assert_eq!(info.highlights[0].line, 9);
    }

    #[test]
    fn test_parse_dockerfile_sql_prisma() {
        let docker = "FROM rust:1.80-slim AS builder\nEXPOSE 8080\nENTRYPOINT [\"/app/mapcode\"]\n";
        let d_info = parse_non_code_file("Dockerfile", docker, FileKind::Config);
        assert_eq!(
            d_info.module_doc.as_deref(),
            Some("Docker image from rust:1.80-slim AS builder")
        );
        assert_eq!(d_info.highlights.len(), 3);

        let sql = "CREATE TABLE IF NOT EXISTS users (\n  id INT PRIMARY KEY\n);\nCREATE VIEW active_users AS SELECT * FROM users;\n";
        let s_info = parse_non_code_file("schema.sql", sql, FileKind::Schema);
        assert!(s_info.highlights.iter().any(|h| h.label == "table:users" && h.line == 1));
        assert!(s_info.highlights.iter().any(|h| h.label == "view:active_users" && h.line == 4));

        let prisma = "datasource db {\n  provider = \"postgresql\"\n}\nmodel User {\n  id Int @id\n}\nenum Role {\n  ADMIN\n}\n";
        let p_info = parse_non_code_file("prisma/schema.prisma", prisma, FileKind::Schema);
        assert!(p_info.highlights.iter().any(|h| h.label == "model:User" && h.line == 4));
        assert!(p_info.highlights.iter().any(|h| h.label == "enum:Role" && h.line == 7));
    }
}
