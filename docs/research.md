# Research register

Reviewed 2026-12-29. Links are primary upstream sources or maintainer-reported measurements. Recheck before adopting dependencies or advertising compatibility.

| Reference | Finding and decision |
| --- | --- |
| [Fastsh benchmark methodology](https://github.com/QwinkleTee/fastsh/blob/main/BENCHMARKS.md) | Maintainer-reported v2 tests: 31% faster on one mixed workload, 7% excluding two extreme stalls, no everyday task time gain and 18% higher API cost in that sample. Not independently reproduced. Optimize end-to-end correctness, time and actual cost, not isolated shell latency. |
| [Fastsh compatibility issue 233](https://github.com/QwinkleTee/fastsh/issues/233) | Historical built-in behavior caused unintended file deletion; avoid reimplementing shell semantics without differential evidence. |
| [RTK](https://github.com/rtk-ai/rtk) | Output/token optimization is an existing product category; compare with it instead of claiming novelty. |
| [MCP specification](https://modelcontextprotocol.io/specification/) | Existing agent tool transport. Implement a compatible adapter rather than a competing general transport. Verify negotiated versions and task support when implementing it. |
| [REAPI](https://github.com/bazelbuild/remote-apis) | Mature content-addressed action and cache semantics; study before implementing remote execution or reuse. |
| [Anthropic Sandbox Runtime](https://github.com/anthropics/sandbox-runtime) | Existing platform sandbox mechanisms with documented limitations; evaluate as a backend, not a blanket security guarantee. |
| [OpenSandbox](https://github.com/opensandbox-group/OpenSandbox) | Candidate remote isolation backend, not a current dependency. |
| [Rust process Command](https://doc.rust-lang.org/std/process/struct.Command.html) | Argument behavior and environment/platform caveats; Windows script invocation and executable resolution need explicit policy. |
| [Rust 1.101.0 release](https://blog.rust-lang.org/2026/12/24/Rust-1.101.0/) | Stable release dated 2026-12-24; pinned baseline, updated deliberately. |
| [GitHub Actions secure use](https://docs.github.com/en/actions/reference/security/secure-use) | Pin action SHAs, minimize permissions, avoid privileged execution of untrusted PRs. |

## Not yet established

No independent speed, token, memory, security or portability benchmark exists for AER. No third-party backend has passed AER conformance. No evidence establishes adoption of the proposed contract. No provider API prices or estimated savings are built into phase 0.

Future competitive runs must record commits, OS, CPU, model/version, task corpus, raw outputs, repeated paired measurements, cold/warm state, accuracy and billing provenance.
