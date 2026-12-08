//! Virtual desktops / Spaces: Windows uses COM (`IVirtualDesktopManager`) and Explorer's
//! registry list, Linux uses EWMH via `x11rb` on X11 (with explicit refusal on Wayland), and
//! macOS uses public AppKit APIs (`isOnActiveSpace` and `CanJoinAllSpaces`).

#[cfg(unix)]
use super::unix::desktops as imp;
#[cfg(windows)]
use super::windows::desktops as imp;

pub use imp::Manager;
