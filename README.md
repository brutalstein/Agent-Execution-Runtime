# Agent Execution Runtime (AER)

An experimental, correctness-first foundation for portable and verifiable AI-agent execution.

**Status: Phase 2e local candidate.** The Windows trusted-local backend uses hardened Job Objects (active-process, committed-memory and optional CPU hard-cap limits, UI restrictions, WER crash suppression, verified member-handle cleanup, pre-launch control rechecks, and quarantine on unconfirmed cleanup); the Linux/macOS backend uses explicitly opt-in cooperative process groups with fail-closed ambient descriptor boundaries (`close_range` on Linux 5.11+, `posix_spawn` `CLOEXEC_DEFAULT` on Darwin), failure-safe delegated Linux cgroup v2 resource-group integration, bounded exceptional cleanup, and structured non-fabricated resource evidence. Neither is a security sandbox. All native results are subject to exact-commit CI. CLI execution, MCP, stable wire transport and performance claims remain unimplemented.

## Design

- Keep a transport-independent contract; use MCP as an adapter rather than inventing a competing transport.
- Route to real execution backends; never silently reinterpret unsupported operations.
- Separate request intent, operator authority, backend capability, and observed outcome.
- Refuse unsupported requirements; no insecure fallback and no automatic replay of side-effecting commands.
- Prefer verified reuse and measured performance over custom shell reimplementation.

## Try the foundation

Install Rust via https://rustup.rs/; the checked-in toolchain file selects Rust 1.101.0.

    cargo run --locked -p aer-cli -- doctor
    cargo run --locked -p aer-cli -- plan git status
    cargo test --workspace --all-features --locked
    cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
    cargo fmt --all -- --check
    cargo build --workspace --release --locked

Doctor and plan are offline diagnostics, not an execution service. The test-fixtures feature enables a deterministic helper binary for CI; it is excluded from default release builds.

## Windows native backend

See [Windows supervisor design and usage](docs/windows-supervisor.md) and [Windows hardening](docs/windows-hardening.md) for the Rust API, policy boundary, dependency and native tests. The CLI remains diagnostic-only; `doctor` does not claim a general execution interface.

## Unix native backend

See [Unix supervisor](docs/unix-supervisor.md) for the separate cooperative-cleanup contract, native implementation and limitations.

## Engineering record

- [Architecture and decisions](docs/architecture.md)
- [Research and competitive evidence](docs/research.md)
- [Draft semantic contract](spec/contract-v0.1.md)
- [Threat model and security policy](SECURITY.md)
- [Roadmap and release gates](docs/roadmap.md)
- [Verification policy](docs/verification.md)
- [Contributing](CONTRIBUTING.md)

License: MIT. See LICENSE.
