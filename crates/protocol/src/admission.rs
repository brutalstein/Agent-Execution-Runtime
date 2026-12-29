//! Pure admission decision. Backend capability declarations must be verified
//! by conformance tests before a real executor is trusted.

use std::fmt;

use crate::{Isolation, Network, ValidatedRequest};

/// All capabilities default to unsupported. Limits of zero mean unsupported.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BackendCapabilities {
    pub direct_exec: bool,
    /// OS-managed member containment, not a security sandbox.
    pub process_tree_cleanup: bool,
    /// Cooperative process-group membership; descendants may leave it.
    pub cooperative_process_group: bool,
    pub filesystem_isolation: bool,
    pub network_deny: bool,
    pub max_timeout_ms: u64,
    pub max_output_bytes: usize,
}

/// Supplied by the trusted operator, never by an untrusted agent request.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OperatorPolicy {
    pub allow_trusted_local: bool,
    pub allow_network_inherit: bool,
    /// Explicit trusted-local acceptance of weaker process-group cleanup.
    pub allow_cooperative_process_group: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionError {
    TrustedLocalForbidden,
    NetworkInheritForbidden,
    DirectExecUnsupported,
    ProcessTreeCleanupUnsupported,
    FilesystemIsolationUnsupported,
    NetworkDenyUnsupported,
    TimeoutUnsupported,
    OutputLimitUnsupported,
}

impl fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::TrustedLocalForbidden => "operator policy forbids trusted-local execution",
            Self::NetworkInheritForbidden => "operator policy forbids inherited network access",
            Self::DirectExecUnsupported => "backend does not support direct execution",
            Self::ProcessTreeCleanupUnsupported => {
                "backend lacks required process-tree or authorized cooperative group cleanup"
            }
            Self::FilesystemIsolationUnsupported => {
                "backend does not support required filesystem isolation"
            }
            Self::NetworkDenyUnsupported => "backend does not support required network denial",
            Self::TimeoutUnsupported => "requested timeout exceeds backend capability",
            Self::OutputLimitUnsupported => "requested output budget exceeds backend capability",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for AdmissionError {}

/// Does not launch a process. Successful admission is not a sandbox proof.
pub fn admit(
    request: &ValidatedRequest,
    capabilities: BackendCapabilities,
    policy: OperatorPolicy,
) -> Result<(), AdmissionError> {
    let requirements = request.requirements();
    let limits = request.limits();

    if requirements.isolation == Isolation::TrustedLocal && !policy.allow_trusted_local {
        return Err(AdmissionError::TrustedLocalForbidden);
    }
    if requirements.network == Network::Inherit && !policy.allow_network_inherit {
        return Err(AdmissionError::NetworkInheritForbidden);
    }
    if !capabilities.direct_exec {
        return Err(AdmissionError::DirectExecUnsupported);
    }
    let group_allowed = capabilities.cooperative_process_group
        && policy.allow_cooperative_process_group
        && requirements.isolation == Isolation::TrustedLocal;
    if !(capabilities.process_tree_cleanup || group_allowed) {
        return Err(AdmissionError::ProcessTreeCleanupUnsupported);
    }
    if requirements.isolation == Isolation::Required && !capabilities.filesystem_isolation {
        return Err(AdmissionError::FilesystemIsolationUnsupported);
    }
    if requirements.network == Network::Deny && !capabilities.network_deny {
        return Err(AdmissionError::NetworkDenyUnsupported);
    }
    if limits.timeout_ms > capabilities.max_timeout_ms {
        return Err(AdmissionError::TimeoutUnsupported);
    }
    if limits.output_bytes > capabilities.max_output_bytes {
        return Err(AdmissionError::OutputLimitUnsupported);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Limits, Request, Requirements};

    fn request(requirements: Requirements) -> ValidatedRequest {
        Request {
            program: "example".into(),
            args: vec![],
            requirements,
            limits: Limits::default(),
        }
        .validate()
        .unwrap()
    }

    fn full() -> BackendCapabilities {
        BackendCapabilities {
            direct_exec: true,
            process_tree_cleanup: true,
            cooperative_process_group: false,
            filesystem_isolation: true,
            network_deny: true,
            max_timeout_ms: 30_000,
            max_output_bytes: 65_536,
        }
    }

    #[test]
    fn defaults_never_admit_a_nonexistent_backend() {
        let r = request(Requirements::default());
        assert_eq!(
            admit(
                &r,
                BackendCapabilities::default(),
                OperatorPolicy::default()
            ),
            Err(AdmissionError::DirectExecUnsupported)
        );
    }

    #[test]
    fn exact_capability_limits_are_accepted() {
        let r = request(Requirements::default());
        assert_eq!(admit(&r, full(), OperatorPolicy::default()), Ok(()));
    }

    #[test]
    fn every_missing_capability_fails_closed() {
        let r = request(Requirements::default());
        let cases = [
            (
                BackendCapabilities {
                    direct_exec: false,
                    ..full()
                },
                AdmissionError::DirectExecUnsupported,
            ),
            (
                BackendCapabilities {
                    process_tree_cleanup: false,
                    ..full()
                },
                AdmissionError::ProcessTreeCleanupUnsupported,
            ),
            (
                BackendCapabilities {
                    filesystem_isolation: false,
                    ..full()
                },
                AdmissionError::FilesystemIsolationUnsupported,
            ),
            (
                BackendCapabilities {
                    network_deny: false,
                    ..full()
                },
                AdmissionError::NetworkDenyUnsupported,
            ),
            (
                BackendCapabilities {
                    max_timeout_ms: 29_999,
                    ..full()
                },
                AdmissionError::TimeoutUnsupported,
            ),
            (
                BackendCapabilities {
                    max_output_bytes: 65_535,
                    ..full()
                },
                AdmissionError::OutputLimitUnsupported,
            ),
        ];
        for (caps, error) in cases {
            assert_eq!(admit(&r, caps, OperatorPolicy::default()), Err(error));
        }
    }

    #[test]
    fn cooperative_groups_require_explicit_trusted_local_grant() {
        let caps = BackendCapabilities {
            process_tree_cleanup: false,
            cooperative_process_group: true,
            ..full()
        };
        let r = request(Requirements {
            isolation: Isolation::TrustedLocal,
            network: Network::Inherit,
        });
        let policy = OperatorPolicy {
            allow_trusted_local: true,
            allow_network_inherit: true,
            allow_cooperative_process_group: false,
        };
        assert_eq!(
            admit(&r, caps, policy),
            Err(AdmissionError::ProcessTreeCleanupUnsupported)
        );
        let policy = OperatorPolicy {
            allow_cooperative_process_group: true,
            ..policy
        };
        assert_eq!(admit(&r, caps, policy), Ok(()));
        assert_eq!(
            admit(&request(Requirements::default()), caps, policy),
            Err(AdmissionError::ProcessTreeCleanupUnsupported)
        );
    }

    #[test]
    fn request_cannot_grant_itself_trusted_local_access() {
        let r = request(Requirements {
            isolation: Isolation::TrustedLocal,
            network: Network::Deny,
        });
        assert_eq!(
            admit(&r, full(), OperatorPolicy::default()),
            Err(AdmissionError::TrustedLocalForbidden)
        );
    }

    #[test]
    fn request_cannot_grant_itself_network_access() {
        let r = request(Requirements {
            isolation: Isolation::Required,
            network: Network::Inherit,
        });
        assert_eq!(
            admit(&r, full(), OperatorPolicy::default()),
            Err(AdmissionError::NetworkInheritForbidden)
        );
    }

    #[test]
    fn explicit_operator_grants_are_independent() {
        let r = request(Requirements {
            isolation: Isolation::TrustedLocal,
            network: Network::Inherit,
        });
        let caps = BackendCapabilities {
            filesystem_isolation: false,
            network_deny: false,
            ..full()
        };
        let policy = OperatorPolicy {
            allow_trusted_local: true,
            allow_network_inherit: false,
            allow_cooperative_process_group: false,
        };
        assert_eq!(
            admit(&r, caps, policy),
            Err(AdmissionError::NetworkInheritForbidden)
        );
        assert_eq!(
            admit(
                &r,
                caps,
                OperatorPolicy {
                    allow_network_inherit: true,
                    ..policy
                }
            ),
            Ok(())
        );
    }
}
