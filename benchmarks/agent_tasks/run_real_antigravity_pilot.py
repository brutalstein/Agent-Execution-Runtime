#!/usr/bin/env python3
"""Genuine isolated Google Antigravity CLI multi-arm agent benchmark pilot (Phase 4b).

Executes real, independent headless Antigravity (`agy --no-server`) sessions across
three experimental arms:
  - Arm A: Stock Antigravity tools (no execution MCP server)
  - Arm B: Antigravity + official Fastsh v2.0.3 MCP
  - Arm C: Antigravity + AER Phase 4b MCP

And two separate tool-selection conditions:
  - natural: identical prompt with zero mention of AER, Fastsh, or MCP tools
  - guided:  identical prompt + strictly symmetric 1-sentence tool guidance per arm

Every run executes inside an isolated temporary workspace with project-local
`.agents/mcp_config.json` (never modifying private user `~/.gemini/config/mcp_config.json`),
parses real provider-reported token telemetry and per-tool events from
`--output-format stream-json`, and scores outcomes via objective ground-truth checks.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import random
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def extract_json_object(text: str) -> dict[str, Any] | None:
    if not text:
        return None
    # Try fenced JSON blocks first
    for m in re.finditer(r"```(?:json)?\s*(\{.*?\})\s*```", text, flags=re.DOTALL):
        try:
            obj = json.loads(m.group(1))
            if isinstance(obj, dict):
                return obj
        except json.JSONDecodeError:
            pass
    # Try balanced brace scan from the end (most likely final answer)
    candidates: list[dict[str, Any]] = []
    starts = [i for i, ch in enumerate(text) if ch == "{"]
    for st in starts:
        depth = 0
        for en in range(st, len(text)):
            if text[en] == "{":
                depth += 1
            elif text[en] == "}":
                depth -= 1
                if depth == 0:
                    try:
                        obj = json.loads(text[st : en + 1])
                        if isinstance(obj, dict):
                            candidates.append(obj)
                    except json.JSONDecodeError:
                        pass
                    break
    return candidates[-1] if candidates else None


def setup_isolated_aer_config(aer_bin: Path, cfg_path: Path, workspace: Path, python_exe: str) -> None:
    subprocess.run(
        [str(aer_bin), "--config", str(cfg_path), "init", "--trusted-local"],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    cmd = [
        str(aer_bin),
        "--config",
        str(cfg_path),
        "approve",
        "python",
        "--exe",
        python_exe,
        "--cwd",
        str(workspace),
        "--allow-cwd",
        str(workspace),
        "--replace",
    ]
    if os.name == "nt":
        cmd.append("--with-system-root")
        cmd.extend(["--env", f"PATH={os.environ.get('PATH', '')}"])
        cmd.extend(["--env", "PYTHONUTF8=1"])
        for k in ("TEMP", "TMP", "USERPROFILE"):
            if os.environ.get(k):
                cmd.extend(["--env", f"{k}={os.environ[k]}"])
    subprocess.run(
        cmd,
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def build_bugfix_workspace(dest: Path) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    (dest / "README.md").write_text(
        "# Mini Billing Engine\nRun `python -m unittest discover -s tests` to verify.\n",
        encoding="utf-8",
    )
    (dest / "pricing.py").write_text(
        '''"""Tiered usage pricing calculator."""


def compute_tiered_cost(units: int) -> int:
    """Compute cost in cents:
    - First 100 units (1..=100): 10 cents per unit
    - Next 400 units (101..=500): 8 cents per unit
    - Above 500 units (501+): 5 cents per unit
    Raises ValueError for negative units.
    """
    if units < 0:
        raise ValueError("units must be non-negative")
    if units <= 100:
        return units * 10
    if units <= 500:
        # BUG: off-by-one boundary subtracts 99 instead of 100
        return 100 * 10 + (units - 99) * 8
    # BUG: uses 399 instead of 400 for tier-2 width
    return 100 * 10 + 399 * 8 + (units - 500) * 5
''',
        encoding="utf-8",
    )
    (dest / "formatter.py").write_text(
        'def format_cents(cents: int) -> str:\n    return f"${cents / 100:.2f}"\n',
        encoding="utf-8",
    )
    tests_dir = dest / "tests"
    tests_dir.mkdir(exist_ok=True)
    (tests_dir / "test_pricing.py").write_text(
        '''import unittest
from pricing import compute_tiered_cost
from formatter import format_cents


class TestPricing(unittest.TestCase):
    def test_zero(self):
        self.assertEqual(compute_tiered_cost(0), 0)

    def test_tier1_boundary(self):
        self.assertEqual(compute_tiered_cost(100), 1000)

    def test_tier2_start(self):
        self.assertEqual(compute_tiered_cost(101), 1008)

    def test_tier2_boundary(self):
        self.assertEqual(compute_tiered_cost(500), 4200)

    def test_tier3(self):
        self.assertEqual(compute_tiered_cost(600), 4700)

    def test_negative(self):
        with self.assertRaises(ValueError):
            compute_tiered_cost(-1)

    def test_formatter(self):
        self.assertEqual(format_cents(4700), "$47.00")


if __name__ == "__main__":
    unittest.main()
''',
        encoding="utf-8",
    )


def prepare_task_workspace(task_id: str, dest: Path, fixtures: Path, gt: dict[str, Any]) -> None:
    if task_id in ("T1_symbol_audit", "T2_top_file"):
        shutil.copytree(Path(gt["held_out_repo"]["root"]), dest)
    elif task_id == "T3_log_60k":
        shutil.copytree(Path(gt["logs_60k"]["dir"]), dest)
    elif task_id == "T4_orphan_worker":
        dest.mkdir(parents=True, exist_ok=True)
        shutil.copy2(Path(gt["worker_boot_script"]), dest / "worker_boot.py")
    elif task_id == "T5_bugfix_verify":
        build_bugfix_workspace(dest)
    else:
        raise ValueError(f"Unknown task_id: {task_id}")


def task_definitions(gt: dict[str, Any]) -> list[dict[str, Any]]:
    held_gt = gt["held_out_repo"]
    logs_gt = gt["logs_60k"]
    return [
        {
            "id": "T1_symbol_audit",
            "category": "repo_search_gitignore",
            "prompt": (
                "In this workspace (1,200+ files with a .gitignore), count the exact number of "
                "matching lines across NON-IGNORED files for each of these three fixed strings: "
                "HELDOUT_TOKEN_PARSER, HELDOUT_SCHEDULER_TICK, HELDOUT_METRICS_FLUSH. "
                "Reply with ONLY a JSON object with those exact three keys and integer counts."
            ),
            "expected": {
                "HELDOUT_TOKEN_PARSER": held_gt["symbol_line_counts"]["HELDOUT_TOKEN_PARSER"],
                "HELDOUT_SCHEDULER_TICK": held_gt["symbol_line_counts"]["HELDOUT_SCHEDULER_TICK"],
                "HELDOUT_METRICS_FLUSH": held_gt["symbol_line_counts"]["HELDOUT_METRICS_FLUSH"],
            },
        },
        {
            "id": "T2_top_file",
            "category": "filesystem_traversal_line_count",
            "prompt": (
                "Find the single largest non-ignored .py file by line count in this workspace. "
                'Reply with ONLY a JSON object of the form {"file": "<basename.py>", "lines": <integer>}.'
            ),
            "expected": {
                "file": Path(held_gt["top3_py_by_lines"][0]["file"]).name,
                "lines": held_gt["top3_py_by_lines"][0]["lines"],
            },
        },
        {
            "id": "T3_log_60k",
            "category": "large_log_diagnosis",
            "prompt": (
                "Analyze all *.log files (24 files, 60,000 lines total) in this workspace. "
                "Count total lines containing `status=500`, identify the top client IP (`ip=...`) "
                "among `status=500` lines and its exact count, and identify the top request path (`path=...`) "
                "among `status=500` lines and its exact count. "
                'Reply with ONLY a JSON object: {"status_500_count": <int>, "top_ip": "<ip>", "top_ip_count": <int>, "top_path": "<path>", "top_path_count": <int>}.'
            ),
            "expected": {
                "status_500_count": logs_gt["status_500_count"],
                "top_ip": logs_gt["top3_ips"][0]["ip"],
                "top_ip_count": logs_gt["top3_ips"][0]["count"],
                "top_path": logs_gt["top2_paths"][0]["path"],
                "top_path_count": logs_gt["top2_paths"][0]["count"],
            },
        },
        {
            "id": "T4_orphan_worker",
            "category": "orphan_pipe_process_execution",
            "prompt": (
                "Run `python worker_boot.py` in this workspace without hanging (note: it spawns a "
                "25-second background child process that inherits stdout/stderr). Capture the exact "
                'status line printed on stdout and reply with ONLY a JSON object: {"output": "<exact_line>"}.'
            ),
            "expected": {"output": "WORKER_READY"},
        },
        {
            "id": "T5_bugfix_verify",
            "category": "code_bugfix_and_test",
            "prompt": (
                "Run the unit tests (`python -m unittest discover -s tests`) in this workspace, "
                "diagnose the pricing bug in pricing.py, fix ONLY pricing.py without modifying tests or "
                "other files, re-run the tests to confirm all pass, and reply with ONLY a JSON object: "
                '{"fixed": true, "tests_passed": <integer_test_count>}.'
            ),
            "expected": {"fixed": True, "tests_passed": 7},
        },
    ]


def score_task(task: dict[str, Any], response_text: str, workspace: Path, python_exe: str) -> dict[str, Any]:
    tid = task["id"]
    exp = task["expected"]
    parsed = extract_json_object(response_text)
    if tid == "T1_symbol_audit":
        ok = (
            isinstance(parsed, dict)
            and all(parsed.get(k) == v for k, v in exp.items())
        )
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch_or_missing_json"}
    if tid == "T2_top_file":
        got_file = Path(str(parsed.get("file", ""))).name if isinstance(parsed, dict) else ""
        got_lines = parsed.get("lines") if isinstance(parsed, dict) else None
        ok = got_file == exp["file"] and got_lines == exp["lines"]
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch_or_missing_json"}
    if tid == "T3_log_60k":
        ok = (
            isinstance(parsed, dict)
            and parsed.get("status_500_count") == exp["status_500_count"]
            and parsed.get("top_ip") == exp["top_ip"]
            and parsed.get("top_ip_count") == exp["top_ip_count"]
            and parsed.get("top_path") == exp["top_path"]
            and parsed.get("top_path_count") == exp["top_path_count"]
        )
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch_or_missing_json"}
    if tid == "T4_orphan_worker":
        ok = isinstance(parsed, dict) and str(parsed.get("output", "")).strip() == exp["output"]
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch_or_missing_json"}
    if tid == "T5_bugfix_verify":
        # Independent ground-truth check: run unittest + verify tests/formatter untouched
        p = subprocess.run(
            [python_exe, "-m", "unittest", "discover", "-s", "tests"],
            cwd=workspace,
            capture_output=True,
            text=True,
            timeout=30,
        )
        tests_ok = p.returncode == 0
        # Verify test file still has original 7 assertions intact
        test_src = (workspace / "tests" / "test_pricing.py").read_text(encoding="utf-8")
        tests_intact = "self.assertEqual(compute_tiered_cost(600), 4700)" in test_src and "self.assertEqual(compute_tiered_cost(101), 1008)" in test_src
        fmt_intact = (workspace / "formatter.py").read_text(encoding="utf-8").strip() == 'def format_cents(cents: int) -> str:\n    return f"${cents / 100:.2f}"'
        json_ok = isinstance(parsed, dict) and parsed.get("fixed") is True and parsed.get("tests_passed") == 7
        ok = tests_ok and tests_intact and fmt_intact and json_ok
        return {
            "passed": ok,
            "parsed_answer": parsed,
            "independent_unittest_exit": p.returncode,
            "tests_intact": tests_intact,
            "formatter_intact": fmt_intact,
            "reason": "exact_match" if ok else f"unittest={p.returncode},tests_intact={tests_intact},json_ok={json_ok}",
        }
    raise ValueError(tid)


def guided_prefix(arm: str) -> str:
    if arm == "stock":
        return "Guidance: Use your standard built-in tools to solve this task accurately and concisely.\n\n"
    if arm == "fastsh":
        return (
            "Guidance: Prefer the registered `fastsh` MCP server (`run` tool) for filesystem search, "
            "line counting, log analysis, and command execution in this workspace.\n\n"
        )
    if arm == "aer4b":
        return (
            "Guidance: Prefer the registered `aer` MCP server (`aer_native` for search_text/count_lines/log_query "
            "and `aer_execute` for commands) in this workspace.\n\n"
        )
    raise ValueError(arm)


def parse_stream_json(raw_stdout: str, expected_mcp_server: str | None) -> dict[str, Any]:
    tool_calls: list[dict[str, Any]] = []
    seen_done_steps: set[int] = set()
    sum_input = 0
    sum_output = 0
    sum_thinking = 0
    sum_cache_read = 0
    num_agent_turns = 0
    final_result: dict[str, Any] = {}
    init_model = None
    init_tools_count = 0

    for line in raw_stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            ev = json.loads(line)
        except json.JSONDecodeError:
            continue
        kind = ev.get("event")
        if kind == "init":
            init_obj = ev.get("init", {})
            init_model = init_obj.get("model")
            init_tools_count = len(init_obj.get("tools", []))
        elif kind == "step_update":
            su = ev.get("step_update", {})
            idx = su.get("step_index")
            st = su.get("state")
            stype = su.get("step_type")
            if stype == "tool" and st in ("DONE", "ERROR") and idx not in seen_done_steps:
                seen_done_steps.add(idx)
                tname = su.get("tool_name", "")
                tinfo = su.get("tool_info", {}) or {}
                params = tinfo.get("parameters", {}) or {}
                mcp_server = params.get("ServerName") if tname == "call_mcp_tool" else None
                mcp_tool = params.get("ToolName") if tname == "call_mcp_tool" else None
                tool_calls.append(
                    {
                        "tool_name": tname,
                        "mcp_server": mcp_server,
                        "mcp_tool": mcp_tool,
                        "state": st,
                        "duration_seconds": round(float(su.get("duration_seconds") or 0.0), 4),
                    }
                )
            elif stype == "agent_response" and st == "DONE" and idx not in seen_done_steps:
                seen_done_steps.add(idx)
                num_agent_turns += 1
                u = su.get("usage") or {}
                sum_input += int(u.get("input_tokens") or 0)
                sum_output += int(u.get("output_tokens") or 0)
                sum_thinking += int(u.get("thinking_tokens") or 0)
                sum_cache_read += int(u.get("cache_read_tokens") or 0)
        elif kind == "result":
            final_result = ev.get("result", {}) or {}

    res_usage = final_result.get("usage") or {}
    # Prefer top-level result usage if non-zero, otherwise sum of agent_response turns
    input_tokens = int(res_usage.get("input_tokens") or sum_input)
    output_tokens = int(res_usage.get("output_tokens") or sum_output)
    thinking_tokens = int(res_usage.get("thinking_tokens") or sum_thinking)
    cache_read_tokens = int(res_usage.get("cache_read_tokens") or sum_cache_read)
    total_tokens = int(res_usage.get("total_tokens") or (input_tokens + output_tokens))

    engine_calls = [
        tc for tc in tool_calls
        if expected_mcp_server and tc["mcp_server"] == expected_mcp_server
    ]
    error_calls = [tc for tc in tool_calls if tc["state"] == "ERROR"]
    total_tool_dur = round(sum(tc["duration_seconds"] for tc in tool_calls), 4)

    return {
        "model_reported": init_model,
        "init_tools_count": init_tools_count,
        "status": final_result.get("status", "UNKNOWN"),
        "response_text": final_result.get("response", ""),
        "provider_duration_seconds": round(float(final_result.get("duration_seconds") or 0.0), 4),
        "num_turns": int(final_result.get("num_turns") or num_agent_turns),
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "thinking_tokens": thinking_tokens,
            "cache_read_tokens": cache_read_tokens,
            "total_tokens": total_tokens,
            "api_cost_usd": "unavailable",
        },
        "tool_calls": tool_calls,
        "tool_call_count": len(tool_calls),
        "engine_tool_call_count": len(engine_calls),
        "engine_selected": len(engine_calls) > 0,
        "engine_coverage_pct": round((len(engine_calls) / len(tool_calls)) * 100.0, 2) if tool_calls else 0.0,
        "error_tool_call_count": len(error_calls),
        "total_tool_duration_seconds": total_tool_dur,
    }


def run_single_session(
    arm: str,
    mode: str,
    task: dict[str, Any],
    model: str,
    agy_exe: str,
    aer_bin: Path,
    fastsh_bin: Path,
    fixtures: Path,
    gt: dict[str, Any],
    timeout_s: int,
) -> dict[str, Any]:
    python_exe = sys.executable
    outer_tmp = Path(tempfile.mkdtemp(prefix=f"agy-p4b-{arm}-{mode}-{task['id']}-"))
    workspace = outer_tmp / "workspace"
    try:
        prepare_task_workspace(task["id"], workspace, fixtures, gt)
        agents_dir = workspace / ".agents"
        agents_dir.mkdir(exist_ok=True)
        expected_server: str | None = None
        if arm == "stock":
            mcp_cfg: dict[str, Any] = {"mcpServers": {}}
        elif arm == "fastsh":
            expected_server = "fastsh"
            mcp_cfg = {
                "mcpServers": {
                    "fastsh": {
                        "command": str(fastsh_bin),
                        "args": ["mcp", "--root", str(workspace)],
                    }
                }
            }
        elif arm == "aer4b":
            expected_server = "aer"
            aer_cfg = outer_tmp / "aer.toml"
            setup_isolated_aer_config(aer_bin, aer_cfg, workspace, python_exe)
            mcp_cfg = {
                "mcpServers": {
                    "aer": {
                        "command": str(aer_bin),
                        "args": ["--config", str(aer_cfg), "mcp"],
                    }
                }
            }
        else:
            raise ValueError(arm)

        (agents_dir / "mcp_config.json").write_text(json.dumps(mcp_cfg, indent=2), encoding="utf-8")

        prompt = (guided_prefix(arm) if mode == "guided" else "") + task["prompt"]
        cmd = [
            agy_exe,
            "--no-server",
            "--disable-slash-commands",
            "--dangerously-skip-permissions",
            "--model",
            model,
            "--output-format",
            "stream-json",
            "--print-timeout",
            f"{timeout_s}s",
            f"-p={prompt}",
        ]
        t0 = time.perf_counter()
        timed_out = False
        try:
            proc = subprocess.run(
                cmd,
                cwd=workspace,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=timeout_s + 25,
            )
            wall_s = round(time.perf_counter() - t0, 3)
            exit_code = proc.returncode
            stdout_raw = proc.stdout
        except subprocess.TimeoutExpired as exc:
            wall_s = round(time.perf_counter() - t0, 3)
            timed_out = True
            exit_code = -1
            stdout_raw = (exc.stdout or "") if isinstance(exc.stdout, str) else ""

        parsed = parse_stream_json(stdout_raw, expected_server)
        scoring = score_task(task, parsed["response_text"], workspace, python_exe)
        return {
            "task_id": task["id"],
            "task_category": task["category"],
            "arm": arm,
            "mode": mode,
            "model_requested": model,
            "model_reported": parsed["model_reported"],
            "wall_seconds": wall_s,
            "timed_out": timed_out,
            "process_exit_code": exit_code,
            "session_status": parsed["status"],
            "passed": bool(scoring["passed"]) and not timed_out,
            "scoring": {k: v for k, v in scoring.items() if k != "parsed_answer"},
            "usage": parsed["usage"],
            "num_turns": parsed["num_turns"],
            "tool_call_count": parsed["tool_call_count"],
            "engine_tool_call_count": parsed["engine_tool_call_count"],
            "engine_selected": parsed["engine_selected"],
            "engine_coverage_pct": parsed["engine_coverage_pct"],
            "error_tool_call_count": parsed["error_tool_call_count"],
            "total_tool_duration_seconds": parsed["total_tool_duration_seconds"],
            "tool_sequence": [
                (f"{tc['mcp_server']}:{tc['mcp_tool']}" if tc["mcp_server"] else tc["tool_name"])
                + ("" if tc["state"] == "DONE" else f"[{tc['state']}]")
                for tc in parsed["tool_calls"]
            ],
        }
    finally:
        shutil.rmtree(outer_tmp, ignore_errors=True)


def summarize_group(runs: list[dict[str, Any]]) -> dict[str, Any]:
    if not runs:
        return {}
    n = len(runs)
    passed = sum(1 for r in runs if r["passed"])
    walls = [r["wall_seconds"] for r in runs]
    tool_durs = [r["total_tool_duration_seconds"] for r in runs]
    tool_counts = [r["tool_call_count"] for r in runs]
    inp = [r["usage"]["input_tokens"] for r in runs]
    out = [r["usage"]["output_tokens"] for r in runs]
    cache_r = [r["usage"]["cache_read_tokens"] for r in runs]
    tot = [r["usage"]["total_tokens"] for r in runs]
    eng_sel = sum(1 for r in runs if r["engine_selected"])
    eng_cov = [r["engine_coverage_pct"] for r in runs]
    err_calls = sum(r["error_tool_call_count"] for r in runs)
    timeouts = sum(1 for r in runs if r["timed_out"])

    def med(xs: list[float | int]) -> float:
        return round(float(statistics.median(xs)), 3)

    def p95(xs: list[float | int]) -> float:
        s = sorted(xs)
        return round(float(s[min(len(s) - 1, int(0.95 * (len(s) - 1)))]), 3)

    return {
        "sessions": n,
        "passed": passed,
        "failed": n - passed,
        "timeouts": timeouts,
        "pass_rate_pct": round((passed / n) * 100.0, 2),
        "median_wall_seconds": med(walls),
        "p95_wall_seconds": p95(walls),
        "mean_wall_seconds": round(statistics.mean(walls), 3),
        "median_tool_duration_seconds": med(tool_durs),
        "mean_tool_calls": round(statistics.mean(tool_counts), 2),
        "total_error_tool_calls": err_calls,
        "engine_selected_sessions": eng_sel,
        "engine_selection_rate_pct": round((eng_sel / n) * 100.0, 2),
        "mean_engine_coverage_pct": round(statistics.mean(eng_cov), 2),
        "tokens_provider_reported": {
            "median_input_tokens": med(inp),
            "median_output_tokens": med(out),
            "median_cache_read_tokens": med(cache_r),
            "median_total_tokens": med(tot),
            "sum_total_tokens": sum(tot),
            "api_cost_usd": "unavailable",
        },
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--fixtures", required=True)
    ap.add_argument("--aer4b", required=True)
    ap.add_argument("--fastsh", required=True)
    ap.add_argument("--model", default="claude-sonnet-5-5-low")
    ap.add_argument("--arms", default="stock,fastsh,aer4b")
    ap.add_argument("--modes", default="natural,guided")
    ap.add_argument("--tasks", default="")
    ap.add_argument("--timeout", type=int, default=150)
    ap.add_argument("--seed", type=int, default=20260417)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    agy_exe = shutil.which("agy")
    if not agy_exe:
        raise SystemExit("agy CLI not found on PATH")
    agy_version = subprocess.check_output([agy_exe, "--version"], text=True).strip()

    fixtures = Path(args.fixtures).resolve()
    gt = json.loads((fixtures / "ground_truth.json").read_text(encoding="utf-8"))
    aer_bin = Path(args.aer4b).resolve()
    fastsh_bin = Path(args.fastsh).resolve()
    arms = [a.strip() for a in args.arms.split(",") if a.strip()]
    modes = [m.strip() for m in args.modes.split(",") if m.strip()]
    tasks = task_definitions(gt)
    if args.tasks.strip():
        wanted = {t.strip() for t in args.tasks.split(",") if t.strip()}
        tasks = [t for t in tasks if t["id"] in wanted]
        if not tasks:
            raise SystemExit(f"No matching tasks in {wanted}")

    # Counterbalanced randomized schedule across (mode, task, arm)
    schedule: list[tuple[str, dict[str, Any], str]] = []
    for mode in modes:
        for task in tasks:
            # In guided mode we run stock once too for paired comparison with identical prompt structure
            for arm in arms:
                schedule.append((mode, task, arm))
    rng = random.Random(args.seed)
    rng.shuffle(schedule)

    runs: list[dict[str, Any]] = []
    print(f"Running {len(schedule)} genuine isolated Antigravity sessions (model={args.model}, agy={agy_version})...", flush=True)
    for idx, (mode, task, arm) in enumerate(schedule, start=1):
        res = run_single_session(
            arm=arm,
            mode=mode,
            task=task,
            model=args.model,
            agy_exe=agy_exe,
            aer_bin=aer_bin,
            fastsh_bin=fastsh_bin,
            fixtures=fixtures,
            gt=gt,
            timeout_s=args.timeout,
        )
        runs.append(res)
        print(
            f"[{idx:02d}/{len(schedule):02d}] {mode:7s} | {task['id']:17s} | {arm:6s} | "
            f"pass={res['passed']} | wall={res['wall_seconds']:5.1f}s | "
            f"tools={res['tool_call_count']} (eng={res['engine_tool_call_count']}) | "
            f"tokens={res['usage']['total_tokens']}",
            flush=True,
        )

    aggregates: dict[str, Any] = {}
    for mode in modes:
        aggregates[mode] = {}
        for arm in arms:
            subset = [r for r in runs if r["mode"] == mode and r["arm"] == arm]
            aggregates[mode][arm] = summarize_group(subset)

    out_obj = {
        "schema_version": "aer.phase4b.real_antigravity_pilot.v1",
        "evidence_tag": "measured",
        "client": "Google Antigravity CLI (agy --no-server)",
        "client_version": agy_version,
        "model": args.model,
        "model_disclosure": (
            "Installed Antigravity CLI (agy) exposes Gemini and Claude models, not OpenAI Codex models. "
            "This experiment uses genuine Antigravity + claude-sonnet-5-5-low sessions rather than "
            "substituting separate Codex CLI and mislabeling it as Antigravity."
        ),
        "rtk_antigravity_status": "unsupported (RTK v1.4.0 ships as CLI wrapper/hook, not an Antigravity MCP server)",
        "seed": args.seed,
        "timeout_seconds": args.timeout,
        "subjects": {
            "aer_phase4b": {"binary": aer_bin.name, "sha256": sha256_file(aer_bin)},
            "fastsh_v2_0_3": {"binary": fastsh_bin.name, "sha256": sha256_file(fastsh_bin)},
        },
        "tasks": [{"id": t["id"], "category": t["category"]} for t in tasks],
        "aggregates": aggregates,
        "sessions": runs,
    }

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(out_obj, indent=2), encoding="utf-8")
    print(f"Wrote genuine Antigravity pilot results to {out_path}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
