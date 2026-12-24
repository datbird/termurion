//! Desktop notifications and the resident tray icon. Windows uses a notification area balloon;
//! macOS uses UserNotifications from the app bundle; Linux uses the session bus (org.freedesktop.Notifications).

#[cfg(target_os = "macos")]
use super::macos::notify as imp;
#[cfg(target_os = "linux")]
use super::linux::notify as imp;
#[cfg(windows)]
use super::windows::notify as imp;

/// A click on a notification: which show it was (`shown_count()` right after that show), and the
/// window system's activation token when the notification server sent one (Wayland), which lets
/// the window come front.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Click {
    pub shown: u64,
    pub activation: Option<String>,
}

pub use imp::{clear_if_shown, clear_on_exit, clear_shown, icon_state, on_click, on_icon_lost, on_taskbar_created, on_tray, on_tray_pick, remove, set_resident, show_with, shown_count, take_tray_token, window_handle};

/// Whether an older notification stays up after a newer one is shown (macOS and Linux keep a
/// list; Windows' balloon holds one).
pub const KEEPS_OLDER: bool = !cfg!(windows);

/// Calls `close` for each of `ats` on another thread and waits at most `budget` in all, stopping
/// at the first failed call: a quit never waits on a service that does not answer.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn bounded_pass(ats: Vec<u64>, budget: std::time::Duration, mut close: impl FnMut(u64) -> bool + Send + 'static) {
    if ats.is_empty() {
        return;
    }
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let spawned = std::thread::Builder::new().name("notify-quit".into()).spawn(move || {
        let deadline = std::time::Instant::now() + budget;
        for at in ats {
            if std::time::Instant::now() >= deadline || !close(at) {
                break;
            }
        }
        drop(done);
    });
    if spawned.is_ok() {
        let _ = wait.recv_timeout(budget);
    }
}

/// Whether the tray menu opens at the icon itself (the macOS menu bar status item) rather than on
/// a window of Termurion's.
pub const MENU_AT_ICON: bool = imp::MENU_AT_ICON;

/// Whether the panel draws the tray menu from an exported copy (Linux's dbusmenu), so it is
/// asked for only while the icon is up.
pub const MENU_EXPORTED: bool = cfg!(target_os = "linux");

/// How an Err from `show_with` begins when it tells an earlier show's failure (Linux learns of a
/// failure only after the call): the show asked for was queued all the same.
pub const EARLIER_NOT_SHOWN: &str = "The last notification was not shown.";

/// Whether the show `show_with` answered `r` for went out: Ok, or an Err about an earlier show.
pub fn went_out(r: &Result<(), String>) -> bool {
    r.as_ref().map_or_else(|e| e.starts_with(EARLIER_NOT_SHOWN), |_| true)
}

/// Whether the balloon shown when `shown_count()` was `at` is still the one on screen, now that
/// it is `now`: nothing was shown since (whoever showed it).
pub fn still_shown(at: u64, now: u64) -> bool {
    at == now
}

/// Whether the system now lets Termurion show notifications (macOS asks UserNotifications and
/// may wait up to a second, so call it on an event, never per frame). The other systems have no
/// per-app permission to read: false there, and the next notification that shows clears the bar.
pub fn permission_granted() -> bool {
    #[cfg(target_os = "macos")]
    return imp::permission_granted();
    #[cfg(not(target_os = "macos"))]
    false
}

/// Shows or hides the Dock icon (macOS only; the other systems have nothing to change).
pub fn set_dock_icon(on: bool) {
    #[cfg(target_os = "macos")]
    super::macos::status_item::set_dock(on);
    #[cfg(not(target_os = "macos"))]
    let _ = on;
}

/// Tells the backend whether Termurion is the active app (macOS shows banners only then).
pub fn set_active(on: bool) {
    #[cfg(target_os = "macos")]
    imp::set_active(on);
    #[cfg(not(target_os = "macos"))]
    let _ = on;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// m6: an Err that names the earlier show still means this one went out (Linux queues it and
    /// tells the last failure); any other Err means this show failed.
    #[test]
    fn a_show_that_tells_an_earlier_failure_went_out() {
        assert!(went_out(&Ok(())));
        assert!(went_out(&Err(format!("{EARLIER_NOT_SHOWN} The service is gone."))));
        assert!(!went_out(&Err("Windows did not show the notification".into())));
    }

    /// I3: clearing banners at quit ends within its budget however slow the service is, and stops
    /// at the first failed call.
    #[test]
    fn clearing_banners_never_holds_the_quit() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};
        let started = Instant::now();
        bounded_pass(vec![1; 256], Duration::from_millis(100), |_| {
            std::thread::sleep(Duration::from_secs(5));
            true
        });
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        bounded_pass(vec![1, 2, 3], Duration::from_secs(5), move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            false
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// The resident icon is the notification area icon on Windows and the menu bar status item on
    /// macOS, under the one rule (`resident::icon_wanted`): resident with no window, or 13g's
    /// StatusBarIcon in UI element mode. On Linux it is a StatusNotifierItem.
    #[test]
    fn the_resident_icon_shows_under_the_same_rule_on_each_os() {
        use crate::resident::icon_wanted;
        assert!(icon_wanted(false, true), "resident with no window");
        assert!(icon_wanted(true, false), "13g's StatusBarIcon");
        assert!(!icon_wanted(false, false), "a window is open and no StatusBarIcon");
        assert_eq!(MENU_AT_ICON, !cfg!(windows), "the menu opens at the icon on macOS and Linux (the panel draws Linux's)");
        let linux = include_str!("linux/notify.rs");
        let set = linux.split("pub fn set_resident").nth(1).and_then(|r| r.split("\n}").next()).expect("set_resident");
        assert!(set.contains("tray::set(on)"), "Linux puts the StatusNotifierItem up and takes it down");
        let mac = include_str!("macos/notify.rs");
        let set = mac.split("pub fn set_resident").nth(1).and_then(|r| r.split("\n}").next()).expect("set_resident");
        assert!(set.contains("status_item::set(on)"), "macOS puts the item up and takes it down");
        let rm = mac.split("pub fn remove").nth(1).and_then(|r| r.split("\n}").next()).expect("remove");
        assert!(rm.contains("status_item::set(false)"), "the quit takes it down");
    }

    /// Off the main thread the item is refused, not a crash (AppKit is main thread only).
    #[test]
    #[cfg_attr(not(target_os = "macos"), ignore = "only macOS has a status item to refuse")]
    fn the_status_item_refuses_off_the_main_thread() {
        let r = std::thread::spawn(|| set_resident(true)).join().expect("no panic");
        assert!(r.is_err());
    }
}
