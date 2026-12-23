//! Native Antigravity lifecycle hook handlers (`SessionStart`, `PostToolUse`).
//!
//! Strictly adheres to Antigravity's protojson stdin/stdout contract:
//! - `SessionStart`: emits `{"injectSteps":[{"systemMessage":{"systemMessage":"..."}}]}` or `{}`
//! - `PostToolUse`: emits `{}`
//! - Zero stray bytes on stdout; all diagnostics stay on stderr; fails open on errors.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::cache;
use crate::repo_map::{build_repo_map, format_repo_map_text, DEFAULT_MAP_BUDGET_TOKENS};
use crate::store::CodeStore;
use crate::watcher::strip_unc_prefix;

fn read_all_stdin() -> String {
    let mut buf = String::new();
    let _ = std::io::stdin().read_to_string(&mut buf);
    buf
}

fn extract_workspace_root(payload: &Value) -> Option<PathBuf> {
    // 1. Antigravity camelCase protojson: `workspacePaths: ["/abs/path", ...]`
    if let Some(arr) = payload.get("workspacePaths").and_then(|v| v.as_array()) {
        if let Some(first) = arr.first().and_then(|v| v.as_str()) {
            if !first.is_empty() {
                return Some(PathBuf::from(first));
            }
        }
    }

    // 2. Fallback: `cwd`
    if let Some(cwd) = payload.get("cwd").and_then(|v| v.as_str()) {
        if !cwd.is_empty() {
            return Some(PathBuf::from(cwd));
        }
    }

    // 3. Fallback: process current_dir
    std::env::current_dir().ok()
}

fn extract_edited_file_path(payload: &Value) -> Option<String> {
    let args_obj = payload
        .get("toolCall")
        .and_then(|tc| tc.get("args"))
        .or_else(|| payload.get("tool_input"))
        .or_else(|| payload.get("args"))?;

    for key in ["Path", "path", "TargetFile", "file_path", "target_file"] {
        if let Some(p) = args_obj.get(key).and_then(|v| v.as_str()) {
            if !p.is_empty() {
                return Some(p.to_string());
            }
        }
    }
    None
}

/// Pure testable handler for Antigravity `SessionStart` hook.
pub fn process_session_start_payload(stdin_json: &str, budget_tokens: usize) -> String {
    let payload: Value = if stdin_json.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(stdin_json) {
            Ok(v) => v,
            Err(_) => return "{}".to_string(),
        }
    };

    let raw_root = match extract_workspace_root(&payload) {
        Some(p) => p,
        None => return "{}".to_string(),
    };

    let root = match std::fs::canonicalize(&raw_root) {
        Ok(p) => strip_unc_prefix(&p),
        Err(_) => strip_unc_prefix(&raw_root),
    };

    if !root.exists() || !root.is_dir() {
        return "{}".to_string();
    }

    let store = Arc::new(CodeStore::new(root.clone()));
    cache::load_or_scan_project(&store, &root);

    if store.total_indexed_files() == 0 {
        return "{}".to_string();
    }

    let budget = if budget_tokens == 0 {
        DEFAULT_MAP_BUDGET_TOKENS
    } else {
        budget_tokens
    };

    let map = build_repo_map(&store, None, budget);
    let rendered = format_repo_map_text(&map);
    let wrapped = format!("<mapcode_repo_map>\n{}</mapcode_repo_map>", rendered);

    let out = json!({
        "injectSteps": [
            {
                "systemMessage": {
                    "systemMessage": wrapped
                }
            }
        ]
    });

    serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_string())
}

/// Pure testable handler for Antigravity `PostToolUse` hook.
pub fn process_post_edit_payload(stdin_json: &str) -> String {
    if stdin_json.trim().is_empty() {
        return "{}".to_string();
    }

    let payload: Value = match serde_json::from_str(stdin_json) {
        Ok(v) => v,
        Err(_) => return "{}".to_string(),
    };

    if let (Some(raw_root), Some(edited_path)) =
        (extract_workspace_root(&payload), extract_edited_file_path(&payload))
    {
        let root = match std::fs::canonicalize(&raw_root) {
            Ok(p) => strip_unc_prefix(&p),
            Err(_) => strip_unc_prefix(&raw_root),
        };
        if root.exists() && root.is_dir() {
            if let Err(e) = cache::update_single_file_cache(&root, Path::new(&edited_path)) {
                eprintln!("[MapCode Hook] PostToolUse cache refresh skipped: {}", e);
            }
        }
    }

    "{}".to_string()
}

pub fn run_session_start(budget_tokens: usize) {
    let stdin_data = read_all_stdin();
    let response = process_session_start_payload(&stdin_data, budget_tokens);
    println!("{}", response);
}

pub fn run_post_edit() {
    let stdin_data = read_all_stdin();
    let response = process_post_edit_payload(&stdin_data);
    println!("{}", response);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_session_start_empty_dir_returns_empty_json() {
        let temp_dir =
            std::env::temp_dir().join(format!("mapcode_hook_empty_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        let input = json!({
            "hookEventName": "SessionStart",
            "workspacePaths": [temp_dir.to_string_lossy()]
        })
        .to_string();

        let out = process_session_start_payload(&input, 1200);
        assert_eq!(out, "{}");

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_session_start_and_post_edit_contracts() {
        let temp_dir =
            std::env::temp_dir().join(format!("mapcode_hook_live_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(temp_dir.join("src")).unwrap();
        let file_path = temp_dir.join("src").join("app.rs");
        fs::write(&file_path, "//! Main app\npub fn start_app() {}\n").unwrap();

        let start_input = json!({
            "hookEventName": "SessionStart",
            "workspacePaths": [temp_dir.to_string_lossy()]
        })
        .to_string();

        let start_out = process_session_start_payload(&start_input, 1200);
        let parsed: Value = serde_json::from_str(&start_out).expect("valid JSON");
        let msg = parsed["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .expect("injectSteps systemMessage present");
        assert!(msg.starts_with("<mapcode_repo_map>"));
        assert!(msg.contains("src/app.rs"));
        assert!(msg.contains("start_app"));

        // Edit file and invoke PostToolUse hook
        fs::write(&file_path, "//! Main app v2\npub fn run_server_v2() {}\n").unwrap();
        let edit_input = json!({
            "hookEventName": "PostToolUse",
            "workspacePaths": [temp_dir.to_string_lossy()],
            "toolCall": {
                "name": "edit_file",
                "args": {
                    "Path": file_path.to_string_lossy()
                }
            }
        })
        .to_string();

        let edit_out = process_post_edit_payload(&edit_input);
        assert_eq!(edit_out, "{}");

        // Subsequent SessionStart sees updated symbol from warm cache
        let start_out_2 = process_session_start_payload(&start_input, 1200);
        let parsed_2: Value = serde_json::from_str(&start_out_2).expect("valid JSON");
        let msg_2 = parsed_2["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap();
        assert!(msg_2.contains("run_server_v2"));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_malformed_stdin_fails_open() {
        assert_eq!(process_session_start_payload("{not-json", 1200), "{}");
        assert_eq!(process_post_edit_payload("{not-json"), "{}");
    }
}
