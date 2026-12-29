//! End-to-end real-kernel acceptance probe for `Runtime<UnixBackend>`
//! with delegated Linux cgroup v2 resource groups (Phase 2d).
//! Invoked by CI as an ordinary non-root user inside a delegated service.
#![deny(unsafe_code)]

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("cgroup runtime probe requires Linux");
}

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    linux::main()
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        env, fs,
        hint::black_box,
        io::{self, Write},
        path::{Path, PathBuf},
        process::{Command, Stdio},
        sync::atomic::{AtomicUsize, Ordering},
        thread,
        time::{Duration, Instant},
    };

    use aer_backend_unix::{ResourceLimits, UnixBackend};
    use aer_protocol::{Isolation, Limits, Network, OperatorPolicy, Request, Requirements};
    use aer_runtime::{
        CancellationToken, CleanupEvidence, ConfigStatus, ExitReason, MetricObservation,
        NotStarted, Outcome, Output, Receipt, Runtime, Termination,
    };

    const MIB: u64 = 1024 * 1024;

    struct Workspace(PathBuf);

    impl Workspace {
        fn new() -> io::Result<Self> {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = env::temp_dir().join(format!(
                "aer-cgroup-rt-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn policy() -> OperatorPolicy {
        OperatorPolicy {
            allow_trusted_local: true,
            allow_network_inherit: true,
            allow_cooperative_process_group: true,
        }
    }

    fn req(program: &str, args: &[&str], timeout_ms: u64, output_bytes: usize) -> Request {
        Request {
            program: program.into(),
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

    fn count_aer_cgroups(parent: &Path) -> io::Result<usize> {
        let mut count = 0;
        for entry in fs::read_dir(parent)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("aer-job-"))
            {
                count += 1;
            }
        }
        Ok(count)
    }

    fn captured(receipt: &Receipt) -> &aer_runtime::CapturedOutput {
        let Output::Captured(output) = receipt.output() else {
            panic!("expected captured output, got {:?}", receipt.outcome());
        };
        output
    }

    #[allow(unsafe_code)]
    fn escape_session() -> io::Result<()> {
        // SAFETY: setsid takes no pointers and places only this test
        // descendant in a new session to prove cgroup.kill supersedes
        // cooperative process-group signaling.
        if unsafe { libc::setsid() } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn run_probes(parent: &Path) -> io::Result<()> {
        let exe = env::current_exe()?;
        let token = CancellationToken::default();
        assert_eq!(count_aer_cgroups(parent)?, 0, "stale aer-job cgroups found");

        // 1. pids.max positive and negative controls through Runtime::execute.
        for (tasks, expected_code) in [(8, 0), (1, 42)] {
            let ws = Workspace::new()?;
            let limits = ResourceLimits::new(1000, 256 * MIB, tasks)?;
            let backend = UnixBackend::new("probe".into(), exe.clone(), ws.0.clone(), vec![])
                .map_err(io::Error::other)?
                .with_resource_group(parent.to_path_buf(), limits)
                .map_err(io::Error::other)?;
            assert_eq!(backend.resource_limits(), Some(limits));
            let receipt = Runtime::new(backend, policy())
                .execute(req("probe", &["--fixture-fork"], 10_000, 256), &token)
                .map_err(io::Error::other)?;
            assert_eq!(
                receipt.outcome(),
                Outcome::Terminated(Termination::Exited(ExitReason::Code(expected_code))),
                "tasks={tasks}: {receipt:?}"
            );
            assert_eq!(receipt.cleanup(), CleanupEvidence::Confirmed);
            assert_eq!(receipt.resources().config_status, ConfigStatus::Configured);
            let metrics = receipt
                .resources()
                .observed
                .metrics()
                .expect("expected cgroup metrics on Linux");
            assert_eq!(
                metrics.pids_max_events.is_some_and(|n| n > 0),
                tasks == 1,
                "unexpected pids_max_events for tasks={tasks}: {metrics:?}"
            );
            assert_eq!(count_aer_cgroups(parent)?, 0);
        }
        println!("PASS runtime pids.max: positive and negative fork control");

        // 2. memory.max positive and negative OOM controls through Runtime::execute.
        for memory_mib in [256, 64] {
            let ws = Workspace::new()?;
            let limits = ResourceLimits::new(1000, memory_mib * MIB, 8)?;
            let backend = UnixBackend::new("probe".into(), exe.clone(), ws.0.clone(), vec![])
                .map_err(io::Error::other)?
                .with_resource_group(parent.to_path_buf(), limits)
                .map_err(io::Error::other)?;
            let receipt = Runtime::new(backend, policy())
                .execute(req("probe", &["--fixture-memory"], 10_000, 256), &token)
                .map_err(io::Error::other)?;
            if memory_mib == 256 {
                assert!(receipt.outcome().exited_zero(), "{receipt:?}");
                let metrics = receipt
                    .resources()
                    .observed
                    .metrics()
                    .expect("expected cgroup metrics");
                assert_eq!(metrics.memory_oom_kill_events, Some(0));
            } else {
                assert_eq!(
                    receipt.outcome(),
                    Outcome::Terminated(Termination::Exited(ExitReason::Signal(libc::SIGKILL))),
                    "{receipt:?}"
                );
                let metrics = receipt
                    .resources()
                    .observed
                    .metrics()
                    .expect("expected cgroup metrics on OOM");
                assert!(
                    metrics.memory_oom_kill_events.is_some_and(|n| n > 0),
                    "expected oom_kill counter > 0, got {metrics:?}"
                );
            }
            assert_eq!(receipt.cleanup(), CleanupEvidence::Confirmed);
            assert_eq!(count_aer_cgroups(parent)?, 0);
        }
        println!("PASS runtime memory.max: positive control and SIGKILL OOM enforcement");

        // 3. cpu.max throttling through Runtime::execute.
        {
            let ws = Workspace::new()?;
            let limits = ResourceLimits::new(100, 256 * MIB, 8)?;
            let backend = UnixBackend::new("probe".into(), exe.clone(), ws.0.clone(), vec![])
                .map_err(io::Error::other)?
                .with_resource_group(parent.to_path_buf(), limits)
                .map_err(io::Error::other)?;
            let receipt = Runtime::new(backend, policy())
                .execute(req("probe", &["--fixture-cpu"], 10_000, 256), &token)
                .map_err(io::Error::other)?;
            assert!(receipt.outcome().exited_zero(), "{receipt:?}");
            assert_eq!(receipt.cleanup(), CleanupEvidence::Confirmed);
            let metrics = receipt
                .resources()
                .observed
                .metrics()
                .expect("expected CPU cgroup metrics");
            assert!(
                metrics.cpu_usage_us.is_some_and(|u| u > 0),
                "expected positive cpu_usage_us: {metrics:?}"
            );
            assert!(
                metrics.cpu_throttled_periods.is_some_and(|n| n > 0),
                "expected cpu throttling periods > 0: {metrics:?}"
            );
            assert_eq!(count_aer_cgroups(parent)?, 0);
        }
        println!("PASS runtime cpu.max: bounded CPU execution and cleanup");

        // 4. Session-escaping descendant (setsid) MUST still be killed by
        // cgroup.kill on root exit, closing inherited pipes and stopping
        // further side effects.
        {
            let ws = Workspace::new()?;
            let limits = ResourceLimits::new(1000, 256 * MIB, 8)?;
            let backend = UnixBackend::new("probe".into(), exe.clone(), ws.0.clone(), vec![])
                .map_err(io::Error::other)?
                .with_resource_group(parent.to_path_buf(), limits)
                .map_err(io::Error::other)?;
            let started = Instant::now();
            let receipt = Runtime::new(backend, policy())
                .execute(req("probe", &["--fixture-escape"], 10_000, 256), &token)
                .map_err(io::Error::other)?;
            assert!(started.elapsed() < Duration::from_secs(6));
            assert!(receipt.outcome().exited_zero(), "{receipt:?}");
            let out = captured(&receipt);
            assert!(out.is_lossless());
            assert_eq!(out.stdout(), b"spawned\n");
            let hb = fs::read(ws.0.join("heartbeat"))?;
            thread::sleep(Duration::from_millis(250));
            assert_eq!(
                fs::read(ws.0.join("heartbeat"))?,
                hb,
                "session-escaping descendant continued running after cgroup cleanup"
            );
            assert_eq!(count_aer_cgroups(parent)?, 0);
        }
        println!("PASS runtime cgroup.kill: session-escaping descendant terminated and removed");

        // 5. Descriptor boundary with cgroup attached: child must not inherit
        // the cgroup.procs membership descriptor or any other FD >= 3.
        {
            let ws = Workspace::new()?;
            let limits = ResourceLimits::new(1000, 256 * MIB, 8)?;
            let backend = UnixBackend::new("probe".into(), exe.clone(), ws.0.clone(), vec![])
                .map_err(io::Error::other)?
                .with_resource_group(parent.to_path_buf(), limits)
                .map_err(io::Error::other)?;
            let receipt = Runtime::new(backend, policy())
                .execute(req("probe", &["--fixture-fd-scan"], 10_000, 256), &token)
                .map_err(io::Error::other)?;
            assert!(receipt.outcome().exited_zero(), "{receipt:?}");
            let out = captured(&receipt);
            assert!(out.is_lossless());
            assert_eq!(out.stdout(), b"clean\n");
            assert_eq!(count_aer_cgroups(parent)?, 0);
        }
        println!("PASS runtime descriptor boundary: cgroup membership FD not leaked to child");

        // 6. Spawn failure with cgroup attached cleans up the empty cgroup
        // and keeps the Runtime reusable for subsequent executions.
        {
            let ws = Workspace::new()?;
            let gone = ws.0.join("gone-probe");
            fs::copy(&exe, &gone)?;
            let limits = ResourceLimits::new(1000, 256 * MIB, 8)?;
            let backend = UnixBackend::new("good".into(), exe.clone(), ws.0.clone(), vec![])
                .map_err(io::Error::other)?
                .approve("gone".into(), gone.clone(), ws.0.clone(), vec![])
                .map_err(io::Error::other)?
                .with_resource_group(parent.to_path_buf(), limits)
                .map_err(io::Error::other)?;
            fs::remove_file(&gone)?;
            let mut runtime = Runtime::new(backend, policy());
            let failed = runtime
                .execute(req("gone", &["--fixture-noop"], 10_000, 64), &token)
                .map_err(io::Error::other)?;
            assert_eq!(
                failed.outcome(),
                Outcome::NotStarted(NotStarted::SpawnFailed)
            );
            assert_eq!(failed.cleanup(), CleanupEvidence::NotApplicable);
            assert_eq!(failed.resources().config_status, ConfigStatus::Configured);
            assert_eq!(failed.resources().observed, MetricObservation::Unavailable);
            assert!(matches!(failed.output(), Output::Unavailable));
            assert_eq!(count_aer_cgroups(parent)?, 0);

            let ok = runtime
                .execute(req("good", &["--fixture-noop"], 10_000, 64), &token)
                .map_err(io::Error::other)?;
            assert!(ok.outcome().exited_zero(), "{ok:?}");
            assert_eq!(ok.cleanup(), CleanupEvidence::Confirmed);
            assert_eq!(count_aer_cgroups(parent)?, 0);
        }
        println!("PASS runtime spawn failure: empty cgroup removed and backend reusable");

        // 7. Pre-launch cancellation and live timeout with an actual delegated
        // resource group leave zero leaked cgroups and preserve reusability.
        {
            let ws = Workspace::new()?;
            let limits = ResourceLimits::new(1000, 256 * MIB, 8)?;
            let backend = UnixBackend::new("probe".into(), exe, ws.0.clone(), vec![])
                .map_err(io::Error::other)?
                .with_resource_group(parent.to_path_buf(), limits)
                .map_err(io::Error::other)?;
            let mut runtime = Runtime::new(backend, policy());

            let cancelled = CancellationToken::default();
            cancelled.cancel();
            let pre = runtime
                .execute(req("probe", &["--fixture-noop"], 10_000, 64), &cancelled)
                .map_err(io::Error::other)?;
            assert_eq!(pre.outcome(), Outcome::NotStarted(NotStarted::Cancelled));
            assert_eq!(pre.cleanup(), CleanupEvidence::NotApplicable);
            assert_eq!(pre.resources().observed, MetricObservation::Unavailable);
            assert_eq!(count_aer_cgroups(parent)?, 0);

            let timed = runtime
                .execute(req("probe", &["--fixture-sleep"], 300, 64), &token)
                .map_err(io::Error::other)?;
            assert_eq!(timed.outcome(), Outcome::Terminated(Termination::TimedOut));
            assert_eq!(timed.cleanup(), CleanupEvidence::Confirmed);
            assert_eq!(timed.resources().config_status, ConfigStatus::Configured);
            assert_eq!(count_aer_cgroups(parent)?, 0);

            let after = runtime
                .execute(req("probe", &["--fixture-noop"], 10_000, 64), &token)
                .map_err(io::Error::other)?;
            assert!(after.outcome().exited_zero(), "{after:?}");
            assert_eq!(count_aer_cgroups(parent)?, 0);
        }
        println!("PASS runtime cgroup cancellation/timeout: zero leaked cgroups and reusable");
        println!("PASS all seven delegated Linux cgroup v2 runtime probes");
        Ok(())
    }

    pub fn main() -> io::Result<()> {
        let arg = env::args_os()
            .nth(1)
            .expect("delegated parent or fixture mode");
        match arg.to_str() {
            Some("--fixture-noop") => Ok(()),
            Some("--fixture-sleep") => {
                thread::sleep(Duration::from_secs(15));
                Ok(())
            }
            Some("--fixture-fork") => {
                let result = Command::new(env::current_exe()?)
                    .arg("--fixture-noop")
                    .status();
                match result {
                    Ok(status) => assert!(status.success()),
                    Err(error) if error.raw_os_error() == Some(libc::EAGAIN) => {
                        std::process::exit(42)
                    }
                    Err(error) => return Err(error),
                }
                Ok(())
            }
            Some("--fixture-memory") => {
                let mut bytes = vec![0_u8; 128 * 1024 * 1024];
                bytes.fill(0x5a);
                black_box(&bytes);
                Ok(())
            }
            Some("--fixture-cpu") => {
                let end = Instant::now() + Duration::from_millis(250);
                let mut value = 0_u64;
                while Instant::now() < end {
                    for _ in 0..4096 {
                        value = black_box(value.wrapping_add(1));
                    }
                }
                black_box(value);
                Ok(())
            }
            Some("--fixture-escape") => {
                #[allow(clippy::zombie_processes)]
                let child = Command::new(env::current_exe()?)
                    .arg("--fixture-escaped-heartbeat")
                    .stdin(Stdio::null())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit())
                    .spawn()?;
                let until = Instant::now() + Duration::from_secs(5);
                while !Path::new("heartbeat").is_file() {
                    if Instant::now() >= until {
                        std::process::exit(9);
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                println!("spawned");
                io::stdout().flush()?;
                drop(child);
                Ok(())
            }
            Some("--fixture-escaped-heartbeat") => {
                escape_session()?;
                for i in 0..600 {
                    fs::write("heartbeat.tmp", i.to_string())?;
                    fs::rename("heartbeat.tmp", "heartbeat")?;
                    thread::sleep(Duration::from_millis(30));
                }
                Ok(())
            }
            Some("--fixture-fd-scan") => {
                // Collect open FDs while reading /proc/self/fd, then check
                // after the ReadDir iterator is dropped that only 0, 1, 2
                // remain open (no leaked cgroup.procs FD or ambient FDs).
                let entries: Vec<i32> = fs::read_dir("/proc/self/fd")?
                    .map(|e| e.unwrap().file_name())
                    .filter_map(|name| name.to_str()?.parse().ok())
                    .collect();
                let mut extras = Vec::new();
                for fd in entries {
                    if fd <= 2 {
                        continue;
                    }
                    if fs::symlink_metadata(format!("/proc/self/fd/{fd}")).is_ok() {
                        extras.push(fd);
                    }
                }
                assert!(
                    extras.is_empty(),
                    "unexpected inherited file descriptors: {extras:?}"
                );
                println!("clean");
                Ok(())
            }
            _ => run_probes(Path::new(&arg)),
        }
    }
}
