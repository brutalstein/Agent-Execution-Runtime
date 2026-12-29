# Architecture decisions (2026-12-29)

Status: phase 0 decisions, subject to evidence-driven revision.

## ADR-0001: Separate semantic protocol from transport

AER defines what execution, capabilities, authorization and results mean. MCP, CLI and future SDK/remote interfaces adapt those semantics. The current contract is in-process only; no JSON wire compatibility is advertised. A wire spec needs version negotiation, size limits at decode time, schema fixtures, and at least two interoperable implementations.

## ADR-0002: Correctness before optimization

Use direct program + argument vectors and the native tool when equivalence is not established. No shell parser in phase 0. A later explicit shell operation must select the actual shell and preserve its semantics. Platform-specific command quoting and executable resolution require conformance tests. An execution which may have started is never silently retried on another backend. A failed or indeterminate side effect is not equivalent to a safe retry.

## ADR-0003: Fail closed

An operator policy grants permissions independently of agent intent. Required capabilities must be both declared and independently verified. Unsupported security, timeout, output or process-tree requirements cause rejection, not downgrade. Job Objects, process groups, working directories and path normalization alone do not constitute a sandbox.

## ADR-0004: Small Rust workspace

Rust 2024 with pinned 1.101.0 and locked dependency resolution; no third-party crates in phase 0. The protocol crate owns pure, transport-independent data and rules; CLI depends on protocol, never vice versa. Unsafe is forbidden in these crates. Native OS bindings, if justified, will live in narrow audited backend crates with explicit safety contracts. Introduce abstractions only after a real consumer exists.

## ADR-0005: No speculative caching

Future cache eligibility requires declared and verified inputs, executable identity, platform/environment, policy, and a sound invalidation model. Unknown or side-effecting operations are ineligible. Preserve raw byte artifacts before optional lossy summaries. Report measured and estimated metrics separately.

## Target dependency direction

Clients -> adapters -> runtime -> protocol + policy -> backend interface -> verified platform backends.

The artifact store, scheduler, context engine, cache and remote execution adapters are later milestones, not empty phase-0 crates. Backend capability selection cannot override the operator's policy.

## ADR-0006: Licensing

The repository already has an MIT license. Preserve it; evaluate new dependencies and notices before adding them. Any change in project license requires an explicit maintainer decision.

## ADR-0007: Separate orchestration from native supervision

The runtime crate depends on protocol and owns single-dispatch orchestration, cancellation intent, local IDs, bounded byte retention and receipt normalization. Native backends remain a separate next milestone. Backend capability declarations and cleanup reports come from trusted code and require enforcement tests; this layer cannot preempt a blocked supervisor or certify an OS sandbox. Test-only subprocess fixtures validate native argument and exit behavior, not general process-tree containment. No shell, cache, or network service is introduced.

## ADR-0008: Windows first, atomic containment

Use a dedicated target-gated Windows backend crate and pinned windows-sys bindings. Associate the process with the Job Object at creation through the extended job list rather than racing a post-launch assignment. Permit unsafe only inside the native module. Runtime admission and backend authorization are separate; the latter is required before dispatch. The scoped first backend intentionally declines OS isolation and network-denial capabilities. Read output with bounded single-reader polling first; IOCP and additional performance changes require evidence. See docs/windows-supervisor.md.

## ADR-0009: Do not equate Unix process groups with OS-managed containment

A separate cooperative_process_group capability and explicit operator grant are required, only for TrustedLocal. Retain wait ownership until group signaling is complete, then reap and observe group absence. A failed confirmation quarantines the backend. The Linux/macOS candidate uses direct execve, nonblocking pipes and narrowly scoped libc FFI rather than a custom shell. No security or resource-isolation claim. See docs/unix-supervisor.md.

## ADR-0010: Fail-closed Linux descriptor inheritance

Use the kernel's complete descriptor range rather than enumerating a
racy parent descriptor list or relying on resource limits that can be
lowered below already-open descriptors. Mark CLOEXEC in the forked
child, preserving the internal spawn-error channel. Require Linux
5.11+; refuse launch when unsupported. Darwin requires a separate
native launch design, not an unverified portability fallback.

## ADR-0011: Darwin native spawn boundary

Use a dedicated private Darwin launcher with public spawn flags,
explicit child cwd and standard streams, RAII attributes/actions
and direct-child waitpid ownership. Preserve the shared supervisor
and Linux fork/exec path; do not enumerate parent descriptors or
temporarily mutate parent cwd. No insecure fallback. Require the
existing CI target macOS 15 and native descriptor/launch regressions.

## ADR-0012: Resource management before runtime integration

Use a separate Linux-only cgroup v2 primitive in an exclusively
delegated subtree. Configure finite limits and read them back before
issuing an attachment handle. Verify actual kernel behavior, not a
mock cgroup filesystem. Keep the existing Unix supervisor unchanged
until attachment/cleanup integration and its failure semantics have
their own tests. Delegation is not a sandbox; a same-UID workload with
cgroup write access is outside the future containment guarantee.

## ADR-0013: Multi-program operator allowlists and Phase 2d Linux cgroup integration

Allow operators to approve multiple distinct program aliases on a
single Windows or Unix backend instance via `approve`, each with its
own canonical native executable, canonical working directory and
explicit environment, rejecting duplicate aliases. Requests still
cannot supply paths, PATH lookups or environment entries.

Integrate `aer-linux-resources` optionally into `UnixBackend` on Linux
(`with_resource_group`). Each launch creates a fresh delegated cgroup
v2 leaf, attaches the forked child pre-exec via one-shot
async-signal-safe `cgroup.procs` write before `close_range` and
`execve`, kills all members via `cgroup.kill` on completion or stop,
requires `populated=0` and successful nonrecursive removal before
reporting `Cleanup::Confirmed`, and quarantines the backend on any
unconfirmed cleanup. Keep `capabilities()` honest: `cooperative_process_group`
remains required and `process_tree_cleanup` remains false because a
same-UID workload with cgroup write access can still escape.

Drive `Runtime::execute` through `ExecutionState::transition`, record
`backend_id`, `state`, observed control signals and loss-aware byte
accounting (`stdout_total_bytes`, `stderr_total_bytes`,
`discarded_bytes`) on `Receipt`.

## ADR-0014: Windows Job Object CPU hard-cap and desktop hardening

Extend `JobLimits` with an optional operator-configured CPU percentage
hard cap (`with_cpu_rate_percent`, 1–100%) applied and read back via
`JobObjectCpuRateControlInformation`. Always set and read back
`JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION` (preventing WER crash
dialogs from hanging supervised children) and
`JobObjectBasicUIRestrictions` (clipboard, desktop, display, handles,
global atoms, system parameters and `ExitWindows` restrictions). Check
`TerminateJobObject` results during cleanup. These remain
defense-in-depth hardening for trusted-local jobs, not a security
sandbox.

## ADR-0015: Phase 2e failure-safe ownership, pre-launch rechecks, and structured resource evidence

1. **Exact-once cgroup ownership and explicit partial-init cleanup**:
   `aer-linux-resources::Group` holds an `OwnershipToken` released
   exactly once on explicit `remove()`, disarming `Drop` so no
   redundant or unsafe removal can follow. Partial configuration
   failures inside `Group::create()` explicitly remove the freshly
   created directory and return a typed `CreateError` distinguishing
   clean recoverable failures from unresolved cleanup failures (which
   quarantine the Unix backend).
2. **Pre-launch cancellation and deadline rechecks**:
   Linux, macOS, and Windows backends recheck `ExecutionControl` after
   resource/pipe/attribute preparation and immediately before the
   native launch call (`command.spawn`, `posix_spawn`, `CreateProcessW`),
   disposing of prepared unused resources and reporting `NotStarted`
   without launching a process (or `Indeterminate` + quarantine if
   unused cgroup disposal fails). No hard real-time bound is claimed.
3. **Exceptional post-launch cleanup and symmetric quarantine**:
   Unix pipe nonblocking failures run a bounded `exceptional_cleanup`
   path (signaling, cgroup kill, reaping, metric capture, and removal)
   before returning `Indeterminate` and quarantining. Reap errors do
   not abort cgroup removal prematurely. Windows `WindowsBackend` now
   quarantines on unconfirmed cleanup or indeterminate failures, and
   `Child::cleanup` prevents duplicate cleanup execution.
4. **Structured, non-fabricated resource evidence**:
   `aer-runtime` keeps `ResourceEvidence` (`requested`, `config_status`,
   `configured`, `observed: MetricObservation`) and `CleanupEvidence`
   separate from portable `Outcome` and `CapturedOutput`. Linux cgroup
   counters (`cpu.stat`, optional `memory.peak`, `memory.events`,
   `pids.events`) are read before group removal; Windows job CPU
   accounting is reported explicitly as `MetricObservation::Partial`.
   Unsupported or unreadable counters remain `None`/`Unavailable` and
   are never fabricated as zero. No serialization framework or wire
   protocol is introduced.

## ADR-0016: Phase 3a public CLI, versioned operator configuration, and reusable integration boundary

Expose `crates/cli` as both a reusable integration library (`aer_cli`)
and the installable `aer` binary (`cargo install --path crates/cli --locked`),
preserving `unsafe_code = "forbid"` in `aer-cli`.

- **Single execution pipeline**: `aer_cli::engine` constructs the
  platform's real native backend (`WindowsBackend` on Windows,
  `UnixBackend` with optional `aer-linux-resources` on Linux/macOS) and
  executes exclusively through `aer_runtime::Runtime`. No secondary
  spawner or shell wrapper is introduced.
- **Versioned per-user operator config (`schema_version = 1`)**: stored
  in OS-native per-user locations (`%APPDATA%\aer\config.toml`,
  `~/Library/Application Support/aer/config.toml`,
  `$XDG_CONFIG_HOME/aer/config.toml` / `~/.config/aer/config.toml`),
  overrideable only via `--config` or `AER_CONFIG`—never auto-discovered
  from untrusted working directories or repositories. Parsed with
  `serde` + `toml` (`deny_unknown_fields`) and written atomically via
  same-directory temp file + rename.
- **Strict separation of authority**: `aer init` defaults to
  default-deny policy; `--trusted-local` is an explicit operator opt-in
  with zero approved programs until `aer approve` is invoked.
  `aer run` requires `--` before `<program> [args...]` to guarantee
  literal argument forwarding and uses `ctrlc` wired to
  `CancellationToken::cancel()`.
- **Output fidelity and machine-readable contract**: text mode writes
  raw workload stdout to stdout and stderr to stderr without
  contaminating stdout; JSON mode (`--format json`, schema
  `0.1-cli-draft`, not a frozen network wire protocol) uses `serde_json`
  with lossless RFC 4648 base64 + optional UTF-8 fields and structured
  `ResourceEvidence` / `CleanupEvidence` / `ErrorCategory` records.

## ADR-0017: Phase 3b native latency optimization, warm sessions, MCP stdio server, and client integrations

1. **Native Windows supervision optimization (`DETACHED_PROCESS` + event-driven wait)**:
   Stage profiling isolated +12.4 ms of avoidable overhead inside
   `aer-backend-windows::native`: `CREATE_NO_WINDOW` spawned a hidden
   `conhost.exe` subsystem session per child (+10 ms), and `thread::sleep(2ms)`
   in the supervision loop suffered Windows's 15.625 ms default timer tick.
   Switching `CreateProcessW` from `CREATE_NO_WINDOW` to `DETACHED_PROCESS`
   (still preventing console inheritance or visible windows while avoiding
   `conhost.exe`), enlarging pipes to 64 KiB, replacing `thread::sleep` with
   `WaitForSingleObject(child.process, wait_ms)` (and live member handles in
   cleanup), eliminating duplicate UTF-16 command-line allocations via a
   zero-allocation `command_line_fits` check in `authorize()`, and enabling
   `[profile.release]` thin LTO reduced in-process execution overhead over raw
   `std::process::Command` from +12.39 ms down to < 1.0 ms while preserving
   every Job Object limit, UI restriction, handle allowlist, and cleanup check.
2. **Warm execution architecture (`WarmSession`) and no speculative CLI IPC daemon**:
   `WindowsBackend` and `UnixBackend` store their validated program tables
   behind `Arc<BTreeMap<String, ApprovedProgram>>` and expose
   `try_clone_session()` (failing closed if quarantined). `WarmSession` caches
   the validated config snapshot + executable fingerprints, reloads
   automatically when `config.toml` or an approved binary changes, enforces
   bounded concurrency (`DEFAULT_MAX_CONCURRENCY = 8`, hard ceiling `32`) with
   fail-fast backpressure, isolates quarantine state per session, and creates
   a fresh OS Job Object or Linux cgroup v2 leaf for every execution.
   Measurements proved that on Windows a one-shot CLI invocation spends
   ~8.3 ms merely in OS `aer.exe` process startup while config load + backend
   setup is only ~0.34 ms; therefore forwarding one-shot `aer run` over a
   separate local IPC daemon would not beat direct cold execution. Long-lived
   clients avoid process-startup overhead by connecting to `aer mcp`.
3. **Production local stdio MCP server (`aer mcp`)**:
   Implements newline-delimited JSON-RPC 2.0 over stdio supporting MCP
   revisions `2025-11-25`, `2025-06-18`, `2025-03-26`, and `2024-11-05` with
   decode-time 2 MiB frame bounds, exclusive stdout ownership, duplicate
   in-flight request-ID rejection, real-time `notifications/cancelled` wired
   to per-request `CancellationToken`s, and clean EOF shutdown. Exposes four
   compact tools (`aer_capabilities`, `aer_execute`, `aer_execute_batch`,
   `aer_diagnostics`) with lossless non-duplicated UTF-8/base64 output and
   explicit sequential-by-default batching.
4. **Safe transactional AI-client integrations and conservative routing**:
   Supports Claude Code (`~/.claude.json` + optional `--with-hook`
   `~/.claude/settings.json` PreToolUse Bash hook), OpenAI Codex
   (comment-preserving `~/.codex/config.toml` via `toml_edit`), Cursor
   (`~/.cursor/mcp.json`), and OpenCode (`~/.config/opencode/opencode.json`
   v2 `mcp.servers` schema). All writes are atomic with `.aer-backup`
   snapshots, idempotency, conflict detection, and user-edit protection on
   `unintegrate`. Automatic Bash routing is opt-in on Claude Code only, never
   executes inside the hook, never sets `permissionDecision: "allow"`, and
   passes any shell metacharacter, pipe, redirection, expansion, glob, or
   recursive `aer` command through untouched.


## ADR-0018: Phase 4a native acceleration, adaptive cache, context engine, pooled MCP, and Antigravity integration

1. **Workspace-authorized native acceleration (`native_ops.rs`)**:
   Typed read-only in-process operations (`pwd`, `path_info`, `stat`,
   `list_dir`, `find_files`, `search_text`, `read_file`, `count_lines`,
   `log_query`, `text_transform`, `repo_inspect`) execute with `unsafe_code = "forbid"`
   using SIMD `memchr`/`aho-corasick`, `regex`, and `ignore::WalkBuilder::build_parallel()`
   with zero-syscall `DirEntry::path_is_symlink()` verification, reusable per-worker
   read buffers, and raw-byte fast-reject. Every target path is authorized against a
   pre-canonicalized `WorkspaceGuard` cached inside `SessionSnapshot`; symlink escapes
   and external paths fail closed with `AuthorizationRejected`.
2. **Correctness-first adaptive cache (`cache.rs`)**:
   16-way sharded bounded RAM cache (64 MiB default, LRU eviction) with singleflight
   coalescing and per-workspace `notify` filesystem watchers. Multi-file entries
   enforce a generation barrier (`gen_before == gen_after`) and fail closed on
   watcher errors/overflows; single-file entries re-stat OS metadata on every lookup.
   Mutating, unknown, or external commands are NEVER cached.
3. **Deterministic context-efficiency engine & bounded retention (`context_engine.rs`)**:
   Explicit `exact` (default lossless), `compact`, and `digest` modes with
   command-aware extractors for `cargo test`, Rust compiler diagnostics, `git status`,
   `git diff`, `git log`, and generic logs. Lossy `digest` never expands output,
   never hides failures or exit codes, and stores full raw bytes in a bounded
   in-memory `OutputRetentionStore` (32 MiB / 64 entries / 15-minute TTL) queryable
   via `aer_native` `op: "query_output"`.
4. **Hardened `WarmSession`, pooled MCP, and first-class Antigravity integration**:
   `WarmSession` upgrades `FileFingerprint` to SHA-256 content digests, reuses
   `master_backend` in O(1) across authorized subdirectory `cwd` overrides via
   `try_clone_session_with_cwd`, and closes concurrent quarantine races. `aer mcp`
   eliminates 2x JSON output duplication on MCP >= `2025-06-18`, runs a reusable
   `BoundedWorkerPool` with fair parallel batch admission and an aggregate 4 MiB
   batch cap, and unblocks shutdown promptly during idle stdin. `aer integrate antigravity`
   supports user (`~/.gemini/config/mcp_config.json`) and project (`.agents/mcp_config.json`)
   scopes while preserving original `.aer-backup` snapshots and rolling back failed
   multi-file Claude hook updates. `aer-backend-windows` adds bounded fail-closed
   retry in `Child::member_handles()` for transient kernel teardown under 16x concurrent load.


## ADR-0019: Phase 4b strict zero-sleep cache consistency, in-memory trigram snapshot, bounded native ops, and multi-ecosystem context engine

1. **Explicit cache consistency modes & zero-sleep freshness (`cache.rs`, `planner.rs`)**:
   Every native cache read accepts `CacheConsistencyMode` (`strict` default,
   `watcher_assisted`, or `bypass`) and emits a typed `CacheGuarantee`
   (`strictly_validated`, `immutable_snapshot`, `watcher_assisted_eventual`, or
   `uncached_fresh`). `WorkspaceWatchers` uses a process-global monotonic
   generation counter so watcher recreation or overflow can never reuse prior
   generations. `FileStamp` guards same-tick / same-size overwrites via SHA-256
   content digests within a 2-second racy-mtime window (`<= 256 KiB`) and fails
   closed (`is_racy_unhashed`) for racy directories and oversized files.
   Singleflight coalescing is race-free, deadline-bounded, and cancellable so
   aborted or invalidated computations can never publish stale entries. `aer mcp`
   synchronously invalidates workspace caches after every `aer_execute` call.
2. **Bounded in-memory trigram search snapshot & cold-scan optimization (`native_ops.rs`)**:
   Cold scans combine Windows `FILE_FLAG_SEQUENTIAL_SCAN`, single-`ReadFile`
   sized scratch reads from `DirEntry::metadata()` hints, platform-tuned walk
   concurrency ceilings (`8` Windows / `16` Unix), and zero-UTF8-decode raw-byte
   `AhoCorasick` / `regex::bytes::Regex` matching. Eligible workspaces populate
   a bounded in-memory `WorkspaceSearchSnapshot` with a 64-bit trigram bloom
   filter and incremental single-file dirty refresh, accelerating unseen-pattern
   and zero-sleep post-edit searches without persisting unvalidated disk indexes.
3. **Hardened authorization & runtime execution bounds**:
   `native_ops` tracks ancestor and nested `.gitignore` dependencies, validates
   same-branch loose git refs, rejects git worktree `commondir` escapes outside
   authorized workspace roots, caps growing file reads at `MAX_NATIVE_FILE_BYTES + 1`
   during streaming, and enforces explicit ceilings on search patterns (`256`),
   collected paths (`100,000`), log distinct keys (`100,000`), watched workspaces
   (`32`), and singleflight keys (`256`).
4. **Multi-ecosystem context-efficiency extractors (`context_engine.rs`)**:
   Extends explicit `digest` extraction beyond Rust/Git to Python (`pytest`),
   JavaScript/TypeScript (`jest`/`vitest`/`tsc`), and Go (`go test`/`go build`),
   with flag-aware subcommand parsing (`git -C ...`, `cargo --color=never ...`)
   and concise self-documenting MCP tool schemas.


## ADR-0020: Phase 4c strict policy floor, typed native batching, persistent trigram index, awareness rules, and declarative context filters

1. **Conservative `Strict` default & monotonic consistency policy (`cache.rs`, `config.rs`, `session.rs`, `mcp.rs`)**:
   `CacheConsistencyMode` defaults to `Strict` everywhere (both `Default` and
   `AER_CACHE_CONSISTENCY` fallback). Operators may configure a minimum floor
   in `defaults.cache_consistency`; agent MCP requests may match or strengthen
   consistency (`watcher_assisted -> strict -> bypass`) and fail closed with
   `AuthorizationRejected` on any attempted downgrade. Multi-snapshot dirty
   tracking uses a bounded monotonic `VecDeque<(u64, DirtyEvent)>` log so
   sibling snapshots on the same workspace never steal invalidation events.
2. **Hardened native authorization & bounded Git inspection (`session.rs`, `native_ops.rs`)**:
   `WarmSession::native_context()` enforces quarantine, `allow_trusted_local`,
   and `isolation != Required`, and scopes native operations strictly to
   `native_workspaces` when configured (managed via `aer workspace allow` or
   `aer init --trusted-local --workspace <DIR>`). `repo_inspect` validates Git
   ref names (`refs/...`, no `..`/absolute/control chars) and reads Git metadata
   only through canonical workspace-contained bounded reads (`64 KiB` / `4 MiB`).
   Multi-pattern `search_text` uses `MatchKind::Standard` + `find_overlapping_iter`
   so overlapping patterns count accurately while counting unique matching lines once.
3. **Agent-oriented compound operations & awareness rules (`mcp.rs`, `native_ops.rs`, `integrations.rs`)**:
   `aer_native` adds parallel typed `op: "batch"` (up to 16 independent read-only
   steps in one MCP call with ordered attributed results), compound `op: "repo_overview"`
   (git revision + extension breakdown + top-N largest files), and `context_lines`
   (0..=10) on `search_text`. `aer integrate ... --with-rules` installs compact,
   AER-owned awareness rules (Antigravity `trigger: always_on`, Codex/OpenCode
   marked `AGENTS.md` blocks, Claude/Cursor rules) removed cleanly by `unintegrate`.
4. **Checksum-verified persistent trigram index (`persistent_index.rs`)**:
   Stores per-workspace `.aidx` (`AERIDX01` v1) delta-varint inverted trigram
   indexes in the per-user OS cache directory (or `AER_INDEX_DIR`), never inside
   untrusted repositories, with atomic temp-file publication, 128 MiB LRU disk
   quota, and SHA-256 body verification. Under `Strict` mode, restart searches
   reconcile live directory metadata and ignore-file stamps synchronously,
   skipping `File::open()` only for unmodified non-racy non-candidates while
   never pruning `FLAG_ALWAYS_SCAN` or racy (`<= 2s`) files.
5. **Extensible declarative context filters (`context_engine.rs`)**:
   Adds declarative line-oriented noise filters for `npm`/`pnpm`/`yarn`, `pip`/`uv`,
   `docker`/`podman`, `mvn`/`gradle`, and `dotnet` that unconditionally preserve
   failure/error/warning diagnostics and retained raw `output_ref` recovery.
