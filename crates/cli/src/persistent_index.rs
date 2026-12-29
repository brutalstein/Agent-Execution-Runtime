//! Correctness-first, zero-`unsafe`, checksum-verified persistent workspace trigram index (`AERIDX02`).
//!
//! Storage & validation policy:
//! - Never writes inside untrusted repositories; stores under `AER_INDEX_DIR`
//!   (if explicitly set) or the per-user OS cache directory (`%LOCALAPPDATA%/aer/index`,
//!   `~/Library/Caches/aer/index`, `$XDG_CACHE_HOME/aer/index`), with `0o700`/`0o600`
//!   permissions on Unix.
//! - Uses atomic temp-file + replace (`MoveFileExW(MOVEFILE_REPLACE_EXISTING)` on
//!   Windows, `rename(2)` on Unix) and SHA-256 body checksums so corrupted, truncated,
//!   or version-mismatched files fail closed and rebuild cleanly. Note: a valid SHA-256
//!   proves integrity of stored index bytes, NOT freshness of source files.
//! - Strict freshness validation uses platform-specific file identity and metadata
//!   change timestamps (`FileChangeStamp`: NTFS/ReFS `ChangeTime` + 128-bit `FileId` +
//!   `VolumeSerialNumber` on Windows; `dev` + `ino` + `ctime` + `mode` on Unix).
//!   Filesystems that cannot prove reliable change timestamps (e.g., FAT32/exFAT/SMB)
//!   mark `reliable = false` and ALWAYS fail closed to direct file reads.
//! - Treats indexed trigram postings strictly as a zero-false-negative accelerator:
//!   binary, UTF-16 BOM, non-UTF-8, oversized (>128 KiB), Unicode case-fold trap
//!   (`U+017F`, `U+212A`), high-cardinality (>8,192 trigrams), unreliable-FS, and
//!   racy-timestamp (`<= 2s`) files are never pruned.

use std::{
    collections::HashMap,
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use sha2::{Digest, Sha256};

use crate::cache::FileStamp;

const INDEX_MAGIC: [u8; 8] = *b"AERIDX02";
const INDEX_VERSION: u32 = 2;
const HEADER_LEN: usize = 60;

/// Maximum size of a single file eligible for trigram indexing (128 KiB).
pub const MAX_INDEXED_FILE_BYTES: usize = 128 * 1024;
/// Maximum distinct trigrams extracted per file before falling back to `FLAG_ALWAYS_SCAN`.
pub const MAX_TRIGRAMS_PER_FILE: usize = 8_192;
/// Maximum size of a single serialized `.aidx` index file (32 MiB).
pub const MAX_SINGLE_INDEX_BYTES: usize = 32 * 1024 * 1024;
/// Maximum total disk usage across all `.aidx` files in the index directory (128 MiB).
pub const MAX_INDEX_DISK_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
/// Racy timestamp guard window (files whose mtime OR change_time is within 2s are always scanned).
pub const INDEX_RACY_WINDOW: Duration = Duration::from_secs(2);
/// Stale temp files older than 60s are reclaimed during quota maintenance.
const STALE_TMP_AGE: Duration = Duration::from_secs(60);

pub const FLAG_BINARY: u8 = 1 << 0;
pub const FLAG_ALWAYS_SCAN: u8 = 1 << 1;
pub const FLAG_INDEXED: u8 = 1 << 2;
pub const FLAG_LINE_COUNT_VALID: u8 = 1 << 3;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Platform-aware file identity and metadata change stamp.
///
/// Unlike `(size, mtime)` alone, this captures OS-maintained file identity
/// (`dev`/`ino` on Unix; `VolumeSerialNumber` + 128-bit `FileId` on Windows)
/// and metadata change time (`ctime` on Unix; NTFS/ReFS `ChangeTime` on Windows),
/// which advances even when an external tool overwrites a file with identical
/// byte length and restores its historical `mtime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileChangeStamp {
    pub volume_id: u64,
    pub file_id_lo: u64,
    pub file_id_hi: u64,
    pub change_time_ns: i128,
    pub mtime_ns: u128,
    pub size: u64,
    pub attr_or_mode: u32,
    pub reliable: bool,
}

impl FileChangeStamp {
    /// Query current OS file identity and metadata change stamp directly from an
    /// already-open `fs::File` handle (zero redundant open syscall).
    pub fn query_file(file: &fs::File) -> Option<Self> {
        #[cfg(windows)]
        {
            let ws = aer_backend_windows::file_identity::query_file_change_stamp_from_file(file)?;
            Some(Self {
                volume_id: ws.volume_serial,
                file_id_lo: ws.file_id_lo,
                file_id_hi: ws.file_id_hi,
                change_time_ns: ws.change_time_unix_ns(),
                mtime_ns: ws.last_write_unix_ns(),
                size: ws.file_size,
                attr_or_mode: ws.file_attributes,
                reliable: ws.change_time_reliable,
            })
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = file.metadata().ok()?;
            let ctime_sec = meta.ctime();
            let ctime_nsec = meta.ctime_nsec();
            let ctime_ns = i128::from(ctime_sec)
                .saturating_mul(1_000_000_000)
                .saturating_add(i128::from(ctime_nsec));
            let mtime_ns = mtime_to_ns(meta.modified().ok());
            let reliable = meta.dev() != 0 && meta.ino() != 0 && ctime_sec > 0;
            Some(Self {
                volume_id: meta.dev(),
                file_id_lo: meta.ino(),
                file_id_hi: 0,
                change_time_ns: ctime_ns,
                mtime_ns,
                size: meta.len(),
                attr_or_mode: meta.mode(),
                reliable,
            })
        }
        #[cfg(not(any(windows, unix)))]
        {
            let meta = file.metadata().ok()?;
            Some(Self::unreliable(
                meta.len(),
                mtime_to_ns(meta.modified().ok()),
            ))
        }
    }

    /// Query current OS file identity and metadata change stamp.
    pub fn query(path: &Path) -> Option<Self> {
        #[cfg(windows)]
        {
            let ws = aer_backend_windows::file_identity::query_file_change_stamp(path)?;
            Some(Self {
                volume_id: ws.volume_serial,
                file_id_lo: ws.file_id_lo,
                file_id_hi: ws.file_id_hi,
                change_time_ns: ws.change_time_unix_ns(),
                mtime_ns: ws.last_write_unix_ns(),
                size: ws.file_size,
                attr_or_mode: ws.file_attributes,
                reliable: ws.change_time_reliable,
            })
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::metadata(path).ok()?;
            let ctime_sec = meta.ctime();
            let ctime_nsec = meta.ctime_nsec();
            let ctime_ns = i128::from(ctime_sec)
                .saturating_mul(1_000_000_000)
                .saturating_add(i128::from(ctime_nsec));
            let mtime_ns = mtime_to_ns(meta.modified().ok());
            let reliable = meta.dev() != 0 && meta.ino() != 0 && ctime_sec > 0;
            Some(Self {
                volume_id: meta.dev(),
                file_id_lo: meta.ino(),
                file_id_hi: 0,
                change_time_ns: ctime_ns,
                mtime_ns,
                size: meta.len(),
                attr_or_mode: meta.mode(),
                reliable,
            })
        }
        #[cfg(not(any(windows, unix)))]
        {
            let meta = fs::metadata(path).ok()?;
            Some(Self {
                volume_id: 0,
                file_id_lo: 0,
                file_id_hi: 0,
                change_time_ns: 0,
                mtime_ns: mtime_to_ns(meta.modified().ok()),
                size: meta.len(),
                attr_or_mode: 0,
                reliable: false,
            })
        }
    }

    /// Construct an explicitly unreliable stamp (forces fail-closed direct reads).
    pub fn unreliable(size: u64, mtime_ns: u128) -> Self {
        Self {
            volume_id: 0,
            file_id_lo: 0,
            file_id_hi: 0,
            change_time_ns: 0,
            mtime_ns,
            size,
            attr_or_mode: 0,
            reliable: false,
        }
    }

    /// Returns `true` if either `mtime_ns` or `change_time_ns` falls within the
    /// filesystem timestamp race window (or is unset / in the future).
    pub fn is_racy(&self) -> bool {
        let now_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let window_ns = INDEX_RACY_WINDOW.as_nanos();
        if self.mtime_ns == 0 || self.mtime_ns > now_ns {
            return true;
        }
        if now_ns.saturating_sub(self.mtime_ns) <= window_ns {
            return true;
        }
        if self.change_time_ns <= 0 {
            return true;
        }
        let ct_u = self.change_time_ns as u128;
        ct_u > now_ns || now_ns.saturating_sub(ct_u) <= window_ns
    }

    /// Strictly validate that `live` proves the file has not changed since `self` was recorded.
    ///
    /// Fails closed whenever:
    /// - either stamp comes from an unreliable filesystem (`!reliable`),
    /// - either `mtime` or `change_time` is within the 2s racy window or future-skewed,
    /// - file identity (`volume_id`, 128-bit `file_id`), `change_time_ns`, `mtime_ns`,
    ///   `size`, or attributes/mode differ.
    pub fn strictly_matches(&self, live: &Self) -> bool {
        if !self.reliable || !live.reliable {
            return false;
        }
        if self.is_racy() || live.is_racy() {
            return false;
        }
        self.volume_id == live.volume_id
            && self.file_id_lo == live.file_id_lo
            && self.file_id_hi == live.file_id_hi
            && self.change_time_ns == live.change_time_ns
            && self.mtime_ns == live.mtime_ns
            && self.size == live.size
            && self.attr_or_mode == live.attr_or_mode
    }

    fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.volume_id.to_le_bytes());
        out.extend_from_slice(&self.file_id_lo.to_le_bytes());
        out.extend_from_slice(&self.file_id_hi.to_le_bytes());
        out.extend_from_slice(&self.change_time_ns.to_le_bytes());
        out.extend_from_slice(&self.mtime_ns.to_le_bytes());
        out.extend_from_slice(&self.size.to_le_bytes());
        out.extend_from_slice(&self.attr_or_mode.to_le_bytes());
        out.push(u8::from(self.reliable));
    }

    const ENCODED_LEN: usize = 8 + 8 + 8 + 16 + 16 + 8 + 4 + 1;

    fn decode_from(body: &[u8], pos: &mut usize) -> Option<Self> {
        let s = body.get(*pos..*pos + Self::ENCODED_LEN)?;
        *pos += Self::ENCODED_LEN;
        let volume_id = u64::from_le_bytes(s[0..8].try_into().ok()?);
        let file_id_lo = u64::from_le_bytes(s[8..16].try_into().ok()?);
        let file_id_hi = u64::from_le_bytes(s[16..24].try_into().ok()?);
        let change_time_ns = i128::from_le_bytes(s[24..40].try_into().ok()?);
        let mtime_ns = u128::from_le_bytes(s[40..56].try_into().ok()?);
        let size = u64::from_le_bytes(s[56..64].try_into().ok()?);
        let attr_or_mode = u32::from_le_bytes(s[64..68].try_into().ok()?);
        let reliable = s[68] != 0;
        Some(Self {
            volume_id,
            file_id_lo,
            file_id_hi,
            change_time_ns,
            mtime_ns,
            size,
            attr_or_mode,
            reliable,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedIgnoreDep {
    pub rel_path: String,
    pub exists: bool,
    pub stamp: FileChangeStamp,
}

#[derive(Debug, Clone)]
pub struct IndexedFileRecord {
    pub rel_path: String,
    pub stamp: FileChangeStamp,
    pub line_count: u32,
    pub flags: u8,
}

impl IndexedFileRecord {
    #[inline]
    pub fn is_binary(&self) -> bool {
        (self.flags & FLAG_BINARY) != 0
    }

    #[inline]
    pub fn is_always_scan(&self) -> bool {
        (self.flags & FLAG_ALWAYS_SCAN) != 0 || !self.stamp.reliable
    }

    #[inline]
    pub fn has_line_count(&self) -> bool {
        (self.flags & FLAG_LINE_COUNT_VALID) != 0 && self.stamp.reliable
    }
}

/// Extracted per-file metadata + sorted deduplicated ASCII-lowercased trigrams.
#[derive(Debug, Clone)]
pub struct ExtractedFileIndex {
    pub record: IndexedFileRecord,
    pub trigrams: Vec<u32>,
}

/// Reusable O(1)-reset open-addressed trigram deduplicator (zero per-file heap churn).
pub struct TrigramScratch {
    slots: Vec<u32>,
    stamps: Vec<u16>,
    epoch: u16,
}

impl Default for TrigramScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl TrigramScratch {
    const CAP: usize = 16_384; // power of two >= 2x MAX_TRIGRAMS_PER_FILE
    const MASK: usize = Self::CAP - 1;

    pub fn new() -> Self {
        Self {
            slots: vec![0; Self::CAP],
            stamps: vec![0; Self::CAP],
            epoch: 1,
        }
    }

    #[inline]
    fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamps.fill(0);
            self.epoch = 1;
        }
    }

    #[inline]
    fn insert(&mut self, tri: u32) -> bool {
        let mut idx = ((tri.wrapping_mul(0x9E37_79B1)) >> 18) as usize & Self::MASK;
        let g = self.epoch;
        loop {
            if self.stamps[idx] != g {
                self.stamps[idx] = g;
                self.slots[idx] = tri;
                return true;
            }
            if self.slots[idx] == tri {
                return false;
            }
            idx = (idx + 1) & Self::MASK;
        }
    }
}

#[inline]
fn pack_trigram(b0: u8, b1: u8, b2: u8) -> u32 {
    ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32)
}

#[inline]
fn has_unicode_ascii_fold_trap(bytes: &[u8]) -> bool {
    let mut i = 0;
    let n = bytes.len();
    while i < n {
        let b = bytes[i];
        // U+017F (LATIN SMALL LETTER LONG S) -> 0xC5 0xBF
        if b == 0xC5 && i + 1 < n && bytes[i + 1] == 0xBF {
            return true;
        }
        // U+212A (KELVIN SIGN) -> 0xE2 0x84 0xAA
        if b == 0xE2 && i + 2 < n && bytes[i + 1] == 0x84 && bytes[i + 2] == 0xAA {
            return true;
        }
        i += 1;
    }
    false
}

pub fn mtime_to_ns(mtime: Option<SystemTime>) -> u128 {
    mtime
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

pub fn is_mtime_racy(mtime: Option<SystemTime>) -> bool {
    let Some(t) = mtime else {
        return true;
    };
    match SystemTime::now().duration_since(t) {
        Ok(age) => age <= INDEX_RACY_WINDOW,
        Err(_) => true, // future timestamp or clock anomaly -> fail closed
    }
}

/// Extract exact metadata and ASCII-lowercased trigrams with zero false negatives.
pub fn extract_file_record(
    rel_path: String,
    bytes: &[u8],
    stamp: FileChangeStamp,
    scratch: &mut TrigramScratch,
) -> ExtractedFileIndex {
    let line_count = memchr::memchr_iter(b'\n', bytes).count();
    let (lc_val, lc_flag) = match u32::try_from(line_count) {
        Ok(v) if stamp.reliable => (v, FLAG_LINE_COUNT_VALID),
        _ => (0, 0),
    };

    if !stamp.reliable {
        return ExtractedFileIndex {
            record: IndexedFileRecord {
                rel_path,
                stamp,
                line_count: 0,
                flags: FLAG_ALWAYS_SCAN,
            },
            trigrams: Vec::new(),
        };
    }

    let sample = &bytes[..bytes.len().min(8192)];
    if memchr::memchr(0, sample).is_some() {
        // UTF-16 BOM or binary blob: never prune UTF-16, mark binary otherwise.
        let is_utf16 = bytes.starts_with(b"\xFF\xFE") || bytes.starts_with(b"\xFE\xFF");
        let flags = if is_utf16 {
            FLAG_ALWAYS_SCAN | lc_flag
        } else {
            FLAG_BINARY | lc_flag
        };
        return ExtractedFileIndex {
            record: IndexedFileRecord {
                rel_path,
                stamp,
                line_count: lc_val,
                flags,
            },
            trigrams: Vec::new(),
        };
    }

    if bytes.len() > MAX_INDEXED_FILE_BYTES
        || std::str::from_utf8(bytes).is_err()
        || (!bytes.is_ascii() && has_unicode_ascii_fold_trap(bytes))
    {
        return ExtractedFileIndex {
            record: IndexedFileRecord {
                rel_path,
                stamp,
                line_count: lc_val,
                flags: FLAG_ALWAYS_SCAN | lc_flag,
            },
            trigrams: Vec::new(),
        };
    }

    if bytes.len() < 3 {
        return ExtractedFileIndex {
            record: IndexedFileRecord {
                rel_path,
                stamp,
                line_count: lc_val,
                flags: FLAG_ALWAYS_SCAN | lc_flag,
            },
            trigrams: Vec::new(),
        };
    }

    scratch.reset();
    let mut trigrams = Vec::with_capacity(bytes.len().min(1024));
    for w in bytes.windows(3) {
        let tri = pack_trigram(
            w[0].to_ascii_lowercase(),
            w[1].to_ascii_lowercase(),
            w[2].to_ascii_lowercase(),
        );
        if scratch.insert(tri) {
            if trigrams.len() >= MAX_TRIGRAMS_PER_FILE {
                return ExtractedFileIndex {
                    record: IndexedFileRecord {
                        rel_path,
                        stamp,
                        line_count: lc_val,
                        flags: FLAG_ALWAYS_SCAN | lc_flag,
                    },
                    trigrams: Vec::new(),
                };
            }
            trigrams.push(tri);
        }
    }
    trigrams.sort_unstable();

    ExtractedFileIndex {
        record: IndexedFileRecord {
            rel_path,
            stamp,
            line_count: lc_val,
            flags: FLAG_INDEXED | lc_flag,
        },
        trigrams,
    }
}

#[derive(Debug, Clone, Copy)]
struct TrigramEntry {
    trigram: u32,
    offset: u32,
    len: u32,
}

/// Loaded, checksum-verified persistent workspace trigram index.
#[derive(Debug, Clone)]
pub struct PersistentWorkspaceIndex {
    pub respect_gitignore: bool,
    pub include_hidden: bool,
    pub ignore_deps: Vec<IndexedIgnoreDep>,
    pub files: Vec<IndexedFileRecord>,
    by_rel_path: HashMap<String, usize>,
    trigram_dict: Vec<TrigramEntry>,
    postings_blob: Vec<u8>,
}

/// Candidate result returned by trigram lookup.
pub enum CandidateSet {
    /// Query cannot be safely pruned; scan all files.
    AllFiles,
    /// Sorted, deduplicated `doc_id` indices (includes all `FLAG_ALWAYS_SCAN` files).
    DocIds(Vec<u32>),
}

impl PersistentWorkspaceIndex {
    /// Build a compact in-memory index ready for serialization and immediate querying.
    pub fn build(
        respect_gitignore: bool,
        include_hidden: bool,
        ignore_deps: Vec<IndexedIgnoreDep>,
        mut extracted: Vec<ExtractedFileIndex>,
    ) -> Self {
        extracted.sort_by(|a, b| a.record.rel_path.cmp(&b.record.rel_path));
        let mut files = Vec::with_capacity(extracted.len());
        let mut by_rel_path = HashMap::with_capacity(extracted.len());
        let mut inverted: HashMap<u32, Vec<u32>> =
            HashMap::with_capacity(extracted.len().saturating_mul(16).min(65_536));

        for (doc_id, item) in extracted.into_iter().enumerate() {
            let doc_u32 = doc_id as u32;
            by_rel_path.insert(item.record.rel_path.clone(), doc_id);
            files.push(item.record);
            for tri in item.trigrams {
                inverted.entry(tri).or_default().push(doc_u32);
            }
        }

        let mut sorted_tris: Vec<(u32, Vec<u32>)> = inverted.into_iter().collect();
        sorted_tris.sort_unstable_by_key(|(tri, _)| *tri);

        let mut trigram_dict = Vec::with_capacity(sorted_tris.len());
        let mut postings_blob =
            Vec::with_capacity(files.len().saturating_mul(128).min(4 * 1024 * 1024));
        for (tri, docs) in sorted_tris {
            let offset = postings_blob.len() as u32;
            let mut prev = 0u32;
            for doc in docs {
                let delta = doc - prev;
                prev = doc;
                encode_varint(delta, &mut postings_blob);
            }
            let len = postings_blob.len() as u32 - offset;
            trigram_dict.push(TrigramEntry {
                trigram: tri,
                offset,
                len,
            });
        }

        Self {
            respect_gitignore,
            include_hidden,
            ignore_deps,
            files,
            by_rel_path,
            trigram_dict,
            postings_blob,
        }
    }

    pub fn lookup_file(&self, rel_path: &str) -> Option<(usize, &IndexedFileRecord)> {
        let &idx = self.by_rel_path.get(rel_path)?;
        self.files.get(idx).map(|r| (idx, r))
    }

    /// Synchronously verify all recorded ignore-rule files against current OS identity
    /// and metadata change timestamps (`FileChangeStamp`).
    pub fn ignore_deps_valid(&self, base_dir: &Path) -> bool {
        for dep in &self.ignore_deps {
            let p = base_dir.join(&dep.rel_path);
            let live = FileChangeStamp::query(&p);
            match (dep.exists, live) {
                (false, None) => {}
                (true, Some(live_stamp)) => {
                    if !dep.stamp.strictly_matches(&live_stamp) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }

    fn decode_postings(&self, entry: TrigramEntry) -> Vec<u32> {
        let start = entry.offset as usize;
        let end = start.saturating_add(entry.len as usize);
        if end > self.postings_blob.len() {
            return Vec::new();
        }
        let mut slice = &self.postings_blob[start..end];
        let mut out = Vec::new();
        let mut acc = 0u32;
        while let Some((delta, rest)) = decode_varint(slice) {
            acc = acc.saturating_add(delta);
            out.push(acc);
            slice = rest;
        }
        out
    }

    fn lookup_trigram(&self, tri: u32) -> Option<TrigramEntry> {
        self.trigram_dict
            .binary_search_by_key(&tri, |e| e.trigram)
            .ok()
            .map(|idx| self.trigram_dict[idx])
    }

    /// Compute a zero-false-negative candidate `doc_id` set for literal patterns.
    pub fn candidates_for_literals(
        &self,
        patterns: &[String],
        case_insensitive: bool,
    ) -> CandidateSet {
        if patterns.is_empty() {
            return CandidateSet::AllFiles;
        }
        let mut union_docs: Vec<u32> = Vec::new();

        for pat in patterns {
            let bytes = pat.as_bytes();
            if bytes.len() < 3 || (case_insensitive && !bytes.is_ascii()) {
                return CandidateSet::AllFiles;
            }
            let mut entries: Vec<TrigramEntry> = Vec::new();
            let mut missing_trigram = false;
            for w in bytes.windows(3) {
                let tri = pack_trigram(
                    w[0].to_ascii_lowercase(),
                    w[1].to_ascii_lowercase(),
                    w[2].to_ascii_lowercase(),
                );
                match self.lookup_trigram(tri) {
                    Some(e) => entries.push(e),
                    None => {
                        missing_trigram = true;
                        break;
                    }
                }
            }
            if missing_trigram {
                continue; // 0 indexed files contain this pattern; ALWAYS_SCAN files added below.
            }
            // Pick up to 4 rarest trigrams (smallest encoded posting lengths) and intersect.
            entries.sort_unstable_by_key(|e| e.len);
            entries.dedup_by_key(|e| e.trigram);
            entries.truncate(4);

            let mut cur = self.decode_postings(entries[0]);
            for e in &entries[1..] {
                if cur.is_empty() {
                    break;
                }
                let next = self.decode_postings(*e);
                cur = intersect_sorted(&cur, &next);
            }
            union_docs.extend(cur);
        }

        // Always include every `FLAG_ALWAYS_SCAN` (or unreliable-FS) file so zero false negatives are guaranteed.
        for (doc_id, f) in self.files.iter().enumerate() {
            if f.is_always_scan() {
                union_docs.push(doc_id as u32);
            }
        }
        union_docs.sort_unstable();
        union_docs.dedup();
        CandidateSet::DocIds(union_docs)
    }

    /// Serialize to compact binary format (`AERIDX02`) with SHA-256 body checksum.
    pub fn encode(&self) -> Option<Vec<u8>> {
        let est = self
            .files
            .len()
            .saturating_mul(FileChangeStamp::ENCODED_LEN + 24)
            .saturating_add(self.postings_blob.len())
            .saturating_add(256);
        let mut body = Vec::with_capacity(est.min(MAX_SINGLE_INDEX_BYTES));

        for dep in &self.ignore_deps {
            let rb = dep.rel_path.as_bytes();
            let rlen = u16::try_from(rb.len()).ok()?;
            body.extend_from_slice(&rlen.to_le_bytes());
            body.extend_from_slice(rb);
            body.push(u8::from(dep.exists));
            dep.stamp.encode_into(&mut body);
        }

        for f in &self.files {
            let rb = f.rel_path.as_bytes();
            let rlen = u16::try_from(rb.len()).ok()?;
            body.extend_from_slice(&rlen.to_le_bytes());
            body.extend_from_slice(rb);
            f.stamp.encode_into(&mut body);
            body.extend_from_slice(&f.line_count.to_le_bytes());
            body.push(f.flags);
        }

        for e in &self.trigram_dict {
            body.extend_from_slice(&e.trigram.to_le_bytes());
            body.extend_from_slice(&e.offset.to_le_bytes());
            body.extend_from_slice(&e.len.to_le_bytes());
        }

        let blob_len = u32::try_from(self.postings_blob.len()).ok()?;
        body.extend_from_slice(&blob_len.to_le_bytes());
        body.extend_from_slice(&self.postings_blob);

        if HEADER_LEN.saturating_add(body.len()) > MAX_SINGLE_INDEX_BYTES {
            return None;
        }

        let mut hasher = Sha256::new();
        hasher.update(&body);
        let digest: [u8; 32] = hasher.finalize().into();

        let mut out = Vec::with_capacity(HEADER_LEN + body.len());
        out.extend_from_slice(&INDEX_MAGIC);
        out.extend_from_slice(&INDEX_VERSION.to_le_bytes());
        let flags: u32 = u32::from(self.respect_gitignore) | (u32::from(self.include_hidden) << 1);
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&u32::try_from(self.files.len()).ok()?.to_le_bytes());
        out.extend_from_slice(&u32::try_from(self.trigram_dict.len()).ok()?.to_le_bytes());
        out.extend_from_slice(&u32::try_from(self.ignore_deps.len()).ok()?.to_le_bytes());
        out.extend_from_slice(&digest);
        debug_assert_eq!(out.len(), HEADER_LEN);
        out.extend_from_slice(&body);
        Some(out)
    }

    /// Decode and verify magic, version, structural bounds, posting offsets, and SHA-256 checksum.
    pub fn decode(raw: &[u8]) -> Option<Self> {
        if raw.len() < HEADER_LEN || raw.len() > MAX_SINGLE_INDEX_BYTES {
            return None;
        }
        if raw[0..8] != INDEX_MAGIC {
            return None;
        }
        let version = u32::from_le_bytes(raw[8..12].try_into().ok()?);
        if version != INDEX_VERSION {
            return None;
        }
        let flags = u32::from_le_bytes(raw[12..16].try_into().ok()?);
        let respect_gitignore = (flags & 1) != 0;
        let include_hidden = (flags & 2) != 0;
        let file_count = u32::from_le_bytes(raw[16..20].try_into().ok()?) as usize;
        let trigram_count = u32::from_le_bytes(raw[20..24].try_into().ok()?) as usize;
        let dep_count = u32::from_le_bytes(raw[24..28].try_into().ok()?) as usize;
        let expected_sha = &raw[28..60];

        let body = &raw[HEADER_LEN..];
        // Pre-validate counts against minimum serialized record sizes BEFORE any allocation.
        let min_dep_bytes = dep_count.checked_mul(2 + 1 + FileChangeStamp::ENCODED_LEN)?;
        let min_file_bytes = file_count.checked_mul(2 + FileChangeStamp::ENCODED_LEN + 4 + 1)?;
        let min_tri_bytes = trigram_count.checked_mul(12)?;
        if min_dep_bytes
            .checked_add(min_file_bytes)?
            .checked_add(min_tri_bytes)?
            .checked_add(4)?
            > body.len()
        {
            return None;
        }

        let mut hasher = Sha256::new();
        hasher.update(body);
        let actual_sha: [u8; 32] = hasher.finalize().into();
        if actual_sha.as_slice() != expected_sha {
            return None;
        }

        let mut pos = 0usize;
        let read_u16 = |p: &mut usize| -> Option<u16> {
            let s = body.get(*p..*p + 2)?;
            *p += 2;
            Some(u16::from_le_bytes(s.try_into().ok()?))
        };
        let read_u32 = |p: &mut usize| -> Option<u32> {
            let s = body.get(*p..*p + 4)?;
            *p += 4;
            Some(u32::from_le_bytes(s.try_into().ok()?))
        };

        let mut ignore_deps = Vec::with_capacity(dep_count);
        for _ in 0..dep_count {
            let rlen = read_u16(&mut pos)? as usize;
            let rel_bytes = body.get(pos..pos + rlen)?;
            pos += rlen;
            let rel_path = std::str::from_utf8(rel_bytes).ok()?.to_owned();
            let exists = *body.get(pos)? != 0;
            pos += 1;
            let stamp = FileChangeStamp::decode_from(body, &mut pos)?;
            ignore_deps.push(IndexedIgnoreDep {
                rel_path,
                exists,
                stamp,
            });
        }

        let mut files = Vec::with_capacity(file_count);
        let mut by_rel_path = HashMap::with_capacity(file_count);
        for doc_id in 0..file_count {
            let rlen = read_u16(&mut pos)? as usize;
            let rel_bytes = body.get(pos..pos + rlen)?;
            pos += rlen;
            let rel_path = std::str::from_utf8(rel_bytes).ok()?.to_owned();
            let stamp = FileChangeStamp::decode_from(body, &mut pos)?;
            let line_count = read_u32(&mut pos)?;
            let f_flags = *body.get(pos)?;
            pos += 1;
            by_rel_path.insert(rel_path.clone(), doc_id);
            files.push(IndexedFileRecord {
                rel_path,
                stamp,
                line_count,
                flags: f_flags,
            });
        }

        let mut trigram_dict = Vec::with_capacity(trigram_count);
        let mut prev_tri: Option<u32> = None;
        for _ in 0..trigram_count {
            let trigram = read_u32(&mut pos)?;
            if let Some(p) = prev_tri
                && trigram <= p
            {
                return None; // trigram dictionary must be strictly sorted for binary search
            }
            prev_tri = Some(trigram);
            let offset = read_u32(&mut pos)?;
            let len = read_u32(&mut pos)?;
            trigram_dict.push(TrigramEntry {
                trigram,
                offset,
                len,
            });
        }

        let blob_len = read_u32(&mut pos)? as usize;
        let blob = body.get(pos..pos + blob_len)?.to_vec();
        pos += blob_len;
        if pos != body.len() {
            return None;
        }
        // Validate every posting slice bounds at decode time.
        for e in &trigram_dict {
            let end = (e.offset as usize).checked_add(e.len as usize)?;
            if end > blob.len() {
                return None;
            }
        }

        Some(Self {
            respect_gitignore,
            include_hidden,
            ignore_deps,
            files,
            by_rel_path,
            trigram_dict,
            postings_blob: blob,
        })
    }
}

pub fn persistent_index_enabled() -> bool {
    !matches!(
        env::var("AER_DISABLE_PERSISTENT_INDEX").as_deref(),
        Ok("1" | "true" | "TRUE")
    )
}

/// Resolve the per-user persistent index cache directory (never inside a repository).
pub fn resolve_index_dir() -> Option<PathBuf> {
    if !persistent_index_enabled() {
        return None;
    }
    if let Ok(custom) = env::var("AER_INDEX_DIR")
        && !custom.trim().is_empty()
    {
        return Some(PathBuf::from(custom));
    }
    #[cfg(windows)]
    {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|p| p.join("aer").join("index"))
    }
    #[cfg(target_os = "macos")]
    {
        env::var_os("HOME")
            .map(PathBuf::from)
            .map(|p| p.join("Library").join("Caches").join("aer").join("index"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = env::var_os("XDG_CACHE_HOME")
            && !xdg.is_empty()
        {
            return Some(PathBuf::from(xdg).join("aer").join("index"));
        }
        env::var_os("HOME")
            .map(PathBuf::from)
            .map(|p| p.join(".cache").join("aer").join("index"))
    }
}

pub fn index_file_path_in_dir(
    index_dir: &Path,
    target_dir: &Path,
    respect_gitignore: bool,
    include_hidden: bool,
) -> PathBuf {
    let canon = fs::canonicalize(target_dir).unwrap_or_else(|_| target_dir.to_path_buf());
    let mut h = Sha256::new();
    h.update(INDEX_MAGIC);
    h.update(INDEX_VERSION.to_le_bytes());
    h.update(canon.to_string_lossy().as_bytes());
    h.update(b"\0");
    h.update([u8::from(respect_gitignore), u8::from(include_hidden)]);
    let digest = h.finalize();
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    index_dir.join(format!("{hex}.aidx"))
}

pub fn index_file_path(
    target_dir: &Path,
    respect_gitignore: bool,
    include_hidden: bool,
) -> Option<PathBuf> {
    let dir = resolve_index_dir()?;
    Some(index_file_path_in_dir(
        &dir,
        target_dir,
        respect_gitignore,
        include_hidden,
    ))
}

/// Load and SHA-256-verify the persistent index for `target_dir` from an explicit `index_dir`.
pub fn load_index_from_dir(
    index_dir: &Path,
    target_dir: &Path,
    respect_gitignore: bool,
    include_hidden: bool,
) -> Option<PersistentWorkspaceIndex> {
    let path = index_file_path_in_dir(index_dir, target_dir, respect_gitignore, include_hidden);
    let file = fs::File::open(&path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_SINGLE_INDEX_BYTES as u64 {
        return None;
    }
    let mut raw = Vec::with_capacity((meta.len() as usize).min(MAX_SINGLE_INDEX_BYTES));
    let mut limited = file.take((MAX_SINGLE_INDEX_BYTES as u64) + 1);
    limited.read_to_end(&mut raw).ok()?;
    if raw.len() > MAX_SINGLE_INDEX_BYTES {
        return None;
    }
    let idx = PersistentWorkspaceIndex::decode(&raw)?;
    if idx.respect_gitignore != respect_gitignore || idx.include_hidden != include_hidden {
        return None;
    }
    Some(idx)
}

/// Load and SHA-256-verify the persistent index for `target_dir` if present,
/// strictly capping reads against concurrent file growth.
pub fn load_index(
    target_dir: &Path,
    respect_gitignore: bool,
    include_hidden: bool,
) -> Option<PersistentWorkspaceIndex> {
    let dir = resolve_index_dir()?;
    load_index_from_dir(&dir, target_dir, respect_gitignore, include_hidden)
}

/// Atomically write the persistent index into an explicit `index_dir` and enforce disk quota.
pub fn save_index_to_dir(
    index_dir: &Path,
    target_dir: &Path,
    index: &PersistentWorkspaceIndex,
) -> Option<PathBuf> {
    let dest = index_file_path_in_dir(
        index_dir,
        target_dir,
        index.respect_gitignore,
        index.include_hidden,
    );
    let parent = dest.parent()?;
    fs::create_dir_all(parent).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    let encoded = index.encode()?;

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".aeridx-{}-{seq}.tmp", std::process::id()));
    {
        let mut f = fs::File::create(&tmp).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
        if f.write_all(&encoded).is_err() {
            drop(f);
            let _ = fs::remove_file(&tmp);
            return None;
        }
        let _ = f.sync_data();
    }

    #[cfg(windows)]
    let replaced = aer_backend_windows::file_identity::atomic_replace_file(&tmp, &dest).is_ok();
    #[cfg(not(windows))]
    let replaced = fs::rename(&tmp, &dest).is_ok();

    if !replaced {
        let _ = fs::remove_file(&tmp);
        return None;
    }
    enforce_disk_quota(parent);
    Some(dest)
}

/// Atomically write the persistent index via temp-file + OS atomic replace and enforce disk quota.
pub fn save_index(target_dir: &Path, index: &PersistentWorkspaceIndex) -> Option<PathBuf> {
    let dir = resolve_index_dir()?;
    save_index_to_dir(&dir, target_dir, index)
}

fn enforce_disk_quota(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    for ent in rd.flatten() {
        let p = ent.path();
        let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        // Reclaim stale interrupted temp files older than STALE_TMP_AGE.
        if fname.starts_with(".aeridx-") && fname.ends_with(".tmp") {
            if let Ok(m) = ent.metadata()
                && let Ok(mod_t) = m.modified()
                && now
                    .duration_since(mod_t)
                    .is_ok_and(|age| age >= STALE_TMP_AGE)
            {
                let _ = fs::remove_file(&p);
            }
            continue;
        }
        if p.extension().and_then(|e| e.to_str()) != Some("aidx") {
            continue;
        }
        if let Ok(m) = ent.metadata() {
            let len = m.len();
            let mod_t = m.modified().unwrap_or(UNIX_EPOCH);
            total = total.saturating_add(len);
            entries.push((p, len, mod_t));
        }
    }
    if total <= MAX_INDEX_DISK_TOTAL_BYTES {
        return;
    }
    entries.sort_by_key(|(_, _, t)| *t);
    for (p, len, _) in entries {
        if total <= MAX_INDEX_DISK_TOTAL_BYTES {
            break;
        }
        if fs::remove_file(&p).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

pub fn collect_ignore_dep_records(base_dir: &Path, dep_paths: &[PathBuf]) -> Vec<IndexedIgnoreDep> {
    let mut out = Vec::new();
    for p in dep_paths {
        let rel = p
            .strip_prefix(base_dir)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| p.to_string_lossy().into_owned());
        if let Some(stamp) = FileChangeStamp::query(p) {
            out.push(IndexedIgnoreDep {
                rel_path: rel,
                exists: true,
                stamp,
            });
        } else {
            out.push(IndexedIgnoreDep {
                rel_path: rel,
                exists: false,
                stamp: FileChangeStamp::unreliable(0, 0),
            });
        }
    }
    out
}

/// Verify an optional `FileStamp` helper re-exported for index consumers.
pub fn file_stamp_matches(path: &Path, stamp: &FileStamp) -> bool {
    stamp.matches_current(path)
}

#[inline]
fn encode_varint(mut v: u32, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push(((v as u8) & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
fn decode_varint(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let mut val = 0u32;
    let mut shift = 0u32;
    for (i, &b) in bytes.iter().enumerate() {
        if shift >= 32 {
            return None;
        }
        val |= ((b & 0x7F) as u32) << shift;
        if (b & 0x80) == 0 {
            return Some((val, &bytes[i + 1..]));
        }
        shift += 7;
    }
    None
}

fn intersect_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len().min(b.len()));
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_reliable_stamp(id: u64, size: u64) -> FileChangeStamp {
        FileChangeStamp {
            volume_id: 42,
            file_id_lo: id,
            file_id_hi: 0,
            change_time_ns: 1_600_000_000_000_000_000,
            mtime_ns: 1_600_000_000_000_000_000,
            size,
            attr_or_mode: 0o644,
            reliable: true,
        }
    }

    #[test]
    fn roundtrip_encode_decode_and_corruption_detection() {
        let mut scratch = TrigramScratch::new();
        let f0 = extract_file_record(
            "a.rs".into(),
            b"pub fn alpha_omega() {}\n",
            synthetic_reliable_stamp(1, 24),
            &mut scratch,
        );
        let f1 = extract_file_record(
            "b.rs".into(),
            b"pub fn beta_gamma() {}\n",
            synthetic_reliable_stamp(2, 23),
            &mut scratch,
        );
        let idx = PersistentWorkspaceIndex::build(true, false, Vec::new(), vec![f0, f1]);
        let mut bytes = idx.encode().expect("encode");
        let decoded = PersistentWorkspaceIndex::decode(&bytes).expect("decode");
        assert_eq!(decoded.files.len(), 2);

        match decoded.candidates_for_literals(&["alpha_omega".into()], false) {
            CandidateSet::DocIds(ids) => assert_eq!(ids, vec![0]),
            CandidateSet::AllFiles => panic!("expected narrowed candidates"),
        }

        // Flip 1 bit in body -> SHA-256 verification must reject!
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        assert!(PersistentWorkspaceIndex::decode(&bytes).is_none());
    }

    #[test]
    fn always_scan_prevents_false_negatives_for_short_unreliable_and_unicode_trap() {
        let mut scratch = TrigramScratch::new();
        // Kelvin sign U+212A folds with ASCII 'k' in Unicode case-insensitive search.
        let trap = "abc\u{212A}def".as_bytes();
        let f0 = extract_file_record(
            "trap.txt".into(),
            trap,
            synthetic_reliable_stamp(10, trap.len() as u64),
            &mut scratch,
        );
        assert!(f0.record.is_always_scan());

        let f1 = extract_file_record(
            "tiny.txt".into(),
            b"hi",
            synthetic_reliable_stamp(11, 2),
            &mut scratch,
        );
        assert!(f1.record.is_always_scan());

        // Unreliable filesystem (e.g. FAT32/exFAT/SMB) MUST always scan and never trust line_count.
        let f2 = extract_file_record(
            "fat32.rs".into(),
            b"pub fn gamma_delta() {}\n",
            FileChangeStamp::unreliable(24, 1_600_000_000_000_000_000),
            &mut scratch,
        );
        assert!(f2.record.is_always_scan());
        assert!(!f2.record.has_line_count());

        let idx = PersistentWorkspaceIndex::build(true, false, Vec::new(), vec![f0, f1, f2]);
        match idx.candidates_for_literals(&["nonexistent_symbol".into()], false) {
            CandidateSet::DocIds(ids) => assert_eq!(ids, vec![0, 1, 2]),
            CandidateSet::AllFiles => panic!("expected always_scan list"),
        }
    }

    #[test]
    fn malformed_header_counts_are_rejected_without_over_allocation() {
        let mut bad = vec![0u8; HEADER_LEN + 16];
        bad[0..8].copy_from_slice(&INDEX_MAGIC);
        bad[8..12].copy_from_slice(&INDEX_VERSION.to_le_bytes());
        // Claim 10 million files in a 16-byte body -> must reject immediately.
        bad[16..20].copy_from_slice(&10_000_000u32.to_le_bytes());
        assert!(PersistentWorkspaceIndex::decode(&bad).is_none());
    }
}
