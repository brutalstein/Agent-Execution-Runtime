# Security and threat model

The Windows and Phase 1c Unix candidates add trusted-local native backends behind the in-process runtime. Unix process groups permit descendants to leave; require explicit operator acceptance of cooperative cleanup. See docs/unix-supervisor.md. It is not a sandbox or remote service; only explicitly operator-approved native EXEs, trusted callers and trusted directories are supported. The job controls ordinary job members, not filesystem access, network, IPC or privileges. Required isolation/network denial are refused. Backend reports and capability declarations are not independent evidence of enforcement. Retained output may contain secrets; do not log it by default. See docs/windows-supervisor.md for exact boundaries.

## Threats for subsequent phases

Treat agent requests, repositories, terminal output, web content and remote peers as untrusted. Anticipate malicious programs, shell/argument injection, environment poisoning, symlink/junction races, path aliasing, inherited handles, orphan processes, resource exhaustion, cancellation races, cache poisoning, artifact disclosure and ambiguous operation replay.

The trusted operator controls authorization and backend configuration. A request cannot widen its own permissions. No capability declaration substitutes for a negative enforcement test. A backend that cannot enforce required restrictions must refuse before launch. Working directory checks and process-tree cleanup alone are not filesystem or network isolation.

Never claim a complete sandbox for a trusted-local backend. Do not expose trusted-local execution over a network or to untrusted callers. Do not store secrets or raw command text in default telemetry. Future artifact storage must document retention, access and deletion.

## Supply chain and reporting

Use locked builds, review dependency updates and pin GitHub Actions to reviewed full commit SHAs. Phase 0 and 1a had no third-party Rust dependencies. Phase 1b pins windows-sys and windows-link for Windows. Phase 1c pins libc for Linux/macOS. Phase 3a adds `serde`, `serde_json`, `toml`, and `ctrlc` (locked in `Cargo.lock`) exclusively to `aer-cli`, which retains `unsafe_code = "forbid"`. Phase 3b promotes `toml_edit` (already transitively locked by `toml = "0.8"` in `Cargo.lock`, adding zero new crates) to a direct dependency of `aer-cli` for comment-preserving Codex TOML updates. Phase 4a adds pure-safe dependencies (`aho-corasick`, `ignore`, `memchr`, `notify`, `regex`, `sha2`, locked in `Cargo.lock`) exclusively to `aer-cli` (which retains `unsafe_code = "forbid"`) for workspace-authorized native acceleration, cryptographic config/executable fingerprinting, and watcher-backed read-only cache invalidation. Retained raw command outputs live in a bounded expiring in-memory store (32 MiB / 64 entries / 15-minute TTL) and are never persisted indefinitely to disk. Review native unsafe code separately if introduced.

## CLI configuration, MCP, and client-integration trust boundary

Operator configuration (`config.toml`) is resolved strictly from `--config`, `AER_CONFIG`, or the OS-native per-user configuration directory—never auto-discovered from untrusted working directories or repositories. Same-user configuration is an operator convenience and authorization ledger, NOT a hostile-code security boundary: any process running as the same user can edit files owned by that user. Default `aer init` grants zero execution authority; `aer discover` is strictly read-only; `aer approve` and `aer profile apply --yes` are explicit operator actions separate from agent `aer run` / MCP `aer_execute` requests. MCP tools cannot approve new binaries, alter `config.toml`, or select alternate configuration paths. `aer config show`, `aer programs list`, `aer doctor`, and MCP `aer_capabilities` / `aer_diagnostics` redact environment variable values to avoid secret disclosure in default output. Client integration commands (`aer integrate` / `aer unintegrate`) create sibling `.aer-backup` files (with `0600` permissions on Unix), refuse to overwrite conflicting or user-customized entries without `--force`, and never auto-approve permissions inside Claude Code `PreToolUse` hooks.

Report suspected vulnerabilities privately to the repository maintainer, preferably through GitHub's private vulnerability reporting if enabled. Do not post exploit details publicly. No security response SLA or supported production version is promised during phase 0.

## Unix descriptor inheritance

The Linux Phase 2a candidate marks ambient descriptors above stderr
close-on-exec in the forked child and refuses launch on boundary failure.
It requires Linux 5.11+ and permission to use close_range. The parent
descriptor inventory regression alone is not evidence of inheritance
restriction; separate native positive/negative tests are required.
The Darwin Phase 2b candidate replaces the previous ambient inheritance
path with posix_spawn CLOEXEC_DEFAULT, explicit stream actions and
session creation. Native negative tests are mandatory before claiming
the candidate verified. Linux trusted hosts must not create new
inheritable descriptors in asynchronous child-side handlers after
the boundary. All hosts must maintain exclusive child wait ownership,
trusted executables and directories, and safe descriptor ownership.
Neither boundary provides filesystem, network, Mach-port/IPC or
credential isolation. Do not expose trusted-local execution to
untrusted callers.

## Linux resource groups

`aer-linux-resources` manages fresh cgroup v2 leaves in an explicit
trusted delegated subtree, and `aer-backend-unix` optionally integrates
it on Linux via operator-supplied `with_resource_group`. Ownership is
released exact-once on explicit removal so `Drop` cannot perform a
duplicate removal; partial initialization failures explicitly remove the
newly created directory and propagate any cleanup failure so the backend
quarantines rather than silently leaking or adopting external groups.
Kernel resource limits and `cgroup.kill` do not confine malicious
same-UID workloads with access to cgroup control files. Do not expose
the primitive as an agent-selected path or attachment operation. Never
use the system root cgroup or attach an arbitrary PID. Treat incomplete
cleanup or failed group removal as an operator-visible failure and
quarantine the backend. See docs/linux-resources.md.

Windows Job Object UI restrictions (`JobObjectBasicUIRestrictions`),
`DIE_ON_UNHANDLED_EXCEPTION` and CPU hard caps are defense-in-depth
hardening for trusted-local jobs, not a security sandbox. Unconfirmed
Windows job cleanup or indeterminate post-launch failures quarantine the
`WindowsBackend` instance against further launches.
