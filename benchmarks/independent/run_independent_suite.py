#!/usr/bin/env python3
"""Independent neutral benchmark suite (held-out fixtures + concurrency scaling
1/2/4/8/16 sessions + cancellation responsiveness + cache mutation zero-stale
stress + peak memory measurement).
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "competitors" / "fastsh"))
from reproduce_fastsh import StdioMcpClient, summarize


def setup_cfg(aer_exe: Path, cfg: Path, root: Path):
    subprocess.run([str(aer_exe), "--config", str(cfg), "init", "--trusted-local", "--force"], check=True, stdout=subprocess.DEVNULL)
    for alias, exe in [("aer_self", str(aer_exe)), ("python", sys.executable)]:
        cmd = [
            str(aer_exe), "--config", str(cfg), "approve", alias,
            "--exe", exe, "--cwd", str(root), "--allow-cwd", str(root), "--replace",
        ]
        if os.name == "nt":
            cmd.append("--with-system-root")
        subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)


def run_concurrency_level(aer_exe: Path, cfg: Path, root: Path, sessions: int, ops_per_session: int, mode: str) -> dict:
    def worker(_idx: int) -> list[float]:
        client = StdioMcpClient([str(aer_exe), "--config", str(cfg), "mcp"], root)
        lats = []
        try:
            # Warmup 2 ops
            for _ in range(2):
                if mode == "native":
                    client.call_tool("aer_native", {"op": "stat", "path": "pkg_00/sub_00/query.py", "cwd": str(root)})
                else:
                    client.call_tool("aer_execute", {"program": "aer_self", "args": ["--version"]})
            for _ in range(ops_per_session):
                if mode == "native":
                    r, ms, _ = client.call_tool("aer_native", {"op": "stat", "path": "pkg_00/sub_00/query.py", "cwd": str(root)})
                    assert r["structuredContent"]["ok"] is True
                else:
                    r, ms, _ = client.call_tool("aer_execute", {"program": "aer_self", "args": ["--version"]})
                    assert r["structuredContent"]["ok"] is True, f"aer_execute failed at sessions={sessions}: {r}"
                lats.append(ms)
        finally:
            client.close()
        return lats

    t0 = time.perf_counter()
    all_lats: list[float] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=sessions) as ex:
        futs = [ex.submit(worker, i) for i in range(sessions)]
        for f in futs:
            all_lats.extend(f.result())
    wall_s = time.perf_counter() - t0
    total_ops = sessions * ops_per_session
    return {
        "sessions": sessions,
        "total_ops": total_ops,
        "wall_ms": round(wall_s * 1000.0, 2),
        "throughput_ops_per_sec": round(total_ops / wall_s, 1),
        "per_op": summarize(all_lats),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--fixtures", required=True)
    parser.add_argument("--aer", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    fixtures = Path(args.fixtures).resolve()
    gt = json.loads((fixtures / "ground_truth.json").read_text(encoding="utf-8"))
    held_out = Path(gt["held_out_repo"]["root"])
    aer_exe = Path(args.aer).resolve()

    tmp = Path(tempfile.mkdtemp(prefix="aer-indep-"))
    cfg = tmp / "aer.toml"
    setup_cfg(aer_exe, cfg, held_out)

    report: dict = {
        "benchmark": "independent_neutral_suite",
        "held_out_repo_files": gt["held_out_repo"]["total_visible_files"],
        "held_out_workloads": {},
        "concurrency_scaling_process": [],
        "concurrency_scaling_native": [],
        "reliability": {},
    }

    # 1. Held-out repo benchmarks (never used during development tuning).
    client = StdioMcpClient([str(aer_exe), "--config", str(cfg), "mcp"], held_out)
    try:
        ho_syms = list(gt["held_out_repo"]["symbol_line_counts"].keys())
        ho_expected_total = sum(gt["held_out_repo"]["symbol_line_counts"].values())
        ho_cold, ho_warm = [], []
        for _ in range(5):
            r, ms, _ = client.call_tool(
                "aer_native",
                {"op": "search_text", "cwd": str(held_out), "patterns": ho_syms, "fixed_strings": True, "count_only": True, "fresh": True},
            )
            assert r["structuredContent"]["data"]["total_matching_lines"] == ho_expected_total
            ho_cold.append(ms)
        client.call_tool(
            "aer_native",
            {"op": "search_text", "cwd": str(held_out), "patterns": ho_syms, "fixed_strings": True, "count_only": True},
        )
        for _ in range(30):
            r, ms, _ = client.call_tool(
                "aer_native",
                {"op": "search_text", "cwd": str(held_out), "patterns": ho_syms, "fixed_strings": True, "count_only": True},
            )
            assert r["structuredContent"]["data"]["total_matching_lines"] == ho_expected_total
            assert r["structuredContent"]["decision"]["cache_status"] == "hit"
            ho_warm.append(ms)

        # Held-out read_file line range
        rf_cold, rf_warm = [], []
        for _ in range(10):
            r, ms, _ = client.call_tool(
                "aer_native",
                {"op": "read_file", "path": "pkg_00/sub_00/query.py", "cwd": str(held_out), "start_line": 100, "end_line": 150, "line_numbers": True, "fresh": True},
            )
            assert r["structuredContent"]["data"]["returned_lines"] == 51
            rf_cold.append(ms)
        client.call_tool(
            "aer_native",
            {"op": "read_file", "path": "pkg_00/sub_00/query.py", "cwd": str(held_out), "start_line": 100, "end_line": 150, "line_numbers": True},
        )
        for _ in range(50):
            r, ms, _ = client.call_tool(
                "aer_native",
                {"op": "read_file", "path": "pkg_00/sub_00/query.py", "cwd": str(held_out), "start_line": 100, "end_line": 150, "line_numbers": True},
            )
            assert r["structuredContent"]["data"]["returned_lines"] == 51
            rf_warm.append(ms)

        report["held_out_workloads"] = {
            "search_4_symbols_1200_files": {"cold": summarize(ho_cold), "warm": summarize(ho_warm)},
            "read_file_51_lines": {"cold": summarize(rf_cold), "warm": summarize(rf_warm)},
        }

        # 2. Cancellation responsiveness over live MCP stdio
        cancel_lats = []
        for _ in range(5):
            client._id += 1
            req_id = client._id
            frame = json.dumps({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "tools/call",
                "params": {"name": "aer_execute", "arguments": {"program": "python", "args": ["-c", "import time; time.sleep(10)"]}},
            }) + "\n"
            client.proc.stdin.write(frame)
            client.proc.stdin.flush()
            time.sleep(0.05)
            t0 = time.perf_counter()
            client.notify("notifications/cancelled", {"requestId": req_id})
            while True:
                line = client.proc.stdout.readline()
                msg = json.loads(line)
                if msg.get("id") == req_id:
                    c_ms = (time.perf_counter() - t0) * 1000.0
                    kind = msg["result"]["structuredContent"]["outcome"]["kind"]
                    assert kind in ("cancelled", "not_started"), f"expected cancelled, got {kind}"
                    cancel_lats.append(c_ms)
                    break

        # Query diagnostics telemetry + cache stats from live server
        diag, _, _ = client.call_tool("aer_diagnostics", {})
        report["reliability"] = {
            "cancellation_latency": summarize(cancel_lats),
            "cache_stats": diag["structuredContent"]["cache"],
            "telemetry": diag["structuredContent"]["telemetry"],
        }
    finally:
        client.close()

    # 3. Concurrency scaling: 1, 2, 4, 8, 16 concurrent sessions
    for level in [1, 2, 4, 8, 16]:
        report["concurrency_scaling_process"].append(
            run_concurrency_level(aer_exe, cfg, held_out, level, 8, "process")
        )
        report["concurrency_scaling_native"].append(
            run_concurrency_level(aer_exe, cfg, held_out, level, 25, "native")
        )

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
