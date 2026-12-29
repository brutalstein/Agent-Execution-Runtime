//! Production-quality local stdio Model Context Protocol (MCP) server (`aer mcp`).
//!
//! Supported MCP specification revisions:
//! `2025-11-25`, `2025-06-18`, `2025-03-26`, `2024-11-05`.
//!
//! Phase 4a upgrades:
//! - Reusable bounded worker pool (eliminates per-request OS thread creation).
//! - Non-blocking shutdown during idle stdin via dedicated bounded reader thread.
//! - Non-duplicated MCP responses on `2025-06-18`+ (`content[0].text` carries a
//!   compact human/model summary instead of repeating the full `structuredContent`
//!   JSON twice).
//! - Integrated `aer_native` acceleration tool backed by `AdaptiveCache`,
//!   `WorkspaceGuard`, and `OutputRetentionStore` (`query_output`).
//! - Fair bounded parallel batch execution with aggregate response budget.

use std::{
    collections::{HashMap, VecDeque},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        mpsc::{self, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use aer_protocol::{CONTRACT_REVISION, Isolation, Network};
use aer_runtime::{
    CancellationToken, CleanupEvidence, ExitReason, MetricObservation, NotStarted, Outcome, Output,
    Termination, Uncertainty,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    cache::{AdaptiveCache, CacheConsistencyMode, DEFAULT_MAX_CACHE_BYTES},
    config::{ResolvedConfigPath, resolve_config_path},
    context_engine::{OutputMode, OutputRetentionStore, process_output},
    diagnostics::run_doctor,
    error::CliError,
    native_ops::{NativeExecOptions, NativeOp, execute_native_op},
    output::encode_base64,
    planner::{
        ExecutionStrategy, LocalTelemetry, default_output_mode_from_env, native_ops_enabled,
        plan_process_decision,
    },
    session::{DEFAULT_MAX_CONCURRENCY, SessionExecRequest, SessionReceipt, WarmSession},
};

/// Maximum accepted JSON-RPC frame size in bytes (2 MiB) enforced before JSON decoding.
pub const MAX_MCP_MESSAGE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of commands permitted in one `aer_execute_batch` invocation.
pub const MAX_BATCH_COMMANDS: usize = 16;
/// Aggregate output budget across a single batch response (4 MiB).
pub const MAX_BATCH_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
const JSONRPC_OVERLOADED: i64 = -32001;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum RequestIdKey {
    Str(String),
    Int(i64),
    Uint(u64),
}

impl RequestIdKey {
    fn from_value(v: &Value) -> Option<Self> {
        match v {
            Value::String(s) => Some(Self::Str(s.clone())),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Some(Self::Int(i))
                } else {
                    n.as_u64().map(Self::Uint)
                }
            }
            _ => None,
        }
    }
}

/// Shared per-server runtime state reused across every MCP worker.
struct McpRuntimeState {
    session: WarmSession,
    resolved: ResolvedConfigPath,
    cache: AdaptiveCache,
    retention: OutputRetentionStore,
    telemetry: LocalTelemetry,
}

type WorkerJob = Box<dyn FnOnce() + Send + 'static>;

/// Reusable bounded FIFO worker pool eliminating per-request OS thread spawn overhead.
struct BoundedWorkerPool {
    queue: Arc<(Mutex<PoolQueue>, Condvar)>,
    workers: Vec<JoinHandle<()>>,
}

struct PoolQueue {
    jobs: VecDeque<WorkerJob>,
    closed: bool,
}

impl BoundedWorkerPool {
    fn new(size: usize, prefix: &str) -> Self {
        let count = size.max(1);
        let queue = Arc::new((
            Mutex::new(PoolQueue {
                jobs: VecDeque::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        let mut workers = Vec::with_capacity(count);
        for idx in 0..count {
            let q = Arc::clone(&queue);
            let name = format!("{prefix}-{idx}");
            if let Ok(handle) = thread::Builder::new().name(name).spawn(move || {
                loop {
                    let job = {
                        let (lock, cvar) = &*q;
                        let Ok(mut guard) = lock.lock() else {
                            break;
                        };
                        while guard.jobs.is_empty() && !guard.closed {
                            guard = match cvar.wait(guard) {
                                Ok(g) => g,
                                Err(_) => return,
                            };
                        }
                        if let Some(job) = guard.jobs.pop_front() {
                            job
                        } else if guard.closed {
                            break;
                        } else {
                            continue;
                        }
                    };
                    job();
                }
            }) {
                workers.push(handle);
            }
        }
        Self { queue, workers }
    }

    fn submit(&self, job: WorkerJob) -> Result<(), &'static str> {
        let (lock, cvar) = &*self.queue;
        let mut guard = lock.lock().map_err(|_| "worker pool lock poisoned")?;
        if guard.closed {
            return Err("worker pool is shutting down");
        }
        guard.jobs.push_back(job);
        cvar.notify_one();
        Ok(())
    }

    fn shutdown(self) {
        {
            let (lock, cvar) = &*self.queue;
            if let Ok(mut guard) = lock.lock() {
                guard.closed = true;
                cvar.notify_all();
            }
        }
        for h in self.workers {
            let _ = h.join();
        }
    }
}

enum ReaderEvent {
    Line(Vec<u8>),
    TooLarge,
    Eof,
    Error,
}

/// Run the MCP server over the process's real `stdin` / `stdout`.
pub fn serve_stdio(
    config_path: Option<&std::path::Path>,
    max_concurrency: usize,
    shutdown: &CancellationToken,
) -> Result<(), CliError> {
    let resolved = resolve_config_path(config_path)?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_streams(
        BufReader::new(stdin),
        stdout,
        resolved,
        max_concurrency,
        shutdown,
    )
}

/// Run the MCP server over arbitrary `Read` + `Write` streams (used by both
/// `serve_stdio` and deterministic in-process integration tests).
pub fn serve_streams<R: BufRead + Send + 'static, W: Write + Send + 'static>(
    mut reader: R,
    writer: W,
    resolved_config: ResolvedConfigPath,
    max_concurrency: usize,
    shutdown: &CancellationToken,
) -> Result<(), CliError> {
    let concurrency = max_concurrency.clamp(1, crate::session::HARD_MAX_CONCURRENCY);
    let state = Arc::new(McpRuntimeState {
        session: WarmSession::from_config_path(resolved_config.path.clone(), concurrency),
        resolved: resolved_config,
        cache: AdaptiveCache::new(DEFAULT_MAX_CACHE_BYTES),
        retention: OutputRetentionStore::default_bounded(),
        telemetry: LocalTelemetry::default(),
    });
    let out = Arc::new(Mutex::new(BufWriter::with_capacity(16 * 1024, writer)));
    let in_flight: Arc<Mutex<HashMap<RequestIdKey, CancellationToken>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let pool = BoundedWorkerPool::new(concurrency, "aer-mcp-worker");

    // Dedicated bounded reader thread so Ctrl+C / shutdown unblocks promptly even
    // while stdin is open and idle.
    let (tx, rx) = mpsc::sync_channel::<ReaderEvent>(64);
    let reader_handle = thread::Builder::new()
        .name("aer-mcp-reader".into())
        .spawn(move || {
            let mut line_buf = Vec::with_capacity(4096);
            loop {
                line_buf.clear();
                let ev = match read_bounded_line(&mut reader, &mut line_buf, MAX_MCP_MESSAGE_BYTES)
                {
                    Ok(BoundedRead::Eof) => ReaderEvent::Eof,
                    Ok(BoundedRead::TooLarge) => ReaderEvent::TooLarge,
                    Ok(BoundedRead::Line) => ReaderEvent::Line(line_buf.clone()),
                    Err(_) => ReaderEvent::Error,
                };
                let stop = matches!(ev, ReaderEvent::Eof | ReaderEvent::Error);
                if tx.send(ev).is_err() || stop {
                    break;
                }
            }
        });

    let mut initialized = false;
    let mut negotiated_version = SUPPORTED_PROTOCOL_VERSIONS[0].to_owned();

    loop {
        if shutdown.is_cancelled() {
            break;
        }
        let line_bytes = match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(ReaderEvent::Line(bytes)) => bytes,
            Ok(ReaderEvent::TooLarge) => {
                send_error(
                    &out,
                    Value::Null,
                    JSONRPC_INVALID_REQUEST,
                    format!(
                        "message exceeds maximum allowed frame size ({MAX_MCP_MESSAGE_BYTES} bytes)"
                    ),
                );
                continue;
            }
            Ok(ReaderEvent::Eof) | Ok(ReaderEvent::Error) => break,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };

        let trimmed = trim_ascii_whitespace(&line_bytes);
        if trimmed.is_empty() {
            continue;
        }

        let msg: Value = match serde_json::from_slice(trimmed) {
            Ok(val) => val,
            Err(err) => {
                send_error(
                    &out,
                    Value::Null,
                    JSONRPC_PARSE_ERROR,
                    format!("malformed JSON-RPC payload: {err}"),
                );
                continue;
            }
        };

        // MCP 2025-06-18+ removed JSON-RPC batch arrays; reject non-objects cleanly.
        let Some(obj) = msg.as_object() else {
            send_error(
                &out,
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "JSON-RPC message must be a single JSON object (batch arrays are unsupported)",
            );
            continue;
        };

        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            let id = obj.get("id").cloned().unwrap_or(Value::Null);
            send_error(
                &out,
                id,
                JSONRPC_INVALID_REQUEST,
                "missing or invalid `jsonrpc` field (expected \"2.0\")",
            );
            continue;
        }

        let id = obj.get("id").cloned();
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            if let Some(req_id) = id {
                send_error(
                    &out,
                    req_id,
                    JSONRPC_INVALID_REQUEST,
                    "missing string `method` field",
                );
            }
            continue;
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);

        // Notifications have no `id` and never receive a JSON-RPC response.
        if id.is_none() {
            match method {
                "notifications/initialized" | "initialized" => {
                    initialized = true;
                }
                "notifications/cancelled" => {
                    if let Some(target_id) =
                        params.get("requestId").and_then(RequestIdKey::from_value)
                        && let Ok(map) = in_flight.lock()
                        && let Some(token) = map.get(&target_id)
                    {
                        token.cancel();
                    }
                }
                _ => {}
            }
            continue;
        }

        let req_id = id.expect("checked above");
        let Some(id_key) = RequestIdKey::from_value(&req_id) else {
            send_error(
                &out,
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "JSON-RPC `id` must be a string or integer",
            );
            continue;
        };

        match method {
            "initialize" => {
                let requested = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0]);
                negotiated_version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                    requested.to_owned()
                } else {
                    SUPPORTED_PROTOCOL_VERSIONS[0].to_owned()
                };
                initialized = true;
                let result = json!({
                    "protocolVersion": negotiated_version,
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        }
                    },
                    "serverInfo": {
                        "name": "aer",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": "AER executes operator-approved native binaries (`aer_execute`, `aer_execute_batch`) and zero-spawn read-only workspace operations (`aer_native`: find_files, search_text, read_file, count_lines, log_query, stat, list_dir, repo_inspect, query_output) with verified caching, bounded output, and strict process cleanup."
                });
                send_result(&out, req_id, result);
            }
            "ping" => {
                send_result(&out, req_id, json!({}));
            }
            "tools/list" => {
                if !initialized {
                    send_error(
                        &out,
                        req_id,
                        JSONRPC_INVALID_REQUEST,
                        "server has not been initialized; call `initialize` first",
                    );
                    continue;
                }
                send_result(&out, req_id, json!({ "tools": tool_definitions() }));
            }
            "tools/call" => {
                if !initialized {
                    send_error(
                        &out,
                        req_id,
                        JSONRPC_INVALID_REQUEST,
                        "server has not been initialized; call `initialize` first",
                    );
                    continue;
                }
                let call: ToolCallParams = match serde_json::from_value(params) {
                    Ok(c) => c,
                    Err(err) => {
                        send_error(
                            &out,
                            req_id,
                            JSONRPC_INVALID_PARAMS,
                            format!("invalid `tools/call` parameters: {err}"),
                        );
                        continue;
                    }
                };

                // Reject duplicate in-flight request IDs and enforce bounded concurrency.
                let token = CancellationToken::default();
                {
                    let mut map = match in_flight.lock() {
                        Ok(m) => m,
                        Err(_) => {
                            send_error(
                                &out,
                                req_id,
                                JSONRPC_OVERLOADED,
                                "internal request table unavailable",
                            );
                            continue;
                        }
                    };
                    if map.contains_key(&id_key) {
                        send_error(
                            &out,
                            req_id,
                            JSONRPC_INVALID_REQUEST,
                            "duplicate active JSON-RPC request id; refusing duplicate dispatch",
                        );
                        continue;
                    }
                    if map.len() >= concurrency {
                        send_error(
                            &out,
                            req_id,
                            JSONRPC_OVERLOADED,
                            format!("maximum concurrent executions ({concurrency}) already active"),
                        );
                        continue;
                    }
                    map.insert(id_key.clone(), token.clone());
                }

                let state_c = Arc::clone(&state);
                let out_c = Arc::clone(&out);
                let in_flight_c = Arc::clone(&in_flight);
                let proto_ver = negotiated_version.clone();
                let worker_id_key = id_key.clone();
                let worker_req_id = req_id.clone();

                let submit_res = pool.submit(Box::new(move || {
                    let response = dispatch_tool_call(&state_c, call, &token, &proto_ver);
                    if let Ok(mut map) = in_flight_c.lock() {
                        map.remove(&worker_id_key);
                    }
                    match response {
                        Ok(result) => send_result(&out_c, worker_req_id, result),
                        Err((code, msg)) => send_error(&out_c, worker_req_id, code, msg),
                    }
                }));

                if let Err(err) = submit_res {
                    if let Ok(mut map) = in_flight.lock() {
                        map.remove(&id_key);
                    }
                    send_error(
                        &out,
                        req_id,
                        JSONRPC_OVERLOADED,
                        format!("failed to schedule tool call: {err}"),
                    );
                }
            }
            _ => {
                send_error(
                    &out,
                    req_id,
                    JSONRPC_METHOD_NOT_FOUND,
                    format!("unsupported MCP method `{method}`"),
                );
            }
        }
    }

    // Disconnect / shutdown cleanup: cancel in-flight operations on explicit
    // shutdown (Ctrl+C / signal), and join every pooled worker so native Job
    // Objects and cgroups terminate cleanly before exit. On graceful stdin EOF,
    // allow already-accepted queued requests to drain cleanly before exiting.
    if shutdown.is_cancelled()
        && let Ok(map) = in_flight.lock()
    {
        for token in map.values() {
            token.cancel();
        }
    }
    pool.shutdown();
    // Do not block forever joining the reader thread if shutdown was triggered
    // while real stdin is still open; detach cleanly on shutdown, join on EOF.
    if !shutdown.is_cancelled()
        && let Ok(h) = reader_handle
    {
        let _ = h.join();
    }
    Ok(())
}

enum BoundedRead {
    Eof,
    Line,
    TooLarge,
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<BoundedRead> {
    let mut limited = reader.by_ref().take((max_bytes + 1) as u64);
    let n = limited.read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(BoundedRead::Eof);
    }
    if buf.len() > max_bytes && buf.last() != Some(&b'\n') {
        loop {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                break;
            }
            if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                reader.consume(pos + 1);
                break;
            }
            let len = available.len();
            reader.consume(len);
        }
        buf.clear();
        return Ok(BoundedRead::TooLarge);
    }
    if buf.len() > max_bytes {
        buf.clear();
        return Ok(BoundedRead::TooLarge);
    }
    Ok(BoundedRead::Line)
}

fn trim_ascii_whitespace(mut slice: &[u8]) -> &[u8] {
    while let Some(&first) = slice.first() {
        if first.is_ascii_whitespace() {
            slice = &slice[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = slice.last() {
        if last.is_ascii_whitespace() {
            slice = &slice[..slice.len() - 1];
        } else {
            break;
        }
    }
    slice
}

fn send_result<W: Write>(out: &Mutex<BufWriter<W>>, id: Value, result: Value) {
    let frame = json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    });
    write_frame(out, &frame);
}

fn send_error<W: Write>(
    out: &Mutex<BufWriter<W>>,
    id: Value,
    code: i64,
    message: impl Into<String>,
) {
    let frame = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    });
    write_frame(out, &frame);
}

fn write_frame<W: Write>(out: &Mutex<BufWriter<W>>, frame: &Value) {
    if let Ok(mut guard) = out.lock() {
        let _ = serde_json::to_writer(&mut *guard, frame);
        let _ = guard.write_all(b"\n");
        let _ = guard.flush();
    }
}

/// Compact, low-token-overhead MCP tool definitions (5 tools total, zero schema bloat).
pub fn tool_definitions() -> Value {
    Value::Array(vec![
        json!({
            "name": "aer_capabilities",
            "description": "Inspect AER runtime capabilities, approved aliases, native ops, cache, and local telemetry (read-only, secrets redacted).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }),
        json!({
            "name": "aer_execute",
            "description": "Execute one operator-approved native program directly (no shell) with bounded output, optional compact/digest mode, timeout, cancellation, and verified cleanup.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "program": { "type": "string", "description": "Approved program alias (e.g. git, cargo)" },
                    "args": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Literal argument vector forwarded intact without shell parsing"
                    },
                    "cwd": { "type": "string", "description": "Optional working directory within operator-approved workspace roots" },
                    "timeout_ms": { "type": "integer", "minimum": 1, "maximum": 300000 },
                    "max_output_bytes": { "type": "integer", "minimum": 1, "maximum": 1048576 },
                    "output_mode": { "type": "string", "enum": ["exact", "compact", "digest"], "description": "Output representation: exact (default lossless), compact, or digest (retains full raw output under output_ref)" },
                    "include_base64": { "type": "boolean", "description": "Always include base64 bytes even when output is valid UTF-8" }
                },
                "required": ["program"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "openWorldHint": false
            }
        }),
        json!({
            "name": "aer_execute_batch",
            "description": "Execute up to 16 approved commands in sequential (default) or caller-requested parallel mode with bounded concurrency and ordered receipts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "commands": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_BATCH_COMMANDS,
                        "items": {
                            "type": "object",
                            "properties": {
                                "program": { "type": "string" },
                                "args": { "type": "array", "items": { "type": "string" } },
                                "cwd": { "type": "string" },
                                "timeout_ms": { "type": "integer", "minimum": 1, "maximum": 300000 },
                                "max_output_bytes": { "type": "integer", "minimum": 1, "maximum": 1048576 },
                                "output_mode": { "type": "string", "enum": ["exact", "compact", "digest"] },
                                "include_base64": { "type": "boolean" }
                            },
                            "required": ["program"],
                            "additionalProperties": false
                        }
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["sequential", "parallel"],
                        "description": "Defaults to sequential; parallel is never inferred"
                    },
                    "stop_on_error": {
                        "type": "boolean",
                        "description": "In sequential mode, stop after the first failing command (default true)"
                    }
                },
                "required": ["commands"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "openWorldHint": false
            }
        }),
        tool_native_definition(),
        json!({
            "name": "aer_diagnostics",
            "description": "Run AER readiness diagnostics, cache stats, and privacy-preserving local telemetry (secrets redacted).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }),
    ])
}

fn tool_native_definition() -> Value {
    let mut props = serde_json::Map::new();
    props.insert(
        "op".into(),
        json!({
            "type": "string",
            "enum": [
                "pwd", "path_info", "stat", "list_dir", "find_files",
                "search_text", "read_file", "count_lines", "log_query",
                "text_transform", "repo_inspect", "repo_overview",
                "batch", "query_output"
            ]
        }),
    );
    props.insert(
        "steps".into(),
        json!({
            "type": "array",
            "minItems": 1,
            "maxItems": MAX_BATCH_COMMANDS,
            "items": { "type": "object" }
        }),
    );
    for key in [
        "path",
        "cwd",
        "pattern",
        "extract_field",
        "extract_regex",
        "output_ref",
    ] {
        props.insert(key.into(), json!({ "type": "string" }));
    }
    props.insert(
        "file_type".into(),
        json!({ "type": "string", "enum": ["file", "dir"] }),
    );
    props.insert(
        "transform".into(),
        json!({ "type": "string", "enum": ["head", "tail", "sort", "uniq_count", "filter"] }),
    );
    props.insert(
        "stream".into(),
        json!({ "type": "string", "enum": ["stdout", "stderr", "combined"] }),
    );
    props.insert(
        "consistency".into(),
        json!({ "type": "string", "enum": ["strict", "watcher_assisted", "bypass"] }),
    );
    for key in ["patterns", "extensions"] {
        props.insert(
            key.into(),
            json!({ "type": "array", "items": { "type": "string" } }),
        );
    }
    for key in [
        "fixed_strings",
        "case_insensitive",
        "respect_gitignore",
        "include_hidden",
        "count_only",
        "files_only",
        "line_numbers",
        "reverse",
        "fresh",
    ] {
        props.insert(key.into(), json!({ "type": "boolean" }));
    }
    for (key, min, max) in [
        ("max_matches", 1u64, 10_000u64),
        ("max_results", 1, 50_000),
        ("max_entries", 1, 10_000),
        ("max_depth", 1, 256),
        ("start_line", 1, 10_000_000),
        ("end_line", 1, 10_000_000),
        ("top_n", 1, 200),
        ("top_k", 1, 100),
        ("max_samples", 0, 200),
        ("limit", 1, 100_000),
        ("context_lines", 0, 10),
        ("timeout_ms", 1, 300_000),
        ("max_output_bytes", 1, 1_048_576),
    ] {
        props.insert(
            key.into(),
            json!({ "type": "integer", "minimum": min, "maximum": max }),
        );
    }

    json!({
        "name": "aer_native",
        "description": "Zero-spawn, workspace-authorized read-only native ops: pwd, path_info, stat, list_dir, find_files (extensions/file_type/max_depth), search_text (pattern or patterns[], fixed_strings, count_only, context_lines 0..10), read_file (path, start_line, end_line), count_lines (path or cwd+extensions+top_n), log_query (path/cwd, pattern filter, extract_field e.g. 'ip', top_k), text_transform, repo_inspect, repo_overview (git+counts+top_files in 1 call), batch (steps:[{id?,op,...}] up to 16 parallel read-only ops in 1 call), or query_output (output_ref).",
        "inputSchema": {
            "type": "object",
            "properties": Value::Object(props),
            "required": ["op"],
            "additionalProperties": false
        },
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        }
    })
}

#[derive(Deserialize)]
struct ToolCallParams {
    name: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecuteToolArgs {
    program: String,
    #[serde(default)]
    args: Vec<String>,
    cwd: Option<String>,
    timeout_ms: Option<u64>,
    max_output_bytes: Option<usize>,
    output_mode: Option<String>,
    #[serde(default)]
    include_base64: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecuteBatchArgs {
    commands: Vec<ExecuteToolArgs>,
    #[serde(default = "default_batch_mode")]
    mode: String,
    #[serde(default = "default_stop_on_error")]
    stop_on_error: bool,
}

fn default_batch_mode() -> String {
    "sequential".to_owned()
}

fn default_stop_on_error() -> bool {
    true
}

fn dispatch_tool_call(
    state: &Arc<McpRuntimeState>,
    call: ToolCallParams,
    token: &CancellationToken,
    proto_version: &str,
) -> Result<Value, (i64, String)> {
    let supports_structured = proto_version >= "2025-06-18";

    match call.name.as_str() {
        "aer_capabilities" => {
            if !call.arguments.is_null()
                && !call.arguments.as_object().is_some_and(|m| m.is_empty())
            {
                return Err((
                    JSONRPC_INVALID_PARAMS,
                    "`aer_capabilities` takes no arguments".into(),
                ));
            }
            let report = run_doctor(&state.resolved);
            let aliases: Vec<Value> = report
                .programs
                .iter()
                .map(|p| {
                    json!({
                        "alias": p.alias,
                        "state": p.state.as_str(),
                        "cwd": p.cwd,
                    })
                })
                .collect();
            let cache_stats = state.cache.stats();
            let telem = state.telemetry.snapshot();
            let summary = format!(
                "aer {} ready={} aliases={} native_ops={} cache_hits={}",
                env!("CARGO_PKG_VERSION"),
                report.ready_to_execute,
                aliases.len(),
                telem.native_ops_enabled,
                cache_stats.hits
            );
            let structured = json!({
                "version": env!("CARGO_PKG_VERSION"),
                "contract": CONTRACT_REVISION,
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "native_backend": report.native_backend,
                "ready_to_execute": report.ready_to_execute,
                "session_id": state.session.session_id(),
                "max_concurrency": state.session.max_concurrency(),
                "quarantined": state.session.is_quarantined(),
                "filesystem_isolation": report.filesystem_isolation.state.as_str(),
                "network_deny": report.network_deny.state.as_str(),
                "resource_governance": report.resource_governance.state.as_str(),
                "native_ops_enabled": telem.native_ops_enabled,
                "cache": cache_stats,
                "telemetry": telem,
                "approved_programs": aliases,
            });
            Ok(wrap_tool_result(
                structured,
                summary,
                false,
                supports_structured,
            ))
        }
        "aer_diagnostics" => {
            if !call.arguments.is_null()
                && !call.arguments.as_object().is_some_and(|m| m.is_empty())
            {
                return Err((
                    JSONRPC_INVALID_PARAMS,
                    "`aer_diagnostics` takes no arguments".into(),
                ));
            }
            let report = run_doctor(&state.resolved);
            let summary = format!(
                "aer doctor: status={} ready={} programs={}",
                report.execution_status,
                report.ready_to_execute,
                report.programs.len()
            );
            let mut structured = serde_json::to_value(&report)
                .map_err(|e| (JSONRPC_INVALID_PARAMS, format!("serialization error: {e}")))?;
            if let Some(obj) = structured.as_object_mut() {
                obj.insert("cache".into(), json!(state.cache.stats()));
                obj.insert("telemetry".into(), json!(state.telemetry.snapshot()));
                obj.insert(
                    "retained_outputs".into(),
                    json!({
                        "entries": state.retention.entry_count(),
                        "bytes": state.retention.current_bytes(),
                    }),
                );
            }
            Ok(wrap_tool_result(
                structured,
                summary,
                !report.ready_to_execute,
                supports_structured,
            ))
        }
        "aer_execute" => {
            let args: ExecuteToolArgs = serde_json::from_value(call.arguments).map_err(|err| {
                (
                    JSONRPC_INVALID_PARAMS,
                    format!("invalid `aer_execute` arguments: {err}"),
                )
            })?;
            let (structured, summary, is_err) = run_one_tool_exec(state, args, token);
            Ok(wrap_tool_result(
                structured,
                summary,
                is_err,
                supports_structured,
            ))
        }
        "aer_native" => dispatch_native_tool(state, call.arguments, token, supports_structured),
        "aer_execute_batch" => {
            let batch: ExecuteBatchArgs =
                serde_json::from_value(call.arguments).map_err(|err| {
                    (
                        JSONRPC_INVALID_PARAMS,
                        format!("invalid `aer_execute_batch` arguments: {err}"),
                    )
                })?;
            if batch.commands.is_empty() || batch.commands.len() > MAX_BATCH_COMMANDS {
                return Err((
                    JSONRPC_INVALID_PARAMS,
                    format!("`commands` must contain between 1 and {MAX_BATCH_COMMANDS} entries"),
                ));
            }
            if batch.mode != "sequential" && batch.mode != "parallel" {
                return Err((
                    JSONRPC_INVALID_PARAMS,
                    format!(
                        "unsupported batch mode `{}` (expected `sequential` or `parallel`)",
                        batch.mode
                    ),
                ));
            }

            let batch_started = Instant::now();
            let count = batch.commands.len();
            // Enforce aggregate response budget across all batch items.
            let per_cmd_cap = (MAX_BATCH_RESPONSE_BYTES / count).clamp(4096, 1_048_576);
            let mut results: Vec<Value> = Vec::with_capacity(count);
            let mut any_error = false;
            let mut stopped_early = false;

            if batch.mode == "sequential" {
                for (index, mut cmd) in batch.commands.into_iter().enumerate() {
                    if token.is_cancelled() {
                        stopped_early = true;
                        any_error = true;
                        results.push(json!({
                            "index": index,
                            "ok": false,
                            "skipped": true,
                            "reason": "cancelled"
                        }));
                        break;
                    }
                    cmd.max_output_bytes = Some(
                        cmd.max_output_bytes
                            .map_or(per_cmd_cap, |v| v.min(per_cmd_cap)),
                    );
                    let (mut res, _, is_err) = run_one_tool_exec(state, cmd, token);
                    if let Some(map) = res.as_object_mut() {
                        map.insert("index".into(), json!(index));
                    }
                    results.push(res);
                    if is_err {
                        any_error = true;
                        if batch.stop_on_error {
                            stopped_early = true;
                            break;
                        }
                    }
                }
            } else {
                // Fair bounded parallel batch execution: share a bounded pool sized to
                // `min(count, session.max_concurrency())` so all commands execute fairly
                // without hitting spurious concurrency rejections or spawning unbounded threads.
                let parallel_width = count.min(state.session.max_concurrency()).max(1);
                let batch_pool = BoundedWorkerPool::new(parallel_width, "aer-batch-worker");
                type BatchResultSlot = Option<(Value, bool)>;
                let ordered: Arc<Mutex<Vec<BatchResultSlot>>> =
                    Arc::new(Mutex::new((0..count).map(|_| None).collect()));

                for (index, mut cmd) in batch.commands.into_iter().enumerate() {
                    cmd.max_output_bytes = Some(
                        cmd.max_output_bytes
                            .map_or(per_cmd_cap, |v| v.min(per_cmd_cap)),
                    );
                    let s = Arc::clone(state);
                    let t = token.clone();
                    let out_vec = Arc::clone(&ordered);
                    let _ = batch_pool.submit(Box::new(move || {
                        let (mut res, _, is_err) = if t.is_cancelled() {
                            (
                                json!({
                                    "ok": false,
                                    "skipped": true,
                                    "reason": "cancelled"
                                }),
                                String::new(),
                                true,
                            )
                        } else {
                            run_one_tool_exec(&s, cmd, &t)
                        };
                        if let Some(map) = res.as_object_mut() {
                            map.insert("index".into(), json!(index));
                        }
                        if let Ok(mut guard) = out_vec.lock() {
                            guard[index] = Some((res, is_err));
                        }
                    }));
                }
                batch_pool.shutdown();

                if let Ok(mut guard) = ordered.lock() {
                    for (index, slot) in guard.iter_mut().enumerate() {
                        match slot.take() {
                            Some((res, is_err)) => {
                                if is_err {
                                    any_error = true;
                                }
                                results.push(res);
                            }
                            None => {
                                any_error = true;
                                results.push(json!({
                                    "index": index,
                                    "ok": false,
                                    "error": {
                                        "category": "backend_unavailable",
                                        "message": "batch worker did not complete"
                                    }
                                }));
                            }
                        }
                    }
                }
            }

            state.telemetry.record_strategy(
                ExecutionStrategy::AuthorizedBatch,
                batch_started.elapsed().as_micros().min(u64::MAX as u128) as u64,
            );
            let summary = format!(
                "batch mode={} count={} ok={} stopped_early={}",
                batch.mode,
                results.len(),
                !any_error,
                stopped_early
            );
            let structured = json!({
                "ok": !any_error,
                "mode": batch.mode,
                "stopped_early": stopped_early,
                "results": results,
            });
            Ok(wrap_tool_result(
                structured,
                summary,
                any_error,
                supports_structured,
            ))
        }
        other => Err((JSONRPC_INVALID_PARAMS, format!("unknown tool `{other}`"))),
    }
}

fn dispatch_native_tool(
    state: &Arc<McpRuntimeState>,
    arguments: Value,
    token: &CancellationToken,
    supports_structured: bool,
) -> Result<Value, (i64, String)> {
    let Some(obj) = arguments.as_object() else {
        return Err((
            JSONRPC_INVALID_PARAMS,
            "`aer_native` requires a JSON object argument".into(),
        ));
    };
    let Some(op_name) = obj.get("op").and_then(Value::as_str) else {
        return Err((JSONRPC_INVALID_PARAMS, "`aer_native` requires `op`".into()));
    };

    // Handle retained raw-output retrieval (`query_output`).
    if op_name == "query_output" {
        let output_ref = obj
            .get("output_ref")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                (
                    JSONRPC_INVALID_PARAMS,
                    "`query_output` requires `output_ref`".into(),
                )
            })?;
        let stream = obj
            .get("stream")
            .and_then(Value::as_str)
            .unwrap_or("stdout");
        let start_line = obj
            .get("start_line")
            .and_then(Value::as_u64)
            .map(|v| v as usize);
        let end_line = obj
            .get("end_line")
            .and_then(Value::as_u64)
            .map(|v| v as usize);
        let pattern = obj.get("pattern").and_then(Value::as_str);
        let max_bytes = obj
            .get("max_output_bytes")
            .and_then(Value::as_u64)
            .map_or(64 * 1024, |v| (v as usize).clamp(1, 1024 * 1024));

        return match state
            .retention
            .query(output_ref, stream, start_line, end_line, pattern, max_bytes)
        {
            Ok(res) => {
                let summary = format!(
                    "query_output {} lines {}-{} ({} returned)",
                    res.output_ref, res.start_line, res.end_line, res.returned_lines
                );
                let val = serde_json::to_value(&res).unwrap_or_else(|_| json!({ "ok": false }));
                Ok(wrap_tool_result(val, summary, false, supports_structured))
            }
            Err(msg) => {
                let val = json!({
                    "ok": false,
                    "error": {
                        "category": "invalid_request",
                        "message": msg,
                    }
                });
                Ok(wrap_tool_result(val, msg, true, supports_structured))
            }
        };
    }

    if !native_ops_enabled() {
        let val = json!({
            "ok": false,
            "error": {
                "category": "backend_unavailable",
                "message": "native operations are disabled via AER_DISABLE_NATIVE_OPS=1"
            }
        });
        return Ok(wrap_tool_result(
            val,
            "native_ops_disabled".into(),
            true,
            supports_structured,
        ));
    }

    let fresh = obj.get("fresh").and_then(Value::as_bool).unwrap_or(false);
    let requested_consistency = if fresh {
        Some(CacheConsistencyMode::Bypass)
    } else if let Some(raw_c) = obj.get("consistency").and_then(Value::as_str) {
        Some(CacheConsistencyMode::parse(raw_c).ok_or_else(|| {
            (
                JSONRPC_INVALID_PARAMS,
                format!("unsupported `consistency` value `{raw_c}` (expected strict, watcher_assisted, or bypass)"),
            )
        })?)
    } else {
        None
    };
    let timeout_ms = obj
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(crate::native_ops::DEFAULT_NATIVE_TIMEOUT_MS);
    let max_output_bytes = obj
        .get("max_output_bytes")
        .and_then(Value::as_u64)
        .map_or(crate::native_ops::DEFAULT_NATIVE_MAX_OUTPUT_BYTES, |v| {
            v as usize
        });

    // Strip transport-level fields before deserializing the typed NativeOp.
    if op_name == "batch" {
        let raw_steps = obj.get("steps").and_then(Value::as_array).ok_or_else(|| {
            (
                JSONRPC_INVALID_PARAMS,
                "`aer_native` op `batch` requires a non-empty `steps` array".into(),
            )
        })?;
        if raw_steps.is_empty() || raw_steps.len() > MAX_BATCH_COMMANDS {
            return Err((
                JSONRPC_INVALID_PARAMS,
                format!("`batch` accepts between 1 and {MAX_BATCH_COMMANDS} steps"),
            ));
        }

        let (guard, config_digest, policy_consistency) = match state.session.native_context() {
            Ok(ctx) => ctx,
            Err(err) => {
                let msg = err.message.clone();
                let val = json!({
                    "ok": false,
                    "error": {
                        "category": crate::error::category_name(err.category),
                        "message": err.message,
                        "hint": err.hint,
                    }
                });
                return Ok(wrap_tool_result(val, msg, true, supports_structured));
            }
        };
        let batch_consistency = match CacheConsistencyMode::enforce_policy(
            policy_consistency,
            requested_consistency,
        ) {
            Ok(mode) => mode,
            Err(msg) => {
                let val = json!({
                    "ok": false,
                    "error": {
                        "category": crate::error::category_name(crate::error::ErrorCategory::AuthorizationRejected),
                        "message": msg,
                    }
                });
                return Ok(wrap_tool_result(val, msg, true, supports_structured));
            }
        };

        let top_cwd = obj.get("cwd").and_then(Value::as_str).map(str::to_owned);
        let mut parsed_steps: Vec<(String, String, NativeOp, NativeExecOptions)> =
            Vec::with_capacity(raw_steps.len());
        for (idx, step_val) in raw_steps.iter().enumerate() {
            let Some(step_obj) = step_val.as_object() else {
                return Err((
                    JSONRPC_INVALID_PARAMS,
                    format!("batch step {idx} must be an object"),
                ));
            };
            let step_id = step_obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("step_{idx}"));
            let step_op_name = step_obj
                .get("op")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    (
                        JSONRPC_INVALID_PARAMS,
                        format!("batch step `{step_id}` missing string `op`"),
                    )
                })?
                .to_owned();
            if step_op_name == "batch" || step_op_name == "query_output" {
                return Err((
                    JSONRPC_INVALID_PARAMS,
                    format!("batch step `{step_id}` cannot nest `{step_op_name}`"),
                ));
            }
            let step_fresh = step_obj
                .get("fresh")
                .and_then(Value::as_bool)
                .unwrap_or(fresh);
            let step_req_c = if step_fresh {
                Some(CacheConsistencyMode::Bypass)
            } else if let Some(rc) = step_obj.get("consistency").and_then(Value::as_str) {
                Some(CacheConsistencyMode::parse(rc).ok_or_else(|| {
                    (
                        JSONRPC_INVALID_PARAMS,
                        format!("batch step `{step_id}` has invalid consistency `{rc}`"),
                    )
                })?)
            } else {
                None
            };
            let step_consistency = match CacheConsistencyMode::enforce_policy(
                batch_consistency,
                step_req_c,
            ) {
                Ok(m) => m,
                Err(msg) => {
                    let val = json!({
                        "ok": false,
                        "error": {
                            "category": crate::error::category_name(crate::error::ErrorCategory::AuthorizationRejected),
                            "message": msg,
                        }
                    });
                    return Ok(wrap_tool_result(val, msg, true, supports_structured));
                }
            };
            let step_timeout = step_obj
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(timeout_ms);
            let step_max_out = step_obj
                .get("max_output_bytes")
                .and_then(Value::as_u64)
                .map_or(max_output_bytes, |v| v as usize);

            let mut clean = step_obj.clone();
            for k in [
                "id",
                "fresh",
                "consistency",
                "timeout_ms",
                "max_output_bytes",
            ] {
                clean.remove(k);
            }
            if !clean.contains_key("cwd")
                && let Some(ref tc) = top_cwd
            {
                clean.insert("cwd".into(), Value::String(tc.clone()));
            }
            let step_op: NativeOp =
                serde_json::from_value(Value::Object(clean)).map_err(|err| {
                    (
                        JSONRPC_INVALID_PARAMS,
                        format!("invalid batch step `{step_id}` ({step_op_name}): {err}"),
                    )
                })?;
            parsed_steps.push((
                step_id,
                step_op_name,
                step_op,
                NativeExecOptions {
                    timeout_ms: step_timeout,
                    max_output_bytes: step_max_out,
                    fresh: step_fresh,
                    consistency: step_consistency,
                    config_digest: config_digest.to_string(),
                },
            ));
        }

        let batch_started = std::time::Instant::now();
        let step_results: Vec<Value> = std::thread::scope(|s| {
            let handles: Vec<_> = parsed_steps
                .iter()
                .map(|(step_id, step_op_name, step_op, step_opts)| {
                    let guard_ref = &guard;
                    let cache_ref = &state.cache;
                    let tel_ref = &state.telemetry;
                    s.spawn(move || {
                        match execute_native_op(
                            step_op,
                            guard_ref,
                            Some(cache_ref),
                            step_opts,
                            token,
                        ) {
                            Ok(receipt) => {
                                tel_ref
                                    .record_strategy(receipt.decision.strategy, receipt.elapsed_us);
                                json!({
                                    "id": step_id,
                                    "op": receipt.op,
                                    "ok": receipt.ok,
                                    "exit_code": receipt.exit_code,
                                    "elapsed_us": receipt.elapsed_us,
                                    "files_scanned": receipt.files_scanned,
                                    "truncated": receipt.truncated,
                                    "decision": receipt.decision,
                                    "data": receipt.data,
                                })
                            }
                            Err(err) => json!({
                                "id": step_id,
                                "op": step_op_name,
                                "ok": false,
                                "error": {
                                    "category": crate::error::category_name(err.category),
                                    "message": err.message,
                                    "hint": err.hint,
                                }
                            }),
                        }
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        json!({
                            "ok": false,
                            "error": { "category": "internal", "message": "batch worker panicked" }
                        })
                    })
                })
                .collect()
        });

        let total_elapsed_us = batch_started.elapsed().as_micros().min(u64::MAX as u128) as u64;
        let succeeded = step_results
            .iter()
            .filter(|r| r.get("ok").and_then(Value::as_bool).unwrap_or(false))
            .count();
        let failed = step_results.len().saturating_sub(succeeded);
        let summary = format!(
            "native batch steps={} ok={} failed={} elapsed={}us",
            step_results.len(),
            succeeded,
            failed,
            total_elapsed_us
        );
        let val = json!({
            "ok": failed == 0,
            "op": "batch",
            "elapsed_us": total_elapsed_us,
            "total_steps": step_results.len(),
            "succeeded": succeeded,
            "failed": failed,
            "results": step_results,
        });
        return Ok(wrap_tool_result(val, summary, false, supports_structured));
    }

    let mut op_obj = obj.clone();
    op_obj.remove("fresh");
    op_obj.remove("consistency");
    op_obj.remove("timeout_ms");
    op_obj.remove("max_output_bytes");
    op_obj.remove("output_ref");
    op_obj.remove("stream");

    let op: NativeOp = serde_json::from_value(Value::Object(op_obj)).map_err(|err| {
        (
            JSONRPC_INVALID_PARAMS,
            format!("invalid `aer_native` parameters for `{op_name}`: {err}"),
        )
    })?;

    let (guard, config_digest, policy_consistency) = match state.session.native_context() {
        Ok(ctx) => ctx,
        Err(err) => {
            let msg = err.message.clone();
            let val = json!({
                "ok": false,
                "error": {
                    "category": crate::error::category_name(err.category),
                    "message": err.message,
                    "hint": err.hint,
                }
            });
            return Ok(wrap_tool_result(val, msg, true, supports_structured));
        }
    };
    let consistency = match CacheConsistencyMode::enforce_policy(
        policy_consistency,
        requested_consistency,
    ) {
        Ok(mode) => mode,
        Err(msg) => {
            let val = json!({
                "ok": false,
                "error": {
                    "category": crate::error::category_name(crate::error::ErrorCategory::AuthorizationRejected),
                    "message": msg,
                    "hint": "Configure `defaults.cache_consistency = \"watcher_assisted\"` (or `AER_CACHE_CONSISTENCY=watcher_assisted`) if weaker eventual consistency is explicitly authorized by the operator.",
                }
            });
            return Ok(wrap_tool_result(val, msg, true, supports_structured));
        }
    };
    let opts = NativeExecOptions {
        timeout_ms,
        max_output_bytes,
        fresh,
        consistency,
        config_digest: config_digest.to_string(),
    };

    match execute_native_op(&op, &guard, Some(&state.cache), &opts, token) {
        Ok(receipt) => {
            state
                .telemetry
                .record_strategy(receipt.decision.strategy, receipt.elapsed_us);
            let summary = format!(
                "native {} ok={} cache={:?} elapsed={}us files={}",
                receipt.op,
                receipt.ok,
                receipt.decision.cache_status,
                receipt.elapsed_us,
                receipt.files_scanned
            );
            let is_err = !receipt.ok && receipt.op != "search_text";
            let val = serde_json::to_value(&receipt).unwrap_or_else(|_| json!({ "ok": false }));
            Ok(wrap_tool_result(val, summary, is_err, supports_structured))
        }
        Err(err) => {
            let msg = err.message.clone();
            let val = json!({
                "ok": false,
                "error": {
                    "category": crate::error::category_name(err.category),
                    "message": err.message,
                    "hint": err.hint,
                }
            });
            Ok(wrap_tool_result(val, msg, true, supports_structured))
        }
    }
}

fn run_one_tool_exec(
    state: &McpRuntimeState,
    args: ExecuteToolArgs,
    token: &CancellationToken,
) -> (Value, String, bool) {
    let include_base64 = args.include_base64;
    let output_mode = args
        .output_mode
        .as_deref()
        .and_then(OutputMode::parse)
        .unwrap_or_else(default_output_mode_from_env);
    let prog_name = args.program.clone();
    let prog_args = args.args.clone();
    let exec_req = SessionExecRequest {
        program: args.program,
        args: args.args,
        cwd: args.cwd.map(PathBuf::from),
        timeout_ms: args.timeout_ms,
        output_bytes: args.max_output_bytes,
        isolation: None,
        network: None,
    };
    match state.session.execute(exec_req, token) {
        Ok(sr) => {
            // An external subprocess may mutate files inside authorized workspaces.
            // Invalidate watcher-backed caches synchronously before returning so an
            // immediate follow-up `aer_native` query never races with OS watcher lag.
            state.cache.invalidate_all_workspaces();
            let ok = sr.receipt.outcome().exited_zero();
            let decision = plan_process_decision(sr.warm_backend_hit);
            state.telemetry.record_strategy(
                decision.strategy,
                sr.receipt.elapsed().as_micros().min(u64::MAX as u128) as u64,
            );
            let (payload, summary) = format_session_receipt(
                &sr,
                &prog_name,
                &prog_args,
                include_base64,
                output_mode,
                &state.retention,
                &state.telemetry,
            );
            (payload, summary, !ok)
        }
        Err(err) => {
            let summary = format!("error: {}", err.message);
            (
                json!({
                    "ok": false,
                    "error": {
                        "category": crate::error::category_name(err.category),
                        "message": err.message,
                        "hint": err.hint,
                    }
                }),
                summary,
                true,
            )
        }
    }
}

#[derive(Serialize)]
struct CompactStream {
    encoding: &'static str,
    bytes: usize,
    total_bytes: u64,
    data: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    base64: Option<String>,
}

fn encode_stream(bytes: &[u8], total_bytes: u64, include_base64: bool) -> CompactStream {
    match std::str::from_utf8(bytes) {
        Ok(text) => CompactStream {
            encoding: "utf8",
            bytes: bytes.len(),
            total_bytes,
            data: text.to_owned(),
            base64: include_base64.then(|| encode_base64(bytes)),
        },
        Err(_) => CompactStream {
            encoding: "base64",
            bytes: bytes.len(),
            total_bytes,
            data: encode_base64(bytes),
            base64: None,
        },
    }
}

/// Compact, lossless (or explicitly digested), non-duplicated tool output payload.
fn format_session_receipt(
    sr: &SessionReceipt,
    program: &str,
    args: &[String],
    include_base64: bool,
    output_mode: OutputMode,
    retention: &OutputRetentionStore,
    telemetry: &LocalTelemetry,
) -> (Value, String) {
    let r = &sr.receipt;
    let exit_code_opt = match r.outcome() {
        Outcome::Terminated(Termination::Exited(ExitReason::Code(code))) => Some(code),
        _ => None,
    };
    let outcome = match r.outcome() {
        Outcome::Terminated(Termination::Exited(ExitReason::Code(code))) => json!({
            "kind": "exited",
            "exit_code": code,
        }),
        Outcome::Terminated(Termination::Exited(ExitReason::Signal(sig))) => json!({
            "kind": "signaled",
            "signal": sig,
        }),
        Outcome::Terminated(Termination::Exited(ExitReason::Other)) => json!({
            "kind": "exited_other",
        }),
        Outcome::Terminated(Termination::Cancelled) => json!({ "kind": "cancelled" }),
        Outcome::Terminated(Termination::TimedOut) => json!({ "kind": "timed_out" }),
        Outcome::NotStarted(reason) => json!({
            "kind": "not_started",
            "reason": match reason {
                NotStarted::SpawnFailed => "spawn_failed",
                NotStarted::Cancelled => "cancelled",
                NotStarted::DeadlineElapsed => "deadline_elapsed",
            }
        }),
        Outcome::Indeterminate(reason) => json!({
            "kind": "indeterminate",
            "uncertainty": match reason {
                Uncertainty::BackendIndeterminate => "backend_indeterminate",
                Uncertainty::CleanupUnconfirmed => "cleanup_unconfirmed",
                Uncertainty::OutputBudgetViolated => "output_budget_violated",
                Uncertainty::ContradictoryControlReport => "contradictory_control_report",
            }
        }),
    };

    let (output, summary_bytes) = match r.output() {
        Output::Unavailable => (json!({ "available": false }), 0usize),
        Output::Captured(cap) => {
            let raw_len = cap.stdout().len() + cap.stderr().len();
            if output_mode == OutputMode::Exact {
                telemetry.record_output_bytes(raw_len, raw_len);
                let stdout = encode_stream(cap.stdout(), cap.stdout_total_bytes(), include_base64);
                let stderr = encode_stream(cap.stderr(), cap.stderr_total_bytes(), include_base64);
                (
                    json!({
                        "available": true,
                        "mode": "exact",
                        "streams_complete": cap.streams_complete(),
                        "truncated": cap.truncated(),
                        "is_lossless": cap.is_lossless(),
                        "discarded_bytes": cap.discarded_bytes(),
                        "stdout": stdout,
                        "stderr": stderr,
                    }),
                    raw_len,
                )
            } else {
                let processed = process_output(
                    program,
                    args,
                    cap.stdout(),
                    cap.stderr(),
                    exit_code_opt,
                    output_mode,
                    Some(retention),
                );
                telemetry.record_output_bytes(processed.raw_bytes, processed.emitted_bytes);
                let emitted = processed.emitted_bytes;
                (
                    json!({
                        "available": true,
                        "mode": processed.mode.as_str(),
                        "transformation": processed.transformation,
                        "is_lossy": processed.is_lossy,
                        "extractor": processed.extractor,
                        "streams_complete": cap.streams_complete(),
                        "truncated": cap.truncated(),
                        "raw_bytes": processed.raw_bytes,
                        "emitted_bytes": processed.emitted_bytes,
                        "saved_bytes": processed.saved_bytes,
                        "output_ref": processed.output_ref,
                        "diagnostics": processed.diagnostics,
                        "text": processed.text,
                    }),
                    emitted,
                )
            }
        }
    };

    let cleanup = match r.cleanup() {
        CleanupEvidence::NotApplicable => "not_applicable",
        CleanupEvidence::Confirmed => "confirmed",
        CleanupEvidence::Unconfirmed => "unconfirmed",
    };

    let res = r.resources();
    let observed = match res.observed {
        MetricObservation::Unavailable => Value::Null,
        MetricObservation::Partial(m) | MetricObservation::Complete(m) => json!({
            "cpu_usage_us": m.cpu_usage_us,
            "memory_peak_bytes": m.memory_peak_bytes,
            "cpu_throttled_us": m.cpu_throttled_us,
            "memory_oom_events": m.memory_oom_events,
            "pids_max_events": m.pids_max_events,
        }),
    };

    let elapsed_ms = r.elapsed().as_millis().min(u64::MAX as u128) as u64;
    let summary = format!(
        "ok={} program={} exit={:?} cleanup={} elapsed={}ms bytes={}",
        r.outcome().exited_zero(),
        program,
        exit_code_opt,
        cleanup,
        elapsed_ms,
        summary_bytes
    );

    let payload = json!({
        "ok": r.outcome().exited_zero(),
        "session_id": sr.session_id,
        "operation_id": sr.session_operation_id,
        "warm_backend_hit": sr.warm_backend_hit,
        "backend_id": r.backend_id(),
        "outcome": outcome,
        "cleanup": cleanup,
        "elapsed_ms": elapsed_ms,
        "output": output,
        "resources": {
            "observed": observed,
        },
        "requirements": {
            "isolation": match r.requirements().isolation {
                Isolation::Required => "required",
                Isolation::TrustedLocal => "trusted_local",
            },
            "network": match r.requirements().network {
                Network::Deny => "deny",
                Network::Inherit => "inherit",
            }
        }
    });
    (payload, summary)
}

/// Emit non-duplicated MCP tool results:
/// - On MCP >= `2025-06-18`: `structuredContent` holds the full structured result
///   and `content[0].text` carries only a concise single-line summary (eliminating
///   2x JSON/output duplication on the wire and in model context).
/// - On older MCP revisions (`2024-11-05`, `2025-03-26`): `content[0].text` carries
///   the compact serialized JSON payload.
fn wrap_tool_result(
    structured: Value,
    summary_text: String,
    is_error: bool,
    supports_structured: bool,
) -> Value {
    if supports_structured {
        json!({
            "content": [{ "type": "text", "text": summary_text }],
            "structuredContent": structured,
            "isError": is_error,
        })
    } else {
        let compact_text = serde_json::to_string(&structured).unwrap_or_else(|_| "{}".into());
        json!({
            "content": [{ "type": "text", "text": compact_text }],
            "isError": is_error,
        })
    }
}

/// Default concurrency used by `aer mcp` when `--max-concurrency` is omitted.
pub fn default_mcp_concurrency() -> usize {
    DEFAULT_MAX_CONCURRENCY
}
