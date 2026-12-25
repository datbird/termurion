//! A program's offer (OSC 72) dragged out of the window: XDND on X11 (`xdnd.rs`), the data device
//! on Wayland (`wldnd.rs`).

use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use winit::window::Window;

use super::super::Unsupported;
use super::super::drag::{Event, Payload, StartError};

#[path = "wldnd.rs"]
mod wldnd;
#[path = "xdnd.rs"]
mod xdnd;

fn wayland(window: &Window) -> Option<(*mut std::ffi::c_void, *mut std::ffi::c_void)> {
    match (window.display_handle().ok()?.as_raw(), window.window_handle().ok()?.as_raw()) {
        (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) => Some((d.display.as_ptr(), w.surface.as_ptr())),
        _ => None,
    }
}

/// winit has no Wayland drag and drop, so nothing dropped on the window arrives there.
pub fn drops(window: &Window) -> Result<(), Unsupported> {
    match wayland(window) {
        Some(_) => Err(Unsupported { feature: "Dropping files into a program", plural: false }),
        None => Ok(()),
    }
}

pub fn pointer_in(window: &Window) -> Option<(f32, f32)> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(h) => xdnd::pointer_in(u32::try_from(h.window).ok()?),
        RawWindowHandle::Xcb(h) => xdnd::pointer_in(h.window.get()),
        _ => None,
    }
}

pub fn prepare(window: &Window) {
    if let Some((display, _)) = wayland(window) {
        wldnd::prepare(display);
    }
}

pub fn start(window: &Window, payload: Payload) -> Result<(), StartError> {
    match wayland(window) {
        Some((display, surface)) => wldnd::start(display, surface, payload),
        None => xdnd::start(payload),
    }
}

pub fn poll() -> Vec<Event> {
    let mut events = xdnd::poll();
    events.extend(wldnd::poll());
    events
}

/// The types a drag offers and the bytes of each: a list of file URLs, or the program's data with
/// the names X and Wayland targets ask text by.
fn formats(payload: &Payload) -> Vec<(String, Vec<u8>)> {
    if !payload.files.is_empty() {
        let list: String = payload.files.iter().map(|f| format!("{}\r\n", crate::kitty_dnd::file_uri(f))).collect();
        return vec![("text/uri-list".to_string(), list.into_bytes())];
    }
    let mut out = payload.data.clone();
    if let Some((_, text)) = payload.data.iter().find(|(m, _)| m == "text/plain") {
        for name in ["text/plain;charset=utf-8", "UTF8_STRING"] {
            if !out.iter().any(|(m, _)| m == name) {
                out.push((name.to_string(), text.clone()));
            }
        }
    }
    out
}
