//! Correctness-first, bounded, sharded adaptive cache for explicitly eligible
//! read-only native operations.
//!
//! Consistency model (explicit and honest):
//! - **Never caches arbitrary external commands, mutating operations, builds,
//!   tests, installs, or network calls.** Only explicitly declared read-only
//!   in-process native operations (`NativeOp`) within operator-approved
//!   workspaces may participate.
//! - **Live filesystem watcher + generation barrier**: Each watched workspace
//!   maintains an atomic `generation` counter incremented by `notify` events
//!   and an `overflowed` flag. Before a walk/query starts, `gen_before` is
//!   captured; the result is committed ONLY if the watcher remained healthy and
//!   `gen_after == gen_before` (eliminating TOCTOU commits during concurrent
//!   mutations).
//! - **Single-file freshness verification**: Single-file cache entries store
//!   `(len, modified, created)` and re-stat the target path on lookup (~5–15 us)
//!   so even missed watcher events or clock steps cannot serve stale content.
//! - **Bounded TTL + fail-closed fallback**: Watcher-backed directory/search
//!   entries expire after `MAX_WATCHED_ENTRY_TTL` even with zero observed
//!   events, and any watcher error, overflow, config change, or `AER_DISABLE_CACHE=1`
//!   invalidates/bypasses the cache immediately.
//! - **Singleflight coalescing**: Concurrent identical cold queries execute
//!   once and share the freshly computed result.

use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;

/// Number of independent cache shards (minimizes cross-thread lock contention).
pub const CACHE_SHARDS: usize = 16;
/// Default total memory cap across all shards (64 MiB).
pub const DEFAULT_MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// Hard ceiling on a single cached payload (4 MiB).
pub const MAX_SINGLE_ENTRY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum TTL for watcher-backed multi-file entries before re-verification.
pub const MAX_WATCHED_ENTRY_TTL: Duration = Duration::from_secs(30);

/// Fast metadata stamp used to re-verify single-file freshness on lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
}

impl FileStamp {
    pub fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            created: meta.created().ok(),
        })
    }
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
    pub hits: u64,
    pub coalesced_hits: u64,
    pub misses: u64,
    pub invalidations: u64,
    pub evictions: u64,
    pub watched_workspaces: usize,
    pub watcher_overflows: u64,
    pub entries: usize,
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
}

fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

struct CacheEntry {
    value: Arc<Vec<u8>>,
    bytes: usize,
    workspace_root: PathBuf,
    generation: u64,
    inserted_at: Instant,
    last_access: u64,
    /// Optional single-file verification target (re-stated on every lookup).
    file_check: Option<(PathBuf, FileStamp)>,
    /// Optional extra dependency file stamps (e.g. `.gitignore`, `.git/HEAD`).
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

struct WorkspaceWatch {
    generation: Arc<AtomicU64>,
    healthy: Arc<AtomicBool>,
    overflows: Arc<AtomicU64>,
    _watcher: RecommendedWatcher,
}

struct InflightCall {
    done: Mutex<Option<Result<Arc<Vec<u8>>, String>>>,
    cvar: Condvar,
}

/// Thread-safe, sharded, correctness-first adaptive cache with live filesystem
/// watcher invalidation and singleflight coalescing.
pub struct AdaptiveCache {
    enabled: AtomicBool,
    max_bytes: usize,
    shards: Vec<RwLock<Shard>>,
    watches: Mutex<HashMap<PathBuf, WorkspaceWatch>>,
    inflight: Mutex<HashMap<CacheKey, Arc<InflightCall>>>,
    clock: AtomicU64,
    hits: AtomicU64,
    coalesced_hits: AtomicU64,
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
            max_bytes,
            shards,
            watches: Mutex::new(HashMap::new()),
            inflight: Mutex::new(HashMap::new()),
            clock: AtomicU64::new(1),
            hits: AtomicU64::new(0),
            coalesced_hits: AtomicU64::new(0),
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

    /// Clear all cached entries across all shards.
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
        self.invalidations.fetch_add(1, Ordering::Relaxed);
    }

    /// Explicitly invalidate all entries belonging to one workspace root.
    pub fn invalidate_workspace(&self, workspace_root: &Path) {
        if let Ok(watches) = self.watches.lock()
            && let Some(w) = watches.get(workspace_root)
        {
            w.generation.fetch_add(1, Ordering::AcqRel);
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
        self.invalidations.fetch_add(1, Ordering::Relaxed);
    }

    /// Ensure a live filesystem watcher exists for `workspace_root` and return
    /// `(generation, watcher_healthy)`. If watcher initialization fails,
    /// returns `(0, false)` so multi-file cache entries fail closed (never cached).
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
            // drop it, and attempt to establish a clean fresh watcher.
            let ov = existing.overflows.swap(0, Ordering::AcqRel);
            if ov > 0 {
                self.watcher_overflows.fetch_add(ov, Ordering::Relaxed);
            }
            watches.remove(workspace_root);
        }

        let generation = Arc::new(AtomicU64::new(1));
        let healthy = Arc::new(AtomicBool::new(true));
        let overflows = Arc::new(AtomicU64::new(0));
        let gen_cb = Arc::clone(&generation);
        let healthy_cb = Arc::clone(&healthy);
        let overflows_cb = Arc::clone(&overflows);

        let watcher_res =
            notify::recommended_watcher(move |res: notify::Result<Event>| match res {
                Ok(ev) => {
                    // Ignore pure access/open events that do not mutate content or metadata.
                    if !matches!(ev.kind, notify::EventKind::Access(_)) {
                        gen_cb.fetch_add(1, Ordering::AcqRel);
                    }
                }
                Err(_) => {
                    // Fail closed on watcher error or kernel buffer overflow.
                    gen_cb.fetch_add(1, Ordering::AcqRel);
                    healthy_cb.store(false, Ordering::Release);
                    overflows_cb.fetch_add(1, Ordering::Relaxed);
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

    /// Look up a cached value, strictly verifying generation, watcher health,
    /// TTL, and any per-file / dependency stamps.
    pub fn get(&self, key: &CacheKey) -> Option<Arc<Vec<u8>>> {
        if !self.is_enabled() {
            return None;
        }
        let shard_idx = key.shard_index();
        let (ws_gen, ws_healthy) = self.current_workspace_state(&key.workspace_root);

        let valid = {
            let guard = self.shards[shard_idx].read().ok()?;
            let entry = guard.entries.get(key)?;

            // Verify single-file metadata stamp directly against OS on every hit.
            let file_ok = match &entry.file_check {
                Some((path, expected)) => FileStamp::of(path).is_some_and(|cur| cur == *expected),
                None => true,
            };
            // Verify extra dependency files (e.g. `.gitignore`, `.git/HEAD`).
            let deps_ok = entry
                .dep_checks
                .iter()
                .all(|(p, expected)| FileStamp::of(p) == *expected);

            // Multi-file entries require a live healthy watcher with matching generation
            // AND bounded TTL. Single-file entries with verified FileStamp also respect TTL.
            let ws_ok = if entry.file_check.is_some() {
                entry.inserted_at.elapsed() <= MAX_WATCHED_ENTRY_TTL
            } else {
                ws_healthy
                    && ws_gen == entry.generation
                    && entry.inserted_at.elapsed() <= MAX_WATCHED_ENTRY_TTL
            };

            if file_ok && deps_ok && ws_ok {
                Some(Arc::clone(&entry.value))
            } else {
                None
            }
        };

        if let Some(val) = valid {
            self.hits.fetch_add(1, Ordering::Relaxed);
            // Best-effort LRU clock touch without blocking readers if contended.
            if let Ok(mut guard) = self.shards[shard_idx].try_write()
                && let Some(entry) = guard.entries.get_mut(key)
            {
                entry.last_access = self.clock.fetch_add(1, Ordering::Relaxed);
            }
            return Some(val);
        }

        // Remove stale entry proactively if present.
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

    /// Execute a cacheable read-only operation with singleflight coalescing and
    /// TOCTOU-safe generation-verified cache commit.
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
        if !self.is_enabled() {
            let data = Arc::new(compute()?);
            return Ok((data, CacheStatus::Disabled));
        }
        if bypass {
            let data = Arc::new(compute()?);
            return Ok((data, CacheStatus::Bypassed));
        }

        if let Some(hit) = self.get(&key) {
            return Ok((hit, CacheStatus::Hit));
        }

        // Singleflight coalescing: if another thread is already computing this
        // exact key, wait for its fresh result instead of duplicating the walk.
        let (call, is_leader) = {
            let mut map = self
                .inflight
                .lock()
                .map_err(|_| E::from("cache inflight lock poisoned".into()))?;
            if let Some(existing) = map.get(&key) {
                (Arc::clone(existing), false)
            } else {
                let fresh = Arc::new(InflightCall {
                    done: Mutex::new(None),
                    cvar: Condvar::new(),
                });
                map.insert(key.clone(), Arc::clone(&fresh));
                (fresh, true)
            }
        };

        if !is_leader {
            let mut guard = call
                .done
                .lock()
                .map_err(|_| E::from("cache inflight condvar lock poisoned".into()))?;
            while guard.is_none() {
                guard = call
                    .cvar
                    .wait(guard)
                    .map_err(|_| E::from("cache inflight wait poisoned".into()))?;
            }
            return match guard.as_ref().expect("checked") {
                Ok(val) => {
                    self.coalesced_hits.fetch_add(1, Ordering::Relaxed);
                    Ok((Arc::clone(val), CacheStatus::CoalescedHit))
                }
                Err(msg) => Err(E::from(msg.clone())),
            };
        }

        self.misses.fetch_add(1, Ordering::Relaxed);

        // Capture pre-computation consistency barriers BEFORE reading files.
        let (gen_before, watch_ok_before) = self.ensure_workspace_watch(&key.workspace_root);
        let file_stamp_before = file_check_path.and_then(|p| FileStamp::of(p).map(|s| (p, s)));
        let dep_stamps_before: Vec<(PathBuf, Option<FileStamp>)> = dep_paths
            .iter()
            .map(|p| (p.clone(), FileStamp::of(p)))
            .collect();

        let result = compute();

        // Publish result to any waiting singleflight followers before committing.
        let published: Result<Arc<Vec<u8>>, E> = match result {
            Ok(bytes) => {
                let arc = Arc::new(bytes);

                // Verify post-computation barriers so concurrent mutations during
                // execution NEVER commit a torn or stale snapshot to cache.
                let (gen_after, watch_ok_after) = self.current_workspace_state(&key.workspace_root);
                let file_unchanged = match file_stamp_before {
                    Some((p, before)) => FileStamp::of(p).is_some_and(|after| after == before),
                    None => true,
                };
                let deps_unchanged = dep_stamps_before
                    .iter()
                    .all(|(p, before)| FileStamp::of(p) == *before);

                let safe_to_commit = arc.len() <= MAX_SINGLE_ENTRY_BYTES
                    && file_unchanged
                    && deps_unchanged
                    && (file_check_path.is_some()
                        || (watch_ok_before && watch_ok_after && gen_before == gen_after));

                if safe_to_commit {
                    let shard_idx = key.shard_index();
                    let max_shard_bytes = (self.max_bytes / CACHE_SHARDS).max(64 * 1024);
                    if let Ok(mut guard) = self.shards[shard_idx].write() {
                        let entry_bytes = arc.len();
                        let prev = guard.entries.insert(
                            key.clone(),
                            CacheEntry {
                                value: Arc::clone(&arc),
                                bytes: entry_bytes,
                                workspace_root: key.workspace_root.clone(),
                                generation: gen_before,
                                inserted_at: Instant::now(),
                                last_access: self.clock.fetch_add(1, Ordering::Relaxed),
                                file_check: file_stamp_before.map(|(p, s)| (p.to_path_buf(), s)),
                                dep_checks: dep_stamps_before,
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

                if let Ok(mut done) = call.done.lock() {
                    *done = Some(Ok(Arc::clone(&arc)));
                    call.cvar.notify_all();
                }
                Ok(arc)
            }
            Err(err) => {
                if let Ok(mut done) = call.done.lock() {
                    *done = Some(Err("singleflight computation failed".into()));
                    call.cvar.notify_all();
                }
                Err(err)
            }
        };

        if let Ok(mut map) = self.inflight.lock() {
            map.remove(&key);
        }

        published.map(|v| (v, CacheStatus::Miss))
    }

    pub fn stats(&self) -> CacheStats {
        let mut current_bytes = 0usize;
        let mut entries = 0usize;
        for shard in &self.shards {
            if let Ok(guard) = shard.read() {
                current_bytes += guard.bytes;
                entries += guard.entries.len();
            }
        }
        let watched_workspaces = self.watches.lock().map(|w| w.len()).unwrap_or(0);
        CacheStats {
            enabled: self.is_enabled(),
            hits: self.hits.load(Ordering::Relaxed),
            coalesced_hits: self.coalesced_hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            invalidations: self.invalidations.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
            watched_workspaces,
            watcher_overflows: self.watcher_overflows.load(Ordering::Relaxed),
            entries,
            current_bytes,
            max_bytes: self.max_bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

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
    fn single_file_cache_invalidates_immediately_on_content_modification() {
        let ws = temp_ws("file-mod");
        let file = ws.join("sample.txt");
        fs::write(&file, b"version-1").unwrap();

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
        assert_eq!(&*v1, b"version-1");

        let (v2, s2) = cache
            .get_or_compute::<_, String>(key.clone(), false, Some(&file), &[], || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(fs::read(&file).unwrap())
            })
            .unwrap();
        assert_eq!(s2, CacheStatus::Hit);
        assert_eq!(&*v2, b"version-1");
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        // Mutate file length and content: cache MUST NOT return stale bytes.
        fs::write(&file, b"version-2-longer-content").unwrap();
        let (v3, s3) = cache
            .get_or_compute::<_, String>(key, false, Some(&file), &[], || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(fs::read(&file).unwrap())
            })
            .unwrap();
        assert_eq!(s3, CacheStatus::Miss);
        assert_eq!(&*v3, b"version-2-longer-content");
        assert_eq!(calls.load(Ordering::Relaxed), 2);

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn singleflight_coalesces_concurrent_identical_queries() {
        let ws = temp_ws("singleflight");
        let cache = Arc::new(AdaptiveCache::new(1024 * 1024));
        let key = CacheKey::new(ws.clone(), "search", "pattern=foo", "cfg1");
        let executions = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let c = Arc::clone(&cache);
            let k = key.clone();
            let ex = Arc::clone(&executions);
            handles.push(std::thread::spawn(move || {
                c.get_or_compute::<_, String>(k, false, None, &[], || {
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
