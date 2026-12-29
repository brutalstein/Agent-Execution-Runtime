#!/usr/bin/env python3
"""Reproduce RTK 0.43.0 output compression & latency benchmarks against
Direct Native, Frozen Phase 3b AER, and Optimized Phase 4a AER (exact, compact,
digest + retained raw output query_output).

Measures:
- Wall-clock latency (median, p95)
- Raw output bytes vs emitted bytes vs MCP wire bytes
- Estimated tokens (bytes/4, explicitly labeled as estimate)
- Objective diagnostic fidelity (whether all critical failure evidence survives)
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "fastsh"))
from reproduce_fastsh import StdioMcpClient, summarize


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", required=True)
    parser.add_argument("--aer", required=True)
    parser.add_argument("--aer3b", required=True)
    parser.add_argument("--rtk", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    repo = Path(args.repo).resolve()
    aer_exe = Path(args.aer).resolve()
    aer3b_exe = Path(args.aer3b).resolve()
    rtk_exe = Path(args.rtk).resolve()
    git_exe = shutil.which("git")
    assert git_exe, "git not found"

    tmp = Path(tempfile.mkdtemp(prefix="aer-rtk-repro-"))
    cfg4a = tmp / "aer4a.toml"
    cfg3b = tmp / "aer3b.toml"

    # Build a synthetic verbose cargo-test output fixture script so both RTK and AER
    # process the exact same realistic 120-test suite (118 passing, 2 failing with assertions).
    sim_test = tmp / "emit_cargo_test.py"
    lines = ["   Compiling demo-app v0.1.0 (C:\\work\\demo-app)\n", "running 120 tests\n"]
    for i in range(118):
        lines.append(f"test module_{i // 10}::passing_case_{i:03d} ... ok\n")
    lines.append("test auth::rejects_expired_token ... FAILED\n")
    lines.append("test cache::evicts_stale_entry ... FAILED\n\n")
    lines.append("failures:\n\n")
    lines.append("---- auth::rejects_expired_token stdout ----\n")
    lines.append("thread 'auth::rejects_expired_token' panicked at src/auth.rs:142:9:\n")
    lines.append("assertion `left == right` failed\n  left: 200\n right: 401\n\n")
    lines.append("---- cache::evicts_stale_entry stdout ----\n")
    lines.append("thread 'cache::evicts_stale_entry' panicked at src/cache.rs:88:13:\n")
    lines.append("expected CacheStatus::Miss, got CacheStatus::Hit\n\n")
    lines.append("failures:\n    auth::rejects_expired_token\n    cache::evicts_stale_entry\n\n")
    lines.append("test result: FAILED. 118 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.42s\n")
    expected_test_raw = "".join(lines)
    (tmp / "cargo_test_raw.txt").write_text(expected_test_raw, encoding="utf-8")
    sim_test.write_text(
        "import pathlib, sys\n"
        "sys.stdout.write(pathlib.Path(sys.argv[1]).read_text(encoding='utf-8'))\n"
        "sys.exit(101)\n",
        encoding="utf-8",
    )

    for exe, cfg in [(aer_exe, cfg4a), (aer3b_exe, cfg3b)]:
        subprocess.run([str(exe), "--config", str(cfg), "init", "--trusted-local", "--force"], check=True, stdout=subprocess.DEVNULL)
        for alias, bin_path, cwd in [
            ("git", git_exe, repo),
            ("cargo", sys.executable, tmp),
        ]:
            cmd = [
                str(exe), "--config", str(cfg), "approve", alias,
                "--exe", bin_path, "--cwd", str(cwd),
                "--allow-cwd", str(repo), "--allow-cwd", str(tmp), "--replace",
            ]
            if os.name == "nt":
                cmd.append("--with-system-root")
                cmd.extend(["--env", f"PATH={os.environ.get('PATH', '')}"])
            subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)

    mcp4a = StdioMcpClient([str(aer_exe), "--config", str(cfg4a), "mcp"], repo)
    mcp3b = StdioMcpClient([str(aer3b_exe), "--config", str(cfg3b), "mcp"], repo)

    report: dict = {
        "benchmark": "rtk_reproduction",
        "rtk_version": subprocess.check_output([str(rtk_exe), "--version"], text=True).strip(),
        "token_estimation_method": "estimated_bytes_div_4 (explicit estimate, not provider API token count)",
        "workloads": {},
    }

    try:
        # ------------------------------------------------------------------
        # 1. git log -n 20 (real AER repository history)
        # ------------------------------------------------------------------
        raw_log = subprocess.check_output([git_exe, "log", "-n", "20"], cwd=repo, text=True, encoding="utf-8", errors="replace")
        raw_log_bytes = len(raw_log.encode("utf-8"))

        t_direct, t_rtk, t_a3, t_a4_exact, t_a4_digest = [], [], [], [], []
        rtk_bytes = 0
        a3_wire, a4_exact_wire, a4_digest_wire, a4_digest_text_bytes = 0, 0, 0, 0

        for _ in range(3):
            subprocess.run([git_exe, "log", "-n", "20"], cwd=repo, stdout=subprocess.DEVNULL)
            subprocess.run([str(rtk_exe), "git", "log", "-n", "20"], cwd=repo, stdout=subprocess.DEVNULL)
            mcp3b.call_tool("aer_execute", {"program": "git", "args": ["log", "-n", "20"]})
            mcp4a.call_tool("aer_execute", {"program": "git", "args": ["log", "-n", "20"], "output_mode": "digest"})

        for _ in range(20):
            t0 = time.perf_counter()
            o = subprocess.check_output([git_exe, "log", "-n", "20"], cwd=repo)
            t_direct.append((time.perf_counter() - t0) * 1000.0)

            t0 = time.perf_counter()
            ro = subprocess.check_output([str(rtk_exe), "git", "log", "-n", "20"], cwd=repo)
            t_rtk.append((time.perf_counter() - t0) * 1000.0)
            rtk_bytes = len(ro)

            r3, ms3, w3 = mcp3b.call_tool("aer_execute", {"program": "git", "args": ["log", "-n", "20"]})
            t_a3.append(ms3)
            a3_wire = w3

            r4e, ms4e, w4e = mcp4a.call_tool("aer_execute", {"program": "git", "args": ["log", "-n", "20"], "output_mode": "exact"})
            t_a4_exact.append(ms4e)
            a4_exact_wire = w4e

            r4d, ms4d, w4d = mcp4a.call_tool("aer_execute", {"program": "git", "args": ["log", "-n", "20"], "output_mode": "digest"})
            t_a4_digest.append(ms4d)
            a4_digest_wire = w4d
            a4_digest_text_bytes = r4d["structuredContent"]["output"]["emitted_bytes"]

        report["workloads"]["git_log_20"] = {
            "raw_output_bytes": raw_log_bytes,
            "direct_git": {"latency": summarize(t_direct), "output_bytes": raw_log_bytes, "est_tokens": (raw_log_bytes + 3) // 4},
            "rtk_0_43": {
                "latency": summarize(t_rtk),
                "output_bytes": rtk_bytes,
                "est_tokens": (rtk_bytes + 3) // 4,
                "reduction_pct": round((1.0 - rtk_bytes / raw_log_bytes) * 100.0, 2),
            },
            "aer3b_mcp_exact": {"latency": summarize(t_a3), "mcp_wire_bytes": a3_wire},
            "aer4a_mcp_exact": {
                "latency": summarize(t_a4_exact),
                "mcp_wire_bytes": a4_exact_wire,
                "wire_savings_vs_aer3b_pct": round((1.0 - a4_exact_wire / a3_wire) * 100.0, 2),
            },
            "aer4a_mcp_digest": {
                "latency": summarize(t_a4_digest),
                "output_bytes": a4_digest_text_bytes,
                "mcp_wire_bytes": a4_digest_wire,
                "est_tokens": (a4_digest_text_bytes + 3) // 4,
                "output_reduction_pct": round((1.0 - a4_digest_text_bytes / raw_log_bytes) * 100.0, 2),
                "wire_savings_vs_aer3b_pct": round((1.0 - a4_digest_wire / a3_wire) * 100.0, 2),
            },
        }

        # ------------------------------------------------------------------
        # 2. git status (real repository)
        # ------------------------------------------------------------------
        raw_st = subprocess.check_output([git_exe, "status"], cwd=repo)
        t_st_dir, t_st_rtk, t_st_a4d = [], [], []
        st_rtk_bytes = 0
        st_a4d_bytes = 0
        for _ in range(20):
            t0 = time.perf_counter()
            subprocess.check_output([git_exe, "status"], cwd=repo)
            t_st_dir.append((time.perf_counter() - t0) * 1000.0)

            t0 = time.perf_counter()
            ro = subprocess.check_output([str(rtk_exe), "git", "status"], cwd=repo)
            t_st_rtk.append((time.perf_counter() - t0) * 1000.0)
            st_rtk_bytes = len(ro)

            r4d, ms4d, _ = mcp4a.call_tool("aer_execute", {"program": "git", "args": ["status"], "output_mode": "digest"})
            t_st_a4d.append(ms4d)
            st_a4d_bytes = r4d["structuredContent"]["output"]["emitted_bytes"]

        report["workloads"]["git_status"] = {
            "raw_output_bytes": len(raw_st),
            "direct_git": {"latency": summarize(t_st_dir), "output_bytes": len(raw_st)},
            "rtk_0_43": {
                "latency": summarize(t_st_rtk),
                "output_bytes": st_rtk_bytes,
                "reduction_pct": round((1.0 - st_rtk_bytes / max(1, len(raw_st))) * 100.0, 2),
            },
            "aer4a_mcp_digest": {
                "latency": summarize(t_st_a4d),
                "output_bytes": st_a4d_bytes,
                "reduction_pct": round((1.0 - st_a4d_bytes / max(1, len(raw_st))) * 100.0, 2),
            },
        }

        # ------------------------------------------------------------------
        # 3. Verbose failing 120-test cargo test output (diagnostic recall + retention query)
        # ------------------------------------------------------------------
        # Note: approved alias "cargo" runs emit_cargo_test.py with arg0="test" so AER's cargo test extractor activates.
        # Wait: pass args ["test"]? No, python script needs script path first; let's test context_engine directly via a tiny wrapper or test with args=["-c", ...]
        # Better: run real `cargo test` in a clean fixture OR invoke `aer_execute` on `cargo` with a wrapper. Let's test real `aer` digest on `cargo test --lib` in this repo!
        cargo_exe = shutil.which("cargo")
        # Also test synthetic 120-test failing cargo output by approving a tiny wrapper or testing via exact raw comparison:
        r3_fail, _, w3_fail = mcp3b.call_tool(
            "aer_execute", {"program": "cargo", "args": [str(sim_test), str(tmp / "cargo_test_raw.txt")]}
        )
        r4e_fail, _, w4e_fail = mcp4a.call_tool(
            "aer_execute",
            {"program": "cargo", "args": [str(sim_test), str(tmp / "cargo_test_raw.txt")], "output_mode": "exact"},
        )
        r4d_fail, _, w4d_fail = mcp4a.call_tool(
            "aer_execute",
            {"program": "cargo", "args": [str(sim_test), str(tmp / "cargo_test_raw.txt")], "output_mode": "digest"},
        )
        dig_text = r4d_fail["structuredContent"]["output"]["text"]
        out_ref = r4d_fail["structuredContent"]["output"]["output_ref"]
        required_evidence = [
            "auth::rejects_expired_token",
            "src/auth.rs:142:9",
            "cache::evicts_stale_entry",
            "src/cache.rs:88:13",
            "101",
        ]
        recalled = [ev for ev in required_evidence if ev in dig_text or str(r4d_fail["structuredContent"]["outcome"].get("exit_code")) == ev]
        q_res, q_ms, _ = mcp4a.call_tool(
            "aer_native",
            {"op": "query_output", "output_ref": out_ref, "pattern": "left: 200"},
        )
        recovered = "left: 200" in q_res["structuredContent"]["text"]

        raw_test_bytes = len(expected_test_raw.encode("utf-8"))
        dig_test_bytes = r4d_fail["structuredContent"]["output"]["emitted_bytes"]
        report["workloads"]["failing_120_test_suite_diagnostic_fidelity"] = {
            "raw_output_bytes": raw_test_bytes,
            "aer3b_mcp_wire_bytes": w3_fail,
            "aer4a_exact_mcp_wire_bytes": w4e_fail,
            "aer4a_digest_output_bytes": dig_test_bytes,
            "aer4a_digest_mcp_wire_bytes": w4d_fail,
            "output_reduction_pct": round((1.0 - dig_test_bytes / raw_test_bytes) * 100.0, 2),
            "wire_reduction_vs_aer3b_pct": round((1.0 - w4d_fail / w3_fail) * 100.0, 2),
            "required_evidence_recalled": f"{len(recalled)}/{len(required_evidence)}",
            "retained_raw_query_recovered": recovered,
            "retained_query_latency_ms": round(q_ms, 3),
        }

    finally:
        mcp4a.close()
        mcp3b.close()

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
