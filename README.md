# Agent Execution Runtime (AER)

**Fast, correctness-first, cross-platform command execution engine and MCP server for developers and AI coding agents.**

AER executes operator-approved native binaries directly (never through shell string rewriting), enforces strict timeouts, real-time cancellation, bounded lossless stdout/stderr capture, OS-managed process cleanup, provides a zero-spawn workspace-authorized native acceleration layer with a correctness-first adaptive cache and deterministic context-efficiency engine, and exposes both an installable CLI (`aer`) and a warm low-latency local stdio MCP server (`aer mcp`) that connects in one command to **Google Antigravity**, **Claude Code**, **OpenAI Codex**, **Cursor**, and **OpenCode**.

> **Status: Phase 4a local candidate.** Verified locally on Windows 11 x86_64 (`cargo fmt`, `cargo clippy -- -D warnings`, full workspace + Phase 4a regression/differential/cache-mutation tests, and head-to-head benchmarks against Fastsh v2.0.3, RTK 0.43.0, Sill v0.6.4, and frozen Phase 3b AER). **AER is not a hostile-code security sandbox.** Linux, macOS, and Windows ARM64 require the four-platform CI gate.

---

## Get running in 5 steps

### 1. Install AER

Requires Rust 1.101.0+ via [rustup.rs](https://rustup.rs/) (no Docker, background daemons, accounts, API keys, or admin privileges required):

```bash
cargo install --path crates/cli --locked
aer --version
```

<details>
<summary>PATH troubleshooting, upgrade, and uninstall</summary>

- **Windows (PowerShell)**: `where.exe aer` — if missing, add `$env:USERPROFILE\.cargo\bin` to `PATH`.
- **Linux / macOS**: `which aer` — if missing, add `$HOME/.cargo/bin` to `PATH`.
- **Upgrade**: `cargo install --path crates/cli --locked --force`
- **Uninstall**: `cargo uninstall aer-cli`

</details>

### 2. Initialize your operator configuration

Default `aer init` is default-deny (zero execution authority). Opt explicitly into trusted-local execution (not a sandbox):

```bash
aer init --trusted-local
```

Configuration is stored strictly in your per-user OS config directory (never auto-discovered from untrusted repositories):
- **Windows**: `%APPDATA%\aer\config.toml`
- **macOS**: `~/Library/Application Support/aer/config.toml`
- **Linux**: `$XDG_CONFIG_HOME/aer/config.toml` (or `~/.config/aer/config.toml`)

### 3. Discover and approve your developer tools

Preview native developer binaries on `PATH` (read-only — never modifies configuration):

```bash
aer discover --cwd .
```

Explicitly approve the workspace profile (Windows: include `--with-system-root`), or approve individual tools with `aer approve`:

```bash
# Bulk-approve discovered native tools for this workspace (explicit --yes required):
aer profile apply --cwd . --with-system-root --yes

# Or approve a single tool with workspace root scoping:
aer approve git --exe "$(which git)" --cwd "$(pwd)" --allow-cwd "$(pwd)"
```

### 4. Integrate your AI coding agent

```bash
# Register AER with one or all supported clients:
aer integrate antigravity      # MCP server in ~/.gemini/config/mcp_config.json (or .agents/mcp_config.json)
aer integrate claude           # MCP server in ~/.claude.json
aer integrate claude --with-hook  # MCP + opt-in conservative Bash PreToolUse routing
aer integrate codex            # Comment-preserving [mcp_servers.aer] in ~/.codex/config.toml
aer integrate cursor           # MCP server in ~/.cursor/mcp.json
aer integrate opencode         # MCP v2 local server in ~/.config/opencode/opencode.json
aer integrate all              # Register across all five clients

# Preview changes safely without modifying disk:
aer integrate all --dry-run
```

Every modification writes a sibling `.aer-backup` file, preserves unrelated user settings and TOML comments, detects conflicts rather than silently overwriting, and reverses cleanly with `aer unintegrate <client|all>`.

### 5. Open your agent and verify

```bash
aer doctor
aer integrations doctor
aer run -- git status --short
```

Your AI agent now sees five compact MCP tools (`aer_capabilities`, `aer_execute`, `aer_execute_batch`, `aer_native`, `aer_diagnostics`, `5,067 B` total schema) backed by a warm pooled `WarmSession`, correctness-first `AdaptiveCache`, and bounded `OutputRetentionStore`.

---

## Supported AI clients & integration modes

| Client | Verified CLI Version | Config Target | Integration Mode | Automatic Shell Routing |
| --- | --- | --- | --- | --- |
| **Google Antigravity** | `agy 1.6.4` | `~/.gemini/config/mcp_config.json` (user) / `.agents/mcp_config.json` (project) | MCP stdio (`mcpServers.aer`) | Not supported (Antigravity does not expose a transparent shell-rewriting hook API) |
| **Claude Code** | `2.1.358` | `~/.claude.json` (+ `~/.claude/settings.json`) | MCP stdio (default) + optional `PreToolUse` Bash hook (`--with-hook`) | Opt-in via `--with-hook`; rewrites only simple approved commands, rejects shell built-ins, never sets `permissionDecision: "allow"` |
| **OpenAI Codex** | `codex-cli 0.179.0` | `~/.codex/config.toml` (`toml_edit`, preserves comments) | MCP stdio (`[mcp_servers.aer]`) | Not supported (Codex exposes MCP tools, not a pre-exec shell rewriter) |
| **Cursor** | MCP `mcp.json` | `~/.cursor/mcp.json` (`mcpServers.aer`) | MCP stdio | Not supported (`beforeShellExecution` is an allow/deny guard, not a rewriter) |
| **OpenCode** | `v2.4.5` | `~/.config/opencode/opencode.json` (`mcp.servers.aer`) | MCP local stdio (`type: "local"`) | Not enabled by default (avoids requiring Node/Bun plugin runtime) |

---

## Performance baseline (Windows 11 x86_64, 32 CPUs, Rust 1.101.0 release)

Reproduce locally with `cargo build --workspace --release --locked` followed by `cargo run --release --locked -p aer-cli --example benchmark_suite` (paired interleaved, 5 warmup + 30 samples, exact stdout & exit verified).

### Minimal native command (`aer --version`, lossless exact stdout)

| Execution Path | Median | p95 | Delta vs Direct Native | Notes |
| --- | ---: | ---: | ---: | --- |
| Direct native (`std::process::Command`) | `5.35 ms` | `5.84 ms` | baseline | Raw OS process launch |
| Ordinary shell (`cmd.exe /C`) | `17.21 ms` | `17.95 ms` | `+11.86 ms` | Shell startup overhead |
| AER Phase 3a cold CLI (before opt.) | `30.32 ms` | `34.45 ms` | `+21.09 ms` | Pre-Phase 3b baseline (`direct=9.23ms`) |
| **AER Phase 3b cold CLI (`aer run`)** | **`14.67 ms`** | **`15.24 ms`** | **`+9.32 ms`** | **>55% overhead reduction; faster than `cmd.exe /C`** |
| **AER Phase 3b warm session (in-proc)** | **`6.39 ms`** | **`6.92 ms`** | **`+1.04 ms`** | **Full Job Object + cleanup verification in ~1 ms** |
| **AER Phase 3b MCP stdio (`aer mcp`)** | **`6.84 ms`** | **`7.17 ms`** | **`+1.49 ms`** | **End-to-end JSON-RPC over OS pipes; 2.5× faster than `cmd.exe /C`** |

### Real repository `git status --short` (lossless 748-byte output)

| Execution Path | Median | p95 | Delta vs Direct Native | Output Semantics |
| --- | ---: | ---: | ---: | --- |
| Direct native (`git.exe`) | `38.42 ms` | `39.14 ms` | baseline | Full lossless stdout |
| **AER warm session** | **`48.17 ms`** | **`52.26 ms`** | **`+9.75 ms`** | Full lossless stdout + Job Object |
| **AER MCP stdio (`aer mcp`)** | **`48.77 ms`** | **`51.39 ms`** | **`+10.35 ms`** | Full lossless stdout + JSON-RPC |
| Ordinary shell (`cmd.exe /C`) | `51.31 ms` | `53.87 ms` | `+12.90 ms` | Full lossless stdout |
| AER cold CLI (`aer run`) | `56.15 ms` | `59.15 ms` | `+17.73 ms` | Full lossless stdout |
| `rtk 0.43.0` (`rtk git status`) | `140.31 ms` | `143.76 ms` | `+101.90 ms` | *Filtered/compressed summary (815 B), not raw lossless output* |

### Concurrency throughput (4 independent agent sessions, 32 executions)

- **Sequential (1 session)**: `204.5 ms` wall (`156.5 ops/s`)
- **Concurrent (16 independent MCP sessions, Phase 4a)**: `307.3 ops/s` supervised processes (`0` cleanup failures) and **`3,685.0 ops/s`** native operations (`0.43 ms` @ 1 session, `2.06 ms` @ 16 sessions).
- **Phase 4a Competitive Benchmarks**: Full empirical comparison against **Fastsh v2.0.3**, **RTK 0.43.0**, **Sill v0.6.4**, and frozen **Phase 3b AER** (including `0.348 ms` micro `pwd`, `0.519 ms` warm 6-symbol 3,500-file search, `0.442 ms` warm 60k-line log analytics, `0.375 ms` warm Git HEAD inspection, `51.31 ms` 25s orphan-pipe cleanup, and `-85.0%` MCP wire reduction on failing test suites with 5/5 diagnostic recall) is published in [benchmarks/results/REPORT.md](benchmarks/results/REPORT.md).

---

## Warm execution & MCP architecture

- **`WarmSession`**: Caches validated configuration snapshots, executable fingerprints, and `Arc`-shared immutable backend program tables (`try_clone_session()`). Automatically reloads when `config.toml` or an approved binary changes on disk, enforces bounded concurrency (`DEFAULT_MAX_CONCURRENCY = 8`, ceiling `32`) with fail-fast backpressure, isolates quarantine state per session, and creates a **fresh OS Job Object / Linux cgroup v2 leaf** for every execution.
- **`aer mcp`**: Speaks newline-delimited JSON-RPC 2.0 over `stdio` supporting MCP `2025-11-25`, `2025-06-18`, `2025-03-26`, and `2024-11-05` with a 2 MiB decode-time frame cap, exclusive stdout ownership (zero stdout contamination), duplicate in-flight request-ID rejection, real-time `notifications/cancelled` cancellation, and clean EOF shutdown.
  - **`aer_capabilities`**: Read-only runtime/policy/approved-alias discovery (redacted).
  - **`aer_execute`**: Direct execution with lossless non-duplicated UTF-8 output (or RFC 4648 base64 for binary bytes / `include_base64: true`).
  - **`aer_execute_batch`**: Ordered execution of up to 16 commands; defaults to `sequential` (`stop_on_error: true`) and never infers parallelism unless the caller explicitly requests `mode: "parallel"`.
  - **`aer_diagnostics`**: Structured readiness & platform diagnostics (redacted).
- **Why no background IPC daemon for cold `aer run`**: Measurements on Windows show one-shot `aer.exe` startup is ~8–9 ms while config load + canonicalization is only ~0.34 ms. Long-lived clients eliminate process-startup overhead by talking to `aer mcp` directly without requiring any OS background service.

---

## CLI command reference

| Command | Purpose |
| --- | --- |
| `aer --help` / `aer help [cmd]` | Display usage and per-command help |
| `aer --version` | Print installed AER and contract revision |
| `aer doctor [--format text\|json]` | Inspect native backend, config validity, capabilities, prerequisites, and readiness |
| `aer init [--trusted-local] [--force]` | Create versioned per-user config (`schema_version = 1`) |
| `aer config path` / `aer config show` | Print resolved config path or redacted summary (env values never printed) |
| `aer discover [--cwd <DIR>]` | Read-only scan of native developer tools on `PATH` |
| `aer profile apply --cwd <DIR> [--allow-cwd <DIR>]... [--with-system-root] --yes` | Explicitly approve discovered native tools for a workspace |
| `aer approve <alias> --exe <PATH> --cwd <DIR> [--allow-cwd <DIR>]... [--env K=V]... [--with-system-root] [--replace]` | Approve one canonical native executable |
| `aer programs list` / `aer programs remove <alias>` | List approved programs or remove an alias |
| `aer plan [opts] [--] <program> [args...]` | Dry-run validation, admission, and authorization without launching |
| `aer run [--cwd <DIR>] [--timeout DUR] [--max-output BYTES] [--format text\|json] -- <program> [args...]` | Execute an approved native program directly |
| `aer mcp [--max-concurrency N]` | Start the local stdio MCP server backed by a warm session |
| `aer integrate <claude\|codex\|cursor\|opencode\|all> [--with-hook] [--dry-run] [--force] [--scope user\|project]` | Safely register AER with supported AI coding clients |
| `aer unintegrate <claude\|codex\|cursor\|opencode\|all> [--dry-run] [--force] [--scope user\|project]` | Remove only AER-owned client integration entries |
| `aer integrations status\|doctor [--format text\|json]` | Inspect client detection, versions, and registration state |
| `aer route-check [--cwd <DIR>] "<command>"` | Dry-run the conservative shell-command routing classifier |

### Exit-code contract (`aer run`)

| Exit code | Meaning |
| --- | --- |
| `0` | Child exited with code `0` and cleanup was confirmed |
| `1..=255` | Child exited nonzero (256-aligned nonzero codes map to `1`) |
| `2` | CLI usage, config, validation, admission, or authorization rejection (never launched) |
| `124` | Timed out (`TimedOut` or `DeadlineElapsed`) |
| `125` | Indeterminate execution outcome or unconfirmed cleanup |
| `127` | Launch failure (`SpawnFailed`) |
| `128 + N` | Terminated by Unix signal `N` |
| `130` | Cancelled (e.g. `Ctrl+C`) |

---

## Limitations & security honesty

- **Not a security sandbox**: Windows Job Objects, Unix cooperative process groups, and Linux delegated cgroup v2 do not confine hostile same-UID code against host filesystem, network, IPC, or credential access.
- **Native executables only**: Scripts (`.bat`, `.cmd`, `.ps1`, shebang scripts) are intentionally rejected.
- **Conservative shell routing**: Commands with pipes (`|`), redirections (`>`, `<`), chaining (`&&`, `;`), subshells, variable/command expansion (`$`, `` ` ``), globs, or env prefixes are never rewritten into native argv arrays and remain with the client's original execution path.
- **Buffered capture**: CLI and MCP return bounded captured stdout/stderr upon completion rather than live token-by-token streaming.
- **Cross-platform verification scope**: Phase 3b has been verified locally on Windows x86_64; Linux, macOS, and Windows ARM64 native execution require the four-platform CI gate before release.

---

## Developer & engineering verification

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo build --workspace --release --locked
cargo run --release --locked -p aer-cli --example benchmark_suite
```

- [Architecture and decisions](docs/architecture.md)
- [Draft semantic contract](spec/contract-v0.1.md)
- [Threat model and security policy](SECURITY.md)
- [Windows supervisor](docs/windows-supervisor.md) & [Windows hardening](docs/windows-hardening.md)
- [Unix supervisor](docs/unix-supervisor.md) & [Linux resources](docs/linux-resources.md)
- [Roadmap and release gates](docs/roadmap.md)
- [Verification policy](docs/verification.md)

License: MIT. See [LICENSE](LICENSE).
