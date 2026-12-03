//! Unix display helpers: winit raises no event for a monitor coming or going, so `watch_changes`
//! listens (macOS screen parameters notification, X11 RandR); the compositor draws any blur, and
//! Windows' display subclass / sheet placement have no Unix counterpart.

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

/// No backdrop is requested; false says it was not applied.
pub fn set_blur(_hwnd: isize, _on: bool) -> bool {
    false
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
