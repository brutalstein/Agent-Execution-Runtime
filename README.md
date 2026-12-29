# Agent Execution Runtime (AER)

**Correctness-first, cross-platform command execution runtime for developers and AI coding agents.**

AER executes operator-approved native binaries directly (never through shell string rewriting), enforces strict timeouts, Ctrl+C cancellation, bounded lossless stdout/stderr capture, OS-managed process cleanup, and emits structured human- or machine-readable receipts with real OS resource metrics.

> **Status: Phase 3a local candidate.** Native trusted-local execution is implemented for Windows (Job Objects), Linux (`close_range` + optional delegated cgroup v2), and macOS (`posix_spawn` `CLOEXEC_DEFAULT`). **AER is not a hostile-code security sandbox.** Filesystem isolation, network denial, MCP server, client integrations (`aer integrate ...`), caching, and output summarization are planned future milestones.

---

## Why AER exists

AI coding agents run hundreds of local commands across repositories, shells, and platforms. Ad-hoc shell wrappers silently mangle arguments, leak orphan child processes, flood context windows with unbounded output, hide nonzero exits, or fall back insecurely when limits fail.

AER separates **request intent**, **operator authority**, **backend capability**, and **observed execution outcome**:

- **Direct native execution**: literal argument vectors forwarded intact (Unicode, spaces, quotes, empty args, shell metacharacters). No shell parsing or silent rewriting.
- **Explicit operator authority**: you approve exact canonical executables, working directories, and environment variables once. Agents cannot widen permissions or approve new binaries.
- **Fail closed**: unsupported isolation or network-deny requirements are rejected before launch—never silently downgraded.
- **Clean termination & bounded capture**: timeouts, Ctrl+C cancellation, descendant cleanup, and combined stdout/stderr retention budgets with explicit truncation and completeness flags.
- **Integration-ready**: `--format json` emits structured, bounded receipts with raw base64 + UTF-8 output and OS resource evidence for future Claude Code, Codex, Cursor, OpenCode, and MCP adapters.

---

## Installation

### Prerequisites

- **Rust 1.101.0+** via [rustup.rs](https://rustup.rs/) (the checked-in `rust-toolchain.toml` selects Rust `1.101.0` automatically).
- No Docker, background daemons, administrator privileges, accounts, or API keys are required.

### Install from local checkout (Windows, Linux, macOS)

```bash
cargo install --path crates/cli --locked
```

Verify the installed executable:

```bash
aer --version
aer doctor
```

### PATH troubleshooting

`cargo install` places `aer` (`aer.exe` on Windows) in Cargo's bin directory:

- **Windows (PowerShell)**: `$env:USERPROFILE\.cargo\bin`
  ```powershell
  # Check if Cargo's bin directory is on PATH:
  where.exe aer
  # Temporarily add for the current PowerShell session:
  $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
  ```
- **Linux / macOS (bash / zsh)**: `$HOME/.cargo/bin`
  ```bash
  which aer
  export PATH="$HOME/.cargo/bin:$PATH"
  ```

### Upgrade and uninstall

```bash
# Upgrade after pulling new commits:
cargo install --path crates/cli --locked --force

# Uninstall:
cargo uninstall aer-cli
```

---

## Quick start (2 minutes)

### 1. Initialize your per-user operator configuration

By default, `aer init` creates a **default-deny** configuration (zero execution authority). To opt into trusted-local execution on your machine (not a sandbox):

```bash
aer init --trusted-local
```

Configuration is stored in your per-user OS config directory (never discovered from untrusted project directories):

- **Windows**: `%APPDATA%\aer\config.toml`
- **macOS**: `~/Library/Application Support/aer/config.toml`
- **Linux**: `$XDG_CONFIG_HOME/aer/config.toml` (or `~/.config/aer/config.toml`)

You can override the path for scripts or testing with `--config <PATH>` or `AER_CONFIG=<PATH>`.

### 2. Approve a native executable

**Windows (PowerShell):**
```powershell
$git = (Get-Command git.exe).Source
aer approve git --exe $git --cwd (Get-Location).Path --with-system-root
```

**Linux / macOS:**
```bash
aer approve git --exe "$(which git)" --cwd "$(pwd)"
```

> Pass `--env KEY=VALUE` for any explicit environment variables the executable needs. AER does **not** inherit your ambient host environment. On Windows, `--with-system-root` copies `SystemRoot` explicitly into the approved program's config at approval time.

### 3. Check readiness

```bash
aer doctor
aer programs list
```

### 4. Run your first command

Always separate AER options from workload arguments with `--`:

```bash
aer run -- git status
aer run --timeout 60s -- git log -n 5
aer run --format json -- git status
```

---

## CLI command reference

| Command | Purpose |
| --- | --- |
| `aer --help` / `aer help [cmd]` | Display usage and per-command help |
| `aer --version` | Print installed AER and contract revision |
| `aer doctor [--format text\|json]` | Inspect native backend, config validity, capabilities, prerequisites, and readiness |
| `aer init [--trusted-local] [--force]` | Create versioned per-user config (`schema_version = 1`); refuses overwrite without `--force` |
| `aer config path` / `aer config show` | Print resolved config path or redacted config summary (env values are never printed) |
| `aer approve <alias> --exe <PATH> --cwd <DIR> [--env K=V]... [--with-system-root] [--replace]` | Approve a canonical native executable under an alias |
| `aer programs list` / `aer programs remove <alias>` | List approved programs (with live availability checks) or remove an alias |
| `aer plan [opts] [--] <program> [args...]` | Validate a request and dry-run admission/authorization without launching a process |
| `aer run [--timeout DUR] [--max-output BYTES] [--isolation ...] [--network ...] [--format text\|json] -- <program> [args...]` | Execute an approved native program through `aer-runtime` |

- **Durations**: `500ms`, `30s`, `2m`, or raw milliseconds (`1`–`300000` ms).
- **Output budgets**: `512B`, `64KiB`, `1MiB`, or raw bytes (`1`–`1048576` bytes, combined across stdout and stderr).

### Exit-code contract

| Exit code | Meaning |
| --- | --- |
| `0` | Child exited with code `0` and cleanup was confirmed |
| `1..=255` | Child exited nonzero (nonzero codes whose low byte is `0`, e.g. Windows `256`, map to `1` so failures never mask as `0`) |
| `2` | CLI usage, config, validation, admission, or authorization rejection (never launched) |
| `124` | Timed out (`TimedOut` or `DeadlineElapsed`) |
| `125` | Indeterminate execution outcome or unconfirmed cleanup |
| `127` | Launch failure (`SpawnFailed`) |
| `128 + N` | Terminated by Unix signal `N` |
| `130` | Cancelled (e.g. `Ctrl+C`) |

In `--format json` mode, `outcome` preserves the exact underlying exit code (`i32`), Unix signal, or uncertainty reason independently of CLI exit-code conventions, and `output` provides both lossless `base64` and optional `utf8` fields.

> **Buffered capture note**: `aer run` captures bounded stdout and stderr during supervision and emits them once the command finishes; live real-time streaming is not yet implemented.

---

## Roadmap & future AI-client integrations

`aer-cli` exposes a reusable Rust integration library (`aer_cli`) and noninteractive `--format json` contract so upcoming phases can add thin adapters without duplicating execution logic:

```bash
# Planned future milestones (NOT implemented in Phase 3a):
aer integrate claude
aer integrate codex
aer integrate cursor
aer integrate opencode
```

---

## Limitations

- **Not a security sandbox**: Windows Job Objects, Unix cooperative process groups, and Linux delegated cgroup v2 do not confine hostile same-UID code against host filesystem, network, IPC, or credential access.
- **Native executables only**: Scripts (`.bat`, `.cmd`, `.ps1`, shebang scripts) are intentionally rejected; approve only canonical native `.exe` (Windows), ELF (Linux), or Mach-O (macOS) binaries.
- **No caching, shell rewriting, MCP server, or live streaming** in Phase 3a.

---

## Developer & engineering record

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo build --workspace --release --locked
cargo run --release --locked -p aer-cli --example baseline_bench
```

- [Architecture and decisions](docs/architecture.md)
- [Draft semantic contract](spec/contract-v0.1.md)
- [Threat model and security policy](SECURITY.md)
- [Windows supervisor](docs/windows-supervisor.md) & [Windows hardening](docs/windows-hardening.md)
- [Unix supervisor](docs/unix-supervisor.md) & [Linux resources](docs/linux-resources.md)
- [Roadmap and release gates](docs/roadmap.md)
- [Verification policy](docs/verification.md)
- [Research register](docs/research.md)
- [Contributing](CONTRIBUTING.md)

License: MIT. See [LICENSE](LICENSE).
