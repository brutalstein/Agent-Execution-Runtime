# Phase 1c: cooperative Unix supervisor candidate

Linux and macOS native, trusted-local only. Unlike Windows Job Objects, a Unix process group is not a strong process-tree containment primitive. Descendants can leave the group or create sessions. This backend declares cooperative_process_group, not process_tree_cleanup, and admission requires a separate operator grant plus TrustedLocal. It cannot enforce filesystem isolation or network denial.

The operator approves one canonical absolute native ELF/Mach-O executable, cwd and explicit environment; these paths and executable contents must remain trusted. Header recognition is not full executable integrity validation. The post-fork pre-exec closure uses async-signal-safe setsid and execve with preallocated, immutable NUL-terminated arrays. No execvp ENOEXEC shell fallback. A kernel-recognized interpreter or a file replaced by the trusted operator is outside the native-image trust guarantee. No agent-chosen executable or env.

The child is session/group leader. Nonblocking stdout/stderr readers retain bounded chunks under one shared byte budget, including after truncation. Root exit is observed with waitid(WNOWAIT) before reaping so the PID is reserved while signaling the group. No group signal is sent after reaping. An embedding application must exclusively own waits for this child; global SIGCHLD auto-reaping or competing waiters is unsupported. A final signal-zero check must observe ESRCH before confirming cooperative cleanup. Zombie groups or reused IDs may cause conservative Indeterminate; never kill a recycled ID. Native exit code and Unix signal termination are distinct. Root exit observed before cancellation wins the observation race, not an asserted exact exit timestamp.

When cleanup is unconfirmed, the instance is quarantined and rejects later calls. A best-effort dedicated reaper waits for an unresolved owned root after bounded cleanup; exceptional kernel stalls or failed thread creation are not represented as confirmed cleanup. Host failures can exceed wall-clock limits inside OS calls. No process-global signal changes, no hard real-time bound, no cgroup, CPU or memory quota, no sandbox.

## Evidence gates

Run locked all-feature tests on native Linux and macOS, preserving Windows matrix results. Fixtures test exact raw argv, stdout/stderr, nonzero and signal exits, explicit environment/cwd/EOF, flood capture, timeout, cancellation, nonexecuted malformed images, and policy rejection. A descendant heartbeat independently confirms that an ordinary group member stops producing side effects; hosts with slow zombie reaping may return explicit uncertainty rather than false success. Stronger independent group membership evidence, escaped descendant containment, per-call fault injection, quotas, and repeated fd-leak tests are later gates. Do not claim strong Unix cleanup or production security from this candidate.

## Primary references

- https://docs.rs/libc/0.2.192/libc/
- https://doc.rust-lang.org/std/os/unix/process/trait.CommandExt.html#tymethod.pre_exec
- https://pubs.opengroup.org/onlinepubs/9799919799/functions/exec.html
- https://man7.org/linux/man-pages/man2/waitid.2.html
- https://man7.org/linux/man-pages/man2/setsid.2.html
- https://man7.org/linux/man-pages/man2/kill.2.html

## Darwin cleanup regression

PR #5's first full macOS run failed five ordinary-exit tests with
CleanupUnconfirmed, while Linux and both Windows architectures passed.
XNU's killpg1 may return EPERM when a group exists but all members are
exiting or unreaped. Do not treat EPERM as a general success or absent
group. On macOS only, after observing the owned root exit with WNOWAIT,
allow the cleanup checks to proceed. Reap the root and independently
require ESRCH from the final group probe; a live or inaccessible group
still cannot be confirmed. No signal is sent after root reaping.

Regression tests exercise the native unreaped group and actual exit
status, reject ordinary permission denial in the pure classifier, and
repeat 32 normal short executions on one backend without quarantine.
The original five tests remain strict and unchanged.

- Failure: https://github.com/brutalstein/Agent-Execution-Runtime/actions/runs/52453291935
- XNU: https://github.com/apple-oss-distributions/xnu/blob/xnu-12377.121.6/bsd/kern/kern_sig.c#L1703-L1719

## Unix hardening candidate

A separate single-test process snapshots its open descriptor set using
/proc/self/fd (Linux) or /dev/fd (macOS), excludes the enumerator's own
closed descriptor, verifies a positive control with an opened file,
then checks inventory equality after 32 nonzero exits, 32 known spawn
failures and four timeouts with proof of launch. This measures parent
descriptor leakage for these cases, not all native failure paths.

A concurrent test starts two independently configured runtimes, confirms
both fixture processes have begun, cancels one, and checks that the
other remains active until separately released and returns its exact
output. A native unit regression refuses group signals without owned
child-wait evidence.

These checks are not a sandbox. In particular, the current Unix
pre-exec path does not close arbitrary non-CLOEXEC descriptors inherited
from the embedding host. The trusted embedding host must ensure that
unrelated handles are close-on-exec. Before an untrusted or remote API
is exposed, implement and verify a fail-closed descriptor inheritance
boundary (e.g. Linux close_range(CLOSE_RANGE_CLOEXEC), or a verified
Darwin spawn file-actions/CLOEXEC-default strategy). Do not assume
process groups, environment clearing, or this parent leak test enforce
that boundary. CPU, memory and disk quotas, strong descendant
containment and comprehensive native fault injection remain deferred.
