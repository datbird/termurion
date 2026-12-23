//! Display changes and the window backdrop. Windows subclasses each window to hear monitor and
//! work-area changes and asks DWM for the acrylic backdrop; on Unix `watch_changes` listens via
//! macOS screen-parameters notifications or X11 RandR, and the compositor owns blur.

#[cfg(unix)]
use super::unix::display as imp;
#[cfg(windows)]
use super::windows::display as imp;

/// Starts hearing monitor changes through `on_change` (once; later calls repeat the first answer).
/// Windows always hears them; macOS observes the screen parameters notification and X11 selects
/// RandR events, both only once asked. False when this session cannot deliver them (Wayland, no
/// RandR): a caller that must notice then looks for itself.
pub fn watch_changes() -> bool {
    imp::watch_changes()
}

/// What to call when the monitors or a work area changed (may fire from a background listener
/// thread on X11, so the callback wakes the event loop). Set once.
pub fn on_change(f: Box<dyn Fn() + Send + Sync>) {
    imp::on_change(f)
}

/// What to call when a screen's color or EDR setup may have changed (macOS: a window moved to
/// another screen, a color profile or a screen parameter changed). Set once; never fires elsewhere.
pub fn on_screen_color(f: Box<dyn Fn() + Send + Sync>) {
    #[cfg(target_os = "macos")]
    super::macos::display_watch::on_screen_color(f);
    #[cfg(not(target_os = "macos"))]
    drop(f);
}

/// Starts hearing those changes (macOS, once, main thread). False elsewhere and off the main thread.
pub fn watch_screen_color() -> bool {
    #[cfg(target_os = "macos")]
    return super::macos::display_watch::watch_screen_color();
    #[cfg(not(target_os = "macos"))]
    return false;
}

/// Starts watching a window (its handle) for display changes. False when no watch was installed.
pub fn watch(hwnd: isize) -> bool {
    imp::watch(hwnd)
}

/// Turns the blur behind a window (its `view_of` handle) on or off. True when the system accepted it.
/// `radius` counts on macOS only: acrylic and KWin have their own strength.
pub fn set_blur(window: isize, on: bool, radius: f32) -> bool {
    imp::set_blur(window, on, radius)
}

/// The part of the blur that needs the window itself: on Wayland winit holds the surface and speaks
/// `org_kde_kwin_blur`. Nothing anywhere else (macOS's winit call would override the radius).
pub fn set_window_blur(window: &winit::window::Window, on: bool) {
    #[cfg(all(unix, not(target_os = "macos")))]
    window.set_blur(on);
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _ = (window, on);
}

/// Why this system cannot blur behind a window; None when it can, and on Windows, where DWM's answer
/// to `set_blur` is the only word.
pub fn blur_refusal() -> Option<super::Unsupported> {
    #[cfg(unix)]
    return imp::blur_refusal();
    #[cfg(not(unix))]
    return None;
}

/// Where a sheet drops from: the top of the owner window's client area, centered for a window `width`
/// wide (screen pixels). None when the OS places it (Unix) or the owner has no rect.
pub fn sheet_origin(owner: isize, width: u32) -> Option<(i32, i32)> {
    imp::sheet_origin(owner, width)
}

/// The primary monitor's height in pixels (it sits at the virtual screen's origin). None when this
/// OS cannot tell without a window (Unix), so a caller skips what needs it instead of guessing.
pub fn primary_height() -> Option<f64> {
    imp::primary_height()
}

/// The smallest outer size Windows lets a person drag a titled window to, in pixels (the title bar's
/// buttons need that much). None where the OS gives no such floor (Unix).
pub fn min_track_size() -> Option<(f64, f64)> {
    imp::min_track_size()
}

/// Each screen's visible frame in points, top left origin (macOS: the menu bar and Dock left out).
/// None elsewhere, and off the main thread.
pub fn visible_screens() -> Option<Vec<(f64, f64, f64, f64)>> {
    #[cfg(unix)]
    {
        imp::visible_screens()
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// The X11 desktop's work area (`_NET_WORKAREA`) in pixels, panels and docks left out. None on any
/// other system, under Wayland, or when the window manager publishes none.
pub fn desktop_work_area() -> Option<(f64, f64, f64, f64)> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        crate::platform::linux::workarea::work_area()
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        None
    }
}

/// Each monitor's work area (without the taskbar) as x, y, width, height in virtual-screen pixels.
/// Empty where the OS gives no monitor list without a window (Unix: winit lists monitors per window).
pub fn work_areas() -> Vec<(f64, f64, f64, f64)> {
    imp::work_areas()
}
