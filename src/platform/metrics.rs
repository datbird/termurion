//! The status bar's machine meters: processor, memory, network and battery readings.

#[cfg(target_os = "linux")]
use super::linux::metrics as imp;
#[cfg(target_os = "macos")]
use super::macos::metrics as imp;
#[cfg(windows)]
use super::windows::metrics as imp;

pub use imp::{has_battery, SystemSamplers};
