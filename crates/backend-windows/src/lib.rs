//! Experimental Windows trusted-local backend. Not a sandbox.
//! Native launch and supervision are available only on Windows.
#![deny(unsafe_code)]

#[cfg(windows)]
mod config;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod file_identity;
#[cfg(windows)]
#[allow(unsafe_code)]
mod native;

#[cfg(windows)]
pub use config::{ConfigError, JobLimits, WindowsBackend};
