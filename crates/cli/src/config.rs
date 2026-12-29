//! Versioned operator configuration stored in OS-native per-user locations.
//!
//! Default configuration is never discovered from untrusted working directories
//! or arbitrary repositories. Every field is strictly validated with
//! `deny_unknown_fields` so malformed or unsupported configuration fails closed.

use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use aer_protocol::{
    Isolation, Limits, MAX_OUTPUT_BYTES, MAX_TIMEOUT_MS, Network, OperatorPolicy, Requirements,
};
use serde::{Deserialize, Serialize};

use crate::error::{CliError, ErrorCategory};

pub const CONFIG_SCHEMA_VERSION: u32 = 1;
pub const CONFIG_ENV_VAR: &str = "AER_CONFIG";

/// Where the active configuration path was resolved from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSource {
    CliFlag,
    EnvVar,
    UserDefault,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfigPath {
    pub path: PathBuf,
    pub source: ConfigSource,
}

/// Resolve operator config path strictly from `--config`, `AER_CONFIG`, or the
/// OS-native per-user config directory. Never searches CWD or parent repos.
pub fn resolve_config_path(explicit: Option<&Path>) -> Result<ResolvedConfigPath, CliError> {
    if let Some(path) = explicit {
        if path.as_os_str().is_empty() {
            return Err(CliError::usage("`--config` path must not be empty"));
        }
        return Ok(ResolvedConfigPath {
            path: path.to_path_buf(),
            source: ConfigSource::CliFlag,
        });
    }
    if let Some(env_path) = env::var_os(CONFIG_ENV_VAR)
        && !env_path.is_empty()
    {
        return Ok(ResolvedConfigPath {
            path: PathBuf::from(env_path),
            source: ConfigSource::EnvVar,
        });
    }
    let path = default_user_config_path()?;
    Ok(ResolvedConfigPath {
        path,
        source: ConfigSource::UserDefault,
    })
}

fn default_user_config_path() -> Result<PathBuf, CliError> {
    #[cfg(windows)]
    {
        if let Some(appdata) = env::var_os("APPDATA")
            && !appdata.is_empty()
        {
            return Ok(PathBuf::from(appdata).join("aer").join("config.toml"));
        }
        if let Some(profile) = env::var_os("USERPROFILE")
            && !profile.is_empty()
        {
            return Ok(PathBuf::from(profile)
                .join(".config")
                .join("aer")
                .join("config.toml"));
        }
        Err(CliError::new(
            ErrorCategory::ConfigMissing,
            "cannot determine per-user config directory (APPDATA and USERPROFILE are unset)",
        )
        .with_hint("Pass `--config <path>` or set `AER_CONFIG`."))
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(xdg) = env::var_os("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Ok(PathBuf::from(xdg).join("aer").join("config.toml"));
        }
        if let Some(home) = env::var_os("HOME")
            && !home.is_empty()
        {
            return Ok(PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("aer")
                .join("config.toml"));
        }
        Err(CliError::new(
            ErrorCategory::ConfigMissing,
            "cannot determine per-user config directory (HOME is unset)",
        )
        .with_hint("Pass `--config <path>` or set `AER_CONFIG`."))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = env::var_os("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Ok(PathBuf::from(xdg).join("aer").join("config.toml"));
        }
        if let Some(home) = env::var_os("HOME")
            && !home.is_empty()
        {
            return Ok(PathBuf::from(home)
                .join(".config")
                .join("aer")
                .join("config.toml"));
        }
        Err(CliError::new(
            ErrorCategory::ConfigMissing,
            "cannot determine per-user config directory (XDG_CONFIG_HOME and HOME are unset)",
        )
        .with_hint("Pass `--config <path>` or set `AER_CONFIG`."))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfigIsolation {
    Required,
    TrustedLocal,
}

impl From<ConfigIsolation> for Isolation {
    fn from(value: ConfigIsolation) -> Self {
        match value {
            ConfigIsolation::Required => Isolation::Required,
            ConfigIsolation::TrustedLocal => Isolation::TrustedLocal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfigNetwork {
    Deny,
    Inherit,
}

impl From<ConfigNetwork> for Network {
    fn from(value: ConfigNetwork) -> Self {
        match value {
            ConfigNetwork::Deny => Network::Deny,
            ConfigNetwork::Inherit => Network::Inherit,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct PolicyConfig {
    #[serde(default)]
    pub allow_trusted_local: bool,
    #[serde(default)]
    pub allow_network_inherit: bool,
    #[serde(default)]
    pub allow_cooperative_process_group: bool,
}

impl PolicyConfig {
    pub fn to_operator_policy(&self) -> OperatorPolicy {
        OperatorPolicy {
            allow_trusted_local: self.allow_trusted_local,
            allow_network_inherit: self.allow_network_inherit,
            allow_cooperative_process_group: self.allow_cooperative_process_group,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultsConfig {
    #[serde(default = "default_isolation")]
    pub isolation: ConfigIsolation,
    #[serde(default = "default_network")]
    pub network: ConfigNetwork,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_output_bytes")]
    pub output_bytes: usize,
}

fn default_isolation() -> ConfigIsolation {
    ConfigIsolation::Required
}

fn default_network() -> ConfigNetwork {
    ConfigNetwork::Deny
}

fn default_timeout_ms() -> u64 {
    Limits::default().timeout_ms
}

fn default_output_bytes() -> usize {
    Limits::default().output_bytes
}

impl Default for DefaultsConfig {
    fn default() -> Self {
        Self {
            isolation: ConfigIsolation::Required,
            network: ConfigNetwork::Deny,
            timeout_ms: default_timeout_ms(),
            output_bytes: default_output_bytes(),
        }
    }
}

impl DefaultsConfig {
    pub fn requirements(&self) -> Requirements {
        Requirements {
            isolation: self.isolation.into(),
            network: self.network.into(),
        }
    }

    pub fn limits(&self) -> Limits {
        Limits {
            timeout_ms: self.timeout_ms,
            output_bytes: self.output_bytes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct WindowsResourcesConfig {
    pub active_processes: Option<u32>,
    pub committed_bytes: Option<u64>,
    pub cpu_rate_percent: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct LinuxResourcesConfig {
    pub cgroup_parent: Option<PathBuf>,
    pub cpu_millis: Option<u32>,
    pub memory_bytes: Option<u64>,
    pub tasks: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ResourcesConfig {
    #[serde(default)]
    pub windows: WindowsResourcesConfig,
    #[serde(default)]
    pub linux: LinuxResourcesConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedProgramConfig {
    pub executable: PathBuf,
    pub cwd: PathBuf,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorConfig {
    pub schema_version: u32,
    #[serde(default)]
    pub policy: PolicyConfig,
    #[serde(default)]
    pub defaults: DefaultsConfig,
    #[serde(default)]
    pub resources: ResourcesConfig,
    #[serde(default)]
    pub programs: BTreeMap<String, ApprovedProgramConfig>,
}

impl OperatorConfig {
    /// Safe default-deny configuration: grants zero execution authority.
    pub fn default_deny() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            policy: PolicyConfig::default(),
            defaults: DefaultsConfig::default(),
            resources: ResourcesConfig::default(),
            programs: BTreeMap::new(),
        }
    }

    /// Explicit operator opt-in for trusted-local execution on this machine.
    /// Still contains zero approved programs until the operator calls `aer approve`.
    pub fn trusted_local() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            policy: PolicyConfig {
                allow_trusted_local: true,
                allow_network_inherit: true,
                allow_cooperative_process_group: cfg!(unix),
            },
            defaults: DefaultsConfig {
                isolation: ConfigIsolation::TrustedLocal,
                network: ConfigNetwork::Inherit,
                ..DefaultsConfig::default()
            },
            resources: ResourcesConfig::default(),
            programs: BTreeMap::new(),
        }
    }

    /// Validate configuration structure and bounds deterministically.
    pub fn validate(&self) -> Result<(), CliError> {
        if self.schema_version != CONFIG_SCHEMA_VERSION {
            return Err(CliError::new(
                ErrorCategory::ConfigInvalid,
                format!(
                    "unsupported config schema_version {} (expected {CONFIG_SCHEMA_VERSION})",
                    self.schema_version
                ),
            )
            .with_hint("Migrate or recreate the config file with `aer init --force`."));
        }
        if !(1..=MAX_TIMEOUT_MS).contains(&self.defaults.timeout_ms) {
            return Err(CliError::new(
                ErrorCategory::ConfigInvalid,
                format!(
                    "defaults.timeout_ms={} is outside 1..={MAX_TIMEOUT_MS}",
                    self.defaults.timeout_ms
                ),
            ));
        }
        if !(1..=MAX_OUTPUT_BYTES).contains(&self.defaults.output_bytes) {
            return Err(CliError::new(
                ErrorCategory::ConfigInvalid,
                format!(
                    "defaults.output_bytes={} is outside 1..={MAX_OUTPUT_BYTES}",
                    self.defaults.output_bytes
                ),
            ));
        }
        if let Some(procs) = self.resources.windows.active_processes
            && !(1..=1024).contains(&procs)
        {
            return Err(CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("resources.windows.active_processes={procs} must be within 1..=1024"),
            ));
        }
        if let Some(bytes) = self.resources.windows.committed_bytes
            && !(16 * 1024 * 1024..=64 * 1024 * 1024 * 1024).contains(&bytes)
        {
            return Err(CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("resources.windows.committed_bytes={bytes} must be within 16MiB..=64GiB"),
            ));
        }
        if let Some(pct) = self.resources.windows.cpu_rate_percent
            && !(1..=100).contains(&pct)
        {
            return Err(CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("resources.windows.cpu_rate_percent={pct} must be within 1..=100"),
            ));
        }
        if self.resources.linux.cgroup_parent.is_some() {
            if let Some(cpu) = self.resources.linux.cpu_millis
                && !(10..=64_000).contains(&cpu)
            {
                return Err(CliError::new(
                    ErrorCategory::ConfigInvalid,
                    format!("resources.linux.cpu_millis={cpu} must be within 10..=64000"),
                ));
            }
            if let Some(mem) = self.resources.linux.memory_bytes
                && !(16 * 1024 * 1024..=64 * 1024 * 1024 * 1024).contains(&mem)
            {
                return Err(CliError::new(
                    ErrorCategory::ConfigInvalid,
                    format!("resources.linux.memory_bytes={mem} must be within 16MiB..=64GiB"),
                ));
            }
            if let Some(tasks) = self.resources.linux.tasks
                && !(1..=4096).contains(&tasks)
            {
                return Err(CliError::new(
                    ErrorCategory::ConfigInvalid,
                    format!("resources.linux.tasks={tasks} must be within 1..=4096"),
                ));
            }
        }
        for (alias, program) in &self.programs {
            validate_alias(alias)?;
            if !program.executable.is_absolute() {
                return Err(CliError::new(
                    ErrorCategory::ConfigInvalid,
                    format!("program `{alias}` executable must be an absolute path"),
                ));
            }
            if !program.cwd.is_absolute() {
                return Err(CliError::new(
                    ErrorCategory::ConfigInvalid,
                    format!("program `{alias}` cwd must be an absolute path"),
                ));
            }
            validate_env_map(&program.env)?;
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, CliError> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(CliError::new(
                    ErrorCategory::ConfigMissing,
                    format!("configuration file not found at {}", path.display()),
                )
                .with_hint(
                    "Initialize a per-user configuration with `aer init` \
                     (or `aer init --trusted-local` for trusted-local execution).",
                ));
            }
            Err(err) => {
                return Err(CliError::new(
                    ErrorCategory::IoError,
                    format!("failed to read {}: {err}", path.display()),
                ));
            }
        };
        let parsed: Self = toml::from_str(&raw).map_err(|err| {
            CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("malformed TOML in {}: {err}", path.display()),
            )
            .with_hint("Fix the syntax or unknown field in config.toml, or recreate with `aer init --force`.")
        })?;
        parsed.validate()?;
        Ok(parsed)
    }

    /// Persist atomically via a same-directory temporary file and rename.
    pub fn save(&self, path: &Path) -> Result<(), CliError> {
        self.validate()?;
        let Some(parent) = path.parent() else {
            return Err(CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("config path has no parent directory: {}", path.display()),
            ));
        };
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|err| {
                CliError::new(
                    ErrorCategory::IoError,
                    format!(
                        "failed to create config directory {}: {err}",
                        parent.display()
                    ),
                )
            })?;
        }
        let body = toml::to_string_pretty(self).map_err(|err| {
            CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("failed to serialize configuration: {err}"),
            )
        })?;
        static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml");
        let tmp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
        fs::write(&tmp, body.as_bytes()).map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to write temporary config {}: {err}", tmp.display()),
            )
        })?;
        if let Err(err) = fs::rename(&tmp, path) {
            // On Windows, fs::rename may fail if target exists across older filesystems
            // or concurrent readers; remove target only if rename failed with AlreadyExists
            // after our temp file is fully written, otherwise fail cleanly and drop temp.
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                let _ = fs::remove_file(path);
                if let Err(retry_err) = fs::rename(&tmp, path) {
                    let _ = fs::remove_file(&tmp);
                    return Err(CliError::new(
                        ErrorCategory::IoError,
                        format!("failed to replace {}: {retry_err}", path.display()),
                    ));
                }
            } else {
                let _ = fs::remove_file(&tmp);
                return Err(CliError::new(
                    ErrorCategory::IoError,
                    format!(
                        "failed to move temporary config to {}: {err}",
                        path.display()
                    ),
                ));
            }
        }
        Ok(())
    }
}

pub fn validate_alias(alias: &str) -> Result<(), CliError> {
    if alias.is_empty()
        || alias.len() > 128
        || !alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(CliError::new(
            ErrorCategory::ConfigInvalid,
            format!("invalid program alias `{alias}`"),
        )
        .with_hint("Use 1–128 ASCII letters, digits, hyphens (`-`), or underscores (`_`)."));
    }
    Ok(())
}

pub fn validate_env_map(env: &BTreeMap<String, String>) -> Result<(), CliError> {
    #[cfg(windows)]
    let mut upper_keys = std::collections::BTreeSet::new();
    for (key, value) in env {
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("invalid environment variable name `{key}`"),
            )
            .with_hint("Environment keys must be non-empty ASCII alphanumeric/underscore names."));
        }
        if value.contains('\0') {
            return Err(CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("environment variable `{key}` contains an embedded NUL byte"),
            ));
        }
        #[cfg(windows)]
        if !upper_keys.insert(key.to_ascii_uppercase()) {
            return Err(CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("duplicate case-insensitive Windows environment key `{key}`"),
            ));
        }
    }
    Ok(())
}

/// Initialize a new configuration file, refusing to overwrite unless `force`.
pub fn init_config(
    path: &Path,
    trusted_local: bool,
    force: bool,
) -> Result<OperatorConfig, CliError> {
    if path.exists() && !force {
        return Err(CliError::new(
            ErrorCategory::ConfigExists,
            format!("configuration already exists at {}", path.display()),
        )
        .with_hint("Pass `--force` to overwrite the existing configuration, or use `aer approve` to add programs."));
    }
    let config = if trusted_local {
        OperatorConfig::trusted_local()
    } else {
        OperatorConfig::default_deny()
    };
    config.save(path)?;
    Ok(config)
}

/// Canonicalize and validate an executable + cwd + env pair, verify it against
/// the native backend constructor, and persist the updated config atomically.
pub fn approve_program(
    path: &Path,
    alias: String,
    executable: PathBuf,
    cwd: PathBuf,
    env: BTreeMap<String, String>,
    replace: bool,
) -> Result<ApprovedProgramConfig, CliError> {
    validate_alias(&alias)?;
    validate_env_map(&env)?;
    let mut config = OperatorConfig::load(path)?;
    if config.programs.contains_key(&alias) && !replace {
        return Err(CliError::new(
            ErrorCategory::ProgramAlreadyApproved,
            format!("program alias `{alias}` is already approved"),
        )
        .with_hint(
            "Pass `--replace` to update it, or remove it first with `aer programs remove`.",
        ));
    }

    let canonical_exe = fs::canonicalize(&executable).map_err(|err| {
        CliError::new(
            ErrorCategory::BackendConfigInvalid,
            format!(
                "executable {} is not accessible: {err}",
                executable.display()
            ),
        )
        .with_hint("Provide the path to an existing native executable.")
    })?;
    let canonical_cwd = fs::canonicalize(&cwd).map_err(|err| {
        CliError::new(
            ErrorCategory::BackendConfigInvalid,
            format!(
                "working directory {} is not accessible: {err}",
                cwd.display()
            ),
        )
        .with_hint("Provide the path to an existing working directory.")
    })?;

    // Validate directly against the real native backend constructor so invalid
    // executables (e.g. non-.exe on Windows or non-ELF/Mach-O scripts on Unix),
    // invalid drives, or oversized env blocks are refused immediately.
    let entry = ApprovedProgramConfig {
        executable: canonical_exe,
        cwd: canonical_cwd,
        env,
    };
    crate::engine::validate_program_with_native_backend(&alias, &entry)?;

    config.programs.insert(alias, entry.clone());
    config.save(path)?;
    Ok(entry)
}

pub fn remove_program(path: &Path, alias: &str) -> Result<(), CliError> {
    validate_alias(alias)?;
    let mut config = OperatorConfig::load(path)?;
    if config.programs.remove(alias).is_none() {
        return Err(CliError::new(
            ErrorCategory::ProgramNotFound,
            format!("program alias `{alias}` is not in the operator configuration"),
        )
        .with_hint("Run `aer programs list` to see currently approved aliases."));
    }
    config.save(path)?;
    Ok(())
}

/// Parse a human-friendly environment entry `KEY=VALUE`.
pub fn parse_env_pair(raw: &str) -> Result<(String, String), CliError> {
    let Some((key, value)) = raw.split_once('=') else {
        return Err(CliError::usage(format!(
            "invalid `--env` entry `{raw}`; expected KEY=VALUE"
        )));
    };
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(CliError::usage(format!(
            "invalid environment variable key `{key}`"
        )));
    }
    if value.contains('\0') {
        return Err(CliError::usage(format!(
            "environment variable `{key}` contains a NUL byte"
        )));
    }
    Ok((key.to_owned(), value.to_owned()))
}
