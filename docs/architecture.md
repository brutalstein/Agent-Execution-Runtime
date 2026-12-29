# Architecture decisions (2026-12-29)

Status: phase 0 decisions, subject to evidence-driven revision.

## ADR-0001: Separate semantic protocol from transport

AER defines what execution, capabilities, authorization and results mean. MCP, CLI and future SDK/remote interfaces adapt those semantics. The current contract is in-process only; no JSON wire compatibility is advertised. A wire spec needs version negotiation, size limits at decode time, schema fixtures, and at least two interoperable implementations.

## ADR-0002: Correctness before optimization

Use direct program + argument vectors and the native tool when equivalence is not established. No shell parser in phase 0. A later explicit shell operation must select the actual shell and preserve its semantics. Platform-specific command quoting and executable resolution require conformance tests. An execution which may have started is never silently retried on another backend. A failed or indeterminate side effect is not equivalent to a safe retry.

## ADR-0003: Fail closed

An operator policy grants permissions independently of agent intent. Required capabilities must be both declared and independently verified. Unsupported security, timeout, output or process-tree requirements cause rejection, not downgrade. Job Objects, process groups, working directories and path normalization alone do not constitute a sandbox.

## ADR-0004: Small Rust workspace

Rust 2024 with pinned 1.101.0 and locked dependency resolution; no third-party crates in phase 0. The protocol crate owns pure, transport-independent data and rules; CLI depends on protocol, never vice versa. Unsafe is forbidden in these crates. Native OS bindings, if justified, will live in narrow audited backend crates with explicit safety contracts. Introduce abstractions only after a real consumer exists.

## ADR-0005: No speculative caching

Future cache eligibility requires declared and verified inputs, executable identity, platform/environment, policy, and a sound invalidation model. Unknown or side-effecting operations are ineligible. Preserve raw byte artifacts before optional lossy summaries. Report measured and estimated metrics separately.

## Target dependency direction

Clients -> adapters -> runtime -> protocol + policy -> backend interface -> verified platform backends.

The artifact store, scheduler, context engine, cache and remote execution adapters are later milestones, not empty phase-0 crates. Backend capability selection cannot override the operator's policy.

## ADR-0006: Licensing

The repository already has an MIT license. Preserve it; evaluate new dependencies and notices before adding them. Any change in project license requires an explicit maintainer decision.

## ADR-0007: Separate orchestration from native supervision

The runtime crate depends on protocol and owns single-dispatch orchestration, cancellation intent, local IDs, bounded byte retention and receipt normalization. Native backends remain a separate next milestone. Backend capability declarations and cleanup reports come from trusted code and require enforcement tests; this layer cannot preempt a blocked supervisor or certify an OS sandbox. Test-only subprocess fixtures validate native argument and exit behavior, not general process-tree containment. No shell, cache, or network service is introduced.

## ADR-0008: Windows first, atomic containment

Use a dedicated target-gated Windows backend crate and pinned windows-sys bindings. Associate the process with the Job Object at creation through the extended job list rather than racing a post-launch assignment. Permit unsafe only inside the native module. Runtime admission and backend authorization are separate; the latter is required before dispatch. The scoped first backend intentionally declines OS isolation and network-denial capabilities. Read output with bounded single-reader polling first; IOCP and additional performance changes require evidence. See docs/windows-supervisor.md.

## ADR-0009: Do not equate Unix process groups with OS-managed containment

A separate cooperative_process_group capability and explicit operator grant are required, only for TrustedLocal. Retain wait ownership until group signaling is complete, then reap and observe group absence. A failed confirmation quarantines the backend. The Linux/macOS candidate uses direct execve, nonblocking pipes and narrowly scoped libc FFI rather than a custom shell. No security or resource-isolation claim. See docs/unix-supervisor.md.

## ADR-0010: Fail-closed Linux descriptor inheritance

Use the kernel's complete descriptor range rather than enumerating a
racy parent descriptor list or relying on resource limits that can be
lowered below already-open descriptors. Mark CLOEXEC in the forked
child, preserving the internal spawn-error channel. Require Linux
5.11+; refuse launch when unsupported. Darwin requires a separate
native launch design, not an unverified portability fallback.

## ADR-0011: Darwin native spawn boundary

Use a dedicated private Darwin launcher with public spawn flags,
explicit child cwd and standard streams, RAII attributes/actions
and direct-child waitpid ownership. Preserve the shared supervisor
and Linux fork/exec path; do not enumerate parent descriptors or
temporarily mutate parent cwd. No insecure fallback. Require the
existing CI target macOS 15 and native descriptor/launch regressions.

## ADR-0012: Resource management before runtime integration

Use a separate Linux-only cgroup v2 primitive in an exclusively
delegated subtree. Configure finite limits and read them back before
issuing an attachment handle. Verify actual kernel behavior, not a
mock cgroup filesystem. Keep the existing Unix supervisor unchanged
until attachment/cleanup integration and its failure semantics have
their own tests. Delegation is not a sandbox; a same-UID workload with
cgroup write access is outside the future containment guarantee.
