//! Operator-approved development profile discovery and explicit workspace
//! onboarding (`aer discover` and `aer profile apply`).
//!
//! Discovery is strictly read-only and NEVER approves or modifies `config.toml`.
//! Applying a profile requires explicit operator confirmation (`--yes`) and
//! validates every discovered binary through the exact same native backend
//! constructor as `aer approve`.

use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use serde::Serialize;

use crate::{
    config::{ApprovedProgramConfig, approve_program_with_workspaces},
    engine::validate_program_with_native_backend,
    error::{CliError, ErrorCategory},
};

/// Curated list of common native developer tool aliases searched during
/// read-only `aer discover`.
pub const CURATED_DEV_TOOLS: &[&str] = &[
    "git", "cargo", "rustc", "node", "python", "python3", "rg", "fd", "gh",
];

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredTool {
    pub alias: String,
    pub executable: String,
    pub native_valid: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileApplyItem {
    pub alias: String,
    pub executable: String,
    pub status: &'static str,
    pub detail: String,
}

/// Discover common native developer executables on `PATH` and validate each
/// candidate against the compiled native backend without modifying any file.
pub fn discover_dev_tools(cwd: &Path, filter: Option<&[String]>) -> Vec<DiscoveredTool> {
    let candidates: Vec<String> = match filter {
        Some(list) if !list.is_empty() => list.to_vec(),
        _ => CURATED_DEV_TOOLS.iter().map(|s| (*s).to_owned()).collect(),
    };
    let Some(path_var) = env::var_os("PATH") else {
        return Vec::new();
    };
    let search_dirs: Vec<PathBuf> = env::split_paths(&path_var).collect();
    let canonical_cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());

    let mut found = Vec::new();
    for alias in candidates {
        if let Some(exe) = find_native_candidate(&search_dirs, &alias) {
            let canon_exe = fs::canonicalize(&exe).unwrap_or(exe);
            let entry = ApprovedProgramConfig {
                executable: canon_exe.clone(),
                cwd: canonical_cwd.clone(),
                allowed_cwds: vec![canonical_cwd.clone()],
                env: BTreeMap::new(),
            };
            match validate_program_with_native_backend(&alias, &entry) {
                Ok(()) => found.push(DiscoveredTool {
                    alias,
                    executable: canon_exe.display().to_string(),
                    native_valid: true,
                    note: None,
                }),
                Err(err) => found.push(DiscoveredTool {
                    alias,
                    executable: canon_exe.display().to_string(),
                    native_valid: false,
                    note: Some(err.message),
                }),
            }
        }
    }
    found
}

/// Explicitly approve operator-selected discovered native developer tools for a
/// chosen workspace root (and optional additional `--allow-cwd` roots).
#[allow(clippy::too_many_arguments)]
pub fn apply_dev_profile(
    config_path: &Path,
    cwd: &Path,
    extra_allowed_cwds: &[PathBuf],
    tools_filter: Option<&[String]>,
    with_system_root: bool,
    extra_env: &BTreeMap<String, String>,
    replace: bool,
) -> Result<Vec<ProfileApplyItem>, CliError> {
    let canonical_cwd = fs::canonicalize(cwd).map_err(|err| {
        CliError::new(
            ErrorCategory::BackendConfigInvalid,
            format!(
                "workspace directory {} is not accessible: {err}",
                cwd.display()
            ),
        )
    })?;
    if !canonical_cwd.is_dir() {
        return Err(CliError::new(
            ErrorCategory::BackendConfigInvalid,
            format!("workspace path {} is not a directory", cwd.display()),
        ));
    }

    let mut allowed = vec![canonical_cwd.clone()];
    for root in extra_allowed_cwds {
        allowed.push(root.clone());
    }

    let mut base_env = extra_env.clone();
    if with_system_root {
        let sysroot = env::var("SystemRoot").map_err(|_| {
            CliError::usage(
                "`--with-system-root` requested, but `SystemRoot` is not set in host environment",
            )
        })?;
        base_env.entry("SystemRoot".to_owned()).or_insert(sysroot);
    }

    let discovered = discover_dev_tools(&canonical_cwd, tools_filter);
    let mut results = Vec::new();
    for tool in discovered {
        if !tool.native_valid {
            results.push(ProfileApplyItem {
                alias: tool.alias,
                executable: tool.executable,
                status: "skipped_non_native",
                detail: tool
                    .note
                    .unwrap_or_else(|| "not a valid native binary".into()),
            });
            continue;
        }
        match approve_program_with_workspaces(
            config_path,
            tool.alias.clone(),
            PathBuf::from(&tool.executable),
            canonical_cwd.clone(),
            allowed.clone(),
            base_env.clone(),
            replace,
        ) {
            Ok(entry) => results.push(ProfileApplyItem {
                alias: tool.alias,
                executable: entry.executable.display().to_string(),
                status: "approved",
                detail: format!("approved for workspace {}", canonical_cwd.display()),
            }),
            Err(err) if err.category == ErrorCategory::ProgramAlreadyApproved => {
                results.push(ProfileApplyItem {
                    alias: tool.alias,
                    executable: tool.executable,
                    status: "already_approved",
                    detail: "kept existing approval (pass --replace to update)".into(),
                });
            }
            Err(err) => return Err(err),
        }
    }
    Ok(results)
}

fn find_native_candidate(dirs: &[PathBuf], alias: &str) -> Option<PathBuf> {
    for dir in dirs {
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{alias}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
        #[cfg(not(windows))]
        {
            let candidate = dir.join(alias);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}
