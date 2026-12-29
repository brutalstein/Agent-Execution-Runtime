# Roadmap and exit gates

A milestone is complete only when its evidence exists for the exact reviewed commit. Never waive a gate to increase a score.

## Phase 0: foundation

- Pinned toolchain, locked Rust workspace and cross-OS CI.
- Bounded request validation, fail-closed admission and exhaustive lifecycle transition tests.
- CLI doctor and dry-run plan; no execution claim.
- Research, threat model, semantic contract and evidence rules.
- Gate: all CI jobs green; no known blocking contract defect; review limitations. Until then status is candidate.

## Phase 1a: orchestration boundary (verified in PR #2)

Define an in-process trusted backend interface, exact-once dispatch within a call (no implicit replay), monotonic local operation IDs, bounded output retention, cancellation/deadline control, and fail-closed receipt normalization. Exercise a deterministic subprocess fixture on all CI platforms. Gate: all phase-0 and phase-1a checks green; receipt and output contract reviewed. This does not prove native process supervision, enforcement, or a wire protocol.

## Phase 1b-Windows: first trusted-local supervisor (candidate)

See docs/windows-supervisor.md for the scoped Job Object supervisor, explicit operator configuration, authorization, bounded raw output and native tests. Windows CI and review must verify this candidate. It is not a sandbox. Native failure injection, ARM64 evidence and Unix supervision remain separate gates.

## Phase 1b-Windows hardening (candidate)

Operator-configured process and committed-memory quotas, independent live process-handle checks, repeated launch failure/handle-leak checks, native ARM64 CI. Gate: all four platforms and dedicated native tests pass. Further native failure injection and CPU/disk quotas remain open; see docs/windows-hardening.md.

## Phase 1c: cooperative Unix native execution (candidate)

See docs/unix-supervisor.md. Native Linux/macOS tests plus unchanged Windows regression gate. Cooperative cleanup requires explicit operator opt-in and is not full process-tree containment. Indeterminate results quarantine the instance. Strong containment, quotas and comprehensive fault injection remain open.

## Phase 1c hardening (candidate)

Native parent descriptor-inventory regression, independent concurrent
group cancellation and missing-wait-ownership checks. Require the full
four-platform gate. Explicitly document ambient descriptor inheritance;
a fail-closed child descriptor boundary, per-process quotas, stronger
containment and full native error injection are still open.

## Phase 1b/1c remaining: first trusted-local execution

Implement a minimal, explicit local direct-exec path; reject untrusted callers. Define executable/cwd/env authorization, native argument fidelity, no-shell default, bounded streaming, timeout/cancellation, real exit status, cleanup and indeterminate outcomes. Windows and Unix process-tree containment need native tests; never represent that containment as a sandbox. Wire schemas and golden fixtures only when real semantics exist. Gate: native CI proves no false success, bounded output and cleanup on every claimed platform, including descendant-held pipes and failure injection.

## Phase 2a: Linux ambient descriptor boundary (candidate)

Fail closed using native close_range(CLOSE_RANGE_CLOEXEC) before execve.
Gate: positive control exposing synthetic host file/socket descriptors,
negative AER tests, unchanged parent state, injected unavailable-kernel
error and full platform CI. macOS inheritance remains a separate gate.

## Phase 2b: Darwin ambient descriptor boundary (candidate)

Native posix_spawn with CLOEXEC_DEFAULT, session creation, explicit
standard streams and child-only cwd, direct-child wait ownership.
Gate: unchanged complete matrix, real file/socket negative tests on
both Unix platforms, session identity and removed-cwd regressions.
No generic IPC or filesystem sandbox claim.

## Phase 2c: Linux cgroup v2 resource primitives (verified)

A separate crate configures and verifies finite CPU, memory and task
limits in a fresh explicitly delegated group. Real kernel probes pass
as an ordinary user in a transient delegated service.

## Phase 2d: runtime resource integration, multi-program allowlists and supervisor hardening (candidate)

- Integrate `aer-linux-resources` optionally into `UnixBackend` on
  Linux with one-shot pre-exec attachment, `cgroup.kill` cleanup,
  `populated=0` verification, mandatory group removal and quarantine
  on unconfirmed cleanup, while keeping capability declarations honest.
- Add operator-configured multi-program allowlists (`approve`) on both
  Windows and Unix backends with duplicate-alias rejection.
- Add Windows Job Object CPU hard-cap (`with_cpu_rate_percent`),
  `DIE_ON_UNHANDLED_EXCEPTION` and `JobObjectBasicUIRestrictions` with
  readback verification, checked `TerminateJobObject`, concurrent job
  isolation tests and timeout-inclusive handle-leak regression.
- Harden Unix supervision with `EINTR`-safe `waitid`, `poll()`-driven
  pipe readiness, and injected cgroup attachment failure tests.
- Enforce `ExecutionState::transition` in `Runtime::execute`, add
  `Display`/`Error` implementations across protocol/runtime/backend
  errors, record `backend_id`/control flags on `Receipt`, and track
  loss-aware `stdout_total_bytes`/`stderr_total_bytes`/`discarded_bytes`.
- Gate: full four-platform CI matrix (`ubuntu-24.04`, `windows-2025`,
  `windows-11-arm`, `macos-15`) plus six end-to-end delegated Linux
  cgroup v2 runtime probes including session-escaping (`setsid`)
  descendant cleanup and cgroup FD non-inheritance. (Verified on `main`
  commit `4d56201`.)

## Phase 2e: runtime reliability & failure-safety hardening (verified)

Verified on `main` (`25949c6`) across `ubuntu-24.04` (88 Cargo tests +
delegated Linux cgroup v2 probes), `macos-15` (81 tests),
`windows-2025` (89 tests), and `windows-11-arm` (89 tests).

## Phase 3a: production-quality execution CLI & integration foundation (verified on PR #12)

- Installable `aer` CLI (`cargo install --path crates/cli --locked`)
  and reusable `aer_cli` library backed exclusively by `aer-protocol`,
  `aer-runtime`, and the native Windows/Unix backends.
- Versioned per-user operator configuration (`schema_version = 1`),
  `init`, `config path|show`, `approve`, `programs list|remove`,
  upgraded `doctor` (text + JSON), `plan` (offline & configured
  dry-run), and `run` (exact `--` arg forwarding, Ctrl+C cancellation,
  timeout/output bounds, lossless raw stdout/stderr, documented exit
  codes, and `--format json` structured receipts).
- Added Linux delegated cgroup v2 pre-launch cancellation and live
  timeout probes to `aer-cgroup-runtime-probe` (closing the remaining
  Phase 2e kernel-probe gap).
- Reproducible baseline overhead benchmark (`baseline_bench` example)
  comparing direct native execution against `aer run` (text and JSON).
- Verified across the four-platform CI matrix (`ubuntu-24.04`,
  `macos-15`, `windows-2025`, `windows-11-arm`) on commit `2f30d65`.

## Phase 3b: high-performance execution engine & AI-agent integrations (local candidate)

- **Native & cold-path optimization**: Windows `DETACHED_PROCESS`
  (eliminating per-child `conhost.exe` creation), event-driven
  `WaitForSingleObject` supervision & cleanup waiting, 64 KiB pipe buffers,
  zero-allocation Windows `authorize()` check, `Arc`-shared immutable
  program tables with `try_clone_session()`, and `[profile.release]` thin
  LTO (< 1 MiB release binary, > 55% total cold-path overhead reduction and
  < 1 ms warm in-process overhead over raw `std::process::Command`).
- **Warm execution sessions (`WarmSession`)**: Automatic config/executable
  invalidation, operator-approved workspace `allowed_cwds` scoping,
  bounded concurrency with backpressure, per-session quarantine isolation,
  and fresh OS Job Object / cgroup v2 leaf per execution.
- **Production stdio MCP server (`aer mcp`)**: Supports MCP `2025-11-25`,
  `2025-06-18`, `2025-03-26`, and `2024-11-05` with 2 MiB frame bounds,
  duplicate request-ID rejection, real-time `notifications/cancelled`, and
  4 compact tools (`aer_capabilities`, `aer_execute`, `aer_execute_batch`,
  `aer_diagnostics`).
- **One-command AI-client integrations & dev onboarding**: Safe,
  transactional `aer integrate` / `aer unintegrate` / `aer integrations
  status|doctor` for Claude Code (MCP + optional conservative Bash
  `PreToolUse` hook), OpenAI Codex (comment-preserving TOML), Cursor, and
  OpenCode (`opencode.json` v2 `mcp.servers` schema), plus read-only
  `aer discover` and explicit `aer profile apply --yes`.
- **Gate**: Local Windows x64 verification (fmt, clippy, workspace tests,
  Phase 3b integration suite, comparative benchmark suite, release install
  & real client detection). Linux, macOS, and Windows ARM64 native execution
  remain unverified until the four-platform CI gate passes.

## Phase 2: verified isolation and portability

Evaluate OS-native and existing sandbox backends. Verify required read/write/network restrictions and lifecycle behavior for each platform, including symlink/junction escape and network bypass tests. Gate: reject unsupported restrictions and pass negative tests; declare limitations and supported environments precisely.

## Phase 3: agent adapter and interoperability

Use the official MCP SDK, negotiate protocol/capabilities, implement cancellation and progress with bounded tool outputs. Validate with real clients; preserve host permission checks. Gate: recorded tool discovery, successful tasks and failure behavior with pinned clients. Add independent wire conformance implementation before calling the contract interoperable.

## Phase 4a: competitive performance, adaptive acceleration & empirical benchmarks (local candidate)

- **Phase 3b defect resolution**: SHA-256 content-hashed `WarmSession` config/executable fingerprinting, O(1) warm `cwd` subdirectory reuse (`try_clone_session_with_cwd`), concurrent quarantine barrier, Windows Job Object `Child::member_handles` teardown-race hardening, non-clobbering `.aer-backup` preservation + multi-file Claude rollback, shell-builtin routing denylist + POSIX path normalization, non-blocking MCP shutdown, and elimination of 2× MCP `2025-06-18`+ wire duplication.
- **First-class Google Antigravity integration**: Auto-discovery of `agy` (`1.6.4` verified), version-aware `aer integrate antigravity` / `unintegrate` / `integrations doctor` across user (`~/.gemini/config/mcp_config.json`) and project (`.agents/mcp_config.json`) scopes, and inclusion in `aer integrate all`.
- **Native acceleration, adaptive cache & context engine**: 11 typed read-only workspace-authorized native operations (`aer_native`), 16-way sharded singleflight `AdaptiveCache` with live filesystem watcher + single-file re-stat verification (0 stale reads across randomized mutation stress), explicit `exact`/`compact`/`digest` output pipeline with bounded queryable raw retention (`query_output`), and reusable `BoundedWorkerPool` with fair parallel batch scheduling.
- **Empirical benchmark framework (`benchmarks/`)**: Frozen Phase 3b baseline, competitor reproduction harnesses for Fastsh v2.0.3, RTK 0.43.0, and Sill v0.6.4, independent held-out + 1–16 session concurrency scaling suite, 25-check 3-track deterministic evaluation, and full evidence report in `benchmarks/results/REPORT.md`.
- **Gate**: Local Windows x64 verification (`fmt`, `clippy -D warnings`, full workspace + Phase 4a tests, release build, and all 5 benchmark suites green). Linux, macOS, and Windows ARM64 require the four-platform CI gate.

## Phase 4: performance and context

Benchmark the unoptimized backend first. Add adaptive routing, bounded raw artifacts and conservative cache only with equivalence tests. Add incremental context only when client state is known. Gate: no correctness regression, statistically supported end-to-end gains versus pinned Fastsh/RTK/native baselines.

## Phase 5: distribution and enterprise readiness

Reproducible or documented build provenance, signed artifacts where applicable, security review, SBOM/dependency audit, compatibility policy, migration and operational controls, remote/tenant isolation. Gate: evidence-based release checklist. No enterprise-ready claims without these tests and operational evidence.
