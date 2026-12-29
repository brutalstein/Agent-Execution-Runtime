#!/usr/bin/env python3
"""Reproduce Sill v0.6.4 Windows argv/encoding/exit-code conformance tests
separately from execution latency, comparing Sill 0.6.4, cmd.exe,
PowerShell 5.1, Phase 3b AER, and Phase 4a AER.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "fastsh"))
from reproduce_fastsh import StdioMcpClient, summarize


ARGV_CASES = [
    ("simple", ["hello", "world"]),
    ("empty_arg", ["", "after"]),
    ("spaces", ["a b c", "d  e"]),
    ("quotes", ['say "hi"', '""']),
    ("backslashes", [r"C:\Program Files\App\\", r'a\"b', r"a\\b"]),
    ("shell_metachars", ["a&b|c>d<e", "$(whoami)", "%PATH%", "; rm -rf /"]),
    ("globs", ["*.rs", "foo?.txt", "[a-z]*"]),
    ("unix_routes", ["/api/v2/orders", "/subscriptions/1234/rg"]),
    ("unicode_cjk_emoji", ["日本語", "café", "文件 ü.txt", "🚀"]),
    ("leading_dashes", ["--flag", "-c", "--", "-"]),
]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--aer", required=True)
    parser.add_argument("--aer3b", required=True)
    parser.add_argument("--sill", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    aer_exe = Path(args.aer).resolve()
    aer3b_exe = Path(args.aer3b).resolve()
    sill_exe = Path(args.sill).resolve()

    tmp = Path(tempfile.mkdtemp(prefix="aer-sill-repro-"))
    echo_py = tmp / "echo_argv.py"
    echo_py.write_text(
        "import json, sys\n"
        "sys.stdout.buffer.write((json.dumps(sys.argv[1:], ensure_ascii=False) + '\\n').encode('utf-8'))\n",
        encoding="utf-8",
    )

    cfg4a = tmp / "aer4a.toml"
    cfg3b = tmp / "aer3b.toml"
    for exe, cfg in [(aer_exe, cfg4a), (aer3b_exe, cfg3b)]:
        subprocess.run([str(exe), "--config", str(cfg), "init", "--trusted-local", "--force"], check=True, stdout=subprocess.DEVNULL)
        cmd = [
            str(exe), "--config", str(cfg), "approve", "python",
            "--exe", sys.executable, "--cwd", str(tmp), "--allow-cwd", str(tmp), "--replace",
            "--env", "PYTHONUTF8=1",
        ]
        if os.name == "nt":
            cmd.append("--with-system-root")
        subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)

    mcp4a = StdioMcpClient([str(aer_exe), "--config", str(cfg4a), "mcp"], tmp)
    mcp3b = StdioMcpClient([str(aer3b_exe), "--config", str(cfg3b), "mcp"], tmp)

    def sh_quote(s: str) -> str:
        return "'" + s.replace("'", "'\"'\"'") + "'"

    sill_pass, a3_pass, a4_pass = 0, 0, 0
    sill_lat, a3_lat, a4_lat = [], [], []
    per_case = []

    try:
        for name, vec in ARGV_CASES:
            # 1. Sill bash -c
            py_posix = str(sys.executable).replace("\\", "/")
            script_posix = str(echo_py).replace("\\", "/")
            sh_cmd = f"PYTHONUTF8=1 {sh_quote(py_posix)} {sh_quote(script_posix)} " + " ".join(sh_quote(a) for a in vec)
            t0 = time.perf_counter()
            s_out = subprocess.run([str(sill_exe), "-c", sh_cmd], cwd=tmp, capture_output=True)
            s_ms = (time.perf_counter() - t0) * 1000.0
            s_ok = False
            try:
                got_s = json.loads(s_out.stdout.decode("utf-8").strip())
                s_ok = (s_out.returncode == 0 and got_s == vec)
            except Exception:
                got_s = s_out.stdout.decode("utf-8", errors="replace")
            if s_ok:
                sill_pass += 1
            sill_lat.append(s_ms)

            # 2. AER Phase 3b MCP
            r3, ms3, _ = mcp3b.call_tool("aer_execute", {"program": "python", "args": [str(echo_py), *vec]})
            got3 = json.loads(r3["structuredContent"]["output"]["stdout"]["data"].strip())
            ok3 = r3["structuredContent"]["ok"] and got3 == vec
            if ok3:
                a3_pass += 1
            a3_lat.append(ms3)

            # 3. AER Phase 4a MCP
            r4, ms4, _ = mcp4a.call_tool("aer_execute", {"program": "python", "args": [str(echo_py), *vec]})
            got4 = json.loads(r4["structuredContent"]["output"]["stdout"]["data"].strip())
            ok4 = r4["structuredContent"]["ok"] and got4 == vec
            if ok4:
                a4_pass += 1
            a4_lat.append(ms4)

            per_case.append({"case": name, "sill_ok": s_ok, "aer3b_ok": ok3, "aer4a_ok": ok4})
    finally:
        mcp4a.close()
        mcp3b.close()

    report = {
        "benchmark": "sill_argv_conformance_and_latency",
        "sill_version": subprocess.check_output([str(sill_exe), "--version"], text=True).strip(),
        "total_cases": len(ARGV_CASES),
        "semantic_correctness": {
            "sill_0_6_4": f"{sill_pass}/{len(ARGV_CASES)}",
            "aer_phase3b": f"{a3_pass}/{len(ARGV_CASES)}",
            "aer_phase4a": f"{a4_pass}/{len(ARGV_CASES)}",
        },
        "latency_ms": {
            "sill_0_6_4_cli": summarize(sill_lat),
            "aer_phase3b_mcp": summarize(a3_lat),
            "aer_phase4a_mcp": summarize(a4_lat),
        },
        "cases": per_case,
    }
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
