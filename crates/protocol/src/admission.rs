//! Pure admission decision. Backend capability declarations must be verified
//! by conformance tests before a real executor is trusted.

use crate::{Isolation, Network, ValidatedRequest};

/// All capabilities default to unsupported. Limits of zero mean unsupported.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BackendCapabilities {
    pub direct_exec: bool,
    pub process_tree_cleanup: bool,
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
    if !capabilities.process_tree_cleanup {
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
