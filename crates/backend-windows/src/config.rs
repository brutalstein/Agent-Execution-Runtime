use std::{
    collections::BTreeMap,
    fmt, fs,
    os::windows::ffi::OsStrExt,
    path::{Component, Path, PathBuf, Prefix},
    sync::Arc,
};

use aer_protocol::{BackendCapabilities, MAX_OUTPUT_BYTES, MAX_TIMEOUT_MS, ValidatedRequest};
use aer_runtime::{
    AuthorizationError, Backend, BackendOutcome, BackendReport, ConfiguredResourceLimits,
    ExecutionControl, NotStarted, ResourceEvidence,
};

const MAX_WINDOWS_UNITS: usize = 32_767;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    InvalidAlias,
    DuplicateAlias,
    InvalidExecutable,
    InvalidWorkingDirectory,
    InvalidEnvironment,
    InvalidJobLimits,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidAlias => "invalid program alias",
            Self::DuplicateAlias => "program alias is already approved",
            Self::InvalidExecutable => "invalid canonical native .exe executable",
            Self::InvalidWorkingDirectory => "invalid canonical working directory",
            Self::InvalidEnvironment => "invalid explicit environment block",
            Self::InvalidJobLimits => "job limits outside supported bounds",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for ConfigError {}

/// Operator-controlled limits on ordinary members of one Windows job.
/// Committed bytes are not a working-set or disk quota; optional CPU rate
/// is a hard percentage cap across the job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobLimits {
    active_processes: u32,
    committed_bytes: usize,
    cpu_rate_percent: Option<u32>,
}

impl JobLimits {
    pub fn new(active_processes: u32, committed_bytes: usize) -> Result<Self, ConfigError> {
        if !(1..=1024).contains(&active_processes)
            || committed_bytes < 16 * 1024 * 1024
            || committed_bytes as u64 > 64 * 1024 * 1024 * 1024
        {
            return Err(ConfigError::InvalidJobLimits);
        }
        Ok(Self {
            active_processes,
            committed_bytes,
            cpu_rate_percent: None,
        })
    }

    /// Enforce a hard CPU cap in whole percentages (1..=100) via Windows
    /// JobObjectCpuRateControlInformation.
    pub fn with_cpu_rate_percent(mut self, percent: u32) -> Result<Self, ConfigError> {
        if !(1..=100).contains(&percent) {
            return Err(ConfigError::InvalidJobLimits);
        }
        self.cpu_rate_percent = Some(percent);
        Ok(self)
    }

    pub fn active_processes(self) -> u32 {
        self.active_processes
    }

    pub fn committed_bytes(self) -> usize {
        self.committed_bytes
    }

    pub fn cpu_rate_percent(self) -> Option<u32> {
        self.cpu_rate_percent
    }
}

impl Default for JobLimits {
    fn default() -> Self {
        Self {
            active_processes: 64,
            committed_bytes: 1024 * 1024 * 1024,
            cpu_rate_percent: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct ApprovedProgram {
    executable: Vec<u16>,
    cwd: Vec<u16>,
    environment: Vec<u16>,
}

impl ApprovedProgram {
    fn new(
        executable: PathBuf,
        cwd: PathBuf,
        environment: Vec<(String, String)>,
    ) -> Result<Self, ConfigError> {
        let executable = canonical_drive_path(&executable).ok_or(ConfigError::InvalidExecutable)?;
        if !executable.is_file()
            || !executable
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Err(ConfigError::InvalidExecutable);
        }
        let cwd = canonical_drive_path(&cwd).ok_or(ConfigError::InvalidWorkingDirectory)?;
        if !cwd.is_dir() {
            return Err(ConfigError::InvalidWorkingDirectory);
        }
        Ok(Self {
            executable: wide_path(&executable).ok_or(ConfigError::InvalidExecutable)?,
            cwd: wide_path(&cwd).ok_or(ConfigError::InvalidWorkingDirectory)?,
            environment: environment_block(environment)?,
        })
    }

    pub(crate) fn executable(&self) -> &[u16] {
        &self.executable
    }

    pub(crate) fn cwd(&self) -> &[u16] {
        &self.cwd
    }

    pub(crate) fn environment(&self) -> &[u16] {
        &self.environment
    }

    pub(crate) fn with_cwd(&self, cwd: Vec<u16>) -> Self {
        Self {
            executable: self.executable.clone(),
            cwd,
            environment: self.environment.clone(),
        }
    }

    /// Zero-allocation check that the encoded Windows UTF-16 command line fits
    /// within the Win32 `CreateProcessW` 32,767 UTF-16 unit limit.
    pub(crate) fn command_line_fits(&self, args: &[String]) -> bool {
        let mut units = self.executable.len() + 1; // quotes around exe (-1 NUL + 2 quotes)
        if units >= MAX_WINDOWS_UNITS {
            return false;
        }
        for arg in args {
            units += 3; // leading space + surrounding quotes
            let mut slashes = 0usize;
            for unit in arg.encode_utf16() {
                if unit == b'\\' as u16 {
                    slashes += 1;
                    continue;
                }
                if unit == b'"' as u16 {
                    units += slashes * 2 + 2;
                } else {
                    units += slashes + 1;
                }
                slashes = 0;
            }
            units += slashes * 2;
            if units >= MAX_WINDOWS_UNITS {
                return false;
            }
        }
        units < MAX_WINDOWS_UNITS
    }

    pub(crate) fn command_line(&self, args: &[String]) -> Result<Vec<u16>, AuthorizationError> {
        let est = self.executable.len() + 2 + args.iter().map(|a| a.len() + 4).sum::<usize>();
        let mut line = Vec::with_capacity(est.min(MAX_WINDOWS_UNITS));
        // The executable path cannot contain a quote. Its terminating NUL
        // is removed before encoding argv[0].
        line.push(b'"' as u16);
        line.extend_from_slice(&self.executable[..self.executable.len() - 1]);
        line.push(b'"' as u16);
        for arg in args {
            line.push(b' ' as u16);
            append_argument(&mut line, arg);
            if line.len() >= MAX_WINDOWS_UNITS {
                return Err(AuthorizationError::ArgumentsUnsupported);
            }
        }
        line.push(0);
        if line.len() > MAX_WINDOWS_UNITS {
            return Err(AuthorizationError::ArgumentsUnsupported);
        }
        Ok(line)
    }
}

fn validate_alias(alias: &str) -> Result<(), ConfigError> {
    if alias.is_empty()
        || alias.len() > 128
        || !alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ConfigError::InvalidAlias);
    }
    Ok(())
}

pub(crate) fn to_configured_limits(limits: JobLimits) -> ConfiguredResourceLimits {
    ConfiguredResourceLimits {
        cpu_millis: None,
        cpu_rate_percent: limits.cpu_rate_percent(),
        memory_bytes: Some(limits.committed_bytes() as u64),
        max_tasks: Some(limits.active_processes()),
    }
}

/// All executable, cwd and environment configuration is supplied by a trusted
/// operator. Approved executables and their directories must remain trusted.
/// This is not an executable integrity check, filesystem fence or sandbox.
pub struct WindowsBackend {
    programs: Arc<BTreeMap<String, ApprovedProgram>>,
    cwd_override: Option<Vec<u16>>,
    job_limits: JobLimits,
    unavailable: bool,
}

impl WindowsBackend {
    /// Approves one native EXE with standard CRT-style argv parsing. No PATH
    /// lookup, shell expansion, batch files or inherited environment block.
    pub fn new(
        alias: String,
        executable: PathBuf,
        cwd: PathBuf,
        environment: Vec<(String, String)>,
    ) -> Result<Self, ConfigError> {
        let backend = Self {
            programs: Arc::new(BTreeMap::new()),
            cwd_override: None,
            job_limits: JobLimits::default(),
            unavailable: false,
        };
        backend.approve(alias, executable, cwd, environment)
    }

    /// Approve an additional distinct program alias with its own canonical
    /// executable, canonical working directory and explicit environment.
    pub fn approve(
        mut self,
        alias: String,
        executable: PathBuf,
        cwd: PathBuf,
        environment: Vec<(String, String)>,
    ) -> Result<Self, ConfigError> {
        validate_alias(&alias)?;
        if self.programs.contains_key(&alias) {
            return Err(ConfigError::DuplicateAlias);
        }
        let program = ApprovedProgram::new(executable, cwd, environment)?;
        Arc::make_mut(&mut self.programs).insert(alias, program);
        Ok(self)
    }

    /// Clone an unquarantined backend handle sharing its validated immutable
    /// program table in O(1) without re-running filesystem canonicalization.
    /// Fails closed if this backend instance has been quarantined.
    pub fn try_clone_session(&self) -> Result<Self, AuthorizationError> {
        if self.unavailable {
            return Err(AuthorizationError::BackendUnavailable);
        }
        Ok(Self {
            programs: Arc::clone(&self.programs),
            cwd_override: self.cwd_override.clone(),
            job_limits: self.job_limits,
            unavailable: false,
        })
    }

    /// Clone an unquarantined backend handle sharing its validated immutable
    /// program table in O(1), applying an already-authorized canonical working
    /// directory override without re-validating executables or environment blocks.
    pub fn try_clone_session_with_cwd(&self, cwd: &Path) -> Result<Self, ConfigError> {
        if self.unavailable {
            return Err(ConfigError::InvalidWorkingDirectory);
        }
        let canon = canonical_drive_path(cwd).ok_or(ConfigError::InvalidWorkingDirectory)?;
        if !canon.is_dir() {
            return Err(ConfigError::InvalidWorkingDirectory);
        }
        let wide = wide_path(&canon).ok_or(ConfigError::InvalidWorkingDirectory)?;
        Ok(Self {
            programs: Arc::clone(&self.programs),
            cwd_override: Some(wide),
            job_limits: self.job_limits,
            unavailable: false,
        })
    }

    /// Replace default limits using validated, trusted operator settings.
    #[must_use]
    pub fn with_job_limits(mut self, limits: JobLimits) -> Self {
        self.job_limits = limits;
        self
    }

    pub fn job_limits(&self) -> JobLimits {
        self.job_limits
    }

    /// True after an unconfirmed cleanup or indeterminate native failure has
    /// quarantined this backend instance against further launches.
    pub fn is_quarantined(&self) -> bool {
        self.unavailable
    }

    #[cfg(test)]
    pub(crate) fn set_quarantined(&mut self, quarantined: bool) {
        self.unavailable = quarantined;
    }

    pub(crate) fn program(&self, alias: &str) -> Option<&ApprovedProgram> {
        self.programs.get(alias)
    }
}

impl Backend for WindowsBackend {
    fn identity(&self) -> &'static str {
        "aer-backend-windows"
    }

    fn requested_resources(&self) -> Option<ConfiguredResourceLimits> {
        Some(to_configured_limits(self.job_limits))
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            direct_exec: true,
            process_tree_cleanup: true,
            cooperative_process_group: false,
            filesystem_isolation: false,
            network_deny: false,
            max_timeout_ms: MAX_TIMEOUT_MS,
            max_output_bytes: MAX_OUTPUT_BYTES,
        }
    }

    fn authorize(&self, request: &ValidatedRequest) -> Result<(), AuthorizationError> {
        if self.unavailable {
            return Err(AuthorizationError::BackendUnavailable);
        }
        let program = self
            .program(request.program())
            .ok_or(AuthorizationError::ProgramNotAllowed)?;
        if !program.command_line_fits(request.args()) {
            return Err(AuthorizationError::ArgumentsUnsupported);
        }
        Ok(())
    }

    fn execute(
        &mut self,
        request: &ValidatedRequest,
        control: &ExecutionControl<'_>,
    ) -> BackendReport {
        self.execute_with_evidence(request, control).report
    }

    fn execute_with_evidence(
        &mut self,
        request: &ValidatedRequest,
        control: &ExecutionControl<'_>,
    ) -> BackendOutcome {
        let requested = to_configured_limits(self.job_limits);
        if self.unavailable {
            return BackendOutcome {
                report: BackendReport::NotStarted(NotStarted::SpawnFailed),
                resources: ResourceEvidence::requested_not_started(Some(requested)),
            };
        }
        let Some(program) = self.program(request.program()) else {
            return BackendOutcome {
                report: BackendReport::NotStarted(NotStarted::SpawnFailed),
                resources: ResourceEvidence::requested_not_started(Some(requested)),
            };
        };
        let Ok(command) = program.command_line(request.args()) else {
            return BackendOutcome {
                report: BackendReport::NotStarted(NotStarted::SpawnFailed),
                resources: ResourceEvidence::requested_not_started(Some(requested)),
            };
        };
        let (outcome, reusable) = if let Some(cwd) = &self.cwd_override {
            let overridden = program.with_cwd(cwd.clone());
            crate::native::execute(&overridden, self.job_limits, command, request, control)
        } else {
            crate::native::execute(program, self.job_limits, command, request, control)
        };
        self.unavailable = !reusable;
        outcome
    }
}

fn canonical_drive_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let canonical = fs::canonicalize(path).ok()?;
    match canonical.components().next()? {
        Component::Prefix(prefix)
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) =>
        {
            Some(canonical)
        }
        _ => None,
    }
}

fn wide_path(path: &Path) -> Option<Vec<u16>> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) || wide.contains(&(b'"' as u16)) || wide.len() >= MAX_WINDOWS_UNITS {
        return None;
    }
    wide.push(0);
    Some(wide)
}

/// Windows environment keys are case-insensitive. Restrict keys to ASCII
/// identifiers so ordering and duplicate detection are deterministic.
fn environment_block(entries: Vec<(String, String)>) -> Result<Vec<u16>, ConfigError> {
    let mut sorted = BTreeMap::new();
    for (key, value) in entries {
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || value.contains('\0')
            || sorted.insert(key.to_ascii_uppercase(), value).is_some()
        {
            return Err(ConfigError::InvalidEnvironment);
        }
    }
    let mut block = Vec::new();
    for (key, value) in sorted {
        block.extend(key.encode_utf16());
        block.push(b'=' as u16);
        block.extend(value.encode_utf16());
        block.push(0);
        if block.len() >= MAX_WINDOWS_UNITS {
            return Err(ConfigError::InvalidEnvironment);
        }
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

/// Always quote each argument. Backslashes before quotes and before the
/// closing delimiter are escaped according to the Microsoft CRT convention.
fn append_argument(line: &mut Vec<u16>, argument: &str) {
    let quote = b'"' as u16;
    let slash = b'\\' as u16;
    line.push(quote);
    let mut slashes = 0;
    for unit in argument.encode_utf16() {
        if unit == slash {
            slashes += 1;
            continue;
        }
        if unit == quote {
            line.extend(std::iter::repeat_n(slash, slashes * 2 + 1));
        } else {
            line.extend(std::iter::repeat_n(slash, slashes));
        }
        slashes = 0;
        line.push(unit);
    }
    line.extend(std::iter::repeat_n(slash, slashes * 2));
    line.push(quote);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_limits_are_bounded_and_default_to_finite_values() {
        let limits = JobLimits::default();
        assert_eq!(limits.active_processes(), 64);
        assert_eq!(limits.committed_bytes(), 1024 * 1024 * 1024);
        assert_eq!(limits.cpu_rate_percent(), None);
        assert!(JobLimits::new(1, 16 * 1024 * 1024).is_ok());
        assert!(JobLimits::new(1024, 512 * 1024 * 1024).is_ok());
        assert_eq!(
            limits.with_cpu_rate_percent(1).unwrap().cpu_rate_percent(),
            Some(1)
        );
        assert_eq!(
            limits
                .with_cpu_rate_percent(100)
                .unwrap()
                .cpu_rate_percent(),
            Some(100)
        );
        assert_eq!(
            limits.with_cpu_rate_percent(0),
            Err(ConfigError::InvalidJobLimits)
        );
        assert_eq!(
            limits.with_cpu_rate_percent(101),
            Err(ConfigError::InvalidJobLimits)
        );
        assert_eq!(
            JobLimits::new(0, 1024 * 1024 * 1024),
            Err(ConfigError::InvalidJobLimits)
        );
        assert_eq!(
            JobLimits::new(1025, 1024 * 1024 * 1024),
            Err(ConfigError::InvalidJobLimits)
        );
        assert_eq!(JobLimits::new(1, 0), Err(ConfigError::InvalidJobLimits));
        assert_eq!(
            JobLimits::new(1, 16 * 1024 * 1024 - 1),
            Err(ConfigError::InvalidJobLimits)
        );
        if usize::BITS == 64 {
            let excess = usize::try_from(64_u64 * 1024 * 1024 * 1024 + 1).unwrap();
            assert_eq!(
                JobLimits::new(1, excess),
                Err(ConfigError::InvalidJobLimits)
            );
        }
    }

    #[test]
    fn environment_is_sorted_and_double_terminated() {
        let block =
            environment_block(vec![("z".into(), "2".into()), ("a".into(), "1".into())]).unwrap();
        assert_eq!(String::from_utf16(&block).unwrap(), "A=1\0Z=2\0\0");
        assert_eq!(environment_block(vec![]).unwrap(), [0, 0]);
    }

    #[test]
    fn invalid_environment_is_rejected() {
        for entries in [
            vec![("A".into(), "1".into()), ("a".into(), "2".into())],
            vec![("A=B".into(), "1".into())],
            vec![("A".into(), "x\0y".into())],
            vec![("A".into(), "x".repeat(MAX_WINDOWS_UNITS))],
        ] {
            assert_eq!(
                environment_block(entries),
                Err(ConfigError::InvalidEnvironment)
            );
        }
    }
}
