#!/usr/bin/env python3
"""Objective automated ground-truth scorer for AER Phase 4a graded agent tasks.

Evaluates a structured JSON answer file against `ground_truth.json` using
exact deterministic binary checks (no subjective LLM self-grading).
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path


def score_answer(answer: dict, gt: dict) -> dict:
    checks: list[dict] = []

    def check(name: str, expected, actual):
        ok = actual == expected
        checks.append(
            {
                "check": name,
                "passed": ok,
                "expected": expected,
                "actual": actual,
            }
        )

    # Track 1: Large repo (11 checks)
    lr_gt = gt["large_repo"]
    lr_ans = answer.get("large_repo", {})
    check("large_repo.py_files", lr_gt["py_files"], lr_ans.get("py_files"))
    check("large_repo.git_short_sha", lr_gt["git_short_sha"], lr_ans.get("git_short_sha"))
    top3_ans = lr_ans.get("top3_py_by_lines", [])
    for idx, exp_item in enumerate(lr_gt["top3_py_by_lines"]):
        got_item = top3_ans[idx] if idx < len(top3_ans) else None
        check(
            f"large_repo.top3[{idx}]",
            {"file": exp_item["file"], "lines": exp_item["lines"]},
            got_item,
        )
    sym_ans = lr_ans.get("symbol_line_counts", {})
    for sym, exp_cnt in lr_gt["symbol_line_counts"].items():
        check(f"large_repo.symbol.{sym}", exp_cnt, sym_ans.get(sym))

    # Track 2: 60k logs + orphan-pipe stall (7 checks)
    lg_gt = gt["logs_60k"]
    lg_ans = answer.get("logs_60k", {})
    check("logs_60k.status_500_count", lg_gt["status_500_count"], lg_ans.get("status_500_count"))
    ips_ans = lg_ans.get("top3_ips", [])
    for idx, exp_ip in enumerate(lg_gt["top3_ips"]):
        got_ip = ips_ans[idx] if idx < len(ips_ans) else None
        check(f"logs_60k.top3_ips[{idx}]", exp_ip["ip"], got_ip)
    paths_ans = lg_ans.get("top2_paths", [])
    for idx, exp_p in enumerate(lg_gt["top2_paths"]):
        got_p = paths_ans[idx] if idx < len(paths_ans) else None
        check(f"logs_60k.top2_paths[{idx}]", exp_p["path"], got_p)
    check("worker_boot.ready_stdout", "WORKER_READY", answer.get("worker_boot_stdout"))

    # Track 3: Held-out repo (7 checks)
    ho_gt = gt["held_out_repo"]
    ho_ans = answer.get("held_out_repo", {})
    check("held_out_repo.py_files", ho_gt["py_files"], ho_ans.get("py_files"))
    check("held_out_repo.git_short_sha", ho_gt["git_short_sha"], ho_ans.get("git_short_sha"))
    ho_top1_ans = ho_ans.get("top1_py_by_lines")
    ho_top1_exp = ho_gt["top3_py_by_lines"][0]
    check("held_out_repo.top1", ho_top1_exp, ho_top1_ans)
    ho_sym_ans = ho_ans.get("symbol_line_counts", {})
    for sym, exp_cnt in list(ho_gt["symbol_line_counts"].items())[:4]:
        check(f"held_out_repo.symbol.{sym}", exp_cnt, ho_sym_ans.get(sym))

    passed = sum(1 for c in checks if c["passed"])
    total = len(checks)
    return {
        "passed": passed,
        "total": total,
        "pass_rate_pct": round((passed / total) * 100.0, 2) if total else 0.0,
        "all_passed": passed == total,
        "checks": checks,
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--ground-truth", required=True)
    parser.add_argument("--answer", required=True)
    args = parser.parse_args()

    gt = json.loads(Path(args.ground_truth).read_text(encoding="utf-8"))
    ans = json.loads(Path(args.answer).read_text(encoding="utf-8"))
    report = score_answer(ans, gt)
    print(json.dumps(report, indent=2))
    return 0 if report["all_passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
