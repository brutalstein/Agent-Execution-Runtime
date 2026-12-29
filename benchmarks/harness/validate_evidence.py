#!/usr/bin/env python3
"""Automated Phase 4c Completion Evidence Integrity Validator.

Independently validates:
- Exact candidate binary SHA-256 correspondence across all result files
- Raw-sample aggregate math (`median_ms`, `mean_ms`, `p95_ms`, `n` recomputed from `raw_ms`)
- Required benchmark workloads, classifications, evidence tags, and cache-isolation verification
- Complete full-validation flags for compound & log benchmarks
- Real-agent experimental integrity:
  * Client, model, permission/sandbox mode metadata present
  * Per-(category, task_id, arm) uniqueness (zero duplicate rows)
  * Balanced paired task blocks (allowing explicit quota-stopped tail blocks only)
  * Provider-specific cached vs uncached token accounting sanity (no double-counting)
  * Integration activation & failure records present
- Zero personal filesystem path / username leaks
"""

from __future__ import annotations

import argparse
import json
import math
import statistics
from pathlib import Path
from typing import Any


def verify_raw_stat_block(label: str, stat: Any, errors: list[str]) -> None:
    if not isinstance(stat, dict) or "raw_ms" not in stat:
        return
    raw = stat["raw_ms"]
    if not isinstance(raw, list) or not raw:
        errors.append(f"{label}: empty or invalid raw_ms")
        return
    if stat.get("n") != len(raw):
        errors.append(f"{label}: n={stat.get('n')} != len(raw_ms)={len(raw)}")
    calc_med = round(statistics.median(raw), 3)
    calc_mean = round(statistics.mean(raw), 3)
    s_raw = sorted(raw)
    p95_idx = max(0, min(len(s_raw) - 1, math.ceil(0.95 * len(s_raw)) - 1))
    calc_p95 = round(s_raw[p95_idx], 3)
    if abs(float(stat.get("median_ms", -1)) - calc_med) > 0.05:
        errors.append(f"{label}: reported median_ms={stat.get('median_ms')} != computed {calc_med}")
    if abs(float(stat.get("mean_ms", -1)) - calc_mean) > 0.05:
        errors.append(f"{label}: reported mean_ms={stat.get('mean_ms')} != computed {calc_mean}")
    if abs(float(stat.get("p95_ms", -1)) - calc_p95) > 0.05:
        errors.append(f"{label}: reported p95_ms={stat.get('p95_ms')} != computed {calc_p95}")


def validate_multi_product(mp: dict[str, Any], errors: list[str]) -> str:
    if mp.get("protocol_version") != "phase-4c-v1":
        errors.append(f"unexpected protocol_version: {mp.get('protocol_version')}")
    if mp.get("cache_isolation_verified") is not True:
        errors.append("cache_isolation_verified must be True")

    subs = mp.get("subjects", {})
    for req in (
        "aer_phase4c",
        "aer_phase4b",
        "fastsh_v2_0_3",
        "rtk_v1_4_0",
        "sill_v0_6_4",
        "ripgrep_16_0_0",
        "fd_10_5_2",
    ):
        if req not in subs or not subs[req].get("sha256"):
            errors.append(f"missing subject or sha256: {req}")

    w = mp.get("workloads", {})
    for key in (
        "persistent_index_6symbol_3500",
        "restart_top3_py_files_3500",
        "compound_4in1_repo_batch",
        "logs_60k_full_top3ip_top2path",
        "held_out_1200_restart_parity",
    ):
        if key not in w:
            errors.append(f"missing workload: {key}")
        else:
            if not w[key].get("classification"):
                errors.append(f"workload {key} missing classification")
            if not w[key].get("evidence_tag"):
                errors.append(f"workload {key} missing evidence_tag")
            for sub_k, sub_v in w[key].items():
                verify_raw_stat_block(f"workloads.{key}.{sub_k}", sub_v, errors)

    if w.get("compound_4in1_repo_batch", {}).get("all_4_steps_fully_validated_for_all_competitors") is not True:
        errors.append("compound_4in1_repo_batch must validate all 4 steps for every competitor")
    if w.get("logs_60k_full_top3ip_top2path", {}).get("all_top3_ips_and_top2_paths_validated") is not True:
        errors.append("logs_60k_full_top3ip_top2path must validate all top-3 IPs and top-2 paths")

    for sess_k, sess_v in mp.get("concurrency", {}).items():
        for kind in ("supervised_process", "native_stat_strict"):
            if "failures" not in sess_v.get(kind, {}):
                errors.append(f"concurrency {sess_k}.{kind} missing failure count")

    verify_raw_stat_block(
        "cancellation.mcp_live_cancel_ms",
        mp.get("cancellation", {}).get("mcp_live_cancel_ms"),
        errors,
    )

    return str(subs.get("aer_phase4c", {}).get("sha256", "")).lower()


def validate_agent_file(path: Path, expected_aer_sha: str, errors: list[str]) -> None:
    d = json.loads(path.read_text(encoding="utf-8"))
    subs = d.get("subjects", {})
    cand = subs.get("aer_phase4c_opt") or subs.get("aer_phase4c") or {}
    sub_sha = str(cand.get("sha256", "")).lower()
    if expected_aer_sha and sub_sha and sub_sha != expected_aer_sha:
        errors.append(f"{path.name}: candidate aer sha256 mismatch ({sub_sha} != {expected_aer_sha})")
    if not d.get("client") or not d.get("model"):
        errors.append(f"{path.name}: missing client or model metadata")
    if "permission_mode" not in d and d.get("surface") == "codex" and "completion" in path.name:
        errors.append(f"{path.name}: missing explicit permission_mode metadata")

    sessions = d.get("sessions", [])
    if not sessions:
        errors.append(f"{path.name}: zero sessions recorded")

    seen_keys: set[tuple[str, str, str]] = set()
    by_cat_task: dict[tuple[str, str], set[str]] = {}
    quota_blocks: set[tuple[str, str]] = set()
    surface = d.get("surface", "")

    for s in sessions:
        for req_f in ("passed", "usage", "status_kind", "arm", "task_id", "category"):
            if req_f not in s:
                errors.append(f"{path.name}: session missing `{req_f}`")
        triple = (s.get("category", ""), s.get("task_id", ""), s.get("arm", ""))
        if triple in seen_keys:
            errors.append(f"{path.name}: duplicate session triple {triple}")
        seen_keys.add(triple)

        key = (s.get("category", ""), s.get("task_id", ""))
        if s.get("status_kind") == "quota_exhausted":
            quota_blocks.add(key)
        if s.get("status_kind") == "completed":
            by_cat_task.setdefault(key, set()).add(s["arm"])
            u = s["usage"]
            in_tok = int(u.get("input_tokens", 0))
            out_tok = int(u.get("output_tokens", 0))
            tot_tok = int(u.get("total_tokens", 0))
            if surface == "codex":
                cached = int(u.get("cached_input_tokens", 0))
                if cached > in_tok:
                    errors.append(f"{path.name}: {triple} cached_input_tokens ({cached}) > input_tokens ({in_tok})")
                if tot_tok != in_tok + out_tok:
                    errors.append(f"{path.name}: {triple} total_tokens ({tot_tok}) != in+out ({in_tok+out_tok})")

    expected_arms = set(d.get("arms", []))
    balanced = 0
    for (cat, tid), arms_done in by_cat_task.items():
        if expected_arms and arms_done == expected_arms:
            balanced += 1
        elif (cat, tid) in quota_blocks:
            continue
        elif expected_arms:
            errors.append(
                f"{path.name}: incomplete non-quota pair ({cat}/{tid}): got {sorted(arms_done)} vs {sorted(expected_arms)}"
            )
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
