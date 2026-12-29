//! Deterministic cross-platform native fixture binary for `aer-cli` end-to-end tests.
//! Excluded from default release builds (`required-features = ["test-fixtures"]`).

use std::{
    env, fs,
    io::{self, Read, Write},
    path::Path,
    process::{self, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("ok") => {
            io::stdout().write_all(b"hello from aer\n")?;
            io::stdout().flush()
        }
        Some("echo-utf8") => {
            let mut out = io::stdout().lock();
            for arg in args {
                writeln!(out, "{arg}")?;
            }
            out.flush()
        }
        Some("print-cwd") => {
            println!("{}", env::current_dir()?.display());
            io::stdout().flush()
        }
        Some("sleep-ms") => {
            let ms: u64 = args
                .next()
                .unwrap_or_else(|| "50".into())
                .parse()
                .unwrap_or(50);
            thread::sleep(Duration::from_millis(ms));
            Ok(())
        }
        Some("argv") => {
            let mut out = io::stdout().lock();
            for arg in args {
                let bytes = arg.as_bytes();
                out.write_all(&(bytes.len() as u32).to_le_bytes())?;
                out.write_all(bytes)?;
            }
            out.flush()
        }
        Some("binary-exit") => {
            io::stdout().write_all(&[0, 255, 10, 65])?;
            io::stdout().flush()?;
            io::stderr().write_all(&[254, 0, 13, 66])?;
            io::stderr().flush()?;
            process::exit(7);
        }
        Some("exit-code") => {
            let code: i32 = args
                .next()
                .unwrap_or_else(|| "1".into())
                .parse()
                .unwrap_or(1);
            process::exit(code);
        }
        Some("env-cwd") => {
            let mut buf = [0_u8; 1];
            assert_eq!(io::stdin().read(&mut buf)?, 0, "stdin must be EOF");
            let val = env::var("AER_CLI_TEST_ENV").expect("explicit env var missing");
            assert!(
                env::var_os("AER_UNAPPROVED_HOST_SECRET").is_none(),
                "host env leaked"
            );
            let marker = fs::read_to_string("cwd-marker")?;
            print!("{val}:{marker}");
            io::stdout().flush()
        }
        Some("flood") => {
            for _ in 0..64 {
                io::stdout().write_all(&[b'o'; 2048])?;
                io::stderr().write_all(&[b'e'; 2048])?;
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
        Some("descendant") => {
            #[allow(clippy::zombie_processes)]
            let child = Command::new(env::current_exe()?)
                .arg("heartbeat")
                .stdin(Stdio::null())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()?;
            let until = Instant::now() + Duration::from_secs(5);
            while !Path::new("heartbeat").is_file() {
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
            for i in 0..400 {
                fs::write("heartbeat.tmp", i.to_string())?;
                fs::rename("heartbeat.tmp", "heartbeat")?;
                thread::sleep(Duration::from_millis(30));
            }
            Ok(())
        }
        _ => process::exit(2),
    }
}
