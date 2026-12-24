//! Double-tap hotkeys on macOS: NSEvent flags-changed monitors, one for our own events and one
//! for other apps'. The system hands another app's keys over only with Input Monitoring allowed.

use std::ptr::NonNull;
use std::sync::Once;
use std::time::Duration;

use objc2_app_kit::{NSEvent, NSEventMask, NSEventType};

use crate::platform::unix::global_keys;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
}

const NEEDS_PERMISSION: &str = "Double-tap hotkeys work only while Termurion is active. To use them everywhere, allow Termurion in System Settings > Privacy & Security > Input Monitoring, then restart it.";

static MONITORS: Once = Once::new();

fn seen(event: &NSEvent) {
    let time = event.timestamp();
    if event.r#type() == NSEventType::FlagsChanged {
        if let Some(e) = crate::macinput::mac_tap_event(event.keyCode(), event.modifierFlags().bits() as u64, time) {
            global_keys::tap_event(e);
        }
    } else {
        global_keys::tap_other_key(Duration::from_secs_f64(time.max(0.0)));
    }
}

/// Installs the monitors, asking for Input Monitoring when it is missing.
pub fn watch_taps() -> Result<(), String> {
    MONITORS.call_once(|| {
        let mask = NSEventMask::FlagsChanged | NSEventMask::KeyDown;
        let other = block2::RcBlock::new(|event: NonNull<NSEvent>| {
            // SAFETY: AppKit hands the monitor a live event.
            seen(unsafe { event.as_ref() });
        });
        let global = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &other);
        let ours = block2::RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: as above; the event goes on unchanged.
            seen(unsafe { event.as_ref() });
            event.as_ptr()
        });
        // SAFETY: the block returns the event it was given.
        let local = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &ours) };
        // Both live as long as the app.
        std::mem::forget(global);
        std::mem::forget(local);
    });
    // SAFETY: no arguments; the request shows the system's prompt once and returns at once.
    if unsafe { CGPreflightListenEventAccess() || CGRequestListenEventAccess() } {
        Ok(())
    } else {
        Err(NEEDS_PERMISSION.to_string())
    }
}
