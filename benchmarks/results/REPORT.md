# AER Phase 4c Completion — Correctness, Token Efficiency & Empirical Comparative Report

> **Auto-generated from raw machine-readable JSON evidence** by `benchmarks/harness/generate_report.py` and verified by `benchmarks/harness/validate_evidence.py`. Do not hand-edit metrics.
>
> **Host & Evidence Scope**: Measured locally on `Windows-11-10.0.26300-SP0` (`AMD64`, Rust `--release --locked`, AER HEAD `9586a329d3df` on `2026-12-29T18:13:13Z`, isolated competitor caches verified = `True`). Linux x64, macOS ARM64, and Windows ARM64 native execution on this final completion commit remain `unverified` locally until four-platform remote CI runs.

## 1. Pinned Subjects, Official Binaries & Evidence Files

| Subject | Source / Version | Binary (`x86_64` Windows) | Size | SHA-256 (prefix) | Evidence Tag |
| --- | --- | --- | ---: | --- | --- |
| **AER Phase 4c Completion (candidate)** | Branch `feat/phase-4c-agent-native` (`9586a329`) | `aer.exe` | `4.63 MiB` | `06e68750de6449f6` | `measured` |
| AER Phase 4b (frozen) | Frozen commit `5c58ced5` | `aer-phase4b.exe` | `4.36 MiB` | `8c2f9417370290ae` | `measured` |
| Fastsh (`QwinkleTee/fastsh`) | Official `v2.0.3` (`ba28789c`) | `fastsh-windows-x86_64.exe` | `20.11 MiB` | `3623fb92307a8c8a` | `reproduced` |
| RTK (`rtk-ai/rtk`) | Official `v1.4.0` (`53db0fe8`) | `rtk.exe` | `18.80 MiB` | `170aa3d740ebeea2` | `reproduced` |
| Sill (`lemonadesaltbagel/sill`) | Official unmodified `v0.6.4` (`1a55a15d`) | `bash.exe` | `25.53 MiB` | `0c7659dae949aee2` | `reproduced` |
| ripgrep (`BurntSushi/ripgrep`) | Official `16.0.0` | `rg.exe` | `3.89 MiB` | `a140ac0ec5346e6a` | `measured` |
| fd (`sharkdp/fd`) | Official `10.5.2` | `fd.exe` | `3.97 MiB` | `2fe8ed92c57e0d1b` | `measured` |

## 2. Scorecard A — Real-Agent Performance (`measured`)

> **Strict Surface & Accounting Separation**: Codex CLI (`codex-cli`) and Google Antigravity CLI (`agy`) are evaluated and reported in completely separate tables. OpenAI Codex CLI `cached_input_tokens` is a subset of `input_tokens` (`uncached = input - cached`); Anthropic/Antigravity reports `cache_read_tokens` separately. Every `recommended` run uses an identical ordinary task prompt with ZERO task hints.

### A1. Primary Model Surface — Normal-Permission 5-Arm Codex CLI (`workspace-write` + `--approve-for-me`, incl. RTK v1.4.0 & Frozen vs Optimized AER)

- **Client**: `Codex CLI (codex-cli 0.179.0)`
- **Model**: `gpt-6.3-astra` (`reasoning_effort=low`)
- **Permissions / Sandbox**: `workspace-write + --approve-for-me (official automatic reviewer; zero danger-full-access)`
- **Integration Category**: `recommended` *(identical ordinary prompt with ZERO task hints)*
- **Disclosure**: Executed via standalone OpenAI Codex CLI under normal workspace-write sandbox (`--approve-for-me`, `--ephemeral`, `--ignore-user-config`), NOT Google Antigravity IDE/CLI.
- **Session Ledger**: `50` recorded sessions (`50` completed, `0` error/timeout, `0` quota-stopped), yielding **`10/10` completely balanced paired tasks** across `['stock', 'fastsh', 'rtk', 'aer4c_frozen', 'aer4c_opt']`.
- **Raw Ledger**: `benchmarks/results/phase4c-completion-codex-eval.json`

#### Paired Summary (Computed Strictly Over `10` Completely Balanced Tasks)

| Arm | Balanced Tasks | Objective Pass Rate | Median / p95 Wall | Mean Tool Calls | Recovery Calls | Engine Adopted | Mean Coverage | Sum Total Tokens | Sum Uncached Input | Sum Cached Input | Sum Output | API Cost |
| --- | :---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `stock` | `10 / 10` | **10/10 (100.0%)** | `24.56s` / `31.84s` | `2.30` | `0` | 0/10 (`0%`) | `0.0%` | **`580,788`** | `98,322` | `480,004` | `2,462` | `unavailable` |
| `fastsh` | `10 / 10` | **10/10 (100.0%)** | `25.37s` / `36.80s` | `2.60` | `3` | 6/10 (`60%`) | `48.3%` | **`722,509`** | `94,757` | `624,819` | `2,933` | `unavailable` |
| `rtk` | `10 / 10` | **10/10 (100.0%)** | `24.16s` / `27.18s` | `2.30` | `0` | 0/10 (`0%`) | `0.0%` | **`590,793`** | `102,704` | `485,552` | `2,537` | `unavailable` |
| `aer4c_frozen` | `10 / 10` | **10/10 (100.0%)** | `25.51s` / `33.07s` | `2.90` | `3` | 8/10 (`80%`) | `55.7%` | **`795,832`** | `97,654` | `695,030` | `3,148` | `unavailable` |
| `aer4c_opt` | `10 / 10` | **10/10 (100.0%)** | `25.06s` / `51.13s` | `3.20` | `4` | 8/10 (`80%`) | `59.0%` | **`832,097`** | `97,252` | `731,713` | `3,132` | `unavailable` |

| Task | Group | `stock` (Pass / Wall / Calls / Tokens) | `fastsh` (Pass / Wall / Calls / Tokens) | `rtk` (Pass / Wall / Calls / Tokens) | `aer4c_frozen` (Pass / Wall / Calls / Tokens) | `aer4c_opt` (Pass / Wall / Calls / Tokens) |
| --- | --- | --- | --- | --- | --- | --- |
| `T02_log_60k_triage` | `multi_query_infra` | **PASS** / `14.8s` / `1(0)` / `34,431` | **PASS** / `22.0s` / `1(1)` / `53,058` | **PASS** / `22.1s` / `2(0)` / `52,193` | **PASS** / `12.8s` / `1(1)` / `54,173` | **PASS** / `17.2s` / `2(2)` / `71,218` |
| `T06_git_history_audit` | `git_rtk_workflow` | **PASS** / `18.9s` / `1(0)` / `34,148` | **PASS** / `21.1s` / `2(2)` / `70,919` | **PASS** / `14.3s` / `1(0)` / `34,470` | **PASS** / `26.1s` / `2(2)` / `107,401` | **PASS** / `19.8s` / `2(2)` / `71,231` |
| `T01_compound_repo_audit` | `multi_query_infra` | **PASS** / `23.1s` / `2(0)` / `52,047` | **PASS** / `20.7s` / `2(0)` / `52,779` | **PASS** / `22.9s` / `2(0)` / `52,748` | **PASS** / `20.8s` / `2(1)` / `54,643` | **PASS** / `25.9s` / `3(2)` / `73,435` |
| `T03_orphan_worker` | `multi_query_infra` | **PASS** / `14.7s` / `1(0)` / `34,084` | **PASS** / `23.4s` / `1(1)` / `52,990` | **PASS** / `19.4s` / `2(0)` / `51,925` | **PASS** / `24.2s` / `2(2)` / `70,824` | **PASS** / `24.5s` / `2(2)` / `70,222` |
| `T04_bugfix_pricing` | `ordinary_swe` | **PASS** / `23.5s` / `3(0)` / `72,108` | **PASS** / `29.5s` / `3(0)` / `71,945` | **PASS** / `27.0s` / `3(0)` / `75,464` | **PASS** / `24.2s` / `3(0)` / `70,773` | **PASS** / `37.1s` / `3(0)` / `92,157` |
| `T05_refactor_discount` | `ordinary_swe` | **PASS** / `31.8s` / `4(0)` / `90,141` | **PASS** / `33.4s` / `3(2)` / `93,230` | **PASS** / `27.2s` / `3(0)` / `72,355` | **PASS** / `33.1s` / `5(2)` / `91,731` | **PASS** / `31.9s` / `4(2)` / `109,011` |
| `T07_small_config_edit` | `stock_favored_small` | **PASS** / `25.6s` / `3(0)` / `69,802` | **PASS** / `27.3s` / `2(0)` / `53,114` | **PASS** / `25.4s` / `2(0)` / `53,076` | **PASS** / `32.7s` / `4(2)` / `90,290` | **PASS** / `23.9s` / `2(0)` / `52,995` |
| `T08_multi_file_rename` | `ordinary_swe` | **PASS** / `28.5s` / `3(0)` / `70,237` | **PASS** / `30.3s` / `4(2)` / `91,437` | **PASS** / `26.5s` / `3(0)` / `72,251` | **PASS** / `25.4s` / `4(2)` / `92,559` | **PASS** / `25.7s` / `4(2)` / `89,998` |
| `T09_failing_test_diagnosis` | `test_triage_rtk` | **PASS** / `26.4s` / `3(0)` / `71,589` | **PASS** / `36.8s` / `6(4)` / `130,114` | **PASS** / `27.0s` / `3(0)` / `72,774` | **PASS** / `28.9s` / `3(0)` / `72,737` | **PASS** / `51.1s` / `7(4)` / `130,375` |
| `T10_dep_import_audit` | `repo_nav` | **PASS** / `29.1s` / `2(0)` / `52,201` | **PASS** / `19.6s` / `2(0)` / `52,923` | **PASS** / `20.8s` / `2(0)` / `53,537` | **PASS** / `25.6s` / `3(2)` / `90,701` | **PASS** / `20.8s` / `3(2)` / `71,455` |

### A2. Supplementary Surface — Isolated Google Antigravity CLI (Category B: Recommended Integration, incl. RTK v1.4.0 Plugin)

- **Client**: `Google Antigravity CLI (1.6.5)`
- **Model**: `claude-sonnet-5-5-low` (`reasoning_effort=model_default`)
- **Integration Category**: `recommended` *(identical ordinary prompt with ZERO task hints)*
- **Disclosure**: Executed via isolated Google Antigravity CLI (`agy --no-server --output-format stream-json`). OpenAI Codex models are not exposed by `agy models`; therefore the Antigravity surface evaluates `claude-sonnet-5-5-low`, while the OpenAI model surface is evaluated separately via Codex CLI.
- **Session Ledger**: `24` recorded sessions (`22` completed, `1` error/timeout, `1` quota-stopped), yielding **`4/6` completely balanced paired tasks** across `['stock', 'fastsh', 'rtk', 'aer4b', 'aer4c']`.
- **Raw Ledger**: `benchmarks/results/phase4c-antigravity-eval.json`

#### Paired Summary (Computed Strictly Over `4` Completely Balanced Tasks)

| Arm | Balanced Tasks | Objective Pass Rate | Median / p95 Wall | Mean Tool Calls | Engine Adopted | Mean Coverage | Error Calls | Median Total Tokens | Sum Total Tokens | API Cost |
| --- | :---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `stock` | `4 / 4` | **3/4 (75.0%)** | `24.54s` / `50.35s` | `2.00` | 0/4 (`0%`) | `0.0%` | `0` | **`37,623`** | `151,031` | `unavailable` |
| `fastsh` | `4 / 4` | **4/4 (100.0%)** | `20.03s` / `22.55s` | `1.50` | 2/4 (`50%`) | `37.5%` | `0` | **`38,343`** | `153,444` | `unavailable` |
| `rtk` | `4 / 4` | **3/4 (75.0%)** | `27.43s` / `51.33s` | `2.25` | 0/4 (`0%`) | `0.0%` | `0` | **`38,651`** | `154,974` | `unavailable` |
| `aer4b` | `4 / 4` | **3/4 (75.0%)** | `27.82s` / `50.86s` | `2.25` | 0/4 (`0%`) | `0.0%` | `0` | **`38,286`** | `152,898` | `unavailable` |
| `aer4c` | `4 / 4` | **3/4 (75.0%)** | `22.25s` / `34.29s` | `3.25` | 2/4 (`50%`) | `11.2%` | `2` | **`39,060`** | `157,188` | `unavailable` |

| Task | Group | `stock` (Pass / Wall / Calls / Tokens) | `fastsh` (Pass / Wall / Calls / Tokens) | `rtk` (Pass / Wall / Calls / Tokens) | `aer4b` (Pass / Wall / Calls / Tokens) | `aer4c` (Pass / Wall / Calls / Tokens) |
| --- | --- | --- | --- | --- | --- | --- |
| `T1_compound_repo_audit` | `multi_query_infra` | FAIL / `28.2s` / `2(0)` / `37,630` | **PASS** / `22.6s` / `2(1)` / `40,169` | FAIL / `33.5s` / `3(0)` / `40,633` | FAIL / `34.2s` / `3(0)` / `38,882` | FAIL / `34.3s` / `5(1)` / `41,570` |
| `T2_log_60k_triage` | `multi_query_infra` | **PASS** / `19.0s` / `1(0)` / `36,643` | **PASS** / `19.5s` / `1(0)` / `37,071` | **PASS** / `19.2s` / `1(0)` / `37,039` | **PASS** / `18.5s` / `1(0)` / `37,099` | **PASS** / `20.0s` / `1(0)` / `37,497` |
| `T3_orphan_worker` | `multi_query_infra` | **PASS** / `50.4s` / `3(0)` / `37,617` | **PASS** / `16.2s` / `1(1)` / `36,588` | **PASS** / `51.3s` / `3(0)` / `37,846` | **PASS** / `50.9s` / `3(0)` / `37,690` | **PASS** / `23.0s` / `4(1)` / `37,948` |
| `T4_bugfix_pricing` | `ordinary_swe` | **PASS** / `20.9s` / `2(0)` / `39,141` | **PASS** / `20.5s` / `2(0)` / `39,616` | **PASS** / `21.4s` / `2(0)` / `39,456` | **PASS** / `21.4s` / `2(0)` / `39,227` | **PASS** / `21.5s` / `3(0)` / `40,173` |
| `T5_refactor_discount` | `ordinary_swe` | `error` | **PASS** / `20.0s` / `3(0)` / `39,255` | `quota_exhausted` | **PASS** / `21.1s` / `3(0)` / `38,824` | `-` |
| `T6_git_history_audit` | `` | `-` | `-` | `-` | `-` | `-` |

## 3. Scorecard B — Execution Performance (`measured` / `reproduced`)

All cold/restart runs use strictly isolated competitor cache directories (`LOCALAPPDATA` / `AER_INDEX_DIR`), randomized arm ordering (`seed=20260418`), and full normalized output validation on EVERY competitor.

| Workload | Class | AER Phase 4c Completion (MCP) | AER Phase 4b (Frozen MCP) | Fastsh v2.0.3 (MCP) | Independent Baseline | Delta & Notes |
| --- | --- | --- | --- | --- | --- | --- |
| **6-symbol search (3,500 files, FIRST-EVER build)** | `exact_semantic_equivalence` | `73.31 ms` (p95 `76.92`, n=7) | `47.67 ms` (p95 `67.25`, n=7) *(no disk index)* | `84.39 ms` (p95 `85.79`, n=7) | `rg 16.0.0`: `69.76 ms` (p95 `82.67`, n=7) | **1.15× faster** vs Fastsh; builds `1.24 MiB` `.aidx` |
| **6-symbol search (3,500 files, CROSS-RESTART index)** | `exact_semantic_equivalence` | `39.41 ms` (p95 `45.36`, CI95 `[36.60, 43.64]`, n=7) *(STRICT NTFS ChangeTime+FileId)* | `47.67 ms` (p95 `67.25`, n=7) *(unsupported)* | `21.41 ms` (p95 `23.59`, CI95 `[20.73, 22.49]`, n=7) *(eventual size+mtime `.fidx`)* | N/A | 1.84× slower vs Fastsh *(honest strict ChangeTime+FileId cost)*; **1.21×** vs 4b |
| **HELD-OUT 1,200-file 4-symbol (FIRST-EVER build)** | `exact_semantic_equivalence` | `33.08 ms` (p95 `35.80`, n=5) | N/A | `34.69 ms` (p95 `39.48`, n=5) | N/A | **1.05× faster** vs Fastsh |
| **HELD-OUT 1,200-file 4-symbol (CROSS-RESTART index)** | `exact_semantic_equivalence` | `18.92 ms` (p95 `20.11`, CI95 `[18.29, 19.93]`, n=5) *(STRICT NTFS ChangeTime+FileId)* | N/A | `16.74 ms` (p95 `17.80`, CI95 `[15.15, 17.66]`, n=5) *(eventual)* | N/A | 1.13× slower vs Fastsh |
| **Top-3 largest `.py` (3,500 files, CROSS-RESTART, all 3 validated)** | `equivalent_task_outcome` | `25.44 ms` (p95 `27.58`, n=7) *(STRICT)* | `30.54 ms` (p95 `32.21`, n=7) | `122.14 ms` (p95 `126.41`, n=7) | N/A | **4.80× faster** vs Fastsh; **1.20×** vs 4b |
| **4-in-1 compound repo audit (ALL 4 outputs validated on all arms)** | `equivalent_task_outcome` | `1.59 ms` (p95 `1.92`, n=15) *(1 MCP call)* | `2.61 ms` (p95 `3.10`, n=15) *(4 MCP calls)* | `105.01 ms` (p95 `110.41`, n=15) *(1 `run_batch`)* | N/A | **66.00× faster** vs Fastsh; **1.64×** vs 4b |
| **Micro `pwd` (steady-state MCP)** | `exact_semantic_equivalence` | `0.26 ms` (p95 `0.36`, n=100) | `0.36 ms` (p95 `0.41`, n=100) | `0.39 ms` (p95 `0.44`, n=100) | N/A | **1.47× faster** vs Fastsh |
| **Warm 6-symbol repeat (3,500 files)** | `exact_semantic_equivalence` | `0.61 ms` (p95 `0.66`, n=30) | `0.69 ms` (p95 `0.79`, n=30) | `2.04 ms` (p95 `2.14`, n=30) | N/A | **3.32× faster** vs Fastsh |
| **60k logs top-3 IPs + top-2 paths (fresh single-pass, all 5 validated)** | `exact_semantic_equivalence` | `3.94 ms` (p95 `4.45`, n=7) | N/A | `5.47 ms` (p95 `17.25`, n=7) | N/A | **1.39× faster** median; **3.88×** tighter p95 |
| **Orphan-pipe 25s child (`worker_boot.py`)** | `equivalent_task_outcome` | `48.72 ms` (p95 `53.91`, n=5) *(`Cleanup::Confirmed`)* | N/A | `76.54 ms` (p95 `85.70`, n=5) | stock shell: ~25,000 ms stall | **1.57× faster** vs Fastsh |
| **Minimal supervised process (`aer --version`)** | `exact_semantic_equivalence` | `6.58 ms` (p95 `7.57`, n=30) | `7.24 ms` (p95 `8.31`, n=30) | `unsupported` | N/A | `-0.67 ms` vs 4b |

- **Sill v0.6.4 Conformance Disclosure (`non_equivalent_informational`, `reproduced`)**: AER passes `10/10` direct native argv/Unicode/metachar vectors and intentionally reports `0` / `108` Bash-language conformance scripts as `unsupported`.

## 4. Scorecard C — Resource Efficiency, Concurrency & Cancellation (`measured`)

| Subject | Idle Working Set / Peak | Idle Handles | Post-Workload Working Set / Peak | Post-Workload CPU (User + Kernel) | Post-Workload Handles | Clean Shutdown |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **AER Phase 4c Completion** | `5.39` / `5.39 MiB` | `61` | `12.63` / `37.39 MiB` | **`969 ms`** (`453`u + `516`k) | `71` | `2.34 ms` |
| AER Phase 4b (frozen) | `4.63` / `4.63 MiB` | `61` | `10.24` / `17.18 MiB` | **`672 ms`** (`344`u + `328`k) | `70` | `2.61 ms` |
| Fastsh v2.0.3 | `10.68` / `11.16 MiB` | `154` | `32.39` / `48.01 MiB` | **`3094 ms`** (`1578`u + `1516`k) | `205` | `6.04 ms` |

- **Resource Efficiency Delta vs Fastsh v2.0.3**: AER uses **2.56× less steady-state RAM**, **3.19× less total CPU time**, **2.89× fewer OS handles**, and shuts down **2.59× faster**.

| Concurrent Sessions | Supervised Process Throughput | Process Median / p95 | Failures | Strict Native `stat` Throughput | Native Median / p95 | Failures |
| ---: | ---: | ---: | :---: | ---: | ---: | :---: |
| **1** | `96.9 ops/s` | `6.81` / `8.96 ms` | **0** | `693.5 ops/s` | `0.36` / `0.53 ms` | **0** |
| **4** | `265.9 ops/s` | `11.08` / `13.78 ms` | **0** | `2074.0 ops/s` | `0.61` / `0.84 ms` | **0** |
| **8** | `351.5 ops/s` | `18.44` / `19.64 ms` | **0** | `2996.7 ops/s` | `1.14` / `1.66 ms` | **0** |
| **16** | `420.3 ops/s` | `32.58` / `37.90 ms` | **0** | `3727.3 ops/s` | `2.30` / `3.11 ms` | **0** |

- **Live MCP cancellation latency**: `6.65 ms` (p95 `9.72`, CI95 `[5.83, 7.97]`, n=10), `10/10` `outcome=cancelled` + `cleanup=confirmed` (`measured`).

## 5. Scorecard D — Engineering Quality, Correctness & Honest Limitations

| Dimension | AER Phase 4c Completion | Evidence |
| --- | --- | --- |
| **Persistent Index v2 (`AERIDX02`) Freshness** | NTFS/ReFS `ChangeTime` + 128-bit `FileId` + `VolumeSerialNumber` on Windows (`GetFileInformationByHandleEx` + cached `GetVolumeInformationByHandleW`); POSIX `dev` + `ino` + `ctime` + `mode` on Unix; unreliable filesystems fail closed (`FLAG_ALWAYS_SCAN`) | `crates/backend-windows/src/file_identity.rs`, `crates/cli/src/persistent_index.rs`, `phase4c_completion.rs` (`measured`) |
| **Same-Size Timestamp-Preserving Mutations** | Real `aer mcp` process shutdown/restart catches same-size content overwrites with restored historical `mtime` across `search_text`, `count_lines`, and nested `.gitignore` | `phase4c_completion::real_process_restart_persistent_index_catches_same_size_timestamp_preserving_edits` (`measured`) |
| **Genuine Cache Bypass** | `fresh=true` and `consistency=bypass` bypass both `AdaptiveCache` and persistent `.aidx` across `search_text`, `count_lines`, `repo_overview`, and `batch` | `phase4c_completion::real_process_bypass_and_fresh_never_reuse_persistent_index_line_counts_or_postings` (`measured`) |
| **Atomic Index Storage** | `MoveFileExW(MOVEFILE_REPLACE_EXISTING \| MOVEFILE_WRITE_THROUGH)` on Windows; `0o700`/`0o600` + `rename` on Unix; `.take(MAX+1)` read cap; pre-allocation header validation; stale `.tmp` cleanup | `phase4c_completion::persistent_index_concurrent_atomic_readers_writers_and_stale_tmp_cleanup` (`measured`) |
| **Zero-Sleep Multi-Seed Stress** | 12,000 zero-sleep differential operations across 3 seeds (same-size timestamp-preserving writes, newline mutations, deletes/recreates) verified against direct oracle | **0 stale strict results** (`phase4c_completion::multi_seed_12000_op_zero_sleep_differential_strict_stress`, `measured`) |
| **Compact MCP Interface** | `tools/list` reduced `5,983 B -> 3,887 B` (`-35.0%`, `30.1%` smaller than Fastsh `5,557 B`); `init.instructions` `315 B -> 141 B` with dynamic approved aliases; shared `aer_execute_batch.cwd`; single-pass multi-field `log_query` | `phase4c_completion::stage_b_compact_schemas_multi_field_log_query_and_shared_batch_cwd` (`measured`) |
| **Safety Boundary** | `unsafe_code = "forbid"` in `aer-protocol`, `aer-runtime`, and `aer-cli`; audited Win32 FFI confined to `aer-backend-windows` | Workspace clippy `-D warnings` + Windows supervisor & handle-leak tests (`measured`) |

### Honest Remaining Gaps & Limitations

1. **Strict NTFS `ChangeTime`+`FileId` Cost vs Fastsh Eventual `.fidx` on Cold Restarts**: Validating NTFS `ChangeTime` + 128-bit `FileId` via handle metadata across 3,500 files costs `39.41 ms` vs Fastsh's `21.41 ms` (which trusts directory-entry `(size, mtime)` without change-time verification). AER keeps strict validation as default rather than weakening freshness guarantees.
2. **MCP Lazy Tool Discovery Tax in Codex CLI & Antigravity**: Both Codex CLI (`0.179.0`) and Antigravity (`1.6.5`) expose built-in shell execution eagerly on Turn 0 while loading MCP server tools via an extra discovery/tool-search step (~1 additional LLM turn ≈ +16–18k cached input tokens on 1-call tasks). Therefore on simple single-command tasks where stock shell succeeds in 1 turn without hanging, stock Codex uses fewer total tokens than any MCP execution server (both Fastsh and AER).
3. **RTK Project-Hook Trust under Ephemeral Codex Sandbox**: Under `--ignore-user-config --approve-for-me` without mutating user trust files (`--trust`), Codex CLI disables untrusted project-local `.codex/hooks.json`, so RTK's `PreToolUse` rewrite hook did not intercept commands unless explicitly trusted by the user.
4. **Cross-Platform CI Status**: Final Phase 4c completion commits are verified locally on Windows x64 (`measured`); Linux x64, macOS ARM64, and Windows ARM64 native verification on this final commit remain `unverified` locally until pushed to four-platform remote CI upon operator authorization.
