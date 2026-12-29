# AER Phase 4b — Empirical Comparative Performance & Real-Agent Validation Report

> **Auto-generated from raw machine-readable JSON evidence** by `benchmarks/harness/generate_report.py`. Do not hand-edit metrics.
>
> **Host & Evidence Scope**: Measured locally on `Windows-11-10.0.26300-SP0` (`x86_64`, Rust `--release --locked`, AER HEAD `a5bdf2f53b4b` on `2026-12-29T11:16:28Z`). Linux, macOS, and Windows ARM64 native execution on this final Phase 4b commit remain `unverified` locally until four-platform remote CI runs.

## 1. Pinned Subjects, Official Binaries & Evidence Files

| Subject | Source / Version | Binary (`x86_64` Windows) | Size | SHA-256 (prefix) | Evidence Tag |
| --- | --- | --- | ---: | --- | --- |
| **AER Phase 4b (optimized)** | Branch `feat/phase-4a-competitive-performance` (`a5bdf2f5`) | `aer.exe` | `4.36 MiB` | `1740181667D7D63A` | `measured` |
| AER Phase 4a (frozen) | Frozen commit `37421711` | `aer-phase4a.exe` | `4.23 MiB` | `F915FDB54E252506` | `measured` |
| AER Phase 3b (frozen) | Frozen commit `e7561158` (incl. `db16bbe1`) | `aer-phase3b.exe` | `1.64 MiB` | `8F01E72D1675A448` | `measured` |
| Fastsh (`QwinkleTee/fastsh`) | Official `v2.0.3` release | `fastsh-windows-x86_64.exe` | `20.11 MiB` | `3623FB92307A8C8A` | `reproduced` |
| RTK (`rtk-ai/rtk`) | Official `v1.4.0` release | `rtk.exe` | `18.80 MiB` | `170AA3D740EBEEA2` | `reproduced` |
| Sill (`lemonadesaltbagel/sill`) | Official unmodified `v0.6.4` release | `bash.exe` | `25.53 MiB` | `0C7659DAE949AEE2` | `reproduced` |
| ripgrep (`BurntSushi/ripgrep`) | Official `16.0.0` release | `rg.exe` | `3.89 MiB` | `A140AC0EC5346E6A` | `measured` |
| fd (`sharkdp/fd`) | Official `10.5.2` release | `fd.exe` | `3.97 MiB` | `2FE8ED92C57E0D1B` | `measured` |

Machine-readable evidence & frozen protocol:
- Protocol: `benchmarks/methodology/phase4b-protocol.json`
- Multi-product deterministic suite: `benchmarks/results/phase4b-multi-product.json`
- Genuine isolated Antigravity multi-arm pilot: `benchmarks/results/phase4b-real-antigravity-pilot.json`

## 2. Scorecard A — Execution Performance (`measured` / `reproduced`)

Every row carries an explicit 5-tier comparison classification (`exact_semantic_parity`, `equivalent_task_outcome`, `feature_specific`, `non_equivalent_informational`, `unsupported`). True cold runs clear Fastsh's persisted disk trigram index (`%LOCALAPPDATA%\fastsh\cache\idx\*.fidx`); Fastsh disk-warm is reported separately.

### A1. Startup, Native Micro-Ops, Repository Search, Incremental Search & Log Analytics

| Workload | Class | AER Phase 4b (MCP) | AER Phase 4a (MCP) | Fastsh v2.0.3 (MCP) | Independent Baseline (`rg`/`fd`/shell) | Delta & Notes |
| --- | --- | --- | --- | --- | --- | --- |
| **MCP cold startup** (spawn → `initialize`) | `exact_semantic_parity` | `21.08 ms` (p95 `21.98`, n=7) | `21.44 ms` (p95 `22.50`, n=7) | `94.14 ms` (p95 `96.03`, n=7) | AER 3b: `11.32 ms` (p95 `12.66`, n=7) | **4.46× faster** vs Fastsh |
| **Micro `pwd`** | `exact_semantic_parity` | `0.30 ms` (p95 `0.40`, n=100) | `0.36 ms` (p95 `0.44`, n=100) | `0.35 ms` (p95 `0.39`, n=100) | `cmd`: `8.88 ms` (p95 `9.70`, n=25); PS5.1: `160.2 ms` | **1.15× faster** vs Fastsh; **529×** vs PS5.1 |
| **Find `.py` (3,500 files, TRUE COLD)** | `equivalent_task_outcome` | `11.24 ms` (p95 `13.10`, n=7) | `11.78 ms` (p95 `13.12`, n=7) | `17.41 ms` (p95 `18.66`, n=7) | `fd 10.5.2`: `36.79 ms` (p95 `39.74`, n=7) | **1.55× faster** vs Fastsh; **3.27× faster** vs `fd` |
| **Find `.py` (3,500 files, WARM)** | `equivalent_task_outcome` | `0.99 ms` (p95 `1.28`, n=30) | `1.00 ms` (p95 `1.22`, n=30) | `2.72 ms` (p95 `2.90`, n=30) | N/A | **2.74× faster** vs Fastsh |
| **6-symbol search (3,500 files, TRUE COLD)** | `exact_semantic_parity` | `46.49 ms` (p95 `47.43`, n=7) *(fresh proc `48.57 ms`)* | `55.65 ms` (p95 `59.10`, n=7) | `85.25 ms` (p95 `92.09`, n=7) *(no `.fidx`)* | `rg 16.0.0`: `67.83 ms` (p95 `91.46`, n=7) | **1.83× faster** vs Fastsh true cold; **1.46× faster** vs `rg`; **-16.4%** vs 4a |
| **6-symbol search (Fastsh persisted `.fidx` disk-warm)** | `feature_specific` | `unsupported` *(in-memory snapshot only)* | `unsupported` | `21.69 ms` (p95 `23.82`, n=7) | N/A | Fastsh persists trigram index to disk across restarts |
| **6-symbol search (WARM process, UNSEEN patterns)** | `exact_semantic_parity` | `1.84 ms` (p95 `1.91`, n=5) | `58.45 ms` (p95 `59.58`, n=5) | `2.56 ms` (p95 `3.75`, n=5) | N/A | **1.39× faster** vs Fastsh; **31.8×** vs 4a |
| **6-symbol search (WARM repeat)** | `exact_semantic_parity` | `0.63 ms` (p95 `0.74`, n=30) | `0.60 ms` (p95 `0.68`, n=30) | `2.06 ms` (p95 `2.21`, n=30) | N/A | **3.26× faster** vs Fastsh |
| **Incremental search after 1-file edit (0 ms sleep, 1,200 files)** | `exact_semantic_parity` | `1.63 ms` (p95 `2.09`, n=10) *(stale=0)* | `unsupported` | `1.99 ms` (p95 `8.26`, n=10) *(stale=0)* | N/A | **1.22× faster** median; **3.95×** tighter p95; 0 stale |
| **Top-3 largest `.py` (3,500 files, TRUE COLD)** | `equivalent_task_outcome` | `28.06 ms` (p95 `29.43`, n=7) | `32.92 ms` (p95 `34.19`, n=7) | `215.74 ms` (p95 `220.09`, n=7) | N/A | **7.69× faster** vs Fastsh |
| **Top-3 largest `.py` (3,500 files, WARM)** | `equivalent_task_outcome` | `0.72 ms` (p95 `0.92`, n=25) | N/A | `107.36 ms` (p95 `109.52`, n=25) | N/A | **148.49× faster** vs Fastsh |
| **60k logs `status=500` count-only (COLD)** | `exact_semantic_parity` | `9.32 ms` (p95 `9.82`, n=7) | N/A | `16.02 ms` (p95 `16.85`, n=7) | `rg 16.0.0`: `30.61 ms` (p95 `32.57`, n=7) | **1.72× faster** vs Fastsh; **3.28× faster** vs `rg` |
| **60k logs top-3 IPs (`status=500`, COLD)** | `exact_semantic_parity` | `9.35 ms` (p95 `9.78`, n=7) | N/A | `23.91 ms` (p95 `24.94`, n=7) | N/A | **2.56× faster** vs Fastsh |
| **60k logs top-3 IPs (`status=500`, WARM)** | `exact_semantic_parity` | `0.57 ms` (p95 `0.69`, n=25) | N/A | `10.76 ms` (p95 `11.08`, n=25) | N/A | **18.82× faster** vs Fastsh |
| **HELD-OUT 1,200-file 4-symbol search (TRUE COLD)** | `exact_semantic_parity` | `21.49 ms` (p95 `23.61`, n=7) | `26.53 ms` (p95 `29.25`, n=7) | `37.98 ms` (p95 `42.03`, n=7) | `rg 16.0.0`: `47.68 ms` (p95 `49.06`, n=7) | **1.77× faster** vs Fastsh; **2.22× faster** vs `rg` |
| **HELD-OUT 1,200-file 4-symbol search (WARM)** | `exact_semantic_parity` | `0.75 ms` (p95 `0.86`, n=30) | N/A | `1.50 ms` (p95 `1.81`, n=30) | N/A | **2.01× faster** vs Fastsh |
| **HELD-OUT 1,200-file find `.py` (TRUE COLD)** | `exact_semantic_parity` | `8.12 ms` (p95 `10.61`, n=7) | N/A | `16.12 ms` (p95 `18.93`, n=7) | `fd 10.5.2`: `39.76 ms` (p95 `41.73`, n=7) | **1.98× faster** vs Fastsh; **4.89× faster** vs `fd` |
| **Git HEAD short SHA** | `equivalent_task_outcome` | `0.80 ms` (p95 `1.22`, n=15) | N/A | `50.90 ms` (p95 `56.37`, n=15) | direct `git`: `37.06 ms` (p95 `40.29`, n=15) | **63.39× faster** vs Fastsh; **46.15× faster** vs `git` |
| **Orphan-pipe 25s child (`worker_boot.py`)** | `equivalent_task_outcome` | `48.86 ms` (p95 `53.28`, n=5) | N/A | `82.43 ms` (p95 `92.71`, n=5) | stock shell: ~25,000 ms stall | **1.69× faster** vs Fastsh; `Cleanup::Confirmed` |
| **Minimal supervised process (`aer --version`)** | `exact_semantic_parity` | `7.11 ms` (p95 `7.54`, n=30) | `7.46 ms` (p95 `8.32`, n=30) | `unsupported` | AER 3b: `7.01 ms` (p95 `7.37`, n=30) | Parity (`+0.09 ms` vs 3b; faster than 4a) |

### A2. Official RTK v1.4.0 Reproduction & Official Sill v0.6.4 Conformance

> **Token Accounting Note**: Byte reductions below are `measured`; actual LLM tokens are `unavailable` here (see Scorecard B for provider-reported tokens on real Antigravity sessions). Transport note: RTK & Sill run as one-shot CLIs while AER runs via persistent MCP.

| Workload | Class | Direct CLI | Official Competitor | AER Phase 4b (MCP) | Notes |
| --- | --- | --- | --- | --- | --- |
| **`git log -n 20`** (`5477 B` raw) | `equivalent_task_outcome` | `36.58 ms` (p95 `38.58`, n=20) | RTK v1.4.0: `138.65 ms` (p95 `139.90`, n=20), `2652 B` (`-51.58%`) | `digest`: `48.11 ms` (p95 `52.33`, n=20), `2178 B` (`-60.23%`), wire `3084 B` | **2.88× faster** vs RTK with deeper reduction + raw retention |
| **Real `cargo test -p aer-protocol --lib`** (`1613 B` raw) | `equivalent_task_outcome` | `158.04 ms` (p95 `163.95`, n=5) | RTK v1.4.0: `255.09 ms` (p95 `259.52`, n=5), `39 B` (`-97.58%`) | `digest`: `235.51 ms` (p95 `240.94`, n=5), `115 B` (`-92.87%`), wire `1044 B` | RTK produces slightly shorter 1-line summary (`39 B` vs `115 B`); AER keeps structured counts + retained `output_ref` |
| **Windows argv/Unicode/metachar conformance (10 vectors)** | `non_equivalent_informational` *(latency)* / `exact_semantic_parity` *(semantics)* | N/A | Official Sill v0.6.4: **10/10**, `162.31 ms` (p95 `172.18`, n=10) | AER Phase 4b: **10/10**, `44.44 ms` (p95 `56.30`, n=10) | Exact 10/10 semantic parity; transport differs (CLI vs MCP) |

## 3. Scorecard B — Genuine Antigravity Model Experiments (`measured`)

- **Client**: `Google Antigravity CLI (agy --no-server)` (`1.6.4`)
- **Model**: `claude-sonnet-5-5-low` — *Installed Antigravity CLI (agy) exposes Gemini and Claude models, not OpenAI Codex models. This experiment uses genuine Antigravity + claude-sonnet-5-5-low sessions rather than substituting separate Codex CLI and mislabeling it as Antigravity.*
- **RTK Status**: `unsupported (RTK v1.4.0 ships as CLI wrapper/hook, not an Antigravity MCP server)`
- **Session Ledger**: `30` scheduled isolated sessions (`5` tasks × 3 arms × 2 modes, counterbalanced seed `20260417`): **`17` completed cleanly** (`status=SUCCESS`, `tokens > 0`), **`1` interrupted mid-session as quota expired** (`status=ERROR`, `tokens > 0`), and **`12` aborted at turn 0 due to Antigravity 5-hour model quota exhaustion** (`exit_code=3`, `0%` remaining). All sessions are reported explicitly.
- **Statistical Power Disclosure**: Because quota exhaustion capped the pilot at `17` cleanly completed sessions (4 paired `guided` tasks across AER vs Fastsh; 1–5 per arm in `natural`), **evidence is insufficient to claim statistically significant real-agent task superiority** (`unpowered pilot`). Key behavioral findings are measured below.

### B1. Completed Genuine Sessions Summary (`tokens > 0`, excluding turn-0 quota aborts)

| Mode | Arm | Completed / Scheduled | Objective Pass Rate | Median Wall | Median Tool Dur | Mean Tool Calls | Engine Selected | Mean Engine Coverage | Error Tool Calls | Median Input / Output / Cache-Read / Total Tokens (Provider-Reported) | API Cost |
| --- | --- | :---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| `natural` | `stock` | `2 / 5` | **2/2 (100.0%)** | `17.98s` | `1.85s` | `1.50` | 0/2 (`0%`) | `0.0%` | 0 | `37,758` / `408` / `78,226` / **`38,167`** (sum `76,334`) | `unavailable` |
| `natural` | `fastsh` | `1 / 5` | **1/1 (100.0%)** | `19.42s` | `2.26s` | `2.00` | 0/1 (`0%`) | `0.0%` | 0 | `38,808` / `383` / `101,138` / **`39,191`** (sum `39,191`) | `unavailable` |
| `natural` | `aer4b` | `5 / 5` | **4/5 (80.0%)** | `20.38s` | `3.11s` | `1.60` | 0/5 (`0%`) | `0.0%` | 0 | `36,329` / `393` / `55,441` / **`36,765`** (sum `186,659`) | `unavailable` |
| `guided` | `stock` | `1 / 5` | **1/1 (100.0%)** | `21.59s` | `4.04s` | `2.00` | 0/1 (`0%`) | `0.0%` | 0 | `36,546` / `527` / `101,157` / **`37,073`** (sum `37,073`) | `unavailable` |
| `guided` | `fastsh` | `4 / 5` | **4/4 (100.0%)** | `19.62s` | `2.07s` | `3.75` | 4/4 (`100%`) | `39.6%` | 3 | `37,501` / `537` / `148,258` / **`38,037`** (sum `152,714`) | `unavailable` |
| `guided` | `aer4b` | `4 / 5` | **3/4 (75.0%)** | `23.15s` | `3.90s` | `5.00` | 4/4 (`100%`) | `42.9%` | 0 | `38,700` / `946` / `174,124` / **`39,646`** (sum `158,872`) | `unavailable` |

### B2. Key Empirical Findings from Genuine Antigravity Sessions

1. **Natural MCP Adoption = `0%` for Both Engines**: Without explicit user/rule guidance, `claude-sonnet-5-5-low` invoked stock `run_command` in `100%` of `natural` sessions (`0/5` for AER, `0/2` for Fastsh), because Antigravity exposes `run_command` eagerly while lazy-loading MCP schemas behind `read_file` + `call_mcp_tool`. Registering an MCP server alone does NOT guarantee agent adoption without workspace/agent rules.
2. **Guided MCP Adoption = `100%` for Both Engines**: With symmetric 1-sentence guidance, both AER (`4/4`) and Fastsh (`4/4`) were actively selected on `T1`–`T4`.
3. **Orphan-Pipe Real-Agent Impact (`T4_orphan_worker`)**: When running via stock `run_command` (`natural/aer4b`), the 25s orphan child stalled the agent for **`48.1s`** (3 `run_command` attempts). With guided `aer:aer_execute`, the agent finished in **`19.3s`** with `0` tool errors (vs Fastsh `19.5s` with `1` `fastsh:run[ERROR]` retry) — a **2.49× real end-to-end speedup** over stock shell hang.
4. **Schema Discovery Tax & Honest Guided Comparison (`T1`–`T4`)**: In Antigravity's lazy MCP loading model, both Fastsh and AER pay 1–3 extra `read_file` turns to inspect `<appDataDir>/mcp/<server>/*.json` (~1–2k extra input tokens and ~2–5s extra wall time vs 1-turn stock `run_command` on fast single-shot queries). On the 4 guided tasks (`T1`–`T4`), Fastsh passed **4/4** (`20.1s` median, `38,038` median tokens, 3 tool errors across retries) while AER passed **3/4** (`23.2s` median, `39,646` median tokens, **0** AER tool errors — on `T1`, `aer_native` returned exact `.gitignore`-respecting counts `6/1/14`, but the model cross-checked with PowerShell `run_command` which miscounted `ignored_build/`).

### B3. Complete Per-Session Ledger (`benchmarks/results/phase4b-real-antigravity-pilot.json`)

| Mode | Task | Arm | Status | Pass | Wall | Tool Calls (Engine) | Total Tokens | Tool Sequence |
| --- | --- | --- | --- | :---: | ---: | ---: | ---: | --- |
| `guided` | `T1_symbol_audit` | `aer4b` | `SUCCESS` | FAIL | `27.1s` | 6 (4) | `41,377` | `read_file, aer:aer_native, aer:aer_native, aer:aer_native, aer:aer_native, run_command` |
| `guided` | `T1_symbol_audit` | `fastsh` | `SUCCESS` | **PASS** | `19.7s` | 4 (1) | `38,200` | `read_mcp_resource_placeholder[ERROR], read_file, read_file, fastsh:run` |
| `guided` | `T1_symbol_audit` | `stock` | `quota_exhausted` | `N/A` | `11.5s` | 0 (0) | `unavailable` | `-` |
| `guided` | `T2_top_file` | `aer4b` | `SUCCESS` | **PASS** | `24.5s` | 5 (2) | `39,538` | `read_file, read_file, aer:aer_native, aer:aer_native, run_command` |
| `guided` | `T2_top_file` | `fastsh` | `SUCCESS` | **PASS** | `17.8s` | 3 (1) | `37,875` | `read_file, read_file, fastsh:run` |
| `guided` | `T2_top_file` | `stock` | `SUCCESS` | **PASS** | `21.6s` | 2 (0) | `37,073` | `run_command, run_command` |
| `guided` | `T3_log_60k` | `aer4b` | `SUCCESS` | **PASS** | `21.8s` | 5 (2) | `39,754` | `read_file, read_file, aer:aer_native, aer:aer_native, run_command` |
| `guided` | `T3_log_60k` | `fastsh` | `SUCCESS` | **PASS** | `20.5s` | 4 (2) | `39,079` | `read_file, read_file, fastsh:run[ERROR], fastsh:run` |
| `guided` | `T3_log_60k` | `stock` | `quota_exhausted` | `N/A` | `11.4s` | 0 (0) | `unavailable` | `-` |
| `guided` | `T4_orphan_worker` | `aer4b` | `SUCCESS` | **PASS** | `19.3s` | 4 (1) | `38,203` | `read_file, read_file, read_file, aer:aer_execute` |
| `guided` | `T4_orphan_worker` | `fastsh` | `SUCCESS` | **PASS** | `19.5s` | 4 (2) | `37,560` | `read_file, run_command, fastsh:run[ERROR], fastsh:run` |
| `guided` | `T4_orphan_worker` | `stock` | `quota_exhausted` | `N/A` | `11.3s` | 0 (0) | `unavailable` | `-` |
| `guided` | `T5_bugfix_verify` | `aer4b` | `quota_exhausted` | `N/A` | `11.6s` | 0 (0) | `unavailable` | `-` |
| `guided` | `T5_bugfix_verify` | `fastsh` | `quota_exhausted` | `N/A` | `11.1s` | 0 (0) | `unavailable` | `-` |
| `guided` | `T5_bugfix_verify` | `stock` | `quota_exhausted` | `N/A` | `11.7s` | 0 (0) | `unavailable` | `-` |
| `natural` | `T1_symbol_audit` | `aer4b` | `SUCCESS` | FAIL | `21.3s` | 1 (0) | `36,552` | `run_command` |
| `natural` | `T1_symbol_audit` | `fastsh` | `quota_exhausted` | `N/A` | `11.8s` | 0 (0) | `unavailable` | `-` |
| `natural` | `T1_symbol_audit` | `stock` | `quota_exhausted` | `N/A` | `26.6s` | 0 (0) | `unavailable` | `-` |
| `natural` | `T2_top_file` | `aer4b` | `SUCCESS` | **PASS** | `18.1s` | 1 (0) | `36,397` | `run_command` |
| `natural` | `T2_top_file` | `fastsh` | `ERROR` | FAIL | `20.5s` | 1 (0) | `35,562` | `run_command` |
| `natural` | `T2_top_file` | `stock` | `quota_exhausted` | `N/A` | `12.0s` | 0 (0) | `unavailable` | `-` |
| `natural` | `T3_log_60k` | `aer4b` | `SUCCESS` | **PASS** | `17.5s` | 1 (0) | `36,765` | `run_command` |
| `natural` | `T3_log_60k` | `fastsh` | `quota_exhausted` | `N/A` | `11.5s` | 0 (0) | `unavailable` | `-` |
| `natural` | `T3_log_60k` | `stock` | `SUCCESS` | **PASS** | `16.9s` | 1 (0) | `37,168` | `run_command` |
| `natural` | `T4_orphan_worker` | `aer4b` | `SUCCESS` | **PASS** | `48.1s` | 3 (0) | `37,698` | `run_command, run_command, run_command` |
| `natural` | `T4_orphan_worker` | `fastsh` | `quota_exhausted` | `N/A` | `12.6s` | 0 (0) | `unavailable` | `-` |
| `natural` | `T4_orphan_worker` | `stock` | `quota_exhausted` | `N/A` | `11.3s` | 0 (0) | `unavailable` | `-` |
| `natural` | `T5_bugfix_verify` | `aer4b` | `SUCCESS` | **PASS** | `20.4s` | 2 (0) | `39,247` | `run_command, run_command` |
| `natural` | `T5_bugfix_verify` | `fastsh` | `SUCCESS` | **PASS** | `19.4s` | 2 (0) | `39,191` | `run_command, run_command` |
| `natural` | `T5_bugfix_verify` | `stock` | `SUCCESS` | **PASS** | `19.1s` | 2 (0) | `39,166` | `run_command, run_command` |

## 4. Scorecard C — Resource Efficiency, Concurrency & Cancellation (`measured`)

### C1. Live MCP Process Footprint (Win32 `GetProcessMemoryInfo`, `GetProcessTimes`, `GetProcessHandleCount`)

| Subject | Idle Working Set / Peak | Idle Handles | Post-Workload Working Set / Peak | Post-Workload CPU (User + Kernel) | Post-Workload Handles | Clean Shutdown | MCP `tools/list` Schema |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **AER Phase 4b** | `4.73` / `4.83 MiB` | `61` | `16.13` / `25.81 MiB` | `5750 ms` (`2969`u + `2781`k) | `76` | `2.93 ms` | `5353 B` (5 tools) |
| AER Phase 4a | `4.72` / `4.82 MiB` | `61` | `15.65` / `16.98 MiB` | `6000 ms` (`2891`u + `3109`k) | `70` | `2.39 ms` | `5067 B` (5 tools) |
| Fastsh v2.0.3 | `10.96` / `11.25 MiB` | `155` | `31.00` / `44.53 MiB` | `4562 ms` (`2188`u + `2375`k) | `191` | `5.23 ms` | `5380 B` (3 tools) |

### C2. Concurrent Independent MCP Session Scaling (1–16 Sessions) & Live Cancellation

| Concurrent Sessions | Supervised Process (`aer --version`) Throughput | Process Median / p95 | Process Failures | Native `stat` Throughput | Native Median / p95 | Native Failures |
| ---: | ---: | ---: | :---: | ---: | ---: | :---: |
| **1** | `92.8 ops/s` | `7.33` / `11.54 ms` | **0** | `672.9 ops/s` | `0.39` / `0.57 ms` | **0** |
| **2** | `158.7 ops/s` | `8.96` / `13.75 ms` | **0** | `1184.9 ops/s` | `0.47` / `0.65 ms` | **0** |
| **4** | `250.8 ops/s` | `11.94` / `15.78 ms` | **0** | `2049.2 ops/s` | `0.64` / `0.93 ms` | **0** |
| **8** | `317.1 ops/s` | `20.67` / `25.21 ms` | **0** | `3108.0 ops/s` | `0.95` / `1.65 ms` | **0** |
| **16** | `342.5 ops/s` | `42.39` / `47.15 ms` | **0** | `3675.5 ops/s` | `2.09` / `3.29 ms` | **0** |

- **Live MCP cancellation latency**: `8.04 ms` (p95 `15.22`, CI95 `[6.78, 12.61]`, n=10), `10/10` `outcome=cancelled` + `cleanup=confirmed` (`measured`).

## 5. Scorecard D — Engineering Quality, Cache Consistency & Honest Limitations

| Dimension | AER Phase 4b | Evidence |
| --- | --- | --- |
| **Cache Consistency Modes** | Explicit `strict` (default), `watcher_assisted`, `bypass` returning `CacheGuarantee` (`strictly_validated`, `immutable_snapshot`, `watcher_assisted_eventual`, `uncached_fresh`) | `crates/cli/src/cache.rs`, `phase4b.rs` (`measured`) |
| **Zero-Sleep Cache Correctness** | 500-op seeded randomized mutation stress with **0 ms sleep**, racy-mtime SHA-256 content guard + fail-closed racy directory guard, nested `.gitignore` & same-branch git ref validation, synchronous invalidation after `aer_execute` | **0 stale hits** across 500 ops (`phase4b::seeded_500_op_randomized_zero_sleep_cache_stress`, `measured`) |
| **Native Authorization & Bounds** | Default-deny trusted-local workspace authorization, worktree `commondir` escape guard, `.take(MAX_NATIVE_FILE_BYTES + 1)` growing-file protection, bounded patterns/paths/log keys/singleflight keys | `phase4b::bounded_execution_and_worktree_escape_guards` (`measured`) |
| **Multi-Ecosystem Context Engine** | Explicit `exact` (default) / `compact` / `digest` with retained `output_ref` recovery across Rust (`cargo`), Python (`pytest`), JS/TS (`jest`/`vitest`/`tsc`), Go (`go test`/`go build`), and `git` | `phase4b::multi_ecosystem_context_digests_preserve_evidence` (`measured`) |
| **Safety Boundary** | `unsafe_code = "forbid"` in `aer-protocol`, `aer-runtime`, and `aer-cli`; audited FFI confined to OS backends only; Windows Job Objects + Linux cgroup v2 | Cargo workspace lints + 10× Windows supervisor concurrency stress (`measured`) |
| **Platform Verification** | Windows x64 (`measured` locally); Linux x64, Windows ARM64, macOS (`unverified` on final Phase 4b commit pending remote CI push; Phase 4a `3742171` passed Linux/Win-x64/Win-ARM64 CI) | Local verification + GitHub Actions ledger |

### Honest Remaining Weaknesses & Limitations

1. **Persisted Disk Trigram Index (Fastsh feature)**: Fastsh v2.0.3 persists `.fidx` trigram indexes on disk across process restarts (`21.69 ms` disk-warm vs AER's `46.49–48.57 ms` true cold on 3,500 files). AER deliberately keeps its trigram search snapshot bounded in memory only so it never serves unvalidated cross-restart disk state; once the MCP session is alive, AER's in-memory trigram snapshot beats Fastsh on unseen patterns (`1.84 ms` vs `2.56 ms`) and beats Fastsh `3.26×` on warm repeats.
2. **Minimal Process Supervision Overhead vs Phase 3b**: AER Phase 4b `aer_execute` (`7.11 ms`) is `+0.09 ms` relative to frozen Phase 3b (`7.01 ms`) (and faster than Phase 4a's `7.46 ms`) due to racy-window executable identity verification, synchronous cache invalidation hooks, and context pipeline bookkeeping.
3. **RTK Extreme 1-Line Compression on Passing `cargo test`**: RTK v1.4.0 emits `39 B` on passing `cargo test` vs AER's `115 B` digest (which explicitly discloses the lossy transformation and includes a retained `output_ref` handle for exact recovery).
4. **Symlink Multi-Call Binaries (e.g. `rustup` proxy `cargo.exe`)**: `aer approve --exe` intentionally canonicalizes symlinks to prevent alias redirection, which resolves `cargo.exe` to `rustup.exe` unless operators approve the toolchain binary (`rustup which cargo`).
5. **Cross-Platform CI & Codex Model Surface**: Final Phase 4b commit has not yet been pushed to remote four-platform CI (per local-only workflow rules), and installed `agy` CLI exposes Gemini/Claude models rather than OpenAI Codex models.

## 6. Reproduction Commands

```bash
# Mandatory Rust verification gates
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo build --workspace --release --locked

# Multi-product deterministic benchmark suite
python benchmarks/independent/run_phase4b_suite.py --repo . --aer4b target/release/aer.exe ...

# Genuine isolated Antigravity multi-arm pilot
python benchmarks/agent_tasks/run_real_antigravity_pilot.py --fixtures <dir> --aer4b target/release/aer.exe --fastsh <fastsh> --model claude-sonnet-5-5-low --out benchmarks/results/phase4b-real-antigravity-pilot.json

# Regenerate this report from raw JSON evidence
python benchmarks/harness/generate_report.py --multi-product benchmarks/results/phase4b-multi-product.json --pilot benchmarks/results/phase4b-real-antigravity-pilot.json --out benchmarks/results/REPORT.md
```
