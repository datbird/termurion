//! What Lock Location needs from the window system: whether a program may place its windows at
//! all, and whether the primary mouse button is down (a title bar drag). A Wayland client cannot
//! read or set its window's position, so there the session says so and the feature is refused.

#[cfg(target_os = "macos")]
use super::macos::window_place as imp;
#[cfg(all(unix, not(target_os = "macos")))]
use super::linux::window_place as imp;
#[cfg(windows)]
use super::windows::window_place as imp;

/// Whether this session lets a program place its windows.
pub fn session() -> crate::lock_location::Session {
    imp::session()
}

/// Whether the primary mouse button is down right now.
pub fn primary_button_down() -> bool {
    imp::primary_button_down()
}
