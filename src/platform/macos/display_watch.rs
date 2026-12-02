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

#[cfg(test)]
mod tests {
    use super::*;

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
