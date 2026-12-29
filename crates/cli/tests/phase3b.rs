#![cfg(feature = "test-fixtures")]
//! Comprehensive Phase 3b end-to-end verification:
//! - Warm execution sessions (parity, config invalidation, workspace cwds,
//!   4x concurrent agents, independent cancellation, backpressure, quarantine)
//! - Real stdio MCP server (`aer mcp`) over live pipes (negotiation, tools,
//!   batch sequential/parallel, real-time cancellation, duplicate ID rejection,
//!   oversized frame protection, zero stdout contamination, clean EOF shutdown)
//! - Safe transactional AI-client integrations (Claude, Codex, Cursor, OpenCode)
//! - Conservative Claude PreToolUse hook and operator dev-profile onboarding

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use aer_cli::{
    config::OperatorConfig,
    session::{SessionExecRequest, WarmSession},
};
use aer_runtime::{CancellationToken, Outcome, Output, Termination};
use serde_json::{Value, json};

fn aer_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_aer"))
}

fn fixture_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_aer-cli-fixture"))
}

fn temp_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("aer-p3b-{label}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn setup_fixture_config(dir: &Path, allow_subdirs: &[&Path]) -> PathBuf {
    let cfg = dir.join("config.toml");
    let init = Command::new(aer_bin())
        .args([
            "--config",
            cfg.to_str().unwrap(),
            "init",
            "--trusted-local",
            "--force",
        ])
        .output()
        .expect("init");
    assert!(
        init.status.success(),
        "{:?}",
        String::from_utf8_lossy(&init.stderr)
    );

    let mut args = vec![
        "--config".to_owned(),
        cfg.to_str().unwrap().to_owned(),
        "approve".to_owned(),
        "fixture".to_owned(),
        "--exe".to_owned(),
        fixture_bin().to_str().unwrap().to_owned(),
        "--cwd".to_owned(),
        dir.to_str().unwrap().to_owned(),
        "--env".to_owned(),
        "SECRET_TOKEN=super-secret-value".to_owned(),
    ];
    for sub in allow_subdirs {
        args.push("--allow-cwd".to_owned());
        args.push(sub.to_str().unwrap().to_owned());
    }
    if cfg!(windows) {
        args.push("--with-system-root".to_owned());
    }
    let approve = Command::new(aer_bin())
        .args(&args)
        .output()
        .expect("approve");
    assert!(
        approve.status.success(),
        "{}",
        String::from_utf8_lossy(&approve.stderr)
    );
    cfg
}

#[test]
fn warm_session_parity_invalidation_workspace_cwd_and_quarantine_isolation() {
    let root = temp_dir("warm");
    let sub = root.join("nested_workspace");
    let outside = temp_dir("outside");
    fs::create_dir_all(&sub).unwrap();
    let cfg_path = setup_fixture_config(&root, &[&root]);

    let session_a = WarmSession::from_config_path(cfg_path.clone(), 4);
    let session_b = WarmSession::from_config_path(cfg_path.clone(), 4);
    let token = CancellationToken::default();

    // First run loads snapshot (warm_backend_hit = true because master backend preloads);
    // second run reuses snapshot without reloading config.
    let r1 = session_a
        .execute(
            SessionExecRequest {
                program: "fixture".into(),
                args: vec!["echo-utf8".into(), "hello world".into(), "; $HOME".into()],
                cwd: None,
                timeout_ms: None,
                output_bytes: None,
                isolation: None,
                network: None,
            },
            &token,
        )
        .unwrap();
    assert!(r1.receipt.outcome().exited_zero());
    assert!(r1.warm_backend_hit);
    assert_eq!(session_a.reload_count(), 1);

    let r2 = session_a
        .execute(
            SessionExecRequest {
                program: "fixture".into(),
                args: vec!["echo-utf8".into(), "hello world".into(), "; $HOME".into()],
                cwd: None,
                timeout_ms: None,
                output_bytes: None,
                isolation: None,
                network: None,
            },
            &token,
        )
        .unwrap();
    assert!(r2.receipt.outcome().exited_zero());
    assert_eq!(
        session_a.reload_count(),
        1,
        "unchanged config must not reload"
    );
    assert_eq!(r2.session_operation_id, r1.session_operation_id + 1);

    // Authorized workspace subdirectory succeeds; outside directory fails closed.
    let r_sub = session_a
        .execute(
            SessionExecRequest {
                program: "fixture".into(),
                args: vec!["print-cwd".into()],
                cwd: Some(sub.clone()),
                timeout_ms: None,
                output_bytes: None,
                isolation: None,
                network: None,
            },
            &token,
        )
        .unwrap();
    assert!(r_sub.receipt.outcome().exited_zero());
    if let Output::Captured(cap) = r_sub.receipt.output() {
        let reported = String::from_utf8_lossy(cap.stdout());
        assert!(
            reported.contains("nested_workspace"),
            "expected nested_workspace in cwd output, got: {reported}"
        );
    } else {
        panic!("expected captured cwd output");
    }

    let err_out = session_a
        .execute(
            SessionExecRequest {
                program: "fixture".into(),
                args: vec!["print-cwd".into()],
                cwd: Some(outside.clone()),
                timeout_ms: None,
                output_bytes: None,
                isolation: None,
                network: None,
            },
            &token,
        )
        .unwrap_err();
    assert_eq!(
        err_out.category,
        aer_cli::error::ErrorCategory::AuthorizationRejected
    );

    // Idle reclamation works cleanly when no executions are active.
    assert!(session_a.reclaim_idle());

    // Config invalidation: removing `fixture` from config.toml invalidates cached authorization.
    let remove = Command::new(aer_bin())
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "programs",
            "remove",
            "fixture",
        ])
        .output()
        .unwrap();
    assert!(remove.status.success());

    let revoked = session_a
        .execute(
            SessionExecRequest {
                program: "fixture".into(),
                args: vec!["ok".into()],
                cwd: None,
                timeout_ms: None,
                output_bytes: None,
                isolation: None,
                network: None,
            },
            &token,
        )
        .unwrap_err();
    assert_eq!(
        revoked.category,
        aer_cli::error::ErrorCategory::AuthorizationRejected
    );

    // Re-approve and verify quarantine isolation between independent sessions.
    let _ = setup_fixture_config(&root, &[&root]);
    session_a.quarantine();
    assert!(session_a.is_quarantined());
    assert!(!session_b.is_quarantined());

    let q_err = session_a
        .execute(
            SessionExecRequest {
                program: "fixture".into(),
                args: vec!["ok".into()],
                cwd: None,
                timeout_ms: None,
                output_bytes: None,
                isolation: None,
                network: None,
            },
            &token,
        )
        .unwrap_err();
    assert_eq!(
        q_err.category,
        aer_cli::error::ErrorCategory::BackendUnavailable
    );

    let b_ok = session_b
        .execute(
            SessionExecRequest {
                program: "fixture".into(),
                args: vec!["echo-utf8".into(), "ok".into()],
                cwd: None,
                timeout_ms: None,
                output_bytes: None,
                isolation: None,
                network: None,
            },
            &token,
        )
        .unwrap();
    assert!(b_ok.receipt.outcome().exited_zero());

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn four_concurrent_agent_sessions_independent_cancellation_and_backpressure() {
    let root = temp_dir("concurrent");
    let cfg_path = setup_fixture_config(&root, &[]);

    // 4 independent WarmSessions executing simultaneously.
    let mut handles = Vec::new();
    for agent_idx in 0..4 {
        let cfg = cfg_path.clone();
        handles.push(thread::spawn(move || {
            let session = WarmSession::from_config_path(cfg, 4);
            let token = CancellationToken::default();
            for iter in 0..4 {
                let tag = format!("agent-{agent_idx}-iter-{iter}");
                let res = session
                    .execute(
                        SessionExecRequest {
                            program: "fixture".into(),
                            args: vec!["echo-utf8".into(), tag.clone()],
                            cwd: None,
                            timeout_ms: Some(10_000),
                            output_bytes: None,
                            isolation: None,
                            network: None,
                        },
                        &token,
                    )
                    .unwrap();
                assert!(res.receipt.outcome().exited_zero());
                let Output::Captured(cap) = res.receipt.output() else {
                    panic!("missing output");
                };
                assert!(String::from_utf8_lossy(cap.stdout()).contains(&tag));
            }
        }));
    }
    for h in handles {
        h.join().expect("agent thread succeeded");
    }

    // Backpressure + independent cancellation inside one bounded session (max_concurrency = 2).
    let shared = Arc::new(WarmSession::from_config_path(cfg_path, 2));
    let cancel_a = CancellationToken::default();
    let cancel_b = CancellationToken::default();

    let s1 = Arc::clone(&shared);
    let c1 = cancel_a.clone();
    let t1 = thread::spawn(move || {
        s1.execute(
            SessionExecRequest {
                program: "fixture".into(),
                args: vec!["sleep-ms".into(), "5000".into()],
                cwd: None,
                timeout_ms: Some(10_000),
                output_bytes: None,
                isolation: None,
                network: None,
            },
            &c1,
        )
    });

    let s2 = Arc::clone(&shared);
    let c2 = cancel_b.clone();
    let t2 = thread::spawn(move || {
        s2.execute(
            SessionExecRequest {
                program: "fixture".into(),
                args: vec!["sleep-ms".into(), "250".into()],
                cwd: None,
                timeout_ms: Some(10_000),
                output_bytes: None,
                isolation: None,
                network: None,
            },
            &c2,
        )
    });

    // Wait deterministically until both slots are active.
    let wait_start = Instant::now();
    while shared.active_executions() < 2 && wait_start.elapsed() < Duration::from_secs(3) {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(shared.active_executions(), 2);

    // 3rd simultaneous request must be rejected cleanly by backpressure.
    let overloaded = shared
        .execute(
            SessionExecRequest {
                program: "fixture".into(),
                args: vec!["ok".into()],
                cwd: None,
                timeout_ms: Some(5_000),
                output_bytes: None,
                isolation: None,
                network: None,
            },
            &CancellationToken::default(),
        )
        .unwrap_err();
    assert_eq!(
        overloaded.category,
        aer_cli::error::ErrorCategory::BackendUnavailable
    );

    // Cancel ONLY request 1; request 2 must complete normally.
    cancel_a.cancel();

    let r1 = t1.join().unwrap().unwrap();
    let r2 = t2.join().unwrap().unwrap();
    assert!(matches!(
        r1.receipt.outcome(),
        Outcome::Terminated(Termination::Cancelled)
            | Outcome::NotStarted(aer_runtime::NotStarted::Cancelled)
    ));
    assert!(r2.receipt.outcome().exited_zero());
    assert_eq!(shared.active_executions(), 0);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn mcp_stdio_server_negotiation_tools_batch_cancellation_and_protocol_safety() {
    let root = temp_dir("mcp");
    let cfg_path = setup_fixture_config(&root, &[&root]);

    let mut child = Command::new(aer_bin())
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "mcp",
            "--max-concurrency",
            "4",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn aer mcp");

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    fn send_val(stdin: &mut impl Write, val: Value) {
        writeln!(stdin, "{}", serde_json::to_string(&val).unwrap()).unwrap();
        stdin.flush().unwrap();
    }
    let mut recv = || -> Value {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "unexpected EOF from aer mcp");
        serde_json::from_str(&line).expect("every stdout line must be valid JSON-RPC")
    };

    // 1. Pre-initialize tools/list must be rejected.
    send_val(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    );
    let pre = recv();
    assert_eq!(pre["id"], 1);
    assert_eq!(pre["error"]["code"], -32600);

    // 2. Malformed JSON returns parse error without killing server.
    writeln!(stdin, "{{not valid json").unwrap();
    stdin.flush().unwrap();
    let parse_err = recv();
    assert_eq!(parse_err["error"]["code"], -32700);

    // 3. Batch array rejected per MCP 2025-06-18+.
    send_val(
        &mut stdin,
        json!([{ "jsonrpc": "2.0", "id": 2, "method": "ping" }]),
    );
    let batch_err = recv();
    assert_eq!(batch_err["error"]["code"], -32600);

    // 4. Initialize handshake with 2025-11-25.
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "aer-test", "version": "0.1.0" }
            }
        }),
    );
    let init = recv();
    assert_eq!(init["id"], 10);
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(init["result"]["serverInfo"]["name"], "aer");

    // Notification produces no response.
    send_val(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );

    // 5. tools/list returns 5 compact tools (including aer_native).
    send_val(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "id": 11, "method": "tools/list" }),
    );
    let list = recv();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 5);
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        vec![
            "aer_capabilities",
            "aer_execute",
            "aer_execute_batch",
            "aer_native",
            "aer_diagnostics"
        ]
    );

    // 6. aer_capabilities never leaks env secret values.
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": { "name": "aer_capabilities", "arguments": {} }
        }),
    );
    let caps = recv();
    assert_eq!(caps["result"]["isError"], false);
    assert_eq!(
        caps["result"]["structuredContent"]["ready_to_execute"],
        true
    );
    assert!(!caps.to_string().contains("super-secret-value"));

    // 7. aer_execute UTF-8 (no duplicated base64 by default) and binary (lossless base64).
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "aer_execute",
                "arguments": {
                    "program": "fixture",
                    "args": ["echo-utf8", "alpha", "日本語"]
                }
            }
        }),
    );
    let exec_ok = recv();
    assert_eq!(exec_ok["result"]["isError"], false);
    let sc = &exec_ok["result"]["structuredContent"];
    assert_eq!(sc["ok"], true);
    assert_eq!(sc["cleanup"], "confirmed");
    assert_eq!(sc["output"]["stdout"]["encoding"], "utf8");
    assert!(sc["output"]["stdout"].get("base64").is_none());
    assert!(
        sc["output"]["stdout"]["data"]
            .as_str()
            .unwrap()
            .contains("日本語")
    );

    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": {
                "name": "aer_execute",
                "arguments": {
                    "program": "fixture",
                    "args": ["binary-exit"]
                }
            }
        }),
    );
    let exec_bin = recv();
    assert_eq!(exec_bin["result"]["isError"], true);
    assert_eq!(
        exec_bin["result"]["structuredContent"]["output"]["stdout"]["encoding"],
        "base64"
    );

    // 8. aer_execute_batch sequential with stop_on_error = true stops after failing command.
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 15,
            "method": "tools/call",
            "params": {
                "name": "aer_execute_batch",
                "arguments": {
                    "mode": "sequential",
                    "stop_on_error": true,
                    "commands": [
                        { "program": "fixture", "args": ["exit-code", "7"] },
                        { "program": "fixture", "args": ["echo-utf8", "must-not-run"] }
                    ]
                }
            }
        }),
    );
    let batch_seq = recv();
    assert_eq!(batch_seq["result"]["isError"], true);
    assert_eq!(
        batch_seq["result"]["structuredContent"]["stopped_early"],
        true
    );
    assert_eq!(
        batch_seq["result"]["structuredContent"]["results"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 9. aer_execute_batch parallel mode executes independently and preserves order.
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 16,
            "method": "tools/call",
            "params": {
                "name": "aer_execute_batch",
                "arguments": {
                    "mode": "parallel",
                    "commands": [
                        { "program": "fixture", "args": ["echo-utf8", "first"] },
                        { "program": "fixture", "args": ["echo-utf8", "second"] },
                        { "program": "fixture", "args": ["echo-utf8", "third"] }
                    ]
                }
            }
        }),
    );
    let batch_par = recv();
    assert_eq!(batch_par["result"]["isError"], false);
    let par_results = batch_par["result"]["structuredContent"]["results"]
        .as_array()
        .unwrap();
    assert_eq!(par_results.len(), 3);
    assert_eq!(par_results[0]["index"], 0);
    assert_eq!(par_results[2]["index"], 2);

    // 10. Real-time notifications/cancelled + duplicate in-flight request ID rejection!
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "aer_execute",
                "arguments": { "program": "fixture", "args": ["sleep-ms", "5000"] }
            }
        }),
    );
    // Immediately send duplicate id=99 while id=99 is still in-flight.
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "aer_execute",
                "arguments": { "program": "fixture", "args": ["echo-utf8", "dup"] }
            }
        }),
    );
    // Also send a fast sibling id=100 concurrently.
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 100,
            "method": "tools/call",
            "params": {
                "name": "aer_execute",
                "arguments": { "program": "fixture", "args": ["echo-utf8", "sibling"] }
            }
        }),
    );
    // Cancel ONLY id=99.
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 99, "reason": "test cancellation" }
        }),
    );

    let mut saw_dup_err = false;
    let mut saw_cancelled_99 = false;
    let mut saw_sibling_100 = false;
    for _ in 0..3 {
        let msg = recv();
        if msg["id"] == 99 && msg.get("error").is_some() {
            assert_eq!(msg["error"]["code"], -32600);
            saw_dup_err = true;
        } else if msg["id"] == 99 && msg.get("result").is_some() {
            let kind = msg["result"]["structuredContent"]["outcome"]["kind"]
                .as_str()
                .unwrap();
            assert!(
                kind == "cancelled" || kind == "not_started",
                "expected cancelled outcome, got {msg}"
            );
            saw_cancelled_99 = true;
        } else if msg["id"] == 100 {
            assert_eq!(msg["result"]["isError"], false);
            saw_sibling_100 = true;
        }
    }
    assert!(saw_dup_err && saw_cancelled_99 && saw_sibling_100);

    // 11. Oversized frame (> 2 MiB) returns error cleanly without crashing server.
    let huge = "a".repeat(aer_cli::mcp::MAX_MCP_MESSAGE_BYTES + 128);
    writeln!(stdin, "{huge}").unwrap();
    stdin.flush().unwrap();
    let too_big = recv();
    assert_eq!(too_big["error"]["code"], -32600);

    // Server still responds cleanly after oversized frame.
    send_val(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "id": 101, "method": "ping" }),
    );
    let pong = recv();
    assert_eq!(pong["id"], 101);
    assert!(pong["result"].is_object());

    // 12. Clean EOF shutdown while a command is sleeping terminates cleanly.
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 102,
            "method": "tools/call",
            "params": {
                "name": "aer_execute",
                "arguments": { "program": "fixture", "args": ["sleep-ms", "5000"] }
            }
        }),
    );
    drop(stdin);
    let status = child.wait().expect("wait aer mcp");
    assert!(status.success());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn client_integrations_are_transactional_comment_preserving_conflict_safe_and_reversible() {
    // Include spaces and Unicode in the temporary home directory path.
    let root = temp_dir("integ space 日本語");
    let home = root.join("home dir");
    let project = root.join("proj dir");
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".cursor")).unwrap();
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(&project).unwrap();

    // Seed pre-existing user configs with unrelated settings AND comments!
    let codex_cfg = home.join(".codex").join("config.toml");
    let original_codex = "# User top comment preserved\nmodel = \"o3\"\n\n[mcp_servers.other]\ncommand = \"other-mcp\"\nargs = [\"serve\"]\n";
    fs::write(&codex_cfg, original_codex).unwrap();

    let claude_cfg = home.join(".claude.json");
    fs::write(
        &claude_cfg,
        r#"{ "theme": "dark", "mcpServers": { "existing": { "command": "foo", "args": [] } } }"#,
    )
    .unwrap();

    let claude_settings = home.join(".claude").join("settings.json");
    fs::write(
        &claude_settings,
        r#"{ "hooks": { "PreToolUse": [ { "matcher": "Write", "hooks": [ { "type": "command", "command": "my-guard" } ] } ] } }"#,
    )
    .unwrap();

    // 1. Dry-run touches nothing.
    let dry = Command::new(aer_bin())
        .args([
            "integrate",
            "all",
            "--with-hook",
            "--dry-run",
            "--home",
            home.to_str().unwrap(),
            "--project",
            project.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_json: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["results"].as_array().unwrap().len(), 5);
    assert_eq!(fs::read_to_string(&codex_cfg).unwrap(), original_codex);
    assert!(
        !home
            .join(".config")
            .join("opencode")
            .join("opencode.json")
            .exists()
    );

    // 2. Real install across all 4 clients (Claude with hook + Codex + Cursor + OpenCode).
    let install = Command::new(aer_bin())
        .args([
            "integrate",
            "all",
            "--with-hook",
            "--home",
            home.to_str().unwrap(),
            "--project",
            project.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        install.status.success(),
        "{}",
        String::from_utf8_lossy(&install.stderr)
    );

    // Verify Codex comments & unrelated server are 100% preserved and backup exists!
    let updated_codex = fs::read_to_string(&codex_cfg).unwrap();
    assert!(updated_codex.contains("# User top comment preserved"));
    assert!(updated_codex.contains("model = \"o3\""));
    assert!(updated_codex.contains("[mcp_servers.other]"));
    assert!(updated_codex.contains("[mcp_servers.aer]"));
    assert!(home.join(".codex").join("config.toml.aer-backup").is_file());

    // Verify Claude preserved theme + existing server + existing hook, added aer MCP + Bash hook.
    let updated_claude: Value =
        serde_json::from_str(&fs::read_to_string(&claude_cfg).unwrap()).unwrap();
    assert_eq!(updated_claude["theme"], "dark");
    assert!(updated_claude["mcpServers"]["existing"].is_object());
    assert!(updated_claude["mcpServers"]["aer"].is_object());

    let updated_settings: Value =
        serde_json::from_str(&fs::read_to_string(&claude_settings).unwrap()).unwrap();
    assert_eq!(
        updated_settings["hooks"]["PreToolUse"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Verify OpenCode uses v2 schema `mcp.servers.aer` with `type: "local"` and `command: [...]`.
    let oc_cfg = home.join(".config").join("opencode").join("opencode.json");
    let oc_val: Value = serde_json::from_str(&fs::read_to_string(&oc_cfg).unwrap()).unwrap();
    assert_eq!(oc_val["mcp"]["servers"]["aer"]["type"], "local");
    assert!(oc_val["mcp"]["servers"]["aer"]["command"].is_array());

    // 3. Re-installing is idempotent (`already_configured`).
    let again = Command::new(aer_bin())
        .args([
            "integrate",
            "all",
            "--with-hook",
            "--home",
            home.to_str().unwrap(),
            "--project",
            project.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(again.status.success());
    let again_json: Value = serde_json::from_slice(&again.stdout).unwrap();
    for item in again_json["results"].as_array().unwrap() {
        assert_eq!(item["status"], "already_configured");
    }

    // 4. `integrations status` reports all 4 registered.
    let status = Command::new(aer_bin())
        .args([
            "integrations",
            "status",
            "--home",
            home.to_str().unwrap(),
            "--project",
            project.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(status.status.success());
    let status_json: Value = serde_json::from_slice(&status.stdout).unwrap();
    for client in status_json["clients"].as_array().unwrap() {
        assert_eq!(client["mcp_registered"], true);
    }

    // 5. Conflict detection & user-modification protection on Cursor config.
    let cursor_cfg = home.join(".cursor").join("mcp.json");
    fs::write(
        &cursor_cfg,
        r#"{ "mcpServers": { "aer": { "command": "/custom/user/tool", "args": ["custom"] } } }"#,
    )
    .unwrap();
    let conflict = Command::new(aer_bin())
        .args(["integrate", "cursor", "--home", home.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(2));

    let refuse_unint = Command::new(aer_bin())
        .args(["unintegrate", "cursor", "--home", home.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(refuse_unint.status.code(), Some(2));

    // `--force` overrides conflict cleanly.
    let force_unint = Command::new(aer_bin())
        .args([
            "unintegrate",
            "cursor",
            "--force",
            "--home",
            home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(force_unint.status.success());

    // 6. Clean `unintegrate all` removes ONLY AER entries and preserves user settings & comments.
    let remove = Command::new(aer_bin())
        .args([
            "unintegrate",
            "all",
            "--home",
            home.to_str().unwrap(),
            "--project",
            project.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        remove.status.success(),
        "{}",
        String::from_utf8_lossy(&remove.stderr)
    );

    let final_codex = fs::read_to_string(&codex_cfg).unwrap();
    assert!(final_codex.contains("# User top comment preserved"));
    assert!(final_codex.contains("[mcp_servers.other]"));
    assert!(!final_codex.contains("[mcp_servers.aer]"));

    let final_claude: Value =
        serde_json::from_str(&fs::read_to_string(&claude_cfg).unwrap()).unwrap();
    assert_eq!(final_claude["theme"], "dark");
    assert!(final_claude["mcpServers"]["existing"].is_object());
    assert!(final_claude["mcpServers"].get("aer").is_none());

    let final_settings: Value =
        serde_json::from_str(&fs::read_to_string(&claude_settings).unwrap()).unwrap();
    assert_eq!(
        final_settings["hooks"]["PreToolUse"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn claude_pretool_hook_cli_and_dev_profile_onboarding_preserve_authority() {
    let root = temp_dir("hook-profile");
    let cfg_path = setup_fixture_config(&root, &[&root]);

    // Eligible Bash invocation rewrites command WITHOUT setting permissionDecision=allow.
    let eligible_payload = json!({
        "tool_name": "Bash",
        "cwd": root.to_string_lossy(),
        "tool_input": {
            "command": "fixture args 'hello world'",
            "description": "run fixture"
        }
    });
    let mut hook = Command::new(aer_bin())
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "hook",
            "claude-pretool",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    hook.stdin
        .take()
        .unwrap()
        .write_all(eligible_payload.to_string().as_bytes())
        .unwrap();
    let out = hook.wait_with_output().unwrap();
    assert!(out.status.success());
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        parsed["hookSpecificOutput"]
            .get("permissionDecision")
            .is_none()
    );
    assert_eq!(
        parsed["hookSpecificOutput"]["updatedInput"]["description"],
        "run fixture"
    );
    let rewritten = parsed["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .unwrap();
    assert!(rewritten.contains("run"));
    assert!(rewritten.contains("-- fixture args 'hello world'"));

    // Shell pipe command passes through with empty stdout (never rewritten).
    let piped_payload = json!({
        "tool_name": "Bash",
        "cwd": root.to_string_lossy(),
        "tool_input": { "command": "fixture args hi | cat" }
    });
    let mut hook2 = Command::new(aer_bin())
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "hook",
            "claude-pretool",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    hook2
        .stdin
        .take()
        .unwrap()
        .write_all(piped_payload.to_string().as_bytes())
        .unwrap();
    let out2 = hook2.wait_with_output().unwrap();
    assert!(out2.status.success());
    assert!(out2.stdout.is_empty());

    // `aer discover` is strictly read-only on a fresh uninitialized config path.
    let fresh_cfg = root.join("fresh.toml");
    let disc = Command::new(aer_bin())
        .args([
            "--config",
            fresh_cfg.to_str().unwrap(),
            "discover",
            "--cwd",
            root.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(disc.status.success());
    assert!(!fresh_cfg.exists(), "discover must never write config.toml");

    // `aer profile apply` refuses without `--yes`.
    let init = Command::new(aer_bin())
        .args([
            "--config",
            fresh_cfg.to_str().unwrap(),
            "init",
            "--trusted-local",
        ])
        .output()
        .unwrap();
    assert!(init.status.success());
    let no_yes = Command::new(aer_bin())
        .args([
            "--config",
            fresh_cfg.to_str().unwrap(),
            "profile",
            "apply",
            "--cwd",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(no_yes.status.code(), Some(2));
    let loaded = OperatorConfig::load(&fresh_cfg).unwrap();
    assert!(loaded.programs.is_empty());

    let _ = fs::remove_dir_all(&root);
}
