//! X11 lets a program read and set its window's place; Wayland does not. The session is read from
//! the first window's handle, and from the environment until a window exists (the menu is built
//! first).

use x11rb::protocol::xproto::{ConnectionExt, KeyButMask};

use crate::lock_location::Session;
use crate::platform::unix::global_keys::{session_kind, SessionKind};

pub fn session() -> Session {
    match session_kind() {
        SessionKind::Wayland => Session::Wayland,
        SessionKind::X11 => Session::Places,
        // winit takes Wayland when a compositor is named, unless X11 is forced.
        SessionKind::None => {
            let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) && std::env::var("WINIT_UNIX_BACKEND").map_or(true, |v| v != "x11");
            if wayland { Session::Wayland } else { Session::Places }
        }
    }
}

/// Button 1 in the pointer's state. False when X cannot be asked.
pub fn primary_button_down() -> bool {
    super::hotkey::with_x(|x| Ok(u16::from(x.conn.query_pointer(x.root)?.reply()?.mask) & u16::from(KeyButMask::BUTTON1) != 0)).unwrap_or(false)
}
