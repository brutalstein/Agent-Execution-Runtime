# Phase 1b-Windows: native trusted-local supervisor

This is a Windows-only candidate, not a cross-platform sandbox or production release. Native Windows CI must pass before marking the milestone verified.

## Design

- Operator configures one alias, one absolute drive-qualified canonical native EXE, a fixed canonical cwd, and an explicit environment. No shell parsing, PATH lookup, script fallback or inherited environment block. Only standard Microsoft CRT-style argv parsers are in scope.
- Authorization runs before dispatch, separate from admission. Windows command-line length is validated in UTF-16 units, including the trailing NUL. The backend cannot enforce filesystem isolation or network denial; those requests are rejected.
- Each launch creates a fresh unnamed Job Object with KILL_ON_JOB_CLOSE, no breakaway flags, an active-process limit and a committed-memory limit. Set and read back the exact job flags and limits before creating any process. The operator can configure validated JobLimits; defaults are 64 simultaneous processes and 1 GiB job-wide committed bytes. CreateProcessW receives both JOB_LIST and HANDLE_LIST via extended startup attributes, with CREATE_SUSPENDED. No code runs before assignment; no fallback if attributes or launch fail. The only intended inherited handles are EOF stdin and the two output writers.
- A single reader per stream peeks and drains bounded chunks; both streams share the requested retention budget. Continue draining after truncation. Poll cancellation, deadline and process state between chunks. Root exit is observed before evaluating a stop request; this is observation ordering, not an exact exit timestamp.
- Stop remaining job members on root exit, timeout or cancellation. Confirm root is signaled and job ActiveProcesses is zero before reporting cleanup. Drain until both streams reach EOF or the two-second cleanup grace expires. Output completeness is independent of exit and cleanup evidence. Any uncertain cleanup yields Indeterminate; no replay.

## Rust API (Windows)

Create WindowsBackend::new(alias, absolute_executable_path, absolute_cwd, environment_pairs), then Runtime::new(backend, OperatorPolicy { allow_trusted_local: true, allow_network_inherit: true }). Execute a validated Request with program equal to the alias, literal arguments, TrustedLocal and Inherit requirements, bounded Limits, and a CancellationToken. Provide SystemRoot explicitly if required by the program. Review Outcome and CapturedOutput separately; zero exit status alone is not task success. Windows DWORD exit status is preserved as an i32 bit pattern.

## Trust and limits

Only trusted operators, callers, programs, libraries and working directories are supported. Canonicalization is not a race-proof executable identity pin; a trusted directory must remain trusted. The backend does not restrict child filesystem, network, token privileges, IPC or arbitrary executable-specific interpretation. A Job Object is not a defense against hostile processes using external services, alternate process creation or handles. Concurrent unrelated code in the embedding host that spawns inheriting all handles is outside the trust boundary. Do not accept remote or untrusted agent input. Command execution may block in OS launch/I/O due to host failure; timeout is supervised execution intent, not a hard real-time bound on CreateProcessW or kernel calls. The active-process and committed-memory limits apply to ordinary job members only. Committed bytes are not RSS or total host memory usage; CPU, disk, and external services remain unbounded by this backend. Quota-denied allocation or spawn is reflected in the executable's actual outcome; no special quota cause is inferred from a nonzero exit. Polling is a correctness-first baseline, not an IOCP speed claim. No Linux or macOS runtime support is implied by builds on those systems.

## Dependencies and upstream references

Pin windows-sys 0.61.2 and its transitive windows-link 0.2.1 via Cargo.lock. Only the Windows backend crate contains a narrow reviewed unsafe module; other crates retain forbid/deny unsafe. Cargo verifies registry checksums during locked builds. No dependency audit or formal safety proof is asserted.

- https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute
- https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects
- https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-queryinformationjobobject
- https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-peeknamedpipe
- https://learn.microsoft.com/en-us/cpp/c-language/parsing-c-command-line-arguments
- https://docs.rs/windows-sys/0.61.2/windows_sys/

## Native gate

Run cargo test --locked -p aer-backend-windows --all-features on a Windows host. Integration fixtures check binary output, nonzero exit, literal args, cwd, explicit environment, EOF stdin, over-budget draining, timeout, cancellation after a ready marker, descendant-held output handles, and rejection of unsupported policy or command-line limits. The fixture binary is omitted from default release builds. The matrix also compiles/tests non-Windows hosts without falsely claiming a native backend there.

The hardening candidate adds independent live root/descendant process handles, positive and negative process/memory quota controls, actual CreateProcessW failure after removal of an approved test EXE, and an isolated handle-count regression across 32 successful and 32 failed launches. Windows ARM64 is a required matrix job and verifies native host architecture; do not claim ARM64 support until its logs pass. See docs/windows-hardening.md. Remaining: complete native-call fault injection, CPU/disk quotas, kernel I/O cancellation, user-facing CLI, Unix supervisor, actual security isolation, benchmarks and wire contracts. Treat these as separate gates.
