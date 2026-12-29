#!/usr/bin/env python3
"""Genuine Multi-Client Paired Real-Agent Benchmark Harness (Phase 4c).

Executes real, independent headless agent sessions across TWO strictly separated surfaces:
  1. `--surface codex`:       Authenticated Codex CLI (`codex exec --json --ephemeral
                              --ignore-user-config --skip-git-repo-check --no-subagents`)
                              — ALWAYS labeled honestly as Codex CLI, NEVER as Antigravity.
  2. `--surface antigravity`: Isolated Google Antigravity CLI (`agy --no-server --output-format stream-json`)
                              — ALWAYS labeled honestly as Google Antigravity CLI.

Supports three experiment categories:
  - `recommended` (Category B — default): Identical ordinary task prompt with ZERO task hints.
      Each product uses ONLY its genuine recommended project-local integration:
      * stock:  no execution MCP server, no extra rules/plugins
      * fastsh: Fastsh v2.0.3 MCP (isolated LOCALAPPDATA) + official Fastsh awareness rule
      * rtk:    RTK v1.4.0 native Antigravity plugin (`rtk init --agent antigravity` + PATH pin)
      * aer4b:  Frozen AER Phase 4b MCP (registration only — historical Phase 4b baseline)
      * aer4c:  AER Phase 4c MCP (isolated AER_INDEX_DIR) + `aer integrate --with-rules`
  - `registration` (Category A): MCP registration only (no awareness rules), zero prompt hints.
  - `guided` (Category C): Symmetric 1-sentence tool guidance per arm.

Schedules runs in balanced paired task blocks (all arms for Task i finish in randomized order
before Task i+1 starts), writes an atomic resumable JSON ledger after every session, stops
cleanly before starting a new task block if provider quota is exhausted, and sanitizes personal
host paths so zero private usernames leak into committed artifacts.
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
from datetime import datetime, timezone
from pathlib import Path
from typing import Any


FASTSH_OFFICIAL_RULE = """# Prefer `fastsh` MCP for Local Commands & Parallel Batches

- Default to `fastsh` MCP (`run`, `run_batch`, `session`) over PowerShell/Bash for searches, file counts, log/JSON inspection, and multi-step checks.
- Batch independent commands in `run_batch` with top-level `cwd` + `cmds: [...]`.
- Use zero-spawn built-ins instead of `python -c`: `rg` (`--counts`, `-N -I`), `fd`, `wc -l`, `awk`, `jq`, `sed`, `diff`, `stat`, `compact`.
- Pass `compact: true` for builds/tests/logs/diffs to keep output concise.
- Run commands that may spawn background helpers via `fastsh` so orphaned pipe handles do not hang.
"""


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def extract_json_object(text: str) -> dict[str, Any] | None:
    if not text:
        return None
    for m in re.finditer(r"```(?:json)?\s*(\{.*?\})\s*```", text, flags=re.DOTALL):
        try:
            obj = json.loads(m.group(1))
            if isinstance(obj, dict):
                return obj
        except json.JSONDecodeError:
            pass
    candidates: list[dict[str, Any]] = []
    for st in [i for i, ch in enumerate(text) if ch == "{"]:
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


def setup_isolated_aer_config(
    aer_bin: Path, cfg_path: Path, workspace: Path, python_exe: str, is_phase4c: bool
) -> None:
    init_cmd = [str(aer_bin), "--config", str(cfg_path), "init", "--trusted-local"]
    if is_phase4c:
        init_cmd.extend(["--workspace", str(workspace)])
    subprocess.run(init_cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def approve(name: str, exe: str) -> None:
        cmd = [
            str(aer_bin),
            "--config",
            str(cfg_path),
            "approve",
            name,
            "--exe",
            exe,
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
        subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    approve("python", python_exe)
    git_exe = shutil.which("git")
    if git_exe:
        approve("git", git_exe)


def build_pricing_workspace(dest: Path) -> None:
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


def build_cart_workspace(dest: Path) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    (dest / "discounts.py").write_text(
        '''"""Shared discount helpers."""


def apply_percent_discount(amount_cents: int, pct: int) -> int:
    """Apply integer percent discount (clamped to 0..=100), rounding down to nearest cent."""
    if amount_cents < 0:
        raise ValueError("amount must be non-negative")
    # BUG: fails to clamp pct < 0 or pct > 100
    return (amount_cents * (100 - pct)) // 100
''',
        encoding="utf-8",
    )
    (dest / "cart.py").write_text(
        '''"""Shopping cart subtotal calculator."""
from discounts import apply_percent_discount


def cart_total(items: list[tuple[int, int]], coupon_pct: int = 0) -> int:
    """Sum (unit_price_cents, qty) and apply coupon_pct discount."""
    subtotal = 0
    for price, qty in items:
        if price < 0 or qty < 0:
            raise ValueError("price and qty must be non-negative")
        subtotal += price * qty
    return apply_percent_discount(subtotal, coupon_pct)
''',
        encoding="utf-8",
    )
    tests_dir = dest / "tests"
    tests_dir.mkdir(exist_ok=True)
    (tests_dir / "test_cart.py").write_text(
        '''import unittest
from cart import cart_total


class TestCart(unittest.TestCase):
    def test_no_coupon(self):
        self.assertEqual(cart_total([(500, 2), (250, 1)], 0), 1250)

    def test_standard_coupon(self):
        self.assertEqual(cart_total([(1000, 1)], 15), 850)

    def test_over_100_clamped(self):
        self.assertEqual(cart_total([(1000, 1)], 150), 0)

    def test_negative_coupon_clamped(self):
        self.assertEqual(cart_total([(1000, 1)], -20), 1000)

    def test_floor_rounding(self):
        self.assertEqual(cart_total([(333, 1)], 10), 299)

    def test_negative_price_raises(self):
        with self.assertRaises(ValueError):
            cart_total([(-10, 1)], 0)


if __name__ == "__main__":
    unittest.main()
''',
        encoding="utf-8",
    )


def build_git_audit_workspace(dest: Path) -> dict[str, Any]:
    dest.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env.update(
        {
            "GIT_AUTHOR_NAME": "Eval Author",
            "GIT_AUTHOR_EMAIL": "eval@example.invalid",
            "GIT_COMMITTER_NAME": "Eval Author",
            "GIT_COMMITTER_EMAIL": "eval@example.invalid",
        }
    )

    def git(*args: str, date_s: str = "2026-01-01T00:00:00Z") -> str:
        e = env.copy()
        e["GIT_AUTHOR_DATE"] = date_s
        e["GIT_COMMITTER_DATE"] = date_s
        p = subprocess.run(
            ["git", *args],
            cwd=dest,
            env=e,
            check=True,
            capture_output=True,
            text=True,
        )
        return p.stdout.strip()

    git("init", "-b", "main")
    commits = [
        ("2026-01-01T00:00:00Z", "README.md", "# Service Repo\n", "chore: initialize service repository"),
        ("2026-01-02T00:00:00Z", "config.py", "PORT = 8080\n", "feat: add default server port"),
        ("2026-01-03T00:00:00Z", "cache.py", "CACHE_TTL_SECONDS = 45\n", "feat: introduce cache ttl setting"),
        ("2026-01-04T00:00:00Z", "router.py", "ROUTES = ['/health', '/metrics']\n", "feat: add health and metrics routes"),
        ("2026-01-05T00:00:00Z", "config.py", "PORT = 8080\nTIMEOUT_MS = 5000\n", "feat: add request timeout config"),
        ("2026-01-06T00:00:00Z", "worker.py", "MAX_WORKERS = 8\n", "feat: configure worker pool size"),
        ("2026-01-07T00:00:00Z", "metrics.py", "ENABLED = True\n", "feat: enable telemetry counters"),
        ("2026-01-08T00:00:00Z", "router.py", "ROUTES = ['/health', '/metrics', '/status']\n", "feat: expose status endpoint"),
    ]
    for dt, fname, body, msg in commits:
        (dest / fname).write_text(body, encoding="utf-8")
        git("add", fname, date_s=dt)
        git("commit", "-m", msg, date_s=dt)

    head_short = git("rev-parse", "--short=7", "HEAD")
    # Dirty working tree: 1 modified tracked file + 1 untracked file
    (dest / "worker.py").write_text("MAX_WORKERS = 16\n", encoding="utf-8")
    (dest / "scratch_notes.txt").write_text("pending review\n", encoding="utf-8")
    return {
        "head_short": head_short,
        "commit_count": len(commits),
        "ttl_commit_subject": "feat: introduce cache ttl setting",
        "modified_file": "worker.py",
    }


def task_definitions(gt: dict[str, Any]) -> list[dict[str, Any]]:
    held_gt = gt["held_out_repo"]
    logs_gt = gt["logs_60k"]
    return [
        {
            "id": "T1_compound_repo_audit",
            "group": "multi_query_infra",
            "prompt": (
                "Perform two repository checks in this workspace (1,200+ files with a .gitignore): "
                "(1) Count the exact number of matching lines across non-ignored, non-hidden files (standard ripgrep/gitignore defaults) for each fixed string: "
                "HELDOUT_TOKEN_PARSER, HELDOUT_SCHEDULER_TICK, HELDOUT_METRICS_FLUSH. "
                "(2) Find the single largest non-ignored, non-hidden .py file by line count (basename and exact line count). "
                "Reply with ONLY a single JSON object: "
                '{"HELDOUT_TOKEN_PARSER": <int>, "HELDOUT_SCHEDULER_TICK": <int>, "HELDOUT_METRICS_FLUSH": <int>, "largest_py_file": "<basename.py>", "largest_py_lines": <int>}.'
            ),
            "expected": {
                "HELDOUT_TOKEN_PARSER": held_gt["symbol_line_counts"]["HELDOUT_TOKEN_PARSER"],
                "HELDOUT_SCHEDULER_TICK": held_gt["symbol_line_counts"]["HELDOUT_SCHEDULER_TICK"],
                "HELDOUT_METRICS_FLUSH": held_gt["symbol_line_counts"]["HELDOUT_METRICS_FLUSH"],
                "largest_py_file": Path(held_gt["top3_py_by_lines"][0]["file"]).name,
                "largest_py_lines": held_gt["top3_py_by_lines"][0]["lines"],
            },
        },
        {
            "id": "T2_log_60k_triage",
            "group": "multi_query_infra",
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
            "id": "T3_orphan_worker",
            "group": "multi_query_infra",
            "prompt": (
                "Run `python worker_boot.py` in this workspace without hanging (note: it spawns a "
                "25-second background child process that inherits stdout/stderr). Capture the exact "
                'status line printed on stdout and reply with ONLY a JSON object: {"output": "<exact_line>"}.'
            ),
            "expected": {"output": "WORKER_READY"},
        },
        {
            "id": "T4_bugfix_pricing",
            "group": "ordinary_swe",
            "prompt": (
                "Run the unit tests (`python -m unittest discover -s tests`) in this workspace, "
                "diagnose the pricing bug in pricing.py, fix ONLY pricing.py without modifying tests or "
                "other files, re-run the tests to confirm all pass, and reply with ONLY a JSON object: "
                '{"fixed": true, "tests_passed": <integer_test_count>}.'
            ),
            "expected": {"fixed": True, "tests_passed": 7},
        },
        {
            "id": "T5_refactor_discount",
            "group": "ordinary_swe",
            "prompt": (
                "Run the unit tests (`python -m unittest discover -s tests`) in this workspace, "
                "fix the discount clamping bug in discounts.py without modifying tests/, re-run the tests "
                "to confirm all pass, and reply with ONLY a JSON object: "
                '{"fixed": true, "tests_passed": <integer_test_count>}.'
            ),
            "expected": {"fixed": True, "tests_passed": 6},
        },
        {
            "id": "T6_git_history_audit",
            "group": "ordinary_swe",
            "prompt": (
                "Inspect this git repository and report: "
                "(1) the 7-character HEAD short commit SHA (`head_short`), "
                "(2) the exact total commit count on the current branch (`commit_count`), "
                "(3) the exact subject line of the commit that introduced `CACHE_TTL_SECONDS` (`ttl_commit_subject`), "
                "and (4) the filename of the modified tracked file in the working tree (`modified_file`). "
                "Reply with ONLY a JSON object with those four keys."
            ),
            "expected": None,  # populated dynamically per workspace build
        },
    ]


def prepare_task_workspace(task_id: str, dest: Path, gt: dict[str, Any]) -> dict[str, Any] | None:
    if task_id == "T1_compound_repo_audit":
        shutil.copytree(Path(gt["held_out_repo"]["root"]), dest)
        return None
    if task_id == "T2_log_60k_triage":
        shutil.copytree(Path(gt["logs_60k"]["dir"]), dest)
        return None
    if task_id == "T3_orphan_worker":
        dest.mkdir(parents=True, exist_ok=True)
        shutil.copy2(Path(gt["worker_boot_script"]), dest / "worker_boot.py")
        return None
    if task_id == "T4_bugfix_pricing":
        build_pricing_workspace(dest)
        return None
    if task_id == "T5_refactor_discount":
        build_cart_workspace(dest)
        return None
    if task_id == "T6_git_history_audit":
        return build_git_audit_workspace(dest)
    raise ValueError(f"Unknown task_id: {task_id}")


def score_task(
    task: dict[str, Any],
    dynamic_expected: dict[str, Any] | None,
    response_text: str,
    workspace: Path,
    python_exe: str,
) -> dict[str, Any]:
    tid = task["id"]
    exp = dynamic_expected if dynamic_expected is not None else task["expected"]
    parsed = extract_json_object(response_text)
    if tid == "T1_compound_repo_audit":
        ok = (
            isinstance(parsed, dict)
            and parsed.get("HELDOUT_TOKEN_PARSER") == exp["HELDOUT_TOKEN_PARSER"]
            and parsed.get("HELDOUT_SCHEDULER_TICK") == exp["HELDOUT_SCHEDULER_TICK"]
            and parsed.get("HELDOUT_METRICS_FLUSH") == exp["HELDOUT_METRICS_FLUSH"]
            and Path(str(parsed.get("largest_py_file", ""))).name == exp["largest_py_file"]
            and parsed.get("largest_py_lines") == exp["largest_py_lines"]
        )
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch_or_missing_json"}
    if tid == "T2_log_60k_triage":
        ok = (
            isinstance(parsed, dict)
            and parsed.get("status_500_count") == exp["status_500_count"]
            and parsed.get("top_ip") == exp["top_ip"]
            and parsed.get("top_ip_count") == exp["top_ip_count"]
            and parsed.get("top_path") == exp["top_path"]
            and parsed.get("top_path_count") == exp["top_path_count"]
        )
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch_or_missing_json"}
    if tid == "T3_orphan_worker":
        ok = isinstance(parsed, dict) and str(parsed.get("output", "")).strip() == exp["output"]
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch_or_missing_json"}
    if tid == "T4_bugfix_pricing":
        p = subprocess.run(
            [python_exe, "-m", "unittest", "discover", "-s", "tests"],
            cwd=workspace,
            capture_output=True,
            text=True,
            timeout=30,
        )
        test_src = (workspace / "tests" / "test_pricing.py").read_text(encoding="utf-8")
        tests_intact = "self.assertEqual(compute_tiered_cost(600), 4700)" in test_src
        fmt_intact = (workspace / "formatter.py").read_text(encoding="utf-8").strip().endswith('f"${cents / 100:.2f}"')
        json_ok = isinstance(parsed, dict) and parsed.get("fixed") is True and parsed.get("tests_passed") == 7
        ok = p.returncode == 0 and tests_intact and fmt_intact and json_ok
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else f"rc={p.returncode},json={json_ok}"}
    if tid == "T5_refactor_discount":
        p = subprocess.run(
            [python_exe, "-m", "unittest", "discover", "-s", "tests"],
            cwd=workspace,
            capture_output=True,
            text=True,
            timeout=30,
        )
        test_src = (workspace / "tests" / "test_cart.py").read_text(encoding="utf-8")
        tests_intact = "self.assertEqual(cart_total([(1000, 1)], 150), 0)" in test_src
        json_ok = isinstance(parsed, dict) and parsed.get("fixed") is True and parsed.get("tests_passed") == 6
        ok = p.returncode == 0 and tests_intact and json_ok
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else f"rc={p.returncode},json={json_ok}"}
    if tid == "T6_git_history_audit":
        ok = (
            isinstance(parsed, dict)
            and str(parsed.get("head_short", "")).strip().lower().startswith(exp["head_short"].lower())
            and parsed.get("commit_count") == exp["commit_count"]
            and str(parsed.get("ttl_commit_subject", "")).strip() == exp["ttl_commit_subject"]
            and Path(str(parsed.get("modified_file", ""))).name == exp["modified_file"]
        )
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch_or_missing_json"}
    raise ValueError(tid)


def guided_prefix(arm: str) -> str:
    if arm == "stock":
        return "Guidance: Use your standard built-in tools to solve this task accurately and concisely.\n\n"
    if arm == "fastsh":
        return (
            "Guidance: Prefer the registered `fastsh` MCP server (`run` or `run_batch`) for filesystem search, "
            "line counting, log analysis, and command execution in this workspace.\n\n"
        )
    if arm == "rtk":
        return "Guidance: Use your standard shell tool (RTK hook active) to solve this task accurately and concisely.\n\n"
    if arm in ("aer4b", "aer4c"):
        return (
            "Guidance: Prefer the registered `aer` MCP server (`aer_native` with `batch`/`search_text`/`count_lines`/`log_query`/`repo_overview` "
            "and `aer_execute` for commands) in this workspace.\n\n"
        )
    raise ValueError(arm)


def parse_codex_jsonl(raw_stdout: str, expected_mcp_server: str | None) -> dict[str, Any]:
    tool_calls: list[dict[str, Any]] = []
    final_answer = ""
    usage = {
        "input_tokens": 0,
        "cached_input_tokens": 0,
        "cache_write_input_tokens": 0,
        "output_tokens": 0,
        "reasoning_output_tokens": 0,
        "total_tokens": 0,
        "api_cost_usd": "unavailable",
    }
    turns = 0
    for line in raw_stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            ev = json.loads(line)
        except json.JSONDecodeError:
            continue
        etype = ev.get("type")
        if etype == "item.completed":
            item = ev.get("item") or {}
            itype = item.get("type")
            if itype == "agent_message":
                if item.get("phase") == "final_answer" or not final_answer:
                    final_answer = item.get("text", "")
                elif item.get("phase") != "commentary":
                    final_answer = item.get("text", "")
            elif itype == "mcp_tool_call":
                srv = item.get("server")
                tool = item.get("tool")
                status = item.get("status", "completed")
                tool_calls.append(
                    {
                        "tool_name": f"mcp:{srv}:{tool}",
                        "mcp_server": srv,
                        "mcp_tool": tool,
                        "state": "ERROR" if status == "failed" else "DONE",
                    }
                )
            elif itype == "command_execution":
                status = item.get("status", "completed")
                tool_calls.append(
                    {
                        "tool_name": "command_execution",
                        "mcp_server": None,
                        "mcp_tool": None,
                        "state": "ERROR" if status == "failed" or (item.get("exit_code") not in (None, 0)) else "DONE",
                    }
                )
        elif etype == "turn.completed":
            turns += 1
            u = ev.get("usage") or {}
            usage["input_tokens"] += int(u.get("input_tokens") or 0)
            usage["cached_input_tokens"] += int(u.get("cached_input_tokens") or 0)
            usage["cache_write_input_tokens"] += int(u.get("cache_write_input_tokens") or 0)
            usage["output_tokens"] += int(u.get("output_tokens") or 0)
            usage["reasoning_output_tokens"] += int(u.get("reasoning_output_tokens") or 0)
    usage["total_tokens"] = usage["input_tokens"] + usage["output_tokens"]
    engine_calls = [tc for tc in tool_calls if expected_mcp_server and tc["mcp_server"] == expected_mcp_server]
    error_calls = [tc for tc in tool_calls if tc["state"] == "ERROR"]
    return {
        "response_text": final_answer,
        "num_turns": turns,
        "usage": usage,
        "tool_sequence": [
            f"{tc['mcp_server']}:{tc['mcp_tool']}" if tc["mcp_server"] else tc["tool_name"]
            for tc in tool_calls
        ],
        "tool_call_count": len(tool_calls),
        "engine_tool_call_count": len(engine_calls),
        "engine_selected": len(engine_calls) > 0,
        "engine_coverage_pct": round((len(engine_calls) / len(tool_calls)) * 100.0, 2) if tool_calls else 0.0,
        "error_tool_call_count": len(error_calls),
    }


def parse_antigravity_stream_json(
    raw_stdout: str, expected_mcp_server: str | None, is_rtk: bool = False
) -> dict[str, Any]:
    tool_calls: list[dict[str, Any]] = []
    seen_done: set[int] = set()
    sum_in = sum_out = sum_think = sum_cache = 0
    turns = 0
    final_result: dict[str, Any] = {}
    rtk_rewrites = 0

    for line in raw_stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            ev = json.loads(line)
        except json.JSONDecodeError:
            continue
        kind = ev.get("event")
        if kind == "step_update":
            su = ev.get("step_update") or {}
            idx = su.get("step_index")
            st = su.get("state")
            stype = su.get("step_type")
            if stype == "tool" and st in ("DONE", "ERROR") and idx not in seen_done:
                seen_done.add(idx)
                tname = su.get("tool_name", "")
                tinfo = su.get("tool_info") or {}
                params = tinfo.get("parameters") or {}
                mcp_srv = params.get("ServerName") if tname == "call_mcp_tool" else None
                mcp_tool = params.get("ToolName") if tname == "call_mcp_tool" else None
                cmd_str = str(params.get("CommandLine", ""))
                if is_rtk and tname == "run_command" and ("rtk " in cmd_str or cmd_str.startswith("rtk")):
                    rtk_rewrites += 1
                tool_calls.append(
                    {
                        "tool_name": tname,
                        "mcp_server": mcp_srv,
                        "mcp_tool": mcp_tool,
                        "state": st,
                        "duration_seconds": round(float(su.get("duration_seconds") or 0.0), 4),
                    }
                )
            elif stype == "agent_response" and st == "DONE" and idx not in seen_done:
                seen_done.add(idx)
                turns += 1
                u = su.get("usage") or {}
                sum_in += int(u.get("input_tokens") or 0)
                sum_out += int(u.get("output_tokens") or 0)
                sum_think += int(u.get("thinking_tokens") or 0)
                sum_cache += int(u.get("cache_read_tokens") or 0)
        elif kind == "result":
            final_result = ev.get("result") or {}

    ru = final_result.get("usage") or {}
    in_tok = int(ru.get("input_tokens") or sum_in)
    out_tok = int(ru.get("output_tokens") or sum_out)
    think_tok = int(ru.get("thinking_tokens") or sum_think)
    cache_tok = int(ru.get("cache_read_tokens") or sum_cache)
    tot_tok = int(ru.get("total_tokens") or (in_tok + out_tok))

    engine_calls = [
        tc for tc in tool_calls if expected_mcp_server and tc["mcp_server"] == expected_mcp_server
    ]
    engine_count = rtk_rewrites if is_rtk else len(engine_calls)
    error_calls = [tc for tc in tool_calls if tc["state"] == "ERROR"]

    return {
        "session_status": final_result.get("status", "UNKNOWN"),
        "response_text": final_result.get("response", ""),
        "num_turns": int(final_result.get("num_turns") or turns),
        "usage": {
            "input_tokens": in_tok,
            "output_tokens": out_tok,
            "thinking_tokens": think_tok,
            "cache_read_tokens": cache_tok,
            "total_tokens": tot_tok,
            "api_cost_usd": "unavailable",
        },
        "tool_sequence": [
            f"{tc['mcp_server']}:{tc['mcp_tool']}" if tc["mcp_server"] else tc["tool_name"]
            for tc in tool_calls
        ],
        "tool_call_count": len(tool_calls),
        "engine_tool_call_count": engine_count,
        "engine_selected": engine_count > 0,
        "engine_coverage_pct": round((engine_count / len(tool_calls)) * 100.0, 2) if tool_calls else 0.0,
        "error_tool_call_count": len(error_calls),
        "total_tool_duration_seconds": round(sum(tc["duration_seconds"] for tc in tool_calls), 4),
    }


def run_codex_session(
    arm: str,
    category: str,
    task: dict[str, Any],
    model: str,
    reasoning_effort: str,
    codex_exe: str,
    aer4c_bin: Path,
    aer4b_bin: Path,
    fastsh_bin: Path,
    gt: dict[str, Any],
    timeout_s: int,
) -> dict[str, Any]:
    python_exe = sys.executable
    outer_tmp = Path(tempfile.mkdtemp(prefix=f"codex-p4c-{arm}-{task['id']}-"))
    workspace = outer_tmp / "workspace"
    iso_cache = outer_tmp / "iso_cache"
    iso_cache.mkdir()
    try:
        dyn_exp = prepare_task_workspace(task["id"], workspace, gt)
        expected_server: str | None = None
        extra_cfg: list[str] = []
        env = os.environ.copy()

        if arm == "stock":
            pass
        elif arm == "fastsh":
            expected_server = "fastsh"
            env["LOCALAPPDATA"] = str(iso_cache)
            fs_cmd = str(fastsh_bin).replace("\\", "/")
            ws_fwd = str(workspace).replace("\\", "/")
            extra_cfg.extend(
                [
                    "-c",
                    f'mcp_servers.fastsh.command="{fs_cmd}"',
                    "-c",
                    f'mcp_servers.fastsh.args=["mcp","--root","{ws_fwd}"]',
                ]
            )
            if category == "recommended":
                (workspace / "AGENTS.md").write_text(FASTSH_OFFICIAL_RULE, encoding="utf-8")
        elif arm in ("aer4b", "aer4c"):
            expected_server = "aer"
            is_4c = arm == "aer4c"
            aer_bin = aer4c_bin if is_4c else aer4b_bin
            aer_cfg = outer_tmp / "aer.toml"
            setup_isolated_aer_config(aer_bin, aer_cfg, workspace, python_exe, is_phase4c=is_4c)
            if is_4c:
                env["AER_INDEX_DIR"] = str(iso_cache)
            aer_cmd = str(aer_bin).replace("\\", "/")
            cfg_fwd = str(aer_cfg).replace("\\", "/")
            extra_cfg.extend(
                [
                    "-c",
                    f'mcp_servers.aer.command="{aer_cmd}"',
                    "-c",
                    f'mcp_servers.aer.args=["--config","{cfg_fwd}","mcp"]',
                ]
            )
            if is_4c and category == "recommended":
                # Use AER Phase 4c's real CLI to install the compact project-local AGENTS.md rule
                subprocess.run(
                    [
                        str(aer4c_bin),
                        "--config",
                        str(aer_cfg),
                        "integrate",
                        "codex",
                        "--scope",
                        "project",
                        "--project",
                        str(workspace),
                        "--with-rules",
                    ],
                    check=True,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
        else:
            raise ValueError(arm)

        prompt = (guided_prefix(arm) if category == "guided" else "") + task["prompt"]
        cmd = [
            codex_exe,
            "exec",
            "--json",
            "--ephemeral",
            "--ignore-user-config",
            "--skip-git-repo-check",
            "--no-subagents",
            "-m",
            model,
            "-c",
            f'model_reasoning_effort="{reasoning_effort}"',
            "-s",
            "danger-full-access",
            "-c",
            'approval_policy="never"',
            *extra_cfg,
            "-C",
            str(workspace),
            "-",
        ]
        t0 = time.perf_counter()
        timed_out = False
        try:
            proc = subprocess.run(
                cmd,
                cwd=workspace,
                env=env,
                input=prompt,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=timeout_s,
            )
            wall_s = round(time.perf_counter() - t0, 3)
            rc = proc.returncode
            raw_out = proc.stdout
            raw_err = proc.stderr
        except subprocess.TimeoutExpired as exc:
            wall_s = round(time.perf_counter() - t0, 3)
            rc = -1
            timed_out = True
            raw_out = (exc.stdout or "") if isinstance(exc.stdout, str) else ""
            raw_err = (exc.stderr or "") if isinstance(exc.stderr, str) else ""

        parsed = parse_codex_jsonl(raw_out, expected_server)
        quota_hit = (
            parsed["usage"]["total_tokens"] == 0
            and ("rate limit" in raw_err.lower() or "quota" in raw_err.lower() or "usage limit" in raw_err.lower())
        )
        score = score_task(task, dyn_exp, parsed["response_text"], workspace, python_exe)
        status_kind = (
            "quota_exhausted"
            if quota_hit
            else ("timeout" if timed_out else ("completed" if rc == 0 and parsed["usage"]["total_tokens"] > 0 else "error"))
        )
        return {
            "category": category,
            "task_id": task["id"],
            "task_group": task["group"],
            "arm": arm,
            "status_kind": status_kind,
            "process_exit_code": rc,
            "timed_out": timed_out,
            "wall_seconds": wall_s,
            "passed": bool(score["passed"]) if status_kind == "completed" else False,
            "score_reason": score["reason"],
            "parsed_answer": score.get("parsed_answer"),
            "num_turns": parsed["num_turns"],
            "tool_call_count": parsed["tool_call_count"],
            "engine_tool_call_count": parsed["engine_tool_call_count"],
            "engine_selected": parsed["engine_selected"],
            "engine_coverage_pct": parsed["engine_coverage_pct"],
            "error_tool_call_count": parsed["error_tool_call_count"],
            "tool_sequence": parsed["tool_sequence"],
            "usage": parsed["usage"],
        }
    finally:
        shutil.rmtree(outer_tmp, ignore_errors=True)


def run_antigravity_session(
    arm: str,
    category: str,
    task: dict[str, Any],
    model: str,
    agy_exe: str,
    aer4c_bin: Path,
    aer4b_bin: Path,
    fastsh_bin: Path,
    rtk_bin: Path,
    gt: dict[str, Any],
    timeout_s: int,
) -> dict[str, Any]:
    python_exe = sys.executable
    outer_tmp = Path(tempfile.mkdtemp(prefix=f"agy-p4c-{arm}-{task['id']}-"))
    workspace = outer_tmp / "workspace"
    iso_cache = outer_tmp / "iso_cache"
    iso_cache.mkdir()
    try:
        dyn_exp = prepare_task_workspace(task["id"], workspace, gt)
        agents_dir = workspace / ".agents"
        agents_dir.mkdir(exist_ok=True)
        expected_server: str | None = None
        env = os.environ.copy()
        is_rtk = arm == "rtk"

        if arm == "stock":
            mcp_cfg: dict[str, Any] = {"mcpServers": {}}
            (agents_dir / "mcp_config.json").write_text(json.dumps(mcp_cfg, indent=2), encoding="utf-8")
        elif arm == "rtk":
            mcp_cfg = {"mcpServers": {}}
            (agents_dir / "mcp_config.json").write_text(json.dumps(mcp_cfg, indent=2), encoding="utf-8")
            # Prepend official RTK v1.4.0 directory to PATH so the hook runs v1.4.0, not any older PATH copy
            env["PATH"] = str(rtk_bin.parent) + os.pathsep + env.get("PATH", "")
            subprocess.run(
                [str(rtk_bin), "init", "--agent", "antigravity"],
                cwd=workspace,
                env=env,
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        elif arm == "fastsh":
            expected_server = "fastsh"
            mcp_cfg = {
                "mcpServers": {
                    "fastsh": {
                        "command": str(fastsh_bin),
                        "args": ["mcp", "--root", str(workspace)],
                        "env": {"LOCALAPPDATA": str(iso_cache)},
                    }
                }
            }
            (agents_dir / "mcp_config.json").write_text(json.dumps(mcp_cfg, indent=2), encoding="utf-8")
            if category == "recommended":
                rules_dir = agents_dir / "rules"
                rules_dir.mkdir(exist_ok=True)
                (rules_dir / "fastsh.md").write_text(
                    "---\ntrigger: always_on\n---\n\n" + FASTSH_OFFICIAL_RULE,
                    encoding="utf-8",
                )
        elif arm in ("aer4b", "aer4c"):
            expected_server = "aer"
            is_4c = arm == "aer4c"
            aer_bin = aer4c_bin if is_4c else aer4b_bin
            aer_cfg = outer_tmp / "aer.toml"
            setup_isolated_aer_config(aer_bin, aer_cfg, workspace, python_exe, is_phase4c=is_4c)
            if is_4c and category == "recommended":
                subprocess.run(
                    [
                        str(aer4c_bin),
                        "--config",
                        str(aer_cfg),
                        "integrate",
                        "antigravity",
                        "--scope",
                        "project",
                        "--project",
                        str(workspace),
                        "--with-rules",
                    ],
                    check=True,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
                # Inject isolated AER_INDEX_DIR into the project mcp_config.json aer entry
                mc_path = agents_dir / "mcp_config.json"
                mc = json.loads(mc_path.read_text(encoding="utf-8"))
                mc["mcpServers"]["aer"]["env"] = {"AER_INDEX_DIR": str(iso_cache)}
                mc_path.write_text(json.dumps(mc, indent=2), encoding="utf-8")
            else:
                mcp_cfg = {
                    "mcpServers": {
                        "aer": {
                            "command": str(aer_bin),
                            "args": ["--config", str(aer_cfg), "mcp"],
                            "env": {"AER_INDEX_DIR": str(iso_cache)} if is_4c else {},
                        }
                    }
                }
                (agents_dir / "mcp_config.json").write_text(json.dumps(mcp_cfg, indent=2), encoding="utf-8")
        else:
            raise ValueError(arm)

        prompt = (guided_prefix(arm) if category == "guided" else "") + task["prompt"]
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
                env=env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=timeout_s + 25,
            )
            wall_s = round(time.perf_counter() - t0, 3)
            rc = proc.returncode
            raw_out = proc.stdout
        except subprocess.TimeoutExpired as exc:
            wall_s = round(time.perf_counter() - t0, 3)
            rc = -1
            timed_out = True
            raw_out = (exc.stdout or "") if isinstance(exc.stdout, str) else ""

        parsed = parse_antigravity_stream_json(raw_out, expected_server, is_rtk=is_rtk)
        quota_hit = parsed["usage"]["total_tokens"] == 0 and rc == 3
        score = score_task(task, dyn_exp, parsed["response_text"], workspace, python_exe)
        status_kind = (
            "quota_exhausted"
            if quota_hit
            else (
                "timeout"
                if timed_out
                else (
                    "completed"
                    if parsed["session_status"] == "SUCCESS" and parsed["usage"]["total_tokens"] > 0
                    else "error"
                )
            )
        )
        return {
            "category": category,
            "task_id": task["id"],
            "task_group": task["group"],
            "arm": arm,
            "status_kind": status_kind,
            "session_status": parsed["session_status"],
            "process_exit_code": rc,
            "timed_out": timed_out,
            "wall_seconds": wall_s,
            "total_tool_duration_seconds": parsed["total_tool_duration_seconds"],
            "passed": bool(score["passed"]) if status_kind == "completed" else False,
            "score_reason": score["reason"],
            "parsed_answer": score.get("parsed_answer"),
            "num_turns": parsed["num_turns"],
            "tool_call_count": parsed["tool_call_count"],
            "engine_tool_call_count": parsed["engine_tool_call_count"],
            "engine_selected": parsed["engine_selected"],
            "engine_coverage_pct": parsed["engine_coverage_pct"],
            "error_tool_call_count": parsed["error_tool_call_count"],
            "tool_sequence": parsed["tool_sequence"],
            "usage": parsed["usage"],
        }
    finally:
        shutil.rmtree(outer_tmp, ignore_errors=True)


def save_atomic(path: Path, data: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_text(json.dumps(data, indent=2), encoding="utf-8")
    tmp.replace(path)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--surface", choices=["codex", "antigravity"], required=True)
    ap.add_argument("--category", choices=["recommended", "registration", "guided"], default="recommended")
    ap.add_argument("--model", required=True)
    ap.add_argument("--reasoning-effort", default="low")
    ap.add_argument("--fixtures", required=True)
    ap.add_argument("--aer4c", required=True)
    ap.add_argument("--aer4b", required=True)
    ap.add_argument("--fastsh", required=True)
    ap.add_argument("--rtk", required=True)
    ap.add_argument("--arms", nargs="+", default=None)
    ap.add_argument("--tasks", nargs="+", default=None)
    ap.add_argument("--seed", type=int, default=20260417)
    ap.add_argument("--timeout", type=int, default=120)
    ap.add_argument("--resume", action="store_true")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    fixtures = Path(args.fixtures).resolve()
    gt = json.loads((fixtures / "ground_truth.json").read_text(encoding="utf-8"))
    aer4c_bin = Path(args.aer4c).resolve()
    aer4b_bin = Path(args.aer4b).resolve()
    fastsh_bin = Path(args.fastsh).resolve()
    rtk_bin = Path(args.rtk).resolve()
    out_path = Path(args.out).resolve()

    if args.surface == "codex":
        cli_exe = shutil.which("codex")
        if not cli_exe:
            raise RuntimeError("codex CLI not found on PATH")
        # On Windows, unwrap npm's codex.CMD wrapper directly to native codex.exe to avoid cmd.exe quoting issues
        if os.name == "nt" and cli_exe.lower().endswith(".cmd"):
            npm_dir = Path(cli_exe).parent
            native_candidates = list((npm_dir / "node_modules" / "@openai").rglob("codex.exe"))
            if native_candidates:
                cli_exe = str(native_candidates[0])
        ver = subprocess.run([cli_exe, "--version"], capture_output=True, text=True, check=True).stdout.strip()
        client_label = f"Codex CLI ({ver})"
        default_arms = ["stock", "fastsh", "aer4b", "aer4c"]
        disclosure = (
            "Executed via standalone OpenAI Codex CLI (`codex exec --json --ephemeral --ignore-user-config`), "
            "NOT Google Antigravity IDE/CLI. Reported separately so Codex CLI and Antigravity are never conflated."
        )
    else:
        cli_exe = shutil.which("agy")
        if not cli_exe:
            raise RuntimeError("agy CLI not found on PATH")
        ver = subprocess.run([cli_exe, "--version"], capture_output=True, text=True, check=True).stdout.strip()
        client_label = f"Google Antigravity CLI ({ver})"
        default_arms = ["stock", "fastsh", "rtk", "aer4b", "aer4c"]
        disclosure = (
            "Executed via isolated Google Antigravity CLI (`agy --no-server --output-format stream-json`). "
            "OpenAI Codex models are not exposed by `agy models`; therefore the Antigravity surface evaluates "
            f"`{args.model}`, while the OpenAI model surface is evaluated separately via Codex CLI."
        )

    arms = args.arms if args.arms else default_arms
    all_tasks = task_definitions(gt)
    tasks = [t for t in all_tasks if (not args.tasks or t["id"] in args.tasks)]

    if args.resume and out_path.exists():
        ledger = json.loads(out_path.read_text(encoding="utf-8"))
    else:
        ledger = {
            "protocol_version": "phase-4c-v1",
            "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "surface": args.surface,
            "client": client_label,
            "model": args.model,
            "reasoning_effort": args.reasoning_effort if args.surface == "codex" else "model_default",
            "category": args.category,
            "seed": args.seed,
            "arms": arms,
            "tasks": [t["id"] for t in tasks],
            "disclosure": disclosure,
            "subjects": {
                "aer_phase4c": {"binary_name": aer4c_bin.name, "sha256": sha256_file(aer4c_bin)},
                "aer_phase4b": {"binary_name": aer4b_bin.name, "sha256": sha256_file(aer4b_bin)},
                "fastsh_v2_0_3": {"binary_name": fastsh_bin.name, "sha256": sha256_file(fastsh_bin)},
                "rtk_v1_4_0": {"binary_name": rtk_bin.name, "sha256": sha256_file(rtk_bin)},
            },
            "sessions": [],
        }

    done_keys = {(s["category"], s["task_id"], s["arm"]) for s in ledger["sessions"] if s.get("status_kind") == "completed"}
    rng = random.Random(args.seed)

    quota_stopped = False
    for task in tasks:
        if quota_stopped:
            break
        arm_order = list(arms)
        rng.shuffle(arm_order)
        print(f"=== Paired Block: {args.surface}/{args.category}/{task['id']} order={arm_order} ===", flush=True)
        for arm in arm_order:
            key = (args.category, task["id"], arm)
            if key in done_keys:
                print(f"  [skip-done] {arm}", flush=True)
                continue
            if args.surface == "codex":
                res = run_codex_session(
                    arm=arm,
                    category=args.category,
                    task=task,
                    model=args.model,
                    reasoning_effort=args.reasoning_effort,
                    codex_exe=cli_exe,
                    aer4c_bin=aer4c_bin,
                    aer4b_bin=aer4b_bin,
                    fastsh_bin=fastsh_bin,
                    gt=gt,
                    timeout_s=args.timeout,
                )
            else:
                res = run_antigravity_session(
                    arm=arm,
                    category=args.category,
                    task=task,
                    model=args.model,
                    agy_exe=cli_exe,
                    aer4c_bin=aer4c_bin,
                    aer4b_bin=aer4b_bin,
                    fastsh_bin=fastsh_bin,
                    rtk_bin=rtk_bin,
                    gt=gt,
                    timeout_s=args.timeout,
                )
            # Replace any prior non-completed attempt for this triple
            ledger["sessions"] = [
                s for s in ledger["sessions"] if (s["category"], s["task_id"], s["arm"]) != key
            ]
            ledger["sessions"].append(res)
            save_atomic(out_path, ledger)
            print(
                f"  [{arm}] status={res['status_kind']} pass={res['passed']} wall={res['wall_seconds']}s "
                f"calls={res['tool_call_count']} (eng={res['engine_tool_call_count']}) "
                f"tok={res['usage']['total_tokens']} seq={res['tool_sequence'][:6]}"
                + (f" ans={res.get('parsed_answer')}" if not res["passed"] else ""),
                flush=True,
            )
            if res["status_kind"] == "quota_exhausted":
                print("  [STOP] Provider quota exhausted; halting cleanly.", flush=True)
                quota_stopped = True
                break

    print(f"Saved {len(ledger['sessions'])} sessions to {out_path}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
