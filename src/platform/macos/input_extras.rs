//! What winit's view does not do on the Mac: Services, the three-finger swipe and tap, the fn
//! key, the haptic tap and dictionary look up. The methods are added to the view's class, as
//! `key_claim` does; only terminal views act on them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, c_void};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, Once};

use objc2::encode::{Encode, Encoding, RefEncode};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{AnyThread, ClassType, MainThreadMarker, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventMask, NSHapticFeedbackManager, NSHapticFeedbackPattern, NSHapticFeedbackPerformanceTime, NSHapticFeedbackPerformer, NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypeString, NSTouchPhase, NSTouchTypeMask, NSView,
};
use objc2_foundation::{NSArray, NSAttributedString, NSPoint, NSString, NSUserDefaults};

use crate::macinput::{self, FnKey, MacInput, Touches};

/// Told the view (0 for the fn key, which is no view's) and what happened.
pub type Sink = Arc<dyn Fn(isize, MacInput) + Send + Sync>;

/// The focused session of a view: whether it has a selection, and the text a service gets.
pub struct Source {
    pub has_selection: Box<dyn Fn() -> bool>,
    pub selection: Box<dyn Fn() -> Option<String>>,
}

static SINK: Mutex<Option<Sink>> = Mutex::new(None);

thread_local! {
    static VIEWS: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
    static SOURCES: RefCell<HashMap<usize, Source>> = RefCell::new(HashMap::new());
    static TOUCHES: RefCell<Touches> = RefCell::new(Touches::default());
}

fn tell(view: isize, input: MacInput) {
    let sink = SINK.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(sink) = sink {
        sink(view, input);
    }
}

fn address(view: &AnyObject) -> isize {
    view as *const AnyObject as isize
}

fn registered(view: &AnyObject) -> bool {
    VIEWS.with_borrow(|v| v.contains(&(view as *const AnyObject as usize)))
}

pub fn set_services_source(view: isize, source: Source) {
    SOURCES.with_borrow_mut(|s| s.insert(view as usize, source));
}

pub fn forget(view: isize) {
    let none_left = VIEWS.with_borrow_mut(|v| {
        v.remove(&(view as usize));
        v.is_empty()
    });
    SOURCES.with_borrow_mut(|s| s.remove(&(view as usize)));
    if none_left {
        unwatch_fn();
    }
}

/// How many fingers are on the trackpad over a terminal.
pub fn fingers() -> usize {
    TOUCHES.with_borrow(Touches::fingers)
}

/// A click or a scroll came: no tap from these fingers.
pub fn cancel_tap() {
    TOUCHES.with_borrow_mut(Touches::cancel);
}

extern "C-unwind" fn swipe(this: &AnyObject, _sel: Sel, event: &NSEvent) {
    if registered(this) {
        tell(address(this), MacInput::Swipe(event.deltaX(), event.deltaY()));
    } else {
        // SAFETY: the view's own default.
        let _: () = unsafe { msg_send![super(this, NSView::class()), swipeWithEvent: event] };
    }
}

fn touching(this: &AnyObject, event: &NSEvent, phase: NSTouchPhase) -> usize {
    let view = this.downcast_ref::<NSView>();
    event.touchesMatchingPhase_inView(phase, view).count()
}

extern "C-unwind" fn touches_began(this: &AnyObject, _sel: Sel, event: &NSEvent) {
    if registered(this) {
        let n = touching(this, event, NSTouchPhase::Began | NSTouchPhase::Stationary);
        TOUCHES.with_borrow_mut(|t| t.began(n, event.timestamp()));
    }
}

extern "C-unwind" fn touches_moved(this: &AnyObject, _sel: Sel, _event: &NSEvent) {
    if registered(this) {
        TOUCHES.with_borrow_mut(Touches::moved);
    }
}

extern "C-unwind" fn touches_ended(this: &AnyObject, _sel: Sel, event: &NSEvent) {
    if registered(this) {
        let left = touching(this, event, NSTouchPhase::Stationary);
        if TOUCHES.with_borrow_mut(|t| t.ended(left, event.timestamp())) {
            tell(address(this), MacInput::ThreeFingerTap);
        }
    }
}

extern "C-unwind" fn touches_cancelled(this: &AnyObject, _sel: Sel, _event: &NSEvent) {
    if registered(this) {
        TOUCHES.with_borrow_mut(Touches::cancelled);
    }
}

extern "C-unwind" fn valid_requestor(this: &AnyObject, _sel: Sel, send: Option<&NSString>, ret: Option<&NSString>) -> *const AnyObject {
    let (send_text, ret_text) = (send.map(ToString::to_string), ret.map(ToString::to_string));
    if registered(this) {
        let key = this as *const AnyObject as usize;
        let has = send.is_some() && SOURCES.with_borrow(|s| s.get(&key).is_some_and(|s| (s.has_selection)()));
        if macinput::services_accepts(send_text.as_deref(), ret_text.as_deref(), has) {
            return this;
        }
    }
    // SAFETY: the responder chain's own answer.
    unsafe { msg_send![super(this, NSView::class()), validRequestorForSendType: send, returnType: ret] }
}

extern "C-unwind" fn write_selection(this: &AnyObject, _sel: Sel, board: &NSPasteboard, _types: &NSArray<NSString>) -> Bool {
    let key = this as *const AnyObject as usize;
    let Some(text) = SOURCES.with_borrow(|s| s.get(&key).and_then(|s| (s.selection)())) else { return Bool::NO };
    // SAFETY: a constant the framework defines.
    let kind = unsafe { NSPasteboardTypeString };
    // SAFETY: no owner: the data is set right away.
    unsafe { board.declareTypes_owner(&NSArray::from_slice(&[kind]), None) };
    Bool::new(board.setString_forType(&NSString::from_str(&text), kind))
}

extern "C-unwind" fn read_selection(this: &AnyObject, _sel: Sel, board: &NSPasteboard) -> Bool {
    if !registered(this) {
        return Bool::NO;
    }
    // SAFETY: a constant the framework defines.
    let text = board.stringForType(unsafe { NSPasteboardTypeString }).map(|s| s.to_string()).unwrap_or_default();
    if text.is_empty() {
        return Bool::NO;
    }
    tell(address(this), MacInput::ServicesText(text));
    Bool::YES
}

/// Classes already given the methods.
static DONE: Mutex<Option<HashSet<usize>>> = Mutex::new(None);

fn add_methods(class: &AnyClass) -> Result<(), String> {
    let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
    let done = done.get_or_insert_with(HashSet::new);
    let key = class as *const AnyClass as usize;
    if done.contains(&key) {
        return Ok(());
    }
    let b = Bool::ENCODING.to_string();
    let event: extern "C-unwind" fn(&AnyObject, Sel, &NSEvent) = swipe;
    let requestor: extern "C-unwind" fn(&AnyObject, Sel, Option<&NSString>, Option<&NSString>) -> *const AnyObject = valid_requestor;
    let write: extern "C-unwind" fn(&AnyObject, Sel, &NSPasteboard, &NSArray<NSString>) -> Bool = write_selection;
    let read: extern "C-unwind" fn(&AnyObject, Sel, &NSPasteboard) -> Bool = read_selection;
    // SAFETY (each transmute): same-size function pointers matching the type string beside it.
    let methods: [(Sel, Imp, String); 8] = unsafe {
        [
            (sel!(swipeWithEvent:), std::mem::transmute::<_, Imp>(event), "v@:@".into()),
            (sel!(touchesBeganWithEvent:), std::mem::transmute::<_, Imp>(touches_began as extern "C-unwind" fn(_, _, _)), "v@:@".into()),
            (sel!(touchesMovedWithEvent:), std::mem::transmute::<_, Imp>(touches_moved as extern "C-unwind" fn(_, _, _)), "v@:@".into()),
            (sel!(touchesEndedWithEvent:), std::mem::transmute::<_, Imp>(touches_ended as extern "C-unwind" fn(_, _, _)), "v@:@".into()),
            (sel!(touchesCancelledWithEvent:), std::mem::transmute::<_, Imp>(touches_cancelled as extern "C-unwind" fn(_, _, _)), "v@:@".into()),
            (sel!(validRequestorForSendType:returnType:), std::mem::transmute::<_, Imp>(requestor), "@@:@@".into()),
            (sel!(writeSelectionToPasteboard:types:), std::mem::transmute::<_, Imp>(write), format!("{b}@:@@")),
            (sel!(readSelectionFromPasteboard:), std::mem::transmute::<_, Imp>(read), format!("{b}@:@")),
        ]
    };
    for (sel, imp, types) in methods {
        let types = CString::new(types).map_err(|e| e.to_string())?;
        // SAFETY: adds a method the class has none of; the class lives forever.
        let added = unsafe { objc2::ffi::class_addMethod(class as *const AnyClass as *mut AnyClass, sel, imp, types.as_ptr()) };
        // One of ours from a try that failed further on is as good as added.
        let ours = class.instance_method(sel).is_some_and(|m| m.implementation() as usize == imp as usize);
        if !added.as_bool() && !ours {
            return Err(format!("The view class {} already answers {}.", class.name().to_string_lossy(), sel.name().to_string_lossy()));
        }
    }
    done.insert(key);
    Ok(())
}

static ONCE: Once = Once::new();

thread_local! {
    /// The fn key's monitor, kept while a terminal view is up.
    static FN_MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
}

/// Services' types (iTermApplicationDelegate.m), the key translator and the input context bypass.
fn once(mtm: MainThreadMarker) {
    ONCE.call_once(|| {
        // SAFETY: constants the framework defines.
        let (file, string) = unsafe { (NSPasteboardTypeFileURL, NSPasteboardTypeString) };
        NSApplication::sharedApplication(mtm).registerServicesMenuSendTypes_returnTypes(&NSArray::from_slice(&[string]), &NSArray::from_slice(&[file, string]));
        // winit reads fn with an arrow as the arrow again when fn is remapped.
        winit::platform::macos::set_key_translator(macinput::fn_translation);
        // Option as Meta or Esc+ keeps its keys out of the input context, as iTerm2 does.
        winit::platform::macos::set_input_context_bypass(|_flags, has_chars| crate::platform::keys::option_skips_input_context(has_chars));
    });
}

fn watch_fn() {
    if FN_MONITOR.with_borrow(Option::is_some) {
        return;
    }
    let state = RefCell::new(FnKey::default());
    let handler = block2::RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit hands the monitor a live event.
        let ev = unsafe { event.as_ref() };
        let held = state.borrow_mut().flags_changed(ev.keyCode(), ev.modifierFlags().bits() as u64);
        if held != macinput::fn_held() {
            macinput::set_fn_held(held);
            tell(0, MacInput::FnChanged);
        }
        event.as_ptr()
    });
    // SAFETY: the block returns the event it was given.
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::FlagsChanged, &handler) };
    FN_MONITOR.set(monitor);
}

fn unwatch_fn() {
    if let Some(monitor) = FN_MONITOR.take() {
        // SAFETY: the token addLocalMonitor gave, removed once.
        unsafe { NSEvent::removeMonitor(&monitor) };
        macinput::set_fn_held(false);
    }
}

/// A terminal view: it offers Services and hears the trackpad's gestures.
pub fn install(view: isize, sink: Sink) -> Result<(), String> {
    let Some(mtm) = MainThreadMarker::new() else { return Err("Gestures can only be set up on the main thread.".to_string()) };
    if view == 0 {
        return Err("There is no view for gestures.".to_string());
    }
    // SAFETY: the app passes the live NSView of its window.
    let obj: &AnyObject = unsafe { &*(view as *const AnyObject) };
    let Some(ns_view) = obj.downcast_ref::<NSView>() else { return Err("The window handle is not an NSView.".to_string()) };
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    add_methods(obj.class())?;
    ns_view.setAllowedTouchTypes(NSTouchTypeMask::Indirect);
    VIEWS.with_borrow_mut(|v| v.insert(view as usize));
    once(mtm);
    watch_fn();
    Ok(())
}

/// MultitouchSupport's actuator calls (Haptics/iTermHapticActuator.m, from HapticKey). They
/// work with no finger on the trackpad, which NSHapticFeedbackManager does not.
struct Multitouch {
    create: unsafe extern "C" fn(u64) -> *const c_void,
    open: unsafe extern "C" fn(*const c_void) -> i32,
    close: unsafe extern "C" fn(*const c_void) -> i32,
    actuate: unsafe extern "C" fn(*const c_void, i32, u32, f32, f32) -> i32,
}

/// The built-in trackpads' Multitouch IDs iTerm2 knows.
const TRACKPADS: [u64; 2] = [0x200000001000000, 0x300000080500000];
/// The strong click, and the value iTerm2 passes for a touch down.
const STRONG: i32 = 6;
const TOUCH_DOWN: f32 = 2.0;

/// The calls, looked up once. None, said once in the log, on a system without them.
fn multitouch() -> Option<&'static Multitouch> {
    static FOUND: std::sync::OnceLock<Option<Multitouch>> = std::sync::OnceLock::new();
    FOUND
        .get_or_init(|| {
            let found = load_multitouch();
            if found.is_none() {
                crate::dlog!("MultitouchSupport is missing; the system haptic is used");
            }
            found
        })
        .as_ref()
}

fn load_multitouch() -> Option<Multitouch> {
    // SAFETY: a fixed system path; the handle stays open for the process.
    let lib = unsafe { libc::dlopen(c"/System/Library/PrivateFrameworks/MultitouchSupport.framework/MultitouchSupport".as_ptr(), libc::RTLD_LAZY) };
    if lib.is_null() {
        return None;
    }
    let find = |name: &std::ffi::CStr| {
        // SAFETY: a live handle and a terminated name.
        let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
        (!p.is_null()).then_some(p)
    };
    // SAFETY: each symbol has the signature iTerm2 declares for it (FutureMethods.h).
    unsafe {
        Some(Multitouch {
            create: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u64) -> *const c_void>(find(c"MTActuatorCreateFromDeviceID")?),
            open: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void) -> i32>(find(c"MTActuatorOpen")?),
            close: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void) -> i32>(find(c"MTActuatorClose")?),
            actuate: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void, i32, u32, f32, f32) -> i32>(find(c"MTActuatorActuate")?),
        })
    }
}

thread_local! {
    /// The open actuator, null when none is.
    static ACTUATOR: std::cell::Cell<*const c_void> = const { std::cell::Cell::new(std::ptr::null()) };
}

/// Clicks the trackpad through its actuator. False when there is none to click.
fn actuate() -> bool {
    actuate_with(multitouch())
}

fn actuate_with(mt: Option<&Multitouch>) -> bool {
    let Some(mt) = mt else { return false };
    // A second go with a fresh actuator, as iTerm2 does when one has gone stale.
    for _ in 0..2 {
        let mut actuator = ACTUATOR.get();
        if actuator.is_null() {
            for id in TRACKPADS {
                // SAFETY: an ID in, a retained actuator or null out.
                let made = unsafe { (mt.create)(id) };
                if made.is_null() {
                    continue;
                }
                // SAFETY: the actuator just made.
                if unsafe { (mt.open)(made) } == 0 {
                    actuator = made;
                } else {
                    // SAFETY: the create's one reference.
                    unsafe { core_foundation_sys::base::CFRelease(made.cast()) };
                }
                break;
            }
            ACTUATOR.set(actuator);
        }
        if actuator.is_null() {
            return false;
        }
        // SAFETY: an open actuator.
        if unsafe { (mt.actuate)(actuator, STRONG, 0, 0.0, TOUCH_DOWN) } == 0 {
            return true;
        }
        // SAFETY: open, and released once: the cell is cleared with it.
        unsafe {
            (mt.close)(actuator);
            core_foundation_sys::base::CFRelease(actuator.cast());
        }
        ACTUATOR.set(std::ptr::null());
    }
    false
}

pub fn haptic() {
    if !actuate() {
        let performer = NSHapticFeedbackManager::defaultPerformer();
        performer.performFeedbackPattern_performanceTime(NSHapticFeedbackPattern::Generic, NSHapticFeedbackPerformanceTime::Now);
    }
}

pub fn key_click() {
    super::sound::play_key_click();
}

#[repr(C)]
struct CGEvent {
    _private: [u8; 0],
}

// SAFETY: the encoding of a CGEventRef.
unsafe impl RefEncode for CGEvent {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__CGEvent", &[]));
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventGetIntegerValueField(event: *const c_void, field: u32) -> i64;
}

/// The keyboard type of the key event being handled (kCGKeyboardEventKeyboardType).
pub fn keyboard_type() -> Option<i64> {
    let mtm = MainThreadMarker::new()?;
    keyboard_type_of(&*NSApplication::sharedApplication(mtm).currentEvent()?)
}

fn keyboard_type_of(event: &NSEvent) -> Option<i64> {
    // SAFETY: -[NSEvent CGEvent] gives a CGEventRef that lives with the event.
    let cg: *const CGEvent = unsafe { msg_send![event, CGEvent] };
    // SAFETY: a live CGEventRef.
    (!cg.is_null()).then(|| unsafe { CGEventGetIntegerValueField(cg.cast(), 10) })
}

/// Whether macOS is set to look up on a force click.
pub fn system_force_click() -> bool {
    NSUserDefaults::standardUserDefaults().boolForKey(&NSString::from_str("com.apple.trackpad.forceClick"))
}

/// macOS's three-finger tap choice (2 is look up).
pub fn system_three_finger_tap() -> i64 {
    NSUserDefaults::standardUserDefaults().integerForKey(&NSString::from_str("com.apple.trackpad.threeFingerTapGesture")) as i64
}

/// The dictionary's popover for `word`, its baseline at (x, y) in the view's points from the top left.
pub fn show_definition(view: isize, word: &str, x: f64, y: f64) {
    if !VIEWS.with_borrow(|v| v.contains(&(view as usize))) {
        return;
    }
    // SAFETY: a registered view is alive (`forget` runs when its window goes).
    let obj: &AnyObject = unsafe { &*(view as *const AnyObject) };
    let text: Retained<NSAttributedString> = NSAttributedString::initWithString(NSAttributedString::alloc(), &NSString::from_str(word));
    // SAFETY: NSView's showDefinitionForAttributedString:atPoint:.
    let _: () = unsafe { msg_send![obj, showDefinitionForAttributedString: &*text, atPoint: NSPoint::new(x, y)] };
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::runtime::ClassBuilder;
    use objc2_app_kit::{NSEventModifierFlags, NSEventType};

    /// The runtime takes every method, once, on a view class that has none of them (winit's).
    #[test]
    fn three_finger_and_services_methods_join_a_view_class() {
        let class = ClassBuilder::new(c"TermurionInputExtrasTestView", NSView::class()).expect("a new name").register();
        add_methods(class).unwrap();
        add_methods(class).unwrap();
        for sel in [sel!(swipeWithEvent:), sel!(touchesEndedWithEvent:), sel!(validRequestorForSendType:returnType:), sel!(writeSelectionToPasteboard:types:), sel!(readSelectionFromPasteboard:)] {
            assert!(class.instance_method(sel).is_some(), "{sel:?}");
        }
    }

    /// R-E6a: the Services glue itself, on a real pasteboard: a registered view with a selection
    /// answers for text, writes its selection, and reads a service's text back to the sink; one
    /// with no source writes nothing.
    #[test]
    fn services_glue_moves_text_through_a_pasteboard() {
        let view = objc2::runtime::NSObject::new();
        let obj: &AnyObject = &view;
        let key = obj as *const AnyObject as usize;
        let board = NSPasteboard::pasteboardWithUniqueName();
        // SAFETY: a constant the framework defines.
        let text = unsafe { NSPasteboardTypeString };
        let types = NSArray::from_slice(&[text]);
        assert!(!write_selection(obj, sel!(writeSelectionToPasteboard:types:), &board, &types).as_bool(), "no source: nothing to give");
        VIEWS.with_borrow_mut(|v| v.insert(key));
        set_services_source(key as isize, Source { has_selection: Box::new(|| true), selection: Box::new(|| Some("picked".to_string())) });
        let answer = valid_requestor(obj, sel!(validRequestorForSendType:returnType:), Some(text), None);
        assert_eq!(answer, obj as *const AnyObject, "the view answers for its selection");
        assert!(write_selection(obj, sel!(writeSelectionToPasteboard:types:), &board, &types).as_bool());
        assert_eq!(board.stringForType(text).map(|s| s.to_string()).as_deref(), Some("picked"));
        let got = Arc::new(Mutex::new(Vec::new()));
        let sink = got.clone();
        *SINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(move |v, input| sink.lock().unwrap().push((v, input))));
        board.clearContents();
        assert!(!read_selection(obj, sel!(readSelectionFromPasteboard:), &board).as_bool(), "an empty pasteboard gives nothing");
        board.setString_forType(&NSString::from_str("from a service"), text);
        assert!(read_selection(obj, sel!(readSelectionFromPasteboard:), &board).as_bool());
        assert!(matches!(&got.lock().unwrap()[..], [(v, MacInput::ServicesText(t))] if *v == key as isize && t == "from a service"));
        forget(key as isize);
        assert!(!read_selection(obj, sel!(readSelectionFromPasteboard:), &board).as_bool(), "a view gone takes nothing");
        *SINK.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // SAFETY: a pasteboard this test made, released once.
        let _: () = unsafe { msg_send![&*board, releaseGlobally] };
    }

    /// The private calls may go away in a later macOS: without them nothing is actuated, so
    /// `haptic` takes the system's performer.
    #[test]
    fn esc_feedback_falls_back_without_the_haptic_actuator() {
        assert!(!actuate_with(None));
        if multitouch().is_none() {
            assert!(!actuate());
        }
    }

    /// The CGEvent read matches AppKit's own type (a debug build checks it on every send).
    #[test]
    fn esc_feedback_reads_the_keyboard_type() {
        let none = NSString::from_str("");
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::new(0.0, 0.0), NSEventModifierFlags::empty(), 0.0, 0, None, &none, &none, false, 53,
        )
        .expect("a key event");
        assert!(keyboard_type_of(&event).is_some());
    }
}
