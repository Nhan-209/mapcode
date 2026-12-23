#![allow(
    dead_code,
    clippy::collapsible_if,
    clippy::if_same_then_else,
    clippy::manual_find,
    clippy::unnecessary_sort_by
)]

use std::path::PathBuf;
use std::sync::Arc;

mod architecture;
mod cache;
mod config_parser;
mod dependency;
mod entrypoint;
mod format;
mod hooks;
mod impact;
mod locator;
mod mcp_server;
mod parser;
mod repo_map;
mod resolve;
mod search;
mod store;
mod type_graph;
mod watcher;

use store::CodeStore;

fn print_help() {
    println!("MapCode v{} — Antigravity-Native Code Intelligence Plugin", env!("CARGO_PKG_VERSION"));
    println!("\nUSAGE:");
    println!("    mapcode [DIRECTORY]                       Start slim stdio MCP server");
    println!("    mapcode serve [DIRECTORY]                 Start slim stdio MCP server");
    println!("    mapcode hook session-start [--budget N]   Antigravity SessionStart hook");
    println!("    mapcode hook post-edit                    Antigravity PostToolUse hook");
    println!("    mapcode map [--dir P] [--budget N] [--scope P]   Print adaptive repo map");
    println!("    mapcode locate <QUERY> [--dir P] [--limit N] [--scope P]  Locate files");
    println!("\nFLAGS:");
    println!("    -h, --help       Print help information");
    println!("    -v, --version    Print version information");
}

fn resolve_root(raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    match std::fs::canonicalize(&p) {
        Ok(c) => watcher::strip_unc_prefix(&c),
        Err(_) => watcher::strip_unc_prefix(&p),
    }
}

fn parse_flag_value(args: &[String], flag: &str) -> Option<String> {
    for i in 0..args.len() {
        if args[i] == flag {
            return args.get(i + 1).cloned();
        }
        if let Some(rest) = args[i].strip_prefix(&format!("{}=", flag)) {
            return Some(rest.to_string());
        }
    }
    None
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return Ok(());
    }

    if args.iter().any(|a| a == "-v" || a == "--version") {
        println!("mapcode {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    // Fast synchronous CLI & Hook paths (zero Tokio runtime overhead)
    if let Some(cmd) = args.get(1).map(|s| s.as_str()) {
        match cmd {
            "hook" => {
                let sub = args.get(2).map(|s| s.as_str()).unwrap_or("");
                match sub {
                    "session-start" => {
                        let budget = parse_flag_value(&args[3..], "--budget")
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(repo_map::DEFAULT_MAP_BUDGET_TOKENS);
                        hooks::run_session_start(budget);
                        return Ok(());
                    }
                    "post-edit" => {
                        hooks::run_post_edit();
                        return Ok(());
                    }
                    _ => {
                        println!("{{}}");
                        return Ok(());
                    }
                }
            }
            "map" => {
                let rest = &args[2..];
                let dir = parse_flag_value(rest, "--dir").unwrap_or_else(|| ".".to_string());
                let budget = parse_flag_value(rest, "--budget")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(repo_map::DEFAULT_MAP_BUDGET_TOKENS);
                let scope = parse_flag_value(rest, "--scope");
                let root = resolve_root(&dir);
                let store = Arc::new(CodeStore::new(root.clone()));
                cache::load_or_scan_project(&store, &root);
                let map = repo_map::build_repo_map(&store, scope.as_deref(), budget);
                print!("{}", repo_map::format_repo_map_text(&map));
                return Ok(());
            }
            "locate" => {
                let rest = &args[2..];
                let dir = parse_flag_value(rest, "--dir").unwrap_or_else(|| ".".to_string());
                let limit = parse_flag_value(rest, "--limit")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(locator::DEFAULT_LOCATE_LIMIT);
                let scope = parse_flag_value(rest, "--scope");

                // Collect positional query tokens (skipping known flags and their values)
                let mut query_parts = Vec::new();
                let mut i = 0;
                while i < rest.len() {
                    let a = &rest[i];
                    if a == "--dir" || a == "--limit" || a == "--scope" {
                        i += 2;
                        continue;
                    }
                    if a.starts_with("--dir=")
                        || a.starts_with("--limit=")
                        || a.starts_with("--scope=")
                    {
                        i += 1;
                        continue;
                    }
                    query_parts.push(a.as_str());
                    i += 1;
                }
                let query = query_parts.join(" ");
                let root = resolve_root(&dir);
                let store = Arc::new(CodeStore::new(root.clone()));
                cache::load_or_scan_project(&store, &root);
                let res = locator::locate_files(&store, &query, scope.as_deref(), limit);
                print!("{}", format::format_located_files_text(&res));
                return Ok(());
            }
            "serve" => {
                let dir = args.get(2).map(|s| s.as_str()).unwrap_or(".");
                return run_mcp_server(dir);
            }
            other => {
                // Default: treat positional arg as workspace directory for MCP server
                return run_mcp_server(other);
            }
        }
    }

    run_mcp_server(".")
}

fn run_mcp_server(dir: &str) -> Result<(), Box<dyn std::error::Error>> {
    let root_path = resolve_root(dir);

    eprintln!(
        "[MapCode] Initializing in-memory code map at: {}",
        root_path.display()
    );

    let store = Arc::new(CodeStore::new(root_path.clone()));

    // 1. Initial repository load (warm cache <15ms or cold scan fallback)
    cache::load_or_scan_project(&store, &root_path);

    // 2. Start realtime background watcher
    let initial_watcher = match watcher::start_watcher(store.clone(), root_path.clone()) {
        Ok(w) => {
            eprintln!("[MapCode] Realtime file watcher active.");
            Some(w)
        }
        Err(e) => {
            eprintln!(
                "[MapCode] Warning: Failed to start file watcher: {}. Running with static index.",
                e
            );
            None
        }
    };

    let watcher_handle = Arc::new(watcher::WatcherHandle::new(store.clone(), initial_watcher));

    // 3. Start Stdio MCP Server loop
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(mcp_server::run_stdio_server(store, watcher_handle))?;

    Ok(())
}
