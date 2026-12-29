# Phase 1c: cooperative Unix supervisor candidate

Linux and macOS native, trusted-local only. Unlike Windows Job Objects, a Unix process group is not a strong process-tree containment primitive. Descendants can leave the group or create sessions. This backend declares cooperative_process_group, not process_tree_cleanup, and admission requires a separate operator grant plus TrustedLocal. It cannot enforce filesystem isolation or network denial.

The operator approves one canonical absolute native ELF/Mach-O executable, cwd and explicit environment; these paths and executable contents must remain trusted. Header recognition is not full executable integrity validation. Linux uses a post-fork pre-exec closure with async-signal-safe setsid and execve and preallocated NUL-terminated arrays. The Darwin candidate uses absolute-path posix_spawn, explicit file actions and native session/descriptor flags. No execvp or posix_spawnp shell fallback. A kernel-recognized interpreter or a file replaced by the trusted operator is outside the native-image trust guarantee. No agent-chosen executable or env.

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

These checks are not a sandbox. See the separate Linux and Darwin
descriptor boundaries below; both need native evidence. CPU, memory and disk quotas, strong descendant
containment and comprehensive native fault injection remain deferred.

## Phase 2a: Linux descriptor boundary candidate

Before execve, the forked Linux child invokes close_range with
CLOSE_RANGE_CLOEXEC for descriptors 3 through UINT_MAX. This operates
on the child's descriptor table without changing the parent's flags.
Marking rather than immediately closing preserves the spawn-error pipe
until exec, so pre-exec and exec failures remain observable. A failed
syscall refuses execution; no enumeration-based fallback or lowered
RLIMIT_NOFILE assumption. Linux 5.11+ and a kernel/security policy that
permits this syscall are required. As with other pre-exec invariants,
the embedding host must not install asynchronous handlers that open
new inheritable descriptors in the child between the boundary and exec.

A dedicated Linux integration process duplicates a synthetic file and
socket without CLOEXEC at high descriptor numbers. It proves that a
plain host launch exposes both, then runs the same fixture eight times
through AER and requires both to be absent on every run, with unchanged
parent flags and exact output. A private injected ENOSYS verifies the
spawn-error path. This boundary is not filesystem isolation, IPC
isolation, credential isolation or a security sandbox. It does not
claim that child programs cannot open new descriptors after exec.

## Phase 2b: Darwin descriptor boundary candidate

Darwin uses direct posix_spawn with POSIX_SPAWN_SETSID (0x0400 from
Apple's public sys/spawn.h), POSIX_SPAWN_CLOEXEC_DEFAULT and a SIGPIPE
default reset. The flags are checked on the initialized attribute
object. The launch uses an explicit child-only cwd action
(posix_spawn_file_actions_addchdir_np), /dev/null stdin, two owned
CLOEXEC pipes mapped to stdout/stderr, and explicit closure of the
temporary writer sources. No process-global cwd or environment
mutation and no fallback launch. A missing parent standard descriptor
or non-CLOEXEC pipe causes launch refusal. Parent-side temporary pipes
use Rust's standard pipe API; unrelated host code must not perform
unsafe concurrent descriptor mutation or indiscriminate inheriting
spawns. Other signal masks and ignored dispositions remain host-controlled.

The Darwin child wrapper preserves exclusive wait ownership via
waitpid; the common WNOWAIT-before-signal and post-reap absence
checks remain unchanged. No fallible setup is performed after a
successful spawn before handing the child to the common supervisor.
Tested deployment target is macOS 15 ARM64 CI; older macOS and Intel
hosts are not claimed. The _np cwd API is available since macOS 10.15
and is used to retain compatibility with macOS 15 rather than
requiring the macOS 26 standard addchdir symbol.

## Phase 2d: multi-program allowlists, supervisor hardening and Linux cgroup integration

Operators may approve multiple distinct program aliases via `approve`,
each with its own canonical native executable, canonical working
directory and explicit environment; duplicate aliases are rejected.
The supervisor retries `waitid` on `EINTR` (including inside
`signal_group`) and waits on open pipe descriptors using `libc::poll`
bounded by `POLL.min(control.remaining())` so output and EOF wake up
promptly without weakening cancellation or deadline checks.

On Linux, operators may additionally attach an exclusively delegated
cgroup v2 parent and `ResourceLimits` via `with_resource_group`. Each
launch creates a fresh delegated leaf, rechecks cancellation/deadline
after preparation and immediately before fork/exec (disposing of unused
cgroups or quarantining if disposal fails), attaches the forked child
pre-exec via async-signal-safe `cgroup.procs` write before
`close_range` and `execve`, triggers `cgroup.kill` alongside group
signaling during cleanup, reads cgroup counters before removal, verifies
`populated=0`, and requires successful nonrecursive group removal before
returning `Cleanup::Confirmed`. Pipe nonblocking setup failures after
spawn execute bounded `exceptional_cleanup` and quarantine; `reap`
errors do not skip cgroup removal while still failing closed. Darwin
likewise rechecks cancellation/deadline immediately before `posix_spawn`
and retries `waitpid` on `EINTR`. Capability declarations remain
unchanged (`cooperative_process_group`, no sandbox claim) because a
same-UID workload with access to cgroup control files remains outside
the trust model. See docs/linux-resources.md.

Run the same real file/socket inheritance positive and negative
controls on Linux and macOS. The control forces ordinary fork/exec,
then AER must suppress the descriptors eight times with unchanged
parent flags. Additional native regressions verify actual PID/session/
group identity, removed cwd failure and runtime reuse; prior malformed
image, binary output, deadline, cancellation, FD inventory and Darwin
zombie-group tests remain required. No complete sandbox claim.

Darwin primary references:
- https://github.com/apple/darwin-xnu/blob/main/bsd/sys/spawn.h
- https://chromium.googlesource.com/chromium/src/+/main/chrome/updater/mac/launcher_main.c
- https://docs.rs/libc/0.2.192/x86_64-apple-darwin/libc/
- https://chromium.googlesource.com/chromium/src/base/+/3a53ce46eae6faf23f97ea5ae20a8f31eb12f8c3

References:
- https://man7.org/linux/man-pages/man2/close_range.2.html
- https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/spawn.h
- https://chromium.googlesource.com/chromium/src/+/main/base/process/launch_mac.cc
