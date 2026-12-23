#!/usr/bin/env python3
"""End-to-end smoke & contract test for MapCode v1.0 binary (CLI, Antigravity hooks, 5-tool MCP)."""

import json
import os
import subprocess
import sys
import tempfile
import time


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
        timeout=30,
    )
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    return proc, elapsed_ms


def test_binary(binary_path: str):
    binary_path = os.path.abspath(binary_path)
    assert os.path.isfile(binary_path), f"Binary not found: {binary_path}"

    # 1. --version
    proc, _ = run_cmd([binary_path, "--version"])
    assert proc.returncode == 0, f"--version failed: {proc.stderr}"
    assert "mapcode" in proc.stdout.lower(), f"Unexpected version stdout: {proc.stdout}"
    print(f"[PASS] --version -> {proc.stdout.strip()}")

    with tempfile.TemporaryDirectory(prefix="mapcode_v100_test_") as tmp:
        os.makedirs(os.path.join(tmp, "src"), exist_ok=True)
        os.makedirs(os.path.join(tmp, ".github", "workflows"), exist_ok=True)
        with open(os.path.join(tmp, "README.md"), "w", encoding="utf-8") as f:
            f.write("# Demo Repo\n\nA sample project for MapCode v1.0 verification.\n\n## Usage\n")
        with open(os.path.join(tmp, ".github", "workflows", "ci.yml"), "w", encoding="utf-8") as f:
            f.write("name: CI\non:\n  push:\njobs:\n  build:\n    runs-on: ubuntu-latest\n")
        with open(os.path.join(tmp, "src", "auth.rs"), "w", encoding="utf-8") as f:
            f.write("//! Auth token service\npub fn verify_jwt_token(token: &str) -> bool { !token.is_empty() }\n")
        with open(os.path.join(tmp, "src", "main.rs"), "w", encoding="utf-8") as f:
            f.write("mod auth;\nfn main() { let _ = auth::verify_jwt_token(\"ok\"); }\n")

        # 2. SessionStart hook (cold + warm)
        hook_in = json.dumps({"hookEventName": "SessionStart", "workspacePaths": [tmp]})
        proc_cold, cold_ms = run_cmd([binary_path, "hook", "session-start", "--budget", "1200"], stdin_text=hook_in)
        assert proc_cold.returncode == 0, f"session-start cold failed: {proc_cold.stderr}"
        data_cold = json.loads(proc_cold.stdout)
        msg = data_cold["injectSteps"][0]["systemMessage"]["systemMessage"]
        assert "<mapcode_repo_map>" in msg and "src/auth.rs" in msg and "README.md" in msg
        print(f"[PASS] hook session-start (cold: {cold_ms:.1f}ms)")

        proc_warm, warm_ms = run_cmd([binary_path, "hook", "session-start", "--budget", "1200"], stdin_text=hook_in)
        assert proc_warm.returncode == 0
        data_warm = json.loads(proc_warm.stdout)
        assert "injectSteps" in data_warm
        print(f"[PASS] hook session-start (warm: {warm_ms:.1f}ms)")

        # 3. PostToolUse hook
        post_in = json.dumps({
            "hookEventName": "PostToolUse",
            "workspacePaths": [tmp],
            "toolCall": {"name": "edit_file", "args": {"Path": os.path.join(tmp, "src", "auth.rs")}},
        })
        proc_post, post_ms = run_cmd([binary_path, "hook", "post-edit"], stdin_text=post_in)
        assert proc_post.returncode == 0
        assert proc_post.stdout.strip() == "{}", f"Expected exact {{}}, got: {proc_post.stdout!r}"
        print(f"[PASS] hook post-edit ({post_ms:.1f}ms)")

        # 4. CLI map & locate
        proc_map, _ = run_cmd([binary_path, "map", "--dir", tmp])
        assert proc_map.returncode == 0 and "src/auth.rs" in proc_map.stdout
        print("[PASS] CLI map")

        proc_loc, _ = run_cmd([binary_path, "locate", "verify_jwt_token", "--dir", tmp])
        assert proc_loc.returncode == 0 and "src/auth.rs" in proc_loc.stdout
        print("[PASS] CLI locate")

        # 5. MCP Stdio Server (5 slim model tools + 1 app-only UI tool + MCP App resources)
        reqs = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"rootPath": tmp}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
            {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "locate_files", "arguments": {"query": "verify_jwt_token"}}},
            {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "get_repo_map", "arguments": {"scope": "auth.rs"}}},
            {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "inspect_symbol", "arguments": {"name": "verify_jwt_token"}}},
            {"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "get_impact", "arguments": {"target": "verify_jwt_token"}}},
            {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "find_usages", "arguments": {"name": "verify_jwt_token"}}},
            {"jsonrpc": "2.0", "id": 8, "method": "resources/list", "params": {}},
            {"jsonrpc": "2.0", "id": 9, "method": "resources/read", "params": {"uri": "ui://mapcode/explorer.html"}},
            {"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {"name": "app_graph_data", "arguments": {}}},
        ]
        stdin_blob = "\n".join(json.dumps(r) for r in reqs) + "\n"
        proc_mcp, _ = run_cmd([binary_path, "serve", tmp], stdin_text=stdin_blob)
        assert proc_mcp.returncode == 0, f"MCP serve failed: {proc_mcp.stderr}"

        responses = {}
        for line in proc_mcp.stdout.splitlines():
            line = line.strip()
            if not line:
                continue
            obj = json.loads(line)
            if "id" in obj and obj["id"] is not None:
                responses[obj["id"]] = obj

        tools = responses[2]["result"]["tools"]
        model_tools = [
            t["name"] for t in tools
            if t.get("_meta", {}).get("ui", {}).get("visibility") != ["app"]
        ]
        assert model_tools == ["locate_files", "get_repo_map", "inspect_symbol", "get_impact", "find_usages"], (
            f"Unexpected model tools: {model_tools}"
        )
        app_tools = [
            t["name"] for t in tools
            if t.get("_meta", {}).get("ui", {}).get("visibility") == ["app"]
        ]
        assert app_tools == ["app_graph_data"], f"Unexpected app-only tools: {app_tools}"

        for req_id in (3, 4, 5, 6, 7):
            res = responses[req_id]["result"]
            assert res["isError"] is False, f"Tool call {req_id} returned error: {res}"
            text = res["content"][0]["text"]
            assert "verify_jwt_token" in text or "src/auth.rs" in text, f"Unexpected output for {req_id}: {text}"

        # Verify MCP App resources (SEP-1865)
        resources = responses[8]["result"]["resources"]
        assert len(resources) == 1 and resources[0]["uri"] == "ui://mapcode/explorer.html"
        assert resources[0]["mimeType"] == "text/html;profile=mcp-app"
        read_res = responses[9]["result"]["contents"][0]
        assert read_res["mimeType"] == "text/html;profile=mcp-app"
        assert "<!DOCTYPE html>" in read_res["text"] and len(read_res["text"]) < 256 * 1024
        graph_sc = responses[10]["result"]["structuredContent"]
        assert graph_sc["total_files"] >= 4
        print("[PASS] MCP 5-tool suite + SEP-1865 Side Pane MCP App (resources/list, resources/read, app_graph_data)")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        print("Usage: python tests/test_v100_binary.py <path-to-mapcode-binary>")
        sys.exit(2)
    test_binary(sys.argv[1])
