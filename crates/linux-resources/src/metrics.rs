//! Pure cgroup v2 parsing, metrics accounting, and ownership helpers.
//! Contains no unsafe code and no fabricated metrics.

use std::{
    io,
    path::{Path, PathBuf},
};

pub(crate) const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// Observed Linux cgroup v2 resource counters captured before group removal.
/// Every field is optional: unsupported or unreadable counters remain `None`
/// and are never fabricated as zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GroupMetrics {
    pub cpu_usage_us: Option<u64>,
    pub cpu_throttled_periods: Option<u64>,
    pub cpu_throttled_us: Option<u64>,
    pub memory_peak_bytes: Option<u64>,
    pub memory_max_events: Option<u64>,
    pub memory_oom_events: Option<u64>,
    pub memory_oom_kill_events: Option<u64>,
    pub pids_max_events: Option<u64>,
}

impl GroupMetrics {
    pub fn has_any(&self) -> bool {
        self.cpu_usage_us.is_some()
            || self.cpu_throttled_periods.is_some()
            || self.cpu_throttled_us.is_some()
            || self.memory_peak_bytes.is_some()
            || self.memory_max_events.is_some()
            || self.memory_oom_events.is_some()
            || self.memory_oom_kill_events.is_some()
            || self.pids_max_events.is_some()
    }

    /// True when all core cgroup v2 counters across cpu, memory, and pids were
    /// observed (`memory.peak` is optional on kernels older than 5.19).
    pub fn has_core_counters(&self) -> bool {
        self.cpu_usage_us.is_some()
            && self.cpu_throttled_periods.is_some()
            && self.cpu_throttled_us.is_some()
            && self.memory_max_events.is_some()
            && self.memory_oom_events.is_some()
            && self.memory_oom_kill_events.is_some()
            && self.pids_max_events.is_some()
    }
}

pub(crate) fn unified_membership(record: &str) -> io::Result<PathBuf> {
    let mut entries = record.lines().filter_map(|line| line.strip_prefix("0::"));
    let raw = entries
        .next()
        .ok_or_else(|| io::Error::other("no unified cgroup"))?;
    let Some(relative) = raw.strip_prefix('/') else {
        return Err(io::Error::other("invalid unified cgroup membership"));
    };
    let path = Path::new(relative);
    if entries.next().is_some()
        || path.components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir
                    | std::path::Component::CurDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(io::Error::other("invalid unified cgroup membership"));
    }
    Ok(Path::new(CGROUP_ROOT).join(path))
}

pub(crate) fn counter(record: &str, key: &str) -> io::Result<u64> {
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

pub(crate) fn parse_single_u64(record: &str) -> Option<u64> {
    let mut fields = record.split_whitespace();
    let value = fields.next()?.parse::<u64>().ok()?;
    fields.next().is_none().then_some(value)
}

pub(crate) fn parse_metrics(
    cpu_stat: Option<&str>,
    memory_peak: Option<&str>,
    memory_events: Option<&str>,
    pids_events: Option<&str>,
) -> GroupMetrics {
    GroupMetrics {
        cpu_usage_us: cpu_stat.and_then(|s| counter(s, "usage_usec").ok()),
        cpu_throttled_periods: cpu_stat.and_then(|s| counter(s, "nr_throttled").ok()),
        cpu_throttled_us: cpu_stat.and_then(|s| counter(s, "throttled_usec").ok()),
        memory_peak_bytes: memory_peak.and_then(parse_single_u64),
        memory_max_events: memory_events.and_then(|s| counter(s, "max").ok()),
        memory_oom_events: memory_events.and_then(|s| counter(s, "oom").ok()),
        memory_oom_kill_events: memory_events.and_then(|s| counter(s, "oom_kill").ok()),
        pids_max_events: pids_events.and_then(|s| counter(s, "max").ok()),
    }
}

/// Deterministic, exact-once release guard used to verify that explicit
/// ownership release prevents duplicate cleanup in `Drop`.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug)]
pub(crate) struct OwnershipToken {
    owned: bool,
}

#[cfg(any(target_os = "linux", test))]
impl OwnershipToken {
    pub(crate) fn new() -> Self {
        Self { owned: true }
    }

    pub(crate) fn is_owned(&self) -> bool {
        self.owned
    }

    /// Claim ownership for explicit release. Returns `false` if already
    /// released, preventing duplicate cleanup.
    pub(crate) fn take(&mut self) -> bool {
        if self.owned {
            self.owned = false;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn metrics_parser_never_fabricates_missing_counters() {
        let empty = parse_metrics(None, None, None, None);
        assert!(!empty.has_any());
        assert!(!empty.has_core_counters());

        let partial = parse_metrics(
            Some("usage_usec 1234\nnr_throttled 2\nthrottled_usec 500\n"),
            None,
            Some("max 0\noom 1\noom_kill 1\n"),
            None,
        );
        assert!(partial.has_any());
        assert!(!partial.has_core_counters());
        assert_eq!(partial.cpu_usage_us, Some(1234));
        assert_eq!(partial.memory_peak_bytes, None);
        assert_eq!(partial.pids_max_events, None);

        let complete = parse_metrics(
            Some("usage_usec 9000\nnr_throttled 3\nthrottled_usec 1500\n"),
            Some("16777216\n"),
            Some("low 0\nhigh 0\nmax 1\noom 1\noom_kill 1\n"),
            Some("max 4\n"),
        );
        assert!(complete.has_any());
        assert!(complete.has_core_counters());
        assert_eq!(complete.memory_peak_bytes, Some(16_777_216));
        assert_eq!(complete.pids_max_events, Some(4));
    }

    #[test]
    fn ownership_token_releases_exactly_once() {
        let mut token = OwnershipToken::new();
        assert!(token.is_owned());
        assert!(token.take());
        assert!(!token.is_owned());
        assert!(!token.take());
    }
}
