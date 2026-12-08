//! Unix virtual desktops / Spaces dispatch: EWMH on X11 (explicit refusal on Wayland) on
//! Linux, public AppKit (`isOnActiveSpace` and `CanJoinAllSpaces`) on macOS.

#[cfg(target_os = "macos")]
use super::super::macos::desktops as imp;
#[cfg(not(target_os = "macos"))]
use super::super::linux::desktops as imp;

pub use imp::Manager;
