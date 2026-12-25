//! Dragging out of the window to another app: selected text, and what a program offers (OSC 72).
//! Windows runs OLE's drag loop, macOS an `NSDraggingSession`, Linux XDND on X11 and the data
//! device on Wayland.

use std::path::PathBuf;

use winit::window::Window;

use super::Unsupported;

#[cfg(target_os = "macos")]
use super::macos::drag as os;
#[cfg(all(unix, not(target_os = "macos")))]
use super::linux::drag as os;
#[cfg(unix)]
use super::unix::drag as imp;
#[cfg(windows)]
use super::windows::drag as imp;
#[cfg(windows)]
use super::windows::drag as os;

/// Drags `text` out of the window; blocks until the drop ends on the UI thread. True when a target
/// took it.
pub fn drag_text(text: &str) -> Result<bool, Unsupported> {
    imp::drag_text(text)
}

/// A thumbnail a program sent: 24 RGB, 32 RGBA, 100 PNG.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragImage {
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// What a drag carries: files (judged local paths) or typed data, never both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Payload {
    pub files: Vec<PathBuf>,
    /// (MIME type, bytes).
    pub data: Vec<(String, Vec<u8>)>,
    /// 1 copy, 2 move, 3 either.
    pub operations: u8,
    pub image: Option<DragImage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A target took the data.
    Dropped,
    /// The drag is over.
    Finished { canceled: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    /// The button came up first.
    GestureGone,
    Failed(String),
    Unsupported(Unsupported),
}

/// The types a program may name beside the common ones. A name put on an OS drag can be registered
/// for good (a Windows clipboard format, an X atom; both tables are shared by the whole session), so
/// an offer carries this many and the process stops at the same number of new names.
pub const MAX_TYPES: usize = 32;

/// Types every desktop already has, or that drags are commonly made of.
const COMMON_TYPES: [&str; 14] = ["text/plain", "text/plain;charset=utf-8", "text/uri-list", "text/html", "text/rtf", "text/csv", "text/markdown", "image/png", "image/jpeg", "image/gif", "image/svg+xml", "image/tiff", "application/json", "application/pdf"];

pub fn is_common_type(name: &str) -> bool {
    COMMON_TYPES.contains(&name)
}

/// `type/subtype`, with parameters after `;`: printable ASCII, short enough for every system.
pub fn is_mime_type(name: &str) -> bool {
    let kind = name.split(';').next().unwrap_or("");
    name.len() <= 127 && name.bytes().all(|b| b.is_ascii_graphic()) && kind.split_once('/').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('/'))
}

#[cfg(not(test))]
static NAMES: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());

// Tests share a process: each counts its own names.
#[cfg(test)]
thread_local! {
    static NAMES: std::sync::Mutex<std::collections::BTreeSet<String>> = const { std::sync::Mutex::new(std::collections::BTreeSet::new()) };
}

#[cfg(not(test))]
static TOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    static TOLD: std::sync::atomic::AtomicBool = const { std::sync::atomic::AtomicBool::new(false) };
}

/// Whether `name` may go on an OS drag: a common type, or one of the first `MAX_TYPES` other names
/// this process has put on one. The first name left off is logged.
pub fn admit_type(name: &str) -> bool {
    fn admit(names: &std::sync::Mutex<std::collections::BTreeSet<String>>, told: &std::sync::atomic::AtomicBool, name: &str) -> bool {
        let mut names = names.lock().unwrap_or_else(|e| e.into_inner());
        let ok = names.contains(name) || (names.len() < MAX_TYPES && names.insert(name.to_string()));
        if !ok && !told.swap(true, std::sync::atomic::Ordering::Relaxed) {
            crate::dlog!("drag type {} left off: this run already put {} custom drag types on the system", crate::dlog::private(name), MAX_TYPES);
        }
        ok
    }
    if is_common_type(name) {
        return true;
    }
    if !is_mime_type(name) {
        return false;
    }
    #[cfg(not(test))]
    return admit(&NAMES, &TOLD, name);
    #[cfg(test)]
    NAMES.with(|names| TOLD.with(|told| admit(names, told, name)))
}

/// Whether a custom type was left off a drag because the names ran out (logged once).
#[cfg(test)]
pub(crate) fn type_cap_told() -> bool {
    TOLD.with(|t| t.load(std::sync::atomic::Ordering::Relaxed))
}

/// Whether files dropped on `window` can reach a program there.
pub fn drops(window: &Window) -> Result<(), Unsupported> {
    os::drops(window)
}

/// Where the pointer is in `window`'s own pixels while a drop arrives, where the system's screen
/// pointer is not readable (`platform::window::cursor_pos` is None on macOS and Linux). Wayland has
/// no drops from winit, so it says nothing.
pub fn pointer_in(window: &Window) -> Option<(f32, f32)> {
    os::pointer_in(window)
}

/// Readies what a later `start` needs, before the button goes down (Wayland must see the press).
pub fn prepare(window: &Window) {
    os::prepare(window)
}

/// Starts dragging `payload` out of `window`; the outcome comes from `poll`.
pub fn start(window: &Window, payload: Payload) -> Result<(), StartError> {
    os::start(window, payload)
}

/// What happened to the running drag. On Windows the drag itself runs here (OLE's modal loop).
pub fn poll() -> Vec<Event> {
    os::poll()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R-F2a: past `MAX_TYPES` custom names a type is left off, and that is logged once.
    #[test]
    fn a_full_type_cap_is_told_once() {
        for i in 0..MAX_TYPES {
            assert!(admit_type(&format!("application/x-t{i}")));
        }
        assert!(!type_cap_told());
        assert!(!admit_type("application/x-late"));
        assert!(type_cap_told());
        assert!(!admit_type("application/x-later"));
        assert!(admit_type("application/x-t0"), "a name already in stays in");
        assert!(admit_type(COMMON_TYPES[0]), "common types are never refused");
    }
}
