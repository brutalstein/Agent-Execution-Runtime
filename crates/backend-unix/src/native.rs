//! Narrow Unix FFI boundary: platform-specific direct launch, session
//! creation, nonblocking capture and exclusively owned child waiting.

use std::{
    io::{self, Read},
    os::unix::{io::AsRawFd, process::ExitStatusExt},
    process::ExitStatus,
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use std::{
    ffi::{CString, OsStr, c_char},
    os::unix::{ffi::OsStrExt, process::CommandExt},
    process::{Child, Command, Stdio},
    ptr,
};

#[cfg(target_os = "linux")]
type NativeChild = Child;

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(all(target_os = "macos", test))]
use darwin::launch;
#[cfg(target_os = "macos")]
use darwin::{DarwinLaunch, NativeChild, launch_with_hook};

use aer_protocol::ValidatedRequest;
use aer_runtime::{
    BackendOutcome, BackendReport, CaptureBuffer, Cleanup, ExecutionControl, ExitReason,
    NotStarted, Output, ResourceEvidence, Stream, Termination,
};
#[cfg(target_os = "linux")]
use aer_runtime::{ConfiguredResourceLimits, MetricObservation, ObservedResourceMetrics};

use crate::config::ApprovedProgram;
#[cfg(target_os = "linux")]
use crate::config::{ResourceGroupConfig, to_configured_limits};

const POLL: Duration = Duration::from_millis(2);
const GRACE: Duration = Duration::from_secs(2);
const CHUNK: usize = 64 * 1024;

/// Pointers refer only to heap allocations owned by immutable CStrings.
/// Moving the vector or this struct does not move those allocations.
#[cfg(target_os = "linux")]
struct CVector {
    _owned: Vec<CString>,
    pointers: Vec<*const c_char>,
}

#[cfg(target_os = "linux")]
impl CVector {
    fn new(owned: Vec<CString>) -> Self {
        let pointers = owned
            .iter()
            .map(|s| s.as_ptr())
            .chain([ptr::null()])
            .collect();
        Self {
            _owned: owned,
            pointers,
        }
    }

    fn as_ptr(&self) -> *const *const c_char {
        self.pointers.as_ptr()
    }
}

// SAFETY: all pointees are owned immutable byte allocations, there are no
// mutating accessors, and pointers cannot outlive the owning CVector.
#[cfg(target_os = "linux")]
unsafe impl Send for CVector {}
// SAFETY: shared access exposes only immutable NUL-terminated byte strings.
#[cfg(target_os = "linux")]
unsafe impl Sync for CVector {}

#[cfg(target_os = "linux")]
struct Image {
    executable: CString,
    argv: CVector,
    environment: CVector,
    cgroup: Option<aer_linux_resources::Attachment>,
}

#[cfg(target_os = "linux")]
impl Image {
    fn new(
        program: &ApprovedProgram,
        request: &ValidatedRequest,
        cgroup: Option<aer_linux_resources::Attachment>,
    ) -> io::Result<Self> {
        let mut args = vec![program.executable().clone()];
        for arg in request.args() {
            args.push(CString::new(arg.as_bytes()).map_err(io::Error::other)?);
        }
        Ok(Self {
            executable: program.executable().clone(),
            argv: CVector::new(args),
            environment: CVector::new(program.environment().to_vec()),
            cgroup,
        })
    }

    // Called only in the post-fork pre-exec context. No allocation, locks,
    // logging, formatting, or Rust destructors on the successful exec path.
    fn enter(
        &self,
        descriptor_boundary: fn() -> io::Result<()>,
        attach_cgroup: fn(Option<&aer_linux_resources::Attachment>) -> io::Result<()>,
    ) -> io::Result<()> {
        // SAFETY: setsid is async-signal-safe; no input pointers.
        if unsafe { libc::setsid() } == -1 {
            return Err(io::Error::last_os_error());
        }
        attach_cgroup(self.cgroup.as_ref())?;
        descriptor_boundary()?;
        // SAFETY: path and both null-terminated arrays are live. execve
        // does not perform execvp's ENOEXEC shell fallback.
        unsafe {
            libc::execve(
                self.executable.as_ptr(),
                self.argv.as_ptr(),
                self.environment.as_ptr(),
            );
        }
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn attach_cgroup(cgroup: Option<&aer_linux_resources::Attachment>) -> io::Result<()> {
    if let Some(attachment) = cgroup {
        attachment.join_current_process()?;
    }
    Ok(())
}

/// Mark every ambient descriptor above stderr close-on-exec in the
/// forked child. Unlike closing them now, this preserves Rust's internal
/// spawn-error pipe until exec succeeds (or an error is reported).
#[cfg(target_os = "linux")]
fn descriptor_boundary() -> io::Result<()> {
    // SAFETY: scalar syscall arguments, no pointers or allocation. The
    // forked child's descriptor table is separate from its parent's.
    // Linux 5.11+ supports CLOSE_RANGE_CLOEXEC. No insecure fallback.
    let result = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3 as libc::c_uint,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
enum LinuxLaunch {
    Spawned(NativeChild),
    Stopped(NotStarted),
    Failed,
}

#[cfg(target_os = "linux")]
fn launch_linux_with_hooks(
    program: &ApprovedProgram,
    request: &ValidatedRequest,
    cgroup: Option<aer_linux_resources::Attachment>,
    control: &ExecutionControl<'_>,
    hooks: &UnixHooks<'_>,
) -> LinuxLaunch {
    let Ok(image) = Image::new(program, request, cgroup) else {
        return LinuxLaunch::Failed;
    };
    let mut command = Command::new(OsStr::from_bytes(program.executable().as_bytes()));
    command
        .current_dir(program.cwd())
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let boundary = hooks.descriptor_boundary;
    let attach_hook = hooks.attach_cgroup;
    // SAFETY: all exec data was allocated before fork. enter performs only
    // async-signal-safe system calls and reads owned immutable memory.
    unsafe { command.pre_exec(move || image.enter(boundary, attach_hook)) };

    // Recheck cancellation and deadline after cgroup/image preparation and
    // immediately before fork/exec.
    (hooks.before_spawn)(control);
    if let Some(intent) = stop(control) {
        let reason = if intent == Termination::Cancelled {
            NotStarted::Cancelled
        } else {
            NotStarted::DeadlineElapsed
        };
        return LinuxLaunch::Stopped(reason);
    }
    match command.spawn() {
        Ok(child) => LinuxLaunch::Spawned(child),
        Err(_) => LinuxLaunch::Failed,
    }
}

#[cfg(all(target_os = "linux", test))]
fn launch(
    program: &ApprovedProgram,
    request: &ValidatedRequest,
    cgroup: Option<aer_linux_resources::Attachment>,
) -> io::Result<NativeChild> {
    launch_with_hooks(program, request, cgroup, descriptor_boundary, attach_cgroup)
}

#[cfg(all(target_os = "linux", test))]
fn launch_with_hooks(
    program: &ApprovedProgram,
    request: &ValidatedRequest,
    cgroup: Option<aer_linux_resources::Attachment>,
    boundary: fn() -> io::Result<()>,
    attach_hook: fn(Option<&aer_linux_resources::Attachment>) -> io::Result<()>,
) -> io::Result<Child> {
    let image = Image::new(program, request, cgroup)?;
    let mut command = Command::new(OsStr::from_bytes(program.executable().as_bytes()));
    command
        .current_dir(program.cwd())
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: all exec data was allocated before fork. enter performs only
    // async-signal-safe system calls and reads owned immutable memory.
    unsafe { command.pre_exec(move || image.enter(boundary, attach_hook)) };
    command.spawn()
}

fn nonblocking_fd(fd: libc::c_int) -> io::Result<()> {
    // SAFETY: borrowed fd is live; F_GETFL takes no third argument.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: F_SETFL receives an integer flag word for the same live fd.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct Pipe<R> {
    reader: R,
    done: bool,
    eof: bool,
}

impl<R: Read + AsRawFd> Pipe<R> {
    fn new_with(reader: R, set_nonblocking: fn(libc::c_int) -> io::Result<()>) -> io::Result<Self> {
        set_nonblocking(reader.as_raw_fd())?;
        Ok(Self {
            reader,
            done: false,
            eof: false,
        })
    }

    fn drain(&mut self, stream: Stream, capture: &mut CaptureBuffer) -> bool {
        if self.done {
            return false;
        }
        let mut bytes = [0; CHUNK];
        match self.reader.read(&mut bytes) {
            Ok(0) => {
                self.done = true;
                self.eof = true;
                false
            }
            Ok(n) => {
                capture.push(stream, &bytes[..n]);
                true
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                false
            }
            Err(_) => {
                self.done = true;
                false
            }
        }
    }
}

fn wait_for_pipes<O: AsRawFd, E: AsRawFd>(stdout: &Pipe<O>, stderr: &Pipe<E>, max_wait: Duration) {
    if max_wait.is_zero() {
        return;
    }
    let mut fds = [
        libc::pollfd {
            fd: -1,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: -1,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut count = 0usize;
    if !stdout.done {
        fds[count].fd = stdout.reader.as_raw_fd();
        count += 1;
    }
    if !stderr.done {
        fds[count].fd = stderr.reader.as_raw_fd();
        count += 1;
    }
    if count == 0 {
        thread::sleep(Duration::from_millis(1).min(max_wait));
        return;
    }
    let timeout_ms = max_wait.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
    // SAFETY: fds[..count] contains valid live owned descriptors; count <= 2.
    let _ = unsafe { libc::poll(fds.as_mut_ptr(), count as libc::nfds_t, timeout_ms) };
}

/// Exclusive ownership of child waiting is a host requirement. In
/// particular, an embedding SIGCHLD handler must not reap our child.
struct Root {
    child: Option<NativeChild>,
    pid: libc::pid_t,
}

impl Root {
    fn new(child: NativeChild) -> Self {
        let pid = child.id() as libc::pid_t;
        Self {
            child: Some(child),
            pid,
        }
    }

    fn exited_without_reaping(&self) -> io::Result<bool> {
        if self.child.is_none() || self.pid <= 1 {
            return Err(io::Error::other("root ownership lost"));
        }
        loop {
            // SAFETY: initialized writable siginfo for waitid. Only our owned
            // root is queried, and WNOWAIT keeps its PID reserved.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            // SAFETY: valid positive child ID and initialized output slot.
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    self.pid as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if result == 0 {
                // SAFETY: waitid populated child status or left the zeroed record.
                return Ok(unsafe { info.si_pid() } == self.pid);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    fn signal_group(&self) -> io::Result<()> {
        // Refuse to signal when root wait ownership cannot be established.
        let root_exited = self.exited_without_reaping()?;
        // SAFETY: root is exclusively waitable, hence its PID cannot be
        // recycled; positive group ID refers to the session we created.
        if unsafe { libc::killpg(self.pid, libc::SIGKILL) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        let errno = error.raw_os_error();
        // Darwin may return EPERM for an existing group containing only
        // exiting/zombie processes. It is not evidence of successful
        // signaling. Permit the cleanup verification to continue only
        // when the owned root has been observed exited, including a race
        // in which it exited between the initial waitid and killpg.
        let root_exited = root_exited
            || (cfg!(target_os = "macos")
                && errno == Some(libc::EPERM)
                && self.exited_without_reaping()?);
        if group_error_allows_verification(errno, root_exited) {
            Ok(())
        } else {
            Err(error)
        }
    }

    fn reap(&mut self) -> io::Result<Option<ExitStatus>> {
        let Some(child) = self.child.as_mut() else {
            return Err(io::Error::other("root already reaped"));
        };
        let status = child.try_wait()?;
        if status.is_some() {
            self.child = None;
        }
        Ok(status)
    }

    /// Only a non-mutating observation is allowed after root reaping.
    /// A reused group ID can cause conservative uncertainty, never a kill.
    fn group_absent(&self) -> bool {
        // SAFETY: signal zero only checks existence/permission; sends no signal.
        let result = unsafe { libc::killpg(self.pid, 0) };
        result == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
}

/// Permission denial never establishes cleanup. On Darwin an exited
/// root can legitimately produce EPERM before reaping. Even in that case
/// the caller must observe root status and ESRCH after reaping.
fn group_error_allows_verification(errno: Option<i32>, root_exited: bool) -> bool {
    errno == Some(libc::ESRCH)
        || (cfg!(target_os = "macos") && root_exited && errno == Some(libc::EPERM))
}

impl Drop for Root {
    fn drop(&mut self) {
        if self.child.is_none() {
            return;
        }
        let _ = self.signal_group();
        if matches!(self.reap(), Ok(Some(_))) {
            return;
        }
        if let Some(mut child) = self.child.take() {
            // Exceptional unresolved root: retain wait ownership outside
            // the caller's deadline. Never send a PID/group signal here.
            // A failed thread spawn is an OS resource failure, not cleanup
            // evidence; the backend is quarantined in the normal path.
            let _ = thread::Builder::new()
                .name("aer-unix-reaper".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
    }
}

fn reason(status: ExitStatus) -> ExitReason {
    if let Some(code) = status.code() {
        ExitReason::Code(code)
    } else if let Some(signal) = status.signal() {
        ExitReason::Signal(signal)
    } else {
        ExitReason::Other
    }
}

fn stop(control: &ExecutionControl<'_>) -> Option<Termination> {
    if control.is_cancelled() {
        Some(Termination::Cancelled)
    } else if control.deadline_elapsed() {
        Some(Termination::TimedOut)
    } else {
        None
    }
}

enum Intent {
    ExitObserved,
    Stop(Termination),
    Unknown,
}

/// Narrow private seam for deterministic failure injection across native
/// pre-launch, pipe setup, signaling, reaping, and cleanup paths.
struct UnixHooks<'a> {
    before_spawn: &'a dyn Fn(&ExecutionControl<'_>),
    set_nonblocking: fn(libc::c_int) -> io::Result<()>,
    signal_group: fn(&Root) -> io::Result<()>,
    reap_root: fn(&mut Root) -> io::Result<Option<ExitStatus>>,
    cleanup_grace: Duration,
    #[cfg(target_os = "linux")]
    descriptor_boundary: fn() -> io::Result<()>,
    #[cfg(target_os = "linux")]
    attach_cgroup: fn(Option<&aer_linux_resources::Attachment>) -> io::Result<()>,
}

fn noop_before_spawn(_: &ExecutionControl<'_>) {}

fn default_hooks() -> UnixHooks<'static> {
    UnixHooks {
        before_spawn: &noop_before_spawn,
        set_nonblocking: nonblocking_fd,
        signal_group: Root::signal_group,
        reap_root: Root::reap,
        cleanup_grace: GRACE,
        #[cfg(target_os = "linux")]
        descriptor_boundary,
        #[cfg(target_os = "linux")]
        attach_cgroup,
    }
}

#[cfg(target_os = "linux")]
struct ResourceScope {
    group: Option<aer_linux_resources::Group>,
    limits: Option<ConfiguredResourceLimits>,
}

#[cfg(target_os = "linux")]
enum PrepareOutcome {
    Ready(ResourceScope, Option<aer_linux_resources::Attachment>),
    Recoverable(ResourceEvidence),
    Unresolved(ResourceEvidence),
}

#[cfg(target_os = "linux")]
impl ResourceScope {
    fn none() -> Self {
        Self {
            group: None,
            limits: None,
        }
    }

    fn prepare(config: Option<&ResourceGroupConfig>) -> PrepareOutcome {
        let Some(config) = config else {
            return PrepareOutcome::Ready(Self::none(), None);
        };
        let limits = to_configured_limits(config);
        let mut group = match aer_linux_resources::Group::create(&config.parent, config.limits) {
            Ok(group) => group,
            Err(error) => {
                let evidence = ResourceEvidence::configuration_failed(limits);
                return if error.is_cleanup_unresolved() {
                    PrepareOutcome::Unresolved(evidence)
                } else {
                    PrepareOutcome::Recoverable(evidence)
                };
            }
        };
        let attachment = match group.prepare_attachment() {
            Ok(attachment) => attachment,
            Err(_) => {
                let evidence = ResourceEvidence::configured(limits, MetricObservation::Unavailable);
                return if group.remove().is_ok() {
                    PrepareOutcome::Recoverable(evidence)
                } else {
                    PrepareOutcome::Unresolved(evidence)
                };
            }
        };
        PrepareOutcome::Ready(
            Self {
                group: Some(group),
                limits: Some(limits),
            },
            Some(attachment),
        )
    }

    fn evidence(&self, observed: MetricObservation) -> ResourceEvidence {
        match self.limits {
            Some(limits) => ResourceEvidence::configured(limits, observed),
            None => ResourceEvidence::not_requested(),
        }
    }

    fn kill_members(&self) -> bool {
        self.group.as_ref().is_none_or(|g| g.kill_members().is_ok())
    }

    fn is_empty(&self) -> bool {
        self.group
            .as_ref()
            .is_none_or(|g| matches!(g.populated(), Ok(false)))
    }

    fn read_metrics(&self) -> MetricObservation {
        let Some(group) = &self.group else {
            return MetricObservation::Unavailable;
        };
        let raw = group.read_metrics();
        if !raw.has_any() {
            return MetricObservation::Unavailable;
        }
        let metrics = ObservedResourceMetrics {
            cpu_usage_us: raw.cpu_usage_us,
            cpu_throttled_periods: raw.cpu_throttled_periods,
            cpu_throttled_us: raw.cpu_throttled_us,
            memory_peak_bytes: raw.memory_peak_bytes,
            memory_max_events: raw.memory_max_events,
            memory_oom_events: raw.memory_oom_events,
            memory_oom_kill_events: raw.memory_oom_kill_events,
            pids_max_events: raw.pids_max_events,
        };
        if raw.has_core_counters() {
            MetricObservation::Complete(metrics)
        } else {
            MetricObservation::Partial(metrics)
        }
    }

    /// Dispose of a prepared but never-launched cgroup cleanly.
    fn dispose_unused(self) -> (ResourceEvidence, bool) {
        let evidence = self.evidence(MetricObservation::Unavailable);
        let Some(group) = self.group else {
            return (evidence, true);
        };
        (evidence, group.remove().is_ok())
    }

    /// Clean up after a failed launch attempt. Returns `(evidence, clean)`.
    /// If the group was not empty or could not be removed cleanly, returns
    /// `clean = false` so the caller emits `Indeterminate` and quarantines.
    fn cleanup_after_spawn_failure(self, grace: Duration) -> (ResourceEvidence, bool) {
        let evidence = self.evidence(MetricObservation::Unavailable);
        let Some(group) = self.group else {
            return (evidence, true);
        };
        if matches!(group.wait_empty(grace), Ok(true)) {
            return (evidence, group.remove().is_ok());
        }
        // Exceptional case: a forked child remained attached after spawn error.
        // Best-effort kill and removal, but never claim known non-execution.
        let _ = group.kill_members();
        if matches!(group.wait_empty(grace), Ok(true)) {
            let _ = group.remove();
        }
        (evidence, false)
    }

    fn finalize(self, empty_observed: bool) -> bool {
        let Some(group) = self.group else {
            return true;
        };
        empty_observed && group.remove().is_ok()
    }
}

#[cfg(target_os = "macos")]
struct ResourceScope;

#[cfg(target_os = "macos")]
impl ResourceScope {
    fn evidence(&self) -> ResourceEvidence {
        ResourceEvidence::not_requested()
    }

    fn kill_members(&self) -> bool {
        true
    }

    fn is_empty(&self) -> bool {
        true
    }

    fn finalize(self, _empty_observed: bool) -> bool {
        true
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn execute(
    program: &ApprovedProgram,
    resource_group: Option<&ResourceGroupConfig>,
    request: &ValidatedRequest,
    control: &ExecutionControl<'_>,
) -> (BackendOutcome, bool) {
    execute_linux_with_hooks(program, resource_group, request, control, &default_hooks())
}

#[cfg(target_os = "linux")]
fn execute_linux_with_hooks(
    program: &ApprovedProgram,
    resource_group: Option<&ResourceGroupConfig>,
    request: &ValidatedRequest,
    control: &ExecutionControl<'_>,
    hooks: &UnixHooks<'_>,
) -> (BackendOutcome, bool) {
    let requested = resource_group.map(to_configured_limits);
    let Ok(capture) = CaptureBuffer::new(request.limits().output_bytes) else {
        return (
            BackendOutcome {
                report: BackendReport::NotStarted(NotStarted::SpawnFailed),
                resources: ResourceEvidence::requested_not_started(requested),
            },
            true,
        );
    };
    if let Some(intent) = stop(control) {
        let reason = if intent == Termination::Cancelled {
            NotStarted::Cancelled
        } else {
            NotStarted::DeadlineElapsed
        };
        return (
            BackendOutcome {
                report: BackendReport::NotStarted(reason),
                resources: ResourceEvidence::requested_not_started(requested),
            },
            true,
        );
    }
    let (scope, attachment) = match ResourceScope::prepare(resource_group) {
        PrepareOutcome::Ready(scope, attachment) => (scope, attachment),
        PrepareOutcome::Recoverable(resources) => {
            return (
                BackendOutcome {
                    report: BackendReport::NotStarted(NotStarted::SpawnFailed),
                    resources,
                },
                true,
            );
        }
        PrepareOutcome::Unresolved(resources) => {
            return (
                BackendOutcome {
                    report: BackendReport::Indeterminate {
                        output: Output::Unavailable,
                    },
                    resources,
                },
                false,
            );
        }
    };
    // Recheck control after resource preparation before building launch state.
    if let Some(intent) = stop(control) {
        drop(attachment);
        let (resources, disposed) = scope.dispose_unused();
        if disposed {
            let reason = if intent == Termination::Cancelled {
                NotStarted::Cancelled
            } else {
                NotStarted::DeadlineElapsed
            };
            return (
                BackendOutcome {
                    report: BackendReport::NotStarted(reason),
                    resources,
                },
                true,
            );
        }
        return (
            BackendOutcome {
                report: BackendReport::Indeterminate {
                    output: Output::Unavailable,
                },
                resources,
            },
            false,
        );
    }
    let child = match launch_linux_with_hooks(program, request, attachment, control, hooks) {
        LinuxLaunch::Spawned(child) => child,
        LinuxLaunch::Stopped(reason) => {
            let (resources, disposed) = scope.dispose_unused();
            if disposed {
                return (
                    BackendOutcome {
                        report: BackendReport::NotStarted(reason),
                        resources,
                    },
                    true,
                );
            }
            return (
                BackendOutcome {
                    report: BackendReport::Indeterminate {
                        output: Output::Unavailable,
                    },
                    resources,
                },
                false,
            );
        }
        LinuxLaunch::Failed => {
            let (resources, clean) = scope.cleanup_after_spawn_failure(hooks.cleanup_grace);
            if clean {
                return (
                    BackendOutcome {
                        report: BackendReport::NotStarted(NotStarted::SpawnFailed),
                        resources,
                    },
                    true,
                );
            }
            return (
                BackendOutcome {
                    report: BackendReport::Indeterminate {
                        output: Output::Unavailable,
                    },
                    resources,
                },
                false,
            );
        }
    };
    supervise(child, scope, capture, control, hooks)
}

#[cfg(target_os = "macos")]
pub(crate) fn execute(
    program: &ApprovedProgram,
    request: &ValidatedRequest,
    control: &ExecutionControl<'_>,
) -> (BackendOutcome, bool) {
    execute_darwin_with_hooks(program, request, control, &default_hooks())
}

#[cfg(target_os = "macos")]
fn execute_darwin_with_hooks(
    program: &ApprovedProgram,
    request: &ValidatedRequest,
    control: &ExecutionControl<'_>,
    hooks: &UnixHooks<'_>,
) -> (BackendOutcome, bool) {
    let Ok(capture) = CaptureBuffer::new(request.limits().output_bytes) else {
        return (
            BackendOutcome {
                report: BackendReport::NotStarted(NotStarted::SpawnFailed),
                resources: ResourceEvidence::not_requested(),
            },
            true,
        );
    };
    if let Some(intent) = stop(control) {
        let reason = if intent == Termination::Cancelled {
            NotStarted::Cancelled
        } else {
            NotStarted::DeadlineElapsed
        };
        return (
            BackendOutcome {
                report: BackendReport::NotStarted(reason),
                resources: ResourceEvidence::not_requested(),
            },
            true,
        );
    }
    let child = match launch_with_hook(program, request, control, hooks.before_spawn) {
        DarwinLaunch::Spawned(child) => child,
        DarwinLaunch::Stopped(reason) => {
            return (
                BackendOutcome {
                    report: BackendReport::NotStarted(reason),
                    resources: ResourceEvidence::not_requested(),
                },
                true,
            );
        }
        DarwinLaunch::Failed => {
            return (
                BackendOutcome {
                    report: BackendReport::NotStarted(NotStarted::SpawnFailed),
                    resources: ResourceEvidence::not_requested(),
                },
                true,
            );
        }
    };
    supervise(child, ResourceScope, capture, control, hooks)
}

/// Bounded exceptional cleanup when supervision cannot even begin (for
/// example, nonblocking pipe configuration failed after spawn). Always
/// returns `Indeterminate` and quarantines the backend.
fn exceptional_cleanup(
    root: &mut Root,
    scope: ResourceScope,
    hooks: &UnixHooks<'_>,
) -> (BackendOutcome, bool) {
    let _ = (hooks.signal_group)(root);
    let _ = scope.kill_members();
    let until = Instant::now() + hooks.cleanup_grace;
    let mut reaped = false;
    let mut reap_failed = false;
    let mut cgroup_empty;
    loop {
        if !reaped && !reap_failed {
            match (hooks.reap_root)(root) {
                Ok(Some(_)) => reaped = true,
                Ok(None) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => reap_failed = true,
            }
        }
        cgroup_empty = scope.is_empty();
        if (reaped || reap_failed) && cgroup_empty {
            break;
        }
        if Instant::now() >= until {
            break;
        }
        let remaining = until.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            thread::sleep(POLL.min(remaining));
        }
    }
    #[cfg(target_os = "linux")]
    let resources = scope.evidence(scope.read_metrics());
    #[cfg(target_os = "macos")]
    let resources = scope.evidence();
    let _ = scope.finalize(cgroup_empty);
    (
        BackendOutcome {
            report: BackendReport::Indeterminate {
                output: Output::Unavailable,
            },
            resources,
        },
        false,
    )
}

fn supervise(
    child: NativeChild,
    scope: ResourceScope,
    mut capture: CaptureBuffer,
    control: &ExecutionControl<'_>,
    hooks: &UnixHooks<'_>,
) -> (BackendOutcome, bool) {
    let mut root = Root::new(child);
    let child = root.child.as_mut().expect("fresh owned root");
    let stdout = child
        .stdout
        .take()
        .and_then(|pipe| Pipe::new_with(pipe, hooks.set_nonblocking).ok());
    let stderr = child
        .stderr
        .take()
        .and_then(|pipe| Pipe::new_with(pipe, hooks.set_nonblocking).ok());
    let (Some(mut stdout), Some(mut stderr)) = (stdout, stderr) else {
        return exceptional_cleanup(&mut root, scope, hooks);
    };
    let intent = loop {
        let progressed =
            stdout.drain(Stream::Stdout, &mut capture) | stderr.drain(Stream::Stderr, &mut capture);
        match root.exited_without_reaping() {
            Ok(true) => break Intent::ExitObserved,
            Err(_) => break Intent::Unknown,
            Ok(false) => {}
        }
        if let Some(termination) = stop(control) {
            break Intent::Stop(termination);
        }
        if !progressed {
            wait_for_pipes(&stdout, &stderr, POLL.min(control.remaining()));
        }
    };

    let may_verify_cleanup = (hooks.signal_group)(&root).is_ok();
    let cgroup_killed = scope.kill_members();
    let until = Instant::now() + hooks.cleanup_grace;
    let mut status = None;
    let mut reap_failed = false;
    let mut absent = false;
    let mut cgroup_empty = false;
    loop {
        let progressed =
            stdout.drain(Stream::Stdout, &mut capture) | stderr.drain(Stream::Stderr, &mut capture);
        if status.is_none() && !reap_failed {
            match (hooks.reap_root)(&mut root) {
                Ok(observed) => status = observed,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => reap_failed = true,
            }
        }
        if status.is_some() {
            absent = root.group_absent();
        }
        if status.is_some() || reap_failed {
            cgroup_empty = scope.is_empty();
        }
        if absent && cgroup_empty && stdout.done && stderr.done {
            break;
        }
        if reap_failed && cgroup_empty && stdout.done && stderr.done {
            break;
        }
        if Instant::now() >= until {
            break;
        }
        if !progressed {
            let remaining = until.saturating_duration_since(Instant::now());
            wait_for_pipes(&stdout, &stderr, POLL.min(remaining));
        }
    }
    #[cfg(target_os = "linux")]
    let resources = scope.evidence(scope.read_metrics());
    #[cfg(target_os = "macos")]
    let resources = scope.evidence();
    let cgroup_removed = scope.finalize(cgroup_empty);
    let output = Output::Captured(capture.finish(stdout.eof && stderr.eof));
    // EPERM on Darwin never bypasses either of these independent checks.
    let confirmed =
        may_verify_cleanup && cgroup_killed && absent && status.is_some() && cgroup_removed;
    let termination = match (intent, status) {
        (Intent::ExitObserved, Some(status)) => Some(Termination::Exited(reason(status))),
        (Intent::Stop(termination), _) => Some(termination),
        _ => None,
    };
    let report = match termination {
        Some(termination) => BackendReport::Terminated {
            termination,
            cleanup: if confirmed {
                Cleanup::Confirmed
            } else {
                Cleanup::Unconfirmed
            },
            output,
        },
        None => BackendReport::Indeterminate { output },
    };
    (
        BackendOutcome { report, resources },
        confirmed && termination.is_some(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UnixBackend;
    use aer_protocol::{Limits, Request, Requirements};

    #[test]
    fn permission_denial_is_not_unconditional_success() {
        assert!(group_error_allows_verification(Some(libc::ESRCH), false));
        assert!(!group_error_allows_verification(Some(libc::EPERM), false));
        assert_eq!(
            group_error_allows_verification(Some(libc::EPERM), true),
            cfg!(target_os = "macos")
        );
        assert!(!group_error_allows_verification(Some(libc::EINVAL), true));
        assert!(!group_error_allows_verification(None, true));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_descriptor_boundary_refuses_exec() {
        // Inject a deterministic, async-signal-safe failure in the private
        // launch path, not a public or agent-controlled policy switch.
        fn unavailable() -> io::Result<()> {
            Err(io::Error::from_raw_os_error(libc::ENOSYS))
        }

        let config = UnixBackend::new(
            "fixture".into(),
            std::env::current_exe().unwrap(),
            std::env::current_dir().unwrap(),
            vec![],
        )
        .unwrap();
        let request = Request {
            program: "fixture".into(),
            args: vec!["--list".into()],
            requirements: Requirements::default(),
            limits: Limits::default(),
        }
        .validate()
        .unwrap();
        let error = launch_with_hooks(
            config.program("fixture").unwrap(),
            &request,
            None,
            unavailable,
            attach_cgroup,
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ENOSYS));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_cgroup_attachment_hook_refuses_exec() {
        fn denied(_: Option<&aer_linux_resources::Attachment>) -> io::Result<()> {
            Err(io::Error::from_raw_os_error(libc::EACCES))
        }

        let config = UnixBackend::new(
            "fixture".into(),
            std::env::current_exe().unwrap(),
            std::env::current_dir().unwrap(),
            vec![],
        )
        .unwrap();
        let request = Request {
            program: "fixture".into(),
            args: vec!["--list".into()],
            requirements: Requirements::default(),
            limits: Limits::default(),
        }
        .validate()
        .unwrap();
        let error = launch_with_hooks(
            config.program("fixture").unwrap(),
            &request,
            None,
            descriptor_boundary,
            denied,
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EACCES));
    }

    #[test]
    fn missing_wait_ownership_refuses_group_signals() {
        // Deliberate invalid state: no owned Child. signal_group must
        // fail its ownership check before calling killpg at all.
        let root = Root {
            child: None,
            pid: libc::pid_t::MAX,
        };
        assert!(root.exited_without_reaping().is_err());
        assert!(root.signal_group().is_err());
    }

    #[test]
    fn exited_unreaped_group_can_be_verified_without_losing_exit_status() {
        let executable = std::env::current_exe().unwrap();
        let config = UnixBackend::new(
            "fixture".into(),
            executable,
            std::env::current_dir().unwrap(),
            vec![],
        )
        .unwrap();
        let request = Request {
            program: "fixture".into(),
            args: vec!["--list".into()],
            requirements: Requirements::default(),
            limits: Limits::default(),
        }
        .validate()
        .unwrap();
        #[cfg(target_os = "linux")]
        let child = launch(config.program("fixture").unwrap(), &request, None).unwrap();
        #[cfg(target_os = "macos")]
        let child = launch(config.program("fixture").unwrap(), &request).unwrap();
        let mut root = Root::new(child);
        // --list is bounded; read the pipe before waiting so this test
        // cannot deadlock if the harness grows a large test inventory.
        let mut output = Vec::new();
        root.child
            .as_mut()
            .unwrap()
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut output)
            .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !root.exited_without_reaping().unwrap() {
            assert!(Instant::now() < until);
            thread::sleep(POLL);
        }
        // Native reproduction of the Darwin unreaped-group behavior:
        // use signal zero to observe the owned group without mutating it.
        // SAFETY: the exited child remains exclusively waitable.
        let probe = unsafe { libc::killpg(root.pid, 0) };
        let errno = if probe == -1 {
            io::Error::last_os_error().raw_os_error()
        } else {
            None
        };
        #[cfg(target_os = "macos")]
        assert_eq!(
            errno,
            Some(libc::EPERM),
            "expected Darwin zombie-only group"
        );
        #[cfg(target_os = "linux")]
        assert!(probe == 0 || errno == Some(libc::ESRCH));
        root.signal_group().unwrap();
        let status = root
            .reap()
            .unwrap()
            .expect("observed root must be waitable");
        assert_eq!(status.code(), Some(0));
        assert!(root.group_absent(), "group must be absent after reaping");
        // Dropping Root after explicit reap must not attempt duplicate cleanup.
        drop(root);
    }

    #[test]
    fn cancellation_and_deadline_after_prep_before_spawn_stay_reusable() {
        let config = UnixBackend::new(
            "fixture".into(),
            std::env::current_exe().unwrap(),
            std::env::current_dir().unwrap(),
            vec![],
        )
        .unwrap();
        let request = Request {
            program: "fixture".into(),
            args: vec!["--list".into()],
            requirements: Requirements::default(),
            limits: Limits::default(),
        }
        .validate()
        .unwrap();

        // Cancellation after preparation but before OS spawn.
        let token = aer_runtime::CancellationToken::default();
        let cancel_on_prep = |_: &ExecutionControl<'_>| token.cancel();
        let control = ExecutionControl::new(Instant::now() + Duration::from_secs(5), &token);
        let hooks = UnixHooks {
            before_spawn: &cancel_on_prep,
            ..default_hooks()
        };
        #[cfg(target_os = "linux")]
        let (outcome, reusable) = execute_linux_with_hooks(
            config.program("fixture").unwrap(),
            None,
            &request,
            &control,
            &hooks,
        );
        #[cfg(target_os = "macos")]
        let (outcome, reusable) = execute_darwin_with_hooks(
            config.program("fixture").unwrap(),
            &request,
            &control,
            &hooks,
        );
        assert!(reusable);
        assert!(matches!(
            outcome.report,
            BackendReport::NotStarted(NotStarted::Cancelled)
        ));
        assert_eq!(
            outcome.resources.config_status,
            aer_runtime::ConfigStatus::NotRequested
        );
        assert_eq!(
            outcome.resources.observed,
            aer_runtime::MetricObservation::Unavailable
        );

        // Deadline expiration after preparation but before OS spawn.
        let live = aer_runtime::CancellationToken::default();
        let expire_on_prep = |ctrl: &ExecutionControl<'_>| {
            while !ctrl.deadline_elapsed() {
                thread::sleep(Duration::from_millis(1));
            }
        };
        let control = ExecutionControl::new(Instant::now() + Duration::from_millis(15), &live);
        let hooks = UnixHooks {
            before_spawn: &expire_on_prep,
            ..default_hooks()
        };
        #[cfg(target_os = "linux")]
        let (outcome, reusable) = execute_linux_with_hooks(
            config.program("fixture").unwrap(),
            None,
            &request,
            &control,
            &hooks,
        );
        #[cfg(target_os = "macos")]
        let (outcome, reusable) = execute_darwin_with_hooks(
            config.program("fixture").unwrap(),
            &request,
            &control,
            &hooks,
        );
        assert!(reusable);
        assert!(matches!(
            outcome.report,
            BackendReport::NotStarted(NotStarted::DeadlineElapsed)
        ));
    }

    #[test]
    fn pipe_nonblocking_failure_runs_exceptional_cleanup_and_quarantines() {
        fn fail_nonblocking(_: libc::c_int) -> io::Result<()> {
            Err(io::Error::from_raw_os_error(libc::EINVAL))
        }

        let config = UnixBackend::new(
            "fixture".into(),
            std::env::current_exe().unwrap(),
            std::env::current_dir().unwrap(),
            vec![],
        )
        .unwrap();
        let request = Request {
            program: "fixture".into(),
            args: vec!["--list".into()],
            requirements: Requirements::default(),
            limits: Limits::default(),
        }
        .validate()
        .unwrap();
        let token = aer_runtime::CancellationToken::default();
        let control = ExecutionControl::new(Instant::now() + Duration::from_secs(5), &token);
        let hooks = UnixHooks {
            set_nonblocking: fail_nonblocking,
            ..default_hooks()
        };
        #[cfg(target_os = "linux")]
        let (outcome, reusable) = execute_linux_with_hooks(
            config.program("fixture").unwrap(),
            None,
            &request,
            &control,
            &hooks,
        );
        #[cfg(target_os = "macos")]
        let (outcome, reusable) = execute_darwin_with_hooks(
            config.program("fixture").unwrap(),
            &request,
            &control,
            &hooks,
        );
        assert!(!reusable);
        assert!(matches!(
            outcome.report,
            BackendReport::Indeterminate {
                output: Output::Unavailable
            }
        ));
    }

    #[test]
    fn interrupted_reap_retries_and_confirms_cleanup() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static INJECTED: AtomicUsize = AtomicUsize::new(0);
        INJECTED.store(0, Ordering::SeqCst);

        fn flaky_reap(root: &mut Root) -> io::Result<Option<ExitStatus>> {
            if INJECTED.fetch_add(1, Ordering::SeqCst) < 2 {
                return Err(io::Error::from_raw_os_error(libc::EINTR));
            }
            root.reap()
        }

        let config = UnixBackend::new(
            "fixture".into(),
            std::env::current_exe().unwrap(),
            std::env::current_dir().unwrap(),
            vec![],
        )
        .unwrap();
        let request = Request {
            program: "fixture".into(),
            args: vec!["--list".into()],
            requirements: Requirements::default(),
            limits: Limits::default(),
        }
        .validate()
        .unwrap();
        let token = aer_runtime::CancellationToken::default();
        let control = ExecutionControl::new(Instant::now() + Duration::from_secs(5), &token);
        let hooks = UnixHooks {
            reap_root: flaky_reap,
            ..default_hooks()
        };
        #[cfg(target_os = "linux")]
        let (outcome, reusable) = execute_linux_with_hooks(
            config.program("fixture").unwrap(),
            None,
            &request,
            &control,
            &hooks,
        );
        #[cfg(target_os = "macos")]
        let (outcome, reusable) = execute_darwin_with_hooks(
            config.program("fixture").unwrap(),
            &request,
            &control,
            &hooks,
        );
        assert!(reusable);
        assert!(INJECTED.load(Ordering::SeqCst) >= 3);
        assert!(matches!(
            outcome.report,
            BackendReport::Terminated {
                termination: Termination::Exited(ExitReason::Code(0)),
                cleanup: Cleanup::Confirmed,
                ..
            }
        ));
    }

    #[test]
    fn signal_group_and_reap_failures_unconfirm_cleanup_and_quarantine() {
        fn fail_signal(_: &Root) -> io::Result<()> {
            Err(io::Error::from_raw_os_error(libc::EPERM))
        }
        fn fail_reap(_: &mut Root) -> io::Result<Option<ExitStatus>> {
            Err(io::Error::from_raw_os_error(libc::ECHILD))
        }

        let config = UnixBackend::new(
            "fixture".into(),
            std::env::current_exe().unwrap(),
            std::env::current_dir().unwrap(),
            vec![],
        )
        .unwrap();
        let request = Request {
            program: "fixture".into(),
            args: vec!["--list".into()],
            requirements: Requirements::default(),
            limits: Limits::default(),
        }
        .validate()
        .unwrap();
        let token = aer_runtime::CancellationToken::default();
        let control = ExecutionControl::new(Instant::now() + Duration::from_secs(5), &token);

        let signal_hooks = UnixHooks {
            signal_group: fail_signal,
            ..default_hooks()
        };
        #[cfg(target_os = "linux")]
        let (outcome, reusable) = execute_linux_with_hooks(
            config.program("fixture").unwrap(),
            None,
            &request,
            &control,
            &signal_hooks,
        );
        #[cfg(target_os = "macos")]
        let (outcome, reusable) = execute_darwin_with_hooks(
            config.program("fixture").unwrap(),
            &request,
            &control,
            &signal_hooks,
        );
        assert!(!reusable);
        assert!(matches!(
            outcome.report,
            BackendReport::Terminated {
                cleanup: Cleanup::Unconfirmed,
                ..
            }
        ));

        let reap_hooks = UnixHooks {
            reap_root: fail_reap,
            cleanup_grace: Duration::from_millis(50),
            ..default_hooks()
        };
        #[cfg(target_os = "linux")]
        let (outcome, reusable) = execute_linux_with_hooks(
            config.program("fixture").unwrap(),
            None,
            &request,
            &control,
            &reap_hooks,
        );
        #[cfg(target_os = "macos")]
        let (outcome, reusable) = execute_darwin_with_hooks(
            config.program("fixture").unwrap(),
            &request,
            &control,
            &reap_hooks,
        );
        assert!(!reusable);
        assert!(matches!(
            outcome.report,
            BackendReport::Indeterminate { .. }
        ));

        // Cleanup deadline expiration when reap never observes exit status.
        fn never_reap(_: &mut Root) -> io::Result<Option<ExitStatus>> {
            Ok(None)
        }
        let expiry_hooks = UnixHooks {
            reap_root: never_reap,
            cleanup_grace: Duration::from_millis(25),
            ..default_hooks()
        };
        #[cfg(target_os = "linux")]
        let (outcome, reusable) = execute_linux_with_hooks(
            config.program("fixture").unwrap(),
            None,
            &request,
            &control,
            &expiry_hooks,
        );
        #[cfg(target_os = "macos")]
        let (outcome, reusable) = execute_darwin_with_hooks(
            config.program("fixture").unwrap(),
            &request,
            &control,
            &expiry_hooks,
        );
        assert!(!reusable);
        assert!(matches!(
            outcome.report,
            BackendReport::Indeterminate { .. }
        ));
    }
}
