//! Production-quality local stdio Model Context Protocol (MCP) server (`aer mcp`).
//!
//! Supported MCP specification revisions:
//! `2025-11-25`, `2025-06-18`, `2025-03-26`, `2024-11-05`.
//!
//! Guarantees:
//! - Exclusively owns `stdout` for newline-delimited JSON-RPC 2.0 frames (no
//!   diagnostic or workload output ever contaminates protocol stdout).
//! - Enforces a strict decode-time frame bound (`MAX_MCP_MESSAGE_BYTES`).
//! - Executes all commands through [`WarmSession`] -> `aer_runtime::Runtime` ->
//!   native backend (never a secondary spawner, never auto-approves executables).
//! - Bounded concurrency with fail-fast backpressure and duplicate in-flight
//!   request-ID rejection.
//! - Real-time `notifications/cancelled` wired directly to per-request
//!   [`CancellationToken`]s without disturbing concurrent operations.
//! - Clean shutdown on stdin EOF or process cancellation: cancels and joins all
//!   in-flight workers before exiting.

use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
};

use aer_protocol::{CONTRACT_REVISION, Isolation, Network};
use aer_runtime::{
    CancellationToken, CleanupEvidence, ExitReason, MetricObservation, NotStarted, Outcome, Output,
    Termination, Uncertainty,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    config::{ResolvedConfigPath, resolve_config_path},
    diagnostics::run_doctor,
    error::CliError,
    output::encode_base64,
    session::{DEFAULT_MAX_CONCURRENCY, SessionExecRequest, SessionReceipt, WarmSession},
};

/// Maximum accepted JSON-RPC frame size in bytes (2 MiB) enforced before JSON decoding.
pub const MAX_MCP_MESSAGE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of commands permitted in one `aer_execute_batch` invocation.
pub const MAX_BATCH_COMMANDS: usize = 16;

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
        BufReader::new(stdin.lock()),
        stdout,
        resolved,
        max_concurrency,
        shutdown,
    )
}

/// Run the MCP server over arbitrary `Read` + `Write` streams (used by both
/// `serve_stdio` and deterministic in-process integration tests).
pub fn serve_streams<R: BufRead, W: Write + Send + 'static>(
    mut reader: R,
    writer: W,
    resolved_config: ResolvedConfigPath,
    max_concurrency: usize,
    shutdown: &CancellationToken,
) -> Result<(), CliError> {
    let concurrency = max_concurrency.clamp(1, crate::session::HARD_MAX_CONCURRENCY);
    let session = Arc::new(WarmSession::from_config_path(
        resolved_config.path.clone(),
        concurrency,
    ));
    let resolved_arc = Arc::new(resolved_config);
    let out = Arc::new(Mutex::new(BufWriter::with_capacity(16 * 1024, writer)));
    let in_flight: Arc<Mutex<HashMap<RequestIdKey, CancellationToken>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    let mut initialized = false;
    let mut negotiated_version = SUPPORTED_PROTOCOL_VERSIONS[0].to_owned();

    let mut line_buf = Vec::with_capacity(4096);
    loop {
        if shutdown.is_cancelled() {
            break;
        }
        // Reap finished worker handles periodically so memory stays bounded.
        workers.retain(|h| !h.is_finished());

        line_buf.clear();
        match read_bounded_line(&mut reader, &mut line_buf, MAX_MCP_MESSAGE_BYTES) {
            Ok(BoundedRead::Eof) => break,
            Ok(BoundedRead::TooLarge) => {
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
            Ok(BoundedRead::Line) => {}
            Err(_) => break,
        }

        let trimmed = trim_ascii_whitespace(&line_buf);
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
                    "instructions": "AER executes operator-approved native binaries directly with strict timeouts, cancellation, bounded lossless output capture, and OS process cleanup. Call `aer_capabilities` to inspect approved aliases before calling `aer_execute`."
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

                let session_c = Arc::clone(&session);
                let resolved_c = Arc::clone(&resolved_arc);
                let out_c = Arc::clone(&out);
                let in_flight_c = Arc::clone(&in_flight);
                let proto_ver = negotiated_version.clone();

                let worker_id_key = id_key.clone();
                let worker_req_id = req_id.clone();
                let handle =
                    thread::Builder::new()
                        .name("aer-mcp-worker".into())
                        .spawn(move || {
                            let response = dispatch_tool_call(
                                &session_c,
                                &resolved_c,
                                call,
                                &token,
                                &proto_ver,
                            );
                            if let Ok(mut map) = in_flight_c.lock() {
                                map.remove(&worker_id_key);
                            }
                            match response {
                                Ok(result) => send_result(&out_c, worker_req_id, result),
                                Err((code, msg)) => send_error(&out_c, worker_req_id, code, msg),
                            }
                        });

                match handle {
                    Ok(h) => workers.push(h),
                    Err(err) => {
                        if let Ok(mut map) = in_flight.lock() {
                            map.remove(&id_key);
                        }
                        send_error(
                            &out,
                            req_id,
                            JSONRPC_OVERLOADED,
                            format!("failed to spawn worker thread: {err}"),
                        );
                    }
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

    // Disconnect / shutdown cleanup: cancel all in-flight operations and join
    // every worker so native Job Objects and cgroups terminate cleanly before exit.
    if let Ok(map) = in_flight.lock() {
        for token in map.values() {
            token.cancel();
        }
    }
    for handle in workers {
        let _ = handle.join();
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
        // Drain the rest of the oversized line without allocating it into memory.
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

/// Compact, low-token-overhead MCP tool definitions.
pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "aer_capabilities",
            "description": "Inspect AER runtime capabilities, policy, and operator-approved program aliases (read-only, env values redacted).",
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
        },
        {
            "name": "aer_execute",
            "description": "Execute one operator-approved native program directly (no shell) with bounded lossless output, timeout, cancellation, and verified process cleanup.",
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
                    "include_base64": { "type": "boolean", "description": "Always include base64 bytes even when output is valid UTF-8" }
                },
                "required": ["program"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "openWorldHint": false
            }
        },
        {
            "name": "aer_execute_batch",
            "description": "Execute up to 16 approved native commands in explicit sequential (default) or caller-requested parallel mode, returning independent per-command receipts in order.",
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
                        "description": "In sequential mode, stop after the first non-zero/failed command (default true)"
                    }
                },
                "required": ["commands"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "openWorldHint": false
            }
        },
        {
            "name": "aer_diagnostics",
            "description": "Run AER readiness diagnostics (backend, config validity, resource governance, isolation limits, approved programs).",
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
        }
    ])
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
    session: &Arc<WarmSession>,
    resolved: &ResolvedConfigPath,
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
            let report = run_doctor(resolved);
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
            let structured = json!({
                "version": env!("CARGO_PKG_VERSION"),
                "contract": CONTRACT_REVISION,
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "native_backend": report.native_backend,
                "ready_to_execute": report.ready_to_execute,
                "session_id": session.session_id(),
                "max_concurrency": session.max_concurrency(),
                "quarantined": session.is_quarantined(),
                "filesystem_isolation": report.filesystem_isolation.state.as_str(),
                "network_deny": report.network_deny.state.as_str(),
                "resource_governance": report.resource_governance.state.as_str(),
                "approved_programs": aliases,
            });
            Ok(wrap_tool_result(structured, false, supports_structured))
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
            let report = run_doctor(resolved);
            let structured = serde_json::to_value(&report)
                .map_err(|e| (JSONRPC_INVALID_PARAMS, format!("serialization error: {e}")))?;
            Ok(wrap_tool_result(
                structured,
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
            let (structured, is_err) = run_one_tool_exec(session, args, token);
            Ok(wrap_tool_result(structured, is_err, supports_structured))
        }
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

            let mut results: Vec<Value> = Vec::with_capacity(batch.commands.len());
            let mut any_error = false;
            let mut stopped_early = false;

            if batch.mode == "sequential" {
                for (index, cmd) in batch.commands.into_iter().enumerate() {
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
                    let (mut res, is_err) = run_one_tool_exec(session, cmd, token);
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
                // Explicit caller-requested parallel mode, bounded by session concurrency.
                let handles: Vec<(usize, JoinHandle<(Value, bool)>)> = batch
                    .commands
                    .into_iter()
                    .enumerate()
                    .map(|(index, cmd)| {
                        let s = Arc::clone(session);
                        let t = token.clone();
                        let h = thread::spawn(move || run_one_tool_exec(&s, cmd, &t));
                        (index, h)
                    })
                    .collect();

                for (index, handle) in handles {
                    match handle.join() {
                        Ok((mut res, is_err)) => {
                            if let Some(map) = res.as_object_mut() {
                                map.insert("index".into(), json!(index));
                            }
                            if is_err {
                                any_error = true;
                            }
                            results.push(res);
                        }
                        Err(_) => {
                            any_error = true;
                            results.push(json!({
                                "index": index,
                                "ok": false,
                                "error": {
                                    "category": "backend_unavailable",
                                    "message": "batch worker panicked"
                                }
                            }));
                        }
                    }
                }
            }

            let structured = json!({
                "ok": !any_error,
                "mode": batch.mode,
                "stopped_early": stopped_early,
                "results": results,
            });
            Ok(wrap_tool_result(structured, any_error, supports_structured))
        }
        other => Err((JSONRPC_INVALID_PARAMS, format!("unknown tool `{other}`"))),
    }
}

fn run_one_tool_exec(
    session: &WarmSession,
    args: ExecuteToolArgs,
    token: &CancellationToken,
) -> (Value, bool) {
    let include_base64 = args.include_base64;
    let exec_req = SessionExecRequest {
        program: args.program,
        args: args.args,
        cwd: args.cwd.map(PathBuf::from),
        timeout_ms: args.timeout_ms,
        output_bytes: args.max_output_bytes,
        isolation: None,
        network: None,
    };
    match session.execute(exec_req, token) {
        Ok(sr) => {
            let ok = sr.receipt.outcome().exited_zero();
            (format_session_receipt(&sr, include_base64), !ok)
        }
        Err(err) => (
            json!({
                "ok": false,
                "error": {
                    "category": crate::error::category_name(err.category),
                    "message": err.message,
                    "hint": err.hint,
                }
            }),
            true,
        ),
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

/// Compact, lossless, non-duplicated tool output payload.
fn format_session_receipt(sr: &SessionReceipt, include_base64: bool) -> Value {
    let r = &sr.receipt;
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

    let output = match r.output() {
        Output::Unavailable => json!({ "available": false }),
        Output::Captured(cap) => {
            let stdout = encode_stream(cap.stdout(), cap.stdout_total_bytes(), include_base64);
            let stderr = encode_stream(cap.stderr(), cap.stderr_total_bytes(), include_base64);
            json!({
                "available": true,
                "streams_complete": cap.streams_complete(),
                "truncated": cap.truncated(),
                "is_lossless": cap.is_lossless(),
                "discarded_bytes": cap.discarded_bytes(),
                "stdout": stdout,
                "stderr": stderr,
            })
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

    json!({
        "ok": r.outcome().exited_zero(),
        "session_id": sr.session_id,
        "operation_id": sr.session_operation_id,
        "warm_backend_hit": sr.warm_backend_hit,
        "backend_id": r.backend_id(),
        "outcome": outcome,
        "cleanup": cleanup,
        "elapsed_ms": r.elapsed().as_millis().min(u64::MAX as u128) as u64,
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
    })
}

fn wrap_tool_result(structured: Value, is_error: bool, supports_structured: bool) -> Value {
    let compact_text = serde_json::to_string(&structured).unwrap_or_else(|_| "{}".into());
    if supports_structured {
        json!({
            "content": [{ "type": "text", "text": compact_text }],
            "structuredContent": structured,
            "isError": is_error,
        })
    } else {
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
