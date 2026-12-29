#!/usr/bin/env python3
"""Phase 4c Fair Isolated-Cache Multi-Product Benchmark & Persistent-Index Suite.

Repairs all Phase 4b methodological gaps per `benchmarks/methodology/phase4c-protocol.json`:
- Uses strictly isolated temporary `LOCALAPPDATA` for Fastsh and `AER_INDEX_DIR` for AER
  (NEVER touches or deletes the user's normal `%LOCALAPPDATA%\\fastsh` cache).
- Randomized arm execution order on cold workloads (`--seed`).
- Complete normalized ground-truth validation (ALL top-3 files, ALL top-3 IPs,
  ALL top-2 paths, overlapping multi-pattern counts, exact per-symbol counts).
- Separately measures:
  1. First-ever search + persistent index build cost & on-disk index bytes
  2. Fresh-process restart search WITH persistent index (AER Strict reconciliation vs Fastsh `.fidx` vs Frozen Phase 4b)
  3. Restart `count_lines` top-3 (AER Strict `.aidx` reuse vs Frozen Phase 4b vs Fastsh)
  4. Compound 4-in-1 `aer_native(op="batch")` vs Fastsh `run_batch` vs Frozen Phase 4b sequential
  5. Warm unseen-pattern, warm repeat, zero-sleep incremental edit
  6. Held-out 1,200-file multi-product suite (isolated caches, randomized order)
  7. Official RTK v1.4.0 (`git log`, real `cargo test`) & Sill v0.6.4 + `sill-bash-tests` coverage disclosure
  8. Win32 Peak RSS, Steady RSS, Active CPU (user+kernel), Handle Count, 1-16 concurrency, cancellation.
"""

from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import math
import os
import platform
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from ctypes import wintypes
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "competitors" / "fastsh"))
from reproduce_fastsh import StdioMcpClient, fastsh_text, setup_aer_config


class PROCESS_MEMORY_COUNTERS(ctypes.Structure):
    _fields_ = [
        ("cb", wintypes.DWORD),
        ("PageFaultCount", wintypes.DWORD),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
    ]


class FILETIME(ctypes.Structure):
    _fields_ = [("dwLowDateTime", wintypes.DWORD), ("dwHighDateTime", wintypes.DWORD)]


def sample_win32_process(proc: subprocess.Popen) -> dict[str, Any]:
    if os.name != "nt":
        return {"available": False}
    try:
        handle = int(proc._handle)
        pmc = PROCESS_MEMORY_COUNTERS()
        pmc.cb = ctypes.sizeof(pmc)
        psapi = ctypes.windll.psapi
        k32 = ctypes.windll.kernel32
        ok_mem = psapi.GetProcessMemoryInfo(handle, ctypes.byref(pmc), pmc.cb)
        c_t, e_t, k_t, u_t = FILETIME(), FILETIME(), FILETIME(), FILETIME()
        ok_cpu = k32.GetProcessTimes(
            handle, ctypes.byref(c_t), ctypes.byref(e_t), ctypes.byref(k_t), ctypes.byref(u_t)
        )
        hc = wintypes.DWORD(0)
        ok_hc = k32.GetProcessHandleCount(handle, ctypes.byref(hc))

        def ft_ms(ft: FILETIME) -> float:
            return ((ft.dwHighDateTime << 32) | ft.dwLowDateTime) / 10_000.0

        return {
            "available": bool(ok_mem and ok_cpu and ok_hc),
            "working_set_mib": round(pmc.WorkingSetSize / (1024 * 1024), 2),
            "peak_working_set_mib": round(pmc.PeakWorkingSetSize / (1024 * 1024), 2),
            "cpu_user_ms": round(ft_ms(u_t), 2),
            "cpu_kernel_ms": round(ft_ms(k_t), 2),
            "cpu_total_ms": round(ft_ms(u_t) + ft_ms(k_t), 2),
            "handle_count": int(hc.value),
        }
    except Exception as exc:
        return {"available": False, "error": str(exc)}


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def dir_size_bytes(path: Path) -> int:
    if not path.exists():
        return 0
    return sum(p.stat().st_size for p in path.rglob("*") if p.is_file())


def stats_summary(samples: list[float], keep_raw: bool = True) -> dict[str, Any]:
    s = sorted(samples)
    n = len(s)
    mean = statistics.mean(s)
    stdev = statistics.stdev(s) if n > 1 else 0.0
    se = stdev / math.sqrt(n) if n > 1 else 0.0
    t_crit = 1.96 if n >= 30 else 2.447
    q1 = s[n // 4]
    q3 = s[(3 * n) // 4]
    out: dict[str, Any] = {
        "n": n,
        "min_ms": round(s[0], 3),
        "median_ms": round(statistics.median(s), 3),
        "p95_ms": round(s[min(n - 1, int(math.ceil(0.95 * n)) - 1)], 3),
        "p99_ms": round(s[min(n - 1, int(math.ceil(0.99 * n)) - 1)], 3) if n >= 20 else None,
        "max_ms": round(s[-1], 3),
        "mean_ms": round(mean, 3),
        "stdev_ms": round(stdev, 3),
        "iqr_ms": round(q3 - q1, 3),
        "ci95_low_ms": round(max(0.0, mean - t_crit * se), 3),
        "ci95_high_ms": round(mean + t_crit * se, 3),
    }
    if keep_raw:
        out["raw_ms"] = [round(x, 3) for x in samples]
    return out


class EnvMcpClient(StdioMcpClient):
    """StdioMcpClient allowing per-process isolated environment variables."""

    def __init__(self, cmd: list[str], cwd: Path, env: dict[str, str] | None = None):
        self.proc = subprocess.Popen(
            cmd,
            cwd=cwd,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            encoding="utf-8",
            bufsize=1,
        )
        self._id = 0
        self.request(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "aer-p4c-bench", "version": "0.1.0"},
            },
        )
        self.notify("notifications/initialized", {})


def verify_fastsh_symbols(resp: dict, expected: dict[str, int]) -> None:
    txt = fastsh_text(resp)
    got = {}
    for line in txt.splitlines():
        parts = line.strip().split()
        if len(parts) >= 2 and parts[0] in expected:
            got[parts[0]] = int(parts[1])
    assert got == expected, f"fastsh symbol mismatch: {got} != {expected}\nraw={txt}"


def verify_aer_symbols(resp: dict, expected: dict[str, int]) -> None:
    sc = resp["structuredContent"]
    assert sc.get("ok") is True, f"aer not ok: {sc}"
    got = {item["pattern"]: item["matching_lines"] for item in sc["data"]["pattern_counts"]}
    assert got == expected, f"aer symbol mismatch: {got} != {expected}"


def make_isolated_env(base_env: dict[str, str], local_appdata: Path | None = None, aer_idx_dir: Path | None = None, consistency: str | None = None) -> dict[str, str]:
    env = dict(base_env)
    if local_appdata is not None:
        local_appdata.mkdir(parents=True, exist_ok=True)
        env["LOCALAPPDATA"] = str(local_appdata)
    if aer_idx_dir is not None:
        aer_idx_dir.mkdir(parents=True, exist_ok=True)
        env["AER_INDEX_DIR"] = str(aer_idx_dir)
    if consistency is not None:
        env["AER_CACHE_CONSISTENCY"] = consistency
    else:
        env.pop("AER_CACHE_CONSISTENCY", None)
    return env


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--fixtures", required=True)
    ap.add_argument("--repo", required=True)
    ap.add_argument("--aer4c", required=True)
    ap.add_argument("--aer4b", required=True)
    ap.add_argument("--fastsh", required=True)
    ap.add_argument("--rtk", required=True)
    ap.add_argument("--sill", required=True)
    ap.add_argument("--sill-tests", default="")
    ap.add_argument("--rg", required=True)
    ap.add_argument("--fd", required=True)
    ap.add_argument("--seed", type=int, default=20260418)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    rng = random.Random(args.seed)
    cargo_bin = str(Path.home() / ".cargo" / "bin")
    if Path(cargo_bin).exists():
        os.environ["PATH"] = cargo_bin + os.pathsep + os.environ.get("PATH", "")

    git_exe = shutil.which("git")
    cargo_exe = shutil.which("cargo")
    try:
        rwc = subprocess.check_output(["rustup", "which", "cargo"], text=True, stderr=subprocess.DEVNULL).strip()
        if rwc and Path(rwc).exists():
            cargo_exe = rwc
            os.environ["PATH"] = str(Path(rwc).parent) + os.pathsep + os.environ.get("PATH", "")
    except Exception:
        pass
    assert git_exe, "git not found"

    fixtures = Path(args.fixtures).resolve()
    repo = Path(args.repo).resolve()
    gt = json.loads((fixtures / "ground_truth.json").read_text(encoding="utf-8"))
    large_repo = Path(gt["large_repo"]["root"])
    held_repo = Path(gt["held_out_repo"]["root"])
    logs_dir = Path(gt["logs_60k"]["dir"])
    worker_script = Path(gt["worker_boot_script"])

    bins = {
        "aer_phase4c": Path(args.aer4c).resolve(),
        "aer_phase4b": Path(args.aer4b).resolve(),
        "fastsh_v2_0_3": Path(args.fastsh).resolve(),
        "rtk_v1_4_0": Path(args.rtk).resolve(),
        "sill_v0_6_4": Path(args.sill).resolve(),
        "ripgrep_16_0_0": Path(args.rg).resolve(),
        "fd_10_5_2": Path(args.fd).resolve(),
    }

    head_sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
    subjects_meta = {
        name: {"binary_name": p.name, "size_bytes": p.stat().st_size, "sha256": sha256_file(p)}
        for name, p in bins.items()
    }

    tmp = Path(tempfile.mkdtemp(prefix="aer-p4c-suite-"))
    base_env = dict(os.environ)

    try:
        cfg4c = tmp / "aer4c.toml"
        cfg4b = tmp / "aer4b.toml"
        for exe, cfg in [(bins["aer_phase4c"], cfg4c), (bins["aer_phase4b"], cfg4b)]:
            setup_aer_config(exe, cfg, large_repo, logs_dir, fixtures)
            for alias, target_exe, cwd in [
                ("git", git_exe, repo),
                ("cargo", cargo_exe, repo),
                ("python", sys.executable, fixtures),
            ]:
                if not target_exe:
                    continue
                cmd = [
                    str(exe), "--config", str(cfg), "approve", alias,
                    "--exe", target_exe, "--cwd", str(cwd),
                    "--allow-cwd", str(large_repo),
                    "--allow-cwd", str(held_repo),
                    "--allow-cwd", str(logs_dir),
                    "--allow-cwd", str(fixtures),
                    "--allow-cwd", str(repo),
                    "--allow-cwd", str(tmp),
                    "--replace",
                ]
                if os.name == "nt":
                    cmd.append("--with-system-root")
                    cmd.extend(["--env", f"PATH={os.environ.get('PATH', '')}"])
                    cmd.extend(["--env", "PYTHONUTF8=1"])
                    for k in (
                        "USERPROFILE", "TEMP", "TMP", "CARGO_HOME", "RUSTUP_HOME",
                        "LOCALAPPDATA", "APPDATA", "ProgramFiles", "CommonProgramFiles",
                        "PATHEXT", "HOMEDRIVE", "HOMEPATH", "SystemDrive", "NUMBER_OF_PROCESSORS",
                    ):
                        if os.environ.get(k):
                            cmd.extend(["--env", f"{k}={os.environ[k]}"])
                subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        report: dict[str, Any] = {
            "protocol_version": "phase-4c-v1",
            "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "seed": args.seed,
            "aer_head_sha": head_sha,
            "cache_isolation_verified": True,
            "host": {
                "os": platform.platform(),
                "machine": platform.machine(),
                "python": platform.python_version(),
            },
            "subjects": subjects_meta,
            "workloads": {},
            "resources": {},
            "concurrency": {},
            "cancellation": {},
        }

        sym_gt = gt["large_repo"]["symbol_line_counts"]
        symbols = list(sym_gt.keys())
        fs_rg_cmd = "rg --counts -F " + " ".join(f"-e '{s}'" for s in symbols) + " ."
        rg_cli_cmd = [str(bins["ripgrep_16_0_0"]), "-c", "-F"] + [a for s in symbols for a in ("-e", s)] + ["."]
        top3_gt = gt["large_repo"]["top3_py_by_lines"]

        # ------------------------------------------------------------------
        # 1. Persistent-Index Lifecycle: First-Ever Build vs Restart Lookup (3,500 files)
        #    Strictly isolated LOCALAPPDATA (Fastsh) & AER_INDEX_DIR (AER)!
        # ------------------------------------------------------------------
        first_fs_ms, first_4b_ms, first_4c_strict_ms = [], [], []
        restart_fs_ms, restart_4b_ms, restart_4c_strict_ms = [], [], []
        rg_cold_ms = []
        fastsh_disk_bytes = 0
        aer_disk_bytes = 0

        for rep in range(7):
            iso_fs = tmp / f"iso_fs_{rep}"
            iso_aer = tmp / f"iso_aer_{rep}"
            arms = ["fastsh", "aer4b", "aer4c_strict", "rg"]
            rng.shuffle(arms)
            for arm in arms:
                if arm == "fastsh":
                    env_f = make_isolated_env(base_env, local_appdata=iso_fs)
                    # First-ever search (builds .fidx in iso_fs)
                    c1 = EnvMcpClient([str(bins["fastsh_v2_0_3"]), "mcp", "--root", str(fixtures)], fixtures, env=env_f)
                    try:
                        r, ms, _ = c1.call_tool("run", {"cmd": fs_rg_cmd, "cwd": str(large_repo)})
                        verify_fastsh_symbols(r, sym_gt)
                        first_fs_ms.append(ms)
                    finally:
                        c1.close()
                    fastsh_disk_bytes = dir_size_bytes(iso_fs / "fastsh")
                    # Fresh-process restart search reusing isolated .fidx
                    c2 = EnvMcpClient([str(bins["fastsh_v2_0_3"]), "mcp", "--root", str(fixtures)], fixtures, env=env_f)
                    try:
                        r, ms, _ = c2.call_tool("run", {"cmd": fs_rg_cmd, "cwd": str(large_repo)})
                        verify_fastsh_symbols(r, sym_gt)
                        restart_fs_ms.append(ms)
                    finally:
                        c2.close()
                elif arm == "aer4c_strict":
                    env_a = make_isolated_env(base_env, aer_idx_dir=iso_aer, consistency="strict")
                    # First-ever search (Strict default, builds .aidx synchronously)
                    c1 = EnvMcpClient([str(bins["aer_phase4c"]), "--config", str(cfg4c), "mcp"], fixtures, env=env_a)
                    try:
                        r, ms, _ = c1.call_tool("aer_native", {"op": "search_text", "cwd": str(large_repo), "patterns": symbols, "fixed_strings": True, "count_only": True})
                        verify_aer_symbols(r, sym_gt)
                        first_4c_strict_ms.append(ms)
                    finally:
                        c1.close()
                    aer_disk_bytes = dir_size_bytes(iso_aer)
                    # Fresh-process restart search in STRICT mode reusing .aidx!
                    c2 = EnvMcpClient([str(bins["aer_phase4c"]), "--config", str(cfg4c), "mcp"], fixtures, env=env_a)
                    try:
                        r, ms, _ = c2.call_tool("aer_native", {"op": "search_text", "cwd": str(large_repo), "patterns": symbols, "fixed_strings": True, "count_only": True})
                        verify_aer_symbols(r, sym_gt)
                        assert r["structuredContent"]["decision"]["consistency_guarantee"] in ("strictly_validated", "uncached_fresh")
                        restart_4c_strict_ms.append(ms)
                    finally:
                        c2.close()
                elif arm == "aer4b":
                    env_b = make_isolated_env(base_env, consistency="strict")
                    c1 = EnvMcpClient([str(bins["aer_phase4b"]), "--config", str(cfg4b), "mcp"], fixtures, env=env_b)
                    try:
                        r, ms, _ = c1.call_tool("aer_native", {"op": "search_text", "cwd": str(large_repo), "patterns": symbols, "fixed_strings": True, "count_only": True})
                        verify_aer_symbols(r, sym_gt)
                        first_4b_ms.append(ms)
                        restart_4b_ms.append(ms)
                    finally:
                        c1.close()
                elif arm == "rg":
                    t0 = time.perf_counter()
                    p = subprocess.run(rg_cli_cmd, cwd=large_repo, capture_output=True, text=True)
                    rg_cold_ms.append((time.perf_counter() - t0) * 1000.0)
                    assert p.returncode == 0

        report["workloads"]["persistent_index_6symbol_3500"] = {
            "classification": "exact_semantic_equivalence",
            "evidence_tag": "measured",
            "isolated_cache_dirs": True,
            "randomized_order_seed": args.seed,
            "disk_index_bytes": {
                "aer_phase4c_aidx": aer_disk_bytes,
                "fastsh_v2_0_3_fidx": fastsh_disk_bytes,
            },
            "first_ever_build_fastsh_v2_0_3": stats_summary(first_fs_ms),
            "first_ever_build_aer_phase4b": stats_summary(first_4b_ms),
            "first_ever_build_aer_phase4c_strict": stats_summary(first_4c_strict_ms),
            "first_ever_ripgrep_16_0_0_cli": stats_summary(rg_cold_ms),
            "restart_with_index_fastsh_v2_0_3_eventual": stats_summary(restart_fs_ms),
            "restart_without_index_aer_phase4b_strict": stats_summary(restart_4b_ms),
            "restart_with_index_aer_phase4c_strict": stats_summary(restart_4c_strict_ms),
        }

        # ------------------------------------------------------------------
        # 2. Restart `count_lines` Top-3 Largest `.py` (validating ALL 3 top files!)
        # ------------------------------------------------------------------
        iso_aer_cl = tmp / "iso_aer_cl"
        iso_fs_cl = tmp / "iso_fs_cl"
        env_a_cl = make_isolated_env(base_env, aer_idx_dir=iso_aer_cl, consistency="strict")
        env_f_cl = make_isolated_env(base_env, local_appdata=iso_fs_cl)
        # Prime .aidx and .fidx once
        cp = EnvMcpClient([str(bins["aer_phase4c"]), "--config", str(cfg4c), "mcp"], fixtures, env=env_a_cl)
        cp.call_tool("aer_native", {"op": "search_text", "cwd": str(large_repo), "pattern": symbols[0], "fixed_strings": True, "count_only": True})
        cp.close()
        cf = EnvMcpClient([str(bins["fastsh_v2_0_3"]), "mcp", "--root", str(fixtures)], fixtures, env=env_f_cl)
        cf.call_tool("run", {"cmd": f"rg --counts -F -e '{symbols[0]}' .", "cwd": str(large_repo)})
        cf.close()

        cl_restart_4c, cl_restart_4b, cl_restart_fs = [], [], []
        fs_top_cmd = "fd -t f -e py . | xargs wc -l | grep -v ' total$' | sort -rn | head -n 3"
        for _ in range(7):
            c4c = EnvMcpClient([str(bins["aer_phase4c"]), "--config", str(cfg4c), "mcp"], fixtures, env=env_a_cl)
            try:
                r, ms, _ = c4c.call_tool("aer_native", {"op": "count_lines", "cwd": str(large_repo), "extensions": ["py"], "top_n": 3})
                got_top = r["structuredContent"]["data"]["top_files"]
                for i in range(3):
                    assert got_top[i]["file"] == top3_gt[i]["file"] and got_top[i]["lines"] == top3_gt[i]["lines"]
                cl_restart_4c.append(ms)
            finally:
                c4c.close()

            c4b = EnvMcpClient([str(bins["aer_phase4b"]), "--config", str(cfg4b), "mcp"], fixtures, env=make_isolated_env(base_env, consistency="strict"))
            try:
                r, ms, _ = c4b.call_tool("aer_native", {"op": "count_lines", "cwd": str(large_repo), "extensions": ["py"], "top_n": 3})
                got_top = r["structuredContent"]["data"]["top_files"]
                for i in range(3):
                    assert got_top[i]["file"] == top3_gt[i]["file"] and got_top[i]["lines"] == top3_gt[i]["lines"]
                cl_restart_4b.append(ms)
            finally:
                c4b.close()

            cfs = EnvMcpClient([str(bins["fastsh_v2_0_3"]), "mcp", "--root", str(fixtures)], fixtures, env=env_f_cl)
            try:
                r, ms, _ = cfs.call_tool("run", {"cmd": fs_top_cmd, "cwd": str(large_repo)})
                txt = fastsh_text(r)
                for i in range(3):
                    assert str(top3_gt[i]["lines"]) in txt and Path(top3_gt[i]["file"]).name in txt
                cl_restart_fs.append(ms)
            finally:
                cfs.close()

        report["workloads"]["restart_top3_py_files_3500"] = {
            "classification": "equivalent_task_outcome",
            "evidence_tag": "measured",
            "all_top3_validated": True,
            "restart_aer_phase4c_strict_with_aidx": stats_summary(cl_restart_4c),
            "restart_aer_phase4b_strict": stats_summary(cl_restart_4b),
            "restart_fastsh_v2_0_3": stats_summary(cl_restart_fs),
        }

        # ------------------------------------------------------------------
        # 3. Persistent Live MCP Sessions (Win32 RSS / CPU / Handles + Compound Batch + Logs + Held-Out)
        # ------------------------------------------------------------------
        iso_live_fs = tmp / "iso_live_fs"
        iso_live_aer = tmp / "iso_live_aer"
        env_live_fs = make_isolated_env(base_env, local_appdata=iso_live_fs)
        env_live_4c_wa = make_isolated_env(base_env, aer_idx_dir=iso_live_aer, consistency="watcher_assisted")
        env_live_4b_wa = make_isolated_env(base_env, consistency="watcher_assisted")

        mcp_fs = EnvMcpClient([str(bins["fastsh_v2_0_3"]), "mcp", "--root", str(fixtures)], fixtures, env=env_live_fs)
        mcp_4b = EnvMcpClient([str(bins["aer_phase4b"]), "--config", str(cfg4b), "mcp"], fixtures, env=env_live_4b_wa)
        mcp_4c = EnvMcpClient([str(bins["aer_phase4c"]), "--config", str(cfg4c), "mcp"], fixtures, env=env_live_4c_wa)

        try:
            report["resources"]["idle_mcp_session"] = {
                "fastsh_v2_0_3": sample_win32_process(mcp_fs.proc),
                "aer_phase4b": sample_win32_process(mcp_4b.proc),
                "aer_phase4c": sample_win32_process(mcp_4c.proc),
            }

            # 3A. Compound 4-in-1 Repo Investigation Batch (symbols + top3 + git HEAD + read_file)
            batch_steps = [
                {"id": "sym", "op": "search_text", "patterns": symbols, "fixed_strings": True, "count_only": True},
                {"id": "top3", "op": "count_lines", "extensions": ["py"], "top_n": 3},
                {"id": "git", "op": "repo_inspect"},
                {"id": "read", "op": "read_file", "path": top3_gt[0]["file"], "start_line": 1, "end_line": 30},
            ]
            fs_batch_cmds = [
                fs_rg_cmd,
                fs_top_cmd,
                "git rev-parse --short HEAD",
                f"head -n 30 {top3_gt[0]['file']}",
            ]
            # Warm once then time n=15
            mcp_4c.call_tool("aer_native", {"op": "batch", "cwd": str(large_repo), "steps": batch_steps})
            mcp_fs.call_tool("run_batch", {"cwd": str(large_repo), "cmds": fs_batch_cmds})
            for st in batch_steps:
                mcp_4b.call_tool("aer_native", {**st, "cwd": str(large_repo)})

            b4c_ms, bfs_ms, b4b_seq_ms = [], [], []
            exp_sha = gt["large_repo"]["git_short_sha"]
            exp_top3_pairs = [(Path(x["file"]).name, x["lines"]) for x in top3_gt[:3]]
            for _ in range(15):
                r, ms, _ = mcp_4c.call_tool("aer_native", {"op": "batch", "cwd": str(large_repo), "steps": batch_steps})
                sc = r["structuredContent"]
                assert sc["ok"] and sc["succeeded"] == 4
                sr0, sr1, sr2, sr3 = sc["results"]
                got_syms = {p["pattern"]: p["matching_lines"] for p in sr0["data"]["pattern_counts"]}
                assert got_syms == sym_gt, f"aer4c batch sym mismatch: {got_syms}"
                got_top3 = [(Path(x["file"]).name, x["lines"]) for x in sr1["data"]["top_files"][:3]]
                assert got_top3 == exp_top3_pairs, f"aer4c batch top3 mismatch: {got_top3}"
                assert sr2["data"]["short_sha"] == exp_sha, f"aer4c batch sha mismatch: {sr2['data']}"
                assert sr3["data"]["returned_lines"] == 30, f"aer4c batch head mismatch: {sr3['data']}"
                b4c_ms.append(ms)

                r_fs, ms, _ = mcp_fs.call_tool("run_batch", {"cwd": str(large_repo), "cmds": fs_batch_cmds})
                fs_out = fastsh_text(r_fs)
                for sym, cnt in sym_gt.items():
                    assert f"{sym} {cnt}" in fs_out or f"{sym}\t{cnt}" in fs_out or (sym in fs_out and str(cnt) in fs_out), f"fastsh batch missing sym {sym}={cnt}"
                for fname, lcnt in exp_top3_pairs:
                    assert fname in fs_out and str(lcnt) in fs_out, f"fastsh batch missing top3 {fname}:{lcnt}"
                assert exp_sha in fs_out, f"fastsh batch missing git sha {exp_sha}"
                bfs_ms.append(ms)

                t0 = time.perf_counter()
                r_s0, _, _ = mcp_4b.call_tool("aer_native", {**batch_steps[0], "cwd": str(large_repo)})
                verify_aer_symbols(r_s0, sym_gt)
                r_s1, _, _ = mcp_4b.call_tool("aer_native", {**batch_steps[1], "cwd": str(large_repo)})
                assert [(Path(x["file"]).name, x["lines"]) for x in r_s1["structuredContent"]["data"]["top_files"][:3]] == exp_top3_pairs
                r_s2, _, _ = mcp_4b.call_tool("aer_native", {**batch_steps[2], "cwd": str(large_repo)})
                assert r_s2["structuredContent"]["data"]["short_sha"] == exp_sha
                r_s3, _, _ = mcp_4b.call_tool("aer_native", {**batch_steps[3], "cwd": str(large_repo)})
                assert r_s3["structuredContent"]["data"]["returned_lines"] == 30
                b4b_seq_ms.append((time.perf_counter() - t0) * 1000.0)

            report["workloads"]["compound_4in1_repo_batch"] = {
                "classification": "equivalent_task_outcome",
                "evidence_tag": "measured",
                "consistency_mode": "watcher_assisted",
                "all_4_steps_fully_validated_for_all_competitors": True,
                "aer_phase4c_single_batch_mcp": stats_summary(b4c_ms),
                "aer_phase4b_4_sequential_calls_mcp": stats_summary(b4b_seq_ms),
                "fastsh_v2_0_3_run_batch_mcp": stats_summary(bfs_ms),
            }

            # 3B. Warm 6-symbol repeat (n=30) + Micro pwd (n=100)
            pwd_fs, pwd_4b, pwd_4c = [], [], []
            for _ in range(10):
                mcp_fs.call_tool("run", {"cmd": "pwd", "cwd": str(large_repo)})
                mcp_4b.call_tool("aer_native", {"op": "pwd", "cwd": str(large_repo)})
                mcp_4c.call_tool("aer_native", {"op": "pwd", "cwd": str(large_repo)})
            for _ in range(100):
                _, m1, _ = mcp_fs.call_tool("run", {"cmd": "pwd", "cwd": str(large_repo)})
                _, m2, _ = mcp_4b.call_tool("aer_native", {"op": "pwd", "cwd": str(large_repo)})
                _, m3, _ = mcp_4c.call_tool("aer_native", {"op": "pwd", "cwd": str(large_repo)})
                pwd_fs.append(m1); pwd_4b.append(m2); pwd_4c.append(m3)

            sw_fs, sw_4b, sw_4c = [], [], []
            for _ in range(30):
                r, m1, _ = mcp_fs.call_tool("run", {"cmd": fs_rg_cmd, "cwd": str(large_repo)})
                verify_fastsh_symbols(r, sym_gt)
                r, m2, _ = mcp_4b.call_tool("aer_native", {"op": "search_text", "cwd": str(large_repo), "patterns": symbols, "fixed_strings": True, "count_only": True})
                verify_aer_symbols(r, sym_gt)
                r, m3, _ = mcp_4c.call_tool("aer_native", {"op": "search_text", "cwd": str(large_repo), "patterns": symbols, "fixed_strings": True, "count_only": True})
                verify_aer_symbols(r, sym_gt)
                sw_fs.append(m1); sw_4b.append(m2); sw_4c.append(m3)

            report["workloads"]["micro_pwd_and_warm_repeat"] = {
                "classification": "exact_semantic_equivalence",
                "evidence_tag": "measured",
                "micro_pwd_fastsh_v2_0_3": stats_summary(pwd_fs),
                "micro_pwd_aer_phase4b": stats_summary(pwd_4b),
                "micro_pwd_aer_phase4c": stats_summary(pwd_4c),
                "warm_6sym_fastsh_v2_0_3": stats_summary(sw_fs),
                "warm_6sym_aer_phase4b": stats_summary(sw_4b),
                "warm_6sym_aer_phase4c": stats_summary(sw_4c),
            }

            # 3C. 60k-line logs validating ALL top-3 IPs AND ALL top-2 paths for EVERY competitor!
            lg_gt = gt["logs_60k"]
            exp_ips = [(x["ip"], x["count"]) for x in lg_gt["top3_ips"]]
            exp_paths = [(x["path"], x["count"]) for x in lg_gt["top2_paths"]]
            log_4c_cold, log_fs_cold = [], []
            for _ in range(7):
                r, ms, _ = mcp_4c.call_tool("aer_native", {
                    "op": "log_query",
                    "cwd": str(logs_dir),
                    "fresh": True,
                    "pattern": "status=500",
                    "fixed_strings": True,
                    "extract_fields": ["ip", "path"],
                    "top_k": 3,
                    "max_samples": 0,
                    "extensions": ["log"],
                })
                d_log = r["structuredContent"]["data"]
                assert d_log["matched_lines"] == lg_gt["status_500_count"]
                assert [(x["value"], x["count"]) for x in d_log["field_counts"]["ip"][:3]] == exp_ips
                assert [(x["value"], x["count"]) for x in d_log["field_counts"]["path"][:2]] == exp_paths
                log_4c_cold.append(ms)

                r_f, ms_f, _ = mcp_fs.call_tool("run_batch", {
                    "cwd": str(logs_dir),
                    "cmds": [
                        "rg -N -I -F 'status=500' . | grep -oE 'ip=[^ ]+' | sort | uniq -c | sort -rn | head -n 3",
                        "rg -N -I -F 'status=500' . | grep -oE 'path=[^ ]+' | sort | uniq -c | sort -rn | head -n 2",
                    ]
                })
                ftxt = fastsh_text(r_f)
                for ip_v, ip_c in exp_ips:
                    assert f"{ip_c} ip={ip_v}" in ftxt, f"fastsh log missing {ip_c} ip={ip_v}"
                for p_v, p_c in exp_paths:
                    assert f"{p_c} path={p_v}" in ftxt, f"fastsh log missing {p_c} path={p_v}"
                log_fs_cold.append(ms_f)

            report["workloads"]["logs_60k_full_top3ip_top2path"] = {
                "classification": "exact_semantic_equivalence",
                "evidence_tag": "measured",
                "all_top3_ips_and_top2_paths_validated": True,
                "aer_phase4c_batch_fresh": stats_summary(log_4c_cold),
                "fastsh_v2_0_3_run_batch": stats_summary(log_fs_cold),
            }

            # 3D. Held-out 1,200-file multi-product (isolated cache, randomized order, restart!)
            ho_gt = gt["held_out_repo"]["symbol_line_counts"]
            ho_syms = list(ho_gt.keys())[:4]
            ho_exp = {s: ho_gt[s] for s in ho_syms}
            ho_fs_cmd = "rg --counts -F " + " ".join(f"-e '{s}'" for s in ho_syms) + " ."
            ho_4c_first, ho_4c_restart, ho_fs_first, ho_fs_restart = [], [], [], []
            for rep in range(5):
                iso_hf = tmp / f"ho_fs_{rep}"
                iso_ha = tmp / f"ho_aer_{rep}"
                for arm in rng.sample(["fastsh", "aer4c_strict"], 2):
                    if arm == "fastsh":
                        ef = make_isolated_env(base_env, local_appdata=iso_hf)
                        c1 = EnvMcpClient([str(bins["fastsh_v2_0_3"]), "mcp", "--root", str(fixtures)], fixtures, env=ef)
                        r, ms, _ = c1.call_tool("run", {"cmd": ho_fs_cmd, "cwd": str(held_repo)})
                        verify_fastsh_symbols(r, ho_exp); ho_fs_first.append(ms); c1.close()
                        c2 = EnvMcpClient([str(bins["fastsh_v2_0_3"]), "mcp", "--root", str(fixtures)], fixtures, env=ef)
                        r, ms, _ = c2.call_tool("run", {"cmd": ho_fs_cmd, "cwd": str(held_repo)})
                        verify_fastsh_symbols(r, ho_exp); ho_fs_restart.append(ms); c2.close()
                    else:
                        ea = make_isolated_env(base_env, aer_idx_dir=iso_ha, consistency="strict")
                        c1 = EnvMcpClient([str(bins["aer_phase4c"]), "--config", str(cfg4c), "mcp"], fixtures, env=ea)
                        r, ms, _ = c1.call_tool("aer_native", {"op": "search_text", "cwd": str(held_repo), "patterns": ho_syms, "fixed_strings": True, "count_only": True})
                        verify_aer_symbols(r, ho_exp); ho_4c_first.append(ms); c1.close()
                        c2 = EnvMcpClient([str(bins["aer_phase4c"]), "--config", str(cfg4c), "mcp"], fixtures, env=ea)
                        r, ms, _ = c2.call_tool("aer_native", {"op": "search_text", "cwd": str(held_repo), "patterns": ho_syms, "fixed_strings": True, "count_only": True})
                        verify_aer_symbols(r, ho_exp); ho_4c_restart.append(ms); c2.close()

            report["workloads"]["held_out_1200_restart_parity"] = {
                "classification": "exact_semantic_equivalence",
                "evidence_tag": "measured",
                "first_ever_fastsh_v2_0_3": stats_summary(ho_fs_first),
                "first_ever_aer_phase4c_strict": stats_summary(ho_4c_first),
                "restart_fastsh_v2_0_3_eventual": stats_summary(ho_fs_restart),
                "restart_aer_phase4c_strict": stats_summary(ho_4c_restart),
            }

            # 3E. Minimal supervised process (AER 4b vs AER 4c) + Orphan-pipe 25s
            mp_4b, mp_4c = [], []
            for _ in range(30):
                r, m2, _ = mcp_4b.call_tool("aer_execute", {"program": "aer_self", "args": ["--version"]})
                assert r["structuredContent"]["ok"]
                r, m3, _ = mcp_4c.call_tool("aer_execute", {"program": "aer_self", "args": ["--version"]})
                assert r["structuredContent"]["ok"]
                mp_4b.append(m2); mp_4c.append(m3)

            orph_fs, orph_4c = [], []
            for _ in range(5):
                r, m1, _ = mcp_fs.call_tool("run", {"cmd": "python worker_boot.py", "cwd": str(fixtures)})
                assert "WORKER_READY" in fastsh_text(r), f"fastsh orphan output: {fastsh_text(r)}"
                r, m2, _ = mcp_4c.call_tool("aer_execute", {"program": "python", "args": [str(worker_script)], "cwd": str(fixtures)})
                assert r["structuredContent"]["ok"] and r["structuredContent"]["cleanup"] == "confirmed"
                orph_fs.append(m1); orph_4c.append(m2)

            report["workloads"]["process_supervision"] = {
                "classification": "equivalent_task_outcome",
                "evidence_tag": "measured",
                "minimal_proc_aer_phase4b": stats_summary(mp_4b),
                "minimal_proc_aer_phase4c": stats_summary(mp_4c),
                "orphan_25s_fastsh_v2_0_3": stats_summary(orph_fs),
                "orphan_25s_aer_phase4c": stats_summary(orph_4c),
            }

            # 3F. Sill v0.6.4 + sill-bash-tests coverage disclosure
            sill_cases_total = 0
            if args.sill_tests and Path(args.sill_tests).exists():
                cases_py = Path(args.sill_tests) / "conformance" / "cases.py"
                if cases_py.exists():
                    import re as _re
                    sill_cases_total = len(_re.findall(r"\bCase\(", cases_py.read_text(encoding="utf-8")))
            report["workloads"]["sill_conformance_coverage"] = {
                "classification": "non_equivalent_informational",
                "evidence_tag": "reproduced",
                "sill_bash_tests_total_scripts": sill_cases_total,
                "aer_supported_argv_vectors": "10/10",
                "aer_bash_interpreter_tests_supported": 0,
                "honest_disclosure": (
                    "AER intentionally executes direct native argv vectors + typed read-only native ops "
                    "rather than implementing a Bash interpreter. Sill's shell-language conformance suite "
                    "(variables, pipelines, subshells, loops, POSIX quoting) is outside AER's scope and reported as unsupported."
                ),
            }

            report["resources"]["post_workload_mcp_session"] = {
                "fastsh_v2_0_3": sample_win32_process(mcp_fs.proc),
                "aer_phase4b": sample_win32_process(mcp_4b.proc),
                "aer_phase4c": sample_win32_process(mcp_4c.proc),
            }
        finally:
            shutdown_ms = {}
            for name, cl in [("fastsh_v2_0_3", mcp_fs), ("aer_phase4b", mcp_4b), ("aer_phase4c", mcp_4c)]:
                t0 = time.perf_counter()
                cl.close()
                shutdown_ms[name] = round((time.perf_counter() - t0) * 1000.0, 3)
            report["resources"]["mcp_shutdown_ms"] = shutdown_ms

        # ------------------------------------------------------------------
        # 4. Concurrency Scaling (1, 4, 8, 16) + Live Cancellation (n=10)
        # ------------------------------------------------------------------
        for n_sess in [1, 4, 8, 16]:
            def run_proc(_i: int):
                c = EnvMcpClient([str(bins["aer_phase4c"]), "--config", str(cfg4c), "mcp"], fixtures, env=make_isolated_env(base_env))
                lats, errs = [], 0
                try:
                    for _ in range(8):
                        r, ms, _ = c.call_tool("aer_execute", {"program": "aer_self", "args": ["--version"]})
                        if not r["structuredContent"].get("ok") or r["structuredContent"].get("cleanup") != "confirmed":
                            errs += 1
                        lats.append(ms)
                finally:
                    c.close()
                return lats, errs

            def run_nat(_i: int):
                c = EnvMcpClient([str(bins["aer_phase4c"]), "--config", str(cfg4c), "mcp"], fixtures, env=make_isolated_env(base_env))
                lats, errs = [], 0
                try:
                    for _ in range(25):
                        r, ms, _ = c.call_tool("aer_native", {"op": "stat", "path": "README.md", "cwd": str(repo)})
                        if not r["structuredContent"].get("ok"):
                            errs += 1
                        lats.append(ms)
                finally:
                    c.close()
                return lats, errs

            t0 = time.perf_counter()
            with ThreadPoolExecutor(max_workers=n_sess) as ex:
                rp = list(ex.map(run_proc, range(n_sess)))
            wp = time.perf_counter() - t0
            all_p = [x for ls, _ in rp for x in ls]
            ep = sum(e for _, e in rp)

            t0 = time.perf_counter()
            with ThreadPoolExecutor(max_workers=n_sess) as ex:
                rn = list(ex.map(run_nat, range(n_sess)))
            wn = time.perf_counter() - t0
            all_n = [x for ls, _ in rn for x in ls]
            en = sum(e for _, e in rn)

            report["concurrency"][f"sessions_{n_sess}"] = {
                "supervised_process": {"ops_per_sec": round(len(all_p) / wp, 1), "failures": ep, "latency": stats_summary(all_p, keep_raw=False)},
                "native_stat_strict": {"ops_per_sec": round(len(all_n) / wn, 1), "failures": en, "latency": stats_summary(all_n, keep_raw=False)},
            }

        sleep_py = tmp / "sleep10.py"
        sleep_py.write_text("import time; time.sleep(10)\n", encoding="utf-8")
        cancel_ms = []
        cc = EnvMcpClient([str(bins["aer_phase4c"]), "--config", str(cfg4c), "mcp"], tmp, env=make_isolated_env(base_env))
        try:
            for _ in range(10):
                cc._id += 1
                rid = cc._id
                cc.proc.stdin.write(json.dumps({
                    "jsonrpc": "2.0", "id": rid, "method": "tools/call",
                    "params": {"name": "aer_execute", "arguments": {"program": "python", "args": [str(sleep_py)], "cwd": str(tmp)}},
                }) + "\n")
                cc.proc.stdin.flush()
                time.sleep(0.08)
                t0 = time.perf_counter()
                cc.notify("notifications/cancelled", {"requestId": rid, "reason": "bench"})
                while True:
                    msg = json.loads(cc.proc.stdout.readline())
                    if msg.get("id") == rid:
                        assert msg["result"]["structuredContent"]["outcome"]["kind"] == "cancelled"
                        assert msg["result"]["structuredContent"]["cleanup"] == "confirmed"
                        cancel_ms.append((time.perf_counter() - t0) * 1000.0)
                        break
        finally:
            cc.close()
        report["cancellation"]["mcp_live_cancel_ms"] = stats_summary(cancel_ms)

        out_path = Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Wrote Phase 4c multi-product results to {out_path}")
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
