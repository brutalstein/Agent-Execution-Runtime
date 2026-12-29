//! Conservative, zero-execution command classifier and Claude Code `PreToolUse`
//! hook adapter.
//!
//! Never executes workloads inside a classification or pre-authorization hook.
//! Never splits arbitrary shell strings naively: any command containing pipes,
//! redirections, command chaining, subshells, expansions, globs, environment
//! prefixes, newlines, unclosed quotes, or recursive `aer` invocations is
//! passed through untouched to the client's original execution mechanism.

use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    config::OperatorConfig,
    error::{CliError, ErrorCategory},
};

/// Shell built-ins whose semantics depend on mutating or inspecting the
/// caller's shell state; never transparently reroute them away from the shell.
const SHELL_BUILTINS_DENYLIST: &[&str] = &[
    ".", "alias", "bg", "builtin", "cd", "command", "declare", "dirs", "eval", "exec", "exit",
    "export", "fg", "hash", "history", "jobs", "kill", "local", "popd", "pushd", "pwd", "read",
    "readonly", "return", "set", "shift", "source", "trap", "type", "typeset", "ulimit", "umask",
    "unalias", "unset", "wait",
];

fn strip_exe_suffix_ci(s: &str) -> Option<&str> {
    if s.len() >= 4 && s[s.len() - 4..].eq_ignore_ascii_case(".exe") {
        Some(&s[..s.len() - 4])
    } else {
        None
    }
}

/// Normalize a host filesystem path for emission into a POSIX shell command
/// string (`\\?\C:\foo` -> `C:/foo` on Windows; untouched on Unix).
pub fn normalize_path_for_posix_shell(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        stripped.replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}
/// Result of classifying a shell command string without executing it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum RouteDecision {
    /// Simple single invocation of an operator-approved native program with
    /// exact literal arguments and verified working-directory authorization.
    Eligible { alias: String, args: Vec<String> },
    /// Not eligible for transparent native routing; leave untouched for the
    /// client's native shell / execution path.
    Passthrough { reason: &'static str },
}

/// Classify a shell command string conservatively against the operator's
/// approved program table without running any process.
pub fn classify_shell_command(
    command: &str,
    config: &OperatorConfig,
    cwd: Option<&Path>,
) -> RouteDecision {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return RouteDecision::Passthrough {
            reason: "empty_command",
        };
    }
    if trimmed.contains('\n') || trimmed.contains('\r') || trimmed.contains('\0') {
        return RouteDecision::Passthrough {
            reason: "multiline_or_nul",
        };
    }

    let tokens = match parse_simple_literal_command(trimmed) {
        Ok(tokens) => tokens,
        Err(reason) => return RouteDecision::Passthrough { reason },
    };
    if tokens.is_empty() {
        return RouteDecision::Passthrough {
            reason: "empty_command",
        };
    }

    let raw_prog = &tokens[0];
    // Reject inline env assignments like `FOO=bar git status`.
    if raw_prog.contains('=') {
        return RouteDecision::Passthrough {
            reason: "env_assignment_prefix",
        };
    }
    // Reject paths with directory separators when matching aliases, unless the
    // exact alias itself exists; prevents ambiguous PATH/relative script invocations.
    if raw_prog.contains('/') || raw_prog.contains('\\') {
        return RouteDecision::Passthrough {
            reason: "explicit_path_not_alias",
        };
    }

    // Prevent recursive interception of AER itself or shell state built-ins.
    let lower = raw_prog.to_ascii_lowercase();
    if lower == "aer" || lower == "aer.exe" {
        return RouteDecision::Passthrough {
            reason: "recursive_aer_invocation",
        };
    }
    if SHELL_BUILTINS_DENYLIST.contains(&lower.as_str()) {
        return RouteDecision::Passthrough {
            reason: "shell_builtin",
        };
    }

    let alias = if config.programs.contains_key(raw_prog) {
        raw_prog.clone()
    } else if let Some(stripped) = strip_exe_suffix_ci(raw_prog)
        && config.programs.contains_key(stripped)
    {
        stripped.to_owned()
    } else {
        return RouteDecision::Passthrough {
            reason: "program_not_approved",
        };
    };

    let prog = &config.programs[&alias];
    if let Some(dir) = cwd
        && prog.resolve_authorized_cwd(Some(dir)).is_err()
    {
        return RouteDecision::Passthrough {
            reason: "cwd_not_authorized",
        };
    }

    RouteDecision::Eligible {
        alias,
        args: tokens[1..].to_vec(),
    }
}

/// Strictly tokenize a simple single command with no shell metacharacters,
/// expansions, pipes, redirections, globs, or command substitutions.
fn parse_simple_literal_command(input: &str) -> Result<Vec<String>, &'static str> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            ' ' | '\t' => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            '\'' => {
                in_token = true;
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == '\'' {
                        closed = true;
                        break;
                    }
                    current.push(inner);
                }
                if !closed {
                    return Err("unclosed_single_quote");
                }
            }
            '"' => {
                in_token = true;
                let mut closed = false;
                while let Some(inner) = chars.next() {
                    match inner {
                        '"' => {
                            closed = true;
                            break;
                        }
                        // Reject any double-quoted shell expansion or history expansion.
                        '$' | '`' | '!' => return Err("shell_expansion_in_double_quotes"),
                        '\\' => {
                            let Some(&next) = chars.peek() else {
                                return Err("dangling_escape");
                            };
                            if matches!(next, '"' | '\\' | '$' | '`') {
                                current.push(chars.next().unwrap());
                            } else {
                                current.push('\\');
                            }
                        }
                        other => current.push(other),
                    }
                }
                if !closed {
                    return Err("unclosed_double_quote");
                }
            }
            // Reject shell operators, redirections, subshells, expansions, globs, comments.
            '|' | '&' | ';' | '<' | '>' | '(' | ')' | '{' | '}' | '$' | '`' | '*' | '?' | '['
            | ']' | '#' | '!' => {
                return Err("shell_metacharacter");
            }
            '~' if !in_token => {
                return Err("tilde_expansion");
            }
            '\\' => {
                // Reject unquoted backslash escapes conservatively (ambiguous between
                // POSIX escapes and Windows paths).
                return Err("unquoted_backslash");
            }
            other => {
                in_token = true;
                current.push(other);
            }
        }
    }

    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// POSIX-safe single-quote escaping for emitting a literal command line to a
/// client's Bash tool (`updatedInput.command`).
pub fn shell_quote_posix(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':' | b'@')
        })
    {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Build the rewritten `aer run` command string for an eligible command.
pub fn build_routed_command(
    aer_exe: &Path,
    config_path: Option<&Path>,
    cwd: Option<&Path>,
    alias: &str,
    args: &[String],
) -> String {
    let mut parts = Vec::with_capacity(args.len() + 8);
    parts.push(shell_quote_posix(&normalize_path_for_posix_shell(aer_exe)));
    if let Some(cfg) = config_path {
        parts.push("--config".to_owned());
        parts.push(shell_quote_posix(&normalize_path_for_posix_shell(cfg)));
    }
    parts.push("run".to_owned());
    if let Some(dir) = cwd {
        parts.push("--cwd".to_owned());
        parts.push(shell_quote_posix(&normalize_path_for_posix_shell(dir)));
    }
    parts.push("--".to_owned());
    parts.push(shell_quote_posix(alias));
    for arg in args {
        parts.push(shell_quote_posix(arg));
    }
    parts.join(" ")
}

/// Process a Claude Code `PreToolUse` stdin payload without executing the
/// target command.
///
/// Returns `Ok(Some(json))` ONLY when the tool is `Bash` and the command is
/// strictly eligible for AER direct execution. Preserves all other fields in
/// `tool_input` and intentionally omits `permissionDecision` so Claude Code's
/// own permission rules and user prompts are never bypassed.
pub fn handle_claude_pretool_hook(
    stdin_bytes: &[u8],
    config: &OperatorConfig,
    config_path: Option<&Path>,
    aer_exe: &Path,
) -> Result<Option<String>, CliError> {
    if stdin_bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let payload: Value = serde_json::from_slice(stdin_bytes).map_err(|err| {
        CliError::new(
            ErrorCategory::InvalidRequest,
            format!("invalid Claude PreToolUse JSON payload: {err}"),
        )
    })?;
    let Some(tool_name) = payload.get("tool_name").and_then(Value::as_str) else {
        return Ok(None);
    };
    if tool_name != "Bash" {
        return Ok(None);
    }
    let Some(tool_input) = payload.get("tool_input").and_then(Value::as_object) else {
        return Ok(None);
    };
    let Some(command) = tool_input.get("command").and_then(Value::as_str) else {
        return Ok(None);
    };
    let cwd = payload.get("cwd").and_then(Value::as_str).map(Path::new);

    match classify_shell_command(command, config, cwd) {
        RouteDecision::Passthrough { .. } => Ok(None),
        RouteDecision::Eligible { alias, args } => {
            let rewritten = build_routed_command(aer_exe, config_path, cwd, &alias, &args);
            let mut updated = tool_input.clone();
            updated.insert("command".to_owned(), Value::String(rewritten));
            // Intentionally do NOT set `permissionDecision: "allow"` so the
            // client's permission prompt and policy rules remain authoritative.
            let out = json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "updatedInput": updated,
                }
            });
            serde_json::to_string(&out).map(Some).map_err(|err| {
                CliError::new(
                    ErrorCategory::IoError,
                    format!("failed to serialize hook output: {err}"),
                )
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::config::ApprovedProgramConfig;

    fn sample_config() -> OperatorConfig {
        let mut cfg = OperatorConfig::trusted_local();
        let cwd = std::env::current_dir().unwrap();
        cfg.programs.insert(
            "git".into(),
            ApprovedProgramConfig {
                executable: std::env::current_exe().unwrap(),
                cwd: cwd.clone(),
                allowed_cwds: vec![cwd],
                env: BTreeMap::new(),
            },
        );
        cfg
    }

    #[test]
    fn classifies_simple_approved_commands_and_rejects_shell_constructs() {
        let cfg = sample_config();
        assert_eq!(
            classify_shell_command("git status --short", &cfg, None),
            RouteDecision::Eligible {
                alias: "git".into(),
                args: vec!["status".into(), "--short".into()],
            }
        );
        assert_eq!(
            classify_shell_command("git commit -m 'hello world' \"v2\"", &cfg, None),
            RouteDecision::Eligible {
                alias: "git".into(),
                args: vec![
                    "commit".into(),
                    "-m".into(),
                    "hello world".into(),
                    "v2".into()
                ],
            }
        );
        for unsafe_cmd in [
            "git status | head",
            "git status && git diff",
            "git status; rm -rf /",
            "git log > out.txt",
            "git commit -m \"$USER\"",
            "git commit -m \"`whoami`\"",
            "git status $(id)",
            "git add *.rs",
            "GIT_PAGER=cat git log",
            "aer run -- git status",
            "aer.exe run -- git status",
            "unapproved_tool --flag",
            "git status\nwhoami",
            "git commit -m 'unclosed",
            "git status ~",
        ] {
            assert!(
                matches!(
                    classify_shell_command(unsafe_cmd, &cfg, None),
                    RouteDecision::Passthrough { .. }
                ),
                "command must pass through unchanged: {unsafe_cmd}"
            );
        }
    }

    #[test]
    fn claude_hook_preserves_other_fields_and_never_sets_permission_allow() {
        let cfg = sample_config();
        let cwd = std::env::current_dir().unwrap();
        let input = json!({
            "tool_name": "Bash",
            "cwd": cwd.to_string_lossy(),
            "tool_input": {
                "command": "git status --short",
                "description": "Check repo status",
                "timeout": 5000
            }
        });
        let raw = serde_json::to_vec(&input).unwrap();
        let out = handle_claude_pretool_hook(&raw, &cfg, None, Path::new("/usr/local/bin/aer"))
            .unwrap()
            .expect("eligible command should produce hook output");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        let hook_out = &parsed["hookSpecificOutput"];
        assert_eq!(hook_out["hookEventName"], "PreToolUse");
        assert!(hook_out.get("permissionDecision").is_none());
        assert_eq!(hook_out["updatedInput"]["description"], "Check repo status");
        assert_eq!(hook_out["updatedInput"]["timeout"], 5000);
        let cmd = hook_out["updatedInput"]["command"].as_str().unwrap();
        assert!(cmd.contains("run"));
        assert!(cmd.contains("-- git status --short"));
    }
}
