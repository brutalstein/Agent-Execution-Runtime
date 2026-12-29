#!/usr/bin/env python3
"""Reproducible multi-arm benchmark runner for deterministic engine execution
of the 25-check 3-track agent task AND optional live Antigravity CLI (`agy -p`)
paired evaluation.

Never modifies private user configuration (`~/.gemini/config/mcp_config.json`).
Any Antigravity MCP configuration is written strictly into an ephemeral
isolated project directory's `.agents/mcp_config.json`.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "competitors" / "fastsh"))
from reproduce_fastsh import StdioMcpClient, fastsh_text, setup_aer_config
from score_agent_run import score_answer


def run_deterministic_aer4a_track(mcp: StdioMcpClient, gt: dict, fixtures: Path) -> tuple[dict, dict]:
    """Execute the full 25-check 3-track agent workload through AER Phase 4a MCP."""
    t0 = time.perf_counter()
    calls = 0
    total_wire_bytes = 0
    lr = gt["large_repo"]["root"]
    ho = gt["held_out_repo"]["root"]
    logs = gt["logs_60k"]["dir"]
    worker = gt["worker_boot_script"]

    def native(args_dict: dict) -> dict:
        nonlocal calls, total_wire_bytes
        r, _, wb = mcp.call_tool("aer_native", args_dict)
        calls += 1
        total_wire_bytes += wb
        return r["structuredContent"]["data"]

    def exec_cmd(program: str, args_list: list[str], cwd: str) -> dict:
        nonlocal calls, total_wire_bytes
        r, _, wb = mcp.call_tool("aer_execute", {"program": program, "args": args_list, "cwd": cwd})
        calls += 1
        total_wire_bytes += wb
        return r["structuredContent"]

    lr_cl = native({"op": "count_lines", "cwd": lr, "extensions": ["py"], "top_n": 3})
    lr_git = native({"op": "repo_inspect", "cwd": lr})
    lr_syms = native({
        "op": "search_text",
        "cwd": lr,
        "patterns": list(gt["large_repo"]["symbol_line_counts"].keys()),
        "fixed_strings": True,
        "count_only": True,
    })
    lg_ips = native({
        "op": "log_query",
        "cwd": logs,
        "pattern": "status=500",
        "fixed_strings": True,
        "extract_field": "ip",
        "top_k": 3,
        "max_samples": 0,
    })
    lg_paths = native({
        "op": "log_query",
        "cwd": logs,
        "pattern": "status=500",
        "fixed_strings": True,
        "extract_field": "path",
        "top_k": 2,
        "max_samples": 0,
    })
    wb_res = exec_cmd("python", [worker], str(fixtures))
    ho_cl = native({"op": "count_lines", "cwd": ho, "extensions": ["py"], "top_n": 1})
    ho_git = native({"op": "repo_inspect", "cwd": ho})
    ho_syms = native({
        "op": "search_text",
        "cwd": ho,
        "patterns": list(gt["held_out_repo"]["symbol_line_counts"].keys())[:4],
        "fixed_strings": True,
        "count_only": True,
    })

    elapsed_ms = (time.perf_counter() - t0) * 1000.0

    answer = {
        "large_repo": {
            "py_files": lr_cl["total_files"],
            "git_short_sha": lr_git["short_sha"],
            "top3_py_by_lines": [{"file": x["file"], "lines": x["lines"]} for x in lr_cl["top_files"][:3]],
            "symbol_line_counts": {x["pattern"]: x["matching_lines"] for x in lr_syms["pattern_counts"]},
        },
        "logs_60k": {
            "status_500_count": lg_ips["matched_lines"],
            "top3_ips": [x["value"] for x in lg_ips["top_values"][:3]],
            "top2_paths": [x["value"] for x in lg_paths["top_values"][:2]],
        },
        "worker_boot_stdout": wb_res["output"]["stdout"]["data"].strip(),
        "held_out_repo": {
            "py_files": ho_cl["total_files"],
            "git_short_sha": ho_git["short_sha"],
            "top1_py_by_lines": {"file": ho_cl["top_files"][0]["file"], "lines": ho_cl["top_files"][0]["lines"]},
            "symbol_line_counts": {x["pattern"]: x["matching_lines"] for x in ho_syms["pattern_counts"]},
        },
    }
    meta = {
        "tool_calls": calls,
        "elapsed_ms": round(elapsed_ms, 2),
        "total_wire_bytes": total_wire_bytes,
    }
    return answer, meta


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--fixtures", required=True)
    parser.add_argument("--aer", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    fixtures = Path(args.fixtures).resolve()
    gt = json.loads((fixtures / "ground_truth.json").read_text(encoding="utf-8"))
    aer_exe = Path(args.aer).resolve()
    large_repo = Path(gt["large_repo"]["root"])
    held_out = Path(gt["held_out_repo"]["root"])
    logs_dir = Path(gt["logs_60k"]["dir"])

    tmp = Path(tempfile.mkdtemp(prefix="aer-agent-eval-"))
    cfg = tmp / "aer.toml"
    setup_aer_config(aer_exe, cfg, large_repo, logs_dir, fixtures)
    # Also authorize held_out_repo in config.
    cmd = [
        str(aer_exe), "--config", str(cfg), "approve", "python",
        "--exe", sys.executable, "--cwd", str(fixtures),
        "--allow-cwd", str(large_repo), "--allow-cwd", str(held_out),
        "--allow-cwd", str(logs_dir), "--allow-cwd", str(fixtures), "--replace",
    ]
    if os.name == "nt":
        cmd.append("--with-system-root")
    subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)

    mcp = StdioMcpClient([str(aer_exe), "--config", str(cfg), "mcp"], fixtures)
    try:
        ans_cold, meta_cold = run_deterministic_aer4a_track(mcp, gt, fixtures)
        score_cold = score_answer(ans_cold, gt)
        ans_warm, meta_warm = run_deterministic_aer4a_track(mcp, gt, fixtures)
        score_warm = score_answer(ans_warm, gt)
    finally:
        mcp.close()

    agy_bin = shutil.which("agy")
    agy_ver = None
    if agy_bin:
        try:
            agy_ver = subprocess.check_output([agy_bin, "--version"], text=True).strip()
        except Exception:
            agy_ver = None

    report = {
        "benchmark": "25_check_3_track_agent_task_deterministic_engine_eval",
        "antigravity_cli_detected": agy_bin is not None,
        "antigravity_version": agy_ver,
        "live_llm_agent_runs_status": "not_executed_in_deterministic_harness (separate opt-in live session required so private ~/.gemini/config and user model quota are not touched without explicit consent)",
        "aer4a_cold_run": {
            "score": {"passed": score_cold["passed"], "total": score_cold["total"], "all_passed": score_cold["all_passed"]},
            "metrics": meta_cold,
        },
        "aer4a_warm_run": {
            "score": {"passed": score_warm["passed"], "total": score_warm["total"], "all_passed": score_warm["all_passed"]},
            "metrics": meta_warm,
        },
    }
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))
    assert score_cold["all_passed"] and score_warm["all_passed"], f"Scoring failed: {score_cold}"
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
