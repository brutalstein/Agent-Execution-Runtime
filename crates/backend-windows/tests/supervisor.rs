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
    AuthorizationError, CancellationToken, ExitReason, NotStarted, Outcome, Output, Receipt,
    Rejection, Runtime, Termination,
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
    let output = captured(&result);
    assert_eq!(output.retained_bytes(), 1024);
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
