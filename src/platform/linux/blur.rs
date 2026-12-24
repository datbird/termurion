//! The blur behind a window under KWin. X11: the `_KDE_NET_WM_BLUR_BEHIND_REGION` property (an empty
//! region is the whole window). Wayland: winit speaks `org_kde_kwin_blur` itself (see
//! `platform::display::set_window_blur`); this only asks whether the compositor offers it.

use std::sync::atomic::{AtomicBool, Ordering};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, PropMode};
use x11rb::wrapper::ConnectionExt as _;

use super::hotkey::with_x;
use crate::platform::unix::global_keys::{session_kind, SessionKind};

const X11_PROPERTY: &[u8] = b"_KDE_NET_WM_BLUR_BEHIND_REGION";

/// Whether winit bound `org_kde_kwin_blur_manager` on the compositor.
static WAYLAND_BLUR: AtomicBool = AtomicBool::new(false);

pub fn note_wayland(has_blur_manager: bool) {
    WAYLAND_BLUR.store(has_blur_manager, Ordering::Relaxed);
}

fn wayland_blur() -> bool {
    WAYLAND_BLUR.load(Ordering::Relaxed)
}

/// KWin announces the effect with a root window property of the same name (KWindowEffects looks
/// for it there).
fn x11_blur() -> bool {
    with_x(|x| {
        let atom = x.conn.intern_atom(false, X11_PROPERTY)?.reply()?.atom;
        Ok(x.conn.list_properties(x.root)?.reply()?.atoms.contains(&atom))
    })
    .unwrap_or(false)
}

/// Whether a compositing manager runs, so a window's alpha shows: always under Wayland; on X11 while
/// a client owns `_NET_WM_CM_S<screen>` (the EWMH compositing manager selection).
pub fn compositing() -> bool {
    if session_kind() == SessionKind::Wayland {
        return true;
    }
    with_x(|x| {
        let screen = x.conn.setup().roots.iter().position(|r| r.root == x.root).unwrap_or(0);
        let atom = x.conn.intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes())?.reply()?.atom;
        Ok(x.conn.get_selection_owner(atom)?.reply()?.owner != x11rb::NONE)
    })
    .unwrap_or(false)
}

pub fn available() -> bool {
    if session_kind() == SessionKind::Wayland { wayland_blur() } else { x11_blur() }
}

/// Marks an X11 window (its id) for blur, or takes the mark off. True when the compositor blurs.
pub fn set(window: isize, on: bool) -> bool {
    if session_kind() == SessionKind::Wayland {
        return wayland_blur();
    }
    let Some(window) = u32::try_from(window).ok().filter(|w| *w != 0) else { return false };
    let sent = with_x(|x| {
        let atom = x.conn.intern_atom(false, X11_PROPERTY)?.reply()?.atom;
        // A window manager without the effect ignores the property.
        if on {
            x.conn.change_property32(PropMode::REPLACE, window, atom, AtomEnum::CARDINAL, &[])?.check()?;
        } else {
            x.conn.delete_property(window, atom)?.check()?;
        }
        x.conn.flush()?;
        Ok(())
    });
    sent.is_some() && x11_blur()
}
