//! macOS `WKWebView` keyboard gate, focus, synthetic input, and context menu handling.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, sel};
use objc2_app_kit::{
    NSEvent, NSEventModifierFlags, NSEventType, NSImage, NSMenu, NSMenuItem, NSResponder,
    NSStandardKeyBindingResponding, NSUserInterfaceItemIdentification, NSView,
};
use objc2_foundation::{NSData, NSError, NSPoint, NSProcessInfo, NSRect, NSString};
use objc2_web_kit::WKWebView;

use super::world;
use super::{Inner, Poster};
use crate::browser_keys;
use crate::webhost::{
    self, Event, KeyEvent, KeyKind, MenuEntry, MenuTarget, MouseButton, MouseEvent, MouseKind,
    ViewId,
};

pub const CONTEXT_MENU_MAX_AGE: Duration = Duration::from_secs(2);

pub struct HeldMenu {
    pub items: Vec<Retained<NSMenuItem>>,
    pub location_in_view: NSPoint,
    pub created_at: Instant,
    pub bounds_at_open: Option<(i32, i32, i32, i32)>,
    pub frame_at_open: NSRect,
    pub window_frame_at_open: Option<NSRect>,
    pub parent_ptr_at_open: usize,
}

impl HeldMenu {
    pub fn is_expired(&self) -> bool {
        self.created_at.elapsed() > CONTEXT_MENU_MAX_AGE
    }
}

pub struct MenuProbe {
    pub seq: u64,
    pub px_x: i32,
    pub px_y: i32,
    pub page_uri: String,
    pub target: Option<MenuTarget>,
    pub waiting_token: Option<u64>,
}

pub struct MenuActionIvars {
    pub inner: Weak<RefCell<Inner>>,
    pub token: u64,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TermurionWebMenuTarget"]
    #[ivars = MenuActionIvars]
    pub struct MenuActionTarget;

    unsafe impl NSObjectProtocol for MenuActionTarget {}

    impl MenuActionTarget {
        #[unsafe(method(contextMenuItemPicked:))]
        unsafe fn context_menu_item_picked(&self, sender: Option<&NSMenuItem>) {
            let Some(item) = sender else { return };
            let id = u32::try_from(item.tag()).unwrap_or(0);
            if id == 0 {
                return;
            }
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                return;
            };
            let (poster, view_id) = {
                let i = inner_rc.borrow();
                (i.poster.clone(), i.id)
            };
            poster.post(Event::ContextMenuPicked {
                view: view_id,
                token: self.ivars().token,
                id,
            });
        }
    }
);

impl MenuActionTarget {
    pub fn new(mtm: MainThreadMarker, inner: Weak<RefCell<Inner>>, token: u64) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MenuActionIvars { inner, token });
        unsafe { objc2::msg_send![super(this), init] }
    }
}

/// Converts `NSEventModifierFlags` into `browser_keys` modifier bits (`SHIFT=1, CTRL=2, ALT=4, WIN=8`),
/// mapping Command (`NSEventModifierFlags::Command`) to the Shortcut key's Meta bit (`WIN`).
pub fn mods_from_flags(flags: NSEventModifierFlags) -> u8 {
    u8::from(flags.contains(NSEventModifierFlags::Shift)) * browser_keys::SHIFT
        | u8::from(flags.contains(NSEventModifierFlags::Control)) * browser_keys::CTRL
        | u8::from(flags.contains(NSEventModifierFlags::Option)) * browser_keys::ALT
        | u8::from(flags.contains(NSEventModifierFlags::Command)) * browser_keys::WIN
}

/// Converts `browser_keys` modifier bits back into `NSEventModifierFlags`.
pub fn flags_from_mods(mods: u8) -> NSEventModifierFlags {
    let mut flags = NSEventModifierFlags::empty();
    if mods & browser_keys::SHIFT != 0 {
        flags |= NSEventModifierFlags::Shift;
    }
    if mods & browser_keys::CTRL != 0 {
        flags |= NSEventModifierFlags::Control;
    }
    if mods & browser_keys::ALT != 0 {
        flags |= NSEventModifierFlags::Option;
    }
    if mods & browser_keys::WIN != 0 {
        flags |= NSEventModifierFlags::Command;
    }
    flags
}

/// Pure keyboard gate decision: asks `gate` synchronously without taking any host borrow.
pub fn key_decision(gate: &webhost::KeyGate, vk: u32, mods: u8) -> bool {
    gate.takes(vk, mods)
}

/// Evaluates `KeyGate` for a key-down `NSEvent` on `TermurionWebView`, posting `Event::Key` and
/// returning `true` when Termurion claimed the key.
pub fn handle_key_event(inner: &Weak<RefCell<Inner>>, event: &NSEvent) -> bool {
    if event.r#type() != NSEventType::KeyDown {
        return false;
    }
    let Some(inner_rc) = inner.upgrade() else {
        return false;
    };
    let (poster, view, gate) = {
        let i = inner_rc.borrow();
        (i.poster.clone(), i.id, i.key_gate.clone())
    };
    let vk = u32::from(super::super::keys::vk_of_mac(event.keyCode()));
    let mods = mods_from_flags(event.modifierFlags());
    let taken = key_decision(&gate, vk, mods);
    // An untaken key equivalent comes again as `keyDown:`; the app hears of it once.
    let seen = (view, event.timestamp().to_bits(), event.keyCode());
    if LAST_KEY.replace(Some(seen)) != Some(seen) {
        let text = event.characters().map(|s| s.to_string());
        let bare = event.charactersIgnoringModifiers().map(|s| s.to_string());
        poster.post(Event::Key {
            view,
            vk,
            mods,
            taken,
            text: crate::browser_keys::event_text(text.as_deref()),
            bare: crate::browser_keys::event_text(bare.as_deref()),
        });
    }
    taken
}

thread_local! {
    static LAST_KEY: std::cell::Cell<Option<(ViewId, u64, u16)>> = const { std::cell::Cell::new(None) };
}

pub fn handle_focus_change(inner: &Weak<RefCell<Inner>>, gained: bool) {
    let Some(inner_rc) = inner.upgrade() else {
        return;
    };
    let (poster, view) = {
        let i = inner_rc.borrow();
        (i.poster.clone(), i.id)
    };
    poster.post(Event::Focus(view, gained));
}

pub fn css_to_view_point(
    css_x: f64,
    css_y: f64,
    zoom: f64,
    mag: f64,
    bounds_height: f64,
    flipped: bool,
) -> NSPoint {
    let z = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    let m = if mag.is_finite() && mag > 0.0 { mag } else { 1.0 };
    let vx = css_x * z * m;
    let vy_raw = css_y * z * m;
    let vy = if flipped { vy_raw } else { bounds_height - vy_raw };
    NSPoint::new(vx, vy)
}

pub fn view_to_css_point(
    pt: NSPoint,
    zoom: f64,
    mag: f64,
    bounds_height: f64,
    flipped: bool,
) -> (f64, f64) {
    let z = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    let m = if mag.is_finite() && mag > 0.0 { mag } else { 1.0 };
    let scale = z * m;
    let vy = if flipped { pt.y } else { bounds_height - pt.y };
    (pt.x / scale, vy / scale)
}

pub fn view_to_phys_px(
    pt: NSPoint,
    backing_scale: f64,
    bounds_height: f64,
    flipped: bool,
) -> (i32, i32) {
    let s = if backing_scale.is_finite() && backing_scale > 0.0 {
        backing_scale
    } else {
        1.0
    };
    let vy = if flipped { pt.y } else { bounds_height - pt.y };
    ((pt.x * s).round() as i32, (vy * s).round() as i32)
}

pub fn insert_text(inner: &Rc<RefCell<Inner>>, text: &str, token: u64) {
    let (wv, poster, view_id) = {
        let i = inner.borrow();
        (i.web_view.clone(), i.poster.clone(), i.id)
    };
    let (Some(wv), Some(_mtm)) = (wv, MainThreadMarker::new()) else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("view closed".to_string()),
        });
        return;
    };
    let win = wv.window();
    let prev = win.as_ref().and_then(|w| w.firstResponder());
    let wv_resp: &NSResponder = &wv;
    let was_wv = prev
        .as_deref()
        .is_some_and(|p| std::ptr::eq(p as *const NSResponder, wv_resp as *const NSResponder));
    if !was_wv
        && let Some(ref w) = win
    {
        let _ = w.makeFirstResponder(Some(wv_resp));
    }
    let ns_text = NSString::from_str(text);
    let obj: &AnyObject = ns_text.as_ref();
    unsafe {
        wv_resp.insertText(obj);
    }
    if !was_wv
        && let Some(ref w) = win
    {
        let _ = w.makeFirstResponder(prev.as_deref());
    }
    poster.post(Event::ScriptDone {
        view: view_id,
        token,
        json: Ok("null".to_string()),
    });
}

fn key_characters(e: &KeyEvent) -> (String, String) {
    let ch = if let Some(ref t) = e.text
        && !t.is_empty()
    {
        t.clone()
    } else {
        match e.key.as_str() {
            "Enter" => "\r".to_string(),
            "Tab" => "\t".to_string(),
            "Backspace" => "\u{7f}".to_string(),
            "Escape" => "\x1b".to_string(),
            "ArrowUp" => "\u{F700}".to_string(),
            "ArrowDown" => "\u{F701}".to_string(),
            "ArrowLeft" => "\u{F702}".to_string(),
            "ArrowRight" => "\u{F703}".to_string(),
            "Delete" => "\u{F728}".to_string(),
            "Home" => "\u{F729}".to_string(),
            "End" => "\u{F72B}".to_string(),
            "PageUp" => "\u{F72C}".to_string(),
            "PageDown" => "\u{F72D}".to_string(),
            other if other.chars().count() == 1 => other.to_string(),
            _ => String::new(),
        }
    };
    let no_mods = if e.key.chars().count() == 1 {
        e.key.to_ascii_lowercase()
    } else {
        ch.clone()
    };
    (ch, no_mods)
}

pub fn dispatch_key(inner: &Rc<RefCell<Inner>>, e: &KeyEvent, token: u64) {
    let (wv, poster, view_id) = {
        let i = inner.borrow();
        (i.web_view.clone(), i.poster.clone(), i.id)
    };
    let (Some(wv), Some(_mtm)) = (wv, MainThreadMarker::new()) else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("view closed".to_string()),
        });
        return;
    };
    let ev_type = match e.kind {
        KeyKind::Up => NSEventType::KeyUp,
        KeyKind::Down | KeyKind::RawDown => NSEventType::KeyDown,
    };
    let flags = flags_from_mods(e.mods);
    let (chars, chars_no_mods) = key_characters(e);
    let key_code = u16::try_from(e.vk)
        .ok()
        .and_then(super::super::keys::mac_keycode_of_vk)
        .unwrap_or(0);
    let win_num = wv.window().map(|w| w.windowNumber()).unwrap_or(0);
    let timestamp = NSProcessInfo::processInfo().systemUptime();
    let ns_chars = NSString::from_str(&chars);
    let ns_no_mods = NSString::from_str(&chars_no_mods);
    let Some(ev) = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        ev_type,
        NSPoint::new(0.0, 0.0),
        flags,
        timestamp,
        win_num,
        None,
        &ns_chars,
        &ns_no_mods,
        false,
        key_code,
    ) else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("failed to build NSEvent for dispatch_key".to_string()),
        });
        return;
    };
    match e.kind {
        KeyKind::Down | KeyKind::RawDown => wv.keyDown(&ev),
        KeyKind::Up => wv.keyUp(&ev),
    }
    poster.post(Event::ScriptDone {
        view: view_id,
        token,
        json: Ok("null".to_string()),
    });
}

pub fn dispatch_mouse(inner: &Rc<RefCell<Inner>>, e: &MouseEvent, token: u64) {
    let (wv, poster, view_id) = {
        let i = inner.borrow();
        (i.web_view.clone(), i.poster.clone(), i.id)
    };
    let (Some(wv), Some(_mtm)) = (wv, MainThreadMarker::new()) else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("view closed".to_string()),
        });
        return;
    };
    let ev_type = match (e.kind, e.button) {
        (MouseKind::Pressed, MouseButton::Left) => NSEventType::LeftMouseDown,
        (MouseKind::Released, MouseButton::Left) => NSEventType::LeftMouseUp,
        (MouseKind::Moved, MouseButton::Left) => NSEventType::LeftMouseDragged,
        (MouseKind::Pressed, MouseButton::Right) => NSEventType::RightMouseDown,
        (MouseKind::Released, MouseButton::Right) => NSEventType::RightMouseUp,
        (MouseKind::Moved, MouseButton::Right) => NSEventType::RightMouseDragged,
        (MouseKind::Pressed, MouseButton::Middle) => NSEventType::OtherMouseDown,
        (MouseKind::Released, MouseButton::Middle) => NSEventType::OtherMouseUp,
        (MouseKind::Moved, MouseButton::Middle) => NSEventType::OtherMouseDragged,
        (MouseKind::Moved, MouseButton::None) => NSEventType::MouseMoved,
        (MouseKind::Pressed | MouseKind::Released, MouseButton::None) => {
            poster.post(Event::ScriptDone {
                view: view_id,
                token,
                json: Ok("null".to_string()),
            });
            return;
        }
    };
    let zoom = unsafe { wv.pageZoom() };
    let mag = unsafe { wv.magnification() };
    let bounds = wv.bounds();
    let flipped = wv.isFlipped();
    let view_pt = css_to_view_point(e.x, e.y, zoom, mag, bounds.size.height, flipped);
    let loc_in_win = wv.convertPoint_toView(view_pt, None);
    let win_num = wv.window().map(|w| w.windowNumber()).unwrap_or(0);
    let timestamp = NSProcessInfo::processInfo().systemUptime();
    let flags = flags_from_mods(e.mods);
    let pressure = if matches!(e.kind, MouseKind::Pressed) { 1.0 } else { 0.0 };
    let clicks = isize::try_from(e.clicks).unwrap_or(1);
    let Some(ev) = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        ev_type,
        loc_in_win,
        flags,
        timestamp,
        win_num,
        None,
        0,
        clicks,
        pressure,
    ) else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("failed to build NSEvent for dispatch_mouse".to_string()),
        });
        return;
    };
    match (e.kind, e.button) {
        (MouseKind::Pressed, MouseButton::Left) => wv.mouseDown(&ev),
        (MouseKind::Released, MouseButton::Left) => wv.mouseUp(&ev),
        (MouseKind::Moved, MouseButton::Left) => wv.mouseDragged(&ev),
        (MouseKind::Pressed, MouseButton::Right) => wv.rightMouseDown(&ev),
        (MouseKind::Released, MouseButton::Right) => wv.rightMouseUp(&ev),
        (MouseKind::Moved, MouseButton::Right) => wv.rightMouseDragged(&ev),
        (MouseKind::Pressed, MouseButton::Middle) => wv.otherMouseDown(&ev),
        (MouseKind::Released, MouseButton::Middle) => wv.otherMouseUp(&ev),
        (MouseKind::Moved, MouseButton::Middle) => wv.otherMouseDragged(&ev),
        (MouseKind::Moved, MouseButton::None) => wv.mouseMoved(&ev),
        _ => {}
    }
    poster.post(Event::ScriptDone {
        view: view_id,
        token,
        json: Ok("null".to_string()),
    });
}

fn start_target_probe(
    inner_rc: &Rc<RefCell<Inner>>,
    wv: &WKWebView,
    view_pt: NSPoint,
    waiting_token: Option<u64>,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let zoom = unsafe { wv.pageZoom() };
    let mag = unsafe { wv.magnification() };
    let bounds = wv.bounds();
    let flipped = wv.isFlipped();
    let scale = wv.window().map(|w| w.backingScaleFactor()).unwrap_or(1.0);
    let (css_x, css_y) = view_to_css_point(view_pt, zoom, mag, bounds.size.height, flipped);
    let (px_x, px_y) = view_to_phys_px(view_pt, scale, bounds.size.height, flipped);
    let page_uri = unsafe { wv.URL() }
        .and_then(|u| u.absoluteString())
        .map(|s| s.to_string())
        .unwrap_or_default();

    let seq = {
        let mut i = inner_rc.borrow_mut();
        i.menu_probe_seq = i.menu_probe_seq.wrapping_add(1).max(1);
        let seq = i.menu_probe_seq;
        i.menu_probe = Some(MenuProbe {
            seq,
            px_x,
            px_y,
            page_uri: page_uri.clone(),
            target: None,
            waiting_token,
        });
        seq
    };

    let cx = if css_x.is_finite() { css_x } else { 0.0 };
    let cy = if css_y.is_finite() { css_y } else { 0.0 };
    let script = format!(
        "const x = {cx}; const y = {cy};\n\
        const selObj = window.getSelection();\n\
        const selection = selObj ? String(selObj.toString() || '') : '';\n\
        let cur = document.elementFromPoint(x, y);\n\
        while (cur && cur.shadowRoot && cur.shadowRoot.elementFromPoint) {{\n\
            const inner = cur.shadowRoot.elementFromPoint(x, y);\n\
            if (!inner || inner === cur) break;\n\
            cur = inner;\n\
        }}\n\
        let mainFrame = (window.top === window);\n\
        let frameUri = location.href;\n\
        if (cur && cur.tagName === 'IFRAME') {{\n\
            mainFrame = false;\n\
            frameUri = cur.src || location.href;\n\
            try {{\n\
                const doc = cur.contentDocument;\n\
                if (doc) {{\n\
                    frameUri = doc.location.href;\n\
                    const r = cur.getBoundingClientRect();\n\
                    const sub = doc.elementFromPoint(x - r.left, y - r.top);\n\
                    if (sub) cur = sub;\n\
                }}\n\
            }} catch (_) {{}}\n\
        }}\n\
        let a = cur; let link = null; let linkText = null;\n\
        while (a) {{\n\
            if ((a.tagName === 'A' || a.tagName === 'AREA') && typeof a.href === 'string' && a.href) {{\n\
                link = a.href;\n\
                linkText = a.textContent || '';\n\
                break;\n\
            }}\n\
            a = a.parentElement || (a.getRootNode && a.getRootNode().host) || null;\n\
        }}\n\
        let kind = 0; let source = null;\n\
        if (cur && cur.tagName === 'IMG') {{ kind = 1; source = cur.currentSrc || cur.src || null; }}\n\
        else if (cur && cur.tagName === 'AUDIO') {{ kind = 3; source = cur.currentSrc || cur.src || null; }}\n\
        else if (cur && cur.tagName === 'VIDEO') {{ kind = 4; source = cur.currentSrc || cur.src || null; }}\n\
        else if (selection.trim().length > 0) {{ kind = 2; }}\n\
        let editable = false;\n\
        if (cur) {{\n\
            const tag = cur.tagName;\n\
            if (tag === 'TEXTAREA' || cur.isContentEditable) {{ editable = true; }}\n\
            else if (tag === 'INPUT') {{\n\
                const t = String(cur.type || 'text').toLowerCase();\n\
                editable = !/^(button|submit|reset|checkbox|radio|image|file|hidden)$/.test(t);\n\
            }}\n\
        }}\n\
        return {{ kind, editable, main_frame: mainFrame, page_uri: location.href, frame_uri: frameUri, link, link_text: linkText, source, selection: selection.length ? selection : null }};"
    );

    let weak = Rc::downgrade(inner_rc);
    let fallback_uri = page_uri;
    let block = RcBlock::new(move |val: *mut AnyObject, err: *mut NSError| {
        let Some(inner_rc) = weak.upgrade() else {
            return;
        };
        let parsed = if err.is_null() && !val.is_null() {
            world::object_to_json(unsafe { &*val }, 2 * 1024 * 1024)
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        } else {
            None
        };
        let to_post = {
            let mut i = inner_rc.borrow_mut();
            let Some(probe) = i.menu_probe.as_mut() else {
                return;
            };
            if probe.seq != seq {
                return;
            }
            let target = build_menu_target(
                parsed.as_ref(),
                &fallback_uri,
                probe.px_x,
                probe.px_y,
            );
            if let Some(tok) = probe.waiting_token.take() {
                if i.held_menus.contains(tok) {
                    Some((i.poster.clone(), i.id, tok, target))
                } else {
                    None
                }
            } else {
                probe.target = Some(target);
                None
            }
        };
        if let Some((poster, view_id, tok, target)) = to_post {
            poster.post(Event::ContextMenu {
                view: view_id,
                token: tok,
                target,
            });
        }
    });

    let client = world::client_world(mtm);
    let body_ns = NSString::from_str(&script);
    unsafe {
        wv.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
            &body_ns,
            None,
            None,
            &client,
            Some(&block),
        );
    }
}

fn build_menu_target(
    val: Option<&serde_json::Value>,
    fallback_uri: &str,
    px_x: i32,
    px_y: i32,
) -> MenuTarget {
    let mut target = MenuTarget {
        main_frame: true,
        page_uri: fallback_uri.to_string(),
        frame_uri: fallback_uri.to_string(),
        x: px_x,
        y: px_y,
        ..MenuTarget::default()
    };
    if let Some(v) = val {
        target.kind = v.get("kind").and_then(|x| x.as_i64()).unwrap_or(0) as i32;
        target.editable = v.get("editable").and_then(|x| x.as_bool()).unwrap_or(false);
        target.main_frame = v.get("main_frame").and_then(|x| x.as_bool()).unwrap_or(true);
        if let Some(p) = v.get("page_uri").and_then(|x| x.as_str())
            && !p.is_empty()
        {
            target.page_uri = p.to_string();
        }
        if let Some(f) = v.get("frame_uri").and_then(|x| x.as_str())
            && !f.is_empty()
        {
            target.frame_uri = f.to_string();
        }
        target.link = v
            .get("link")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        target.link_text = v
            .get("link_text")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        target.source = v
            .get("source")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        target.selection = v
            .get("selection")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    target.capped()
}

/// Whether `willOpenMenu:withEvent:` should capture and replace WebKit's menu instead of leaving
/// WebKit's own menu intact.
pub fn should_intercept_context_menu(
    context_menu_enabled: bool,
    visible: Option<bool>,
    pending: usize,
) -> bool {
    context_menu_enabled && visible != Some(false) && pending < webhost::MAX_PENDING_MENUS
}

pub fn on_right_mouse_down(inner: &Weak<RefCell<Inner>>, wv: &WKWebView, event: &NSEvent) {
    let Some(inner_rc) = inner.upgrade() else {
        return;
    };
    let allow = {
        let i = inner_rc.borrow();
        should_intercept_context_menu(i.setup.context_menu, i.visible, i.held_menus.len())
    };
    if !allow {
        return;
    }
    let view_pt = wv.convertPoint_fromView(event.locationInWindow(), None);
    start_target_probe(&inner_rc, wv, view_pt, None);
}

pub fn is_own_active_menu(inner: &Weak<RefCell<Inner>>, menu: &NSMenu) -> bool {
    let Some(inner_rc) = inner.upgrade() else {
        return false;
    };
    let i = inner_rc.borrow();
    i.active_menu
        .as_ref()
        .is_some_and(|m| std::ptr::eq(Retained::as_ptr(m), menu as *const NSMenu))
}

pub fn will_open_menu(
    inner: &Weak<RefCell<Inner>>,
    wv: &WKWebView,
    menu: &NSMenu,
    event: &NSEvent,
) {
    let Some(inner_rc) = inner.upgrade() else {
        return;
    };
    let (expired_refusals, allow) = {
        let mut i = inner_rc.borrow_mut();
        let expired_refusals = i.held_menus.drain_if(|m| m.is_expired());
        let allow = should_intercept_context_menu(
            i.setup.context_menu,
            i.visible,
            i.held_menus.len(),
        );
        (expired_refusals, allow)
    };
    for refuse in expired_refusals {
        refuse();
    }
    if !allow {
        return;
    }
    if wv.isHidden() || wv.isHiddenOrHasHiddenAncestor() {
        return;
    }

    let captured: Vec<Retained<NSMenuItem>> = menu.itemArray().to_vec();
    menu.removeAllItems();

    let loc_in_view = wv.convertPoint_fromView(event.locationInWindow(), None);
    let frame_at_open = wv.frame();
    let window_frame_at_open = wv.window().map(|w| w.frame());
    let parent_ptr_at_open = unsafe { wv.superview() }
        .map(|p| Retained::as_ptr(&p) as usize)
        .unwrap_or(0);

    enum ProbeState {
        PostNow(Poster, ViewId, u64, MenuTarget),
        Pending(u64),
        NeedProbe(u64),
        Hidden,
    }

    let state = {
        let mut i = inner_rc.borrow_mut();
        if !should_intercept_context_menu(i.setup.context_menu, i.visible, i.held_menus.len()) {
            ProbeState::Hidden
        } else {
            let bounds_at_open = i.last_bounds;
            let token = i.held_menus.insert(
                HeldMenu {
                    items: captured,
                    location_in_view: loc_in_view,
                    created_at: Instant::now(),
                    bounds_at_open,
                    frame_at_open,
                    window_frame_at_open,
                    parent_ptr_at_open,
                },
                |_| {},
            );
            if let Some(ref mut probe) = i.menu_probe {
                if let Some(target) = probe.target.take() {
                    i.menu_probe = None;
                    ProbeState::PostNow(i.poster.clone(), i.id, token, target)
                } else if probe.waiting_token.is_none() {
                    probe.waiting_token = Some(token);
                    ProbeState::Pending(token)
                } else {
                    ProbeState::NeedProbe(token)
                }
            } else {
                ProbeState::NeedProbe(token)
            }
        }
    };

    match state {
        ProbeState::PostNow(poster, view_id, token, target) => {
            poster.post(Event::ContextMenu {
                view: view_id,
                token,
                target,
            });
        }
        ProbeState::Pending(_) | ProbeState::Hidden => {}
        ProbeState::NeedProbe(token) => {
            start_target_probe(&inner_rc, wv, loc_in_view, Some(token));
        }
    }
}

pub fn cancel_active_menu(menu: Option<Retained<NSMenu>>) {
    if let Some(m) = menu {
        m.cancelTrackingWithoutAnimation();
    }
}

pub fn drop_pending_menus(inner: &Rc<RefCell<Inner>>) {
    let (refusals, active_menu) = {
        let mut i = inner.borrow_mut();
        i.menu_probe = None;
        (i.held_menus.drain_refusals(), i.active_menu.take())
    };
    cancel_active_menu(active_menu);
    for refuse in refusals {
        refuse();
    }
}

/// Filters captured WebKit `NSMenuItem`s, dropping any whose identifier is in `REMOVED_NATIVE`
/// and collapsing leading, trailing, or consecutive separators left behind.
pub fn filter_native_items(items: &[Retained<NSMenuItem>]) -> Vec<Retained<NSMenuItem>> {
    let mut kept: Vec<Retained<NSMenuItem>> = Vec::with_capacity(items.len());
    for item in items {
        if item.isSeparatorItem() {
            if kept.last().is_some_and(|prev| !prev.isSeparatorItem()) {
                kept.push(item.clone());
            }
            continue;
        }
        let id = item
            .identifier()
            .map(|s| s.to_string())
            .unwrap_or_default();
        if webhost::REMOVED_NATIVE.contains(&id.as_str()) {
            continue;
        }
        kept.push(item.clone());
    }
    while kept.last().is_some_and(|item| item.isSeparatorItem()) {
        kept.pop();
    }
    kept
}

/// Assembles a fresh `NSMenu` in `MenuEntry` order from Termurion's entries and WebKit's kept items.
pub fn build_context_menu(
    mtm: MainThreadMarker,
    entries: &[MenuEntry],
    native_items: &[Retained<NSMenuItem>],
    action_target: &MenuActionTarget,
) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
    menu.setAutoenablesItems(false);
    let kept_native = filter_native_items(native_items);
    let target_obj: &AnyObject = action_target.as_ref();

    let mut built: Vec<Retained<NSMenuItem>> = Vec::new();
    let push_sep = |list: &mut Vec<Retained<NSMenuItem>>| {
        if list.last().is_some_and(|prev| !prev.isSeparatorItem()) {
            list.push(NSMenuItem::separatorItem(mtm));
        }
    };

    for entry in entries {
        match entry {
            MenuEntry::Separator => push_sep(&mut built),
            MenuEntry::Native => {
                for native in &kept_native {
                    if native.isSeparatorItem() {
                        push_sep(&mut built);
                    } else {
                        built.push(native.clone());
                    }
                }
            }
            MenuEntry::Custom {
                id,
                label,
                enabled,
                icon_png,
            } => {
                let clean_label = label.replace("&&", "&");
                let ns_title = NSString::from_str(&clean_label);
                let ns_eq = NSString::from_str("");
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &ns_title,
                        Some(sel!(contextMenuItemPicked:)),
                        &ns_eq,
                    )
                };
                item.setEnabled(*enabled);
                item.setTag(isize::try_from(*id).unwrap_or(0));
                unsafe {
                    item.setTarget(Some(target_obj));
                }
                if let Some(png) = icon_png {
                    let data = NSData::with_bytes(png);
                    if let Some(img) = NSImage::initWithData(NSImage::alloc(), &data) {
                        item.setImage(Some(&img));
                    }
                }
                built.push(item);
            }
        }
    }
    while built.last().is_some_and(|item| item.isSeparatorItem()) {
        built.pop();
    }
    for item in built {
        menu.addItem(&item);
    }
    menu
}

pub fn answer_context_menu(inner: &Rc<RefCell<Inner>>, token: u64, entries: Vec<MenuEntry>) {
    let (held_opt, wv_opt, visible, last_bounds) = {
        let mut i = inner.borrow_mut();
        let mut held = None;
        i.held_menus.answer(token, |h| held = Some(h));
        (held, i.web_view.clone(), i.visible, i.last_bounds)
    };
    let Some(held) = held_opt else {
        return;
    };
    if held.is_expired() || entries.is_empty() {
        return;
    }
    let (Some(wv), Some(mtm)) = (wv_opt, MainThreadMarker::new()) else {
        return;
    };
    if visible == Some(false) || wv.isHidden() || wv.isHiddenOrHasHiddenAncestor() {
        return;
    }
    let parent_now = unsafe { wv.superview() }
        .map(|p| Retained::as_ptr(&p) as usize)
        .unwrap_or(0);
    let win_now = wv.window();
    let win_frame_now = win_now.as_ref().map(|w| w.frame());
    if win_now.is_none()
        || last_bounds != held.bounds_at_open
        || wv.frame() != held.frame_at_open
        || win_frame_now != held.window_frame_at_open
        || parent_now != held.parent_ptr_at_open
    {
        return;
    }

    let action_target = MenuActionTarget::new(mtm, Rc::downgrade(inner), token);
    let menu = build_context_menu(mtm, &entries, &held.items, &action_target);
    if menu.itemArray().is_empty() {
        return;
    }
    {
        inner.borrow_mut().active_menu = Some(menu.clone());
    }
    let wv_view: &NSView = &wv;
    let _ = menu.popUpMenuPositioningItem_atLocation_inView(
        None,
        held.location_in_view,
        Some(wv_view),
    );
    {
        inner.borrow_mut().active_menu = None;
    }
    drop(action_target);
}
