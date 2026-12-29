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
    fs::{self, File},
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
use memchr::{memchr, memchr_iter};
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    cache::{AdaptiveCache, CacheKey, CacheStatus},
    error::{CliError, ErrorCategory},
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
/// Maximum parallel walker threads for multi-file native operations.
const MAX_WALK_THREADS: usize = 16;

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
        /// Extract frequency counts of `key=value` tokens (e.g. `"ip"`, `"path"`, `"status"`).
        extract_field: Option<String>,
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
    20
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
    pub config_digest: String,
}

impl Default for NativeExecOptions {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_NATIVE_TIMEOUT_MS,
            max_output_bytes: DEFAULT_NATIVE_MAX_OUTPUT_BYTES,
            fresh: false,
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

    let (target_path, workspace_root, single_file_check, extra_deps) =
        resolve_op_target(op, guard)?;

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
        let res = cache.get_or_compute::<_, CliError>(
            key,
            opts.fresh,
            single_file_check.as_deref(),
            &extra_deps,
            || {
                let payload = run_op_uncached(
                    op,
                    &target_path,
                    &workspace_root,
                    max_output,
                    deadline,
                    cancellation,
                )?;
                serde_json::to_vec(&payload).map_err(|err| {
                    CliError::new(
                        ErrorCategory::IoError,
                        format!("failed to serialize native op cache payload: {err}"),
                    )
                })
            },
        )?;
        let (bytes, cache_status) = res;
        let payload: CachedNativePayload = serde_json::from_slice(&bytes).map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("corrupt native op cache payload: {err}"),
            )
        })?;
        let decision = plan_native_decision(true, cache_status);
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

    let payload = run_op_uncached(
        op,
        &target_path,
        &workspace_root,
        max_output,
        deadline,
        cancellation,
    )?;
    let decision = plan_native_decision(
        caps.cacheable,
        if opts.fresh {
            CacheStatus::Bypassed
        } else {
            CacheStatus::Disabled
        },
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

fn resolve_op_target(
    op: &NativeOp,
    guard: &WorkspaceGuard,
) -> Result<(PathBuf, PathBuf, Option<PathBuf>, Vec<PathBuf>), CliError> {
    match op {
        NativeOp::Pwd { cwd } => {
            let (p, ws) = guard.authorize_path(cwd.as_deref().map(Path::new), None)?;
            Ok((p, ws, None, Vec::new()))
        }
        NativeOp::PathInfo { path, cwd } => {
            let (p, ws) =
                guard.authorize_path(cwd.as_deref().map(Path::new), Some(Path::new(path)))?;
            Ok((p, ws, None, Vec::new()))
        }
        NativeOp::Stat { path, cwd }
        | NativeOp::ReadFile { path, cwd, .. }
        | NativeOp::TextTransform { path, cwd, .. } => {
            let (p, ws) =
                guard.authorize_path(cwd.as_deref().map(Path::new), Some(Path::new(path)))?;
            let single = p.is_file().then(|| p.clone());
            Ok((p, ws, single, Vec::new()))
        }
        NativeOp::ListDir { path, cwd, .. }
        | NativeOp::FindFiles { path, cwd, .. }
        | NativeOp::SearchText { path, cwd, .. }
        | NativeOp::CountLines { path, cwd, .. }
        | NativeOp::LogQuery { path, cwd, .. } => {
            let (p, ws) = guard.authorize_path(
                cwd.as_deref().map(Path::new),
                path.as_deref().map(Path::new),
            )?;
            let single = p.is_file().then(|| p.clone());
            let mut deps = Vec::new();
            let gi = ws.join(".gitignore");
            if gi.is_file() {
                deps.push(gi);
            }
            Ok((p, ws, single, deps))
        }
        NativeOp::RepoInspect { cwd } => {
            let (p, ws) = guard.authorize_path(cwd.as_deref().map(Path::new), None)?;
            let mut deps = Vec::new();
            if let Some(git_dir) = find_git_dir(&p, &ws) {
                deps.push(git_dir.join("HEAD"));
                deps.push(git_dir.join("packed-refs"));
            }
            Ok((p, ws, None, deps))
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
    let mut file = File::open(path).map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to open {}: {err}", path.display()),
        )
    })?;
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.read_to_end(&mut buf).map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to read {}: {err}", path.display()),
        )
    })?;
    Ok(buf)
}

fn run_op_uncached(
    op: &NativeOp,
    target: &Path,
    workspace_root: &Path,
    max_output: usize,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<CachedNativePayload, CliError> {
    match op {
        NativeOp::Pwd { .. } => Ok(CachedNativePayload {
            files_scanned: 0,
            bytes_read: 0,
            truncated: false,
            exit_code: 0,
            data: json!({
                "cwd": strip_verbatim(target),
                "workspace_root": strip_verbatim(workspace_root),
            }),
        }),
        NativeOp::PathInfo { .. } => {
            let meta = fs::metadata(target).ok();
            Ok(CachedNativePayload {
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
            })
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
                && let Ok(mut f) = File::open(target)
            {
                let mut sample = [0u8; 4096];
                if let Ok(n) = f.read(&mut sample) {
                    bytes_read = n as u64;
                    sample_binary = Some(is_probably_binary(&sample[..n]));
                }
            }
            Ok(CachedNativePayload {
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
            })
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
                let meta = entry.metadata().ok();
                let kind = match &meta {
                    Some(m) if m.is_dir() => "dir",
                    Some(m) if m.is_file() => "file",
                    _ => "other",
                };
                let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                entries.push((name, kind, size));
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let total = entries.len();
            let truncated = total > limit;
            entries.truncate(limit);
            let formatted: Vec<Value> = entries
                .into_iter()
                .map(|(name, kind, size)| json!({ "name": name, "kind": kind, "size": size }))
                .collect();
            Ok(CachedNativePayload {
                files_scanned: total,
                bytes_read: 0,
                truncated,
                exit_code: 0,
                data: json!({
                    "dir": strip_verbatim(target),
                    "total_entries": total,
                    "entries": formatted,
                }),
            })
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
            max_output,
            deadline,
            cancellation,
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
        ),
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
            deadline,
            cancellation,
        ),
        NativeOp::LogQuery {
            pattern,
            fixed_strings,
            case_insensitive,
            extract_field,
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
            extract_regex.as_deref(),
            (*top_k).clamp(1, 100),
            (*max_samples).clamp(0, 200),
            extensions,
            deadline,
            cancellation,
        ),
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
        ),
        NativeOp::RepoInspect { .. } => run_repo_inspect(target, workspace_root),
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
) -> Result<CachedNativePayload, CliError> {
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
) -> Result<CachedNativePayload, CliError> {
    let re = match pattern {
        Some(p) if !p.is_empty() => Some(
            RegexBuilder::new(p)
                .case_insensitive(cfg!(windows))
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
        .threads(
            std::thread::available_parallelism()
                .map(|n| n.get().min(MAX_WALK_THREADS))
                .unwrap_or(4),
        );

    let results: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let scanned = Arc::new(AtomicUsize::new(0));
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
        let scanned = Arc::clone(&scanned);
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
            flusher.local.push(rel);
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
    let total_matched = files.len();
    let truncated = total_matched > max_results;
    files.truncate(max_results);

    Ok(CachedNativePayload {
        files_scanned: scanned.load(Ordering::Relaxed),
        bytes_read: 0,
        truncated,
        exit_code: 0,
        data: json!({
            "root": strip_verbatim(target),
            "total_matched": total_matched,
            "files": files,
        }),
    })
}

enum SearchMatcher {
    MultiLiteral(aho_corasick::AhoCorasick),
    SingleRegex(regex::Regex),
}

#[derive(Clone)]
struct MatchHit {
    file: String,
    line_number: usize,
    line: String,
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
    max_output: usize,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<CachedNativePayload, CliError> {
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

    let matcher = if fixed_strings || all_pats.len() > 1 {
        let ac = AhoCorasickBuilder::new()
            .ascii_case_insensitive(case_insensitive)
            .match_kind(MatchKind::LeftmostFirst)
            .build(&all_pats)
            .map_err(|err| {
                CliError::new(
                    ErrorCategory::InvalidRequest,
                    format!("failed to compile literal search patterns: {err}"),
                )
            })?;
        Arc::new(SearchMatcher::MultiLiteral(ac))
    } else {
        let re = RegexBuilder::new(&all_pats[0])
            .case_insensitive(case_insensitive)
            .build()
            .map_err(|err| {
                CliError::new(
                    ErrorCategory::InvalidRequest,
                    format!("invalid search regex `{}`: {err}", all_pats[0]),
                )
            })?;
        Arc::new(SearchMatcher::SingleRegex(re))
    };

    let files_scanned = Arc::new(AtomicUsize::new(0));
    let bytes_read = Arc::new(AtomicUsize::new(0));
    let aborted = Arc::new(AtomicBool::new(false));
    let hits: Arc<Mutex<Vec<MatchHit>>> = Arc::new(Mutex::new(Vec::new()));
    let file_counts: Arc<Mutex<Vec<(String, usize)>>> = Arc::new(Mutex::new(Vec::new()));
    let pattern_counts: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(vec![0usize; all_pats.len()]));

    let scan_one = |path: &Path,
                    base: &Path,
                    scratch: &mut Vec<u8>,
                    local_hits: &mut Vec<MatchHit>,
                    local_files: &mut Vec<(String, usize)>,
                    local_pat_counts: &mut [usize]| {
        scratch.clear();
        let Ok(file) = File::open(path) else {
            return;
        };
        let Ok(n) = file.take(MAX_NATIVE_FILE_BYTES + 1).read_to_end(scratch) else {
            return;
        };
        if n == 0 || (n as u64) > MAX_NATIVE_FILE_BYTES {
            return;
        }
        files_scanned.fetch_add(1, Ordering::Relaxed);
        bytes_read.fetch_add(n, Ordering::Relaxed);

        match matcher.as_ref() {
            SearchMatcher::MultiLiteral(ac) => {
                // Zero-allocation SIMD fast-reject directly on raw bytes BEFORE
                // binary probe, UTF-8 decoding, or path formatting!
                if ac.find(scratch.as_slice()).is_none() {
                    return;
                }
                if is_probably_binary(scratch) {
                    return;
                }
                let text = String::from_utf8_lossy(scratch);
                let rel = rel_display(path, base);
                let mut matched_in_file = 0usize;
                for (idx, line) in text.lines().enumerate() {
                    let mut line_matched = false;
                    let mut seen_pats = [false; 64];
                    for mat in ac.find_iter(line.as_bytes()) {
                        let pid = mat.pattern().as_usize();
                        if pid < seen_pats.len() {
                            if !seen_pats[pid] {
                                seen_pats[pid] = true;
                                local_pat_counts[pid] += 1;
                            }
                        } else if pid < local_pat_counts.len() {
                            local_pat_counts[pid] += 1;
                        }
                        line_matched = true;
                    }
                    if line_matched {
                        matched_in_file += 1;
                        if !count_only && !files_only && local_hits.len() < max_matches {
                            let clipped = if line.len() > 500 {
                                let end = line.floor_char_boundary(500);
                                format!("{}...", &line[..end])
                            } else {
                                line.to_owned()
                            };
                            local_hits.push(MatchHit {
                                file: rel.clone(),
                                line_number: idx + 1,
                                line: clipped,
                            });
                        }
                    }
                }
                if matched_in_file > 0 {
                    local_files.push((rel, matched_in_file));
                }
            }
            SearchMatcher::SingleRegex(re) => {
                if is_probably_binary(scratch) {
                    return;
                }
                let text = String::from_utf8_lossy(scratch);
                if !re.is_match(&text) {
                    return;
                }
                let rel = rel_display(path, base);
                let mut matched_in_file = 0usize;
                for (idx, line) in text.lines().enumerate() {
                    if re.is_match(line) {
                        matched_in_file += 1;
                        local_pat_counts[0] += 1;
                        if !count_only && !files_only && local_hits.len() < max_matches {
                            let clipped = if line.len() > 500 {
                                let end = line.floor_char_boundary(500);
                                format!("{}...", &line[..end])
                            } else {
                                line.to_owned()
                            };
                            local_hits.push(MatchHit {
                                file: rel.clone(),
                                line_number: idx + 1,
                                line: clipped,
                            });
                        }
                    }
                }
                if matched_in_file > 0 {
                    local_files.push((rel, matched_in_file));
                }
            }
        }
    };

    if target.is_file() {
        let mut scratch = Vec::with_capacity(64 * 1024);
        let mut lh = Vec::new();
        let mut lf = Vec::new();
        let mut lp = vec![0usize; all_pats.len()];
        let base = target.parent().unwrap_or(workspace_root);
        scan_one(target, base, &mut scratch, &mut lh, &mut lf, &mut lp);
        hits.lock().unwrap().append(&mut lh);
        file_counts.lock().unwrap().append(&mut lf);
        let mut pc = pattern_counts.lock().unwrap();
        for (dst, src) in pc.iter_mut().zip(lp.iter()) {
            *dst += *src;
        }
    } else {
        let mut builder = WalkBuilder::new(target);
        builder
            .hidden(!include_hidden)
            .git_ignore(respect_gitignore)
            .git_global(respect_gitignore)
            .git_exclude(respect_gitignore)
            .ignore(respect_gitignore)
            .parents(respect_gitignore)
            .threads(
                std::thread::available_parallelism()
                    .map(|n| n.get().min(MAX_WALK_THREADS))
                    .unwrap_or(4),
            );

        let root_arc = Arc::new(workspace_root.to_path_buf());
        let target_arc = Arc::new(target.to_path_buf());
        let exts_arc = Arc::new(extensions.to_vec());
        let cancel = cancellation.clone();
        let pat_len = all_pats.len();

        struct SearchFlusher {
            hits: Vec<MatchHit>,
            files: Vec<(String, usize)>,
            pat_counts: Vec<usize>,
            shared_hits: Arc<Mutex<Vec<MatchHit>>>,
            shared_files: Arc<Mutex<Vec<(String, usize)>>>,
            shared_pats: Arc<Mutex<Vec<usize>>>,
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
            }
        }

        builder.build_parallel().run(|| {
            let mut flusher = SearchFlusher {
                hits: Vec::new(),
                files: Vec::new(),
                pat_counts: vec![0usize; pat_len],
                shared_hits: Arc::clone(&hits),
                shared_files: Arc::clone(&file_counts),
                shared_pats: Arc::clone(&pattern_counts),
            };
            let mut scratch = Vec::with_capacity(64 * 1024);
            let root_arc = Arc::clone(&root_arc);
            let target_arc = Arc::clone(&target_arc);
            let exts_arc = Arc::clone(&exts_arc);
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
                if !dent.file_type().is_some_and(|t| t.is_file()) {
                    return ignore::WalkState::Continue;
                }
                let path = dent.path();
                if !WorkspaceGuard::dir_entry_within_root(&dent, &root_arc) {
                    return ignore::WalkState::Skip;
                }
                if !has_matching_ext(path, &exts_arc) {
                    return ignore::WalkState::Continue;
                }
                scan_one(
                    path,
                    &target_arc,
                    &mut scratch,
                    &mut flusher.hits,
                    &mut flusher.files,
                    &mut flusher.pat_counts,
                );
                ignore::WalkState::Continue
            })
        });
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
            if emitted.len() >= max_matches
                || approx_bytes + h.line.len() + h.file.len() + 32 > max_output
            {
                truncated = true;
                break;
            }
            approx_bytes += h.line.len() + h.file.len() + 32;
            emitted.push(json!({
                "file": h.file,
                "line": h.line_number,
                "text": h.line,
            }));
        }
        json!({
            "total_matching_lines": total_matching_lines,
            "total_matching_files": total_matching_files,
            "pattern_counts": by_pattern,
            "matches": emitted,
        })
    };

    Ok(CachedNativePayload {
        files_scanned: files_scanned.load(Ordering::Relaxed),
        bytes_read: bytes_read.load(Ordering::Relaxed) as u64,
        truncated,
        exit_code: if total_matching_lines > 0 { 0 } else { 1 },
        data,
    })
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
    let lines: Vec<&str> = text.lines().collect();
    let total_lines = lines.len();
    let start = start_line.unwrap_or(1).max(1);
    let end = end_line.unwrap_or(total_lines).min(total_lines);

    let mut out = String::new();
    let mut returned = 0usize;
    let mut truncated = false;
    if start <= end && total_lines > 0 {
        for (idx, line) in lines[(start - 1)..end].iter().enumerate() {
            let lineno = start + idx;
            let piece = if line_numbers {
                format!("{lineno}: {line}\n")
            } else {
                format!("{line}\n")
            };
            if out.len() + piece.len() > max_output {
                truncated = true;
                break;
            }
            out.push_str(&piece);
            returned += 1;
        }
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
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<CachedNativePayload, CliError> {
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
        return Ok(CachedNativePayload {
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
        });
    }

    let mut builder = WalkBuilder::new(target);
    builder
        .hidden(!include_hidden)
        .git_ignore(respect_gitignore)
        .git_global(respect_gitignore)
        .git_exclude(respect_gitignore)
        .ignore(respect_gitignore)
        .parents(respect_gitignore)
        .threads(
            std::thread::available_parallelism()
                .map(|n| n.get().min(MAX_WALK_THREADS))
                .unwrap_or(4),
        );

    let per_file: Arc<Mutex<Vec<(String, usize, usize)>>> = Arc::new(Mutex::new(Vec::new()));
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
        let mut scratch = Vec::with_capacity(64 * 1024);
        let total_lines = Arc::clone(&total_lines);
        let total_bytes = Arc::clone(&total_bytes);
        let files_scanned = Arc::clone(&files_scanned);
        let aborted = Arc::clone(&aborted);
        let root_arc = Arc::clone(&root_arc);
        let target_arc = Arc::clone(&target_arc);
        let exts_arc = Arc::clone(&exts_arc);
        let cancel = cancel.clone();

        Box::new(move |entry| {
            if cancel.is_cancelled() || Instant::now() >= deadline {
                aborted.store(true, Ordering::Relaxed);
                return ignore::WalkState::Quit;
            }
            let Ok(dent) = entry else {
                return ignore::WalkState::Continue;
            };
            if !dent.file_type().is_some_and(|t| t.is_file()) {
                return ignore::WalkState::Continue;
            }
            let path = dent.path();
            if !WorkspaceGuard::dir_entry_within_root(&dent, &root_arc) {
                return ignore::WalkState::Skip;
            }
            if !has_matching_ext(path, &exts_arc) {
                return ignore::WalkState::Continue;
            }
            scratch.clear();
            let Ok(file) = File::open(path) else {
                return ignore::WalkState::Continue;
            };
            let Ok(n) = file
                .take(MAX_NATIVE_FILE_BYTES + 1)
                .read_to_end(&mut scratch)
            else {
                return ignore::WalkState::Continue;
            };
            if (n as u64) > MAX_NATIVE_FILE_BYTES {
                return ignore::WalkState::Continue;
            }
            let lines = memchr_iter(b'\n', &scratch).count();
            total_lines.fetch_add(lines, Ordering::Relaxed);
            total_bytes.fetch_add(n, Ordering::Relaxed);
            files_scanned.fetch_add(1, Ordering::Relaxed);
            flusher
                .local
                .push((rel_display(path, &target_arc), lines, n));
            ignore::WalkState::Continue
        })
    });

    if aborted.load(Ordering::Relaxed) {
        check_control(cancellation, deadline)?;
    }

    let mut items = per_file.lock().unwrap().clone();
    let count = items.len();
    let top_files = if let Some(n) = top_n {
        items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        items
            .into_iter()
            .take(n.clamp(1, 200))
            .map(|(f, l, b)| json!({ "file": f, "lines": l, "bytes": b }))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };

    Ok(CachedNativePayload {
        files_scanned: files_scanned.load(Ordering::Relaxed),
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
    })
}

#[allow(clippy::too_many_arguments)]
fn run_log_query(
    target: &Path,
    workspace_root: &Path,
    pattern: Option<&str>,
    fixed_strings: bool,
    case_insensitive: bool,
    extract_field: Option<&str>,
    extract_regex: Option<&str>,
    top_k: usize,
    max_samples: usize,
    extensions: &[String],
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<CachedNativePayload, CliError> {
    let filter_re = match pattern {
        Some(p) if !p.is_empty() && !fixed_strings => Some(
            RegexBuilder::new(p)
                .case_insensitive(case_insensitive)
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
        Some(r) if !r.is_empty() => Some(RegexBuilder::new(r).build().map_err(|err| {
            CliError::new(
                ErrorCategory::InvalidRequest,
                format!("invalid log_query extract_regex `{r}`: {err}"),
            )
        })?),
        _ => None,
    };

    let field_prefix = extract_field.map(|f| format!("{f}="));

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

    let mut total_lines = 0usize;
    let mut matched_lines = 0usize;
    let mut total_bytes = 0u64;
    let mut freq: HashMap<String, usize> = HashMap::new();
    let mut samples: Vec<String> = Vec::new();

    for file in &files {
        check_control(cancellation, deadline)?;
        let Ok(raw) = read_bounded_file(file) else {
            continue;
        };
        total_bytes += raw.len() as u64;
        if is_probably_binary(&raw) {
            continue;
        }
        let text = String::from_utf8_lossy(&raw);
        for line in text.lines() {
            total_lines += 1;
            let matched = if let Some(ac) = &filter_ac {
                ac.find(line.as_bytes()).is_some()
            } else if let Some(re) = &filter_re {
                re.is_match(line)
            } else {
                true
            };
            if !matched {
                continue;
            }
            matched_lines += 1;
            if samples.len() < max_samples {
                samples.push(line.to_owned());
            }
            if let Some(prefix) = &field_prefix {
                if let Some(pos) = line.find(prefix.as_str()) {
                    let rest = &line[pos + prefix.len()..];
                    let val = rest
                        .split(|c: char| c.is_whitespace() || c == ',' || c == ';' || c == '"')
                        .next()
                        .unwrap_or("");
                    if !val.is_empty() {
                        *freq.entry(val.to_owned()).or_insert(0) += 1;
                    }
                }
            } else if let Some(re) = &extract_re
                && let Some(caps) = re.captures(line)
                && let Some(m) = caps.get(1).or_else(|| caps.get(0))
            {
                *freq.entry(m.as_str().to_owned()).or_insert(0) += 1;
            }
        }
    }

    let mut top: Vec<(String, usize)> = freq.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let top_values: Vec<Value> = top
        .into_iter()
        .take(top_k)
        .map(|(v, c)| json!({ "value": v, "count": c }))
        .collect();

    Ok(CachedNativePayload {
        files_scanned: files.len(),
        bytes_read: total_bytes,
        truncated: matched_lines > samples.len() && max_samples > 0,
        exit_code: 0,
        data: json!({
            "files_scanned": files.len(),
            "total_lines": total_lines,
            "matched_lines": matched_lines,
            "top_values": top_values,
            "samples": samples,
        }),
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
    let mut lines: Vec<&str> = text.lines().collect();

    let result_lines: Vec<String> = match transform {
        "head" => {
            let n = limit.unwrap_or(20);
            lines.into_iter().take(n).map(str::to_owned).collect()
        }
        "tail" => {
            let n = limit.unwrap_or(20);
            let skip = lines.len().saturating_sub(n);
            lines.into_iter().skip(skip).map(str::to_owned).collect()
        }
        "sort" => {
            lines.sort_unstable();
            if reverse {
                lines.reverse();
            }
            let n = limit.unwrap_or(lines.len());
            lines.into_iter().take(n).map(str::to_owned).collect()
        }
        "uniq_count" => {
            let mut map: HashMap<&str, usize> = HashMap::new();
            for l in lines {
                *map.entry(l).or_insert(0) += 1;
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
            lines
                .into_iter()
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

fn find_git_dir(start: &Path, workspace_root: &Path) -> Option<PathBuf> {
    let mut cur = start;
    loop {
        let dot_git = cur.join(".git");
        if dot_git.is_dir() {
            return Some(dot_git);
        }
        if dot_git.is_file()
            && let Ok(content) = fs::read_to_string(&dot_git)
            && let Some(rest) = content.trim().strip_prefix("gitdir:")
        {
            let resolved = cur.join(rest.trim());
            if let Ok(canon) = fs::canonicalize(&resolved)
                && canon.starts_with(workspace_root)
            {
                return Some(canon);
            }
        }
        if cur == workspace_root {
            break;
        }
        cur = cur.parent()?;
    }
    None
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
    let head_raw = fs::read_to_string(&head_path).map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to read .git/HEAD: {err}"),
        )
    })?;
    let head_trim = head_raw.trim();
    let mut bytes_read = head_raw.len() as u64;
    let (branch, detached, commit_sha) = if let Some(ref_name) = head_trim.strip_prefix("ref:") {
        let ref_name = ref_name.trim();
        let branch = ref_name
            .strip_prefix("refs/heads/")
            .unwrap_or(ref_name)
            .to_owned();
        let ref_file = git_dir.join(ref_name);
        let sha = if let Ok(s) = fs::read_to_string(&ref_file) {
            bytes_read += s.len() as u64;
            Some(s.trim().to_owned())
        } else {
            let packed = git_dir.join("packed-refs");
            fs::read_to_string(&packed).ok().and_then(|p| {
                bytes_read += p.len() as u64;
                p.lines().find_map(|line| {
                    let mut parts = line.split_whitespace();
                    let sha = parts.next()?;
                    let name = parts.next()?;
                    (name == ref_name).then(|| sha.to_owned())
                })
            })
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
        let opts = NativeExecOptions::default();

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
        };
        let r1 = execute_native_op(&search_op, &guard, Some(&cache), &opts, &token).unwrap();
        assert_eq!(r1.decision.cache_status, CacheStatus::Miss);
        assert_eq!(r1.data["total_matching_lines"], 3);

        let r2 = execute_native_op(&search_op, &guard, Some(&cache), &opts, &token).unwrap();
        assert_eq!(r2.decision.cache_status, CacheStatus::Hit);
        assert_eq!(r2.data["total_matching_lines"], 3);

        // Log query top IPs for status=500.
        let log_op = NativeOp::LogQuery {
            path: Some("access.log".into()),
            cwd: None,
            pattern: Some("status=500".into()),
            fixed_strings: true,
            case_insensitive: false,
            extract_field: Some("ip".into()),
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
