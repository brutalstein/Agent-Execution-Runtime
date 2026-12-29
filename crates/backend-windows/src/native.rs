//! Narrow Win32 boundary. All handles are owned and closed by RAII.
//! The job and explicit handle list are supplied atomically at creation.

use std::{
    ffi::c_void,
    io,
    mem::{size_of, size_of_val},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};

use aer_protocol::ValidatedRequest;
use aer_runtime::{
    BackendReport, CaptureBuffer, Cleanup, ExecutionControl, ExitReason, NotStarted, Output,
    Stream, Termination,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED, GetLastError, HANDLE,
        HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::SECURITY_ATTRIBUTES,
    Storage::FileSystem::ReadFile,
    System::{
        JobObjects::{
            CreateJobObjectW, IsProcessInJob, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
            JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
            JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_JOB_MEMORY,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_UILIMIT_DESKTOP,
            JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
            JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES,
            JOB_OBJECT_UILIMIT_READCLIPBOARD, JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
            JOB_OBJECT_UILIMIT_WRITECLIPBOARD, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
            JobObjectBasicProcessIdList, JobObjectBasicUIRestrictions,
            JobObjectCpuRateControlInformation, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        },
        Memory::{GetProcessHeap, HeapAlloc, HeapFree},
        Pipes::{CreatePipe, PeekNamedPipe},
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
            GetProcessId, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            OpenProcess, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
            PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute,
            WaitForSingleObject,
        },
    },
};

use crate::{JobLimits, config::ApprovedProgram};

const POLL: Duration = Duration::from_millis(2);
const CLEANUP_GRACE: Duration = Duration::from_secs(2);
const CHUNK: usize = 16 * 1024;
// Matches the validated maximum active-process quota. A larger or
// incomplete native list is an evidence failure, never truncated.
const MAX_JOB_MEMBERS: usize = 1024;

#[repr(C)]
struct JobProcessList {
    assigned: u32,
    listed: u32,
    pids: [usize; MAX_JOB_MEMBERS],
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle()
}

fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    };
    let (mut reader, mut writer) = (null_mut(), null_mut());
    // SAFETY: writable handle slots and initialized security attributes.
    if unsafe { CreatePipe(&mut reader, &mut writer, &attributes, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful CreatePipe returned two distinct owned handles.
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(reader),
            OwnedHandle::from_raw_handle(writer),
        )
    })
}

fn noninheritable(handle: &OwnedHandle) -> io::Result<()> {
    // SAFETY: handle is live for the duration of the call.
    if unsafe { SetHandleInformation(raw(handle), HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn new_job(quota: JobLimits) -> io::Result<OwnedHandle> {
    // SAFETY: null attributes and name create an unnamed noninheritable job.
    let handle = unsafe { CreateJobObjectW(null(), null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful creation returned an owned handle.
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    let flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_JOB_MEMORY;
    limits.BasicLimitInformation.LimitFlags = flags;
    limits.BasicLimitInformation.ActiveProcessLimit = quota.active_processes();
    limits.JobMemoryLimit = quota.committed_bytes();
    // SAFETY: initialized limits structure and matching information class.
    if unsafe {
        SetInformationJobObject(
            raw(&job),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut observed = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: matching information class and writable initialized buffer.
    if unsafe {
        QueryInformationJobObject(
            raw(&job),
            JobObjectExtendedLimitInformation,
            (&mut observed as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if observed.BasicLimitInformation.LimitFlags != flags
        || observed.BasicLimitInformation.ActiveProcessLimit != quota.active_processes()
        || observed.JobMemoryLimit != quota.committed_bytes()
    {
        return Err(io::Error::other("job limit readback mismatch"));
    }

    // Defense-in-depth UI restrictions: prevent child processes from reading
    // or mutating the host clipboard, desktop, display settings, or shutdown
    // state. Not a security sandbox.
    let ui_flags = JOB_OBJECT_UILIMIT_DESKTOP
        | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
        | JOB_OBJECT_UILIMIT_EXITWINDOWS
        | JOB_OBJECT_UILIMIT_GLOBALATOMS
        | JOB_OBJECT_UILIMIT_HANDLES
        | JOB_OBJECT_UILIMIT_READCLIPBOARD
        | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
        | JOB_OBJECT_UILIMIT_WRITECLIPBOARD;
    let ui_limits = JOBOBJECT_BASIC_UI_RESTRICTIONS {
        UIRestrictionsClass: ui_flags,
    };
    // SAFETY: initialized UI restriction struct and matching information class.
    if unsafe {
        SetInformationJobObject(
            raw(&job),
            JobObjectBasicUIRestrictions,
            (&ui_limits as *const JOBOBJECT_BASIC_UI_RESTRICTIONS).cast(),
            size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut observed_ui = JOBOBJECT_BASIC_UI_RESTRICTIONS::default();
    // SAFETY: matching information class and writable buffer.
    if unsafe {
        QueryInformationJobObject(
            raw(&job),
            JobObjectBasicUIRestrictions,
            (&mut observed_ui as *mut JOBOBJECT_BASIC_UI_RESTRICTIONS).cast(),
            size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if observed_ui.UIRestrictionsClass != ui_flags {
        return Err(io::Error::other("job UI restriction readback mismatch"));
    }

    if let Some(percent) = quota.cpu_rate_percent() {
        let cpu_flags = JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
        let cpu_rate = percent * 100;
        let mut cpu = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
            ControlFlags: cpu_flags,
            ..Default::default()
        };
        cpu.Anonymous.CpuRate = cpu_rate;
        // SAFETY: initialized CPU rate structure and matching information class.
        if unsafe {
            SetInformationJobObject(
                raw(&job),
                JobObjectCpuRateControlInformation,
                (&cpu as *const JOBOBJECT_CPU_RATE_CONTROL_INFORMATION).cast(),
                size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut observed_cpu = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
        // SAFETY: matching information class and writable buffer.
        if unsafe {
            QueryInformationJobObject(
                raw(&job),
                JobObjectCpuRateControlInformation,
                (&mut observed_cpu as *mut JOBOBJECT_CPU_RATE_CONTROL_INFORMATION).cast(),
                size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: HARD_CAP mode populates the CpuRate union field.
        let observed_rate = unsafe { observed_cpu.Anonymous.CpuRate };
        if observed_cpu.ControlFlags != cpu_flags || observed_rate != cpu_rate {
            return Err(io::Error::other("job CPU rate readback mismatch"));
        }
    }
    Ok(job)
}

struct Attributes<'a> {
    heap: HANDLE,
    ptr: LPPROC_THREAD_ATTRIBUTE_LIST,
    initialized: bool,
    _values: std::marker::PhantomData<&'a [HANDLE]>,
}

impl<'a> Attributes<'a> {
    fn new(handles: &'a [HANDLE], jobs: &'a [HANDLE]) -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: documented size query; null list is intentional.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the process heap is available to this process.
        let heap = unsafe { GetProcessHeap() };
        if heap.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: use Win32 heap allocation to satisfy opaque-list alignment.
        let ptr = unsafe { HeapAlloc(heap, 0, bytes) };
        if ptr.is_null() {
            return Err(io::Error::other("attribute allocation failed"));
        }
        let mut result = Self {
            heap,
            ptr,
            initialized: false,
            _values: std::marker::PhantomData,
        };
        // SAFETY: allocated storage is at least the size returned above.
        if unsafe { InitializeProcThreadAttributeList(result.ptr, 2, 0, &mut bytes) } == 0 {
            return Err(io::Error::last_os_error());
        }
        result.initialized = true;
        for (key, values) in [
            (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles),
            (PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs),
        ] {
            // SAFETY: the list is initialized; both borrowed value arrays
            // outlive this object, including attribute-list deletion.
            if unsafe {
                UpdateProcThreadAttribute(
                    result.ptr,
                    0,
                    key as usize,
                    values.as_ptr().cast::<c_void>(),
                    size_of_val(values),
                    null_mut(),
                    null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(result)
    }
}

impl Drop for Attributes<'_> {
    fn drop(&mut self) {
        // SAFETY: initialized list is deleted once, and its allocation freed
        // once on the same heap. Attribute values are still borrowed.
        unsafe {
            if self.initialized {
                DeleteProcThreadAttributeList(self.ptr);
            }
            HeapFree(self.heap, 0, self.ptr);
        }
    }
}

struct PipeReader {
    handle: OwnedHandle,
    done: bool,
    eof: bool,
}

impl PipeReader {
    fn new(handle: OwnedHandle) -> Self {
        Self {
            handle,
            done: false,
            eof: false,
        }
    }

    fn failed(&mut self) {
        // SAFETY: GetLastError is read immediately after failed Win32 I/O.
        let error = unsafe { GetLastError() };
        self.done = true;
        self.eof = matches!(
            error,
            ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED
        );
    }

    /// Exactly one reader per noninherited handle. Peek first; never wait
    /// for bytes that are not available, even if another process holds a
    /// write end. Read a bounded chunk for fairness and deadline checks.
    fn drain(&mut self, stream: Stream, output: &mut CaptureBuffer) -> bool {
        if self.done {
            return false;
        }
        let mut available = 0;
        // SAFETY: live single-reader handle; only available-byte slot is used.
        if unsafe {
            PeekNamedPipe(
                raw(&self.handle),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        } == 0
        {
            self.failed();
            return false;
        }
        if available == 0 {
            return false;
        }
        let mut bytes = [0u8; CHUNK];
        let mut count = 0;
        // SAFETY: the buffer holds at least the requested bytes; no other
        // reader can consume the available bytes between peek and read.
        if unsafe {
            ReadFile(
                raw(&self.handle),
                bytes.as_mut_ptr(),
                available.min(CHUNK as u32),
                &mut count,
                null_mut(),
            )
        } == 0
        {
            self.failed();
            return false;
        }
        if count == 0 {
            self.done = true;
            return false;
        }
        output.push(stream, &bytes[..count as usize]);
        true
    }
}

struct Child {
    job: OwnedHandle,
    process: OwnedHandle,
    thread: OwnedHandle,
    stdout: PipeReader,
    stderr: PipeReader,
}

fn launch(
    program: &ApprovedProgram,
    job_limits: JobLimits,
    mut command: Vec<u16>,
) -> io::Result<Child> {
    let job = new_job(job_limits)?;
    let (stdin, stdin_writer) = pipe()?;
    let (stdout, stdout_writer) = pipe()?;
    let (stderr, stderr_writer) = pipe()?;
    noninheritable(&stdin_writer)?;
    noninheritable(&stdout)?;
    noninheritable(&stderr)?;
    // The child receives an EOF-only stdin pipe.
    drop(stdin_writer);
    let handles = [raw(&stdin), raw(&stdout_writer), raw(&stderr_writer)];
    let jobs = [raw(&job)];
    let attributes = Attributes::new(&handles, &jobs)?;
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[1];
    startup.StartupInfo.hStdError = handles[2];
    startup.lpAttributeList = attributes.ptr;
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: all UTF-16 inputs are NUL-terminated, command buffer is
    // writable, attributes/handles remain live, and output slot is valid.
    // The child is born in the job before any user-mode code can run.
    if unsafe {
        CreateProcessW(
            program.executable().as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            program.environment().as_ptr().cast(),
            program.cwd().as_ptr(),
            &startup.StartupInfo,
            &mut info,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful creation returned owned process and thread handles.
    let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
    // SAFETY: the primary thread handle is independently owned.
    let thread = unsafe { OwnedHandle::from_raw_handle(info.hThread) };
    drop(attributes);
    drop(stdin);
    drop(stdout_writer);
    drop(stderr_writer);
    Ok(Child {
        job,
        process,
        thread,
        stdout: PipeReader::new(stdout),
        stderr: PipeReader::new(stderr),
    })
}

impl Child {
    fn drain(&mut self, capture: &mut CaptureBuffer) -> bool {
        let stdout = self.stdout.drain(Stream::Stdout, capture);
        let stderr = self.stderr.drain(Stream::Stderr, capture);
        stdout || stderr
    }

    fn streams_done(&self) -> bool {
        self.stdout.done && self.stderr.done
    }

    fn poll_exit(&self) -> io::Result<Option<i32>> {
        // SAFETY: zero-timeout wait on an owned process handle.
        match unsafe { WaitForSingleObject(raw(&self.process), 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                // SAFETY: process is signaled; the code slot is writable.
                if unsafe { GetExitCodeProcess(raw(&self.process), &mut code) } == 0 {
                    Err(io::Error::last_os_error())
                } else {
                    // Preserve all 32 bits of the Windows DWORD exit status.
                    Ok(Some(code as i32))
                }
            }
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn empty_job(&self) -> io::Result<bool> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: initialized matching accounting structure and live job.
        if unsafe {
            QueryInformationJobObject(
                raw(&self.job),
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                null_mut(),
            )
        } == 0
        {
            Err(io::Error::last_os_error())
        } else {
            Ok(info.ActiveProcesses == 0)
        }
    }

    /// Retain handles to the live member snapshot before terminating it.
    /// A PID-list entry alone is not a lifetime witness; verify that an
    /// opened handle is actually associated with this job. Do not send
    /// termination signals using enumerated PIDs.
    fn member_handles(&self) -> io::Result<Vec<OwnedHandle>> {
        let mut list = JobProcessList {
            assigned: 0,
            listed: 0,
            pids: [0; MAX_JOB_MEMBERS],
        };
        // SAFETY: repr(C) buffer has the documented two DWORD header
        // fields followed by pointer-sized process IDs.
        if unsafe {
            QueryInformationJobObject(
                raw(&self.job),
                JobObjectBasicProcessIdList,
                (&mut list as *mut JobProcessList).cast(),
                size_of::<JobProcessList>() as u32,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let count = validate_member_snapshot(&list)?;
        // SAFETY: root handle is owned throughout cleanup.
        let root_pid = unsafe { GetProcessId(raw(&self.process)) };
        if root_pid == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut handles = Vec::with_capacity(count);
        for &pid in &list.pids[..count] {
            let pid = u32::try_from(pid).map_err(io::Error::other)?;
            if pid == root_pid {
                continue;
            }
            if pid == 0 {
                return Err(io::Error::other("invalid job member PID"));
            }
            // SAFETY: read/query and synchronize access only; PID comes
            // from the bounded snapshot of the owned job.
            let handle = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                )
            };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: OpenProcess returned a fresh owned handle.
            let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
            let mut in_job = 0;
            // SAFETY: both handles remain live and the BOOL slot is writable.
            if unsafe { IsProcessInJob(raw(&handle), raw(&self.job), &mut in_job) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if in_job == 0 {
                return Err(io::Error::other(
                    "job member identity could not be verified",
                ));
            }
            handles.push(handle);
        }
        Ok(handles)
    }

    fn cleanup(&mut self, capture: &mut CaptureBuffer) -> Cleanup {
        let until = Instant::now() + CLEANUP_GRACE;
        let members = self.member_handles();
        let mut terminate_ok = true;
        if !matches!(self.empty_job(), Ok(true)) {
            // SAFETY: terminate only processes assigned to our unnamed job.
            // KILL_ON_JOB_CLOSE remains the last-resort RAII guard.
            if unsafe { TerminateJobObject(raw(&self.job), 1) } == 0
                && !matches!(self.empty_job(), Ok(true))
            {
                terminate_ok = false;
            }
        }
        loop {
            let progressed = self.drain(capture);
            let empty = matches!(self.empty_job(), Ok(true));
            let exited = matches!(self.poll_exit(), Ok(Some(_)));
            let observed_members_exited = members.as_ref().is_ok_and(|handles| {
                handles.iter().all(|handle| {
                    // SAFETY: retained live handle, nonblocking wait.
                    unsafe { WaitForSingleObject(raw(handle), 0) == WAIT_OBJECT_0 }
                })
            });
            if terminate_ok && empty && exited && observed_members_exited && self.streams_done() {
                return Cleanup::Confirmed;
            }
            if Instant::now() >= until {
                return if terminate_ok && empty && exited && observed_members_exited {
                    Cleanup::Confirmed
                } else {
                    Cleanup::Unconfirmed
                };
            }
            if !progressed {
                thread::sleep(POLL);
            }
        }
    }
}

fn validate_member_snapshot(list: &JobProcessList) -> io::Result<usize> {
    let count = list.listed as usize;
    if count > MAX_JOB_MEMBERS || list.assigned != list.listed {
        return Err(io::Error::other("incomplete job member snapshot"));
    }
    Ok(count)
}

fn stop_intent(control: &ExecutionControl<'_>) -> Option<Termination> {
    if control.is_cancelled() {
        Some(Termination::Cancelled)
    } else if control.deadline_elapsed() {
        Some(Termination::TimedOut)
    } else {
        None
    }
}

pub(crate) fn execute(
    program: &ApprovedProgram,
    job_limits: JobLimits,
    request: &ValidatedRequest,
    control: &ExecutionControl<'_>,
) -> BackendReport {
    let Ok(mut capture) = CaptureBuffer::new(request.limits().output_bytes) else {
        return BackendReport::NotStarted(NotStarted::SpawnFailed);
    };
    let Ok(command) = program.command_line(request.args()) else {
        return BackendReport::NotStarted(NotStarted::SpawnFailed);
    };
    if let Some(stop) = stop_intent(control) {
        return BackendReport::NotStarted(match stop {
            Termination::Cancelled => NotStarted::Cancelled,
            Termination::TimedOut => NotStarted::DeadlineElapsed,
            Termination::Exited(_) => unreachable!(),
        });
    }
    let Ok(mut child) = launch(program, job_limits, command) else {
        return BackendReport::NotStarted(NotStarted::SpawnFailed);
    };
    let termination = if let Some(stop) = stop_intent(control) {
        Some(stop)
    // SAFETY: the primary thread is owned and initially suspended.
    } else if unsafe { ResumeThread(raw(&child.thread)) } != 1 {
        None
    } else {
        loop {
            let progressed = child.drain(&mut capture);
            // Observed exit wins an exit-vs-stop race. This does not claim
            // an exact OS exit timestamp, just the observation ordering.
            match child.poll_exit() {
                Ok(Some(code)) => break Some(Termination::Exited(ExitReason::Code(code))),
                Err(_) => break None,
                Ok(None) => {}
            }
            if let Some(stop) = stop_intent(control) {
                break Some(stop);
            }
            if !progressed {
                let remaining = control.remaining();
                if !remaining.is_zero() {
                    thread::sleep(POLL.min(remaining));
                }
            }
        }
    };
    let cleanup = child.cleanup(&mut capture);
    let output = Output::Captured(capture.finish(child.stdout.eof && child.stderr.eof));
    match termination {
        Some(termination) => BackendReport::Terminated {
            termination,
            cleanup,
            output,
        },
        None => BackendReport::Indeterminate { output },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_object_applies_and_reads_back_all_hardening_and_cpu_caps() {
        let base = JobLimits::new(8, 128 * 1024 * 1024).unwrap();
        assert!(new_job(base).is_ok());
        for percent in [1, 25, 100] {
            let capped = base.with_cpu_rate_percent(percent).unwrap();
            assert!(new_job(capped).is_ok(), "cpu cap {percent}% failed");
        }
    }

    #[test]
    fn incomplete_or_oversized_member_snapshot_is_rejected() {
        let mut list = JobProcessList {
            assigned: 2,
            listed: 1,
            pids: [0; MAX_JOB_MEMBERS],
        };
        assert!(validate_member_snapshot(&list).is_err());
        list.assigned = (MAX_JOB_MEMBERS + 1) as u32;
        list.listed = (MAX_JOB_MEMBERS + 1) as u32;
        assert!(validate_member_snapshot(&list).is_err());
        list.assigned = 2;
        list.listed = 2;
        assert_eq!(validate_member_snapshot(&list).unwrap(), 2);
    }
}
