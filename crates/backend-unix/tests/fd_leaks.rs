#![cfg(all(
    any(target_os = "linux", target_os = "macos"),
    feature = "test-fixtures"
))]

// A single test in a separate process prevents unrelated test workers
// from changing the descriptor inventory during observation.
use std::{
    collections::BTreeSet,
    fs::{self, File},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

use aer_backend_unix::UnixBackend;
use aer_protocol::{Isolation, Limits, Network, OperatorPolicy, Request, Requirements};
use aer_runtime::{CancellationToken, ExitReason, NotStarted, Outcome, Runtime, Termination};

#[cfg(target_os = "linux")]
const FD_DIR: &str = "/proc/self/fd";
#[cfg(target_os = "macos")]
const FD_DIR: &str = "/dev/fd";

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_fds() -> BTreeSet<i32> {
    let candidates: Vec<i32> = fs::read_dir(FD_DIR)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter_map(|name| name.to_str()?.parse().ok())
        .collect();
    // The directory iterator has now been dropped. Discard its temporary
    // descriptor rather than counting it as a leak.
    candidates
        .into_iter()
        .filter(|&fd| {
            // SAFETY: F_GETFD only queries a numeric descriptor; no
            // ownership is acquired and no descriptor is modified.
            if unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1 {
                true
            } else {
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::EBADF)
                );
                false
            }
        })
        .collect()
}

fn configured(executable: PathBuf, cwd: &Path) -> Runtime<UnixBackend> {
    Runtime::new(
        UnixBackend::new("fixture".into(), executable, cwd.to_path_buf(), vec![]).unwrap(),
        OperatorPolicy {
            allow_trusted_local: true,
            allow_network_inherit: true,
            allow_cooperative_process_group: true,
        },
    )
}

fn request(args: &[&str], timeout_ms: u64) -> Request {
    Request {
        program: "fixture".into(),
        args: args.iter().map(|s| (*s).into()).collect(),
        requirements: Requirements {
            isolation: Isolation::TrustedLocal,
            network: Network::Inherit,
        },
        limits: Limits {
            timeout_ms,
            output_bytes: 64,
        },
    }
}

#[test]
fn repeated_success_failure_and_timeout_preserve_fd_inventory() {
    let workspace = Workspace(std::env::temp_dir().join(format!("aer-fds-{}", std::process::id())));
    fs::create_dir(&workspace.0).unwrap();
    let fixture = PathBuf::from(env!("CARGO_BIN_EXE_aer-unix-fixture"));
    let missing = workspace.0.join("gone");
    fs::copy(&fixture, &missing).unwrap();
    let mut good = configured(fixture, &workspace.0);
    let mut bad = configured(missing.clone(), &workspace.0);
    fs::remove_file(missing).unwrap();
    let token = CancellationToken::default();
    let mut cycle = || {
        let result = good.execute(request(&["exit"], 10_000), &token).unwrap();
        assert_eq!(
            result.outcome(),
            Outcome::Terminated(Termination::Exited(ExitReason::Code(7)))
        );
        let result = bad.execute(request(&["exit"], 10_000), &token).unwrap();
        assert_eq!(
            result.outcome(),
            Outcome::NotStarted(NotStarted::SpawnFailed)
        );
    };

    // Warm lazy host initialization before taking the reference inventory.
    for _ in 0..3 {
        cycle();
    }
    let before = open_fds();
    assert!(before.contains(&0) && before.contains(&1) && before.contains(&2));
    // Positive control: prove that enumeration observes a newly opened
    // descriptor rather than merely returning an invariant count.
    let probe = File::create(workspace.0.join("probe")).unwrap();
    let fd = probe.as_raw_fd();
    assert!(!before.contains(&fd));
    assert!(open_fds().contains(&fd));
    drop(probe);
    assert_eq!(open_fds(), before);

    for _ in 0..32 {
        cycle();
    }

    // Each timeout has a marker proving user code actually began.
    for _ in 0..4 {
        let marker = workspace.0.join("child-ready");
        if marker.exists() {
            fs::remove_file(&marker).unwrap();
        }
        let result = good
            .execute(request(&["ready-sleep"], 750), &token)
            .unwrap();
        assert!(marker.is_file(), "timeout must exercise a launched process");
        assert_eq!(result.outcome(), Outcome::Terminated(Termination::TimedOut));
    }

    let after = open_fds();
    assert_eq!(
        after, before,
        "descriptor inventory changed after 68 attempts"
    );
}
