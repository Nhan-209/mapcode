# MapCode v1.0 Empirical Token-Savings & Latency Benchmark

Reproducible A/B evaluation run via [`tests/benchmark_token_savings.py`](../tests/benchmark_token_savings.py) against the compiled Windows x64 release binary (`mapcode.exe` from GitHub Actions Release run `51302929917`).

## Measured Overhead (Fixed per Session)

| Component | Measured Tokens (`ceil(bytes / 4)`) |
| --- | ---: |
| `plugin/rules/AGENTS.md` | **124** |
| 5 Slim MCP Tool Schemas (`tools/list`) | **1,097** (down ~65% from 15 legacy tools) |
| `SessionStart` Tier-0 Adaptive Map (`--budget 1200`) | **1,189 – 1,203** |
| **Total Fixed Session Overhead** | **~2,410 – 2,424 tokens** |

## Empirical A/B Results Across 3 Repository Scales

| Suite | Files | Recall@3 | Recall@5 | MRR | Warm Hook (CLI) | PostEdit (CLI) | Tier-0 Tok | Baseline / Task | MapCode / Task | Net 5-Task Savings |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Small (`mapcode` repo, 8 real tasks)** | 178 | **100.0%** | **100.0%** | **1.000** | 255.1ms | 282.7ms | 1,189 | 21,506.1 | 846.1 | **93.8%** |
| **Medium (synthetic multi-module, 6 tasks)** | 158 | **100.0%** | **100.0%** | **1.000** | 228.2ms | 46.5ms | 1,201 | 1,725.2 | 74.3 | **67.6%** |
| **Large (synthetic monorepo, 6 tasks)** | 548 | **100.0%** | **100.0%** | **1.000** | 1,184.8ms | 16.5ms | 1,203 | 1,725.2 | 74.3 | **67.6%** |

*Token accounting:* Baseline charges directory listing (capped at 800 tokens) + grep output (250 tokens) + full `read_file` of the target file and 2 top candidate distractors. MapCode charges `AGENTS.md` + 5-tool MCP schemas + Tier-0 Map (amortized over 5 tasks in the right-hand column) + `locate_files` output (skipped when the file is already visible in Tier-0) + exact targeted `StartLine..EndLine` read.

## Calibration Applied from Live Inspection

1. **Test/Fixture PageRank Damping (`0.30x`):** Inspecting `mapcode map` on the `mapcode` repository revealed that 3-node test fixture cycles (`tests/fixtures/edge_cases/cycles/cycle_{a,b,c}.ts`) acted as PageRank sink traps and outranked production `src/` hubs. Applying a `0.30x` damping multiplier to `tests/`, `fixtures/`, `golden/`, `mocks/`, and `plans/` ensures production `src/` hubs and entrypoints consistently dominate `[Core Hubs & Entrypoints]`.
2. **`AGENTS.md` Budget Guardrail:** Trimmed `plugin/rules/AGENTS.md` from 161 tokens down to **124 tokens**, enforced automatically in `.github/workflows/ci.yml`.
3. **Default Tier-0 Budget (`1,200` tokens):** Held within ±0.3% of the 1,200-token ceiling across 158–548 files while preserving key configs, core hubs, and the directory map.

## Honest Limitations & Trade-Offs

- **Single-turn non-codebase chat:** When a user opens a workspace and asks a 1-turn question unrelated to the codebase, the ~2,420 tokens of fixed session overhead (`AGENTS.md` + MCP schemas + `SessionStart` map) yield no savings. MapCode breaks even after 1–2 code-discovery tasks and delivers 67%–94% net savings over typical multi-turn coding sessions.
- **Windows NTFS CLI Subprocess Latency:** End-to-end warm `SessionStart` hook subprocess wall time on Windows NTFS measured ~230–255ms on ~160-file repos and ~1.18s on 548-file repos (including process spawn, directory walk, and JSON cache load), well within the 10s `hooks.json` timeout, though higher than the initial `<20ms` aspiration. Inside the persistent `mapcode serve` MCP server process, queries execute directly against RAM without process spawn or disk re-walks.
- **Purely non-English queries:** Lexical BM25 requires technical identifiers or English keywords; `plugin/rules/AGENTS.md` instructs Antigravity to pass concise English technical keywords to `locate_files`.
