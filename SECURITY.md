# Security and threat model

The phase 1a candidate adds in-process orchestration and bounded raw-output retention for trusted backend implementations. No production subprocess backend, isolation, network service, credential management or remote access is implemented. Test-only fixture subprocesses are not a sandbox or production backend. Backend reports and capability declarations are not independent evidence of actual enforcement. Retained output may contain secrets; do not log it by default.

## Threats for subsequent phases

Treat agent requests, repositories, terminal output, web content and remote peers as untrusted. Anticipate malicious programs, shell/argument injection, environment poisoning, symlink/junction races, path aliasing, inherited handles, orphan processes, resource exhaustion, cancellation races, cache poisoning, artifact disclosure and ambiguous operation replay.

The trusted operator controls authorization and backend configuration. A request cannot widen its own permissions. No capability declaration substitutes for a negative enforcement test. A backend that cannot enforce required restrictions must refuse before launch. Working directory checks and process-tree cleanup alone are not filesystem or network isolation.

Never claim a complete sandbox for a trusted-local backend. Do not expose trusted-local execution over a network or to untrusted callers. Do not store secrets or raw command text in default telemetry. Future artifact storage must document retention, access and deletion.

## Supply chain and reporting

Use locked builds, review dependency updates and pin GitHub Actions to reviewed full commit SHAs. Phase 0 has no third-party Rust dependencies. Review native unsafe code separately if introduced.

Report suspected vulnerabilities privately to the repository maintainer, preferably through GitHub's private vulnerability reporting if enabled. Do not post exploit details publicly. No security response SLA or supported production version is promised during phase 0.
