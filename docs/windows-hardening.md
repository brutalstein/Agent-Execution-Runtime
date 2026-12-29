# Phase 1b / 2d: Windows hardening candidate

## Scope and evidence

The operator owns resource policy. Each job defaults to 64 simultaneously active processes and 1 GiB of committed memory. JobLimits validates process count (1–1024), committed bytes (16 MiB–64 GiB, subject to usize), and an optional hard CPU rate cap via `with_cpu_rate_percent` (1–100%, mapped to `JobObjectCpuRateControlInformation` with `ENABLE | HARD_CAP`). Every job also sets `JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION` (preventing Windows Error Reporting dialogs from stalling crashing children) and `JobObjectBasicUIRestrictions` (desktop, display settings, ExitWindows, global atoms, handles, system parameters, and clipboard read/write). All limits and flags are set and read back before `CreateProcessW`; any failure refuses launch. They cannot be set by an agent request. No weaker launch fallback exists.

Operators may approve multiple distinct program aliases on a single `WindowsBackend` via `approve`, each with its own canonical `.exe`, canonical working directory and explicit environment; duplicate aliases are rejected.

Microsoft defines job committed memory, CPU rate control, UI restrictions and active process count independently of working-set memory:
- https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_basic_limit_information
- https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_extended_limit_information
- https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_cpu_rate_control_information
- https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_basic_ui_restrictions

Native tests require a positive control with adequate quota and a negative control with restrictive quota. The memory fixture attempts a fixed 128 MiB commit and frees it on success. The process fixture checks whether its child actually ran. Native tests also verify CPU rate cap setup/readback and bounded execution, multi-program allowlist routing and duplicate rejection, concurrent independent job cancellation and repeated barrier-synchronized waves, pre-launch cancellation/deadline rechecks immediately before `CreateProcessW`, job configuration failure reporting, `ResumeThread`/snapshot/`TerminateJobObject` failure quarantine (`is_quarantined()`), duplicate cleanup prevention, partial Windows job CPU accounting evidence (without fabricating unsupported Linux counters), and `validate_member_snapshot` refusal of incomplete/oversized PID lists. Resource-limit failures are not automatically interpreted as a special receipt reason.

An observer obtains and retains synchronize-only handles to live root and child before releasing or cancelling the root; both must be signaled when execute returns. PID reuse cannot satisfy this test. Handle regression runs in a separate single-test binary, warms both launch paths and checks `GetProcessHandleCount` across 32 successful, 32 known-failed launches, and 4 live timeouts with proof of launch (68 attempts). It does not prove every native error path leak-free.

## Architecture matrix

Windows x64 and Windows ARM64 run native supervisor/handle tests; Linux x64 and macOS ARM64 verify the shared code. ARM64 CI explicitly requires a native runner and native aarch64-pc-windows-msvc Rust host. See https://docs.github.com/en/actions/reference/runners/github-hosted-runners. The candidate must pass the entire matrix and aggregate gate. A skipped/queued ARM job is not evidence.

## Deferred

Per-call fault injection at all native acquisition/cleanup stages, disk/I/O quotas, adversarial sandbox isolation (AppContainer / restricted tokens), and production-grade observability. The existing trusted-local boundaries still apply; no promise that a hostile executable is contained. No speed claim.
