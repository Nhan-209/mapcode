use std::path::PathBuf;
use std::sync::Arc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::dependency::get_file_dependencies;
use crate::impact::compute_impact;
use crate::locator::{locate_files, DEFAULT_LOCATE_LIMIT};
use crate::repo_map::{
    build_app_graph_data, build_repo_map, format_repo_map_text, DEFAULT_MAP_BUDGET_TOKENS,
};
use crate::store::CodeStore;
use crate::type_graph::get_type_hierarchy;
use crate::watcher::{strip_unc_prefix, WatcherHandle};

pub const EXPLORER_UI_URI: &str = "ui://mapcode/explorer.html";
pub const EXPLORER_UI_MIME: &str = "text/html;profile=mcp-app";
const EXPLORER_UI_HTML: &str = include_str!("../ui/explorer.html");

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: Option<Value>,
    pub method: String,
    pub params: Option<Value>,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

struct ToolOutput {
    text: String,
    structured: Option<Value>,
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let stripped = uri.strip_prefix("file://")?;
    let decoded = url_decode(stripped);

    #[cfg(windows)]
    {
        let trimmed = decoded.trim_start_matches('/');
        Some(PathBuf::from(trimmed.replace('/', "\\")))
    }
    #[cfg(not(windows))]
    {
        Some(PathBuf::from(decoded))
    }
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn extract_workspace_from_init(params: Option<&Value>) -> Option<PathBuf> {
    let params = params?;

    if let Some(uri) = params.get("rootUri").and_then(|v| v.as_str()) {
        if let Some(path) = uri_to_path(uri) {
            return Some(path);
        }
    }

    if let Some(p) = params.get("rootPath").and_then(|v| v.as_str()) {
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }

    if let Some(folders) = params.get("workspaceFolders").and_then(|v| v.as_array()) {
        if let Some(first) = folders.first() {
            if let Some(uri) = first.get("uri").and_then(|v| v.as_str()) {
                if let Some(path) = uri_to_path(uri) {
                    return Some(path);
                }
            }
        }
    }

    None
}

/// Returns the 5 model-visible slim tools + 1 app-only (`visibility: ["app"]`) UI data tool.
pub fn get_tools_list() -> Value {
    json!([
        {
            "name": "locate_files",
            "description": "Find the most relevant files and exact StartLine..EndLine slices for a task using BM25 + 1-hop dependency graph expansion. Pass concise English technical keywords.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Concise technical keywords or identifiers (e.g. 'pagerank repo map budget' or 'auth token refresh')"
                    },
                    "scope": {
                        "type": "string",
                        "description": "Optional directory prefix or file extension filter (e.g. 'src' or '.rs')"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of files to return (default: 8, max: 20)"
                    },
                    "format": {
                        "type": "string",
                        "enum": ["text", "json"],
                        "description": "Output format (default: 'text')"
                    },
                    "workspace_path": {
                        "type": "string",
                        "description": "Optional workspace root directory to switch to before querying"
                    }
                },
                "required": ["query"]
            }
        },
        {
            "name": "get_repo_map",
            "description": "Get a PageRank-ranked repository map, zoom into a directory, or inspect a single file's compact symbol outline and dependencies.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "scope": {
                        "type": "string",
                        "description": "Optional directory prefix to expand or single file path to zoom into (e.g. 'src' or 'src/mcp_server.rs')"
                    },
                    "budget_tokens": {
                        "type": "integer",
                        "description": "Token budget ceiling for the map (default: 1200, range: 200..8000)"
                    },
                    "format": {
                        "type": "string",
                        "enum": ["text", "json"],
                        "description": "Output format (default: 'text')"
                    },
                    "workspace_path": {
                        "type": "string",
                        "description": "Optional workspace root directory to switch to before querying"
                    }
                }
            },
            "_meta": {
                "ui": {
                    "resourceUri": EXPLORER_UI_URI
                },
                "com.google.antigravity/ui": {
                    "entrypoints": [
                        {
                            "type": "aux_pane",
                            "title": "Code Map",
                            "hideFloatingComposer": true
                        }
                    ]
                }
            }
        },
        {
            "name": "inspect_symbol",
            "description": "Inspect a symbol in one call: definition location, source code slice, callers/callees graph, and type hierarchy.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Symbol name (e.g. 'handle_request' or 'CodeStore::get_call_graph')"
                    },
                    "file_path": {
                        "type": "string",
                        "description": "Optional file path filter to disambiguate identically named symbols"
                    },
                    "container": {
                        "type": "string",
                        "description": "Optional enclosing class/struct/trait name"
                    },
                    "include_code": {
                        "type": "boolean",
                        "description": "Include exact source code lines (default: true)"
                    },
                    "include_graph": {
                        "type": "boolean",
                        "description": "Include callers, callees, and type hierarchy (default: true)"
                    },
                    "context_lines": {
                        "type": "integer",
                        "description": "Extra context lines around source slice (default: 2)"
                    },
                    "format": {
                        "type": "string",
                        "enum": ["text", "json"],
                        "description": "Output format (default: 'text')"
                    },
                    "workspace_path": {
                        "type": "string",
                        "description": "Optional workspace root directory to switch to before querying"
                    }
                },
                "required": ["name"]
            }
        },
        {
            "name": "get_impact",
            "description": "Compute blast-radius impact analysis before refactoring: direct & transitive callers, file dependencies, circular dependencies, reachable entrypoints, and risk score (0-100).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "description": "Symbol name, type name, or file path to analyze"
                    },
                    "max_depth": {
                        "type": "integer",
                        "description": "Maximum transitive caller traversal depth (default: 3, max: 10)"
                    },
                    "format": {
                        "type": "string",
                        "enum": ["text", "json"],
                        "description": "Output format (default: 'text')"
                    },
                    "workspace_path": {
                        "type": "string",
                        "description": "Optional workspace root directory to switch to before querying"
                    }
                },
                "required": ["target"]
            },
            "_meta": {
                "ui": {
                    "resourceUri": EXPLORER_UI_URI
                }
            }
        },
        {
            "name": "find_usages",
            "description": "Find whole-word usages of a symbol across indexed source files with [def] tags, or run a raw text/regex search when regex=true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Identifier name (default) or regex/text pattern when regex=true"
                    },
                    "scope": {
                        "type": "string",
                        "description": "Optional directory prefix or glob filter (e.g. 'src/' or '*.rs')"
                    },
                    "regex": {
                        "type": "boolean",
                        "description": "Treat 'name' as a raw regex/text search pattern instead of whole-word symbol references (default: false)"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum matches to return (default: 50, max: 500)"
                    },
                    "format": {
                        "type": "string",
                        "enum": ["text", "json"],
                        "description": "Output format (default: 'text')"
                    },
                    "workspace_path": {
                        "type": "string",
                        "description": "Optional workspace root directory to switch to before querying"
                    }
                },
                "required": ["name"]
            }
        },
        {
            "name": "app_graph_data",
            "description": "App-only clustered architecture graph payload for the MapCode Side Pane UI (hidden from model).",
            "inputSchema": {
                "type": "object",
                "properties": {}
            },
            "_meta": {
                "ui": {
                    "visibility": ["app"]
                }
            }
        }
    ])
}

pub fn get_resources_list() -> Value {
    json!([
        {
            "uri": EXPLORER_UI_URI,
            "name": "MapCode Code Explorer",
            "description": "Interactive architecture dependency map and blast-radius explorer for Antigravity Side Pane.",
            "mimeType": EXPLORER_UI_MIME,
            "_meta": {
                "ui": {
                    "prefersBorder": false
                }
            }
        }
    ])
}

pub async fn run_stdio_server(
    store: Arc<CodeStore>,
    watcher: Arc<WatcherHandle>,
) -> Result<(), Box<dyn std::error::Error>> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut reader = BufReader::new(stdin).lines();

    eprintln!("[MapCode] MCP Server ready on stdio (5 slim tools + Side Pane MCP App).");

    while let Some(line) = reader.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("[MapCode] Failed to parse JSON-RPC: {}", e);
                let err_resp = JsonRpcResponse {
                    jsonrpc: "2.0",
                    id: None,
                    result: None,
                    error: Some(JsonRpcError {
                        code: -32700,
                        message: format!("Parse error: {}", e),
                        data: None,
                    }),
                };
                let out = serde_json::to_string(&err_resp)? + "\n";
                stdout.write_all(out.as_bytes()).await?;
                stdout.flush().await?;
                continue;
            }
        };

        if req.id.is_none() {
            if req.method == "notifications/initialized" {
                eprintln!("[MapCode] Client initialized notification received.");
            }
            continue;
        }

        let resp = handle_request(&req, &store, &watcher).await;
        let out = serde_json::to_string(&resp)? + "\n";
        stdout.write_all(out.as_bytes()).await?;
        stdout.flush().await?;
    }

    eprintln!("[MapCode] MCP server connection closed.");
    Ok(())
}

async fn handle_request(
    req: &JsonRpcRequest,
    store: &Arc<CodeStore>,
    watcher: &Arc<WatcherHandle>,
) -> JsonRpcResponse {
    let id = req.id.clone();
    match req.method.as_str() {
        "initialize" => {
            if let Some(ws_path) = extract_workspace_from_init(req.params.as_ref()) {
                if ws_path.exists() && ws_path.is_dir() {
                    eprintln!(
                        "[MapCode] Auto-detected workspace from client initialize: {}",
                        ws_path.display()
                    );
                    let _ = watcher.switch_workspace(ws_path);
                }
            }

            let result = json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": {},
                    "resources": {}
                },
                "serverInfo": {
                    "name": "mapcode",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": "Use MapCode's 5 compact-text tools to locate files and verify impact in 1 call: locate_files(query) for task routing, get_repo_map(scope?) for architecture/file outline, inspect_symbol(name) for code+callers+types, get_impact(target) before refactoring shared symbols, and find_usages(name) for references/regex search."
            });
            JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(result),
                error: None,
            }
        }
        "ping" => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(json!({})),
            error: None,
        },
        "tools/list" => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(json!({ "tools": get_tools_list() })),
            error: None,
        },
        "resources/list" => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(json!({ "resources": get_resources_list() })),
            error: None,
        },
        "resources/read" => {
            let uri = req
                .params
                .as_ref()
                .and_then(|p| p.get("uri"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if uri == EXPLORER_UI_URI {
                JsonRpcResponse {
                    jsonrpc: "2.0",
                    id,
                    result: Some(json!({
                        "contents": [
                            {
                                "uri": EXPLORER_UI_URI,
                                "mimeType": EXPLORER_UI_MIME,
                                "text": EXPLORER_UI_HTML
                            }
                        ]
                    })),
                    error: None,
                }
            } else {
                JsonRpcResponse {
                    jsonrpc: "2.0",
                    id,
                    result: None,
                    error: Some(JsonRpcError {
                        code: -32602,
                        message: format!("Unknown resource URI: {}", uri),
                        data: None,
                    }),
                }
            }
        }
        "tools/call" => {
            let result = handle_tool_call(req.params.as_ref(), store, watcher).await;
            match result {
                Ok(out) => {
                    let mut res_obj = json!({
                        "content": [
                            {
                                "type": "text",
                                "text": out.text
                            }
                        ],
                        "isError": false
                    });
                    if let Some(sc) = out.structured {
                        res_obj["structuredContent"] = sc;
                    }
                    JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: Some(res_obj),
                        error: None,
                    }
                }
                Err(err_msg) => JsonRpcResponse {
                    jsonrpc: "2.0",
                    id,
                    result: Some(json!({
                        "content": [
                            {
                                "type": "text",
                                "text": err_msg
                            }
                        ],
                        "isError": true
                    })),
                    error: None,
                },
            }
        }
        _ => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code: -32601,
                message: format!("Method not found: {}", req.method),
                data: None,
            }),
        },
    }
}

fn arg_str<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| args.get(*k).and_then(|v| v.as_str()))
}

fn arg_usize(args: &Value, keys: &[&str]) -> Option<usize> {
    keys.iter().find_map(|k| {
        args.get(*k)
            .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok())))
            .map(|n| n as usize)
    })
}

fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn require_str<'a>(args: &'a Value, keys: &[&str]) -> Result<&'a str, String> {
    arg_str(args, keys).ok_or_else(|| {
        format!(
            "Missing required argument '{}' (accepted: {})",
            keys[0],
            keys.join(", ")
        )
    })
}

fn symbol_not_found(store: &CodeStore, name: &str) -> String {
    let bare = name.rsplit([':', '.']).next().unwrap_or(name);
    let cands = store.fuzzy_search_symbols(bare, None, 5);
    if cands.is_empty() {
        format!(
            "Symbol '{}' not found in indexed codebase. Try 'find_usages' with regex=true.",
            name
        )
    } else {
        let list: Vec<String> = cands
            .iter()
            .map(|c| {
                format!(
                    "{}{} ({}:{})",
                    c.container_name
                        .as_deref()
                        .map(|x| format!("{}::", x))
                        .unwrap_or_default(),
                    c.name,
                    c.file_path,
                    c.line
                )
            })
            .collect();
        format!("Symbol '{}' not found. Did you mean: {}", name, list.join(", "))
    }
}

fn ambiguity_note(defs: &[crate::store::DefinitionResult]) -> Option<String> {
    if defs.len() < 2 {
        return None;
    }
    let others: Vec<String> = defs[1..]
        .iter()
        .take(5)
        .map(|d| {
            format!(
                "{}{} ({}:{})",
                d.container_name
                    .as_deref()
                    .map(|x| format!("{}::", x))
                    .unwrap_or_default(),
                d.name,
                d.file_path,
                d.start_line
            )
        })
        .collect();
    let more = if defs.len() > 6 {
        format!(" (+{} more)", defs.len() - 6)
    } else {
        String::new()
    };
    Some(format!(
        "Other definitions{}: {} (pass file_path or container to select)",
        more,
        others.join(", ")
    ))
}

async fn handle_tool_call(
    params: Option<&Value>,
    store: &Arc<CodeStore>,
    watcher: &Arc<WatcherHandle>,
) -> Result<ToolOutput, String> {
    let params = params.ok_or_else(|| "Missing params in tools/call".to_string())?;
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing 'name' in tools/call params".to_string())?;
    let empty_obj = json!({});
    let args = params.get("arguments").unwrap_or(&empty_obj);

    if let Some(ws_str) = args.get("workspace_path").and_then(|v| v.as_str()) {
        if !ws_str.is_empty() {
            let requested_path = match std::fs::canonicalize(ws_str) {
                Ok(p) => strip_unc_prefix(&p),
                Err(_) => strip_unc_prefix(&PathBuf::from(ws_str)),
            };
            let current_root = strip_unc_prefix(&store.root_path());
            if requested_path != current_root {
                eprintln!(
                    "[MapCode] Auto-switching workspace via workspace_path to: {}",
                    requested_path.display()
                );
                watcher.switch_workspace(requested_path)?;
            }
        }
    }

    let want_json = args
        .get("format")
        .and_then(|v| v.as_str())
        .map(|f| f.eq_ignore_ascii_case("json"))
        .unwrap_or(false);

    match name {
        "locate_files" => {
            let query = require_str(args, &["query", "q"])?;
            let scope = arg_str(args, &["scope", "file_filter"]);
            let limit = arg_usize(args, &["limit"]).unwrap_or(DEFAULT_LOCATE_LIMIT);
            let res = locate_files(store, query, scope, limit);
            let text = if want_json {
                serde_json::to_string_pretty(&res).map_err(|e| e.to_string())?
            } else {
                crate::format::format_located_files_text(&res)
            };
            Ok(ToolOutput {
                text,
                structured: None,
            })
        }
        "get_repo_map" => {
            let scope = arg_str(args, &["scope", "path"]);
            let budget = arg_usize(args, &["budget_tokens", "budget"])
                .unwrap_or(DEFAULT_MAP_BUDGET_TOKENS);
            let map = build_repo_map(store, scope, budget);
            let text = if want_json {
                serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?
            } else {
                format_repo_map_text(&map)
            };
            // Lightweight structuredContent keeps CallToolResult << 64 KB; UI pulls full graph via app_graph_data
            let structured = json!({
                "view": "repo_map",
                "total_files": map.total_files,
                "mode": map.mode,
                "scope": map.scope,
            });
            Ok(ToolOutput {
                text,
                structured: Some(structured),
            })
        }
        "inspect_symbol" => {
            let sym_name = require_str(args, &["name", "symbol_name", "symbol"])?;
            let file_filter = arg_str(args, &["file_path", "file", "path"]);
            let container = arg_str(args, &["container", "container_name"]);
            let include_code = arg_bool(args, "include_code", true);
            let include_graph = arg_bool(args, "include_graph", true);
            let context_lines = arg_usize(args, &["context_lines"]).unwrap_or(2);

            if let Some(fp) = file_filter {
                store.check_and_refresh_file(fp);
            }

            let defs = store.find_definition_advanced(sym_name, file_filter, container);
            let def = match defs.first() {
                Some(d) => d,
                None => return Err(symbol_not_found(store, sym_name)),
            };

            let code_slice = if include_code {
                store
                    .read_symbol_slice(&def.file_path, def.start_line, def.end_line, context_lines)
                    .ok()
            } else {
                None
            };

            let cg = if include_graph {
                Some(store.get_call_graph_advanced(
                    &def.name,
                    Some(&def.file_path),
                    def.container_name.as_deref(),
                ))
            } else {
                None
            };

            let tg = if include_graph {
                get_type_hierarchy(store, &def.name)
            } else {
                None
            };

            let note = ambiguity_note(&defs);

            let text = if want_json {
                let payload = json!({
                    "definition": def,
                    "ambiguity_note": note,
                    "source_code": code_slice,
                    "call_graph": cg,
                    "type_hierarchy": tg,
                });
                serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?
            } else {
                crate::format::format_inspect_symbol_text(
                    def,
                    note.as_deref(),
                    code_slice.as_deref(),
                    cg.as_ref(),
                    tg.as_ref(),
                )
            };
            Ok(ToolOutput {
                text,
                structured: None,
            })
        }
        "get_impact" => {
            let target = require_str(args, &["target", "name", "path"])?;
            let max_depth = arg_usize(args, &["max_depth"]).unwrap_or(3);
            let report = compute_impact(store, target, max_depth);

            let file_deps = if target.contains('/')
                || target.contains('\\')
                || target.contains('.')
                || store.get_file_info(target).is_some()
            {
                Some(get_file_dependencies(store, target))
            } else {
                None
            };

            let structured = json!({
                "view": "impact",
                "impact": report,
                "dependencies": file_deps,
            });

            let text = if want_json {
                serde_json::to_string_pretty(&structured).map_err(|e| e.to_string())?
            } else {
                crate::format::format_impact_concise(&report, file_deps.as_ref())
            };
            Ok(ToolOutput {
                text,
                structured: Some(structured),
            })
        }
        "find_usages" => {
            let pattern = require_str(args, &["name", "query", "pattern"])?;
            let scope = arg_str(args, &["scope", "file_filter"]);
            let use_regex = arg_bool(args, "regex", false);
            let limit = arg_usize(args, &["limit"]).unwrap_or(50);

            let text = if use_regex {
                let matches =
                    crate::search::search_text_in_workspace(store, pattern, true, scope, limit)?;
                if want_json {
                    serde_json::to_string_pretty(&matches).map_err(|e| e.to_string())?
                } else {
                    crate::format::format_matches(&matches, limit, "matches")
                }
            } else {
                let matches =
                    crate::search::find_references_in_workspace(store, pattern, scope, limit)?;
                if want_json {
                    serde_json::to_string_pretty(&matches).map_err(|e| e.to_string())?
                } else {
                    crate::format::format_matches(&matches, limit, "usages")
                }
            };
            Ok(ToolOutput {
                text,
                structured: None,
            })
        }
        "app_graph_data" => {
            let graph = build_app_graph_data(store);
            let structured = serde_json::to_value(&graph).map_err(|e| e.to_string())?;
            let text = serde_json::to_string(&graph).map_err(|e| e.to_string())?;
            Ok(ToolOutput {
                text,
                structured: Some(structured),
            })
        }
        _ => Err(format!("Unknown tool: {}", name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{ParsedFileResult, Symbol, SymbolKind};

    fn setup_test_store() -> (Arc<CodeStore>, Arc<WatcherHandle>) {
        let store = Arc::new(CodeStore::new(PathBuf::from(".")));
        store.update_file_result(
            "src/auth.rs",
            ParsedFileResult {
                symbols: vec![Symbol {
                    name: "verify_token".to_string(),
                    kind: SymbolKind::Function,
                    file_path: "src/auth.rs".to_string(),
                    start_line: 1,
                    end_line: 10,
                    signature: "pub fn verify_token(tok: &str) -> bool".to_string(),
                    doc: Some("Validates JWT auth token".to_string()),
                    container_name: None,
                    callees: Vec::new(),
                    calls: Vec::new(),
                }],
                line_count: 12,
                module_doc: Some("Authentication helpers".to_string()),
                ..Default::default()
            },
        );
        let watcher = Arc::new(WatcherHandle::new(store.clone(), None));
        (store, watcher)
    }

    #[test]
    fn test_tools_list_has_5_model_tools_and_1_app_only_tool() {
        let tools = get_tools_list();
        let arr = tools.as_array().expect("tools should be an array");
        assert_eq!(arr.len(), 6);

        let model_tools: Vec<&str> = arr
            .iter()
            .filter(|t| {
                t.get("_meta")
                    .and_then(|m| m.get("ui"))
                    .and_then(|u| u.get("visibility"))
                    .and_then(|v| v.as_array())
                    .map(|vis| !vis.iter().all(|x| x == "app"))
                    .unwrap_or(true)
            })
            .map(|t| t["name"].as_str().unwrap())
            .collect();

        assert_eq!(
            model_tools,
            vec![
                "locate_files",
                "get_repo_map",
                "inspect_symbol",
                "get_impact",
                "find_usages"
            ]
        );

        let app_tool = arr.iter().find(|t| t["name"] == "app_graph_data").unwrap();
        assert_eq!(app_tool["_meta"]["ui"]["visibility"], json!(["app"]));

        let repo_map_tool = arr.iter().find(|t| t["name"] == "get_repo_map").unwrap();
        assert_eq!(repo_map_tool["_meta"]["ui"]["resourceUri"], EXPLORER_UI_URI);
        assert_eq!(
            repo_map_tool["_meta"]["com.google.antigravity/ui"]["entrypoints"][0]["type"],
            "aux_pane"
        );
    }

    #[test]
    fn test_resources_list_and_html_embed() {
        let res = get_resources_list();
        let arr = res.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["uri"], EXPLORER_UI_URI);
        assert_eq!(arr[0]["mimeType"], EXPLORER_UI_MIME);
        assert!(EXPLORER_UI_HTML.contains("<!DOCTYPE html>"));
        assert!(EXPLORER_UI_HTML.len() < 256 * 1024);
    }

    #[test]
    fn test_uri_to_path_decoding() {
        let p = uri_to_path("file:///tmp/my%20project/app").unwrap();
        assert!(p.to_string_lossy().contains("my project"));
    }

    #[tokio::test]
    async fn test_slim_tools_and_mcp_app_protocol() {
        let (store, watcher) = setup_test_store();

        // 1. locate_files (default text)
        let loc_out = handle_tool_call(
            Some(&json!({ "name": "locate_files", "arguments": { "query": "verify_token auth" } })),
            &store,
            &watcher,
        )
        .await
        .unwrap();
        assert!(loc_out.text.contains("src/auth.rs"));

        // 2. get_repo_map (empty args {} entrypoint launch + structuredContent)
        let map_out = handle_tool_call(
            Some(&json!({ "name": "get_repo_map", "arguments": {} })),
            &store,
            &watcher,
        )
        .await
        .unwrap();
        assert!(map_out.text.contains("src/auth.rs"));
        assert_eq!(map_out.structured.unwrap()["view"], "repo_map");

        // 3. app_graph_data (app-only clustered graph payload)
        let graph_out = handle_tool_call(
            Some(&json!({ "name": "app_graph_data", "arguments": {} })),
            &store,
            &watcher,
        )
        .await
        .unwrap();
        let g_sc = graph_out.structured.unwrap();
        assert_eq!(g_sc["total_files"], 1);
        assert_eq!(g_sc["nodes"][0]["id"], "src/auth.rs");

        // 4. inspect_symbol (missing symbol returns fuzzy suggestion)
        let miss = handle_tool_call(
            Some(&json!({ "name": "inspect_symbol", "arguments": { "name": "verify_tok" } })),
            &store,
            &watcher,
        )
        .await
        .err()
        .unwrap();
        assert!(miss.contains("Did you mean"));

        // 5. get_impact (default text + structuredContent)
        let imp_out = handle_tool_call(
            Some(&json!({ "name": "get_impact", "arguments": { "target": "verify_token" } })),
            &store,
            &watcher,
        )
        .await
        .unwrap();
        assert!(imp_out.text.contains("Impact Analysis: verify_token"));
        assert_eq!(imp_out.structured.unwrap()["view"], "impact");

        // 6. resources/read returns MCP App HTML
        let read_req = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(42)),
            method: "resources/read".to_string(),
            params: Some(json!({ "uri": EXPLORER_UI_URI })),
        };
        let read_resp = handle_request(&read_req, &store, &watcher).await;
        let contents = &read_resp.result.unwrap()["contents"][0];
        assert_eq!(contents["mimeType"], EXPLORER_UI_MIME);
        assert!(contents["text"].as_str().unwrap().contains("MapCode Explorer"));
    }
}
