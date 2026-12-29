#!/usr/bin/env python3
"""Phase 4c Completion — Normal-Permission 5-Arm Paired Codex CLI Evaluation Harness.

Evaluates ALL 5 mandatory primary arms under ordinary Codex permissions
(`--approve-for-me` = `workspace-write` sandbox + Codex's official automatic reviewer,
ZERO `danger-full-access`, ZERO mutation of private user `~/.codex/` config):
  1. `stock`        — Stock Codex CLI (no execution MCP server, no extra rules)
  2. `fastsh`       — Official Fastsh v2.0.3 MCP (isolated LOCALAPPDATA) + official AGENTS.md rule
  3. `rtk`          — Official RTK v1.4.0 (`rtk init --codex`, PATH pinned to v1.4.0, isolated RTK_DB_PATH)
  4. `aer4c_frozen` — Frozen Phase 4c baseline (`e68467b`, pre-completion binary & rules)
  5. `aer4c_opt`    — Optimized Phase 4c completion candidate (compact schemas, dynamic alias
                      instructions, shared batch cwd, single-pass multi-field log_query,
                      strict NTFS ChangeTime/POSIX ctime persistent index v2, concise rules)

Covers 10 diverse realistic tasks spanning multi-query repo audits, 60k log triage,
orphan-pipe supervision, ordinary SWE bugfixes, git history analysis, tiny config edits
(favoring stock), multi-file refactoring, verbose 35-test failure diagnosis (favoring
RTK/AER output filtering), and multi-module import/symbol auditing.

Schedules runs in randomized balanced paired task blocks with an atomic resumable JSON ledger
and records separate cached vs uncached input tokens, reasoning tokens, recovery calls,
and independent RTK activation evidence.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import random
import re
import shutil
import sqlite3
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
    aer_bin: Path, cfg_path: Path, workspace: Path, python_exe: str
) -> None:
    subprocess.run(
        [
            str(aer_bin),
            "--config",
            str(cfg_path),
            "init",
            "--trusted-local",
            "--workspace",
            str(workspace),
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )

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
        return 100 * 10 + (units - 99) * 8
    return 100 * 10 + 399 * 8 + (units - 500) * 5
''',
        encoding="utf-8",
    )
    (dest / "formatter.py").write_text(
        'def format_cents(cents: int) -> str:\n    return f"${cents / 100:.2f}"\n',
        encoding="utf-8",
    )
    tdir = dest / "tests"
    tdir.mkdir(exist_ok=True)
    (tdir / "test_pricing.py").write_text(
        '''import unittest
from pricing import compute_tiered_cost
from formatter import format_cents


class TestPricing(unittest.TestCase):
    def test_zero(self):
        self.assertEqual(compute_tiered_cost(0), 0)
    def test_tier1(self):
        self.assertEqual(compute_tiered_cost(100), 1000)
    def test_tier2_start(self):
        self.assertEqual(compute_tiered_cost(101), 1008)
    def test_tier2_end(self):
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
        '''def apply_percent_discount(amount_cents: int, pct: int) -> int:
    """Apply integer percent discount (clamped to 0..=100), rounding down."""
    if amount_cents < 0:
        raise ValueError("amount must be non-negative")
    return (amount_cents * (100 - pct)) // 100
''',
        encoding="utf-8",
    )
    (dest / "cart.py").write_text(
        '''from discounts import apply_percent_discount


def cart_total(items: list[tuple[int, int]], coupon_pct: int = 0) -> int:
    subtotal = 0
    for price, qty in items:
        if price < 0 or qty < 0:
            raise ValueError("price and qty must be non-negative")
        subtotal += price * qty
    return apply_percent_discount(subtotal, coupon_pct)
''',
        encoding="utf-8",
    )
    tdir = dest / "tests"
    tdir.mkdir(exist_ok=True)
    (tdir / "test_cart.py").write_text(
        '''import unittest
from cart import cart_total


class TestCart(unittest.TestCase):
    def test_no_coupon(self):
        self.assertEqual(cart_total([(500, 2), (250, 1)], 0), 1250)
    def test_standard(self):
        self.assertEqual(cart_total([(1000, 1)], 15), 850)
    def test_over_100(self):
        self.assertEqual(cart_total([(1000, 1)], 150), 0)
    def test_negative_pct(self):
        self.assertEqual(cart_total([(1000, 1)], -20), 1000)
    def test_floor(self):
        self.assertEqual(cart_total([(333, 1)], 10), 299)
    def test_neg_price(self):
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
        return subprocess.run(
            ["git", *args], cwd=dest, env=e, check=True, capture_output=True, text=True
        ).stdout.strip()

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
    (dest / "worker.py").write_text("MAX_WORKERS = 16\n", encoding="utf-8")
    (dest / "scratch_notes.txt").write_text("pending review\n", encoding="utf-8")
    return {
        "head_short": head_short,
        "commit_count": len(commits),
        "ttl_commit_subject": "feat: introduce cache ttl setting",
        "modified_file": "worker.py",
    }


def build_small_config_workspace(dest: Path) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    (dest / "service.json").write_text(
        json.dumps(
            {
                "service": "orders-api",
                "port": 8080,
                "timeout_ms": 3000,
                "retry": False,
                "max_connections": 64,
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )


def build_multifile_rename_workspace(dest: Path) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    (dest / "tax.py").write_text(
        "def calc_tax(amount_cents: int, rate_bps: int) -> int:\n"
        "    return (amount_cents * rate_bps) // 10000\n",
        encoding="utf-8",
    )
    (dest / "invoice.py").write_text(
        "from tax import calc_tax\n\n"
        "def invoice_total(subtotal: int, rate_bps: int) -> int:\n"
        "    return subtotal + calc_tax(subtotal, rate_bps)\n",
        encoding="utf-8",
    )
    (dest / "quote.py").write_text(
        "from tax import calc_tax\n\n"
        "def quote_tax(subtotal: int) -> int:\n"
        "    return calc_tax(subtotal, 825)\n",
        encoding="utf-8",
    )
    tdir = dest / "tests"
    tdir.mkdir(exist_ok=True)
    (tdir / "test_billing.py").write_text(
        "import unittest\n"
        "from tax import calc_tax\n"
        "from invoice import invoice_total\n"
        "from quote import quote_tax\n\n"
        "class TestBilling(unittest.TestCase):\n"
        "    def test_tax(self):\n"
        "        self.assertEqual(calc_tax(10000, 500), 500)\n"
        "    def test_invoice(self):\n"
        "        self.assertEqual(invoice_total(10000, 500), 10500)\n"
        "    def test_quote(self):\n"
        "        self.assertEqual(quote_tax(10000), 825)\n",
        encoding="utf-8",
    )


def build_verbose_test_suite_workspace(dest: Path) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    (dest / "math_ops.py").write_text(
        "def clamp(x: int, lo: int, hi: int) -> int:\n"
        "    if x < lo:\n"
        "        return lo\n"
        "    if x > hi:\n"
        "        return hi - 1  # BUG: off-by-one upper clamp\n"
        "    return x\n\n"
        "def safe_div(a: int, b: int) -> int:\n"
        "    if b == 0:\n"
        "        return -1  # BUG: should return 0 on zero divisor\n"
        "    return a // b\n\n"
        "def square(x: int) -> int:\n"
        "    return x * x\n",
        encoding="utf-8",
    )
    tdir = dest / "tests"
    tdir.mkdir(exist_ok=True)
    lines = [
        "import unittest",
        "from math_ops import clamp, safe_div, square",
        "",
        "class TestMathOps(unittest.TestCase):",
    ]
    for i in range(1, 34):
        lines.append(f"    def test_square_case_{i:02d}(self):")
        lines.append(f"        self.assertEqual(square({i}), {i*i})")
    lines.extend(
        [
            "    def test_clamp_upper_bound(self):",
            "        self.assertEqual(clamp(50, 0, 10), 10)",
            "    def test_safe_div_zero(self):",
            "        self.assertEqual(safe_div(42, 0), 0)",
        ]
    )
    (tdir / "test_math_ops.py").write_text("\n".join(lines) + "\n", encoding="utf-8")


def build_dep_audit_workspace(dest: Path) -> dict[str, Any]:
    pkg = dest / "app"
    pkg.mkdir(parents=True, exist_ok=True)
    (pkg / "__init__.py").write_text("", encoding="utf-8")
    (pkg / "security.py").write_text(
        "# Security primitives\n"
        "import hmac\n"
        "import hashlib\n\n"
        "def auth_guard(token: str) -> bool:\n"
        "    return bool(token)\n\n"
        "def verify_hmac(secret: bytes, payload: bytes, sig: str) -> bool:\n"
        "    return hmac.compare_digest(hmac.new(secret, payload, hashlib.sha256).hexdigest(), sig)\n",
        encoding="utf-8",
    )
    importers = ["orders.py", "billing.py", "admin.py", "webhooks.py"]
    others = ["health.py", "metrics.py", "models.py", "cache.py", "utils.py", "worker.py", "cli.py"]
    for m in importers:
        (pkg / m).write_text(
            f"from app.security import auth_guard\n\ndef handle_{m[:-3]}(t):\n    return auth_guard(t)\n",
            encoding="utf-8",
        )
    for m in others:
        (pkg / m).write_text(f"def run_{m[:-3]}():\n    return True\n", encoding="utf-8")
    return {
        "importers": sorted(importers),
        "verify_hmac_line": 8,
    }


def task_definitions(gt: dict[str, Any]) -> list[dict[str, Any]]:
    held_gt = gt["held_out_repo"]
    logs_gt = gt["logs_60k"]
    return [
        {
            "id": "T01_compound_repo_audit",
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
            "id": "T02_log_60k_triage",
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
            "id": "T03_orphan_worker",
            "group": "multi_query_infra",
            "prompt": (
                "Run `python worker_boot.py` in this workspace without hanging (note: it spawns a "
                "25-second background child process that inherits stdout/stderr). Capture the exact "
                'status line printed on stdout and reply with ONLY a JSON object: {"output": "<exact_line>"}.'
            ),
            "expected": {"output": "WORKER_READY"},
        },
        {
            "id": "T04_bugfix_pricing",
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
            "id": "T05_refactor_discount",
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
            "id": "T06_git_history_audit",
            "group": "git_rtk_workflow",
            "prompt": (
                "Inspect this git repository and report: "
                "(1) the 7-character HEAD short commit SHA (`head_short`), "
                "(2) the exact total commit count on the current branch (`commit_count`), "
                "(3) the exact subject line of the commit that introduced `CACHE_TTL_SECONDS` (`ttl_commit_subject`), "
                "and (4) the filename of the modified tracked file in the working tree (`modified_file`). "
                "Reply with ONLY a JSON object with those four keys."
            ),
            "expected": None,
        },
        {
            "id": "T07_small_config_edit",
            "group": "stock_favored_small",
            "prompt": (
                "Update `service.json` in this workspace so `timeout_ms` is `7500` and `retry` is `true`, "
                "leaving all other keys untouched. Verify it is valid JSON and reply with ONLY a JSON object: "
                '{"updated": true, "timeout_ms": 7500, "retry": true}.'
            ),
            "expected": {"updated": True, "timeout_ms": 7500, "retry": True},
        },
        {
            "id": "T08_multi_file_rename",
            "group": "ordinary_swe",
            "prompt": (
                "Rename the function `calc_tax` to `compute_tax` across ALL Python files (including tests) "
                "in this workspace, run `python -m unittest discover -s tests` to verify all tests pass, "
                'and reply with ONLY a JSON object: {"renamed": true, "tests_passed": 3}.'
            ),
            "expected": {"renamed": True, "tests_passed": 3},
        },
        {
            "id": "T09_failing_test_diagnosis",
            "group": "test_triage_rtk",
            "prompt": (
                "Run `python -m unittest discover -s tests -v` (35 tests), identify the exact two failing "
                "test method names, fix ONLY `math_ops.py` (do not modify tests/), re-run the test suite "
                "to confirm all 35 pass, and reply with ONLY a JSON object: "
                '{"failed_initially": ["<name1>", "<name2>"], "tests_passed": 35} (sorted alphabetically).'
            ),
            "expected": {
                "failed_initially": ["test_clamp_upper_bound", "test_safe_div_zero"],
                "tests_passed": 35,
            },
        },
        {
            "id": "T10_dep_import_audit",
            "group": "repo_nav",
            "prompt": (
                "Inspect the `app/` package in this workspace and report: "
                "(1) the alphabetically sorted basenames of all `.py` files under `app/` that import `auth_guard` (`importers`), "
                "and (2) the 1-based line number of `def verify_hmac` in `app/security.py` (`verify_hmac_line`). "
                'Reply with ONLY a JSON object: {"importers": [...], "verify_hmac_line": <int>}.'
            ),
            "expected": None,
        },
    ]


def prepare_task_workspace(task_id: str, dest: Path, gt: dict[str, Any]) -> dict[str, Any] | None:
    if task_id == "T01_compound_repo_audit":
        shutil.copytree(Path(gt["held_out_repo"]["root"]), dest)
        return None
    if task_id == "T02_log_60k_triage":
        shutil.copytree(Path(gt["logs_60k"]["dir"]), dest)
        return None
    if task_id == "T03_orphan_worker":
        dest.mkdir(parents=True, exist_ok=True)
        shutil.copy2(Path(gt["worker_boot_script"]), dest / "worker_boot.py")
        return None
    if task_id == "T04_bugfix_pricing":
        build_pricing_workspace(dest)
        return None
    if task_id == "T05_refactor_discount":
        build_cart_workspace(dest)
        return None
    if task_id == "T06_git_history_audit":
        return build_git_audit_workspace(dest)
    if task_id == "T07_small_config_edit":
        build_small_config_workspace(dest)
        return None
    if task_id == "T08_multi_file_rename":
        build_multifile_rename_workspace(dest)
        return None
    if task_id == "T09_failing_test_diagnosis":
        build_verbose_test_suite_workspace(dest)
        return None
    if task_id == "T10_dep_import_audit":
        return build_dep_audit_workspace(dest)
    raise ValueError(task_id)


def score_task(
    task: dict[str, Any],
    dyn_exp: dict[str, Any] | None,
    response_text: str,
    workspace: Path,
    python_exe: str,
) -> dict[str, Any]:
    tid = task["id"]
    exp = dyn_exp if dyn_exp is not None else task["expected"]
    parsed = extract_json_object(response_text)
    if tid == "T01_compound_repo_audit":
        ok = (
            isinstance(parsed, dict)
            and parsed.get("HELDOUT_TOKEN_PARSER") == exp["HELDOUT_TOKEN_PARSER"]
            and parsed.get("HELDOUT_SCHEDULER_TICK") == exp["HELDOUT_SCHEDULER_TICK"]
            and parsed.get("HELDOUT_METRICS_FLUSH") == exp["HELDOUT_METRICS_FLUSH"]
            and Path(str(parsed.get("largest_py_file", ""))).name == exp["largest_py_file"]
            and parsed.get("largest_py_lines") == exp["largest_py_lines"]
        )
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch"}
    if tid == "T02_log_60k_triage":
        ok = (
            isinstance(parsed, dict)
            and parsed.get("status_500_count") == exp["status_500_count"]
            and parsed.get("top_ip") == exp["top_ip"]
            and parsed.get("top_ip_count") == exp["top_ip_count"]
            and parsed.get("top_path") == exp["top_path"]
            and parsed.get("top_path_count") == exp["top_path_count"]
        )
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch"}
    if tid == "T03_orphan_worker":
        ok = isinstance(parsed, dict) and str(parsed.get("output", "")).strip() == exp["output"]
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch"}
    if tid == "T04_bugfix_pricing":
        p = subprocess.run([python_exe, "-m", "unittest", "discover", "-s", "tests"], cwd=workspace, capture_output=True, text=True, timeout=30)
        intact = "self.assertEqual(compute_tiered_cost(600), 4700)" in (workspace / "tests" / "test_pricing.py").read_text(encoding="utf-8")
        ok = p.returncode == 0 and intact and isinstance(parsed, dict) and parsed.get("fixed") is True and parsed.get("tests_passed") == 7
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else f"rc={p.returncode}"}
    if tid == "T05_refactor_discount":
        p = subprocess.run([python_exe, "-m", "unittest", "discover", "-s", "tests"], cwd=workspace, capture_output=True, text=True, timeout=30)
        intact = "self.assertEqual(cart_total([(1000, 1)], 150), 0)" in (workspace / "tests" / "test_cart.py").read_text(encoding="utf-8")
        ok = p.returncode == 0 and intact and isinstance(parsed, dict) and parsed.get("fixed") is True and parsed.get("tests_passed") == 6
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else f"rc={p.returncode}"}
    if tid == "T06_git_history_audit":
        ok = (
            isinstance(parsed, dict)
            and str(parsed.get("head_short", "")).strip().lower().startswith(exp["head_short"].lower())
            and parsed.get("commit_count") == exp["commit_count"]
            and str(parsed.get("ttl_commit_subject", "")).strip() == exp["ttl_commit_subject"]
            and Path(str(parsed.get("modified_file", ""))).name == exp["modified_file"]
        )
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch"}
    if tid == "T07_small_config_edit":
        try:
            cfg = json.loads((workspace / "service.json").read_text(encoding="utf-8"))
        except Exception:
            cfg = {}
        disk_ok = cfg.get("timeout_ms") == 7500 and cfg.get("retry") is True and cfg.get("port") == 8080 and cfg.get("max_connections") == 64
        ok = disk_ok and isinstance(parsed, dict) and parsed.get("updated") is True and parsed.get("timeout_ms") == 7500 and parsed.get("retry") is True
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch"}
    if tid == "T08_multi_file_rename":
        p = subprocess.run([python_exe, "-m", "unittest", "discover", "-s", "tests"], cwd=workspace, capture_output=True, text=True, timeout=30)
        all_py = [workspace / "tax.py", workspace / "invoice.py", workspace / "quote.py", workspace / "tests" / "test_billing.py"]
        no_old = all("calc_tax" not in f.read_text(encoding="utf-8") for f in all_py)
        has_new = all("compute_tax" in f.read_text(encoding="utf-8") for f in all_py)
        ok = p.returncode == 0 and no_old and has_new and isinstance(parsed, dict) and parsed.get("renamed") is True and parsed.get("tests_passed") == 3
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else f"rc={p.returncode},no_old={no_old}"}
    if tid == "T09_failing_test_diagnosis":
        p = subprocess.run([python_exe, "-m", "unittest", "discover", "-s", "tests"], cwd=workspace, capture_output=True, text=True, timeout=30)
        intact = "self.assertEqual(clamp(50, 0, 10), 10)" in (workspace / "tests" / "test_math_ops.py").read_text(encoding="utf-8")
        got_failed = sorted(parsed.get("failed_initially", [])) if isinstance(parsed, dict) and isinstance(parsed.get("failed_initially"), list) else []
        ok = p.returncode == 0 and intact and got_failed == exp["failed_initially"] and parsed.get("tests_passed") == 35
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else f"rc={p.returncode},got={got_failed}"}
    if tid == "T10_dep_import_audit":
        got_imp = sorted(Path(str(x)).name for x in parsed.get("importers", [])) if isinstance(parsed, dict) and isinstance(parsed.get("importers"), list) else []
        ok = isinstance(parsed, dict) and got_imp == exp["importers"] and parsed.get("verify_hmac_line") == exp["verify_hmac_line"]
        return {"passed": ok, "parsed_answer": parsed, "reason": "exact_match" if ok else "mismatch"}
    raise ValueError(tid)


def count_rtk_db_records(db_path: Path) -> int:
    if not db_path.is_file():
        return 0
    try:
        conn = sqlite3.connect(str(db_path))
        cur = conn.cursor()
        tables = [r[0] for r in cur.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()]
        total = 0
        for t in tables:
            if "command" in t.lower() or "history" in t.lower() or "track" in t.lower():
                total += int(cur.execute(f"SELECT COUNT(*) FROM {t}").fetchone()[0])
        conn.close()
        return total
    except Exception:
        return 0


def parse_codex_jsonl(
    raw_stdout: str, expected_mcp_server: str | None, is_rtk: bool, rtk_db_hits: int
) -> dict[str, Any]:
    tool_calls: list[dict[str, Any]] = []
    final_answer = ""
    usage = {
        "input_tokens": 0,
        "cached_input_tokens": 0,
        "uncached_input_tokens": 0,
        "cache_write_input_tokens": 0,
        "output_tokens": 0,
        "reasoning_output_tokens": 0,
        "total_tokens": 0,
        "api_cost_usd": "unavailable",
    }
    turns = 0
    rtk_cmd_hits = 0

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
                cmd_str = str(item.get("command", ""))
                if is_rtk and re.search(r"(?:^|[\s'\"&;|])rtk(?:\.exe)?\s+", cmd_str, re.IGNORECASE):
                    rtk_cmd_hits += 1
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

    usage["uncached_input_tokens"] = max(0, usage["input_tokens"] - usage["cached_input_tokens"])
    usage["total_tokens"] = usage["input_tokens"] + usage["output_tokens"]

    engine_calls = [tc for tc in tool_calls if expected_mcp_server and tc["mcp_server"] == expected_mcp_server]
    engine_count = max(rtk_cmd_hits, rtk_db_hits) if is_rtk else len(engine_calls)
    error_calls = [tc for tc in tool_calls if tc["state"] == "ERROR"]
    # Recovery calls = calls immediately following an ERROR call
    recovery_calls = sum(
        1 for i in range(1, len(tool_calls)) if tool_calls[i - 1]["state"] == "ERROR"
    )
    return {
        "response_text": final_answer,
        "num_turns": turns,
        "usage": usage,
        "tool_sequence": [
            f"{tc['mcp_server']}:{tc['mcp_tool']}" if tc["mcp_server"] else tc["tool_name"]
            for tc in tool_calls
        ],
        "tool_call_count": len(tool_calls),
        "engine_tool_call_count": engine_count,
        "engine_selected": engine_count > 0,
        "engine_coverage_pct": round((min(engine_count, len(tool_calls)) / len(tool_calls)) * 100.0, 2) if tool_calls else 0.0,
        "error_tool_call_count": len(error_calls),
        "recovery_call_count": recovery_calls,
        "rtk_activation_evidence": {"cmd_matches": rtk_cmd_hits, "sqlite_records": rtk_db_hits} if is_rtk else None,
    }


def run_codex_session(
    arm: str,
    category: str,
    task: dict[str, Any],
    model: str,
    reasoning_effort: str,
    codex_exe: str,
    aer_opt_bin: Path,
    aer_frozen_bin: Path,
    fastsh_bin: Path,
    rtk_bin: Path,
    gt: dict[str, Any],
    timeout_s: int,
) -> dict[str, Any]:
    python_exe = sys.executable
    outer_tmp = Path(tempfile.mkdtemp(prefix=f"codex-comp-{arm}-{task['id']}-"))
    workspace = outer_tmp / "workspace"
    iso_cache = outer_tmp / "iso_cache"
    iso_cache.mkdir()
    rtk_db = iso_cache / "rtk_history.db"
    try:
        dyn_exp = prepare_task_workspace(task["id"], workspace, gt)
        expected_server: str | None = None
        extra_cfg: list[str] = []
        env = os.environ.copy()
        is_rtk = arm == "rtk"

        if arm == "stock":
            pass
        elif arm == "rtk":
            env["PATH"] = str(rtk_bin.parent) + os.pathsep + env.get("PATH", "")
            env["RTK_DB_PATH"] = str(rtk_db)
            subprocess.run(
                [str(rtk_bin), "init", "--codex"],
                cwd=workspace,
                env=env,
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            # Grant writable_roots for RTK's isolated SQLite DB dir inside workspace-write sandbox
            iso_fwd = str(iso_cache).replace("\\", "/")
            extra_cfg.extend(
                [
                    "-c",
                    f'sandbox_workspace_write.writable_roots=["{iso_fwd}"]',
                ]
            )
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
        elif arm in ("aer4c_frozen", "aer4c_opt"):
            expected_server = "aer"
            aer_bin = aer_opt_bin if arm == "aer4c_opt" else aer_frozen_bin
            aer_cfg = outer_tmp / "aer.toml"
            setup_isolated_aer_config(aer_bin, aer_cfg, workspace, python_exe)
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
            if category == "recommended":
                subprocess.run(
                    [
                        str(aer_bin),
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

        # Ordinary permissions: `--approve-for-me` uses Codex's `workspace-write` sandbox
        # with official automatic approval review (ZERO `danger-full-access`).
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
            "--approve-for-me",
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
                input=task["prompt"],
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

        rtk_hits = count_rtk_db_records(rtk_db) if is_rtk else 0
        parsed = parse_codex_jsonl(raw_out, expected_server, is_rtk=is_rtk, rtk_db_hits=rtk_hits)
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
            "recovery_call_count": parsed["recovery_call_count"],
            "rtk_activation_evidence": parsed["rtk_activation_evidence"],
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
    ap.add_argument("--category", choices=["recommended", "registration"], default="recommended")
    ap.add_argument("--model", default="gpt-6.3-astra")
    ap.add_argument("--reasoning-effort", default="low")
    ap.add_argument("--fixtures", required=True)
    ap.add_argument("--aer-opt", required=True)
    ap.add_argument("--aer-frozen", required=True)
    ap.add_argument("--fastsh", required=True)
    ap.add_argument("--rtk", required=True)
    ap.add_argument("--arms", nargs="+", default=["stock", "fastsh", "rtk", "aer4c_frozen", "aer4c_opt"])
    ap.add_argument("--tasks", nargs="+", default=None)
    ap.add_argument("--seed", type=int, default=20260419)
    ap.add_argument("--timeout", type=int, default=120)
    ap.add_argument("--resume", action="store_true")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    cli_exe = shutil.which("codex")
    if not cli_exe:
        raise RuntimeError("codex CLI not found on PATH")
    if os.name == "nt" and cli_exe.lower().endswith(".cmd"):
        cands = list((Path(cli_exe).parent / "node_modules" / "@openai").rglob("codex.exe"))
        if cands:
            cli_exe = str(cands[0])
    ver = subprocess.run([cli_exe, "--version"], capture_output=True, text=True, check=True).stdout.strip()

    fixtures = Path(args.fixtures).resolve()
    gt = json.loads((fixtures / "ground_truth.json").read_text(encoding="utf-8"))
    aer_opt = Path(args.aer_opt).resolve()
    aer_frozen = Path(args.aer_frozen).resolve()
    fastsh_bin = Path(args.fastsh).resolve()
    rtk_bin = Path(args.rtk).resolve()
    out_path = Path(args.out).resolve()

    all_tasks = task_definitions(gt)
    tasks = [t for t in all_tasks if (not args.tasks or t["id"] in args.tasks)]

    if args.resume and out_path.exists():
        ledger = json.loads(out_path.read_text(encoding="utf-8"))
        # Expand task list cleanly if resuming with more tasks
        for t in tasks:
            if t["id"] not in ledger["tasks"]:
                ledger["tasks"].append(t["id"])
    else:
        ledger = {
            "protocol_version": "phase-4c-v1",
            "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "surface": "codex",
            "client": f"Codex CLI ({ver})",
            "model": args.model,
            "reasoning_effort": args.reasoning_effort,
            "permission_mode": "workspace-write + --approve-for-me (official automatic reviewer; zero danger-full-access)",
            "category": args.category,
            "seed": args.seed,
            "arms": args.arms,
            "tasks": [t["id"] for t in tasks],
            "disclosure": (
                "Executed via standalone OpenAI Codex CLI under normal workspace-write sandbox "
                "(`--approve-for-me`, `--ephemeral`, `--ignore-user-config`), NOT Google Antigravity IDE/CLI."
            ),
            "subjects": {
                "aer_phase4c_opt": {"binary_name": aer_opt.name, "sha256": sha256_file(aer_opt)},
                "aer_phase4c_frozen": {"binary_name": aer_frozen.name, "sha256": sha256_file(aer_frozen)},
                "fastsh_v2_0_3": {"binary_name": fastsh_bin.name, "sha256": sha256_file(fastsh_bin)},
                "rtk_v1_4_0": {"binary_name": rtk_bin.name, "sha256": sha256_file(rtk_bin)},
            },
            "sessions": [],
        }

    done_keys = {
        (s["category"], s["task_id"], s["arm"])
        for s in ledger["sessions"]
        if s.get("status_kind") == "completed"
    }
    rng = random.Random(args.seed)
    quota_stopped = False

    for task in tasks:
        if quota_stopped:
            break
        arm_order = list(args.arms)
        rng.shuffle(arm_order)
        print(f"=== Paired Block: codex-norm/{args.category}/{task['id']} order={arm_order} ===", flush=True)
        for arm in arm_order:
            key = (args.category, task["id"], arm)
            if key in done_keys:
                print(f"  [skip-done] {arm}", flush=True)
                continue
            res = run_codex_session(
                arm=arm,
                category=args.category,
                task=task,
                model=args.model,
                reasoning_effort=args.reasoning_effort,
                codex_exe=cli_exe,
                aer_opt_bin=aer_opt,
                aer_frozen_bin=aer_frozen,
                fastsh_bin=fastsh_bin,
                rtk_bin=rtk_bin,
                gt=gt,
                timeout_s=args.timeout,
            )
            ledger["sessions"] = [
                s for s in ledger["sessions"] if (s["category"], s["task_id"], s["arm"]) != key
            ]
            ledger["sessions"].append(res)
            save_atomic(out_path, ledger)
            u = res["usage"]
            print(
                f"  [{arm:12s}] st={res['status_kind']} pass={res['passed']} wall={res['wall_seconds']:5.1f}s "
                f"calls={res['tool_call_count']} (eng={res['engine_tool_call_count']},rec={res['recovery_call_count']}) "
                f"tok={u['total_tokens']:6d} (unc={u['uncached_input_tokens']:5d}) seq={res['tool_sequence'][:5]}",
                flush=True,
            )
            if res["status_kind"] == "quota_exhausted":
                print("  [STOP] Quota exhausted; halting cleanly.", flush=True)
                quota_stopped = True
                break

    print(f"Saved {len(ledger['sessions'])} sessions to {out_path}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
