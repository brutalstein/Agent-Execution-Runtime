//! Trusted-local cooperative Unix process groups, not a security sandbox.
#![deny(unsafe_code)]

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod config;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
mod native;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use config::{ConfigError, UnixBackend};
