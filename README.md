# Agent Execution Runtime (AER)

An experimental, correctness-first foundation for portable and verifiable AI-agent execution.

**Status: phase 0, pre-runtime.** This branch implements bounded request validation, fail-closed capability admission, and a lifecycle transition model. It does not execute requested commands, enforce OS isolation, provide an MCP server, optimize tokens, or claim faster performance than Fastsh or RTK. A successful plan means only that a request is structurally valid.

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
    cargo test --workspace --locked
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo fmt --all -- --check
    cargo build --workspace --release --locked

Doctor and plan are offline diagnostics, not an execution service.

## Engineering record

- [Architecture and decisions](docs/architecture.md)
- [Research and competitive evidence](docs/research.md)
- [Draft semantic contract](spec/contract-v0.1.md)
- [Threat model and security policy](SECURITY.md)
- [Roadmap and release gates](docs/roadmap.md)
- [Verification policy](docs/verification.md)
- [Contributing](CONTRIBUTING.md)

License: MIT. See LICENSE.
