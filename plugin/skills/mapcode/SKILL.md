---
name: mapcode
description: Deep code intelligence runbooks for MapCode's 5 compact-text MCP tools (architecture zoom, laser file routing, symbol inspection, blast-radius audits, and usage tracing).
---

# MapCode Runbooks

Use MapCode's 5 slim tools to minimize discovery round-trips and context token cost before reading or editing code.

## 1. Task-to-File Routing (`locate_files`)

When a task spans unfamiliar modules or a repository exceeds ~40 files:
- Translate the user's intent into 3–6 concise **English technical keywords** (identifiers, concepts, config names) and call `locate_files(query, scope?, limit?)`.
- Read the returned `Read: Symbol Lstart-end` slices directly with native `read_file`.

## 2. Architecture & File Zoom (`get_repo_map`)

- Call `get_repo_map(scope="src/module")` to expand a summarized directory from the Tier-0 map.
- Call `get_repo_map(scope="src/file.rs")` to get a compact symbol outline with line numbers plus forward/reverse dependencies and circular-dependency checks.
- Raise `budget_tokens` (up to `8000`) only when surveying a large monorepo.

## 3. Single-Call Symbol Deep Dive (`inspect_symbol`)

- Call `inspect_symbol(name, file_path?, container?)` to fetch definition location, source slice, callers/callees, and type hierarchy in one turn.
- Set `include_code: false` when you only need relationships, or `include_graph: false` when you only need the source body.

## 4. Pre-Refactor Blast Radius Audit (`get_impact`)

- Before changing a shared function, trait, struct, or hub file, call `get_impact(target, max_depth?)`.
- Review direct callers, transitive callers, affected files, circular dependencies, reachable entrypoints, and the 0–100 risk score before editing.

## 5. Exact References & Regex Search (`find_usages`)

- Call `find_usages(name, scope?)` for whole-word symbol references across indexed source files (definitions tagged `[def]`).
- Pass `regex: true` for raw regex or literal text search across files.
