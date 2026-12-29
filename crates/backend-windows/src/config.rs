use std::{
    collections::BTreeMap,
    fs,
    os::windows::ffi::OsStrExt,
    path::{Component, Path, PathBuf, Prefix},
};

use aer_protocol::{BackendCapabilities, MAX_OUTPUT_BYTES, MAX_TIMEOUT_MS, ValidatedRequest};
use aer_runtime::{
    AuthorizationError, Backend, BackendReport, ExecutionControl, NotStarted,
};

const MAX_WINDOWS_UNITS: usize = 32_767;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    InvalidAlias,
    InvalidExecutable,
    InvalidWorkingDirectory,
    InvalidEnvironment,
}

/// All executable, cwd and environment configuration is supplied by a trusted
/// operator. Approved executables and their directories must remain trusted.
/// This is not an executable integrity check, filesystem fence or sandbox.
pub struct WindowsBackend {
    alias: String,
    executable: Vec<u16>,
    cwd: Vec<u16>,
    environment: Vec<u16>,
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
        if alias.is_empty()
            || alias.len() > 128
            || !alias
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(ConfigError::InvalidAlias);
        }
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
            alias,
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

    pub(crate) fn command_line(&self, args: &[String]) -> Result<Vec<u16>, AuthorizationError> {
        let mut line = Vec::new();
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

impl Backend for WindowsBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            direct_exec: true,
            process_tree_cleanup: true,
            filesystem_isolation: false,
            network_deny: false,
            max_timeout_ms: MAX_TIMEOUT_MS,
            max_output_bytes: MAX_OUTPUT_BYTES,
        }
    }

    fn authorize(&self, request: &ValidatedRequest) -> Result<(), AuthorizationError> {
        if request.program() != self.alias {
            return Err(AuthorizationError::ProgramNotAllowed);
        }
        self.command_line(request.args()).map(|_| ())
    }

    fn execute(
        &mut self,
        request: &ValidatedRequest,
        control: &ExecutionControl<'_>,
    ) -> BackendReport {
        if self.authorize(request).is_err() {
            return BackendReport::NotStarted(NotStarted::SpawnFailed);
        }
        crate::native::execute(self, request, control)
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
    fn environment_is_sorted_and_double_terminated() {
        let block = environment_block(vec![("z".into(), "2".into()), ("a".into(), "1".into())])
            .unwrap();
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
