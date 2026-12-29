use std::{env, process::ExitCode};

use aer_protocol::{CONTRACT_REVISION, Limits, Request, Requirements};

const HELP: &str = "Usage: aer doctor | aer plan <program> [args...]\n\
    Phase 0: validation only; no command is executed.";

fn run(args: &[String]) -> Result<(), String> {
    match args {
        [] => Err(HELP.into()),
        [cmd] if cmd == "--help" || cmd == "-h" => {
            println!("{HELP}");
            Ok(())
        }
        [cmd] if cmd == "doctor" => {
            println!("aer {}", env!("CARGO_PKG_VERSION"));
            println!("contract={CONTRACT_REVISION}");
            println!("target={}-{}", env::consts::OS, env::consts::ARCH);
            println!("execution=unavailable");
            println!("isolation=unavailable");
            Ok(())
        }
        [cmd, program, rest @ ..] if cmd == "plan" => {
            let request = Request {
                program: program.clone(),
                args: rest.to_vec(),
                requirements: Requirements::default(),
                limits: Limits::default(),
            };
            request
                .validate()
                .map_err(|err| format!("invalid request: {err:?}"))?;
            println!("valid request; not admitted or executed");
            Ok(())
        }
        _ => Err(HELP.into()),
    }
}

fn main() -> ExitCode {
    let args: Result<Vec<String>, _> = env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect();
    let result = match args {
        Ok(args) => run(&args),
        Err(_) => Err("arguments must be valid Unicode".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}
