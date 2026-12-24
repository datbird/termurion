//! Display changes and the window backdrop. Windows subclasses each window to hear monitor and
//! work-area changes and asks DWM for the acrylic backdrop; on Unix `watch_changes` listens via
//! macOS screen-parameters notifications or X11 RandR, and the compositor owns blur and alpha.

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
/// Call it before `set_blur`, which answers from what is noted here.
pub fn set_window_blur(window: &winit::window::Window, on: bool) {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use winit::platform::wayland::WindowExtWayland;
        crate::platform::linux::blur::note_wayland(window.has_blur_manager());
        window.set_blur(on);
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _ = (window, on);
}

/// Whether the desktop composites window alpha: always on Windows and macOS; on Linux always under
/// Wayland, and on X11 while a compositing manager runs.
pub fn compositor_alpha() -> bool {
    #[cfg(all(unix, not(target_os = "macos")))]
    return crate::platform::linux::blur::compositing();
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    return true;
}

/// Why no window here can be see-through, off Windows (whose banner names Direct3D 12). On Linux it
/// is the display: no compositing manager, or a surface that keeps no alpha.
pub fn transparency_unsupported() -> Option<super::Unsupported> {
    if super::IS_WINDOWS {
        None
    } else if cfg!(target_os = "macos") {
        Some(super::Unsupported { feature: "Transparency", plural: false })
    } else {
        Some(super::Unsupported { feature: "Transparency on this display", plural: false })
    }
}

/// The banner when a pane wants transparency and no window can draw it.
pub fn transparency_unavailable_text() -> String {
    match transparency_unsupported() {
        Some(why) => why.to_string(),
        None => "Transparency needs Direct3D 12; this machine draws every window opaque.".to_string(),
    }
}

/// What to tell the user about a wanted blur that does not show: an opaque window (`see_through`
/// false) hides any blur, else the system may have refused it (`applied` false). The macOS window
/// server's refusal has no reason to name.
pub fn blur_notice(see_through: bool, applied: bool) -> Option<super::Unsupported> {
    let unavailable = super::Unsupported { feature: "Window blur", plural: false };
    if !see_through {
        return Some(unavailable);
    }
    if applied { None } else { blur_refusal().or_else(|| cfg!(target_os = "macos").then_some(unavailable)) }
}

/// Forgets what is kept per window (`view` is its `view_of` handle), as the window goes.
pub fn forget_window(view: isize) {
    #[cfg(target_os = "macos")]
    super::macos::blur::forget(view);
    #[cfg(not(target_os = "macos"))]
    let _ = view;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blur_nobody_can_see_is_reported() {
        let want = format!("Window blur is not available on {} yet", crate::platform::OS_NAME);
        assert_eq!(blur_notice(false, true).map(|u| u.to_string()), Some(want.clone()));
        assert_eq!(blur_notice(true, true), None);
        // E4b: a window server that refuses the blur on a see-through macOS window says so too.
        if cfg!(target_os = "macos") {
            assert_eq!(blur_notice(true, false).map(|u| u.to_string()), Some(want));
        }
    }

    #[test]
    fn the_transparency_banner_is_true_for_this_os() {
        let text = transparency_unavailable_text();
        if cfg!(windows) {
            assert!(text.contains("Direct3D 12"), "{text}");
        } else if cfg!(target_os = "macos") {
            assert_eq!(text, "Transparency is not available on macOS yet");
        } else {
            // Linux windows are see-through with a compositor and a Vulkan surface; the banner names the display.
            assert_eq!(text, "Transparency on this display is not available on Linux yet");
        }
    }

    /// E4b: Windows (DWM), macOS (the window server) and a Wayland session always composite (X11 is
    /// `linux::hotkey::tests::a_compositing_manager_is_seen_by_its_selection`).
    #[test]
    fn the_compositor_answer_is_true_where_it_always_composites() {
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use crate::platform::unix::global_keys::{force_session, SessionKind};
            force_session(Some(SessionKind::Wayland));
            let wayland = compositor_alpha();
            force_session(None);
            assert!(wayland);
        }
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        assert!(compositor_alpha());
    }
}
