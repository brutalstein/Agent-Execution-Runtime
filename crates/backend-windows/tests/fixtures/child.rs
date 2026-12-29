//! Deliberately bounded test-only workload, not a production command.
#[cfg(windows)]
fn main() -> std::io::Result<()> {
    use std::{
        env, fs,
        io::{self, Read, Write},
        process::{self, Command, Stdio},
        thread,
        time::Duration,
    };

    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("argv") => {
            let mut stdout = io::stdout().lock();
            for arg in args {
                let bytes = arg.as_bytes();
                stdout.write_all(&(bytes.len() as u32).to_le_bytes())?;
                stdout.write_all(bytes)?;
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
        Some("environment") => {
            let mut input = [0u8; 1];
            assert_eq!(io::stdin().read(&mut input)?, 0);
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
        Some("probe-child") => {
            fs::write("quota-child-ran", b"ran")?;
            Ok(())
        }
        Some("process-quota") => {
            let status = Command::new(env::current_exe()?)
                .arg("probe-child")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let allowed = status.is_ok_and(|status| status.success());
            println!("{}", if allowed { "allowed" } else { "denied" });
            Ok(())
        }
        Some("memory-quota") => {
            use windows_sys::Win32::System::Memory::{
                MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            };
            // A fixed, bounded 128 MiB allocation. The control case must
            // succeed; the lower job limit must reject committed memory.
            // SAFETY: documented null-address allocation, fixed size.
            let pointer = unsafe {
                VirtualAlloc(
                    std::ptr::null(),
                    128 * 1024 * 1024,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };
            if pointer.is_null() {
                println!("denied");
            } else {
                // SAFETY: release the exact allocation, with size zero.
                assert_ne!(unsafe { VirtualFree(pointer, 0, MEM_RELEASE) }, 0);
                println!("allowed");
            }
            Ok(())
        }
        Some("observed-tree") => {
            // A separate test thread opens both process handles before
            // allowing the root to exit. The descendant keeps pipes open.
            #[allow(clippy::zombie_processes)]
            let child = Command::new(env::current_exe()?)
                .arg("sleep")
                .stdin(Stdio::null())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()?;
            fs::write("tree-pids.tmp", format!("{} {}", process::id(), child.id()))?;
            fs::rename("tree-pids.tmp", "tree-pids")?;
            let until = std::time::Instant::now() + Duration::from_secs(20);
            while !std::path::Path::new("release-tree").exists() {
                if std::time::Instant::now() >= until {
                    process::exit(9);
                }
                thread::sleep(Duration::from_millis(5));
            }
            drop(child);
            Ok(())
        }
        Some("env-tag") => {
            let value = env::var("AER_FIXTURE_VALUE").unwrap();
            let marker = fs::read_to_string("cwd-marker")?;
            println!("{value}:{marker}");
            Ok(())
        }
        Some("cpu-burn") => {
            let end = std::time::Instant::now() + Duration::from_millis(150);
            let mut acc = 0_u64;
            while std::time::Instant::now() < end {
                for _ in 0..4096 {
                    acc = std::hint::black_box(acc.wrapping_add(1));
                }
            }
            println!("{acc}");
            Ok(())
        }
        Some("gate-exit") => {
            fs::write("child-ready", b"ready")?;
            let until = std::time::Instant::now() + Duration::from_secs(8);
            while !std::path::Path::new("release").is_file() {
                if std::time::Instant::now() >= until {
                    process::exit(9);
                }
                thread::sleep(Duration::from_millis(5));
            }
            println!("independent");
            Ok(())
        }
        Some("sleep") => {
            thread::sleep(Duration::from_secs(30));
            Ok(())
        }
        Some("ready-sleep") => {
            fs::write(args.next().unwrap(), b"ready")?;
            thread::sleep(Duration::from_secs(30));
            Ok(())
        }
        Some("descendant") => {
            // Intentional: the supervisor must reap a descendant whose
            // parent exits while inherited output handles remain open.
            #[allow(clippy::zombie_processes)]
            let child = Command::new(env::current_exe()?)
                .arg("sleep")
                .stdin(Stdio::null())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()?;
            println!("{}", child.id());
            io::stdout().flush()?;
            drop(child);
            Ok(())
        }
        _ => process::exit(2),
    }
}

#[cfg(not(windows))]
fn main() {}
