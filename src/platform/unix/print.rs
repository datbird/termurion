//! Unix printing dispatch: AppKit on macOS, pure-Rust PDF with XDG Print Portal and lp fallback on Linux.

#[cfg(target_os = "macos")]
use super::super::macos::print as imp;
#[cfg(not(target_os = "macos"))]
use super::super::linux::print as imp;

pub use imp::{Setup, page_setup, print};
