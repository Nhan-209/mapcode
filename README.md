# MapCode v1.0 — Antigravity-Native Code Intelligence Plugin

MapCode is an Antigravity-native code intelligence plugin written in Rust. It parses your codebase with Tree-sitter, ranks files with damped PageRank, indexes key config/docs/CI/schema files, auto-injects an ultra-compact codebase map at session start (`<= 1,200` tokens, `<20ms` warm load), and exposes **5 compact-text-first MCP tools** so AI knows the exact file and line range to read via native `read_file`.

## Supported Languages & Non-Code Files

- **Code (Tree-sitter AST):** Rust (`.rs`), Python (`.py`), TypeScript/JavaScript (`.ts`, `.tsx`, `.js`, `.jsx`), Go (`.go`), C/C++ (`.c`, `.cpp`, `.h`, `.hpp`), Lua (`.lua`)
- **Configs, Docs, CI & Schemas:** `README.md`, `docs/*.md`, `Cargo.toml`, `package.json`, `pyproject.toml`, `tsconfig.json`, `Dockerfile`, `.github/workflows/*.yml`, `docker-compose*.yml`, `*.sql`, `*.prisma`

## 1-Step Antigravity Plugin Installation

1. Download the plugin archive for your OS from [GitHub Releases](https://github.com/Nhan-209/mapcode/releases):
   - **Windows x64:** `mapcode-plugin-windows-x64.zip`
   - **Linux x64:** `mapcode-plugin-linux-x64.tar.gz`
2. Extract the `mapcode/` folder into your Antigravity plugins directory:
   - **Windows:** `%USERPROFILE%\.gemini\config\plugins\mapcode\`
   - **Linux/macOS:** `~/.gemini/config/plugins/mapcode/`
3. Enable **MapCode** in Antigravity Customizations. (If you previously configured a standalone global `mapcode` MCP server, remove that duplicate entry.)

The bundle ships with:
- `plugin.json` — Plugin metadata & starter prompts
- `hooks.json` — `SessionStart` auto-map injection (`<= 1,200` tokens) + `PostToolUse` incremental cache refresh (`<5ms`)
- `mcp_config.json` — Slim 5-tool stdio MCP server
- `rules/AGENTS.md` — Razor-thin navigation rules (~115 tokens)
- `skills/mapcode/SKILL.md` — On-demand deep runbooks

## The 5 Slim MCP Tools

All 5 tools default to compact text output (`format: "text"`) with optional `format: "json"`.

| Tool | Parameters | Purpose |
| --- | --- | --- |
| `locate_files` | `query`, `scope?`, `limit?`, `format?`, `workspace_path?` | Field-weighted BM25 + 1-hop dependency graph file router returning exact `StartLine..EndLine` slices. |
| `get_repo_map` | `scope?`, `budget_tokens?`, `format?`, `workspace_path?` | PageRank 2-tier repo map, directory zoom, or single-file outline + dependencies. |
| `inspect_symbol` | `name`, `file_path?`, `container?`, `include_code?`, `include_graph?`, `context_lines?`, `format?`, `workspace_path?` | Single-call symbol deep dive: definition, source slice, callers/callees, and type hierarchy. |
| `get_impact` | `target`, `max_depth?`, `format?`, `workspace_path?` | Pre-refactor blast radius: direct/transitive callers, affected files, circular deps, reachable entrypoints, and risk score (0–100). |
| `find_usages` | `name`, `scope?`, `regex?`, `limit?`, `format?`, `workspace_path?` | Whole-word AST-aware symbol references with `[def]` tags, or raw text/regex search (`regex: true`). |

## CLI Usage

```bash
mapcode map --dir . --budget 1200       # Print adaptive PageRank repo map
mapcode locate "auth token refresh"     # Laser-locate top files & line slices
mapcode hook session-start --budget 1200
mapcode hook post-edit
mapcode serve .                         # Start stdio MCP server
```

## License

MIT
