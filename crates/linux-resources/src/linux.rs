use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    mem::MaybeUninit,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

const CGROUP_ROOT: &str = "/sys/fs/cgroup";
const PERIOD_US: u64 = 100_000;
const MIB: u64 = 1024 * 1024;
const CGROUP2_MAGIC: u64 = 0x6367_7270;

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

fn unified_membership(record: &str) -> io::Result<PathBuf> {
    let mut entries = record.lines().filter_map(|line| line.strip_prefix("0::"));
    let path = entries
        .next()
        .ok_or_else(|| io::Error::other("no unified cgroup"))?;
    let path = Path::new(path);
    if entries.next().is_some()
        || !path.is_absolute()
        || path.components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err(io::Error::other("invalid unified cgroup membership"));
    }
    Ok(Path::new(CGROUP_ROOT).join(path.strip_prefix("/").map_err(io::Error::other)?))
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

/// Validate that `parent` is an absolute, canonical, empty cgroup v2 domain
/// directly above the calling supervisor's leaf with cpu, memory and pids
/// subtree controllers enabled.
pub fn validate_delegated_parent(parent: &Path) -> io::Result<PathBuf> {
    validate_parent(parent)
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

fn counter(record: &str, key: &str) -> io::Result<u64> {
    let mut values = record.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        (fields.next()? == key).then_some(fields)
    });
    let mut fields = values
        .next()
        .ok_or_else(|| io::Error::other("missing kernel counter"))?;
    let value = fields
        .next()
        .ok_or_else(|| io::Error::other("missing counter value"))?
        .parse::<u64>()
        .map_err(io::Error::other)?;
    if fields.next().is_some() || values.next().is_some() {
        return Err(io::Error::other("ambiguous kernel counter"));
    }
    Ok(value)
}

/// Owned fresh child of an explicitly delegated, exclusively managed
/// cgroup. The operator must keep the mount, directories and control
/// files stable. Never pass an untrusted path or give workload code
/// write access to its own resource policy in an isolation deployment.
pub struct Group {
    directory: PathBuf,
    attachment_issued: bool,
}

impl Group {
    pub fn create(parent: &Path, limits: ResourceLimits) -> io::Result<Self> {
        let parent = validate_parent(parent)?;
        // SAFETY: read-only sysconf query, with no pointer arguments.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page_size <= 0 || !limits.memory_bytes.is_multiple_of(page_size as u64) {
            return Err(io::Error::other(
                "memory limit must align to kernel page size",
            ));
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let sequence = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .map_err(|_| io::Error::other("cgroup name space exhausted"))?;
        let directory = parent.join(format!("aer-job-{}-{sequence}", std::process::id()));
        // Never adopt or delete a pre-existing group if mkdir fails.
        fs::create_dir(&directory)?;
        let group = Self {
            directory,
            attachment_issued: false,
        };
        group.configure(limits)?;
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
        if self.attachment_issued || self.populated()? {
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
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn remove(self) -> io::Result<()> {
        if self.populated()? {
            return Err(io::Error::other("cannot remove populated cgroup"));
        }
        fs::remove_dir(&self.directory)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // Best-effort removal only, never silently kill or recursively
        // delete. Unresolved groups require explicit operator cleanup.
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
    fn membership_parser_rejects_ambiguity_and_traversal() {
        assert_eq!(
            unified_membership("0::/service/supervisor\n").unwrap(),
            Path::new(CGROUP_ROOT).join("service/supervisor")
        );
        for record in ["", "2:cpu:/a", "0::relative", "0::/../a", "0::/a\n0::/b"] {
            assert!(unified_membership(record).is_err());
        }
    }

    #[test]
    fn kernel_counter_requires_unique_numeric_value() {
        assert_eq!(counter("other 7\npopulated 0\n", "populated").unwrap(), 0);
        for record in [
            "",
            "populated",
            "populated yes",
            "populated 0 1",
            "populated 0\npopulated 1",
        ] {
            assert!(counter(record, "populated").is_err());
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
            assert!(Group::create(path, limits).is_err());
        }
    }
}
