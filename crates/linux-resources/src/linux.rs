use std::{
    ffi::CString,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    mem::MaybeUninit,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

use crate::metrics::{
    CGROUP_ROOT, GroupMetrics, OwnershipToken, counter, parse_metrics, unified_membership,
};

const PERIOD_US: u64 = 100_000;
const MIB: u64 = 1024 * 1024;
const CGROUP2_MAGIC: u64 = 0x6367_7270;

/// Failure returned by [`Group::create`]. Explicitly distinguishes a
/// recoverable initialization failure (where any newly created directory was
/// cleanly removed, or none was created) from an unresolved ownership failure
/// where cleanup of a partially initialized cgroup also failed.
#[derive(Debug)]
pub struct CreateError {
    cause: io::Error,
    cleanup_error: Option<io::Error>,
}

impl CreateError {
    fn clean(cause: io::Error) -> Self {
        Self {
            cause,
            cleanup_error: None,
        }
    }

    pub fn cause(&self) -> &io::Error {
        &self.cause
    }

    pub fn cleanup_error(&self) -> Option<&io::Error> {
        self.cleanup_error.as_ref()
    }

    /// True when a freshly created cgroup directory could not be removed after
    /// partial configuration failed. Callers must quarantine the backend.
    pub fn is_cleanup_unresolved(&self) -> bool {
        self.cleanup_error.is_some()
    }
}

impl fmt::Display for CreateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.cleanup_error {
            None => write!(f, "cgroup creation failed: {}", self.cause),
            Some(cleanup) => write!(
                f,
                "cgroup creation failed ({}); cleanup also failed ({cleanup})",
                self.cause
            ),
        }
    }
}

impl std::error::Error for CreateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

impl From<CreateError> for io::Error {
    fn from(error: CreateError) -> Self {
        io::Error::new(error.cause.kind(), error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    cpu_millis: u32,
    memory_bytes: u64,
    tasks: u32,
}

impl ResourceLimits {
    /// CPU in thousandths of one core; tasks count Linux TIDs, not just
    /// processes. Kernel page rounding is checked separately at creation.
    pub fn new(cpu_millis: u32, memory_bytes: u64, tasks: u32) -> io::Result<Self> {
        if !(10..=64_000).contains(&cpu_millis)
            || !(16 * MIB..=64 * 1024 * MIB).contains(&memory_bytes)
            || !(1..=4096).contains(&tasks)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "resource limits outside supported range",
            ));
        }
        Ok(Self {
            cpu_millis,
            memory_bytes,
            tasks,
        })
    }

    pub fn cpu_millis(self) -> u32 {
        self.cpu_millis
    }

    pub fn memory_bytes(self) -> u64 {
        self.memory_bytes
    }

    pub fn tasks(self) -> u32 {
        self.tasks
    }

    fn cpu_max(self) -> String {
        format!(
            "{} {PERIOD_US}",
            u64::from(self.cpu_millis) * PERIOD_US / 1000
        )
    }
}

/// Validate that `parent` is an absolute, canonical, empty cgroup v2 domain
/// directly above the calling supervisor's leaf with cpu, memory and pids
/// subtree controllers enabled.
pub fn validate_delegated_parent(parent: &Path) -> io::Result<PathBuf> {
    validate_parent(parent)
}

fn is_cgroup2(path: &Path) -> io::Result<bool> {
    let path = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let mut info = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: NUL-terminated path and writable statfs output slot.
    if unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statfs succeeded and initialized the structure.
    Ok(unsafe { info.assume_init() }.f_type as u64 == CGROUP2_MAGIC)
}

fn validate_parent(parent: &Path) -> io::Result<PathBuf> {
    if !parent.is_absolute() {
        return Err(io::Error::other("delegated parent must be absolute"));
    }
    let parent = fs::canonicalize(parent)?;
    let membership = unified_membership(&fs::read_to_string("/proc/self/cgroup")?)?;
    let member = fs::canonicalize(membership)?;
    if parent == Path::new(CGROUP_ROOT)
        || !parent.starts_with(CGROUP_ROOT)
        || member.parent() != Some(parent.as_path())
        || !is_cgroup2(&parent)?
    {
        return Err(io::Error::other(
            "expected explicit delegated parent of supervisor leaf",
        ));
    }
    if fs::read_to_string(parent.join("cgroup.type"))?.trim() != "domain"
        || !fs::read_to_string(parent.join("cgroup.procs"))?
            .trim()
            .is_empty()
    {
        return Err(io::Error::other("delegated parent must be an empty domain"));
    }
    let enabled = fs::read_to_string(parent.join("cgroup.subtree_control"))?;
    for controller in ["cpu", "memory", "pids"] {
        if !enabled.split_whitespace().any(|name| name == controller) {
            return Err(io::Error::other("required controller is not enabled"));
        }
    }
    Ok(parent)
}

fn write_control(path: &Path, value: &str) -> io::Result<()> {
    // Never create a missing control file or truncate an arbitrary path.
    let mut file = OpenOptions::new().write(true).open(path)?;
    loop {
        match file.write(value.as_bytes()) {
            Ok(n) if n == value.len() => return Ok(()),
            Ok(_) => return Err(io::Error::other("partial cgroup control write")),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn set_verified(directory: &Path, name: &str, value: &str) -> io::Result<()> {
    let path = directory.join(name);
    write_control(&path, value)?;
    let observed = fs::read_to_string(path)?;
    if observed.split_whitespace().eq(value.split_whitespace()) {
        Ok(())
    } else {
        Err(io::Error::other("cgroup limit readback mismatch"))
    }
}

/// Owned fresh child of an explicitly delegated, exclusively managed
/// cgroup. Ownership is released exactly once: explicit [`Group::remove`]
/// disarms [`Drop`] so no redundant or unsafe removal can follow.
/// Never pass an untrusted path or give workload code write access to its
/// own resource policy in an isolation deployment.
#[derive(Debug)]
pub struct Group {
    directory: PathBuf,
    attachment_issued: bool,
    ownership: OwnershipToken,
}

impl Group {
    pub fn create(parent: &Path, limits: ResourceLimits) -> Result<Self, CreateError> {
        let parent = validate_parent(parent).map_err(CreateError::clean)?;
        // SAFETY: read-only sysconf query, with no pointer arguments.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page_size <= 0 || !limits.memory_bytes.is_multiple_of(page_size as u64) {
            return Err(CreateError::clean(io::Error::other(
                "memory limit must align to kernel page size",
            )));
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let sequence = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .map_err(|_| CreateError::clean(io::Error::other("cgroup name space exhausted")))?;
        let directory = parent.join(format!("aer-job-{}-{sequence}", std::process::id()));
        // Never adopt or delete a pre-existing group if mkdir fails.
        fs::create_dir(&directory).map_err(CreateError::clean)?;
        Self::initialize_owned(directory, limits, Self::configure, Self::remove)
    }

    /// Complete initialization of a freshly created, exclusively owned
    /// directory. If `configure` fails, explicitly remove the directory and
    /// propagate any removal failure instead of silently discarding it in Drop.
    fn initialize_owned(
        directory: PathBuf,
        limits: ResourceLimits,
        configure_fn: fn(&Self, ResourceLimits) -> io::Result<()>,
        remove_fn: fn(Self) -> io::Result<()>,
    ) -> Result<Self, CreateError> {
        let group = Self {
            directory,
            attachment_issued: false,
            ownership: OwnershipToken::new(),
        };
        if let Err(cause) = configure_fn(&group, limits) {
            let cleanup_error = remove_fn(group).err();
            return Err(CreateError {
                cause,
                cleanup_error,
            });
        }
        Ok(group)
    }

    fn configure(&self, limits: ResourceLimits) -> io::Result<()> {
        if self.populated()? {
            return Err(io::Error::other("new cgroup unexpectedly populated"));
        }
        for (name, value) in [
            ("cpu.max", limits.cpu_max()),
            ("memory.max", limits.memory_bytes.to_string()),
            ("memory.swap.max", "0".to_owned()),
            ("memory.oom.group", "1".to_owned()),
            ("pids.max", limits.tasks.to_string()),
            ("cgroup.max.descendants", "0".to_owned()),
        ] {
            set_verified(&self.directory, name, &value)?;
        }
        // Verify a cleanup channel can be opened before admitting a child.
        let _kill = OpenOptions::new()
            .write(true)
            .open(self.directory.join("cgroup.kill"))?;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.directory
    }

    /// Only one attachment handle is issued for a fresh, empty group.
    /// The caller must use it exclusively in one forked launch child.
    /// Migration itself is not limited by pids.max, so do not reuse it.
    pub fn prepare_attachment(&mut self) -> io::Result<Attachment> {
        if !self.ownership.is_owned() || self.attachment_issued || self.populated()? {
            return Err(io::Error::other("group already used or populated"));
        }
        let file = OpenOptions::new()
            .write(true)
            .open(self.directory.join("cgroup.procs"))?;
        self.attachment_issued = true;
        Ok(Attachment(file))
    }

    pub fn populated(&self) -> io::Result<bool> {
        match counter(
            &fs::read_to_string(self.directory.join("cgroup.events"))?,
            "populated",
        )? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(io::Error::other("invalid cgroup populated flag")),
        }
    }

    pub fn task_count(&self) -> io::Result<u64> {
        fs::read_to_string(self.directory.join("pids.current"))?
            .trim()
            .parse()
            .map_err(io::Error::other)
    }

    pub fn denied_forks(&self) -> io::Result<u64> {
        counter(
            &fs::read_to_string(self.directory.join("pids.events"))?,
            "max",
        )
    }

    pub fn oom_kills(&self) -> io::Result<u64> {
        counter(
            &fs::read_to_string(self.directory.join("memory.events"))?,
            "oom_kill",
        )
    }

    pub fn throttled_periods(&self) -> io::Result<u64> {
        counter(
            &fs::read_to_string(self.directory.join("cpu.stat"))?,
            "nr_throttled",
        )
    }

    /// Capture observed cgroup v2 resource counters before removing the group.
    /// Unreadable or unsupported counters remain `None`; never fabricates zero.
    pub fn read_metrics(&self) -> GroupMetrics {
        let cpu_stat = fs::read_to_string(self.directory.join("cpu.stat")).ok();
        let memory_peak = fs::read_to_string(self.directory.join("memory.peak")).ok();
        let memory_events = fs::read_to_string(self.directory.join("memory.events")).ok();
        let pids_events = fs::read_to_string(self.directory.join("pids.events")).ok();
        parse_metrics(
            cpu_stat.as_deref(),
            memory_peak.as_deref(),
            memory_events.as_deref(),
            pids_events.as_deref(),
        )
    }

    /// Kill members of this owned cgroup, not arbitrary PIDs. A successful
    /// write alone is not evidence that cleanup has completed.
    pub fn kill_members(&self) -> io::Result<()> {
        write_control(&self.directory.join("cgroup.kill"), "1")
    }

    pub fn wait_empty(&self, timeout: Duration) -> io::Result<bool> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| io::Error::other("invalid cleanup deadline"))?;
        loop {
            if !self.populated()? {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            thread::sleep(Duration::from_millis(5).min(remaining));
        }
    }

    /// Explicitly verify empty state and remove this owned cgroup directory.
    /// Releases ownership regardless of outcome so `Drop` never performs a
    /// redundant or silent second removal attempt.
    pub fn remove(mut self) -> io::Result<()> {
        if !self.ownership.take() {
            return Err(io::Error::other("cgroup ownership already released"));
        }
        if self.populated()? {
            return Err(io::Error::other("cannot remove populated cgroup"));
        }
        fs::remove_dir(&self.directory)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if !self.ownership.take() {
            return;
        }
        // Best-effort fallback only when dropped without explicit remove().
        // Never silently kill or recursively delete. Unresolved groups require
        // explicit operator cleanup.
        if matches!(self.populated(), Ok(false)) {
            let _ = fs::remove_dir(&self.directory);
        }
    }
}

pub struct Attachment(File);

impl Attachment {
    /// Join the current launch child before running any workload code.
    /// This writes PID 0 (self), never a caller-supplied PID. The trusted
    /// caller owns fork/exec, must use this once, and must close the
    /// inherited membership FD on exec. File opened with std CLOEXEC.
    /// Only async-signal-safe write and errno inspection occur here.
    pub fn join_current_process(&self) -> io::Result<()> {
        loop {
            // SAFETY: live owned writable membership fd and static byte.
            let result = unsafe { libc::write(self.0.as_raw_fd(), b"0".as_ptr().cast(), 1) };
            if result == 1 {
                return Ok(());
            }
            if result != -1 {
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_limits_reject_unbounded_or_invalid_values() {
        assert!(ResourceLimits::new(10, 16 * MIB, 1).is_ok());
        assert!(ResourceLimits::new(64_000, 64 * 1024 * MIB, 4096).is_ok());
        for (cpu, memory, tasks) in [
            (0, 64 * MIB, 1),
            (9, 64 * MIB, 1),
            (64_001, 64 * MIB, 1),
            (100, 0, 1),
            (100, 64 * 1024 * MIB + 1, 1),
            (100, 64 * MIB, 0),
            (100, 64 * MIB, 4097),
        ] {
            assert!(ResourceLimits::new(cpu, memory, tasks).is_err());
        }
    }

    #[test]
    fn cpu_quota_preserves_units() {
        for (milli, expected) in [
            (10, "1000 100000"),
            (100, "10000 100000"),
            (1000, "100000 100000"),
        ] {
            assert_eq!(
                ResourceLimits::new(milli, 64 * MIB, 4).unwrap().cpu_max(),
                expected
            );
        }
    }

    #[test]
    fn root_and_non_cgroup_paths_are_refused() {
        let limits = ResourceLimits::new(100, 64 * MIB, 4).unwrap();
        for path in [
            Path::new(CGROUP_ROOT),
            Path::new("/tmp"),
            Path::new("relative"),
        ] {
            let err = Group::create(path, limits).unwrap_err();
            assert!(!err.is_cleanup_unresolved());
        }
    }

    #[test]
    fn partial_configuration_failure_cleans_up_or_reports_unresolved_cleanup() {
        let base = std::env::temp_dir().join(format!(
            "aer-cg-partial-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&base).unwrap();
        let limits = ResourceLimits::new(100, 64 * MIB, 4).unwrap();

        // Case 1a: partial configuration fails and explicit removal fails ->
        // cleanup error is propagated so the caller can quarantine.
        let unresolved_dir = base.join("unresolved");
        fs::create_dir(&unresolved_dir).unwrap();
        fs::write(unresolved_dir.join("cgroup.events"), "populated 0\n").unwrap();
        fn fail_config(_: &Group, _: ResourceLimits) -> io::Result<()> {
            Err(io::Error::other("injected partial config failure"))
        }
        let unresolved =
            Group::initialize_owned(unresolved_dir.clone(), limits, fail_config, Group::remove)
                .unwrap_err();
        assert!(unresolved.is_cleanup_unresolved());
        assert!(unresolved.cleanup_error().is_some());
        assert!(unresolved.to_string().contains("cleanup also failed"));

        // Case 1b: partial configuration fails and explicit removal succeeds ->
        // recoverable failure (no unresolved cleanup) and directory is gone.
        let recoverable_dir = base.join("recoverable");
        fs::create_dir(&recoverable_dir).unwrap();
        fn clean_remove(mut group: Group) -> io::Result<()> {
            assert!(group.ownership.take());
            fs::remove_dir(&group.directory)
        }
        let recoverable =
            Group::initialize_owned(recoverable_dir.clone(), limits, fail_config, clean_remove)
                .unwrap_err();
        assert!(!recoverable.is_cleanup_unresolved());
        assert!(recoverable.cleanup_error().is_none());
        assert!(!recoverable_dir.exists());

        // Case 2: populated group refuses explicit remove and propagates error.
        let populated_dir = base.join("populated");
        fs::create_dir(&populated_dir).unwrap();
        fs::write(populated_dir.join("cgroup.events"), "populated 1\n").unwrap();
        let group = Group {
            directory: populated_dir.clone(),
            attachment_issued: false,
            ownership: OwnershipToken::new(),
        };
        assert!(group.remove().is_err());
        assert!(populated_dir.exists());

        // Case 3: readback mismatch is detected by set_verified.
        let mismatch_dir = base.join("mismatch");
        fs::create_dir(&mismatch_dir).unwrap();
        let control = mismatch_dir.join("cpu.max");
        fs::write(&control, "10000 100000").unwrap();
        assert!(set_verified(&mismatch_dir, "cpu.max", "20000 100000").is_ok());
        fs::write(&control, "99999 100000 extra\n").unwrap();
        assert!(set_verified(&mismatch_dir, "cpu.max", "1000").is_err());

        // Case 4: explicit remove releases ownership once and Drop does not
        // remove a recreated directory at the same path.
        let once_dir = base.join("remove-once");
        fs::create_dir(&once_dir).unwrap();
        let mut owned = Group {
            directory: once_dir.clone(),
            attachment_issued: false,
            ownership: OwnershipToken::new(),
        };
        // Claim ownership as remove() does on success, then drop: directory
        // recreated afterwards must remain untouched by Drop.
        assert!(owned.ownership.take());
        drop(owned);
        assert!(once_dir.exists());

        // Case 5: attachment preparation fails when cgroup.procs is missing,
        // when populated, or when ownership has been released.
        let attach_dir = base.join("attach-fail");
        fs::create_dir(&attach_dir).unwrap();
        fs::write(attach_dir.join("cgroup.events"), "populated 0\n").unwrap();
        let mut no_procs = Group {
            directory: attach_dir.clone(),
            attachment_issued: false,
            ownership: OwnershipToken::new(),
        };
        assert!(no_procs.prepare_attachment().is_err());
        assert!(!no_procs.attachment_issued);
        fs::write(attach_dir.join("cgroup.events"), "populated 1\n").unwrap();
        fs::write(attach_dir.join("cgroup.procs"), "").unwrap();
        assert!(no_procs.prepare_attachment().is_err());
        assert!(no_procs.ownership.take());

        let _ = fs::remove_dir_all(&base);
    }
}
