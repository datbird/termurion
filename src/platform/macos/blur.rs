//! The blur behind a window: the window server's private `CGSSetWindowBackgroundBlurRadius`, as
//! iTerm2 uses it (FutureMethods.m). Looked up at run time, so a macOS without it only loses blur.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::{c_void, CStr};
use std::sync::OnceLock;

use objc2::MainThreadMarker;
use objc2_app_kit::NSView;

type Connection = unsafe extern "C" fn() -> i32;
type SetRadius = unsafe extern "C" fn(i32, u32, usize) -> i32;

/// Both functions, from CoreGraphics as AppKit already loaded it (nothing is loaded by path).
fn functions() -> Option<(Connection, SetRadius)> {
    static FOUND: OnceLock<Option<(Connection, SetRadius)>> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let find = |name: &CStr| {
            // SAFETY: a lookup by name in the images already loaded.
            let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
            (!p.is_null()).then_some(p)
        };
        let connection = find(c"CGSDefaultConnectionForThread")?;
        let set = find(c"CGSSetWindowBackgroundBlurRadius")?;
        // SAFETY: the signatures iTerm2 declares for these two symbols.
        Some(unsafe { (std::mem::transmute::<*mut c_void, Connection>(connection), std::mem::transmute::<*mut c_void, SetRadius>(set)) })
    })
}

pub fn available() -> bool {
    functions().is_some()
}

/// Sets the blur of the window holding `view` (an NSView). False off the main thread, with no
/// window, or without the functions.
pub fn set(view: isize, on: bool, radius: f32) -> bool {
    thread_local! {
        static FLOORED: RefCell<HashSet<u32>> = RefCell::default();
    }
    if view == 0 || MainThreadMarker::new().is_none() {
        return false;
    }
    // SAFETY: the app passes the view of a window it holds, on the main thread.
    let view = unsafe { &*(view as *const NSView) };
    let Some(number) = view.window().and_then(|w| u32::try_from(w.windowNumber()).ok()).filter(|n| *n > 0) else { return false };
    let Some((connection, set_radius)) = functions() else { return false };
    // SAFETY: no arguments; 0 means this thread has no window server connection.
    let connection = unsafe { connection() };
    if connection == 0 {
        return false;
    }
    let mut call = |window: u32, radius: usize| {
        // SAFETY: plain values; a window number the server does not know is only an error code.
        unsafe { set_radius(connection, window, radius) };
    };
    FLOORED.with_borrow_mut(|floored| crate::platform::unix::display::mac_blur(number, on, radius, floored, Some(&mut call)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn this_macos_has_the_blur_functions() {
        assert!(super::available());
    }
}
