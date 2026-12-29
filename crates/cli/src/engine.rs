//! Single reusable execution and dry-run planning pipeline connecting
//! [`OperatorConfig`] directly to the real native backend and [`aer_runtime::Runtime`].
//!
//! No secondary process spawner or shell wrapper exists in `aer-cli`.

use std::path::Path;

use aer_protocol::{Request, admit};
use aer_runtime::{Backend, CancellationToken, Receipt, Runtime};

use crate::{
    config::{ApprovedProgramConfig, OperatorConfig},
    error::{CliError, ErrorCategory},
};

/// Native backend identifier compiled into this binary.
pub fn compiled_native_backend() -> &'static str {
    #[cfg(windows)]
    {
        "aer-backend-windows"
    }
    #[cfg(target_os = "linux")]
    {
        "aer-backend-unix-linux"
    }
    #[cfg(target_os = "macos")]
    {
        "aer-backend-unix-darwin"
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        "unsupported"
    }
}

/// Validate a single program entry against the actual native backend constructor.
pub(crate) fn validate_program_with_native_backend(
    alias: &str,
    entry: &ApprovedProgramConfig,
) -> Result<(), CliError> {
    let env_pairs: Vec<(String, String)> = entry
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    #[cfg(windows)]
    {
        aer_backend_windows::WindowsBackend::new(
            alias.to_owned(),
            entry.executable.clone(),
            entry.cwd.clone(),
            env_pairs,
        )
        .map(|_| ())
        .map_err(|err| {
            CliError::new(
                ErrorCategory::BackendConfigInvalid,
                format!("Windows backend rejected `{alias}`: {err}"),
            )
            .with_hint(
                "Windows requires a canonical drive-qualified native `.exe`, an existing \
                 working directory, and valid ASCII environment keys.",
            )
        })
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        aer_backend_unix::UnixBackend::new(
            alias.to_owned(),
            entry.executable.clone(),
            entry.cwd.clone(),
            env_pairs,
        )
        .map(|_| ())
        .map_err(|err| {
            CliError::new(
                ErrorCategory::BackendConfigInvalid,
                format!("Unix backend rejected `{alias}`: {err}"),
            )
            .with_hint(
                "Unix requires an executable canonical native ELF (Linux) or Mach-O (macOS) \
                 binary (scripts are not permitted), an existing working directory, and valid \
                 environment keys.",
            )
        })
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (alias, env_pairs);
        Err(CliError::new(
            ErrorCategory::UnsupportedPlatform,
            "no native execution backend is implemented for this operating system",
        ))
    }
}

#[cfg(windows)]
pub(crate) fn build_windows_backend(
    config: &OperatorConfig,
    target_alias: Option<&str>,
    cwd_override: Option<&Path>,
) -> Result<aer_backend_windows::WindowsBackend, CliError> {
    use aer_backend_windows::{JobLimits, WindowsBackend};

    let mut entries: Vec<(&String, &ApprovedProgramConfig)> = match target_alias {
        Some(alias) => match config.programs.get_key_value(alias) {
            Some(pair) => vec![pair],
            None => {
                return Err(CliError::new(
                    ErrorCategory::AuthorizationRejected,
                    format!("program alias `{alias}` is not approved in configuration"),
                )
                .with_hint(
                    "Approve it with `aer approve <alias> --exe <path> --cwd <dir>` \
                     or list approved aliases with `aer programs list`.",
                ));
            }
        },
        None => config.programs.iter().collect(),
    };
    if entries.is_empty() {
        return Err(CliError::new(
            ErrorCategory::AuthorizationRejected,
            "no programs are approved in the operator configuration",
        )
        .with_hint(
            "Approve a native executable with `aer approve <alias> --exe <path> --cwd <dir>`.",
        ));
    }

    let (first_alias, first_prog) = entries.remove(0);
    let (first_cwd, _) = first_prog.resolve_authorized_cwd(cwd_override)?;
    let mut backend = WindowsBackend::new(
        first_alias.clone(),
        first_prog.executable.clone(),
        first_cwd,
        first_prog
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
    .map_err(|err| {
        CliError::new(
            ErrorCategory::BackendConfigInvalid,
            format!("failed to configure approved program `{first_alias}`: {err}"),
        )
        .with_hint("Run `aer doctor` to verify executable and working directory paths.")
    })?;

    for (alias, prog) in entries {
        backend = backend
            .approve(
                alias.clone(),
                prog.executable.clone(),
                prog.cwd.clone(),
                prog.env
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            )
            .map_err(|err| {
                CliError::new(
                    ErrorCategory::BackendConfigInvalid,
                    format!("failed to configure approved program `{alias}`: {err}"),
                )
            })?;
    }

    let default_limits = JobLimits::default();
    let active_processes = config
        .resources
        .windows
        .active_processes
        .unwrap_or_else(|| default_limits.active_processes());
    let committed_bytes = match config.resources.windows.committed_bytes {
        Some(bytes) => usize::try_from(bytes).map_err(|_| {
            CliError::new(
                ErrorCategory::ConfigInvalid,
                "resources.windows.committed_bytes exceeds platform address space",
            )
        })?,
        None => default_limits.committed_bytes(),
    };
    let mut limits = JobLimits::new(active_processes, committed_bytes).map_err(|err| {
        CliError::new(
            ErrorCategory::ConfigInvalid,
            format!("invalid Windows job limits: {err}"),
        )
    })?;
    if let Some(percent) = config.resources.windows.cpu_rate_percent {
        limits = limits.with_cpu_rate_percent(percent).map_err(|err| {
            CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("invalid Windows CPU rate cap: {err}"),
            )
        })?;
    }
    Ok(backend.with_job_limits(limits))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn build_unix_backend(
    config: &OperatorConfig,
    target_alias: Option<&str>,
    cwd_override: Option<&Path>,
) -> Result<aer_backend_unix::UnixBackend, CliError> {
    use aer_backend_unix::UnixBackend;

    let mut entries: Vec<(&String, &ApprovedProgramConfig)> = match target_alias {
        Some(alias) => match config.programs.get_key_value(alias) {
            Some(pair) => vec![pair],
            None => {
                return Err(CliError::new(
                    ErrorCategory::AuthorizationRejected,
                    format!("program alias `{alias}` is not approved in configuration"),
                )
                .with_hint(
                    "Approve it with `aer approve <alias> --exe <path> --cwd <dir>` \
                     or list approved aliases with `aer programs list`.",
                ));
            }
        },
        None => config.programs.iter().collect(),
    };
    if entries.is_empty() {
        return Err(CliError::new(
            ErrorCategory::AuthorizationRejected,
            "no programs are approved in the operator configuration",
        )
        .with_hint(
            "Approve a native executable with `aer approve <alias> --exe <path> --cwd <dir>`.",
        ));
    }

    let (first_alias, first_prog) = entries.remove(0);
    let (first_cwd, _) = first_prog.resolve_authorized_cwd(cwd_override)?;
    let mut backend = UnixBackend::new(
        first_alias.clone(),
        first_prog.executable.clone(),
        first_cwd,
        first_prog
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
    .map_err(|err| {
        CliError::new(
            ErrorCategory::BackendConfigInvalid,
            format!("failed to configure approved program `{first_alias}`: {err}"),
        )
        .with_hint("Run `aer doctor` to verify executable and working directory paths.")
    })?;

    for (alias, prog) in entries {
        backend = backend
            .approve(
                alias.clone(),
                prog.executable.clone(),
                prog.cwd.clone(),
                prog.env
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            )
            .map_err(|err| {
                CliError::new(
                    ErrorCategory::BackendConfigInvalid,
                    format!("failed to configure approved program `{alias}`: {err}"),
                )
            })?;
    }

    #[cfg(target_os = "linux")]
    if let Some(parent) = &config.resources.linux.cgroup_parent {
        let cpu = config.resources.linux.cpu_millis.unwrap_or(1000);
        let mem = config
            .resources
            .linux
            .memory_bytes
            .unwrap_or(1024 * 1024 * 1024);
        let tasks = config.resources.linux.tasks.unwrap_or(64);
        let limits = aer_backend_unix::ResourceLimits::new(cpu, mem, tasks).map_err(|err| {
            CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("invalid Linux cgroup resource limits: {err}"),
            )
        })?;
        backend = backend
            .with_resource_group(parent.clone(), limits)
            .map_err(|err| {
                CliError::new(
                    ErrorCategory::BackendConfigInvalid,
                    format!(
                        "delegated Linux cgroup v2 parent {} is invalid or unavailable: {err}",
                        parent.display()
                    ),
                )
                .with_hint(
                    "Verify the delegated cgroup v2 parent with `aer doctor`, or unset \
                     `resources.linux.cgroup_parent` if not running inside a delegated subtree.",
                )
            })?;
    }

    Ok(backend)
}

/// Dry-run plan outcome produced without spawning any process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanStatus {
    ValidatedOffline,
    AdmittedAndAuthorized { backend_id: &'static str },
    Rejected(CliError),
}

/// Validate a request and, when an operator configuration is provided, evaluate
/// admission and backend authorization without launching any process.
pub fn plan_request(
    request: Request,
    config: Option<&OperatorConfig>,
) -> Result<PlanStatus, CliError> {
    plan_request_with_cwd(request, config, None)
}

/// Validate and dry-run admission/authorization with an optional workspace-scoped `cwd`.
pub fn plan_request_with_cwd(
    request: Request,
    config: Option<&OperatorConfig>,
    cwd: Option<&Path>,
) -> Result<PlanStatus, CliError> {
    let validated = request.validate().map_err(CliError::from_validation)?;
    let Some(config) = config else {
        return Ok(PlanStatus::ValidatedOffline);
    };
    let policy = config.policy.to_operator_policy();

    #[cfg(windows)]
    {
        let backend = match build_windows_backend(config, Some(validated.program()), cwd) {
            Ok(backend) => backend,
            Err(err) => {
                // Still check admission against native capabilities first so
                // unsupported isolation/policy errors surface clearly even if
                // the alias is not yet approved.
                let caps = aer_protocol::BackendCapabilities {
                    direct_exec: true,
                    process_tree_cleanup: true,
                    cooperative_process_group: false,
                    filesystem_isolation: false,
                    network_deny: false,
                    max_timeout_ms: aer_protocol::MAX_TIMEOUT_MS,
                    max_output_bytes: aer_protocol::MAX_OUTPUT_BYTES,
                };
                if let Err(admit_err) = admit(&validated, caps, policy) {
                    return Ok(PlanStatus::Rejected(CliError::from_admission(admit_err)));
                }
                return Ok(PlanStatus::Rejected(err));
            }
        };
        if let Err(admit_err) = admit(&validated, backend.capabilities(), policy) {
            return Ok(PlanStatus::Rejected(CliError::from_admission(admit_err)));
        }
        if let Err(auth_err) = backend.authorize(&validated) {
            return Ok(PlanStatus::Rejected(CliError::from_authorization(auth_err)));
        }
        Ok(PlanStatus::AdmittedAndAuthorized {
            backend_id: backend.identity(),
        })
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let backend = match build_unix_backend(config, Some(validated.program()), cwd) {
            Ok(backend) => backend,
            Err(err) => {
                let caps = aer_protocol::BackendCapabilities {
                    direct_exec: true,
                    process_tree_cleanup: false,
                    cooperative_process_group: true,
                    filesystem_isolation: false,
                    network_deny: false,
                    max_timeout_ms: aer_protocol::MAX_TIMEOUT_MS,
                    max_output_bytes: aer_protocol::MAX_OUTPUT_BYTES,
                };
                if let Err(admit_err) = admit(&validated, caps, policy) {
                    return Ok(PlanStatus::Rejected(CliError::from_admission(admit_err)));
                }
                return Ok(PlanStatus::Rejected(err));
            }
        };
        if let Err(admit_err) = admit(&validated, backend.capabilities(), policy) {
            return Ok(PlanStatus::Rejected(CliError::from_admission(admit_err)));
        }
        if let Err(auth_err) = backend.authorize(&validated) {
            return Ok(PlanStatus::Rejected(CliError::from_authorization(auth_err)));
        }
        Ok(PlanStatus::AdmittedAndAuthorized {
            backend_id: backend.identity(),
        })
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = policy;
        Ok(PlanStatus::Rejected(CliError::new(
            ErrorCategory::UnsupportedPlatform,
            "no native backend is available on this platform",
        )))
    }
}

/// Execute a request through the real native backend and `aer_runtime::Runtime`.
pub fn execute_request(
    config: &OperatorConfig,
    request: Request,
    cancellation: &CancellationToken,
) -> Result<Receipt, CliError> {
    execute_request_with_cwd(config, request, None, cancellation)
}

/// Execute a request with an optional operator-authorized workspace `cwd`.
pub fn execute_request_with_cwd(
    config: &OperatorConfig,
    request: Request,
    cwd: Option<&Path>,
    cancellation: &CancellationToken,
) -> Result<Receipt, CliError> {
    let policy = config.policy.to_operator_policy();

    #[cfg(windows)]
    {
        let backend = match build_windows_backend(config, Some(request.program.as_str()), cwd) {
            Ok(backend) => backend,
            Err(err) => {
                let validated = request.validate().map_err(CliError::from_validation)?;
                let caps = aer_protocol::BackendCapabilities {
                    direct_exec: true,
                    process_tree_cleanup: true,
                    cooperative_process_group: false,
                    filesystem_isolation: false,
                    network_deny: false,
                    max_timeout_ms: aer_protocol::MAX_TIMEOUT_MS,
                    max_output_bytes: aer_protocol::MAX_OUTPUT_BYTES,
                };
                admit(&validated, caps, policy).map_err(CliError::from_admission)?;
                return Err(err);
            }
        };
        let mut runtime = Runtime::new(backend, policy);
        runtime
            .execute(request, cancellation)
            .map_err(CliError::from_rejection)
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let backend = match build_unix_backend(config, Some(request.program.as_str()), cwd) {
            Ok(backend) => backend,
            Err(err) => {
                let validated = request.validate().map_err(CliError::from_validation)?;
                let caps = aer_protocol::BackendCapabilities {
                    direct_exec: true,
                    process_tree_cleanup: false,
                    cooperative_process_group: true,
                    filesystem_isolation: false,
                    network_deny: false,
                    max_timeout_ms: aer_protocol::MAX_TIMEOUT_MS,
                    max_output_bytes: aer_protocol::MAX_OUTPUT_BYTES,
                };
                admit(&validated, caps, policy).map_err(CliError::from_admission)?;
                return Err(err);
            }
        };
        let mut runtime = Runtime::new(backend, policy);
        runtime
            .execute(request, cancellation)
            .map_err(CliError::from_rejection)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (request, cwd, policy, cancellation);
        Err(CliError::new(
            ErrorCategory::UnsupportedPlatform,
            "no native backend is available on this platform",
        ))
    }
}
