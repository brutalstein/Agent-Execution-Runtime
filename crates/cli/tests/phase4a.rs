#![cfg(feature = "test-fixtures")]
//! Comprehensive Phase 4a regression, differential, cache-freshness,
//! context-efficiency, concurrency, and Antigravity integration tests.

use std::{
    fs,
    io::{BufRead, BufReader, Cursor, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

use aer_cli::{
    cache::{AdaptiveCache, CacheStatus},
    config::{ConfigSource, ResolvedConfigPath},
    integrations::{
        ClientKind, IntegrationOptions, IntegrationScope, inspect_integrations, integrate_client,
        unintegrate_client,
    },
    mcp::serve_streams,
    native_ops::{NativeExecOptions, NativeOp, WorkspaceGuard, execute_native_op},
    routing::{RouteDecision, build_routed_command, classify_shell_command},
    session::{SessionExecRequest, WarmSession},
};
use aer_runtime::CancellationToken;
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
    let dir = std::env::temp_dir().join(format!("aer-p4a-{label}-{}-{id}", std::process::id()));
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
    assert!(init.status.success());

    let mut args = vec![
        "--config".to_owned(),
        cfg.to_str().unwrap().to_owned(),
        "approve".to_owned(),
        "fixture".to_owned(),
        "--exe".to_owned(),
        fixture_bin().to_str().unwrap().to_owned(),
        "--cwd".to_owned(),
        dir.to_str().unwrap().to_owned(),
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
fn antigravity_integration_user_project_backup_preservation_and_claude_rollback() {
    let home = temp_dir("agy home 日本語");
    let project = temp_dir("agy project");
    let fake_exe = home
        .join("bin with space")
        .join(if cfg!(windows) { "aer.exe" } else { "aer" });
    fs::create_dir_all(fake_exe.parent().unwrap()).unwrap();
    fs::write(&fake_exe, b"stub").unwrap();

    // Seed existing Antigravity MCP config with another server that MUST survive intact.
    let agy_cfg = home.join(".gemini").join("config").join("mcp_config.json");
    fs::create_dir_all(agy_cfg.parent().unwrap()).unwrap();
    let original_json = "{\n  \"mcpServers\": {\n    \"codaris\": {\n      \"command\": \"codaris\",\n      \"args\": [\"mcp\"]\n    }\n  }\n}\n";
    fs::write(&agy_cfg, original_json).unwrap();

    let mut opts = IntegrationOptions {
        scope: IntegrationScope::User,
        dry_run: true,
        force: false,
        with_hook: false,
        with_rules: false,
        home_override: Some(home.clone()),
        project_dir: Some(project.clone()),
        aer_exe_override: Some(fake_exe.clone()),
        aer_config_override: None,
    };

    // Dry-run does not modify disk.
    let dry = integrate_client(ClientKind::Antigravity, &opts).unwrap();
    assert_eq!(
        dry.status,
        aer_cli::integrations::ActionStatus::WouldInstall
    );
    assert_eq!(fs::read_to_string(&agy_cfg).unwrap(), original_json);

    // Real install adds `aer`, preserves `codaris`, and writes original `.aer-backup`.
    opts.dry_run = false;
    let inst = integrate_client(ClientKind::Antigravity, &opts).unwrap();
    assert_eq!(inst.status, aer_cli::integrations::ActionStatus::Installed);
    let parsed: Value = serde_json::from_str(&fs::read_to_string(&agy_cfg).unwrap()).unwrap();
    assert_eq!(parsed["mcpServers"]["codaris"]["command"], "codaris");
    assert_eq!(
        parsed["mcpServers"]["aer"]["command"],
        fake_exe.to_string_lossy().as_ref()
    );
    assert_eq!(parsed["mcpServers"]["aer"]["args"], json!(["mcp"]));

    // Idempotent second install.
    let again = integrate_client(ClientKind::Antigravity, &opts).unwrap();
    assert_eq!(
        again.status,
        aer_cli::integrations::ActionStatus::AlreadyConfigured
    );

    // Force-overwrite with a new exe path MUST preserve original pre-AER `.aer-backup`!
    let backup_primary = agy_cfg.parent().unwrap().join("mcp_config.json.aer-backup");
    assert_eq!(fs::read_to_string(&backup_primary).unwrap(), original_json);
    opts.force = true;
    opts.aer_exe_override =
        Some(
            home.join("alt-bin")
                .join(if cfg!(windows) { "aer.exe" } else { "aer" }),
        );
    let _ = integrate_client(ClientKind::Antigravity, &opts).unwrap();
    assert_eq!(
        fs::read_to_string(&backup_primary).unwrap(),
        original_json,
        "original pre-AER backup must never be clobbered"
    );

    // Project scope installs to `.agents/mcp_config.json`.
    let proj_opts = IntegrationOptions {
        scope: IntegrationScope::Project,
        dry_run: false,
        force: false,
        with_hook: false,
        with_rules: false,
        home_override: Some(home.clone()),
        project_dir: Some(project.clone()),
        aer_exe_override: Some(fake_exe.clone()),
        aer_config_override: None,
    };
    let proj_res = integrate_client(ClientKind::Antigravity, &proj_opts).unwrap();
    assert_eq!(
        proj_res.status,
        aer_cli::integrations::ActionStatus::Installed
    );
    assert!(project.join(".agents").join("mcp_config.json").is_file());

    // Unintegrate removes ONLY `aer` and keeps `codaris`.
    opts.force = false;
    let uninst = unintegrate_client(ClientKind::Antigravity, &opts).unwrap();
    assert_eq!(uninst.status, aer_cli::integrations::ActionStatus::Removed);
    let after: Value = serde_json::from_str(&fs::read_to_string(&agy_cfg).unwrap()).unwrap();
    assert!(after["mcpServers"].get("aer").is_none());
    assert_eq!(after["mcpServers"]["codaris"]["command"], "codaris");

    // Multi-file rollback: malformed ~/.claude/settings.json must prevent ~/.claude.json mutation.
    let claude_settings = home.join(".claude").join("settings.json");
    fs::create_dir_all(claude_settings.parent().unwrap()).unwrap();
    fs::write(&claude_settings, "{not valid json").unwrap();
    let claude_opts = IntegrationOptions {
        scope: IntegrationScope::User,
        dry_run: false,
        force: false,
        with_hook: true,
        with_rules: false,
        home_override: Some(home.clone()),
        project_dir: Some(project.clone()),
        aer_exe_override: Some(fake_exe),
        aer_config_override: None,
    };
    assert!(integrate_client(ClientKind::Claude, &claude_opts).is_err());
    assert!(
        !home.join(".claude.json").exists(),
        "~/.claude.json must not be left modified when settings.json validation fails"
    );

    // Doctor/status includes Antigravity.
    let reports = inspect_integrations(&opts, false).unwrap();
    assert!(reports.iter().any(|r| r.client == ClientKind::Antigravity));

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&project);
}

#[test]
fn warm_session_detects_same_length_config_rewrite_and_reuses_backend_on_sub_cwd() {
    let root = temp_dir("warm-p4a");
    let sub = root.join("sub_dir");
    fs::create_dir_all(&sub).unwrap();
    let cfg_path = setup_fixture_config(&root, &[&root]);

    let session = WarmSession::from_config_path(cfg_path.clone(), 4);
    let token = CancellationToken::default();

    // Subdirectory cwd override MUST hit the warm backend in O(1)!
    let r_sub = session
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
    assert!(
        r_sub.warm_backend_hit,
        "authorized subdirectory cwd should stay warm"
    );
    assert_eq!(session.reload_count(), 1);

    // Rewrite config.toml with identical byte length (flipping a single char in timeout_ms)
    // and verify SHA-256 content fingerprinting forces a reload!
    let raw = fs::read_to_string(&cfg_path).unwrap();
    let updated = raw.replacen("30000", "30001", 1);
    assert_eq!(raw.len(), updated.len());
    fs::write(&cfg_path, updated).unwrap();

    let cfg = session.current_config().unwrap();
    assert_eq!(cfg.defaults.timeout_ms, 30001);
    assert_eq!(session.reload_count(), 2);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn routing_rejects_shell_builtins_and_normalizes_paths() {
    let root = temp_dir("route-p4a");
    let mut cfg = aer_cli::config::OperatorConfig::trusted_local();
    cfg.programs.insert(
        "cd".into(),
        aer_cli::config::ApprovedProgramConfig {
            executable: fixture_bin(),
            cwd: root.clone(),
            allowed_cwds: vec![root.clone()],
            env: Default::default(),
        },
    );
    assert_eq!(
        classify_shell_command("cd /tmp", &cfg, None),
        RouteDecision::Passthrough {
            reason: "shell_builtin"
        }
    );

    let routed = build_routed_command(
        Path::new(r"\\?\C:\Tools\aer.exe"),
        None,
        Some(Path::new(r"\\?\C:\Work\repo")),
        "git",
        &["status".into()],
    );
    assert!(
        routed.contains("run") && routed.contains("-- git status"),
        "expected routed command to invoke aer run -- git status: {routed}"
    );
    #[cfg(windows)]
    {
        assert!(
            !routed.contains(r"\\?\"),
            "verbatim prefix leaked: {routed}"
        );
        assert!(
            routed.contains("C:/Tools/aer.exe"),
            "expected normalized path: {routed}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn mcp_eliminates_output_duplication_supports_native_ops_digest_query_and_fair_parallel_batch() {
    let root = temp_dir("mcp-p4a");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub fn needle_alpha() {}\npub fn needle_beta() {}\n",
    )
    .unwrap();
    let cfg_path = setup_fixture_config(&root, &[&root]);

    let mut child = Command::new(aer_bin())
        .env("AER_CACHE_CONSISTENCY", "watcher_assisted")
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "mcp",
            "--max-concurrency",
            "2",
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
    let mut recv = || -> (String, Value) {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "unexpected EOF");
        let parsed: Value = serde_json::from_str(&line).unwrap();
        (line, parsed)
    };

    // Initialize with 2025-11-25.
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "p4a-test", "version": "0.1.0" }
            }
        }),
    );
    let _ = recv();
    send_val(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );

    // 1. Verify zero output duplication: 16 KiB stdout should NOT appear twice on the wire.
    let big_payload = "A".repeat(4000);
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "aer_execute",
                "arguments": {
                    "program": "fixture",
                    "args": ["echo-utf8", big_payload]
                }
            }
        }),
    );
    let (raw_line, exec_res) = recv();
    let content_text = exec_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        content_text.len() < 200,
        "content[0].text must be concise summary, not duplicated JSON (len={})",
        content_text.len()
    );
    assert!(
        raw_line.len() < 6000,
        "wire frame must not double 4 KiB output (got {} bytes)",
        raw_line.len()
    );

    // 2. Native op via MCP (cold miss then warm hit).
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "aer_native",
                "arguments": {
                    "op": "search_text",
                    "path": "src",
                    "patterns": ["needle_alpha", "needle_beta"],
                    "fixed_strings": true,
                    "count_only": true
                }
            }
        }),
    );
    let (_, n1) = recv();
    assert_eq!(n1["result"]["isError"], false);
    assert_eq!(
        n1["result"]["structuredContent"]["data"]["total_matching_lines"],
        2
    );
    assert_eq!(
        n1["result"]["structuredContent"]["decision"]["cache_status"],
        "miss"
    );

    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "aer_native",
                "arguments": {
                    "op": "search_text",
                    "path": "src",
                    "patterns": ["needle_alpha", "needle_beta"],
                    "fixed_strings": true,
                    "count_only": true
                }
            }
        }),
    );
    let (_, n2) = recv();
    assert_eq!(
        n2["result"]["structuredContent"]["decision"]["cache_status"],
        "hit"
    );

    // 3. Digest mode + retained output query_output.
    let mut verbose_lines = String::new();
    for i in 0..80 {
        verbose_lines.push_str(&format!("info line {i} repeating payload text here\n"));
    }
    verbose_lines.push_str("ERROR: critical assertion failed at line 81\n");
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "aer_execute",
                "arguments": {
                    "program": "fixture",
                    "args": ["echo-utf8", verbose_lines],
                    "output_mode": "digest"
                }
            }
        }),
    );
    let (_, dig) = recv();
    let dig_out = &dig["result"]["structuredContent"]["output"];
    assert_eq!(dig_out["mode"], "digest");
    assert_eq!(dig_out["is_lossy"], true);
    assert!(dig_out["saved_bytes"].as_u64().unwrap() > 500);
    assert!(
        dig_out["text"]
            .as_str()
            .unwrap()
            .contains("ERROR: critical assertion failed")
    );
    let out_ref = dig_out["output_ref"].as_str().unwrap().to_owned();

    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "aer_native",
                "arguments": {
                    "op": "query_output",
                    "output_ref": out_ref,
                    "start_line": 1,
                    "end_line": 3
                }
            }
        }),
    );
    let (_, q) = recv();
    assert_eq!(q["result"]["isError"], false);
    assert!(
        q["result"]["structuredContent"]["text"]
            .as_str()
            .unwrap()
            .contains("info line 0")
    );

    // 4. Fair bounded parallel batch: 6 parallel commands on a max_concurrency=2 server ALL succeed!
    let cmds: Vec<Value> = (0..6)
        .map(|i| json!({ "program": "fixture", "args": ["echo-utf8", format!("item-{i}")] }))
        .collect();
    send_val(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "aer_execute_batch",
                "arguments": {
                    "mode": "parallel",
                    "commands": cmds
                }
            }
        }),
    );
    let (_, batch_res) = recv();
    assert_eq!(batch_res["result"]["isError"], false);
    let items = batch_res["result"]["structuredContent"]["results"]
        .as_array()
        .unwrap();
    assert_eq!(items.len(), 6);
    for (idx, item) in items.iter().enumerate() {
        assert_eq!(item["index"], idx);
        assert_eq!(item["ok"], true);
        assert!(
            item["output"]["stdout"]["data"]
                .as_str()
                .unwrap()
                .contains(&format!("item-{idx}"))
        );
    }

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn randomized_filesystem_mutations_never_produce_stale_cache_results() {
    let root = temp_dir("rand-cache");
    let canon_root = fs::canonicalize(&root).unwrap();
    fs::create_dir_all(canon_root.join("pkg")).unwrap();

    let guard = WorkspaceGuard::new(vec![canon_root.clone()]).unwrap();
    let cache = AdaptiveCache::new(8 * 1024 * 1024);
    let token = CancellationToken::default();

    // Deterministic PRNG (xorshift64) for reproducible randomized mutation testing.
    let mut rng: u64 = 0x5EED_CAFE_BABE_1234;
    let mut next_u64 = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    for step in 0..25 {
        let idx = (next_u64() % 6) as usize;
        let path = canon_root.join("pkg").join(format!("f{idx}.txt"));
        match next_u64() % 3 {
            0 | 1 => {
                let tag = format!("token_{step}_{}", next_u64() % 997);
                fs::write(&path, format!("line1 {tag}\nline2 common_needle\n")).unwrap();
            }
            _ => {
                let _ = fs::remove_file(&path);
            }
        }
        // Allow OS watcher callback a brief beat for directory-wide ops;
        // single-file ops re-stat synchronously with zero delay.
        thread::sleep(Duration::from_millis(25));

        // 1. Compare cached vs fresh `find_files`.
        let find_op = NativeOp::FindFiles {
            path: Some("pkg".into()),
            cwd: None,
            pattern: None,
            extensions: vec!["txt".into()],
            include_hidden: false,
            respect_gitignore: true,
            max_depth: None,
            max_results: 100,
            file_type: Some("file".into()),
        };
        let cached = execute_native_op(
            &find_op,
            &guard,
            Some(&cache),
            &NativeExecOptions::default(),
            &token,
        )
        .unwrap();
        let fresh = execute_native_op(
            &find_op,
            &guard,
            Some(&cache),
            &NativeExecOptions {
                fresh: true,
                ..Default::default()
            },
            &token,
        )
        .unwrap();
        assert_eq!(
            cached.data["files"], fresh.data["files"],
            "stale find_files at step {step}"
        );

        // 2. Compare cached vs fresh `search_text`.
        let search_op = NativeOp::SearchText {
            path: Some("pkg".into()),
            cwd: None,
            pattern: Some("common_needle".into()),
            patterns: vec![],
            fixed_strings: true,
            case_insensitive: false,
            respect_gitignore: true,
            include_hidden: false,
            count_only: true,
            files_only: false,
            max_matches: 100,
            extensions: vec![],
            context_lines: 0,
        };
        let sc = execute_native_op(
            &search_op,
            &guard,
            Some(&cache),
            &NativeExecOptions::default(),
            &token,
        )
        .unwrap();
        let sf = execute_native_op(
            &search_op,
            &guard,
            Some(&cache),
            &NativeExecOptions {
                fresh: true,
                ..Default::default()
            },
            &token,
        )
        .unwrap();
        assert_eq!(
            sc.data["total_matching_lines"], sf.data["total_matching_lines"],
            "stale search_text at step {step}"
        );

        // 3. Compare cached vs fresh `read_file` on mutated file immediately (zero sleep!).
        if path.is_file() {
            let rel = format!("pkg/f{idx}.txt");
            let read_op = NativeOp::ReadFile {
                path: rel,
                cwd: None,
                start_line: None,
                end_line: None,
                line_numbers: false,
            };
            let rc1 = execute_native_op(
                &read_op,
                &guard,
                Some(&cache),
                &NativeExecOptions::default(),
                &token,
            )
            .unwrap();
            let rf = execute_native_op(
                &read_op,
                &guard,
                Some(&cache),
                &NativeExecOptions {
                    fresh: true,
                    ..Default::default()
                },
                &token,
            )
            .unwrap();
            assert_eq!(
                rc1.data["content"], rf.data["content"],
                "stale read_file at step {step}"
            );

            // Immediate second read with no mutation must be a cache hit.
            let rc2 = execute_native_op(
                &read_op,
                &guard,
                Some(&cache),
                &NativeExecOptions::default(),
                &token,
            )
            .unwrap();
            assert_eq!(rc2.decision.cache_status, CacheStatus::Hit);
        }
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn mcp_shutdown_unblocks_promptly_on_cancellation() {
    let root = temp_dir("mcp-shutdown");
    let cfg_path = setup_fixture_config(&root, &[&root]);
    let resolved = ResolvedConfigPath {
        path: cfg_path,
        source: ConfigSource::CliFlag,
    };

    let shutdown = CancellationToken::default();
    let trigger = shutdown.clone();

    // Blocking reader that never yields EOF until dropped.
    struct BlockingReader;
    impl std::io::Read for BlockingReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            thread::sleep(Duration::from_secs(5));
            Ok(0)
        }
    }
    impl std::io::BufRead for BlockingReader {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            thread::sleep(Duration::from_secs(5));
            Ok(&[])
        }
        fn consume(&mut self, _amt: usize) {}
    }

    let started = Instant::now();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(60));
        trigger.cancel();
    });
    let out = Cursor::new(Vec::<u8>::new());
    serve_streams(BlockingReader, out, resolved, 2, &shutdown).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "MCP server took too long to exit after shutdown cancellation: {:?}",
        started.elapsed()
    );

    let _ = fs::remove_dir_all(&root);
}
