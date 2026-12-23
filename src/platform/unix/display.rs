//! Unix display helpers: winit raises no event for a monitor coming or going, so `watch_changes`
//! listens (macOS screen parameters notification, X11 RandR); blur is asked of the window server
//! (macOS) or KWin (Linux), and Windows' display subclass / sheet placement have no Unix counterpart.

use std::collections::HashSet;

use crate::platform::Unsupported;

static ON_CHANGE: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

/// What to call when the monitors changed. Set once; nothing is heard until `watch_changes`.
pub fn on_change(f: Box<dyn Fn() + Send + Sync>) {
    let _ = ON_CHANGE.set(f);
}

/// A monitor change was heard (macOS observer, X11 RandR): the same callback Windows' subclass runs.
pub fn changed() {
    if let Some(f) = ON_CHANGE.get() {
        f();
    }
}

/// Starts the per-OS listener, once. Zero cost until a caller has something to protect.
pub fn watch_changes() -> bool {
    #[cfg(target_os = "macos")]
    return crate::platform::macos::display_watch::watch();
    #[cfg(not(target_os = "macos"))]
    return crate::platform::linux::display_watch::watch();
}

/// No subclass is installed; false says so.
pub fn watch(_hwnd: isize) -> bool {
    false
}

/// Blurs what is behind the window `view_of` names: the NSView on macOS (the radius counts), the X
/// window on X11 (KWin picks the strength). A Wayland token names no surface, so there
/// `platform::display::set_window_blur` asks winit and this only answers. False: not applied.
pub fn set_blur(window: isize, on: bool, radius: f32) -> bool {
    #[cfg(target_os = "macos")]
    return crate::platform::macos::blur::set(window, on, radius);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = radius;
        crate::platform::linux::blur::set(window, on)
    }
}

/// Why `set_blur` cannot blur on this system; None when it can.
pub fn blur_refusal() -> Option<Unsupported> {
    #[cfg(target_os = "macos")]
    return compositor_refusal(crate::platform::macos::blur::available());
    #[cfg(not(target_os = "macos"))]
    return compositor_refusal(crate::platform::linux::blur::available());
}

pub(crate) fn compositor_refusal(can_blur: bool) -> Option<Unsupported> {
    (!can_blur).then_some(Unsupported { feature: "Window blur on this compositor", plural: false })
}

/// iTerm2's `enableBlur:` and `disableBlur` (iTermWindowImpl.m:237-266): the radius is truncated, and
/// a window blurred at 1 or more is from then on never set below 1 (`floored` is its `_minBlur`).
/// `call` is the window server's function; None when this macOS has none.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn mac_blur(window: u32, on: bool, radius: f32, floored: &mut HashSet<u32>, call: Option<&mut dyn FnMut(u32, usize)>) -> bool {
    let Some(call) = call else { return false };
    if on && radius >= 1.0 {
        floored.insert(window);
    }
    let min = if floored.contains(&window) { 1.0 } else { 0.0 };
    call(window, if on { radius.max(min) } else { min } as usize);
    true
}

/// The window manager places a sheet; there is no owner client rect to read.
pub fn sheet_origin(_owner: isize, _width: u32) -> Option<(i32, i32)> {
    None
}

/// winit lists monitors per window, and the app holds no window here: the height is unknown.
pub fn primary_height() -> Option<f64> {
    None
}

/// The narrowest a person can drag a titled window, in the units frames are measured in (macOS:
/// points, from AppKit; elsewhere the window manager keeps a window as large as it needs).
pub fn min_track_size() -> Option<(f64, f64)> {
    #[cfg(target_os = "macos")]
    {
        crate::platform::macos::screens::min_titled_width().map(|w| (w, 0.0))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Each screen's visible frame in points (the menu bar and Dock left out), top left origin; macOS only.
pub fn visible_screens() -> Option<Vec<(f64, f64, f64, f64)>> {
    #[cfg(target_os = "macos")]
    {
        crate::platform::macos::screens::visible_frames()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// No monitor list without a window yet (winit's `available_monitors` needs one).
pub fn work_areas() -> Vec<(f64, f64, f64, f64)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_radius_passes_through_on_macos() {
        let mut floored = HashSet::new();
        let mut calls = Vec::new();
        let mut call = |window: u32, radius: usize| calls.push((window, radius));
        assert!(mac_blur(7, true, 10.7, &mut floored, Some(&mut call)));
        assert!(mac_blur(7, true, 64.0, &mut floored, Some(&mut call)));
        // iTerm2 `_minBlur`: once blurred, the window goes back to 1, not 0.
        assert!(mac_blur(7, false, 64.0, &mut floored, Some(&mut call)));
        assert!(mac_blur(7, true, 0.0, &mut floored, Some(&mut call)));
        assert!(mac_blur(8, true, 0.5, &mut floored, Some(&mut call)));
        assert!(mac_blur(8, false, 2.0, &mut floored, Some(&mut call)));
        assert_eq!(calls, [(7, 10), (7, 64), (7, 1), (7, 1), (8, 0), (8, 0)]);
        assert!(!mac_blur(7, true, 10.0, &mut floored, None::<&mut dyn FnMut(u32, usize)>), "no symbol");
    }

    #[test]
    fn blur_reports_unsupported_compositor() {
        let want = format!("Window blur on this compositor is not available on {} yet", crate::platform::OS_NAME);
        assert_eq!(compositor_refusal(false).map(|u| u.to_string()), Some(want));
        assert_eq!(compositor_refusal(true), None);
    }
}
