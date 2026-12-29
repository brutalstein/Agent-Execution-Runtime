use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{self, File},
    io::Read,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
};

use aer_protocol::{BackendCapabilities, MAX_OUTPUT_BYTES, MAX_TIMEOUT_MS, ValidatedRequest};
use aer_runtime::{AuthorizationError, Backend, BackendReport, ExecutionControl, NotStarted};

const MAX_ENV_BYTES: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    InvalidAlias,
    InvalidExecutable,
    InvalidWorkingDirectory,
    InvalidEnvironment,
}

/// One operator-approved absolute native executable, cwd and environment.
/// No PATH lookup or shell fallback. Trusted directories must remain trusted.
pub struct UnixBackend {
    alias: String,
    executable: CString,
    cwd: PathBuf,
    environment: Vec<CString>,
    unavailable: bool,
}

impl UnixBackend {
    pub fn new(
        alias: String,
        executable: PathBuf,
        cwd: PathBuf,
        environment: Vec<(String, String)>,
    ) -> Result<Self, ConfigError> {
        if alias.is_empty()
            || alias.len() > 128
            || !alias
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(ConfigError::InvalidAlias);
        }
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
            alias,
            executable: CString::new(executable.as_os_str().as_bytes())
                .map_err(|_| ConfigError::InvalidExecutable)?,
            cwd,
            environment: environment_block(environment)?,
            unavailable: false,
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
}

impl Backend for UnixBackend {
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
        if request.program() != self.alias {
            return Err(AuthorizationError::ProgramNotAllowed);
        }
        Ok(())
    }

    fn execute(
        &mut self,
        request: &ValidatedRequest,
        control: &ExecutionControl<'_>,
    ) -> BackendReport {
        if self.authorize(request).is_err() {
            return BackendReport::NotStarted(NotStarted::SpawnFailed);
        }
        let (report, reusable) = crate::native::execute(self, request, control);
        self.unavailable = !reusable;
        report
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
