//! Hearing monitors come and go on macOS: the screen parameters notification AppKit posts, observed
//! once on the main thread. The block only calls the app's change callback (which wakes the loop).

use std::ptr::NonNull;
use std::sync::atomic::{AtomicU8, Ordering};

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_foundation::{NSNotification, NSNotificationCenter, NSOperationQueue, NSString};

/// AppKit's `NSApplicationDidChangeScreenParametersNotification`.
pub const SCREENS_NOTE: &str = "NSApplicationDidChangeScreenParametersNotification";

/// 0 not started, 1 listening, 2 could not start (off the main thread).
static STATE: AtomicU8 = AtomicU8::new(0);

/// Starts listening, once, from the main thread; false when it is not the main thread.
pub fn watch() -> bool {
    if STATE.load(Ordering::Acquire) == 1 {
        return true;
    }
    if MainThreadMarker::new().is_none() {
        eprintln!("monitor changes cannot be heard: not on the main thread");
        return false;
    }
    let block = RcBlock::new(|_n: NonNull<NSNotification>| crate::platform::unix::display::changed());
    let center = NSNotificationCenter::defaultCenter();
    // SAFETY: main thread; the block calls the app's callback, which only sends a loop event. The
    // token lives as long as the app.
    let token = unsafe { center.addObserverForName_object_queue_usingBlock(Some(&NSString::from_str(SCREENS_NOTE)), None, Some(&NSOperationQueue::mainQueue()), &block) };
    std::mem::forget(token);
    STATE.store(1, Ordering::Release);
    true
}

/// What AppKit posts when a window changes screen or a screen's color profile changes, and (with
/// `SCREENS_NOTE`) when its parameters change, which is how an EDR preset changes in place.
pub const WINDOW_SCREEN_NOTES: [&str; 2] = ["NSWindowDidChangeScreenNotification", "NSWindowDidChangeScreenProfileNotification"];

static ON_SCREEN_COLOR: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();
static COLOR_STATE: AtomicU8 = AtomicU8::new(0);

/// What to call when a screen's color or EDR setup may have changed. Set once.
pub fn on_screen_color(f: Box<dyn Fn() + Send + Sync>) {
    let _ = ON_SCREEN_COLOR.set(f);
}

fn screen_color_changed() {
    if let Some(f) = ON_SCREEN_COLOR.get() {
        f();
    }
}

/// Starts listening for screen changes of any window, screen profile changes and screen parameter
/// changes, once, from the main thread; false when it is not the main thread. The callback only
/// sends a loop event: nothing polls.
pub fn watch_screen_color() -> bool {
    if COLOR_STATE.load(Ordering::Acquire) == 1 {
        return true;
    }
    if MainThreadMarker::new().is_none() {
        return false;
    }
    let center = NSNotificationCenter::defaultCenter();
    for name in WINDOW_SCREEN_NOTES.iter().copied().chain([SCREENS_NOTE]) {
        let block = RcBlock::new(|_n: NonNull<NSNotification>| screen_color_changed());
        // SAFETY: main thread; the block only calls the app's callback. The token lives as long as the app.
        let token = unsafe { center.addObserverForName_object_queue_usingBlock(Some(&NSString::from_str(name)), None, Some(&NSOperationQueue::mainQueue()), &block) };
        std::mem::forget(token);
    }
    COLOR_STATE.store(1, Ordering::Release);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_color_notifications_are_appkits_and_reach_the_app_callback() {
        assert_eq!(WINDOW_SCREEN_NOTES, ["NSWindowDidChangeScreenNotification", "NSWindowDidChangeScreenProfileNotification"]);
        use std::sync::atomic::AtomicUsize;
        static HEARD: AtomicUsize = AtomicUsize::new(0);
        on_screen_color(Box::new(|| {
            HEARD.fetch_add(1, Ordering::SeqCst);
        }));
        screen_color_changed();
        assert!(HEARD.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn the_notification_is_appkits_and_reaches_the_app_callback() {
        assert_eq!(SCREENS_NOTE, "NSApplicationDidChangeScreenParametersNotification");
        use std::sync::atomic::AtomicUsize;
        static HEARD: AtomicUsize = AtomicUsize::new(0);
        crate::platform::unix::display::on_change(Box::new(|| {
            HEARD.fetch_add(1, Ordering::SeqCst);
        }));
        crate::platform::unix::display::changed();
        assert!(HEARD.load(Ordering::SeqCst) >= 1);
    }
}
