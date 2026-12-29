//! Capability-aware deterministic execution planner and privacy-preserving
//! local telemetry.
//!
//! Guarantees:
//! - Deterministic, rule-based routing (zero external AI model calls).
//! - Explicit strategy selection with observable `PlanDecision` evidence.
//! - Privacy-preserving local counters ONLY: never stores raw commands,
//!   arguments, paths, environment values, or file contents.
//! - Supports clean operator opt-outs via `AER_DISABLE_NATIVE_OPS=1`,
//!   `AER_DISABLE_CACHE=1`, and `AER_OUTPUT_MODE=exact|compact|digest`.

use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

use crate::{
    cache::{CacheGuarantee, CacheStatus},
    context_engine::OutputMode,
};

/// Execution strategy selected deterministically by the adaptive planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStrategy {
    CachedNativeReadOnly,
    InProcessNative,
    WarmNativeProcess,
    DirectSupervisedProcess,
    AuthorizedBatch,
    PassthroughOriginal,
}

impl ExecutionStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CachedNativeReadOnly => "cached_native_read_only",
            Self::InProcessNative => "in_process_native",
            Self::WarmNativeProcess => "warm_native_process",
            Self::DirectSupervisedProcess => "direct_supervised_process",
            Self::AuthorizedBatch => "authorized_batch",
            Self::PassthroughOriginal => "passthrough_original",
        }
    }
}

/// Observable routing decision attached to execution receipts and diagnostics.
#[derive(Debug, Clone, Serialize)]
pub struct PlanDecision {
    pub strategy: ExecutionStrategy,
    pub reason: &'static str,
    pub cache_eligible: bool,
    pub cache_status: CacheStatus,
    pub consistency_guarantee: CacheGuarantee,
}

/// Privacy-preserving local telemetry snapshot (counters and durations only).
#[derive(Debug, Clone, Serialize)]
pub struct TelemetrySnapshot {
    pub native_ops_enabled: bool,
    pub default_output_mode: OutputMode,
    pub total_operations: u64,
    pub cached_native_ops: u64,
    pub in_process_native_ops: u64,
    pub warm_process_ops: u64,
    pub direct_process_ops: u64,
    pub batch_ops: u64,
    pub passthrough_ops: u64,
    pub total_raw_output_bytes: u64,
    pub total_emitted_output_bytes: u64,
    pub saved_output_bytes: u64,
    pub total_native_elapsed_us: u64,
    pub total_process_elapsed_us: u64,
}

/// Thread-safe, lock-free local telemetry accumulator.
#[derive(Default)]
pub struct LocalTelemetry {
    cached_native_ops: AtomicU64,
    in_process_native_ops: AtomicU64,
    warm_process_ops: AtomicU64,
    direct_process_ops: AtomicU64,
    batch_ops: AtomicU64,
    passthrough_ops: AtomicU64,
    total_raw_output_bytes: AtomicU64,
    total_emitted_output_bytes: AtomicU64,
    total_native_elapsed_us: AtomicU64,
    total_process_elapsed_us: AtomicU64,
}

impl LocalTelemetry {
    pub fn record_strategy(&self, strategy: ExecutionStrategy, elapsed_us: u64) {
        match strategy {
            ExecutionStrategy::CachedNativeReadOnly => {
                self.cached_native_ops.fetch_add(1, Ordering::Relaxed);
                self.total_native_elapsed_us
                    .fetch_add(elapsed_us, Ordering::Relaxed);
            }
            ExecutionStrategy::InProcessNative => {
                self.in_process_native_ops.fetch_add(1, Ordering::Relaxed);
                self.total_native_elapsed_us
                    .fetch_add(elapsed_us, Ordering::Relaxed);
            }
            ExecutionStrategy::WarmNativeProcess => {
                self.warm_process_ops.fetch_add(1, Ordering::Relaxed);
                self.total_process_elapsed_us
                    .fetch_add(elapsed_us, Ordering::Relaxed);
            }
            ExecutionStrategy::DirectSupervisedProcess => {
                self.direct_process_ops.fetch_add(1, Ordering::Relaxed);
                self.total_process_elapsed_us
                    .fetch_add(elapsed_us, Ordering::Relaxed);
            }
            ExecutionStrategy::AuthorizedBatch => {
                self.batch_ops.fetch_add(1, Ordering::Relaxed);
            }
            ExecutionStrategy::PassthroughOriginal => {
                self.passthrough_ops.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn record_output_bytes(&self, raw_bytes: usize, emitted_bytes: usize) {
        self.total_raw_output_bytes
            .fetch_add(raw_bytes as u64, Ordering::Relaxed);
        self.total_emitted_output_bytes
            .fetch_add(emitted_bytes as u64, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        let cached = self.cached_native_ops.load(Ordering::Relaxed);
        let native = self.in_process_native_ops.load(Ordering::Relaxed);
        let warm = self.warm_process_ops.load(Ordering::Relaxed);
        let direct = self.direct_process_ops.load(Ordering::Relaxed);
        let batch = self.batch_ops.load(Ordering::Relaxed);
        let pass = self.passthrough_ops.load(Ordering::Relaxed);
        let raw = self.total_raw_output_bytes.load(Ordering::Relaxed);
        let emitted = self.total_emitted_output_bytes.load(Ordering::Relaxed);
        TelemetrySnapshot {
            native_ops_enabled: native_ops_enabled(),
            default_output_mode: default_output_mode_from_env(),
            total_operations: cached + native + warm + direct + batch + pass,
            cached_native_ops: cached,
            in_process_native_ops: native,
            warm_process_ops: warm,
            direct_process_ops: direct,
            batch_ops: batch,
            passthrough_ops: pass,
            total_raw_output_bytes: raw,
            total_emitted_output_bytes: emitted,
            saved_output_bytes: raw.saturating_sub(emitted),
            total_native_elapsed_us: self.total_native_elapsed_us.load(Ordering::Relaxed),
            total_process_elapsed_us: self.total_process_elapsed_us.load(Ordering::Relaxed),
        }
    }
}

/// Check whether in-process native acceleration is enabled (opt-out via `AER_DISABLE_NATIVE_OPS=1`).
pub fn native_ops_enabled() -> bool {
    !std::env::var("AER_DISABLE_NATIVE_OPS")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Resolve default output mode from `AER_OUTPUT_MODE` (defaults strictly to `Exact`).
pub fn default_output_mode_from_env() -> OutputMode {
    std::env::var("AER_OUTPUT_MODE")
        .ok()
        .and_then(|v| OutputMode::parse(&v))
        .unwrap_or(OutputMode::Exact)
}

/// Select the deterministic strategy for a native operation given cache outcome
/// and the verified consistency guarantee actually achieved.
pub fn plan_native_decision(
    cache_eligible: bool,
    cache_status: CacheStatus,
    consistency_guarantee: CacheGuarantee,
) -> PlanDecision {
    match cache_status {
        CacheStatus::Hit | CacheStatus::CoalescedHit => PlanDecision {
            strategy: ExecutionStrategy::CachedNativeReadOnly,
            reason: match consistency_guarantee {
                CacheGuarantee::StrictlyValidated => "strictly_validated_readonly_cache_hit",
                CacheGuarantee::ImmutableSnapshot => "immutable_snapshot_cache_hit",
                CacheGuarantee::WatcherAssistedEventual => "watcher_assisted_readonly_cache_hit",
                CacheGuarantee::UncachedFresh => "authorized_in_process_native_op",
            },
            cache_eligible,
            cache_status,
            consistency_guarantee,
        },
        _ => PlanDecision {
            strategy: ExecutionStrategy::InProcessNative,
            reason: "authorized_in_process_native_op",
            cache_eligible,
            cache_status,
            consistency_guarantee,
        },
    }
}

/// Select the deterministic strategy for a supervised external process.
pub fn plan_process_decision(warm_hit: bool) -> PlanDecision {
    if warm_hit {
        PlanDecision {
            strategy: ExecutionStrategy::WarmNativeProcess,
            reason: "warm_session_backend_reuse_with_fresh_os_container",
            cache_eligible: false,
            cache_status: CacheStatus::Bypassed,
            consistency_guarantee: CacheGuarantee::UncachedFresh,
        }
    } else {
        PlanDecision {
            strategy: ExecutionStrategy::DirectSupervisedProcess,
            reason: "direct_supervised_native_process",
            cache_eligible: false,
            cache_status: CacheStatus::Bypassed,
            consistency_guarantee: CacheGuarantee::UncachedFresh,
        }
    }
}
