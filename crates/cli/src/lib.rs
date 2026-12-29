//! Reusable CLI and AI-client integration library for Agent Execution Runtime.
//!
//! All execution, authorization, admission, supervision, and outcome
//! normalization flow through `aer-protocol`, `aer-runtime`, and the platform
//! native backends (`aer-backend-windows`, `aer-backend-unix`).

pub mod args;
pub mod cache;
pub mod config;
pub mod context_engine;
pub mod diagnostics;
pub mod engine;
pub mod error;
pub mod integrations;
pub mod mcp;
pub mod native_ops;
pub mod output;
pub mod persistent_index;
pub mod planner;
pub mod profile;
pub mod routing;
pub mod session;

use std::io::Read;

use aer_protocol::{CONTRACT_REVISION, Limits, Request, Requirements};
use aer_runtime::CancellationToken;
use serde::Serialize;

use crate::{
    args::{Command, help_text, parse_args},
    config::{
        OperatorConfig, allow_native_workspace, approve_program_with_workspaces, init_config,
        remove_program, resolve_config_path,
    },
    diagnostics::run_doctor,
    engine::{execute_request_with_cwd, plan_request_with_cwd},
    error::{CliError, ErrorCategory},
    integrations::{
        IntegrationOptions, inspect_integrations, integrate_client, unintegrate_client,
    },
    mcp::{default_mcp_concurrency, serve_stdio},
    output::{
        CLI_SCHEMA_VERSION, OutputFormat, config_source_str, emit_run_receipt, print_config_show,
        print_doctor, print_error, print_json, print_plan, print_programs_list,
    },
    profile::{apply_dev_profile, discover_dev_tools},
    routing::{classify_shell_command, handle_claude_pretool_hook},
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
            workspaces,
        } => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let _cfg = init_config(&resolved.path, trusted_local, force)?;
            let mut allowed_ws = Vec::new();
            for ws in &workspaces {
                allowed_ws.push(allow_native_workspace(&resolved.path, ws)?);
            }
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
                    for ws in &allowed_ws {
                        println!("Authorized native workspace: {}", ws.display());
                    }
                    println!("Next steps:");
                    println!("  1. Inspect status:  aer doctor");
                    println!("  2. Approve a tool:  aer approve <alias> --exe <path> --cwd <dir>");
                    println!("  3. Run a command:   aer run -- <alias> [args...]");
                }
            }
            Ok(0)
        }
        Command::WorkspaceAllow { path } => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let canon = allow_native_workspace(&resolved.path, &path)?;
            match format {
                OutputFormat::Json => print_json(&JsonSimpleOk {
                    schema_version: CLI_SCHEMA_VERSION,
                    ok: true,
                    message: "authorized native workspace".into(),
                    path: Some(canon.display().to_string()),
                })?,
                OutputFormat::Text => {
                    println!("Authorized native workspace: {}", canon.display());
                }
            }
            Ok(0)
        }
        Command::WorkspaceList => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let cfg = OperatorConfig::load(&resolved.path)?;
            match format {
                OutputFormat::Json => print_json(&serde_json::json!({
                    "schema_version": CLI_SCHEMA_VERSION,
                    "ok": true,
                    "native_workspaces": cfg.native_workspaces,
                }))?,
                OutputFormat::Text => {
                    if cfg.native_workspaces.is_empty() {
                        println!("No explicit native workspaces configured.");
                    } else {
                        for ws in &cfg.native_workspaces {
                            println!("{}", ws.display());
                        }
                    }
                }
            }
            Ok(0)
        }
        Command::Approve {
            alias,
            executable,
            cwd,
            allowed_cwds,
            env,
            replace,
        } => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let entry = approve_program_with_workspaces(
                &resolved.path,
                alias.clone(),
                executable,
                cwd,
                allowed_cwds,
                env,
                replace,
            )?;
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
                    if !entry.allowed_cwds.is_empty() {
                        println!(
                            "  allowed_cwds: {}",
                            entry
                                .allowed_cwds
                                .iter()
                                .map(|p| p.display().to_string())
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                    }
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
            cwd,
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
            let status = plan_request_with_cwd(request, loaded.as_ref(), cwd.as_deref())?;
            print_plan(&status, format)
        }
        Command::Run {
            program,
            args,
            cwd,
            timeout_ms,
            output_bytes,
            output_mode,
            isolation,
            network,
        } => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let cfg = OperatorConfig::load(&resolved.path)?;
            let base_req = cfg.defaults.requirements();
            let base_lim = cfg.defaults.limits();
            let prog_name = program.clone();
            let prog_args = args.clone();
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
            let receipt = execute_request_with_cwd(&cfg, request, cwd.as_deref(), cancellation)?;
            let mode = output_mode.unwrap_or(context_engine::OutputMode::Exact);
            if mode == context_engine::OutputMode::Exact || format == OutputFormat::Json {
                emit_run_receipt(&receipt, format)
            } else {
                let code = output::exit_code_for_outcome(receipt.outcome());
                let exit_opt = match receipt.outcome() {
                    aer_runtime::Outcome::Terminated(aer_runtime::Termination::Exited(
                        aer_runtime::ExitReason::Code(c),
                    )) => Some(c),
                    _ => None,
                };
                if let aer_runtime::Output::Captured(cap) = receipt.output() {
                    let processed = context_engine::process_output(
                        &prog_name,
                        &prog_args,
                        cap.stdout(),
                        cap.stderr(),
                        exit_opt,
                        mode,
                        None,
                    );
                    print!("{}", processed.text);
                }
                Ok(code)
            }
        }
        Command::Native { spec_json, fresh } => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let session = session::WarmSession::from_config_path(resolved.path, 1);
            let workspaces = session.authorized_workspaces()?;
            let guard = native_ops::WorkspaceGuard::new(workspaces)?;
            let op: native_ops::NativeOp = serde_json::from_str(&spec_json).map_err(|err| {
                CliError::new(
                    ErrorCategory::InvalidRequest,
                    format!("invalid native op JSON: {err}"),
                )
            })?;
            let opts = native_ops::NativeExecOptions {
                fresh,
                config_digest: session.config_digest_hex().unwrap_or_default(),
                ..native_ops::NativeExecOptions::default()
            };
            let receipt = native_ops::execute_native_op(&op, &guard, None, &opts, cancellation)?;
            match format {
                OutputFormat::Json => print_json(&receipt)?,
                OutputFormat::Text => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&receipt.data).unwrap_or_else(|_| "{}".into())
                    );
                }
            }
            Ok(u8::try_from(receipt.exit_code).unwrap_or(1))
        }
        Command::Mcp { max_concurrency } => {
            serve_stdio(
                parsed.config.as_deref(),
                max_concurrency.unwrap_or_else(default_mcp_concurrency),
                cancellation,
            )?;
            Ok(0)
        }
        Command::Integrate {
            targets,
            scope,
            dry_run,
            force,
            with_hook,
            with_rules,
            home,
            project,
        } => {
            let opts = IntegrationOptions {
                scope,
                dry_run,
                force,
                with_hook,
                with_rules,
                home_override: home,
                project_dir: project,
                aer_exe_override: None,
                aer_config_override: parsed.config,
            };
            let mut results = Vec::with_capacity(targets.len());
            for client in targets {
                results.push(integrate_client(client, &opts)?);
            }
            match format {
                OutputFormat::Json => print_json(&serde_json::json!({
                    "schema_version": CLI_SCHEMA_VERSION,
                    "ok": true,
                    "results": results,
                }))?,
                OutputFormat::Text => {
                    for res in &results {
                        println!(
                            "[{}] {} ({:?}): {}",
                            res.client.as_str(),
                            res.mode,
                            res.status,
                            res.detail
                        );
                        if let Some(bak) = &res.backup_path {
                            println!("  backup: {bak}");
                        }
                    }
                }
            }
            Ok(0)
        }
        Command::Unintegrate {
            targets,
            scope,
            dry_run,
            force,
            home,
            project,
        } => {
            let opts = IntegrationOptions {
                scope,
                dry_run,
                force,
                with_hook: false,
                with_rules: false,
                home_override: home,
                project_dir: project,
                aer_exe_override: None,
                aer_config_override: parsed.config,
            };
            let mut results = Vec::with_capacity(targets.len());
            for client in targets {
                results.push(unintegrate_client(client, &opts)?);
            }
            match format {
                OutputFormat::Json => print_json(&serde_json::json!({
                    "schema_version": CLI_SCHEMA_VERSION,
                    "ok": true,
                    "results": results,
                }))?,
                OutputFormat::Text => {
                    for res in &results {
                        println!(
                            "[{}] ({:?}): {}",
                            res.client.as_str(),
                            res.status,
                            res.detail
                        );
                        if let Some(bak) = &res.backup_path {
                            println!("  backup: {bak}");
                        }
                    }
                }
            }
            Ok(0)
        }
        Command::IntegrationsStatus {
            scope,
            home,
            project,
        } => {
            let opts = IntegrationOptions {
                scope,
                home_override: home,
                project_dir: project,
                ..IntegrationOptions::default()
            };
            print_integrations_report(&inspect_integrations(&opts, false)?, format)?;
            Ok(0)
        }
        Command::IntegrationsDoctor {
            scope,
            home,
            project,
        } => {
            let opts = IntegrationOptions {
                scope,
                home_override: home,
                project_dir: project,
                ..IntegrationOptions::default()
            };
            print_integrations_report(&inspect_integrations(&opts, true)?, format)?;
            Ok(0)
        }
        Command::Discover { cwd, tools } => {
            let dir = match cwd {
                Some(d) => d,
                None => std::env::current_dir().map_err(|err| {
                    CliError::new(
                        ErrorCategory::IoError,
                        format!("failed to read current directory: {err}"),
                    )
                })?,
            };
            let discovered = discover_dev_tools(&dir, tools.as_deref());
            match format {
                OutputFormat::Json => print_json(&serde_json::json!({
                    "schema_version": CLI_SCHEMA_VERSION,
                    "ok": true,
                    "read_only": true,
                    "workspace": dir.display().to_string(),
                    "discovered": discovered,
                }))?,
                OutputFormat::Text => {
                    println!(
                        "Read-only tool discovery (no config modified) for workspace {}:",
                        dir.display()
                    );
                    for t in &discovered {
                        let status = if t.native_valid {
                            "native_valid"
                        } else {
                            "incompatible"
                        };
                        println!("  {} [{}] -> {}", t.alias, status, t.executable);
                        if let Some(note) = &t.note {
                            println!("    note: {note}");
                        }
                    }
                    println!(
                        "To explicitly approve discovered tools, run:\n  aer profile apply --cwd {} --yes",
                        dir.display()
                    );
                }
            }
            Ok(0)
        }
        Command::ProfileApply {
            cwd,
            allowed_cwds,
            tools,
            env,
            with_system_root,
            replace,
            yes,
        } => {
            if !yes {
                return Err(CliError::usage(
                    "`aer profile apply` modifies operator authorization and requires explicit `--yes` confirmation",
                )
                .with_hint(
                    "Preview discovered binaries safely with `aer discover`, then re-run with `--yes`.",
                ));
            }
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let items = apply_dev_profile(
                &resolved.path,
                &cwd,
                &allowed_cwds,
                tools.as_deref(),
                with_system_root,
                &env,
                replace,
            )?;
            match format {
                OutputFormat::Json => print_json(&serde_json::json!({
                    "schema_version": CLI_SCHEMA_VERSION,
                    "ok": true,
                    "config_path": resolved.path.display().to_string(),
                    "results": items,
                }))?,
                OutputFormat::Text => {
                    for item in &items {
                        println!(
                            "  {} [{}]: {} ({})",
                            item.alias, item.status, item.executable, item.detail
                        );
                    }
                }
            }
            Ok(0)
        }
        Command::HookClaudePretool => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let Ok(cfg) = OperatorConfig::load(&resolved.path) else {
                // Fail open ONLY on unconfigured hook passthrough so the client's
                // native Bash tool still works before AER config is initialized.
                return Ok(0);
            };
            let mut input = Vec::new();
            const MAX_HOOK_STDIN: usize = 256 * 1024;
            std::io::stdin()
                .take((MAX_HOOK_STDIN + 1) as u64)
                .read_to_end(&mut input)
                .map_err(|err| {
                    CliError::new(
                        ErrorCategory::IoError,
                        format!("failed reading hook payload from stdin: {err}"),
                    )
                })?;
            // Oversized payloads pass through cleanly to the client's original execution path.
            if input.len() > MAX_HOOK_STDIN {
                return Ok(0);
            }
            let aer_exe = std::env::current_exe().map_err(|err| {
                CliError::new(
                    ErrorCategory::IoError,
                    format!("failed resolving current aer executable: {err}"),
                )
            })?;
            if let Some(json_out) =
                handle_claude_pretool_hook(&input, &cfg, parsed.config.as_deref(), &aer_exe)?
            {
                println!("{json_out}");
            }
            Ok(0)
        }
        Command::RouteCheck { command, cwd } => {
            let resolved = resolve_config_path(parsed.config.as_deref())?;
            let cfg = OperatorConfig::load(&resolved.path)?;
            let decision = classify_shell_command(&command, &cfg, cwd.as_deref());
            match format {
                OutputFormat::Json => print_json(&serde_json::json!({
                    "schema_version": CLI_SCHEMA_VERSION,
                    "ok": true,
                    "command": command,
                    "routing": decision,
                }))?,
                OutputFormat::Text => match decision {
                    routing::RouteDecision::Eligible { alias, args } => {
                        println!("eligible: alias={alias} args={args:?}");
                    }
                    routing::RouteDecision::Passthrough { reason } => {
                        println!("passthrough: reason={reason}");
                    }
                },
            }
            Ok(0)
        }
    }
}

fn print_integrations_report(
    reports: &[integrations::ClientStatusReport],
    format: OutputFormat,
) -> Result<(), CliError> {
    match format {
        OutputFormat::Json => print_json(&serde_json::json!({
            "schema_version": CLI_SCHEMA_VERSION,
            "ok": true,
            "clients": reports,
        })),
        OutputFormat::Text => {
            for r in reports {
                let ver = r.detected_version.as_deref().unwrap_or("not_probed");
                println!(
                    "{} [{}]: binary={} version={} mcp_registered={} hook={:?}",
                    r.display_name,
                    r.client.as_str(),
                    r.binary_found,
                    ver,
                    r.mcp_registered,
                    r.hook_registered
                );
                println!("  config: {} (exists={})", r.config_path, r.config_exists);
                println!("  mode:   {}", r.mode_summary);
                for note in &r.notes {
                    println!("  note:   {note}");
                }
            }
            Ok(())
        }
    }
}
