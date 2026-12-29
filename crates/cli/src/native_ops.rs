//! High-performance, workspace-authorized, cross-platform native acceleration
//! layer for high-frequency read-only AI-agent operations.
//!
//! Design principles:
//! - Strictly typed operations (`NativeOp`) with explicit capability declarations.
//! - Zero external process spawns for supported read-only filesystem, search,
//!   line-count, log-query, text-transform, and read-only git-ref inspection ops.
//! - Enforces operator-approved workspace boundaries (`WorkspaceGuard`): every
//!   target path is canonicalized and verified to lie within an approved root;
//!   symlink escapes and external paths fail closed with `AuthorizationRejected`.
//! - Enforces `CancellationToken`, monotonic deadlines, bounded file sizes, and
//!   bounded output memory.
//! - Integrates with [`AdaptiveCache`] for sub-millisecond verified warm hits.
//! - Uses `unsafe_code = "forbid"` (inherits workspace lint).

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use aer_runtime::CancellationToken;
use aho_corasick::{AhoCorasickBuilder, MatchKind};
use ignore::WalkBuilder;
use memchr::{memchr, memchr_iter, memrchr};
use regex::{RegexBuilder, bytes::RegexBuilder as BytesRegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    cache::{
        AdaptiveCache, CacheConsistencyMode, CacheGuarantee, CacheKey, CacheStatus, FileStamp,
        MAX_SEARCH_SNAPSHOT_TOTAL_BYTES, MAX_SNAPSHOT_FILE_BYTES, SearchSnapshotKey,
        SnapshotFileEntry, WorkspaceSearchSnapshot, compute_trigram_mask,
    },
    error::{CliError, ErrorCategory},
    persistent_index::{
        self, CandidateSet, ExtractedFileIndex, FileChangeStamp, PersistentWorkspaceIndex,
        TrigramScratch, collect_ignore_dep_records, extract_file_record,
    },
    planner::{PlanDecision, plan_native_decision},
};

/// Maximum single file size read directly by native ops (16 MiB).
pub const MAX_NATIVE_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Default output byte cap for native operations (256 KiB).
pub const DEFAULT_NATIVE_MAX_OUTPUT_BYTES: usize = 256 * 1024;
/// Hard output byte cap for native operations (1 MiB, matches protocol contract).
pub const HARD_NATIVE_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
/// Default timeout for native operations (15 seconds).
pub const DEFAULT_NATIVE_TIMEOUT_MS: u64 = 15_000;
/// Maximum parallel walker threads for multi-file native operations on Unix.
#[cfg(not(windows))]
const MAX_WALK_THREADS: usize = 16;
/// Optimal parallel walker ceiling on Windows NTFS (avoids kernel CreateFile lock contention).
#[cfg(windows)]
const MAX_WIN_WALK_THREADS: usize = 8;
/// Maximum patterns accepted in a single `search_text` call.
pub const MAX_SEARCH_PATTERNS: usize = 256;
/// Maximum regex compilation memory budget (4 MiB).
const MAX_REGEX_BYTES: usize = 4 * 1024 * 1024;
/// Hard ceiling on collected paths during a single `find_files` walk to bound RAM.
const MAX_COLLECTED_PATHS: usize = 100_000;
/// Hard ceiling on distinct frequency keys aggregated in `log_query` to bound RAM.
const MAX_LOG_DISTINCT_KEYS: usize = 100_000;

fn optimal_walk_threads() -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    #[cfg(windows)]
    {
        cpus.clamp(2, MAX_WIN_WALK_THREADS)
    }
    #[cfg(not(windows))]
    {
        cpus.clamp(2, MAX_WALK_THREADS)
    }
}

fn open_sequential(path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_SEQUENTIAL_SCAN (0x0800_0000): safe std API hint for sequential scans.
        opts.custom_flags(0x0800_0000);
    }
    opts.open(path)
}

/// Read up to `MAX_NATIVE_FILE_BYTES` into `scratch`. When `hint_len` is known
/// (e.g. from zero-syscall `DirEntry::metadata()` on Windows `WIN32_FIND_DATAW`),
/// issues a single `ReadFile` syscall instead of `read_to_end()`'s extra EOF probe.
/// Returns `Ok(Some(n))` on success, `Ok(None)` if empty or exceeding `MAX_NATIVE_FILE_BYTES`.
/// Single-open variant of [`read_sized_into_scratch`] that also captures
/// `FileChangeStamp` from the SAME open `File` handle when `need_stamp` is true,
/// eliminating 1 redundant `CreateFileW` / `stat` syscall per file during index build.
fn read_sized_and_stamp_into_scratch(
    path: &Path,
    hint_len: Option<u64>,
    scratch: &mut Vec<u8>,
    need_stamp: bool,
) -> std::io::Result<Option<(usize, Option<FileChangeStamp>)>> {
    if let Some(len) = hint_len
        && (len == 0 || len > MAX_NATIVE_FILE_BYTES)
    {
        return Ok(None);
    }
    let mut file = open_sequential(path)?;
    let stamp = if need_stamp {
        FileChangeStamp::query_file(&file)
    } else {
        None
    };
    scratch.clear();
    if let Some(len) = hint_len {
        let target = len as usize;
        scratch.resize(target + 1, 0);
        let mut filled = 0usize;
        loop {
            let n = file.read(&mut scratch[filled..])?;
            if n == 0 {
                scratch.truncate(filled);
                return Ok((filled > 0).then_some((filled, stamp)));
            }
            filled += n;
            if filled <= target {
                if filled == target {
                    scratch.truncate(filled);
                    return Ok(Some((filled, stamp)));
                }
                continue;
            }
            let remaining_cap = (MAX_NATIVE_FILE_BYTES as usize)
                .saturating_add(1)
                .saturating_sub(filled);
            if remaining_cap == 0 {
                return Ok(None);
            }
            let extra = file.take(remaining_cap as u64).read_to_end(scratch)?;
            let total = filled + extra;
            if total == 0 || (total as u64) > MAX_NATIVE_FILE_BYTES {
                return Ok(None);
            }
            return Ok(Some((total, stamp)));
        }
    }
    let n = file.take(MAX_NATIVE_FILE_BYTES + 1).read_to_end(scratch)?;
    if n == 0 || (n as u64) > MAX_NATIVE_FILE_BYTES {
        return Ok(None);
    }
    Ok(Some((n, stamp)))
}

fn read_sized_into_scratch(
    path: &Path,
    hint_len: Option<u64>,
    scratch: &mut Vec<u8>,
) -> std::io::Result<Option<usize>> {
    Ok(read_sized_and_stamp_into_scratch(path, hint_len, scratch, false)?.map(|(n, _)| n))
}

/// Explicit capability declaration for each native operation.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct NativeOpCapabilities {
    pub name: &'static str,
    pub read_only: bool,
    pub cacheable: bool,
    pub workspace_scoped: bool,
    pub respects_cancellation: bool,
    pub respects_deadline: bool,
    pub bounded_output: bool,
}

/// Workspace boundary guard enforcing operator-approved canonical roots.
#[derive(Debug, Clone)]
pub struct WorkspaceGuard {
    roots: Vec<PathBuf>,
}

impl WorkspaceGuard {
    pub fn new(roots: Vec<PathBuf>) -> Result<Self, CliError> {
        let mut canonical = Vec::with_capacity(roots.len());
        for root in roots {
            if let Ok(c) = fs::canonicalize(&root)
                && c.is_dir()
                && !canonical.contains(&c)
            {
                canonical.push(c);
            }
        }
        if canonical.is_empty() {
            return Err(CliError::new(
                ErrorCategory::AuthorizationRejected,
                "no authorized workspace directories are configured for native operations",
            )
            .with_hint(
                "Approve a workspace via `aer profile apply --cwd . --yes` or `aer approve`.",
            ));
        }
        Ok(Self { roots: canonical })
    }

    pub fn default_root(&self) -> &Path {
        &self.roots[0]
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Resolve `target` (optionally relative to `cwd`) and verify its canonical
    /// path lies strictly inside an operator-approved workspace root.
    /// Returns `(canonical_path, owning_workspace_root)`.
    pub fn authorize_path(
        &self,
        cwd: Option<&Path>,
        target: Option<&Path>,
    ) -> Result<(PathBuf, PathBuf), CliError> {
        let base = match cwd {
            Some(c) => {
                let (canon_cwd, _) = self.authorize_exact(c)?;
                if !canon_cwd.is_dir() {
                    return Err(CliError::new(
                        ErrorCategory::AuthorizationRejected,
                        format!("cwd {} is not a directory", c.display()),
                    ));
                }
                canon_cwd
            }
            None => self.roots[0].clone(),
        };

        let candidate = match target {
            Some(p) if p.is_absolute() => p.to_path_buf(),
            Some(p) => base.join(p),
            None => base,
        };
        self.authorize_exact(&candidate)
    }

    fn authorize_exact(&self, path: &Path) -> Result<(PathBuf, PathBuf), CliError> {
        let canon = fs::canonicalize(path).map_err(|err| {
            CliError::new(
                ErrorCategory::AuthorizationRejected,
                format!("path {} is not accessible: {err}", path.display()),
            )
        })?;
        for root in &self.roots {
            if canon.starts_with(root) {
                return Ok((canon, root.clone()));
            }
        }
        Err(CliError::new(
            ErrorCategory::AuthorizationRejected,
            format!(
                "path {} resolves outside operator-approved workspaces",
                path.display()
            ),
        )
        .with_hint("Authorize the workspace root explicitly in AER configuration."))
    }

    /// Verify a discovered entry path stays inside `workspace_root` (blocks symlink escapes).
    fn entry_within_root(entry: &Path, workspace_root: &Path) -> bool {
        if let Ok(meta) = fs::symlink_metadata(entry)
            && meta.file_type().is_symlink()
        {
            return fs::canonicalize(entry).is_ok_and(|c| c.starts_with(workspace_root));
        }
        entry.starts_with(workspace_root)
    }

    /// Fast zero-syscall boundary check for `ignore::DirEntry` where symlink
    /// status is already provided by the OS directory enumeration (`WIN32_FIND_DATAW` / `d_type`).
    fn dir_entry_within_root(dent: &ignore::DirEntry, workspace_root: &Path) -> bool {
        let path = dent.path();
        if dent.path_is_symlink() {
            return fs::canonicalize(path).is_ok_and(|c| c.starts_with(workspace_root));
        }
        path.starts_with(workspace_root)
    }
}

/// Typed request for the native acceleration engine.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum NativeOp {
    Pwd {
        cwd: Option<String>,
    },
    PathInfo {
        path: String,
        cwd: Option<String>,
    },
    Stat {
        path: String,
        cwd: Option<String>,
    },
    ListDir {
        path: Option<String>,
        cwd: Option<String>,
        #[serde(default)]
        include_hidden: bool,
        #[serde(default = "default_max_entries")]
        max_entries: usize,
    },
    FindFiles {
        path: Option<String>,
        cwd: Option<String>,
        pattern: Option<String>,
        #[serde(default)]
        extensions: Vec<String>,
        #[serde(default)]
        include_hidden: bool,
        #[serde(default = "default_true")]
        respect_gitignore: bool,
        max_depth: Option<usize>,
        #[serde(default = "default_max_results")]
        max_results: usize,
        /// Optional filter: `"file"` or `"dir"`.
        file_type: Option<String>,
    },
    SearchText {
        path: Option<String>,
        cwd: Option<String>,
        pattern: Option<String>,
        #[serde(default)]
        patterns: Vec<String>,
        #[serde(default)]
        fixed_strings: bool,
        #[serde(default)]
        case_insensitive: bool,
        #[serde(default = "default_true")]
        respect_gitignore: bool,
        #[serde(default)]
        include_hidden: bool,
        #[serde(default)]
        count_only: bool,
        #[serde(default)]
        files_only: bool,
        #[serde(default = "default_max_matches")]
        max_matches: usize,
        #[serde(default)]
        extensions: Vec<String>,
        /// Optional surrounding context lines (0..=10) returned before/after each match
        /// so agents can inspect matching code without a second `read_file` round-trip.
        #[serde(default)]
        context_lines: usize,
    },
    ReadFile {
        path: String,
        cwd: Option<String>,
        start_line: Option<usize>,
        end_line: Option<usize>,
        #[serde(default)]
        line_numbers: bool,
    },
    CountLines {
        path: Option<String>,
        cwd: Option<String>,
        #[serde(default)]
        extensions: Vec<String>,
        #[serde(default = "default_true")]
        respect_gitignore: bool,
        #[serde(default)]
        include_hidden: bool,
        /// If set, return the top N files sorted descending by line count.
        top_n: Option<usize>,
    },
    LogQuery {
        path: Option<String>,
        cwd: Option<String>,
        pattern: Option<String>,
        #[serde(default)]
        fixed_strings: bool,
        #[serde(default)]
        case_insensitive: bool,
        /// Extract frequency counts of a single `key=value` token (e.g. `"ip"`).
        extract_field: Option<String>,
        /// Extract frequency counts of multiple `key=value` tokens in ONE shared scan
        /// (e.g. `["ip", "path"]`), capped at 8 fields.
        #[serde(default)]
        extract_fields: Vec<String>,
        /// Optional regex with capture group 1 for custom token extraction.
        extract_regex: Option<String>,
        #[serde(default = "default_top_k")]
        top_k: usize,
        #[serde(default = "default_max_samples")]
        max_samples: usize,
        #[serde(default)]
        extensions: Vec<String>,
    },
    TextTransform {
        path: String,
        cwd: Option<String>,
        /// `"head"`, `"tail"`, `"sort"`, `"uniq_count"`, `"filter"`
        transform: String,
        limit: Option<usize>,
        pattern: Option<String>,
        #[serde(default)]
        reverse: bool,
    },
    RepoInspect {
        cwd: Option<String>,
    },
    /// Compound repository overview: returns git branch/HEAD + file/byte totals +
    /// extension breakdown + top-N largest files by line count in a single pass.
    RepoOverview {
        path: Option<String>,
        cwd: Option<String>,
        #[serde(default)]
        extensions: Vec<String>,
        #[serde(default = "default_true")]
        respect_gitignore: bool,
        #[serde(default)]
        include_hidden: bool,
        #[serde(default = "default_overview_top_n")]
        top_n: usize,
    },
}

fn default_overview_top_n() -> usize {
    5
}

fn default_true() -> bool {
    true
}
fn default_max_entries() -> usize {
    500
}
fn default_max_results() -> usize {
    5000
}
fn default_max_matches() -> usize {
    500
}
fn default_top_k() -> usize {
    10
}
fn default_max_samples() -> usize {
    5
}

impl NativeOp {
    pub fn capabilities(&self) -> NativeOpCapabilities {
        let (name, cacheable) = match self {
            Self::Pwd { .. } => ("pwd", false),
            Self::PathInfo { .. } => ("path_info", false),
            Self::Stat { .. } => ("stat", true),
            Self::ListDir { .. } => ("list_dir", true),
            Self::FindFiles { .. } => ("find_files", true),
            Self::SearchText { .. } => ("search_text", true),
            Self::ReadFile { .. } => ("read_file", true),
            Self::CountLines { .. } => ("count_lines", true),
            Self::LogQuery { .. } => ("log_query", true),
            Self::TextTransform { .. } => ("text_transform", true),
            Self::RepoInspect { .. } => ("repo_inspect", true),
            Self::RepoOverview { .. } => ("repo_overview", true),
        };
        NativeOpCapabilities {
            name,
            read_only: true,
            cacheable,
            workspace_scoped: true,
            respects_cancellation: true,
            respects_deadline: true,
            bounded_output: true,
        }
    }
}

/// Execution options for a native operation.
#[derive(Debug, Clone)]
pub struct NativeExecOptions {
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub fresh: bool,
    pub consistency: CacheConsistencyMode,
    pub config_digest: String,
}

impl Default for NativeExecOptions {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_NATIVE_TIMEOUT_MS,
            max_output_bytes: DEFAULT_NATIVE_MAX_OUTPUT_BYTES,
            fresh: false,
            consistency: CacheConsistencyMode::from_env(),
            config_digest: String::new(),
        }
    }
}

/// Structured execution evidence returned by [`execute_native_op`].
#[derive(Debug, Clone, Serialize)]
pub struct NativeOpReceipt {
    pub ok: bool,
    pub op: &'static str,
    pub decision: PlanDecision,
    pub elapsed_us: u64,
    pub files_scanned: usize,
    pub bytes_read: u64,
    pub truncated: bool,
    pub exit_code: i32,
    pub data: Value,
}

#[derive(Serialize, Deserialize)]
struct CachedNativePayload {
    files_scanned: usize,
    bytes_read: u64,
    truncated: bool,
    exit_code: i32,
    data: Value,
}

/// Execute a validated native operation inside authorized workspace boundaries,
/// leveraging [`AdaptiveCache`] for eligible read-only queries.
pub fn execute_native_op(
    op: &NativeOp,
    guard: &WorkspaceGuard,
    cache: Option<&AdaptiveCache>,
    opts: &NativeExecOptions,
    cancellation: &CancellationToken,
) -> Result<NativeOpReceipt, CliError> {
    let started = Instant::now();
    let deadline = started + Duration::from_millis(opts.timeout_ms.clamp(1, 300_000));
    let max_output = opts.max_output_bytes.clamp(1, HARD_NATIVE_MAX_OUTPUT_BYTES);
    let caps = op.capabilities();

    check_control(cancellation, deadline)?;

    let (target_path, workspace_root, single_file_check, extra_deps, strictly_backed_hint) =
        resolve_op_target(op, guard)?;

    let effective_consistency = if opts.fresh {
        CacheConsistencyMode::Bypass
    } else {
        opts.consistency
    };

    let can_cache = caps.cacheable && cache.is_some();
    if can_cache && let Some(cache) = cache {
        let params_digest = format!(
            "{op:?}|max_out={max_output}|target={}",
            target_path.display()
        );
        let key = CacheKey::new(
            workspace_root.clone(),
            caps.name,
            &params_digest,
            &opts.config_digest,
        );
        let (bytes, cache_status, guarantee) = cache.get_or_compute_controlled::<_, CliError>(
            key,
            effective_consistency,
            single_file_check.as_deref(),
            &extra_deps,
            strictly_backed_hint,
            cancellation,
            deadline,
            || {
                let (payload, discovered_deps) = run_op_uncached(
                    op,
                    &target_path,
                    &workspace_root,
                    max_output,
                    deadline,
                    cancellation,
                    Some(cache),
                    effective_consistency,
                    &opts.config_digest,
                )?;
                let encoded = serde_json::to_vec(&payload).map_err(|err| {
                    CliError::new(
                        ErrorCategory::IoError,
                        format!("failed to serialize native op cache payload: {err}"),
                    )
                })?;
                Ok((encoded, discovered_deps))
            },
        )?;
        let payload: CachedNativePayload = serde_json::from_slice(&bytes).map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("corrupt native op cache payload: {err}"),
            )
        })?;
        let decision = plan_native_decision(true, cache_status, guarantee);
        return Ok(NativeOpReceipt {
            ok: payload.exit_code == 0,
            op: caps.name,
            decision,
            elapsed_us: started.elapsed().as_micros().min(u64::MAX as u128) as u64,
            files_scanned: payload.files_scanned,
            bytes_read: payload.bytes_read,
            truncated: payload.truncated,
            exit_code: payload.exit_code,
            data: payload.data,
        });
    }

    let (payload, _) = run_op_uncached(
        op,
        &target_path,
        &workspace_root,
        max_output,
        deadline,
        cancellation,
        None,
        CacheConsistencyMode::Bypass,
        &opts.config_digest,
    )?;
    let decision = plan_native_decision(
        caps.cacheable,
        if effective_consistency == CacheConsistencyMode::Bypass {
            CacheStatus::Bypassed
        } else {
            CacheStatus::Disabled
        },
        CacheGuarantee::UncachedFresh,
    );
    Ok(NativeOpReceipt {
        ok: payload.exit_code == 0,
        op: caps.name,
        decision,
        elapsed_us: started.elapsed().as_micros().min(u64::MAX as u128) as u64,
        files_scanned: payload.files_scanned,
        bytes_read: payload.bytes_read,
        truncated: payload.truncated,
        exit_code: payload.exit_code,
        data: payload.data,
    })
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        CliError::new(ErrorCategory::IoError, message)
    }
}

fn collect_ancestor_ignore_deps(target: &Path, workspace_root: &Path) -> Vec<PathBuf> {
    let mut deps = Vec::new();
    let mut cur = if target.is_dir() {
        Some(target)
    } else {
        target.parent()
    };
    while let Some(dir) = cur {
        for name in [".gitignore", ".ignore"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                deps.push(candidate);
            }
        }
        let exclude = dir.join(".git").join("info").join("exclude");
        if exclude.is_file() {
            deps.push(exclude);
        }
        if dir == workspace_root {
            break;
        }
        cur = dir.parent();
    }
    deps
}

#[allow(clippy::type_complexity)]
fn resolve_op_target(
    op: &NativeOp,
    guard: &WorkspaceGuard,
) -> Result<(PathBuf, PathBuf, Option<PathBuf>, Vec<PathBuf>, bool), CliError> {
    match op {
        NativeOp::Pwd { cwd } => {
            let (p, ws) = guard.authorize_path(cwd.as_deref().map(Path::new), None)?;
            Ok((p, ws, None, Vec::new(), false))
        }
        NativeOp::PathInfo { path, cwd } => {
            let (p, ws) =
                guard.authorize_path(cwd.as_deref().map(Path::new), Some(Path::new(path)))?;
            Ok((p, ws, None, Vec::new(), false))
        }
        NativeOp::Stat { path, cwd }
        | NativeOp::ReadFile { path, cwd, .. }
        | NativeOp::TextTransform { path, cwd, .. } => {
            let (p, ws) =
                guard.authorize_path(cwd.as_deref().map(Path::new), Some(Path::new(path)))?;
            let single = p.is_file().then(|| p.clone());
            Ok((p, ws, single, Vec::new(), true))
        }
        NativeOp::ListDir { path, cwd, .. } => {
            let (p, ws) = guard.authorize_path(
                cwd.as_deref().map(Path::new),
                path.as_deref().map(Path::new),
            )?;
            // Tracking target directory's OS FileStamp gives immediate zero-sleep
            // strict validation on create/delete/rename inside that directory.
            Ok((p.clone(), ws, Some(p), Vec::new(), true))
        }
        NativeOp::FindFiles { path, cwd, .. }
        | NativeOp::SearchText { path, cwd, .. }
        | NativeOp::CountLines { path, cwd, .. }
        | NativeOp::LogQuery { path, cwd, .. }
        | NativeOp::RepoOverview { path, cwd, .. } => {
            let (p, ws) = guard.authorize_path(
                cwd.as_deref().map(Path::new),
                path.as_deref().map(Path::new),
            )?;
            let is_file = p.is_file();
            let single = is_file.then(|| p.clone());
            let deps = collect_ancestor_ignore_deps(&p, &ws);
            Ok((p, ws, single, deps, is_file))
        }
        NativeOp::RepoInspect { cwd } => {
            let (p, ws) = guard.authorize_path(cwd.as_deref().map(Path::new), None)?;
            let mut deps = Vec::new();
            if let Some(git_dir) = find_git_dir(&p, &ws) {
                let head_path = git_dir.join("HEAD");
                if let Ok(head_raw) = read_bounded_git_file(&head_path, &ws, MAX_GIT_META_BYTES)
                    && let Some(ref_name) = head_raw.trim().strip_prefix("ref:")
                {
                    let ref_rel = ref_name.trim();
                    if validate_git_ref_name(ref_rel).is_ok() {
                        deps.push(git_dir.join(ref_rel));
                        if let Some(common) = resolve_git_commondir(&git_dir, &ws) {
                            deps.push(common.join(ref_rel));
                            deps.push(common.join("packed-refs"));
                        }
                    }
                }
                deps.push(head_path);
                deps.push(git_dir.join("packed-refs"));
                let commondir = git_dir.join("commondir");
                if commondir.is_file() {
                    deps.push(commondir);
                }
            }
            Ok((p, ws, None, deps, true))
        }
    }
}

fn check_control(cancellation: &CancellationToken, deadline: Instant) -> Result<(), CliError> {
    if cancellation.is_cancelled() {
        return Err(CliError::new(
            ErrorCategory::IoError,
            "native operation cancelled",
        ));
    }
    if Instant::now() >= deadline {
        return Err(CliError::new(
            ErrorCategory::IoError,
            "native operation deadline elapsed",
        ));
    }
    Ok(())
}

fn strip_verbatim(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}

fn rel_display(path: &Path, base: &Path) -> String {
    let rel = path.strip_prefix(base).unwrap_or(path);
    let s = rel.to_string_lossy();
    #[cfg(windows)]
    {
        s.replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}

fn is_probably_binary(bytes: &[u8]) -> bool {
    let probe_len = bytes.len().min(8192);
    memchr(0, &bytes[..probe_len]).is_some()
}

fn has_matching_ext(path: &Path, extensions: &[String]) -> bool {
    if extensions.is_empty() {
        return true;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    extensions
        .iter()
        .any(|wanted| wanted.trim_start_matches('.').eq_ignore_ascii_case(ext))
}

fn read_bounded_file(path: &Path) -> Result<Vec<u8>, CliError> {
    let meta = fs::metadata(path).map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to stat {}: {err}", path.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(CliError::new(
            ErrorCategory::InvalidRequest,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.len() > MAX_NATIVE_FILE_BYTES {
        return Err(CliError::new(
            ErrorCategory::InvalidRequest,
            format!(
                "file {} ({} bytes) exceeds native read limit ({MAX_NATIVE_FILE_BYTES} bytes)",
                path.display(),
                meta.len()
            ),
        ));
    }
    let file = open_sequential(path).map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to open {}: {err}", path.display()),
        )
    })?;
    // Strictly cap reads even if the file grows concurrently after stat().
    let mut buf = Vec::with_capacity((meta.len() as usize).min(256 * 1024));
    file.take(MAX_NATIVE_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to read {}: {err}", path.display()),
            )
        })?;
    if (buf.len() as u64) > MAX_NATIVE_FILE_BYTES {
        return Err(CliError::new(
            ErrorCategory::InvalidRequest,
            format!(
                "file {} grew past native read limit ({MAX_NATIVE_FILE_BYTES} bytes) during read",
                path.display()
            ),
        ));
    }
    Ok(buf)
}

#[allow(clippy::too_many_arguments)]
fn run_op_uncached(
    op: &NativeOp,
    target: &Path,
    workspace_root: &Path,
    max_output: usize,
    deadline: Instant,
    cancellation: &CancellationToken,
    cache: Option<&AdaptiveCache>,
    consistency: CacheConsistencyMode,
    config_digest: &str,
) -> Result<(CachedNativePayload, Vec<PathBuf>), CliError> {
    match op {
        NativeOp::Pwd { .. } => Ok((
            CachedNativePayload {
                files_scanned: 0,
                bytes_read: 0,
                truncated: false,
                exit_code: 0,
                data: json!({
                    "cwd": strip_verbatim(target),
                    "workspace_root": strip_verbatim(workspace_root),
                }),
            },
            Vec::new(),
        )),
        NativeOp::PathInfo { .. } => {
            let meta = fs::metadata(target).ok();
            Ok((
                CachedNativePayload {
                    files_scanned: 1,
                    bytes_read: 0,
                    truncated: false,
                    exit_code: 0,
                    data: json!({
                        "path": strip_verbatim(target),
                        "relative": rel_display(target, workspace_root),
                        "basename": target.file_name().and_then(|n| n.to_str()),
                        "dirname": target.parent().map(strip_verbatim),
                        "extension": target.extension().and_then(|e| e.to_str()),
                        "exists": meta.is_some(),
                        "is_file": meta.as_ref().is_some_and(|m| m.is_file()),
                        "is_dir": meta.as_ref().is_some_and(|m| m.is_dir()),
                    }),
                },
                Vec::new(),
            ))
        }
        NativeOp::Stat { .. } => {
            let meta = fs::metadata(target).map_err(|err| {
                CliError::new(
                    ErrorCategory::IoError,
                    format!("failed to stat {}: {err}", target.display()),
                )
            })?;
            let modified_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64);
            let mut sample_binary = None;
            let mut bytes_read = 0u64;
            if meta.is_file()
                && let Ok(mut f) = open_sequential(target)
            {
                let mut sample = [0u8; 4096];
                if let Ok(n) = f.read(&mut sample) {
                    bytes_read = n as u64;
                    sample_binary = Some(is_probably_binary(&sample[..n]));
                }
            }
            Ok((
                CachedNativePayload {
                    files_scanned: 1,
                    bytes_read,
                    truncated: false,
                    exit_code: 0,
                    data: json!({
                        "path": strip_verbatim(target),
                        "relative": rel_display(target, workspace_root),
                        "kind": if meta.is_dir() { "dir" } else if meta.is_file() { "file" } else { "other" },
                        "size_bytes": meta.len(),
                        "readonly": meta.permissions().readonly(),
                        "modified_epoch_ms": modified_ms,
                        "is_binary": sample_binary,
                    }),
                },
                Vec::new(),
            ))
        }
        NativeOp::ListDir {
            include_hidden,
            max_entries,
            ..
        } => {
            let mut entries = Vec::new();
            let rd = fs::read_dir(target).map_err(|err| {
                CliError::new(
                    ErrorCategory::IoError,
                    format!("failed to read directory {}: {err}", target.display()),
                )
            })?;
            let limit = (*max_entries).clamp(1, 10_000);
            let mut total = 0usize;
            for item in rd {
                check_control(cancellation, deadline)?;
                let Ok(entry) = item else { continue };
                let name = entry.file_name().to_string_lossy().into_owned();
                if !include_hidden && name.starts_with('.') {
                    continue;
                }
                let path = entry.path();
                if !WorkspaceGuard::entry_within_root(&path, workspace_root) {
                    continue;
                }
                total += 1;
                if entries.len() < MAX_COLLECTED_PATHS {
                    let meta = entry.metadata().ok();
                    let kind = match &meta {
                        Some(m) if m.is_dir() => "dir",
                        Some(m) if m.is_file() => "file",
                        _ => "other",
                    };
                    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                    entries.push((name, kind, size));
                }
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let truncated = total > limit;
            entries.truncate(limit);
            let formatted: Vec<Value> = entries
                .into_iter()
                .map(|(name, kind, size)| json!({ "name": name, "kind": kind, "size": size }))
                .collect();
            Ok((
                CachedNativePayload {
                    files_scanned: total,
                    bytes_read: 0,
                    truncated,
                    exit_code: 0,
                    data: json!({
                        "dir": strip_verbatim(target),
                        "total_entries": total,
                        "entries": formatted,
                    }),
                },
                Vec::new(),
            ))
        }
        NativeOp::FindFiles {
            pattern,
            extensions,
            include_hidden,
            respect_gitignore,
            max_depth,
            max_results,
            file_type,
            ..
        } => run_find_files(
            target,
            workspace_root,
            pattern.as_deref(),
            extensions,
            *include_hidden,
            *respect_gitignore,
            *max_depth,
            (*max_results).clamp(1, 50_000),
            file_type.as_deref(),
            deadline,
            cancellation,
        ),
        NativeOp::SearchText {
            pattern,
            patterns,
            fixed_strings,
            case_insensitive,
            respect_gitignore,
            include_hidden,
            count_only,
            files_only,
            max_matches,
            extensions,
            context_lines,
            ..
        } => run_search_text(
            target,
            workspace_root,
            pattern.as_deref(),
            patterns,
            *fixed_strings,
            *case_insensitive,
            *respect_gitignore,
            *include_hidden,
            *count_only,
            *files_only,
            (*max_matches).clamp(1, 10_000),
            extensions,
            (*context_lines).min(10),
            max_output,
            deadline,
            cancellation,
            cache,
            consistency,
            config_digest,
        ),
        NativeOp::ReadFile {
            start_line,
            end_line,
            line_numbers,
            ..
        } => run_read_file(
            target,
            workspace_root,
            *start_line,
            *end_line,
            *line_numbers,
            max_output,
        )
        .map(|p| (p, Vec::new())),
        NativeOp::CountLines {
            extensions,
            respect_gitignore,
            include_hidden,
            top_n,
            ..
        } => run_count_lines(
            target,
            workspace_root,
            extensions,
            *respect_gitignore,
            *include_hidden,
            *top_n,
            consistency,
            deadline,
            cancellation,
        ),
        NativeOp::LogQuery {
            pattern,
            fixed_strings,
            case_insensitive,
            extract_field,
            extract_fields,
            extract_regex,
            top_k,
            max_samples,
            extensions,
            ..
        } => run_log_query(
            target,
            workspace_root,
            pattern.as_deref(),
            *fixed_strings,
            *case_insensitive,
            extract_field.as_deref(),
            extract_fields,
            extract_regex.as_deref(),
            (*top_k).clamp(1, 100),
            (*max_samples).clamp(0, 200),
            extensions,
            deadline,
            cancellation,
        )
        .map(|p| (p, Vec::new())),
        NativeOp::TextTransform {
            transform,
            limit,
            pattern,
            reverse,
            ..
        } => run_text_transform(
            target,
            transform,
            *limit,
            pattern.as_deref(),
            *reverse,
            max_output,
        )
        .map(|p| (p, Vec::new())),
        NativeOp::RepoInspect { .. } => {
            run_repo_inspect(target, workspace_root).map(|p| (p, Vec::new()))
        }
        NativeOp::RepoOverview {
            extensions,
            respect_gitignore,
            include_hidden,
            top_n,
            ..
        } => run_repo_overview(
            target,
            workspace_root,
            extensions,
            *respect_gitignore,
            *include_hidden,
            (*top_n).clamp(1, 50),
            consistency,
            deadline,
            cancellation,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_find_files(
    target: &Path,
    workspace_root: &Path,
    pattern: Option<&str>,
    extensions: &[String],
    include_hidden: bool,
    respect_gitignore: bool,
    max_depth: Option<usize>,
    max_results: usize,
    file_type: Option<&str>,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<(CachedNativePayload, Vec<PathBuf>), CliError> {
    let want_files = file_type.is_none_or(|t| t == "file" || t == "f");
    let want_dirs = file_type.is_some_and(|t| t == "dir" || t == "d");
    run_find_files_flushed(
        target,
        workspace_root,
        pattern,
        extensions,
        include_hidden,
        respect_gitignore,
        max_depth,
        max_results,
        want_files,
        want_dirs,
        deadline,
        cancellation,
    )
}

struct VecFlusher<T> {
    local: Vec<T>,
    shared: Arc<Mutex<Vec<T>>>,
}

impl<T> Drop for VecFlusher<T> {
    fn drop(&mut self) {
        if !self.local.is_empty()
            && let Ok(mut guard) = self.shared.lock()
        {
            guard.append(&mut self.local);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_find_files_flushed(
    target: &Path,
    workspace_root: &Path,
    pattern: Option<&str>,
    extensions: &[String],
    include_hidden: bool,
    respect_gitignore: bool,
    max_depth: Option<usize>,
    max_results: usize,
    want_files: bool,
    want_dirs: bool,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<(CachedNativePayload, Vec<PathBuf>), CliError> {
    let re = match pattern {
        Some(p) if !p.is_empty() => Some(
            RegexBuilder::new(p)
                .case_insensitive(cfg!(windows))
                .size_limit(MAX_REGEX_BYTES)
                .dfa_size_limit(MAX_REGEX_BYTES)
                .build()
                .map_err(|err| {
                    CliError::new(
                        ErrorCategory::InvalidRequest,
                        format!("invalid find_files regex `{p}`: {err}"),
                    )
                })?,
        ),
        _ => None,
    };

    let mut builder = WalkBuilder::new(target);
    builder
        .hidden(!include_hidden)
        .git_ignore(respect_gitignore)
        .git_global(respect_gitignore)
        .git_exclude(respect_gitignore)
        .ignore(respect_gitignore)
        .parents(respect_gitignore)
        .max_depth(max_depth)
        .threads(optimal_walk_threads());

    let results: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let ignore_deps: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let scanned = Arc::new(AtomicUsize::new(0));
    let collected = Arc::new(AtomicUsize::new(0));
    let capped = Arc::new(AtomicBool::new(false));
    let aborted = Arc::new(AtomicBool::new(false));
    let root_arc = Arc::new(workspace_root.to_path_buf());
    let target_arc = Arc::new(target.to_path_buf());
    let exts_arc = Arc::new(extensions.to_vec());
    let re_arc = Arc::new(re);
    let cancel = cancellation.clone();

    builder.build_parallel().run(|| {
        let mut flusher = VecFlusher {
            local: Vec::with_capacity(64),
            shared: Arc::clone(&results),
        };
        let mut dep_flusher = VecFlusher {
            local: Vec::new(),
            shared: Arc::clone(&ignore_deps),
        };
        let scanned = Arc::clone(&scanned);
        let collected = Arc::clone(&collected);
        let capped = Arc::clone(&capped);
        let aborted = Arc::clone(&aborted);
        let root_arc = Arc::clone(&root_arc);
        let target_arc = Arc::clone(&target_arc);
        let exts_arc = Arc::clone(&exts_arc);
        let re_arc = Arc::clone(&re_arc);
        let cancel = cancel.clone();

        Box::new(move |entry| {
            if cancel.is_cancelled() || Instant::now() >= deadline {
                aborted.store(true, Ordering::Relaxed);
                return ignore::WalkState::Quit;
            }
            let Ok(dent) = entry else {
                return ignore::WalkState::Continue;
            };
            if dent.depth() == 0 {
                return ignore::WalkState::Continue;
            }
            let path = dent.path();
            if !WorkspaceGuard::dir_entry_within_root(&dent, &root_arc) {
                return ignore::WalkState::Skip;
            }
            let ft = dent.file_type();
            let is_dir = ft.is_some_and(|t| t.is_dir());
            let is_file = ft.is_some_and(|t| t.is_file());
            scanned.fetch_add(1, Ordering::Relaxed);

            if is_dir && respect_gitignore {
                let nested_gi = path.join(".gitignore");
                if nested_gi.is_file() && dep_flusher.local.len() < 32 {
                    dep_flusher.local.push(nested_gi);
                }
            }

            if (is_file && !want_files) || (is_dir && !want_dirs) || (!is_file && !is_dir) {
                return ignore::WalkState::Continue;
            }
            if is_file && !has_matching_ext(path, &exts_arc) {
                return ignore::WalkState::Continue;
            }
            let rel = rel_display(path, &target_arc);
            if let Some(regex) = re_arc.as_ref()
                && !regex.is_match(&rel)
            {
                return ignore::WalkState::Continue;
            }
            let prev = collected.fetch_add(1, Ordering::Relaxed);
            if prev < MAX_COLLECTED_PATHS {
                flusher.local.push(rel);
            } else {
                capped.store(true, Ordering::Relaxed);
            }
            ignore::WalkState::Continue
        })
    });

    if aborted.load(Ordering::Relaxed) {
        check_control(cancellation, deadline)?;
    }

    let mut files = results
        .lock()
        .map_err(|_| CliError::new(ErrorCategory::IoError, "find_files mutex poisoned"))?
        .clone();
    files.sort();
    let total_matched = collected.load(Ordering::Relaxed);
    let truncated = total_matched > max_results || capped.load(Ordering::Relaxed);
    files.truncate(max_results);

    let extra_deps = ignore_deps
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();

    Ok((
        CachedNativePayload {
            files_scanned: scanned.load(Ordering::Relaxed),
            bytes_read: 0,
            truncated,
            exit_code: 0,
            data: json!({
                "root": strip_verbatim(target),
                "total_matched": total_matched,
                "files": files,
            }),
        },
        extra_deps,
    ))
}

enum SearchMatcher {
    MultiLiteral(aho_corasick::AhoCorasick),
    SingleRegex(regex::bytes::Regex),
}

#[derive(Clone)]
struct MatchHit {
    file: String,
    line_number: usize,
    line: String,
    before: Vec<String>,
    after: Vec<String>,
}

fn extract_context_lines(
    raw: &[u8],
    line_start: usize,
    line_end_raw: usize,
    context_lines: usize,
) -> (Vec<String>, Vec<String>) {
    if context_lines == 0 {
        return (Vec::new(), Vec::new());
    }
    let clip_slice = |slice: &[u8]| -> String {
        let trimmed = slice.strip_suffix(b"\r").unwrap_or(slice);
        let s = String::from_utf8_lossy(trimmed);
        if s.len() > 400 {
            let end = s.floor_char_boundary(400);
            format!("{}...", &s[..end])
        } else {
            s.into_owned()
        }
    };

    let mut before = Vec::with_capacity(context_lines);
    let mut cur_end = line_start;
    for _ in 0..context_lines {
        if cur_end == 0 {
            break;
        }
        let prev_nl = cur_end - 1;
        let prev_start = memrchr(b'\n', &raw[..prev_nl]).map_or(0, |i| i + 1);
        before.push(clip_slice(&raw[prev_start..prev_nl]));
        cur_end = prev_start;
    }
    before.reverse();

    let mut after = Vec::with_capacity(context_lines);
    let mut cur_start = (line_end_raw + 1).min(raw.len());
    for _ in 0..context_lines {
        if cur_start >= raw.len() {
            break;
        }
        let next_end = memchr(b'\n', &raw[cur_start..]).map_or(raw.len(), |i| cur_start + i);
        after.push(clip_slice(&raw[cur_start..next_end]));
        cur_start = (next_end + 1).min(raw.len());
    }
    (before, after)
}

#[allow(clippy::too_many_arguments)]
fn scan_raw_bytes_for_matches(
    raw: &[u8],
    rel: &str,
    matcher: &SearchMatcher,
    count_only: bool,
    files_only: bool,
    max_matches: usize,
    context_lines: usize,
    global_hits_collected: &AtomicUsize,
    local_hits: &mut Vec<MatchHit>,
    local_files: &mut Vec<(String, usize)>,
    local_pat_counts: &mut [usize],
) {
    match matcher {
        SearchMatcher::MultiLiteral(ac) => {
            let Some(first) = ac.find(raw) else {
                return;
            };
            if is_probably_binary(raw) {
                return;
            }
            let mut matched_in_file = 0usize;
            let mut line_num = 1usize;
            let mut prev_line_start = 0usize;
            let mut pos = first.start();
            let mut last_counted_line_start = usize::MAX;
            let hit_budget = max_matches.saturating_mul(2);

            while pos < raw.len() {
                let line_start = memrchr(b'\n', &raw[..pos]).map_or(0, |idx| idx + 1);
                let line_end_raw = memchr(b'\n', &raw[pos..]).map_or(raw.len(), |idx| pos + idx);
                let line_end = if line_end_raw > line_start && raw[line_end_raw - 1] == b'\r' {
                    line_end_raw - 1
                } else {
                    line_end_raw
                };

                if line_start != last_counted_line_start {
                    line_num += memchr_iter(b'\n', &raw[prev_line_start..line_start]).count();
                    prev_line_start = line_start;
                    last_counted_line_start = line_start;

                    let line_bytes = &raw[line_start..line_end];
                    let mut seen_pats = [false; MAX_SEARCH_PATTERNS];
                    for mat in ac.find_overlapping_iter(line_bytes) {
                        let pid = mat.pattern().as_usize();
                        if pid < seen_pats.len() && pid < local_pat_counts.len() && !seen_pats[pid]
                        {
                            seen_pats[pid] = true;
                            local_pat_counts[pid] += 1;
                        }
                    }

                    matched_in_file += 1;
                    if !count_only
                        && !files_only
                        && local_hits.len() < max_matches
                        && global_hits_collected.load(Ordering::Relaxed) < hit_budget
                    {
                        global_hits_collected.fetch_add(1, Ordering::Relaxed);
                        let line_str = String::from_utf8_lossy(line_bytes);
                        let clipped = if line_str.len() > 500 {
                            let end = line_str.floor_char_boundary(500);
                            format!("{}...", &line_str[..end])
                        } else {
                            line_str.into_owned()
                        };
                        let (before, after) =
                            extract_context_lines(raw, line_start, line_end_raw, context_lines);
                        local_hits.push(MatchHit {
                            file: rel.to_owned(),
                            line_number: line_num,
                            line: clipped,
                            before,
                            after,
                        });
                    }
                }

                let next_start = (line_end_raw + 1).min(raw.len());
                if next_start >= raw.len() {
                    break;
                }
                match ac.find(&raw[next_start..]) {
                    Some(m) => pos = next_start + m.start(),
                    None => break,
                }
            }

            if matched_in_file > 0 {
                local_files.push((rel.to_owned(), matched_in_file));
            }
        }
        SearchMatcher::SingleRegex(re) => {
            let Some(first) = re.find(raw) else {
                return;
            };
            if is_probably_binary(raw) {
                return;
            }
            let mut matched_in_file = 0usize;
            let mut line_num = 1usize;
            let mut prev_line_start = 0usize;
            let mut pos = first.start();
            let hit_budget = max_matches.saturating_mul(2);

            while pos < raw.len() {
                let line_start = memrchr(b'\n', &raw[..pos]).map_or(0, |idx| idx + 1);
                let line_end_raw = memchr(b'\n', &raw[pos..]).map_or(raw.len(), |idx| pos + idx);
                let line_end = if line_end_raw > line_start && raw[line_end_raw - 1] == b'\r' {
                    line_end_raw - 1
                } else {
                    line_end_raw
                };
                line_num += memchr_iter(b'\n', &raw[prev_line_start..line_start]).count();
                prev_line_start = line_start;

                let line_bytes = &raw[line_start..line_end];
                if re.is_match(line_bytes) {
                    matched_in_file += 1;
                    local_pat_counts[0] += 1;
                    if !count_only
                        && !files_only
                        && local_hits.len() < max_matches
                        && global_hits_collected.load(Ordering::Relaxed) < hit_budget
                    {
                        global_hits_collected.fetch_add(1, Ordering::Relaxed);
                        let line_str = String::from_utf8_lossy(line_bytes);
                        let clipped = if line_str.len() > 500 {
                            let end = line_str.floor_char_boundary(500);
                            format!("{}...", &line_str[..end])
                        } else {
                            line_str.into_owned()
                        };
                        let (before, after) =
                            extract_context_lines(raw, line_start, line_end_raw, context_lines);
                        local_hits.push(MatchHit {
                            file: rel.to_owned(),
                            line_number: line_num,
                            line: clipped,
                            before,
                            after,
                        });
                    }
                }

                let next_start = (line_end_raw + 1).min(raw.len());
                if next_start >= raw.len() {
                    break;
                }
                match re.find(&raw[next_start..]) {
                    Some(m) => pos = next_start + m.start(),
                    None => break,
                }
            }

            if matched_in_file > 0 {
                local_files.push((rel.to_owned(), matched_in_file));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_search_text(
    target: &Path,
    workspace_root: &Path,
    pattern: Option<&str>,
    patterns: &[String],
    fixed_strings: bool,
    case_insensitive: bool,
    respect_gitignore: bool,
    include_hidden: bool,
    count_only: bool,
    files_only: bool,
    max_matches: usize,
    extensions: &[String],
    context_lines: usize,
    max_output: usize,
    deadline: Instant,
    cancellation: &CancellationToken,
    cache: Option<&AdaptiveCache>,
    consistency: CacheConsistencyMode,
    config_digest: &str,
) -> Result<(CachedNativePayload, Vec<PathBuf>), CliError> {
    let mut all_pats: Vec<String> = Vec::new();
    if let Some(p) = pattern
        && !p.is_empty()
    {
        all_pats.push(p.to_owned());
    }
    for p in patterns {
        if !p.is_empty() {
            all_pats.push(p.clone());
        }
    }
    if all_pats.is_empty() {
        return Err(CliError::new(
            ErrorCategory::InvalidRequest,
            "`search_text` requires a non-empty `pattern` or `patterns` array",
        ));
    }
    if all_pats.len() > MAX_SEARCH_PATTERNS {
        return Err(CliError::new(
            ErrorCategory::InvalidRequest,
            format!(
                "`search_text` accepts at most {MAX_SEARCH_PATTERNS} patterns (got {})",
                all_pats.len()
            ),
        ));
    }

    let is_literal = fixed_strings || all_pats.len() > 1;
    let matcher = if is_literal {
        let ac = AhoCorasickBuilder::new()
            .ascii_case_insensitive(case_insensitive)
            .match_kind(MatchKind::Standard)
            .build(&all_pats)
            .map_err(|err| {
                CliError::new(
                    ErrorCategory::InvalidRequest,
                    format!("failed to compile literal search patterns: {err}"),
                )
            })?;
        Arc::new(SearchMatcher::MultiLiteral(ac))
    } else {
        let re = BytesRegexBuilder::new(&all_pats[0])
            .case_insensitive(case_insensitive)
            .size_limit(MAX_REGEX_BYTES)
            .dfa_size_limit(MAX_REGEX_BYTES)
            .build()
            .map_err(|err| {
                CliError::new(
                    ErrorCategory::InvalidRequest,
                    format!("invalid search regex `{}`: {err}", all_pats[0]),
                )
            })?;
        Arc::new(SearchMatcher::SingleRegex(re))
    };

    let pattern_trigram_masks: Option<Vec<u64>> =
        if is_literal && all_pats.iter().all(|p| p.len() >= 3) {
            Some(
                all_pats
                    .iter()
                    .map(|p| compute_trigram_mask(p.as_bytes()))
                    .collect(),
            )
        } else {
            None
        };

    let files_scanned = Arc::new(AtomicUsize::new(0));
    let bytes_read = Arc::new(AtomicUsize::new(0));
    let global_hits_collected = Arc::new(AtomicUsize::new(0));
    let aborted = Arc::new(AtomicBool::new(false));
    let hits: Arc<Mutex<Vec<MatchHit>>> = Arc::new(Mutex::new(Vec::new()));
    let file_counts: Arc<Mutex<Vec<(String, usize)>>> = Arc::new(Mutex::new(Vec::new()));
    let pattern_counts: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(vec![0usize; all_pats.len()]));
    let discovered_ignore_deps: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));

    let snap_key = if target.is_dir() && cache.is_some() {
        Some(SearchSnapshotKey::new(
            workspace_root.to_path_buf(),
            target.to_path_buf(),
            respect_gitignore,
            include_hidden,
            extensions,
            config_digest,
        ))
    } else {
        None
    };

    let used_snapshot = if let (Some(c), Some(skey)) = (cache, snap_key.as_ref())
        && let Some(snapshot) = c.get_search_snapshot(skey, consistency)
    {
        let mut lh = Vec::new();
        let mut lf = Vec::new();
        let mut lp = vec![0usize; all_pats.len()];
        for entry in &snapshot.files {
            if cancellation.is_cancelled() || Instant::now() >= deadline {
                check_control(cancellation, deadline)?;
            }
            files_scanned.fetch_add(1, Ordering::Relaxed);
            if entry.is_binary || entry.bytes.is_empty() {
                continue;
            }
            if let Some(ref masks) = pattern_trigram_masks
                && !masks.iter().any(|&pm| (entry.trigram_mask & pm) == pm)
            {
                continue;
            }
            bytes_read.fetch_add(entry.bytes.len(), Ordering::Relaxed);
            scan_raw_bytes_for_matches(
                &entry.bytes,
                &entry.rel_path,
                matcher.as_ref(),
                count_only,
                files_only,
                max_matches,
                context_lines,
                &global_hits_collected,
                &mut lh,
                &mut lf,
                &mut lp,
            );
        }
        hits.lock().unwrap().append(&mut lh);
        file_counts.lock().unwrap().append(&mut lf);
        let mut pc = pattern_counts.lock().unwrap();
        for (dst, src) in pc.iter_mut().zip(lp.iter()) {
            *dst += *src;
        }
        true
    } else {
        false
    };

    if !used_snapshot {
        if target.is_file() {
            let mut scratch = Vec::with_capacity(64 * 1024);
            let hint_len = fs::metadata(target).ok().map(|m| m.len());
            if let Ok(Some(n)) = read_sized_into_scratch(target, hint_len, &mut scratch) {
                files_scanned.fetch_add(1, Ordering::Relaxed);
                bytes_read.fetch_add(n, Ordering::Relaxed);
                let mut lh = Vec::new();
                let mut lf = Vec::new();
                let mut lp = vec![0usize; all_pats.len()];
                let base = target.parent().unwrap_or(workspace_root);
                let rel = rel_display(target, base);
                scan_raw_bytes_for_matches(
                    &scratch[..n],
                    &rel,
                    matcher.as_ref(),
                    count_only,
                    files_only,
                    max_matches,
                    context_lines,
                    &global_hits_collected,
                    &mut lh,
                    &mut lf,
                    &mut lp,
                );
                hits.lock().unwrap().append(&mut lh);
                file_counts.lock().unwrap().append(&mut lf);
                let mut pc = pattern_counts.lock().unwrap();
                for (dst, src) in pc.iter_mut().zip(lp.iter()) {
                    *dst += *src;
                }
            }
        } else {
            // Try loading a checksum-verified persistent workspace trigram index.
            // Under Strict mode, we STILL perform a metadata-only directory walk to
            // reconcile every live file's presence, size, mtime, and racy-window,
            // safely skipping `File::open()` ONLY for unmodified non-racy non-candidates!
            let loaded_disk_index: Option<Arc<PersistentWorkspaceIndex>> =
                if persistent_index::persistent_index_enabled()
                    && consistency != CacheConsistencyMode::Bypass
                {
                    persistent_index::load_index(target, respect_gitignore, include_hidden)
                        .filter(|idx| idx.ignore_deps_valid(target))
                        .map(Arc::new)
                } else {
                    None
                };

            let disk_candidate_mask: Option<Arc<Vec<bool>>> = if let Some(idx) =
                loaded_disk_index.as_ref()
                && is_literal
            {
                match idx.candidates_for_literals(&all_pats, case_insensitive) {
                    CandidateSet::DocIds(ids) => {
                        let mut mask = vec![false; idx.files.len()];
                        for id in ids {
                            if let Some(slot) = mask.get_mut(id as usize) {
                                *slot = true;
                            }
                        }
                        Some(Arc::new(mask))
                    }
                    CandidateSet::AllFiles => None,
                }
            } else {
                None
            };

            let build_disk_index = loaded_disk_index.is_none()
                && extensions.is_empty()
                && persistent_index::persistent_index_enabled()
                && consistency != CacheConsistencyMode::Bypass;

            let collect_snapshot = cache.is_some()
                && consistency == CacheConsistencyMode::WatcherAssisted
                && snap_key.is_some()
                && loaded_disk_index.is_none();
            let snap_gen_before = if collect_snapshot {
                cache.map(|c| c.ensure_workspace_watch(workspace_root))
            } else {
                None
            };
            let snap_entries: Arc<Mutex<Vec<SnapshotFileEntry>>> = Arc::new(Mutex::new(Vec::new()));
            let disk_records: Arc<Mutex<Vec<ExtractedFileIndex>>> =
                Arc::new(Mutex::new(Vec::new()));
            let snap_total_bytes = Arc::new(AtomicUsize::new(0));
            let snap_overflowed = Arc::new(AtomicBool::new(false));
            let snap_budget = MAX_SEARCH_SNAPSHOT_TOTAL_BYTES / 2;

            let mut builder = WalkBuilder::new(target);
            builder
                .hidden(!include_hidden)
                .git_ignore(respect_gitignore)
                .git_global(respect_gitignore)
                .git_exclude(respect_gitignore)
                .ignore(respect_gitignore)
                .parents(respect_gitignore)
                .threads(optimal_walk_threads());

            let root_arc = Arc::new(workspace_root.to_path_buf());
            let target_arc = Arc::new(target.to_path_buf());
            let exts_arc = Arc::new(extensions.to_vec());
            let cancel = cancellation.clone();
            let pat_len = all_pats.len();

            struct SearchFlusher {
                hits: Vec<MatchHit>,
                files: Vec<(String, usize)>,
                pat_counts: Vec<usize>,
                snaps: Vec<SnapshotFileEntry>,
                disk_recs: Vec<ExtractedFileIndex>,
                ignore_deps: Vec<PathBuf>,
                shared_hits: Arc<Mutex<Vec<MatchHit>>>,
                shared_files: Arc<Mutex<Vec<(String, usize)>>>,
                shared_pats: Arc<Mutex<Vec<usize>>>,
                shared_snaps: Arc<Mutex<Vec<SnapshotFileEntry>>>,
                shared_disk_recs: Arc<Mutex<Vec<ExtractedFileIndex>>>,
                shared_deps: Arc<Mutex<Vec<PathBuf>>>,
            }
            impl Drop for SearchFlusher {
                fn drop(&mut self) {
                    if !self.hits.is_empty()
                        && let Ok(mut g) = self.shared_hits.lock()
                    {
                        g.append(&mut self.hits);
                    }
                    if !self.files.is_empty()
                        && let Ok(mut g) = self.shared_files.lock()
                    {
                        g.append(&mut self.files);
                    }
                    if let Ok(mut g) = self.shared_pats.lock() {
                        for (dst, src) in g.iter_mut().zip(self.pat_counts.iter()) {
                            *dst += *src;
                        }
                    }
                    if !self.snaps.is_empty()
                        && let Ok(mut g) = self.shared_snaps.lock()
                    {
                        g.append(&mut self.snaps);
                    }
                    if !self.disk_recs.is_empty()
                        && let Ok(mut g) = self.shared_disk_recs.lock()
                    {
                        g.append(&mut self.disk_recs);
                    }
                    if !self.ignore_deps.is_empty()
                        && let Ok(mut g) = self.shared_deps.lock()
                    {
                        g.append(&mut self.ignore_deps);
                    }
                }
            }

            builder.build_parallel().run(|| {
                let mut flusher = SearchFlusher {
                    hits: Vec::new(),
                    files: Vec::new(),
                    pat_counts: vec![0usize; pat_len],
                    snaps: Vec::new(),
                    disk_recs: Vec::new(),
                    ignore_deps: Vec::new(),
                    shared_hits: Arc::clone(&hits),
                    shared_files: Arc::clone(&file_counts),
                    shared_pats: Arc::clone(&pattern_counts),
                    shared_snaps: Arc::clone(&snap_entries),
                    shared_disk_recs: Arc::clone(&disk_records),
                    shared_deps: Arc::clone(&discovered_ignore_deps),
                };
                let mut scratch = Vec::with_capacity(32 * 1024);
                let mut tri_scratch = TrigramScratch::new();
                let root_arc = Arc::clone(&root_arc);
                let target_arc = Arc::clone(&target_arc);
                let exts_arc = Arc::clone(&exts_arc);
                let matcher = Arc::clone(&matcher);
                let files_scanned = Arc::clone(&files_scanned);
                let bytes_read = Arc::clone(&bytes_read);
                let global_hits = Arc::clone(&global_hits_collected);
                let snap_total = Arc::clone(&snap_total_bytes);
                let snap_over = Arc::clone(&snap_overflowed);
                let disk_idx_ref = loaded_disk_index.clone();
                let cand_mask_ref = disk_candidate_mask.clone();
                let aborted = Arc::clone(&aborted);
                let cancel = cancel.clone();

                Box::new(move |entry| {
                    if cancel.is_cancelled() || Instant::now() >= deadline {
                        aborted.store(true, Ordering::Relaxed);
                        return ignore::WalkState::Quit;
                    }
                    let Ok(dent) = entry else {
                        return ignore::WalkState::Continue;
                    };
                    let ft = dent.file_type();
                    if ft.is_some_and(|t| t.is_dir()) {
                        if respect_gitignore {
                            let nested = dent.path().join(".gitignore");
                            if nested.is_file() && flusher.ignore_deps.len() < 32 {
                                flusher.ignore_deps.push(nested);
                            }
                        }
                        return ignore::WalkState::Continue;
                    }
                    if !ft.is_some_and(|t| t.is_file()) {
                        return ignore::WalkState::Continue;
                    }
                    let path = dent.path();
                    if !WorkspaceGuard::dir_entry_within_root(&dent, &root_arc) {
                        return ignore::WalkState::Skip;
                    }
                    if !has_matching_ext(path, &exts_arc) {
                        return ignore::WalkState::Continue;
                    }

                    // Strict persistent-index reconciliation: verify live OS identity and
                    // metadata change timestamp (`FileChangeStamp`) before skipping any
                    // non-candidate file. Unreliable filesystems and racy/changed stamps
                    // always fail closed to direct file reads.
                    let mut live_stamp_opt: Option<FileChangeStamp> = None;
                    let mut rel_cached: Option<String> = None;
                    if let (Some(idx), Some(mask)) = (disk_idx_ref.as_ref(), cand_mask_ref.as_ref())
                    {
                        let rel = rel_display(path, &target_arc);
                        if let Some((doc_id, rec)) = idx.lookup_file(&rel)
                            && !rec.is_always_scan()
                            && !mask.get(doc_id).copied().unwrap_or(true)
                        {
                            let live = FileChangeStamp::query(path);
                            if let Some(live_s) = live
                                && rec.stamp.strictly_matches(&live_s)
                            {
                                files_scanned.fetch_add(1, Ordering::Relaxed);
                                return ignore::WalkState::Continue;
                            }
                            live_stamp_opt = live;
                        }
                        rel_cached = Some(rel);
                    }

                    let hint_len = live_stamp_opt.map(|s| s.size).or_else(|| {
                        if cfg!(windows) {
                            dent.metadata().ok().map(|m| m.len())
                        } else {
                            None
                        }
                    });
                    let need_handle_stamp = build_disk_index && live_stamp_opt.is_none();
                    let Ok(Some((n, handle_stamp))) = read_sized_and_stamp_into_scratch(
                        path,
                        hint_len,
                        &mut scratch,
                        need_handle_stamp,
                    ) else {
                        return ignore::WalkState::Continue;
                    };
                    files_scanned.fetch_add(1, Ordering::Relaxed);
                    bytes_read.fetch_add(n, Ordering::Relaxed);
                    let raw = &scratch[..n];

                    if build_disk_index {
                        let rel = rel_cached
                            .get_or_insert_with(|| rel_display(path, &target_arc))
                            .clone();
                        let stamp = live_stamp_opt
                            .or(handle_stamp)
                            .unwrap_or_else(|| FileChangeStamp::unreliable(n as u64, 0));
                        flusher.disk_recs.push(extract_file_record(
                            rel,
                            raw,
                            stamp,
                            &mut tri_scratch,
                        ));
                    }

                    let rel_opt = if collect_snapshot && !snap_over.load(Ordering::Relaxed) {
                        if n <= MAX_SNAPSHOT_FILE_BYTES {
                            let new_total = snap_total.fetch_add(n, Ordering::Relaxed) + n;
                            if new_total <= snap_budget {
                                let is_bin = is_probably_binary(raw);
                                let trigram_mask =
                                    if is_bin { 0 } else { compute_trigram_mask(raw) };
                                let rel = rel_cached
                                    .take()
                                    .unwrap_or_else(|| rel_display(path, &target_arc));
                                flusher.snaps.push(SnapshotFileEntry {
                                    rel_path: rel.clone(),
                                    abs_path: path.to_path_buf(),
                                    bytes: Arc::from(raw),
                                    trigram_mask,
                                    is_binary: is_bin,
                                });
                                Some(rel)
                            } else {
                                snap_over.store(true, Ordering::Relaxed);
                                rel_cached
                            }
                        } else {
                            snap_over.store(true, Ordering::Relaxed);
                            rel_cached
                        }
                    } else {
                        rel_cached
                    };

                    let has_match = match matcher.as_ref() {
                        SearchMatcher::MultiLiteral(ac) => ac.find(raw).is_some(),
                        SearchMatcher::SingleRegex(re) => re.is_match(raw),
                    };
                    if has_match {
                        let rel = rel_opt.unwrap_or_else(|| rel_display(path, &target_arc));
                        scan_raw_bytes_for_matches(
                            raw,
                            &rel,
                            matcher.as_ref(),
                            count_only,
                            files_only,
                            max_matches,
                            context_lines,
                            &global_hits,
                            &mut flusher.hits,
                            &mut flusher.files,
                            &mut flusher.pat_counts,
                        );
                    }
                    ignore::WalkState::Continue
                })
            });

            if !aborted.load(Ordering::Relaxed) && build_disk_index {
                let records = disk_records
                    .lock()
                    .map(|mut g| std::mem::take(&mut *g))
                    .unwrap_or_default();
                if !records.is_empty() {
                    let mut dep_paths = collect_ancestor_ignore_deps(target, workspace_root);
                    if let Ok(extra) = discovered_ignore_deps.lock() {
                        dep_paths.extend(extra.iter().cloned());
                    }
                    let dep_recs = collect_ignore_dep_records(target, &dep_paths);
                    let built = PersistentWorkspaceIndex::build(
                        respect_gitignore,
                        include_hidden,
                        dep_recs,
                        records,
                    );
                    let _ = persistent_index::save_index(target, &built);
                }
            }

            if !aborted.load(Ordering::Relaxed)
                && collect_snapshot
                && !snap_overflowed.load(Ordering::Relaxed)
                && let (Some(c), Some(skey), Some((gen_before, true))) =
                    (cache, snap_key, snap_gen_before)
            {
                let mut files_vec = snap_entries
                    .lock()
                    .map(|mut g| std::mem::take(&mut *g))
                    .unwrap_or_default();
                let mut dep_paths = collect_ancestor_ignore_deps(target, workspace_root);
                if let Ok(extra) = discovered_ignore_deps.lock() {
                    dep_paths.extend(extra.iter().cloned());
                }
                let dep_checks: Vec<(PathBuf, Option<FileStamp>)> = dep_paths
                    .into_iter()
                    .map(|p| {
                        let s = FileStamp::of(&p);
                        (p, s)
                    })
                    .collect();
                let total_b = snap_total_bytes.load(Ordering::Relaxed);
                files_vec.shrink_to_fit();
                c.put_search_snapshot(
                    skey,
                    Arc::new(WorkspaceSearchSnapshot {
                        workspace_root: workspace_root.to_path_buf(),
                        generation: gen_before,
                        created_at: Instant::now(),
                        total_bytes: total_b,
                        files: files_vec,
                        dep_checks,
                    }),
                );
            }
        }
    }

    if aborted.load(Ordering::Relaxed) {
        check_control(cancellation, deadline)?;
    }

    let mut all_files = file_counts.lock().unwrap().clone();
    all_files.sort_by(|a, b| a.0.cmp(&b.0));
    let total_matching_lines: usize = all_files.iter().map(|(_, c)| *c).sum();
    let total_matching_files = all_files.len();

    let pat_counts = pattern_counts.lock().unwrap().clone();
    let by_pattern: Vec<Value> = all_pats
        .iter()
        .zip(pat_counts.iter())
        .map(|(p, c)| json!({ "pattern": p, "matching_lines": c }))
        .collect();

    let mut truncated = false;
    let data = if count_only {
        let per_file: Vec<Value> = all_files
            .iter()
            .take(500)
            .map(|(f, c)| json!({ "file": f, "count": c }))
            .collect();
        truncated = all_files.len() > 500;
        json!({
            "total_matching_lines": total_matching_lines,
            "total_matching_files": total_matching_files,
            "pattern_counts": by_pattern,
            "files": per_file,
        })
    } else if files_only {
        let names: Vec<&str> = all_files
            .iter()
            .take(max_matches)
            .map(|(f, _)| f.as_str())
            .collect();
        truncated = all_files.len() > max_matches;
        json!({
            "total_matching_files": total_matching_files,
            "files": names,
        })
    } else {
        let mut all_hits = hits.lock().unwrap().clone();
        all_hits.sort_by(|a, b| a.file.cmp(&b.file).then(a.line_number.cmp(&b.line_number)));
        let mut emitted = Vec::new();
        let mut approx_bytes = 0usize;
        for h in all_hits {
            let ctx_len: usize = h.before.iter().map(String::len).sum::<usize>()
                + h.after.iter().map(String::len).sum::<usize>();
            if emitted.len() >= max_matches
                || approx_bytes + h.line.len() + h.file.len() + ctx_len + 32 > max_output
            {
                truncated = true;
                break;
            }
            approx_bytes += h.line.len() + h.file.len() + ctx_len + 32;
            let mut item = json!({
                "file": h.file,
                "line": h.line_number,
                "text": h.line,
            });
            if !h.before.is_empty() {
                item["before"] = json!(h.before);
            }
            if !h.after.is_empty() {
                item["after"] = json!(h.after);
            }
            emitted.push(item);
        }
        if total_matching_lines > emitted.len() {
            truncated = true;
        }
        json!({
            "total_matching_lines": total_matching_lines,
            "total_matching_files": total_matching_files,
            "pattern_counts": by_pattern,
            "matches": emitted,
        })
    };

    let extra_deps = discovered_ignore_deps
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();

    Ok((
        CachedNativePayload {
            files_scanned: files_scanned.load(Ordering::Relaxed),
            bytes_read: bytes_read.load(Ordering::Relaxed) as u64,
            truncated,
            exit_code: if total_matching_lines > 0 { 0 } else { 1 },
            data,
        },
        extra_deps,
    ))
}

fn run_read_file(
    target: &Path,
    workspace_root: &Path,
    start_line: Option<usize>,
    end_line: Option<usize>,
    line_numbers: bool,
    max_output: usize,
) -> Result<CachedNativePayload, CliError> {
    let bytes = read_bounded_file(target)?;
    let total_bytes = bytes.len() as u64;
    if is_probably_binary(&bytes) {
        return Ok(CachedNativePayload {
            files_scanned: 1,
            bytes_read: total_bytes,
            truncated: false,
            exit_code: 0,
            data: json!({
                "path": rel_display(target, workspace_root),
                "is_binary": true,
                "size_bytes": total_bytes,
            }),
        });
    }

    let text = String::from_utf8_lossy(&bytes);
    let start = start_line.unwrap_or(1).max(1);
    let requested_end = end_line.unwrap_or(usize::MAX);

    let mut out = String::new();
    let mut total_lines = 0usize;
    let mut returned = 0usize;
    let mut truncated = false;

    for (idx, line) in text.lines().enumerate() {
        let lineno = idx + 1;
        total_lines = lineno;
        if lineno < start || lineno > requested_end || truncated {
            continue;
        }
        let piece = if line_numbers {
            format!("{lineno}: {line}\n")
        } else {
            format!("{line}\n")
        };
        if out.len() + piece.len() > max_output {
            truncated = true;
            continue;
        }
        out.push_str(&piece);
        returned += 1;
    }

    Ok(CachedNativePayload {
        files_scanned: 1,
        bytes_read: total_bytes,
        truncated,
        exit_code: 0,
        data: json!({
            "path": rel_display(target, workspace_root),
            "is_binary": false,
            "total_lines": total_lines,
            "start_line": start,
            "end_line": start.saturating_add(returned).saturating_sub(1),
            "returned_lines": returned,
            "content": out,
        }),
    })
}

#[allow(clippy::too_many_arguments)]
fn run_count_lines(
    target: &Path,
    workspace_root: &Path,
    extensions: &[String],
    respect_gitignore: bool,
    include_hidden: bool,
    top_n: Option<usize>,
    consistency: CacheConsistencyMode,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<(CachedNativePayload, Vec<PathBuf>), CliError> {
    let count_bytes = |raw: &[u8]| -> (usize, usize, usize) {
        let lines = memchr_iter(b'\n', raw).count();
        let bytes = raw.len();
        let mut words = 0usize;
        let mut in_word = false;
        for &b in raw {
            if b.is_ascii_whitespace() {
                in_word = false;
            } else if !in_word {
                words += 1;
                in_word = true;
            }
        }
        (lines, words, bytes)
    };

    if target.is_file() {
        let raw = read_bounded_file(target)?;
        let (lines, words, bytes) = count_bytes(&raw);
        return Ok((
            CachedNativePayload {
                files_scanned: 1,
                bytes_read: bytes as u64,
                truncated: false,
                exit_code: 0,
                data: json!({
                    "path": rel_display(target, workspace_root),
                    "lines": lines,
                    "words": words,
                    "bytes": bytes,
                }),
            },
            Vec::new(),
        ));
    }

    let mut builder = WalkBuilder::new(target);
    builder
        .hidden(!include_hidden)
        .git_ignore(respect_gitignore)
        .git_global(respect_gitignore)
        .git_exclude(respect_gitignore)
        .ignore(respect_gitignore)
        .parents(respect_gitignore)
        .threads(optimal_walk_threads());

    let loaded_disk_index: Option<Arc<PersistentWorkspaceIndex>> =
        if persistent_index::persistent_index_enabled()
            && consistency != CacheConsistencyMode::Bypass
        {
            persistent_index::load_index(target, respect_gitignore, include_hidden)
                .filter(|idx| idx.ignore_deps_valid(target))
                .map(Arc::new)
        } else {
            None
        };

    let per_file: Arc<Mutex<Vec<(String, usize, usize)>>> = Arc::new(Mutex::new(Vec::new()));
    let ignore_deps: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let total_lines = Arc::new(AtomicUsize::new(0));
    let total_bytes = Arc::new(AtomicUsize::new(0));
    let files_scanned = Arc::new(AtomicUsize::new(0));
    let aborted = Arc::new(AtomicBool::new(false));
    let root_arc = Arc::new(workspace_root.to_path_buf());
    let target_arc = Arc::new(target.to_path_buf());
    let exts_arc = Arc::new(extensions.to_vec());
    let cancel = cancellation.clone();

    builder.build_parallel().run(|| {
        let mut flusher = VecFlusher {
            local: Vec::with_capacity(64),
            shared: Arc::clone(&per_file),
        };
        let mut dep_flusher = VecFlusher {
            local: Vec::new(),
            shared: Arc::clone(&ignore_deps),
        };
        let mut scratch = Vec::with_capacity(32 * 1024);
        let total_lines = Arc::clone(&total_lines);
        let total_bytes = Arc::clone(&total_bytes);
        let files_scanned = Arc::clone(&files_scanned);
        let aborted = Arc::clone(&aborted);
        let root_arc = Arc::clone(&root_arc);
        let target_arc = Arc::clone(&target_arc);
        let exts_arc = Arc::clone(&exts_arc);
        let disk_idx_ref = loaded_disk_index.clone();
        let cancel = cancel.clone();

        Box::new(move |entry| {
            if cancel.is_cancelled() || Instant::now() >= deadline {
                aborted.store(true, Ordering::Relaxed);
                return ignore::WalkState::Quit;
            }
            let Ok(dent) = entry else {
                return ignore::WalkState::Continue;
            };
            let ft = dent.file_type();
            if ft.is_some_and(|t| t.is_dir()) {
                if respect_gitignore {
                    let nested = dent.path().join(".gitignore");
                    if nested.is_file() && dep_flusher.local.len() < 32 {
                        dep_flusher.local.push(nested);
                    }
                }
                return ignore::WalkState::Continue;
            }
            if !ft.is_some_and(|t| t.is_file()) {
                return ignore::WalkState::Continue;
            }
            let path = dent.path();
            if !WorkspaceGuard::dir_entry_within_root(&dent, &root_arc) {
                return ignore::WalkState::Skip;
            }
            if !has_matching_ext(path, &exts_arc) {
                return ignore::WalkState::Continue;
            }
            let mut live_stamp_opt: Option<FileChangeStamp> = None;
            let mut rel_cached: Option<String> = None;
            if let Some(idx) = disk_idx_ref.as_ref() {
                let rel = rel_display(path, &target_arc);
                if let Some((_, rec)) = idx.lookup_file(&rel)
                    && rec.has_line_count()
                {
                    let live = FileChangeStamp::query(path);
                    if let Some(live_s) = live
                        && rec.stamp.strictly_matches(&live_s)
                    {
                        let lines = rec.line_count as usize;
                        let n = live_s.size as usize;
                        total_lines.fetch_add(lines, Ordering::Relaxed);
                        total_bytes.fetch_add(n, Ordering::Relaxed);
                        files_scanned.fetch_add(1, Ordering::Relaxed);
                        if top_n.is_some() {
                            flusher.local.push((rel, lines, n));
                        }
                        return ignore::WalkState::Continue;
                    }
                    live_stamp_opt = live;
                }
                rel_cached = Some(rel);
            }
            let hint_len = live_stamp_opt.map(|s| s.size).or_else(|| {
                if cfg!(windows) {
                    dent.metadata().ok().map(|m| m.len())
                } else {
                    None
                }
            });
            let n = match read_sized_into_scratch(path, hint_len, &mut scratch) {
                Ok(Some(n)) => n,
                Ok(None) if hint_len == Some(0) => 0,
                _ => return ignore::WalkState::Continue,
            };
            let lines = if n == 0 {
                0
            } else {
                memchr_iter(b'\n', &scratch[..n]).count()
            };
            total_lines.fetch_add(lines, Ordering::Relaxed);
            total_bytes.fetch_add(n, Ordering::Relaxed);
            files_scanned.fetch_add(1, Ordering::Relaxed);
            if top_n.is_some() {
                let rel = rel_cached.unwrap_or_else(|| rel_display(path, &target_arc));
                flusher.local.push((rel, lines, n));
            }
            ignore::WalkState::Continue
        })
    });

    if aborted.load(Ordering::Relaxed) {
        check_control(cancellation, deadline)?;
    }

    let count = files_scanned.load(Ordering::Relaxed);
    let top_files = if let Some(n) = top_n {
        let mut items = per_file.lock().unwrap().clone();
        items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        items
            .into_iter()
            .take(n.clamp(1, 200))
            .map(|(f, l, b)| json!({ "file": f, "lines": l, "bytes": b }))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };

    let extra_deps = ignore_deps
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();

    Ok((
        CachedNativePayload {
            files_scanned: count,
            bytes_read: total_bytes.load(Ordering::Relaxed) as u64,
            truncated: false,
            exit_code: 0,
            data: json!({
                "root": strip_verbatim(target),
                "total_files": count,
                "total_lines": total_lines.load(Ordering::Relaxed),
                "total_bytes": total_bytes.load(Ordering::Relaxed),
                "top_files": top_files,
            }),
        },
        extra_deps,
    ))
}

const MAX_LOG_FIELDS: usize = 8;

#[inline]
fn extract_kv_token_bytes<'a>(line: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
    let pos = memchr::memmem::find(line, prefix)?;
    let rest = &line[pos + prefix.len()..];
    let mut end = 0usize;
    while end < rest.len() {
        let b = rest[end];
        if b.is_ascii_whitespace() || b == b',' || b == b';' || b == b'"' {
            break;
        }
        end += 1;
    }
    if end == 0 { None } else { Some(&rest[..end]) }
}

#[allow(clippy::too_many_arguments)]
fn run_log_query(
    target: &Path,
    workspace_root: &Path,
    pattern: Option<&str>,
    fixed_strings: bool,
    case_insensitive: bool,
    extract_field: Option<&str>,
    extract_fields: &[String],
    extract_regex: Option<&str>,
    top_k: usize,
    max_samples: usize,
    extensions: &[String],
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<CachedNativePayload, CliError> {
    let filter_re = match pattern {
        Some(p) if !p.is_empty() && !fixed_strings => Some(
            BytesRegexBuilder::new(p)
                .case_insensitive(case_insensitive)
                .size_limit(MAX_REGEX_BYTES)
                .dfa_size_limit(MAX_REGEX_BYTES)
                .build()
                .map_err(|err| {
                    CliError::new(
                        ErrorCategory::InvalidRequest,
                        format!("invalid log_query filter regex `{p}`: {err}"),
                    )
                })?,
        ),
        _ => None,
    };
    let filter_ac = match pattern {
        Some(p) if !p.is_empty() && fixed_strings => Some(
            AhoCorasickBuilder::new()
                .ascii_case_insensitive(case_insensitive)
                .build([p])
                .map_err(|err| {
                    CliError::new(
                        ErrorCategory::InvalidRequest,
                        format!("invalid log_query literal pattern `{p}`: {err}"),
                    )
                })?,
        ),
        _ => None,
    };
    let extract_re = match extract_regex {
        Some(r) if !r.is_empty() => Some(
            BytesRegexBuilder::new(r)
                .size_limit(MAX_REGEX_BYTES)
                .dfa_size_limit(MAX_REGEX_BYTES)
                .build()
                .map_err(|err| {
                    CliError::new(
                        ErrorCategory::InvalidRequest,
                        format!("invalid log_query extract_regex `{r}`: {err}"),
                    )
                })?,
        ),
        _ => None,
    };

    // Build deduplicated bounded list of key=value fields to extract in ONE shared scan.
    let mut fields: Vec<(String, Vec<u8>)> = Vec::new();
    if let Some(f) = extract_field
        && !f.trim().is_empty()
    {
        let clean = f.trim().to_owned();
        let prefix = format!("{clean}=").into_bytes();
        fields.push((clean, prefix));
    }
    for f in extract_fields {
        let clean = f.trim();
        if clean.is_empty() || fields.iter().any(|(k, _)| k == clean) {
            continue;
        }
        if fields.len() >= MAX_LOG_FIELDS {
            return Err(CliError::new(
                ErrorCategory::InvalidRequest,
                format!("log_query accepts at most {MAX_LOG_FIELDS} extract_fields"),
            ));
        }
        fields.push((clean.to_owned(), format!("{clean}=").into_bytes()));
    }

    let mut files = Vec::new();
    if target.is_file() {
        files.push(target.to_path_buf());
    } else {
        for dent in WalkBuilder::new(target)
            .hidden(false)
            .git_ignore(false)
            .build()
            .flatten()
        {
            check_control(cancellation, deadline)?;
            if dent.file_type().is_some_and(|t| t.is_file()) {
                let p = dent.path();
                if WorkspaceGuard::entry_within_root(p, workspace_root)
                    && has_matching_ext(p, extensions)
                {
                    files.push(p.to_path_buf());
                }
            }
        }
        files.sort();
    }

    let num_fields = fields.len();
    let use_regex_extract = num_fields == 0 && extract_re.is_some();
    let map_slots = if num_fields > 0 {
        num_fields
    } else if use_regex_extract {
        1
    } else {
        0
    };

    struct ChunkAcc {
        total_lines: usize,
        matched_lines: usize,
        total_bytes: u64,
        freqs: Vec<HashMap<Vec<u8>, usize>>,
        freq_capped: bool,
        samples: Vec<String>,
        aborted: bool,
    }

    let worker_count = if files.len() > 1 {
        optimal_walk_threads().min(files.len()).max(1)
    } else {
        1
    };
    let chunk_size = files.len().div_ceil(worker_count).max(1);

    let chunks: Vec<ChunkAcc> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for slice in files.chunks(chunk_size) {
            let filter_ac = filter_ac.as_ref();
            let filter_re = filter_re.as_ref();
            let extract_re = extract_re.as_ref();
            let fields_ref = &fields;
            handles.push(scope.spawn(move || {
                let mut acc = ChunkAcc {
                    total_lines: 0,
                    matched_lines: 0,
                    total_bytes: 0,
                    freqs: (0..map_slots).map(|_| HashMap::new()).collect(),
                    freq_capped: false,
                    samples: Vec::new(),
                    aborted: false,
                };
                let mut scratch = Vec::with_capacity(64 * 1024);
                let finder_lit = if let (Some(p), true, false) =
                    (pattern, fixed_strings, case_insensitive)
                    && !p.is_empty()
                {
                    Some(memchr::memmem::Finder::new(p.as_bytes()))
                } else {
                    None
                };

                for file in slice {
                    if cancellation.is_cancelled() || Instant::now() >= deadline {
                        acc.aborted = true;
                        break;
                    }
                    let hint_len = fs::metadata(file).ok().map(|m| m.len());
                    let Ok(Some(n)) = read_sized_into_scratch(file, hint_len, &mut scratch) else {
                        continue;
                    };
                    let raw = &scratch[..n];
                    acc.total_bytes += n as u64;
                    if is_probably_binary(raw) {
                        continue;
                    }

                    // Fast byte-level line iteration (avoids allocating/scanning UTF-8 copies).
                    let mut start = 0usize;
                    for nl in memchr_iter(b'\n', raw) {
                        let mut line = &raw[start..nl];
                        if line.ends_with(b"\r") {
                            line = &line[..line.len() - 1];
                        }
                        start = nl + 1;
                        acc.total_lines += 1;

                        let matched = if let Some(ref f) = finder_lit {
                            f.find(line).is_some()
                        } else if let Some(ac) = filter_ac {
                            ac.find(line).is_some()
                        } else if let Some(re) = filter_re {
                            re.is_match(line)
                        } else {
                            true
                        };
                        if !matched {
                            continue;
                        }
                        acc.matched_lines += 1;
                        if acc.samples.len() < max_samples {
                            acc.samples.push(String::from_utf8_lossy(line).into_owned());
                        }
                        if num_fields > 0 {
                            for (fi, (_, prefix)) in fields_ref.iter().enumerate() {
                                if let Some(val) = extract_kv_token_bytes(line, prefix) {
                                    let map = &mut acc.freqs[fi];
                                    if let Some(c) = map.get_mut(val) {
                                        *c += 1;
                                    } else if map.len() < MAX_LOG_DISTINCT_KEYS {
                                        map.insert(val.to_vec(), 1);
                                    } else {
                                        acc.freq_capped = true;
                                    }
                                }
                            }
                        } else if let Some(re) = extract_re
                            && let Some(caps) = re.captures(line)
                            && let Some(m) = caps.get(1).or_else(|| caps.get(0))
                        {
                            let val = m.as_bytes();
                            let map = &mut acc.freqs[0];
                            if let Some(c) = map.get_mut(val) {
                                *c += 1;
                            } else if map.len() < MAX_LOG_DISTINCT_KEYS {
                                map.insert(val.to_vec(), 1);
                            } else {
                                acc.freq_capped = true;
                            }
                        }
                    }
                    // Handle trailing line without final '\n'
                    if start < raw.len() {
                        let mut line = &raw[start..];
                        if line.ends_with(b"\r") {
                            line = &line[..line.len() - 1];
                        }
                        acc.total_lines += 1;
                        let matched = if let Some(ref f) = finder_lit {
                            f.find(line).is_some()
                        } else if let Some(ac) = filter_ac {
                            ac.find(line).is_some()
                        } else if let Some(re) = filter_re {
                            re.is_match(line)
                        } else {
                            true
                        };
                        if matched {
                            acc.matched_lines += 1;
                            if acc.samples.len() < max_samples {
                                acc.samples.push(String::from_utf8_lossy(line).into_owned());
                            }
                            if num_fields > 0 {
                                for (fi, (_, prefix)) in fields_ref.iter().enumerate() {
                                    if let Some(val) = extract_kv_token_bytes(line, prefix) {
                                        let map = &mut acc.freqs[fi];
                                        if let Some(c) = map.get_mut(val) {
                                            *c += 1;
                                        } else if map.len() < MAX_LOG_DISTINCT_KEYS {
                                            map.insert(val.to_vec(), 1);
                                        } else {
                                            acc.freq_capped = true;
                                        }
                                    }
                                }
                            } else if let Some(re) = extract_re
                                && let Some(caps) = re.captures(line)
                                && let Some(m) = caps.get(1).or_else(|| caps.get(0))
                            {
                                let val = m.as_bytes();
                                let map = &mut acc.freqs[0];
                                if let Some(c) = map.get_mut(val) {
                                    *c += 1;
                                } else if map.len() < MAX_LOG_DISTINCT_KEYS {
                                    map.insert(val.to_vec(), 1);
                                } else {
                                    acc.freq_capped = true;
                                }
                            }
                        }
                    }
                }
                acc
            }));
        }
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    if chunks.iter().any(|c| c.aborted) {
        check_control(cancellation, deadline)?;
    }

    let mut total_lines = 0usize;
    let mut matched_lines = 0usize;
    let mut total_bytes = 0u64;
    let mut freq_capped = false;
    let mut samples: Vec<String> = Vec::new();
    let mut merged_freqs: Vec<HashMap<Vec<u8>, usize>> =
        (0..map_slots).map(|_| HashMap::new()).collect();

    for ch in chunks {
        total_lines += ch.total_lines;
        matched_lines += ch.matched_lines;
        total_bytes += ch.total_bytes;
        freq_capped |= ch.freq_capped;
        for s in ch.samples {
            if samples.len() < max_samples {
                samples.push(s);
            }
        }
        for (fi, map) in ch.freqs.into_iter().enumerate() {
            let dst = &mut merged_freqs[fi];
            for (k, v) in map {
                if let Some(c) = dst.get_mut(&k) {
                    *c += v;
                } else if dst.len() < MAX_LOG_DISTINCT_KEYS {
                    dst.insert(k, v);
                } else {
                    freq_capped = true;
                }
            }
        }
    }

    let sort_top = |map: HashMap<Vec<u8>, usize>| -> Vec<Value> {
        let mut pairs: Vec<(String, usize)> = map
            .into_iter()
            .map(|(k, v)| (String::from_utf8_lossy(&k).into_owned(), v))
            .collect();
        pairs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        pairs
            .into_iter()
            .take(top_k)
            .map(|(v, c)| json!({ "value": v, "count": c }))
            .collect()
    };

    let mut sorted_lists: Vec<Vec<Value>> = merged_freqs.into_iter().map(sort_top).collect();
    let top_values = sorted_lists.first().cloned().unwrap_or_default();

    let mut data = json!({
        "files_scanned": files.len(),
        "total_lines": total_lines,
        "matched_lines": matched_lines,
        "top_values": top_values,
        "samples": samples,
    });
    if num_fields > 0 {
        let mut field_map = serde_json::Map::new();
        for ((fname, _), list) in fields.into_iter().zip(sorted_lists.drain(..)) {
            field_map.insert(fname, Value::Array(list));
        }
        data["field_counts"] = Value::Object(field_map);
    }

    Ok(CachedNativePayload {
        files_scanned: files.len(),
        bytes_read: total_bytes,
        truncated: freq_capped || (matched_lines > samples.len() && max_samples > 0),
        exit_code: 0,
        data,
    })
}

fn run_text_transform(
    target: &Path,
    transform: &str,
    limit: Option<usize>,
    pattern: Option<&str>,
    reverse: bool,
    max_output: usize,
) -> Result<CachedNativePayload, CliError> {
    let raw = read_bounded_file(target)?;
    let bytes_read = raw.len() as u64;
    if is_probably_binary(&raw) {
        return Err(CliError::new(
            ErrorCategory::InvalidRequest,
            "text_transform refuses binary files",
        ));
    }
    let text = String::from_utf8_lossy(&raw);

    let result_lines: Vec<String> = match transform {
        "head" => {
            let n = limit.unwrap_or(20);
            text.lines().take(n).map(str::to_owned).collect()
        }
        "tail" => {
            let n = limit.unwrap_or(20);
            let mut ring = std::collections::VecDeque::with_capacity(n.min(4096));
            if n > 0 {
                for l in text.lines() {
                    if ring.len() == n {
                        ring.pop_front();
                    }
                    ring.push_back(l);
                }
            }
            ring.into_iter().map(str::to_owned).collect()
        }
        "sort" => {
            let mut lines: Vec<&str> = text.lines().collect();
            lines.sort_unstable();
            if reverse {
                lines.reverse();
            }
            let n = limit.unwrap_or(lines.len());
            lines.into_iter().take(n).map(str::to_owned).collect()
        }
        "uniq_count" => {
            let mut map: HashMap<&str, usize> = HashMap::new();
            for l in text.lines() {
                if let Some(c) = map.get_mut(l) {
                    *c += 1;
                } else if map.len() < MAX_LOG_DISTINCT_KEYS {
                    map.insert(l, 1);
                }
            }
            let mut pairs: Vec<(&str, usize)> = map.into_iter().collect();
            pairs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            let n = limit.unwrap_or(50);
            pairs
                .into_iter()
                .take(n)
                .map(|(l, c)| format!("{c:>7} {l}"))
                .collect()
        }
        "filter" => {
            let pat = pattern.ok_or_else(|| {
                CliError::new(
                    ErrorCategory::InvalidRequest,
                    "text_transform `filter` requires `pattern`",
                )
            })?;
            let n = limit.unwrap_or(500);
            text.lines()
                .filter(|l| l.contains(pat))
                .take(n)
                .map(str::to_owned)
                .collect()
        }
        other => {
            return Err(CliError::new(
                ErrorCategory::InvalidRequest,
                format!(
                    "unsupported text_transform `{other}` (expected head, tail, sort, uniq_count, or filter)"
                ),
            ));
        }
    };

    let mut out = String::new();
    let mut truncated = false;
    for l in &result_lines {
        if out.len() + l.len() + 1 > max_output {
            truncated = true;
            break;
        }
        out.push_str(l);
        out.push('\n');
    }

    Ok(CachedNativePayload {
        files_scanned: 1,
        bytes_read,
        truncated,
        exit_code: 0,
        data: json!({
            "transform": transform,
            "returned_lines": out.lines().count(),
            "output": out,
        }),
    })
}

const MAX_GIT_META_BYTES: usize = 64 * 1024;
const MAX_GIT_PACKED_REFS_BYTES: usize = 4 * 1024 * 1024;

/// Strictly validate a symbolic Git ref name from `.git/HEAD` before joining
/// onto `git_dir` (blocks `..` traversal, absolute paths, drive letters,
/// backslashes, NUL/control bytes, and non-`refs/` targets).
fn validate_git_ref_name(ref_name: &str) -> Result<(), CliError> {
    if ref_name.is_empty()
        || ref_name.len() > 512
        || !ref_name.starts_with("refs/")
        || ref_name.contains('\\')
        || ref_name.contains(':')
        || ref_name.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(CliError::new(
            ErrorCategory::AuthorizationRejected,
            format!("rejected malformed or unsafe git ref `{ref_name}`"),
        ));
    }
    let rel = Path::new(ref_name);
    if rel.is_absolute() {
        return Err(CliError::new(
            ErrorCategory::AuthorizationRejected,
            format!("rejected absolute git ref `{ref_name}`"),
        ));
    }
    for comp in rel.components() {
        if !matches!(comp, std::path::Component::Normal(_)) {
            return Err(CliError::new(
                ErrorCategory::AuthorizationRejected,
                format!("rejected path-traversing git ref `{ref_name}`"),
            ));
        }
    }
    Ok(())
}

/// Read a Git metadata file strictly within `workspace_root` after canonicalizing
/// symlinks/reparse points and enforcing a hard streaming byte cap.
fn read_bounded_git_file(
    path: &Path,
    workspace_root: &Path,
    max_bytes: usize,
) -> Result<String, CliError> {
    let canon = fs::canonicalize(path).map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to resolve git metadata {}: {err}", path.display()),
        )
    })?;
    if !canon.starts_with(workspace_root) {
        return Err(CliError::new(
            ErrorCategory::AuthorizationRejected,
            format!(
                "git metadata {} resolves outside authorized workspace root",
                path.display()
            ),
        ));
    }
    let file = open_sequential(&canon).map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to open git metadata {}: {err}", path.display()),
        )
    })?;
    let mut buf = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to read git metadata {}: {err}", path.display()),
            )
        })?;
    if buf.len() > max_bytes {
        return Err(CliError::new(
            ErrorCategory::InvalidRequest,
            format!(
                "git metadata {} exceeds maximum allowed size ({max_bytes} bytes)",
                path.display()
            ),
        ));
    }
    String::from_utf8(buf).map_err(|_| {
        CliError::new(
            ErrorCategory::InvalidRequest,
            format!("git metadata {} is not valid UTF-8", path.display()),
        )
    })
}

fn find_git_dir(start: &Path, workspace_root: &Path) -> Option<PathBuf> {
    let mut cur = start;
    loop {
        let dot_git = cur.join(".git");
        if dot_git.is_dir() {
            if let Ok(canon) = fs::canonicalize(&dot_git)
                && canon.starts_with(workspace_root)
            {
                return Some(canon);
            }
            return None;
        }
        if dot_git.is_file()
            && let Ok(content) = read_bounded_git_file(&dot_git, workspace_root, MAX_GIT_META_BYTES)
            && let Some(rest) = content.trim().strip_prefix("gitdir:")
        {
            let resolved = cur.join(rest.trim());
            if let Ok(canon) = fs::canonicalize(&resolved)
                && canon.starts_with(workspace_root)
            {
                return Some(canon);
            }
            return None;
        }
        if cur == workspace_root {
            break;
        }
        cur = cur.parent()?;
    }
    None
}

fn resolve_git_commondir(git_dir: &Path, workspace_root: &Path) -> Option<PathBuf> {
    let commondir_file = git_dir.join("commondir");
    let raw = read_bounded_git_file(&commondir_file, workspace_root, MAX_GIT_META_BYTES).ok()?;
    let rel = raw.trim();
    if rel.is_empty() {
        return None;
    }
    let resolved = git_dir.join(rel);
    let canon = fs::canonicalize(resolved).ok()?;
    canon.starts_with(workspace_root).then_some(canon)
}

fn run_repo_inspect(target: &Path, workspace_root: &Path) -> Result<CachedNativePayload, CliError> {
    let Some(git_dir) = find_git_dir(target, workspace_root) else {
        return Ok(CachedNativePayload {
            files_scanned: 0,
            bytes_read: 0,
            truncated: false,
            exit_code: 1,
            data: json!({ "is_git_repo": false }),
        });
    };
    let head_path = git_dir.join("HEAD");
    let head_raw = read_bounded_git_file(&head_path, workspace_root, MAX_GIT_META_BYTES)?;
    let head_trim = head_raw.trim();
    let mut bytes_read = head_raw.len() as u64;
    let common_dir = resolve_git_commondir(&git_dir, workspace_root);
    let (branch, detached, commit_sha) = if let Some(ref_name) = head_trim.strip_prefix("ref:") {
        let ref_name = ref_name.trim();
        validate_git_ref_name(ref_name)?;
        let branch = ref_name
            .strip_prefix("refs/heads/")
            .unwrap_or(ref_name)
            .to_owned();
        let ref_file = git_dir.join(ref_name);
        let common_ref_file = common_dir.as_ref().map(|c| c.join(ref_name));
        let sha = if ref_file.exists() {
            let s = read_bounded_git_file(&ref_file, workspace_root, MAX_GIT_META_BYTES)?;
            bytes_read += s.len() as u64;
            Some(s.trim().to_owned())
        } else if let Some(cf) = common_ref_file
            && cf.exists()
        {
            let s = read_bounded_git_file(&cf, workspace_root, MAX_GIT_META_BYTES)?;
            bytes_read += s.len() as u64;
            Some(s.trim().to_owned())
        } else {
            let packed_candidates = [
                Some(git_dir.join("packed-refs")),
                common_dir.as_ref().map(|c| c.join("packed-refs")),
            ];
            let mut found = None;
            for packed in packed_candidates.into_iter().flatten() {
                if !packed.exists() {
                    continue;
                }
                let p = read_bounded_git_file(&packed, workspace_root, MAX_GIT_PACKED_REFS_BYTES)?;
                bytes_read += p.len() as u64;
                if let Some(sha_hit) = p.lines().find_map(|line| {
                    let mut parts = line.split_whitespace();
                    let sha = parts.next()?;
                    let name = parts.next()?;
                    (name == ref_name).then(|| sha.to_owned())
                }) {
                    found = Some(sha_hit);
                    break;
                }
            }
            found
        };
        (Some(branch), false, sha)
    } else {
        (None, true, Some(head_trim.to_owned()))
    };

    let short_sha = commit_sha
        .as_deref()
        .map(|s| s.chars().take(7).collect::<String>());

    Ok(CachedNativePayload {
        files_scanned: 2,
        bytes_read,
        truncated: false,
        exit_code: 0,
        data: json!({
            "is_git_repo": true,
            "branch": branch,
            "detached": detached,
            "head_sha": commit_sha,
            "short_sha": short_sha,
        }),
    })
}

#[allow(clippy::too_many_arguments)]
fn run_repo_overview(
    target: &Path,
    workspace_root: &Path,
    extensions: &[String],
    respect_gitignore: bool,
    include_hidden: bool,
    top_n: usize,
    consistency: CacheConsistencyMode,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<(CachedNativePayload, Vec<PathBuf>), CliError> {
    let git_payload = run_repo_inspect(target, workspace_root)?;
    let (counts_payload, deps) = run_count_lines(
        target,
        workspace_root,
        extensions,
        respect_gitignore,
        include_hidden,
        Some(top_n),
        consistency,
        deadline,
        cancellation,
    )?;

    // Also compute extension counts in one fast walk if no extension filter was passed,
    // or summarize directly from counts_payload.
    let mut ext_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let mut builder = WalkBuilder::new(target);
    builder
        .hidden(!include_hidden)
        .git_ignore(respect_gitignore)
        .git_global(respect_gitignore)
        .git_exclude(respect_gitignore)
        .ignore(respect_gitignore)
        .parents(respect_gitignore)
        .threads(1);
    for entry in builder.build().flatten() {
        check_control(cancellation, deadline)?;
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if !WorkspaceGuard::dir_entry_within_root(&entry, workspace_root) {
            continue;
        }
        if !has_matching_ext(entry.path(), extensions) {
            continue;
        }
        let ext = entry
            .path()
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_else(|| "(none)".into());
        *ext_counts.entry(ext).or_insert(0) += 1;
    }
    let mut ext_vec: Vec<(String, usize)> = ext_counts.into_iter().collect();
    ext_vec.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    ext_vec.truncate(20);
    let ext_json: Vec<Value> = ext_vec
        .into_iter()
        .map(|(ext, files)| json!({ "ext": ext, "files": files }))
        .collect();

    Ok((
        CachedNativePayload {
            files_scanned: counts_payload.files_scanned,
            bytes_read: counts_payload.bytes_read + git_payload.bytes_read,
            truncated: counts_payload.truncated,
            exit_code: 0,
            data: json!({
                "git": git_payload.data,
                "total_files": counts_payload.data["total_files"],
                "total_lines": counts_payload.data["total_lines"],
                "total_bytes": counts_payload.data["total_bytes"],
                "extensions": ext_json,
                "top_files": counts_payload.data["top_files"],
            }),
        },
        deps,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    fn temp_ws(label: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aer-native-test-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    #[test]
    fn workspace_guard_blocks_external_paths() {
        let ws = temp_ws("guard");
        let outside = temp_ws("outside");
        fs::write(outside.join("secret.txt"), b"nope").unwrap();

        let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
        let err = guard
            .authorize_path(None, Some(&outside.join("secret.txt")))
            .unwrap_err();
        assert_eq!(err.category, ErrorCategory::AuthorizationRejected);

        let _ = fs::remove_dir_all(&ws);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn native_search_count_read_and_log_query_match_ground_truth() {
        let ws = temp_ws("ops");
        fs::create_dir_all(ws.join("src")).unwrap();
        fs::write(
            ws.join("src/alpha.rs"),
            "fn alpha() {\n    let x = 1;\n}\n// marker_one\n",
        )
        .unwrap();
        fs::write(
            ws.join("src/beta.rs"),
            "fn beta() {}\n// marker_one\n// marker_two\n",
        )
        .unwrap();
        fs::write(
            ws.join("access.log"),
            "ts=1 status=200 ip=10.0.0.1 path=/ok\n\
             ts=2 status=500 ip=10.0.0.2 path=/err\n\
             ts=3 status=500 ip=10.0.0.2 path=/err\n\
             ts=4 status=500 ip=10.0.0.3 path=/other\n",
        )
        .unwrap();

        let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
        let cache = AdaptiveCache::new(4 * 1024 * 1024);
        let token = CancellationToken::default();
        let mut opts = NativeExecOptions::default();
        assert_eq!(opts.consistency, CacheConsistencyMode::Strict);
        opts.consistency = CacheConsistencyMode::WatcherAssisted;

        // Multi-pattern search (cold then warm).
        let search_op = NativeOp::SearchText {
            path: Some("src".into()),
            cwd: None,
            pattern: None,
            patterns: vec!["marker_one".into(), "marker_two".into()],
            fixed_strings: true,
            case_insensitive: false,
            respect_gitignore: true,
            include_hidden: false,
            count_only: true,
            files_only: false,
            max_matches: 100,
            extensions: vec!["rs".into()],
            context_lines: 0,
        };
        let r1 = execute_native_op(&search_op, &guard, Some(&cache), &opts, &token).unwrap();
        assert_eq!(r1.decision.cache_status, CacheStatus::Miss);
        assert_eq!(r1.data["total_matching_lines"], 3);

        // On macOS FSEvents, delayed events from the initial fixture writes above
        // can arrive right as the workspace watcher attaches, causing AER's
        // fail-closed generation barrier to reject the first cache commit/lookup.
        // Once those initial fixture events drain, a repeated query must hit.
        let mut r2 = execute_native_op(&search_op, &guard, Some(&cache), &opts, &token).unwrap();
        assert_eq!(r2.data["total_matching_lines"], 3);
        for _ in 0..8 {
            if r2.decision.cache_status == CacheStatus::Hit {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
            r2 = execute_native_op(&search_op, &guard, Some(&cache), &opts, &token).unwrap();
            assert_eq!(r2.data["total_matching_lines"], 3);
        }
        assert_eq!(r2.decision.cache_status, CacheStatus::Hit);

        // Log query top IPs for status=500.
        let log_op = NativeOp::LogQuery {
            path: Some("access.log".into()),
            cwd: None,
            pattern: Some("status=500".into()),
            fixed_strings: true,
            case_insensitive: false,
            extract_field: Some("ip".into()),
            extract_fields: Vec::new(),
            extract_regex: None,
            top_k: 3,
            max_samples: 5,
            extensions: vec![],
        };
        let lr = execute_native_op(&log_op, &guard, Some(&cache), &opts, &token).unwrap();
        assert_eq!(lr.data["matched_lines"], 3);
        assert_eq!(lr.data["top_values"][0]["value"], "10.0.0.2");
        assert_eq!(lr.data["top_values"][0]["count"], 2);

        // Count lines + top_n.
        let cl = execute_native_op(
            &NativeOp::CountLines {
                path: Some("src".into()),
                cwd: None,
                extensions: vec!["rs".into()],
                respect_gitignore: true,
                include_hidden: false,
                top_n: Some(2),
            },
            &guard,
            Some(&cache),
            &opts,
            &token,
        )
        .unwrap();
        assert_eq!(cl.data["total_lines"], 7);
        assert_eq!(cl.data["top_files"][0]["file"], "alpha.rs");
        assert_eq!(cl.data["top_files"][0]["lines"], 4);

        let _ = fs::remove_dir_all(&ws);
    }
}
