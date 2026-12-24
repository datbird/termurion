//! The web browsers on this machine, for "Open With...": the OS's own list, and starting one.

use super::Unsupported;
use crate::browser_list::{self, Browser};

#[cfg(target_os = "linux")]
use super::linux::browsers as imp;
#[cfg(target_os = "macos")]
use super::macos::browsers as imp;
#[cfg(windows)]
use super::windows::browsers as imp;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod imp {
    use super::*;

    pub fn installed() -> Result<Vec<Browser>, Unsupported> {
        Err(Unsupported { feature: "Open With", plural: false })
    }

    pub fn open_with(_b: &Browser, _url: &str) -> Result<(), String> {
        installed().map(drop).map_err(String::from)
    }
}

/// The browsers installed now, one a launch target, by name. Reads the disk: not for the UI thread.
pub fn installed() -> Result<Vec<Browser>, Unsupported> {
    imp::installed().map(browser_list::available)
}

/// Starts `b` with `url` as an argument, never through a shell. The URL is one
/// `browser_list::open_picked` judged. Waits to learn whether it started: not for the UI thread.
pub fn open_with(b: &Browser, url: &str) -> Result<(), String> {
    imp::open_with(b, url)
}
