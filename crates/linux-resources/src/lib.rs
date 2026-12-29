//! Experimental Linux cgroup v2 resource primitives. Not a hostile-code
//! isolation boundary; same-UID workloads with cgroup write access remain
//! outside the trust model.
#![deny(unsafe_code)]

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux;
#[cfg(any(target_os = "linux", test))]
mod metrics;

#[cfg(target_os = "linux")]
pub use linux::{Attachment, CreateError, Group, ResourceLimits, validate_delegated_parent};
#[cfg(target_os = "linux")]
pub use metrics::GroupMetrics;
