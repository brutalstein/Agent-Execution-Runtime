//! Deterministic, zero-magic CLI argument parser.
//! Strictly separates AER flags from literal workload arguments using `--`.

use std::{collections::BTreeMap, env, path::PathBuf};

use aer_protocol::{Isolation, Network};

use crate::{config::parse_env_pair, error::CliError, output::OutputFormat};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCli {
    pub config: Option<PathBuf>,
    pub format: OutputFormat,
    pub command: Command,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help(Option<String>),
    Version,
    Doctor,
    Init {
        trusted_local: bool,
        force: bool,
    },
    ConfigPath,
    ConfigShow,
    Approve {
        alias: String,
        executable: PathBuf,
        cwd: PathBuf,
        env: BTreeMap<String, String>,
        replace: bool,
    },
    ProgramsList,
    ProgramsRemove {
        alias: String,
    },
    Plan {
        program: String,
        args: Vec<String>,
        timeout_ms: Option<u64>,
        output_bytes: Option<usize>,
        isolation: Option<Isolation>,
        network: Option<Network>,
    },
    Run {
        program: String,
        args: Vec<String>,
        timeout_ms: Option<u64>,
        output_bytes: Option<usize>,
        isolation: Option<Isolation>,
        network: Option<Network>,
    },
}

pub fn parse_args(args: &[String]) -> Result<ParsedCli, CliError> {
    let mut config: Option<PathBuf> = None;
    let mut format = OutputFormat::Text;
    let mut idx = 0;

    // Parse leading global options before the subcommand.
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => {
                return Ok(ParsedCli {
                    config,
                    format,
                    command: Command::Help(None),
                });
            }
            "-V" | "--version" => {
                return Ok(ParsedCli {
                    config,
                    format,
                    command: Command::Version,
                });
            }
            "--config" => {
                let value = next_value(args, &mut idx, "--config")?;
                config = Some(PathBuf::from(value));
            }
            "--format" => {
                let value = next_value(args, &mut idx, "--format")?;
                format = parse_format(&value)?;
            }
            _ => break,
        }
        idx += 1;
    }

    if idx >= args.len() {
        return Err(CliError::usage("missing subcommand"));
    }

    let sub = args[idx].as_str();
    let rest = &args[idx + 1..];

    match sub {
        "help" => {
            if rest.len() > 1 {
                return Err(CliError::usage("usage: aer help [command]"));
            }
            Ok(ParsedCli {
                config,
                format,
                command: Command::Help(rest.first().cloned()),
            })
        }
        "doctor" => {
            parse_common_only(rest, &mut config, &mut format, "doctor")?;
            Ok(ParsedCli {
                config,
                format,
                command: Command::Doctor,
            })
        }
        "init" => {
            let mut trusted_local = false;
            let mut force = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "-h" | "--help" => {
                        return Ok(ParsedCli {
                            config,
                            format,
                            command: Command::Help(Some("init".into())),
                        });
                    }
                    "--trusted-local" => trusted_local = true,
                    "--force" => force = true,
                    "--config" => {
                        config = Some(PathBuf::from(next_value(rest, &mut i, "--config")?))
                    }
                    "--format" => format = parse_format(&next_value(rest, &mut i, "--format")?)?,
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown option `{other}` for `aer init`"
                        )));
                    }
                }
                i += 1;
            }
            Ok(ParsedCli {
                config,
                format,
                command: Command::Init {
                    trusted_local,
                    force,
                },
            })
        }
        "config" => parse_config_subcommand(rest, config, format),
        "approve" => parse_approve(rest, config, format),
        "programs" => parse_programs(rest, config, format),
        "plan" => parse_plan(rest, config, format),
        "run" => parse_run(rest, config, format),
        other => Err(CliError::usage(format!("unknown command `{other}`"))),
    }
}

fn parse_common_only(
    rest: &[String],
    config: &mut Option<PathBuf>,
    format: &mut OutputFormat,
    cmd_name: &str,
) -> Result<(), CliError> {
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--config" => *config = Some(PathBuf::from(next_value(rest, &mut i, "--config")?)),
            "--format" => *format = parse_format(&next_value(rest, &mut i, "--format")?)?,
            other => {
                return Err(CliError::usage(format!(
                    "unexpected argument `{other}` for `aer {cmd_name}`"
                )));
            }
        }
        i += 1;
    }
    Ok(())
}

fn parse_config_subcommand(
    rest: &[String],
    mut config: Option<PathBuf>,
    mut format: OutputFormat,
) -> Result<ParsedCli, CliError> {
    if rest.is_empty() || matches!(rest[0].as_str(), "-h" | "--help") {
        return Ok(ParsedCli {
            config,
            format,
            command: Command::Help(Some("config".into())),
        });
    }
    match rest[0].as_str() {
        "path" => {
            parse_common_only(&rest[1..], &mut config, &mut format, "config path")?;
            Ok(ParsedCli {
                config,
                format,
                command: Command::ConfigPath,
            })
        }
        "show" => {
            parse_common_only(&rest[1..], &mut config, &mut format, "config show")?;
            Ok(ParsedCli {
                config,
                format,
                command: Command::ConfigShow,
            })
        }
        other => Err(CliError::usage(format!(
            "unknown `aer config` subcommand `{other}` (expected `path` or `show`)"
        ))),
    }
}

fn parse_approve(
    rest: &[String],
    mut config: Option<PathBuf>,
    mut format: OutputFormat,
) -> Result<ParsedCli, CliError> {
    let mut alias: Option<String> = None;
    let mut executable: Option<PathBuf> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut env_map = BTreeMap::new();
    let mut with_system_root = false;
    let mut replace = false;
    let mut i = 0;

    while i < rest.len() {
        match rest[i].as_str() {
            "-h" | "--help" => {
                return Ok(ParsedCli {
                    config,
                    format,
                    command: Command::Help(Some("approve".into())),
                });
            }
            "--exe" | "--executable" => {
                executable = Some(PathBuf::from(next_value(rest, &mut i, "--exe")?));
            }
            "--cwd" => {
                cwd = Some(PathBuf::from(next_value(rest, &mut i, "--cwd")?));
            }
            "--env" => {
                let raw = next_value(rest, &mut i, "--env")?;
                let (key, value) = parse_env_pair(&raw)?;
                if env_map.insert(key.clone(), value).is_some() {
                    return Err(CliError::usage(format!("duplicate `--env` key `{key}`")));
                }
            }
            "--with-system-root" => with_system_root = true,
            "--replace" => replace = true,
            "--config" => config = Some(PathBuf::from(next_value(rest, &mut i, "--config")?)),
            "--format" => format = parse_format(&next_value(rest, &mut i, "--format")?)?,
            arg if arg.starts_with('-') => {
                return Err(CliError::usage(format!(
                    "unknown option `{arg}` for `aer approve`"
                )));
            }
            positional => {
                if alias.is_some() {
                    return Err(CliError::usage(format!(
                        "unexpected positional argument `{positional}` for `aer approve`"
                    )));
                }
                alias = Some(positional.to_owned());
            }
        }
        i += 1;
    }

    if with_system_root {
        let sysroot = env::var("SystemRoot").map_err(|_| {
            CliError::usage(
                "`--with-system-root` requested, but `SystemRoot` is not set in host environment",
            )
        })?;
        env_map.entry("SystemRoot".to_owned()).or_insert(sysroot);
    }

    let alias = alias.ok_or_else(|| {
        CliError::usage("`aer approve` requires `<alias> --exe <path> --cwd <dir>`")
    })?;
    let executable =
        executable.ok_or_else(|| CliError::usage("`aer approve` requires `--exe <path>`"))?;
    let cwd = cwd.ok_or_else(|| CliError::usage("`aer approve` requires `--cwd <dir>`"))?;

    Ok(ParsedCli {
        config,
        format,
        command: Command::Approve {
            alias,
            executable,
            cwd,
            env: env_map,
            replace,
        },
    })
}

fn parse_programs(
    rest: &[String],
    mut config: Option<PathBuf>,
    mut format: OutputFormat,
) -> Result<ParsedCli, CliError> {
    if rest.is_empty() || matches!(rest[0].as_str(), "-h" | "--help") {
        return Ok(ParsedCli {
            config,
            format,
            command: Command::Help(Some("programs".into())),
        });
    }
    match rest[0].as_str() {
        "list" => {
            parse_common_only(&rest[1..], &mut config, &mut format, "programs list")?;
            Ok(ParsedCli {
                config,
                format,
                command: Command::ProgramsList,
            })
        }
        "remove" => {
            let mut alias: Option<String> = None;
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--config" => {
                        config = Some(PathBuf::from(next_value(rest, &mut i, "--config")?));
                    }
                    "--format" => format = parse_format(&next_value(rest, &mut i, "--format")?)?,
                    arg if arg.starts_with('-') => {
                        return Err(CliError::usage(format!(
                            "unknown option `{arg}` for `aer programs remove`"
                        )));
                    }
                    positional => {
                        if alias.is_some() {
                            return Err(CliError::usage("usage: aer programs remove <alias>"));
                        }
                        alias = Some(positional.to_owned());
                    }
                }
                i += 1;
            }
            let alias =
                alias.ok_or_else(|| CliError::usage("`aer programs remove` requires `<alias>`"))?;
            Ok(ParsedCli {
                config,
                format,
                command: Command::ProgramsRemove { alias },
            })
        }
        other => Err(CliError::usage(format!(
            "unknown `aer programs` subcommand `{other}` (expected `list` or `remove`)"
        ))),
    }
}

fn parse_plan(
    rest: &[String],
    mut config: Option<PathBuf>,
    mut format: OutputFormat,
) -> Result<ParsedCli, CliError> {
    let mut timeout_ms = None;
    let mut output_bytes = None;
    let mut isolation = None;
    let mut network = None;
    let mut i = 0;

    while i < rest.len() {
        match rest[i].as_str() {
            "-h" | "--help" => {
                return Ok(ParsedCli {
                    config,
                    format,
                    command: Command::Help(Some("plan".into())),
                });
            }
            "--" => {
                i += 1;
                break;
            }
            "--config" => config = Some(PathBuf::from(next_value(rest, &mut i, "--config")?)),
            "--format" => format = parse_format(&next_value(rest, &mut i, "--format")?)?,
            "--timeout" => {
                timeout_ms = Some(parse_duration_ms(&next_value(rest, &mut i, "--timeout")?)?);
            }
            "--max-output" => {
                output_bytes = Some(parse_byte_size(&next_value(rest, &mut i, "--max-output")?)?);
            }
            "--isolation" => {
                isolation = Some(parse_isolation(&next_value(rest, &mut i, "--isolation")?)?);
            }
            "--network" => {
                network = Some(parse_network(&next_value(rest, &mut i, "--network")?)?);
            }
            _ => break,
        }
        i += 1;
    }

    if i >= rest.len() {
        return Err(CliError::usage(
            "`aer plan` requires a program name: `aer plan [options] [--] <program> [args...]`",
        ));
    }
    let program = rest[i].clone();
    let args = rest[i + 1..].to_vec();
    Ok(ParsedCli {
        config,
        format,
        command: Command::Plan {
            program,
            args,
            timeout_ms,
            output_bytes,
            isolation,
            network,
        },
    })
}

fn parse_run(
    rest: &[String],
    mut config: Option<PathBuf>,
    mut format: OutputFormat,
) -> Result<ParsedCli, CliError> {
    let mut timeout_ms = None;
    let mut output_bytes = None;
    let mut isolation = None;
    let mut network = None;
    let mut saw_separator = false;
    let mut i = 0;

    while i < rest.len() {
        match rest[i].as_str() {
            "-h" | "--help" => {
                return Ok(ParsedCli {
                    config,
                    format,
                    command: Command::Help(Some("run".into())),
                });
            }
            "--" => {
                saw_separator = true;
                i += 1;
                break;
            }
            "--config" => config = Some(PathBuf::from(next_value(rest, &mut i, "--config")?)),
            "--format" => format = parse_format(&next_value(rest, &mut i, "--format")?)?,
            "--timeout" => {
                timeout_ms = Some(parse_duration_ms(&next_value(rest, &mut i, "--timeout")?)?);
            }
            "--max-output" => {
                output_bytes = Some(parse_byte_size(&next_value(rest, &mut i, "--max-output")?)?);
            }
            "--isolation" => {
                isolation = Some(parse_isolation(&next_value(rest, &mut i, "--isolation")?)?);
            }
            "--network" => {
                network = Some(parse_network(&next_value(rest, &mut i, "--network")?)?);
            }
            other => {
                return Err(CliError::usage(format!(
                    "unexpected token `{other}` before `--` in `aer run`"
                ))
                .with_hint(
                    "Separate AER options from the command with `--`, e.g.: `aer run -- <alias> [args...]`.",
                ));
            }
        }
        i += 1;
    }

    if !saw_separator || i >= rest.len() {
        return Err(
            CliError::usage("`aer run` requires `-- <program> [args...]`").with_hint(
                "Example: `aer run -- git status` or `aer run --timeout 60s -- cargo test`.",
            ),
        );
    }

    let program = rest[i].clone();
    let args = rest[i + 1..].to_vec();
    Ok(ParsedCli {
        config,
        format,
        command: Command::Run {
            program,
            args,
            timeout_ms,
            output_bytes,
            isolation,
            network,
        },
    })
}

fn next_value(slice: &[String], idx: &mut usize, flag: &str) -> Result<String, CliError> {
    if *idx + 1 >= slice.len() {
        return Err(CliError::usage(format!("option `{flag}` requires a value")));
    }
    *idx += 1;
    Ok(slice[*idx].clone())
}

fn parse_format(raw: &str) -> Result<OutputFormat, CliError> {
    match raw {
        "text" => Ok(OutputFormat::Text),
        "json" => Ok(OutputFormat::Json),
        other => Err(CliError::usage(format!(
            "unsupported `--format {other}` (expected `text` or `json`)"
        ))),
    }
}

fn parse_isolation(raw: &str) -> Result<Isolation, CliError> {
    match raw {
        "required" => Ok(Isolation::Required),
        "trusted-local" | "trusted_local" => Ok(Isolation::TrustedLocal),
        other => Err(CliError::usage(format!(
            "unsupported `--isolation {other}` (expected `required` or `trusted-local`)"
        ))),
    }
}

fn parse_network(raw: &str) -> Result<Network, CliError> {
    match raw {
        "deny" => Ok(Network::Deny),
        "inherit" => Ok(Network::Inherit),
        other => Err(CliError::usage(format!(
            "unsupported `--network {other}` (expected `deny` or `inherit`)"
        ))),
    }
}

/// Parse a timeout string such as `500ms`, `30s`, `2m`, or raw milliseconds.
pub fn parse_duration_ms(raw: &str) -> Result<u64, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::usage("`--timeout` must not be empty"));
    }
    let (digits, multiplier): (&str, u64) = if let Some(v) = trimmed.strip_suffix("ms") {
        (v, 1)
    } else if let Some(v) = trimmed.strip_suffix('s') {
        (v, 1_000)
    } else if let Some(v) = trimmed.strip_suffix('m') {
        (v, 60_000)
    } else {
        (trimmed, 1)
    };
    let value = digits.parse::<u64>().map_err(|_| {
        CliError::usage(format!(
            "invalid `--timeout` value `{raw}` (examples: 500ms, 30s, 2m, 1500)"
        ))
    })?;
    value.checked_mul(multiplier).ok_or_else(|| {
        CliError::usage(format!(
            "`--timeout` value `{raw}` overflows millisecond bounds"
        ))
    })
}

/// Parse an output byte limit such as `65536`, `64KiB`, `64K`, or `1MiB`.
pub fn parse_byte_size(raw: &str) -> Result<usize, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::usage("`--max-output` must not be empty"));
    }
    let (digits, multiplier): (&str, u64) = if let Some(v) = trimmed.strip_suffix("MiB") {
        (v, 1024 * 1024)
    } else if let Some(v) = trimmed.strip_suffix("MB") {
        (v, 1024 * 1024)
    } else if let Some(v) = trimmed.strip_suffix("KiB") {
        (v, 1024)
    } else if let Some(v) = trimmed.strip_suffix("KB") {
        (v, 1024)
    } else if let Some(v) = trimmed.strip_suffix('M') {
        (v, 1024 * 1024)
    } else if let Some(v) = trimmed.strip_suffix('K') {
        (v, 1024)
    } else if let Some(v) = trimmed.strip_suffix('B') {
        (v, 1)
    } else {
        (trimmed, 1)
    };
    let value = digits.parse::<u64>().map_err(|_| {
        CliError::usage(format!(
            "invalid `--max-output` value `{raw}` (examples: 65536, 64KiB, 1MiB)"
        ))
    })?;
    let bytes = value.checked_mul(multiplier).ok_or_else(|| {
        CliError::usage(format!(
            "`--max-output` value `{raw}` overflows byte bounds"
        ))
    })?;
    usize::try_from(bytes).map_err(|_| {
        CliError::usage(format!(
            "`--max-output` value `{raw}` exceeds platform usize"
        ))
    })
}

pub fn help_text(topic: Option<&str>) -> &'static str {
    match topic {
        Some("init") => {
            "Usage: aer init [--trusted-local] [--force] [--config <PATH>] [--format text|json]\n\n\
             Create a versioned per-user operator configuration.\n\
             By default, creates a default-deny config with zero execution authority.\n\
             Pass `--trusted-local` to explicitly authorize trusted-local execution\n\
             (not a security sandbox; you must still approve each executable with `aer approve`)."
        }
        Some("approve") => {
            "Usage: aer approve <alias> --exe <PATH> --cwd <DIR> [--env KEY=VALUE]... [--with-system-root] [--replace] [--config <PATH>] [--format text|json]\n\n\
             Approve a canonical native executable under an explicit alias, working directory,\n\
             and explicit environment. No PATH lookup or shell interpretation is performed."
        }
        Some("programs") => {
            "Usage:\n  aer programs list [--config <PATH>] [--format text|json]\n  aer programs remove <alias> [--config <PATH>] [--format text|json]\n\n\
             Inspect or remove operator-approved native executables."
        }
        Some("config") => {
            "Usage:\n  aer config path [--config <PATH>] [--format text|json]\n  aer config show [--config <PATH>] [--format text|json]\n\n\
             Display the resolved operator configuration path or redacted summary."
        }
        Some("plan") => {
            "Usage: aer plan [--timeout <DUR>] [--max-output <BYTES>] [--isolation required|trusted-local] [--network deny|inherit] [--config <PATH>] [--format text|json] [--] <program> [args...]\n\n\
             Validate a request and (when configured) evaluate admission and authorization\n\
             without launching any process."
        }
        Some("run") => {
            "Usage: aer run [--timeout <DUR>] [--max-output <BYTES>] [--isolation required|trusted-local] [--network deny|inherit] [--config <PATH>] [--format text|json] -- <program> [args...]\n\n\
             Execute an operator-approved native executable directly through the AER runtime.\n\
             Use `--` to separate AER options from literal program arguments.\n\n\
             Exit codes:\n\
               0        Exited with status 0 and confirmed cleanup\n\
               1..=255  Child nonzero exit status (256-aligned nonzero mapped to 1)\n\
               2        CLI usage, config, validation, admission, or authorization error\n\
               124      Timed out\n\
               125      Indeterminate outcome (unconfirmed cleanup / internal uncertainty)\n\
               127      Launch failure (known non-execution)\n\
               128+N    Terminated by Unix signal N\n\
               130      Cancelled (e.g. Ctrl+C)"
        }
        _ => {
            "AER — Agent Execution Runtime\n\n\
             Usage: aer [--config <PATH>] [--format text|json] <command> [options]\n\n\
             Commands:\n\
               doctor               Inspect platform, configuration, capabilities, and readiness\n\
               init                 Initialize per-user operator configuration\n\
               config path|show     Show resolved configuration path or redacted summary\n\
               approve              Approve a canonical native executable, cwd, and environment\n\
               programs list|remove List or remove approved programs\n\
               plan                 Validate and dry-run admission without launching a process\n\
               run                  Execute an approved program directly through the AER runtime\n\
               help [command]       Show detailed help for a command\n\n\
             Global options:\n\
               --config <PATH>      Explicit operator config file (overrides AER_CONFIG and OS default)\n\
               --format text|json   Human-readable text (default) or machine-readable JSON\n\
               -h, --help           Show help\n\
               -V, --version        Show version\n\n\
             Quick start:\n\
               aer init --trusted-local\n\
               aer approve git --exe <path-to-git> --cwd <workspace>\n\
               aer run -- git status"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn duration_and_size_parsers_handle_units_and_reject_invalid() {
        assert_eq!(parse_duration_ms("500ms").unwrap(), 500);
        assert_eq!(parse_duration_ms("30s").unwrap(), 30_000);
        assert_eq!(parse_duration_ms("2m").unwrap(), 120_000);
        assert_eq!(parse_duration_ms("1500").unwrap(), 1500);
        assert!(parse_duration_ms("").is_err());
        assert!(parse_duration_ms("10h").is_err());
        assert!(parse_duration_ms("-5s").is_err());

        assert_eq!(parse_byte_size("65536").unwrap(), 65_536);
        assert_eq!(parse_byte_size("64KiB").unwrap(), 65_536);
        assert_eq!(parse_byte_size("1MiB").unwrap(), 1_048_576);
        assert_eq!(parse_byte_size("512B").unwrap(), 512);
        assert!(parse_byte_size("").is_err());
        assert!(parse_byte_size("10TiB").is_err());
    }

    #[test]
    fn run_requires_double_dash_and_preserves_literal_workload_args() {
        assert!(parse_args(&vec_s(&["run", "git", "status"])).is_err());
        let parsed = parse_args(&vec_s(&[
            "run",
            "--timeout",
            "45s",
            "--format",
            "json",
            "--",
            "git",
            "",
            "--help",
            "; $HOME &",
            "日本語",
        ]))
        .unwrap();
        assert_eq!(parsed.format, OutputFormat::Json);
        assert_eq!(
            parsed.command,
            Command::Run {
                program: "git".into(),
                args: vec_s(&["", "--help", "; $HOME &", "日本語"]),
                timeout_ms: Some(45_000),
                output_bytes: None,
                isolation: None,
                network: None,
            }
        );
    }
}
