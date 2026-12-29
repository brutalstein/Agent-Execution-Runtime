//! Structured diagnostic inspection for `aer doctor` (human and JSON modes).
//! Clearly separates supported, configured, available, verified, unsupported,
//! and misconfigured states without fabricating capabilities.

use std::{env, path::Path};

use aer_protocol::CONTRACT_REVISION;
use serde::Serialize;

use crate::{
    config::{ConfigSource, OperatorConfig, ResolvedConfigPath},
    engine::{compiled_native_backend, validate_program_with_native_backend},
    error::ErrorCategory,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityState {
    Supported,
    Configured,
    Available,
    Verified,
    Unsupported,
    Misconfigured,
}

impl CapabilityState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Configured => "configured",
            Self::Available => "available",
            Self::Verified => "verified",
            Self::Unsupported => "unsupported",
            Self::Misconfigured => "misconfigured",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CapabilityEntry {
    pub state: CapabilityState,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProgramDiagnostic {
    pub alias: String,
    pub executable: String,
    pub cwd: String,
    pub env_keys: Vec<String>,
    pub state: CapabilityState,
    pub issue: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub schema_version: &'static str,
    pub version: &'static str,
    pub contract: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
    pub native_backend: &'static str,
    pub config_path: String,
    pub config_source: ConfigSource,
    pub config_status: CapabilityState,
    pub config_error: Option<String>,
    pub execution_status: &'static str,
    pub ready_to_execute: bool,
    pub direct_exec: CapabilityEntry,
    pub process_cleanup: CapabilityEntry,
    pub descriptor_boundary: CapabilityEntry,
    pub resource_governance: CapabilityEntry,
    pub filesystem_isolation: CapabilityEntry,
    pub network_deny: CapabilityEntry,
    pub programs: Vec<ProgramDiagnostic>,
    pub prerequisites: Vec<String>,
    pub next_steps: Vec<String>,
}

pub fn run_doctor(resolved: &ResolvedConfigPath) -> DoctorReport {
    let native_backend = compiled_native_backend();
    let mut prerequisites = Vec::new();
    let mut next_steps = Vec::new();

    #[cfg(windows)]
    {
        prerequisites.push(
            "Windows native backend requires canonical drive-qualified `.exe` targets and \
             explicit environment blocks (include `SystemRoot` if the target executable needs it)."
                .into(),
        );
    }
    #[cfg(target_os = "linux")]
    {
        prerequisites.push(
            "Linux native backend requires Linux 5.11+ with `close_range(CLOSE_RANGE_CLOEXEC)` \
             permitted and executable native ELF binaries."
                .into(),
        );
        prerequisites.push(
            "Optional Linux cgroup v2 resource governance requires running inside an exclusively \
             delegated cgroup v2 subtree with cpu, memory, and pids controllers enabled."
                .into(),
        );
    }
    #[cfg(target_os = "macos")]
    {
        prerequisites.push(
            "macOS native backend uses `posix_spawn` with `CLOEXEC_DEFAULT` and `SETSID` on \
             executable native Mach-O binaries (tested on macOS 15 ARM64)."
                .into(),
        );
    }

    let direct_exec = if native_backend == "unsupported" {
        CapabilityEntry {
            state: CapabilityState::Unsupported,
            detail: "no native execution backend compiled for this OS".into(),
        }
    } else {
        CapabilityEntry {
            state: CapabilityState::Available,
            detail: format!("direct exec via {native_backend} (no shell rewriting)"),
        }
    };

    let process_cleanup = {
        #[cfg(windows)]
        {
            CapabilityEntry {
                state: CapabilityState::Available,
                detail: "Windows Job Object member termination with verified handle snapshot"
                    .into(),
            }
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            CapabilityEntry {
                state: CapabilityState::Supported,
                detail: "cooperative Unix process groups (requires explicit operator opt-in; \
                         descendants may leave without cgroup v2)"
                    .into(),
            }
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            CapabilityEntry {
                state: CapabilityState::Unsupported,
                detail: "unsupported on this OS".into(),
            }
        }
    };

    let descriptor_boundary = {
        #[cfg(windows)]
        {
            CapabilityEntry {
                state: CapabilityState::Available,
                detail: "PROC_THREAD_ATTRIBUTE_HANDLE_LIST explicit handle allowlist".into(),
            }
        }
        #[cfg(target_os = "linux")]
        {
            CapabilityEntry {
                state: CapabilityState::Available,
                detail: "fail-closed close_range(CLOSE_RANGE_CLOEXEC) before execve".into(),
            }
        }
        #[cfg(target_os = "macos")]
        {
            CapabilityEntry {
                state: CapabilityState::Available,
                detail: "posix_spawn POSIX_SPAWN_CLOEXEC_DEFAULT allowlist".into(),
            }
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            CapabilityEntry {
                state: CapabilityState::Unsupported,
                detail: "unsupported on this OS".into(),
            }
        }
    };

    let filesystem_isolation = CapabilityEntry {
        state: CapabilityState::Unsupported,
        detail: "trusted-local only; no filesystem sandbox is enforced".into(),
    };
    let network_deny = CapabilityEntry {
        state: CapabilityState::Unsupported,
        detail: "trusted-local only; no network denial is enforced".into(),
    };

    let (config_status, config_error, loaded_config) = match OperatorConfig::load(&resolved.path) {
        Ok(cfg) => (CapabilityState::Configured, None, Some(cfg)),
        Err(err) if err.category == ErrorCategory::ConfigMissing => {
            next_steps.push(
                "Initialize configuration: `aer init --trusted-local` (or `aer init` for default-deny)."
                    .into(),
            );
            (CapabilityState::Unsupported, Some(err.message), None)
        }
        Err(err) => {
            next_steps
                .push("Fix the configuration file or reinitialize with `aer init --force`.".into());
            (CapabilityState::Misconfigured, Some(err.message), None)
        }
    };

    let resource_governance = inspect_resource_governance(loaded_config.as_ref());
    let programs = loaded_config
        .as_ref()
        .map(inspect_programs)
        .unwrap_or_default();

    let (execution_status, ready_to_execute) = match (&loaded_config, config_status) {
        (None, CapabilityState::Misconfigured) => ("misconfigured", false),
        (None, _) => ("unconfigured", false),
        (Some(cfg), _) => {
            let policy_ok = cfg.policy.allow_trusted_local
                && cfg.policy.allow_network_inherit
                && (!cfg!(unix) || cfg.policy.allow_cooperative_process_group);
            let available_programs = programs
                .iter()
                .filter(|p| p.state == CapabilityState::Available)
                .count();
            if native_backend == "unsupported" {
                ("unsupported", false)
            } else if resource_governance.state == CapabilityState::Misconfigured {
                next_steps.push(
                    "Fix or unset misconfigured resource limits in config.toml before executing."
                        .into(),
                );
                ("misconfigured", false)
            } else if !policy_ok {
                next_steps.push(
                    "Operator policy currently denies trusted-local execution; run \
                     `aer init --trusted-local --force` or enable `[policy]` flags in config.toml."
                        .into(),
                );
                ("not_authorized", false)
            } else if programs.is_empty() {
                next_steps.push(
                    "Approve a native executable: `aer approve <alias> --exe <path> --cwd <dir>`."
                        .into(),
                );
                ("no_programs", false)
            } else if available_programs == 0 {
                next_steps.push(
                    "One or more approved executables or working directories are missing; update \
                     them with `aer approve <alias> --replace ...`."
                        .into(),
                );
                ("programs_unavailable", false)
            } else {
                ("ready", true)
            }
        }
    };

    DoctorReport {
        schema_version: crate::output::CLI_SCHEMA_VERSION,
        version: env!("CARGO_PKG_VERSION"),
        contract: CONTRACT_REVISION,
        os: env::consts::OS,
        arch: env::consts::ARCH,
        native_backend,
        config_path: resolved.path.display().to_string(),
        config_source: resolved.source,
        config_status,
        config_error,
        execution_status,
        ready_to_execute,
        direct_exec,
        process_cleanup,
        descriptor_boundary,
        resource_governance,
        filesystem_isolation,
        network_deny,
        programs,
        prerequisites,
        next_steps,
    }
}

fn inspect_resource_governance(config: Option<&OperatorConfig>) -> CapabilityEntry {
    #[cfg(windows)]
    {
        if let Some(cfg) = config {
            let custom = cfg.resources.windows.active_processes.is_some()
                || cfg.resources.windows.committed_bytes.is_some()
                || cfg.resources.windows.cpu_rate_percent.is_some();
            if custom {
                return CapabilityEntry {
                    state: CapabilityState::Configured,
                    detail: "Windows Job Object quotas configured (active processes, committed \
                             memory, optional CPU hard cap, UI restrictions)"
                        .into(),
                };
            }
        }
        CapabilityEntry {
            state: CapabilityState::Available,
            detail: "Windows Job Object default quotas (64 active processes, 1 GiB committed \
                     bytes, UI restrictions)"
                .into(),
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(cfg) = config
            && let Some(parent) = &cfg.resources.linux.cgroup_parent
        {
            return match aer_linux_resources::validate_delegated_parent(parent) {
                Ok(canonical) => CapabilityEntry {
                    state: CapabilityState::Verified,
                    detail: format!(
                        "delegated Linux cgroup v2 parent verified at {}",
                        canonical.display()
                    ),
                },
                Err(err) => CapabilityEntry {
                    state: CapabilityState::Misconfigured,
                    detail: format!(
                        "configured cgroup_parent {} failed validation: {err}",
                        parent.display()
                    ),
                },
            };
        }
        CapabilityEntry {
            state: CapabilityState::Supported,
            detail: "Linux cgroup v2 supported when configured with an exclusively delegated \
                     parent (cpu, memory, pids)"
                .into(),
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = config;
        CapabilityEntry {
            state: CapabilityState::Unsupported,
            detail: "macOS does not provide cgroup/Job Object resource quotas in this backend"
                .into(),
        }
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = config;
        CapabilityEntry {
            state: CapabilityState::Unsupported,
            detail: "unsupported on this OS".into(),
        }
    }
}

fn inspect_programs(config: &OperatorConfig) -> Vec<ProgramDiagnostic> {
    config
        .programs
        .iter()
        .map(|(alias, entry)| {
            let env_keys: Vec<String> = entry.env.keys().cloned().collect();
            let (state, issue) = match validate_program_with_native_backend(alias, entry) {
                Ok(()) => (CapabilityState::Available, None),
                Err(err) => (CapabilityState::Misconfigured, Some(err.message)),
            };
            ProgramDiagnostic {
                alias: alias.clone(),
                executable: display_path(&entry.executable),
                cwd: display_path(&entry.cwd),
                env_keys,
                state,
                issue,
            }
        })
        .collect()
}

fn display_path(path: &Path) -> String {
    path.display().to_string()
}
