//! The blur behind a window: the window server's private `CGSSetWindowBackgroundBlurRadius`, as
//! iTerm2 uses it (FutureMethods.m). Linked, not looked up at run time: the vendored winit already
//! links the same symbol, so a macOS without it would not start the app either way.

use std::cell::RefCell;
use std::collections::HashSet;

use objc2::MainThreadMarker;
use objc2_app_kit::NSView;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSDefaultConnectionForThread() -> i32;
    fn CGSSetWindowBackgroundBlurRadius(connection: i32, window: u32, radius: usize) -> i32;
}

thread_local! {
    static FLOORED: RefCell<HashSet<isize>> = RefCell::default();
}

/// Sets the blur of the window holding `view` (an NSView). False off the main thread, with no
/// window, or when the window server refuses.
pub fn set(view: isize, on: bool, radius: f32) -> bool {
    if view == 0 || MainThreadMarker::new().is_none() {
        return false;
    }
    // SAFETY: the app passes the view of a window it holds, on the main thread.
    let ns_view = unsafe { &*(view as *const NSView) };
    let Some(number) = ns_view.window().and_then(|w| u32::try_from(w.windowNumber()).ok()).filter(|n| *n > 0) else { return false };
    // SAFETY: no arguments; 0 means this thread has no window server connection.
    let connection = unsafe { CGSDefaultConnectionForThread() };
    if connection == 0 {
        return false;
    }
    let mut answer = 0;
    let mut call = |window: u32, radius: usize| {
        // SAFETY: plain values; a window number the server does not know is only an error code.
        answer = unsafe { CGSSetWindowBackgroundBlurRadius(connection, window, radius) };
    };
    FLOORED.with_borrow_mut(|floored| crate::platform::unix::display::mac_blur(view, number, on, radius, floored, &mut call));
    if answer != 0 {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| crate::rlog!("window blur: the window server answered {}", answer));
    }
    answer == 0
}

/// Drops the closing window's floor, as iTerm2's goes with its window.
pub fn forget(view: isize) {
    FLOORED.with_borrow_mut(|floored| floored.remove(&view));
}
