//! Typed CLI errors with separate machine-readable categories and
//! human-oriented hints. Never includes raw secret values or env payloads.

use std::fmt;

use aer_protocol::{AdmissionError, ValidationError};
use aer_runtime::{AuthorizationError, Rejection};
use serde::Serialize;

/// Stable machine-readable error category for scripts and AI-client adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    Usage,
    ConfigMissing,
    ConfigExists,
    ConfigInvalid,
    ProgramNotFound,
    ProgramAlreadyApproved,
    InvalidRequest,
    AdmissionRejected,
    AuthorizationRejected,
    BackendUnavailable,
    BackendConfigInvalid,
    UnsupportedPlatform,
    IoError,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub category: ErrorCategory,
    pub message: String,
    pub hint: Option<String>,
}

impl CliError {
    pub fn new(category: ErrorCategory, message: impl Into<String>) -> Self {
        Self {
            category,
            message: message.into(),
            hint: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(ErrorCategory::Usage, message)
            .with_hint("Run `aer --help` to see supported commands and options.")
    }

    pub fn from_validation(err: ValidationError) -> Self {
        let hint = match err {
            ValidationError::EmptyProgram => "Provide a non-empty approved program alias.",
            ValidationError::ProgramTooLong
            | ValidationError::TooManyArguments
            | ValidationError::ArgumentTooLong
            | ValidationError::RequestTooLarge => {
                "Reduce argument count or payload size within AER contract bounds."
            }
            ValidationError::EmbeddedNul => "Remove NUL bytes from program and arguments.",
            ValidationError::InvalidTimeout => "Use a timeout between 1ms and 300000ms (5m).",
            ValidationError::InvalidOutputLimit => {
                "Use an output budget between 1B and 1048576B (1MiB)."
            }
        };
        Self::new(
            ErrorCategory::InvalidRequest,
            format!("invalid request ({err:?}): {err}"),
        )
        .with_hint(hint)
    }

    pub fn from_admission(err: AdmissionError) -> Self {
        let hint = match err {
            AdmissionError::TrustedLocalForbidden => {
                "Operator policy forbids trusted-local execution. Re-initialize with \
                 `aer init --trusted-local --force` or enable `allow_trusted_local = true` in config."
            }
            AdmissionError::NetworkInheritForbidden => {
                "Operator policy forbids inherited network access. Enable \
                 `allow_network_inherit = true` in config or pass `--network deny` on an isolating backend."
            }
            AdmissionError::ProcessTreeCleanupUnsupported => {
                if cfg!(unix) {
                    "Unix cooperative process groups require explicit operator opt-in: set \
                     `allow_cooperative_process_group = true` and `allow_trusted_local = true` in config."
                } else {
                    "The active backend does not support the requested process-tree cleanup requirement."
                }
            }
            AdmissionError::FilesystemIsolationUnsupported => {
                "The native trusted-local backend does not enforce filesystem isolation. \
                 Pass `--isolation trusted-local` (with operator approval) or wait for a sandbox backend."
            }
            AdmissionError::NetworkDenyUnsupported => {
                "The native trusted-local backend cannot deny network access. \
                 Pass `--network inherit` (with operator approval) or wait for a sandbox backend."
            }
            AdmissionError::DirectExecUnsupported => {
                "No direct-execution native backend is available on this platform."
            }
            AdmissionError::TimeoutUnsupported => "Request a smaller `--timeout` value.",
            AdmissionError::OutputLimitUnsupported => "Request a smaller `--max-output` value.",
        };
        Self::new(
            ErrorCategory::AdmissionRejected,
            format!("request not admitted ({err:?}): {err}"),
        )
        .with_hint(hint)
    }

    pub fn from_authorization(err: AuthorizationError) -> Self {
        let (category, hint) = match err {
            AuthorizationError::ProgramNotAllowed => (
                ErrorCategory::AuthorizationRejected,
                "Approve this alias explicitly with `aer approve <alias> --exe <path> --cwd <dir>` \
                 or inspect approved aliases with `aer programs list`.",
            ),
            AuthorizationError::ArgumentsUnsupported => (
                ErrorCategory::AuthorizationRejected,
                "Arguments exceed the platform command-line limit (32,767 UTF-16 units on Windows).",
            ),
            AuthorizationError::BackendUnavailable => (
                ErrorCategory::BackendUnavailable,
                "Backend instance was quarantined after an unconfirmed cleanup.",
            ),
        };
        Self::new(category, format!("authorization rejected ({err:?}): {err}")).with_hint(hint)
    }

    pub fn from_rejection(rejection: Rejection) -> Self {
        match rejection {
            Rejection::InvalidRequest(err) => Self::from_validation(err),
            Rejection::Admission(err) => Self::from_admission(err),
            Rejection::Authorization(err) => Self::from_authorization(err),
            Rejection::OperationIdExhausted => Self::new(
                ErrorCategory::BackendUnavailable,
                "runtime operation ID sequence exhausted",
            ),
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "error [{}]: {}",
            category_name(self.category),
            self.message
        )?;
        if let Some(hint) = &self.hint {
            write!(f, "\nhint: {hint}")?;
        }
        Ok(())
    }
}

impl std::error::Error for CliError {}

pub fn category_name(category: ErrorCategory) -> &'static str {
    match category {
        ErrorCategory::Usage => "usage",
        ErrorCategory::ConfigMissing => "config_missing",
        ErrorCategory::ConfigExists => "config_exists",
        ErrorCategory::ConfigInvalid => "config_invalid",
        ErrorCategory::ProgramNotFound => "program_not_found",
        ErrorCategory::ProgramAlreadyApproved => "program_already_approved",
        ErrorCategory::InvalidRequest => "invalid_request",
        ErrorCategory::AdmissionRejected => "admission_rejected",
        ErrorCategory::AuthorizationRejected => "authorization_rejected",
        ErrorCategory::BackendUnavailable => "backend_unavailable",
        ErrorCategory::BackendConfigInvalid => "backend_config_invalid",
        ErrorCategory::UnsupportedPlatform => "unsupported_platform",
        ErrorCategory::IoError => "io_error",
    }
}
