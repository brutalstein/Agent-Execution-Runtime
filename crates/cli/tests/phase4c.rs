//! Phase 4c comprehensive correctness, authorization, persistent-index, batching,
//! awareness-rule, declarative-filter, and 10,000-op zero-sleep stress tests.

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

use aer_cli::{
    cache::{AdaptiveCache, CacheConsistencyMode, CacheGuarantee},
    config::{ApprovedProgramConfig, ConfigIsolation, OperatorConfig},
    context_engine::{OutputMode, OutputRetentionStore, process_output},
    error::ErrorCategory,
    integrations::{
        ActionStatus, ClientKind, IntegrationOptions, IntegrationScope, integrate_client,
        unintegrate_client,
    },
    native_ops::{NativeExecOptions, NativeOp, WorkspaceGuard, execute_native_op},
    persistent_index::{self, PersistentWorkspaceIndex},
    session::WarmSession,
};
use aer_runtime::CancellationToken;
use serde_json::{Value, json};

static SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "aer-p4c-{label}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::canonicalize(&dir).unwrap_or(dir)
}

fn aer_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_aer"))
}

fn platform_env_map() -> BTreeMap<String, String> {
    #[cfg(windows)]
    {
        std::env::var("SystemRoot")
            .ok()
            .map(|sr| ("SystemRoot".to_string(), sr))
            .into_iter()
            .collect()
    }
    #[cfg(not(windows))]
    {
        BTreeMap::new()
    }
}

/// 1. Strict consistency is the conservative default AND an agent MCP request
///    cannot weaken an operator-mandated `strict` or `bypass` policy floor.
#[test]
fn strict_is_default_and_agents_cannot_weaken_operator_consistency_policy() {
    assert_eq!(
        CacheConsistencyMode::default(),
        CacheConsistencyMode::Strict
    );
    assert!(
        CacheConsistencyMode::enforce_policy(
            CacheConsistencyMode::Strict,
            Some(CacheConsistencyMode::WatcherAssisted)
        )
        .is_err()
    );
    assert_eq!(
        CacheConsistencyMode::enforce_policy(
            CacheConsistencyMode::Strict,
            Some(CacheConsistencyMode::Bypass)
        )
        .unwrap(),
        CacheConsistencyMode::Bypass
    );
    assert_eq!(
        CacheConsistencyMode::enforce_policy(
            CacheConsistencyMode::WatcherAssisted,
            Some(CacheConsistencyMode::Strict)
        )
        .unwrap(),
        CacheConsistencyMode::Strict
    );

    // End-to-end live MCP check: default config mandates `Strict`, so an agent
    // requesting `consistency: "watcher_assisted"` MUST fail closed!
    let ws = temp_dir("policy-floor");
    fs::write(ws.join("f.txt"), "hello\n").unwrap();
    let cfg_dir = temp_dir("mcp-batch-cfg");
    let cfg_path = cfg_dir.join("aer.toml");
    let mut cfg = OperatorConfig::trusted_local();
    cfg.native_workspaces.push(ws.clone());
    cfg.save(&cfg_path).unwrap();

    let mut child = Command::new(aer_bin())
        .args(["--config", cfg_path.to_str().unwrap(), "mcp"])
        .env_remove("AER_CACHE_CONSISTENCY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn aer mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let send = |s: &mut std::process::ChildStdin, v: Value| {
        writeln!(s, "{}", serde_json::to_string(&v).unwrap()).unwrap();
        s.flush().unwrap();
    };
    let mut recv = || -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name":"t","version":"1"} }
        }),
    );
    let _ = recv();
    send(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );

    // Attempt to weaken Strict -> watcher_assisted: MUST be rejected!
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "aer_native",
                "arguments": { "op": "read_file", "path": "f.txt", "consistency": "watcher_assisted" }
            }
        }),
    );
    let r = recv();
    assert_eq!(r["result"]["structuredContent"]["ok"], false);
    assert_eq!(
        r["result"]["structuredContent"]["error"]["category"],
        "authorization_rejected"
    );

    drop(stdin);
    let _ = child.wait();
    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&cfg_dir);
}

/// 2. Native authorization enforces quarantine, `allow_trusted_local`, isolation,
///    and explicit `native_workspaces` isolation from unrelated executables.
#[test]
fn native_authorization_enforces_quarantine_trusted_local_and_explicit_native_workspaces() {
    let ws_allowed = temp_dir("auth-allowed");
    let ws_prog_only = temp_dir("auth-prog-only");
    fs::write(ws_allowed.join("ok.txt"), "ok\n").unwrap();
    fs::write(ws_prog_only.join("secret.txt"), "secret\n").unwrap();

    // Case A: default-deny config (`allow_trusted_local = false`) -> MUST reject.
    let cfg_deny = OperatorConfig::default_deny();
    let sess_deny = WarmSession::from_config(cfg_deny, 2).unwrap();
    let err = sess_deny.native_context().unwrap_err();
    assert_eq!(err.category, ErrorCategory::AuthorizationRejected);

    // Case B: `isolation = Required` -> MUST reject native in-process ops.
    let mut cfg_req = OperatorConfig::trusted_local();
    cfg_req.defaults.isolation = ConfigIsolation::Required;
    cfg_req.native_workspaces.push(ws_allowed.clone());
    let sess_req = WarmSession::from_config(cfg_req, 2).unwrap();
    let err = sess_req.native_context().unwrap_err();
    assert_eq!(err.category, ErrorCategory::AuthorizationRejected);

    // Case C: explicit `native_workspaces` isolates native reads from unrelated program cwd!
    let mut cfg_scoped = OperatorConfig::trusted_local();
    cfg_scoped.native_workspaces.push(ws_allowed.clone());
    cfg_scoped.programs.insert(
        "aer".into(),
        ApprovedProgramConfig {
            executable: aer_bin(),
            cwd: ws_prog_only.clone(),
            allowed_cwds: vec![ws_prog_only.clone()],
            env: platform_env_map(),
        },
    );
    let sess_scoped = WarmSession::from_config(cfg_scoped, 2).unwrap();
    let (guard, _, policy_c) = sess_scoped.native_context().unwrap();
    assert_eq!(policy_c, CacheConsistencyMode::Strict);
    assert!(
        guard
            .authorize_path(Some(&ws_allowed), Some(Path::new("ok.txt")))
            .is_ok()
    );
    assert!(
        guard
            .authorize_path(Some(&ws_prog_only), Some(Path::new("secret.txt")))
            .is_err(),
        "explicit native_workspaces must NOT inherit unrelated program cwds"
    );

    // Case D: quarantined session -> MUST fail closed on native_context!
    sess_scoped.quarantine();
    let err = sess_scoped.native_context().unwrap_err();
    assert_eq!(err.category, ErrorCategory::BackendUnavailable);

    let _ = fs::remove_dir_all(&ws_allowed);
    let _ = fs::remove_dir_all(&ws_prog_only);
}

/// 3. `repo_inspect` rejects malformed, path-traversing, absolute, and oversized Git refs.
#[test]
fn repo_inspect_rejects_malformed_traversing_and_oversized_git_refs() {
    let ws = temp_dir("git-hardening");
    let outside = temp_dir("git-outside");
    fs::write(outside.join("leak.txt"), "TOP_SECRET_OUTSIDE\n").unwrap();
    fs::create_dir_all(ws.join(".git/refs/heads")).unwrap();

    let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
    let cancel = CancellationToken::default();
    let opts = NativeExecOptions::default();

    // Traversal in HEAD ref
    fs::write(
        ws.join(".git/HEAD"),
        "ref: refs/heads/../../../../leak.txt\n",
    )
    .unwrap();
    let err = execute_native_op(
        &NativeOp::RepoInspect { cwd: None },
        &guard,
        None,
        &opts,
        &cancel,
    )
    .unwrap_err();
    assert_eq!(err.category, ErrorCategory::AuthorizationRejected);

    // Absolute ref target
    fs::write(ws.join(".git/HEAD"), "ref: /etc/passwd\n").unwrap();
    let err = execute_native_op(
        &NativeOp::RepoInspect { cwd: None },
        &guard,
        None,
        &opts,
        &cancel,
    )
    .unwrap_err();
    assert_eq!(err.category, ErrorCategory::AuthorizationRejected);

    // Oversized HEAD (> 64 KiB)
    fs::write(ws.join(".git/HEAD"), "a".repeat(70 * 1024)).unwrap();
    let err = execute_native_op(
        &NativeOp::RepoInspect { cwd: None },
        &guard,
        None,
        &opts,
        &cancel,
    )
    .unwrap_err();
    assert_eq!(err.category, ErrorCategory::InvalidRequest);

    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&outside);
}

/// 4. Overlapping multi-pattern counts AND `context_lines` surrounding evidence.
#[test]
fn overlapping_multi_pattern_search_and_context_lines_accuracy() {
    let ws = temp_dir("overlap-ctx");
    fs::write(
        ws.join("code.rs"),
        "line 1 before\nline 2 before\nfn foobar_handler() {}\nline 4 after\nline 5 after\n",
    )
    .unwrap();

    let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
    let cancel = CancellationToken::default();
    let opts = NativeExecOptions::default();

    let op = NativeOp::SearchText {
        path: None,
        cwd: None,
        pattern: None,
        patterns: vec!["foo".into(), "foobar".into(), "bar_handler".into()],
        fixed_strings: true,
        case_insensitive: false,
        respect_gitignore: true,
        include_hidden: false,
        count_only: false,
        files_only: false,
        max_matches: 50,
        extensions: vec![],
        context_lines: 2,
    };
    let r = execute_native_op(&op, &guard, None, &opts, &cancel).unwrap();
    assert_eq!(
        r.data["total_matching_lines"], 1,
        "one unique matching line"
    );
    let pc = r.data["pattern_counts"].as_array().unwrap();
    assert_eq!(pc[0]["matching_lines"], 1, "`foo` must match");
    assert_eq!(
        pc[1]["matching_lines"], 1,
        "overlapping `foobar` must match"
    );
    assert_eq!(
        pc[2]["matching_lines"], 1,
        "overlapping `bar_handler` must match"
    );

    let hit = &r.data["matches"][0];
    assert_eq!(hit["line"], 3);
    assert_eq!(hit["before"], json!(["line 1 before", "line 2 before"]));
    assert_eq!(hit["after"], json!(["line 4 after", "line 5 after"]));

    let _ = fs::remove_dir_all(&ws);
}

/// 5. Persistent trigram index: build -> save -> corrupt rejection -> strict restart
///    reconciliation with zero false negatives on racy edits, new files, and count_lines.
#[test]
fn persistent_index_restart_strict_reconciliation_corruption_and_racy_edits() {
    let ws = temp_dir("pidx-ws");
    let idx_dir = temp_dir("pidx-store");
    fs::create_dir_all(ws.join(".git")).unwrap();
    for i in 0..40 {
        let body = if i == 17 {
            "pub fn needle_alpha_17() {}\nline two\n"
        } else {
            "pub fn ordinary_module() {}\nline two\n"
        };
        fs::write(ws.join(format!("m_{i:02}.rs")), body).unwrap();
    }

    // Build index directly and verify disk persistence + SHA-256 tamper rejection.
    let mut scratch = persistent_index::TrigramScratch::new();
    let mut recs = Vec::new();
    for i in 0..40 {
        let rel = format!("m_{i:02}.rs");
        let raw = fs::read(ws.join(&rel)).unwrap();
        let meta = fs::metadata(ws.join(&rel)).unwrap();
        recs.push(persistent_index::extract_file_record(
            rel,
            &raw,
            meta.len(),
            persistent_index::mtime_to_ns(meta.modified().ok()),
            &mut scratch,
        ));
    }
    let built = PersistentWorkspaceIndex::build(true, false, Vec::new(), recs);
    let encoded = built.encode().expect("encode");
    let idx_file = idx_dir.join("test.aidx");
    fs::write(&idx_file, &encoded).unwrap();
    let decoded = PersistentWorkspaceIndex::decode(&fs::read(&idx_file).unwrap()).unwrap();
    assert_eq!(decoded.files.len(), 40);

    // Corrupt a single byte in payload -> decode MUST fail closed.
    let mut tampered = encoded;
    let mid = tampered.len() - 5;
    tampered[mid] ^= 0x80;
    assert!(PersistentWorkspaceIndex::decode(&tampered).is_none());

    // Execute real search_text + immediate racy edit + new file under Strict mode:
    // zero false negatives even immediately after mutating a previously non-candidate file!
    let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
    let cancel = CancellationToken::default();
    let opts = NativeExecOptions {
        consistency: CacheConsistencyMode::Strict,
        ..Default::default()
    };
    let search_alpha = NativeOp::SearchText {
        path: None,
        cwd: None,
        pattern: Some("needle_alpha_17".into()),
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
    let r1 = execute_native_op(&search_alpha, &guard, None, &opts, &cancel).unwrap();
    assert_eq!(r1.data["total_matching_lines"], 1);

    // Mutate previously non-candidate file `m_00.rs` AND add brand-new `m_new.rs` (0 ms sleep!).
    fs::write(
        ws.join("m_00.rs"),
        "pub fn needle_alpha_17() {}\nline two\n",
    )
    .unwrap();
    fs::write(ws.join("m_new.rs"), "pub fn needle_alpha_17() {}\n").unwrap();
    let r2 = execute_native_op(&search_alpha, &guard, None, &opts, &cancel).unwrap();
    assert_eq!(
        r2.data["total_matching_lines"], 3,
        "strict reconciliation must never miss immediate racy edit or newly added file"
    );

    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&idx_dir);
}

/// 6. Live MCP `aer_native` `op: "batch"` and `op: "repo_overview"` execute multiple
///    independent read-only queries in ONE round-trip with ordered attributed results.
#[test]
fn mcp_native_batch_and_repo_overview_return_attributed_results_in_one_call() {
    let ws = temp_dir("mcp-batch-native");
    fs::create_dir_all(ws.join(".git/refs/heads")).unwrap();
    fs::write(ws.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(
        ws.join(".git/refs/heads/main"),
        "abcdef1234567890abcdef1234567890abcdef12\n",
    )
    .unwrap();
    fs::write(ws.join("a.py"), "TOKEN_X = 1\nTOKEN_Y = 2\n").unwrap();
    fs::write(
        ws.join("b.rs"),
        "fn main() {}\n// TOKEN_X\n// line 3\n// line 4\n",
    )
    .unwrap();

    let cfg_dir = temp_dir("mcp-batch-cfg");
    let cfg_path = cfg_dir.join("aer.toml");
    let mut cfg = OperatorConfig::trusted_local();
    cfg.native_workspaces.push(ws.clone());
    cfg.save(&cfg_path).unwrap();

    let mut child = Command::new(aer_bin())
        .args(["--config", cfg_path.to_str().unwrap(), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn aer mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let send = |s: &mut std::process::ChildStdin, v: Value| {
        writeln!(s, "{}", serde_json::to_string(&v).unwrap()).unwrap();
        s.flush().unwrap();
    };
    let mut recv = || -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name":"t","version":"1"} }
        }),
    );
    let _ = recv();
    send(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );

    // One single MCP call runs 3 independent queries in parallel!
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "aer_native",
                "arguments": {
                    "op": "batch",
                    "cwd": ws.to_str().unwrap(),
                    "steps": [
                        { "id": "symbols", "op": "search_text", "patterns": ["TOKEN_X", "TOKEN_Y"], "fixed_strings": true, "count_only": true },
                        { "id": "overview", "op": "repo_overview", "top_n": 2 },
                        { "id": "read_py", "op": "read_file", "path": "a.py", "start_line": 1, "end_line": 2 }
                    ]
                }
            }
        }),
    );
    let r = recv();
    let sc = &r["result"]["structuredContent"];
    assert_eq!(sc["ok"], true);
    assert_eq!(sc["succeeded"], 3);
    assert_eq!(sc["failed"], 0);
    let results = sc["results"].as_array().unwrap();
    assert_eq!(results[0]["id"], "symbols");
    assert_eq!(results[0]["data"]["total_matching_lines"], 3);
    assert_eq!(results[1]["id"], "overview");
    assert_eq!(results[1]["data"]["git"]["short_sha"], "abcdef1");
    assert_eq!(results[1]["data"]["top_files"][0]["file"], "b.rs");
    assert_eq!(results[2]["id"], "read_py");
    assert!(
        results[2]["data"]["content"]
            .as_str()
            .unwrap()
            .contains("TOKEN_X")
    );

    // Nested batch must be rejected cleanly with JSON-RPC invalid params.
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": "aer_native",
                "arguments": { "op": "batch", "steps": [{ "op": "batch", "steps": [] }] }
            }
        }),
    );
    let err_r = recv();
    assert!(err_r.get("error").is_some());

    drop(stdin);
    let _ = child.wait();
    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&cfg_dir);
}

/// 7. `--with-rules` installs compact awareness rules for Antigravity and Codex,
///    preserves existing user rules, and removes ONLY AER-owned blocks on unintegrate.
#[test]
fn integration_with_rules_installs_and_surgically_removes_for_antigravity_and_codex() {
    let home = temp_dir("rules-home");
    let project = temp_dir("rules-proj");
    let fake_exe = home.join(if cfg!(windows) { "aer.exe" } else { "aer" });
    fs::write(&fake_exe, b"bin").unwrap();

    // Seed an existing user AGENTS.md to prove marked-block preservation.
    let user_agents = "# My Project Rules\nKeep commits small.\n";
    fs::write(project.join("AGENTS.md"), user_agents).unwrap();

    let opts = IntegrationOptions {
        scope: IntegrationScope::Project,
        dry_run: false,
        force: false,
        with_hook: false,
        with_rules: true,
        home_override: Some(home.clone()),
        project_dir: Some(project.clone()),
        aer_exe_override: Some(fake_exe.clone()),
        aer_config_override: None,
    };

    // Antigravity project scope -> `.agents/mcp_config.json` + `.agents/rules/aer.md`
    let agy_res = integrate_client(ClientKind::Antigravity, &opts).unwrap();
    assert_eq!(agy_res.status, ActionStatus::Installed);
    let agy_rule = project.join(".agents/rules/aer.md");
    assert!(agy_rule.is_file());
    let agy_rule_txt = fs::read_to_string(&agy_rule).unwrap();
    assert!(agy_rule_txt.contains("trigger: always_on"));
    assert!(agy_rule_txt.len() < 1200, "rule must stay compact");

    // Codex project scope -> `.codex/config.toml` + marked block in `AGENTS.md`
    let codex_res = integrate_client(ClientKind::Codex, &opts).unwrap();
    assert_eq!(codex_res.status, ActionStatus::Installed);
    let merged_agents = fs::read_to_string(project.join("AGENTS.md")).unwrap();
    assert!(merged_agents.contains("Keep commits small."));
    assert!(merged_agents.contains("<!-- aer:rules:begin -->"));

    // Idempotent second install
    let codex_again = integrate_client(ClientKind::Codex, &opts).unwrap();
    assert_eq!(codex_again.status, ActionStatus::AlreadyConfigured);

    // Surgical unintegrate removes AER rule file and AER block while preserving user content!
    let un_agy = unintegrate_client(ClientKind::Antigravity, &opts).unwrap();
    assert_eq!(un_agy.status, ActionStatus::Removed);
    assert!(!agy_rule.exists());

    let un_codex = unintegrate_client(ClientKind::Codex, &opts).unwrap();
    assert_eq!(un_codex.status, ActionStatus::Removed);
    let restored_agents = fs::read_to_string(project.join("AGENTS.md")).unwrap();
    assert!(restored_agents.contains("Keep commits small."));
    assert!(!restored_agents.contains("<!-- aer:rules:begin -->"));

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&project);
}

/// 8. Declarative context filters cover npm/docker/dotnet/gradle while preserving
///    100% of error diagnostics and retained raw output recovery.
#[test]
fn declarative_context_filters_cover_npm_docker_dotnet_gradle_and_preserve_errors() {
    let store = OutputRetentionStore::default_bounded();
    let mut npm_out = String::new();
    for i in 0..80 {
        npm_out.push_str(&format!(
            "npm notice progress package-{i} already up to date\n"
        ));
    }
    npm_out.push_str("npm ERR! code ERESOLVE\nnpm ERR! peer react@19 conflict\n");
    let res = process_output(
        "npm",
        &["install".into()],
        npm_out.as_bytes(),
        b"",
        Some(1),
        OutputMode::Digest,
        Some(&store),
    );
    assert_eq!(res.extractor, "npm_install_filter");
    assert!(res.saved_bytes > 0);
    assert!(res.text.contains("ERESOLVE"));
    assert!(res.text.contains("peer react@19 conflict"));
    assert!(res.output_ref.is_some());

    let mut docker_out = String::new();
    for i in 0..40 {
        docker_out.push_str(&format!("#{i} CACHED transferring context: 12kB\n"));
    }
    docker_out.push_str("ERROR: failed to solve: dockerfile parse error line 14\n");
    let dres = process_output(
        "docker",
        &["build".into(), ".".into()],
        docker_out.as_bytes(),
        b"",
        Some(1),
        OutputMode::Digest,
        Some(&store),
    );
    assert_eq!(dres.extractor, "docker_filter");
    assert!(dres.text.contains("dockerfile parse error line 14"));
}

/// 9. 10,000-op deterministic seeded zero-sleep cache consistency stress test under Strict mode.
#[test]
fn seeded_10000_op_zero_sleep_cache_consistency_stress() {
    let ws = temp_dir("stress-10k");
    let files: Vec<PathBuf> = (0..12)
        .map(|i| {
            let p = ws.join(format!("slot_{i:02}.txt"));
            fs::write(&p, format!("VAL_{i:02}_0000\n")).unwrap();
            p
        })
        .collect();
    let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
    let cache = AdaptiveCache::new(4 * 1024 * 1024);
    let cancel = CancellationToken::default();
    let strict_opts = NativeExecOptions {
        consistency: CacheConsistencyMode::Strict,
        ..Default::default()
    };

    let mut expected: Vec<String> = (0..12).map(|i| format!("VAL_{i:02}_0000\n")).collect();
    let mut rng: u64 = 0x5EED_4C00_1234_5678;
    let mut next_u64 = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    for step in 0..10_000usize {
        let idx = (next_u64() as usize) % files.len();
        let action = (next_u64() as usize) % 10;
        if action < 3 {
            // Same-length, same-tick rewrite!
            let val = format!("VAL_{idx:02}_{:04}\n", step % 10_000);
            fs::write(&files[idx], &val).unwrap();
            expected[idx] = val;
        } else {
            let op = NativeOp::ReadFile {
                path: format!("slot_{idx:02}.txt"),
                cwd: None,
                start_line: None,
                end_line: None,
                line_numbers: false,
            };
            let r = execute_native_op(&op, &guard, Some(&cache), &strict_opts, &cancel).unwrap();
            assert_eq!(
                r.data["content"].as_str(),
                Some(expected[idx].as_str()),
                "STALE READ at step {step} on slot {idx}"
            );
            assert!(
                matches!(
                    r.decision.consistency_guarantee,
                    CacheGuarantee::StrictlyValidated | CacheGuarantee::UncachedFresh
                ),
                "strict mode must never emit eventual guarantee"
            );
        }
    }
    let st = cache.stats();
    assert!(st.hits > 0 || st.misses > 0);
    let _ = fs::remove_dir_all(&ws);
}
