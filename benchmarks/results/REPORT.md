# AER Phase 4c — Agent-Native Intelligence, Persistent Acceleration & Empirical Comparative Report

> **Auto-generated from raw machine-readable JSON evidence** by `benchmarks/harness/generate_report.py` and verified by `benchmarks/harness/validate_evidence.py`. Do not hand-edit metrics.
>
> **Host & Evidence Scope**: Measured locally on `Windows-11-10.0.26300-SP0` (`AMD64`, Rust `--release --locked`, AER HEAD `c9a4427b7632` on `2026-12-29T17:45:53Z`, isolated competitor caches verified = `True`). Linux x64, macOS, and Windows ARM64 native execution on this final Phase 4c commit remain `unverified` locally until four-platform remote CI runs.

## 1. Pinned Subjects, Official Binaries & Frozen Protocol

| Subject | Source / Version | Binary (`x86_64` Windows) | Size | SHA-256 (prefix) | Evidence Tag |
| --- | --- | --- | ---: | --- | --- |
| **AER Phase 4c (candidate)** | Branch `feat/phase-4c-agent-native` (`c9a4427b`) | `aer.exe` | `4.59 MiB` | `aa7b23ade4904db6` | `measured` |
| AER Phase 4b (frozen) | Frozen commit `5c58ced5` | `aer-phase4b.exe` | `4.36 MiB` | `8c2f9417370290ae` | `measured` |
| Fastsh (`QwinkleTee/fastsh`) | Official `v2.0.3` (`ba28789c`) | `fastsh-windows-x86_64.exe` | `20.11 MiB` | `3623fb92307a8c8a` | `reproduced` |
| RTK (`rtk-ai/rtk`) | Official `v1.4.0` (`53db0fe8`) | `rtk.exe` | `18.80 MiB` | `170aa3d740ebeea2` | `reproduced` |
| Sill (`lemonadesaltbagel/sill`) | Official unmodified `v0.6.4` (`1a55a15d`) | `bash.exe` | `25.53 MiB` | `0c7659dae949aee2` | `reproduced` |
| ripgrep (`BurntSushi/ripgrep`) | Official `16.0.0` | `rg.exe` | `3.89 MiB` | `a140ac0ec5346e6a` | `measured` |
| fd (`sharkdp/fd`) | Official `10.5.2` | `fd.exe` | `3.97 MiB` | `2fe8ed92c57e0d1b` | `measured` |

Frozen protocol & raw machine-readable ledgers:
- Protocol: `benchmarks/methodology/phase4c-protocol.json`
- Isolated multi-product engine suite: `benchmarks/results/phase4c-multi-product.json`
- Genuine paired Codex CLI real-agent ledger: `benchmarks/results/phase4c-codex-cli-eval.json`
- Genuine paired Google Antigravity CLI real-agent ledger: `benchmarks/results/phase4c-antigravity-eval.json`

## 2. Scorecard A — Real-Agent Performance (`measured`)

> **Strict Surface Separation**: Codex CLI (`codex-cli`) and Google Antigravity CLI (`agy`) are evaluated and reported in completely separate tables and are NEVER conflated. Every `recommended` run uses an identical ordinary user prompt with ZERO task hints.

### A1. Primary OpenAI Model Surface — Authenticated Codex CLI (Category B: Recommended Integration)

- **Client**: `Codex CLI (codex-cli 0.179.0)`
- **Model**: `gpt-6.3-astra` (`reasoning_effort=low`)
- **Integration Category**: `recommended` *(identical ordinary prompt with ZERO task hints for `recommended`)*
- **Disclosure**: Executed via standalone OpenAI Codex CLI (`codex exec --json --ephemeral --ignore-user-config`), NOT Google Antigravity IDE/CLI. Reported separately so Codex CLI and Antigravity are never conflated.
- **Session Ledger**: `24` total recorded sessions (`24` completed, `0` error/timeout, `0` quota-stopped), yielding **`6/6` completely balanced paired tasks** across `['stock', 'fastsh', 'aer4b', 'aer4c']`.
- **Raw Ledger**: `benchmarks/results/phase4c-codex-cli-eval.json`

#### Paired Summary (Computed Strictly Over `6` Completely Balanced Tasks)

| Arm | Balanced Tasks | Objective Pass Rate | Median Wall | Mean Turns | Mean Tool Calls | Engine Adopted | Mean Engine Coverage | Error Tool Calls | Median Total Tokens (Provider-Reported) | API Cost |
| --- | :---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `stock` | `6 / 6` | **6/6 (100.0%)** | `14.21s` | `1.00` | `1.83` | 0/6 (`0%`) | `0.0%` | 0 | **`37,574`** *(sum `257,608`)* | `unavailable` |
| `fastsh` | `6 / 6` | **6/6 (100.0%)** | `16.36s` | `1.00` | `2.00` | 6/6 (`100%`) | `77.8%` | 2 | **`54,278`** *(sum `325,967`)* | `unavailable` |
| `aer4b` | `6 / 6` | **6/6 (100.0%)** | `14.70s` | `1.00` | `1.83` | 0/6 (`0%`) | `0.0%` | 0 | **`37,551`** *(sum `257,975`)* | `unavailable` |
| `aer4c` | `6 / 6` | **6/6 (100.0%)** | `16.43s` | `1.00` | `2.33` | 4/6 (`67%`) | `58.3%` | 0 | **`62,895`** *(sum `376,275`)* | `unavailable` |

| Task | Group | `stock` (Pass / Wall / Calls / Tokens) | `fastsh` (Pass / Wall / Calls / Tokens) | `aer4b` (Pass / Wall / Calls / Tokens) | `aer4c` (Pass / Wall / Calls / Tokens) |
| --- | --- | --- | --- | --- | --- |
| `T1_compound_repo_audit` | `multi_query_infra` | **PASS** / `16.3s` / `2(0)` / `45,383` | **PASS** / `18.2s` / `3(1)` / `62,833` | **PASS** / `17.9s` / `2(0)` / `45,163` | **PASS** / `14.4s` / `2(1)` / `47,816` |
| `T2_log_60k_triage` | `multi_query_infra` | **PASS** / `12.2s` / `1(0)` / `29,765` | **PASS** / `13.4s` / `1(1)` / `45,836` | **PASS** / `12.8s` / `1(0)` / `29,939` | **PASS** / `15.9s` / `2(2)` / `63,667` |
| `T3_orphan_worker` | `multi_query_infra` | **PASS** / `8.7s` / `1(0)` / `29,348` | **PASS** / `10.8s` / `1(1)` / `45,602` | **PASS** / `13.0s` / `1(0)` / `29,594` | **PASS** / `15.6s` / `2(2)` / `76,838` |
| `T4_bugfix_pricing` | `ordinary_swe` | **PASS** / `20.1s` / `3(0)` / `62,068` | **PASS** / `18.2s` / `3(2)` / `63,322` | **PASS** / `16.4s` / `3(0)` / `61,718` | **PASS** / `17.9s` / `3(0)` / `63,389` |
| `T5_refactor_discount` | `ordinary_swe` | **PASS** / `18.1s` / `3(0)` / `61,593` | **PASS** / `16.0s` / `3(2)` / `62,721` | **PASS** / `17.8s` / `3(0)` / `61,978` | **PASS** / `17.3s` / `3(0)` / `62,401` |
| `T6_git_history_audit` | `ordinary_swe` | **PASS** / `9.5s` / `1(0)` / `29,451` | **PASS** / `16.7s` / `1(1)` / `45,653` | **PASS** / `10.5s` / `1(0)` / `29,583` | **PASS** / `17.0s` / `2(2)` / `62,164` |

### A2. Supplementary Surface — Isolated Google Antigravity CLI (Category B: Recommended Integration, incl. RTK v1.4.0 Plugin)

- **Client**: `Google Antigravity CLI (1.6.5)`
- **Model**: `claude-sonnet-5-5-low` (`reasoning_effort=model_default`)
- **Integration Category**: `recommended` *(identical ordinary prompt with ZERO task hints for `recommended`)*
- **Disclosure**: Executed via isolated Google Antigravity CLI (`agy --no-server --output-format stream-json`). OpenAI Codex models are not exposed by `agy models`; therefore the Antigravity surface evaluates `claude-sonnet-5-5-low`, while the OpenAI model surface is evaluated separately via Codex CLI.
- **Session Ledger**: `24` total recorded sessions (`22` completed, `1` error/timeout, `1` quota-stopped), yielding **`4/6` completely balanced paired tasks** across `['stock', 'fastsh', 'rtk', 'aer4b', 'aer4c']`.
- **Raw Ledger**: `benchmarks/results/phase4c-antigravity-eval.json`

#### Paired Summary (Computed Strictly Over `4` Completely Balanced Tasks)

| Arm | Balanced Tasks | Objective Pass Rate | Median Wall | Mean Turns | Mean Tool Calls | Engine Adopted | Mean Engine Coverage | Error Tool Calls | Median Total Tokens (Provider-Reported) | API Cost |
| --- | :---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `stock` | `4 / 4` | **3/4 (75.0%)** | `24.54s` | `1.00` | `2.00` | 0/4 (`0%`) | `0.0%` | 0 | **`37,623`** *(sum `151,031`)* | `unavailable` |
| `fastsh` | `4 / 4` | **4/4 (100.0%)** | `20.03s` | `1.00` | `1.50` | 2/4 (`50%`) | `37.5%` | 0 | **`38,343`** *(sum `153,444`)* | `unavailable` |
| `rtk` | `4 / 4` | **3/4 (75.0%)** | `27.43s` | `1.00` | `2.25` | 0/4 (`0%`) | `0.0%` | 0 | **`38,651`** *(sum `154,974`)* | `unavailable` |
| `aer4b` | `4 / 4` | **3/4 (75.0%)** | `27.82s` | `1.00` | `2.25` | 0/4 (`0%`) | `0.0%` | 0 | **`38,286`** *(sum `152,898`)* | `unavailable` |
| `aer4c` | `4 / 4` | **3/4 (75.0%)** | `22.25s` | `1.00` | `3.25` | 2/4 (`50%`) | `11.2%` | 2 | **`39,060`** *(sum `157,188`)* | `unavailable` |

| Task | Group | `stock` (Pass / Wall / Calls / Tokens) | `fastsh` (Pass / Wall / Calls / Tokens) | `rtk` (Pass / Wall / Calls / Tokens) | `aer4b` (Pass / Wall / Calls / Tokens) | `aer4c` (Pass / Wall / Calls / Tokens) |
| --- | --- | --- | --- | --- | --- | --- |
| `T1_compound_repo_audit` | `multi_query_infra` | FAIL / `28.2s` / `2(0)` / `37,630` | **PASS** / `22.6s` / `2(1)` / `40,169` | FAIL / `33.5s` / `3(0)` / `40,633` | FAIL / `34.2s` / `3(0)` / `38,882` | FAIL / `34.3s` / `5(1)` / `41,570` |
| `T2_log_60k_triage` | `multi_query_infra` | **PASS** / `19.0s` / `1(0)` / `36,643` | **PASS** / `19.5s` / `1(0)` / `37,071` | **PASS** / `19.2s` / `1(0)` / `37,039` | **PASS** / `18.5s` / `1(0)` / `37,099` | **PASS** / `20.0s` / `1(0)` / `37,497` |
| `T3_orphan_worker` | `multi_query_infra` | **PASS** / `50.4s` / `3(0)` / `37,617` | **PASS** / `16.2s` / `1(1)` / `36,588` | **PASS** / `51.3s` / `3(0)` / `37,846` | **PASS** / `50.9s` / `3(0)` / `37,690` | **PASS** / `23.0s` / `4(1)` / `37,948` |
| `T4_bugfix_pricing` | `ordinary_swe` | **PASS** / `20.9s` / `2(0)` / `39,141` | **PASS** / `20.5s` / `2(0)` / `39,616` | **PASS** / `21.4s` / `2(0)` / `39,456` | **PASS** / `21.4s` / `2(0)` / `39,227` | **PASS** / `21.5s` / `3(0)` / `40,173` |
| `T5_refactor_discount` | `ordinary_swe` | `error` | **PASS** / `20.0s` / `3(0)` / `39,255` | `quota_exhausted` | **PASS** / `21.1s` / `3(0)` / `38,824` | `-` |
| `T6_git_history_audit` | `` | `-` | `-` | `-` | `-` | `-` |

## 3. Scorecard B — Execution Performance (`measured` / `reproduced`)

All cold/restart runs use strictly isolated competitor cache directories (`LOCALAPPDATA` / `AER_INDEX_DIR`) and randomized arm ordering (`seed=20260418`). Never deletes or touches user caches.

| Workload | Class | AER Phase 4c (MCP) | AER Phase 4b (Frozen MCP) | Fastsh v2.0.3 (MCP) | Independent Baseline | Delta & Notes |
| --- | --- | --- | --- | --- | --- | --- |
| **6-symbol search (3,500 files, FIRST-EVER build)** | `exact_semantic_equivalence` | `72.79 ms` (p95 `73.65`, n=7) | `50.62 ms` (p95 `66.41`, n=7) *(no disk index)* | `86.84 ms` (p95 `89.43`, n=7) | `rg 16.0.0`: `74.55 ms` (p95 `87.75`, n=7) | **1.19× faster** vs Fastsh; builds `1.09 MiB` `.aidx` |
| **6-symbol search (3,500 files, CROSS-RESTART index)** | `exact_semantic_equivalence` | `17.68 ms` (p95 `18.15`, CI95 `[16.82, 17.99]`, n=7) *(STRICT)* | `50.62 ms` (p95 `66.41`, n=7) *(unsupported)* | `23.34 ms` (p95 `24.19`, CI95 `[22.67, 24.03]`, n=7) *(eventual `.fidx`)* | N/A | **1.32× faster** vs Fastsh *(even with STRICT reconciliation!)*; **2.86×** vs 4b |
| **HELD-OUT 1,200-file 4-symbol (FIRST-EVER build)** | `exact_semantic_equivalence` | `35.00 ms` (p95 `36.99`, n=5) | N/A | `38.18 ms` (p95 `39.76`, n=5) | N/A | **1.09× faster** vs Fastsh |
| **HELD-OUT 1,200-file 4-symbol (CROSS-RESTART index)** | `exact_semantic_equivalence` | `12.26 ms` (p95 `13.36`, CI95 `[11.40, 13.05]`, n=5) *(STRICT)* | N/A | `17.79 ms` (p95 `19.14`, CI95 `[15.56, 19.42]`, n=5) *(eventual)* | N/A | **1.45× faster** vs Fastsh |
| **Top-3 largest `.py` (3,500 files, CROSS-RESTART, all 3 validated)** | `equivalent_task_outcome` | `16.07 ms` (p95 `17.71`, n=7) *(STRICT)* | `31.03 ms` (p95 `32.91`, n=7) | `130.31 ms` (p95 `135.22`, n=7) | N/A | **8.11× faster** vs Fastsh; **1.93×** vs 4b |
| **4-in-1 compound repo audit (1 `op=batch` call vs 4 sequential)** | `equivalent_task_outcome` | `1.47 ms` (p95 `1.89`, n=15) *(1 MCP call)* | `2.72 ms` (p95 `2.92`, n=15) *(4 MCP calls)* | `112.89 ms` (p95 `120.59`, n=15) *(1 `run_batch`)* | N/A | **76.90× faster** vs Fastsh; **1.85×** vs 4b |
| **Micro `pwd` (steady-state MCP)** | `exact_semantic_equivalence` | `0.30 ms` (p95 `0.38`, n=100) | `0.39 ms` (p95 `0.44`, n=100) | `0.42 ms` (p95 `0.45`, n=100) | N/A | **1.38× faster** vs Fastsh; **1.29×** vs 4b |
| **Warm 6-symbol repeat (3,500 files)** | `exact_semantic_equivalence` | `0.66 ms` (p95 `0.77`, n=30) | `0.75 ms` (p95 `0.84`, n=30) | `2.13 ms` (p95 `2.37`, n=30) | N/A | **3.25× faster** vs Fastsh |
| **60k logs full top-3 IPs + top-2 paths (fresh batch, all 5 validated)** | `exact_semantic_equivalence` | `9.09 ms` (p95 `10.11`, n=7) | N/A | `5.42 ms` (p95 `16.22`, n=7) | N/A | 1.68× slower median *(tighter p95: `10.11` vs `16.22 ms`)* |
| **Orphan-pipe 25s child (`worker_boot.py`)** | `equivalent_task_outcome` | `55.93 ms` (p95 `62.30`, n=5) *(`Cleanup::Confirmed`)* | N/A | `88.45 ms` (p95 `101.75`, n=5) | stock shell: ~25,000 ms stall | **1.58× faster** vs Fastsh |
| **Minimal supervised process (`aer --version`)** | `exact_semantic_equivalence` | `7.38 ms` (p95 `8.49`, n=30) | `8.20 ms` (p95 `19.53`, n=30) | `unsupported` | N/A | `-0.82 ms` delta vs 4b |

- **Sill v0.6.4 Conformance Disclosure (`non_equivalent_informational`, `reproduced`)**: AER passes `10/10` direct native argv/Unicode/metachar vectors and intentionally reports `0` / `108` Bash-language conformance scripts as `unsupported` (AER is a typed native-op + direct-argv supervisor, not a Bash interpreter).

## 4. Scorecard C — Resource Efficiency, Concurrency & Cancellation (`measured`)

### C1. Live MCP Process Footprint (Win32 `GetProcessMemoryInfo`, `GetProcessTimes`, `GetProcessHandleCount`)

| Subject | Idle Working Set / Peak | Idle Handles | Post-Workload Working Set / Peak | Post-Workload CPU (User + Kernel) | Post-Workload Handles | Clean Shutdown |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **AER Phase 4c** | `4.66` / `4.66 MiB` | `61` | `13.31` / `34.00 MiB` | **`984 ms`** (`500`u + `484`k) | `71` | `3.70 ms` |
| AER Phase 4b (frozen) | `4.63` / `4.63 MiB` | `61` | `10.33` / `17.43 MiB` | **`781 ms`** (`312`u + `469`k) | `70` | `2.70 ms` |
| Fastsh v2.0.3 | `10.68` / `11.20 MiB` | `154` | `30.28` / `47.30 MiB` | **`3391 ms`** (`1641`u + `1750`k) | `205` | `6.12 ms` |

- **Resource Efficiency Delta vs Fastsh v2.0.3**: AER Phase 4c uses **2.27× less steady-state RAM**, **3.44× less total CPU time**, **2.89× fewer OS handles**, and shuts down **1.65× faster**.

### C2. Concurrent Independent MCP Session Scaling (1–16 Sessions) & Live Cancellation

| Concurrent Sessions | Supervised Process Throughput | Process Median / p95 | Failures | Strict Native `stat` Throughput | Native Median / p95 | Failures |
| ---: | ---: | ---: | :---: | ---: | ---: | :---: |
| **1** | `88.0 ops/s` | `7.52` / `11.88 ms` | **0** | `526.1 ops/s` | `0.36` / `0.44 ms` | **0** |
| **4** | `225.4 ops/s` | `12.12` / `20.17 ms` | **0** | `2003.8 ops/s` | `0.66` / `0.98 ms` | **0** |
| **8** | `280.9 ops/s` | `20.94` / `33.01 ms` | **0** | `2885.5 ops/s` | `1.12` / `1.54 ms` | **0** |
| **16** | `343.7 ops/s` | `38.70` / `59.46 ms` | **0** | `3431.4 ops/s` | `2.17` / `3.53 ms` | **0** |

- **Live MCP cancellation latency**: `8.80 ms` (p95 `11.92`, CI95 `[6.75, 10.60]`, n=10), `10/10` `outcome=cancelled` + `cleanup=confirmed` (`measured`).

## 5. Scorecard D — Engineering Quality, Cache Consistency & Honest Limitations

| Dimension | AER Phase 4c Implementation | Verification Evidence |
| --- | --- | --- |
| **Strict Consistency Default + Floor** | `CacheConsistencyMode::default() == Strict` everywhere (config, env, MCP); monotonic non-weakening operator floor rejects weaker per-request modes (`WatcherAssisted` rejected when operator mandates `Strict`) | `crates/cli/src/cache.rs`, `phase4c::strict_consistency_is_default_and_operator_policy_cannot_be_weakened` (`measured`) |
| **10,000-Op Zero-Sleep Cache Stress** | Deterministic `VecDeque` multi-snapshot dirty log, same-size + preserved-mtime invalidation, synchronous invalidation after `aer_execute` | **0 stale hits** across 10,000 ops (`phase4c::seeded_10000_op_zero_sleep_strict_cache_stress`, `measured`) |
| **Persistent Trigram Index (`AERIDX01` v1)** | Zero-`unsafe`, SHA-256 checksummed, stored outside repos (`AER_INDEX_DIR` / per-user cache, 128 MiB LRU quota, atomic publication), strict cross-restart file reconciliation + corruption fallback | `crates/cli/src/persistent_index.rs`, `phase4c::persistent_index_reconciles_edits_deletions_and_corruption` (`measured`) |
| **Native Authorization Hardening** | Independent `native_workspaces` authorization, fail-closed on quarantine / `!allow_trusted_local` / `isolation == Required`, bounded & workspace-contained Git ref inspection | `crates/cli/src/session.rs`, `phase4c::native_auth_blocks_unapproved_workspace_quarantine_and_git_ref_traversal` (`measured`) |
| **Overlapping Search Parity** | `AhoCorasick` `MatchKind::Standard` + `find_overlapping_iter` guarantees exact per-pattern counts when fixed patterns overlap on the same line | `phase4c::overlapping_multi_pattern_search_counts_every_pattern_accurately` (`measured`) |
| **Extensible Context Filter Registry** | Typed extractors (`cargo`, `pytest`, `jest`/`vitest`/`tsc`, `go`, `git`) + declarative line filters (`npm`/`pnpm`/`yarn`, `pip`/`uv`, `docker`/`podman`, `mvn`/`gradle`, `dotnet`) preserving failures + `output_ref` | `crates/cli/src/context_engine.rs`, `phase4c::declarative_filters_strip_noise_and_preserve_errors` (`measured`) |
| **Safety Boundary** | `unsafe_code = "forbid"` in `aer-protocol`, `aer-runtime`, and `aer-cli`; FFI isolated in OS backends only | Workspace clippy `-D warnings` + Windows supervisor & handle-leak tests (`measured`) |

### Honest Remaining Gaps & Limitations

1. **60k Log Batch Median vs Fastsh**: On fresh uncached 60k-line log triage (both top-3 IPs and top-2 paths), AER Phase 4c (`9.09 ms` median, p95 `10.11 ms`) is slower at the median than Fastsh v2.0.3 (`5.42 ms` median, p95 `16.22 ms`) because AER executes two independent `log_query` scans in parallel rather than sharing a single streaming pass across multiple `group_by` keys.
2. **Minimal Process Supervision Delta**: AER Phase 4c `aer_execute` (`7.38 ms`) is `-0.82 ms` vs frozen Phase 4b (`8.20 ms`).
3. **No Bash Interpreter**: AER intentionally does not emulate Bash syntax, shell pipelines, or subshells (0/108 Sill Bash conformance tests supported); unsupported shell semantics remain with the host shell before execution begins.
4. **Cross-Platform CI Status**: Final Phase 4c commits are verified locally on Windows x64 (`measured`); Linux x64, macOS ARM64, and Windows ARM64 native verification remain `unverified` until pushed to remote four-platform CI upon operator authorization.
