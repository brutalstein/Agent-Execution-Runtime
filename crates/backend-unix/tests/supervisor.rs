#![cfg(all(
    any(target_os = "linux", target_os = "macos"),
    feature = "test-fixtures"
))]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

use aer_backend_unix::{ConfigError, UnixBackend};
use aer_protocol::{
    AdmissionError, Isolation, Limits, Network, OperatorPolicy, Request, Requirements,
};
use aer_runtime::{
    AuthorizationError, CancellationToken, ExitReason, NotStarted, Outcome, Output, Receipt,
    Rejection, Runtime, Termination,
};

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "aer-unix-{}-{}",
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

fn backend(workspace: &Workspace) -> UnixBackend {
    UnixBackend::new(
        "fixture".into(),
        PathBuf::from(env!("CARGO_BIN_EXE_aer-unix-fixture")),
        workspace.0.clone(),
        vec![("AER_FIXTURE_VALUE".into(), "explicit".into())],
    )
    .unwrap()
}

fn policy() -> OperatorPolicy {
    OperatorPolicy {
        allow_trusted_local: true,
        allow_network_inherit: true,
        allow_cooperative_process_group: true,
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

fn capture(receipt: &Receipt) -> &aer_runtime::CapturedOutput {
    let Output::Captured(output) = receipt.output() else {
        panic!("expected native capture: {:?}", receipt.outcome());
    };
    output
}

#[test]
fn native_argv_round_trip() {
    let args = ["", "a b", "日本語", r#"a\"b"#, r"/path\", "$HOME", "; &"];
    let mut input = vec!["argv"];
    input.extend(args);
    let result = run(&input, 10_000, 4096);
    assert!(result.outcome().exited_zero(), "{result:?}");
    let mut expected = Vec::new();
    for arg in args {
        expected.extend_from_slice(&(arg.len() as u32).to_le_bytes());
        expected.extend_from_slice(arg.as_bytes());
    }
    assert_eq!(capture(&result).stdout(), expected);
    assert!(capture(&result).stderr().is_empty());
    assert!(capture(&result).is_lossless());
}

#[test]
fn native_nonzero_exit_and_binary_output() {
    let result = run(&["exit"], 10_000, 64);
    assert_eq!(
        result.outcome(),
        Outcome::Terminated(Termination::Exited(ExitReason::Code(7)))
    );
    assert_eq!(capture(&result).stdout(), [0, 255, 10]);
    assert_eq!(capture(&result).stderr(), [254, 0, 13]);
    assert!(capture(&result).is_lossless());
}

#[test]
fn native_signal_is_not_an_exit_code() {
    let result = run(&["signal"], 10_000, 64);
    assert_eq!(
        result.outcome(),
        Outcome::Terminated(Termination::Exited(ExitReason::Signal(libc::SIGTERM)))
    );
}

#[test]
fn explicit_environment_cwd_and_stdin_eof() {
    let result = run(&["environment"], 10_000, 64);
    assert!(result.outcome().exited_zero(), "{result:?}");
    assert!(capture(&result).is_lossless());
}

#[test]
fn combined_retention_budget_does_not_block_flood() {
    let result = run(&["flood"], 10_000, 1024);
    assert!(result.outcome().exited_zero(), "{result:?}");
    #[cfg(target_os = "linux")]
    assert_eq!(result.backend_id(), "aer-backend-unix-linux");
    #[cfg(target_os = "macos")]
    assert_eq!(result.backend_id(), "aer-backend-unix-darwin");
    assert_eq!(result.state(), aer_protocol::ExecutionState::Exited);
    assert_eq!(capture(&result).retained_bytes(), 1024);
    assert_eq!(capture(&result).stdout_total_bytes(), 64 * 4096);
    assert_eq!(capture(&result).stderr_total_bytes(), 64 * 4096);
    assert_eq!(capture(&result).discarded_bytes(), 128 * 4096 - 1024);
    assert!(capture(&result).truncated());
    assert!(capture(&result).streams_complete());
}

#[test]
fn real_timeout_terminates_group() {
    let started = Instant::now();
    let result = run(&["sleep"], 500, 64);
    assert_eq!(result.outcome(), Outcome::Terminated(Termination::TimedOut));
    assert!(started.elapsed() < Duration::from_secs(8));
    assert!(capture(&result).streams_complete());
}

#[test]
fn cancellation_after_start() {
    let workspace = Workspace::new();
    let path = workspace.0.join("child-ready");
    let token = CancellationToken::default();
    let observer = token.clone();
    let worker = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(8);
        while !path.exists() && Instant::now() < until {
            thread::sleep(Duration::from_millis(5));
        }
        let started = path.exists();
        observer.cancel();
        started
    });
    let result = Runtime::new(backend(&workspace), policy())
        .execute(request(&["ready-sleep"], 12_000, 64), &token)
        .unwrap();
    assert!(worker.join().unwrap());
    assert_eq!(
        result.outcome(),
        Outcome::Terminated(Termination::Cancelled)
    );
    assert!(capture(&result).streams_complete());
}

#[test]
fn root_exit_stops_descendant_and_closes_pipes() {
    let workspace = Workspace::new();
    let started = Instant::now();
    let result = Runtime::new(backend(&workspace), policy())
        .execute(
            request(&["descendant"], 10_000, 256),
            &CancellationToken::default(),
        )
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(8));
    assert!(capture(&result).streams_complete());
    let heartbeat = fs::read(workspace.0.join("heartbeat")).unwrap();
    thread::sleep(Duration::from_millis(250));
    assert_eq!(fs::read(workspace.0.join("heartbeat")).unwrap(), heartbeat);
    // Some hosts do not promptly reap orphan zombies. No positive
    // cleanup claim is made when the group remains observable.
    assert!(
        result.outcome().exited_zero()
            || matches!(
                result.outcome(),
                Outcome::Indeterminate(aer_runtime::Uncertainty::CleanupUnconfirmed)
            ),
        "{result:?}"
    );
    if result.outcome().exited_zero() {
        assert!(capture(&result).is_lossless());
    }
}

#[test]
fn cooperative_grant_is_required_and_isolation_is_refused() {
    let workspace = Workspace::new();
    let mut runtime = Runtime::new(
        backend(&workspace),
        OperatorPolicy {
            allow_cooperative_process_group: false,
            ..policy()
        },
    );
    assert_eq!(
        runtime
            .execute(request(&["exit"], 1000, 64), &CancellationToken::default())
            .unwrap_err(),
        Rejection::Admission(AdmissionError::ProcessTreeCleanupUnsupported)
    );
    let mut runtime = Runtime::new(backend(&workspace), policy());
    let mut restricted = request(&["exit"], 1000, 64);
    restricted.requirements.isolation = Isolation::Required;
    assert_eq!(
        runtime
            .execute(restricted, &CancellationToken::default())
            .unwrap_err(),
        Rejection::Admission(AdmissionError::ProcessTreeCleanupUnsupported)
    );
    let mut restricted = request(&["exit"], 1000, 64);
    restricted.requirements.network = Network::Deny;
    assert_eq!(
        runtime
            .execute(restricted, &CancellationToken::default())
            .unwrap_err(),
        Rejection::Admission(AdmissionError::NetworkDenyUnsupported)
    );
    let mut invalid = request(&["exit"], 1000, 64);
    invalid.program = "not-approved".into();
    assert_eq!(
        runtime
            .execute(invalid, &CancellationToken::default())
            .unwrap_err(),
        Rejection::Authorization(AuthorizationError::ProgramNotAllowed)
    );
}

#[test]
fn precancelled_request_never_starts() {
    let workspace = Workspace::new();
    let token = CancellationToken::default();
    token.cancel();
    let result = Runtime::new(backend(&workspace), policy())
        .execute(request(&["ready-sleep"], 1000, 64), &token)
        .unwrap();
    assert_eq!(result.outcome(), Outcome::NotStarted(NotStarted::Cancelled));
    assert!(!workspace.0.join("child-ready").exists());
}

#[test]
fn invalid_native_image_is_rejected_without_shell_fallback() {
    let workspace = Workspace::new();
    let path = workspace.0.join("script");
    fs::write(&path, b"echo unexpected > unexpected").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(
        UnixBackend::new("fixture".into(), path.clone(), workspace.0.clone(), vec![]),
        Err(ConfigError::InvalidExecutable)
    ));
    // A file with native magic but invalid contents must fail execve,
    // not be interpreted as a shell script.
    #[cfg(target_os = "linux")]
    fs::write(&path, b"\x7fELFbad\necho unexpected > unexpected\n").unwrap();
    #[cfg(target_os = "macos")]
    fs::write(
        &path,
        b"\xcf\xfa\xed\xfebad\necho unexpected > unexpected\n",
    )
    .unwrap();
    let configured = UnixBackend::new("fixture".into(), path, workspace.0.clone(), vec![]).unwrap();
    let result = Runtime::new(configured, policy())
        .execute(request(&[], 1000, 64), &CancellationToken::default())
        .unwrap();
    assert_eq!(
        result.outcome(),
        Outcome::NotStarted(NotStarted::SpawnFailed)
    );
    assert!(!workspace.0.join("unexpected").exists());
}

#[test]
fn repeated_short_exits_preserve_status_and_backend_reusability() {
    let workspace = Workspace::new();
    let mut runtime = Runtime::new(backend(&workspace), policy());
    let token = CancellationToken::default();
    for i in 0..32 {
        let result = runtime
            .execute(request(&["exit"], 1000, 64), &token)
            .unwrap();
        assert_eq!(
            result.outcome(),
            Outcome::Terminated(Termination::Exited(ExitReason::Code(7))),
            "iteration {i}: {result:?}"
        );
        assert!(capture(&result).is_lossless());
        assert_eq!(capture(&result).stdout(), [0, 255, 10]);
        assert_eq!(capture(&result).stderr(), [254, 0, 13]);
    }
}

#[test]
fn cancelling_one_group_does_not_interrupt_an_independent_group() {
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
                .execute(request(&["ready-sleep"], 12_000, 64), &token)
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
            assert!(Instant::now() < until, "both groups must be running");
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
            "unrelated group was interrupted"
        );
        fs::write(second_release, b"release").unwrap();
        let second_result = second_worker.join().unwrap();
        assert!(second_result.outcome().exited_zero(), "{second_result:?}");
        assert_eq!(capture(&second_result).stdout(), b"independent\n");
        assert!(capture(&second_result).is_lossless());
    });
}

#[test]
fn native_child_is_its_own_session_and_group_leader() {
    let result = run(&["session"], 10_000, 64);
    assert!(result.outcome().exited_zero(), "{result:?}");
    assert_eq!(capture(&result).stdout(), b"own-session\n");
    assert!(capture(&result).is_lossless());
}

#[test]
fn removed_working_directory_refuses_launch_and_keeps_runtime_usable() {
    let workspace = Workspace::new();
    let cwd = workspace.0.join("removable-cwd");
    fs::create_dir(&cwd).unwrap();
    let config = UnixBackend::new(
        "fixture".into(),
        PathBuf::from(env!("CARGO_BIN_EXE_aer-unix-fixture")),
        cwd.clone(),
        vec![],
    )
    .unwrap();
    // Remove the canonical directory after configuration so the actual
    // platform launch path, not constructor validation, sees the error.
    let canonical = fs::canonicalize(&cwd).unwrap();
    fs::remove_dir(&cwd).unwrap();
    let mut runtime = Runtime::new(config, policy());
    let token = CancellationToken::default();
    let result = runtime
        .execute(request(&["argv", "not-started"], 10_000, 64), &token)
        .unwrap();
    assert_eq!(
        result.outcome(),
        Outcome::NotStarted(NotStarted::SpawnFailed)
    );
    assert!(matches!(result.output(), Output::Unavailable));
    fs::create_dir(&canonical).unwrap();
    let result = runtime
        .execute(request(&["session"], 10_000, 64), &token)
        .unwrap();
    assert!(result.outcome().exited_zero(), "{result:?}");
    assert_eq!(capture(&result).stdout(), b"own-session\n");
}

#[test]
fn multi_program_allowlist_routes_independently_and_rejects_duplicates() {
    let first = Workspace::new();
    let second = Workspace::new();
    fs::write(first.0.join("cwd-marker"), b"ws-one").unwrap();
    fs::write(second.0.join("cwd-marker"), b"ws-two").unwrap();
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_aer-unix-fixture"));
    let configured = UnixBackend::new(
        "tool-a".into(),
        exe.clone(),
        first.0.clone(),
        vec![("AER_FIXTURE_VALUE".into(), "alpha".into())],
    )
    .unwrap()
    .approve(
        "tool-b".into(),
        exe.clone(),
        second.0.clone(),
        vec![("AER_FIXTURE_VALUE".into(), "beta".into())],
    )
    .unwrap();

    let duplicate = UnixBackend::new("tool-a".into(), exe.clone(), first.0.clone(), vec![])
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
            String::from_utf8_lossy(capture(&receipt).stdout()).trim(),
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

#[cfg(target_os = "linux")]
#[test]
fn invalid_resource_group_parent_is_refused() {
    let workspace = Workspace::new();
    let limits = aer_backend_unix::ResourceLimits::new(100, 64 * 1024 * 1024, 4).unwrap();
    for invalid in ["/sys/fs/cgroup", "/tmp", "relative"] {
        let result = backend(&workspace).with_resource_group(PathBuf::from(invalid), limits);
        assert!(matches!(result, Err(ConfigError::InvalidResourceGroup)));
    }
}
