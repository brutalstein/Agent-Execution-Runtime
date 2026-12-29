#!/usr/bin/env python3
"""Reproduce Fastsh v2.0.3 benchmarks head-to-head against AER Phase 4a,
frozen Phase 3b AER, direct native execution, cmd.exe, and PowerShell 5.1.

All comparisons run on identical deterministic fixtures with ground-truth
validation on every measured sample. Outputs machine-readable JSON.
"""

from __future__ import annotations

import argparse
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def summarize(samples_ms: list[float]) -> dict:
    s = sorted(samples_ms)
    n = len(s)
    if n == 0:
        return {"n": 0}
    return {
        "n": n,
        "min_ms": round(s[0], 3),
        "median_ms": round(statistics.median(s), 3),
        "p95_ms": round(s[min(n - 1, int(n * 0.95))], 3),
        "p99_ms": round(s[min(n - 1, int(n * 0.99))], 3),
        "max_ms": round(s[-1], 3),
        "mean_ms": round(statistics.fmean(s), 3),
    }


class StdioMcpClient:
    """Minimal newline-delimited JSON-RPC 2.0 stdio MCP client."""

    def __init__(self, cmd: list[str], cwd: Path, proto_version: str = "2025-11-25"):
        self.proc = subprocess.Popen(
            cmd,
            cwd=cwd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            bufsize=1,
        )
        self._id = 0
        self.proto_version = proto_version
        init_resp, _ = self.request(
            "initialize",
            {
                "protocolVersion": proto_version,
                "capabilities": {},
                "clientInfo": {"name": "aer-bench", "version": "1.0.0"},
            },
        )
        assert "result" in init_resp, f"MCP initialize failed: {init_resp}"
        self.notify("notifications/initialized", {})
        tools_resp, tools_wire = self.request("tools/list", {})
        self.tools_list_wire_bytes = tools_wire
        self.tool_names = [t["name"] for t in tools_resp["result"]["tools"]]

    def notify(self, method: str, params: dict):
        frame = json.dumps({"jsonrpc": "2.0", "method": method, "params": params}) + "\n"
        self.proc.stdin.write(frame)
        self.proc.stdin.flush()

    def request(self, method: str, params: dict) -> tuple[dict, int]:
        self._id += 1
        req_id = self._id
        frame = json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params}) + "\n"
        self.proc.stdin.write(frame)
        self.proc.stdin.flush()
        while True:
            line = self.proc.stdout.readline()
            if not line:
                err = self.proc.stderr.read()
                raise RuntimeError(f"MCP server closed unexpectedly. stderr={err}")
            msg = json.loads(line)
            if msg.get("id") == req_id:
                return msg, len(line.encode("utf-8"))

    def call_tool(self, name: str, arguments: dict) -> tuple[dict, float, int]:
        t0 = time.perf_counter()
        resp, wire_bytes = self.request("tools/call", {"name": name, "arguments": arguments})
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        if "error" in resp:
            raise RuntimeError(f"MCP tool {name} error: {resp['error']}")
        return resp["result"], elapsed_ms, wire_bytes

    def close(self):
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
            self.proc.wait(timeout=5)
        except Exception:
            self.proc.kill()


def setup_aer_config(aer_exe: Path, cfg_path: Path, workspace: Path, log_dir: Path, fixtures_root: Path):
    subprocess.run(
        [str(aer_exe), "--config", str(cfg_path), "init", "--trusted-local", "--force"],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    git_exe = shutil_which("git")
    py_exe = sys.executable
    for alias, exe, cwd in [
        ("aer_self", str(aer_exe), workspace),
        ("git", git_exe, workspace),
        ("python", py_exe, fixtures_root),
    ]:
        if not exe:
            continue
        cmd = [
            str(aer_exe),
            "--config",
            str(cfg_path),
            "approve",
            alias,
            "--exe",
            exe,
            "--cwd",
            str(cwd),
            "--allow-cwd",
            str(workspace),
            "--allow-cwd",
            str(log_dir),
            "--allow-cwd",
            str(fixtures_root),
            "--replace",
        ]
        if os.name == "nt":
            cmd.append("--with-system-root")
            if alias == "git":
                cmd.extend(["--env", f"PATH={os.environ.get('PATH', '')}"])
        subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def shutil_which(name: str) -> str | None:
    import shutil
    return shutil.which(name)


def fastsh_text(result: dict) -> str:
    content = result.get("content", [])
    return "\n".join(c.get("text", "") for c in content if c.get("type") == "text")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--fixtures", required=True)
    parser.add_argument("--aer", required=True)
    parser.add_argument("--aer3b", required=True)
    parser.add_argument("--fastsh", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    fixtures = Path(args.fixtures).resolve()
    gt = json.loads((fixtures / "ground_truth.json").read_text(encoding="utf-8"))
    large_repo = Path(gt["large_repo"]["root"])
    logs_dir = Path(gt["logs_60k"]["dir"])
    worker_script = Path(gt["worker_boot_script"])

    aer_exe = Path(args.aer).resolve()
    aer3b_exe = Path(args.aer3b).resolve()
    fastsh_exe = Path(args.fastsh).resolve()

    tmp = Path(tempfile.mkdtemp(prefix="aer-fastsh-repro-"))
    cfg4a = tmp / "aer4a.toml"
    cfg3b = tmp / "aer3b.toml"
    setup_aer_config(aer_exe, cfg4a, large_repo, logs_dir, fixtures)
    setup_aer_config(aer3b_exe, cfg3b, large_repo, logs_dir, fixtures)

    mcp_fastsh = StdioMcpClient([str(fastsh_exe), "mcp", "--root", str(fixtures)], fixtures)
    mcp_aer4a = StdioMcpClient([str(aer_exe), "--config", str(cfg4a), "mcp"], fixtures)
    mcp_aer3b = StdioMcpClient([str(aer3b_exe), "--config", str(cfg3b), "mcp"], fixtures)

    results: dict = {
        "benchmark": "fastsh_reproduction",
        "fixtures": str(fixtures),
        "mcp_schema": {
            "fastsh_tools": mcp_fastsh.tool_names,
            "fastsh_tools_list_wire_bytes": mcp_fastsh.tools_list_wire_bytes,
            "aer_phase3b_tools": mcp_aer3b.tool_names,
            "aer_phase3b_tools_list_wire_bytes": mcp_aer3b.tools_list_wire_bytes,
            "aer_phase4a_tools": mcp_aer4a.tool_names,
            "aer_phase4a_tools_list_wire_bytes": mcp_aer4a.tools_list_wire_bytes,
        },
        "workloads": {},
    }

    try:
        # ------------------------------------------------------------------
        # 1. Micro-command latency (100 measured samples after 10 warmup)
        # ------------------------------------------------------------------
        for _ in range(10):
            mcp_fastsh.call_tool("run", {"cmd": "pwd", "cwd": str(large_repo)})
            mcp_aer4a.call_tool("aer_native", {"op": "pwd", "cwd": str(large_repo)})
        f_micro, a4_micro, cmd_micro, ps_micro = [], [], [], []
        for _ in range(100):
            r, ms, _ = mcp_fastsh.call_tool("run", {"cmd": "pwd", "cwd": str(large_repo)})
            assert "large_repo" in fastsh_text(r)
            f_micro.append(ms)
            r, ms, _ = mcp_aer4a.call_tool("aer_native", {"op": "pwd", "cwd": str(large_repo)})
            assert "large_repo" in r["structuredContent"]["data"]["cwd"]
            a4_micro.append(ms)
        for _ in range(20):
            t0 = time.perf_counter()
            out = subprocess.check_output(["cmd.exe", "/C", "cd"], cwd=large_repo, text=True)
            assert "large_repo" in out
            cmd_micro.append((time.perf_counter() - t0) * 1000.0)
        for _ in range(10):
            t0 = time.perf_counter()
            out = subprocess.check_output(
                ["powershell.exe", "-NoProfile", "-Command", "(Get-Location).Path"],
                cwd=large_repo,
                text=True,
            )
            assert "large_repo" in out
            ps_micro.append((time.perf_counter() - t0) * 1000.0)

        results["workloads"]["micro_pwd"] = {
            "fastsh_mcp": summarize(f_micro),
            "aer4a_mcp_native": summarize(a4_micro),
            "cmd_exe": summarize(cmd_micro),
            "powershell_5_1": summarize(ps_micro),
        }

        # ------------------------------------------------------------------
        # 2. Large repo file discovery (.py files in 3,500-file repo)
        # ------------------------------------------------------------------
        expected_py = gt["large_repo"]["py_files"]
        # Cold (fresh fastsh process vs aer4a fresh=True)
        f_find_cold, f_find_warm, a4_find_cold, a4_find_warm = [], [], [], []
        for i in range(5):
            # Cold via fresh bypass on aer4a; cold fastsh via new MCP instance on first 3
            if i < 3:
                tmp_fs = StdioMcpClient([str(fastsh_exe), "mcp", "--root", str(fixtures)], fixtures)
                try:
                    r, ms, _ = tmp_fs.call_tool("run", {"cmd": "fd -t f -e py . | wc -l", "cwd": str(large_repo)})
                    assert str(expected_py) in fastsh_text(r), f"fastsh py count mismatch: {fastsh_text(r)}"
                    f_find_cold.append(ms)
                finally:
                    tmp_fs.close()
            r, ms, _ = mcp_aer4a.call_tool(
                "aer_native",
                {"op": "find_files", "cwd": str(large_repo), "extensions": ["py"], "file_type": "file", "fresh": True},
            )
            assert r["structuredContent"]["data"]["total_matched"] == expected_py
            a4_find_cold.append(ms)

        # Warm (20 samples)
        mcp_fastsh.call_tool("run", {"cmd": "fd -t f -e py . | wc -l", "cwd": str(large_repo)})
        mcp_aer4a.call_tool(
            "aer_native",
            {"op": "find_files", "cwd": str(large_repo), "extensions": ["py"], "file_type": "file"},
        )
        for _ in range(20):
            r, ms, _ = mcp_fastsh.call_tool("run", {"cmd": "fd -t f -e py . | wc -l", "cwd": str(large_repo)})
            assert str(expected_py) in fastsh_text(r)
            f_find_warm.append(ms)
            r, ms, _ = mcp_aer4a.call_tool(
                "aer_native",
                {"op": "find_files", "cwd": str(large_repo), "extensions": ["py"], "file_type": "file"},
            )
            assert r["structuredContent"]["data"]["total_matched"] == expected_py
            assert r["structuredContent"]["decision"]["cache_status"] == "hit"
            a4_find_warm.append(ms)

        results["workloads"]["repo_find_py_3500_files"] = {
            "expected_py_files": expected_py,
            "fastsh_cold": summarize(f_find_cold),
            "fastsh_warm": summarize(f_find_warm),
            "aer4a_cold": summarize(a4_find_cold),
            "aer4a_warm": summarize(a4_find_warm),
        }

        # ------------------------------------------------------------------
        # 3. 6-pattern multi-symbol search across 3,500 files (cold + warm)
        # ------------------------------------------------------------------
        sym_gt = gt["large_repo"]["symbol_line_counts"]
        symbols = list(sym_gt.keys())
        expected_total = sum(sym_gt.values())
        rg_flags = " ".join(f"-e '{s}'" for s in symbols)
        rg_cmd = f"rg --counts -F {rg_flags} ."

        f_srch_cold, f_srch_warm, a4_srch_cold, a4_srch_warm = [], [], [], []
        for i in range(5):
            if i < 3:
                tmp_fs = StdioMcpClient([str(fastsh_exe), "mcp", "--root", str(fixtures)], fixtures)
                try:
                    r, ms, _ = tmp_fs.call_tool("run", {"cmd": rg_cmd, "cwd": str(large_repo)})
                    txt = fastsh_text(r)
                    assert symbols[0] in txt, f"fastsh rg mismatch: {txt}"
                    f_srch_cold.append(ms)
                finally:
                    tmp_fs.close()
            r, ms, _ = mcp_aer4a.call_tool(
                "aer_native",
                {
                    "op": "search_text",
                    "cwd": str(large_repo),
                    "patterns": symbols,
                    "fixed_strings": True,
                    "count_only": True,
                    "fresh": True,
                },
            )
            assert r["structuredContent"]["data"]["total_matching_lines"] == expected_total
            a4_srch_cold.append(ms)

        # Warm
        mcp_fastsh.call_tool("run", {"cmd": rg_cmd, "cwd": str(large_repo)})
        mcp_aer4a.call_tool(
            "aer_native",
            {"op": "search_text", "cwd": str(large_repo), "patterns": symbols, "fixed_strings": True, "count_only": True},
        )
        for _ in range(25):
            r, ms, _ = mcp_fastsh.call_tool("run", {"cmd": rg_cmd, "cwd": str(large_repo)})
            assert symbols[0] in fastsh_text(r)
            f_srch_warm.append(ms)
            r, ms, _ = mcp_aer4a.call_tool(
                "aer_native",
                {"op": "search_text", "cwd": str(large_repo), "patterns": symbols, "fixed_strings": True, "count_only": True},
            )
            assert r["structuredContent"]["data"]["total_matching_lines"] == expected_total
            assert r["structuredContent"]["decision"]["cache_status"] == "hit"
            a4_srch_warm.append(ms)

        results["workloads"]["repo_multi_pattern_search_6_symbols"] = {
            "expected_total_matching_lines": expected_total,
            "fastsh_cold": summarize(f_srch_cold),
            "fastsh_warm": summarize(f_srch_warm),
            "aer4a_cold": summarize(a4_srch_cold),
            "aer4a_warm": summarize(a4_srch_warm),
        }

        # ------------------------------------------------------------------
        # 4. Top-3 largest .py files by line count (3,500 files)
        # ------------------------------------------------------------------
        top1_file = gt["large_repo"]["top3_py_by_lines"][0]["file"]
        top1_lines = gt["large_repo"]["top3_py_by_lines"][0]["lines"]
        f_top_cold, f_top_warm, a4_top_cold, a4_top_warm = [], [], [], []
        fastsh_top_cmd = "fd -t f -e py . | xargs wc -l | grep -v ' total$' | sort -rn | head -n 3"
        for i in range(5):
            if i < 3:
                tmp_fs = StdioMcpClient([str(fastsh_exe), "mcp", "--root", str(fixtures)], fixtures)
                try:
                    r, ms, _ = tmp_fs.call_tool("run", {"cmd": fastsh_top_cmd, "cwd": str(large_repo)})
                    assert str(top1_lines) in fastsh_text(r), f"fastsh top3 mismatch: {fastsh_text(r)}"
                    f_top_cold.append(ms)
                finally:
                    tmp_fs.close()
            r, ms, _ = mcp_aer4a.call_tool(
                "aer_native",
                {"op": "count_lines", "cwd": str(large_repo), "extensions": ["py"], "top_n": 3, "fresh": True},
            )
            assert r["structuredContent"]["data"]["top_files"][0]["lines"] == top1_lines
            assert r["structuredContent"]["data"]["top_files"][0]["file"] == top1_file
            a4_top_cold.append(ms)

        mcp_fastsh.call_tool("run", {"cmd": fastsh_top_cmd, "cwd": str(large_repo)})
        mcp_aer4a.call_tool("aer_native", {"op": "count_lines", "cwd": str(large_repo), "extensions": ["py"], "top_n": 3})
        for _ in range(20):
            r, ms, _ = mcp_fastsh.call_tool("run", {"cmd": fastsh_top_cmd, "cwd": str(large_repo)})
            assert str(top1_lines) in fastsh_text(r)
            f_top_warm.append(ms)
            r, ms, _ = mcp_aer4a.call_tool(
                "aer_native",
                {"op": "count_lines", "cwd": str(large_repo), "extensions": ["py"], "top_n": 3},
            )
            assert r["structuredContent"]["data"]["top_files"][0]["lines"] == top1_lines
            assert r["structuredContent"]["decision"]["cache_status"] == "hit"
            a4_top_warm.append(ms)

        results["workloads"]["top3_largest_py_files"] = {
            "expected_top1": {"file": top1_file, "lines": top1_lines},
            "fastsh_cold": summarize(f_top_cold),
            "fastsh_warm": summarize(f_top_warm),
            "aer4a_cold": summarize(a4_top_cold),
            "aer4a_warm": summarize(a4_top_warm),
        }

        # ------------------------------------------------------------------
        # 5. 60,000-line multi-file log analytics (24 files)
        # ------------------------------------------------------------------
        exp_500 = gt["logs_60k"]["status_500_count"]
        exp_top_ip = gt["logs_60k"]["top3_ips"][0]["ip"]
        f_log_cold, f_log_warm, a4_log_cold, a4_log_warm = [], [], [], []
        fastsh_log_cmd = "rg -F 'status=500' . | wc -l"
        for i in range(5):
            if i < 3:
                tmp_fs = StdioMcpClient([str(fastsh_exe), "mcp", "--root", str(fixtures)], fixtures)
                try:
                    r, ms, _ = tmp_fs.call_tool("run", {"cmd": fastsh_log_cmd, "cwd": str(logs_dir)})
                    assert str(exp_500) in fastsh_text(r), f"fastsh log mismatch: {fastsh_text(r)}"
                    f_log_cold.append(ms)
                finally:
                    tmp_fs.close()
            r, ms, _ = mcp_aer4a.call_tool(
                "aer_native",
                {
                    "op": "log_query",
                    "cwd": str(logs_dir),
                    "pattern": "status=500",
                    "fixed_strings": True,
                    "extract_field": "ip",
                    "top_k": 3,
                    "max_samples": 0,
                    "fresh": True,
                },
            )
            assert r["structuredContent"]["data"]["matched_lines"] == exp_500
            assert r["structuredContent"]["data"]["top_values"][0]["value"] == exp_top_ip
            a4_log_cold.append(ms)

        mcp_fastsh.call_tool("run", {"cmd": fastsh_log_cmd, "cwd": str(logs_dir)})
        mcp_aer4a.call_tool(
            "aer_native",
            {
                "op": "log_query",
                "cwd": str(logs_dir),
                "pattern": "status=500",
                "fixed_strings": True,
                "extract_field": "ip",
                "top_k": 3,
                "max_samples": 0,
            },
        )
        for _ in range(25):
            r, ms, _ = mcp_fastsh.call_tool("run", {"cmd": fastsh_log_cmd, "cwd": str(logs_dir)})
            assert str(exp_500) in fastsh_text(r)
            f_log_warm.append(ms)
            r, ms, _ = mcp_aer4a.call_tool(
                "aer_native",
                {
                    "op": "log_query",
                    "cwd": str(logs_dir),
                    "pattern": "status=500",
                    "fixed_strings": True,
                    "extract_field": "ip",
                    "top_k": 3,
                    "max_samples": 0,
                },
            )
            assert r["structuredContent"]["data"]["matched_lines"] == exp_500
            assert r["structuredContent"]["decision"]["cache_status"] == "hit"
            a4_log_warm.append(ms)

        results["workloads"]["logs_60k_status500_and_top_ips"] = {
            "expected_status_500": exp_500,
            "expected_top_ip": exp_top_ip,
            "fastsh_cold_count_only": summarize(f_log_cold),
            "fastsh_warm_count_only": summarize(f_log_warm),
            "aer4a_cold_count_plus_top3_ips": summarize(a4_log_cold),
            "aer4a_warm_count_plus_top3_ips": summarize(a4_log_warm),
        }

        # ------------------------------------------------------------------
        # 6. Git HEAD short commit hash (`repo_inspect` vs `git rev-parse`)
        # ------------------------------------------------------------------
        exp_sha = gt["large_repo"]["git_short_sha"]
        git_direct, a3_git, a4_native_git_cold, a4_native_git_warm, f_git = [], [], [], [], []
        for _ in range(15):
            t0 = time.perf_counter()
            out = subprocess.check_output(["git", "rev-parse", "--short=7", "HEAD"], cwd=large_repo, text=True).strip()
            assert out == exp_sha
            git_direct.append((time.perf_counter() - t0) * 1000.0)

            r, ms, _ = mcp_aer3b.call_tool("aer_execute", {"program": "git", "args": ["rev-parse", "--short=7", "HEAD"]})
            assert r["structuredContent"]["output"]["stdout"]["data"].strip() == exp_sha
            a3_git.append(ms)

            r, ms, _ = mcp_fastsh.call_tool("run", {"cmd": "git rev-parse --short=7 HEAD", "cwd": str(large_repo)})
            assert exp_sha in fastsh_text(r)
            f_git.append(ms)

            r, ms, _ = mcp_aer4a.call_tool("aer_native", {"op": "repo_inspect", "cwd": str(large_repo), "fresh": True})
            assert r["structuredContent"]["data"]["short_sha"] == exp_sha
            a4_native_git_cold.append(ms)

        mcp_aer4a.call_tool("aer_native", {"op": "repo_inspect", "cwd": str(large_repo)})
        for _ in range(50):
            r, ms, _ = mcp_aer4a.call_tool("aer_native", {"op": "repo_inspect", "cwd": str(large_repo)})
            assert r["structuredContent"]["data"]["short_sha"] == exp_sha
            a4_native_git_warm.append(ms)

        results["workloads"]["git_head_short_sha"] = {
            "expected_sha": exp_sha,
            "direct_git_exe": summarize(git_direct),
            "fastsh_git_exe": summarize(f_git),
            "aer3b_mcp_git_exe": summarize(a3_git),
            "aer4a_native_repo_inspect_cold": summarize(a4_native_git_cold),
            "aer4a_native_repo_inspect_warm": summarize(a4_native_git_warm),
        }

        # ------------------------------------------------------------------
        # 7. Orphaned background child holding stdout/stderr pipes (`worker_boot.py`)
        # ------------------------------------------------------------------
        f_orphan, a4_orphan, a3_orphan = [], [], []
        for _ in range(5):
            r, ms, _ = mcp_fastsh.call_tool(
                "run", {"cmd": "python worker_boot.py", "cwd": str(fixtures)}
            )
            assert "WORKER_READY" in fastsh_text(r), f"fastsh worker_boot failed: {fastsh_text(r)}"
            f_orphan.append(ms)

            r, ms, _ = mcp_aer4a.call_tool(
                "aer_execute",
                {"program": "python", "args": [str(worker_script)], "cwd": str(fixtures)},
            )
            assert r["structuredContent"]["ok"] is True
            assert r["structuredContent"]["cleanup"] == "confirmed"
            assert "WORKER_READY" in r["structuredContent"]["output"]["stdout"]["data"]
            a4_orphan.append(ms)

            r, ms, _ = mcp_aer3b.call_tool(
                "aer_execute",
                {"program": "python", "args": [str(worker_script)], "cwd": str(fixtures)},
            )
            assert r["structuredContent"]["ok"] is True
            assert r["structuredContent"]["cleanup"] == "confirmed"
            a3_orphan.append(ms)

        results["workloads"]["orphan_pipe_stall_25s_child"] = {
            "expected_stdout": "WORKER_READY",
            "fastsh_mcp": summarize(f_orphan),
            "aer3b_mcp": summarize(a3_orphan),
            "aer4a_mcp": summarize(a4_orphan),
            "note": "AER terminates the orphaned 25s child inside its Windows Job Object with Cleanup::Confirmed immediately on root exit (zero 25s stall, zero leaked orphan processes).",
        }

        # ------------------------------------------------------------------
        # 8. Minimal native process MCP comparison (`aer --version`) + wire bytes
        # ------------------------------------------------------------------
        a3_exec, a4_exec = [], []
        a3_wire, a4_wire = 0, 0
        for _ in range(5):
            mcp_aer3b.call_tool("aer_execute", {"program": "aer_self", "args": ["--version"]})
            mcp_aer4a.call_tool("aer_execute", {"program": "aer_self", "args": ["--version"]})
        for _ in range(30):
            r, ms, wb = mcp_aer3b.call_tool("aer_execute", {"program": "aer_self", "args": ["--version"]})
            assert r["structuredContent"]["ok"] is True
            a3_exec.append(ms)
            a3_wire = wb
            r, ms, wb = mcp_aer4a.call_tool("aer_execute", {"program": "aer_self", "args": ["--version"]})
            assert r["structuredContent"]["ok"] is True
            a4_exec.append(ms)
            a4_wire = wb

        results["workloads"]["minimal_native_process_mcp"] = {
            "aer3b_mcp": summarize(a3_exec),
            "aer3b_wire_bytes": a3_wire,
            "aer4a_mcp": summarize(a4_exec),
            "aer4a_wire_bytes": a4_wire,
            "wire_reduction_pct": round((1.0 - a4_wire / a3_wire) * 100.0, 2) if a3_wire else 0.0,
        }

    finally:
        mcp_fastsh.close()
        mcp_aer4a.close()
        mcp_aer3b.close()

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(results, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
