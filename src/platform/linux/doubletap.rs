//! Double-tap hotkeys on X11: XInput2 raw key events, seen whichever window has the keyboard.

use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use x11rb::connection::Connection;
use x11rb::protocol::xinput::{ConnectionExt as _, EventMask, XIEventMask};
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use crate::doubletap::Ev;
use crate::platform::unix::global_keys;

/// XIAllMasterDevices: one event per key, not one per physical device as well.
const ALL_MASTER_DEVICES: u16 = 1;

/// The running watcher: its DISPLAY, and whether its connection still works.
static WATCHER: Mutex<Option<(Option<OsString>, Arc<AtomicBool>)>> = Mutex::new(None);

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

fn connect() -> Result<(RustConnection, Keys), String> {
    let (conn, screen) = RustConnection::connect(None).map_err(text)?;
    let root = conn.setup().roots[screen].root;
    // 2.1 and later send raw events also while another app holds a grab.
    conn.xinput_xi_query_version(2, 2).map_err(text)?.reply().map_err(text)?;
    let mask = EventMask { deviceid: ALL_MASTER_DEVICES, mask: vec![XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_KEY_RELEASE] };
    conn.xinput_xi_select_events(root, &[mask]).map_err(text)?.check().map_err(text)?;
    let keys = Keys::read(&conn)?;
    Ok((conn, keys))
}

fn watch(conn: RustConnection, mut keys: Keys) {
    while let Ok(event) = conn.wait_for_event() {
        let (code, time, down) = match event {
            Event::XinputRawKeyPress(e) => (e.detail, e.time, true),
            Event::XinputRawKeyRelease(e) => (e.detail, e.time, false),
            Event::MappingNotify(_) => {
                if let Ok(k) = Keys::read(&conn) {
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

/// Starts the watcher, once per X server.
pub fn watch_taps() -> Result<(), String> {
    let display = std::env::var_os("DISPLAY");
    let mut running = WATCHER.lock().unwrap_or_else(|e| e.into_inner());
    if running.as_ref().is_some_and(|(d, alive)| *d == display && alive.load(Ordering::Acquire)) {
        return Ok(());
    }
    let (conn, keys) = connect()?;
    let alive = Arc::new(AtomicBool::new(true));
    let flag = alive.clone();
    std::thread::Builder::new()
        .name("double-tap".into())
        .spawn(move || {
            watch(conn, keys);
            flag.store(false, Ordering::Release);
        })
        .map_err(text)?;
    *running = Some((display, alive));
    Ok(())
}
