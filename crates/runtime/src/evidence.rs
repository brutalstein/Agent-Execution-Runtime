//! Structured resource configuration, enforcement, and cleanup evidence.
//!
//! Kept separate from portable execution semantics (`Outcome`, `ExecutionState`,
//! `CapturedOutput`). Unsupported or unreadable counters remain `None` or
//! [`MetricObservation::Unavailable`] and are never fabricated as zero.

/// Whether required process and resource cleanup was confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupEvidence {
    /// No process was launched; process cleanup was not required.
    NotApplicable,
    /// Required process and resource cleanup was observed and confirmed.
    Confirmed,
    /// Cleanup was not confirmed, or the backend report was uncertain.
    Unconfirmed,
}

/// Outcome of applying operator-requested backend resource limits before launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigStatus {
    /// No backend resource quota was configured by the operator.
    NotRequested,
    /// Operator-requested resource limits were applied and verified via OS readback.
    Configured,
    /// Operator-requested resource limits failed to apply or failed readback.
    Failed,
}

/// Operator-supplied backend resource limits (never chosen by agent requests).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfiguredResourceLimits {
    /// Linux cgroup v2 CPU quota in millicores (1000 = 1 core).
    pub cpu_millis: Option<u32>,
    /// Windows Job Object hard CPU rate cap in whole percent (1..=100).
    pub cpu_rate_percent: Option<u32>,
    /// Memory limit in bytes (cgroup `memory.max` or Windows job committed bytes).
    pub memory_bytes: Option<u64>,
    /// Maximum concurrent tasks/processes (cgroup `pids.max` or Windows active process limit).
    pub max_tasks: Option<u32>,
}

/// Observed OS resource accounting and enforcement counters captured before
/// releasing the backend resource group. Every field is optional so unsupported
/// or unreadable counters are never fabricated as zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ObservedResourceMetrics {
    pub cpu_usage_us: Option<u64>,
    pub cpu_throttled_periods: Option<u64>,
    pub cpu_throttled_us: Option<u64>,
    pub memory_peak_bytes: Option<u64>,
    pub memory_max_events: Option<u64>,
    pub memory_oom_events: Option<u64>,
    pub memory_oom_kill_events: Option<u64>,
    pub pids_max_events: Option<u64>,
}

impl ObservedResourceMetrics {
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
}

/// Distinguishes unavailable, partial, and complete resource observations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricObservation {
    /// Metrics are unsupported on this backend/platform, unreadable, or the
    /// process never started.
    Unavailable,
    /// All core resource counters expected from the controller were captured.
    Complete(ObservedResourceMetrics),
    /// Some counters were captured while others were unavailable or unsupported.
    Partial(ObservedResourceMetrics),
}

impl MetricObservation {
    pub fn metrics(&self) -> Option<&ObservedResourceMetrics> {
        match self {
            Self::Unavailable => None,
            Self::Complete(metrics) | Self::Partial(metrics) => Some(metrics),
        }
    }
}

/// Structured evidence separating requested limits, configured/verified limits,
/// and observed enforcement counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceEvidence {
    pub requested: Option<ConfiguredResourceLimits>,
    pub config_status: ConfigStatus,
    pub configured: Option<ConfiguredResourceLimits>,
    pub observed: MetricObservation,
}

impl ResourceEvidence {
    /// No backend resource quota was requested or configured.
    pub fn not_requested() -> Self {
        Self {
            requested: None,
            config_status: ConfigStatus::NotRequested,
            configured: None,
            observed: MetricObservation::Unavailable,
        }
    }

    /// Operator configured resource limits, but execution stopped before
    /// resource initialization began (e.g. pre-cancelled in runtime).
    pub fn requested_not_started(requested: Option<ConfiguredResourceLimits>) -> Self {
        Self {
            requested,
            config_status: ConfigStatus::NotRequested,
            configured: None,
            observed: MetricObservation::Unavailable,
        }
    }

    /// Resource initialization or readback verification failed before launch.
    pub fn configuration_failed(requested: ConfiguredResourceLimits) -> Self {
        Self {
            requested: Some(requested),
            config_status: ConfigStatus::Failed,
            configured: None,
            observed: MetricObservation::Unavailable,
        }
    }

    /// Resource limits were applied and verified via OS readback.
    pub fn configured(limits: ConfiguredResourceLimits, observed: MetricObservation) -> Self {
        Self {
            requested: Some(limits),
            config_status: ConfigStatus::Configured,
            configured: Some(limits),
            observed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_evidence_distinguishes_requested_configured_failed_and_unavailable() {
        let limits = ConfiguredResourceLimits {
            cpu_millis: Some(500),
            cpu_rate_percent: None,
            memory_bytes: Some(64 * 1024 * 1024),
            max_tasks: Some(8),
        };

        let none = ResourceEvidence::not_requested();
        assert_eq!(none.requested, None);
        assert_eq!(none.config_status, ConfigStatus::NotRequested);
        assert_eq!(none.configured, None);
        assert_eq!(none.observed, MetricObservation::Unavailable);

        let failed = ResourceEvidence::configuration_failed(limits);
        assert_eq!(failed.requested, Some(limits));
        assert_eq!(failed.config_status, ConfigStatus::Failed);
        assert_eq!(failed.configured, None);
        assert_eq!(failed.observed, MetricObservation::Unavailable);

        let partial = ObservedResourceMetrics {
            cpu_usage_us: Some(42),
            ..Default::default()
        };
        assert!(partial.has_any());
        assert_eq!(partial.memory_oom_kill_events, None);

        let ok = ResourceEvidence::configured(limits, MetricObservation::Partial(partial));
        assert_eq!(ok.requested, Some(limits));
        assert_eq!(ok.config_status, ConfigStatus::Configured);
        assert_eq!(ok.configured, Some(limits));
        assert_eq!(ok.observed.metrics(), Some(&partial));
    }
}
