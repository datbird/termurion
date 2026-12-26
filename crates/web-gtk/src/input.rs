use gdk::prelude::*;
use glib::translate::*;
use gtk::prelude::*;
use termurion_web_ipc::{InputWire, KeyKindWire, MouseButtonWire, MouseKindWire};
use webkit2gtk::WebView;

const MAX_TEXT_KEYS: usize = 4096;

fn event_time_ms() -> u32 {
    (glib::monotonic_time() / 1000) as u32
}

fn mods_to_gdk(mods: u8) -> gdk::ModifierType {
    let mut out = gdk::ModifierType::empty();
    if (mods & 1) != 0 {
        out |= gdk::ModifierType::MOD1_MASK;
    }
    if (mods & 2) != 0 {
        out |= gdk::ModifierType::CONTROL_MASK;
    }
    if (mods & 4) != 0 {
        out |= gdk::ModifierType::SUPER_MASK;
    }
    if (mods & 8) != 0 {
        out |= gdk::ModifierType::SHIFT_MASK;
    }
    out
}

fn pointer_device() -> Option<gdk::Device> {
    gdk::Display::default()
        .and_then(|d| d.default_seat())
        .and_then(|s| s.pointer())
}

fn keyboard_device() -> Option<gdk::Device> {
    gdk::Display::default()
        .and_then(|d| d.default_seat())
        .and_then(|s| s.keyboard())
}

fn lookup_hardware_keycode(keyval: u32) -> u16 {
    let Some(display) = gdk::Display::default() else {
        return 0;
    };
    let Some(keymap) = gdk::Keymap::for_display(&display) else {
        return 0;
    };
    let entries = keymap.entries_for_keyval(keyval);
    entries.first().map_or(0, |k| k.keycode() as u16)
}

fn send_button_event(
    webview: &WebView,
    win: &gdk::Window,
    dev: Option<&gdk::Device>,
    etype: gdk::EventType,
    x: f64,
    y: f64,
    btn: u32,
    mods: u8,
) {
    let mut ev = gdk::Event::new(etype);
    ev.set_device(dev);
    ev.set_source_device(dev);
    unsafe {
        let base: *mut gdk::ffi::GdkEvent = ev.to_glib_none_mut().0;
        let raw = base as *mut gdk::ffi::GdkEventButton;
        (*raw).window = win.to_glib_full();
        (*raw).send_event = 0;
        (*raw).time = event_time_ms();
        (*raw).x = x;
        (*raw).y = y;
        (*raw).x_root = x;
        (*raw).y_root = y;
        (*raw).button = btn;
        (*raw).state = mods_to_gdk(mods).bits();
    }
    webview.event(&ev);
}

fn send_key_event(
    webview: &WebView,
    win: &gdk::Window,
    dev: Option<&gdk::Device>,
    etype: gdk::EventType,
    keyval: u32,
    keycode: u16,
    mods: u8,
) {
    let mut ev = gdk::Event::new(etype);
    ev.set_device(dev);
    ev.set_source_device(dev);
    let hw = if keycode != 0 {
        keycode
    } else if keyval != 0 {
        lookup_hardware_keycode(keyval)
    } else {
        0
    };
    unsafe {
        let base: *mut gdk::ffi::GdkEvent = ev.to_glib_none_mut().0;
        let raw = base as *mut gdk::ffi::GdkEventKey;
        (*raw).window = win.to_glib_full();
        (*raw).send_event = 0;
        (*raw).time = event_time_ms();
        (*raw).state = mods_to_gdk(mods).bits();
        (*raw).keyval = keyval;
        (*raw).hardware_keycode = hw;
    }
    webview.event(&ev);
}

pub fn dispatch(webview: &WebView, ev: InputWire) {
    let Some(win) = webview.window() else {
        return;
    };
    match ev {
        InputWire::Mouse {
            kind,
            x,
            y,
            button,
            clicks,
            mods,
        } => {
            let dev = pointer_device();
            match kind {
                MouseKindWire::Moved => {
                    let mut gev = gdk::Event::new(gdk::EventType::MotionNotify);
                    gev.set_device(dev.as_ref());
                    gev.set_source_device(dev.as_ref());
                    unsafe {
                        let base: *mut gdk::ffi::GdkEvent = gev.to_glib_none_mut().0;
                        let raw = base as *mut gdk::ffi::GdkEventMotion;
                        (*raw).window = win.to_glib_full();
                        (*raw).send_event = 0;
                        (*raw).time = event_time_ms();
                        (*raw).x = x;
                        (*raw).y = y;
                        (*raw).x_root = x;
                        (*raw).y_root = y;
                        (*raw).state = mods_to_gdk(mods).bits();
                    }
                    webview.event(&gev);
                }
                MouseKindWire::Pressed => {
                    if button == MouseButtonWire::Left {
                        webview.grab_focus();
                    }
                    let btn = mouse_button_num(button);
                    send_button_event(
                        webview,
                        &win,
                        dev.as_ref(),
                        gdk::EventType::ButtonPress,
                        x,
                        y,
                        btn,
                        mods,
                    );
                    if clicks == 2 {
                        send_button_event(
                            webview,
                            &win,
                            dev.as_ref(),
                            gdk::EventType::DoubleButtonPress,
                            x,
                            y,
                            btn,
                            mods,
                        );
                    } else if clicks >= 3 {
                        send_button_event(
                            webview,
                            &win,
                            dev.as_ref(),
                            gdk::EventType::TripleButtonPress,
                            x,
                            y,
                            btn,
                            mods,
                        );
                    }
                }
                MouseKindWire::Released => {
                    let btn = mouse_button_num(button);
                    send_button_event(
                        webview,
                        &win,
                        dev.as_ref(),
                        gdk::EventType::ButtonRelease,
                        x,
                        y,
                        btn,
                        mods,
                    );
                }
            }
        }
        InputWire::Wheel { dx, dy, x, y, mods } => {
            let dev = pointer_device();
            let mut gev = gdk::Event::new(gdk::EventType::Scroll);
            gev.set_device(dev.as_ref());
            gev.set_source_device(dev.as_ref());
            unsafe {
                let base: *mut gdk::ffi::GdkEvent = gev.to_glib_none_mut().0;
                let raw = base as *mut gdk::ffi::GdkEventScroll;
                (*raw).window = win.to_glib_full();
                (*raw).send_event = 0;
                (*raw).time = event_time_ms();
                (*raw).x = x;
                (*raw).y = y;
                (*raw).x_root = x;
                (*raw).y_root = y;
                (*raw).direction = gdk::ScrollDirection::Smooth.into_glib();
                (*raw).delta_x = dx;
                (*raw).delta_y = dy;
                (*raw).state = mods_to_gdk(mods).bits();
            }
            webview.event(&gev);
        }
        InputWire::Key {
            kind,
            keyval,
            keycode,
            mods,
            ..
        } => {
            let dev = keyboard_device();
            let etype = match kind {
                KeyKindWire::Down | KeyKindWire::RawDown => gdk::EventType::KeyPress,
                KeyKindWire::Up => gdk::EventType::KeyRelease,
            };
            send_key_event(webview, &win, dev.as_ref(), etype, keyval, u16::try_from(keycode).unwrap_or(0), mods);
        }
        InputWire::Text { text } => {
            let dev = keyboard_device();
            // Each character is two synthetic events on the main loop.
            for ch in text.chars().take(MAX_TEXT_KEYS) {
                let keyval = match ch {
                    '\n' | '\r' => *gdk::keys::constants::Return,
                    '\t' => *gdk::keys::constants::Tab,
                    '\x08' => *gdk::keys::constants::BackSpace,
                    other => *gdk::keys::Key::from_unicode(other),
                };
                if keyval != 0 {
                    send_key_event(webview, &win, dev.as_ref(), gdk::EventType::KeyPress, keyval, 0, 0);
                    send_key_event(webview, &win, dev.as_ref(), gdk::EventType::KeyRelease, keyval, 0, 0);
                }
            }
        }
        InputWire::Focus { gained } => {
            if gained {
                webview.grab_focus();
            }
            let mut gev = gdk::Event::new(gdk::EventType::FocusChange);
            unsafe {
                let base: *mut gdk::ffi::GdkEvent = gev.to_glib_none_mut().0;
                let raw = base as *mut gdk::ffi::GdkEventFocus;
                (*raw).window = win.to_glib_full();
                (*raw).send_event = 0;
                (*raw).in_ = if gained { 1 } else { 0 };
            }
            webview.event(&gev);
        }
    }
}

fn mouse_button_num(button: MouseButtonWire) -> u32 {
    match button {
        MouseButtonWire::None => 0,
        MouseButtonWire::Left => 1,
        MouseButtonWire::Middle => 2,
        MouseButtonWire::Right => 3,
    }
}
