# Agent Execution Runtime (AER)

An experimental, correctness-first foundation for portable and verifiable AI-agent execution.

**Status: Phase 1b-Windows candidate.** The in-process Windows backend executes explicitly approved native EXEs in trusted-local mode and returns bounded raw output and observed termination receipts. Its Job Object contains ordinary job-member descendants; it is not an OS security sandbox. Linux/macOS native backends, CLI execution, MCP, performance claims and stable wire transport are not implemented. Phase 1a passed cross-platform CI; verify this candidate's own CI before relying on it. A successful plan remains structural validation only.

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

## Engineering record

- [Architecture and decisions](docs/architecture.md)
- [Research and competitive evidence](docs/research.md)
- [Draft semantic contract](spec/contract-v0.1.md)
- [Threat model and security policy](SECURITY.md)
- [Roadmap and release gates](docs/roadmap.md)
- [Verification policy](docs/verification.md)
- [Contributing](CONTRIBUTING.md)

License: MIT. See LICENSE.
