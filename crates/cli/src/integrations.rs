//! Safe, format-aware, transactional integration management for:
//! - Google Antigravity (`~/.gemini/config/mcp_config.json` / `.agents/mcp_config.json`)
//! - Claude Code (`~/.claude.json` MCP + optional `~/.claude/settings.json` PreToolUse hook)
//! - OpenAI Codex (`~/.codex/config.toml` comment-preserving TOML via `toml_edit`)
//! - Cursor (`~/.cursor/mcp.json` MCP)
//! - OpenCode (`~/.config/opencode/opencode.json` MCP v2 schema)
//!
//! Safety guarantees:
//! - Never modifies any file in `--dry-run` mode.
//! - Preserves the original pre-AER sibling `.aer-backup` (never clobbering it
//!   on subsequent operations) and refuses symlink backup targets.
//! - Atomic write via same-directory temporary file + rename, with automatic
//!   rollback if multi-file integration (`claude --with-hook`) fails midway.
//! - Idempotent installation and conflict detection (refuses to overwrite
//!   conflicting entries without `--force`).
//! - `unintegrate` removes ONLY AER-owned entries and refuses to delete
//!   entries modified into non-AER commands without `--force`.
//! - Supports `--home <DIR>` and `--project <DIR>` so automated tests never
//!   touch real user configuration files.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::{
    error::{CliError, ErrorCategory},
    routing::{normalize_path_for_posix_shell, shell_quote_posix},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Antigravity,
    Claude,
    Codex,
    Cursor,
    OpenCode,
}

impl ClientKind {
    pub const ALL: [Self; 5] = [
        Self::Antigravity,
        Self::Claude,
        Self::Codex,
        Self::Cursor,
        Self::OpenCode,
    ];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "antigravity" | "agy" | "google-antigravity" => Some(Self::Antigravity),
            "claude" | "claude-code" => Some(Self::Claude),
            "codex" | "openai-codex" => Some(Self::Codex),
            "cursor" => Some(Self::Cursor),
            "opencode" | "open-code" => Some(Self::OpenCode),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::OpenCode => "opencode",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Antigravity => "Google Antigravity",
            Self::Claude => "Claude Code",
            Self::Codex => "OpenAI Codex",
            Self::Cursor => "Cursor",
            Self::OpenCode => "OpenCode",
        }
    }

    /// Honest disclosure of supported integration level for each client.
    pub fn supported_mode_summary(self) -> &'static str {
        match self {
            Self::Antigravity => {
                "mcp_only (MCP stdio in ~/.gemini/config/mcp_config.json or .agents/mcp_config.json; Antigravity does not expose a transparent shell-rewriting hook API)"
            }
            Self::Claude => {
                "mcp_and_optional_pretool_hook (MCP default; `--with-hook` adds conservative Bash PreToolUse routing)"
            }
            Self::Codex => {
                "mcp_only (MCP stdio in config.toml; Codex CLI has no transparent shell-rewriting hook API)"
            }
            Self::Cursor => {
                "mcp_only (MCP stdio in mcp.json; Cursor beforeShellExecution is an allow/deny guard, not a rewriter)"
            }
            Self::OpenCode => {
                "mcp_only (MCP local server in opencode.json; avoids requiring Node/Bun plugin runtime)"
            }
        }
    }

    fn cli_binary_names(self) -> &'static [&'static str] {
        match self {
            Self::Antigravity => &["agy", "antigravity"],
            Self::Claude => &["claude"],
            Self::Codex => &["codex"],
            Self::Cursor => &["cursor"],
            Self::OpenCode => &["opencode"],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationScope {
    User,
    Project,
}

#[derive(Debug, Clone)]
pub struct IntegrationOptions {
    pub scope: IntegrationScope,
    pub dry_run: bool,
    pub force: bool,
    pub with_hook: bool,
    pub with_rules: bool,
    pub home_override: Option<PathBuf>,
    pub project_dir: Option<PathBuf>,
    pub aer_exe_override: Option<PathBuf>,
    pub aer_config_override: Option<PathBuf>,
}

impl Default for IntegrationOptions {
    fn default() -> Self {
        Self {
            scope: IntegrationScope::User,
            dry_run: false,
            force: false,
            with_hook: false,
            with_rules: false,
            home_override: None,
            project_dir: None,
            aer_exe_override: None,
            aer_config_override: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionStatus {
    Installed,
    AlreadyConfigured,
    WouldInstall,
    Removed,
    WouldRemove,
    NotInstalled,
    SkippedUnsupported,
}

#[derive(Debug, Clone, Serialize)]
pub struct IntegrationActionResult {
    pub client: ClientKind,
    pub scope: IntegrationScope,
    pub status: ActionStatus,
    pub mode: &'static str,
    pub config_path: String,
    pub hook_path: Option<String>,
    pub rules_path: Option<String>,
    pub backup_path: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClientStatusReport {
    pub client: ClientKind,
    pub display_name: &'static str,
    pub binary_found: bool,
    pub binary_path: Option<String>,
    pub detected_version: Option<String>,
    pub config_path: String,
    pub config_exists: bool,
    pub mcp_registered: bool,
    pub hook_registered: Option<bool>,
    pub mode_summary: &'static str,
    pub notes: Vec<String>,
}

fn resolve_home_dir(override_dir: Option<&Path>) -> Result<PathBuf, CliError> {
    if let Some(dir) = override_dir {
        return Ok(dir.to_path_buf());
    }
    #[cfg(windows)]
    if let Some(profile) = env::var_os("USERPROFILE")
        && !profile.is_empty()
    {
        return Ok(PathBuf::from(profile));
    }
    if let Some(home) = env::var_os("HOME")
        && !home.is_empty()
    {
        return Ok(PathBuf::from(home));
    }
    Err(CliError::new(
        ErrorCategory::ConfigMissing,
        "cannot resolve user home directory (HOME / USERPROFILE unset)",
    )
    .with_hint("Pass `--home <DIR>` explicitly."))
}

fn resolve_project_dir(override_dir: Option<&Path>) -> Result<PathBuf, CliError> {
    if let Some(dir) = override_dir {
        return Ok(dir.to_path_buf());
    }
    env::current_dir().map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to read current working directory: {err}"),
        )
    })
}

fn resolve_aer_executable(override_exe: Option<&Path>) -> Result<PathBuf, CliError> {
    if let Some(path) = override_exe {
        return Ok(path.to_path_buf());
    }
    let current = env::current_exe().map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to determine current `aer` executable path: {err}"),
        )
    })?;
    Ok(strip_windows_verbatim_prefix(current))
}

/// Remove Windows `\\?\` prefix for cleaner portability in JSON/TOML client configs.
fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path
}

pub fn client_mcp_config_path(
    client: ClientKind,
    scope: IntegrationScope,
    home: &Path,
    project: &Path,
) -> PathBuf {
    match (client, scope) {
        (ClientKind::Antigravity, IntegrationScope::User) => {
            home.join(".gemini").join("config").join("mcp_config.json")
        }
        (ClientKind::Antigravity, IntegrationScope::Project) => {
            project.join(".agents").join("mcp_config.json")
        }
        (ClientKind::Claude, IntegrationScope::User) => home.join(".claude.json"),
        (ClientKind::Claude, IntegrationScope::Project) => project.join(".mcp.json"),
        (ClientKind::Codex, IntegrationScope::User) => home.join(".codex").join("config.toml"),
        (ClientKind::Codex, IntegrationScope::Project) => {
            project.join(".codex").join("config.toml")
        }
        (ClientKind::Cursor, IntegrationScope::User) => home.join(".cursor").join("mcp.json"),
        (ClientKind::Cursor, IntegrationScope::Project) => project.join(".cursor").join("mcp.json"),
        (ClientKind::OpenCode, IntegrationScope::User) => {
            if home == resolve_home_dir(None).unwrap_or_default()
                && let Some(xdg) = env::var_os("XDG_CONFIG_HOME")
                && !xdg.is_empty()
            {
                return PathBuf::from(xdg).join("opencode").join("opencode.json");
            }
            home.join(".config").join("opencode").join("opencode.json")
        }
        (ClientKind::OpenCode, IntegrationScope::Project) => project.join("opencode.json"),
    }
}

fn claude_settings_path(scope: IntegrationScope, home: &Path, project: &Path) -> PathBuf {
    match scope {
        IntegrationScope::User => home.join(".claude").join("settings.json"),
        IntegrationScope::Project => project.join(".claude").join("settings.json"),
    }
}

fn mcp_args_for_client(config_override: Option<&Path>) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(cfg) = config_override {
        args.push("--config".to_owned());
        args.push(
            strip_windows_verbatim_prefix(cfg.to_path_buf())
                .to_string_lossy()
                .into_owned(),
        );
    }
    args.push("mcp".to_owned());
    args
}

/// Install AER integration for a single client safely and transactionally.
pub fn integrate_client(
    client: ClientKind,
    opts: &IntegrationOptions,
) -> Result<IntegrationActionResult, CliError> {
    let home = resolve_home_dir(opts.home_override.as_deref())?;
    let project = resolve_project_dir(opts.project_dir.as_deref())?;
    let aer_exe = resolve_aer_executable(opts.aer_exe_override.as_deref())?;
    let aer_exe_str = aer_exe.to_string_lossy().into_owned();
    let mcp_args = mcp_args_for_client(opts.aer_config_override.as_deref());
    let config_path = client_mcp_config_path(client, opts.scope, &home, &project);

    // Pre-validate Claude hook file before mutating ~/.claude.json so multi-file
    // `--with-hook` installation is atomic and rolls back cleanly on failure.
    let pre_existing_mcp_bytes = if client == ClientKind::Claude && opts.with_hook && !opts.dry_run
    {
        let settings_path = claude_settings_path(opts.scope, &home, &project);
        let hook_cmd = build_claude_hook_command(&aer_exe, opts.aer_config_override.as_deref());
        let dry_opts = IntegrationOptions {
            dry_run: true,
            ..opts.clone()
        };
        let _ = upsert_claude_pretool_hook(&settings_path, &hook_cmd, &dry_opts)?;
        fs::read(&config_path).ok()
    } else {
        None
    };
    let mcp_existed_before = config_path.is_file();

    let (status, backup_path) = match client {
        ClientKind::Antigravity => {
            let entry = json!({
                "command": aer_exe_str,
                "args": mcp_args,
            });
            upsert_json_mcp_server(&config_path, &["mcpServers", "aer"], entry, opts)?
        }
        ClientKind::Claude => {
            let entry = json!({
                "type": "stdio",
                "command": aer_exe_str,
                "args": mcp_args,
            });
            upsert_json_mcp_server(&config_path, &["mcpServers", "aer"], entry, opts)?
        }
        ClientKind::Cursor => {
            let entry = json!({
                "command": aer_exe_str,
                "args": mcp_args,
            });
            upsert_json_mcp_server(&config_path, &["mcpServers", "aer"], entry, opts)?
        }
        ClientKind::OpenCode => {
            let mut full_cmd = Vec::with_capacity(1 + mcp_args.len());
            full_cmd.push(aer_exe_str.clone());
            full_cmd.extend(mcp_args.iter().cloned());
            let entry = json!({
                "type": "local",
                "command": full_cmd,
            });
            upsert_json_mcp_server(&config_path, &["mcp", "servers", "aer"], entry, opts)?
        }
        ClientKind::Codex => upsert_codex_toml_mcp(&config_path, &aer_exe_str, &mcp_args, opts)?,
    };

    let mut hook_path_out = None;
    let mut mode = "mcp";
    let mut detail = match status {
        ActionStatus::Installed => {
            format!("registered AER MCP server in {}", config_path.display())
        }
        ActionStatus::AlreadyConfigured => {
            format!(
                "AER MCP server already configured in {}",
                config_path.display()
            )
        }
        ActionStatus::WouldInstall => {
            format!(
                "dry-run: would register AER MCP server in {}",
                config_path.display()
            )
        }
        _ => String::new(),
    };

    if opts.with_hook {
        if client == ClientKind::Claude {
            let settings_path = claude_settings_path(opts.scope, &home, &project);
            let hook_cmd = build_claude_hook_command(&aer_exe, opts.aer_config_override.as_deref());
            let hook_res = upsert_claude_pretool_hook(&settings_path, &hook_cmd, opts);
            let (hook_status, _) = match hook_res {
                Ok(res) => res,
                Err(err) => {
                    // Roll back MCP config if we just modified/created it.
                    if status == ActionStatus::Installed {
                        if let Some(prev) = pre_existing_mcp_bytes {
                            let _ = fs::write(&config_path, prev);
                        } else if !mcp_existed_before {
                            let _ = fs::remove_file(&config_path);
                        }
                    }
                    return Err(err);
                }
            };
            hook_path_out = Some(settings_path.display().to_string());
            mode = "mcp+pretool_hook";
            detail.push_str(&format!(
                "; PreToolUse Bash hook {:?} in {}",
                hook_status,
                settings_path.display()
            ));
        } else {
            detail.push_str(
                "; note: automatic shell-rewriting hook is not supported on this client (MCP installed)",
            );
        }
    }

    let mut rules_path_out = None;
    if opts.with_rules {
        let (rpath, rstatus) = upsert_aer_awareness_rules(client, &home, &project, opts)?;
        rules_path_out = Some(rpath.display().to_string());
        mode = if mode == "mcp+pretool_hook" {
            "mcp+pretool_hook+rules"
        } else {
            "mcp+rules"
        };
        detail.push_str(&format!(
            "; awareness rules {:?} in {}",
            rstatus,
            rpath.display()
        ));
    }

    Ok(IntegrationActionResult {
        client,
        scope: opts.scope,
        status,
        mode,
        config_path: config_path.display().to_string(),
        hook_path: hook_path_out,
        rules_path: rules_path_out,
        backup_path: backup_path.map(|p| p.display().to_string()),
        detail,
    })
}

/// Remove ONLY AER-owned entries for a single client, preserving all other user
/// settings, servers, hooks, and comments.
pub fn unintegrate_client(
    client: ClientKind,
    opts: &IntegrationOptions,
) -> Result<IntegrationActionResult, CliError> {
    let home = resolve_home_dir(opts.home_override.as_deref())?;
    let project = resolve_project_dir(opts.project_dir.as_deref())?;
    let config_path = client_mcp_config_path(client, opts.scope, &home, &project);

    let (mut status, backup_path) = match client {
        ClientKind::Antigravity | ClientKind::Claude | ClientKind::Cursor => {
            remove_json_mcp_server(&config_path, &["mcpServers", "aer"], opts)?
        }
        ClientKind::OpenCode => {
            remove_json_mcp_server(&config_path, &["mcp", "servers", "aer"], opts)?
        }
        ClientKind::Codex => remove_codex_toml_mcp(&config_path, opts)?,
    };

    let mut hook_path_out = None;
    let mut detail = match status {
        ActionStatus::Removed => format!("removed AER MCP entry from {}", config_path.display()),
        ActionStatus::WouldRemove => {
            format!(
                "dry-run: would remove AER MCP entry from {}",
                config_path.display()
            )
        }
        ActionStatus::NotInstalled => {
            format!("AER MCP entry not present in {}", config_path.display())
        }
        _ => String::new(),
    };

    if client == ClientKind::Claude {
        let settings_path = claude_settings_path(opts.scope, &home, &project);
        if settings_path.exists() {
            let (hook_status, _) = remove_claude_pretool_hook(&settings_path, opts)?;
            if matches!(
                hook_status,
                ActionStatus::Removed | ActionStatus::WouldRemove
            ) {
                hook_path_out = Some(settings_path.display().to_string());
                if status == ActionStatus::NotInstalled {
                    status = hook_status;
                }
                detail.push_str(&format!(
                    "; PreToolUse hook {:?} in {}",
                    hook_status,
                    settings_path.display()
                ));
            }
        }
    }

    let mut rules_path_out = None;
    if let Some((rpath, rstatus)) = remove_aer_awareness_rules(client, &home, &project, opts)?
        && matches!(rstatus, ActionStatus::Removed | ActionStatus::WouldRemove)
    {
        rules_path_out = Some(rpath.display().to_string());
        if status == ActionStatus::NotInstalled {
            status = rstatus;
        }
        detail.push_str(&format!(
            "; awareness rules {:?} in {}",
            rstatus,
            rpath.display()
        ));
    }

    Ok(IntegrationActionResult {
        client,
        scope: opts.scope,
        status,
        mode: match (hook_path_out.is_some(), rules_path_out.is_some()) {
            (true, true) => "mcp+pretool_hook+rules",
            (true, false) => "mcp+pretool_hook",
            (false, true) => "mcp+rules",
            (false, false) => "mcp",
        },
        config_path: config_path.display().to_string(),
        hook_path: hook_path_out,
        rules_path: rules_path_out,
        backup_path: backup_path.map(|p| p.display().to_string()),
        detail,
    })
}

/// Inspect integration status across all 4 supported clients.
/// When `probe_versions` is true (used by `aer integrations doctor`), invokes
/// discovered client binaries with `--version` to record exact installed versions.
pub fn inspect_integrations(
    opts: &IntegrationOptions,
    probe_versions: bool,
) -> Result<Vec<ClientStatusReport>, CliError> {
    let home = resolve_home_dir(opts.home_override.as_deref())?;
    let project = resolve_project_dir(opts.project_dir.as_deref())?;
    let mut reports = Vec::with_capacity(ClientKind::ALL.len());

    for client in ClientKind::ALL {
        let bin_path = find_client_binary(client, &home);
        let detected_version = if probe_versions {
            bin_path.as_deref().and_then(probe_binary_version)
        } else {
            None
        };
        let config_path = client_mcp_config_path(client, opts.scope, &home, &project);
        let config_exists = config_path.is_file();
        let mut notes = Vec::new();

        let mcp_registered = if config_exists {
            match check_mcp_registered(client, &config_path) {
                Ok(reg) => reg,
                Err(msg) => {
                    notes.push(format!("config parse warning: {msg}"));
                    false
                }
            }
        } else {
            false
        };

        let hook_registered = if client == ClientKind::Claude {
            let settings_path = claude_settings_path(opts.scope, &home, &project);
            if settings_path.is_file() {
                Some(check_claude_hook_registered(&settings_path).unwrap_or(false))
            } else {
                Some(false)
            }
        } else {
            None
        };

        if client == ClientKind::OpenCode {
            let jsonc = config_path.with_extension("jsonc");
            if jsonc.is_file() {
                notes.push(format!(
                    "detected {} (JSONC); `aer integrate opencode` manages {} to avoid disturbing JSONC comments",
                    jsonc.display(),
                    config_path.display()
                ));
            }
        }
        if bin_path.is_none() {
            notes.push(format!(
                "`{}` binary not found on PATH",
                client.cli_binary_names()[0]
            ));
        }

        reports.push(ClientStatusReport {
            client,
            display_name: client.display_name(),
            binary_found: bin_path.is_some(),
            binary_path: bin_path.map(|p| p.display().to_string()),
            detected_version,
            config_path: config_path.display().to_string(),
            config_exists,
            mcp_registered,
            hook_registered,
            mode_summary: client.supported_mode_summary(),
            notes,
        });
    }

    Ok(reports)
}

fn build_claude_hook_command(aer_exe: &Path, config_override: Option<&Path>) -> String {
    let mut parts = vec![shell_quote_posix(&normalize_path_for_posix_shell(aer_exe))];
    if let Some(cfg) = config_override {
        parts.push("--config".to_owned());
        parts.push(shell_quote_posix(&normalize_path_for_posix_shell(cfg)));
    }
    parts.push("hook".to_owned());
    parts.push("claude-pretool".to_owned());
    parts.join(" ")
}

fn is_aer_managed_mcp_json(entry: &Value) -> bool {
    if let Some(cmd) = entry.get("command").and_then(Value::as_str) {
        let lower = Path::new(cmd)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(cmd)
            .to_ascii_lowercase();
        let has_mcp = entry
            .get("args")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some("mcp")));
        return (lower == "aer" || lower == "aer.exe") && has_mcp;
    }
    if let Some(arr) = entry.get("command").and_then(Value::as_array)
        && let Some(first) = arr.first().and_then(Value::as_str)
    {
        let lower = Path::new(first)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(first)
            .to_ascii_lowercase();
        let has_mcp = arr.iter().any(|v| v.as_str() == Some("mcp"));
        return (lower == "aer" || lower == "aer.exe") && has_mcp;
    }
    false
}

fn upsert_json_mcp_server(
    path: &Path,
    key_path: &[&str],
    desired: Value,
    opts: &IntegrationOptions,
) -> Result<(ActionStatus, Option<PathBuf>), CliError> {
    let mut root = read_json_object_or_empty(path)?;
    if let Some(existing) = lookup_json_path(&root, key_path) {
        if *existing == desired {
            return Ok((ActionStatus::AlreadyConfigured, None));
        }
        if !opts.force {
            return Err(CliError::new(
                ErrorCategory::ConfigExists,
                format!(
                    "conflicting `aer` entry already exists in {}",
                    path.display()
                ),
            )
            .with_hint(
                "Pass `--force` to replace the existing entry, or inspect the file manually.",
            ));
        }
    }
    if opts.dry_run {
        return Ok((ActionStatus::WouldInstall, None));
    }
    set_json_path(&mut root, key_path, desired)?;
    let backup = write_file_atomically_with_backup(
        path,
        &(serde_json::to_string_pretty(&root).map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to serialize JSON config: {err}"),
            )
        })? + "\n"),
    )?;
    Ok((ActionStatus::Installed, backup))
}

fn remove_json_mcp_server(
    path: &Path,
    key_path: &[&str],
    opts: &IntegrationOptions,
) -> Result<(ActionStatus, Option<PathBuf>), CliError> {
    if !path.is_file() {
        return Ok((ActionStatus::NotInstalled, None));
    }
    let mut root = read_json_object_or_empty(path)?;
    let Some(existing) = lookup_json_path(&root, key_path) else {
        return Ok((ActionStatus::NotInstalled, None));
    };
    if !is_aer_managed_mcp_json(existing) && !opts.force {
        return Err(CliError::new(
            ErrorCategory::ConfigExists,
            format!(
                "existing `aer` entry in {} appears customized by the user; refusing to remove",
                path.display()
            ),
        )
        .with_hint("Pass `--force` to remove it anyway."));
    }
    if opts.dry_run {
        return Ok((ActionStatus::WouldRemove, None));
    }
    remove_json_path(&mut root, key_path);
    let backup = write_file_atomically_with_backup(
        path,
        &(serde_json::to_string_pretty(&root).map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to serialize JSON config: {err}"),
            )
        })? + "\n"),
    )?;
    Ok((ActionStatus::Removed, backup))
}

fn upsert_claude_pretool_hook(
    path: &Path,
    hook_cmd: &str,
    opts: &IntegrationOptions,
) -> Result<(ActionStatus, Option<PathBuf>), CliError> {
    let mut root = read_json_object_or_empty(path)?;
    let desired_entry = json!({
        "matcher": "Bash",
        "hooks": [
            {
                "type": "command",
                "command": hook_cmd,
            }
        ]
    });

    if let Some(arr) = lookup_json_path(&root, &["hooks", "PreToolUse"]).and_then(Value::as_array) {
        if arr.contains(&desired_entry) {
            return Ok((ActionStatus::AlreadyConfigured, None));
        }
        if arr.iter().any(is_aer_claude_hook_entry) && !opts.force {
            return Err(CliError::new(
                ErrorCategory::ConfigExists,
                format!(
                    "conflicting AER PreToolUse hook already exists in {}",
                    path.display()
                ),
            )
            .with_hint("Pass `--force` to update the AER hook entry."));
        }
    }
    if opts.dry_run {
        return Ok((ActionStatus::WouldInstall, None));
    }

    let hooks_obj = root
        .as_object_mut()
        .expect("root is object")
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| {
            CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("`hooks` in {} is not a JSON object", path.display()),
            )
        })?;
    let pre_tool = hooks_obj
        .entry("PreToolUse")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| {
            CliError::new(
                ErrorCategory::ConfigInvalid,
                format!(
                    "`hooks.PreToolUse` in {} is not a JSON array",
                    path.display()
                ),
            )
        })?;
    pre_tool.retain(|item| !is_aer_claude_hook_entry(item));
    pre_tool.push(desired_entry);

    let backup = write_file_atomically_with_backup(
        path,
        &(serde_json::to_string_pretty(&root).map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to serialize Claude settings: {err}"),
            )
        })? + "\n"),
    )?;
    Ok((ActionStatus::Installed, backup))
}

fn remove_claude_pretool_hook(
    path: &Path,
    opts: &IntegrationOptions,
) -> Result<(ActionStatus, Option<PathBuf>), CliError> {
    let mut root = read_json_object_or_empty(path)?;
    let Some(pre_tool) = root
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .and_then(|h| h.get_mut("PreToolUse"))
        .and_then(Value::as_array_mut)
    else {
        return Ok((ActionStatus::NotInstalled, None));
    };
    let before = pre_tool.len();
    let has_aer = pre_tool.iter().any(is_aer_claude_hook_entry);
    if !has_aer {
        return Ok((ActionStatus::NotInstalled, None));
    }
    if opts.dry_run {
        return Ok((ActionStatus::WouldRemove, None));
    }
    pre_tool.retain(|item| !is_aer_claude_hook_entry(item));
    if pre_tool.len() == before {
        return Ok((ActionStatus::NotInstalled, None));
    }
    let backup = write_file_atomically_with_backup(
        path,
        &(serde_json::to_string_pretty(&root).map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to serialize Claude settings: {err}"),
            )
        })? + "\n"),
    )?;
    Ok((ActionStatus::Removed, backup))
}

fn is_aer_claude_hook_entry(item: &Value) -> bool {
    item.get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|hooks| {
            hooks.iter().any(|h| {
                h.get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|cmd| cmd.contains("hook claude-pretool"))
            })
        })
}

fn check_claude_hook_registered(path: &Path) -> Result<bool, String> {
    let root = read_json_object_or_empty(path).map_err(|e| e.message)?;
    Ok(lookup_json_path(&root, &["hooks", "PreToolUse"])
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(is_aer_claude_hook_entry)))
}

fn upsert_codex_toml_mcp(
    path: &Path,
    aer_exe: &str,
    mcp_args: &[String],
    opts: &IntegrationOptions,
) -> Result<(ActionStatus, Option<PathBuf>), CliError> {
    let existing_text = if path.is_file() {
        fs::read_to_string(path).map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to read {}: {err}", path.display()),
            )
        })?
    } else {
        String::new()
    };

    let mut doc = existing_text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|err| {
            CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("malformed TOML in {}: {err}", path.display()),
            )
        })?;

    if let Some(existing_aer) = doc
        .get("mcp_servers")
        .and_then(toml_edit::Item::as_table_like)
        .and_then(|t| t.get("aer"))
        .and_then(toml_edit::Item::as_table_like)
    {
        let same_cmd = existing_aer
            .get("command")
            .and_then(toml_edit::Item::as_str)
            == Some(aer_exe);
        let same_args = existing_aer
            .get("args")
            .and_then(toml_edit::Item::as_array)
            .is_some_and(|arr| {
                arr.len() == mcp_args.len()
                    && arr
                        .iter()
                        .zip(mcp_args.iter())
                        .all(|(v, expected)| v.as_str() == Some(expected.as_str()))
            });
        if same_cmd && same_args {
            return Ok((ActionStatus::AlreadyConfigured, None));
        }
        if !opts.force {
            return Err(CliError::new(
                ErrorCategory::ConfigExists,
                format!(
                    "conflicting `[mcp_servers.aer]` already exists in {}",
                    path.display()
                ),
            )
            .with_hint("Pass `--force` to replace `[mcp_servers.aer]`."));
        }
    }

    if opts.dry_run {
        return Ok((ActionStatus::WouldInstall, None));
    }

    if !doc.contains_key("mcp_servers") {
        let mut servers = toml_edit::Table::new();
        servers.set_implicit(true);
        doc["mcp_servers"] = toml_edit::Item::Table(servers);
    }
    let Some(servers_tbl) = doc["mcp_servers"].as_table_mut() else {
        return Err(CliError::new(
            ErrorCategory::ConfigInvalid,
            format!("`mcp_servers` in {} is not a TOML table", path.display()),
        ));
    };

    let mut aer_tbl = toml_edit::Table::new();
    aer_tbl["command"] = toml_edit::value(aer_exe);
    let mut arr = toml_edit::Array::new();
    for arg in mcp_args {
        arr.push(arg.as_str());
    }
    aer_tbl["args"] = toml_edit::value(arr);
    servers_tbl["aer"] = toml_edit::Item::Table(aer_tbl);

    let rendered = doc.to_string();
    // Double-check round-trip validity before persisting.
    toml::from_str::<toml::Value>(&rendered).map_err(|err| {
        CliError::new(
            ErrorCategory::ConfigInvalid,
            format!("generated Codex TOML failed validation: {err}"),
        )
    })?;
    let backup = write_file_atomically_with_backup(path, &rendered)?;
    Ok((ActionStatus::Installed, backup))
}

fn remove_codex_toml_mcp(
    path: &Path,
    opts: &IntegrationOptions,
) -> Result<(ActionStatus, Option<PathBuf>), CliError> {
    if !path.is_file() {
        return Ok((ActionStatus::NotInstalled, None));
    }
    let existing_text = fs::read_to_string(path).map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to read {}: {err}", path.display()),
        )
    })?;
    let mut doc = existing_text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|err| {
            CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("malformed TOML in {}: {err}", path.display()),
            )
        })?;
    let Some(servers_tbl) = doc
        .get_mut("mcp_servers")
        .and_then(toml_edit::Item::as_table_mut)
    else {
        return Ok((ActionStatus::NotInstalled, None));
    };
    let Some(aer_item) = servers_tbl.get("aer") else {
        return Ok((ActionStatus::NotInstalled, None));
    };
    let is_aer = aer_item.as_table_like().is_some_and(|t| {
        let cmd_ok = t
            .get("command")
            .and_then(toml_edit::Item::as_str)
            .is_some_and(|cmd| {
                let lower = Path::new(cmd)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(cmd)
                    .to_ascii_lowercase();
                lower == "aer" || lower == "aer.exe"
            });
        let args_ok = t
            .get("args")
            .and_then(toml_edit::Item::as_array)
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("mcp")));
        cmd_ok && args_ok
    });
    if !is_aer && !opts.force {
        return Err(CliError::new(
            ErrorCategory::ConfigExists,
            format!(
                "`[mcp_servers.aer]` in {} appears customized by the user; refusing to remove",
                path.display()
            ),
        )
        .with_hint("Pass `--force` to remove it anyway."));
    }
    if opts.dry_run {
        return Ok((ActionStatus::WouldRemove, None));
    }
    servers_tbl.remove("aer");
    let backup = write_file_atomically_with_backup(path, &doc.to_string())?;
    Ok((ActionStatus::Removed, backup))
}

fn check_mcp_registered(client: ClientKind, path: &Path) -> Result<bool, String> {
    match client {
        ClientKind::Antigravity | ClientKind::Claude | ClientKind::Cursor => {
            let root = read_json_object_or_empty(path).map_err(|e| e.message)?;
            Ok(lookup_json_path(&root, &["mcpServers", "aer"]).is_some())
        }
        ClientKind::OpenCode => {
            let root = read_json_object_or_empty(path).map_err(|e| e.message)?;
            Ok(lookup_json_path(&root, &["mcp", "servers", "aer"]).is_some())
        }
        ClientKind::Codex => {
            let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
            let doc = raw
                .parse::<toml_edit::DocumentMut>()
                .map_err(|e| e.to_string())?;
            Ok(doc
                .get("mcp_servers")
                .and_then(toml_edit::Item::as_table_like)
                .is_some_and(|t| t.contains_key("aer")))
        }
    }
}

fn read_json_object_or_empty(path: &Path) -> Result<Value, CliError> {
    if !path.is_file() {
        return Ok(Value::Object(Map::new()));
    }
    let raw = fs::read_to_string(path).map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to read {}: {err}", path.display()),
        )
    })?;
    if raw.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let val: Value = serde_json::from_str(&raw).map_err(|err| {
        CliError::new(
            ErrorCategory::ConfigInvalid,
            format!("malformed JSON in {}: {err}", path.display()),
        )
        .with_hint("Fix the JSON syntax before modifying it with `aer integrate`.")
    })?;
    if !val.is_object() {
        return Err(CliError::new(
            ErrorCategory::ConfigInvalid,
            format!("root of {} must be a JSON object", path.display()),
        ));
    }
    Ok(val)
}

fn lookup_json_path<'a>(mut cur: &'a Value, path: &[&str]) -> Option<&'a Value> {
    for key in path {
        cur = cur.as_object()?.get(*key)?;
    }
    Some(cur)
}

fn set_json_path(root: &mut Value, path: &[&str], value: Value) -> Result<(), CliError> {
    let Some((last, parents)) = path.split_last() else {
        return Ok(());
    };
    let mut cur = root;
    for key in parents {
        let obj = cur.as_object_mut().ok_or_else(|| {
            CliError::new(
                ErrorCategory::ConfigInvalid,
                format!("expected JSON object while descending `{key}`"),
            )
        })?;
        cur = obj
            .entry((*key).to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    let obj = cur.as_object_mut().ok_or_else(|| {
        CliError::new(
            ErrorCategory::ConfigInvalid,
            format!("expected JSON object before key `{last}`"),
        )
    })?;
    obj.insert((*last).to_owned(), value);
    Ok(())
}

fn remove_json_path(root: &mut Value, path: &[&str]) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut cur = root;
    for key in parents {
        let Some(next) = cur.as_object_mut().and_then(|m| m.get_mut(*key)) else {
            return;
        };
        cur = next;
    }
    if let Some(obj) = cur.as_object_mut() {
        obj.remove(*last);
    }
}

fn write_file_atomically_with_backup(
    path: &Path,
    content: &str,
) -> Result<Option<PathBuf>, CliError> {
    let Some(parent) = path.parent() else {
        return Err(CliError::new(
            ErrorCategory::ConfigInvalid,
            format!("path has no parent directory: {}", path.display()),
        ));
    };
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent).map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to create directory {}: {err}", parent.display()),
            )
        })?;
    }

    let backup_path = if path.is_file() {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config");
        let primary_bak = parent.join(format!("{name}.aer-backup"));
        // Preserve the original pre-AER `.aer-backup` snapshot rather than
        // clobbering it on subsequent `--force` or `unintegrate` writes.
        let bak = if primary_bak.symlink_metadata().is_ok() {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            static BAK_SEQ: AtomicU64 = AtomicU64::new(0);
            let bseq = BAK_SEQ.fetch_add(1, Ordering::Relaxed);
            parent.join(format!("{name}.aer-backup.{ts}.{bseq}"))
        } else {
            primary_bak
        };
        if let Ok(meta) = bak.symlink_metadata()
            && meta.file_type().is_symlink()
        {
            return Err(CliError::new(
                ErrorCategory::IoError,
                format!(
                    "refusing to write backup to symlink target {}",
                    bak.display()
                ),
            ));
        }
        fs::copy(path, &bak).map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to create backup {}: {err}", bak.display()),
            )
        })?;
        restrict_backup_permissions(&bak);
        Some(bak)
    } else {
        None
    };

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    fs::write(&tmp, content.as_bytes()).map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to write temporary file {}: {err}", tmp.display()),
        )
    })?;
    if let Err(err) = fs::rename(&tmp, path) {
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
                format!("failed to persist {}: {err}", path.display()),
            ));
        }
    }
    Ok(backup_path)
}

#[cfg(unix)]
fn restrict_backup_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_backup_permissions(_path: &Path) {}

fn find_client_binary(client: ClientKind, home: &Path) -> Option<PathBuf> {
    if let Some(found) = find_binary_in_path(client.cli_binary_names()) {
        return Some(found);
    }
    if client == ClientKind::Antigravity {
        #[cfg(windows)]
        {
            let candidates = [
                env::var_os("LOCALAPPDATA")
                    .map(PathBuf::from)
                    .map(|p| p.join("agy").join("bin").join("agy.exe")),
                Some(
                    home.join("AppData")
                        .join("Local")
                        .join("agy")
                        .join("bin")
                        .join("agy.exe"),
                ),
            ];
            for cand in candidates.into_iter().flatten() {
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
        #[cfg(not(windows))]
        {
            let cand = home.join(".local").join("bin").join("agy");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn find_binary_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        for name in names {
            let direct = dir.join(name);
            if direct.is_file() {
                return Some(direct);
            }
            #[cfg(windows)]
            for ext in ["exe", "cmd", "ps1"] {
                let candidate = dir.join(format!("{name}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

const AER_RULE_BEGIN: &str = "<!-- aer:rules:begin -->";
const AER_RULE_END: &str = "<!-- aer:rules:end -->";
const AER_OWNED_RULE_HEADER: &str = "<!-- aer:owned-rule:v1 -->";

const AER_RULE_BODY: &str = "# AER Execution Engine (`aer` MCP)\n\n\
- Prefer `aer` MCP tools (`aer_native`, `aer_execute`) over shell commands for repo search, file discovery, line counts, log queries, git inspection, and approved command execution.\n\
- Batch independent read-only queries in ONE call via `aer_native(op=\"batch\", cwd=\".\", steps=[...])` (`search_text`, `find_files`, `count_lines`, `log_query`, `read_file`, `repo_inspect`, `repo_overview`).\n\
- Pass `context_lines: 2` on `search_text` to read surrounding code in one call, or `patterns: [...]`, `fixed_strings: true`, `count_only: true` for multi-symbol counts.\n\
- `aer_native` respects `.gitignore` by default and validates workspace freshness; avoid redundant shell cross-checks on `ok: true` results unless `truncated: true`.\n\
- Use `aer_execute` for commands that may spawn background helpers (avoids orphan-pipe hangs); use `output_mode: \"digest\"` for verbose build/test output and `query_output` only if raw lines are needed.\n\
- Fall back cleanly to built-in tools if an operation or program is unsupported or unauthorized by AER.\n";

pub fn client_rules_path(
    client: ClientKind,
    scope: IntegrationScope,
    home: &Path,
    project: &Path,
) -> (PathBuf, bool) {
    // Second bool: true = dedicated AER-owned rule file; false = marked block in shared AGENTS.md
    match (client, scope) {
        (ClientKind::Antigravity, IntegrationScope::User) => (
            home.join(".gemini")
                .join("config")
                .join("rules")
                .join("aer.md"),
            true,
        ),
        (ClientKind::Antigravity, IntegrationScope::Project) => {
            (project.join(".agents").join("rules").join("aer.md"), true)
        }
        (ClientKind::Claude, IntegrationScope::User) => {
            (home.join(".claude").join("rules").join("aer.md"), true)
        }
        (ClientKind::Claude, IntegrationScope::Project) => {
            (project.join(".claude").join("rules").join("aer.md"), true)
        }
        (ClientKind::Cursor, IntegrationScope::User) => {
            (home.join(".cursor").join("rules").join("aer.mdc"), true)
        }
        (ClientKind::Cursor, IntegrationScope::Project) => {
            (project.join(".cursor").join("rules").join("aer.mdc"), true)
        }
        (ClientKind::Codex, IntegrationScope::User) => {
            (home.join(".codex").join("AGENTS.md"), false)
        }
        (ClientKind::Codex, IntegrationScope::Project) => (project.join("AGENTS.md"), false),
        (ClientKind::OpenCode, IntegrationScope::User) => (
            home.join(".config").join("opencode").join("AGENTS.md"),
            false,
        ),
        (ClientKind::OpenCode, IntegrationScope::Project) => (project.join("AGENTS.md"), false),
    }
}

fn render_owned_rule_content(client: ClientKind) -> String {
    match client {
        ClientKind::Antigravity => {
            format!("---\ntrigger: always_on\n---\n{AER_OWNED_RULE_HEADER}\n{AER_RULE_BODY}")
        }
        ClientKind::Cursor => {
            format!(
                "---\ndescription: AER execution engine guidance\nalwaysApply: true\n---\n{AER_OWNED_RULE_HEADER}\n{AER_RULE_BODY}"
            )
        }
        _ => format!("{AER_OWNED_RULE_HEADER}\n{AER_RULE_BODY}"),
    }
}

fn render_marked_block() -> String {
    format!("{AER_RULE_BEGIN}\n{AER_RULE_BODY}{AER_RULE_END}\n")
}

fn upsert_aer_awareness_rules(
    client: ClientKind,
    home: &Path,
    project: &Path,
    opts: &IntegrationOptions,
) -> Result<(PathBuf, ActionStatus), CliError> {
    let (path, owned_file) = client_rules_path(client, opts.scope, home, project);
    if owned_file {
        let desired = render_owned_rule_content(client);
        if path.is_file() {
            let existing = fs::read_to_string(&path).unwrap_or_default();
            if existing == desired {
                return Ok((path, ActionStatus::AlreadyConfigured));
            }
            if !existing.contains(AER_OWNED_RULE_HEADER) && !opts.force {
                return Err(CliError::new(
                    ErrorCategory::ConfigInvalid,
                    format!(
                        "existing user-managed rule file at {} is not AER-owned (use --force to overwrite)",
                        path.display()
                    ),
                ));
            }
        }
        if opts.dry_run {
            return Ok((path, ActionStatus::WouldInstall));
        }
        let _ = write_file_atomically_with_backup(&path, &desired)?;
        Ok((path, ActionStatus::Installed))
    } else {
        let block = render_marked_block();
        let existing = if path.is_file() {
            fs::read_to_string(&path).map_err(|err| {
                CliError::new(
                    ErrorCategory::IoError,
                    format!("failed to read {}: {err}", path.display()),
                )
            })?
        } else {
            String::new()
        };
        let updated = if let (Some(st), Some(en)) =
            (existing.find(AER_RULE_BEGIN), existing.find(AER_RULE_END))
            && en > st
        {
            let after_end = en + AER_RULE_END.len();
            let after_nl = if existing[after_end..].starts_with('\n') {
                after_end + 1
            } else {
                after_end
            };
            let mut s = String::with_capacity(existing.len() + block.len());
            s.push_str(&existing[..st]);
            s.push_str(&block);
            s.push_str(&existing[after_nl..]);
            s
        } else if existing.is_empty() {
            block
        } else {
            let sep = if existing.ends_with('\n') {
                "\n"
            } else {
                "\n\n"
            };
            format!("{existing}{sep}{block}")
        };
        if updated == existing {
            return Ok((path, ActionStatus::AlreadyConfigured));
        }
        if opts.dry_run {
            return Ok((path, ActionStatus::WouldInstall));
        }
        let _ = write_file_atomically_with_backup(&path, &updated)?;
        Ok((path, ActionStatus::Installed))
    }
}

fn remove_aer_awareness_rules(
    client: ClientKind,
    home: &Path,
    project: &Path,
    opts: &IntegrationOptions,
) -> Result<Option<(PathBuf, ActionStatus)>, CliError> {
    let (path, owned_file) = client_rules_path(client, opts.scope, home, project);
    if !path.is_file() {
        return Ok(None);
    }
    let existing = fs::read_to_string(&path).map_err(|err| {
        CliError::new(
            ErrorCategory::IoError,
            format!("failed to read {}: {err}", path.display()),
        )
    })?;
    if owned_file {
        if !existing.contains(AER_OWNED_RULE_HEADER) && !opts.force {
            return Ok(None);
        }
        if opts.dry_run {
            return Ok(Some((path, ActionStatus::WouldRemove)));
        }
        fs::remove_file(&path).map_err(|err| {
            CliError::new(
                ErrorCategory::IoError,
                format!("failed to remove {}: {err}", path.display()),
            )
        })?;
        Ok(Some((path, ActionStatus::Removed)))
    } else if let (Some(st), Some(en)) =
        (existing.find(AER_RULE_BEGIN), existing.find(AER_RULE_END))
        && en > st
    {
        if opts.dry_run {
            return Ok(Some((path, ActionStatus::WouldRemove)));
        }
        let after_end = en + AER_RULE_END.len();
        let after_nl = if existing[after_end..].starts_with('\n') {
            after_end + 1
        } else {
            after_end
        };
        let mut remaining = String::new();
        remaining.push_str(existing[..st].trim_end_matches('\n'));
        let tail = existing[after_nl..].trim_start_matches('\n');
        if !remaining.is_empty() && !tail.is_empty() {
            remaining.push_str("\n\n");
        }
        remaining.push_str(tail);
        if remaining.trim().is_empty() {
            fs::remove_file(&path).map_err(|err| {
                CliError::new(
                    ErrorCategory::IoError,
                    format!("failed to remove empty {}: {err}", path.display()),
                )
            })?;
        } else {
            if !remaining.ends_with('\n') {
                remaining.push('\n');
            }
            let _ = write_file_atomically_with_backup(&path, &remaining)?;
        }
        Ok(Some((path, ActionStatus::Removed)))
    } else {
        Ok(None)
    }
}

fn probe_binary_version(bin: &Path) -> Option<String> {
    #[cfg(windows)]
    let out = if bin
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ps1") || e.eq_ignore_ascii_case("cmd"))
    {
        return None;
    } else {
        Command::new(bin).arg("--version").output().ok()?
    };
    #[cfg(not(windows))]
    let out = Command::new(bin).arg("--version").output().ok()?;

    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}
