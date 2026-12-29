# AER semantic contract 0.1-draft

Experimental, in-process revision. This is not a stable public wire format, MCP specification, or security certification.

## Request and validation

A request specifies a Unicode program identifier, literal argument vector, isolation requirement, network requirement, positive timeout in milliseconds and positive aggregate output budget in bytes. No shell parsing, interpolation, PATH resolution, or execution occurs during validation. Empty/whitespace-only programs and embedded NUL bytes are rejected; empty arguments are preserved.

Bounds: program 4096 UTF-8 bytes; 256 arguments; each argument 8192 UTF-8 bytes; program + argument payload 65536 UTF-8 bytes; timeout 1 to 300000 ms; output 1 to 1048576 bytes. These are structural bounds, not platform command-line guarantees. Future transport decoders must enforce framing and allocation bounds before constructing a Request. Backend checks must enforce any tighter platform limits.

Isolation defaults to Required; network defaults to Deny. TrustedLocal and Inherit are explicit weaker requirements, not grants of permission. Limits default to 30000 ms and 65536 aggregate captured bytes.

## Admission

Admission takes a validated request, verified backend capabilities, and independently supplied operator policy. It rejects unless direct execution, OS-managed process-tree member cleanup (or cooperative process-group cleanup with an explicit independent operator grant and TrustedLocal), requested isolation and network denial, and required timeout/output limits are supported. Cooperative process groups are not full containment; their receipt capability must remain distinguishable. TrustedLocal and Inherit additionally require distinct operator grants. No defaults authorize them. Capability declarations are not evidence of OS enforcement. Windows job cleanup has scoped job-accounting and retained-handle evidence; it is not an exhaustive descendant lifetime ledger. Unix process-group cleanup remains explicitly cooperative. Admission does not authorize a particular executable, workspace or identity; real backend integration additionally requires those controls.

## Lifecycle

Accepted -> Running | Cancelled | TimedOut | SpawnFailed | Indeterminate.
Running -> Exited | Cancelled | TimedOut | Indeterminate.
Every other transition, including terminal-to-terminal or duplicate transition, is rejected.

Accepted means an operation was admitted and recorded, not started. Running means successful launch is known. Exited requires observed exit status; nonzero exit is not success. Cancelled or TimedOut require observed termination and cleanup if launched. A pre-start cancellation or deadline expiration requires reliable evidence of non-execution. SpawnFailed means non-execution is known. Indeterminate is required when launch, final status or required cleanup cannot be established. Terminal states are immutable; concurrency arbitration and durable publication are future runtime obligations.

Rejections happen before Accepted and are not process failures.

## Phase 1a runtime receipt (in-process only)

Runtime validates, admits and calls backend authorization before dispatch. Authorization rejection produces no receipt and consumes no operation ID. Each accepted request gets a monotonic runtime-local ID. It dispatches at most once, with the original literal arguments, cancellation intent and an absolute monotonic deadline. The trusted backend is responsible for actual enforcement and executable/workspace/environment authorization. The experimental Windows backend is separately scoped to trusted-local native EXEs; see docs/windows-supervisor.md. A synchronous blocked backend cannot be preempted by this layer.

Backend reports distinguish known non-execution, termination with cleanup evidence, and indeterminate execution. Unconfirmed cleanup cannot produce an Exited/Cancelled/TimedOut receipt. Contradictory cancellation/deadline claims become Indeterminate. A late return alone does not prove when the process exited; the backend must arbitrate real deadline/exit races. An exited-zero result describes only exit status and reported cleanup, never task correctness.

Output is raw bytes with one aggregate retention budget across stdout/stderr, plus independent truncation and stream-completeness flags; unavailable is distinct from empty. A returned capture exceeding the request budget is discarded and the outcome becomes Indeterminate. The buffer does not enforce process I/O, pipe cleanup, or a whole-process memory budget. Runtime IDs are not durable/global and receipts are not signed evidence. No automatic retry. No wire service, OS sandbox, or production execution API is exposed.

## Phase 2e resource and cleanup evidence (in-process only)

Receipts separately record `CleanupEvidence` (`NotApplicable`, `Confirmed`, `Unconfirmed`) and `ResourceEvidence` distinguishing operator-requested limits, configuration outcome (`NotRequested`, `Configured`, `Failed`), readback-verified configured limits, and observed resource metrics (`Unavailable`, `Partial`, `Complete`). Unsupported or unreadable OS counters remain `None`/`Unavailable` and are never fabricated as zero. Pre-launch cancellation or deadline expiration rechecked after resource preparation must dispose of unused resources cleanly to produce `NotStarted`; failed disposal of owned resources must report `Indeterminate` and quarantine the backend. Unconfirmed cleanup or indeterminate post-launch failure quarantines both Windows and Unix backends.

## Deferred wire/result requirements

Before exposing a remote or cross-process wire API, define bounded serialization, opaque operation identity, request correlation, deadlines, cancellation acknowledgment, terminal outcome and process exit code as separate fields, output completeness/truncation, artifact integrity, policy evidence and backend identity. Output truncation MUST be explicit. An indeterminate operation MUST NOT be automatically replayed. Reject unknown mandatory requirements and unsupported versions. No cache hit may masquerade as a new execution.

## Phase 3a local CLI adapter (`0.1-cli-draft`)

The local `aer` CLI adapts the in-process runtime without replacing it. `aer run` separates AER flags from literal workload arguments via `--`, wires OS Ctrl+C interrupts into `CancellationToken::cancel()`, preserves raw stdout/stderr separation in text mode (buffered until completion; not live streaming), and maps outcomes to documented exit codes (`0` success, `1..=255` child nonzero with 256-aligned nonzero mapped to `1`, `2` CLI/config/admission/authorization rejection, `124` timeout, `125` indeterminate, `127` spawn failure, `128+N` Unix signal, `130` cancelled). `--format json` emits an experimental, non-frozen local structured receipt preserving raw exit codes, base64 output bytes, truncation/completeness flags, cleanup evidence, and resource evidence.

## Phase 3b warm sessions, workspace scopes, and local stdio MCP adapter

- **Workspace-scoped `allowed_cwds`**: Operators may explicitly approve canonical workspace root directories per alias (`allowed_cwds`). Requests passing `--cwd <DIR>` (CLI) or `cwd` (MCP) are canonicalized and admitted ONLY when equal to `cwd` or strictly beneath an operator-approved root; symlink escapes and external paths fail closed with `AuthorizationRejected`.
- **Warm sessions (`WarmSession`)**: Reuse validated configuration snapshots and immutable program metadata across commands with automatic reload on config or executable metadata changes, bounded concurrency with fail-fast backpressure, independent per-request `CancellationToken`s, isolated per-session quarantine, and a fresh OS resource container (Job Object / cgroup v2 leaf) per execution.
- **Local stdio MCP server (`aer mcp`)**: Speaks newline-delimited JSON-RPC 2.0 over stdio for MCP revisions `2025-11-25`, `2025-06-18`, `2025-03-26`, and `2024-11-05` with a 2 MiB decode-time frame bound, duplicate in-flight request-ID rejection, real-time `notifications/cancelled`, and no authority escalation (MCP tools cannot approve binaries or change config paths). `aer_execute` emits lossless UTF-8 without redundant base64 duplication by default and falls back to lossless RFC 4648 base64 whenever bytes are non-UTF-8 or `include_base64: true`. `aer_execute_batch` defaults to sequential execution (`stop_on_error: true`) and never infers parallelism.
- **Conservative command routing (`aer hook claude-pretool`)**: Classifies simple literal commands without executing them, passes all shell metacharacters/pipes/redirections/expansions/globs/recursive `aer` commands through untouched, preserves all other `tool_input` fields, and never emits `permissionDecision: "allow"`.
