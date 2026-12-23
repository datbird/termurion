//! The blur behind a window under KWin. X11: the `_KDE_NET_WM_BLUR_BEHIND_REGION` property (an empty
//! region is the whole window). Wayland: winit speaks `org_kde_kwin_blur` itself (see
//! `platform::display::set_window_blur`); this only asks whether the compositor offers it.

use std::sync::OnceLock;

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_registry;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, PropMode};
use x11rb::wrapper::ConnectionExt as _;

use super::hotkey::with_x;
use crate::platform::unix::global_keys::{session_kind, SessionKind};

const X11_PROPERTY: &[u8] = b"_KDE_NET_WM_BLUR_BEHIND_REGION";
const WAYLAND_GLOBAL: &str = "org_kde_kwin_blur_manager";

struct Registry;

impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for Registry {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &wayland_client::Connection, _: &wayland_client::QueueHandle<Self>) {}
}

/// Asked once: a compositor does not change under a running window.
fn wayland_blur() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let Ok(conn) = wayland_client::Connection::connect_to_env() else { return false };
        let Ok((globals, _queue)) = registry_queue_init::<Registry>(&conn) else { return false };
        globals.contents().with_list(|l| l.iter().any(|g| g.interface == WAYLAND_GLOBAL))
    })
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
