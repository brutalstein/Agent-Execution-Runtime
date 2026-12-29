use std::{
    collections::BTreeMap,
    ffi::CString,
    fmt,
    fs::{self, File},
    io::Read,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use aer_protocol::{BackendCapabilities, MAX_OUTPUT_BYTES, MAX_TIMEOUT_MS, ValidatedRequest};
use aer_runtime::{
    AuthorizationError, Backend, BackendOutcome, BackendReport, ConfiguredResourceLimits,
    ExecutionControl, NotStarted, ResourceEvidence,
};

const MAX_ENV_BYTES: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    InvalidAlias,
    DuplicateAlias,
    InvalidExecutable,
    InvalidWorkingDirectory,
    InvalidEnvironment,
    #[cfg(target_os = "linux")]
    InvalidResourceGroup,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidAlias => "invalid program alias",
            Self::DuplicateAlias => "program alias is already approved",
            Self::InvalidExecutable => "invalid canonical native executable",
            Self::InvalidWorkingDirectory => "invalid canonical working directory",
            Self::InvalidEnvironment => "invalid explicit environment block",
            #[cfg(target_os = "linux")]
            Self::InvalidResourceGroup => "invalid delegated Linux cgroup v2 resource parent",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for ConfigError {}

#[cfg(target_os = "linux")]
#[derive(Clone)]
pub(crate) struct ResourceGroupConfig {
    pub(crate) parent: PathBuf,
    pub(crate) limits: aer_linux_resources::ResourceLimits,
}

#[cfg(target_os = "linux")]
pub(crate) fn to_configured_limits(rg: &ResourceGroupConfig) -> ConfiguredResourceLimits {
    ConfiguredResourceLimits {
        cpu_millis: Some(rg.limits.cpu_millis()),
        cpu_rate_percent: None,
        memory_bytes: Some(rg.limits.memory_bytes()),
        max_tasks: Some(rg.limits.tasks()),
    }
}

#[derive(Clone)]
pub(crate) struct ApprovedProgram {
    executable: CString,
    cwd: PathBuf,
    environment: Vec<CString>,
}

impl ApprovedProgram {
    fn new(
        executable: PathBuf,
        cwd: PathBuf,
        environment: Vec<(String, String)>,
    ) -> Result<Self, ConfigError> {
        let executable = canonical(&executable).ok_or(ConfigError::InvalidExecutable)?;
        let metadata = fs::metadata(&executable).map_err(|_| ConfigError::InvalidExecutable)?;
        if !metadata.is_file()
            || metadata.permissions().mode() & 0o111 == 0
            || !native_header(&executable)
        {
            return Err(ConfigError::InvalidExecutable);
        }
        let cwd = canonical(&cwd).ok_or(ConfigError::InvalidWorkingDirectory)?;
        if !cwd.is_dir() {
            return Err(ConfigError::InvalidWorkingDirectory);
        }
        Ok(Self {
            executable: CString::new(executable.as_os_str().as_bytes())
                .map_err(|_| ConfigError::InvalidExecutable)?,
            cwd,
            environment: environment_block(environment)?,
        })
    }

    pub(crate) fn executable(&self) -> &CString {
        &self.executable
    }

    pub(crate) fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub(crate) fn environment(&self) -> &[CString] {
        &self.environment
    }

    pub(crate) fn with_cwd(&self, cwd: PathBuf) -> Self {
        Self {
            executable: self.executable.clone(),
            cwd,
            environment: self.environment.clone(),
        }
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

/// Operator-approved absolute native executables, cwds and explicit
/// environments. No PATH lookup or shell fallback. Trusted directories must
/// remain trusted.
pub struct UnixBackend {
    programs: Arc<BTreeMap<String, ApprovedProgram>>,
    cwd_override: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    resource_group: Option<ResourceGroupConfig>,
    unavailable: bool,
}

impl UnixBackend {
    pub fn new(
        alias: String,
        executable: PathBuf,
        cwd: PathBuf,
        environment: Vec<(String, String)>,
    ) -> Result<Self, ConfigError> {
        let backend = Self {
            programs: Arc::new(BTreeMap::new()),
            cwd_override: None,
            #[cfg(target_os = "linux")]
            resource_group: None,
            unavailable: false,
        };
        backend.approve(alias, executable, cwd, environment)
    }

    /// Approve an additional distinct program alias with its own canonical
    /// native executable, canonical working directory and explicit environment.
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
    /// program table in O(1) without re-running filesystem canonicalization
    /// or native binary header reads. Fails closed if quarantined.
    pub fn try_clone_session(&self) -> Result<Self, AuthorizationError> {
        if self.unavailable {
            return Err(AuthorizationError::BackendUnavailable);
        }
        Ok(Self {
            programs: Arc::clone(&self.programs),
            cwd_override: self.cwd_override.clone(),
            #[cfg(target_os = "linux")]
            resource_group: self.resource_group.clone(),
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
        let canon = canonical(cwd).ok_or(ConfigError::InvalidWorkingDirectory)?;
        if !canon.is_dir() {
            return Err(ConfigError::InvalidWorkingDirectory);
        }
        Ok(Self {
            programs: Arc::clone(&self.programs),
            cwd_override: Some(canon),
            #[cfg(target_os = "linux")]
            resource_group: self.resource_group.clone(),
            unavailable: false,
        })
    }

    /// Configure an exclusively delegated Linux cgroup v2 parent and finite
    /// resource limits enforced on every execution. Not a sandbox against
    /// hostile same-UID workloads that can edit cgroup control files.
    #[cfg(target_os = "linux")]
    pub fn with_resource_group(
        mut self,
        parent: PathBuf,
        limits: aer_linux_resources::ResourceLimits,
    ) -> Result<Self, ConfigError> {
        let parent = aer_linux_resources::validate_delegated_parent(&parent)
            .map_err(|_| ConfigError::InvalidResourceGroup)?;
        self.resource_group = Some(ResourceGroupConfig { parent, limits });
        Ok(self)
    }

    #[cfg(target_os = "linux")]
    pub fn resource_limits(&self) -> Option<aer_linux_resources::ResourceLimits> {
        self.resource_group.as_ref().map(|rg| rg.limits)
    }

    /// True after an unconfirmed cleanup or unresolved resource failure has
    /// quarantined this backend instance against further launches.
    pub fn is_quarantined(&self) -> bool {
        self.unavailable
    }

    #[cfg(test)]
    pub(crate) fn program(&self, alias: &str) -> Option<&ApprovedProgram> {
        self.programs.get(alias)
    }
}

impl Backend for UnixBackend {
    fn identity(&self) -> &'static str {
        #[cfg(target_os = "linux")]
        {
            "aer-backend-unix-linux"
        }
        #[cfg(target_os = "macos")]
        {
            "aer-backend-unix-darwin"
        }
    }

    fn requested_resources(&self) -> Option<ConfiguredResourceLimits> {
        #[cfg(target_os = "linux")]
        {
            self.resource_group.as_ref().map(to_configured_limits)
        }
        #[cfg(target_os = "macos")]
        {
            None
        }
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            direct_exec: true,
            process_tree_cleanup: false,
            cooperative_process_group: true,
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
        if !self.programs.contains_key(request.program()) {
            return Err(AuthorizationError::ProgramNotAllowed);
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
        let requested = self.requested_resources();
        if self.unavailable {
            return BackendOutcome {
                report: BackendReport::NotStarted(NotStarted::SpawnFailed),
                resources: ResourceEvidence::requested_not_started(requested),
            };
        }
        let Some(program) = self.programs.get(request.program()) else {
            return BackendOutcome {
                report: BackendReport::NotStarted(NotStarted::SpawnFailed),
                resources: ResourceEvidence::requested_not_started(requested),
            };
        };
        let overridden = self
            .cwd_override
            .as_ref()
            .map(|cwd| program.with_cwd(cwd.clone()));
        let effective = overridden.as_ref().unwrap_or(program);
        #[cfg(target_os = "linux")]
        let (outcome, reusable) =
            crate::native::execute(effective, self.resource_group.as_ref(), request, control);
        #[cfg(target_os = "macos")]
        let (outcome, reusable) = crate::native::execute(effective, request, control);
        self.unavailable = !reusable;
        outcome
    }
}

fn canonical(path: &Path) -> Option<PathBuf> {
    path.is_absolute()
        .then(|| fs::canonicalize(path).ok())
        .flatten()
}

fn native_header(path: &Path) -> bool {
    let mut magic = [0; 4];
    if File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_err()
    {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        magic == *b"\x7fELF"
    }
    #[cfg(target_os = "macos")]
    {
        matches!(
            u32::from_be_bytes(magic),
            0xfeedface
                | 0xcefaedfe
                | 0xfeedfacf
                | 0xcffaedfe
                | 0xcafebabe
                | 0xbebafeca
                | 0xcafebabf
                | 0xbfbafeca
        )
    }
}

fn environment_block(entries: Vec<(String, String)>) -> Result<Vec<CString>, ConfigError> {
    let mut sorted = BTreeMap::new();
    let mut bytes = 0usize;
    for (key, value) in entries {
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || value.contains('\0')
        {
            return Err(ConfigError::InvalidEnvironment);
        }
        bytes = bytes
            .checked_add(key.len())
            .and_then(|n| n.checked_add(value.len()))
            .and_then(|n| n.checked_add(2))
            .ok_or(ConfigError::InvalidEnvironment)?;
        if bytes > MAX_ENV_BYTES || sorted.insert(key, value).is_some() {
            return Err(ConfigError::InvalidEnvironment);
        }
    }
    sorted
        .into_iter()
        .map(|(key, value)| {
            CString::new(format!("{key}={value}")).map_err(|_| ConfigError::InvalidEnvironment)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_is_explicit_case_sensitive_and_bounded() {
        let env =
            environment_block(vec![("a".into(), "2".into()), ("A".into(), "1".into())]).unwrap();
        assert_eq!(env[0].as_bytes(), b"A=1");
        assert_eq!(env[1].as_bytes(), b"a=2");
        assert!(environment_block(vec![]).unwrap().is_empty());
        for invalid in [
            vec![("A".into(), "1".into()), ("A".into(), "2".into())],
            vec![("A=B".into(), "1".into())],
            vec![("A".into(), "x\0y".into())],
            vec![("A".into(), "x".repeat(MAX_ENV_BYTES))],
        ] {
            assert_eq!(
                environment_block(invalid),
                Err(ConfigError::InvalidEnvironment)
            );
        }
    }
}
