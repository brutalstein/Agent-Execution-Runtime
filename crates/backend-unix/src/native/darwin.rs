//! Darwin launch path. No parent cwd mutation or post-fork Rust callback.
//! The kernel creates a session and closes all non-allowlisted descriptors.

use std::{
    ffi::CString,
    io::{self, PipeReader, PipeWriter},
    mem::MaybeUninit,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, process::ExitStatusExt},
    },
    process::ExitStatus,
    ptr,
};

use aer_protocol::ValidatedRequest;
use aer_runtime::{ExecutionControl, NotStarted};

use crate::config::ApprovedProgram;

// Apple's public Darwin sys/spawn.h defines SETSID as 0x0400.
// libc 0.2.192 does not export this Darwin constant.
const SPAWN_SETSID: libc::c_short = 0x0400;
const REQUIRED_FLAGS: libc::c_short = SPAWN_SETSID
    | libc::POSIX_SPAWN_CLOEXEC_DEFAULT as libc::c_short
    | libc::POSIX_SPAWN_SETSIGDEF as libc::c_short;

fn check(code: libc::c_int) -> io::Result<()> {
    // POSIX spawn APIs return errno directly, not via last_os_error.
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code))
    }
}

struct Attributes(libc::posix_spawnattr_t);

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut raw = MaybeUninit::uninit();
        // SAFETY: init writes the opaque attribute handle on success.
        check(unsafe { libc::posix_spawnattr_init(raw.as_mut_ptr()) })?;
        // SAFETY: the successful init established the handle.
        let mut attrs = Self(unsafe { raw.assume_init() });
        let mut defaults = MaybeUninit::uninit();
        // SAFETY: sigemptyset initializes the writable signal set.
        if unsafe { libc::sigemptyset(defaults.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the signal set was initialized above.
        let mut defaults = unsafe { defaults.assume_init() };
        // Match Rust's ordinary child SIGPIPE reset; other signal masks
        // and inherited ignored dispositions remain host-controlled.
        // SAFETY: valid initialized set and supported signal number.
        if unsafe { libc::sigaddset(&mut defaults, libc::SIGPIPE) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: initialized attributes and signal set.
        check(unsafe { libc::posix_spawnattr_setsigdefault(&mut attrs.0, &defaults) })?;
        // SAFETY: initialized attributes and public Darwin flag bits.
        check(unsafe { libc::posix_spawnattr_setflags(&mut attrs.0, REQUIRED_FLAGS) })?;
        let mut observed = 0;
        // SAFETY: live attributes and writable short.
        check(unsafe { libc::posix_spawnattr_getflags(&attrs.0, &mut observed) })?;
        if observed != REQUIRED_FLAGS {
            return Err(io::Error::other("required spawn flags not retained"));
        }
        Ok(attrs)
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: successful initialization is destroyed exactly once.
        unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
    }
}

struct FileActions(libc::posix_spawn_file_actions_t);

impl FileActions {
    fn new() -> io::Result<Self> {
        let mut raw = MaybeUninit::uninit();
        // SAFETY: init writes the opaque file-action handle on success.
        check(unsafe { libc::posix_spawn_file_actions_init(raw.as_mut_ptr()) })?;
        // SAFETY: the successful init established the handle.
        Ok(Self(unsafe { raw.assume_init() }))
    }

    fn configure(
        &mut self,
        cwd: &CString,
        stdout: &PipeWriter,
        stderr: &PipeWriter,
    ) -> io::Result<()> {
        // The _np API is available on the tested macOS 15 deployment.
        // SAFETY: initialized actions and a live NUL-terminated cwd.
        check(unsafe { libc::posix_spawn_file_actions_addchdir_np(&mut self.0, cwd.as_ptr()) })?;
        // SAFETY: initialized actions and static NUL-terminated path.
        check(unsafe {
            libc::posix_spawn_file_actions_addopen(
                &mut self.0,
                libc::STDIN_FILENO,
                c"/dev/null".as_ptr(),
                libc::O_RDONLY,
                0,
            )
        })?;
        for (writer, target) in [(stdout, libc::STDOUT_FILENO), (stderr, libc::STDERR_FILENO)] {
            let source = writer.as_raw_fd();
            // Sources are distinct, above stderr and owned until spawn.
            // SAFETY: valid file action handle and descriptor numbers.
            check(unsafe { libc::posix_spawn_file_actions_adddup2(&mut self.0, source, target) })?;
            // Explicitly close the temporary source in the child; only
            // the destination descriptor is intended to survive.
            // SAFETY: the source remains live in the parent until spawn.
            check(unsafe { libc::posix_spawn_file_actions_addclose(&mut self.0, source) })?;
        }
        Ok(())
    }
}

impl Drop for FileActions {
    fn drop(&mut self) {
        // SAFETY: initialized actions are destroyed exactly once.
        unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
    }
}

fn checked_pipe() -> io::Result<(PipeReader, PipeWriter)> {
    let (reader, writer) = io::pipe()?;
    for fd in [reader.as_raw_fd(), writer.as_raw_fd()] {
        // Refuse a host with missing standard descriptors rather than
        // risk ordered file-action aliasing of one of our pipe ends.
        if fd <= libc::STDERR_FILENO {
            return Err(io::Error::other("host standard descriptors must be open"));
        }
        // SAFETY: owned live descriptor; F_GETFD takes no third argument.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags == -1 {
            return Err(io::Error::last_os_error());
        }
        if flags & libc::FD_CLOEXEC == 0 {
            return Err(io::Error::other("parent pipe lacks close-on-exec"));
        }
    }
    Ok((reader, writer))
}

/// Darwin owns a direct child PID and its two read ends. As on Linux,
/// Root exclusively owns waits and never signals after reaping.
pub(super) struct NativeChild {
    pid: libc::pid_t,
    pub(super) stdout: Option<PipeReader>,
    pub(super) stderr: Option<PipeReader>,
}

impl NativeChild {
    pub(super) fn id(&self) -> u32 {
        self.pid as u32
    }

    fn wait_pid(&mut self, flags: libc::c_int) -> io::Result<Option<ExitStatus>> {
        if self.pid <= 1 {
            return Err(io::Error::other("invalid owned child PID"));
        }
        loop {
            let mut status = 0;
            // SAFETY: positive exclusively owned child PID and writable status.
            let result = unsafe { libc::waitpid(self.pid, &mut status, flags) };
            if result == self.pid {
                self.pid = 0;
                return Ok(Some(ExitStatus::from_raw(status)));
            }
            if result == 0 {
                return Ok(None);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.wait_pid(libc::WNOHANG)
    }

    pub(super) fn wait(&mut self) -> io::Result<ExitStatus> {
        loop {
            match self.wait_pid(0) {
                Ok(Some(status)) => return Ok(status),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
                Ok(None) => return Err(io::Error::other("blocking wait returned no status")),
            }
        }
    }
}

fn pointers(strings: &[CString]) -> Vec<*mut libc::c_char> {
    strings
        .iter()
        .map(|value| value.as_ptr().cast_mut())
        .chain([ptr::null_mut()])
        .collect()
}

pub(super) enum DarwinLaunch {
    Spawned(NativeChild),
    Stopped(NotStarted),
    Failed,
}

pub(super) fn launch_with_hook(
    program: &ApprovedProgram,
    request: &ValidatedRequest,
    control: &ExecutionControl<'_>,
    before_spawn: &dyn Fn(&ExecutionControl<'_>),
) -> DarwinLaunch {
    let Ok(cwd) = CString::new(program.cwd().as_os_str().as_bytes()) else {
        return DarwinLaunch::Failed;
    };
    let mut args = vec![program.executable().clone()];
    for arg in request.args() {
        let Ok(value) = CString::new(arg.as_bytes()) else {
            return DarwinLaunch::Failed;
        };
        args.push(value);
    }
    let argv = pointers(&args);
    let environment = pointers(program.environment());
    let Ok((stdout, stdout_writer)) = checked_pipe() else {
        return DarwinLaunch::Failed;
    };
    let Ok((stderr, stderr_writer)) = checked_pipe() else {
        return DarwinLaunch::Failed;
    };
    let Ok(attrs) = Attributes::new() else {
        return DarwinLaunch::Failed;
    };
    let Ok(mut actions) = FileActions::new() else {
        return DarwinLaunch::Failed;
    };
    if actions
        .configure(&cwd, &stdout_writer, &stderr_writer)
        .is_err()
    {
        return DarwinLaunch::Failed;
    }

    // Recheck cancellation and deadline after pipe/attribute/file-action
    // preparation and immediately before posix_spawn.
    before_spawn(control);
    if control.is_cancelled() {
        return DarwinLaunch::Stopped(NotStarted::Cancelled);
    }
    if control.deadline_elapsed() {
        return DarwinLaunch::Stopped(NotStarted::DeadlineElapsed);
    }

    let mut pid = 0;
    // SAFETY: all strings and NULL-terminated pointer arrays are valid
    // until the synchronous call returns. POSIX argv/envp pointers have
    // mutable historical types but posix_spawn does not mutate strings.
    // The actions/attributes are live; writers remain owned. Use the
    // exact absolute path, not posix_spawnp or a shell fallback.
    if check(unsafe {
        libc::posix_spawn(
            &mut pid,
            program.executable().as_ptr(),
            &actions.0,
            &attrs.0,
            argv.as_ptr(),
            environment.as_ptr(),
        )
    })
    .is_err()
    {
        return DarwinLaunch::Failed;
    }

    // No fallible setup remains between successful launch and handing
    // ownership to Root. Dropping the parent writers permits EOF.
    DarwinLaunch::Spawned(NativeChild {
        pid,
        stdout: Some(stdout),
        stderr: Some(stderr),
    })
}

#[cfg(test)]
pub(super) fn launch(
    program: &ApprovedProgram,
    request: &ValidatedRequest,
) -> io::Result<NativeChild> {
    let cwd = CString::new(program.cwd().as_os_str().as_bytes()).map_err(io::Error::other)?;
    let mut args = vec![program.executable().clone()];
    for arg in request.args() {
        args.push(CString::new(arg.as_bytes()).map_err(io::Error::other)?);
    }
    let argv = pointers(&args);
    let environment = pointers(program.environment());
    let (stdout, stdout_writer) = checked_pipe()?;
    let (stderr, stderr_writer) = checked_pipe()?;
    let attrs = Attributes::new()?;
    let mut actions = FileActions::new()?;
    actions.configure(&cwd, &stdout_writer, &stderr_writer)?;
    let mut pid = 0;
    check(unsafe {
        libc::posix_spawn(
            &mut pid,
            program.executable().as_ptr(),
            &actions.0,
            &attrs.0,
            argv.as_ptr(),
            environment.as_ptr(),
        )
    })?;
    Ok(NativeChild {
        pid,
        stdout: Some(stdout),
        stderr: Some(stderr),
    })
}
