use std::{env, process::ExitCode};

use aer_cli::{
    dispatch,
    error::CliError,
    output::{OutputFormat, print_error},
};
use aer_runtime::CancellationToken;

fn main() -> ExitCode {
    let args: Result<Vec<String>, _> = env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect();
    let args = match args {
        Ok(args) => args,
        Err(_) => {
            print_error(
                &CliError::usage("all CLI arguments must be valid Unicode"),
                OutputFormat::Text,
            );
            return ExitCode::from(2);
        }
    };

    let token = CancellationToken::default();
    let handler_token = token.clone();
    // Safe cross-platform Ctrl+C wiring (SetConsoleCtrlHandler on Windows,
    // sigaction on Unix). Non-fatal if a parent already installed a handler.
    let _ = ctrlc::set_handler(move || {
        handler_token.cancel();
    });

    ExitCode::from(dispatch(&args, &token))
}
