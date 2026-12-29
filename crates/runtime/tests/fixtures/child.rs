//! Deterministic test-only executable; never exposed as an execution backend.

use std::{
    env,
    io::{self, Write},
    process,
};

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("argv") => {
            let mut stdout = io::stdout().lock();
            for arg in args {
                let bytes = arg.as_bytes();
                let len = u32::try_from(bytes.len()).expect("fixture argument size");
                stdout.write_all(&len.to_le_bytes())?;
                stdout.write_all(bytes)?;
            }
            stdout.flush()
        }
        Some("exit") => {
            let mut stdout = io::stdout().lock();
            let mut stderr = io::stderr().lock();
            stdout.write_all(&[0, 255, 10])?;
            stderr.write_all(&[254, 0, 13])?;
            stdout.flush()?;
            stderr.flush()?;
            process::exit(7)
        }
        _ => process::exit(2),
    }
}
