//! Reusable warm execution session architecture backed by the real native
//! backends and `aer_runtime::Runtime`.
//!
//! Eliminates repeated TOML parsing, path canonicalization, native binary
//! header verification, and environment-block encoding across commands in
//! long-lived sessions (such as `aer mcp` or concurrent multi-agent hosts),
//! while preserving:
//! - Fresh per-execution OS resource containers (Job Objects / cgroup v2 leaves)
//! - Independent per-request `CancellationToken`s
//! - Automatic configuration and executable-identity invalidation
//! - Bounded concurrency with explicit backpressure
//! - Isolated per-session backend quarantine

use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::SystemTime,
};

use aer_protocol::{Limits, OperatorPolicy, Request, Requirements, admit};
use aer_runtime::{CancellationToken, Receipt, Runtime};
use sha2::{Digest, Sha256};

use crate::{
    config::OperatorConfig,
    error::{CliError, ErrorCategory},
    native_ops::WorkspaceGuard,
};

/// Default upper bound on simultaneous in-flight executions per session.
pub const DEFAULT_MAX_CONCURRENCY: usize = 8;
/// Hard ceiling on configured per-session concurrency to prevent unbounded thread/process creation.
pub const HARD_MAX_CONCURRENCY: usize = 32;

/// Cryptographic content-backed file fingerprint so same-length, same-mtime
/// overwrites and atomic replacements are always detected cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    digest: [u8; 32],
}

/// Metadata-only fast check window for large executables (mirrors Git's racy-index guard):
/// if an executable's `(len, modified, created)` and parent directory mtime are unchanged
/// AND `modified` is strictly older than 2 seconds, skip the 80 KiB SHA-256 re-read on
/// warm calls. Any metadata change, parent-dir change, or modification within 2 seconds
/// triggers full SHA-256 verification.
const EXE_RACY_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExeRecord {
    fp: FileFingerprint,
    parent_modified: Option<SystemTime>,
}

impl FileFingerprint {
    /// Full SHA-256 content fingerprint (used for operator configuration files).
    fn of_full(path: &Path) -> Result<Self, CliError> {
        let mut file = File::open(path).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                CliError::new(
                    ErrorCategory::ConfigMissing,
                    format!("configuration file not found at {}", path.display()),
                )
                .with_hint("Initialize a per-user configuration with `aer init --trusted-local`.")
            } else {
                CliError::new(
                    ErrorCategory::IoError,
                    format!("failed to open {}: {err}", path.display()),
                )
            }
        })?;
        let meta = file.metadata().map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to stat {}: {err}", path.display()),
            )
        })?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = file.read(&mut buf).map_err(|err| {
                CliError::new(
                    ErrorCategory::IoError,
                    format!("failed to read {}: {err}", path.display()),
                )
            })?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let digest: [u8; 32] = hasher.finalize().into();
        Ok(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            created: meta.created().ok(),
            digest,
        })
    }

    /// Fast bounded-window SHA-256 fingerprint for executables (full digest up
    /// to 128 KiB; head 32 KiB + mid 16 KiB + tail 32 KiB + exact length for
    /// larger binaries). Detects both metadata and same-mtime in-place swaps.
    fn of_executable_optional(path: &Path) -> Option<Self> {
        let mut file = File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        let len = meta.len();
        let mut hasher = Sha256::new();
        hasher.update(len.to_le_bytes());

        if len <= 128 * 1024 {
            let mut buf = [0u8; 8192];
            loop {
                let n = file.read(&mut buf).ok()?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
        } else {
            let mut head = [0u8; 32 * 1024];
            let n = file.read(&mut head).ok()?;
            hasher.update(&head[..n]);

            let mid_pos = len / 2;
            file.seek(SeekFrom::Start(mid_pos)).ok()?;
            let mut mid = [0u8; 16 * 1024];
            let n = file.read(&mut mid).ok()?;
            hasher.update(&mid[..n]);

            file.seek(SeekFrom::End(-(32 * 1024))).ok()?;
            let mut tail = [0u8; 32 * 1024];
            let n = file.read(&mut tail).ok()?;
            hasher.update(&tail[..n]);
        }

        Some(Self {
            len,
            modified: meta.modified().ok(),
            created: meta.created().ok(),
            digest: hasher.finalize().into(),
        })
    }
}

#[cfg(windows)]
type PlatformBackend = aer_backend_windows::WindowsBackend;
#[cfg(any(target_os = "linux", target_os = "macos"))]
type PlatformBackend = aer_backend_unix::UnixBackend;

struct SessionSnapshot {
    config_fingerprint: Option<FileFingerprint>,
    config_digest_hex: Arc<str>,
    exe_fingerprints: BTreeMap<String, Option<ExeRecord>>,
    config: OperatorConfig,
    policy: OperatorPolicy,
    workspace_guard: Option<Arc<WorkspaceGuard>>,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    master_backend: Option<PlatformBackend>,
}

impl SessionSnapshot {
    fn build(
        config: OperatorConfig,
        config_fingerprint: Option<FileFingerprint>,
        session_id: u64,
    ) -> Result<Self, CliError> {
        let policy = config.policy.to_operator_policy();
        let config_digest_hex: Arc<str> = if let Some(fp) = config_fingerprint {
            let mut out = String::with_capacity(64);
            for b in fp.digest {
                use std::fmt::Write;
                let _ = write!(out, "{b:02x}");
            }
            Arc::from(out)
        } else {
            Arc::from(format!("inmem-{session_id}"))
        };

        let mut ws_roots = Vec::new();
        if !config.native_workspaces.is_empty() {
            // Explicit operator-authorized native workspaces take strict precedence
            // so unrelated approved executables do not silently expand read scope.
            for candidate in &config.native_workspaces {
                if !ws_roots.contains(candidate) {
                    ws_roots.push(candidate.clone());
                }
            }
        } else if config.policy.allow_trusted_local {
            // Backwards-compatible trusted-local scope derived from approved program workspaces.
            for prog in config.programs.values() {
                for candidate in std::iter::once(&prog.cwd).chain(prog.allowed_cwds.iter()) {
                    if !ws_roots.contains(candidate) {
                        ws_roots.push(candidate.clone());
                    }
                }
            }
        }
        let workspace_guard = WorkspaceGuard::new(ws_roots).ok().map(Arc::new);

        let exe_fingerprints = config
            .programs
            .iter()
            .map(|(alias, prog)| {
                let rec = FileFingerprint::of_executable_optional(&prog.executable).map(|fp| {
                    let parent_modified = prog
                        .executable
                        .parent()
                        .and_then(|p| std::fs::metadata(p).ok())
                        .and_then(|m| m.modified().ok());
                    ExeRecord {
                        fp,
                        parent_modified,
                    }
                });
                (alias.clone(), rec)
            })
            .collect();

        #[cfg(windows)]
        let master_backend = if config.programs.is_empty() {
            None
        } else {
            // Best-effort full-table preload; if one unrelated program is broken,
            // fall back cleanly on per-alias construction during execution.
            crate::engine::build_windows_backend(&config, None, None).ok()
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let master_backend = if config.programs.is_empty() {
            None
        } else {
            crate::engine::build_unix_backend(&config, None, None).ok()
        };

        Ok(Self {
            config_fingerprint,
            config_digest_hex,
            exe_fingerprints,
            config,
            policy,
            workspace_guard,
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            master_backend,
        })
    }

    fn executable_unchanged(&self, alias: &str) -> bool {
        let Some(prog) = self.config.programs.get(alias) else {
            return false;
        };
        let Some(expected) = self.exe_fingerprints.get(alias).copied().flatten() else {
            return false;
        };
        // Fast metadata + racy-window check avoids re-reading 80 KiB + SHA-256
        // of unchanged executables on every warm call while preserving full SHA-256
        // verification on any metadata change, parent-directory change, or recent write.
        if let Ok(meta) = std::fs::metadata(&prog.executable) {
            let cur_len = meta.len();
            let cur_mod = meta.modified().ok();
            let cur_cre = meta.created().ok();
            let cur_parent_mod = prog
                .executable
                .parent()
                .and_then(|p| std::fs::metadata(p).ok())
                .and_then(|m| m.modified().ok());
            let is_racy = match cur_mod {
                None => true,
                Some(m) => match SystemTime::now().duration_since(m) {
                    Ok(age) => age <= EXE_RACY_WINDOW,
                    Err(_) => true,
                },
            };
            if !is_racy
                && cur_len == expected.fp.len
                && cur_mod == expected.fp.modified
                && cur_cre == expected.fp.created
                && cur_parent_mod == expected.parent_modified
            {
                return true;
            }
        }
        let current = FileFingerprint::of_executable_optional(&prog.executable);
        current == Some(expected.fp)
    }
}

/// Optional request overrides accepted by [`WarmSession::execute`].
#[derive(Debug, Clone)]
pub struct SessionExecRequest {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub timeout_ms: Option<u64>,
    pub output_bytes: Option<usize>,
    pub isolation: Option<aer_protocol::Isolation>,
    pub network: Option<aer_protocol::Network>,
}

/// Receipt augmented with warm-session identity and cache-hit telemetry.
#[derive(Debug)]
pub struct SessionReceipt {
    pub session_id: u64,
    pub session_operation_id: u64,
    pub warm_backend_hit: bool,
    pub receipt: Receipt,
}

struct ConcurrencyPermit<'a> {
    counter: &'a AtomicUsize,
}

impl Drop for ConcurrencyPermit<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Thread-safe reusable execution session for long-lived hosts (`aer mcp`,
/// embedded adapters, concurrent multi-agent runners).
pub struct WarmSession {
    session_id: u64,
    config_path: Option<PathBuf>,
    snapshot: RwLock<Option<Arc<SessionSnapshot>>>,
    max_concurrency: usize,
    active: AtomicUsize,
    next_op_id: AtomicU64,
    quarantined: AtomicBool,
    reloads: AtomicU64,
}

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

impl WarmSession {
    /// Create a warm session backed by an operator configuration file on disk.
    /// Automatically reloads when `config.toml` or an approved executable changes.
    pub fn from_config_path(config_path: PathBuf, max_concurrency: usize) -> Self {
        Self {
            session_id: NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed),
            config_path: Some(config_path),
            snapshot: RwLock::new(None),
            max_concurrency: max_concurrency.clamp(1, HARD_MAX_CONCURRENCY),
            active: AtomicUsize::new(0),
            next_op_id: AtomicU64::new(1),
            quarantined: AtomicBool::new(false),
            reloads: AtomicU64::new(0),
        }
    }

    /// Create an in-memory warm session from an already-loaded [`OperatorConfig`].
    pub fn from_config(config: OperatorConfig, max_concurrency: usize) -> Result<Self, CliError> {
        let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        let snap = Arc::new(SessionSnapshot::build(config, None, session_id)?);
        Ok(Self {
            session_id,
            config_path: None,
            snapshot: RwLock::new(Some(snap)),
            max_concurrency: max_concurrency.clamp(1, HARD_MAX_CONCURRENCY),
            active: AtomicUsize::new(0),
            next_op_id: AtomicU64::new(1),
            quarantined: AtomicBool::new(false),
            reloads: AtomicU64::new(1),
        })
    }

    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    pub fn config_path(&self) -> Option<&Path> {
        self.config_path.as_deref()
    }

    pub fn max_concurrency(&self) -> usize {
        self.max_concurrency
    }

    pub fn active_executions(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    pub fn reload_count(&self) -> u64 {
        self.reloads.load(Ordering::Acquire)
    }

    pub fn is_quarantined(&self) -> bool {
        self.quarantined.load(Ordering::Acquire)
    }

    /// Force quarantine for deterministic testing or fail-closed supervisor response.
    pub fn quarantine(&self) {
        self.quarantined.store(true, Ordering::Release);
    }

    /// Release cached immutable snapshots when idle without affecting quarantine state.
    pub fn reclaim_idle(&self) -> bool {
        if self.active.load(Ordering::Acquire) > 0 || self.config_path.is_none() {
            return false;
        }
        if let Ok(mut guard) = self.snapshot.write() {
            *guard = None;
            return true;
        }
        false
    }

    /// Inspect the current validated [`OperatorConfig`] snapshot, reloading if changed on disk.
    pub fn current_config(&self) -> Result<OperatorConfig, CliError> {
        Ok(self.load_or_refresh(None)?.config.clone())
    }

    /// Return the pre-canonicalized [`WorkspaceGuard`], configuration digest,
    /// and operator-mandated cache consistency floor from the current validated
    /// snapshot while strictly enforcing quarantine, trusted-local policy, and
    /// isolation requirements.
    pub fn native_context(
        &self,
    ) -> Result<
        (
            Arc<WorkspaceGuard>,
            Arc<str>,
            crate::cache::CacheConsistencyMode,
        ),
        CliError,
    > {
        if self.is_quarantined() {
            return Err(CliError::new(
                ErrorCategory::BackendUnavailable,
                "execution session is quarantined after an unconfirmed cleanup",
            )
            .with_hint(
                "Restart the AER session after resolving the unconfirmed process cleanup.",
            ));
        }
        let snap = self.load_or_refresh(None)?;
        if !snap.policy.allow_trusted_local {
            return Err(CliError::new(
                ErrorCategory::AuthorizationRejected,
                "native operations require explicit operator `allow_trusted_local = true` authorization",
            )
            .with_hint("Run `aer init --trusted-local` and explicitly approve a workspace."));
        }
        if snap.config.defaults.isolation == crate::config::ConfigIsolation::Required {
            return Err(CliError::new(
                ErrorCategory::AuthorizationRejected,
                "native in-process operations cannot satisfy `isolation = \"required\"`",
            )
            .with_hint(
                "Configure `defaults.isolation = \"trusted-local\"` when native in-process workspace operations are authorized.",
            ));
        }
        let guard = snap.workspace_guard.clone().ok_or_else(|| {
            CliError::new(
                ErrorCategory::AuthorizationRejected,
                "no authorized workspace directories are configured for native operations",
            )
            .with_hint(
                "Authorize a workspace via `aer workspace allow --path .`, `aer profile apply --cwd . --yes`, or `aer approve`.",
            )
        })?;
        // Operator policy: explicit `defaults.cache_consistency` in config.toml
        // takes precedence (combined with env floor if env is stricter); otherwise
        // falls back to `AER_CACHE_CONSISTENCY` or conservative `Strict`.
        let env_mode = std::env::var("AER_CACHE_CONSISTENCY")
            .ok()
            .and_then(|v| crate::cache::CacheConsistencyMode::parse(&v));
        let effective_policy = match (snap.config.defaults.cache_consistency, env_mode) {
            (Some(cfg_m), Some(env_m)) => {
                if env_m.strength() >= cfg_m.strength() {
                    env_m
                } else {
                    cfg_m
                }
            }
            (Some(cfg_m), None) => cfg_m,
            (None, Some(env_m)) => env_m,
            (None, None) => crate::cache::CacheConsistencyMode::Strict,
        };
        Ok((guard, Arc::clone(&snap.config_digest_hex), effective_policy))
    }

    /// Return the deduplicated list of operator-authorized canonical workspace
    /// roots across all approved programs in the current snapshot.
    pub fn authorized_workspaces(&self) -> Result<Vec<PathBuf>, CliError> {
        let (guard, _, _) = self.native_context()?;
        Ok(guard.roots().to_vec())
    }

    /// Return the current configuration content fingerprint (hex-encoded SHA-256)
    /// for dependency-aware cache keys.
    pub fn config_digest_hex(&self) -> Result<String, CliError> {
        let snap = self.load_or_refresh(None)?;
        Ok(snap.config_digest_hex.to_string())
    }

    fn try_acquire_slot(&self) -> Result<ConcurrencyPermit<'_>, CliError> {
        loop {
            let cur = self.active.load(Ordering::Acquire);
            if cur >= self.max_concurrency {
                return Err(CliError::new(
                    ErrorCategory::BackendUnavailable,
                    format!(
                        "session concurrency limit reached ({}/{})",
                        cur, self.max_concurrency
                    ),
                )
                .with_hint(
                    "Wait for an in-flight command to finish or cancel an active execution.",
                ));
            }
            if self
                .active
                .compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Ok(ConcurrencyPermit {
                    counter: &self.active,
                });
            }
        }
    }

    fn load_or_refresh(&self, check_alias: Option<&str>) -> Result<Arc<SessionSnapshot>, CliError> {
        let Some(path) = &self.config_path else {
            let guard = self.snapshot.read().map_err(|_| {
                CliError::new(ErrorCategory::BackendUnavailable, "session lock poisoned")
            })?;
            return guard.clone().ok_or_else(|| {
                CliError::new(
                    ErrorCategory::ConfigMissing,
                    "in-memory session configuration unavailable",
                )
            });
        };

        // Fast path: avoid re-reading and SHA-256 hashing `config.toml` on every
        // warm call when file metadata matches and is outside the 2-second racy window.
        if let Ok(meta) = std::fs::metadata(path)
            && let Ok(guard) = self.snapshot.read()
            && let Some(existing) = guard.as_ref()
            && let Some(prev_fp) = existing.config_fingerprint
        {
            let cur_len = meta.len();
            let cur_mod = meta.modified().ok();
            let cur_cre = meta.created().ok();
            let is_racy = match cur_mod {
                None => true,
                Some(m) => match SystemTime::now().duration_since(m) {
                    Ok(age) => age <= EXE_RACY_WINDOW,
                    Err(_) => true,
                },
            };
            if !is_racy
                && cur_len == prev_fp.len
                && cur_mod == prev_fp.modified
                && cur_cre == prev_fp.created
                && check_alias.is_none_or(|alias| {
                    !existing.config.programs.contains_key(alias)
                        || existing.executable_unchanged(alias)
                })
            {
                return Ok(Arc::clone(existing));
            }
        }

        let disk_fp = FileFingerprint::of_full(path)?;
        if let Ok(guard) = self.snapshot.read()
            && let Some(existing) = guard.as_ref()
            && existing.config_fingerprint == Some(disk_fp)
            && check_alias.is_none_or(|alias| {
                !existing.config.programs.contains_key(alias)
                    || existing.executable_unchanged(alias)
            })
        {
            return Ok(Arc::clone(existing));
        }

        // Reload and rebuild validated snapshot under write lock.
        let mut guard = self.snapshot.write().map_err(|_| {
            CliError::new(ErrorCategory::BackendUnavailable, "session lock poisoned")
        })?;
        let fresh_fp = FileFingerprint::of_full(path)?;
        if let Some(existing) = guard.as_ref()
            && existing.config_fingerprint == Some(fresh_fp)
            && check_alias.is_none_or(|alias| {
                !existing.config.programs.contains_key(alias)
                    || existing.executable_unchanged(alias)
            })
        {
            return Ok(Arc::clone(existing));
        }
        let cfg = OperatorConfig::load(path)?;
        let snap = Arc::new(SessionSnapshot::build(
            cfg,
            Some(fresh_fp),
            self.session_id,
        )?);
        *guard = Some(Arc::clone(&snap));
        self.reloads.fetch_add(1, Ordering::AcqRel);
        Ok(snap)
    }

    /// Execute one command through the warm session's pre-validated backend
    /// metadata and a fresh per-execution OS resource container.
    pub fn execute(
        &self,
        req: SessionExecRequest,
        cancellation: &CancellationToken,
    ) -> Result<SessionReceipt, CliError> {
        if self.is_quarantined() {
            return Err(CliError::new(
                ErrorCategory::BackendUnavailable,
                "execution session is quarantined after an unconfirmed cleanup",
            )
            .with_hint(
                "Start a fresh session after investigating any orphaned processes or resources.",
            ));
        }

        let _permit = self.try_acquire_slot()?;
        // Re-check quarantine after acquiring permit to close concurrent quarantine races.
        if self.is_quarantined() {
            return Err(CliError::new(
                ErrorCategory::BackendUnavailable,
                "execution session is quarantined after an unconfirmed cleanup",
            )
            .with_hint(
                "Start a fresh session after investigating any orphaned processes or resources.",
            ));
        }
        let snap = self.load_or_refresh(Some(&req.program))?;

        let base_req = snap.config.defaults.requirements();
        let base_lim = snap.config.defaults.limits();
        let request = Request {
            program: req.program,
            args: req.args,
            requirements: Requirements {
                isolation: req.isolation.unwrap_or(base_req.isolation),
                network: req.network.unwrap_or(base_req.network),
            },
            limits: Limits {
                timeout_ms: req.timeout_ms.unwrap_or(base_lim.timeout_ms),
                output_bytes: req.output_bytes.unwrap_or(base_lim.output_bytes),
            },
        };

        let policy = snap.policy;
        let requested_cwd = req.cwd.as_deref();

        // Authorize requested cwd against operator-approved workspace scopes up front.
        // Both default cwd AND authorized subdirectory overrides can reuse the
        // pre-validated master backend in O(1) without re-verifying binaries or envs.
        let authorized_cwd = match (snap.config.programs.get(&request.program), requested_cwd) {
            (Some(_), None) => Some((None, true)),
            (Some(prog), Some(dir)) => {
                let (eff, is_default) = prog.resolve_authorized_cwd(Some(dir))?;
                Some(((!is_default).then_some(eff), is_default))
            }
            (None, _) => None,
        };

        #[cfg(windows)]
        let (backend, warm_hit) = if let Some((cwd_override, _)) = &authorized_cwd
            && let Some(master) = snap.master_backend.as_ref()
            && let Ok(cloned) = match cwd_override {
                None => master.try_clone_session().map_err(|_| ()),
                Some(dir) => master.try_clone_session_with_cwd(dir).map_err(|_| ()),
            } {
            (cloned, true)
        } else {
            let backend = match crate::engine::build_windows_backend(
                &snap.config,
                Some(request.program.as_str()),
                requested_cwd,
            ) {
                Ok(b) => b,
                Err(err) => {
                    let validated = request.validate().map_err(CliError::from_validation)?;
                    let caps = aer_protocol::BackendCapabilities {
                        direct_exec: true,
                        process_tree_cleanup: true,
                        cooperative_process_group: false,
                        filesystem_isolation: false,
                        network_deny: false,
                        max_timeout_ms: aer_protocol::MAX_TIMEOUT_MS,
                        max_output_bytes: aer_protocol::MAX_OUTPUT_BYTES,
                    };
                    admit(&validated, caps, policy).map_err(CliError::from_admission)?;
                    return Err(err);
                }
            };
            (backend, false)
        };

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let (backend, warm_hit) = if let Some((cwd_override, _)) = &authorized_cwd
            && let Some(master) = snap.master_backend.as_ref()
            && let Ok(cloned) = match cwd_override {
                None => master.try_clone_session().map_err(|_| ()),
                Some(dir) => master.try_clone_session_with_cwd(dir).map_err(|_| ()),
            } {
            (cloned, true)
        } else {
            let backend = match crate::engine::build_unix_backend(
                &snap.config,
                Some(request.program.as_str()),
                requested_cwd,
            ) {
                Ok(b) => b,
                Err(err) => {
                    let validated = request.validate().map_err(CliError::from_validation)?;
                    let caps = aer_protocol::BackendCapabilities {
                        direct_exec: true,
                        process_tree_cleanup: false,
                        cooperative_process_group: true,
                        filesystem_isolation: false,
                        network_deny: false,
                        max_timeout_ms: aer_protocol::MAX_TIMEOUT_MS,
                        max_output_bytes: aer_protocol::MAX_OUTPUT_BYTES,
                    };
                    admit(&validated, caps, policy).map_err(CliError::from_admission)?;
                    return Err(err);
                }
            };
            (backend, false)
        };

        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = (request, policy, authorized_cwd, cancellation);
            return Err(CliError::new(
                ErrorCategory::UnsupportedPlatform,
                "no native backend is available on this platform",
            ));
        }

        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            // Final pre-dispatch quarantine barrier.
            if self.is_quarantined() {
                return Err(CliError::new(
                    ErrorCategory::BackendUnavailable,
                    "execution session is quarantined after an unconfirmed cleanup",
                ));
            }
            let mut runtime = Runtime::new(backend, policy);
            let receipt = runtime
                .execute(request, cancellation)
                .map_err(CliError::from_rejection)?;
            if runtime.backend().is_quarantined() {
                self.quarantined.store(true, Ordering::Release);
            }
            let session_operation_id = self.next_op_id.fetch_add(1, Ordering::Relaxed);
            Ok(SessionReceipt {
                session_id: self.session_id,
                session_operation_id,
                warm_backend_hit: warm_hit,
                receipt,
            })
        }
    }
}
