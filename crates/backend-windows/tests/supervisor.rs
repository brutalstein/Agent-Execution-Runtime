#![cfg(all(windows, feature = "test-fixtures"))]

use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

use aer_backend_windows::{ConfigError, JobLimits, WindowsBackend};
use aer_protocol::{
    AdmissionError, Isolation, Limits, Network, OperatorPolicy, Request, Requirements,
};
use aer_runtime::{
    AuthorizationError, CancellationToken, CleanupEvidence, ConfigStatus, ExitReason,
    MetricObservation, NotStarted, Outcome, Output, Receipt, Rejection, Runtime, Termination,
};

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "aer-native-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("cwd-marker"), b"marker").unwrap();
        Self(path)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn backend(workspace: &Workspace) -> WindowsBackend {
    WindowsBackend::new(
        "fixture".into(),
        PathBuf::from(env!("CARGO_BIN_EXE_aer-windows-fixture")),
        workspace.0.clone(),
        vec![
            ("SystemRoot".into(), std::env::var("SystemRoot").unwrap()),
            ("AER_FIXTURE_VALUE".into(), "explicit".into()),
        ],
    )
    .unwrap()
}

fn policy() -> OperatorPolicy {
    OperatorPolicy {
        allow_trusted_local: true,
        allow_network_inherit: true,
        allow_cooperative_process_group: false,
    }
}

fn request(args: &[&str], timeout_ms: u64, output_bytes: usize) -> Request {
    Request {
        program: "fixture".into(),
        args: args.iter().map(|s| (*s).into()).collect(),
        requirements: Requirements {
            isolation: Isolation::TrustedLocal,
            network: Network::Inherit,
        },
        limits: Limits {
            timeout_ms,
            output_bytes,
        },
    }
}

fn run(args: &[&str], timeout_ms: u64, output_bytes: usize) -> Receipt {
    let workspace = Workspace::new();
    Runtime::new(backend(&workspace), policy())
        .execute(
            request(args, timeout_ms, output_bytes),
            &CancellationToken::default(),
        )
        .unwrap()
}

fn captured(receipt: &Receipt) -> &aer_runtime::CapturedOutput {
    let Output::Captured(output) = receipt.output() else {
        panic!("native output unavailable: {:?}", receipt.outcome());
    };
    output
}

#[test]
fn real_argv_round_trip() {
    let args = ["", "a b", "日本語", r#"a\"b"#, r"C:\path\", "%PATH%", "; &"];
    let mut input = vec!["argv"];
    input.extend(args);
    let result = run(&input, 10_000, 65_536);
    assert!(result.outcome().exited_zero(), "{result:?}");
    let mut expected = Vec::new();
    for arg in args {
        expected.extend_from_slice(&(arg.len() as u32).to_le_bytes());
        expected.extend_from_slice(arg.as_bytes());
    }
    let output = captured(&result);
    assert_eq!(output.stdout(), expected);
    assert!(output.stderr().is_empty());
    assert!(output.is_lossless());
}

#[test]
fn real_nonzero_exit_and_binary_streams() {
    let result = run(&["exit"], 10_000, 64);
    assert_eq!(
        result.outcome(),
        Outcome::Terminated(Termination::Exited(ExitReason::Code(7)))
    );
    let output = captured(&result);
    assert_eq!(output.stdout(), [0, 255, 10]);
    assert_eq!(output.stderr(), [254, 0, 13]);
    assert!(output.is_lossless());
}

#[test]
fn explicit_environment_cwd_and_closed_stdin() {
    let result = run(&["environment"], 10_000, 4096);
    assert!(result.outcome().exited_zero(), "{result:?}");
    assert!(captured(&result).is_lossless());
}

#[test]
fn output_flood_is_drained_with_one_retention_budget() {
    let result = run(&["flood"], 10_000, 1024);
    assert!(result.outcome().exited_zero(), "{result:?}");
    assert_eq!(result.backend_id(), "aer-backend-windows");
    assert_eq!(result.state(), aer_protocol::ExecutionState::Exited);
    let output = captured(&result);
    assert_eq!(output.retained_bytes(), 1024);
    assert_eq!(output.stdout_total_bytes(), 64 * 4096);
    assert_eq!(output.stderr_total_bytes(), 64 * 4096);
    assert_eq!(output.discarded_bytes(), 128 * 4096 - 1024);
    assert!(output.truncated());
    assert!(output.streams_complete());
}

#[test]
fn real_timeout_kills_job() {
    let started = Instant::now();
    let result = run(&["sleep"], 500, 64);
    assert_eq!(result.outcome(), Outcome::Terminated(Termination::TimedOut));
    assert!(started.elapsed() < Duration::from_secs(8));
    assert!(captured(&result).streams_complete());
}

#[test]
fn cancellation_after_child_has_started() {
    let workspace = Workspace::new();
    let marker = workspace.0.join("child-ready");
    let token = CancellationToken::default();
    let observer = token.clone();
    let observed = marker.clone();
    let worker = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(8);
        while !observed.exists() && Instant::now() < until {
            thread::sleep(Duration::from_millis(5));
        }
        let ready = observed.exists();
        observer.cancel();
        ready
    });
    let mut runtime = Runtime::new(backend(&workspace), policy());
    let result = runtime
        .execute(
            request(&["ready-sleep", marker.to_str().unwrap()], 12_000, 64),
            &token,
        )
        .unwrap();
    assert!(
        worker.join().unwrap(),
        "child never reached its ready marker"
    );
    assert_eq!(
        result.outcome(),
        Outcome::Terminated(Termination::Cancelled)
    );
    assert!(captured(&result).streams_complete());
}

#[test]
fn descendant_holding_pipes_is_cleaned_up_on_root_exit() {
    let started = Instant::now();
    let result = run(&["descendant"], 10_000, 256);
    assert!(result.outcome().exited_zero(), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(8));
    let output = captured(&result);
    assert!(output.is_lossless());
    assert!(
        String::from_utf8_lossy(output.stdout())
            .trim()
            .parse::<u32>()
            .is_ok()
    );
}

#[test]
fn unapproved_program_and_platform_limits_are_rejected() {
    let workspace = Workspace::new();
    let mut runtime = Runtime::new(backend(&workspace), policy());
    let mut invalid = request(&["exit"], 1000, 64);
    invalid.program = "unapproved".into();
    assert_eq!(
        runtime
            .execute(invalid, &CancellationToken::default())
            .unwrap_err(),
        Rejection::Authorization(AuthorizationError::ProgramNotAllowed)
    );
    let mut large = request(&[], 1000, 64);
    large.args = vec!["x".repeat(8192); 5];
    assert_eq!(
        runtime
            .execute(large, &CancellationToken::default())
            .unwrap_err(),
        Rejection::Authorization(AuthorizationError::ArgumentsUnsupported)
    );
}

#[test]
fn native_backend_never_claims_isolation_or_network_denial() {
    let workspace = Workspace::new();
    let mut runtime = Runtime::new(backend(&workspace), policy());
    let mut restricted = request(&["exit"], 1000, 64);
    restricted.requirements.isolation = Isolation::Required;
    assert_eq!(
        runtime
            .execute(restricted, &CancellationToken::default())
            .unwrap_err(),
        Rejection::Admission(AdmissionError::FilesystemIsolationUnsupported)
    );
    let mut restricted = request(&["exit"], 1000, 64);
    restricted.requirements.network = Network::Deny;
    assert_eq!(
        runtime
            .execute(restricted, &CancellationToken::default())
            .unwrap_err(),
        Rejection::Admission(AdmissionError::NetworkDenyUnsupported)
    );
}

#[test]
fn precancelled_request_does_not_launch() {
    let workspace = Workspace::new();
    let marker = workspace.0.join("unexpected");
    let token = CancellationToken::default();
    token.cancel();
    let result = Runtime::new(backend(&workspace), policy())
        .execute(
            request(&["ready-sleep", marker.to_str().unwrap()], 1000, 64),
            &token,
        )
        .unwrap();
    assert_eq!(result.outcome(), Outcome::NotStarted(NotStarted::Cancelled));
    assert!(!marker.exists());
}

#[test]
fn relative_executable_path_is_refused() {
    let workspace = Workspace::new();
    assert!(matches!(
        WindowsBackend::new(
            "fixture".into(),
            "relative.exe".into(),
            workspace.0.clone(),
            vec![]
        ),
        Err(ConfigError::InvalidExecutable)
    ));
}

#[test]
fn active_process_quota_has_positive_and_negative_controls() {
    for (limit, expected) in [(2, "allowed"), (1, "denied")] {
        let workspace = Workspace::new();
        let backend =
            backend(&workspace).with_job_limits(JobLimits::new(limit, 512 * 1024 * 1024).unwrap());
        let result = Runtime::new(backend, policy())
            .execute(
                request(&["process-quota"], 10_000, 256),
                &CancellationToken::default(),
            )
            .unwrap();
        assert!(result.outcome().exited_zero(), "{result:?}");
        let output = captured(&result);
        assert!(output.is_lossless());
        assert_eq!(String::from_utf8_lossy(output.stdout()).trim(), expected);
        assert_eq!(workspace.0.join("quota-child-ran").exists(), limit == 2);
    }
}

#[test]
fn committed_memory_quota_has_positive_and_negative_controls() {
    for (mib, expected) in [(512, "allowed"), (64, "denied")] {
        let workspace = Workspace::new();
        let backend =
            backend(&workspace).with_job_limits(JobLimits::new(4, mib * 1024 * 1024).unwrap());
        let result = Runtime::new(backend, policy())
            .execute(
                request(&["memory-quota"], 10_000, 256),
                &CancellationToken::default(),
            )
            .unwrap();
        assert!(result.outcome().exited_zero(), "{result:?}");
        let output = captured(&result);
        assert!(output.is_lossless());
        assert_eq!(String::from_utf8_lossy(output.stdout()).trim(), expected);
    }
}

#[test]
fn root_and_descendant_are_independently_observed_terminated() {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };

    for cancel in [false, true].into_iter().cycle().take(8) {
        let workspace = Workspace::new();
        let path = workspace.0.clone();
        let token = CancellationToken::default();
        let observer_token = token.clone();
        let observer = thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(8);
            let record = loop {
                if let Ok(record) = fs::read_to_string(path.join("tree-pids")) {
                    break record;
                }
                assert!(Instant::now() < until, "fixture never published live PIDs");
                thread::sleep(Duration::from_millis(5));
            };
            let pids: Vec<u32> = record
                .split_whitespace()
                .map(|s| s.parse().unwrap())
                .collect();
            assert_eq!(pids.len(), 2);
            assert_ne!(pids[0], pids[1]);
            let handles: Vec<OwnedHandle> = pids
                .into_iter()
                .map(|pid| {
                    // SAFETY: synchronize-only handle to a live test fixture.
                    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
                    assert!(!handle.is_null());
                    // SAFETY: OpenProcess returned a fresh owned handle.
                    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
                    // SAFETY: live handle and zero-duration wait.
                    assert_eq!(
                        unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) },
                        WAIT_TIMEOUT
                    );
                    handle
                })
                .collect();
            if cancel {
                observer_token.cancel();
            } else {
                fs::write(path.join("release-tree"), b"release").unwrap();
            }
            handles
        });
        let result = Runtime::new(backend(&workspace), policy())
            .execute(request(&["observed-tree"], 12_000, 256), &token)
            .unwrap();
        let handles = observer.join().unwrap();
        if cancel {
            assert_eq!(
                result.outcome(),
                Outcome::Terminated(Termination::Cancelled)
            );
        } else {
            assert!(result.outcome().exited_zero(), "{result:?}");
        }
        assert!(captured(&result).streams_complete());
        for handle in handles {
            // SAFETY: independently retained handles prevent PID reuse;
            // zero-duration wait requires no extra cleanup grace.
            assert_eq!(
                unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) },
                WAIT_OBJECT_0,
                "independently observed member still unsignaled after return; cancel={cancel}"
            );
        }
    }
}

#[test]
fn removed_executable_reports_known_nonexecution() {
    let workspace = Workspace::new();
    let executable = workspace.0.join("gone.exe");
    fs::copy(env!("CARGO_BIN_EXE_aer-windows-fixture"), &executable).unwrap();
    let configured = WindowsBackend::new(
        "fixture".into(),
        executable.clone(),
        workspace.0.clone(),
        vec![],
    )
    .unwrap();
    fs::remove_file(executable).unwrap();
    let result = Runtime::new(configured, policy())
        .execute(request(&["exit"], 1000, 64), &CancellationToken::default())
        .unwrap();
    assert_eq!(
        result.outcome(),
        Outcome::NotStarted(NotStarted::SpawnFailed)
    );
    assert!(matches!(result.output(), Output::Unavailable));
}

#[test]
fn multi_program_allowlist_routes_independently_and_rejects_duplicates() {
    let first = Workspace::new();
    let second = Workspace::new();
    fs::write(first.0.join("cwd-marker"), b"ws-one").unwrap();
    fs::write(second.0.join("cwd-marker"), b"ws-two").unwrap();
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_aer-windows-fixture"));
    let sysroot = std::env::var("SystemRoot").unwrap();
    let configured = WindowsBackend::new(
        "tool-a".into(),
        exe.clone(),
        first.0.clone(),
        vec![
            ("SystemRoot".into(), sysroot.clone()),
            ("AER_FIXTURE_VALUE".into(), "alpha".into()),
        ],
    )
    .unwrap()
    .approve(
        "tool-b".into(),
        exe.clone(),
        second.0.clone(),
        vec![
            ("SystemRoot".into(), sysroot.clone()),
            ("AER_FIXTURE_VALUE".into(), "beta".into()),
        ],
    )
    .unwrap();

    // Duplicate alias must fail closed without mutating policy.
    let duplicate = WindowsBackend::new(
        "tool-a".into(),
        exe.clone(),
        first.0.clone(),
        vec![("SystemRoot".into(), sysroot.clone())],
    )
    .unwrap()
    .approve("tool-a".into(), exe, second.0.clone(), vec![]);
    assert!(matches!(duplicate, Err(ConfigError::DuplicateAlias)));

    let mut runtime = Runtime::new(configured, policy());
    let token = CancellationToken::default();
    for (alias, expected) in [("tool-a", "alpha:ws-one"), ("tool-b", "beta:ws-two")] {
        let mut req = request(&["env-tag"], 10_000, 256);
        req.program = alias.into();
        let receipt = runtime.execute(req, &token).unwrap();
        assert!(receipt.outcome().exited_zero(), "{receipt:?}");
        assert_eq!(
            String::from_utf8_lossy(captured(&receipt).stdout()).trim(),
            expected
        );
    }
    let mut denied = request(&["env-tag"], 10_000, 256);
    denied.program = "tool-c".into();
    assert_eq!(
        runtime.execute(denied, &token).unwrap_err(),
        Rejection::Authorization(AuthorizationError::ProgramNotAllowed)
    );
}

#[test]
fn cpu_rate_hard_cap_configures_and_runs_bounded_workload() {
    let workspace = Workspace::new();
    let limits = JobLimits::new(4, 256 * 1024 * 1024)
        .unwrap()
        .with_cpu_rate_percent(25)
        .unwrap();
    let configured = backend(&workspace).with_job_limits(limits);
    assert_eq!(configured.job_limits().cpu_rate_percent(), Some(25));
    let receipt = Runtime::new(configured, policy())
        .execute(
            request(&["cpu-burn"], 10_000, 256),
            &CancellationToken::default(),
        )
        .unwrap();
    assert!(receipt.outcome().exited_zero(), "{receipt:?}");
    let out = String::from_utf8_lossy(captured(&receipt).stdout());
    assert!(out.trim().parse::<u64>().is_ok());
}

#[test]
fn cancelling_one_job_does_not_interrupt_an_independent_job() {
    let first = Workspace::new();
    let second = Workspace::new();
    let first_ready = first.0.join("child-ready");
    let second_ready = second.0.join("child-ready");
    let second_release = second.0.join("release");
    let token = CancellationToken::default();
    let cancel = token.clone();
    thread::scope(|scope| {
        let first_worker = scope.spawn(|| {
            Runtime::new(backend(&first), policy())
                .execute(
                    request(&["ready-sleep", first_ready.to_str().unwrap()], 12_000, 64),
                    &token,
                )
                .unwrap()
        });
        let second_worker = scope.spawn(|| {
            Runtime::new(backend(&second), policy())
                .execute(
                    request(&["gate-exit"], 12_000, 64),
                    &CancellationToken::default(),
                )
                .unwrap()
        });
        let until = Instant::now() + Duration::from_secs(5);
        while !first_ready.is_file() || !second_ready.is_file() {
            assert!(Instant::now() < until, "both jobs must be running");
            thread::sleep(Duration::from_millis(5));
        }
        cancel.cancel();
        let first_result = first_worker.join().unwrap();
        assert_eq!(
            first_result.outcome(),
            Outcome::Terminated(Termination::Cancelled)
        );
        assert!(
            !second_worker.is_finished(),
            "unrelated job was interrupted"
        );
        fs::write(second_release, b"release").unwrap();
        let second_result = second_worker.join().unwrap();
        assert!(second_result.outcome().exited_zero(), "{second_result:?}");
        assert_eq!(captured(&second_result).stdout(), b"independent\n");
        assert!(captured(&second_result).is_lossless());
    });
}

#[test]
fn resource_evidence_reports_configured_limits_and_partial_windows_metrics() {
    let workspace = Workspace::new();
    let limits = JobLimits::new(8, 256 * 1024 * 1024)
        .unwrap()
        .with_cpu_rate_percent(50)
        .unwrap();
    let configured = backend(&workspace).with_job_limits(limits);
    let mut runtime = Runtime::new(configured, policy());
    let token = CancellationToken::default();

    // Normal execution records configured limits and partial Windows CPU accounting.
    let receipt = runtime
        .execute(request(&["cpu-burn"], 10_000, 256), &token)
        .unwrap();
    assert!(receipt.outcome().exited_zero(), "{receipt:?}");
    assert_eq!(receipt.cleanup(), CleanupEvidence::Confirmed);
    assert_eq!(receipt.resources().config_status, ConfigStatus::Configured);
    assert_eq!(
        receipt.resources().configured.unwrap().cpu_rate_percent,
        Some(50)
    );
    assert_eq!(
        receipt.resources().configured.unwrap().memory_bytes,
        Some(256 * 1024 * 1024)
    );
    assert_eq!(receipt.resources().configured.unwrap().max_tasks, Some(8));
    let MetricObservation::Partial(metrics) = receipt.resources().observed else {
        panic!(
            "expected partial Windows job metrics, got {:?}",
            receipt.resources().observed
        );
    };
    assert!(metrics.cpu_usage_us.is_some());
    // Unsupported Linux-only counters must remain None, never fabricated as zero.
    assert_eq!(metrics.memory_oom_kill_events, None);
    assert_eq!(metrics.pids_max_events, None);
    assert_eq!(metrics.cpu_throttled_periods, None);

    // Pre-cancellation reports requested limits, NotRequested config, and Unavailable metrics.
    let cancelled = CancellationToken::default();
    cancelled.cancel();
    let pre = runtime
        .execute(request(&["exit"], 10_000, 64), &cancelled)
        .unwrap();
    assert_eq!(pre.outcome(), Outcome::NotStarted(NotStarted::Cancelled));
    assert_eq!(pre.cleanup(), CleanupEvidence::NotApplicable);
    assert_eq!(pre.resources().config_status, ConfigStatus::NotRequested);
    assert_eq!(pre.resources().configured, None);
    assert_eq!(pre.resources().observed, MetricObservation::Unavailable);
    assert!(!runtime.backend().is_quarantined());
}

#[test]
fn repeated_execution_succeeds_after_recoverable_spawn_failure_and_cancellation() {
    let workspace = Workspace::new();
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_aer-windows-fixture"));
    let gone = workspace.0.join("vanished.exe");
    fs::copy(&exe, &gone).unwrap();
    let sysroot = std::env::var("SystemRoot").unwrap();
    let configured = WindowsBackend::new(
        "good".into(),
        exe,
        workspace.0.clone(),
        vec![
            ("SystemRoot".into(), sysroot.clone()),
            ("AER_FIXTURE_VALUE".into(), "ok".into()),
        ],
    )
    .unwrap()
    .approve(
        "gone".into(),
        gone.clone(),
        workspace.0.clone(),
        vec![("SystemRoot".into(), sysroot)],
    )
    .unwrap();
    fs::remove_file(&gone).unwrap();

    let mut runtime = Runtime::new(configured, policy());
    let live = CancellationToken::default();
    let cancelled = CancellationToken::default();
    cancelled.cancel();

    for _ in 0..4 {
        let mut fail_req = request(&["exit"], 10_000, 64);
        fail_req.program = "gone".into();
        let failed = runtime.execute(fail_req, &live).unwrap();
        assert_eq!(
            failed.outcome(),
            Outcome::NotStarted(NotStarted::SpawnFailed)
        );
        assert_eq!(failed.cleanup(), CleanupEvidence::NotApplicable);
        assert!(!runtime.backend().is_quarantined());

        let mut cancel_req = request(&["exit"], 10_000, 64);
        cancel_req.program = "good".into();
        let stopped = runtime.execute(cancel_req, &cancelled).unwrap();
        assert_eq!(
            stopped.outcome(),
            Outcome::NotStarted(NotStarted::Cancelled)
        );
        assert!(!runtime.backend().is_quarantined());

        let mut ok_req = request(&["env-tag"], 10_000, 256);
        ok_req.program = "good".into();
        let ok = runtime.execute(ok_req, &live).unwrap();
        assert!(ok.outcome().exited_zero(), "{ok:?}");
        assert_eq!(ok.cleanup(), CleanupEvidence::Confirmed);
        assert_eq!(
            String::from_utf8_lossy(captured(&ok).stdout()).trim(),
            "ok:marker"
        );
    }
}

#[test]
fn repeated_concurrent_independent_jobs_preserve_isolation_and_receipts() {
    use std::sync::Barrier;

    for wave in 0..4 {
        let barrier = Barrier::new(3);
        let workspaces: Vec<Workspace> = (0..3)
            .map(|idx| {
                let ws = Workspace::new();
                fs::write(ws.0.join("cwd-marker"), format!("w{wave}-{idx}")).unwrap();
                ws
            })
            .collect();
        thread::scope(|scope| {
            let handles: Vec<_> = workspaces
                .iter()
                .enumerate()
                .map(|(idx, ws)| {
                    let barrier = &barrier;
                    scope.spawn(move || {
                        let exe = PathBuf::from(env!("CARGO_BIN_EXE_aer-windows-fixture"));
                        let configured = WindowsBackend::new(
                            "fixture".into(),
                            exe,
                            ws.0.clone(),
                            vec![
                                ("SystemRoot".into(), std::env::var("SystemRoot").unwrap()),
                                ("AER_FIXTURE_VALUE".into(), format!("t{idx}")),
                            ],
                        )
                        .unwrap();
                        barrier.wait();
                        let receipt = Runtime::new(configured, policy())
                            .execute(
                                request(&["env-tag"], 10_000, 256),
                                &CancellationToken::default(),
                            )
                            .unwrap();
                        (idx, receipt)
                    })
                })
                .collect();
            for handle in handles {
                let (idx, receipt) = handle.join().unwrap();
                assert!(receipt.outcome().exited_zero(), "{receipt:?}");
                assert_eq!(receipt.cleanup(), CleanupEvidence::Confirmed);
                assert_eq!(
                    String::from_utf8_lossy(captured(&receipt).stdout()).trim(),
                    format!("t{idx}:w{wave}-{idx}")
                );
            }
        });
    }
}
