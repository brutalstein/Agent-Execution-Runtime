#![cfg(all(any(target_os = "linux", target_os = "macos"), feature = "test-fixtures"))]

// Dedicated process: intentionally inheritable descriptors belong only
// to this test. The negative probe never accesses real user data.
use std::{
    fs::{self, File},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::PathBuf,
    process::Command,
};

use aer_backend_unix::UnixBackend;
use aer_protocol::{Isolation, Limits, Network, OperatorPolicy, Request, Requirements};
use aer_runtime::{CancellationToken, ExitReason, Outcome, Output, Runtime, Termination};

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn inheritable_copy(source: &impl AsRawFd, minimum: libc::c_int) -> OwnedFd {
    // SAFETY: live borrowed descriptor. F_DUPFD creates an independent
    // descriptor without CLOEXEC, intentionally for this regression.
    let fd = unsafe { libc::fcntl(source.as_raw_fd(), libc::F_DUPFD, minimum) };
    assert!(fd >= minimum, "{}", std::io::Error::last_os_error());
    // SAFETY: the returned descriptor is newly owned by this function.
    unsafe { OwnedFd::from_raw_fd(fd) }
}

fn flags(fd: &OwnedFd) -> libc::c_int {
    // SAFETY: live owned descriptor; F_GETFD is non-mutating.
    let result = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
    assert_ne!(result, -1, "{}", std::io::Error::last_os_error());
    result
}

#[test]
fn ambient_file_and_socket_descriptors_are_not_inherited() {
    let workspace =
        Workspace(std::env::temp_dir().join(format!("aer-inherit-{}", std::process::id())));
    fs::create_dir(&workspace.0).unwrap();
    let file = File::create(workspace.0.join("synthetic-file")).unwrap();
    let (socket, _peer) = UnixStream::pair().unwrap();
    let file_fd = inheritable_copy(&file, 64);
    let socket_fd = inheritable_copy(&socket, 128);
    assert_eq!(flags(&file_fd) & libc::FD_CLOEXEC, 0);
    assert_eq!(flags(&socket_fd) & libc::FD_CLOEXEC, 0);

    let fixture = PathBuf::from(env!("CARGO_BIN_EXE_aer-unix-fixture"));
    let args = vec![
        "fd-probe".into(),
        file_fd.as_raw_fd().to_string(),
        socket_fd.as_raw_fd().to_string(),
    ];

    // Positive control: the same fixture observes both descriptors when
    // started by a plain host Command without the AER boundary.
    let mut command = Command::new(&fixture);
    command
        .args(&args)
        .env_clear()
        .current_dir(&workspace.0);
    // Force the ordinary fork/exec path for the positive control rather
    // than relying on a particular std posix_spawn optimization.
    // SAFETY: the child callback performs no operations.
    unsafe { command.pre_exec(|| Ok(())) };
    let control = command.output().unwrap();
    assert!(control.status.success());
    assert_eq!(control.stdout, b"open\nopen\n");
    assert!(control.stderr.is_empty());

    let config = UnixBackend::new("fixture".into(), fixture, workspace.0.clone(), vec![]).unwrap();
    let mut runtime = Runtime::new(
        config,
        OperatorPolicy {
            allow_trusted_local: true,
            allow_network_inherit: true,
            allow_cooperative_process_group: true,
        },
    );
    let token = CancellationToken::default();
    for _ in 0..8 {
        let result = runtime
            .execute(
                Request {
                    program: "fixture".into(),
                    args: args.clone(),
                    requirements: Requirements {
                        isolation: Isolation::TrustedLocal,
                        network: Network::Inherit,
                    },
                    limits: Limits {
                        timeout_ms: 10_000,
                        output_bytes: 256,
                    },
                },
                &token,
            )
            .unwrap();
        assert_eq!(
            result.outcome(),
            Outcome::Terminated(Termination::Exited(ExitReason::Code(0)))
        );
        let Output::Captured(output) = result.output() else {
            panic!("missing native output");
        };
        assert!(output.is_lossless());
        assert_eq!(output.stdout(), b"closed\nclosed\n");
        assert!(output.stderr().is_empty());
        // Marking the child's table must not mutate parent flags or close
        // parent resources.
        assert_eq!(flags(&file_fd) & libc::FD_CLOEXEC, 0);
        assert_eq!(flags(&socket_fd) & libc::FD_CLOEXEC, 0);
    }
}
