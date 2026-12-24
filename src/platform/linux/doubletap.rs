//! Double-tap hotkeys on X11: XInput2 raw key events, seen whichever window has the keyboard.

use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use x11rb::connection::Connection;
use x11rb::protocol::xinput::{ConnectionExt as _, EventMask, XIEventMask};
use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask as XEventMask, WindowClass};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use crate::doubletap::Ev;
use crate::platform::unix::global_keys;

/// XIAllMasterDevices: one event per key, not one per physical device as well.
const ALL_MASTER_DEVICES: u16 = 1;

/// The running watcher.
struct Watcher {
    display: Option<OsString>,
    conn: Arc<RustConnection>,
    /// The connection still works and nobody told it to stop.
    alive: Arc<AtomicBool>,
    /// Its own window: a message to it ends the wait for events.
    window: u32,
}

static WATCHER: Mutex<Option<Watcher>> = Mutex::new(None);

/// The first keysym of every keycode, so a remapped key (Caps Lock as Control) counts as what it types.
struct Keys {
    min: u8,
    syms: Vec<u32>,
}

impl Keys {
    fn read(conn: &RustConnection) -> Result<Keys, String> {
        let s = conn.setup();
        let (min, max) = (s.min_keycode, s.max_keycode);
        let m = conn.get_keyboard_mapping(min, max - min + 1).map_err(text)?.reply().map_err(text)?;
        let syms = m.keysyms.chunks(m.keysyms_per_keycode.max(1) as usize).map(|c| c[0]).collect();
        Ok(Keys { min, syms })
    }

    /// The Windows virtual key the double-tap machine knows, 0 for any other key.
    fn vk(&self, code: u32) -> u32 {
        let sym = (code as usize).checked_sub(self.min as usize).and_then(|i| self.syms.get(i)).copied().unwrap_or(0);
        match sym {
            0xFFE3 => 0xA2,
            0xFFE4 => 0xA3,
            0xFFE1 => 0xA0,
            0xFFE2 => 0xA1,
            0xFFE9 | 0xFFE7 => 0xA4,
            0xFFEA | 0xFFE8 => 0xA5,
            0xFFEB => 0x5B,
            0xFFEC => 0x5C,
            _ => 0,
        }
    }
}

fn text(e: impl std::fmt::Display) -> String {
    format!("Double-tap hotkeys cannot watch the keyboard: {e}")
}

const NO_XINPUT2: &str = "Double-tap hotkeys cannot watch the keyboard: this X server has no XInput2";

fn connect() -> Result<(RustConnection, Keys, u32), String> {
    let (conn, screen) = RustConnection::connect(None).map_err(text)?;
    let root = conn.setup().roots[screen].root;
    // 2.1 and later send raw events also while another app holds a grab.
    let version = conn.xinput_xi_query_version(2, 2).ok().and_then(|c| c.reply().ok());
    if version.is_none_or(|v| v.major_version < 2) {
        return Err(NO_XINPUT2.to_string());
    }
    let mask = EventMask { deviceid: ALL_MASTER_DEVICES, mask: vec![XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_KEY_RELEASE] };
    conn.xinput_xi_select_events(root, &[mask]).map_err(text)?.check().map_err(text)?;
    let window = conn.generate_id().map_err(text)?;
    conn.create_window(0, window, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new()).map_err(text)?.check().map_err(text)?;
    let keys = Keys::read(&conn)?;
    Ok((conn, keys, window))
}

fn watch(conn: &RustConnection, mut keys: Keys, alive: &AtomicBool) {
    while let Ok(event) = conn.wait_for_event() {
        if !alive.load(Ordering::Acquire) {
            break;
        }
        let (code, time, down) = match event {
            Event::XinputRawKeyPress(e) => (e.detail, e.time, true),
            Event::XinputRawKeyRelease(e) => (e.detail, e.time, false),
            Event::MappingNotify(_) => {
                if let Ok(k) = Keys::read(conn) {
                    keys = k;
                }
                continue;
            }
            _ => continue,
        };
        let time = Duration::from_millis(u64::from(time));
        match keys.vk(code) {
            0 if down => global_keys::tap_other_key(time),
            0 => {}
            vk => global_keys::tap_event(Ev { vk, down, time, scan: 0 }),
        }
    }
}

/// Tells the thread to end; it drops the connection, and the server stops sending it keys.
fn stop(w: Watcher) {
    w.alive.store(false, Ordering::Release);
    let wake = ClientMessageEvent::new(32, w.window, AtomEnum::WM_NAME, [0u32; 5]);
    // An empty mask sends it to the window's maker: this connection.
    let _ = w.conn.send_event(false, w.window, XEventMask::NO_EVENT, wake);
    let _ = w.conn.flush();
}

/// No double tap is wanted: the keyboard is no longer watched.
pub fn stop_taps() {
    if let Some(w) = WATCHER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        stop(w);
    }
}

#[cfg(test)]
pub fn watching() -> Option<std::sync::Weak<RustConnection>> {
    WATCHER.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|w| Arc::downgrade(&w.conn))
}

/// Nothing stands between this watcher and the keys once it runs.
pub fn tap_note() -> Option<&'static str> {
    None
}

/// Starts the watcher, once per X server.
pub fn watch_taps() -> Result<(), String> {
    let display = std::env::var_os("DISPLAY");
    let mut running = WATCHER.lock().unwrap_or_else(|e| e.into_inner());
    if running.as_ref().is_some_and(|w| w.display == display && w.alive.load(Ordering::Acquire)) {
        return Ok(());
    }
    // Another server's, or a dead one: it goes first.
    if let Some(old) = running.take() {
        stop(old);
    }
    let (conn, keys, window) = connect()?;
    let conn = Arc::new(conn);
    let alive = Arc::new(AtomicBool::new(true));
    let (theirs, flag) = (conn.clone(), alive.clone());
    std::thread::Builder::new()
        .name("double-tap".into())
        .spawn(move || {
            watch(&theirs, keys, &flag);
            flag.store(false, Ordering::Release);
        })
        .map_err(text)?;
    *running = Some(Watcher { display, conn, alive, window });
    Ok(())
}
