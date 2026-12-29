# AER semantic contract 0.1-draft

Experimental, in-process revision. This is not a stable public wire format, MCP specification, or security certification.

## Request and validation

A request specifies a Unicode program identifier, literal argument vector, isolation requirement, network requirement, positive timeout in milliseconds and positive aggregate output budget in bytes. No shell parsing, interpolation, PATH resolution, or execution occurs during validation. Empty/whitespace-only programs and embedded NUL bytes are rejected; empty arguments are preserved.

Bounds: program 4096 UTF-8 bytes; 256 arguments; each argument 8192 UTF-8 bytes; program + argument payload 65536 UTF-8 bytes; timeout 1 to 300000 ms; output 1 to 1048576 bytes. These are structural bounds, not platform command-line guarantees. Future transport decoders must enforce framing and allocation bounds before constructing a Request. Backend checks must enforce any tighter platform limits.

Isolation defaults to Required; network defaults to Deny. TrustedLocal and Inherit are explicit weaker requirements, not grants of permission. Limits default to 30000 ms and 65536 aggregate captured bytes.

## Admission

Admission takes a validated request, verified backend capabilities, and independently supplied operator policy. It rejects unless direct execution, process-tree cleanup, requested isolation and network denial, and required timeout/output limits are supported. TrustedLocal and Inherit additionally require distinct operator grants. No defaults authorize them. Capability declarations are not evidence of OS enforcement; the phase-0 implementation has no real backend. Admission does not authorize a particular executable, workspace or identity; real backend integration additionally requires those controls.

## Lifecycle

Accepted -> Running | Cancelled | SpawnFailed | Indeterminate.
Running -> Exited | Cancelled | TimedOut | Indeterminate.
Every other transition, including terminal-to-terminal or duplicate transition, is rejected.

Accepted means an operation was admitted and recorded, not started. Running means successful launch is known. Exited requires observed exit status; nonzero exit is not success. Cancelled or TimedOut require observed termination and cleanup (pre-start cancellation needs no cleanup). SpawnFailed means non-execution is known. Indeterminate is required when launch, final status or required cleanup cannot be established. Terminal states are immutable; concurrency arbitration and durable publication are future runtime obligations.

Rejections happen before Accepted and are not process failures.

## Deferred wire/result requirements

Before exposing an execution API, define bounded serialization, opaque operation identity, request correlation, deadlines, cancellation acknowledgment, terminal outcome and process exit code as separate fields, output completeness/truncation, artifact integrity, policy evidence and backend identity. Output truncation MUST be explicit. An indeterminate operation MUST NOT be automatically replayed. Reject unknown mandatory requirements and unsupported versions. No cache hit may masquerade as a new execution. A complete wire schema and golden vectors are a phase-1 gate, not implemented here.
