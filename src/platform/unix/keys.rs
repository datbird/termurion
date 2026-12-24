//! The keyboard layer on Unix. Cmd and Super come from winit's modifiers, so there is no
//! low-level hook to install; the Windows-only hook calls are no-ops. System-wide hotkeys are
//! `global_keys`: Carbon on macOS, an X11 key grab on Linux (a Wayland session says it has none).

use std::sync::{Arc, RwLock};

use crate::mouse::Mods;
use crate::remap::Tags;

/// The Windows virtual-key code for `key`, matching `platform::windows::keys::vk_of` on a US layout
/// (0 when Windows has no code for the key).
pub fn vk_of(key: winit::keyboard::PhysicalKey) -> u16 {
    let winit::keyboard::PhysicalKey::Code(code) = key else {
        return 0;
    };
    keycode_to_vk(code)
}

/// Maps a `winit::keyboard::KeyCode` to its Windows virtual-key code (US layout positions for OEM
/// punctuation), or 0 for keys Windows has no code for.
pub(crate) fn keycode_to_vk(code: winit::keyboard::KeyCode) -> u16 {
    use winit::keyboard::KeyCode::*;
    match code {
        KeyA => 0x41,
        KeyB => 0x42,
        KeyC => 0x43,
        KeyD => 0x44,
        KeyE => 0x45,
        KeyF => 0x46,
        KeyG => 0x47,
        KeyH => 0x48,
        KeyI => 0x49,
        KeyJ => 0x4A,
        KeyK => 0x4B,
        KeyL => 0x4C,
        KeyM => 0x4D,
        KeyN => 0x4E,
        KeyO => 0x4F,
        KeyP => 0x50,
        KeyQ => 0x51,
        KeyR => 0x52,
        KeyS => 0x53,
        KeyT => 0x54,
        KeyU => 0x55,
        KeyV => 0x56,
        KeyW => 0x57,
        KeyX => 0x58,
        KeyY => 0x59,
        KeyZ => 0x5A,
        Digit0 => 0x30,
        Digit1 => 0x31,
        Digit2 => 0x32,
        Digit3 => 0x33,
        Digit4 => 0x34,
        Digit5 => 0x35,
        Digit6 => 0x36,
        Digit7 => 0x37,
        Digit8 => 0x38,
        Digit9 => 0x39,
        F1 => 0x70,
        F2 => 0x71,
        F3 => 0x72,
        F4 => 0x73,
        F5 => 0x74,
        F6 => 0x75,
        F7 => 0x76,
        F8 => 0x77,
        F9 => 0x78,
        F10 => 0x79,
        F11 => 0x7A,
        F12 => 0x7B,
        F13 => 0x7C,
        F14 => 0x7D,
        F15 => 0x7E,
        F16 => 0x7F,
        F17 => 0x80,
        F18 => 0x81,
        F19 => 0x82,
        F20 => 0x83,
        F21 => 0x84,
        F22 => 0x85,
        F23 => 0x86,
        F24 => 0x87,
        ArrowLeft => 0x25,
        ArrowUp => 0x26,
        ArrowRight => 0x27,
        ArrowDown => 0x28,
        Backspace | NumpadBackspace => 0x08,
        Tab => 0x09,
        NumpadClear => 0x0C,
        Enter | NumpadEnter => 0x0D,
        Pause => 0x13,
        CapsLock => 0x14,
        KanaMode | Lang1 => 0x15,
        Lang2 => 0x19,
        Convert => 0x1C,
        NonConvert => 0x1D,
        Escape => 0x1B,
        Space => 0x20,
        PageUp => 0x21,
        PageDown => 0x22,
        End => 0x23,
        Home => 0x24,
        Select => 0x29,
        PrintScreen => 0x2C,
        Insert => 0x2D,
        Delete => 0x2E,
        Help => 0x2F,
        SuperLeft => 0x5B,
        SuperRight => 0x5C,
        ContextMenu => 0x5D,
        Sleep => 0x5F,
        Numpad0 => 0x60,
        Numpad1 => 0x61,
        Numpad2 => 0x62,
        Numpad3 => 0x63,
        Numpad4 => 0x64,
        Numpad5 => 0x65,
        Numpad6 => 0x66,
        Numpad7 => 0x67,
        Numpad8 => 0x68,
        Numpad9 => 0x69,
        NumpadMultiply => 0x6A,
        NumpadAdd => 0x6B,
        NumpadComma => 0x6C,
        NumpadSubtract => 0x6D,
        NumpadDecimal => 0x6E,
        NumpadDivide => 0x6F,
        NumLock => 0x90,
        ScrollLock => 0x91,
        NumpadEqual => 0x92,
        ShiftLeft => 0xA0,
        ShiftRight => 0xA1,
        ControlLeft => 0xA2,
        ControlRight => 0xA3,
        AltLeft => 0xA4,
        AltRight => 0xA5,
        BrowserBack => 0xA6,
        BrowserForward => 0xA7,
        BrowserRefresh => 0xA8,
        BrowserStop => 0xA9,
        BrowserSearch => 0xAA,
        BrowserFavorites => 0xAB,
        BrowserHome => 0xAC,
        AudioVolumeMute => 0xAD,
        AudioVolumeDown => 0xAE,
        AudioVolumeUp => 0xAF,
        MediaTrackNext => 0xB0,
        MediaTrackPrevious => 0xB1,
        MediaStop => 0xB2,
        MediaPlayPause => 0xB3,
        LaunchMail => 0xB4,
        MediaSelect => 0xB5,
        LaunchApp1 => 0xB6,
        LaunchApp2 => 0xB7,
        Semicolon => 0xBA,
        Equal => 0xBB,
        Comma => 0xBC,
        Minus => 0xBD,
        Period => 0xBE,
        Slash => 0xBF,
        Backquote => 0xC0,
        IntlRo => 0xC1,
        BracketLeft => 0xDB,
        Backslash => 0xDC,
        BracketRight => 0xDD,
        Quote => 0xDE,
        IntlBackslash => 0xE2,
        _ => 0,
    }
}

/// The modifier remap hook is Windows-only (winit reports Cmd and Super), so there is nothing to install.
pub fn install(_hwnd: isize, _tags: Arc<RwLock<Tags>>, _exempt: Box<dyn Fn(u16, Mods) -> bool + Send + Sync>) -> Result<(), String> {
    Ok(())
}

/// Nothing was installed, so nothing is removed.
pub fn uninstall() {}

pub fn set_remap_global(_on: bool) {}

/// There is no Start menu to keep closed.
pub fn mask_start_menu() {}

/// Whether the buttons are swapped, then the left and right button states. Unix reports nothing
/// here: winit's mouse events carry the button state, so this is (false, false, false).
pub fn mouse_buttons() -> (bool, bool, bool) {
    (false, false, false)
}

pub fn remove_window(_hwnd: isize) {}

pub fn set_web_focus(_hwnd: isize) {}

pub fn tap_note() -> Option<&'static str> {
    super::global_keys::tap_note()
}

pub fn set_hotkey_sink(sink: Box<dyn Fn(Vec<u32>) + Send + Sync>) {
    super::global_keys::set_hotkey_sink(sink)
}

/// Carbon hot keys on macOS, an X11 grab on Linux; double taps are watched by each.
pub fn set_hotkeys(chords: Vec<(u32, crate::hotkey::Chord)>, taps: Vec<(u32, u8)>, min: std::time::Duration, max: std::time::Duration) -> Result<Vec<(u32, Result<(), String>)>, String> {
    super::global_keys::set_hotkeys(chords, taps, min, max)
}

/// Why this session can have no system-wide hotkey at all (Wayland), for Settings to say; None
/// where one can be tried. It looks only at the session kind, so it is cheap to ask each frame.
pub fn session_hotkey_refusal() -> Option<String> {
    #[cfg(not(target_os = "macos"))]
    if super::global_keys::session_kind() == super::global_keys::SessionKind::Wayland {
        return super::global_keys::session_refusal();
    }
    None
}

/// The text a key types in the keyboard layout; Unix has no virtual key layout lookup, so a key types nothing here.
pub fn text_for(_vk: u16, _scan: u32, _mods: Mods) -> Option<String> {
    None
}

/// The character a punctuation virtual key types on a US layout.
pub fn punctuation(vk: u16) -> Option<char> {
    Some(match vk {
        0xBA => ';',
        0xBB => '=',
        0xBC => ',',
        0xBD => '-',
        0xBE => '.',
        0xBF => '/',
        0xC0 => '`',
        0xDB => '[',
        0xDC => '\\',
        0xDD => ']',
        0xDE => '\'',
        _ => return None,
    })
}

/// Whether macOS is set to switch input sources with Caps Lock (`TISRomanSwitchState`).
pub fn caps_lock_switches_input_source() -> bool {
    #[cfg(target_os = "macos")]
    {
        use core_foundation::base::{CFType, TCFType};
        use core_foundation::boolean::CFBoolean;
        use core_foundation::number::CFNumber;
        use core_foundation::string::CFString;
        use core_foundation_sys::preferences::{CFPreferencesAppSynchronize, CFPreferencesCopyAppValue, kCFPreferencesAnyApplication};
        unsafe {
            CFPreferencesAppSynchronize(kCFPreferencesAnyApplication);
            let key = CFString::new("TISRomanSwitchState");
            let raw = CFPreferencesCopyAppValue(key.as_concrete_TypeRef(), kCFPreferencesAnyApplication);
            if raw.is_null() {
                return false;
            }
            let val = CFType::wrap_under_create_rule(raw);
            if let Some(b) = val.downcast::<CFBoolean>() {
                return b == CFBoolean::true_value();
            }
            if let Some(n) = val.downcast::<CFNumber>() {
                return n.to_i64().unwrap_or(0) != 0;
            }
        }
    }
    false
}

/// Whether Caps Lock is currently locked. On macOS reads AppKit's live modifier flags so synthetic
/// input-source switch events carry the real lock state.
pub fn caps_lock_is_locked(was_locked: bool, pressed: bool, repeat: bool) -> bool {
    #[cfg(target_os = "macos")]
    {
        let _ = (was_locked, pressed, repeat);
        use objc2_app_kit::{NSEvent, NSEventModifierFlags};
        return NSEvent::modifierFlags_class().contains(NSEventModifierFlags::CapsLock);
    }
    #[cfg(not(target_os = "macos"))]
    if pressed && !repeat {
        !was_locked
    } else {
        was_locked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_hook_calls_are_noops() {
        let tags = Arc::new(RwLock::new(Tags::identity()));
        assert!(install(0, tags, Box::new(|_, _| false)).is_ok());
        assert_eq!(vk_of(winit::keyboard::PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified)), 0);
    }

    #[test]
    fn vk_of_matches_windows_codes() {
        use winit::keyboard::{KeyCode, NativeKeyCode, PhysicalKey};
        let vk = |c: KeyCode| vk_of(PhysicalKey::Code(c));
        assert_eq!(vk(KeyCode::KeyA), 0x41);
        assert_eq!(vk(KeyCode::Digit1), 0x31);
        assert_eq!(vk(KeyCode::F5), 0x74);
        assert_eq!(vk(KeyCode::ArrowLeft), 0x25);
        assert_eq!(vk(KeyCode::Enter), 0x0D);
        assert_eq!(vk(KeyCode::Escape), 0x1B);
        assert_eq!(vk(KeyCode::Backspace), 0x08);
        assert_eq!(vk(KeyCode::Tab), 0x09);
        assert_eq!(vk(KeyCode::Comma), 0xBC);
        assert_eq!(vk(KeyCode::NumpadAdd), 0x6B);
        assert_eq!(vk(KeyCode::F24), 0x87);
        assert_eq!(vk(KeyCode::F35), 0);
        assert_eq!(vk_of(PhysicalKey::Unidentified(NativeKeyCode::Unidentified)), 0);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn hotkeys_on_wayland_name_wayland() {
        use crate::hotkey::{Chord, ChordKey, MOD_ALT};
        use crate::platform::unix::global_keys::{force_session, SessionKind};
        force_session(Some(SessionKind::Wayland));
        let chord = Chord { key: ChordKey::Scan(0x58), mods: MOD_ALT };
        let e = set_hotkeys(vec![(1, chord)], Vec::new(), std::time::Duration::ZERO, std::time::Duration::ZERO).unwrap_err();
        assert!(e.contains("Wayland"), "{e}");
        force_session(None);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn caps_lock_is_locked_tracks_toggle_across_press_and_release() {
        let locked = caps_lock_is_locked(false, true, false);
        assert!(locked);
        assert!(caps_lock_is_locked(locked, true, true), "repeat preserves lock state");
        assert!(caps_lock_is_locked(locked, false, false), "release preserves lock state");
        let unlocked = caps_lock_is_locked(true, true, false);
        assert!(!unlocked);
        assert!(!caps_lock_is_locked(unlocked, false, false), "unlock release stays unlocked");
    }
}
