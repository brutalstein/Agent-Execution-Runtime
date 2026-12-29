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
#[cfg(target_os = "macos")]
use darwin::{NativeChild, launch};

use aer_protocol::ValidatedRequest;
use aer_runtime::{
    BackendReport, CaptureBuffer, Cleanup, ExecutionControl, ExitReason, NotStarted, Output,
    Stream, Termination,
};

use crate::config::ApprovedProgram;
#[cfg(target_os = "linux")]
use crate::config::ResourceGroupConfig;

const POLL: Duration = Duration::from_millis(2);
const GRACE: Duration = Duration::from_secs(2);
const CHUNK: usize = 16 * 1024;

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
fn launch(
    program: &ApprovedProgram,
    request: &ValidatedRequest,
    cgroup: Option<aer_linux_resources::Attachment>,
) -> io::Result<NativeChild> {
    launch_with_hooks(program, request, cgroup, descriptor_boundary, attach_cgroup)
}

#[cfg(target_os = "linux")]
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

fn nonblocking(fd: &impl AsRawFd) -> io::Result<()> {
    // SAFETY: borrowed fd is live; F_GETFL takes no third argument.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: F_SETFL receives an integer flag word for the same live fd.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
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
    fn new(reader: R) -> io::Result<Self> {
        nonblocking(&reader)?;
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
        thread::sleep(max_wait);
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

#[cfg(target_os = "linux")]
struct ResourceScope(Option<aer_linux_resources::Group>);

#[cfg(target_os = "linux")]
impl ResourceScope {
    fn prepare(
        config: Option<&ResourceGroupConfig>,
    ) -> Result<(Self, Option<aer_linux_resources::Attachment>), bool> {
        let Some(config) = config else {
            return Ok((Self(None), None));
        };
        let Ok(mut group) = aer_linux_resources::Group::create(&config.parent, config.limits)
        else {
            return Err(true);
        };
        let Ok(attachment) = group.prepare_attachment() else {
            let reusable = group.remove().is_ok();
            return Err(reusable);
        };
        Ok((Self(Some(group)), Some(attachment)))
    }

    fn kill_members(&self) -> bool {
        self.0.as_ref().is_none_or(|g| g.kill_members().is_ok())
    }

    fn is_empty(&self) -> bool {
        self.0
            .as_ref()
            .is_none_or(|g| matches!(g.populated(), Ok(false)))
    }

    fn cleanup_after_spawn_failure(self) -> bool {
        let Some(group) = self.0 else {
            return true;
        };
        matches!(group.wait_empty(GRACE), Ok(true)) && group.remove().is_ok()
    }

    fn finalize(self, empty_observed: bool) -> bool {
        let Some(group) = self.0 else {
            return true;
        };
        empty_observed && group.remove().is_ok()
    }
}

#[cfg(target_os = "macos")]
struct ResourceScope;

#[cfg(target_os = "macos")]
impl ResourceScope {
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
) -> (BackendReport, bool) {
    let Ok(capture) = CaptureBuffer::new(request.limits().output_bytes) else {
        return (BackendReport::NotStarted(NotStarted::SpawnFailed), true);
    };
    if let Some(intent) = stop(control) {
        let reason = if intent == Termination::Cancelled {
            NotStarted::Cancelled
        } else {
            NotStarted::DeadlineElapsed
        };
        return (BackendReport::NotStarted(reason), true);
    }
    let (scope, attachment) = match ResourceScope::prepare(resource_group) {
        Ok(prepared) => prepared,
        Err(reusable) => return (BackendReport::NotStarted(NotStarted::SpawnFailed), reusable),
    };
    let child = match launch(program, request, attachment) {
        Ok(child) => child,
        Err(_) => {
            if scope.cleanup_after_spawn_failure() {
                return (BackendReport::NotStarted(NotStarted::SpawnFailed), true);
            }
            return (
                BackendReport::Indeterminate {
                    output: Output::Unavailable,
                },
                false,
            );
        }
    };
    supervise(child, scope, capture, control)
}

#[cfg(target_os = "macos")]
pub(crate) fn execute(
    program: &ApprovedProgram,
    request: &ValidatedRequest,
    control: &ExecutionControl<'_>,
) -> (BackendReport, bool) {
    let Ok(capture) = CaptureBuffer::new(request.limits().output_bytes) else {
        return (BackendReport::NotStarted(NotStarted::SpawnFailed), true);
    };
    if let Some(intent) = stop(control) {
        let reason = if intent == Termination::Cancelled {
            NotStarted::Cancelled
        } else {
            NotStarted::DeadlineElapsed
        };
        return (BackendReport::NotStarted(reason), true);
    }
    let Ok(child) = launch(program, request) else {
        return (BackendReport::NotStarted(NotStarted::SpawnFailed), true);
    };
    supervise(child, ResourceScope, capture, control)
}

fn supervise(
    child: NativeChild,
    scope: ResourceScope,
    mut capture: CaptureBuffer,
    control: &ExecutionControl<'_>,
) -> (BackendReport, bool) {
    let mut root = Root::new(child);
    let child = root.child.as_mut().expect("fresh owned root");
    let stdout = child.stdout.take().and_then(|pipe| Pipe::new(pipe).ok());
    let stderr = child.stderr.take().and_then(|pipe| Pipe::new(pipe).ok());
    let (Some(mut stdout), Some(mut stderr)) = (stdout, stderr) else {
        // Root's drop and cgroup kill own cleanup; never report success.
        let _ = scope.kill_members();
        return (
            BackendReport::Indeterminate {
                output: Output::Unavailable,
            },
            false,
        );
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

    let may_verify_cleanup = root.signal_group().is_ok();
    let cgroup_killed = scope.kill_members();
    let until = Instant::now() + GRACE;
    let mut status = None;
    let mut absent = false;
    let mut cgroup_empty = false;
    loop {
        let progressed =
            stdout.drain(Stream::Stdout, &mut capture) | stderr.drain(Stream::Stderr, &mut capture);
        if status.is_none() {
            match root.reap() {
                Ok(observed) => status = observed,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        if status.is_some() {
            absent = root.group_absent();
            cgroup_empty = scope.is_empty();
        }
        if absent && cgroup_empty && stdout.done && stderr.done {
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
    (report, confirmed && termination.is_some())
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
    }
}
