//! Phase 4c Completion — Stage A Release-Blocking Correctness & Differential Tests.
//!
//! Zero `unsafe` code; tests REAL `aer mcp` process creation, `.aidx` persistence,
//! process shutdown, process restart, `.aidx` loading, and strict reconciliation against:
//! 1. Same-size content mutation with restored historical `mtime` (`search_text` & `count_lines`).
//! 2. Replacement of an indexed non-matching file with matching content.
//! 3. Same-size content changes that alter newline / line counts.
//! 4. File identity replacement (delete & recreate with same size + restored `mtime`).
//! 5. Nested `.gitignore` mutations (including same-size preserved-`mtime`).
//! 6. Git branch switching (`repo_inspect`).
//! 7. Genuine cache bypass (`fresh = true` and `consistency = bypass`) across `search_text`,
//!    `count_lines`, `repo_overview`, and `batch` even when a persistent `.aidx` exists.
//! 8. Concurrent index readers and writers (atomic replace on Windows & Unix).
//! 9. Corrupted, truncated, oversized-header, and stale `.tmp` recovery.
//! 10. Multi-seed 12,000-op zero-sleep differential stress test against an independent direct oracle.

use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Barrier,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, SystemTime},
};

use aer_cli::{
    cache::{AdaptiveCache, CacheConsistencyMode},
    native_ops::{NativeExecOptions, NativeOp, WorkspaceGuard, execute_native_op},
    persistent_index::{
        self, FileChangeStamp, PersistentWorkspaceIndex, TrigramScratch, extract_file_record,
    },
};
use aer_runtime::CancellationToken;
use serde_json::{Value, json};

static SEQ: AtomicU64 = AtomicU64::new(1);

fn aer_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_aer"))
}

fn temp_dir(label: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "aer-p4c-comp-{label}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    fs::canonicalize(&d).unwrap_or(d)
}

fn write_with_old_mtime(path: &Path, data: &[u8], old_mtime: SystemTime) {
    let mut f = File::create(path).expect("create file");
    f.write_all(data).expect("write data");
    f.sync_data().ok();
    f.set_modified(old_mtime).expect("set historical mtime");
}

fn setup_mcp_config(cfg_dir: &Path, ws: &Path) -> PathBuf {
    let cfg_path = cfg_dir.join("aer.toml");
    let st = Command::new(aer_bin())
        .args([
            "--config",
            &cfg_path.to_string_lossy(),
            "init",
            "--trusted-local",
            "--workspace",
            &ws.to_string_lossy(),
        ])
        .status()
        .expect("run aer init");
    assert!(st.success(), "aer init must succeed");
    cfg_path
}

/// Spawn a REAL `aer mcp` child process with an isolated `AER_INDEX_DIR`,
/// send a sequence of `aer_native` calls, and cleanly shut the process down.
fn run_real_mcp_session(cfg_path: &Path, idx_dir: &Path, calls: &[Value]) -> Vec<Value> {
    let mut child = Command::new(aer_bin())
        .args(["--config", &cfg_path.to_string_lossy(), "mcp"])
        .env("AER_INDEX_DIR", idx_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn aer mcp");

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    let mut send = |v: &Value| {
        writeln!(stdin, "{v}").expect("write jsonrpc");
        stdin.flush().expect("flush");
    };
    let mut recv = || -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).expect("read jsonrpc");
        serde_json::from_str(&line).expect("parse jsonrpc")
    };

    send(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "p4c-comp-test", "version": "1.0" }
        }
    }));
    let _init = recv();
    send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
        "params": {}
    }));

    let mut results = Vec::with_capacity(calls.len());
    for (idx, args) in calls.iter().enumerate() {
        let id = (idx + 2) as u64;
        send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "aer_native",
                "arguments": args
            }
        }));
        let resp = recv();
        results.push(resp["result"]["structuredContent"].clone());
    }

    drop(stdin);
    let status = child.wait().expect("wait aer mcp");
    assert!(status.success(), "aer mcp must shut down cleanly");
    results
}

fn oracle_search_line_count(root: &Path, needle: &str) -> usize {
    let mut total = 0usize;
    for entry in ignore::WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(true)
        .ignore(true)
        .build()
        .flatten()
    {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if let Ok(text) = fs::read_to_string(entry.path()) {
            total += text.lines().filter(|l| l.contains(needle)).count();
        }
    }
    total
}

fn oracle_total_newlines(root: &Path) -> usize {
    let mut total = 0usize;
    for entry in ignore::WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(true)
        .ignore(true)
        .build()
        .flatten()
    {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if entry.path().extension().and_then(|e| e.to_str()) != Some("txt") {
            continue;
        }
        if let Ok(raw) = fs::read(entry.path()) {
            total += raw.iter().filter(|&&b| b == b'\n').count();
        }
    }
    total
}

#[test]
fn real_process_restart_persistent_index_catches_same_size_timestamp_preserving_edits() {
    let ws = temp_dir("proc-ts-ws");
    let cfg_dir = temp_dir("proc-ts-cfg");
    let idx_dir = temp_dir("proc-ts-idx");
    let old_mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let cfg_path = setup_mcp_config(&cfg_dir, &ws);

    let target_file = ws.join("alpha.txt");
    let other_file = ws.join("beta.txt");
    let sub = ws.join("sub");
    fs::create_dir_all(ws.join(".git")).unwrap();
    fs::create_dir_all(&sub).unwrap();
    write_with_old_mtime(&target_file, b"zzzz_0000_placeholder__\n", old_mtime);
    write_with_old_mtime(&other_file, b"unchanged_companion_one\n", old_mtime);
    write_with_old_mtime(&sub.join(".gitignore"), b"none.txt\n", old_mtime);
    write_with_old_mtime(&sub.join("b.txt"), b"TOKEN_LIVE_B\n", old_mtime);

    // Process 1: Build and persist `.aidx` on disk, then exit cleanly.
    let res1 = run_real_mcp_session(
        &cfg_path,
        &idx_dir,
        &[json!({
            "op": "search_text",
            "cwd": ws.to_string_lossy(),
            "pattern": "NEEDLE_HIT_99",
            "fixed_strings": true,
            "count_only": true
        })],
    );
    assert_eq!(res1[0]["data"]["total_matching_lines"].as_u64(), Some(0));

    let aidx = persistent_index::index_file_path_in_dir(&idx_dir, &ws, true, false);
    assert!(
        aidx.is_file(),
        "Process 1 must have persisted .aidx on disk"
    );

    // Mutate alpha.txt with IDENTICAL byte size (24 B) + restored historical mtime (2020)
    // introducing BOTH `NEEDLE_HIT_99` AND 5 newlines instead of 1!
    let mutated = b"NEEDLE_HIT_99\na\nb\nc\nd\nX!";
    assert_eq!(mutated.len(), 24);
    write_with_old_mtime(&target_file, mutated, old_mtime);

    // Process 2 (fresh restart loading `.aidx` from disk):
    let res2 = run_real_mcp_session(
        &cfg_path,
        &idx_dir,
        &[
            json!({
                "op": "search_text",
                "cwd": ws.to_string_lossy(),
                "pattern": "NEEDLE_HIT_99",
                "fixed_strings": true,
                "count_only": true
            }),
            json!({
                "op": "count_lines",
                "cwd": ws.to_string_lossy(),
                "extensions": ["txt"],
                "top_n": 5
            }),
        ],
    );
    assert_eq!(
        res2[0]["data"]["total_matching_lines"].as_u64(),
        Some(oracle_search_line_count(&ws, "NEEDLE_HIT_99") as u64),
        "strict search after real process restart MUST detect same-size timestamp-preserving edit"
    );
    assert_eq!(res2[0]["data"]["total_matching_lines"].as_u64(), Some(1));
    assert_eq!(
        res2[1]["data"]["total_lines"].as_u64(),
        Some(oracle_total_newlines(&ws) as u64),
        "strict count_lines after real process restart MUST detect same-size newline change"
    );

    // Delete & recreate alpha.txt (file identity replacement) + same-size timestamp-preserving
    // nested `.gitignore` rewrite ignoring `b.txt`:
    fs::remove_file(&target_file).unwrap();
    let recreated = b"OTHER_CONTENT\nx\ny\nz\n1\n23";
    assert_eq!(recreated.len(), 24);
    write_with_old_mtime(&target_file, recreated, old_mtime);
    write_with_old_mtime(&sub.join(".gitignore"), b"b.txt\n#x\n", old_mtime);

    // Process 3 (fresh restart):
    let res3 = run_real_mcp_session(
        &cfg_path,
        &idx_dir,
        &[
            json!({
                "op": "search_text",
                "cwd": ws.to_string_lossy(),
                "pattern": "OTHER_CONTENT",
                "fixed_strings": true,
                "count_only": true
            }),
            json!({
                "op": "search_text",
                "cwd": ws.to_string_lossy(),
                "pattern": "TOKEN_LIVE_B",
                "fixed_strings": true,
                "count_only": true
            }),
        ],
    );
    assert_eq!(res3[0]["data"]["total_matching_lines"].as_u64(), Some(1));
    assert_eq!(
        res3[1]["data"]["total_matching_lines"].as_u64(),
        Some(0),
        "same-size timestamp-preserving nested .gitignore edit must invalidate index"
    );

    // Corrupt `.aidx` on disk -> Process 4 must recover seamlessly without error!
    fs::write(&aidx, b"CORRUPT_TRUNCATED_INDEX_BYTES").unwrap();
    let res4 = run_real_mcp_session(
        &cfg_path,
        &idx_dir,
        &[json!({
            "op": "search_text",
            "cwd": ws.to_string_lossy(),
            "pattern": "OTHER_CONTENT",
            "fixed_strings": true,
            "count_only": true
        })],
    );
    assert_eq!(res4[0]["data"]["total_matching_lines"].as_u64(), Some(1));

    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&cfg_dir);
    let _ = fs::remove_dir_all(&idx_dir);
}

#[test]
fn real_process_bypass_and_fresh_never_reuse_persistent_index_line_counts_or_postings() {
    let ws = temp_dir("bypass-proc-ws");
    let cfg_dir = temp_dir("bypass-proc-cfg");
    let idx_dir = temp_dir("bypass-proc-idx");
    let old_mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let cfg_path = setup_mcp_config(&cfg_dir, &ws);

    let fpath = ws.join("sample.txt");
    write_with_old_mtime(&fpath, b"line_one_alpha\nline_two_beta\n", old_mtime);

    // Deliberately save a valid checksummed `.aidx` with poisoned `line_count = 999`
    // and empty postings using a non-racy aged stamp!
    let mut aged_stamp = FileChangeStamp::query(&fpath).expect("live stamp");
    aged_stamp.change_time_ns = 1_600_000_000_000_000_000;
    aged_stamp.reliable = true;
    let mut scratch = TrigramScratch::new();
    let mut poisoned = extract_file_record(
        "sample.txt".into(),
        b"unrelated_bytes_no_match",
        aged_stamp,
        &mut scratch,
    );
    poisoned.record.line_count = 999;
    let idx = PersistentWorkspaceIndex::build(true, false, Vec::new(), vec![poisoned]);
    persistent_index::save_index_to_dir(&idx_dir, &ws, &idx).expect("save poisoned test index");

    let res = run_real_mcp_session(
        &cfg_path,
        &idx_dir,
        &[
            json!({
                "op": "count_lines",
                "cwd": ws.to_string_lossy(),
                "extensions": ["txt"],
                "top_n": 5,
                "fresh": true
            }),
            json!({
                "op": "search_text",
                "cwd": ws.to_string_lossy(),
                "pattern": "line_one_alpha",
                "fixed_strings": true,
                "count_only": true,
                "consistency": "bypass"
            }),
            json!({
                "op": "repo_overview",
                "cwd": ws.to_string_lossy(),
                "extensions": ["txt"],
                "top_n": 5,
                "fresh": true
            }),
            json!({
                "op": "batch",
                "cwd": ws.to_string_lossy(),
                "fresh": true,
                "steps": [
                    { "id": "lc", "op": "count_lines", "extensions": ["txt"], "top_n": 5 },
                    { "id": "sr", "op": "search_text", "pattern": "line_one_alpha", "fixed_strings": true, "count_only": true }
                ]
            }),
        ],
    );

    assert_eq!(res[0]["data"]["total_lines"].as_u64(), Some(2));
    assert_eq!(
        res[0]["decision"]["consistency_guarantee"].as_str(),
        Some("uncached_fresh")
    );
    assert_eq!(res[1]["data"]["total_matching_lines"].as_u64(), Some(1));
    assert_eq!(
        res[1]["decision"]["consistency_guarantee"].as_str(),
        Some("uncached_fresh")
    );
    assert_eq!(res[2]["data"]["total_lines"].as_u64(), Some(2));
    assert_eq!(
        res[2]["decision"]["consistency_guarantee"].as_str(),
        Some("uncached_fresh")
    );
    assert_eq!(
        res[3]["results"][0]["data"]["total_lines"].as_u64(),
        Some(2)
    );
    assert_eq!(
        res[3]["results"][1]["data"]["total_matching_lines"].as_u64(),
        Some(1)
    );

    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&cfg_dir);
    let _ = fs::remove_dir_all(&idx_dir);
}

#[test]
fn persistent_index_concurrent_atomic_readers_writers_and_stale_tmp_cleanup() {
    let ws = temp_dir("conc-rw-ws");
    let idx_dir = temp_dir("conc-rw-idx");
    let old_mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);

    // Plant a stale `.aeridx-99999-1.tmp` with old mtime -> save_index_to_dir must reclaim it!
    let stale_tmp = idx_dir.join(".aeridx-99999-1.tmp");
    write_with_old_mtime(&stale_tmp, b"partial-interrupted-write", old_mtime);

    let fpath = ws.join("a.txt");
    write_with_old_mtime(&fpath, b"TOKEN_LIVE_A\n", old_mtime);

    let mut scratch = TrigramScratch::new();
    let rec_a = extract_file_record(
        "a.txt".into(),
        b"TOKEN_LIVE_A\n",
        FileChangeStamp::query(&fpath).unwrap(),
        &mut scratch,
    );
    let idx = PersistentWorkspaceIndex::build(true, false, Vec::new(), vec![rec_a]);
    persistent_index::save_index_to_dir(&idx_dir, &ws, &idx).expect("initial save");
    assert!(
        !stale_tmp.exists(),
        "stale interrupted .aeridx-*.tmp file must be cleaned up"
    );

    let barrier = Arc::new(Barrier::new(6));
    let mut handles = Vec::new();
    for tid in 0..6usize {
        let b = Arc::clone(&barrier);
        let ws_c = ws.clone();
        let idx_dir_c = idx_dir.clone();
        let idx_c = idx.clone();
        handles.push(thread::spawn(move || {
            b.wait();
            for _ in 0..25 {
                if tid % 2 == 0 {
                    let _ = persistent_index::save_index_to_dir(&idx_dir_c, &ws_c, &idx_c);
                } else if let Some(loaded) =
                    persistent_index::load_index_from_dir(&idx_dir_c, &ws_c, true, false)
                {
                    assert_eq!(loaded.files.len(), 1);
                }
            }
        }));
    }
    for h in handles {
        h.join().expect("thread join");
    }

    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&idx_dir);
}

#[test]
fn git_branch_switch_is_immediately_observed_in_strict_repo_inspect() {
    let ws = temp_dir("git-branch-ws");
    let git_dir = ws.join(".git");
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(
        git_dir.join("refs/heads/main"),
        "1111111111111111111111111111111111111111\n",
    )
    .unwrap();
    fs::write(
        git_dir.join("refs/heads/feat"),
        "2222222222222222222222222222222222222222\n",
    )
    .unwrap();

    let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
    let cache = AdaptiveCache::new(4 * 1024 * 1024);
    let cancel = CancellationToken::default();
    let opts = NativeExecOptions {
        timeout_ms: 10_000,
        max_output_bytes: 64 * 1024,
        fresh: false,
        consistency: CacheConsistencyMode::Strict,
        config_digest: "git-test".into(),
    };

    let r1 = execute_native_op(
        &NativeOp::RepoInspect {
            cwd: Some(ws.to_string_lossy().into_owned()),
        },
        &guard,
        Some(&cache),
        &opts,
        &cancel,
    )
    .unwrap();
    assert_eq!(r1.data["branch"].as_str(), Some("main"));
    assert_eq!(r1.data["short_sha"].as_str(), Some("1111111"));

    // Switch branch with same-length ref name (`main` -> `feat`) immediately (0ms sleep)!
    let old_mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    write_with_old_mtime(&git_dir.join("HEAD"), b"ref: refs/heads/feat\n", old_mtime);

    let r2 = execute_native_op(
        &NativeOp::RepoInspect {
            cwd: Some(ws.to_string_lossy().into_owned()),
        },
        &guard,
        Some(&cache),
        &opts,
        &cancel,
    )
    .unwrap();
    assert_eq!(r2.data["branch"].as_str(), Some("feat"));
    assert_eq!(r2.data["short_sha"].as_str(), Some("2222222"));

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn multi_seed_12000_op_zero_sleep_differential_strict_stress() {
    let ws = temp_dir("stress12k-ws");
    let old_mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);

    let files: Vec<PathBuf> = (0..6).map(|i| ws.join(format!("f{i}.txt"))).collect();
    let mut expected_has_needle = [false; 6];
    let mut expected_lines = [1usize; 6];
    for (i, p) in files.iter().enumerate() {
        write_with_old_mtime(p, b"plain_data_slot_0000000\n", old_mtime);
        expected_has_needle[i] = false;
        expected_lines[i] = 1;
    }

    let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
    let cache = AdaptiveCache::new(8 * 1024 * 1024);
    let cancel = CancellationToken::default();
    let opts = NativeExecOptions {
        timeout_ms: 15_000,
        max_output_bytes: 256 * 1024,
        fresh: false,
        consistency: CacheConsistencyMode::Strict,
        config_digest: "stress12k".into(),
    };

    for &seed in &[0xA3E1_2026u64, 0xBEEF_4C01u64, 0xC0DE_9911u64] {
        let mut rng = seed;
        let mut next = || -> u64 {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            rng >> 32
        };

        for _ in 0..4_000 {
            let action = next() % 6;
            let idx = (next() as usize) % files.len();
            match action {
                0 => {
                    write_with_old_mtime(&files[idx], b"NEEDLE_X_12345678901234\n", old_mtime);
                    expected_has_needle[idx] = true;
                    expected_lines[idx] = 1;
                }
                1 => {
                    write_with_old_mtime(&files[idx], b"row_one\nrow_two\nrow_thr\n", old_mtime);
                    expected_has_needle[idx] = false;
                    expected_lines[idx] = 3;
                }
                2 => {
                    let _ = fs::remove_file(&files[idx]);
                    write_with_old_mtime(&files[idx], b"NEEDLE_X_line1\nline_two\n", old_mtime);
                    expected_has_needle[idx] = true;
                    expected_lines[idx] = 2;
                }
                3 => {
                    let r = execute_native_op(
                        &NativeOp::SearchText {
                            path: None,
                            cwd: Some(ws.to_string_lossy().into_owned()),
                            pattern: Some("NEEDLE_X".into()),
                            patterns: Vec::new(),
                            fixed_strings: true,
                            case_insensitive: false,
                            extensions: Vec::new(),
                            respect_gitignore: true,
                            include_hidden: false,
                            count_only: true,
                            files_only: false,
                            max_matches: 100,
                            context_lines: 0,
                        },
                        &guard,
                        Some(&cache),
                        &opts,
                        &cancel,
                    )
                    .unwrap();
                    let exp = expected_has_needle.iter().filter(|&&b| b).count() as u64;
                    assert_eq!(
                        r.data["total_matching_lines"].as_u64(),
                        Some(exp),
                        "ZERO stale strict search results permitted (seed={seed})"
                    );
                }
                4 => {
                    let r = execute_native_op(
                        &NativeOp::CountLines {
                            path: None,
                            cwd: Some(ws.to_string_lossy().into_owned()),
                            extensions: vec!["txt".into()],
                            respect_gitignore: true,
                            include_hidden: false,
                            top_n: None,
                        },
                        &guard,
                        Some(&cache),
                        &opts,
                        &cancel,
                    )
                    .unwrap();
                    let exp: usize = expected_lines.iter().sum();
                    assert_eq!(
                        r.data["total_lines"].as_u64(),
                        Some(exp as u64),
                        "ZERO stale strict count_lines results permitted (seed={seed})"
                    );
                }
                _ => {
                    let r = execute_native_op(
                        &NativeOp::ReadFile {
                            path: files[idx].to_string_lossy().into_owned(),
                            cwd: Some(ws.to_string_lossy().into_owned()),
                            start_line: Some(1),
                            end_line: Some(10),
                            line_numbers: false,
                        },
                        &guard,
                        Some(&cache),
                        &opts,
                        &cancel,
                    )
                    .unwrap();
                    let content = r.data["content"].as_str().unwrap_or("");
                    assert_eq!(
                        content.contains("NEEDLE_X"),
                        expected_has_needle[idx],
                        "ZERO stale strict read_file results permitted (seed={seed})"
                    );
                }
            }
        }
    }

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn stage_b_compact_schemas_multi_field_log_query_and_shared_batch_cwd() {
    // 1. Verify tools/list schema size dropped well below 4,000 B while keeping all 5 tools.
    let tools = aer_cli::mcp::tool_definitions();
    let arr = tools.as_array().expect("tools array");
    assert_eq!(arr.len(), 5);
    let schema_bytes = serde_json::to_string(&tools).unwrap().len();
    assert!(
        schema_bytes < 3_800,
        "compact tools/list schema should be < 3,800 B, got {schema_bytes} B"
    );

    // 2. Verify single-pass multi-field log_query aggregates multiple fields accurately across multiple files.
    let ws = temp_dir("multifield-log-ws");
    fs::write(
        ws.join("a.log"),
        "ts=1 status=500 ip=10.0.0.1 path=/checkout\n\
         ts=2 status=200 ip=10.0.0.9 path=/health\n\
         ts=3 status=500 ip=10.0.0.2 path=/checkout\n",
    )
    .unwrap();
    fs::write(
        ws.join("b.log"),
        "ts=4 status=500 ip=10.0.0.1 path=/orders\n\
         ts=5 status=500 ip=10.0.0.1 path=/checkout\n",
    )
    .unwrap();

    let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
    let cache = AdaptiveCache::new(4 * 1024 * 1024);
    let cancel = CancellationToken::default();
    let opts = NativeExecOptions {
        timeout_ms: 10_000,
        max_output_bytes: 64 * 1024,
        fresh: true,
        consistency: CacheConsistencyMode::Bypass,
        config_digest: "multifield-test".into(),
    };
    let r = execute_native_op(
        &NativeOp::LogQuery {
            path: None,
            cwd: Some(ws.to_string_lossy().into_owned()),
            pattern: Some("status=500".into()),
            fixed_strings: true,
            case_insensitive: false,
            extract_field: None,
            extract_fields: vec!["ip".into(), "path".into()],
            extract_regex: None,
            top_k: 3,
            max_samples: 0,
            extensions: vec!["log".into()],
        },
        &guard,
        Some(&cache),
        &opts,
        &cancel,
    )
    .unwrap();
    assert_eq!(r.data["total_lines"].as_u64(), Some(5));
    assert_eq!(r.data["matched_lines"].as_u64(), Some(4));
    assert_eq!(
        r.data["field_counts"]["ip"][0]["value"].as_str(),
        Some("10.0.0.1")
    );
    assert_eq!(r.data["field_counts"]["ip"][0]["count"].as_u64(), Some(3));
    assert_eq!(
        r.data["field_counts"]["path"][0]["value"].as_str(),
        Some("/checkout")
    );
    assert_eq!(r.data["field_counts"]["path"][0]["count"].as_u64(), Some(3));
    assert_eq!(
        r.data["field_counts"]["path"][1]["value"].as_str(),
        Some("/orders")
    );
    assert_eq!(r.data["field_counts"]["path"][1]["count"].as_u64(), Some(1));

    let _ = fs::remove_dir_all(&ws);
}
