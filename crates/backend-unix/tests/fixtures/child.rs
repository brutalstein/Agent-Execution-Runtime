//! Bounded native fixture for Linux and macOS.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() -> std::io::Result<()> {
    use std::{
        env, fs,
        io::{self, Read, Write},
        process::{self, Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("argv") => {
            let mut stdout = io::stdout().lock();
            for arg in args {
                stdout.write_all(&(arg.len() as u32).to_le_bytes())?;
                stdout.write_all(arg.as_bytes())?;
            }
            stdout.flush()
        }
        Some("exit") => {
            io::stdout().write_all(&[0, 255, 10])?;
            io::stdout().flush()?;
            io::stderr().write_all(&[254, 0, 13])?;
            io::stderr().flush()?;
            process::exit(7);
        }
        Some("env-tag") => {
            let value = env::var("AER_FIXTURE_VALUE").unwrap();
            let marker = fs::read_to_string("cwd-marker")?;
            println!("{value}:{marker}");
            Ok(())
        }
        Some("environment") => {
            let mut byte = [0];
            assert_eq!(io::stdin().read(&mut byte)?, 0);
            assert_eq!(env::var("AER_FIXTURE_VALUE").unwrap(), "explicit");
            assert!(env::var_os("PATH").is_none());
            assert!(env::current_dir()?.join("cwd-marker").is_file());
            Ok(())
        }
        Some("flood") => {
            for _ in 0..64 {
                io::stdout().write_all(&[b'o'; 4096])?;
                io::stderr().write_all(&[b'e'; 4096])?;
            }
            Ok(())
        }
        Some("sleep") => {
            thread::sleep(Duration::from_secs(30));
            Ok(())
        }
        Some("ready-sleep") => {
            fs::write("child-ready", b"ready")?;
            thread::sleep(Duration::from_secs(30));
            Ok(())
        }
        Some("gate-exit") => {
            fs::write("child-ready", b"ready")?;
            let until = Instant::now() + Duration::from_secs(8);
            while !std::path::Path::new("release").is_file() {
                if Instant::now() >= until {
                    process::exit(9);
                }
                thread::sleep(Duration::from_millis(5));
            }
            println!("independent");
            Ok(())
        }
        Some("fd-probe") => {
            for arg in args {
                let fd: libc::c_int = arg.parse().unwrap();
                assert!(fd >= 3);
                // SAFETY: F_GETFD queries a number without changing or
                // taking ownership of a file descriptor.
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
                if flags == -1 {
                    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EBADF));
                    println!("closed");
                } else {
                    println!("open");
                }
            }
            Ok(())
        }
        Some("session") => {
            // SAFETY: read-only queries about this fixture's own process.
            let (pid, sid, group) = unsafe { (libc::getpid(), libc::getsid(0), libc::getpgrp()) };
            assert!(pid > 1);
            assert_eq!(sid, pid);
            assert_eq!(group, pid);
            println!("own-session");
            Ok(())
        }
        Some("signal") => {
            // SAFETY: signal only this test fixture, never another process.
            unsafe { libc::raise(libc::SIGTERM) };
            process::exit(9)
        }
        Some("descendant") => {
            #[allow(clippy::zombie_processes)]
            let child = Command::new(env::current_exe()?)
                .arg("heartbeat")
                .stdin(Stdio::null())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()?;
            let until = Instant::now() + Duration::from_secs(5);
            while !std::path::Path::new("heartbeat").exists() {
                if Instant::now() >= until {
                    process::exit(9);
                }
                thread::sleep(Duration::from_millis(5));
            }
            println!("{}", child.id());
            io::stdout().flush()?;
            drop(child);
            Ok(())
        }
        Some("heartbeat") => {
            for i in 0..600 {
                fs::write("heartbeat.tmp", i.to_string())?;
                fs::rename("heartbeat.tmp", "heartbeat")?;
                thread::sleep(Duration::from_millis(50));
            }
            Ok(())
        }
        _ => process::exit(2),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() {}
