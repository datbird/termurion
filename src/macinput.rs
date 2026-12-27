//! The decisions behind the Mac's input extras (Services, esc feedback, trackpad gestures, the
//! fn key, double taps), kept apart from AppKit so every OS tests them.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use crate::doubletap::{Ev, Machine};
use crate::keyproto::Sides;
use crate::mouse::Mods;
use crate::pointer::PointerBinding;

/// What the Mac's view and monitors tell the app.
#[derive(Clone, Debug, PartialEq)]
pub enum MacInput {
    /// swipeWithEvent: deltas.
    Swipe(f64, f64),
    ThreeFingerTap,
    /// The fn key went down or up.
    FnChanged,
    /// A service put text in the pasteboard for the session.
    ServicesText(String),
}

// --- Services ---

/// NSPasteboardTypeString, the one type iTerm2 accepts.
const TEXT_TYPE: &str = "public.utf8-plain-text";

/// validRequestorForSendType:returnType: (PTYTextView.m).
pub fn services_accepts(send: Option<&str>, ret: Option<&str>, has_selection: bool) -> bool {
    let text = |t: &str| t == TEXT_TYPE;
    send.is_none_or(|t| has_selection && text(t)) && ret.is_none_or(text)
}

/// A selection is offered to services only up to this many cells (PTYTextView.m).
pub fn services_offers(selected_cells: usize, columns: usize) -> bool {
    selected_cells > 0 && selected_cells <= columns.saturating_mul(10_000)
}

/// The selection a service gets, cut at maximumBytesToProvideToServices.
pub fn services_selection(selection: Option<String>, cap: i64) -> Option<String> {
    let mut s = selection?;
    let mut end = s.len().min(usize::try_from(cap).unwrap_or(0));
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    (!s.is_empty()).then_some(s)
}

// --- Esc feedback ---

/// The Touch Bar's keyboard type: iTerm2 only mitigates its missing esc key (PTYSession.m).
pub const TOUCH_BAR_KEYBOARD: i64 = 198;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EscSettings {
    pub haptic: bool,
    pub sound: bool,
    pub visual: bool,
}

/// What one key press asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EscFeedback {
    pub haptic: bool,
    pub sound: bool,
    pub visual: bool,
}

pub fn esc_feedback(s: EscSettings, is_esc: bool, repeat: bool, keyboard_type: i64) -> EscFeedback {
    if !is_esc || repeat || keyboard_type != TOUCH_BAR_KEYBOARD {
        return EscFeedback::default();
    }
    EscFeedback { haptic: s.haptic, sound: s.sound, visual: s.visual }
}

// --- Trackpad gestures ---

pub const THREE_FINGER_CLICK: &str = "ThreeFingerClick";
pub const SWIPE_RIGHT: &str = "ThreeFingerSwipeRight";
pub const SWIPE_LEFT: &str = "ThreeFingerSwipeLeft";
pub const SWIPE_UP: &str = "ThreeFingerSwipeUp";
pub const SWIPE_DOWN: &str = "ThreeFingerSwipeDown";
pub const FORCE_TOUCH: &str = "ForceTouchSingleClick";

/// The gestures a binding can name, with iTerm2's names (PointerPrefsController.m).
pub const GESTURES: [(&str, &str); 6] = [
    (THREE_FINGER_CLICK, "Three-finger Tap"),
    (SWIPE_RIGHT, "Three-finger Swipe Right"),
    (SWIPE_LEFT, "Three-finger Swipe Left"),
    (SWIPE_UP, "Three-finger Swipe Up"),
    (SWIPE_DOWN, "Three-finger Swipe Down"),
    (FORCE_TOUCH, "Force Touch Single Click"),
];

pub fn gesture_binding(map: &toml::Table, gesture: &str, mods: Mods) -> Option<PointerBinding> {
    map.get(&crate::pointer::gesture_key(gesture, mods)).and_then(PointerBinding::from_value)
}

/// swipeWithEvent: (PointerController.m): a positive x is a swipe to the left.
pub fn swipe_gesture(dx: f64, dy: f64) -> Option<&'static str> {
    let x = if dx > 0.0 { Some(SWIPE_LEFT) } else if dx < 0.0 { Some(SWIPE_RIGHT) } else { None };
    if dy > 0.0 {
        Some(SWIPE_UP)
    } else if dy < 0.0 {
        Some(SWIPE_DOWN)
    } else {
        x
    }
}

/// ThreeFingerTapGestureRecognizer: three fingers down and all up again within a second, still.
#[derive(Debug, Default)]
pub struct Touches {
    fingers: usize,
    first: Option<f64>,
    three: bool,
    moved: bool,
}

impl Touches {
    /// `touching` is how many fingers are down now.
    pub fn began(&mut self, touching: usize, time: f64) {
        if self.fingers == 0 && touching > 0 {
            self.moved = false;
            self.three = false;
            self.first = Some(time);
        }
        if touching == 3 {
            self.three = true;
        }
        // A fourth finger, or a count that went down and up again, is no tap.
        if touching > 3 || (self.three && touching < 3) {
            self.first = None;
        }
        self.fingers = touching;
    }

    pub fn moved(&mut self) {
        self.moved = true;
    }

    /// `left` fingers stay down. True when that was a tap.
    pub fn ended(&mut self, left: usize, time: f64) -> bool {
        self.fingers = left;
        if left > 0 {
            return false;
        }
        let tap = self.three && !self.moved && self.first.is_some_and(|t| time - t < 1.0);
        self.first = None;
        self.three = false;
        tap
    }

    pub fn cancelled(&mut self) {
        *self = Touches::default();
    }

    /// A click, drag or scroll: whatever the fingers do next is no tap.
    pub fn cancel(&mut self) {
        self.first = None;
    }

    pub fn fingers(&self) -> usize {
        self.fingers
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tap {
    MiddleClick,
    Perform(PointerBinding),
    QuickLook,
    Nothing,
}

/// A three-finger tap without a click. `system` is macOS's own three-finger tap choice.
pub fn three_finger_tap(emulates_middle: bool, map: &toml::Table, mods: Mods, system: Option<i64>) -> Tap {
    if emulates_middle {
        Tap::MiddleClick
    } else if let Some(b) = gesture_binding(map, THREE_FINGER_CLICK, mods) {
        Tap::Perform(b)
    } else if system == Some(2) {
        Tap::QuickLook
    } else {
        Tap::Nothing
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Press {
    Middle,
    Bound(PointerBinding),
    Native,
}

/// A real click with `fingers` on the trackpad (PTYMouseHandler.m mouseDown).
pub fn three_finger_press(fingers: usize, emulates_middle: bool, map: &toml::Table, mods: Mods) -> Press {
    if fingers != 3 {
        Press::Native
    } else if emulates_middle {
        Press::Middle
    } else {
        gesture_binding(map, THREE_FINGER_CLICK, mods).map_or(Press::Native, Press::Bound)
    }
}

/// The pressure stage last seen; a force click is the step up to stage 2.
#[derive(Clone, Copy, Debug, Default)]
pub struct ForceStage(i64);

impl ForceStage {
    pub fn feed(&mut self, stage: i64) -> bool {
        let was = std::mem::replace(&mut self.0, stage);
        stage == 2 && was < 2
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Force {
    Perform(PointerBinding),
    QuickLook,
    Nothing,
}

/// `system` is macOS's "Look up & data detectors: force click" choice.
pub fn force_click(map: &toml::Table, mods: Mods, system: bool) -> Force {
    match gesture_binding(map, FORCE_TOUCH, mods) {
        Some(b) => Force::Perform(b),
        None if system => Force::QuickLook,
        None => Force::Nothing,
    }
}

// --- The fn key ---

/// "Remap fn key to:" left alone (kPreferenceModifierTagFunction).
pub const FN_UNMAPPED: i64 = 10;

/// NSEvent's key code for fn, and its modifier flag.
const FN_KEY_CODE: u16 = 0x3F;
const FN_FLAG: u64 = 1 << 23;

static FN_HELD: AtomicBool = AtomicBool::new(false);

/// Whether the physical fn key is down (arrows and F keys carry the flag without it).
pub fn fn_held() -> bool {
    FN_HELD.load(Ordering::Relaxed)
}

pub fn set_fn_held(on: bool) {
    FN_HELD.store(on, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FnKey(bool);

impl FnKey {
    /// One flags-changed event. Whether fn is down.
    pub fn flags_changed(&mut self, key_code: u16, flags: u64) -> bool {
        if key_code == FN_KEY_CODE {
            self.0 = flags & FN_FLAG != 0;
        } else if flags & FN_FLAG == 0 {
            // Its release was missed.
            self.0 = false;
        }
        self.0
    }
}

/// The modifiers while fn is held: the key it is remapped to, or itself for the profile's
/// "fn key:" bucky bit.
pub fn fn_remap(tag: i64, held: bool, mut mods: Mods, mut sides: Sides) -> (Mods, Sides) {
    if !held {
        return (mods, sides);
    }
    if tag == FN_UNMAPPED {
        sides.func = true;
    }
    for vk in crate::remap::targets(tag) {
        match vk {
            0xA2 => (mods.ctrl, sides.lctrl) = (true, true),
            0xA3 => (mods.ctrl, sides.rctrl) = (true, true),
            0xA4 => (mods.alt, sides.lalt) = (true, true),
            0xA5 => (mods.alt, sides.ralt) = (true, true),
            0x5B => (mods.cmd, sides.lwin) = (true, true),
            0x5C => (mods.cmd, sides.rwin) = (true, true),
            _ => {}
        }
    }
    (mods, sides)
}

/// The "Remap fn key to:" choice, for the key translator winit calls.
static FN_TAG: AtomicI64 = AtomicI64::new(FN_UNMAPPED);

pub fn set_fn_tag(tag: i64) {
    FN_TAG.store(tag, Ordering::Relaxed);
}

/// macOS turns fn with an arrow or Delete into another key; a remapped fn takes that back
/// (iTermModifierRemapper.m reverseFnKeyTranslationIfNeeded:). Key codes are NSEvent's.
pub fn fn_reverse(key_code: u16, held: bool, tag: i64) -> Option<(u16, char)> {
    if !held || tag == FN_UNMAPPED {
        return None;
    }
    Some(match key_code {
        0x74 => (0x7E, '\u{f700}'),
        0x79 => (0x7D, '\u{f701}'),
        0x73 => (0x7B, '\u{f702}'),
        0x77 => (0x7C, '\u{f703}'),
        0x75 => (0x33, '\u{7f}'),
        _ => return None,
    })
}

/// `fn_reverse` with the fn key and setting as they are now.
pub fn fn_translation(key_code: u16) -> Option<(u16, char)> {
    fn_reverse(key_code, fn_held(), FN_TAG.load(Ordering::Relaxed))
}

// --- Double-tap hotkeys ---

/// iTerm2's tap for double taps: key downs (10) and flags changes (12), listening only, which
/// is what Input Monitoring grants (iTermEventTap.m).
pub const TAP_EVENT_MASK: u64 = (1 << 10) | (1 << 12);
pub const TAP_OPTION_LISTEN_ONLY: u32 = 1;

/// Why only our own keys are watched: Input Monitoring is missing, or the system refused the
/// tap although it is allowed. None when the tap runs.
pub fn tap_note_for(allowed: bool, tapped: bool) -> Option<&'static str> {
    match (tapped, allowed) {
        (true, _) => None,
        (false, false) => Some("Double-tap hotkeys work only while Termurion is active. To use them everywhere, allow Termurion in System Settings > Privacy & Security > Input Monitoring, then restart it."),
        (false, true) => Some("Double-tap hotkeys work only while Termurion is active: Input Monitoring is allowed, but macOS refused the keyboard event tap. Restarting Termurion may help."),
    }
}

/// Tapped events count only while our login session is the active one, on the console
/// (iTermEventTap.m shouldHandleEvents). A session that does not say is taken to be.
pub fn tap_handles(session_active: bool, on_console: Option<bool>) -> bool {
    session_active && on_console != Some(false)
}

/// The Windows virtual key of a macOS modifier key code.
fn mac_modifier_vk(key_code: u16) -> Option<u32> {
    Some(match key_code {
        0x3B => 0xA2,
        0x3E => 0xA3,
        0x38 => 0xA0,
        0x3C => 0xA1,
        0x3A => 0xA4,
        0x3D => 0xA5,
        0x37 => 0x5B,
        0x36 => 0x5C,
        _ => return None,
    })
}

/// A flags-changed event as the double-tap machine reads it. None for Caps Lock and fn.
pub fn mac_tap_event(key_code: u16, flags: u64, seconds: f64) -> Option<Ev> {
    let vk = mac_modifier_vk(key_code)?;
    // The device's own left and right bits, both of them, and the general modifier flag.
    let (own, both, general) = match vk {
        0xA2 => (0x1, 0x2001, 1 << 18),
        0xA3 => (0x2000, 0x2001, 1 << 18),
        0xA0 => (0x2, 0x6, 1 << 17),
        0xA1 => (0x4, 0x6, 1 << 17),
        0xA4 => (0x20, 0x60, 1 << 19),
        0xA5 => (0x40, 0x60, 1 << 19),
        0x5B => (0x8, 0x18, 1 << 20),
        _ => (0x10, 0x18, 1 << 20),
    };
    let down = if flags & both != 0 { flags & own != 0 } else { flags & general != 0 };
    Some(Ev { vk, down, time: Duration::from_secs_f64(seconds.max(0.0)), scan: 0 })
}

/// One machine per profile that asked for a double tap.
#[derive(Default)]
pub struct Taps(Vec<(u32, Machine)>);

impl Taps {
    pub fn new(taps: &[(u32, u8)], min: Duration, max: Duration) -> Taps {
        Taps(taps.iter().map(|&(id, m)| (id, Machine::new(m, min, max))).collect())
    }

    /// The ids whose double tap this event completes.
    pub fn feed(&mut self, e: Ev) -> Vec<u32> {
        self.0.iter_mut().filter_map(|(id, m)| m.event(e).then_some(*id)).collect()
    }

    /// A key that is no modifier: a tap in progress is over.
    pub fn other_key(&mut self, time: Duration) {
        self.feed(Ev { vk: 0, down: true, time, scan: 0 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointer::PointerBinding;
    use std::time::Duration;

    const NONE: Mods = Mods { shift: false, alt: false, ctrl: false, cmd: false };

    fn setting(key: &str) -> &'static crate::schema::Setting {
        crate::schema::find_global(key).unwrap_or_else(|| panic!("{key} is missing"))
    }

    fn bound(gesture: &str, action: &str) -> toml::Table {
        let mut map = toml::Table::new();
        map.insert(format!("Gesture,{gesture},,"), PointerBinding::new(action, "").to_value());
        map
    }

    /// PTYTextView.m validRequestorForSendType: and writeSelectionToPasteboard:.
    #[test]
    fn services_send_selection_as_text() {
        const TEXT: &str = "public.utf8-plain-text";
        assert!(services_accepts(Some(TEXT), None, true));
        assert!(!services_accepts(Some(TEXT), None, false), "nothing selected, nothing to send");
        assert!(services_accepts(None, Some(TEXT), false), "a service may type text into the session");
        assert!(!services_accepts(Some("NSStringPboardType"), None, true), "iTerm2 takes one type");
        assert!(!services_accepts(Some("public.tiff"), None, true));
        assert!(!services_accepts(None, Some("public.tiff"), true));
        assert_eq!(services_selection(Some("ls -l".into()), 100_000).as_deref(), Some("ls -l"));
        assert_eq!(services_selection(Some("a\u{e9}b".into()), 2).as_deref(), Some("a"), "the cap is in bytes and cuts no character");
        assert_eq!(services_selection(Some(String::new()), 100), None);
        assert_eq!(services_selection(None, 100), None);
        assert!(services_offers(800_000, 80) && !services_offers(800_001, 80) && !services_offers(0, 80));
        let s = setting("MaximumBytesToProvideToServices");
        assert_eq!((s.default.clone(), s.tab.as_str()), (Some(toml::Value::Integer(100_000)), "Advanced"));
    }

    /// The rows of the macOS input features work on macOS, and are greyed out only elsewhere.
    #[test]
    fn mac_input_rows_are_enabled_on_macos() {
        let profile_fn = crate::schema::find("Function Key").expect("Function Key");
        let rows = ["FunctionKey", "ThreeFingerEmulates", "HapticFeedbackForEsc", "SoundForEsc", "VisualIndicatorForEsc", "MaximumBytesToProvideToServices", "PerformDictionaryLookupOnQuickLook"].map(setting);
        for s in rows.iter().copied().chain([profile_fn]) {
            assert_eq!((!s.macos_only, s.only_on.as_deref()), (true, Some("macos")), "{}", s.key);
            assert_eq!(s.unavailable_here(), !cfg!(target_os = "macos"), "{}", s.key);
        }
    }

    /// PTYSession.m mitigateTouchBarStupidityForEvent: and its three settings.
    #[test]
    fn esc_feedback_follows_the_three_settings() {
        for (key, label) in [("HapticFeedbackForEsc", "Haptic feedback when pressing esc"), ("SoundForEsc", "Key click for esc key"), ("VisualIndicatorForEsc", "Visual esc key indicator")] {
            let s = setting(key);
            assert_eq!((s.label.as_str(), s.default.clone()), (label, Some(toml::Value::Boolean(false))), "{key}");
        }
        let on = EscSettings { haptic: true, sound: true, visual: true };
        let bar = TOUCH_BAR_KEYBOARD;
        assert_eq!(esc_feedback(on, true, false, bar), EscFeedback { haptic: true, sound: true, visual: true });
        assert_eq!(esc_feedback(EscSettings { sound: false, ..on }, true, false, bar), EscFeedback { haptic: true, sound: false, visual: true });
        assert_eq!(esc_feedback(EscSettings::default(), true, false, bar), EscFeedback::default());
        assert_eq!(esc_feedback(on, false, false, bar), EscFeedback::default(), "another key");
        assert_eq!(esc_feedback(on, true, true, bar), EscFeedback::default(), "a repeat");
        assert_eq!(esc_feedback(on, true, false, 40), EscFeedback::default(), "a keyboard with a real esc key");
    }

    /// PTYMouseHandler.m, PointerController threeFingerTap: and ThreeFingerTapGestureRecognizer.m.
    #[test]
    fn three_finger_tap_runs_the_pointer_action() {
        let map = bound("ThreeFingerClick", "kNextTabPointerAction");
        assert!(matches!(three_finger_tap(false, &map, NONE, None), Tap::Perform(b) if b.action == "kNextTabPointerAction"));
        assert_eq!(three_finger_tap(true, &map, NONE, None), Tap::MiddleClick, "emulation wins over the binding");
        assert_eq!(three_finger_tap(false, &toml::Table::new(), NONE, Some(2)), Tap::QuickLook);
        assert_eq!(three_finger_tap(false, &toml::Table::new(), NONE, None), Tap::Nothing);

        let mut t = Touches::default();
        t.began(1, 1.0);
        t.began(3, 1.05);
        assert_eq!(t.fingers(), 3);
        assert!(t.ended(0, 1.2), "three down and up again, still");
        t.began(3, 2.0);
        t.moved();
        assert!(!t.ended(0, 2.1), "a swipe is not a tap");
        t.began(3, 3.0);
        assert!(!t.ended(0, 4.5), "held too long");
        t.began(3, 5.0);
        t.began(4, 5.1);
        assert!(!t.ended(0, 5.2), "four fingers");
        t.began(2, 6.0);
        assert!(!t.ended(0, 6.1), "two fingers");
        t.began(3, 7.0);
        t.cancel();
        assert!(!t.ended(0, 7.1), "a click or a scroll cancels it");

        assert_eq!(three_finger_press(3, true, &map, NONE), Press::Middle);
        assert!(matches!(three_finger_press(3, false, &map, NONE), Press::Bound(_)));
        assert_eq!(three_finger_press(3, false, &toml::Table::new(), NONE), Press::Native);
        assert_eq!(three_finger_press(1, true, &map, NONE), Press::Native);

        let swipes = crate::globals::keymaps::factory_pointer();
        for ((dx, dy), action) in [((1.0, 0.0), "kPrevTabPointerAction"), ((-1.0, 0.0), "kNextTabPointerAction"), ((0.0, 1.0), "kNextWindowPointerAction"), ((0.0, -1.0), "kPrevWindowPointerAction")] {
            let g = swipe_gesture(dx, dy).expect("a direction");
            assert_eq!(gesture_binding(swipes, g, NONE).expect("iTerm2's default").action, action, "{g}");
        }
        assert_eq!(swipe_gesture(0.0, 0.0), None);
    }

    /// PointerController pressureChangeWithEvent: (stage 2, once per press).
    #[test]
    fn force_touch_runs_the_pointer_action() {
        let mut f = ForceStage::default();
        assert_eq!([1, 2, 2, 1, 2].map(|s| f.feed(s)), [false, true, false, false, true]);
        let map = bound("ForceTouchSingleClick", "kSmartSelectionPointerAction");
        assert!(matches!(force_click(&map, NONE, true), Force::Perform(b) if b.action == "kSmartSelectionPointerAction"));
        assert_eq!(force_click(&toml::Table::new(), NONE, true), Force::QuickLook);
        assert_eq!(force_click(&toml::Table::new(), NONE, false), Force::Nothing);
        assert_eq!(force_click(&map, Mods { cmd: true, ..NONE }, false), Force::Nothing, "modifiers are part of the binding");
        assert_eq!(setting("PerformDictionaryLookupOnQuickLook").default, Some(toml::Value::Boolean(true)));
        assert_eq!(crate::pointer::key_label("Gesture,ForceTouchSingleClick,,"), "Force Touch Single Click");
    }

    /// Remap fn key to (global) and fn key: (profile, a bucky bit).
    #[test]
    fn fn_remap_follows_the_setting() {
        let values: Vec<i64> = setting("FunctionKey").choices.iter().filter_map(|c| c.value.as_integer()).collect();
        assert_eq!(values, vec![11, 12, 2, 3, 7, 8, 10]);
        let plain = (NONE, Sides::default());
        let (mods, sides) = fn_remap(10, true, plain.0, plain.1);
        assert_eq!((mods, sides.func), (NONE, true), "unmapped: fn stays fn");
        let (mods, sides) = fn_remap(11, true, plain.0, plain.1);
        assert!(mods.ctrl && sides.lctrl && !sides.func);
        let (mods, sides) = fn_remap(8, true, plain.0, plain.1);
        assert!(mods.cmd && sides.rwin);
        let (mods, sides) = fn_remap(3, true, plain.0, plain.1);
        assert!(mods.alt && sides.ralt);
        assert_eq!(fn_remap(11, false, plain.0, plain.1), plain);

        let mut p = crate::profile::Profile::new("fn");
        let held = Sides { func: true, ..Sides::default() };
        assert_eq!(crate::keyproto::cook(NONE, held, crate::keyproto::Bucky::from_profile(&p)), 0, "Normal");
        for (value, bit) in [(1, 16), (2, 32), (3, 8)] {
            p.set("Function Key", toml::Value::Integer(value));
            let b = crate::keyproto::Bucky::from_profile(&p);
            assert_eq!(crate::keyproto::cook(NONE, held, b), bit);
            assert_eq!(crate::keyproto::cook(NONE, Sides::default(), b), 0, "fn not held");
        }

        // Page Up, Page Down, Home, End and Forward Delete go back to the arrows and Delete.
        let arrows = [(0x74, 0x7E, '\u{f700}'), (0x79, 0x7D, '\u{f701}'), (0x73, 0x7B, '\u{f702}'), (0x77, 0x7C, '\u{f703}'), (0x75, 0x33, '\u{7f}')];
        for (from, to, c) in arrows {
            assert_eq!(fn_reverse(from, true, 11), Some((to, c)), "{from:#x}");
            assert_eq!(fn_reverse(from, true, 10), None, "fn keeps macOS's translation when not remapped");
            assert_eq!(fn_reverse(from, false, 11), None, "a real Page Up key");
        }
        assert_eq!(fn_reverse(0x00, true, 11), None, "a letter");

        let mut k = FnKey::default();
        assert!(k.flags_changed(0x3F, 1 << 23));
        assert!(k.flags_changed(0x38, (1 << 17) | (1 << 23)), "another modifier leaves it held");
        assert!(!k.flags_changed(0x38, 0), "a release that was missed");
        assert!(k.flags_changed(0x3F, 1 << 23));
        assert!(!k.flags_changed(0x3F, 0));
    }

    #[test]
    fn double_tap_note_tells_the_two_failures_apart() {
        assert_eq!(tap_note_for(true, true), None);
        assert!(tap_note_for(false, false).unwrap().contains("allow Termurion"));
        let refused = tap_note_for(true, false).unwrap();
        assert!(refused.contains("is allowed") && !refused.contains("allow Termurion"), "{refused}");
    }

    #[test]
    fn double_tap_skips_an_inactive_session() {
        assert!(tap_handles(true, Some(true)) && tap_handles(true, None));
        assert!(!tap_handles(false, Some(true)), "switched away");
        assert!(!tap_handles(true, Some(false)), "another user has the console");
    }

    #[test]
    fn double_tap_listens_only() {
        assert_eq!(TAP_EVENT_MASK, 0x1400, "key down and flags changed, nothing else");
        assert_eq!(TAP_OPTION_LISTEN_ONLY, 1, "kCGEventTapOptionListenOnly");
    }

    /// The flags-changed monitor's events drive the same machine as Windows' hook.
    #[test]
    fn double_tap_fires_on_macos_monitor_events() {
        const CTRL: u64 = 1 << 18;
        const SHIFT: u64 = 1 << 17;
        let tap = |t: &mut Taps, code: u16, flags: u64, at: f64| mac_tap_event(code, flags, at).map_or(Vec::new(), |e| t.feed(e));
        let (min, max) = (Duration::from_millis(10), Duration::from_millis(300));
        let mut t = Taps::new(&[(3, 0), (4, 1)], min, max);
        assert!(tap(&mut t, 0x3B, CTRL | 0x1, 1.00).is_empty());
        assert!(tap(&mut t, 0x3B, 0, 1.05).is_empty());
        assert!(tap(&mut t, 0x3E, CTRL | 0x2000, 1.10).is_empty(), "right Control counts too");
        assert_eq!(tap(&mut t, 0x3E, 0, 1.15), vec![3]);
        // Synthetic events carry no left/right bits.
        for (flags, at) in [(SHIFT, 2.00), (0, 2.05), (SHIFT, 2.10)] {
            assert!(tap(&mut t, 0x38, flags, at).is_empty());
        }
        assert_eq!(tap(&mut t, 0x38, 0, 2.15), vec![4]);
        // A letter between the taps.
        assert!(tap(&mut t, 0x3B, CTRL, 3.00).is_empty());
        assert!(tap(&mut t, 0x3B, 0, 3.05).is_empty());
        t.other_key(Duration::from_secs_f64(3.07));
        assert!(tap(&mut t, 0x3B, CTRL, 3.10).is_empty());
        assert!(tap(&mut t, 0x3B, 0, 3.15).is_empty());
        assert_eq!(mac_tap_event(0x39, 1 << 16, 1.0).map(|e| e.vk), None, "Caps Lock");
    }
}
