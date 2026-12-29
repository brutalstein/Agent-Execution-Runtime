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
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::SystemTime,
};

use aer_protocol::{Limits, OperatorPolicy, Request, Requirements, admit};
use aer_runtime::{CancellationToken, Receipt, Runtime};

use crate::{
    config::OperatorConfig,
    error::{CliError, ErrorCategory},
};

/// Default upper bound on simultaneous in-flight executions per session.
pub const DEFAULT_MAX_CONCURRENCY: usize = 8;
/// Hard ceiling on configured per-session concurrency to prevent unbounded thread/process creation.
pub const HARD_MAX_CONCURRENCY: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
}

impl FileFingerprint {
    fn of(path: &Path) -> Result<Self, CliError> {
        let meta = fs::metadata(path).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                CliError::new(
                    ErrorCategory::ConfigMissing,
                    format!("configuration file not found at {}", path.display()),
                )
                .with_hint("Initialize a per-user configuration with `aer init --trusted-local`.")
            } else {
                CliError::new(
                    ErrorCategory::IoError,
                    format!("failed to stat {}: {err}", path.display()),
                )
            }
        })?;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    fn of_optional(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

#[cfg(windows)]
type PlatformBackend = aer_backend_windows::WindowsBackend;
#[cfg(any(target_os = "linux", target_os = "macos"))]
type PlatformBackend = aer_backend_unix::UnixBackend;

struct SessionSnapshot {
    config_fingerprint: Option<FileFingerprint>,
    exe_fingerprints: BTreeMap<String, Option<FileFingerprint>>,
    config: OperatorConfig,
    policy: OperatorPolicy,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    master_backend: Option<PlatformBackend>,
}

impl SessionSnapshot {
    fn build(
        config: OperatorConfig,
        config_fingerprint: Option<FileFingerprint>,
    ) -> Result<Self, CliError> {
        let policy = config.policy.to_operator_policy();
        let exe_fingerprints = config
            .programs
            .iter()
            .map(|(alias, prog)| {
                (
                    alias.clone(),
                    FileFingerprint::of_optional(&prog.executable),
                )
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
            exe_fingerprints,
            config,
            policy,
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            master_backend,
        })
    }

    fn executable_unchanged(&self, alias: &str) -> bool {
        let Some(prog) = self.config.programs.get(alias) else {
            return false;
        };
        let expected = self.exe_fingerprints.get(alias).copied().flatten();
        let current = FileFingerprint::of_optional(&prog.executable);
        expected.is_some() && expected == current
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
        let snap = Arc::new(SessionSnapshot::build(config, None)?);
        Ok(Self {
            session_id: NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed),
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

        let disk_fp = FileFingerprint::of(path)?;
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
        let fresh_fp = FileFingerprint::of(path)?;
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
        let snap = Arc::new(SessionSnapshot::build(cfg, Some(fresh_fp))?);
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

        // Determine if we can take the zero-syscall warm master backend path:
        // possible when the alias is approved, no non-default cwd override is requested,
        // and the master backend was prebuilt cleanly.
        let use_default_cwd = match (snap.config.programs.get(&request.program), requested_cwd) {
            (Some(_), None) => true,
            (Some(prog), Some(dir)) => prog.resolve_authorized_cwd(Some(dir))?.1,
            (None, _) => false,
        };

        #[cfg(windows)]
        let (backend, warm_hit) = if use_default_cwd
            && let Some(master) = snap.master_backend.as_ref()
            && let Ok(cloned) = master.try_clone_session()
        {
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
        let (backend, warm_hit) = if use_default_cwd
            && let Some(master) = snap.master_backend.as_ref()
            && let Ok(cloned) = master.try_clone_session()
        {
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
            let _ = (request, policy, use_default_cwd, cancellation);
            return Err(CliError::new(
                ErrorCategory::UnsupportedPlatform,
                "no native backend is available on this platform",
            ));
        }

        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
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
