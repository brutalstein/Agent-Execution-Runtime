//! Human-readable and machine-readable (`--format json`) output formatting,
//! RFC 4648 base64 encoding for lossless raw byte transport, and documented
//! exit-code mapping.

use std::io::{self, Write};

use aer_protocol::{ExecutionState, Isolation, Network};
use aer_runtime::{
    CleanupEvidence, ConfigStatus, ConfiguredResourceLimits, ExitReason, MetricObservation,
    NotStarted, ObservedResourceMetrics, Outcome, Output, Receipt, ResourceEvidence, Termination,
    Uncertainty,
};
use serde::Serialize;

use crate::{
    config::{ConfigSource, OperatorConfig},
    diagnostics::{DoctorReport, ProgramDiagnostic},
    engine::PlanStatus,
    error::{CliError, ErrorCategory, category_name},
};

/// Draft CLI machine-readable schema identifier (not a frozen wire protocol).
pub const CLI_SCHEMA_VERSION: &str = "0.1-cli-draft";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Text,
    Json,
}

/// Map a runtime [`Outcome`] to a predictable process exit code while never
/// masking nonzero failures as exit code `0`.
///
/// Convention:
/// - `0`: observed `Exited(Code(0))` with confirmed cleanup
/// - `1..=255`: nonzero exit code (if `code != 0` has low byte `0`, mapped to `1`)
/// - `124`: timeout (`TimedOut` or `DeadlineElapsed`)
/// - `125`: indeterminate outcome or `ExitReason::Other`
/// - `127`: launch failure (`SpawnFailed`)
/// - `128 + (sig & 0x7f)`: Unix signal termination
/// - `130`: cancellation (`Cancelled`)
/// - `2`: CLI usage, config, validation, admission, or authorization error
pub fn exit_code_for_outcome(outcome: Outcome) -> u8 {
    match outcome {
        Outcome::Terminated(Termination::Exited(ExitReason::Code(0))) => 0,
        Outcome::Terminated(Termination::Exited(ExitReason::Code(code))) => {
            let low = code as u8;
            if low == 0 { 1 } else { low }
        }
        Outcome::Terminated(Termination::Exited(ExitReason::Signal(sig))) => {
            128_u8.saturating_add((sig as u8) & 0x7f)
        }
        Outcome::Terminated(Termination::Exited(ExitReason::Other)) => 125,
        Outcome::Terminated(Termination::TimedOut)
        | Outcome::NotStarted(NotStarted::DeadlineElapsed) => 124,
        Outcome::Terminated(Termination::Cancelled)
        | Outcome::NotStarted(NotStarted::Cancelled) => 130,
        Outcome::NotStarted(NotStarted::SpawnFailed) => 127,
        Outcome::Indeterminate(_) => 125,
    }
}

#[derive(Serialize)]
struct JsonErrorEnvelope<'a> {
    schema_version: &'static str,
    ok: bool,
    error: JsonErrorBody<'a>,
}

#[derive(Serialize)]
struct JsonErrorBody<'a> {
    category: ErrorCategory,
    message: &'a str,
    hint: Option<&'a str>,
}

pub fn print_error(err: &CliError, format: OutputFormat) {
    match format {
        OutputFormat::Text => {
            eprintln!("{err}");
        }
        OutputFormat::Json => {
            let envelope = JsonErrorEnvelope {
                schema_version: CLI_SCHEMA_VERSION,
                ok: false,
                error: JsonErrorBody {
                    category: err.category,
                    message: &err.message,
                    hint: err.hint.as_deref(),
                },
            };
            if let Ok(json) = serde_json::to_string_pretty(&envelope) {
                println!("{json}");
            } else {
                eprintln!("{err}");
            }
        }
    }
}

pub fn print_doctor(report: &DoctorReport, format: OutputFormat) -> Result<(), CliError> {
    match format {
        OutputFormat::Json => print_json(report),
        OutputFormat::Text => {
            println!("aer {}", report.version);
            println!("contract={}", report.contract);
            println!("target={}-{}", report.os, report.arch);
            println!("backend={}", report.native_backend);
            println!(
                "config_path={} ({})",
                report.config_path,
                config_source_str(report.config_source)
            );
            println!("config_status={}", report.config_status.as_str());
            if let Some(err) = &report.config_error {
                println!("config_error={err}");
            }
            println!("execution={}", report.execution_status);
            println!("ready_to_execute={}", report.ready_to_execute);
            println!(
                "direct_exec={} ({})",
                report.direct_exec.state.as_str(),
                report.direct_exec.detail
            );
            println!(
                "process_cleanup={} ({})",
                report.process_cleanup.state.as_str(),
                report.process_cleanup.detail
            );
            println!(
                "descriptor_boundary={} ({})",
                report.descriptor_boundary.state.as_str(),
                report.descriptor_boundary.detail
            );
            println!(
                "resource_governance={} ({})",
                report.resource_governance.state.as_str(),
                report.resource_governance.detail
            );
            println!(
                "isolation={} ({})",
                report.filesystem_isolation.state.as_str(),
                report.filesystem_isolation.detail
            );
            println!(
                "network_deny={} ({})",
                report.network_deny.state.as_str(),
                report.network_deny.detail
            );
            println!("approved_programs={}", report.programs.len());
            for prog in &report.programs {
                print_program_line(prog);
            }
            if !report.prerequisites.is_empty() {
                println!("prerequisites:");
                for note in &report.prerequisites {
                    println!("  - {note}");
                }
            }
            if !report.next_steps.is_empty() {
                println!("next_steps:");
                for step in &report.next_steps {
                    println!("  - {step}");
                }
            }
            Ok(())
        }
    }
}

fn print_program_line(prog: &ProgramDiagnostic) {
    let keys = if prog.env_keys.is_empty() {
        "none".to_owned()
    } else {
        prog.env_keys.join(",")
    };
    println!(
        "  program {} [{}] exe={} cwd={} env_keys={}",
        prog.alias,
        prog.state.as_str(),
        prog.executable,
        prog.cwd,
        keys
    );
    if let Some(issue) = &prog.issue {
        println!("    issue: {issue}");
    }
}

#[derive(Serialize)]
struct JsonProgramsList<'a> {
    schema_version: &'static str,
    ok: bool,
    programs: &'a [ProgramDiagnostic],
}

pub fn print_programs_list(
    programs: &[ProgramDiagnostic],
    format: OutputFormat,
) -> Result<(), CliError> {
    match format {
        OutputFormat::Json => print_json(&JsonProgramsList {
            schema_version: CLI_SCHEMA_VERSION,
            ok: true,
            programs,
        }),
        OutputFormat::Text => {
            if programs.is_empty() {
                println!("No approved programs configured.");
                println!("Approve one with: aer approve <alias> --exe <path> --cwd <dir>");
            } else {
                for prog in programs {
                    print_program_line(prog);
                }
            }
            Ok(())
        }
    }
}

#[derive(Serialize)]
struct JsonConfigSummary<'a> {
    schema_version: &'static str,
    ok: bool,
    config_path: String,
    config_source: ConfigSource,
    config_schema_version: u32,
    policy: &'a crate::config::PolicyConfig,
    defaults: &'a crate::config::DefaultsConfig,
    resources: &'a crate::config::ResourcesConfig,
    program_aliases: Vec<&'a str>,
}

/// Print operator configuration without disclosing environment variable values.
pub fn print_config_show(
    config: &OperatorConfig,
    path: &std::path::Path,
    source: ConfigSource,
    format: OutputFormat,
) -> Result<(), CliError> {
    let aliases: Vec<&str> = config.programs.keys().map(String::as_str).collect();
    match format {
        OutputFormat::Json => print_json(&JsonConfigSummary {
            schema_version: CLI_SCHEMA_VERSION,
            ok: true,
            config_path: path.display().to_string(),
            config_source: source,
            config_schema_version: config.schema_version,
            policy: &config.policy,
            defaults: &config.defaults,
            resources: &config.resources,
            program_aliases: aliases,
        }),
        OutputFormat::Text => {
            println!(
                "config_path={} ({})",
                path.display(),
                config_source_str(source)
            );
            println!("schema_version={}", config.schema_version);
            println!(
                "policy: trusted_local={} network_inherit={} cooperative_process_group={}",
                config.policy.allow_trusted_local,
                config.policy.allow_network_inherit,
                config.policy.allow_cooperative_process_group
            );
            println!(
                "defaults: isolation={:?} network={:?} timeout_ms={} output_bytes={}",
                config.defaults.isolation,
                config.defaults.network,
                config.defaults.timeout_ms,
                config.defaults.output_bytes
            );
            println!(
                "approved_programs={} (env values redacted)",
                config.programs.len()
            );
            for (alias, prog) in &config.programs {
                let keys: Vec<&str> = prog.env.keys().map(String::as_str).collect();
                println!(
                    "  {alias}: exe={} cwd={} env_keys=[{}]",
                    prog.executable.display(),
                    prog.cwd.display(),
                    keys.join(", ")
                );
            }
            Ok(())
        }
    }
}

#[derive(Serialize)]
struct JsonPlanReport<'a> {
    schema_version: &'static str,
    ok: bool,
    status: &'static str,
    backend_id: Option<&'static str>,
    error_category: Option<&'static str>,
    message: &'a str,
    hint: Option<&'a str>,
}

pub fn print_plan(status: &PlanStatus, format: OutputFormat) -> Result<u8, CliError> {
    match status {
        PlanStatus::ValidatedOffline => match format {
            OutputFormat::Text => {
                println!("valid request; not admitted or executed");
                Ok(0)
            }
            OutputFormat::Json => {
                print_json(&JsonPlanReport {
                    schema_version: CLI_SCHEMA_VERSION,
                    ok: true,
                    status: "validated_offline",
                    backend_id: None,
                    error_category: None,
                    message: "valid request; no configuration loaded so admission was not evaluated",
                    hint: Some(
                        "Run `aer init --trusted-local` and `aer approve` to enable admission checks.",
                    ),
                })?;
                Ok(0)
            }
        },
        PlanStatus::AdmittedAndAuthorized { backend_id } => match format {
            OutputFormat::Text => {
                println!("valid request; admitted and authorized for {backend_id} (not executed)");
                Ok(0)
            }
            OutputFormat::Json => {
                print_json(&JsonPlanReport {
                    schema_version: CLI_SCHEMA_VERSION,
                    ok: true,
                    status: "admitted_and_authorized",
                    backend_id: Some(backend_id),
                    error_category: None,
                    message: "valid request; admitted and authorized (not executed)",
                    hint: None,
                })?;
                Ok(0)
            }
        },
        PlanStatus::Rejected(err) => match format {
            OutputFormat::Text => {
                eprintln!("{err}");
                Ok(2)
            }
            OutputFormat::Json => {
                print_json(&JsonPlanReport {
                    schema_version: CLI_SCHEMA_VERSION,
                    ok: false,
                    status: "rejected",
                    backend_id: None,
                    error_category: Some(category_name(err.category)),
                    message: &err.message,
                    hint: err.hint.as_deref(),
                })?;
                Ok(2)
            }
        },
    }
}

#[derive(Serialize)]
struct JsonRunReceipt {
    schema_version: &'static str,
    ok: bool,
    cli_exit_code: u8,
    operation_id: u64,
    backend_id: &'static str,
    state: &'static str,
    outcome: JsonOutcome,
    cleanup: &'static str,
    elapsed_ms: u64,
    cancellation_requested: bool,
    deadline_elapsed: bool,
    output: JsonOutput,
    resources: JsonResourceEvidence,
    limits: JsonLimits,
    requirements: JsonRequirements,
}

#[derive(Serialize)]
struct JsonOutcome {
    kind: &'static str,
    exit_code: Option<i32>,
    signal: Option<i32>,
    not_started_reason: Option<&'static str>,
    uncertainty: Option<&'static str>,
}

#[derive(Serialize)]
struct JsonOutput {
    available: bool,
    streams_complete: Option<bool>,
    truncated: Option<bool>,
    is_lossless: Option<bool>,
    stdout_bytes: usize,
    stderr_bytes: usize,
    stdout_total_bytes: u64,
    stderr_total_bytes: u64,
    discarded_bytes: u64,
    stdout_utf8: Option<String>,
    stdout_base64: Option<String>,
    stderr_utf8: Option<String>,
    stderr_base64: Option<String>,
}

#[derive(Serialize)]
struct JsonLimits {
    timeout_ms: u64,
    output_bytes: usize,
}

#[derive(Serialize)]
struct JsonRequirements {
    isolation: &'static str,
    network: &'static str,
}

#[derive(Serialize)]
struct JsonConfiguredLimits {
    cpu_millis: Option<u32>,
    cpu_rate_percent: Option<u32>,
    memory_bytes: Option<u64>,
    max_tasks: Option<u32>,
}

#[derive(Serialize)]
struct JsonObservedMetrics {
    cpu_usage_us: Option<u64>,
    cpu_throttled_periods: Option<u64>,
    cpu_throttled_us: Option<u64>,
    memory_peak_bytes: Option<u64>,
    memory_max_events: Option<u64>,
    memory_oom_events: Option<u64>,
    memory_oom_kill_events: Option<u64>,
    pids_max_events: Option<u64>,
}

#[derive(Serialize)]
struct JsonResourceEvidence {
    requested: Option<JsonConfiguredLimits>,
    config_status: &'static str,
    configured: Option<JsonConfiguredLimits>,
    observed_status: &'static str,
    observed: Option<JsonObservedMetrics>,
}

/// Emit a runtime receipt in either human text mode (preserving raw workload
/// stdout/stderr streams cleanly) or structured JSON mode, returning the
/// process exit code.
pub fn emit_run_receipt(receipt: &Receipt, format: OutputFormat) -> Result<u8, CliError> {
    let exit_code = exit_code_for_outcome(receipt.outcome());
    match format {
        OutputFormat::Text => {
            if let Output::Captured(captured) = receipt.output() {
                if !captured.stdout().is_empty() {
                    let mut out = io::stdout().lock();
                    out.write_all(captured.stdout()).map_err(|err| {
                        CliError::new(
                            ErrorCategory::IoError,
                            format!("failed writing stdout: {err}"),
                        )
                    })?;
                    out.flush().map_err(|err| {
                        CliError::new(
                            ErrorCategory::IoError,
                            format!("failed flushing stdout: {err}"),
                        )
                    })?;
                }
                if !captured.stderr().is_empty() {
                    let mut err_out = io::stderr().lock();
                    err_out.write_all(captured.stderr()).map_err(|err| {
                        CliError::new(
                            ErrorCategory::IoError,
                            format!("failed writing stderr: {err}"),
                        )
                    })?;
                    err_out.flush().map_err(|err| {
                        CliError::new(
                            ErrorCategory::IoError,
                            format!("failed flushing stderr: {err}"),
                        )
                    })?;
                }
                if captured.truncated() {
                    eprintln!(
                        "aer notice: output truncated to {} bytes ({} bytes discarded across stdout/stderr)",
                        captured.retained_bytes(),
                        captured.discarded_bytes()
                    );
                }
                if !captured.streams_complete() {
                    eprintln!("aer notice: output streams were incomplete at cleanup boundary");
                }
            }
            // Emit non-normal lifecycle diagnostics to stderr only (never stdout).
            match receipt.outcome() {
                Outcome::Terminated(Termination::Exited(ExitReason::Code(_))) => {}
                Outcome::Terminated(Termination::Exited(ExitReason::Signal(sig))) => {
                    eprintln!("aer notice: process terminated by signal {sig}");
                }
                Outcome::Terminated(Termination::Exited(ExitReason::Other)) => {
                    eprintln!("aer notice: process exited with platform-specific status");
                }
                Outcome::Terminated(Termination::TimedOut)
                | Outcome::NotStarted(NotStarted::DeadlineElapsed) => {
                    eprintln!(
                        "aer notice: execution timed out after {} ms",
                        receipt.limits().timeout_ms
                    );
                }
                Outcome::Terminated(Termination::Cancelled)
                | Outcome::NotStarted(NotStarted::Cancelled) => {
                    eprintln!("aer notice: execution cancelled");
                }
                Outcome::NotStarted(NotStarted::SpawnFailed) => {
                    eprintln!(
                        "aer notice: failed to launch executable (check `aer doctor` for path and permissions)"
                    );
                }
                Outcome::Indeterminate(reason) => {
                    eprintln!("aer notice: execution outcome is indeterminate: {reason}");
                }
            }
            Ok(exit_code)
        }
        OutputFormat::Json => {
            let doc = build_json_receipt(receipt, exit_code);
            print_json(&doc)?;
            Ok(exit_code)
        }
    }
}

fn build_json_receipt(receipt: &Receipt, cli_exit_code: u8) -> JsonRunReceipt {
    let outcome = match receipt.outcome() {
        Outcome::Terminated(Termination::Exited(ExitReason::Code(code))) => JsonOutcome {
            kind: "exited",
            exit_code: Some(code),
            signal: None,
            not_started_reason: None,
            uncertainty: None,
        },
        Outcome::Terminated(Termination::Exited(ExitReason::Signal(sig))) => JsonOutcome {
            kind: "signaled",
            exit_code: None,
            signal: Some(sig),
            not_started_reason: None,
            uncertainty: None,
        },
        Outcome::Terminated(Termination::Exited(ExitReason::Other)) => JsonOutcome {
            kind: "exited_other",
            exit_code: None,
            signal: None,
            not_started_reason: None,
            uncertainty: None,
        },
        Outcome::Terminated(Termination::Cancelled) => JsonOutcome {
            kind: "cancelled",
            exit_code: None,
            signal: None,
            not_started_reason: None,
            uncertainty: None,
        },
        Outcome::Terminated(Termination::TimedOut) => JsonOutcome {
            kind: "timed_out",
            exit_code: None,
            signal: None,
            not_started_reason: None,
            uncertainty: None,
        },
        Outcome::NotStarted(reason) => JsonOutcome {
            kind: "not_started",
            exit_code: None,
            signal: None,
            not_started_reason: Some(match reason {
                NotStarted::SpawnFailed => "spawn_failed",
                NotStarted::Cancelled => "cancelled",
                NotStarted::DeadlineElapsed => "deadline_elapsed",
            }),
            uncertainty: None,
        },
        Outcome::Indeterminate(reason) => JsonOutcome {
            kind: "indeterminate",
            exit_code: None,
            signal: None,
            not_started_reason: None,
            uncertainty: Some(match reason {
                Uncertainty::BackendIndeterminate => "backend_indeterminate",
                Uncertainty::CleanupUnconfirmed => "cleanup_unconfirmed",
                Uncertainty::OutputBudgetViolated => "output_budget_violated",
                Uncertainty::ContradictoryControlReport => "contradictory_control_report",
            }),
        },
    };

    let output = match receipt.output() {
        Output::Unavailable => JsonOutput {
            available: false,
            streams_complete: None,
            truncated: None,
            is_lossless: None,
            stdout_bytes: 0,
            stderr_bytes: 0,
            stdout_total_bytes: 0,
            stderr_total_bytes: 0,
            discarded_bytes: 0,
            stdout_utf8: None,
            stdout_base64: None,
            stderr_utf8: None,
            stderr_base64: None,
        },
        Output::Captured(cap) => JsonOutput {
            available: true,
            streams_complete: Some(cap.streams_complete()),
            truncated: Some(cap.truncated()),
            is_lossless: Some(cap.is_lossless()),
            stdout_bytes: cap.stdout().len(),
            stderr_bytes: cap.stderr().len(),
            stdout_total_bytes: cap.stdout_total_bytes(),
            stderr_total_bytes: cap.stderr_total_bytes(),
            discarded_bytes: cap.discarded_bytes(),
            stdout_utf8: std::str::from_utf8(cap.stdout()).ok().map(str::to_owned),
            stdout_base64: Some(encode_base64(cap.stdout())),
            stderr_utf8: std::str::from_utf8(cap.stderr()).ok().map(str::to_owned),
            stderr_base64: Some(encode_base64(cap.stderr())),
        },
    };

    JsonRunReceipt {
        schema_version: CLI_SCHEMA_VERSION,
        ok: receipt.outcome().exited_zero(),
        cli_exit_code,
        operation_id: receipt.operation_id(),
        backend_id: receipt.backend_id(),
        state: state_str(receipt.state()),
        outcome,
        cleanup: match receipt.cleanup() {
            CleanupEvidence::NotApplicable => "not_applicable",
            CleanupEvidence::Confirmed => "confirmed",
            CleanupEvidence::Unconfirmed => "unconfirmed",
        },
        elapsed_ms: receipt.elapsed().as_millis().min(u64::MAX as u128) as u64,
        cancellation_requested: receipt.cancellation_requested(),
        deadline_elapsed: receipt.deadline_elapsed(),
        output,
        resources: map_resources(receipt.resources()),
        limits: JsonLimits {
            timeout_ms: receipt.limits().timeout_ms,
            output_bytes: receipt.limits().output_bytes,
        },
        requirements: JsonRequirements {
            isolation: match receipt.requirements().isolation {
                Isolation::Required => "required",
                Isolation::TrustedLocal => "trusted_local",
            },
            network: match receipt.requirements().network {
                Network::Deny => "deny",
                Network::Inherit => "inherit",
            },
        },
    }
}

fn map_limits(limits: ConfiguredResourceLimits) -> JsonConfiguredLimits {
    JsonConfiguredLimits {
        cpu_millis: limits.cpu_millis,
        cpu_rate_percent: limits.cpu_rate_percent,
        memory_bytes: limits.memory_bytes,
        max_tasks: limits.max_tasks,
    }
}

fn map_metrics(metrics: ObservedResourceMetrics) -> JsonObservedMetrics {
    JsonObservedMetrics {
        cpu_usage_us: metrics.cpu_usage_us,
        cpu_throttled_periods: metrics.cpu_throttled_periods,
        cpu_throttled_us: metrics.cpu_throttled_us,
        memory_peak_bytes: metrics.memory_peak_bytes,
        memory_max_events: metrics.memory_max_events,
        memory_oom_events: metrics.memory_oom_events,
        memory_oom_kill_events: metrics.memory_oom_kill_events,
        pids_max_events: metrics.pids_max_events,
    }
}

fn map_resources(resources: &ResourceEvidence) -> JsonResourceEvidence {
    let (observed_status, observed) = match resources.observed {
        MetricObservation::Unavailable => ("unavailable", None),
        MetricObservation::Partial(m) => ("partial", Some(map_metrics(m))),
        MetricObservation::Complete(m) => ("complete", Some(map_metrics(m))),
    };
    JsonResourceEvidence {
        requested: resources.requested.map(map_limits),
        config_status: match resources.config_status {
            ConfigStatus::NotRequested => "not_requested",
            ConfigStatus::Configured => "configured",
            ConfigStatus::Failed => "failed",
        },
        configured: resources.configured.map(map_limits),
        observed_status,
        observed,
    }
}

fn state_str(state: ExecutionState) -> &'static str {
    match state {
        ExecutionState::Accepted => "accepted",
        ExecutionState::Running => "running",
        ExecutionState::Exited => "exited",
        ExecutionState::Cancelled => "cancelled",
        ExecutionState::TimedOut => "timed_out",
        ExecutionState::SpawnFailed => "spawn_failed",
        ExecutionState::Indeterminate => "indeterminate",
    }
}

pub fn config_source_str(source: ConfigSource) -> &'static str {
    match source {
        ConfigSource::CliFlag => "cli_flag",
        ConfigSource::EnvVar => "env_var",
        ConfigSource::UserDefault => "user_default",
    }
}

pub fn print_json<T: Serialize>(value: &T) -> Result<(), CliError> {
    let stdout = io::stdout();
    let mut writer = io::BufWriter::with_capacity(8 * 1024, stdout.lock());
    serde_json::to_writer_pretty(&mut writer, value).map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to serialize JSON output: {err}"),
        )
    })?;
    writer
        .write_all(b"\n")
        .and_then(|()| writer.flush())
        .map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to write JSON output: {err}"),
            )
        })
}

/// Standard RFC 4648 base64 encoder with padding for lossless binary output in JSON.
pub fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    let (chunks, rem) = bytes.as_chunks::<3>();
    for chunk in chunks {
        let triple = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(TABLE[((triple >> 18) & 0x3f) as usize]);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize]);
        out.push(TABLE[((triple >> 6) & 0x3f) as usize]);
        out.push(TABLE[(triple & 0x3f) as usize]);
    }
    if rem.len() == 1 {
        let triple = (rem[0] as u32) << 16;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize]);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize]);
        out.push(b'=');
        out.push(b'=');
    } else if rem.len() == 2 {
        let triple = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
        out.push(TABLE[((triple >> 18) & 0x3f) as usize]);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize]);
        out.push(TABLE[((triple >> 6) & 0x3f) as usize]);
        out.push(b'=');
    }
    // All pushed bytes are strictly ASCII from `TABLE` or `b'='`.
    String::from_utf8(out).expect("base64 output is valid ASCII")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (input, expected) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
            (&[0, 255, 10], "AP8K"),
        ] {
            assert_eq!(encode_base64(input), expected);
        }
    }

    #[test]
    fn exit_code_mapping_preserves_nonzero_and_never_masks_256_as_zero() {
        assert_eq!(
            exit_code_for_outcome(Outcome::Terminated(Termination::Exited(ExitReason::Code(
                0
            )))),
            0
        );
        assert_eq!(
            exit_code_for_outcome(Outcome::Terminated(Termination::Exited(ExitReason::Code(
                7
            )))),
            7
        );
        assert_eq!(
            exit_code_for_outcome(Outcome::Terminated(Termination::Exited(ExitReason::Code(
                256
            )))),
            1
        );
        assert_eq!(
            exit_code_for_outcome(Outcome::Terminated(Termination::Exited(
                ExitReason::Signal(15)
            ))),
            143
        );
        assert_eq!(
            exit_code_for_outcome(Outcome::Terminated(Termination::TimedOut)),
            124
        );
        assert_eq!(
            exit_code_for_outcome(Outcome::Terminated(Termination::Cancelled)),
            130
        );
        assert_eq!(
            exit_code_for_outcome(Outcome::NotStarted(NotStarted::SpawnFailed)),
            127
        );
        assert_eq!(
            exit_code_for_outcome(Outcome::Indeterminate(Uncertainty::CleanupUnconfirmed)),
            125
        );
    }
}
