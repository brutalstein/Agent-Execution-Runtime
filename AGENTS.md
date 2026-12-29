# AER engineering rules

Read README, spec/contract-v0.1.md, SECURITY.md, docs/architecture.md and docs/roadmap.md before modifying execution behavior.

Do not add speculative empty crates, unsafe code in existing safe crates, shell rewriting, unverified security claims, automatic retry of ambiguous side effects, or cache of side-effecting/unknown operations. A request is not an authorization. Unsupported restrictions fail closed. Preserve actual exit status and raw output completeness.

Keep each change small. Add regression/negative tests. Run cargo fmt --all -- --check, cargo clippy --workspace --all-targets --all-features --locked -- -D warnings, cargo test --workspace --all-features --locked and cargo build --workspace --release --locked. Report missing platforms and unrun checks explicitly. Do not claim the whole project is finished because a scoped test suite passed. Do not merge red or unverified CI.
