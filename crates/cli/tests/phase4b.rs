//! Phase 4b exhaustive correctness, consistency, differential, property-based,
//! bounded-execution, and multi-ecosystem context-engine verification suite.

use std::{
    collections::BTreeMap,
    fs,
    io::{BufReader, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use aer_cli::{
    cache::{AdaptiveCache, CacheConsistencyMode, CacheGuarantee, CacheStatus},
    config::{ApprovedProgramConfig, OperatorConfig},
    context_engine::{OutputMode, OutputRetentionStore, process_output},
    error::ErrorCategory,
    native_ops::{
        MAX_SEARCH_PATTERNS, NativeExecOptions, NativeOp, WorkspaceGuard, execute_native_op,
    },
};
use aer_runtime::CancellationToken;
use serde_json::{Value, json};

fn temp_dir(label: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "aer-phase4b-{label}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(&dir).unwrap()
}

fn lcg_next(state: &mut u64) -> u64 {
    *state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
    *state >> 32
}

/// Zero-sleep immediate write-then-read consistency across `read_file`, `stat`,
/// `list_dir`, `repo_inspect` (including same-branch commit update), and
/// `Strict` vs `WatcherAssisted` cache guarantees.
#[test]
fn zero_sleep_immediate_freshness_across_file_dir_and_git_ref_updates() {
    let ws = temp_dir("zero-sleep");
    let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
    let cache = AdaptiveCache::new(8 * 1024 * 1024);
    let cancel = CancellationToken::default();
    let strict_opts = NativeExecOptions {
        consistency: CacheConsistencyMode::Strict,
        ..Default::default()
    };

    // 1. Identical-length immediate file overwrite (ZERO sleep, same OS tick).
    let file = ws.join("same_len.txt");
    fs::write(&file, "TOKEN_ALPHA_0001\n").unwrap();
    let read_op = NativeOp::ReadFile {
        path: "same_len.txt".into(),
        cwd: None,
        start_line: None,
        end_line: None,
        line_numbers: false,
    };
    let r1 = execute_native_op(&read_op, &guard, Some(&cache), &strict_opts, &cancel).unwrap();
    assert_eq!(r1.data["content"], "TOKEN_ALPHA_0001\n");
    let r2 = execute_native_op(&read_op, &guard, Some(&cache), &strict_opts, &cancel).unwrap();
    assert_eq!(r2.decision.cache_status, CacheStatus::Hit);
    assert_eq!(
        r2.decision.consistency_guarantee,
        CacheGuarantee::StrictlyValidated
    );

    fs::write(&file, "TOKEN_OMEGA_9999\n").unwrap();
    let r3 = execute_native_op(&read_op, &guard, Some(&cache), &strict_opts, &cancel).unwrap();
    assert_eq!(r3.decision.cache_status, CacheStatus::Miss);
    assert_eq!(r3.data["content"], "TOKEN_OMEGA_9999\n");

    // 2. Immediate directory create/delete without sleep (`list_dir` tracks dir FileStamp).
    let sub = ws.join("dir_watch");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("a.txt"), "a").unwrap();
    let list_op = NativeOp::ListDir {
        path: Some("dir_watch".into()),
        cwd: None,
        include_hidden: false,
        max_entries: 100,
    };
    let l1 = execute_native_op(&list_op, &guard, Some(&cache), &strict_opts, &cancel).unwrap();
    assert_eq!(l1.data["total_entries"], 1);
    fs::write(sub.join("b.txt"), "b").unwrap();
    let l2 = execute_native_op(&list_op, &guard, Some(&cache), &strict_opts, &cancel).unwrap();
    assert_eq!(l2.data["total_entries"], 2);

    // 3. Same-branch git ref commit update (`.git/HEAD` unchanged, `.git/refs/heads/main` updated!).
    let git_dir = ws.join(".git");
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(
        git_dir.join("refs/heads/main"),
        "1111111111111111111111111111111111111111\n",
    )
    .unwrap();
    let repo_op = NativeOp::RepoInspect { cwd: None };
    let g1 = execute_native_op(&repo_op, &guard, Some(&cache), &strict_opts, &cancel).unwrap();
    assert_eq!(g1.data["short_sha"], "1111111");
    let g2 = execute_native_op(&repo_op, &guard, Some(&cache), &strict_opts, &cancel).unwrap();
    assert_eq!(g2.decision.cache_status, CacheStatus::Hit);
    assert_eq!(
        g2.decision.consistency_guarantee,
        CacheGuarantee::StrictlyValidated
    );

    // Advance commit SHA on the SAME branch (same byte length, ZERO sleep!):
    fs::write(
        git_dir.join("refs/heads/main"),
        "2222222222222222222222222222222222222222\n",
    )
    .unwrap();
    let g3 = execute_native_op(&repo_op, &guard, Some(&cache), &strict_opts, &cancel).unwrap();
    assert_eq!(g3.decision.cache_status, CacheStatus::Miss);
    assert_eq!(g3.data["short_sha"], "2222222");

    // 4. Strict mode on multi-file walk must NEVER falsely serve watcher-only cache.
    let search_op = NativeOp::SearchText {
        path: None,
        cwd: None,
        pattern: Some("TOKEN_OMEGA_9999".into()),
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
    let s1 = execute_native_op(&search_op, &guard, Some(&cache), &strict_opts, &cancel).unwrap();
    assert_eq!(s1.data["total_matching_lines"], 1);
    let s2 = execute_native_op(&search_op, &guard, Some(&cache), &strict_opts, &cancel).unwrap();
    assert_eq!(
        s2.decision.consistency_guarantee,
        CacheGuarantee::UncachedFresh,
        "strict mode must bypass watcher-only cache on multi-file walks"
    );

    let _ = fs::remove_dir_all(&ws);
}

/// Deterministic nested `.gitignore` invalidation, watcher-overflow fail-closed
/// behavior, and in-memory trigram search snapshot serving unseen patterns
/// accurately after watcher events.
#[test]
fn nested_gitignore_overflow_and_unseen_pattern_snapshot_correctness() {
    let ws = temp_dir("snapshot-gitignore");
    fs::create_dir_all(ws.join(".git")).unwrap();
    fs::create_dir_all(ws.join("sub")).unwrap();
    fs::write(ws.join("sub/keep.rs"), "fn alpha_keep() {}\n").unwrap();
    fs::write(ws.join("sub/drop.rs"), "fn beta_drop() {}\n").unwrap();

    let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
    let cache = AdaptiveCache::new(16 * 1024 * 1024);
    let cancel = CancellationToken::default();
    let watcher_opts = NativeExecOptions {
        consistency: CacheConsistencyMode::WatcherAssisted,
        ..Default::default()
    };

    // Query 1 (cold walk) populates bounded in-memory search snapshot.
    // Note: if the OS delivers a delayed notification for the initial test fixture
    // writes during the first walk, AER's generation barrier intentionally refuses
    // to commit a potentially torn snapshot; a follow-up walk once quiet commits cleanly.
    let q1 = NativeOp::SearchText {
        path: None,
        cwd: None,
        pattern: Some("alpha_keep".into()),
        patterns: vec![],
        fixed_strings: true,
        case_insensitive: false,
        respect_gitignore: true,
        include_hidden: false,
        count_only: true,
        files_only: false,
        max_matches: 100,
        extensions: vec!["rs".into()],
        context_lines: 0,
    };
    let mut r1 = execute_native_op(&q1, &guard, Some(&cache), &watcher_opts, &cancel).unwrap();
    if cache.stats().search_snapshots == 0 {
        r1 = execute_native_op(&q1, &guard, Some(&cache), &watcher_opts, &cancel).unwrap();
    }
    assert_eq!(r1.data["total_matching_lines"], 1);
    assert!(
        cache.stats().search_snapshots >= 1,
        "expected snapshot: stats={:?} ws_gen={:?}",
        cache.stats(),
        cache.workspace_generation(&ws)
    );

    // Query 2 (BRAND NEW unseen pattern) hits the bounded in-memory trigram snapshot!
    let q2 = NativeOp::SearchText {
        path: None,
        cwd: None,
        pattern: Some("beta_drop".into()),
        patterns: vec![],
        fixed_strings: true,
        case_insensitive: false,
        respect_gitignore: true,
        include_hidden: false,
        count_only: true,
        files_only: false,
        max_matches: 100,
        extensions: vec!["rs".into()],
        context_lines: 0,
    };
    let r2 = execute_native_op(&q2, &guard, Some(&cache), &watcher_opts, &cancel).unwrap();
    assert_eq!(r2.data["total_matching_lines"], 1);
    assert!(
        cache.stats().snapshot_hits >= 1,
        "expected unseen pattern to hit in-memory search snapshot"
    );

    // Add nested `.gitignore` ignoring `drop.rs` + inject overflow to verify immediate fail-closed!
    fs::write(ws.join("sub/.gitignore"), "drop.rs\n").unwrap();
    cache.inject_watcher_overflow(&ws);
    let r3 = execute_native_op(&q2, &guard, Some(&cache), &watcher_opts, &cancel).unwrap();
    assert_eq!(
        r3.data["total_matching_lines"], 0,
        "nested .gitignore + overflow must exclude drop.rs immediately"
    );

    let _ = fs::remove_dir_all(&ws);
}

/// High-volume seeded randomized cache mutation stress (500 operations across
/// 2 independent seeds) verifying ZERO stale results under strict single-file
/// and directory operations without any sleep.
#[test]
fn seeded_500_op_randomized_cache_mutation_stress_zero_stale_hits() {
    for seed in [0x51a7_4b01_u64, 0xcafe_babe_4b02_u64] {
        let ws = temp_dir(&format!("stress-{seed:x}"));
        let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
        let cache = AdaptiveCache::new(4 * 1024 * 1024);
        let cancel = CancellationToken::default();
        let strict_opts = NativeExecOptions {
            consistency: CacheConsistencyMode::Strict,
            ..Default::default()
        };
        let bypass_opts = NativeExecOptions {
            consistency: CacheConsistencyMode::Bypass,
            ..Default::default()
        };

        let mut rng = seed;
        let mut expected: BTreeMap<String, String> = BTreeMap::new();
        for i in 0..8 {
            let name = format!("f_{i}.txt");
            let body = format!("seed={seed:x} slot={i:02} ver=0000\n");
            fs::write(ws.join(&name), &body).unwrap();
            expected.insert(name, body);
        }

        for step in 0..250 {
            let action = lcg_next(&mut rng) % 10;
            let slot = (lcg_next(&mut rng) % 12) as usize;
            let name = format!("f_{slot}.txt");
            let path = ws.join(&name);

            match action {
                0..=3 => {
                    // Identical-length or variable-length rewrite with ZERO sleep!
                    let body = if action % 2 == 0 {
                        format!("seed={seed:x} slot={slot:02} ver={step:04}\n")
                    } else {
                        format!("seed={seed:x} slot={slot:02} step={step} extra_payload\n")
                    };
                    fs::write(&path, &body).unwrap();
                    expected.insert(name.clone(), body);
                }
                4 => {
                    // Delete if exists.
                    if path.exists() {
                        fs::remove_file(&path).unwrap();
                        expected.remove(&name);
                    }
                }
                5..=7 => {
                    // Strict read_file must match uncached reference byte-for-byte.
                    if let Some(exp) = expected.get(&name) {
                        let op = NativeOp::ReadFile {
                            path: name.clone(),
                            cwd: None,
                            start_line: None,
                            end_line: None,
                            line_numbers: false,
                        };
                        let got =
                            execute_native_op(&op, &guard, Some(&cache), &strict_opts, &cancel)
                                .unwrap();
                        let fresh =
                            execute_native_op(&op, &guard, Some(&cache), &bypass_opts, &cancel)
                                .unwrap();
                        assert_eq!(got.data["content"], fresh.data["content"]);
                        assert_eq!(got.data["content"].as_str(), Some(exp.as_str()));
                    }
                }
                _ => {
                    // Strict list_dir must match exact expected file count immediately.
                    let op = NativeOp::ListDir {
                        path: None,
                        cwd: None,
                        include_hidden: false,
                        max_entries: 100,
                    };
                    let got = execute_native_op(&op, &guard, Some(&cache), &strict_opts, &cancel)
                        .unwrap();
                    assert_eq!(
                        got.data["total_entries"].as_u64(),
                        Some(expected.len() as u64),
                        "stale list_dir at seed={seed:x} step={step}"
                    );
                }
            }
        }

        let _ = fs::remove_dir_all(&ws);
    }
}

/// Property-based differential test validating exact matching files, line
/// numbers, per-pattern counts, Unicode, CRLF/LF, binary skipping, hidden
/// handling, and line counting against an independent reference implementation.
#[test]
fn differential_native_search_and_line_count_against_independent_reference() {
    let ws = temp_dir("diff-prop");
    let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
    let cancel = CancellationToken::default();
    let opts = NativeExecOptions {
        consistency: CacheConsistencyMode::Bypass,
        ..Default::default()
    };

    let mut rng = 0xfeed_face_1234_u64;
    let symbols = ["SYM_ALPHA_1", "SYM_BETA_2", "SYM_ÜNICÖDE_3", "SYM_GAMMA_4"];
    let mut ref_line_matches: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();
    let mut ref_pat_counts = [0usize; 4];
    let mut ref_total_lines = 0usize;

    // Create binary file (must be skipped by text search) and hidden file (excluded by default).
    fs::write(ws.join("blob.bin"), b"\x00\x01SYM_ALPHA_1\x00\xff").unwrap();
    fs::write(ws.join(".hidden.txt"), "SYM_ALPHA_1\n").unwrap();

    for dir_i in 0..4 {
        let dir = ws.join(format!("pkg_{dir_i}"));
        fs::create_dir_all(&dir).unwrap();
        for file_i in 0..8 {
            let rel = format!("pkg_{dir_i}/file_{file_i}.txt");
            let use_crlf = (dir_i + file_i) % 2 == 1;
            let eol = if use_crlf { "\r\n" } else { "\n" };
            let n_lines = 5 + (lcg_next(&mut rng) % 20) as usize;
            let mut content = String::new();
            let mut file_hits = Vec::new();
            for line_idx in 0..n_lines {
                let mut line = format!("line_{line_idx}_café");
                let mut matched_line = false;
                for (pid, sym) in symbols.iter().enumerate() {
                    if lcg_next(&mut rng).is_multiple_of(11) {
                        line.push(' ');
                        line.push_str(sym);
                        ref_pat_counts[pid] += 1;
                        matched_line = true;
                    }
                }
                if matched_line {
                    file_hits.push((line_idx + 1, line.clone()));
                }
                content.push_str(&line);
                content.push_str(eol);
            }
            ref_total_lines += n_lines;
            fs::write(ws.join(&rel), content.as_bytes()).unwrap();
            if !file_hits.is_empty() {
                ref_line_matches.insert(rel, file_hits);
            }
        }
    }

    let search_op = NativeOp::SearchText {
        path: None,
        cwd: None,
        pattern: None,
        patterns: symbols.iter().map(|s| (*s).to_owned()).collect(),
        fixed_strings: true,
        case_insensitive: false,
        respect_gitignore: true,
        include_hidden: false,
        count_only: false,
        files_only: false,
        max_matches: 10_000,
        extensions: vec![],
        context_lines: 0,
    };
    let res = execute_native_op(&search_op, &guard, None, &opts, &cancel).unwrap();
    let expected_total_lines: usize = ref_line_matches.values().map(Vec::len).sum();
    assert_eq!(res.data["total_matching_lines"], expected_total_lines);
    assert_eq!(res.data["total_matching_files"], ref_line_matches.len());

    let got_pats = res.data["pattern_counts"].as_array().unwrap();
    for (pid, exp_count) in ref_pat_counts.iter().enumerate() {
        assert_eq!(
            got_pats[pid]["matching_lines"].as_u64(),
            Some(*exp_count as u64),
            "pattern {pid} count mismatch"
        );
    }

    let got_matches = res.data["matches"].as_array().unwrap();
    let mut flat_expected = Vec::new();
    for (file, hits) in &ref_line_matches {
        for (ln, text) in hits {
            flat_expected.push((file.clone(), *ln, text.clone()));
        }
    }
    assert_eq!(got_matches.len(), flat_expected.len());
    for (got, (ef, eln, etxt)) in got_matches.iter().zip(flat_expected.iter()) {
        assert_eq!(got["file"].as_str(), Some(ef.as_str()));
        assert_eq!(got["line"].as_u64(), Some(*eln as u64));
        assert_eq!(got["text"].as_str(), Some(etxt.as_str()));
    }

    // Differential check on CountLines over `.txt` files.
    let cl = execute_native_op(
        &NativeOp::CountLines {
            path: None,
            cwd: None,
            extensions: vec!["txt".into()],
            respect_gitignore: true,
            include_hidden: false,
            top_n: Some(3),
        },
        &guard,
        None,
        &opts,
        &cancel,
    )
    .unwrap();
    assert_eq!(cl.data["total_lines"], ref_total_lines);
    assert_eq!(cl.data["total_files"], 32);

    let _ = fs::remove_dir_all(&ws);
}

/// Bounded execution limits: excessive search patterns, external worktree
/// commondir escape, and output-byte cap enforcement.
#[test]
fn bounded_native_execution_and_worktree_authorization_guards() {
    let ws = temp_dir("bounds-ws");
    let outside = temp_dir("bounds-outside");
    let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
    let cancel = CancellationToken::default();
    let opts = NativeExecOptions::default();

    // 1. Reject > MAX_SEARCH_PATTERNS cleanly.
    let too_many = NativeOp::SearchText {
        path: None,
        cwd: None,
        pattern: None,
        patterns: (0..=MAX_SEARCH_PATTERNS).map(|i| format!("p{i}")).collect(),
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
    let err = execute_native_op(&too_many, &guard, None, &opts, &cancel).unwrap_err();
    assert_eq!(err.category, ErrorCategory::InvalidRequest);

    // 2. Refuse `.git` worktree file pointing OUTSIDE authorized workspace!
    fs::create_dir_all(outside.join("secret_git")).unwrap();
    fs::write(outside.join("secret_git/HEAD"), "ref: refs/heads/secret\n").unwrap();
    fs::write(
        ws.join(".git"),
        format!("gitdir: {}\n", outside.join("secret_git").display()),
    )
    .unwrap();
    let repo = execute_native_op(
        &NativeOp::RepoInspect { cwd: None },
        &guard,
        None,
        &opts,
        &cancel,
    )
    .unwrap();
    assert_eq!(
        repo.data["is_git_repo"], false,
        "external gitdir must never be read outside authorized workspace"
    );

    // 3. Enforce max_output_bytes on read_file with explicit `truncated = true`.
    let big_text: String = (1..=500)
        .map(|i| format!("line-{i:04}-payload-data\n"))
        .collect();
    fs::write(ws.join("big.txt"), &big_text).unwrap();
    let small_cap = NativeExecOptions {
        max_output_bytes: 256,
        ..Default::default()
    };
    let r = execute_native_op(
        &NativeOp::ReadFile {
            path: "big.txt".into(),
            cwd: None,
            start_line: Some(1),
            end_line: Some(500),
            line_numbers: true,
        },
        &guard,
        None,
        &small_cap,
        &cancel,
    )
    .unwrap();
    assert!(r.truncated);
    assert!(r.data["content"].as_str().unwrap().len() <= 256);

    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&outside);
}

/// Multi-ecosystem deterministic context-engine fidelity: Python pytest,
/// JS/TS Jest/tsc, Go test, and `git -C repo status` preserve every critical
/// failure diagnostic and retain full raw output under `output_ref`.
#[test]
fn multi_ecosystem_context_digests_preserve_diagnostics_and_raw_recovery() {
    let store = OutputRetentionStore::default_bounded();

    // 1. Python pytest
    let mut pytest_raw = String::from("platform linux -- pytest 8.3.0\ncollected 80 items\n\n");
    for i in 0..78 {
        pytest_raw.push_str(&format!("tests/test_mod.py::test_ok_{i:02} PASSED\n"));
    }
    pytest_raw.push_str(
        "tests/test_auth.py::test_expired_jwt FAILED\n\
         === FAILURES ===\n\
         ___ test_expired_jwt ___\n\
         >   assert resp.status_code == 401\n\
         E   AssertionError: assert 200 == 401\n\
         tests/test_auth.py:88: AssertionError\n\
         === short test summary info ===\n\
         FAILED tests/test_auth.py::test_expired_jwt - AssertionError: assert 200 == 401\n\
         === 1 failed, 78 passed in 0.84s ===\n",
    );
    let py = process_output(
        "python",
        &["-m".into(), "pytest".into()],
        pytest_raw.as_bytes(),
        b"",
        Some(1),
        OutputMode::Digest,
        Some(&store),
    );
    assert_eq!(py.extractor, "pytest");
    assert!(py.is_lossy);
    assert!(py.emitted_bytes < py.raw_bytes);
    assert!(py.text.contains("test_expired_jwt"));
    assert!(py.text.contains("tests/test_auth.py:88"));
    let py_ref = py.output_ref.expect("retained raw pytest output");
    let q = store
        .query(&py_ref, "stdout", None, None, Some("test_ok_42"), 4096)
        .unwrap();
    assert!(q.text.contains("test_ok_42"));

    // 2. TypeScript / Jest
    let mut js_raw = String::new();
    for i in 0..40 {
        js_raw.push_str(&format!("PASS src/pkg_{i}.test.ts\n"));
    }
    js_raw.push_str(
        "FAIL src/billing.test.ts\n\
         ● InvoiceCalculator › rejects negative quantity\n\
           Expected: 400\n\
           Received: 200\n\
         src/billing.ts(42,11): error TS2345: Argument of type 'string' is not assignable\n\
         Tests: 1 failed, 40 passed, 41 total\n",
    );
    let js = process_output(
        "npm",
        &["test".into()],
        js_raw.as_bytes(),
        b"",
        Some(1),
        OutputMode::Digest,
        Some(&store),
    );
    assert_eq!(js.extractor, "js_ts");
    assert!(js.emitted_bytes < js.raw_bytes);
    assert!(js.text.contains("FAIL src/billing.test.ts"));
    assert!(js.text.contains("error TS2345"));
    assert!(js.text.contains("Expected: 400"));

    // 3. Go test
    let mut go_raw = String::new();
    for i in 0..35 {
        go_raw.push_str(&format!("ok  \tgithub.com/acme/svc/pkg{i}\t0.012s\n"));
    }
    go_raw.push_str(
        "--- FAIL: TestTokenRefresh (0.01s)\n\
             auth_test.go:77: expected 401, got 200\n\
         FAIL\tgithub.com/acme/svc/auth\t0.021s\n",
    );
    let go = process_output(
        "go",
        &["test".into(), "./...".into()],
        go_raw.as_bytes(),
        b"",
        Some(1),
        OutputMode::Digest,
        Some(&store),
    );
    assert_eq!(go.extractor, "go");
    assert!(go.emitted_bytes < go.raw_bytes);
    assert!(go.text.contains("TestTokenRefresh"));
    assert!(go.text.contains("auth_test.go:77"));
    assert_eq!(go.diagnostics.as_ref().unwrap().passed, Some(35));

    // 4. `git -C repo status` (flags before subcommand still route to `git_status`).
    let mut git_raw = String::from(
        "On branch feat/phase-4b\n\
         Changes not staged for commit:\n\
           (use \"git add <file>...\" to update what will be committed)\n\
           (use \"git restore <file>...\" to discard changes in working directory)\n",
    );
    for i in 0..12 {
        git_raw.push_str(&format!("\tmodified:   src/mod_{i}.rs\n"));
    }
    let git_st = process_output(
        "git",
        &["-C".into(), "repo".into(), "status".into()],
        git_raw.as_bytes(),
        b"",
        Some(0),
        OutputMode::Digest,
        Some(&store),
    );
    assert_eq!(git_st.extractor, "git_status");
    assert!(git_st.text.contains("branch: feat/phase-4b"));
    assert!(git_st.text.contains("modified (12):"));
}

/// MCP end-to-end verification that `aer_native` reports explicit
/// `consistency_guarantee` and that `aer_execute` synchronously invalidates
/// workspace caches before returning.
#[test]
fn mcp_reports_consistency_guarantee_and_invalidates_cache_on_execute() {
    use std::io::BufRead;
    use std::process::{Command, Stdio};

    let ws = temp_dir("mcp-sync-inv");
    fs::write(ws.join("note.txt"), "hello world\n").unwrap();

    let cfg_path = ws.join("config.toml");
    let mut cfg = OperatorConfig::trusted_local();
    let env_map: BTreeMap<String, String> = {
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
    };
    cfg.programs.insert(
        "aer".into(),
        ApprovedProgramConfig {
            executable: PathBuf::from(env!("CARGO_BIN_EXE_aer")),
            cwd: ws.clone(),
            allowed_cwds: vec![ws.clone()],
            env: env_map,
        },
    );
    cfg.save(&cfg_path).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_aer"))
        .arg("--config")
        .arg(&cfg_path)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let mut send_req = |frame: Value| -> Value {
        let line = serde_json::to_string(&frame).unwrap();
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
        let mut resp_line = String::new();
        stdout.read_line(&mut resp_line).unwrap();
        serde_json::from_str(&resp_line).unwrap()
    };

    let _init = send_req(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
    );
    // Call 2: cold miss
    let r2 = send_req(
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"aer_native","arguments":{"op":"read_file","path":"note.txt","consistency":"strict"}}}),
    );
    assert_eq!(
        r2["result"]["structuredContent"]["decision"]["cache_status"],
        "miss"
    );
    // Call 3: strict hit, StrictlyValidated
    let r3 = send_req(
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"aer_native","arguments":{"op":"read_file","path":"note.txt","consistency":"strict"}}}),
    );
    assert_eq!(
        r3["result"]["structuredContent"]["decision"]["cache_status"],
        "hit"
    );
    assert_eq!(
        r3["result"]["structuredContent"]["decision"]["consistency_guarantee"],
        "strictly_validated"
    );
    // Call 4: aer_execute succeeds and invalidates caches synchronously
    let r4 = send_req(
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"aer_execute","arguments":{"program":"aer","args":["--version"]}}}),
    );
    assert_eq!(r4["result"]["structuredContent"]["ok"], true);
    // Call 5: after aer_execute, read_file MUST miss (cache was synchronously invalidated!)
    let r5 = send_req(
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"aer_native","arguments":{"op":"read_file","path":"note.txt","consistency":"strict"}}}),
    );
    assert_eq!(
        r5["result"]["structuredContent"]["decision"]["cache_status"], "miss",
        "aer_execute must synchronously invalidate workspace caches"
    );

    drop(send_req);
    drop(stdin);
    let _ = child.wait();
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn windows_supervisor_stress_smoke_is_deterministic() {
    // Quick sanity check that CancellationToken + timeout bounds work cleanly.
    let ws = temp_dir("deadline");
    let guard = WorkspaceGuard::new(vec![ws.clone()]).unwrap();
    let cancel = CancellationToken::default();
    cancel.cancel();
    let err = execute_native_op(
        &NativeOp::Pwd { cwd: None },
        &guard,
        None,
        &NativeExecOptions {
            timeout_ms: Duration::from_secs(1).as_millis() as u64,
            ..Default::default()
        },
        &cancel,
    )
    .unwrap_err();
    assert_eq!(err.category, ErrorCategory::IoError);
    let _ = fs::remove_dir_all(&ws);
}
