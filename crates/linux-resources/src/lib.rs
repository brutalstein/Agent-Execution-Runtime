//! Experimental Linux cgroup v2 resource primitives. Not a hostile-code
//! isolation boundary; same-UID workloads with cgroup write access remain
//! outside the trust model.
#![deny(unsafe_code)]

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux;

#[cfg(target_os = "linux")]
pub use linux::{Attachment, Group, ResourceLimits, validate_delegated_parent};
