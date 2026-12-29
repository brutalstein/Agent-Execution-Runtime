# AER Phase 4a — Empirical Comparative Performance Report

> **Evidence Status**: All numbers below were measured locally on Windows 11 Pro (`10.0.26300`, `x86_64`, AMD Ryzen 9 8945HX 16C/32T, 31,968 MB RAM, Rust `1.101.0` `--release --locked`) on `2026-12-29`. Linux, macOS, and Windows ARM64 native execution remain `unverified` locally until the four-platform CI matrix completes. Live LLM API agent runs remain `unexecuted` (no private `~/.gemini/config` mutation or unauthorized model quota spend); deterministic engine evaluations of the 25-check 3-track agent workload are `measured`.

## 1. Pinned Subjects & Raw Evidence Files

| Subject | Version / Commit SHA | License | Binary Size (`x86_64` Windows) | Evidence Tag |
| --- | --- | --- | ---: | --- |
| **AER Phase 4a (optimized)** | Branch `feat/phase-4a-competitive-performance` | MIT | `4.23 MiB` (`4,437,504 B`) | `measured` |
| **AER Phase 3b (frozen baseline)** | `e7561158` (includes `db16bbe1`) | MIT | `1.64 MiB` (`1,717,248 B`) | `measured` |
| **Fastsh** (`QwinkleTee/fastsh`) | `v2.0.3` (`a7e48b6962de662028d938dd613a7c57643caae6`) | MIT | `20.16 MiB` (`21,136,384 B`) | `reproduced` |
| **RTK** (`rtk-ai/rtk`) | `0.43.0` (git `71ee8894753c3069f1d7170af8018e20cae2e998`) | Apache-2.0 (+ BUSL-1.1) | `8.51 MiB` (`8,919,040 B`) | `reproduced` |
| **Sill** (`lemonadesaltbagel/sill`) | `v0.6.4` (`1a55a15d83027b9bd5dd9aafacf22f9c07696f0e`) | MIT / Apache-2.0 | `25.52 MiB` (`26,762,240 B`) | `reproduced` |
| **Direct native / OS shells** | `std::process::Command`, `cmd.exe /C`, PowerShell 5.1 `-NoProfile` | OS built-in | N/A | `measured` |

Raw machine-readable evidence files:
- `benchmarks/results/phase3b-frozen-baseline.json`
- `benchmarks/results/fastsh-reproduction.json`
- `benchmarks/results/rtk-reproduction.json`
- `benchmarks/results/sill-reproduction.json`
- `benchmarks/results/independent-suite.json`
- `benchmarks/results/agent-task-eval.json`

---

## 2. Scorecard A — Execution Performance (`measured` / `reproduced`)

### A1. Native Acceleration, Repository Search & Log Analytics (Live MCP stdio JSON-RPC)

All runs validated against exact deterministic ground truth (`3,501`-file repository with `.gitignore`, hidden files, binary blobs, and Unicode; `60,000`-line 24-file log corpus; `worker_boot.py` 25s orphan-pipe child).

| Workload | Stock Shell (`cmd.exe` / PS 5.1) | Direct Native | Fastsh v2.0.3 (MCP) | AER Phase 3b (MCP) | **AER Phase 4a (MCP)** | Status & Notes |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| **Micro `pwd`** (`n=100`, median / p95) | `10.07 ms` (`cmd`) / `174.31 ms` (PS 5.1) | N/A | `0.420 ms` / `0.570 ms` | `unsupported` (no native op) | **`0.348 ms` / `0.488 ms`** | `measured` — **1.21× faster than Fastsh**, **501× faster than PS 5.1** |
| **Find `.py` files (3,500 files, COLD)** | `unavailable` | `unavailable` | `24.57 ms` | `unsupported` | **`11.76 ms`** | `measured` — **2.09× faster than Fastsh cold** |
| **Find `.py` files (3,500 files, WARM)** | `unavailable` | `unavailable` | `2.79 ms` | `unsupported` | **`0.968 ms`** | `measured` — **2.88× faster than Fastsh warm** |
| **6-symbol search (3,500 files, COLD)** | `unavailable` | `unavailable` | **`23.81 ms`** | `unsupported` | `56.52 ms` | `measured` — Fastsh cold scanner remains 2.37× faster (see §6) |
| **6-symbol search (3,500 files, WARM)** | `unavailable` | `unavailable` | `2.01 ms` | `unsupported` | **`0.519 ms`** | `measured` — **3.87× faster than Fastsh warm** |
| **Top-3 largest `.py` files (COLD)** | `unavailable` | `unavailable` | `127.44 ms` | `unsupported` | **`33.69 ms`** | `measured` — **3.78× faster than Fastsh cold** |
| **Top-3 largest `.py` files (WARM)** | `unavailable` | `unavailable` | `108.85 ms` | `unsupported` | **`0.626 ms`** | `measured` — **174× faster than Fastsh warm** |
| **60k-line logs (24 files, COLD)** | `unavailable` | `unavailable` | `15.30 ms` *(count only)* | `unsupported` | **`9.54 ms`** *(count + top-3 IPs)* | `measured` — **1.60× faster cold while computing richer analytics** |
| **60k-line logs (24 files, WARM)** | `unavailable` | `unavailable` | `2.89 ms` *(count only)* | `unsupported` | **`0.442 ms`** *(count + top-3 IPs)* | `measured` — **6.55× faster warm** |
| **Git HEAD short SHA** | `unavailable` | `37.29 ms` (`git.exe`) | `50.91 ms` (`git.exe`) | `49.07 ms` (`git.exe`) | **`0.666 ms` cold / `0.375 ms` warm** | `measured` — **99× faster than direct `git.exe`, 136× faster than Fastsh** |
| **Orphan-pipe stall (25s child)** | ~25,000 ms stall | ~25,000 ms stall | `82.39 ms` | `49.71 ms` | **`51.31 ms`** | `measured` — **1.61× faster than Fastsh**, verified `Cleanup::Confirmed` |
| **Minimal native process (`aer --version`)** | `17.65 ms` (`cmd`) | `5.48 ms` | `unavailable` | `6.94 ms` (`1,525 B` wire) | **`7.34 ms` (`869 B` wire)** | `measured` — `-43.0%` MCP wire bytes; parity latency |
| **Held-out 1,200-file search (4 symbols)** | `unavailable` | `unavailable` | `untested` | `unsupported` | **`26.50 ms` cold / `0.466 ms` warm** | `measured` (held-out fixture, never used during tuning) |
| **Held-out 51-line `read_file`** | `unavailable` | `unavailable` | `untested` | `unsupported` | **`0.593 ms` cold / `0.380 ms` warm** | `measured` (held-out fixture) |

### A2. Context-Efficiency & RTK Reproduction (`measured` bytes / `estimated` tokens)

> Token counts below are **explicit estimates** (`bytes / 4`), not billed LLM provider token telemetry (`unavailable` without live API runs).

| Workload | Direct Native | RTK 0.43.0 | AER Phase 3b (MCP `exact`) | AER Phase 4a (MCP `exact`) | **AER Phase 4a (MCP `digest`)** | Fidelity & Notes |
| --- | --- | --- | --- | --- | --- | --- |
| **`git log -n 20`** (`5,428 B` raw) | `42.57 ms`, `5,428 B` (`~1,357 est. tok`) | `105.51 ms`, `2,635 B` (`-51.5%`) | `48.73 ms`, `12,739 B` wire | `49.02 ms`, `6,402 B` wire (`-49.7%` vs 3b) | **`49.49 ms`, `2,025 B` out (`-62.7%`), `2,930 B` wire (`-77.0%` vs 3b)** | `measured` latency/bytes, `estimated` tokens — **2.13× faster than RTK** with deeper reduction |
| **`git status`** (`995 B` raw) | `42.30 ms`, `995 B` | `158.91 ms`, `565 B` (`-43.2%`) | N/A | N/A | **`53.12 ms`, `458 B` out (`-54.0%`)** | `measured` — **2.99× faster than RTK** with stronger reduction |
| **Failing 120-test `cargo test` (`5,288 B` raw)** | `5,288 B` | `unavailable` *(requires live cargo wrapper)* | `13,187 B` wire | `6,556 B` wire (`-50.3%` lossless) | **`912 B` out (`-82.8%`), `1,984 B` wire (`-85.0%` vs 3b)** | `measured` — **5/5 required failure assertions recalled**; raw `query_output` recovery in **`0.173 ms`** |
| **MCP `tools/list` schema wire size** | N/A | N/A | `2,671 B` (4 tools) | N/A | **`5,067 B` (5 tools)** vs Fastsh `5,380 B` (3 tools) | `measured` — compact schema smaller than Fastsh |

### A3. Sill v0.6.4 Compatibility Reference (Semantic Correctness Separate from Latency)

| Subject | Semantic Conformance (`10` Windows argv/Unicode/metachar vectors) | Median Latency | Status |
| --- | :---: | ---: | --- |
| **Sill `v0.6.4` (`sill.exe -c`)** | **10 / 10** | `162.95 ms` | `reproduced` |
| **AER Phase 3b (MCP)** | **10 / 10** | `44.94 ms` | `measured` |
| **AER Phase 4a (MCP)** | **10 / 10** | **`47.61 ms`** (`3.42×` faster than Sill CLI) | `measured` |

---

## 3. Scorecard B — Agent Workload Evaluation

| Metric | AER Phase 4a (Deterministic Engine Eval, Cold) | AER Phase 4a (Deterministic Engine Eval, Warm) | Live Antigravity + Model Sessions |
| --- | ---: | ---: | --- |
| **25-Check 3-Track Objective Score** | **25 / 25 (`100%`)** (`measured`) | **25 / 25 (`100%`)** (`measured`) | `unexecuted` (opt-in live session required) |
| **Total Engine Duration** | `240.47 ms` (`measured`) | **`64.29 ms`** (`measured`) | `unexecuted` |
| **Tool Calls** | `9` (`measured`) | `9` (`measured`) | `unexecuted` |
| **Total MCP Wire Bytes** | `9,403 B` (`measured`) | `9,434 B` (`measured`) | `unexecuted` |
| **Actual LLM Input/Output Tokens & API Cost** | `unavailable` | `unavailable` | `unexecuted` |
| **Antigravity Discovery (`aer integrations doctor`)** | `agy 1.6.4` detected (`measured`) | `agy 1.6.4` detected (`measured`) | `measured` (`~/.gemini/config/mcp_config.json`) |

---

## 4. Scorecard C — Resource Efficiency, Concurrency & Reliability (`measured`)

### Concurrency Scaling (Independent MCP Sessions on Windows 11 16C/32T)

| Concurrent Sessions | Supervised Process (`aer --version`) Throughput | Process Median / p95 | Native Op (`stat`) Throughput | Native Median / p95 | Cleanup / Quarantine Failures |
| ---: | ---: | ---: | ---: | ---: | :---: |
| **1** | `82.5 ops/s` | `6.92 ms` / `7.36 ms` | `673.0 ops/s` | `0.432 ms` / `0.508 ms` | **0** |
| **2** | `137.5 ops/s` | `8.86 ms` / `9.65 ms` | `1,195.4 ops/s` | `0.578 ms` / `0.728 ms` | **0** |
| **4** | `215.9 ops/s` | `11.83 ms` / `12.67 ms` | `2,125.3 ops/s` | `0.699 ms` / `0.866 ms` | **0** |
| **8** | `283.0 ops/s` | `19.44 ms` / `20.94 ms` | `3,193.7 ops/s` | `1.024 ms` / `1.511 ms` | **0** |
| **16** | **`307.3 ops/s`** | `37.59 ms` / `40.60 ms` | **`3,685.0 ops/s`** | `2.062 ms` / `3.115 ms` | **0** |

*Note: Per-session process scaling reflects Windows OS process-creation serialization across 16 independent `aer mcp` hosts, not centralized cross-process scheduling.*

- **Live MCP cancellation latency**: `11.15 ms` median (`2.74 ms` min, `16.14 ms` max, `n=5`, `measured`).
- **Cache hit rate on steady-state held-out reads**: `80 / 82` (`97.6%`), `0` watcher overflows, `3,633 B` resident cache bytes (`measured`).
- **Randomized mutation cache verification (`25` randomized create/mutate/delete steps)**: **0 stale hits** across `find_files`, `search_text`, and `read_file` (`measured`).

---

## 5. Scorecard D — Engineering, Security & Compatibility Matrix

| Dimension | AER Phase 4a | Fastsh v2.0.3 | RTK 0.43.0 | Sill v0.6.4 |
| --- | --- | --- | --- | --- |
| **Supported Platforms** | Windows x64/ARM64, Linux, macOS *(Windows x64 locally verified; Linux/macOS/ARM64 require CI)* | Windows x64/ARM64 only | Linux, macOS, Windows | Windows x64 only |
| **Supported AI Clients** | Antigravity, Claude Code (+opt-in hook), Codex, Cursor, OpenCode | 24 clients (MCP + hooks/rules) | 18 clients (hooks/plugins/rules) | Claude Code, Codex, OpenCode, Gemini CLI, MCP |
| **Execution Model** | Direct native argv (no shell rewriting) + typed read-only native ops | Built-in shell interpreter (`deno_task_shell`) + 59 POSIX built-ins | Shell proxy / PreToolUse rewriter | Full Bash interpreter (`brush` fork) + GNU/uutils |
| **Output Fidelity** | Default `exact` lossless + explicit `compact`/`digest` + queryable raw retention | Distilled / truncated inline caps | Lossy command filters (+ `rtk recall`) | Full shell stdout/stderr |
| **Resource Governance** | Windows Job Objects (process/memory/CPU caps + UI hardening) & Linux cgroup v2 | Windows Job Objects (`KILL_ON_JOB_CLOSE`) | None | Windows Job Objects |
| **Cleanup Verification** | Verified handle snapshot + `Cleanup::Confirmed` + fail-closed quarantine | IOCP + 150ms pipe close | Inherited from host | Job Object + background job tracking |
| **Binary Footprint** | `4.23 MiB` | `20.16 MiB` | `8.51 MiB` | `25.52 MiB` |
| **Core Safety (`unsafe`)** | `unsafe_code = "forbid"` in `protocol`, `runtime`, and `cli`; narrow audited FFI in OS backends only | Mixed Win32 FFI in single crate | Safe Rust CLI | Vendored C/GNU/uutils + Win32 FFI |

---

## 6. Evidence-Driven Iteration Log & Honest Remaining Gaps

### What Iteration 2 Fixed (Measured Impact)
Profiling Round 1 exposed two hot-path bottlenecks:
1. `dispatch_native_tool` was calling `authorized_workspaces()` + `WorkspaceGuard::new()` + `config_digest_hex()`, triggering 2× config loads and ~12 NTFS `fs::canonicalize()` syscalls per `aer_native` call. Caching the pre-canonicalized `Arc<WorkspaceGuard>` and config SHA-256 digest inside `SessionSnapshot` cut `micro_pwd` from `1.141 ms` -> **`0.348 ms` (3.28× faster)** and warm repo search from `1.575 ms` -> **`0.519 ms` (3.03× faster)**.
2. Cold directory scans were invoking redundant `fs::symlink_metadata` + `fs::metadata` syscalls per file and allocating/decoding UTF-8 before pattern matching. Switching to zero-syscall `ignore::DirEntry::path_is_symlink()`, reusable per-worker read buffers, and raw-byte SIMD `AhoCorasick::find` fast-reject cut cold `find_files` from `41.49 ms` -> **`11.76 ms` (3.53× faster)**, cold 6-symbol search from `106.09 ms` -> **`56.52 ms` (1.88× faster)**, and cold top-3 line counting from `59.13 ms` -> **`33.69 ms` (1.76× faster)**.
3. The 16-session concurrency stress test caught a real Windows kernel teardown race (`ERROR_ACCESS_DENIED` / transient PID mismatch in `Child::member_handles`), fixed with a bounded fail-closed retry loop that achieved **0/128 cleanup failures** at 16 concurrent sessions.

### Honest Remaining Gaps & Technical Path Forward
1. **Cold 3,500-file multi-pattern content search (`56.52 ms` vs Fastsh `23.81 ms`)**: Fastsh pre-warms/populates its shared RAM file cache or uses specialized Windows Win32 overlapped/file-table reads during cold walks. Technical path: add optional memory-mapped / Win32 `FILE_FLAG_SEQUENTIAL_SCAN` reads + optional warm file-content slab cache shared across `find_files`/`search_text`/`count_lines` within the same workspace watcher generation.
2. **Live Antigravity + Model end-to-end paired agent runs**: Automated scripts and objective 25-check scorer are ready (`benchmarks/agent_tasks/`), but live LLM sessions were intentionally not executed automatically to respect user model quota and private `~/.gemini/config/mcp_config.json`.
3. **Cross-platform native verification**: Linux, macOS, and Windows ARM64 require running the four-platform CI workflow before claiming cross-platform parity.

---

## 7. Reproducing All Results

```powershell
# 1. Build release binary
cargo build --workspace --release --locked

# 2. Generate deterministic benchmark fixtures
python benchmarks/fixtures/generate_fixtures.py --out <FIXTURES_DIR> --force

# 3. Run competitor reproductions, independent suite, and 25-check deterministic eval
python benchmarks/competitors/fastsh/reproduce_fastsh.py --fixtures <FIXTURES_DIR> --aer target/release/aer.exe --aer3b <AER3B_EXE> --fastsh <FASTSH_EXE> --out benchmarks/results/fastsh-reproduction.json
python benchmarks/competitors/rtk/reproduce_rtk.py --repo . --aer target/release/aer.exe --aer3b <AER3B_EXE> --rtk rtk --out benchmarks/results/rtk-reproduction.json
python benchmarks/competitors/sill/reproduce_sill.py --aer target/release/aer.exe --aer3b <AER3B_EXE> --sill <SILL_EXE> --out benchmarks/results/sill-reproduction.json
python benchmarks/independent/run_independent_suite.py --fixtures <FIXTURES_DIR> --aer target/release/aer.exe --out benchmarks/results/independent-suite.json
python benchmarks/agent_tasks/run_antigravity_eval.py --fixtures <FIXTURES_DIR> --aer target/release/aer.exe --out benchmarks/results/agent-task-eval.json
```
