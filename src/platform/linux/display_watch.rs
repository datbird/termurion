//! Hearing monitors come and go on X11: RandR's screen change events on the root window, read by
//! one thread that sleeps in `wait_for_event` (no polling). Wayland has no such thing for a client
//! that may not place windows, and a server without RandR cannot say: both answer false.

use std::sync::OnceLock;

use x11rb::connection::Connection;
use x11rb::protocol::randr::{ConnectionExt as _, NotifyMask};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use crate::lock_location::Session;

/// Whether an event is a monitor change.
pub fn is_change(ev: &Event) -> bool {
    matches!(ev, Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_))
}

fn start() -> Result<(), String> {
    if super::window_place::session() == Session::Wayland {
        return Err("Wayland sends no monitor change events to a client".into());
    }
    let (conn, screen) = RustConnection::connect(None).map_err(|e| e.to_string())?;
    let root = conn.setup().roots[screen].root;
    conn.randr_query_version(1, 2).map_err(|e| e.to_string())?.reply().map_err(|e| format!("no RandR: {e}"))?;
    conn.randr_select_input(root, NotifyMask::SCREEN_CHANGE | NotifyMask::OUTPUT_CHANGE).map_err(|e| e.to_string())?;
    conn.flush().map_err(|e| e.to_string())?;
    std::thread::Builder::new()
        .name("randr-watch".into())
        .spawn(move || {
            while let Ok(ev) = conn.wait_for_event() {
                if is_change(&ev) {
                    crate::platform::unix::display::changed();
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Starts listening, once; false (logged) when X cannot deliver the events.
pub fn watch() -> bool {
    static STATE: OnceLock<bool> = OnceLock::new();
    *STATE.get_or_init(|| match start() {
        Ok(()) => true,
        Err(e) => {
            eprintln!("monitor changes cannot be heard: {e}");
            false
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use x11rb::protocol::randr::ScreenChangeNotifyEvent;

    /// A RandR screen change is a monitor change; any other event is not.
    #[test]
    fn a_screen_change_event_is_a_monitor_change() {
        let ev = ScreenChangeNotifyEvent {
            response_type: 0,
            rotation: x11rb::protocol::randr::Rotation::ROTATE0,
            sequence: 0,
            timestamp: 0,
            config_timestamp: 0,
            root: 0,
            request_window: 0,
            size_id: 0,
            subpixel_order: x11rb::protocol::render::SubPixel::UNKNOWN,
            width: 0,
            height: 0,
            mwidth: 0,
            mheight: 0,
        };
        assert!(is_change(&Event::RandrScreenChangeNotify(ev)));
        assert!(!is_change(&Event::Unknown(vec![0; 32])));
    }

    /// The event reaches the callback the app registered (the path Windows' subclass uses).
    #[test]
    fn a_change_runs_the_registered_callback() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static HEARD: AtomicUsize = AtomicUsize::new(0);
        crate::platform::unix::display::on_change(Box::new(|| {
            HEARD.fetch_add(1, Ordering::SeqCst);
        }));
        crate::platform::unix::display::changed();
        assert!(HEARD.load(Ordering::SeqCst) >= 1);
    }
}
