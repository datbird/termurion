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
