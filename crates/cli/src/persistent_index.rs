//! Correctness-first, zero-`unsafe`, checksum-verified persistent workspace trigram index.
//!
//! Storage policy:
//! - Never writes inside untrusted repositories; stores under `AER_INDEX_DIR`
//!   (if explicitly set) or the per-user OS cache directory (`%LOCALAPPDATA%/aer/index`,
//!   `~/Library/Caches/aer/index`, `$XDG_CACHE_HOME/aer/index`).
//! - Uses atomic temp-file + rename publication and SHA-256 body checksums so
//!   corrupted, truncated, or version-mismatched files fail closed and rebuild cleanly.
//! - Treats indexed trigram postings strictly as a zero-false-negative accelerator:
//!   binary, UTF-16 BOM, non-UTF-8, oversized (>128 KiB), Unicode case-fold trap
//!   (`U+017F`, `U+212A`), high-cardinality (>8,192 trigrams), and racy-mtime
//!   (`<= 2s`) files are never pruned.

use std::{
    collections::HashMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use sha2::{Digest, Sha256};

use crate::cache::FileStamp;

const INDEX_MAGIC: [u8; 8] = *b"AERIDX01";
const INDEX_VERSION: u32 = 1;
const HEADER_LEN: usize = 60;

/// Maximum size of a single file eligible for trigram indexing (128 KiB).
pub const MAX_INDEXED_FILE_BYTES: usize = 128 * 1024;
/// Maximum distinct trigrams extracted per file before falling back to `FLAG_ALWAYS_SCAN`.
pub const MAX_TRIGRAMS_PER_FILE: usize = 8_192;
/// Maximum size of a single serialized `.aidx` index file (32 MiB).
pub const MAX_SINGLE_INDEX_BYTES: usize = 32 * 1024 * 1024;
/// Maximum total disk usage across all `.aidx` files in the index directory (128 MiB).
pub const MAX_INDEX_DISK_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
/// Racy modification timestamp guard window (files modified within 2s are always scanned).
pub const INDEX_RACY_WINDOW: Duration = Duration::from_secs(2);

pub const FLAG_BINARY: u8 = 1 << 0;
pub const FLAG_ALWAYS_SCAN: u8 = 1 << 1;
pub const FLAG_INDEXED: u8 = 1 << 2;
pub const FLAG_LINE_COUNT_VALID: u8 = 1 << 3;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedIgnoreDep {
    pub rel_path: String,
    pub exists: bool,
    pub size: u64,
    pub mtime_ns: u128,
}

#[derive(Debug, Clone)]
pub struct IndexedFileRecord {
    pub rel_path: String,
    pub size: u64,
    pub mtime_ns: u128,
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
        (self.flags & FLAG_ALWAYS_SCAN) != 0
    }

    #[inline]
    pub fn has_line_count(&self) -> bool {
        (self.flags & FLAG_LINE_COUNT_VALID) != 0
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
    size: u64,
    mtime_ns: u128,
    scratch: &mut TrigramScratch,
) -> ExtractedFileIndex {
    let line_count = memchr::memchr_iter(b'\n', bytes).count();
    let (lc_val, lc_flag) = match u32::try_from(line_count) {
        Ok(v) => (v, FLAG_LINE_COUNT_VALID),
        Err(_) => (0, 0),
    };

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
                size,
                mtime_ns,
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
                size,
                mtime_ns,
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
                size,
                mtime_ns,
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
                        size,
                        mtime_ns,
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
            size,
            mtime_ns,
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
        let mut inverted: HashMap<u32, Vec<u32>> = HashMap::new();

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
        let mut postings_blob = Vec::new();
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

    /// Synchronously verify all recorded ignore-rule files against current OS metadata.
    pub fn ignore_deps_valid(&self, base_dir: &Path) -> bool {
        for dep in &self.ignore_deps {
            let p = base_dir.join(&dep.rel_path);
            let meta = fs::metadata(&p).ok();
            match (dep.exists, meta) {
                (false, None) => {}
                (true, Some(m)) => {
                    let mtime = m.modified().ok();
                    if is_mtime_racy(mtime)
                        || m.len() != dep.size
                        || mtime_to_ns(mtime) != dep.mtime_ns
                    {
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

        // Always include every `FLAG_ALWAYS_SCAN` file so zero false negatives are guaranteed.
        for (doc_id, f) in self.files.iter().enumerate() {
            if f.is_always_scan() {
                union_docs.push(doc_id as u32);
            }
        }
        union_docs.sort_unstable();
        union_docs.dedup();
        CandidateSet::DocIds(union_docs)
    }

    /// Serialize to compact binary format with SHA-256 body checksum.
    pub fn encode(&self) -> Option<Vec<u8>> {
        let mut body = Vec::with_capacity(self.files.len() * 48 + self.postings_blob.len() + 256);

        for dep in &self.ignore_deps {
            let rb = dep.rel_path.as_bytes();
            let rlen = u16::try_from(rb.len()).ok()?;
            body.extend_from_slice(&rlen.to_le_bytes());
            body.extend_from_slice(rb);
            body.push(u8::from(dep.exists));
            body.extend_from_slice(&dep.size.to_le_bytes());
            body.extend_from_slice(&dep.mtime_ns.to_le_bytes());
        }

        for f in &self.files {
            let rb = f.rel_path.as_bytes();
            let rlen = u16::try_from(rb.len()).ok()?;
            body.extend_from_slice(&rlen.to_le_bytes());
            body.extend_from_slice(rb);
            body.extend_from_slice(&f.size.to_le_bytes());
            body.extend_from_slice(&f.mtime_ns.to_le_bytes());
            body.extend_from_slice(&f.line_count.to_le_bytes());
            body.push(f.flags);
        }

        for e in &self.trigram_dict {
            body.extend_from_slice(&e.trigram.to_le_bytes());
            body.extend_from_slice(&e.offset.to_le_bytes());
            body.extend_from_slice(&e.len.to_le_bytes());
        }

        body.extend_from_slice(&(self.postings_blob.len() as u32).to_le_bytes());
        body.extend_from_slice(&self.postings_blob);

        if HEADER_LEN + body.len() > MAX_SINGLE_INDEX_BYTES {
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
        out.extend_from_slice(&(self.files.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.trigram_dict.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.ignore_deps.len() as u32).to_le_bytes());
        out.extend_from_slice(&digest);
        debug_assert_eq!(out.len(), HEADER_LEN);
        out.extend_from_slice(&body);
        Some(out)
    }

    /// Decode and verify magic, version, bounds, and SHA-256 checksum.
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
        let read_u64 = |p: &mut usize| -> Option<u64> {
            let s = body.get(*p..*p + 8)?;
            *p += 8;
            Some(u64::from_le_bytes(s.try_into().ok()?))
        };
        let read_u128 = |p: &mut usize| -> Option<u128> {
            let s = body.get(*p..*p + 16)?;
            *p += 16;
            Some(u128::from_le_bytes(s.try_into().ok()?))
        };

        let mut ignore_deps = Vec::with_capacity(dep_count.min(256));
        for _ in 0..dep_count {
            let rlen = read_u16(&mut pos)? as usize;
            let rel_bytes = body.get(pos..pos + rlen)?;
            pos += rlen;
            let rel_path = std::str::from_utf8(rel_bytes).ok()?.to_owned();
            let exists = *body.get(pos)? != 0;
            pos += 1;
            let size = read_u64(&mut pos)?;
            let mtime_ns = read_u128(&mut pos)?;
            ignore_deps.push(IndexedIgnoreDep {
                rel_path,
                exists,
                size,
                mtime_ns,
            });
        }

        let mut files = Vec::with_capacity(file_count.min(200_000));
        let mut by_rel_path = HashMap::with_capacity(file_count.min(200_000));
        for doc_id in 0..file_count {
            let rlen = read_u16(&mut pos)? as usize;
            let rel_bytes = body.get(pos..pos + rlen)?;
            pos += rlen;
            let rel_path = std::str::from_utf8(rel_bytes).ok()?.to_owned();
            let size = read_u64(&mut pos)?;
            let mtime_ns = read_u128(&mut pos)?;
            let line_count = read_u32(&mut pos)?;
            let f_flags = *body.get(pos)?;
            pos += 1;
            by_rel_path.insert(rel_path.clone(), doc_id);
            files.push(IndexedFileRecord {
                rel_path,
                size,
                mtime_ns,
                line_count,
                flags: f_flags,
            });
        }

        let mut trigram_dict = Vec::with_capacity(trigram_count.min(2_000_000));
        for _ in 0..trigram_count {
            let trigram = read_u32(&mut pos)?;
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

pub fn index_file_path(
    target_dir: &Path,
    respect_gitignore: bool,
    include_hidden: bool,
) -> Option<PathBuf> {
    let dir = resolve_index_dir()?;
    let mut h = Sha256::new();
    h.update(target_dir.to_string_lossy().as_bytes());
    h.update(b"\0");
    h.update([u8::from(respect_gitignore), u8::from(include_hidden)]);
    let digest = h.finalize();
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    Some(dir.join(format!("{hex}.aidx")))
}

/// Load and SHA-256-verify the persistent index for `target_dir` if present.
pub fn load_index(
    target_dir: &Path,
    respect_gitignore: bool,
    include_hidden: bool,
) -> Option<PersistentWorkspaceIndex> {
    let path = index_file_path(target_dir, respect_gitignore, include_hidden)?;
    let meta = fs::metadata(&path).ok()?;
    if meta.len() as usize > MAX_SINGLE_INDEX_BYTES {
        return None;
    }
    let raw = fs::read(&path).ok()?;
    let idx = PersistentWorkspaceIndex::decode(&raw)?;
    if idx.respect_gitignore != respect_gitignore || idx.include_hidden != include_hidden {
        return None;
    }
    Some(idx)
}

/// Atomically write the persistent index via temp-file + rename and enforce disk quota.
pub fn save_index(target_dir: &Path, index: &PersistentWorkspaceIndex) -> Option<PathBuf> {
    let dest = index_file_path(target_dir, index.respect_gitignore, index.include_hidden)?;
    let parent = dest.parent()?;
    fs::create_dir_all(parent).ok()?;
    let encoded = index.encode()?;

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".aeridx-{}-{seq}.tmp", std::process::id()));
    {
        let mut f = fs::File::create(&tmp).ok()?;
        f.write_all(&encoded).ok()?;
        let _ = f.sync_data();
    }
    // Windows rename fails if destination exists; remove destination only after temp is flushed.
    #[cfg(windows)]
    if dest.exists() {
        let _ = fs::remove_file(&dest);
    }
    if fs::rename(&tmp, &dest).is_err() {
        let _ = fs::remove_file(&tmp);
        return None;
    }
    enforce_disk_quota(parent);
    Some(dest)
}

fn enforce_disk_quota(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    for ent in rd.flatten() {
        let p = ent.path();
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
        if let Ok(m) = fs::metadata(p) {
            out.push(IndexedIgnoreDep {
                rel_path: rel,
                exists: true,
                size: m.len(),
                mtime_ns: mtime_to_ns(m.modified().ok()),
            });
        } else {
            out.push(IndexedIgnoreDep {
                rel_path: rel,
                exists: false,
                size: 0,
                mtime_ns: 0,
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

    #[test]
    fn roundtrip_encode_decode_and_corruption_detection() {
        let mut scratch = TrigramScratch::new();
        let f0 = extract_file_record(
            "a.rs".into(),
            b"pub fn alpha_omega() {}\n",
            24,
            12345,
            &mut scratch,
        );
        let f1 = extract_file_record(
            "b.rs".into(),
            b"pub fn beta_gamma() {}\n",
            23,
            12346,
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
    fn always_scan_prevents_false_negatives_for_short_and_unicode_trap() {
        let mut scratch = TrigramScratch::new();
        // Kelvin sign U+212A folds with ASCII 'k' in Unicode case-insensitive search.
        let trap = "abc\u{212A}def".as_bytes();
        let f0 = extract_file_record("trap.txt".into(), trap, trap.len() as u64, 1, &mut scratch);
        assert!(f0.record.is_always_scan());

        let f1 = extract_file_record("tiny.txt".into(), b"hi", 2, 1, &mut scratch);
        assert!(f1.record.is_always_scan());

        let idx = PersistentWorkspaceIndex::build(true, false, Vec::new(), vec![f0, f1]);
        match idx.candidates_for_literals(&["nonexistent_symbol".into()], false) {
            CandidateSet::DocIds(ids) => assert_eq!(ids, vec![0, 1]),
            CandidateSet::AllFiles => panic!("expected always_scan list"),
        }
    }
}
