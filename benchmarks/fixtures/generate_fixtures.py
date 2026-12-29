#!/usr/bin/env python3
"""Deterministic, reproducible benchmark fixture generator for AER Phase 4a.

Generates isolated benchmark workspaces (never modifying the AER git tree):
- large_repo: 3,500 mixed source files (.py, .rs, .md, .txt) + .gitignore +
  hidden files + binary blobs + known top-3 largest .py files + exact line
  counts for 6 target symbols + initialized git repo with known commit SHA.
- logs_60k: 24 log files x 2,500 lines = 60,000 lines with exact known
  status=500 count, top-3 IPs, and top-2 paths.
- worker_boot.py: orphan-pipe stall fixture (prints WORKER_READY immediately,
  spawns a background descendant sleeping 25s holding stdout/stderr open).
- held_out_repo: 1,200 mixed files with independent ground truth never used
  during development profiling.
- ground_truth.json: exact expected values for automated verification.
"""

from __future__ import annotations

import argparse
import collections
import json
import os
import random
import shutil
import subprocess
import sys
from pathlib import Path


SYMBOLS = [
    "AER_SYMBOL_QUERYSET_EXEC",
    "AER_SYMBOL_MIGRATION_GRAPH",
    "AER_SYMBOL_ROUTER_RESOLVE",
    "AER_SYMBOL_SCHEMA_EDITOR",
    "AER_SYMBOL_TEMPLATE_PARSE",
    "AER_SYMBOL_CACHE_BACKEND",
]

HELD_OUT_SYMBOLS = [
    "HELDOUT_TOKEN_PARSER",
    "HELDOUT_SCHEDULER_TICK",
    "HELDOUT_STORAGE_COMPACT",
    "HELDOUT_NETWORK_RETRY",
    "HELDOUT_EVENT_PIPELINE",
    "HELDOUT_METRICS_FLUSH",
]


def init_git_repo(repo_dir: Path) -> str:
    env = os.environ.copy()
    env.update(
        {
            "GIT_AUTHOR_NAME": "AER Benchmark",
            "GIT_AUTHOR_EMAIL": "bench@aer.local",
            "GIT_COMMITTER_NAME": "AER Benchmark",
            "GIT_COMMITTER_EMAIL": "bench@aer.local",
            "GIT_AUTHOR_DATE": "2026-12-01T00:00:00Z",
            "GIT_COMMITTER_DATE": "2026-12-01T00:00:00Z",
        }
    )
    subprocess.run(["git", "init", "-q", "-b", "main"], cwd=repo_dir, check=True, env=env)
    subprocess.run(["git", "add", "."], cwd=repo_dir, check=True, env=env)
    subprocess.run(
        ["git", "commit", "-q", "-m", "benchmark fixture snapshot"],
        cwd=repo_dir,
        check=True,
        env=env,
    )
    sha = subprocess.check_output(
        ["git", "rev-parse", "--short=7", "HEAD"], cwd=repo_dir, text=True
    ).strip()
    return sha


def generate_repo(
    root: Path,
    seed: int,
    total_files: int,
    symbols: list[str],
    make_git: bool = True,
) -> dict:
    rng = random.Random(seed)
    root.mkdir(parents=True, exist_ok=True)
    (root / ".gitignore").write_text("ignored_build/\n*.ignored\n", encoding="utf-8")

    # Ignored directory & hidden files to test ignore/hidden correctness.
    ign_dir = root / "ignored_build"
    ign_dir.mkdir(exist_ok=True)
    for i in range(25):
        (ign_dir / f"gen_{i}.py").write_text(f"# {symbols[0]}\n" * 5, encoding="utf-8")
    (root / ".hidden_meta.txt").write_text(f"hidden {symbols[0]}\n", encoding="utf-8")
    (root / "blob.bin").write_bytes(b"\x00\x01\x02BINARY" + symbols[0].encode() + b"\x00\xff")

    subdirs = [f"pkg_{i:02d}/sub_{j:02d}" for i in range(10) for j in range(5)]
    for sd in subdirs:
        (root / sd).mkdir(parents=True, exist_ok=True)

    symbol_counts = {s: 0 for s in symbols}
    py_line_counts: list[tuple[str, int]] = []
    non_ignored_files = 1  # .gitignore (visible non-hidden? no, hidden) -> track tracked files carefully
    non_ignored_non_hidden_files = 1  # blob.bin
    py_count = 0

    # 3 deliberately largest .py files (deterministic top-3).
    large_specs = [
        ("pkg_00/sub_00/query.py", 3145),
        ("pkg_01/sub_01/fields_init.py", 2978),
        ("pkg_02/sub_02/options.py", 2952),
    ]
    for rel, nlines in large_specs:
        lines = [f"def line_fn_{k}(): return {k}\n" for k in range(nlines)]
        # Plant deterministic symbol hits in known lines.
        lines[10] = f"# {symbols[0]} primary\n"
        symbol_counts[symbols[0]] += 1
        lines[20] = f"# {symbols[5]} hotspot\n"
        symbol_counts[symbols[5]] += 1
        (root / rel).write_text("".join(lines), encoding="utf-8")
        py_line_counts.append((rel, nlines))
        py_count += 1
        non_ignored_non_hidden_files += 1

    remaining = total_files - len(large_specs)
    exts = [".py", ".py", ".py", ".rs", ".md", ".txt"]
    for idx in range(remaining):
        sd = subdirs[idx % len(subdirs)]
        ext = exts[idx % len(exts)]
        rel = f"{sd}/mod_{idx:04d}{ext}"
        nlines = rng.randint(15, 90)
        lines = [f"// entry {idx} row {r} value={r * 3}\n" for r in range(nlines)]
        # Deterministically sprinkle symbols with known frequencies.
        if idx % 500 == 7:
            lines[2] = f"ref = '{symbols[0]}'\n"
            symbol_counts[symbols[0]] += 1
        if idx == 123:
            lines[3] = f"ref = '{symbols[1]}'\n"
            symbol_counts[symbols[1]] += 1
        if idx == 456:
            lines[4] = f"ref = '{symbols[2]}'\n"
            symbol_counts[symbols[2]] += 1
        if idx % 600 == 19:
            lines[5] = f"ref = '{symbols[3]}'\n"
            symbol_counts[symbols[3]] += 1
        if idx % 700 == 31:
            lines[6] = f"ref = '{symbols[4]}'\n"
            symbol_counts[symbols[4]] += 1
        if idx % 110 == 5:
            lines[7] = f"ref = '{symbols[5]}'\n"
            symbol_counts[symbols[5]] += 1
        # Add Unicode content in a subset of files.
        if idx % 200 == 0:
            lines.append("# Unicode verification: 日本語 café naïve 🚀\n")
            nlines += 1

        (root / rel).write_text("".join(lines), encoding="utf-8")
        non_ignored_non_hidden_files += 1
        if ext == ".py":
            py_count += 1
            py_line_counts.append((rel, nlines))

    py_line_counts.sort(key=lambda x: (-x[1], x[0]))
    short_sha = init_git_repo(root) if make_git else None

    return {
        "root": str(root),
        "total_visible_files": non_ignored_non_hidden_files,
        "py_files": py_count,
        "top3_py_by_lines": [{"file": f, "lines": l} for f, l in py_line_counts[:3]],
        "symbol_line_counts": symbol_counts,
        "git_short_sha": short_sha,
    }


def generate_logs(log_dir: Path, seed: int) -> dict:
    rng = random.Random(seed)
    log_dir.mkdir(parents=True, exist_ok=True)
    ips = [
        "10.24.0.11",
        "10.24.0.42",
        "10.24.0.77",
        "10.24.1.5",
        "10.24.1.9",
        "10.24.2.18",
        "10.24.3.99",
    ]
    ip_weights_500 = [38, 29, 19, 6, 4, 2, 2]
    paths = [
        "/api/v2/checkout",
        "/api/v2/orders",
        "/api/v2/search",
        "/api/v2/profile",
        "/healthz",
    ]
    path_weights_500 = [48, 32, 10, 8, 2]

    total_lines = 0
    status_500_count = 0
    ip_500 = collections.Counter()
    path_500 = collections.Counter()

    for fidx in range(24):
        out_lines = []
        for lidx in range(2500):
            total_lines += 1
            r = rng.random()
            if r < 0.0318:
                status = 500
                ip = rng.choices(ips, weights=ip_weights_500, k=1)[0]
                path = rng.choices(paths, weights=path_weights_500, k=1)[0]
                status_500_count += 1
                ip_500[ip] += 1
                path_500[path] += 1
            elif r < 0.12:
                status = 404
                ip = rng.choice(ips)
                path = rng.choice(paths)
            else:
                status = 200
                ip = rng.choice(ips)
                path = rng.choice(paths)
            out_lines.append(
                f"2026-12-29T{fidx:02d}:{(lidx // 60) % 60:02d}:{lidx % 60:02d}Z "
                f"level={'ERROR' if status == 500 else 'INFO'} "
                f"status={status} ip={ip} path={path} latency_ms={rng.randint(2, 450)}\n"
            )
        (log_dir / f"service_{fidx:02d}.log").write_text("".join(out_lines), encoding="utf-8")

    return {
        "dir": str(log_dir),
        "files": 24,
        "total_lines": total_lines,
        "status_500_count": status_500_count,
        "top3_ips": [{"ip": k, "count": v} for k, v in ip_500.most_common(3)],
        "top2_paths": [{"path": k, "count": v} for k, v in path_500.most_common(2)],
    }


def generate_worker_boot(out_dir: Path) -> Path:
    script = out_dir / "worker_boot.py"
    script.write_text(
        "import subprocess, sys\n"
        "if len(sys.argv) > 1 and sys.argv[1] == '--child':\n"
        "    import time\n"
        "    time.sleep(25)\n"
        "    sys.exit(0)\n"
        "subprocess.Popen([sys.executable, __file__, '--child'], stdout=sys.stdout, stderr=sys.stderr)\n"
        "print('WORKER_READY', flush=True)\n",
        encoding="utf-8",
    )
    return script


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", required=True, help="Output directory for generated fixtures")
    parser.add_argument("--force", action="store_true", help="Regenerate even if output exists")
    args = parser.parse_args()

    out = Path(args.out).resolve()
    gt_path = out / "ground_truth.json"
    if gt_path.is_file() and not args.force:
        print(f"Fixtures already present at {out} (pass --force to regenerate)")
        return 0

    if out.exists():
        def _clear_readonly(func, path, _exc):
            os.chmod(path, 0o700)
            func(path)
        shutil.rmtree(out, onexc=_clear_readonly)
    out.mkdir(parents=True, exist_ok=True)

    large_repo = generate_repo(out / "large_repo", seed=20261229, total_files=3500, symbols=SYMBOLS, make_git=True)
    held_out_repo = generate_repo(out / "held_out_repo", seed=99887766, total_files=1200, symbols=HELD_OUT_SYMBOLS, make_git=True)
    logs_60k = generate_logs(out / "logs_60k", seed=20261230)
    worker_boot = generate_worker_boot(out)

    gt = {
        "schema_version": "aer-bench-fixtures-v1",
        "large_repo": large_repo,
        "held_out_repo": held_out_repo,
        "logs_60k": logs_60k,
        "worker_boot_script": str(worker_boot),
    }
    gt_path.write_text(json.dumps(gt, indent=2) + "\n", encoding="utf-8")
    print(f"Generated deterministic fixtures at {out}")
    print(json.dumps(gt, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
