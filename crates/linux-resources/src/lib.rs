//! Experimental Linux cgroup v2 resource primitives. Not yet wired into
//! the execution runtime, and not a hostile-code isolation boundary.
#![deny(unsafe_code)]

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux;

#[cfg(target_os = "linux")]
pub use linux::{Attachment, Group, ResourceLimits};
