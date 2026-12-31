//! The embedded browser on Windows: WebView2 through `webhost_win`, and the popup that holds a popover's view.

use super::super::Unsupported;

pub use super::web_popover::{WebPopover, default_browser_name};
pub use crate::svg_raster_win::Rasterizer;
/// A web view is a child window that takes the keyboard from the terminal's.
pub const CHILD_TAKES_FOCUS: bool = true;
pub use crate::webhost_win::{Env, WebView, cleanup_files, close_all, fixed_runtime_check, focus_window, foreground_root, local_appdata, prepare_folder, runtime_version};

/// The controller's GotFocus is posted as `Event::Focus(view, true)`.
pub const REPORTS_PAGE_FOCUS: bool = true;

/// Not counted: the focus report is the signal here.
pub fn frames_drawn(_view: u64) -> u64 {
    0
}

pub fn page_key_dispatch() -> Result<(), Unsupported> {
    Ok(())
}

pub fn available() -> Result<(), Unsupported> {
    Ok(())
}

pub fn missing_runtime_text() -> &'static str {
    crate::browser::UPSELL_TEXT
}

pub fn frame_quad(_view: u64, _rect: crate::layout::Rect) -> Option<crate::scene::ImageQuad> {
    None
}

pub fn take_frame_dirty(_view: u64) -> bool {
    false
}

pub fn handles_winit_input() -> bool {
    false
}

pub fn note_monitor_scale(_scale: f64) {}

pub fn note_foreground_window(_handle: Option<isize>) {}

pub fn web_tick() {}

pub fn forward_winit_key(
    _view: &WebView,
    _physical: winit::keyboard::PhysicalKey,
    _logical: winit::keyboard::Key,
    _text: Option<&str>,
    _pressed: bool,
    _mods: crate::mouse::Mods,
) -> bool {
    false
}

pub fn forward_winit_text(_view: &WebView, _text: &str) {}

pub fn forward_winit_mouse_button(
    _view: &WebView,
    _button: winit::event::MouseButton,
    _pressed: bool,
    _x_phys: f64,
    _y_phys: f64,
    _mods: crate::mouse::Mods,
) {}

pub fn forward_winit_mouse_move(
    _view: &WebView,
    _x_phys: f64,
    _y_phys: f64,
    _mods: crate::mouse::Mods,
) {}

pub fn forward_winit_wheel(
    _view: &WebView,
    _dx: f64,
    _dy: f64,
    _x_phys: f64,
    _y_phys: f64,
    _mods: crate::mouse::Mods,
) {}

pub fn forward_winit_focus(_view: &WebView, _gained: bool) {}

pub fn default_view_in_private() -> bool {
    crate::webhost_win::ViewSetup::default().in_private
}

/// The https handler's friendly name (`AssocQueryStringW`, `ASSOCSTR_FRIENDLYAPPNAME`); None when there is no handler.
pub fn https_handler_name() -> Option<String> {
    use windows_sys::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR_FRIENDLYAPPNAME, AssocQueryStringW};
    let assoc: Vec<u16> = "https\0".encode_utf16().collect();
    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    let mut buf = vec![0u16; 512];
    let mut len = buf.len() as u32;
    let hr = unsafe { AssocQueryStringW(ASSOCF_NONE as _, ASSOCSTR_FRIENDLYAPPNAME, assoc.as_ptr(), verb.as_ptr(), buf.as_mut_ptr(), &mut len) };
    if hr != 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let name = String::from_utf16_lossy(&buf[..end]);
    (!name.trim().is_empty()).then_some(name)
}
