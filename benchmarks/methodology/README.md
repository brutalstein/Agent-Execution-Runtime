# AER Phase 4a Frozen Benchmark Methodology & Acceptance Criteria

This specification is frozen **prior** to Phase 4a production optimizations. All subsequent optimizations are measured against these immutable rules, fixtures, and pinned competitor baselines.

## 1. Benchmark Host & Toolchain Ledger

- **OS**: Microsoft Windows 11 Pro (`10.0.26300`, `x86_64`)
- **CPU**: AMD Ryzen 9 8945HX with Radeon Graphics (16 physical cores / 32 logical threads)
- **RAM**: 31,968 MB
- **Rust Toolchain**: `rustc 1.101.0 (4fe83d837 2026-12-22)`, `cargo 1.101.0 (6b5fa4792 2026-12-16)` (`--release --locked`)
- **Antigravity Surface**: `agy` CLI `1.6.4` (`C:\Users\cenke\AppData\Local\agy\bin\agy.exe`)

## 2. Pinned Competitor & Baseline Versions

| Subject | Repository / Binary | Pinned Version / Commit SHA | License |
| --- | --- | --- | --- |
| **Phase 3b AER (frozen)** | `brutalstein/Agent-Execution-Runtime` | `e756115891ff6c9070fcf7a27ca934b17d95d337371c4c5be0cbcf5152c34364` (includes `db16bbe`) | MIT |
| **Fastsh** | `https://github.com/QwinkleTee/fastsh` | `a7e48b6962de662028d938dd613a7c57643caae6` (`v2.0.3`, 2026-12-23) | MIT |
| **RTK** | `https://github.com/rtk-ai/rtk` | Installed `rtk 0.43.0`; git `71ee8894753c3069f1d7170af8018e20cae2e998` (2026-12-26) | Apache-2.0 (+ BUSL-1.1 engine) |
| **Sill** | `https://github.com/lemonadesaltbagel/sill` | `1a55a15d83027b9bd5dd9aafacf22f9c07696f0e` (`v0.6.4`, 2026-11-04) | MIT/Apache-2.0 |
| **Direct native** | `std::process::Command` | OS native process launch | N/A |
| **Ordinary shell** | `cmd.exe /C` & PowerShell 5.1 `-NoProfile` | Windows 11 built-in shells | N/A |

## 3. Measurement Discipline

1. **Release builds only** (`--release --locked`).
2. **Paired & interleaved sampling** for head-to-head execution benchmarks so OS thermal, Defender, and background-load drift affect all arms symmetrically.
3. **Warmup & Sample Counts**:
   - Inexpensive micro/native operations: >= 10 warmups, >= 100 measured samples.
   - Process/repository/log workloads: >= 5 warmups, >= 30 measured samples (or >= 10 independent repetitions for large multi-thousand-file cold walks).
4. **Full distribution reporting**: min, median, p95, p99, max, IQR/stddev, and exact error/failure counts (failures are NEVER discarded).
5. **Correctness validation on EVERY measured run**: exact stdout/count/exit-code/ground-truth verification inside the timed benchmark harness.
6. **Cold vs. Warm separation**: Cold cache (fresh process / cleared cache) and warm cache are ALWAYS measured and reported separately.
7. **Token & Output Accounting**:
   - Wire payload bytes (`content` + `structuredContent` JSON-RPC frame size) are measured directly.
   - Byte/character reductions are labeled explicitly as byte/char metrics; token estimates (`chars / 4` or tokenizer-based) are labeled `estimated`; actual model API token usage is labeled `measured` ONLY when reported by a real model runtime and `unavailable` otherwise (never zero).

## 4. Frozen Workload Suites

### A. Competitor Reproduction Suites
1. **Fastsh reproduction** (`benchmarks/competitors/fastsh/`):
   - Mixed native micro-commands (50-op sweep & single `pwd`/`basename`/`stat`/`wc -l`).
   - Repository file discovery & search on deterministic 3,000+ file multi-language synthetic repo (and `Agent-Execution-Runtime` repo), both cold and warm.
   - Multi-pattern symbol counts across repository (6 literal patterns).
   - 60,000-line multi-file (24 files) structured log analytics (`status=500` count, top 3 IPs, top 2 paths).
   - Orphaned descendant holding stdout/stderr pipes (`worker_boot` 25s sleep child).
   - Batch execution (parallel read-only batch).
2. **RTK reproduction** (`benchmarks/competitors/rtk/`):
   - `git status`, `git diff`, `git log`, `cargo test` (passing & failing), `cargo clippy` / build failure diagnostics.
   - Measures BOTH wall-clock latency AND output byte/estimated-token reduction AND diagnostic fidelity (whether all failing test names, assertions, file:line locations, and exit codes survive compression).
3. **Sill compatibility reference** (`benchmarks/competitors/sill/`):
   - Semantic correctness vectors from `sill/spec/argv-test-vectors.json` (Windows CRT quoting, backslashes, embedded quotes, Unicode, empty args, metacharacters) + exit code / binary stream fidelity.

### B. Independent Neutral Suite (`benchmarks/independent/`)
- **Dev set** (used during profiling/iteration) and **Held-out set** (frozen fixtures never tuned against) covering:
  - Micro: process launch, path ops, stat, read line range, line counting, MCP wire serialization.
  - Repository: small (50 files), medium (500 files), large (4,000 files) with `.gitignore`, hidden files, binary blobs, UTF-8/CRLF/LF, and symlinks.
  - Development: test failure extraction, build error diagnosis, multi-file search, log triage.
  - Reliability: cancellation latency, timeout enforcement, heavy stdout/stderr flood, binary preservation, concurrent mutations during active cache reads (zero stale reads allowed!), descendant cleanup, malformed JSON-RPC frames.
  - Concurrency scaling: 1, 2, 4, 8, and 16 concurrent sessions.

### C. Graded Agent Tasks (`benchmarks/agent_tasks/`)
- Predeclared multi-track tasks with deterministic `ground_truth.json` assertions, repository state checks, and automated scorer (`score_agent_run.py`).

## 5. Frozen Acceptance Criteria

- **Correctness**: 100% pass on all unit, supervisor, handle-leak, differential, randomized cache-mutation, and MCP protocol tests; 0 stale cache hits; 0 false-success outcomes.
- **Native acceleration**: Sub-millisecond warm native ops via MCP (`< 1 ms` median for micro ops; competitive with Fastsh on warm repo search and log analytics).
- **Process execution**: Preserve or improve Phase 3b warm/MCP process latency (`~6-7 ms` on minimal native process) while adding O(1) warm authorized-cwd support.
- **Context efficiency**: >= 50% reduction in MCP wire overhead for `2025-06-18`+ responses (eliminating JSON duplication), plus >= 60% reduction on verbose test/build/log outputs in explicit `digest` mode with 100% failure-evidence recall and retained raw output recovery.
- **Concurrency**: Higher throughput across 4/8/16 concurrent sessions with fair bounded queuing and sub-50ms cancellation responsiveness.

---

## 6. Phase 4b Frozen Protocol Addendum (`phase4b-protocol.json`)

Phase 4b freezes stricter evaluation rules in `benchmarks/methodology/phase4b-protocol.json` prior to final evaluation:
- **Clean official competitor binaries**: Fastsh `v2.0.3`, RTK `v1.4.0` (upgraded from `0.43.0`), unmodified Sill `v0.6.4`, ripgrep `16.0.0`, and fd `10.5.2`, plus frozen AER Phase 3b (`e7561158`) and AER Phase 4a (`37421711`).
- **Explicit 5-tier comparison taxonomy**: `exact_semantic_parity`, `equivalent_task_outcome`, `feature_specific`, `non_equivalent_informational`, and `unsupported`.
- **True-cold separation**: Fastsh's persisted disk trigram index (`%LOCALAPPDATA%\fastsh\cache\idx\*.fidx`) is explicitly cleared before true-cold runs and measured separately as `feature_specific` disk-warm.
- **Equal sample counts & full statistical reporting**: Median, p95, p99, mean, stdev, IQR, 95% CI, raw timing preservation, and Win32 Peak RSS / CPU / Handle Count telemetry.
- **Genuine isolated Antigravity multi-arm experiments**: `benchmarks/agent_tasks/run_real_antigravity_pilot.py` runs fresh isolated `agy --no-server` sessions with project-local `.agents/mcp_config.json`, recording provider-reported input/output/cache-read/total tokens, actual tool selection, natural vs. guided coverage, and machine-checkable ground-truth scoring.
- **Automated report generation**: `benchmarks/harness/generate_report.py` renders `benchmarks/results/REPORT.md` directly from machine-readable JSON files.
