#!/usr/bin/env python3
"""Automated Phase 4c Evidence Integrity Validator.

Detects:
- Missing required benchmark subjects or sample counts
- Mismatched AER release binary SHA-256 hashes across result files
- Missing failure records or unverified cache-isolation flags
- Incomplete paired real-agent task blocks
- Personal filesystem path / username leaks
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any


def validate_multi_product(mp: dict[str, Any], errors: list[str]) -> str:
    if mp.get("protocol_version") != "phase-4c-v1":
        errors.append(f"unexpected protocol_version: {mp.get('protocol_version')}")
    if mp.get("cache_isolation_verified") is not True:
        errors.append("cache_isolation_verified must be True")

    subs = mp.get("subjects", {})
    for req in ("aer_phase4c", "aer_phase4b", "fastsh_v2_0_3", "rtk_v1_4_0", "sill_v0_6_4", "ripgrep_16_0_0", "fd_10_5_2"):
        if req not in subs or not subs[req].get("sha256"):
            errors.append(f"missing subject or sha256: {req}")

    w = mp.get("workloads", {})
    for key in ("persistent_index_6symbol_3500", "restart_top3_py_files_3500", "compound_4in1_repo_batch", "logs_60k_full_top3ip_top2path", "held_out_1200_restart_parity"):
        if key not in w:
            errors.append(f"missing workload: {key}")
        else:
            if not w[key].get("classification"):
                errors.append(f"workload {key} missing classification")
            if not w[key].get("evidence_tag"):
                errors.append(f"workload {key} missing evidence_tag")

    for sess_k, sess_v in mp.get("concurrency", {}).items():
        for kind in ("supervised_process", "native_stat_strict"):
            if "failures" not in sess_v.get(kind, {}):
                errors.append(f"concurrency {sess_k}.{kind} missing failure count")

    return str(subs.get("aer_phase4c", {}).get("sha256", "")).lower()


def validate_agent_file(path: Path, expected_aer_sha: str, errors: list[str]) -> None:
    d = json.loads(path.read_text(encoding="utf-8"))
    sub_sha = str(d.get("subjects", {}).get("aer_phase4c", {}).get("sha256", "")).lower()
    if expected_aer_sha and sub_sha and sub_sha != expected_aer_sha:
        errors.append(f"{path.name}: aer_phase4c sha256 mismatch ({sub_sha} != {expected_aer_sha})")
    if not d.get("client") or not d.get("model"):
        errors.append(f"{path.name}: missing client or model metadata")
    sessions = d.get("sessions", [])
    if not sessions:
        errors.append(f"{path.name}: zero sessions recorded")
    # Check paired task balance among completed non-quota-interrupted blocks
    by_cat_task: dict[tuple[str, str], set[str]] = {}
    quota_blocks: set[tuple[str, str]] = set()
    for s in sessions:
        if "passed" not in s or "usage" not in s:
            errors.append(f"{path.name}: session missing passed/usage field")
        key = (s["category"], s["task_id"])
        if s.get("status_kind") == "quota_exhausted":
            quota_blocks.add(key)
        if s.get("status_kind") == "completed":
            by_cat_task.setdefault(key, set()).add(s["arm"])
    expected_arms = set(d.get("arms", []))
    balanced = 0
    for (cat, tid), arms_done in by_cat_task.items():
        if expected_arms and arms_done == expected_arms:
            balanced += 1
        elif (cat, tid) in quota_blocks:
            # Quota-interrupted tail block is explicitly recorded and excluded from paired aggregates
            continue
        elif expected_arms:
            errors.append(f"{path.name}: incomplete non-quota pair ({cat}/{tid}): got {sorted(arms_done)} vs {sorted(expected_arms)}")
    if balanced == 0:
        errors.append(f"{path.name}: zero completely balanced paired task blocks")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--multi-product", required=True)
    ap.add_argument("--agent-files", nargs="*", default=[])
    ap.add_argument("--report", default="")
    ap.add_argument("--forbidden-substrings", nargs="*", default=["cenke"])
    args = ap.parse_args()

    errors: list[str] = []
    mp_path = Path(args.multi_product)
    mp = json.loads(mp_path.read_text(encoding="utf-8"))
    aer_sha = validate_multi_product(mp, errors)

    all_paths = [mp_path]
    for af in args.agent_files:
        p = Path(af)
        if p.exists():
            validate_agent_file(p, aer_sha, errors)
            all_paths.append(p)
        else:
            errors.append(f"declared agent file missing: {af}")
    if args.report:
        rp = Path(args.report)
        if rp.exists():
            all_paths.append(rp)
        else:
            errors.append(f"report file missing: {args.report}")

    for p in all_paths:
        txt = p.read_text(encoding="utf-8").lower()
        for bad in args.forbidden_substrings:
            if bad and bad.lower() in txt:
                errors.append(f"forbidden substring `{bad}` found in {p}")

    if errors:
        print("EVIDENCE VALIDATION FAILED:")
        for e in errors:
            print(f"  - {e}")
        return 1
    print(f"EVIDENCE VALIDATION PASSED ({len(all_paths)} files, aer4c sha256={aer_sha[:16]})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
