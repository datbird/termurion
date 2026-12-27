//! The hotkey window's native calls on macOS. A handle is the window's content view
//! (`window::view_of`) when positive and minus the pid of another app when negative. A view is
//! never touched until it is found among the app's own windows, so a stale handle is just refused.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::CFString;
use core_foundation_sys::base::CFRelease;
use core_foundation_sys::dictionary::CFDictionaryRef;
use core_foundation_sys::mach_port::{CFMachPortCreateRunLoopSource, CFMachPortInvalidate, CFMachPortRef};
use core_foundation_sys::runloop::{CFRunLoopAddSource, CFRunLoopGetMain, CFRunLoopRemoveSource, CFRunLoopSourceRef, kCFRunLoopCommonModes};
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventType, NSWorkspaceSessionDidBecomeActiveNotification, NSWorkspaceSessionDidResignActiveNotification};

use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_foundation::{NSNotification, NSRect};
use objc2_app_kit::{NSScreen, NSApplication, NSApplicationActivationOptions, NSRunningApplication, NSWindow, NSWindowCollectionBehavior, NSWorkspace};

use crate::layout::Rect;
use crate::platform::Unsupported;
use crate::platform::unix::global_keys;

/// What a foreground handle names.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Token {
    View(isize),
    App(i32),
    Nothing,
}

/// Positive is one of our views, negative an app's pid, zero nothing.
pub fn token_kind(t: isize) -> Token {
    match t {
        0 => Token::Nothing,
        t if t > 0 => Token::View(t),
        t => Token::App(t.unsigned_abs() as i32),
    }
}

/// The alpha a window shows: nothing while cloaked, else the fade's.
fn shown_alpha(cloaked: bool, fade: f32) -> f64 {
    if cloaked { 0.0 } else { fade.clamp(0.0, 1.0) as f64 }
}

/// Per window: (cloaked, fade alpha).
static STATE: Mutex<Option<HashMap<isize, (bool, f32)>>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut HashMap<isize, (bool, f32)>) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(HashMap::new))
}

/// The window is going away: its cloak and fade are dropped, so a new window at the same address
/// starts clean.
pub fn forget(view: isize) {
    with_state(|m| m.remove(&view));
}

/// The window of ours whose content view is `view`.
fn window_of(view: isize) -> Option<Retained<NSWindow>> {
    let mtm = MainThreadMarker::new()?;
    let app = NSApplication::sharedApplication(mtm);
    app.windows().iter().find(|w| w.contentView().is_some_and(|v| Retained::as_ptr(&v) as isize == view))
}

pub fn available() -> Result<(), Unsupported> {
    Ok(())
}

/// Hides the window by opacity (it also stops taking the mouse), or shows it at the fade alpha.
pub fn cloak(view: isize, on: bool) {
    let Some(w) = window_of(view) else { return };
    let fade = with_state(|m| {
        let e = m.entry(view).or_insert((false, 1.0));
        e.0 = on;
        e.1
    });
    w.setAlphaValue(shown_alpha(on, fade));
    w.setIgnoresMouseEvents(on);
}

/// A fade presents frames as usual here: the window draws live content while its alphaValue fades, as iTerm2.
pub const FADE_SKIPS_PRESENTS: bool = false;

/// Fades step on the UI thread here (`start_fader` gives none).
pub struct Fader;

impl Fader {
    pub fn failed(&self) -> bool {
        false
    }

    pub fn finish(self) {}
}

/// No fade thread on this platform: the UI thread steps the opacity.
pub fn start_fader(_window: isize, _motion: crate::hotkey_motion::Motion, _start: std::time::Instant) -> Option<Fader> {
    None
}

/// A fade step: kept, and shown unless the window is cloaked. False when there is no window.
pub fn set_alpha(view: isize, a: f32) -> bool {
    let Some(w) = window_of(view) else { return false };
    let cloaked = with_state(|m| {
        let e = m.entry(view).or_insert((false, 1.0));
        e.1 = a;
        e.0
    });
    w.setAlphaValue(shown_alpha(cloaked, a));
    true
}

/// Our key window's view while Termurion is active, else minus the front app's pid, else 0.
pub fn foreground() -> isize {
    let Some(mtm) = MainThreadMarker::new() else { return 0 };
    let app = NSApplication::sharedApplication(mtm);
    if app.isActive() {
        return app.keyWindow().and_then(|w| w.contentView()).map_or(0, |v| Retained::as_ptr(&v) as isize);
    }
    NSWorkspace::sharedWorkspace().frontmostApplication().map_or(0, |a| -(a.processIdentifier() as isize))
}

pub fn ours(t: isize) -> bool {
    matches!(token_kind(t), Token::View(v) if window_of(v).is_some())
}

pub fn is_window(t: isize) -> bool {
    match token_kind(t) {
        Token::View(v) => window_of(v).is_some(),
        Token::App(pid) => NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some_and(|a| !a.isTerminated()),
        Token::Nothing => false,
    }
}

/// On top of the others without activating; a minimized window comes back first.
pub fn order_front(view: isize, minimized: bool) {
    let Some(w) = window_of(view) else { return };
    if minimized {
        w.deminiaturize(None);
    }
    w.orderFront(None);
}

/// The app is activated by the show path already, so there is nothing more to ask.
pub fn take_focus(_view: isize) {}

/// The window shows on the Space the person is on, also over a full screen app (iTerm2's hotkey window).
pub fn join_active_space(view: isize) {
    let Some(w) = window_of(view) else { return };
    let kept = w.collectionBehavior();
    w.setCollectionBehavior(kept | NSWindowCollectionBehavior::MoveToActiveSpace | NSWindowCollectionBehavior::FullScreenAuxiliary);
}

/// Allows an All-Spaces hotkey window over full screen apps without setting `MoveToActiveSpace`.
pub fn allow_fullscreen_auxiliary(view: isize) {
    let Some(w) = window_of(view) else { return };
    let kept = w.collectionBehavior();
    w.setCollectionBehavior(kept | NSWindowCollectionBehavior::FullScreenAuxiliary);
}

/// The screen the window is on, as (work area, whole area) in pixels with the origin at the top left
/// of the main screen (AppKit counts from the bottom left, in points).
pub fn monitor_rects(view: isize) -> Option<(Rect, Rect)> {
    let w = window_of(view)?;
    let screen = w.screen()?;
    let mtm = MainThreadMarker::new()?;
    let main_h = NSScreen::screens(mtm).firstObject()?.frame().size.height;
    let k = screen.backingScaleFactor();
    Some((flip(screen.visibleFrame(), main_h, k), flip(screen.frame(), main_h, k)))
}

fn flip(r: NSRect, main_h: f64, k: f64) -> Rect {
    Rect { x: (r.origin.x * k) as f32, y: ((main_h - r.origin.y - r.size.height) * k) as f32, w: (r.size.width * k) as f32, h: (r.size.height * k) as f32 }
}

/// Activates the app of a negative handle, or makes our window key. False when it could not.
pub fn bring_front(t: isize) -> bool {
    match token_kind(t) {
        Token::App(pid) => {
            let Some(a) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else { return false };
            #[allow(deprecated)]
            a.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps)
        }
        Token::View(v) => {
            let (Some(w), Some(mtm)) = (window_of(v), MainThreadMarker::new()) else { return false };
            #[allow(deprecated)]
            NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
            w.makeKeyAndOrderFront(None);
            true
        }
        Token::Nothing => false,
    }
}

// --- Double-tap hotkeys ---

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
    fn CGEventTapCreate(tap: u32, place: u32, options: u32, events: u64, callback: TapCallback, info: *mut c_void) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CGEventGetFlags(event: *mut c_void) -> u64;
    fn CGEventGetIntegerValueField(event: *const c_void, field: u32) -> i64;
    fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
}

type TapCallback = extern "C" fn(*const c_void, u32, *mut c_void, *mut c_void) -> *mut c_void;

const HID_EVENT_TAP: u32 = 0;
const TAIL_APPEND: u32 = 1;
const FLAGS_CHANGED: u32 = 12;
const KEY_DOWN: u32 = 10;
/// The system switched the tap off (too slow, or the person's input).
const DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const DISABLED_BY_USER: u32 = 0xFFFF_FFFF;
/// kCGKeyboardEventKeycode.
const KEYCODE_FIELD: u32 = 9;

/// What watches the keys: the tap (every app's keys), or without Input Monitoring a monitor of
/// our own events.
enum Watch {
    Tap(CFMachPortRef, CFRunLoopSourceRef),
    /// The monitor, and why it is not the tap (`tap_note_for`).
    Own(Retained<AnyObject>, Option<&'static str>),
}

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

/// Seconds since boot as iTerm2 reads them when it handles an event (NSDate it_timeSinceBoot:
/// mach_absolute_time, which CLOCK_UPTIME_RAW gives in nanoseconds).
fn uptime() -> f64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: fills the struct it is given.
    unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut t) };
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}

fn key(flags_changed: bool, key_code: u16, flags: u64) {
    let now = uptime();
    if !flags_changed {
        global_keys::tap_other_key(Duration::from_secs_f64(now));
    } else if let Some(e) = crate::macinput::mac_tap_event(key_code, flags, now) {
        global_keys::tap_event(e);
    }
}

/// Cleared while the person has switched to another login session (`watch_session`).
static SESSION_ACTIVE: AtomicBool = AtomicBool::new(true);

/// NSWorkspace's session notifications, observed once for the process.
fn watch_session() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: constants the framework defines.
        let names = unsafe { [(NSWorkspaceSessionDidResignActiveNotification, false), (NSWorkspaceSessionDidBecomeActiveNotification, true)] };
        for (name, active) in names {
            let block = block2::RcBlock::new(move |_: NonNull<NSNotification>| SESSION_ACTIVE.store(active, Ordering::Relaxed));
            // SAFETY: the block takes the notification; the observer lives as long as the app.
            let observer = unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) };
            std::mem::forget(observer);
        }
    });
}

/// Whether this user's session is on the console; None when the system does not say.
fn on_console() -> Option<bool> {
    // SAFETY: a new dictionary we own, or null.
    let raw = unsafe { CGSessionCopyCurrentDictionary() };
    if raw.is_null() {
        return None;
    }
    // SAFETY: the Copy gave one reference.
    let session: CFDictionary<CFString, CFType> = unsafe { CFDictionary::wrap_under_create_rule(raw) };
    // kCGSessionOnConsoleKey.
    let value = session.find(CFString::new("kCGSSessionOnConsoleKey"))?;
    value.downcast::<CFBoolean>().map(bool::from)
}

extern "C" fn tapped(_proxy: *const c_void, kind: u32, event: *mut c_void, _info: *mut c_void) -> *mut c_void {
    match kind {
        DISABLED_BY_TIMEOUT | DISABLED_BY_USER => WATCH.with_borrow(|w| {
            if let Some(Watch::Tap(port, _)) = w {
                // SAFETY: the live tap.
                unsafe { CGEventTapEnable(*port, true) };
            }
        }),
        KEY_DOWN | FLAGS_CHANGED if crate::macinput::tap_handles(SESSION_ACTIVE.load(Ordering::Relaxed), on_console()) => {
            // SAFETY: the system hands the callback a live event.
            let (code, flags) = unsafe { (CGEventGetIntegerValueField(event, KEYCODE_FIELD), CGEventGetFlags(event)) };
            key(kind == FLAGS_CHANGED, code as u16, flags);
        }
        _ => {}
    }
    // Listen only: the event goes on as it was.
    event
}

/// A listen-only tap on the main run loop (iTermEventTap.m); Err names the call that failed.
fn make_tap() -> Result<Watch, &'static str> {
    // SAFETY: the callback matches the type and lives as long as the program.
    let port = unsafe { CGEventTapCreate(HID_EVENT_TAP, TAIL_APPEND, crate::macinput::TAP_OPTION_LISTEN_ONLY, crate::macinput::TAP_EVENT_MASK, tapped, std::ptr::null_mut()) };
    if port.is_null() {
        return Err("CGEventTapCreate");
    }
    // SAFETY: a new port; the source is added to the main run loop and both are kept.
    unsafe {
        let source = CFMachPortCreateRunLoopSource(std::ptr::null(), port, 0);
        if source.is_null() {
            CFMachPortInvalidate(port);
            CFRelease(port.cast());
            return Err("CFMachPortCreateRunLoopSource");
        }
        CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
        Ok(Watch::Tap(port, source))
    }
}

fn own_monitor(note: Option<&'static str>) -> Option<Watch> {
    let handler = block2::RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit hands the monitor a live event.
        let e = unsafe { event.as_ref() };
        let changed = e.r#type() == NSEventType::FlagsChanged;
        key(changed, e.keyCode(), e.modifierFlags().bits() as u64);
        event.as_ptr()
    });
    // SAFETY: the block returns the event it was given.
    unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::FlagsChanged | NSEventMask::KeyDown, &handler) }.map(|m| Watch::Own(m, note))
}

fn unwatch(watch: Watch) {
    match watch {
        // SAFETY: the tap and source `make_tap` made, taken down once.
        Watch::Tap(port, source) => unsafe {
            CGEventTapEnable(port, false);
            CFRunLoopRemoveSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
            CFRelease(source.cast());
            CFMachPortInvalidate(port);
            CFRelease(port.cast());
        },
        // SAFETY: the token the monitor gave.
        Watch::Own(monitor, _) => unsafe { NSEvent::removeMonitor(&monitor) },
    }
}

/// No double tap is wanted: nothing watches the keys.
pub fn stop_taps() {
    if let Some(w) = WATCH.take() {
        unwatch(w);
    }
}

pub fn tap_note() -> Option<&'static str> {
    WATCH.with_borrow(|w| match w {
        Some(Watch::Own(_, note)) => *note,
        _ => None,
    })
}

/// Watches the keys, asking for Input Monitoring when it is missing. Without the tap our own
/// events are still watched (`tap_note` says why). Main thread.
pub fn watch_taps() -> Result<(), String> {
    watch_session();
    // SAFETY: no arguments; the request shows the system's prompt once and returns at once.
    let allowed = unsafe { CGPreflightListenEventAccess() || CGRequestListenEventAccess() };
    if WATCH.with_borrow(|w| matches!(w, Some(Watch::Tap(..)))) {
        return Ok(());
    }
    let tap = allowed.then(make_tap).and_then(|made| {
        made.inspect_err(|call| crate::dlog!("double tap: {} failed although listening is allowed", *call)).ok()
    });
    let note = crate::macinput::tap_note_for(allowed, tap.is_some());
    // The monitor that runs already stays; only the reason may have changed.
    if tap.is_none()
        && WATCH.with_borrow_mut(|w| match w {
            Some(Watch::Own(_, old)) => {
                *old = note;
                true
            }
            _ => false,
        })
    {
        return Ok(());
    }
    stop_taps();
    let watch = tap.or_else(|| own_monitor(note)).ok_or_else(|| "Double-tap hotkeys cannot watch the keyboard".to_string())?;
    WATCH.set(Some(watch));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The machine timed by the clock the tap reads, with real waits between the changes.
    #[test]
    fn double_tap_is_timed_by_the_uptime_clock() {
        const CTRL: u64 = 1 << 18;
        let ms = Duration::from_millis;
        let mut taps = crate::macinput::Taps::new(&[(1, 0)], crate::doubletap::MIN_DELAY, crate::doubletap::MAX_DELAY);
        let mut tap_with_gap = |gap: Duration| {
            let mut fired = Vec::new();
            for flags in [CTRL, 0, CTRL, 0] {
                std::thread::sleep(gap);
                fired.extend(crate::macinput::mac_tap_event(0x3B, flags, uptime()).map_or(Vec::new(), |e| taps.feed(e)));
            }
            fired
        };
        assert_eq!(tap_with_gap(ms(40)), vec![1]);
        assert!(tap_with_gap(ms(400)).is_empty(), "too slow");
        let before = uptime();
        std::thread::sleep(ms(100));
        let passed = uptime() - before;
        assert!((0.1..5.0).contains(&passed), "seconds: {passed}");
    }

    #[test]
    fn foreground_tokens_name_apps_or_views() {
        assert_eq!(token_kind(0x7f00), Token::View(0x7f00));
        assert_eq!(token_kind(-412), Token::App(412));
        assert_eq!(token_kind(0), Token::Nothing);
    }

    #[test]
    fn forgetting_a_window_drops_its_state() {
        let v = 0x1234_5000;
        with_state(|m| m.insert(v, (true, 0.3)));
        forget(v);
        assert!(with_state(|m| !m.contains_key(&v)));
    }

    #[test]
    fn a_cloaked_window_shows_nothing_and_the_fade_comes_back() {
        assert_eq!(shown_alpha(true, 0.7), 0.0);
        assert_eq!(shown_alpha(false, 0.5), 0.5);
        assert_eq!(shown_alpha(false, 3.0), 1.0);
    }
}
