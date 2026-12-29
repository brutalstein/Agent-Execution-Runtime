# Verification and evidence policy

CI is configured to run formatting, Clippy with warnings denied, locked tests, a release build and a CLI smoke check on Windows, Linux and macOS. A configured job is not a passed job; inspect actual run conclusions and logs for the exact SHA.

PR verification checks out the immutable head commit explicitly rather than relying on a synthetic merge ref. It verifies the checked-out SHA and requires the recorded PR base to be an ancestor. Update stale branches before merge and recheck the base/head against the current PR metadata. Main pushes run verification again. The `foundation-required` gate fails if any matrix job fails, is cancelled, or is skipped. Configure branch protection to require this check before treating it as an enforced merge rule; the workflow alone does not enable repository protection.

| Invariant | Phase-0 test evidence |
| --- | --- |
| Literal arguments, UTF-8 limits, NUL refusal | protocol request tests |
| Default-deny policy and independent operator grants | protocol admission tests |
| No admission with missing capability or insufficient limits | protocol admission tests |
| Terminal immutability, all 49 state transitions | protocol lifecycle tests |
| CLI does not claim execution | CLI integration tests |

Phase-0 tests do not verify process execution, cancellation races, sandboxing, actual agent compatibility, or performance. Future integration tests must use real subprocesses and a deterministic helper binary, never production secrets or live user repositories.

## Phase 1a additions

- Run workspace tests and Clippy with all features in CI; default release builds exclude the test-only fixture binary.
- Scripted backend tests cover validation/admission before dispatch, pre-cancellation, nonzero exit, unconfirmed cleanup, excessive capture, indeterminate results, contradictory control claims, and local IDs.
- Capture tests exercise interleaved binary streams, exact and exceeded combined budgets, incomplete streams, partitioned chunks, and redacted Debug output.
- Native fixture tests exercise literal Unicode/quoted/empty argument transport, real nonzero exit status, and separate raw stdout/stderr on each matrix OS. They intentionally use a bounded deterministic child only, not a general execution backend.
- Neither scripted nor fixture tests prove timeout enforcement, descendant cleanup, race safety, sandboxing or runtime performance.

## Phase 1b-Windows candidate

The dedicated Windows crate adds native supervisor tests under all-features CI, plus authorization and policy regression checks. Non-Windows builds do not run the Windows tests. Inspect actual Windows log counts and outcomes. No release gate is satisfied merely by compilation. Test fixture subprocesses are deliberate, bounded and isolated to temporary workspaces. Native fault injection and platform expansion are remaining gates. See docs/windows-supervisor.md.

## Windows hardening candidate

See docs/windows-hardening.md. The native job matrix adds Windows ARM64, quota positive/negative controls, live independent process-handle termination evidence, and repeated success/failure handle-count regression. Record results for the exact candidate SHA; native ARM64 must actually execute tests. The leak test is a regression, not a comprehensive proof.

## Unix supervisor candidate

Dedicated native Linux/macOS integration tests run in addition to all-feature workspace checks. Verify literal arguments, signal and code results, output budget, deadline, cancellation, independent descendant heartbeat, malformed executable refusal and cooperative-scope authorization. A remaining zombie group is explicitly uncertain; a heartbeat test is not proof of escaped-descendant containment. All four CI platforms must pass. Darwin unreaped-group EPERM is tested independently; it never substitutes for post-reap ESRCH or observed root status. Repeated short exits verify backend reusability.

## Unix hardening candidate

Native Linux/macOS CI additionally runs the isolated descriptor-inventory
regression and independent concurrent-group cancellation test. The
descriptor test has a positive control and covers 68 post-warmup
execution attempts; it does not prove child descriptor inheritance
is restricted. The Unix trust boundary documents this explicitly.

## Phase 2a candidate

Linux native tests exercise a plain-launch positive control and eight
AER launches with inheritable synthetic file and socket descriptors.
A private boundary-error injection checks that exec is refused while
the actual OS errno is preserved. No equivalent Darwin claim yet.
Run the full matrix and inspect the native Linux test logs.

## Phase 2b candidate

macOS and Linux run the same native descriptor inheritance positive
and negative controls, plus session/group identity and removed cwd
failure/reuse tests. The Darwin launch uses a separate native wrapper
but shares cleanup, cancellation and output accounting. Require the
exact full CI matrix, including FD inventory and old Darwin regression
tests. No Mac x64 or earlier macOS release claim without native tests.

## Phase 2c candidate

The normal workspace suite covers pure validation; the mandatory
Linux-only delegated kernel step runs a separate bounded executable
under the ordinary runner user. It must verify actual fork denial,
OOM kill evidence, CPU throttling, populated/empty transition and
owned group removal. No mock or skipped test substitutes for this
step. See docs/linux-resources.md.

## Phase 2d candidate

- Protocol and runtime suites verify `Display`/`Error` formatting and
  error sources, `ExecutionState::transition` enforcement on every
  receipt, `backend_id` and control flags, contradictory terminated
  control claims, excessive output discard on indeterminate/unconfirmed
  reports, and exact loss-aware byte accounting (`stdout_total_bytes`,
  `stderr_total_bytes`, `discarded_bytes`).
- Windows native tests verify Job Object `DIE_ON_UNHANDLED_EXCEPTION`,
  `JobObjectBasicUIRestrictions`, CPU hard-cap setup/readback and
  execution, multi-program allowlists, concurrent independent job
  cancellation, snapshot validation refusal, and 68-attempt handle-leak
  regression (32 successes, 32 spawn failures, 4 live timeouts).
- Unix native tests verify multi-program allowlists, `poll()`-driven
  pipe draining, `EINTR`-safe `waitid`, invalid Linux cgroup parent
  refusal, and injected pre-exec cgroup attachment failure (`EACCES`).
- `scripts/verify-linux-cgroups.sh` runs both `aer-cgroup-probe` (4
  primitive probes) and `aer-cgroup-runtime-probe` (6 end-to-end
  `Runtime<UnixBackend>` delegated cgroup probes: `pids.max`,
  `memory.max` OOM `SIGKILL`, `cpu.max`, `setsid()` session-escaping
  descendant cleanup via `cgroup.kill`, cgroup FD non-inheritance, and
  spawn-failure cgroup removal + backend reuse) as an ordinary non-root
  user on Ubuntu CI.

## Phase 2e candidate

- Narrow deterministic failure-injection seams verify: partial cgroup
  configuration cleanup vs unresolved cleanup error propagation, limit
  readback mismatch, attachment preparation failure, pre-exec
  attachment failure, cancellation and deadline expiration after
  resource preparation but before OS spawn, native launch failure after
  preparation, pipe nonblocking failure (`exceptional_cleanup`),
  interrupted `reap` (`EINTR` retry), `signal_group`/`reap`/snapshot/
  `TerminateJobObject` failures and backend quarantine, cleanup deadline
  expiration, exact-once cleanup / duplicate-drop prevention, repeated
  recoverable execution, repeated barrier-synchronized concurrent waves,
  and non-fabricated `ResourceEvidence`/`CleanupEvidence`.
- Local Windows x64 verification covers `aer-protocol`, `aer-runtime`,
  `aer-cli`, pure `aer-linux-resources` metrics/ownership tests, and
  all native `aer-backend-windows` unit, supervisor, and handle-leak
  tests. Native Linux, macOS, Windows ARM64, and real delegated Linux
  cgroup v2 probes require execution on those hosts / CI before marking
  Phase 2e verified.

## Phase 3a candidate

- `aer-cli` unit tests verify duration/size parsing, strict `--`
  argument separation, RFC 4648 base64 encoding, and nonzero exit-code
  mapping (including Windows DWORD `256` -> CLI `1` while JSON preserves
  `256`).
- `aer-cli` end-to-end tests execute real compiled binaries (`aer` +
  `aer-cli-fixture`) covering help/version, `doctor` (text + JSON),
  `init` (default-deny, `--trusted-local`, refusal to overwrite without
  `--force`), `config path|show` (redacted env values), malformed TOML
  refusal, `approve` / `programs list|remove`, `plan` (offline &
  configured), `run` (exact Unicode/quoted/empty args, binary
  stdout/stderr, env/cwd fidelity, host env non-leakage, output budget
  truncation, real timeout exit `124`, live cancellation exit `130`,
  descendant cleanup, unsupported isolation/network-deny refusal,
  Windows resource limits, recoverable failures, and concurrent CLI
  invocations).
- Local installation is verified with `cargo install --path crates/cli --locked --root <temp>`
  and executing the documented quick-start workflow end-to-end against
  the installed release binary.
- Reproducible overhead baseline (`cargo run --release --locked -p aer-cli --example baseline_bench`)
  records paired interleaved measurements (warmup + 30 samples,
  min/median/p95/max) with exact stdout/exit verification on every run.
- Linux (`ubuntu-24.04` + 7 delegated cgroup v2 runtime probes),
  `macos-15`, and `windows-11-arm` remain unverified until the exact
  candidate passes the four-platform CI gate.

## Acceptance discipline

- Reproduce failure, add a regression test, fix the root cause, then rerun relevant tests.
- Track test totals, ignored tests, exit codes and exact commit. Do not invent coverage or silently skip a failing platform.
- Distinguish measured, maintainer-reported, estimated and unverified values.
- Use paired repeated benchmark runs with accuracy gates, warm/cold separation and recorded raw data. Do not claim total API savings from output byte reduction alone.
- Require evidence for each declared backend capability. A missing result is unknown, not pass.
- Update pinned toolchain/dependencies through reviewed changes. An initial lockfile must be checked with cargo --locked.

## CI regressions from run 52457037511

The Linux delegated service needs --expand-environment=no so systemd does not rewrite the Bash command's dollar expressions (notably the shell PID). Keep the actual kernel probes mandatory. On Windows, retain and wait on the verified member snapshot before reporting cleanup; the independent zero-wait test remains strict and repeats both paths. See docs/windows-supervisor.md. Do not treat a successful retry alone as a fix for a race.
