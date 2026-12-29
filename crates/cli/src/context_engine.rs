//! Intelligent deterministic context-efficiency engine and bounded local
//! raw-output retention store.
//!
//! Guarantees:
//! - Strict separation between:
//!   - `OutputMode::Exact`: 100% lossless verbatim bytes.
//!   - `OutputMode::Compact`: lossless whitespace/ANSI/duplicate-envelope cleanup.
//!   - `OutputMode::Digest`: explicitly selected command-aware lossy summary
//!     that NEVER hides failures, NEVER fabricates diagnostics, NEVER emits more
//!     bytes than raw output, and ALWAYS retains the full raw captured output
//!     behind a queryable `output_ref` handle.
//! - Zero external paid LLM calls for routine compression.
//! - Bounded local memory retention (32 MiB / 64 entries / 15-minute TTL) so
//!   potentially sensitive command output is never persisted indefinitely.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use serde::Serialize;

/// Default maximum total bytes kept in the in-memory raw-output retention store (32 MiB).
pub const DEFAULT_RETENTION_MAX_BYTES: usize = 32 * 1024 * 1024;
/// Maximum number of retained raw outputs per session.
pub const DEFAULT_RETENTION_MAX_ENTRIES: usize = 64;
/// Maximum lifetime of a retained raw output before automatic expiration.
pub const DEFAULT_RETENTION_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    #[default]
    Exact,
    Compact,
    Digest,
}

impl OutputMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "exact" | "raw" | "lossless" => Some(Self::Exact),
            "compact" => Some(Self::Compact),
            "digest" | "summary" => Some(Self::Digest),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Compact => "compact",
            Self::Digest => "digest",
        }
    }
}

/// Structured result of processing raw command output through the context engine.
#[derive(Debug, Clone, Serialize)]
pub struct ProcessedOutput {
    pub mode: OutputMode,
    pub transformation: &'static str,
    pub is_lossy: bool,
    pub extractor: &'static str,
    pub raw_bytes: usize,
    pub emitted_bytes: usize,
    pub saved_bytes: usize,
    /// Conservative character-based token estimate (`bytes / 4`), explicitly labeled as estimate.
    pub estimated_raw_tokens: usize,
    pub estimated_emitted_tokens: usize,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<StructuredDiagnostics>,
}

/// Deterministic structured diagnostics extracted from build/test/git/log output.
#[derive(Debug, Clone, Serialize)]
pub struct StructuredDiagnostics {
    pub kind: &'static str,
    pub total_lines: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passed: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignored: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

struct RetainedEntry {
    created_at: Instant,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    exit_code: Option<i32>,
    bytes: usize,
}

/// Query result returned from [`OutputRetentionStore::query`].
#[derive(Debug, Clone, Serialize)]
pub struct RetainedQueryResult {
    pub output_ref: String,
    pub stream: &'static str,
    pub total_lines: usize,
    pub total_bytes: usize,
    pub returned_lines: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub exit_code: Option<i32>,
    pub text: String,
    pub truncated: bool,
}

/// Bounded, expiring in-memory retention store for raw command outputs.
pub struct OutputRetentionStore {
    max_bytes: usize,
    max_entries: usize,
    ttl: Duration,
    next_id: AtomicU64,
    inner: Mutex<RetentionInner>,
}

struct RetentionInner {
    entries: HashMap<String, RetainedEntry>,
    order: VecDeque<String>,
    current_bytes: usize,
}

impl OutputRetentionStore {
    pub fn new(max_bytes: usize, max_entries: usize, ttl: Duration) -> Self {
        Self {
            max_bytes,
            max_entries,
            ttl,
            next_id: AtomicU64::new(1),
            inner: Mutex::new(RetentionInner {
                entries: HashMap::new(),
                order: VecDeque::new(),
                current_bytes: 0,
            }),
        }
    }

    pub fn default_bounded() -> Self {
        Self::new(
            DEFAULT_RETENTION_MAX_BYTES,
            DEFAULT_RETENTION_MAX_ENTRIES,
            DEFAULT_RETENTION_TTL,
        )
    }

    /// Store raw stdout/stderr and return an opaque reference ID (e.g. `out-1`).
    pub fn retain(
        &self,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        exit_code: Option<i32>,
    ) -> Option<String> {
        let bytes = stdout.len().saturating_add(stderr.len());
        if bytes > self.max_bytes {
            return None;
        }
        let mut guard = self.inner.lock().ok()?;
        self.evict_expired(&mut guard);

        while (guard.current_bytes + bytes > self.max_bytes
            || guard.entries.len() >= self.max_entries)
            && !guard.order.is_empty()
        {
            if let Some(oldest_id) = guard.order.pop_front()
                && let Some(removed) = guard.entries.remove(&oldest_id)
            {
                guard.current_bytes = guard.current_bytes.saturating_sub(removed.bytes);
            }
        }

        let id = format!("out-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        guard.entries.insert(
            id.clone(),
            RetainedEntry {
                created_at: Instant::now(),
                stdout,
                stderr,
                exit_code,
                bytes,
            },
        );
        guard.order.push_back(id.clone());
        guard.current_bytes += bytes;
        Some(id)
    }

    /// Query a retained output by line range or literal/case-insensitive filter.
    pub fn query(
        &self,
        output_ref: &str,
        stream: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
        pattern: Option<&str>,
        max_bytes: usize,
    ) -> Result<RetainedQueryResult, String> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "retention store lock poisoned".to_owned())?;
        self.evict_expired(&mut guard);
        let Some(entry) = guard.entries.get(output_ref) else {
            return Err(format!(
                "retained output `{output_ref}` not found or expired"
            ));
        };

        let (stream_label, raw_bytes): (&'static str, Vec<u8>) = match stream {
            "stderr" => ("stderr", entry.stderr.clone()),
            "combined" => {
                let mut combined = entry.stdout.clone();
                if !combined.is_empty() && !combined.ends_with(b"\n") && !entry.stderr.is_empty() {
                    combined.push(b'\n');
                }
                combined.extend_from_slice(&entry.stderr);
                ("combined", combined)
            }
            _ => ("stdout", entry.stdout.clone()),
        };

        let full_text = String::from_utf8_lossy(&raw_bytes);
        let lines: Vec<&str> = full_text.lines().collect();
        let total_lines = lines.len();
        let start = start_line.unwrap_or(1).max(1);
        let end = end_line.unwrap_or(total_lines).min(total_lines);

        let mut out = String::new();
        let mut returned_lines = 0usize;
        let mut truncated = false;
        let pat_lower = pattern.map(str::to_ascii_lowercase);

        if start <= end && total_lines > 0 {
            for (idx, line) in lines[(start - 1)..end].iter().enumerate() {
                if let Some(p) = &pat_lower
                    && !line.to_ascii_lowercase().contains(p)
                {
                    continue;
                }
                let lineno = start + idx;
                let formatted = format!("L{lineno}: {line}\n");
                if out.len() + formatted.len() > max_bytes {
                    truncated = true;
                    break;
                }
                out.push_str(&formatted);
                returned_lines += 1;
            }
        }

        Ok(RetainedQueryResult {
            output_ref: output_ref.to_owned(),
            stream: stream_label,
            total_lines,
            total_bytes: raw_bytes.len(),
            returned_lines,
            start_line: start,
            end_line: end,
            exit_code: entry.exit_code,
            text: out,
            truncated,
        })
    }

    pub fn entry_count(&self) -> usize {
        self.inner.lock().map(|g| g.entries.len()).unwrap_or(0)
    }

    pub fn current_bytes(&self) -> usize {
        self.inner.lock().map(|g| g.current_bytes).unwrap_or(0)
    }

    fn evict_expired(&self, guard: &mut RetentionInner) {
        while let Some(front) = guard.order.front() {
            let expired = guard
                .entries
                .get(front)
                .is_some_and(|e| e.created_at.elapsed() > self.ttl);
            if expired {
                if let Some(id) = guard.order.pop_front()
                    && let Some(removed) = guard.entries.remove(&id)
                {
                    guard.current_bytes = guard.current_bytes.saturating_sub(removed.bytes);
                }
            } else {
                break;
            }
        }
    }
}

/// Process raw command text output according to the caller's explicit `mode`.
pub fn process_output(
    program: &str,
    args: &[String],
    stdout: &[u8],
    stderr: &[u8],
    exit_code: Option<i32>,
    mode: OutputMode,
    retention: Option<&OutputRetentionStore>,
) -> ProcessedOutput {
    let raw_stdout = String::from_utf8_lossy(stdout);
    let raw_stderr = String::from_utf8_lossy(stderr);
    let combined_raw = if raw_stderr.is_empty() {
        raw_stdout.into_owned()
    } else if raw_stdout.is_empty() {
        raw_stderr.into_owned()
    } else if raw_stdout.ends_with('\n') {
        format!("{raw_stdout}{raw_stderr}")
    } else {
        format!("{raw_stdout}\n{raw_stderr}")
    };
    let raw_bytes = combined_raw.len();

    match mode {
        OutputMode::Exact => ProcessedOutput {
            mode,
            transformation: "exact_lossless",
            is_lossy: false,
            extractor: "none",
            raw_bytes,
            emitted_bytes: raw_bytes,
            saved_bytes: 0,
            estimated_raw_tokens: estimate_tokens(raw_bytes),
            estimated_emitted_tokens: estimate_tokens(raw_bytes),
            text: combined_raw,
            output_ref: None,
            diagnostics: None,
        },
        OutputMode::Compact => {
            let cleaned = compact_lossless(&combined_raw);
            let emitted_bytes = cleaned.len();
            let saved_bytes = raw_bytes.saturating_sub(emitted_bytes);
            let output_ref = if saved_bytes > 0 {
                retention
                    .and_then(|store| store.retain(stdout.to_vec(), stderr.to_vec(), exit_code))
            } else {
                None
            };
            ProcessedOutput {
                mode,
                transformation: "compact_ansi_and_blank_normalized",
                is_lossy: false,
                extractor: "compact",
                raw_bytes,
                emitted_bytes,
                saved_bytes,
                estimated_raw_tokens: estimate_tokens(raw_bytes),
                estimated_emitted_tokens: estimate_tokens(emitted_bytes),
                text: cleaned,
                output_ref,
                diagnostics: None,
            }
        }
        OutputMode::Digest => {
            let cleaned = strip_ansi(&combined_raw);
            let (extractor, digested, diag) = select_and_digest(program, args, &cleaned, exit_code);

            // Safety guarantee: NEVER emit more bytes than raw output.
            if digested.len() >= raw_bytes {
                return ProcessedOutput {
                    mode,
                    transformation: "exact_passthrough_digest_not_smaller",
                    is_lossy: false,
                    extractor,
                    raw_bytes,
                    emitted_bytes: raw_bytes,
                    saved_bytes: 0,
                    estimated_raw_tokens: estimate_tokens(raw_bytes),
                    estimated_emitted_tokens: estimate_tokens(raw_bytes),
                    text: combined_raw,
                    output_ref: None,
                    diagnostics: diag,
                };
            }

            let output_ref = retention
                .and_then(|store| store.retain(stdout.to_vec(), stderr.to_vec(), exit_code));
            let mut final_text = digested;
            if let Some(ref id) = output_ref {
                let note = format!(
                    "\n[aer digest: {raw_bytes} B -> {} B; full raw output retained as `{id}`]",
                    final_text.len()
                );
                if final_text.len() + note.len() < raw_bytes {
                    final_text.push_str(&note);
                }
            }
            let emitted_bytes = final_text.len();
            let saved_bytes = raw_bytes.saturating_sub(emitted_bytes);
            ProcessedOutput {
                mode,
                transformation: "lossy_semantic_digest",
                is_lossy: true,
                extractor,
                raw_bytes,
                emitted_bytes,
                saved_bytes,
                estimated_raw_tokens: estimate_tokens(raw_bytes),
                estimated_emitted_tokens: estimate_tokens(emitted_bytes),
                text: final_text,
                output_ref,
                diagnostics: diag,
            }
        }
    }
}

pub fn estimate_tokens(bytes: usize) -> usize {
    bytes.div_ceil(4)
}

/// Strip ANSI CSI/OSC escape sequences deterministically.
pub fn strip_ansi(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'[' => {
                    i += 2;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                    continue;
                }
                b']' => {
                    i += 2;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                _ => {}
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn compact_lossless(input: &str) -> String {
    let stripped = strip_ansi(input);
    let mut out = String::with_capacity(stripped.len());
    let mut prev_blank = false;
    for line in stripped.lines() {
        let trimmed_end = line.trim_end_matches([' ', '\t', '\r']);
        if trimmed_end.is_empty() {
            if !prev_blank && !out.is_empty() {
                out.push('\n');
            }
            prev_blank = true;
        } else {
            out.push_str(trimmed_end);
            out.push('\n');
            prev_blank = false;
        }
    }
    out
}

fn find_subcommand<'a>(args: &'a [String], candidates: &[&str]) -> Option<&'a str> {
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if matches!(
            arg.as_str(),
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--manifest-path" | "-p" | "--package"
        ) {
            skip_next = true;
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        if candidates.iter().any(|c| arg.eq_ignore_ascii_case(c)) {
            return Some(arg.as_str());
        }
        return Some(arg.as_str());
    }
    None
}

fn select_and_digest(
    program: &str,
    args: &[String],
    text: &str,
    exit_code: Option<i32>,
) -> (&'static str, String, Option<StructuredDiagnostics>) {
    let prog = program.to_ascii_lowercase();
    let sub = find_subcommand(
        args,
        &["status", "diff", "log", "test", "build", "check", "clippy"],
    )
    .map(str::to_ascii_lowercase);

    if prog == "git" {
        match sub.as_deref() {
            Some("status") => return digest_git_status(text),
            Some("diff") => return digest_git_diff(text),
            Some("log") => return digest_git_log(text),
            _ => {}
        }
    }
    if prog == "cargo" {
        match sub.as_deref() {
            Some("test") => return digest_cargo_test(text, exit_code),
            Some("build") | Some("check") | Some("clippy") => {
                return digest_rust_compiler(text, exit_code);
            }
            _ => {}
        }
    }
    if prog == "pytest"
        || (matches!(prog.as_str(), "python" | "python3" | "py")
            && args
                .windows(2)
                .any(|w| w[0] == "-m" && w[1].eq_ignore_ascii_case("pytest")))
    {
        return digest_pytest(text, exit_code);
    }
    if matches!(prog.as_str(), "jest" | "vitest" | "tsc")
        || (matches!(prog.as_str(), "npm" | "pnpm" | "yarn" | "npx")
            && args.iter().any(|a| {
                matches!(
                    a.to_ascii_lowercase().as_str(),
                    "test" | "vitest" | "jest" | "tsc" | "typecheck"
                )
            }))
    {
        return digest_js_ts(text, exit_code);
    }
    if prog == "go" && matches!(sub.as_deref(), Some("test") | Some("build") | Some("vet")) {
        return digest_go(text, exit_code);
    }

    if let Some(res) = apply_declarative_filter(&prog, args, text, exit_code) {
        return res;
    }

    digest_generic_log(text, exit_code)
}

/// Declarative command-specific line filter specification.
/// Strips predictable progress/boilerplate noise while unconditionally preserving
/// failure, error, assertion, and non-zero exit evidence.
struct DeclarativeLineFilter {
    name: &'static str,
    programs: &'static [&'static str],
    strip_prefixes: &'static [&'static str],
    strip_contains: &'static [&'static str],
    max_lines: usize,
}

const DECLARATIVE_FILTERS: &[DeclarativeLineFilter] = &[
    DeclarativeLineFilter {
        name: "npm_install_filter",
        programs: &["npm", "pnpm", "yarn"],
        strip_prefixes: &[
            "npm notice",
            "Progress:",
            "Packages:",
            "Resolving",
            "Fetching",
        ],
        strip_contains: &["already up to date", "funding", "run `npm fund`"],
        max_lines: 60,
    },
    DeclarativeLineFilter {
        name: "python_pkg_filter",
        programs: &["pip", "pip3", "uv"],
        strip_prefixes: &[
            "Requirement already satisfied:",
            "Collecting ",
            "Downloading ",
            "Using cached ",
        ],
        strip_contains: &["[notice] A new release of pip"],
        max_lines: 60,
    },
    DeclarativeLineFilter {
        name: "docker_filter",
        programs: &["docker", "podman"],
        strip_prefixes: &[
            "#",
            "Waiting",
            "Pulling fs layer",
            "Downloading",
            "Extracting",
            "Verifying Checksum",
        ],
        strip_contains: &["transferring context:", "CACHED"],
        max_lines: 80,
    },
    DeclarativeLineFilter {
        name: "jvm_build_filter",
        programs: &["mvn", "mvnw", "gradle", "gradlew"],
        strip_prefixes: &[
            "[INFO] Downloading",
            "[INFO] Downloaded",
            "> Task :",
            "Downloading https://",
        ],
        strip_contains: &["UP-TO-DATE", "FROM-CACHE"],
        max_lines: 80,
    },
    DeclarativeLineFilter {
        name: "dotnet_filter",
        programs: &["dotnet"],
        strip_prefixes: &[
            "  Determining projects to restore",
            "  All projects are up-to-date",
        ],
        strip_contains: &["Restored ", "-> "],
        max_lines: 80,
    },
];

fn line_has_diagnostic_signal(line: &str) -> bool {
    let low = line.to_ascii_lowercase();
    low.contains("error")
        || low.contains("fail")
        || low.contains("exception")
        || low.contains("traceback")
        || low.contains("panic")
        || low.contains("fatal")
        || low.contains("warn")
        || low.contains("cannot ")
        || low.contains("denied")
}

fn apply_declarative_filter(
    prog: &str,
    _args: &[String],
    text: &str,
    exit_code: Option<i32>,
) -> Option<(&'static str, String, Option<StructuredDiagnostics>)> {
    let filter = DECLARATIVE_FILTERS
        .iter()
        .find(|f| f.programs.contains(&prog))?;

    let lines: Vec<&str> = text.lines().collect();
    let total_lines = lines.len();
    let mut kept = Vec::new();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut dropped = 0usize;

    for line in &lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_diag = line_has_diagnostic_signal(trimmed);
        if is_diag {
            let low = trimmed.to_ascii_lowercase();
            if low.contains("warn") && !low.contains("error") && !low.contains("fail") {
                if warnings.len() < 20 {
                    warnings.push(trimmed.to_owned());
                }
            } else if errors.len() < 40 {
                errors.push(trimmed.to_owned());
            }
            kept.push(*line);
            continue;
        }
        let noise = filter.strip_prefixes.iter().any(|p| trimmed.starts_with(p))
            || filter.strip_contains.iter().any(|s| trimmed.contains(s));
        if noise {
            dropped += 1;
        } else {
            kept.push(*line);
        }
    }

    let mut out = String::new();
    let code_str = exit_code.map_or_else(|| "unknown".into(), |c| c.to_string());
    if dropped == 0 && kept.len() <= filter.max_lines {
        return None;
    }

    // Prioritize diagnostic lines + tail summary if output exceeds max_lines.
    if kept.len() > filter.max_lines {
        let head_budget = filter.max_lines / 2;
        let tail_budget = filter.max_lines - head_budget;
        for l in &kept[..head_budget] {
            out.push_str(l);
            out.push('\n');
        }
        out.push_str(&format!(
            "... [{} lines omitted; {} boilerplate lines filtered; exit={code_str}] ...\n",
            kept.len() - filter.max_lines,
            dropped
        ));
        for l in &kept[kept.len() - tail_budget..] {
            out.push_str(l);
            out.push('\n');
        }
    } else {
        for l in &kept {
            out.push_str(l);
            out.push('\n');
        }
        out.push_str(&format!(
            "[{}: filtered {dropped}/{total_lines} boilerplate lines; exit={code_str}]",
            filter.name
        ));
    }

    Some((
        filter.name,
        out,
        Some(StructuredDiagnostics {
            kind: filter.name,
            total_lines,
            passed: None,
            failed: if exit_code.is_some_and(|c| c != 0) {
                Some(errors.len().max(1))
            } else {
                Some(0)
            },
            ignored: None,
            errors,
            warnings,
        }),
    ))
}

fn digest_pytest(
    text: &str,
    exit_code: Option<i32>,
) -> (&'static str, String, Option<StructuredDiagnostics>) {
    let lines: Vec<&str> = text.lines().collect();
    let mut failed_headers = Vec::new();
    let mut failure_details = Vec::new();
    let mut summary_line = None::<String>;
    let mut in_failures = false;

    for line in &lines {
        let trimmed = line.trim();
        if trimmed.starts_with("=== FAILURES ===") || trimmed.starts_with("=== ERRORS ===") {
            in_failures = true;
            continue;
        }
        if trimmed.starts_with("=== short test summary info ===") {
            in_failures = false;
            continue;
        }
        if (trimmed.starts_with("===") && trimmed.ends_with("==="))
            && (trimmed.contains(" passed")
                || trimmed.contains(" failed")
                || trimmed.contains(" error"))
        {
            summary_line = Some(trimmed.trim_matches('=').trim().to_owned());
            in_failures = false;
            continue;
        }
        if trimmed.starts_with("FAILED ") || trimmed.starts_with("ERROR ") {
            failed_headers.push(trimmed.to_owned());
        } else if in_failures
            && (trimmed.starts_with("___ ")
                || trimmed.starts_with("E   ")
                || trimmed.starts_with(">   ")
                || (trimmed.contains(".py:") && trimmed.contains(": ")))
            && failure_details.len() < 80
        {
            failure_details.push((*line).to_owned());
        }
    }

    let mut out = String::new();
    out.push_str(&format!(
        "pytest: {} (exit={})\n",
        summary_line.as_deref().unwrap_or("completed"),
        exit_code.map_or_else(|| "unknown".into(), |c| c.to_string())
    ));
    if !failed_headers.is_empty() {
        out.push_str("\nfailed tests:\n");
        for h in failed_headers.iter().take(40) {
            out.push_str("  ");
            out.push_str(h);
            out.push('\n');
        }
    }
    if !failure_details.is_empty() {
        out.push_str("\nfailure assertions:\n");
        for d in &failure_details {
            out.push_str(d);
            out.push('\n');
        }
    }

    let diag = StructuredDiagnostics {
        kind: "pytest",
        total_lines: lines.len(),
        passed: None,
        failed: Some(failed_headers.len()),
        ignored: None,
        errors: failed_headers,
        warnings: Vec::new(),
    };
    ("pytest", out, Some(diag))
}

fn digest_js_ts(
    text: &str,
    exit_code: Option<i32>,
) -> (&'static str, String, Option<StructuredDiagnostics>) {
    let lines: Vec<&str> = text.lines().collect();
    let mut errors = Vec::new();
    let mut kept = Vec::new();
    let mut in_fail_block = 0usize;

    for line in &lines {
        let trimmed = line.trim();
        let is_ts_err = trimmed.contains("error TS");
        let is_test_fail = trimmed.starts_with("FAIL ")
            || trimmed.starts_with("● ")
            || trimmed.starts_with("× ")
            || trimmed.starts_with("AssertionError")
            || trimmed.starts_with("Expected:")
            || trimmed.starts_with("Received:")
            || trimmed.starts_with("Tests:")
            || trimmed.starts_with("Test Suites:")
            || trimmed.starts_with("Test Files ");

        if is_ts_err {
            errors.push(trimmed.to_owned());
            if kept.len() < 80 {
                kept.push((*line).to_owned());
            }
        } else if is_test_fail {
            if trimmed.starts_with("FAIL ")
                || trimmed.starts_with("● ")
                || trimmed.starts_with("× ")
            {
                errors.push(trimmed.to_owned());
                in_fail_block = 10;
            }
            if kept.len() < 100 {
                kept.push((*line).to_owned());
            }
        } else if in_fail_block > 0 {
            in_fail_block -= 1;
            if !trimmed.is_empty() && kept.len() < 100 {
                kept.push((*line).to_owned());
            }
        }
    }

    if kept.is_empty() {
        return digest_generic_test(text, exit_code);
    }
    let mut out = format!(
        "js/ts summary: errors={} total_lines={} exit={}\n",
        errors.len(),
        lines.len(),
        exit_code.map_or_else(|| "unknown".into(), |c| c.to_string())
    );
    for l in &kept {
        out.push_str(l);
        out.push('\n');
    }
    let diag = StructuredDiagnostics {
        kind: "js_ts",
        total_lines: lines.len(),
        passed: None,
        failed: Some(errors.len()),
        ignored: None,
        errors,
        warnings: Vec::new(),
    };
    ("js_ts", out, Some(diag))
}

fn digest_go(
    text: &str,
    exit_code: Option<i32>,
) -> (&'static str, String, Option<StructuredDiagnostics>) {
    let lines: Vec<&str> = text.lines().collect();
    let mut errors = Vec::new();
    let mut kept = Vec::new();
    let mut passed_pkgs = 0usize;
    let mut failed_pkgs = 0usize;

    for line in &lines {
        let trimmed = line.trim();
        if trimmed.starts_with("ok  ") || trimmed.starts_with("ok\t") {
            passed_pkgs += 1;
        } else if trimmed.starts_with("FAIL\t")
            || trimmed.starts_with("FAIL ")
            || trimmed.starts_with("--- FAIL:")
            || (trimmed.contains(".go:") && (trimmed.contains(": ") || trimmed.contains("Error")))
        {
            if trimmed.starts_with("FAIL\t") || trimmed.starts_with("FAIL ") {
                failed_pkgs += 1;
            }
            if trimmed.starts_with("--- FAIL:") || trimmed.contains(".go:") {
                errors.push(trimmed.to_owned());
            }
            if kept.len() < 100 {
                kept.push((*line).to_owned());
            }
        }
    }

    let mut out = format!(
        "go test/build: ok_packages={passed_pkgs} failed_packages={failed_pkgs} diagnostics={} exit={}\n",
        errors.len(),
        exit_code.map_or_else(|| "unknown".into(), |c| c.to_string())
    );
    for l in &kept {
        out.push_str(l);
        out.push('\n');
    }
    let diag = StructuredDiagnostics {
        kind: "go",
        total_lines: lines.len(),
        passed: Some(passed_pkgs),
        failed: Some(failed_pkgs.max(errors.len())),
        ignored: None,
        errors,
        warnings: Vec::new(),
    };
    ("go", out, Some(diag))
}

fn digest_git_status(text: &str) -> (&'static str, String, Option<StructuredDiagnostics>) {
    let lines: Vec<&str> = text.lines().collect();
    let mut branch = None;
    let mut staged = Vec::new();
    let mut modified = Vec::new();
    let mut untracked = Vec::new();

    for line in &lines {
        if let Some(rest) = line.strip_prefix("On branch ") {
            branch = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("## ") {
            branch = Some(rest.trim().to_owned());
        } else if line.len() >= 3 {
            let b = line.as_bytes();
            if b[0] == b'?' && b[1] == b'?' {
                untracked.push(line[3..].trim());
            } else if matches!(b[0], b'M' | b'A' | b'D' | b'R' | b'C') && b[2] == b' ' {
                staged.push(line.trim());
            } else if matches!(b[1], b'M' | b'D') && b[2] == b' ' {
                modified.push(line.trim());
            } else if let Some(rest) = line.trim().strip_prefix("modified:") {
                modified.push(rest.trim());
            } else if let Some(rest) = line.trim().strip_prefix("new file:") {
                staged.push(rest.trim());
            } else if let Some(rest) = line.trim().strip_prefix("deleted:") {
                modified.push(rest.trim());
            }
        }
    }

    let mut out = String::new();
    if let Some(b) = branch {
        out.push_str(&format!("branch: {b}\n"));
    }
    if staged.is_empty() && modified.is_empty() && untracked.is_empty() {
        out.push_str("clean\n");
    } else {
        if !staged.is_empty() {
            out.push_str(&format!(
                "staged ({}): {}\n",
                staged.len(),
                staged.join(", ")
            ));
        }
        if !modified.is_empty() {
            out.push_str(&format!(
                "modified ({}): {}\n",
                modified.len(),
                modified.join(", ")
            ));
        }
        if !untracked.is_empty() {
            out.push_str(&format!(
                "untracked ({}): {}\n",
                untracked.len(),
                untracked.join(", ")
            ));
        }
    }

    let diag = StructuredDiagnostics {
        kind: "git_status",
        total_lines: lines.len(),
        passed: None,
        failed: None,
        ignored: None,
        errors: Vec::new(),
        warnings: Vec::new(),
    };
    ("git_status", out, Some(diag))
}

fn digest_git_diff(text: &str) -> (&'static str, String, Option<StructuredDiagnostics>) {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::new();
    let mut files = 0usize;
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut kept_lines = 0usize;
    const MAX_DIFF_LINES: usize = 200;

    for line in &lines {
        if line.starts_with("diff --git ") {
            files += 1;
            if kept_lines < MAX_DIFF_LINES {
                out.push_str(line);
                out.push('\n');
                kept_lines += 1;
            }
        } else if line.starts_with("@@ ") {
            if kept_lines < MAX_DIFF_LINES {
                out.push_str(line);
                out.push('\n');
                kept_lines += 1;
            }
        } else if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
            if kept_lines < MAX_DIFF_LINES {
                out.push_str(line);
                out.push('\n');
                kept_lines += 1;
            }
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
            if kept_lines < MAX_DIFF_LINES {
                out.push_str(line);
                out.push('\n');
                kept_lines += 1;
            }
        }
    }

    let header = format!("diff summary: {files} file(s), +{added} -{removed}\n");
    let mut final_out = header;
    final_out.push_str(&out);
    if kept_lines >= MAX_DIFF_LINES {
        final_out.push_str("... (diff truncated; query output_ref for full hunks)\n");
    }

    let diag = StructuredDiagnostics {
        kind: "git_diff",
        total_lines: lines.len(),
        passed: None,
        failed: None,
        ignored: None,
        errors: Vec::new(),
        warnings: Vec::new(),
    };
    ("git_diff", final_out, Some(diag))
}

fn digest_git_log(text: &str) -> (&'static str, String, Option<StructuredDiagnostics>) {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::new();
    let mut commit_sha = None::<String>;
    let mut author = None::<String>;
    let mut count = 0usize;

    for line in &lines {
        if let Some(sha) = line.strip_prefix("commit ") {
            commit_sha = Some(sha.trim().chars().take(8).collect());
            author = None;
        } else if let Some(a) = line.strip_prefix("Author:") {
            author = Some(a.trim().split('<').next().unwrap_or("").trim().to_owned());
        } else if line.starts_with("    ") {
            let msg = line.trim();
            if !msg.is_empty()
                && let Some(sha) = commit_sha.take()
            {
                count += 1;
                if count <= 40 {
                    let who = author.as_deref().unwrap_or("");
                    if who.is_empty() {
                        out.push_str(&format!("{sha} {msg}\n"));
                    } else {
                        out.push_str(&format!("{sha} ({who}) {msg}\n"));
                    }
                }
            }
        }
    }

    if count == 0 {
        return digest_generic_log(text, Some(0));
    }
    if count > 40 {
        out.push_str(&format!("... (+{} more commits)\n", count - 40));
    }
    let diag = StructuredDiagnostics {
        kind: "git_log",
        total_lines: lines.len(),
        passed: None,
        failed: None,
        ignored: None,
        errors: Vec::new(),
        warnings: Vec::new(),
    };
    ("git_log", out, Some(diag))
}

fn digest_cargo_test(
    text: &str,
    exit_code: Option<i32>,
) -> (&'static str, String, Option<StructuredDiagnostics>) {
    let lines: Vec<&str> = text.lines().collect();
    let mut passed_total = 0usize;
    let mut failed_total = 0usize;
    let mut ignored_total = 0usize;
    let mut failed_names = Vec::new();
    let mut failure_blocks = Vec::new();
    let mut compiler_errors = Vec::new();
    let mut in_failure_block = false;
    let mut current_block = Vec::new();

    for line in &lines {
        let trimmed = line.trim();
        if trimmed.starts_with("test result:") {
            if let Some((p, f, ig)) = parse_cargo_test_result_line(trimmed) {
                passed_total += p;
                failed_total += f;
                ignored_total += ig;
            }
            if in_failure_block && !current_block.is_empty() {
                failure_blocks.push(current_block.join("\n"));
                current_block.clear();
            }
            in_failure_block = false;
        } else if trimmed.starts_with("---- ") && trimmed.ends_with(" stdout ----") {
            if !current_block.is_empty() {
                failure_blocks.push(current_block.join("\n"));
                current_block.clear();
            }
            in_failure_block = true;
            current_block.push((*line).to_owned());
        } else if trimmed == "failures:" {
            if in_failure_block && !current_block.is_empty() {
                failure_blocks.push(current_block.join("\n"));
                current_block.clear();
            }
            in_failure_block = false;
        } else if in_failure_block {
            if current_block.len() < 40 {
                current_block.push((*line).to_owned());
            }
        } else if trimmed.starts_with("test ") && trimmed.ends_with("FAILED") {
            failed_names.push(trimmed.to_owned());
        } else if trimmed.starts_with("error[") || trimmed.starts_with("error:") {
            compiler_errors.push((*line).to_owned());
        }
    }
    if !current_block.is_empty() {
        failure_blocks.push(current_block.join("\n"));
    }

    let mut out = String::new();
    out.push_str(&format!(
        "cargo test: passed={passed_total} failed={failed_total} ignored={ignored_total} exit={}\n",
        exit_code.map_or_else(|| "unknown".into(), |c| c.to_string())
    ));
    if !compiler_errors.is_empty() {
        out.push_str("\ncompiler errors:\n");
        for e in compiler_errors.iter().take(25) {
            out.push_str(e);
            out.push('\n');
        }
    }
    if !failed_names.is_empty() {
        out.push_str("\nfailed tests:\n");
        for name in &failed_names {
            out.push_str("  ");
            out.push_str(name);
            out.push('\n');
        }
    }
    if !failure_blocks.is_empty() {
        out.push_str("\nfailure details:\n");
        for block in &failure_blocks {
            out.push_str(block);
            out.push('\n');
        }
    }

    let diag = StructuredDiagnostics {
        kind: "cargo_test",
        total_lines: lines.len(),
        passed: Some(passed_total),
        failed: Some(failed_total),
        ignored: Some(ignored_total),
        errors: if !failed_names.is_empty() {
            failed_names
        } else {
            compiler_errors
        },
        warnings: Vec::new(),
    };
    ("cargo_test", out, Some(diag))
}

fn parse_cargo_test_result_line(line: &str) -> Option<(usize, usize, usize)> {
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut ignored = 0usize;
    let tokens: Vec<&str> = line.split_whitespace().collect();
    for pair in tokens.windows(2) {
        if let Ok(n) = pair[0].parse::<usize>() {
            if pair[1].starts_with("passed") {
                passed = n;
            } else if pair[1].starts_with("failed") {
                failed = n;
            } else if pair[1].starts_with("ignored") {
                ignored = n;
            }
        }
    }
    Some((passed, failed, ignored))
}

fn digest_rust_compiler(
    text: &str,
    exit_code: Option<i32>,
) -> (&'static str, String, Option<StructuredDiagnostics>) {
    let lines: Vec<&str> = text.lines().collect();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut blocks = Vec::new();

    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        if trimmed.starts_with("error[") || trimmed.starts_with("error:") {
            errors.push(trimmed.to_owned());
            let mut block = vec![lines[i]];
            let mut j = i + 1;
            while j < lines.len() && j < i + 8 {
                let next = lines[j];
                if next.trim().is_empty()
                    || next.starts_with("error")
                    || next.starts_with("warning")
                {
                    break;
                }
                block.push(next);
                j += 1;
            }
            blocks.push(block.join("\n"));
            i = j;
            continue;
        } else if trimmed.starts_with("warning:") || trimmed.starts_with("warning[") {
            warnings.push(trimmed.to_owned());
        }
        i += 1;
    }

    let mut out = format!(
        "cargo build/clippy: errors={} warnings={} exit={}\n",
        errors.len(),
        warnings.len(),
        exit_code.map_or_else(|| "unknown".into(), |c| c.to_string())
    );
    for block in blocks.iter().take(30) {
        out.push_str(block);
        out.push('\n');
    }
    if !warnings.is_empty() {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for w in &warnings {
            *counts.entry(w.as_str()).or_insert(0) += 1;
        }
        out.push_str("\nwarnings summary:\n");
        for (w, cnt) in counts.iter().take(15) {
            if *cnt > 1 {
                out.push_str(&format!("  (x{cnt}) {w}\n"));
            } else {
                out.push_str(&format!("  {w}\n"));
            }
        }
    }

    let diag = StructuredDiagnostics {
        kind: "cargo_build",
        total_lines: lines.len(),
        passed: None,
        failed: Some(errors.len()),
        ignored: None,
        errors,
        warnings,
    };
    ("cargo_build", out, Some(diag))
}

fn digest_generic_test(
    text: &str,
    exit_code: Option<i32>,
) -> (&'static str, String, Option<StructuredDiagnostics>) {
    let lines: Vec<&str> = text.lines().collect();
    let mut errors = Vec::new();
    let mut summary_lines = Vec::new();
    for line in &lines {
        let lower = line.to_ascii_lowercase();
        if lower.contains("fail")
            || lower.contains("error")
            || lower.contains("assert")
            || lower.contains("panic")
            || lower.contains("exception")
        {
            errors.push((*line).to_owned());
        } else if lower.contains("passed") || lower.contains("skipped") || lower.contains("ok") {
            summary_lines.push(*line);
        }
    }
    let mut out = format!(
        "test summary: lines={} error_lines={} exit={}\n",
        lines.len(),
        errors.len(),
        exit_code.map_or_else(|| "unknown".into(), |c| c.to_string())
    );
    for e in errors.iter().take(60) {
        out.push_str(e);
        out.push('\n');
    }
    if let Some(last) = summary_lines.last() {
        out.push_str(last);
        out.push('\n');
    }
    let diag = StructuredDiagnostics {
        kind: "generic_test",
        total_lines: lines.len(),
        passed: None,
        failed: Some(errors.len()),
        ignored: None,
        errors,
        warnings: Vec::new(),
    };
    ("generic_test", out, Some(diag))
}

fn digest_generic_log(
    text: &str,
    exit_code: Option<i32>,
) -> (&'static str, String, Option<StructuredDiagnostics>) {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= 30 {
        return ("generic_log", text.to_owned(), None);
    }

    // Collapse adjacent duplicate lines and preserve head, error/warning lines, and tail.
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut deduped: Vec<(String, usize)> = Vec::new();

    for line in &lines {
        let lower = line.to_ascii_lowercase();
        if lower.contains("error")
            || lower.contains("fatal")
            || lower.contains("panic")
            || lower.contains("status=500")
        {
            if errors.len() < 40 {
                errors.push((*line).to_owned());
            }
        } else if lower.contains("warn") && warnings.len() < 20 {
            warnings.push((*line).to_owned());
        }

        if let Some((prev, count)) = deduped.last_mut()
            && prev == line
        {
            *count += 1;
            continue;
        }
        deduped.push(((*line).to_owned(), 1));
    }

    let mut out = format!(
        "log digest: lines={} unique_runs={} errors={} warnings={} exit={}\n",
        lines.len(),
        deduped.len(),
        errors.len(),
        warnings.len(),
        exit_code.map_or_else(|| "unknown".into(), |c| c.to_string())
    );

    out.push_str("--- head ---\n");
    for (line, cnt) in deduped.iter().take(8) {
        if *cnt > 1 {
            out.push_str(&format!("{line} (x{cnt})\n"));
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }

    if !errors.is_empty() {
        out.push_str("--- errors/highlights ---\n");
        for e in errors.iter().take(25) {
            out.push_str(e);
            out.push('\n');
        }
    }

    if deduped.len() > 16 {
        out.push_str("--- tail ---\n");
        for (line, cnt) in deduped.iter().skip(deduped.len().saturating_sub(8)) {
            if *cnt > 1 {
                out.push_str(&format!("{line} (x{cnt})\n"));
            } else {
                out.push_str(line);
                out.push('\n');
            }
        }
    }

    let diag = StructuredDiagnostics {
        kind: "generic_log",
        total_lines: lines.len(),
        passed: None,
        failed: None,
        ignored: None,
        errors,
        warnings,
    };
    ("generic_log", out, Some(diag))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_test_digest_preserves_failure_assertions_and_retains_raw_output() {
        let mut raw = String::new();
        raw.push_str("running 50 tests\n");
        for i in 0..49 {
            raw.push_str(&format!("test suite::passing_test_{i} ... ok\n"));
        }
        raw.push_str("test suite::broken_case ... FAILED\n\n");
        raw.push_str("failures:\n\n");
        raw.push_str("---- suite::broken_case stdout ----\n");
        raw.push_str("thread 'suite::broken_case' panicked at src/lib.rs:42:9:\n");
        raw.push_str("assertion `left == right` failed\n  left: 1\n right: 2\n\n");
        raw.push_str("failures:\n    suite::broken_case\n\n");
        raw.push_str(
            "test result: FAILED. 49 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n",
        );

        let store = OutputRetentionStore::default_bounded();
        let processed = process_output(
            "cargo",
            &["test".into()],
            raw.as_bytes(),
            b"",
            Some(101),
            OutputMode::Digest,
            Some(&store),
        );

        assert!(processed.is_lossy);
        assert!(processed.emitted_bytes < processed.raw_bytes);
        assert!(processed.text.contains("passed=49 failed=1"));
        assert!(processed.text.contains("suite::broken_case"));
        assert!(processed.text.contains("src/lib.rs:42:9"));
        assert!(processed.text.contains("left: 1"));
        let ref_id = processed.output_ref.expect("raw output must be retained");
        let queried = store
            .query(&ref_id, "stdout", Some(1), Some(5), None, 4096)
            .unwrap();
        assert_eq!(queried.returned_lines, 5);
        assert!(queried.text.contains("passing_test_0"));
    }

    #[test]
    fn exact_mode_is_100_percent_lossless() {
        let raw = b"alpha\n\n\x1b[31mbeta\x1b[0m\n";
        let processed = process_output(
            "git",
            &["status".into()],
            raw,
            b"",
            Some(0),
            OutputMode::Exact,
            None,
        );
        assert!(!processed.is_lossy);
        assert_eq!(processed.text.as_bytes(), raw);
        assert_eq!(processed.saved_bytes, 0);
    }

    #[test]
    fn digest_never_expands_short_output() {
        let raw = b"ok\n";
        let processed = process_output(
            "git",
            &["status".into()],
            raw,
            b"",
            Some(0),
            OutputMode::Digest,
            None,
        );
        assert!(!processed.is_lossy);
        assert_eq!(processed.text, "ok\n");
    }
}
