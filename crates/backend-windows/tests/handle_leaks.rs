#![cfg(all(windows, feature = "test-fixtures"))]
// Single-test binary so other test workers cannot change its handle count.

use std::{fs, path::PathBuf};

use aer_backend_windows::WindowsBackend;
use aer_protocol::{Isolation, Limits, Network, OperatorPolicy, Request, Requirements};
use aer_runtime::{CancellationToken, NotStarted, Outcome, Runtime, Termination};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn count_handles() -> u32 {
    let mut count = 0;
    // SAFETY: current-process pseudo handle is not owned; count is writable.
    assert_ne!(
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) },
        0
    );
    count
}

fn configured(executable: PathBuf, cwd: PathBuf) -> Runtime<WindowsBackend> {
    let backend = WindowsBackend::new(
        "fixture".into(),
        executable,
        cwd,
        vec![("SystemRoot".into(), std::env::var("SystemRoot").unwrap())],
    )
    .unwrap();
    Runtime::new(
        backend,
        OperatorPolicy {
            allow_trusted_local: true,
            allow_network_inherit: true,
            allow_cooperative_process_group: false,
        },
    )
}

fn request() -> Request {
    Request {
        program: "fixture".into(),
        args: vec!["argv".into(), "handle-probe".into()],
        requirements: Requirements {
            isolation: Isolation::TrustedLocal,
            network: Network::Inherit,
        },
        limits: Limits {
            timeout_ms: 10_000,
            output_bytes: 64,
        },
    }
}

#[test]
fn repeated_success_and_spawn_failure_do_not_leak_handles() {
    let workspace =
        Workspace(std::env::temp_dir().join(format!("aer-handles-{}", std::process::id())));
    fs::create_dir(&workspace.0).unwrap();
    let fixture = PathBuf::from(env!("CARGO_BIN_EXE_aer-windows-fixture"));
    let missing = workspace.0.join("missing.exe");
    fs::copy(&fixture, &missing).unwrap();
    let mut good = configured(fixture, workspace.0.clone());
    let mut bad = configured(missing.clone(), workspace.0.clone());
    fs::remove_file(missing).unwrap();
    let token = CancellationToken::default();
    let mut cycle = || {
        assert!(
            good.execute(request(), &token)
                .unwrap()
                .outcome()
                .exited_zero()
        );
        assert_eq!(
            bad.execute(request(), &token).unwrap().outcome(),
            Outcome::NotStarted(NotStarted::SpawnFailed)
        );
    };
    for _ in 0..3 {
        cycle();
    }
    let before = count_handles();
    for _ in 0..32 {
        cycle();
    }
    // Also verify live timeout cleanup does not leak process, thread, job,
    // or pipe handles.
    for _ in 0..4 {
        let marker = workspace.0.join("timeout-ready");
        if marker.exists() {
            fs::remove_file(&marker).unwrap();
        }
        let mut req = request();
        req.args = vec!["ready-sleep".into(), marker.to_str().unwrap().into()];
        req.limits.timeout_ms = 500;
        let receipt = good.execute(req, &token).unwrap();
        assert!(marker.is_file(), "timeout must exercise a launched process");
        assert_eq!(
            receipt.outcome(),
            Outcome::Terminated(Termination::TimedOut)
        );
    }
    let after = count_handles();
    assert_eq!(
        after, before,
        "handle count changed across 68 supervised attempts"
    );
}
