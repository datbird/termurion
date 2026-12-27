//! Translates winit and `webhost` keyboard, pointer, wheel, and focus input into
//! `termurion-web-gtk` IPC messages, enforcing `KeyGate` before forwarding keys to the page.

use termurion_web_ipc::{
    InputWire, KeyKindWire, MouseButtonWire, MouseEventWire, MouseKindWire,
};
use winit::event::MouseButton;
use winit::keyboard::{Key, NamedKey, PhysicalKey};

use super::WebView;
use crate::mouse::Mods;
use crate::platform::unix::keys::vk_of;
use crate::webhost::{Event, KeyEvent, KeyKind, MouseButton as WebMouseButton, MouseEvent, MouseKind};

/// `browser_keys` modifier bitmask expected by `KeyGate::takes` and `Event::Key`:
/// Shift 1, Ctrl 2, Alt 4, Win 8.
pub(crate) fn gate_mods(m: Mods) -> u8 {
    let mut bits = 0u8;
    if m.shift {
        bits |= crate::browser_keys::SHIFT;
    }
    if m.ctrl {
        bits |= crate::browser_keys::CTRL;
    }
    if m.alt {
        bits |= crate::browser_keys::ALT;
    }
    if m.cmd {
        bits |= crate::browser_keys::WIN;
    }
    bits
}

/// Wire / `webhost::KeyEvent` modifier bitmask expected by `crates/web-gtk/src/input.rs`:
/// Alt 1, Ctrl 2, Meta 4, Shift 8.
pub(crate) fn wire_mods(m: Mods) -> u8 {
    let mut bits = 0u8;
    if m.alt {
        bits |= 1;
    }
    if m.ctrl {
        bits |= 2;
    }
    if m.cmd {
        bits |= 4;
    }
    if m.shift {
        bits |= 8;
    }
    bits
}

fn char_to_keysym(ch: char) -> u32 {
    match ch {
        '\n' | '\r' => 0xFF0D,
        '\t' => 0xFF09,
        '\x08' => 0xFF08,
        '\x1b' => 0xFF1B,
        '\x7f' => 0xFFFF,
        c if (0x20..=0x7E).contains(&(c as u32)) => c as u32,
        c if (c as u32) >= 0xA0 => 0x0100_0000 | (c as u32),
        _ => 0,
    }
}

fn named_to_keysym(k: NamedKey) -> u32 {
    match k {
        NamedKey::Backspace => 0xFF08,
        NamedKey::Tab => 0xFF09,
        NamedKey::Enter => 0xFF0D,
        NamedKey::Pause => 0xFF13,
        NamedKey::ScrollLock => 0xFF14,
        NamedKey::Escape => 0xFF1B,
        NamedKey::Home => 0xFF50,
        NamedKey::ArrowLeft => 0xFF51,
        NamedKey::ArrowUp => 0xFF52,
        NamedKey::ArrowRight => 0xFF53,
        NamedKey::ArrowDown => 0xFF54,
        NamedKey::PageUp => 0xFF55,
        NamedKey::PageDown => 0xFF56,
        NamedKey::End => 0xFF57,
        NamedKey::PrintScreen => 0xFF61,
        NamedKey::Insert => 0xFF63,
        NamedKey::Delete => 0xFFFF,
        NamedKey::Space => 0x0020,
        NamedKey::F1 => 0xFFBE,
        NamedKey::F2 => 0xFFBF,
        NamedKey::F3 => 0xFFC0,
        NamedKey::F4 => 0xFFC1,
        NamedKey::F5 => 0xFFC2,
        NamedKey::F6 => 0xFFC3,
        NamedKey::F7 => 0xFFC4,
        NamedKey::F8 => 0xFFC5,
        NamedKey::F9 => 0xFFC6,
        NamedKey::F10 => 0xFFC7,
        NamedKey::F11 => 0xFFC8,
        NamedKey::F12 => 0xFFC9,
        NamedKey::Shift => 0xFFE1,
        NamedKey::CapsLock => 0xFFE5,
        NamedKey::Control => 0xFFE3,
        NamedKey::Alt => 0xFFE9,
        NamedKey::Super => 0xFFEB,
        _ => 0,
    }
}

fn logical_key_name(k: &Key) -> String {
    match k {
        Key::Named(n) => format!("{n:?}"),
        Key::Character(s) => s.to_string(),
        Key::Unidentified(_) => String::new(),
        Key::Dead(Some(c)) => c.to_string(),
        Key::Dead(None) => "Dead".to_string(),
    }
}

fn physical_code_name(p: PhysicalKey) -> String {
    match p {
        PhysicalKey::Code(c) => format!("{c:?}"),
        PhysicalKey::Unidentified(_) => String::new(),
    }
}

fn keyval_from_key_and_vk(logical: &Key, vk: u32) -> u32 {
    match logical {
        Key::Named(n) => named_to_keysym(*n),
        Key::Character(s) => s.chars().next().map_or(0, char_to_keysym),
        _ => match vk {
            0x08 => 0xFF08,
            0x09 => 0xFF09,
            0x0D => 0xFF0D,
            0x1B => 0xFF1B,
            0x20 => 0x0020,
            0x21 => 0xFF55,
            0x22 => 0xFF56,
            0x23 => 0xFF57,
            0x24 => 0xFF50,
            0x25 => 0xFF51,
            0x26 => 0xFF52,
            0x27 => 0xFF53,
            0x28 => 0xFF54,
            0x2D => 0xFF63,
            0x2E => 0xFFFF,
            0x70..=0x7B => 0xFFBE + (vk - 0x70),
            _ => 0,
        },
    }
}

fn fallback_vk(physical: PhysicalKey, logical: &Key) -> u32 {
    let v = u32::from(vk_of(physical));
    if v != 0 {
        return v;
    }
    match logical {
        Key::Named(NamedKey::Backspace) => 0x08,
        Key::Named(NamedKey::Tab) => 0x09,
        Key::Named(NamedKey::Enter) => 0x0D,
        Key::Named(NamedKey::Escape) => 0x1B,
        Key::Named(NamedKey::Space) => 0x20,
        Key::Named(NamedKey::PageUp) => 0x21,
        Key::Named(NamedKey::PageDown) => 0x22,
        Key::Named(NamedKey::End) => 0x23,
        Key::Named(NamedKey::Home) => 0x24,
        Key::Named(NamedKey::ArrowLeft) => 0x25,
        Key::Named(NamedKey::ArrowUp) => 0x26,
        Key::Named(NamedKey::ArrowRight) => 0x27,
        Key::Named(NamedKey::ArrowDown) => 0x28,
        Key::Named(NamedKey::Insert) => 0x2D,
        Key::Named(NamedKey::Delete) => 0x2E,
        Key::Named(NamedKey::F1) => 0x70,
        Key::Named(NamedKey::F2) => 0x71,
        Key::Named(NamedKey::F3) => 0x72,
        Key::Named(NamedKey::F4) => 0x73,
        Key::Named(NamedKey::F5) => 0x74,
        Key::Named(NamedKey::F6) => 0x75,
        Key::Named(NamedKey::F7) => 0x76,
        Key::Named(NamedKey::F8) => 0x77,
        Key::Named(NamedKey::F9) => 0x78,
        Key::Named(NamedKey::F10) => 0x79,
        Key::Named(NamedKey::F11) => 0x7A,
        Key::Named(NamedKey::F12) => 0x7B,
        Key::Character(s) => match s.chars().next() {
            Some(c) if c.is_ascii_alphabetic() => u32::from(c.to_ascii_uppercase() as u8),
            Some(c) if c.is_ascii_digit() => u32::from(c as u8),
            _ => 0,
        },
        _ => 0,
    }
}

/// Checks `KeyGate` first on key press; posts `Event::Key` and forwards to `termurion-web-gtk`
/// only when not taken. Returns `true` if Termurion took the key.
pub(crate) fn forward_key(
    view: &WebView,
    physical: PhysicalKey,
    logical: Key,
    text: Option<&str>,
    pressed: bool,
    mods: Mods,
) -> bool {
    let vk = fallback_vk(physical, &logical);
    let gmods = gate_mods(mods);
    if pressed && vk != 0 {
        let taken = view.asks_gate(vk, gmods);
        view.post_local_event(Event::Key { view: view.id(), vk, mods: gmods, taken, text: crate::browser_keys::event_text(text), bare: None });
        if taken {
            view.note_taken_vk(vk, true);
            return true;
        }
        view.note_taken_vk(vk, false);
    } else if !pressed && vk != 0 && view.note_taken_vk(vk, false) {
        return true;
    }

    let keyval = keyval_from_key_and_vk(&logical, vk);
    let kind = if pressed { KeyKindWire::Down } else { KeyKindWire::Up };
    let wire = InputWire::Key {
        kind,
        keyval,
        keycode: 0,
        key: logical_key_name(&logical),
        code: physical_code_name(physical),
        vk,
        text: text.map(str::to_string),
        mods: wire_mods(mods),
    };
    view.send_input(wire);
    false
}

pub(crate) fn forward_text(view: &WebView, text: &str) {
    if !text.is_empty() {
        view.send_input(InputWire::Text { text: text.to_string() });
    }
}

pub(crate) fn forward_focus(view: &WebView, gained: bool) {
    if !gained {
        view.clear_taken_vks();
    }
    view.send_input(InputWire::Focus { gained });
}

fn winit_button_to_wire(b: MouseButton) -> Option<MouseButtonWire> {
    match b {
        MouseButton::Left => Some(MouseButtonWire::Left),
        MouseButton::Middle => Some(MouseButtonWire::Middle),
        MouseButton::Right => Some(MouseButtonWire::Right),
        _ => None,
    }
}

pub(crate) fn forward_mouse_button(
    view: &WebView,
    button: MouseButton,
    pressed: bool,
    x_css: f64,
    y_css: f64,
    clicks: u32,
    mods: Mods,
) {
    let Some(btn) = winit_button_to_wire(button) else { return };
    let kind = if pressed { MouseKindWire::Pressed } else { MouseKindWire::Released };
    view.send_input(InputWire::Mouse {
        kind,
        x: x_css,
        y: y_css,
        button: btn,
        clicks,
        mods: wire_mods(mods),
    });
}

pub(crate) fn forward_mouse_move(view: &WebView, x_css: f64, y_css: f64, mods: Mods) {
    view.send_input(InputWire::Mouse {
        kind: MouseKindWire::Moved,
        x: x_css,
        y: y_css,
        button: MouseButtonWire::None,
        clicks: 0,
        mods: wire_mods(mods),
    });
}

pub(crate) fn forward_wheel(view: &WebView, dx: f64, dy: f64, x_css: f64, y_css: f64, mods: Mods) {
    view.send_input(InputWire::Wheel { dx, dy, x: x_css, y: y_css, mods: wire_mods(mods) });
}

/// A key Termurion passes on to the page (the tab switcher's), as the helper's typed-key input.
/// `e.mods` is the `browser_keys` mask; the wire's is Alt 1, Ctrl 2, Meta 4, Shift 8.
pub(crate) fn key_event_to_input(e: &KeyEvent) -> InputWire {
    use crate::browser_keys::{ALT, CTRL, SHIFT, WIN};
    let mut chars = e.key.chars();
    let keyval = match (chars.next(), chars.next()) {
        (Some(c), None) => char_to_keysym(c),
        _ => keyval_from_key_and_vk(&Key::Unidentified(winit::keyboard::NativeKey::Unidentified), e.vk),
    };
    let bit = |m: u8, w: u8| if e.mods & m != 0 { w } else { 0 };
    InputWire::Key {
        kind: match e.kind {
            KeyKind::Down => KeyKindWire::Down,
            KeyKind::RawDown => KeyKindWire::RawDown,
            KeyKind::Up => KeyKindWire::Up,
        },
        keyval,
        keycode: 0,
        key: e.key.clone(),
        code: e.code.clone(),
        vk: e.vk,
        text: e.text.clone(),
        mods: bit(ALT, 1) | bit(CTRL, 2) | bit(WIN, 4) | bit(SHIFT, 8),
    }
}

pub(crate) fn mouse_event_to_wire(e: &MouseEvent) -> MouseEventWire {
    let kind = match e.kind {
        MouseKind::Pressed => MouseKindWire::Pressed,
        MouseKind::Released => MouseKindWire::Released,
        MouseKind::Moved => MouseKindWire::Moved,
    };
    let button = match e.button {
        WebMouseButton::None => MouseButtonWire::None,
        WebMouseButton::Left => MouseButtonWire::Left,
        WebMouseButton::Middle => MouseButtonWire::Middle,
        WebMouseButton::Right => MouseButtonWire::Right,
    };
    MouseEventWire {
        kind,
        x: e.x,
        y: e.y,
        button,
        clicks: e.clicks,
        mods: e.mods,
    }
}
