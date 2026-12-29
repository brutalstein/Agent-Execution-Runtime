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
