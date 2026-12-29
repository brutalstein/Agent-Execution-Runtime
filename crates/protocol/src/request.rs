//! Bounded, direct-program request validation. No shell interpretation.

use std::fmt;

pub const MAX_PROGRAM_BYTES: usize = 4096;
pub const MAX_ARGUMENTS: usize = 256;
pub const MAX_ARGUMENT_BYTES: usize = 8192;
pub const MAX_REQUEST_BYTES: usize = 65536;
pub const MAX_TIMEOUT_MS: u64 = 300_000;
pub const MAX_OUTPUT_BYTES: usize = 1_048_576;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    Required,
    TrustedLocal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    Deny,
    Inherit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Requirements {
    pub isolation: Isolation,
    pub network: Network,
}

impl Default for Requirements {
    fn default() -> Self {
        Self {
            isolation: Isolation::Required,
            network: Network::Deny,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub timeout_ms: u64,
    /// Aggregate captured stdout and stderr bytes, not a per-stream limit.
    pub output_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout_ms: 30_000,
            output_bytes: 65_536,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub program: String,
    pub args: Vec<String>,
    pub requirements: Requirements,
    pub limits: Limits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationError {
    EmptyProgram,
    ProgramTooLong,
    EmbeddedNul,
    TooManyArguments,
    ArgumentTooLong,
    RequestTooLarge,
    InvalidTimeout,
    InvalidOutputLimit,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::EmptyProgram => "program identifier must not be empty or whitespace-only",
            Self::ProgramTooLong => "program identifier exceeds maximum UTF-8 byte length",
            Self::EmbeddedNul => "program or argument contains an embedded NUL byte",
            Self::TooManyArguments => "argument count exceeds maximum bound",
            Self::ArgumentTooLong => "argument exceeds maximum UTF-8 byte length",
            Self::RequestTooLarge => "aggregate request payload exceeds maximum bound",
            Self::InvalidTimeout => "timeout must be within 1..=MAX_TIMEOUT_MS",
            Self::InvalidOutputLimit => "output budget must be within 1..=MAX_OUTPUT_BYTES",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for ValidationError {}

/// A structurally valid request is not necessarily authorized or executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedRequest(Request);

impl Request {
    pub fn validate(self) -> Result<ValidatedRequest, ValidationError> {
        if self.program.trim().is_empty() {
            return Err(ValidationError::EmptyProgram);
        }
        if self.program.len() > MAX_PROGRAM_BYTES {
            return Err(ValidationError::ProgramTooLong);
        }
        if self.program.contains('\0') {
            return Err(ValidationError::EmbeddedNul);
        }
        if self.args.len() > MAX_ARGUMENTS {
            return Err(ValidationError::TooManyArguments);
        }

        let mut bytes = self.program.len();
        for arg in &self.args {
            if arg.len() > MAX_ARGUMENT_BYTES {
                return Err(ValidationError::ArgumentTooLong);
            }
            if arg.contains('\0') {
                return Err(ValidationError::EmbeddedNul);
            }
            bytes = bytes
                .checked_add(arg.len())
                .ok_or(ValidationError::RequestTooLarge)?;
            if bytes > MAX_REQUEST_BYTES {
                return Err(ValidationError::RequestTooLarge);
            }
        }
        if !(1..=MAX_TIMEOUT_MS).contains(&self.limits.timeout_ms) {
            return Err(ValidationError::InvalidTimeout);
        }
        if !(1..=MAX_OUTPUT_BYTES).contains(&self.limits.output_bytes) {
            return Err(ValidationError::InvalidOutputLimit);
        }
        Ok(ValidatedRequest(self))
    }
}

impl ValidatedRequest {
    pub fn program(&self) -> &str {
        &self.0.program
    }

    pub fn args(&self) -> &[String] {
        &self.0.args
    }

    pub fn requirements(&self) -> Requirements {
        self.0.requirements
    }

    pub fn limits(&self) -> Limits {
        self.0.limits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            program: "example".into(),
            args: vec!["".into(), "a b".into(), "; $HOME &".into(), "日本語".into()],
            requirements: Requirements::default(),
            limits: Limits::default(),
        }
    }

    #[test]
    fn direct_arguments_remain_literal() {
        let input = request();
        let expected = input.clone();
        let validated = input.validate().unwrap();
        assert_eq!(validated.program(), expected.program);
        assert_eq!(validated.args(), expected.args);
        assert_eq!(validated.requirements(), expected.requirements);
        assert_eq!(validated.limits(), expected.limits);
    }

    #[test]
    fn empty_and_whitespace_programs_rejected() {
        for program in ["", " ", "\t\n"] {
            let mut r = request();
            r.program = program.into();
            assert_eq!(r.validate(), Err(ValidationError::EmptyProgram));
        }
    }

    #[test]
    fn nul_rejected_in_program_or_argument() {
        let mut r = request();
        r.program = "a\0b".into();
        assert_eq!(r.validate(), Err(ValidationError::EmbeddedNul));
        let mut r = request();
        r.args.push("a\0b".into());
        assert_eq!(r.validate(), Err(ValidationError::EmbeddedNul));
    }

    #[test]
    fn program_byte_limit_is_inclusive() {
        let mut r = request();
        r.program = "x".repeat(MAX_PROGRAM_BYTES);
        assert!(r.clone().validate().is_ok());
        r.program.push('x');
        assert_eq!(r.validate(), Err(ValidationError::ProgramTooLong));
    }

    #[test]
    fn argument_count_limit_is_inclusive() {
        let mut r = request();
        r.args = vec![String::new(); MAX_ARGUMENTS];
        assert!(r.clone().validate().is_ok());
        r.args.push(String::new());
        assert_eq!(r.validate(), Err(ValidationError::TooManyArguments));
    }

    #[test]
    fn argument_limit_counts_utf8_bytes() {
        let mut r = request();
        r.args = vec!["é".repeat(MAX_ARGUMENT_BYTES / 2)];
        assert!(r.clone().validate().is_ok());
        r.args[0].push('x');
        assert_eq!(r.validate(), Err(ValidationError::ArgumentTooLong));
    }

    #[test]
    fn aggregate_limit_is_inclusive() {
        let mut r = request();
        r.program = "x".into();
        r.args = vec!["x".repeat(MAX_ARGUMENT_BYTES); 7];
        r.args.push("x".repeat(MAX_ARGUMENT_BYTES - 1));
        assert!(r.clone().validate().is_ok());
        r.args.push("x".into());
        assert_eq!(r.validate(), Err(ValidationError::RequestTooLarge));
    }

    #[test]
    fn timeout_boundaries() {
        for value in [1, MAX_TIMEOUT_MS] {
            let mut r = request();
            r.limits.timeout_ms = value;
            assert!(r.validate().is_ok());
        }
        for value in [0, MAX_TIMEOUT_MS + 1, u64::MAX] {
            let mut r = request();
            r.limits.timeout_ms = value;
            assert_eq!(r.validate(), Err(ValidationError::InvalidTimeout));
        }
    }

    #[test]
    fn output_boundaries() {
        for value in [1, MAX_OUTPUT_BYTES] {
            let mut r = request();
            r.limits.output_bytes = value;
            assert!(r.validate().is_ok());
        }
        for value in [0, MAX_OUTPUT_BYTES + 1, usize::MAX] {
            let mut r = request();
            r.limits.output_bytes = value;
            assert_eq!(r.validate(), Err(ValidationError::InvalidOutputLimit));
        }
    }

    #[test]
    fn defaults_require_isolation_and_no_network() {
        assert_eq!(
            Requirements::default(),
            Requirements {
                isolation: Isolation::Required,
                network: Network::Deny,
            }
        );
    }
}
