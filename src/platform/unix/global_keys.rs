//! System-wide hotkeys through the global-hotkey crate: Carbon hot keys on macOS, an X11 key grab
//! on Linux. One manager, made on the main thread; a press maps back to the ids the app registered
//! the chord under. Double-tap hotkeys are watched by the platform's key monitor (an event tap on
//! macOS, XInput2 raw events on X11). A Wayland session has neither and says so.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::hotkey::{Chord, ChordKey, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
use crate::macinput::Taps;
use crate::platform::OS_NAME;
#[cfg(not(target_os = "macos"))]
use crate::platform::Unsupported;
#[cfg(not(target_os = "macos"))]
use crate::platform::linux::doubletap as imp;
#[cfg(target_os = "macos")]
use crate::platform::macos::hotkey as imp;

type Sink = Box<dyn Fn(Vec<u32>) + Send + Sync>;
type Results = Vec<(u32, Result<(), String>)>;

const TAKEN: &str = "Another app already uses this shortcut";

struct State {
    manager: GlobalHotKeyManager,
    keys: Vec<HotKey>,
    last: Vec<(u32, Chord)>,
    /// The latest answer per id, for a request that comes while the recorder holds the chords.
    answers: HashMap<u32, Result<(), String>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Which window system the app runs on, read once from the first window's handle.
#[cfg(not(target_os = "macos"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    X11,
    Wayland,
    /// No window has been looked at yet.
    None,
}

#[cfg(not(target_os = "macos"))]
static SESSION: std::sync::OnceLock<SessionKind> = std::sync::OnceLock::new();

#[cfg(all(test, not(target_os = "macos")))]
thread_local! {
    static FORCED: std::cell::Cell<Option<SessionKind>> = const { std::cell::Cell::new(None) };
}

/// Remembers the kind of the first window; later windows change nothing.
#[cfg(not(target_os = "macos"))]
pub fn note_session(kind: SessionKind) {
    let _ = SESSION.set(kind);
}

/// The window system of the app, or `None` until a window has been seen.
#[cfg(not(target_os = "macos"))]
pub fn session_kind() -> SessionKind {
    #[cfg(test)]
    if let Some(k) = FORCED.with(|f| f.get()) {
        return k;
    }
    SESSION.get().copied().unwrap_or(SessionKind::None)
}

/// Pretends the session is `kind` on this thread only (tests).
#[cfg(all(test, not(target_os = "macos")))]
pub fn force_session(kind: Option<SessionKind>) {
    FORCED.with(|f| f.set(kind));
}

/// Why the hotkeys cannot work in this session, or None when they can be tried.
#[cfg(not(target_os = "macos"))]
pub fn session_refusal() -> Option<String> {
    match session_kind() {
        SessionKind::Wayland => Some("System-wide hotkeys need X11; Wayland has no global shortcut grab yet".into()),
        _ => crate::platform::linux::hotkey::x_server_refusal(),
    }
}

#[cfg(target_os = "macos")]
fn on_main_thread() -> bool {
    objc2::MainThreadMarker::new().is_some()
}

/// The first thread to ask is the main thread; a call from any other would build a second manager
/// whose grabs collide with the first.
#[cfg(not(target_os = "macos"))]
fn on_main_thread() -> bool {
    let me = std::thread::current().id();
    *locked(&MAIN).get_or_insert(me) == me
}

#[cfg(not(target_os = "macos"))]
static MAIN: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);

/// Forgets which thread is the main one (tests run each case on its own thread).
#[cfg(all(test, not(target_os = "macos")))]
pub fn reset_main_thread() {
    *locked(&MAIN) = None;
}

/// Whether the manager's worker answers: a hotkey no X table maps is refused by a live worker, while
/// a dead one (display lost, xkb refused) lets the request drop and `register` says Ok.
#[cfg(not(target_os = "macos"))]
pub fn worker_alive(m: &GlobalHotKeyManager) -> bool {
    let probe = HotKey::new(None, Code::Fn);
    match m.register(probe) {
        Err(_) => true,
        Ok(()) => {
            let _ = m.unregister(probe);
            false
        }
    }
}

/// Why a chord cannot work here, in words for the person, or None. The crate's X table maps the
/// apostrophe key to a keysym no keyboard has, and the X server takes Ctrl+Alt+F1 to F12 for a
/// console switch when the keymap says so.
#[cfg(not(target_os = "macos"))]
fn unusable(code: Code, mods: Modifiers) -> Option<String> {
    if code == Code::Quote {
        return Some("The apostrophe key cannot be used in a system-wide shortcut on this system; pick another key".into());
    }
    let n = match code {
        Code::F1 => 1, Code::F2 => 2, Code::F3 => 3, Code::F4 => 4, Code::F5 => 5, Code::F6 => 6,
        Code::F7 => 7, Code::F8 => 8, Code::F9 => 9, Code::F10 => 10, Code::F11 => 11, Code::F12 => 12,
        _ => return None,
    };
    // The keymap's CTRL+ALT type looks only at these, so Ctrl+Alt+Super+F`n` switches too.
    let base = mods & (Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT | Modifiers::ALT_GRAPH);
    (base == Modifiers::CONTROL | Modifiers::ALT && crate::platform::linux::hotkey::switches_console(n)).then(|| format!("Ctrl+Alt+F{n} switches to a text console on this system; pick another shortcut"))
}

#[cfg(target_os = "macos")]
fn unusable(_code: Code, _mods: Modifiers) -> Option<String> {
    None
}

/// Hotkey id (the crate's hash of the chord) to the app's ids for it.
static IDS: Mutex<Option<HashMap<u32, Vec<u32>>>> = Mutex::new(None);
static SINK: Mutex<Option<std::sync::Arc<dyn Fn(Vec<u32>) + Send + Sync>>> = Mutex::new(None);
/// Set while the shortcut recorder listens: nothing is registered then, so it gets the keys.
static PAUSED: Mutex<bool> = Mutex::new(false);

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The W3C `Code` of a PC scan code (the key's position), None for one with no such key.
pub fn code_of(key: ChordKey) -> Option<Code> {
    match key {
        ChordKey::Scan(s) => scan_code(s),
        ChordKey::Char(c) => char_code(c),
    }
}

fn scan_code(s: u32) -> Option<Code> {
    use Code::*;
    Some(match s {
        0x01 => Escape,
        0x02 => Digit1, 0x03 => Digit2, 0x04 => Digit3, 0x05 => Digit4, 0x06 => Digit5,
        0x07 => Digit6, 0x08 => Digit7, 0x09 => Digit8, 0x0A => Digit9, 0x0B => Digit0,
        0x0C => Minus, 0x0D => Equal, 0x0E => Backspace, 0x0F => Tab,
        0x10 => KeyQ, 0x11 => KeyW, 0x12 => KeyE, 0x13 => KeyR, 0x14 => KeyT,
        0x15 => KeyY, 0x16 => KeyU, 0x17 => KeyI, 0x18 => KeyO, 0x19 => KeyP,
        0x1A => BracketLeft, 0x1B => BracketRight, 0x1C => Enter,
        0x1E => KeyA, 0x1F => KeyS, 0x20 => KeyD, 0x21 => KeyF, 0x22 => KeyG,
        0x23 => KeyH, 0x24 => KeyJ, 0x25 => KeyK, 0x26 => KeyL,
        0x27 => Semicolon, 0x28 => Quote, 0x29 => Backquote, 0x2B => Backslash,
        0x2C => KeyZ, 0x2D => KeyX, 0x2E => KeyC, 0x2F => KeyV, 0x30 => KeyB, 0x31 => KeyN, 0x32 => KeyM,
        0x33 => Comma, 0x34 => Period, 0x35 => Slash,
        0x37 => NumpadMultiply, 0x39 => Space,
        0x3B => F1, 0x3C => F2, 0x3D => F3, 0x3E => F4, 0x3F => F5,
        0x40 => F6, 0x41 => F7, 0x42 => F8, 0x43 => F9, 0x44 => F10,
        0x45 => NumLock,
        0x47 => Numpad7, 0x48 => Numpad8, 0x49 => Numpad9, 0x4A => NumpadSubtract,
        0x4B => Numpad4, 0x4C => Numpad5, 0x4D => Numpad6, 0x4E => NumpadAdd,
        0x4F => Numpad1, 0x50 => Numpad2, 0x51 => Numpad3, 0x52 => Numpad0, 0x53 => NumpadDecimal,
        0x56 => IntlBackslash, 0x57 => F11, 0x58 => F12, 0x59 => NumpadEqual,
        0x64 => F13, 0x65 => F14, 0x66 => F15, 0x67 => F16,
        0x68 => F17, 0x69 => F18, 0x6A => F19, 0x6B => F20,
        0xE01C => NumpadEnter, 0xE035 => NumpadDivide,
        0xE047 => Home, 0xE048 => ArrowUp, 0xE049 => PageUp, 0xE04B => ArrowLeft, 0xE04D => ArrowRight,
        0xE04F => End, 0xE050 => ArrowDown, 0xE051 => PageDown, 0xE052 => Insert, 0xE053 => Delete,
        _ => return None,
    })
}

/// A typed character by its US-layout position: letters, digits and the punctuation keys.
fn char_code(c: char) -> Option<Code> {
    use Code::*;
    Some(match c.to_ascii_lowercase() {
        'a' => KeyA, 'b' => KeyB, 'c' => KeyC, 'd' => KeyD, 'e' => KeyE, 'f' => KeyF, 'g' => KeyG,
        'h' => KeyH, 'i' => KeyI, 'j' => KeyJ, 'k' => KeyK, 'l' => KeyL, 'm' => KeyM, 'n' => KeyN,
        'o' => KeyO, 'p' => KeyP, 'q' => KeyQ, 'r' => KeyR, 's' => KeyS, 't' => KeyT, 'u' => KeyU,
        'v' => KeyV, 'w' => KeyW, 'x' => KeyX, 'y' => KeyY, 'z' => KeyZ,
        '1' | '!' => Digit1, '2' | '@' => Digit2, '3' | '#' => Digit3, '4' | '$' => Digit4, '5' | '%' => Digit5,
        '6' | '^' => Digit6, '7' | '&' => Digit7, '8' | '*' => Digit8, '9' | '(' => Digit9, '0' | ')' => Digit0,
        '-' | '_' => Minus, '=' | '+' => Equal, '[' | '{' => BracketLeft, ']' | '}' => BracketRight,
        '\\' | '|' => Backslash, ';' | ':' => Semicolon, '\'' | '"' => Quote, '`' | '~' => Backquote,
        ',' | '<' => Comma, '.' | '>' => Period, '/' | '?' => Slash, ' ' => Space,
        _ => return None,
    })
}

/// The crate's modifiers for the app's chord bits; Win is Cmd here (SUPER, which the crate maps to Cmd).
#[allow(deprecated)]
pub fn mods_of(mods: u32) -> Modifiers {
    let mut m = Modifiers::empty();
    for (bit, flag) in [(MOD_WIN, Modifiers::SUPER), (MOD_ALT, Modifiers::ALT), (MOD_CONTROL, Modifiers::CONTROL), (MOD_SHIFT, Modifiers::SHIFT)] {
        if mods & bit != 0 {
            m |= flag;
        }
    }
    m
}

/// The double taps watched for, fed by the platform's key monitor.
static TAPS: Mutex<Option<Taps>> = Mutex::new(None);

/// Watches for `taps`; each id gets the monitor's answer.
fn set_taps(taps: &[(u32, u8)], min: Duration, max: Duration) -> Results {
    if taps.is_empty() {
        imp::stop_taps();
        *locked(&TAPS) = None;
        return Vec::new();
    }
    *locked(&TAPS) = Some(Taps::new(taps, min, max));
    let answer = imp::watch_taps();
    taps.iter().map(|(id, _)| (*id, answer.clone())).collect()
}

/// What limits the double taps that are watched, for the person to read.
pub fn tap_note() -> Option<&'static str> {
    imp::tap_note()
}

/// A modifier went down or up, from the key monitor (any thread).
pub fn tap_event(e: crate::doubletap::Ev) {
    if recording() {
        return;
    }
    let ids = locked(&TAPS).as_mut().map(|t| t.feed(e)).unwrap_or_default();
    if !ids.is_empty() {
        deliver(&SINK, ids);
    }
}

/// Some other key went down: a tap in progress is over.
pub fn tap_other_key(time: Duration) {
    if let Some(t) = locked(&TAPS).as_mut() {
        t.other_key(time);
    }
}

/// A chord's registration error as the person reads it. Carbon refuses a chord another app owns;
/// an X server answers a grab of a taken chord with an access error (`AlreadyRegistered`).
fn refusal_text(e: &global_hotkey::Error) -> String {
    match e {
        global_hotkey::Error::FailedToRegister(m) if m.contains("RegisterEventHotKey") => TAKEN.to_string(),
        global_hotkey::Error::AlreadyRegistered(_) => TAKEN.to_string(),
        e => e.to_string(),
    }
}

/// The key a chord registers as: None when the key has no macOS code.
type Resolved = Option<(Code, Modifiers)>;

fn resolve(c: &Chord) -> Resolved {
    code_of(c.key).map(|code| (code, mods_of(c.mods)))
}

/// Registrations to make, with every id that uses each. Chords that resolve to the same key
/// share one (siblings, or a Char and a Scan chord for the same key); an unmapped key stands alone.
fn plan(chords: &[(u32, Chord)]) -> Vec<(Resolved, Vec<u32>)> {
    let mut out: Vec<(Resolved, Vec<u32>)> = Vec::new();
    for (id, c) in chords {
        let r = resolve(c);
        match out.iter_mut().find(|(k, _)| r.is_some() && *k == r) {
            Some((_, ids)) => ids.push(*id),
            None => out.push((r, vec![*id])),
        }
    }
    out
}

/// Replaces the registered hotkeys with `chords`; the answer holds each chord's and tap's outcome.
pub fn set_hotkeys(chords: Vec<(u32, Chord)>, taps: Vec<(u32, u8)>, min: Duration, max: Duration) -> Result<Results, String> {
    #[cfg(not(target_os = "macos"))]
    if let Some(why) = session_refusal() {
        // Asked for double taps alone: name them.
        if chords.is_empty() && !taps.is_empty() && session_kind() == SessionKind::Wayland {
            return Err(Unsupported { feature: "Double-tap hotkeys", plural: true }.into());
        }
        return Err(why);
    }
    if !on_main_thread() {
        return Err("system-wide hotkeys can only be set on the main thread".into());
    }
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let fresh = s.is_none();
        if fresh {
            let manager = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
            *s = Some(State { manager, keys: Vec::new(), last: Vec::new(), answers: HashMap::new() });
        }
        // The probe costs one worker pass (about 50 ms): only for a new manager or chords to grab.
        #[cfg(not(target_os = "macos"))]
        if (fresh || !chords.is_empty()) && !worker_alive(&s.as_ref().expect("made above").manager) {
            *s = None;
            return Err("System-wide hotkeys could not start: the key grab lost its X connection".into());
        }
        let st = s.as_mut().expect("made above");
        st.last = chords.clone();
        let mut out = register(st, &chords, *locked(&PAUSED));
        out.extend(set_taps(&taps, min, max));
        Ok(out)
    })
}

/// Drops the earlier set, then registers each key once. While paused nothing is registered and
/// each id gets its latest answer (Ok when it has none), so a refused chord keeps its error.
fn register(st: &mut State, chords: &[(u32, Chord)], paused: bool) -> Results {
    for k in st.keys.drain(..) {
        let _ = st.manager.unregister(k);
    }
    let mut ids = HashMap::new();
    let mut out = Vec::new();
    for (resolved, group_ids) in plan(chords) {
        let result = if paused {
            None
        } else {
            Some(match resolved {
                None => Err(format!("This key has no {OS_NAME} key code")),
                Some((code, mods)) if unusable(code, mods).is_some() => Err(unusable(code, mods).unwrap_or_default()),
                Some((code, mods)) => {
                    let key = HotKey::new(if mods.is_empty() { None } else { Some(mods) }, code);
                    match st.manager.register(key) {
                        Ok(()) => {
                            st.keys.push(key);
                            ids.insert(key.id(), group_ids.clone());
                            Ok(())
                        }
                        Err(e) => Err(refusal_text(&e)),
                    }
                }
            })
        };
        for id in group_ids {
            let r = result.clone().unwrap_or_else(|| st.answers.get(&id).cloned().unwrap_or(Ok(())));
            out.push((id, r));
        }
    }
    if !paused {
        st.answers = out.iter().cloned().collect();
    }
    *locked(&IDS) = Some(ids);
    out
}

/// The shortcut recorder listens: the chords are released so it gets the keys, then taken back.
pub fn set_recording(on: bool) {
    if std::mem::replace(&mut *locked(&PAUSED), on) == on {
        return;
    }
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().as_mut() {
            let last = st.last.clone();
            register(st, &last, on);
        }
    });
}

/// Whether the shortcut recorder listens (the key claim gives it every Cmd chord then).
pub fn recording() -> bool {
    *locked(&PAUSED)
}

/// Hands presses to `sink` as the ids their chord was registered under.
pub fn set_hotkey_sink(sink: Sink) {
    *locked(&SINK) = Some(std::sync::Arc::from(sink));
    GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
        if e.state() != HotKeyState::Pressed {
            return;
        }
        let ids = locked(&IDS).as_ref().and_then(|m| m.get(&e.id()).cloned());
        if let Some(ids) = ids {
            deliver(&SINK, ids);
        }
    }));
}

/// Hands `ids` to the sink in `slot` with the lock released: a sink may set a new sink.
fn deliver(slot: &Mutex<Option<std::sync::Arc<dyn Fn(Vec<u32>) + Send + Sync>>>, ids: Vec<u32>) {
    let sink = locked(slot).clone();
    if let Some(sink) = sink {
        sink(ids);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sink that sets a new sink runs with the slot unlocked. It hung when the lock was held
    /// over the call.
    #[test]
    fn a_hotkey_sink_runs_with_its_slot_unlocked() {
        static SLOT: Mutex<Option<std::sync::Arc<dyn Fn(Vec<u32>) + Send + Sync>>> = Mutex::new(None);
        let got = std::sync::Arc::new(Mutex::new(Vec::new()));
        let g2 = got.clone();
        *locked(&SLOT) = Some(std::sync::Arc::new(move |ids: Vec<u32>| {
            g2.lock().unwrap().extend(ids);
            *locked(&SLOT) = None;
        }));
        deliver(&SLOT, vec![7]);
        assert_eq!(*got.lock().unwrap(), [7]);
        assert!(locked(&SLOT).is_none());
    }

    #[allow(deprecated)]
    #[test]
    fn every_scan_code_has_a_code() {
        for mac in 0..=0x7Fu16 {
            if let Some(s) = crate::hotkey::scan_code(mac) {
                assert!(code_of(ChordKey::Scan(s)).is_some(), "mac key {mac:#x}, scan {s:#x}");
            }
        }
        assert_eq!(code_of(ChordKey::Scan(0x1E)), Some(Code::KeyA));
        assert_eq!(code_of(ChordKey::Scan(0x3B)), Some(Code::F1));
        assert_eq!(code_of(ChordKey::Scan(0xE048)), Some(Code::ArrowUp));
        assert_eq!(code_of(ChordKey::Scan(0x39)), Some(Code::Space));
        assert_eq!(code_of(ChordKey::Char('Q')), Some(Code::KeyQ));
        assert_eq!(code_of(ChordKey::Char('/')), Some(Code::Slash));
        assert_eq!(mods_of(MOD_WIN | MOD_SHIFT), Modifiers::SUPER | Modifiers::SHIFT);
        assert_eq!(mods_of(MOD_ALT | MOD_CONTROL), Modifiers::ALT | Modifiers::CONTROL);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn double_tap_reports_wayland() {
        force_session(Some(SessionKind::Wayland));
        let e = set_hotkeys(Vec::new(), vec![(3, 0)], std::time::Duration::ZERO, std::time::Duration::ZERO).unwrap_err();
        assert_eq!(e, "Double-tap hotkeys are not available on Linux yet");
        force_session(None);
    }

    #[test]
    fn siblings_share_one_registration() {
        let c = Chord { key: ChordKey::Scan(0x39), mods: MOD_ALT };
        let d = Chord { key: ChordKey::Scan(0x3B), mods: 0 };
        let g = plan(&[(1, c), (2, d), (3, c)]);
        assert_eq!(g, vec![(resolve(&c), vec![1, 3]), (resolve(&d), vec![2])]);
    }

    #[test]
    fn a_char_and_a_scan_chord_for_one_key_share_a_registration() {
        let by_char = Chord { key: ChordKey::Char('a'), mods: MOD_ALT };
        let by_scan = Chord { key: ChordKey::Scan(0x1E), mods: MOD_ALT };
        let g = plan(&[(1, by_char), (2, by_scan)]);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].1, vec![1, 2]);
        let bad = Chord { key: ChordKey::Scan(0x9999), mods: 0 };
        assert_eq!(plan(&[(1, bad), (2, bad)]).len(), 2, "unmapped keys stay apart");
    }
}

