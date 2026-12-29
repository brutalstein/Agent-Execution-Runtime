# Phase 1b: Windows hardening candidate

## Scope and evidence

The operator owns resource policy. Each job defaults to 64 simultaneously active processes and 1 GiB of committed memory. JobLimits validates process count (1–1024) and committed bytes (16 MiB–64 GiB, subject to usize). Limits are set and read back before CreateProcessW; any failure refuses launch. They cannot be set by an agent request. No weaker launch fallback exists.

Microsoft defines job committed memory and active process count independently of working-set memory:
- https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_basic_limit_information
- https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_extended_limit_information

Native tests require a positive control with adequate quota and a negative control with restrictive quota. The memory fixture attempts a fixed 128 MiB commit and frees it on success. The process fixture checks whether its child actually ran. Resource-limit failures are not automatically interpreted as a special receipt reason.

An observer obtains and retains synchronize-only handles to live root and child before releasing or cancelling the root; both must be signaled when execute returns. PID reuse cannot satisfy this test. Handle regression runs in a separate single-test binary, warms both launch paths and checks GetProcessHandleCount across 32 successful plus 32 known-failed launches. It does not prove every native error path leak-free.

## Architecture matrix

Windows x64 and Windows ARM64 run native supervisor/handle tests; Linux x64 and macOS ARM64 verify the shared code. ARM64 CI explicitly requires a native runner and native aarch64-pc-windows-msvc Rust host. See https://docs.github.com/en/actions/reference/runners/github-hosted-runners. The candidate must pass the entire matrix and aggregate gate. A skipped/queued ARM job is not evidence.

## Deferred

Per-call fault injection at all native acquisition/cleanup stages, CPU and disk quotas, adversarial sandbox isolation, and production-grade observability. The existing trusted-local boundaries still apply; no promise that a hostile executable is contained. No speed claim.
