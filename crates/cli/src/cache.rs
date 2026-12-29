//! Correctness-first, bounded, sharded adaptive cache for explicitly eligible
//! read-only native operations.
//!
//! Consistency model (explicit, verified, and honest):
//! - **Never caches arbitrary external commands, mutating operations, builds,
//!   tests, installs, or network calls.** Only explicitly declared read-only
//!   in-process native operations (`NativeOp`) within operator-approved
//!   workspaces may participate.
//! - **Explicit consistency modes (`CacheConsistencyMode`)**:
//!   - `Strict`: Only serves a cached result when every backing file, directory,
//!     and ignore/git dependency stamp is synchronously re-verified against the
//!     OS (including a racy-mtime SHA-256 content guard for files modified within
//!     the last 2 seconds so same-size, same-timestamp overwrites are caught with
//!     zero sleep). Multi-file walks exceeding `MAX_STRICT_DEP_STAMPS` fail closed
//!     to an uncached fresh scan (`CacheGuarantee::UncachedFresh`).
//!   - `WatcherAssisted`: Serves single-file, `list_dir`, `repo_inspect`, and
//!     small-tree results as `StrictlyValidated`, and serves large multi-file
//!     entries (and bounded in-memory search snapshots) as explicitly labeled
//!     `WatcherAssistedEventual` ONLY when a live healthy OS watcher has matching
//!     monotonic generation, verified ignore/git dependency stamps, and bounded TTL.
//!   - `Bypass`: Always executes fresh (`CacheGuarantee::UncachedFresh`).
//! - **Global monotonic generation counter**: Recreating a watcher after an
//!   overflow or error allocates a strictly greater generation than any prior
//!   watcher, eliminating generation-reuse collisions.
//! - **Cancellable, race-free singleflight**: Waiting followers poll
//!   `CancellationToken` and deadline while waiting, and reject torn, cancelled,
//!   or pre-mutation leader results.
//! - **Complete bounded memory accounting**: Accounts for payload bytes, key and
//!   dependency metadata overhead, bounded in-memory search snapshots, and hard
//!   caps on watched workspaces and concurrent in-flight keys.

use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    fs::{self, File},
    hash::{Hash, Hasher},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use aer_runtime::CancellationToken;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Number of independent cache shards (minimizes cross-thread lock contention).
pub const CACHE_SHARDS: usize = 16;
/// Default total memory cap across all shards and snapshots (64 MiB).
pub const DEFAULT_MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// Hard ceiling on a single cached payload (4 MiB).
pub const MAX_SINGLE_ENTRY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum TTL for watcher-backed multi-file entries before re-verification.
pub const MAX_WATCHED_ENTRY_TTL: Duration = Duration::from_secs(30);
/// Maximum number of files/dirs synchronously verified in `Strict` mode.
pub const MAX_STRICT_DEP_STAMPS: usize = 128;
/// Maximum simultaneous watched workspace roots.
pub const MAX_WATCHED_WORKSPACES: usize = 32;
/// Maximum simultaneous singleflight in-flight keys.
pub const MAX_INFLIGHT_KEYS: usize = 256;
/// Maximum size of a file eligible for racy-mtime SHA-256 verification (256 KiB).
const MAX_RACY_HASH_BYTES: u64 = 256 * 1024;
/// Filesystem timestamp race window (mirrors Git's racy-index protection).
const RACY_MTIME_WINDOW: Duration = Duration::from_secs(2);
/// Maximum total memory allocated to in-memory workspace search snapshots (24 MiB).
pub const MAX_SEARCH_SNAPSHOT_TOTAL_BYTES: usize = 24 * 1024 * 1024;
/// Maximum single file size retained inside an in-memory search snapshot (128 KiB).
pub const MAX_SNAPSHOT_FILE_BYTES: usize = 128 * 1024;
/// Maximum dirty individual file paths tracked for incremental snapshot refresh.
const MAX_DIRTY_PATHS: usize = 64;

/// Caller/operator-configured consistency policy for read-only native cache lookups.
///
/// Strength order (weakest -> strongest): `WatcherAssisted < Strict < Bypass`.
/// An operator-mandated consistency floor cannot be weakened by a per-request parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheConsistencyMode {
    /// Only serve cached results when every backing file/dir dependency is
    /// synchronously verified against the OS (plus racy-mtime content hashing).
    /// Large multi-file walks that cannot be cheaply validated bypass the cache
    /// unless accelerated by a strictly verified persistent index.
    #[default]
    Strict,
    /// Synchronous strict validation for single-file, `list_dir`, `repo_inspect`,
    /// and small trees; explicitly labeled watcher-assisted eventual caching for
    /// large multi-file walks when a healthy live OS watcher is active.
    WatcherAssisted,
    /// Always bypass cache and compute fresh.
    Bypass,
}

impl CacheConsistencyMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "strict" => Some(Self::Strict),
            "watcher_assisted" | "watcher" | "adaptive" => Some(Self::WatcherAssisted),
            "bypass" | "fresh" | "none" => Some(Self::Bypass),
            _ => None,
        }
    }

    pub fn from_env() -> Self {
        std::env::var("AER_CACHE_CONSISTENCY")
            .ok()
            .and_then(|v| Self::parse(&v))
            .unwrap_or(Self::Strict)
    }

    pub fn strength(self) -> u8 {
        match self {
            Self::WatcherAssisted => 0,
            Self::Strict => 1,
            Self::Bypass => 2,
        }
    }

    /// Enforce monotonic non-weakening against an operator-mandated policy floor.
    /// Requests may match or strengthen (`WatcherAssisted -> Strict -> Bypass`),
    /// never weaken.
    pub fn enforce_policy(policy: Self, requested: Option<Self>) -> Result<Self, String> {
        match requested {
            None => Ok(policy),
            Some(req) if req.strength() >= policy.strength() => Ok(req),
            Some(req) => Err(format!(
                "requested cache consistency `{}` weakens operator-mandated policy `{}`",
                req.as_str(),
                policy.as_str()
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::WatcherAssisted => "watcher_assisted",
            Self::Bypass => "bypass",
        }
    }
}

/// Explicit consistency guarantee actually achieved for one operation receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheGuarantee {
    /// Every backing file/dir/ignore/ref dependency was synchronously verified
    /// against OS state (with racy-mtime content digest protection).
    StrictlyValidated,
    /// Result came from an immutable content-addressed snapshot.
    ImmutableSnapshot,
    /// Result came from a bounded, live-watcher-backed cache entry with matching
    /// monotonic generation and verified dependency stamps (eventual against
    /// out-of-band external writes until OS watcher delivery).
    WatcherAssistedEventual,
    /// Result was freshly computed without relying on a cached entry.
    UncachedFresh,
}

/// High-fidelity OS metadata + identity + optional racy-mtime content stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub readonly: bool,
    pub is_symlink: bool,
    pub file_type_tag: u8,
    pub platform_id: PlatformFileId,
    pub content_hash: Option<[u8; 32]>,
    /// True when the entry's mtime falls inside the coarse filesystem race window
    /// and cannot be content-hashed (e.g., directories or >256 KiB files).
    /// Strictly fails closed (`matches_current == false`) until outside the race window.
    pub is_racy_unhashed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformFileId {
    pub a: u64,
    pub b: u64,
    pub c: u64,
}

impl FileStamp {
    /// Capture a metadata + identity stamp, automatically computing a SHA-256
    /// content digest for small regular files whose `modified` time falls inside
    /// the coarse filesystem timestamp race window (`<= 2s` old or unavailable).
    pub fn of(path: &Path) -> Option<Self> {
        Self::capture(path, false)
    }

    /// Capture a stamp, optionally forcing a SHA-256 content hash for small
    /// regular files (used when verifying against a previously racy stamp).
    fn capture(path: &Path, force_content_hash: bool) -> Option<Self> {
        let sym_meta = fs::symlink_metadata(path).ok()?;
        let is_symlink = sym_meta.file_type().is_symlink();
        let meta = if is_symlink {
            fs::metadata(path).ok()?
        } else {
            sym_meta
        };

        let len = meta.len();
        let modified = meta.modified().ok();
        let created = meta.created().ok();
        let readonly = meta.permissions().readonly();
        let file_type_tag = if meta.is_file() {
            1
        } else if meta.is_dir() {
            2
        } else {
            3
        };
        let (platform_id, change_time_racy_or_unreliable) = platform_file_id_and_racy(path, &meta);

        let is_racy = change_time_racy_or_unreliable
            || match modified {
                None => true,
                Some(m) => match SystemTime::now().duration_since(m) {
                    Ok(age) => age <= RACY_MTIME_WINDOW,
                    // Future timestamp (clock skew) is treated as racy.
                    Err(_) => true,
                },
            };

        let content_hash = if file_type_tag == 1
            && len <= MAX_RACY_HASH_BYTES
            && (force_content_hash || is_racy)
        {
            hash_small_file(path, len)
        } else {
            None
        };

        let is_racy_unhashed = is_racy && content_hash.is_none();

        Some(Self {
            len,
            modified,
            created,
            readonly,
            is_symlink,
            file_type_tag,
            platform_id,
            content_hash,
            is_racy_unhashed,
        })
    }

    /// Verify that `path` still matches this recorded stamp strictly.
    pub fn matches_current(&self, path: &Path) -> bool {
        if self.is_racy_unhashed {
            return false;
        }
        let force_hash = self.content_hash.is_some();
        let Some(cur) = Self::capture(path, force_hash) else {
            return false;
        };
        if cur.is_racy_unhashed {
            return false;
        }
        if self.len != cur.len
            || self.modified != cur.modified
            || self.created != cur.created
            || self.readonly != cur.readonly
            || self.is_symlink != cur.is_symlink
            || self.file_type_tag != cur.file_type_tag
            || self.platform_id != cur.platform_id
        {
            return false;
        }
        // If either recorded or current stamp computed a content hash (because
        // the file was written within the racy window), require exact hash match.
        match (self.content_hash, cur.content_hash) {
            (Some(a), Some(b)) => a == b,
            (Some(_), None) => false,
            (None, Some(_)) => {
                // Current mtime is racy whereas recorded wasn't -> conservatively miss.
                false
            }
            (None, None) => true,
        }
    }

    /// Verify a symlink target hasn't changed if the entry was a symlink.
    pub fn matches_optional(expected: &Option<Self>, path: &Path) -> bool {
        match expected {
            Some(stamp) => stamp.matches_current(path),
            None => fs::symlink_metadata(path).is_err(),
        }
    }
}

fn platform_file_id_and_racy(path: &Path, meta: &fs::Metadata) -> (PlatformFileId, bool) {
    #[cfg(windows)]
    {
        let _ = meta;
        if let Some(ws) = aer_backend_windows::file_identity::query_file_change_stamp(path) {
            let ct_ns = ws.change_time_unix_ns();
            let now_ns = SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let ct_racy = !ws.change_time_reliable
                || ct_ns <= 0
                || (ct_ns as u128) > now_ns
                || now_ns.saturating_sub(ct_ns as u128) <= RACY_MTIME_WINDOW.as_nanos();
            (
                PlatformFileId {
                    a: ws.volume_serial,
                    b: ws.file_id_lo ^ ws.file_id_hi.rotate_left(17),
                    c: (ws.change_time_100ns as u64) ^ (u64::from(ws.file_attributes) << 32),
                },
                ct_racy,
            )
        } else {
            (PlatformFileId { a: 0, b: 0, c: 0 }, true)
        }
    }
    #[cfg(unix)]
    {
        let _ = path;
        use std::os::unix::fs::MetadataExt;
        let ctime_sec = meta.ctime();
        let ctime_ns = i128::from(ctime_sec)
            .saturating_mul(1_000_000_000)
            .saturating_add(i128::from(meta.ctime_nsec()));
        let now_ns = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let reliable = meta.dev() != 0 && meta.ino() != 0 && ctime_sec > 0;
        let ct_racy = !reliable
            || ctime_ns <= 0
            || (ctime_ns as u128) > now_ns
            || now_ns.saturating_sub(ctime_ns as u128) <= RACY_MTIME_WINDOW.as_nanos();
        (
            PlatformFileId {
                a: meta.dev(),
                b: meta.ino(),
                c: ((ctime_sec as u64) << 16) ^ (meta.ctime_nsec() as u64) ^ u64::from(meta.mode()),
            },
            ct_racy,
        )
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (path, meta);
        (PlatformFileId { a: 0, b: 0, c: 0 }, true)
    }
}

fn hash_small_file(path: &Path, expected_max: u64) -> Option<[u8; 32]> {
    let file = File::open(path).ok()?;
    let mut limited = file.take(expected_max.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut total = 0u64;
    loop {
        let n = limited.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_RACY_HASH_BYTES {
            return None;
        }
        hasher.update(&buf[..n]);
    }
    Some(hasher.finalize().into())
}

/// Cache lookup outcome reported in structured telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheStatus {
    Hit,
    CoalescedHit,
    Miss,
    Bypassed,
    Disabled,
}

/// Snapshot of privacy-preserving cache statistics (contains no paths or data).
#[derive(Debug, Clone, Copy, Serialize)]
pub struct CacheStats {
    pub enabled: bool,
    pub default_consistency: CacheConsistencyMode,
    pub hits: u64,
    pub coalesced_hits: u64,
    pub misses: u64,
    pub invalidations: u64,
    pub evictions: u64,
    pub watched_workspaces: usize,
    pub watcher_overflows: u64,
    pub entries: usize,
    pub search_snapshots: usize,
    pub snapshot_hits: u64,
    pub current_bytes: usize,
    pub max_bytes: usize,
}

/// Dependency-complete cache key for read-only native operations.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub workspace_root: PathBuf,
    pub op_kind: &'static str,
    pub params_hash: u64,
    pub config_hash: u64,
}

impl CacheKey {
    pub fn new(
        workspace_root: PathBuf,
        op_kind: &'static str,
        params_digest: &str,
        config_digest: &str,
    ) -> Self {
        Self {
            workspace_root,
            op_kind,
            params_hash: hash_str(params_digest),
            config_hash: hash_str(config_digest),
        }
    }

    fn shard_index(&self) -> usize {
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        (h.finish() as usize) & (CACHE_SHARDS - 1)
    }

    fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.workspace_root.as_os_str().len()
    }
}

fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Key for a bounded in-memory workspace search snapshot (reused across unseen patterns).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SearchSnapshotKey {
    pub workspace_root: PathBuf,
    pub target_path: PathBuf,
    pub respect_gitignore: bool,
    pub include_hidden: bool,
    pub extensions_hash: u64,
    pub config_hash: u64,
}

impl SearchSnapshotKey {
    pub fn new(
        workspace_root: PathBuf,
        target_path: PathBuf,
        respect_gitignore: bool,
        include_hidden: bool,
        extensions: &[String],
        config_digest: &str,
    ) -> Self {
        let mut ext_key = String::new();
        for e in extensions {
            ext_key.push_str(&e.to_ascii_lowercase());
            ext_key.push('\0');
        }
        Self {
            workspace_root,
            target_path,
            respect_gitignore,
            include_hidden,
            extensions_hash: hash_str(&ext_key),
            config_hash: hash_str(config_digest),
        }
    }
}

/// Compact 64-bit ASCII/raw case-insensitive trigram bloom signature for O(1)
/// candidate-file pruning on unseen literal patterns.
#[inline]
pub fn compute_trigram_mask(bytes: &[u8]) -> u64 {
    if bytes.len() < 3 {
        return 0;
    }
    let mut mask = 0u64;
    let mut w0 = bytes[0].to_ascii_lowercase();
    let mut w1 = bytes[1].to_ascii_lowercase();
    for &raw_b in &bytes[2..] {
        let w2 = raw_b.to_ascii_lowercase();
        let h = ((u32::from(w0) << 16) | (u32::from(w1) << 8) | u32::from(w2))
            .wrapping_mul(2_654_435_761);
        mask |= 1u64 << ((h >> 26) & 63);
        if mask == u64::MAX {
            break;
        }
        w0 = w1;
        w1 = w2;
    }
    mask
}

/// One immutable file entry inside a bounded [`WorkspaceSearchSnapshot`].
#[derive(Debug, Clone)]
pub struct SnapshotFileEntry {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub bytes: Arc<[u8]>,
    pub trigram_mask: u64,
    pub is_binary: bool,
}

/// Bounded in-memory file-content & trigram snapshot of a workspace target,
/// invalidated by workspace watcher generation, ignore stamps, or overflow.
#[derive(Debug, Clone)]
pub struct WorkspaceSearchSnapshot {
    pub workspace_root: PathBuf,
    pub generation: u64,
    pub created_at: Instant,
    pub total_bytes: usize,
    pub files: Vec<SnapshotFileEntry>,
    pub dep_checks: Vec<(PathBuf, Option<FileStamp>)>,
}

struct CacheEntry {
    value: Arc<Vec<u8>>,
    bytes: usize,
    workspace_root: PathBuf,
    generation: u64,
    inserted_at: Instant,
    last_access: u64,
    /// True when every backing file/dir dependency is represented in
    /// `file_check` + `dep_checks` (can serve `StrictlyValidated`).
    strictly_backed: bool,
    /// Optional single-file/dir verification target (re-stated on every lookup).
    file_check: Option<(PathBuf, FileStamp)>,
    /// Extra dependency file/dir stamps (`.gitignore` chain, `.git/HEAD`, resolved ref, etc.).
    dep_checks: Vec<(PathBuf, Option<FileStamp>)>,
}

struct Shard {
    entries: HashMap<CacheKey, CacheEntry>,
    bytes: usize,
}

impl Shard {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
        }
    }

    fn evict_until(&mut self, max_shard_bytes: usize, evictions: &AtomicU64) {
        while self.bytes > max_shard_bytes && !self.entries.is_empty() {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_access)
                .map(|(k, _)| k.clone());
            let Some(victim_key) = victim else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim_key) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
                evictions.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

struct DirtyEvent {
    generation: u64,
    paths: Vec<PathBuf>,
}

struct DirtyTracker {
    /// Bounded monotonic log of in-place file modification events so multiple
    /// snapshots for the same workspace can each read events since their own
    /// `generation` without stealing events from one another.
    events: std::collections::VecDeque<DirtyEvent>,
    /// Highest generation at which a structural change, overflow, or log truncation occurred.
    last_structural_gen: u64,
}

impl DirtyTracker {
    fn new(initial_gen: u64) -> Self {
        Self {
            events: std::collections::VecDeque::new(),
            last_structural_gen: initial_gen,
        }
    }

    fn record_modify(&mut self, generation: u64, paths: Vec<PathBuf>) {
        if paths.is_empty() || paths.len() > MAX_DIRTY_PATHS {
            self.record_structural(generation);
            return;
        }
        self.events.push_back(DirtyEvent { generation, paths });
        while self.events.len() > MAX_DIRTY_PATHS {
            if let Some(evicted) = self.events.pop_front() {
                self.last_structural_gen = self.last_structural_gen.max(evicted.generation);
            }
        }
    }

    fn record_structural(&mut self, generation: u64) {
        self.last_structural_gen = self.last_structural_gen.max(generation);
        self.events.clear();
    }

    /// Return all modified paths strictly after `since_gen` if no structural change
    /// or log truncation occurred after `since_gen`.
    fn modified_since(&self, since_gen: u64) -> Option<Vec<PathBuf>> {
        if self.last_structural_gen > since_gen {
            return None;
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for ev in &self.events {
            if ev.generation > since_gen {
                for p in &ev.paths {
                    if seen.insert(p.clone()) {
                        out.push(p.clone());
                    }
                }
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

struct WorkspaceWatch {
    generation: Arc<AtomicU64>,
    healthy: Arc<AtomicBool>,
    overflows: Arc<AtomicU64>,
    dirty: Arc<Mutex<DirtyTracker>>,
    _watcher: RecommendedWatcher,
}

enum InflightOutcome {
    Valid {
        value: Arc<Vec<u8>>,
        guarantee: CacheGuarantee,
        safe_to_commit: bool,
        generation_at_finish: u64,
    },
    TornOrCancelled,
    Failed(String),
}

struct InflightCall {
    done: Mutex<Option<InflightOutcome>>,
    cvar: Condvar,
}

/// Thread-safe, sharded, correctness-first adaptive cache with live filesystem
/// watcher invalidation, global monotonic generations, cancellable singleflight,
/// and bounded in-memory search snapshots.
pub struct AdaptiveCache {
    enabled: AtomicBool,
    default_consistency: RwLock<CacheConsistencyMode>,
    max_bytes: usize,
    shards: Vec<RwLock<Shard>>,
    watches: Mutex<HashMap<PathBuf, WorkspaceWatch>>,
    snapshots: RwLock<HashMap<SearchSnapshotKey, Arc<WorkspaceSearchSnapshot>>>,
    snapshot_bytes: AtomicUsize,
    inflight: Mutex<HashMap<CacheKey, Arc<InflightCall>>>,
    /// Global monotonic generation counter across ALL watchers and recreations.
    next_generation: Arc<AtomicU64>,
    clock: AtomicU64,
    hits: AtomicU64,
    coalesced_hits: AtomicU64,
    snapshot_hits: AtomicU64,
    misses: AtomicU64,
    invalidations: AtomicU64,
    evictions: AtomicU64,
    watcher_overflows: AtomicU64,
    total_entries: AtomicUsize,
}

impl AdaptiveCache {
    pub fn new(max_bytes: usize) -> Self {
        let disabled_env = std::env::var("AER_DISABLE_CACHE")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let mut shards = Vec::with_capacity(CACHE_SHARDS);
        for _ in 0..CACHE_SHARDS {
            shards.push(RwLock::new(Shard::new()));
        }
        Self {
            enabled: AtomicBool::new(!disabled_env && max_bytes > 0),
            default_consistency: RwLock::new(CacheConsistencyMode::from_env()),
            max_bytes,
            shards,
            watches: Mutex::new(HashMap::new()),
            snapshots: RwLock::new(HashMap::new()),
            snapshot_bytes: AtomicUsize::new(0),
            inflight: Mutex::new(HashMap::new()),
            next_generation: Arc::new(AtomicU64::new(1)),
            clock: AtomicU64::new(1),
            hits: AtomicU64::new(0),
            coalesced_hits: AtomicU64::new(0),
            snapshot_hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            invalidations: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
            watcher_overflows: AtomicU64::new(0),
            total_entries: AtomicUsize::new(0),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        if !enabled {
            self.clear();
        }
    }

    pub fn default_consistency(&self) -> CacheConsistencyMode {
        self.default_consistency
            .read()
            .map(|g| *g)
            .unwrap_or(CacheConsistencyMode::Strict)
    }

    pub fn set_default_consistency(&self, mode: CacheConsistencyMode) {
        if let Ok(mut g) = self.default_consistency.write() {
            *g = mode;
        }
    }

    fn alloc_generation(&self) -> u64 {
        self.next_generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Clear all cached entries and search snapshots across all shards.
    pub fn clear(&self) {
        for shard in &self.shards {
            if let Ok(mut guard) = shard.write() {
                let count = guard.entries.len();
                guard.entries.clear();
                guard.bytes = 0;
                self.total_entries.fetch_sub(
                    count.min(self.total_entries.load(Ordering::Relaxed)),
                    Ordering::Relaxed,
                );
            }
        }
        if let Ok(mut snaps) = self.snapshots.write() {
            snaps.clear();
            self.snapshot_bytes.store(0, Ordering::Release);
        }
        self.invalidations.fetch_add(1, Ordering::Relaxed);
    }

    /// Explicitly invalidate all entries and snapshots belonging to one workspace root.
    pub fn invalidate_workspace(&self, workspace_root: &Path) {
        let new_gen = self.alloc_generation();
        if let Ok(watches) = self.watches.lock()
            && let Some(w) = watches.get(workspace_root)
        {
            w.generation.store(new_gen, Ordering::Release);
            if let Ok(mut d) = w.dirty.lock() {
                d.record_structural(new_gen);
            }
        }
        for shard in &self.shards {
            if let Ok(mut guard) = shard.write() {
                let before = guard.entries.len();
                let mut reclaimed = 0usize;
                guard.entries.retain(|_, e| {
                    let keep = e.workspace_root != workspace_root;
                    if !keep {
                        reclaimed = reclaimed.saturating_add(e.bytes);
                    }
                    keep
                });
                guard.bytes = guard.bytes.saturating_sub(reclaimed);
                let removed = before.saturating_sub(guard.entries.len());
                if removed > 0 {
                    self.total_entries.fetch_sub(
                        removed.min(self.total_entries.load(Ordering::Relaxed)),
                        Ordering::Relaxed,
                    );
                }
            }
        }
        if let Ok(mut snaps) = self.snapshots.write() {
            let mut reclaimed = 0usize;
            snaps.retain(|k, v| {
                let keep = k.workspace_root != workspace_root;
                if !keep {
                    reclaimed = reclaimed.saturating_add(v.total_bytes);
                }
                keep
            });
            self.snapshot_bytes.fetch_sub(
                reclaimed.min(self.snapshot_bytes.load(Ordering::Relaxed)),
                Ordering::AcqRel,
            );
        }
        self.invalidations.fetch_add(1, Ordering::Relaxed);
    }

    /// Synchronously invalidate every tracked workspace (called after an
    /// `aer_execute` subprocess completes so subsequent native queries never
    /// race with delayed OS filesystem watcher notifications).
    pub fn invalidate_all_workspaces(&self) {
        let roots: Vec<PathBuf> = self
            .watches
            .lock()
            .map(|w| w.keys().cloned().collect())
            .unwrap_or_default();
        for root in roots {
            self.invalidate_workspace(&root);
        }
        self.clear();
    }

    /// Deterministic fault-injection seam: simulate a kernel watcher overflow /
    /// rescan-required error on `workspace_root` without relying on OS timing.
    pub fn inject_watcher_overflow(&self, workspace_root: &Path) {
        let new_gen = self.alloc_generation();
        if let Ok(watches) = self.watches.lock()
            && let Some(w) = watches.get(workspace_root)
        {
            w.generation.store(new_gen, Ordering::Release);
            w.healthy.store(false, Ordering::Release);
            w.overflows.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut d) = w.dirty.lock() {
                d.record_structural(new_gen);
            }
        }
        self.watcher_overflows.fetch_add(1, Ordering::Relaxed);
    }

    /// Deterministic fault-injection seam: simulate a concurrent mutation event
    /// on `workspace_root` (bumping generation synchronously).
    pub fn inject_generation_bump(&self, workspace_root: &Path) -> Option<u64> {
        let new_gen = self.alloc_generation();
        let watches = self.watches.lock().ok()?;
        let w = watches.get(workspace_root)?;
        w.generation.store(new_gen, Ordering::Release);
        if let Ok(mut d) = w.dirty.lock() {
            d.record_structural(new_gen);
        }
        Some(new_gen)
    }

    /// Inspect current `(generation, healthy)` state for a watched workspace.
    pub fn workspace_generation(&self, workspace_root: &Path) -> Option<(u64, bool)> {
        let watches = self.watches.lock().ok()?;
        watches.get(workspace_root).map(|w| {
            (
                w.generation.load(Ordering::Acquire),
                w.healthy.load(Ordering::Acquire),
            )
        })
    }

    /// Ensure a live filesystem watcher exists for `workspace_root` and return
    /// `(generation, watcher_healthy)`. If watcher initialization fails or the
    /// watched-workspace cap is reached, returns `(0, false)` so watcher-backed
    /// entries fail closed.
    pub fn ensure_workspace_watch(&self, workspace_root: &Path) -> (u64, bool) {
        let Ok(mut watches) = self.watches.lock() else {
            return (0, false);
        };
        if let Some(existing) = watches.get(workspace_root) {
            let generation = existing.generation.load(Ordering::Acquire);
            let ok = existing.healthy.load(Ordering::Acquire);
            if ok {
                return (generation, true);
            }
            // Previous watcher experienced an error/overflow: record overflow,
            // drop it, and establish a fresh watcher with a strictly GREATER
            // global generation so old entries can NEVER collide.
            let ov = existing.overflows.swap(0, Ordering::AcqRel);
            if ov > 0 {
                self.watcher_overflows.fetch_add(ov, Ordering::Relaxed);
            }
            watches.remove(workspace_root);
        }

        if watches.len() >= MAX_WATCHED_WORKSPACES {
            return (0, false);
        }

        let initial_gen = self.alloc_generation();
        let generation = Arc::new(AtomicU64::new(initial_gen));
        let healthy = Arc::new(AtomicBool::new(true));
        let overflows = Arc::new(AtomicU64::new(0));
        let dirty = Arc::new(Mutex::new(DirtyTracker::new(initial_gen)));

        let gen_cb = Arc::clone(&generation);
        let global_gen_cb = Arc::clone(&self.next_generation);
        let healthy_cb = Arc::clone(&healthy);
        let overflows_cb = Arc::clone(&overflows);
        let dirty_cb = Arc::clone(&dirty);

        let watcher_res =
            notify::recommended_watcher(move |res: notify::Result<Event>| match res {
                Ok(ev) => {
                    if !matches!(ev.kind, EventKind::Access(_)) {
                        let next = global_gen_cb.fetch_add(1, Ordering::AcqRel) + 1;
                        gen_cb.store(next, Ordering::Release);
                        if let Ok(mut d) = dirty_cb.lock() {
                            if ev.need_rescan() {
                                d.record_structural(next);
                                healthy_cb.store(false, Ordering::Release);
                                overflows_cb.fetch_add(1, Ordering::Relaxed);
                            } else if matches!(ev.kind, EventKind::Modify(_))
                                && !ev.paths.is_empty()
                            {
                                d.record_modify(next, ev.paths);
                            } else {
                                d.record_structural(next);
                            }
                        }
                    }
                }
                Err(_) => {
                    let next = global_gen_cb.fetch_add(1, Ordering::AcqRel) + 1;
                    gen_cb.store(next, Ordering::Release);
                    healthy_cb.store(false, Ordering::Release);
                    overflows_cb.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut d) = dirty_cb.lock() {
                        d.record_structural(next);
                    }
                }
            });

        let Ok(mut watcher) = watcher_res else {
            return (0, false);
        };
        if watcher
            .watch(workspace_root, RecursiveMode::Recursive)
            .is_err()
        {
            return (0, false);
        }

        let cur_gen = generation.load(Ordering::Acquire);
        watches.insert(
            workspace_root.to_path_buf(),
            WorkspaceWatch {
                generation,
                healthy,
                overflows,
                dirty,
                _watcher: watcher,
            },
        );
        (cur_gen, true)
    }

    fn current_workspace_state(&self, workspace_root: &Path) -> (u64, bool) {
        let Ok(watches) = self.watches.lock() else {
            return (0, false);
        };
        match watches.get(workspace_root) {
            Some(w) => (
                w.generation.load(Ordering::Acquire),
                w.healthy.load(Ordering::Acquire),
            ),
            None => (0, false),
        }
    }

    /// Retrieve a valid bounded in-memory search snapshot for unseen-pattern or
    /// incremental searches under `WatcherAssisted` mode.
    ///
    /// If only a small set of existing files were modified in-place (`dirty_files`),
    /// updates those files incrementally in O(dirty_files) without re-walking the repo.
    pub fn get_search_snapshot(
        &self,
        key: &SearchSnapshotKey,
        consistency: CacheConsistencyMode,
    ) -> Option<Arc<WorkspaceSearchSnapshot>> {
        if !self.is_enabled() || consistency != CacheConsistencyMode::WatcherAssisted {
            return None;
        }
        let (ws_gen, ws_healthy) = self.current_workspace_state(&key.workspace_root);
        if !ws_healthy {
            return None;
        }

        let current = {
            let guard = self.snapshots.read().ok()?;
            guard.get(key).cloned()?
        };

        if current.created_at.elapsed() > MAX_WATCHED_ENTRY_TTL {
            self.remove_search_snapshot(key);
            return None;
        }

        let deps_ok = current
            .dep_checks
            .iter()
            .all(|(p, expected)| FileStamp::matches_optional(expected, p));
        if !deps_ok {
            self.remove_search_snapshot(key);
            return None;
        }

        if current.generation == ws_gen {
            self.snapshot_hits.fetch_add(1, Ordering::Relaxed);
            return Some(current);
        }

        // Check whether only known files were modified in-place since this
        // snapshot's own generation (non-destructive read so sibling snapshots
        // on the same workspace also observe the same events).
        let dirty_paths: Option<Vec<PathBuf>> = {
            let watches = self.watches.lock().ok()?;
            let w = watches.get(&key.workspace_root)?;
            let d = w.dirty.lock().ok()?;
            d.modified_since(current.generation)
        };

        let Some(dirty_paths) = dirty_paths else {
            self.remove_search_snapshot(key);
            return None;
        };

        // Incrementally refresh only modified files that already belong to this snapshot.
        let mut updated_files = current.files.clone();
        let mut updated_bytes = current.total_bytes;
        let mut by_abs: HashMap<&Path, usize> = HashMap::with_capacity(updated_files.len());
        for (i, f) in updated_files.iter().enumerate() {
            by_abs.insert(f.abs_path.as_path(), i);
        }
        let mut matched_indices = Vec::new();
        for p in &dirty_paths {
            let canon = fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            if let Some(&idx) = by_abs
                .get(canon.as_path())
                .or_else(|| by_abs.get(p.as_path()))
            {
                matched_indices.push(idx);
            } else {
                // Unknown path touched (e.g. new file or ignore file): fail closed.
                self.remove_search_snapshot(key);
                return None;
            }
        }
        drop(by_abs);

        for idx in matched_indices {
            let entry = &mut updated_files[idx];
            let Ok(file) = File::open(&entry.abs_path) else {
                self.remove_search_snapshot(key);
                return None;
            };
            let mut buf = Vec::new();
            if file
                .take((MAX_SNAPSHOT_FILE_BYTES + 1) as u64)
                .read_to_end(&mut buf)
                .is_err()
                || buf.len() > MAX_SNAPSHOT_FILE_BYTES
            {
                self.remove_search_snapshot(key);
                return None;
            }
            updated_bytes = updated_bytes.saturating_sub(entry.bytes.len());
            let is_bin = memchr::memchr(0, &buf[..buf.len().min(8192)]).is_some();
            entry.is_binary = is_bin;
            entry.trigram_mask = if is_bin {
                0
            } else {
                compute_trigram_mask(&buf)
            };
            entry.bytes = Arc::from(buf.into_boxed_slice());
            updated_bytes = updated_bytes.saturating_add(entry.bytes.len());
        }

        // Verify generation didn't move again during incremental refresh.
        let (ws_gen_after, ws_healthy_after) = self.current_workspace_state(&key.workspace_root);
        if !ws_healthy_after || ws_gen_after != ws_gen {
            self.remove_search_snapshot(key);
            return None;
        }

        let refreshed = Arc::new(WorkspaceSearchSnapshot {
            workspace_root: current.workspace_root.clone(),
            generation: ws_gen_after,
            created_at: Instant::now(),
            total_bytes: updated_bytes,
            files: updated_files,
            dep_checks: current.dep_checks.clone(),
        });
        self.put_search_snapshot(key.clone(), Arc::clone(&refreshed));
        self.snapshot_hits.fetch_add(1, Ordering::Relaxed);
        Some(refreshed)
    }

    /// Store a bounded in-memory search snapshot if it fits within budget and
    /// the workspace generation stayed stable during collection.
    pub fn put_search_snapshot(
        &self,
        key: SearchSnapshotKey,
        snapshot: Arc<WorkspaceSearchSnapshot>,
    ) {
        if !self.is_enabled() || snapshot.total_bytes > MAX_SEARCH_SNAPSHOT_TOTAL_BYTES {
            return;
        }
        let (ws_gen, ws_healthy) = self.current_workspace_state(&key.workspace_root);
        if !ws_healthy || ws_gen != snapshot.generation {
            return;
        }
        let Ok(mut snaps) = self.snapshots.write() else {
            return;
        };
        if let Some(old) = snaps.remove(&key) {
            self.snapshot_bytes.fetch_sub(
                old.total_bytes
                    .min(self.snapshot_bytes.load(Ordering::Relaxed)),
                Ordering::AcqRel,
            );
        }
        while self.snapshot_bytes.load(Ordering::Acquire) + snapshot.total_bytes
            > MAX_SEARCH_SNAPSHOT_TOTAL_BYTES
            && !snaps.is_empty()
        {
            let oldest = snaps
                .iter()
                .min_by_key(|(_, s)| s.created_at)
                .map(|(k, _)| k.clone());
            let Some(victim) = oldest else { break };
            if let Some(removed) = snaps.remove(&victim) {
                self.snapshot_bytes.fetch_sub(
                    removed
                        .total_bytes
                        .min(self.snapshot_bytes.load(Ordering::Relaxed)),
                    Ordering::AcqRel,
                );
                self.evictions.fetch_add(1, Ordering::Relaxed);
            }
        }
        if self.snapshot_bytes.load(Ordering::Acquire) + snapshot.total_bytes
            <= MAX_SEARCH_SNAPSHOT_TOTAL_BYTES
        {
            self.snapshot_bytes
                .fetch_add(snapshot.total_bytes, Ordering::AcqRel);
            snaps.insert(key, snapshot);
        }
    }

    fn remove_search_snapshot(&self, key: &SearchSnapshotKey) {
        if let Ok(mut snaps) = self.snapshots.write()
            && let Some(removed) = snaps.remove(key)
        {
            self.snapshot_bytes.fetch_sub(
                removed
                    .total_bytes
                    .min(self.snapshot_bytes.load(Ordering::Relaxed)),
                Ordering::AcqRel,
            );
        }
    }

    /// Look up a cached value under the requested `consistency` mode, strictly
    /// verifying generation, watcher health, TTL, and all file/dir/dep stamps.
    pub fn get_with_mode(
        &self,
        key: &CacheKey,
        consistency: CacheConsistencyMode,
    ) -> Option<(Arc<Vec<u8>>, CacheGuarantee)> {
        if !self.is_enabled() || consistency == CacheConsistencyMode::Bypass {
            return None;
        }
        let shard_idx = key.shard_index();
        let (ws_gen, ws_healthy) = self.current_workspace_state(&key.workspace_root);

        let valid = {
            let guard = self.shards[shard_idx].read().ok()?;
            let entry = guard.entries.get(key)?;

            // Under Strict mode, refuse watcher-only entries that are not strictly backed.
            if consistency == CacheConsistencyMode::Strict && !entry.strictly_backed {
                return None;
            }

            let file_ok = match &entry.file_check {
                Some((path, expected)) => expected.matches_current(path),
                None => true,
            };
            let deps_ok = entry
                .dep_checks
                .iter()
                .all(|(p, expected)| FileStamp::matches_optional(expected, p));

            let ttl_ok = entry.inserted_at.elapsed() <= MAX_WATCHED_ENTRY_TTL;
            let ws_ok = if entry.strictly_backed {
                ttl_ok
            } else {
                ws_healthy && ws_gen == entry.generation && ttl_ok
            };

            if file_ok && deps_ok && ws_ok {
                let guarantee = if entry.strictly_backed {
                    CacheGuarantee::StrictlyValidated
                } else {
                    CacheGuarantee::WatcherAssistedEventual
                };
                Some((Arc::clone(&entry.value), guarantee))
            } else {
                None
            }
        };

        if let Some((val, guarantee)) = valid {
            self.hits.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut guard) = self.shards[shard_idx].try_write()
                && let Some(entry) = guard.entries.get_mut(key)
            {
                entry.last_access = self.clock.fetch_add(1, Ordering::Relaxed);
            }
            return Some((val, guarantee));
        }

        if let Ok(mut guard) = self.shards[shard_idx].write()
            && let Some(removed) = guard.entries.remove(key)
        {
            guard.bytes = guard.bytes.saturating_sub(removed.bytes);
            self.total_entries.fetch_sub(
                1.min(self.total_entries.load(Ordering::Relaxed)),
                Ordering::Relaxed,
            );
            self.invalidations.fetch_add(1, Ordering::Relaxed);
        }
        None
    }

    /// Convenience lookup using the cache's default consistency mode.
    pub fn get(&self, key: &CacheKey) -> Option<Arc<Vec<u8>>> {
        self.get_with_mode(key, self.default_consistency())
            .map(|(v, _)| v)
    }

    /// Re-verify a committed entry's OS file/dep stamps without bumping hit counters.
    fn entry_stamps_still_valid(&self, key: &CacheKey) -> bool {
        let shard_idx = key.shard_index();
        let Ok(guard) = self.shards[shard_idx].read() else {
            return false;
        };
        let Some(entry) = guard.entries.get(key) else {
            return false;
        };
        if entry.inserted_at.elapsed() > MAX_WATCHED_ENTRY_TTL {
            return false;
        }
        let file_ok = match &entry.file_check {
            Some((path, expected)) => expected.matches_current(path),
            None => true,
        };
        file_ok
            && entry
                .dep_checks
                .iter()
                .all(|(p, expected)| FileStamp::matches_optional(expected, p))
    }

    /// Backward-compatible wrapper around [`Self::get_or_compute_controlled`].
    pub fn get_or_compute<F, E>(
        &self,
        key: CacheKey,
        bypass: bool,
        file_check_path: Option<&Path>,
        dep_paths: &[PathBuf],
        compute: F,
    ) -> Result<(Arc<Vec<u8>>, CacheStatus), E>
    where
        F: FnOnce() -> Result<Vec<u8>, E>,
        E: From<String>,
    {
        let mode = if bypass {
            CacheConsistencyMode::Bypass
        } else {
            self.default_consistency()
        };
        let cancel = CancellationToken::default();
        let deadline = Instant::now() + Duration::from_secs(30);
        let (val, status, _) = self.get_or_compute_controlled(
            key,
            mode,
            file_check_path,
            dep_paths,
            file_check_path.is_some(),
            &cancel,
            deadline,
            || compute().map(|b| (b, Vec::new())),
        )?;
        Ok((val, status))
    }

    /// Execute a cacheable read-only operation with:
    /// - explicit [`CacheConsistencyMode`] and returned [`CacheGuarantee`],
    /// - cancellable, deadline-bounded, race-free singleflight coalescing,
    /// - TOCTOU-safe pre/post generation and OS stamp barriers,
    /// - complete memory accounting.
    ///
    /// `compute` returns `(payload_bytes, extra_discovered_deps)` where
    /// `extra_discovered_deps` can list nested `.gitignore` files or small-tree
    /// files/dirs for strict synchronous validation.
    #[allow(clippy::too_many_arguments)]
    pub fn get_or_compute_controlled<F, E>(
        &self,
        key: CacheKey,
        consistency: CacheConsistencyMode,
        file_check_path: Option<&Path>,
        dep_paths: &[PathBuf],
        strictly_backed_hint: bool,
        cancellation: &CancellationToken,
        deadline: Instant,
        compute: F,
    ) -> Result<(Arc<Vec<u8>>, CacheStatus, CacheGuarantee), E>
    where
        F: FnOnce() -> Result<(Vec<u8>, Vec<PathBuf>), E>,
        E: From<String>,
    {
        if !self.is_enabled() {
            let (data, _) = compute()?;
            return Ok((
                Arc::new(data),
                CacheStatus::Disabled,
                CacheGuarantee::UncachedFresh,
            ));
        }
        if consistency == CacheConsistencyMode::Bypass {
            let (data, _) = compute()?;
            return Ok((
                Arc::new(data),
                CacheStatus::Bypassed,
                CacheGuarantee::UncachedFresh,
            ));
        }

        if let Some((hit, guarantee)) = self.get_with_mode(&key, consistency) {
            return Ok((hit, CacheStatus::Hit, guarantee));
        }

        // Singleflight coalescing (bounded to MAX_INFLIGHT_KEYS).
        let (ws_gen_at_join, ws_healthy_at_join) =
            self.current_workspace_state(&key.workspace_root);
        let inflight_entry: Option<(Arc<InflightCall>, bool)> = {
            let mut map = self
                .inflight
                .lock()
                .map_err(|_| E::from("cache inflight lock poisoned".into()))?;
            if let Some(existing) = map.get(&key) {
                Some((Arc::clone(existing), false))
            } else if map.len() < MAX_INFLIGHT_KEYS {
                let fresh = Arc::new(InflightCall {
                    done: Mutex::new(None),
                    cvar: Condvar::new(),
                });
                map.insert(key.clone(), Arc::clone(&fresh));
                Some((fresh, true))
            } else {
                None
            }
        };

        if let Some((call, false)) = inflight_entry {
            let mut guard = call
                .done
                .lock()
                .map_err(|_| E::from("cache inflight condvar lock poisoned".into()))?;
            while guard.is_none() {
                if cancellation.is_cancelled() {
                    return Err(E::from("native operation cancelled while waiting".into()));
                }
                let now = Instant::now();
                if now >= deadline {
                    return Err(E::from(
                        "native operation deadline elapsed while waiting".into(),
                    ));
                }
                let slice = Duration::from_millis(5).min(deadline.saturating_duration_since(now));
                let (next_guard, _) = call
                    .cvar
                    .wait_timeout(guard, slice)
                    .map_err(|_| E::from("cache inflight wait poisoned".into()))?;
                guard = next_guard;
            }
            let (ws_gen_now, _) = self.current_workspace_state(&key.workspace_root);
            match guard.as_ref().expect("checked") {
                InflightOutcome::Valid {
                    value,
                    guarantee,
                    safe_to_commit,
                    generation_at_finish,
                } if *safe_to_commit
                    && (consistency != CacheConsistencyMode::Strict
                        || *guarantee == CacheGuarantee::StrictlyValidated) =>
                {
                    let still_valid = if *guarantee == CacheGuarantee::StrictlyValidated {
                        self.entry_stamps_still_valid(&key)
                    } else {
                        (!ws_healthy_at_join || ws_gen_now == *generation_at_finish)
                            && (ws_gen_now == ws_gen_at_join
                                || (*generation_at_finish == ws_gen_now && ws_gen_at_join == 0))
                    };
                    if still_valid {
                        self.coalesced_hits.fetch_add(1, Ordering::Relaxed);
                        return Ok((Arc::clone(value), CacheStatus::CoalescedHit, *guarantee));
                    }
                }
                InflightOutcome::Failed(msg) => {
                    return Err(E::from(msg.clone()));
                }
                _ => {
                    // Leader result was torn, cancelled, or invalidated by a concurrent
                    // mutation: fall through and compute a fresh uncached result.
                }
            }
            drop(guard);
            let (data, _) = compute()?;
            return Ok((
                Arc::new(data),
                CacheStatus::Bypassed,
                CacheGuarantee::UncachedFresh,
            ));
        }

        let leader_call = inflight_entry.map(|(c, _)| c);
        self.misses.fetch_add(1, Ordering::Relaxed);

        // Capture pre-computation consistency barriers BEFORE reading files.
        let (gen_before, watch_ok_before) = self.ensure_workspace_watch(&key.workspace_root);
        let file_stamp_before = file_check_path.and_then(|p| FileStamp::of(p).map(|s| (p, s)));
        let dep_stamps_before: Vec<(PathBuf, Option<FileStamp>)> = dep_paths
            .iter()
            .map(|p| (p.clone(), FileStamp::of(p)))
            .collect();

        let result = compute();

        let published: Result<(Arc<Vec<u8>>, CacheGuarantee), E> = match result {
            Ok((bytes, extra_deps)) => {
                let arc = Arc::new(bytes);

                // Merge discovered dependencies (deduplicated) for strict validation.
                let mut all_deps = dep_stamps_before;
                if !extra_deps.is_empty() {
                    let mut seen: HashSet<PathBuf> =
                        all_deps.iter().map(|(p, _)| p.clone()).collect();
                    for p in extra_deps {
                        if seen.insert(p.clone()) {
                            let stamp = FileStamp::of(&p);
                            all_deps.push((p, stamp));
                        }
                    }
                }

                let (gen_after, watch_ok_after) = self.current_workspace_state(&key.workspace_root);
                let file_unchanged = match file_stamp_before {
                    Some((p, before)) => before.matches_current(p),
                    None => true,
                };
                let deps_unchanged = all_deps
                    .iter()
                    .all(|(p, before)| FileStamp::matches_optional(before, p));
                let not_aborted = !cancellation.is_cancelled() && Instant::now() < deadline;

                // Strictly backed if caller attested all backing files/dirs are in
                // file_check + all_deps AND total stamp count stays within strict bound.
                let total_stamps = all_deps.len() + usize::from(file_stamp_before.is_some());
                let strictly_backed = strictly_backed_hint && total_stamps <= MAX_STRICT_DEP_STAMPS;

                let watcher_stable = watch_ok_before && watch_ok_after && gen_before == gen_after;
                let safe_to_commit = not_aborted
                    && arc.len() <= MAX_SINGLE_ENTRY_BYTES
                    && file_unchanged
                    && deps_unchanged
                    && (strictly_backed
                        || (consistency == CacheConsistencyMode::WatcherAssisted
                            && watcher_stable));

                let guarantee = if safe_to_commit && strictly_backed {
                    CacheGuarantee::StrictlyValidated
                } else if safe_to_commit {
                    CacheGuarantee::WatcherAssistedEventual
                } else {
                    CacheGuarantee::UncachedFresh
                };

                if safe_to_commit {
                    let shard_idx = key.shard_index();
                    let max_shard_bytes = (self.max_bytes / CACHE_SHARDS).max(64 * 1024);
                    if let Ok(mut guard) = self.shards[shard_idx].write() {
                        let dep_overhead: usize = all_deps
                            .iter()
                            .map(|(p, _)| {
                                p.as_os_str().len()
                                    + std::mem::size_of::<(PathBuf, Option<FileStamp>)>()
                            })
                            .sum();
                        let entry_bytes = arc.len()
                            + key.estimated_bytes()
                            + dep_overhead
                            + std::mem::size_of::<CacheEntry>();
                        let prev = guard.entries.insert(
                            key.clone(),
                            CacheEntry {
                                value: Arc::clone(&arc),
                                bytes: entry_bytes,
                                workspace_root: key.workspace_root.clone(),
                                generation: gen_before,
                                inserted_at: Instant::now(),
                                last_access: self.clock.fetch_add(1, Ordering::Relaxed),
                                strictly_backed,
                                file_check: file_stamp_before.map(|(p, s)| (p.to_path_buf(), s)),
                                dep_checks: all_deps,
                            },
                        );
                        if let Some(old) = prev {
                            guard.bytes = guard.bytes.saturating_sub(old.bytes);
                        } else {
                            self.total_entries.fetch_add(1, Ordering::Relaxed);
                        }
                        guard.bytes += entry_bytes;
                        let before_evict = guard.entries.len();
                        guard.evict_until(max_shard_bytes, &self.evictions);
                        let evicted_count = before_evict.saturating_sub(guard.entries.len());
                        if evicted_count > 0 {
                            self.total_entries.fetch_sub(
                                evicted_count.min(self.total_entries.load(Ordering::Relaxed)),
                                Ordering::Relaxed,
                            );
                        }
                    }
                }

                if let Some(call) = &leader_call
                    && let Ok(mut done) = call.done.lock()
                {
                    *done = Some(if safe_to_commit {
                        InflightOutcome::Valid {
                            value: Arc::clone(&arc),
                            guarantee,
                            safe_to_commit: true,
                            generation_at_finish: gen_after,
                        }
                    } else {
                        InflightOutcome::TornOrCancelled
                    });
                    call.cvar.notify_all();
                }
                Ok((arc, CacheGuarantee::UncachedFresh))
            }
            Err(err) => {
                if let Some(call) = &leader_call
                    && let Ok(mut done) = call.done.lock()
                {
                    *done = Some(if cancellation.is_cancelled() {
                        InflightOutcome::TornOrCancelled
                    } else {
                        InflightOutcome::Failed("singleflight computation failed".into())
                    });
                    call.cvar.notify_all();
                }
                Err(err)
            }
        };

        if leader_call.is_some()
            && let Ok(mut map) = self.inflight.lock()
        {
            map.remove(&key);
        }

        published.map(|(v, g)| (v, CacheStatus::Miss, g))
    }

    pub fn stats(&self) -> CacheStats {
        let mut current_bytes = self.snapshot_bytes.load(Ordering::Relaxed);
        let mut entries = 0usize;
        for shard in &self.shards {
            if let Ok(guard) = shard.read() {
                current_bytes = current_bytes.saturating_add(guard.bytes);
                entries += guard.entries.len();
            }
        }
        let watched_workspaces = self.watches.lock().map(|w| w.len()).unwrap_or(0);
        let search_snapshots = self.snapshots.read().map(|s| s.len()).unwrap_or(0);
        CacheStats {
            enabled: self.is_enabled(),
            default_consistency: self.default_consistency(),
            hits: self.hits.load(Ordering::Relaxed),
            coalesced_hits: self.coalesced_hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            invalidations: self.invalidations.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
            watched_workspaces,
            watcher_overflows: self.watcher_overflows.load(Ordering::Relaxed),
            entries,
            search_snapshots,
            snapshot_hits: self.snapshot_hits.load(Ordering::Relaxed),
            current_bytes,
            max_bytes: self.max_bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, atomic::AtomicUsize};

    fn temp_ws(label: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aer-cache-test-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    #[test]
    fn single_file_cache_invalidates_immediately_even_on_same_length_same_tick_rewrite() {
        let ws = temp_ws("file-same-len");
        let file = ws.join("sample.txt");
        fs::write(&file, b"version-AAAA").unwrap();

        let cache = AdaptiveCache::new(1024 * 1024);
        let key = CacheKey::new(ws.clone(), "read_file", "sample.txt", "cfg1");
        let calls = AtomicUsize::new(0);

        let (v1, s1) = cache
            .get_or_compute::<_, String>(key.clone(), false, Some(&file), &[], || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(fs::read(&file).unwrap())
            })
            .unwrap();
        assert_eq!(s1, CacheStatus::Miss);
        assert_eq!(&*v1, b"version-AAAA");

        let (v2, s2) = cache
            .get_or_compute::<_, String>(key.clone(), false, Some(&file), &[], || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(fs::read(&file).unwrap())
            })
            .unwrap();
        assert_eq!(s2, CacheStatus::Hit);
        assert_eq!(&*v2, b"version-AAAA");

        // Immediate same-length overwrite with ZERO sleep (same OS timestamp tick!):
        fs::write(&file, b"version-BBBB").unwrap();
        let (v3, s3) = cache
            .get_or_compute::<_, String>(key, false, Some(&file), &[], || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(fs::read(&file).unwrap())
            })
            .unwrap();
        assert_eq!(s3, CacheStatus::Miss);
        assert_eq!(&*v3, b"version-BBBB");
        assert_eq!(calls.load(Ordering::Relaxed), 2);

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn watcher_recreation_after_overflow_never_reuses_generation() {
        let ws = temp_ws("gen-mono");
        let cache = AdaptiveCache::new(1024 * 1024);
        let (gen1, ok1) = cache.ensure_workspace_watch(&ws);
        assert!(ok1 && gen1 >= 1);

        let key = CacheKey::new(ws.clone(), "find_files", "all", "cfg1");
        let cancel = CancellationToken::default();
        let (_, _, _) = cache
            .get_or_compute_controlled::<_, String>(
                key.clone(),
                CacheConsistencyMode::WatcherAssisted,
                None,
                &[],
                false,
                &cancel,
                Instant::now() + Duration::from_secs(5),
                || Ok((b"snap1".to_vec(), Vec::new())),
            )
            .unwrap();

        // Inject watcher overflow and force recreation.
        cache.inject_watcher_overflow(&ws);
        assert!(
            cache
                .get_with_mode(&key, CacheConsistencyMode::WatcherAssisted)
                .is_none(),
            "overflowed watcher entry must fail closed"
        );
        let (gen2, ok2) = cache.ensure_workspace_watch(&ws);
        assert!(ok2);
        assert!(
            gen2 > gen1,
            "recreated watcher generation {gen2} must strictly exceed prior {gen1}"
        );

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn singleflight_follower_respects_cancellation_and_rejects_torn_leader() {
        let ws = temp_ws("sf-cancel-torn");
        let cache = Arc::new(AdaptiveCache::new(1024 * 1024));
        let key = CacheKey::new(ws.clone(), "search", "pat", "cfg1");
        let started_barrier = Arc::new(Barrier::new(2));
        let release_barrier = Arc::new(Barrier::new(2));

        let c1 = Arc::clone(&cache);
        let k1 = key.clone();
        let sb = Arc::clone(&started_barrier);
        let rb = Arc::clone(&release_barrier);
        let leader = std::thread::spawn(move || {
            let cancel = CancellationToken::default();
            c1.get_or_compute_controlled::<_, String>(
                k1,
                CacheConsistencyMode::WatcherAssisted,
                None,
                &[],
                false,
                &cancel,
                Instant::now() + Duration::from_secs(5),
                || {
                    sb.wait();
                    rb.wait();
                    Ok((b"pre-mutation".to_vec(), Vec::new()))
                },
            )
        });

        started_barrier.wait();

        // Follower 1 cancels while waiting -> must unblock promptly, never hang.
        let follower_cancel = CancellationToken::default();
        let fc_clone = follower_cancel.clone();
        let c_f1 = Arc::clone(&cache);
        let k_f1 = key.clone();
        let f1 = std::thread::spawn(move || {
            c_f1.get_or_compute_controlled::<_, String>(
                k_f1,
                CacheConsistencyMode::WatcherAssisted,
                None,
                &[],
                false,
                &fc_clone,
                Instant::now() + Duration::from_secs(5),
                || Ok((b"should-not-run".to_vec(), Vec::new())),
            )
        });
        std::thread::sleep(Duration::from_millis(15));
        follower_cancel.cancel();
        assert!(f1.join().unwrap().is_err());

        // Inject concurrent mutation before leader finishes -> leader result is torn!
        cache.inject_generation_bump(&ws);
        release_barrier.wait();
        let (leader_val, _, leader_guarantee) = leader.join().unwrap().unwrap();
        assert_eq!(&*leader_val, b"pre-mutation");
        assert_eq!(leader_guarantee, CacheGuarantee::UncachedFresh);
        assert!(
            cache
                .get_with_mode(&key, CacheConsistencyMode::WatcherAssisted)
                .is_none(),
            "torn leader computation must never commit to cache"
        );

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn singleflight_coalesces_concurrent_identical_queries() {
        let ws = temp_ws("singleflight");
        let target = ws.join("target.txt");
        fs::write(&target, "alpha\n").unwrap();
        let cache = Arc::new(AdaptiveCache::new(1024 * 1024));
        let key = CacheKey::new(ws.clone(), "read_file", "target.txt", "cfg1");
        let executions = Arc::new(AtomicUsize::new(0));
        let start_barrier = Arc::new(Barrier::new(8));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let c = Arc::clone(&cache);
            let k = key.clone();
            let ex = Arc::clone(&executions);
            let f = target.clone();
            let sb = Arc::clone(&start_barrier);
            handles.push(std::thread::spawn(move || {
                sb.wait();
                c.get_or_compute::<_, String>(k, false, Some(f.as_path()), &[], || {
                    ex.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(40));
                    Ok(b"computed-result".to_vec())
                })
                .unwrap()
            }));
        }

        let mut coalesced = 0;
        for h in handles {
            let (val, status) = h.join().unwrap();
            assert_eq!(&*val, b"computed-result");
            if status == CacheStatus::CoalescedHit {
                coalesced += 1;
            }
        }
        assert_eq!(executions.load(Ordering::Relaxed), 1);
        assert!(coalesced >= 1, "expected at least one coalesced follower");

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn bounded_cache_evicts_when_budget_exceeded() {
        let ws = temp_ws("evict");
        let cache = AdaptiveCache::new(16 * 64 * 1024);
        assert_eq!(cache.default_consistency(), CacheConsistencyMode::Strict);
        cache.set_default_consistency(CacheConsistencyMode::WatcherAssisted);
        for i in 0..40 {
            let key = CacheKey::new(ws.clone(), "op", &format!("k-{i}"), "cfg");
            let payload = vec![b'x'; 40 * 1024];
            let _ = cache
                .get_or_compute::<_, String>(key, false, None, &[], || Ok(payload))
                .unwrap();
        }
        let st = cache.stats();
        assert!(st.current_bytes <= st.max_bytes + 64 * 1024);
        assert!(st.evictions > 0);
        let _ = fs::remove_dir_all(&ws);
    }
}
