//! VoiceOver reads the panes through AccessKit's macOS adapter: each pane is an
//! `NSAccessibilityElement` with the text area role, under the window's content view (winit's
//! view). The view's class is given `accessibilityChildren`, `accessibilityFocusedUIElement` and
//! `accessibilityHitTest:` once; each answers from the window's adapter and adds what AppKit
//! already gives (the browser panes' web views are subviews and keep their own elements). A view
//! with no host answers as AppKit would. Everything here runs on the main thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use accesskit::{ActionHandler, ActionRequest, ActivationHandler, TreeUpdate};
use accesskit_macos::Adapter as AxTree;
use objc2::encode::Encode;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_foundation::{NSPoint, NSRect};

use super::super::Unsupported;
use super::super::a11y::{Request, WindowSnapshot, deliver, mark_reading, readers};
use crate::a11y_text::{Speech, route};

pub fn available() -> Result<(), Unsupported> {
    Ok(())
}

struct Activation {
    send: Arc<dyn Fn(Request) + Send + Sync>,
    active: Arc<AtomicBool>,
}

impl ActivationHandler for Activation {
    /// VoiceOver asked first: the adapter shows a placeholder until the next publish brings the
    /// whole tree.
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        mark_reading(&self.active, true);
        (self.send)(Request::Attach);
        None
    }
}

/// The last published snapshot, for the action handler (AppKit calls it on the main thread, never
/// while a publish holds the window's state).
type Shown = Arc<Mutex<Arc<WindowSnapshot>>>;

/// A client's action goes to the window thread as the request the Windows provider sends.
struct Actions {
    shown: Shown,
    send: Arc<dyn Fn(Request) + Send + Sync>,
}

impl ActionHandler for Actions {
    fn do_action(&mut self, request: ActionRequest) {
        let snap = self.shown.lock().unwrap_or_else(|e| e.into_inner()).clone();
        deliver(&*self.send, route(&snap, &request));
    }
}

struct State {
    adapter: AxTree,
    activation: Activation,
    speech: Speech,
    focused: Option<bool>,
}

thread_local! {
    static HOSTS: RefCell<HashMap<isize, Rc<RefCell<State>>>> = RefCell::new(HashMap::new());
}

fn state_of(view: isize) -> Option<Rc<RefCell<State>>> {
    HOSTS.with(|h| h.borrow().get(&view).cloned())
}

/// The view class given the methods, and its superclass (what a view with no host asks).
static PATCHED: OnceLock<(usize, usize)> = OnceLock::new();
/// Every window class given the focus forwarder, with its superclass (terminal windows and the
/// hotkey window's panel may differ).
static WINDOW_CLASSES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// The superclass to ask for a window of `class` or a subclass of one that was given the forwarder.
fn window_sup(mut class: Option<&AnyClass>) -> Option<&'static AnyClass> {
    let list = WINDOW_CLASSES.lock().unwrap_or_else(|e| e.into_inner());
    while let Some(c) = class {
        if let Some((_, s)) = list.iter().find(|(k, _)| *k == c as *const AnyClass as usize) {
            // SAFETY: a class pointer stored at patch time; classes live as long as the process.
            return Some(unsafe { &*(*s as *const AnyClass) });
        }
        class = c.superclass();
    }
    None
}

fn sup(p: &OnceLock<(usize, usize)>) -> Option<&'static AnyClass> {
    // SAFETY: a class pointer stored at patch time; classes live as long as the process.
    p.get().map(|(_, s)| unsafe { &*(*s as *const AnyClass) })
}

fn key(this: &AnyObject) -> isize {
    this as *const AnyObject as isize
}

extern "C-unwind" fn children(this: &AnyObject, _sel: Sel) -> *mut AnyObject {
    let Some(s) = sup(&PATCHED) else { return std::ptr::null_mut() };
    // SAFETY: NSView answers accessibilityChildren with an autoreleased array or nil.
    let theirs: *mut AnyObject = unsafe { msg_send![super(this, s), accessibilityChildren] };
    let Some(st) = state_of(key(this)) else { return theirs };
    let Ok(mut g) = st.try_borrow_mut() else { return theirs };
    let State { adapter, activation, .. } = &mut *g;
    let ours = adapter.view_children(activation) as *mut AnyObject;
    drop(g);
    if ours.is_null() || theirs.is_null() {
        return if ours.is_null() { theirs } else { ours };
    }
    // SAFETY: both are NSArrays; the result is autoreleased.
    unsafe { msg_send![&*ours, arrayByAddingObjectsFromArray: &*theirs] }
}

extern "C-unwind" fn focused(this: &AnyObject, _sel: Sel) -> *mut AnyObject {
    let Some(s) = sup(&PATCHED) else { return std::ptr::null_mut() };
    if let Some(st) = state_of(key(this))
        && let Ok(mut g) = st.try_borrow_mut()
    {
        let State { adapter, activation, .. } = &mut *g;
        let ours = adapter.focus(activation) as *mut AnyObject;
        if !ours.is_null() {
            return ours;
        }
    }
    // SAFETY: NSView's own answer.
    unsafe { msg_send![super(this, s), accessibilityFocusedUIElement] }
}

/// Whether the screen point falls on a shown subview (a browser pane's web view).
fn on_subview(this: &AnyObject, point: NSPoint) -> bool {
    // SAFETY: plain NSView and NSWindow getters on the main thread.
    unsafe {
        let window: *mut AnyObject = msg_send![this, window];
        let subviews: *mut AnyObject = msg_send![this, subviews];
        if window.is_null() || subviews.is_null() {
            return false;
        }
        let n: usize = msg_send![&*subviews, count];
        (0..n).any(|i| {
            let v: *mut AnyObject = msg_send![&*subviews, objectAtIndex: i];
            let hidden: bool = msg_send![&*v, isHidden];
            if hidden {
                return false;
            }
            let frame: NSRect = msg_send![&*v, frame];
            let in_window: NSRect = msg_send![this, convertRect: frame, toView: std::ptr::null::<AnyObject>()];
            let on_screen: NSRect = msg_send![&*window, convertRectToScreen: in_window];
            let (o, z) = (on_screen.origin, on_screen.size);
            (o.x..o.x + z.width).contains(&point.x) && (o.y..o.y + z.height).contains(&point.y)
        })
    }
}

extern "C-unwind" fn hit_test(this: &AnyObject, _sel: Sel, point: NSPoint) -> *mut AnyObject {
    let Some(s) = sup(&PATCHED) else { return std::ptr::null_mut() };
    // SAFETY: NSView's window getter. Without a window the adapter cannot place the point.
    let window: *mut AnyObject = unsafe { msg_send![this, window] };
    if !window.is_null()
        && !on_subview(this, point)
        && let Some(st) = state_of(key(this))
        && let Ok(mut g) = st.try_borrow_mut()
    {
        let State { adapter, activation, .. } = &mut *g;
        let ours = adapter.hit_test(accesskit_macos::NSPoint::new(point.x, point.y), activation) as *mut AnyObject;
        if !ours.is_null() {
            return ours;
        }
    }
    // SAFETY: NSView's own answer.
    unsafe { msg_send![super(this, s), accessibilityHitTest: point] }
}

/// The window forwards its focused element to the view while the terminal has the keyboard (a web
/// view that has it answers as AppKit would).
extern "C-unwind" fn window_focused(this: &AnyObject, _sel: Sel) -> *mut AnyObject {
    let Some(s) = window_sup(Some(this.class())) else { return std::ptr::null_mut() };
    // SAFETY: NSWindow getters on the main thread.
    unsafe {
        let content: *mut AnyObject = msg_send![this, contentView];
        let first: *mut AnyObject = msg_send![this, firstResponder];
        if !content.is_null() && content == first && state_of(content as isize).is_some() {
            return msg_send![&*content, accessibilityFocusedUIElement];
        }
        msg_send![super(this, s), accessibilityFocusedUIElement]
    }
}

/// Gives `class` the methods once; Err when another class was given them first (one view class
/// draws every terminal window).
fn patch(slot: &OnceLock<(usize, usize)>, class: &AnyClass, methods: &[(Sel, Imp, String)]) -> Result<(), String> {
    let mut fresh = false;
    let (c, _) = *slot.get_or_init(|| {
        fresh = true;
        (class as *const AnyClass as usize, class.superclass().map_or(0, |s| s as *const AnyClass as usize))
    });
    if c != class as *const AnyClass as usize {
        return Err(format!("the window view is a {}, not the view screen reader support was set up for", class.name().to_string_lossy()));
    }
    if fresh {
        add_methods(class, methods);
    }
    Ok(())
}

fn add_methods(class: &AnyClass, methods: &[(Sel, Imp, String)]) {
    for (sel, imp, types) in methods {
        let Ok(types) = CString::new(types.as_str()) else { continue };
        // SAFETY: each function matches its type string; the class lives forever.
        let added = unsafe { objc2::ffi::class_addMethod(class as *const AnyClass as *mut AnyClass, *sel, *imp, types.as_ptr()) };
        if !added.as_bool() {
            crate::dlog!("access: the {} class already answers {}", crate::dlog::name(&class.name().to_string_lossy()), crate::dlog::name(&sel.name().to_string_lossy()));
        }
    }
}

fn patch_classes(view: &AnyObject) -> Result<(), String> {
    let obj = <*mut AnyObject as Encode>::ENCODING;
    let id_sel = format!("{obj}@:");
    let point = format!("{obj}@:{}", NSPoint::ENCODING);
    let c: extern "C-unwind" fn(&AnyObject, Sel) -> *mut AnyObject = children;
    let f: extern "C-unwind" fn(&AnyObject, Sel) -> *mut AnyObject = focused;
    let h: extern "C-unwind" fn(&AnyObject, Sel, NSPoint) -> *mut AnyObject = hit_test;
    let w: extern "C-unwind" fn(&AnyObject, Sel) -> *mut AnyObject = window_focused;
    // SAFETY: same-size function pointers.
    let (c, f, h, w): (Imp, Imp, Imp, Imp) = unsafe { (std::mem::transmute(c), std::mem::transmute(f), std::mem::transmute(h), std::mem::transmute(w)) };
    let view_methods = [(sel!(accessibilityChildren), c, id_sel.clone()), (sel!(accessibilityFocusedUIElement), f, id_sel.clone()), (sel!(accessibilityHitTest:), h, point)];
    patch(&PATCHED, view.class(), &view_methods)?;
    // SAFETY: NSView's window getter.
    let window: *mut AnyObject = unsafe { msg_send![view, window] };
    if !window.is_null() {
        // SAFETY: a live window.
        let class = unsafe { &*window }.class();
        let key = class as *const AnyClass as usize;
        let mut list = WINDOW_CLASSES.lock().unwrap_or_else(|e| e.into_inner());
        if !list.iter().any(|(k, _)| *k == key) {
            list.push((key, class.superclass().map_or(0, |s| s as *const AnyClass as usize)));
            drop(list);
            add_methods(class, &[(sel!(accessibilityFocusedUIElement), w, id_sel)]);
        }
    }
    Ok(())
}

/// The tree of one window, kept in the main thread's table by its view.
pub struct Host {
    view: isize,
    active: Arc<AtomicBool>,
    shown: Shown,
}

impl Host {
    /// `view` is the window's content view (`platform::window::view_of`).
    pub fn install(view: isize, send: Box<dyn Fn(Request) + Send + Sync>) -> Result<Host, String> {
        if MainThreadMarker::new().is_none() || view == 0 {
            return Err("screen reader support starts on the main thread, with the window's view".into());
        }
        if state_of(view).is_some() {
            return Err("this window's view already has screen reader support".into());
        }
        // SAFETY: `view` is the live NSView of a window the app holds.
        patch_classes(unsafe { &*(view as *const AnyObject) })?;
        let active = Arc::new(AtomicBool::new(false));
        let send: Arc<dyn Fn(Request) + Send + Sync> = Arc::from(send);
        let shown = Shown::default();
        let actions = Actions { shown: shown.clone(), send: send.clone() };
        // SAFETY: as above; the adapter keeps only a weak reference to the view.
        let adapter = unsafe { AxTree::new(view as *mut c_void, false, actions) };
        let state = State { adapter, activation: Activation { send, active: active.clone() }, speech: Speech::default(), focused: None };
        HOSTS.with(|h| h.borrow_mut().insert(view, Rc::new(RefCell::new(state))));
        Ok(Host { view, active, shown })
    }

    /// Runs `f` on this window's state and raises the events it queued once the state is free
    /// (raising may ask the view for its children again).
    fn with(&self, f: impl FnOnce(&mut State) -> Vec<accesskit_macos::QueuedEvents>) {
        let Some(st) = state_of(self.view) else { return };
        let events = match st.try_borrow_mut() {
            Ok(mut g) => f(&mut g),
            Err(_) => return,
        };
        for e in events {
            e.raise();
        }
    }

    pub fn publish(&self, snap: WindowSnapshot) {
        let reading = self.active.load(Ordering::SeqCst);
        self.with(|s| {
            s.speech.set_reading(reading);
            s.speech.publish(snap);
            *self.shown.lock().unwrap_or_else(|e| e.into_inner()) = s.speech.snapshot();
            let mut out = Vec::new();
            let focused = s.speech.focused();
            if s.focused != Some(focused) {
                s.focused = Some(focused);
                out.extend(s.adapter.update_view_focus_state(focused));
            }
            let State { adapter, speech, .. } = s;
            out.extend(adapter.update_if_active(|| speech.tree()));
            out
        });
    }

    pub fn raise(&self, pane: u64, e: &crate::access::Event) {
        let reading = self.active.load(Ordering::SeqCst);
        self.with(|s| {
            s.speech.set_reading(reading);
            if !s.speech.raise(pane, e) {
                return Vec::new();
            }
            let State { adapter, speech, .. } = s;
            adapter.update_if_active(|| speech.tree()).into_iter().collect()
        });
    }

    /// The focus is part of every published tree.
    pub fn raise_focus(&self, _pane: u64) -> bool {
        true
    }

    /// Whether a client may still read this window. AccessKit's adapters build only on request,
    /// so a window here is never dropped from the asked set.
    pub fn has_clients(&self, _quiet: std::time::Duration) -> bool {
        true
    }

    /// VoiceOver (or another assistive app) has asked a window for its elements.
    pub fn listening() -> bool {
        readers() > 0
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        mark_reading(&self.active, false);
        let gone = HOSTS.with(|h| h.borrow_mut().remove(&self.view));
        // Dropped outside the table: the adapter's own drop may talk to AppKit.
        drop(gone);
    }
}

/// The hosts go with their windows.
pub fn disconnect_all() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_a11y_is_available_and_needs_a_view() {
        assert!(available().is_ok());
        assert!(Host::install(0, Box::new(|_| {})).is_err());
    }

    /// Every action VoiceOver can send reaches the window thread as a request, or as the
    /// Unsupported text, never nowhere.
    #[test]
    fn macos_actions_are_routed() {
        let got: Arc<Mutex<Vec<Request>>> = Arc::default();
        let g = got.clone();
        let shown = Shown::default();
        *shown.lock().unwrap() = Arc::new(crate::a11y_text::sample_window());
        let mut a = Actions { shown, send: Arc::new(move |r| g.lock().unwrap().push(r)) };
        for r in crate::a11y_text::sample_requests() {
            a.do_action(r);
        }
        assert_eq!(*got.lock().unwrap(), crate::a11y_text::sample_routes());
    }
}
