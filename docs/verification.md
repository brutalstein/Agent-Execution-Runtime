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

## Acceptance discipline

- Reproduce failure, add a regression test, fix the root cause, then rerun relevant tests.
- Track test totals, ignored tests, exit codes and exact commit. Do not invent coverage or silently skip a failing platform.
- Distinguish measured, maintainer-reported, estimated and unverified values.
- Use paired repeated benchmark runs with accuracy gates, warm/cold separation and recorded raw data. Do not claim total API savings from output byte reduction alone.
- Require evidence for each declared backend capability. A missing result is unknown, not pass.
- Update pinned toolchain/dependencies through reviewed changes. An initial lockfile must be checked with cargo --locked.
