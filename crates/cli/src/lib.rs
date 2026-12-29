//! Reusable CLI and AI-client integration library for Agent Execution Runtime.
//!
//! All execution, authorization, admission, supervision, and outcome
//! normalization flow through `aer-protocol`, `aer-runtime`, and the platform
//! native backends (`aer-backend-windows`, `aer-backend-unix`).

pub mod args;
pub mod config;
pub mod diagnostics;
pub mod engine;
pub mod error;
pub mod output;

use aer_protocol::{CONTRACT_REVISION, Limits, Request, Requirements};
use aer_runtime::CancellationToken;
use serde::Serialize;

use crate::{
    args::{Command, help_text, parse_args},
    config::{OperatorConfig, approve_program, init_config, remove_program, resolve_config_path},
    diagnostics::run_doctor,
    engine::{execute_request, plan_request},
    error::{CliError, ErrorCategory},
    output::{
        CLI_SCHEMA_VERSION, OutputFormat, config_source_str, emit_run_receipt, print_config_show,
        print_doctor, print_error, print_json, print_plan, print_programs_list,
    },
};

#[derive(Serialize)]
struct JsonSimpleOk {
    schema_version: &'static str,
    ok: bool,
    message: String,
    path: Option<String>,
}

#[derive(Serialize)]
struct JsonConfigPath<'a> {
    schema_version: &'static str,
    ok: bool,
    path: String,
    source: &'a str,
    exists: bool,
}

/// Dispatch parsed CLI arguments using the supplied [`CancellationToken`],
/// returning the deterministic process exit code.
pub fn dispatch(raw_args: &[String], cancellation: &CancellationToken) -> u8 {
    let parsed = match parse_args(raw_args) {
        Ok(parsed) => parsed,
        Err(err) => {
            let format = detect_json_flag(raw_args);
            print_error(&err, format);
            return 2;
        }
    };
    let format = parsed.format;
    match execute_command(parsed, cancellation) {
        Ok(code) => code,
        Err(err) => {
            print_error(&err, format);
            2
        }
    }
}

fn detect_json_flag(args: &[String]) -> OutputFormat {
    for pair in args.windows(2) {
        if pair[0] == "--" {
            break;
        }
        if pair[0] == "--format" && pair[1] == "json" {
            return OutputFormat::Json;
        }
    }
    OutputFormat::Text
}

fn execute_command(
    parsed: args::ParsedCli,
    cancellation: &CancellationToken,
) -> Result<u8, CliError> {
    let format = parsed.format;
    match parsed.command {
        Command::Help(topic) => {
            println!("{}", help_text(topic.as_deref()));
            Ok(0)
        }
        Command::Version => {
            match format {
                OutputFormat::Text => {
                    println!(
                        "aer {} (contract {CONTRACT_REVISION})",
                        env!("CARGO_PKG_VERSION")
                    );
                }
                OutputFormat::Json => {
                    print_json(&JsonSimpleOk {
                        schema_version: CLI_SCHEMA_VERSION,
                        ok: true,
                        message: format!(
                            "aer {} (contract {CONTRACT_REVISION})",
                            env!("CARGO_PKG_VERSION")
                        ),
                        path: None,
                    })?;
                }
            }
            Ok(0)
        }
        Command::Doctor => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let report = run_doctor(&resolved);
            print_doctor(&report, format)?;
            Ok(0)
        }
        Command::ConfigPath => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            match format {
                OutputFormat::Text => println!("{}", resolved.path.display()),
                OutputFormat::Json => print_json(&JsonConfigPath {
                    schema_version: CLI_SCHEMA_VERSION,
                    ok: true,
                    path: resolved.path.display().to_string(),
                    source: config_source_str(resolved.source),
                    exists: resolved.path.exists(),
                })?,
            }
            Ok(0)
        }
        Command::ConfigShow => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let cfg = OperatorConfig::load(&resolved.path)?;
            print_config_show(&cfg, &resolved.path, resolved.source, format)?;
            Ok(0)
        }
        Command::Init {
            trusted_local,
            force,
        } => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let _cfg = init_config(&resolved.path, trusted_local, force)?;
            match format {
                OutputFormat::Json => print_json(&JsonSimpleOk {
                    schema_version: CLI_SCHEMA_VERSION,
                    ok: true,
                    message: if trusted_local {
                        "initialized trusted-local operator configuration (not a sandbox)".into()
                    } else {
                        "initialized default-deny operator configuration".into()
                    },
                    path: Some(resolved.path.display().to_string()),
                })?,
                OutputFormat::Text => {
                    println!(
                        "Initialized AER configuration at {}",
                        resolved.path.display()
                    );
                    if trusted_local {
                        println!(
                            "Mode: trusted-local (direct native execution; NOT a security sandbox)."
                        );
                    } else {
                        println!(
                            "Mode: default-deny (no execution authorized until policy is granted)."
                        );
                    }
                    println!("Next steps:");
                    println!("  1. Inspect status:  aer doctor");
                    println!("  2. Approve a tool:  aer approve <alias> --exe <path> --cwd <dir>");
                    println!("  3. Run a command:   aer run -- <alias> [args...]");
                }
            }
            Ok(0)
        }
        Command::Approve {
            alias,
            executable,
            cwd,
            env,
            replace,
        } => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let entry =
                approve_program(&resolved.path, alias.clone(), executable, cwd, env, replace)?;
            match format {
                OutputFormat::Json => print_json(&JsonSimpleOk {
                    schema_version: CLI_SCHEMA_VERSION,
                    ok: true,
                    message: format!("approved program alias `{alias}`"),
                    path: Some(entry.executable.display().to_string()),
                })?,
                OutputFormat::Text => {
                    println!(
                        "Approved `{alias}` -> {} (cwd: {})",
                        entry.executable.display(),
                        entry.cwd.display()
                    );
                    #[cfg(windows)]
                    if !entry
                        .env
                        .keys()
                        .any(|k| k.eq_ignore_ascii_case("SystemRoot"))
                    {
                        eprintln!(
                            "aer note: `SystemRoot` was not configured for `{alias}`; pass \
                             `--with-system-root` or `--env SystemRoot=...` if the binary requires it."
                        );
                    }
                }
            }
            Ok(0)
        }
        Command::ProgramsList => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let report = run_doctor(&resolved);
            if let Some(err_msg) = report.config_error {
                let category =
                    if report.config_status == diagnostics::CapabilityState::Misconfigured {
                        ErrorCategory::ConfigInvalid
                    } else {
                        ErrorCategory::ConfigMissing
                    };
                return Err(CliError::new(category, err_msg));
            }
            print_programs_list(&report.programs, format)?;
            Ok(0)
        }
        Command::ProgramsRemove { alias } => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            remove_program(&resolved.path, &alias)?;
            match format {
                OutputFormat::Json => print_json(&JsonSimpleOk {
                    schema_version: CLI_SCHEMA_VERSION,
                    ok: true,
                    message: format!("removed program alias `{alias}`"),
                    path: Some(resolved.path.display().to_string()),
                })?,
                OutputFormat::Text => {
                    println!("Removed approved program `{alias}`.");
                }
            }
            Ok(0)
        }
        Command::Plan {
            program,
            args,
            timeout_ms,
            output_bytes,
            isolation,
            network,
        } => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let loaded = match OperatorConfig::load(&resolved.path) {
                Ok(cfg) => Some(cfg),
                Err(err)
                    if err.category == ErrorCategory::ConfigMissing && parsed.config.is_none() =>
                {
                    None
                }
                Err(err) => return Err(err),
            };
            let base_req = loaded
                .as_ref()
                .map(|c| c.defaults.requirements())
                .unwrap_or_else(Requirements::default);
            let base_lim = loaded
                .as_ref()
                .map(|c| c.defaults.limits())
                .unwrap_or_else(Limits::default);
            let request = Request {
                program,
                args,
                requirements: Requirements {
                    isolation: isolation.unwrap_or(base_req.isolation),
                    network: network.unwrap_or(base_req.network),
                },
                limits: Limits {
                    timeout_ms: timeout_ms.unwrap_or(base_lim.timeout_ms),
                    output_bytes: output_bytes.unwrap_or(base_lim.output_bytes),
                },
            };
            let status = plan_request(request, loaded.as_ref())?;
            print_plan(&status, format)
        }
        Command::Run {
            program,
            args,
            timeout_ms,
            output_bytes,
            isolation,
            network,
        } => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let cfg = OperatorConfig::load(&resolved.path)?;
            let base_req = cfg.defaults.requirements();
            let base_lim = cfg.defaults.limits();
            let request = Request {
                program,
                args,
                requirements: Requirements {
                    isolation: isolation.unwrap_or(base_req.isolation),
                    network: network.unwrap_or(base_req.network),
                },
                limits: Limits {
                    timeout_ms: timeout_ms.unwrap_or(base_lim.timeout_ms),
                    output_bytes: output_bytes.unwrap_or(base_lim.output_bytes),
                },
            };
            let receipt = execute_request(&cfg, request, cancellation)?;
            emit_run_receipt(&receipt, format)
        }
    }
}
