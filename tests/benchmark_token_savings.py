#!/usr/bin/env python3
"""
Empirical A/B Token-Savings, Retrieval Accuracy & Latency Benchmark for MapCode v1.0.

Measures:
  1. Retrieval Accuracy (Recall@3, Recall@5, MRR) across Small, Medium (~150 files), and Large (~550 files) repos.
  2. Latency: Cold scan, Warm SessionStart hook, Warm PostToolUse incremental cache update, locate_files.
  3. Net A/B Token Cost:
       MapCode Plugin = rules/AGENTS.md + SessionStart map + 5 slim MCP schemas + locate_files output + targeted slice read
       Baseline       = directory listing + unguided search output + full candidate file reads (typical 3-file discovery)
     Reports both Single-Task (unamortized) and 5-Task Session (amortized) net token reduction.
"""

import argparse
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def est_tokens(text: str) -> int:
    return (len(text.encode("utf-8")) + 3) // 4


def run_cmd(args, stdin_text=None, cwd=None):
    t0 = time.perf_counter()
    proc = subprocess.run(
        args,
        input=stdin_text,
        text=True,
        encoding="utf-8",
        errors="replace",
        capture_output=True,
        cwd=cwd,
        timeout=60,
    )
    ms = (time.perf_counter() - t0) * 1000.0
    return proc, ms


def get_mcp_schema_tokens(binary: str, repo_dir: str) -> int:
    reqs = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"rootPath": repo_dir}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
    ]
    proc, _ = run_cmd([binary, "serve", repo_dir], stdin_text="\n".join(json.dumps(r) for r in reqs) + "\n")
    for line in proc.stdout.splitlines():
        if not line.strip():
            continue
        obj = json.loads(line)
        if obj.get("id") == 2:
            return est_tokens(json.dumps(obj["result"]["tools"]))
    return 0


def read_lines(path: Path, start: int, end: int) -> str:
    try:
        lines = path.read_text(encoding="utf-8", errors="ignore").splitlines()
    except OSError:
        return ""
    s = max(0, start - 1)
    e = min(len(lines), end)
    return "\n".join(lines[s:e])


def read_full(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8", errors="ignore")
    except OSError:
        return ""


def build_synthetic_repo(root: Path, num_modules: int, files_per_mod: int):
    """Generates a realistic multi-language repo with imports, hubs, configs, docs, and ground-truth targets."""
    (root / ".github" / "workflows").mkdir(parents=True, exist_ok=True)
    (root / "docs").mkdir(parents=True, exist_ok=True)
    (root / "prisma").mkdir(parents=True, exist_ok=True)

    (root / "README.md").write_text(
        "# Enterprise Service Platform\n\nModular backend platform with auth, billing, search, and worker queues.\n\n## Architecture\n\n## Deployment\n",
        encoding="utf-8",
    )
    (root / "package.json").write_text(
        json.dumps({
            "name": "enterprise-platform",
            "description": "Multi-module platform API and worker suite",
            "scripts": {"dev": "vite", "build": "tsc && vite build", "test": "vitest run"},
            "dependencies": {"express": "^4.19.0", "prisma": "^5.0.0", "typescript": "^5.5.0"},
        }, indent=2),
        encoding="utf-8",
    )
    (root / ".github" / "workflows" / "deploy.yml").write_text(
        "name: Production Deploy\non:\n  push:\n    branches: [main]\njobs:\n  build-docker:\n    runs-on: ubuntu-latest\n  deploy-k8s:\n    runs-on: ubuntu-latest\n",
        encoding="utf-8",
    )
    (root / "prisma" / "schema.prisma").write_text(
        "datasource db {\n  provider = \"postgresql\"\n}\nmodel Invoice {\n  id Int @id\n  amountCents Int\n}\nmodel SessionToken {\n  id Int @id\n  expiresAt DateTime\n}\n",
        encoding="utf-8",
    )

    # Core hub files with rich realistic code
    (root / "src" / "core").mkdir(parents=True, exist_ok=True)
    (root / "src" / "auth").mkdir(parents=True, exist_ok=True)
    (root / "src" / "billing").mkdir(parents=True, exist_ok=True)
    (root / "src" / "workers").mkdir(parents=True, exist_ok=True)

    (root / "src" / "core" / "database.ts").write_text(
        "// Central PostgreSQL connection pool and transaction manager\n"
        + "\n".join(f"export function poolMetric{i}(v: number) {{ return v + {i}; }}" for i in range(40))
        + "\nexport async function runTransaction<T>(fn: () => Promise<T>): Promise<T> {\n"
        "  // Executes atomic database transaction with retry\n"
        "  return await fn();\n}\n",
        encoding="utf-8",
    )
    (root / "src" / "auth" / "token_refresher.ts").write_text(
        "// OAuth2 and JWT refresh token rotation service\n"
        "import { runTransaction } from '../core/database';\n"
        + "\n".join(f"function helperCheck{i}(x: string) {{ return x.length > {i}; }}" for i in range(35))
        + "\nexport async function refreshAuthToken(refreshToken: string, userId: string): Promise<string> {\n"
        "  return await runTransaction(async () => `${userId}:${refreshToken}:rotated`);\n}\n",
        encoding="utf-8",
    )
    (root / "src" / "billing" / "stripe_webhook.ts").write_text(
        "// Stripe webhook signature verification and invoice reconciliation\n"
        "import { runTransaction } from '../core/database';\n"
        + "\n".join(f"function parseLineItem{i}(n: number) {{ return n * {i}; }}" for i in range(35))
        + "\nexport async function handleStripeWebhook(payload: string, sigHeader: string): Promise<boolean> {\n"
        "  return await runTransaction(async () => payload.length > 0 && sigHeader.startsWith('t='));\n}\n",
        encoding="utf-8",
    )
    (root / "src" / "workers" / "email_dispatcher.py").write_text(
        '"""Async SMTP and transactional email queue worker."""\n'
        + "\n".join(f"def format_template_{i}(name: str) -> str:\n    return f'Hello {{name}} #{i}'\n" for i in range(30))
        + "\ndef dispatch_transactional_email(recipient: str, template_id: str) -> bool:\n"
        "    return bool(recipient and template_id)\n",
        encoding="utf-8",
    )

    # Fill out N modules x M files to reach target scale
    layers = ["services", "controllers", "models", "utils", "handlers"]
    for m in range(num_modules):
        layer = layers[m % len(layers)]
        mod_dir = root / "src" / layer / f"domain_{m:02d}"
        mod_dir.mkdir(parents=True, exist_ok=True)
        for f_idx in range(files_per_mod):
            fpath = mod_dir / f"component_{m:02d}_{f_idx:02d}.ts"
            body = (
                f"// {layer} component {m}-{f_idx}\n"
                "import { runTransaction } from '../../core/database';\n"
                + "\n".join(
                    f"export function processRecord_{m}_{f_idx}_{k}(id: number): number {{ return id + {k}; }}"
                    for k in range(18)
                )
                + f"\nexport async function executeTask_{m}_{f_idx}() {{ return await runTransaction(async () => {m + f_idx}); }}\n"
            )
            fpath.write_text(body, encoding="utf-8")

    tasks = [
        {"name": "Auth token rotation", "query": "refreshAuthToken jwt refresh token rotation", "target": "src/auth/token_refresher.ts", "lines": (36, 42)},
        {"name": "Stripe webhook verification", "query": "handleStripeWebhook stripe webhook signature invoice", "target": "src/billing/stripe_webhook.ts", "lines": (36, 42)},
        {"name": "DB transaction manager", "query": "runTransaction postgresql connection pool transaction", "target": "src/core/database.ts", "lines": (40, 46)},
        {"name": "Email queue worker", "query": "dispatch_transactional_email smtp email queue worker", "target": "src/workers/email_dispatcher.py", "lines": (60, 65)},
        {"name": "Prisma invoice schema", "query": "Invoice SessionToken prisma schema postgresql", "target": "prisma/schema.prisma", "lines": (1, 12)},
        {"name": "K8s deployment workflow", "query": "deploy-k8s build-docker github workflow production deploy", "target": ".github/workflows/deploy.yml", "lines": (1, 12)},
    ]
    return tasks


def eval_suite(binary: str, repo_dir: Path, suite_name: str, tasks: list, rules_tokens: int, schema_tokens: int, budget: int):
    # Remove old cache for clean cold measurement
    cache_file = repo_dir / ".mapcode" / "cache.json"
    if cache_file.exists():
        cache_file.unlink()

    hook_in = json.dumps({"hookEventName": "SessionStart", "workspacePaths": [str(repo_dir)]})
    p_cold, cold_ms = run_cmd([binary, "hook", "session-start", "--budget", str(budget)], stdin_text=hook_in)
    assert p_cold.returncode == 0, f"cold session-start failed: {p_cold.stderr}"

    # Measure warm SessionStart (average of 3 runs)
    warm_times = []
    tier0_msg = ""
    for _ in range(3):
        p_warm, w_ms = run_cmd([binary, "hook", "session-start", "--budget", str(budget)], stdin_text=hook_in)
        assert p_warm.returncode == 0
        warm_times.append(w_ms)
        parsed = json.loads(p_warm.stdout)
        tier0_msg = parsed["injectSteps"][0]["systemMessage"]["systemMessage"]
    warm_ms = sum(warm_times) / len(warm_times)
    tier0_tokens = est_tokens(tier0_msg)

    # Measure warm PostToolUse
    sample_target = repo_dir / tasks[0]["target"]
    post_in = json.dumps({
        "hookEventName": "PostToolUse",
        "workspacePaths": [str(repo_dir)],
        "toolCall": {"name": "edit_file", "args": {"Path": str(sample_target)}},
    })
    _, post_ms = run_cmd([binary, "hook", "post-edit"], stdin_text=post_in)

    # Count indexed files & build baseline directory listing overhead
    all_files = []
    for dp, dns, fns in os.walk(repo_dir):
        dns[:] = [d for d in dns if d not in {".git", ".mapcode", "target", "node_modules", "__pycache__"}]
        for fn in fns:
            rel = os.path.relpath(os.path.join(dp, fn), repo_dir).replace("\\", "/")
            all_files.append(rel)
    dir_listing_tokens = est_tokens("\n".join(sorted(all_files)))

    r3 = 0
    r5 = 0
    mrr_sum = 0.0
    locate_times = []
    per_task_mc_tokens = []
    per_task_base_tokens = []

    for task in tasks:
        target = task["target"]
        in_tier0 = target in tier0_msg

        p_loc, loc_ms = run_cmd([binary, "locate", task["query"], "--dir", str(repo_dir), "--limit", "8"])
        locate_times.append(loc_ms)
        loc_out = p_loc.stdout

        # Extract ranked paths from locate_files output ("1. path/to/file (NL) ...")
        ranked = []
        for line in loc_out.splitlines():
            line = line.strip()
            if len(line) > 3 and line[0].isdigit() and ". " in line[:4]:
                path_part = line.split(". ", 1)[1].split(" (", 1)[0].strip()
                ranked.append(path_part)

        rank = None
        if target in ranked:
            rank = ranked.index(target) + 1
        elif in_tier0:
            rank = 1

        if rank is not None:
            if rank <= 3:
                r3 += 1
            if rank <= 5:
                r5 += 1
            mrr_sum += 1.0 / rank

        # Token accounting for this task:
        # MapCode: if visible in Tier-0 map, skip locate_files; else 1 locate_files call + targeted slice read
        s_line, e_line = task["lines"]
        slice_tokens = est_tokens(read_lines(repo_dir / target, s_line, e_line))
        mc_task_cost = slice_tokens if in_tier0 else (est_tokens(loc_out) + slice_tokens)
        per_task_mc_tokens.append(mc_task_cost)

        # Baseline (No MapCode): directory listing/search (~250 tokens grep + dir listing capped at 800) + reading target full + 2 distractor full files
        target_full = est_tokens(read_full(repo_dir / target))
        distractors = [p for p in ranked if p != target][:2]
        distractor_tokens = sum(est_tokens(read_full(repo_dir / d)) for d in distractors)
        if distractor_tokens == 0:
            distractor_tokens = target_full  # conservative 1 extra exploratory file read
        base_task_cost = min(dir_listing_tokens, 800) + 250 + target_full + distractor_tokens
        per_task_base_tokens.append(base_task_cost)

    n_tasks = len(tasks)
    avg_mc_task = sum(per_task_mc_tokens) / n_tasks
    avg_base_task = sum(per_task_base_tokens) / n_tasks

    fixed_overhead = rules_tokens + tier0_tokens + schema_tokens
    net_1task_mc = fixed_overhead + avg_mc_task
    net_5task_mc = (fixed_overhead / 5.0) + avg_mc_task

    savings_1task_pct = (1.0 - (net_1task_mc / avg_base_task)) * 100.0 if avg_base_task > 0 else 0.0
    savings_5task_pct = (1.0 - (net_5task_mc / avg_base_task)) * 100.0 if avg_base_task > 0 else 0.0

    return {
        "suite": suite_name,
        "total_files": len(all_files),
        "tasks": n_tasks,
        "recall_at_3": round(r3 / n_tasks * 100.0, 1),
        "recall_at_5": round(r5 / n_tasks * 100.0, 1),
        "mrr": round(mrr_sum / n_tasks, 3),
        "cold_scan_ms": round(cold_ms, 1),
        "warm_session_start_ms": round(warm_ms, 1),
        "warm_post_edit_ms": round(post_ms, 1),
        "avg_locate_ms": round(sum(locate_times) / n_tasks, 1),
        "tier0_map_tokens": tier0_tokens,
        "fixed_overhead_tokens": fixed_overhead,
        "avg_mapcode_task_tokens": round(avg_mc_task, 1),
        "avg_baseline_task_tokens": round(avg_base_task, 1),
        "net_1task_savings_pct": round(savings_1task_pct, 1),
        "net_5task_savings_pct": round(savings_5task_pct, 1),
    }


def main():
    parser = argparse.ArgumentParser(description="MapCode v1.0 Empirical A/B Token-Savings Benchmark")
    parser.add_argument("--binary", required=True, help="Path to mapcode executable")
    parser.add_argument("--repo", default=".", help="Path to mapcode repo root")
    parser.add_argument("--budget", type=int, default=1200, help="SessionStart map token budget")
    parser.add_argument("--work-dir", default=None, help="Parent directory for synthetic benchmark repos")
    parser.add_argument("--output-json", help="Optional path to save raw JSON results")
    args = parser.parse_args()

    if args.work_dir:
        os.makedirs(args.work_dir, exist_ok=True)

    binary = os.path.abspath(args.binary)
    repo_root = Path(args.repo).resolve()

    rules_path = repo_root / "plugin" / "rules" / "AGENTS.md"
    rules_tokens = est_tokens(read_full(rules_path)) if rules_path.exists() else 120
    schema_tokens = get_mcp_schema_tokens(binary, str(repo_root))

    small_tasks = [
        {"name": "Module doc extraction", "query": "parse_file_result extract_module_doc tree-sitter", "target": "src/parser.rs", "lines": (120, 210)},
        {"name": "PageRank repo map", "query": "compute_pagerank build_repo_map budget_tokens", "target": "src/repo_map.rs", "lines": (90, 190)},
        {"name": "BM25 file router", "query": "locate_files tokenize_identifier bm25 1-hop neighbor", "target": "src/locator.rs", "lines": (120, 220)},
        {"name": "Antigravity hooks", "query": "process_session_start_payload process_post_edit_payload protojson", "target": "src/hooks.rs", "lines": (55, 130)},
        {"name": "Cache v3 & single-file refresh", "query": "CACHE_SCHEMA_VERSION update_single_file_cache fnv1a", "target": "src/cache.rs", "lines": (210, 310)},
        {"name": "Dependency cycle detection", "query": "get_file_dependencies resolve_import_path_with_files cycles", "target": "src/dependency.rs", "lines": (15, 105)},
        {"name": "Release packaging workflow", "query": "build-release mapcode-plugin-windows-x64 release workflow", "target": ".github/workflows/release.yml", "lines": (1, 75)},
        {"name": "Plugin manifest", "query": "displayName suggestedPrompts mapcode plugin manifest", "target": "plugin/plugin.json", "lines": (1, 15)},
    ]

    results = []
    results.append(eval_suite(binary, repo_root, "Small (mapcode repo)", small_tasks, rules_tokens, schema_tokens, args.budget))

    with tempfile.TemporaryDirectory(prefix="mapcode_bench_med_", dir=args.work_dir) as med_tmp:
        med_path = Path(med_tmp)
        med_tasks = build_synthetic_repo(med_path, num_modules=15, files_per_mod=10)
        results.append(eval_suite(binary, med_path, "Medium (~160 files)", med_tasks, rules_tokens, schema_tokens, args.budget))

    with tempfile.TemporaryDirectory(prefix="mapcode_bench_large_", dir=args.work_dir) as lg_tmp:
        lg_path = Path(lg_tmp)
        lg_tasks = build_synthetic_repo(lg_path, num_modules=30, files_per_mod=18)
        results.append(eval_suite(binary, lg_path, "Large (~550 files)", lg_tasks, rules_tokens, schema_tokens, args.budget))

    summary = {
        "rules_tokens": rules_tokens,
        "mcp_5tool_schema_tokens": schema_tokens,
        "budget_tokens": args.budget,
        "suites": results,
    }

    if args.output_json:
        Path(args.output_json).write_text(json.dumps(summary, indent=2), encoding="utf-8")

    print(f"\nMapCode v1.0 Benchmark (AGENTS.md={rules_tokens} tok, 5-tool MCP schemas={schema_tokens} tok, budget={args.budget} tok)\n")
    print("| Suite | Files | Recall@3 | Recall@5 | MRR | Warm Hook | PostEdit | Locate | Tier-0 Tok | Baseline/Task | MapCode/Task | Net 5-Task Savings |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for r in results:
        print(
            f"| {r['suite']} | {r['total_files']} | {r['recall_at_3']}% | {r['recall_at_5']}% | {r['mrr']} | "
            f"{r['warm_session_start_ms']}ms | {r['warm_post_edit_ms']}ms | {r['avg_locate_ms']}ms | "
            f"{r['tier0_map_tokens']} | {r['avg_baseline_task_tokens']} | {r['avg_mapcode_task_tokens']} | "
            f"**{r['net_5task_savings_pct']}%** |"
        )


if __name__ == "__main__":
    main()
