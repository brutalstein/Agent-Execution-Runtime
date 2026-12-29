//! Dedicated, bounded real-kernel acceptance executable. CI invokes
//! this as the ordinary runner user inside its own delegated service.
#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("cgroup probe requires Linux");
}

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    linux::main()
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        env,
        hint::black_box,
        io::{self, BufRead, BufReader, Write},
        os::unix::process::{CommandExt, ExitStatusExt},
        path::Path,
        process::{Child, Command, ExitStatus, Stdio},
        thread,
        time::{Duration, Instant},
    };

    use aer_linux_resources::{Group, ResourceLimits};

    const MIB: u64 = 1024 * 1024;

    fn spawn(group: &mut Group, mode: &str) -> io::Result<Child> {
        let attachment = group.prepare_attachment()?;
        assert!(
            group.prepare_attachment().is_err(),
            "second attachment must be refused"
        );
        let mut command = Command::new(env::current_exe()?);
        command
            .arg(mode)
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        // SAFETY: the child callback writes only to the prepared cgroup
        // membership descriptor using async-signal-safe operations.
        unsafe { command.pre_exec(move || attachment.join_current_process()) };
        command.spawn()
    }

    fn finish(group: Group) -> io::Result<()> {
        assert!(group.wait_empty(Duration::from_secs(2))?);
        let path = group.path().to_path_buf();
        group.remove()?;
        assert!(!path.exists());
        Ok(())
    }

    fn status(group: &mut Group, mode: &str) -> io::Result<ExitStatus> {
        spawn(group, mode)?.wait()
    }

    fn probe(parent: &Path) -> io::Result<()> {
        for (tasks, expected) in [(8, 0), (1, 42)] {
            let mut group = Group::create(parent, ResourceLimits::new(1000, 256 * MIB, tasks)?)?;
            let observed = status(&mut group, "--fixture-fork")?;
            assert_eq!(observed.code(), Some(expected));
            assert_eq!(group.denied_forks()? > 0, tasks == 1);
            finish(group)?;
        }
        println!("PASS pids.max: positive and negative fork control, kernel denial counter");

        for memory_mib in [256, 64] {
            let mut group = Group::create(parent, ResourceLimits::new(1000, memory_mib * MIB, 8)?)?;
            let observed = status(&mut group, "--fixture-memory")?;
            if memory_mib == 256 {
                assert!(observed.success());
                assert_eq!(group.oom_kills()?, 0);
            } else {
                assert_eq!(observed.signal(), Some(libc::SIGKILL));
                assert!(group.oom_kills()? > 0);
            }
            finish(group)?;
        }
        println!("PASS memory.max: positive control, bounded 128 MiB allocation, real OOM event");

        let mut group = Group::create(parent, ResourceLimits::new(100, 256 * MIB, 8)?)?;
        assert!(status(&mut group, "--fixture-cpu")?.success());
        assert!(group.throttled_periods()? > 0);
        finish(group)?;
        println!("PASS cpu.max: actual kernel throttling counter");

        let mut group = Group::create(parent, ResourceLimits::new(1000, 256 * MIB, 8)?)?;
        let mut root = spawn(&mut group, "--fixture-tree")?;
        let mut reader = BufReader::new(root.stdout.take().expect("captured fixture stdout"));
        let mut line = String::new();
        reader.read_line(&mut line)?;
        assert_eq!(line.trim(), "ready");
        assert!(group.task_count()? >= 2);
        assert!(!group.wait_empty(Duration::from_millis(20))?);
        group.kill_members()?;
        assert_eq!(root.wait()?.signal(), Some(libc::SIGKILL));
        finish(group)?;
        println!(
            "PASS cgroup.kill: populated tree, root termination, empty observation and removal"
        );
        println!("PASS all four delegated kernel resource probes");
        Ok(())
    }

    pub fn main() -> io::Result<()> {
        let arg = env::args_os()
            .nth(1)
            .expect("delegated parent or fixture mode");
        match arg.to_str() {
            Some("--fixture-noop") => Ok(()),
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
                // Fixed size; touch every byte so lazy allocation does
                // not turn the negative control into a virtual-only test.
                let mut bytes = vec![0_u8; 128 * 1024 * 1024];
                bytes.fill(0x5a);
                black_box(&bytes);
                Ok(())
            }
            Some("--fixture-cpu") => {
                let end = Instant::now() + Duration::from_secs(1);
                let mut value = 0_u64;
                while Instant::now() < end {
                    for _ in 0..4096 {
                        value = black_box(value.wrapping_add(1));
                    }
                }
                black_box(value);
                Ok(())
            }
            Some("--fixture-tree") => {
                // The probe intentionally tests cleanup of a live child.
                let mut child = Command::new(env::current_exe()?)
                    .arg("--fixture-sleep")
                    .stdout(Stdio::null())
                    .spawn()?;
                println!("ready");
                io::stdout().flush()?;
                // If no cleanup is performed, the fixture remains bounded.
                assert!(child.wait()?.success());
                Ok(())
            }
            Some("--fixture-sleep") => {
                thread::sleep(Duration::from_secs(15));
                Ok(())
            }
            _ => probe(Path::new(&arg)),
        }
    }
}
