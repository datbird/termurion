//! Linux virtual desktops: EWMH via `x11rb` on X11, and explicit refusal on Wayland.

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt, EventMask, MapState, PropMode};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::desktops::{from_x11_index, to_x11_index, DesktopId, WAYLAND_UNAVAILABLE};
use crate::platform::unix::global_keys::{session_kind, SessionKind};

/// EWMH sentinel in `_NET_WM_DESKTOP` meaning the window is on all desktops ("sticky").
pub const ALL_DESKTOPS: u32 = 0xFFFF_FFFF;

/// Reasonable upper bound on `_NET_NUMBER_OF_DESKTOPS` to guard against corrupt properties.
const MAX_DESKTOPS: u32 = 64;

pub struct X11 {
    conn: RustConnection,
    root: u32,
    num_desktops: u32,
    current_desktop: u32,
    wm_desktop: u32,
    desktop_names: u32,
}

pub enum Manager {
    X11(X11),
    Wayland,
}

fn is_wayland_session() -> bool {
    match session_kind() {
        SessionKind::Wayland => true,
        SessionKind::X11 => false,
        // winit takes Wayland when WAYLAND_DISPLAY is set unless X11 is explicitly forced.
        SessionKind::None => {
            std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
                && std::env::var("WINIT_UNIX_BACKEND").map_or(true, |v| v != "x11")
        }
    }
}

fn xid_from_handle(handle: isize) -> Option<u32> {
    u32::try_from(handle).ok().filter(|&w| w != 0)
}

/// Parses EWMH `_NET_DESKTOP_NAMES` (UTF-8 strings separated by NUL bytes, usually NUL-terminated).
pub fn parse_desktop_names(bytes: &[u8]) -> Vec<String> {
    let trimmed = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    if trimmed.is_empty() {
        return Vec::new();
    }
    trimmed
        .split(|&b| b == 0)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

pub(crate) fn decode_wm_desktop_with(
    raw: u32,
    current: impl FnOnce() -> Option<DesktopId>,
) -> Option<DesktopId> {
    if raw == ALL_DESKTOPS {
        current()
    } else {
        Some(from_x11_index(raw))
    }
}

pub(crate) fn decode_wm_desktop(raw: u32, current: Option<DesktopId>) -> Option<DesktopId> {
    decode_wm_desktop_with(raw, || current)
}

pub(crate) fn is_on_current_desktop_with(
    raw: Option<u32>,
    current: impl FnOnce() -> Option<DesktopId>,
) -> Option<bool> {
    let val = raw?;
    if val == ALL_DESKTOPS {
        return Some(true);
    }
    let cur = current()?;
    Some(from_x11_index(val) == cur)
}

pub(crate) fn is_on_current_desktop(raw: Option<u32>, current: Option<DesktopId>) -> Option<bool> {
    is_on_current_desktop_with(raw, || current)
}

impl X11 {
    fn connect() -> Option<Self> {
        Self::connect_display(None)
    }

    fn connect_display(display: Option<&str>) -> Option<Self> {
        let (conn, screen_num) = RustConnection::connect(display).ok()?;
        let root = conn.setup().roots.get(screen_num)?.root;
        let atom = |name: &[u8]| -> Option<u32> {
            conn.intern_atom(false, name).ok()?.reply().ok().map(|r| r.atom)
        };
        Some(Self {
            num_desktops: atom(b"_NET_NUMBER_OF_DESKTOPS")?,
            current_desktop: atom(b"_NET_CURRENT_DESKTOP")?,
            wm_desktop: atom(b"_NET_WM_DESKTOP")?,
            desktop_names: atom(b"_NET_DESKTOP_NAMES")?,
            conn,
            root,
        })
    }

    fn read_cardinal(&self, window: u32, atom: u32) -> Option<u32> {
        let reply = self
            .conn
            .get_property(false, window, atom, AtomEnum::CARDINAL, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        reply.value32().and_then(|mut it| it.next())
    }

    fn set_wm_desktop(&self, xid: u32, target: u32) -> Result<(), String> {
        let attrs = self
            .conn
            .get_window_attributes(xid)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        if attrs.map_state == MapState::VIEWABLE {
            // Source indication 1 = normal application request per EWMH.
            let ev = ClientMessageEvent::new(32, xid, self.wm_desktop, [target, 1, 0, 0, 0]);
            self.conn
                .send_event(false, self.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev)
                .map_err(|e| e.to_string())?
                .check()
                .map_err(|e| e.to_string())?;
        } else {
            // Unmapped windows carry the initial desktop in the property until mapped.
            self.conn
                .change_property32(PropMode::REPLACE, xid, self.wm_desktop, AtomEnum::CARDINAL, &[target])
                .map_err(|e| e.to_string())?
                .check()
                .map_err(|e| e.to_string())?;
        }
        self.conn.flush().map_err(|e| e.to_string())?;
        Ok(())
    }
}

impl Manager {
    pub fn new() -> Option<Manager> {
        if is_wayland_session() {
            return Some(Manager::Wayland);
        }
        X11::connect().map(Manager::X11)
    }

    pub fn window_desktop(&self, handle: isize) -> Option<DesktopId> {
        match self {
            Manager::Wayland => None,
            Manager::X11(x) => {
                let xid = xid_from_handle(handle)?;
                let raw = x.read_cardinal(xid, x.wm_desktop)?;
                decode_wm_desktop_with(raw, || self.current())
            }
        }
    }

    pub fn on_current(&self, handle: isize) -> Option<bool> {
        match self {
            Manager::Wayland => None,
            Manager::X11(x) => {
                let xid = xid_from_handle(handle)?;
                let raw = x.read_cardinal(xid, x.wm_desktop);
                is_on_current_desktop_with(raw, || self.current())
            }
        }
    }

    pub fn is_pinned_all_spaces(&self, handle: isize) -> bool {
        match self {
            Manager::Wayland => false,
            Manager::X11(x) => {
                xid_from_handle(handle).and_then(|xid| x.read_cardinal(xid, x.wm_desktop)) == Some(ALL_DESKTOPS)
            }
        }
    }

    pub fn move_window(&self, handle: isize, id: DesktopId) -> Result<(), String> {
        match self {
            Manager::Wayland => Err(WAYLAND_UNAVAILABLE.to_string()),
            Manager::X11(x) => {
                let xid = xid_from_handle(handle).ok_or_else(|| "Invalid X11 window handle".to_string())?;
                let idx = to_x11_index(id).ok_or_else(|| "Invalid X11 desktop id".to_string())?;
                x.set_wm_desktop(xid, idx)
            }
        }
    }

    pub fn pin_all_spaces(&self, handle: isize, pinned: bool) -> Result<(), String> {
        match self {
            Manager::Wayland => Err(WAYLAND_UNAVAILABLE.to_string()),
            Manager::X11(x) => {
                let xid = xid_from_handle(handle).ok_or_else(|| "Invalid X11 window handle".to_string())?;
                let target = if pinned {
                    ALL_DESKTOPS
                } else {
                    x.read_cardinal(x.root, x.current_desktop)
                        .ok_or_else(|| "Could not read current X11 desktop".to_string())?
                };
                x.set_wm_desktop(xid, target)
            }
        }
    }

    pub fn list(&self) -> Vec<DesktopId> {
        match self {
            Manager::Wayland => Vec::new(),
            Manager::X11(x) => {
                let Some(count) = x.read_cardinal(x.root, x.num_desktops) else {
                    return Vec::new();
                };
                (0..count.min(MAX_DESKTOPS)).map(from_x11_index).collect()
            }
        }
    }

    pub fn current(&self) -> Option<DesktopId> {
        match self {
            Manager::Wayland => None,
            Manager::X11(x) => x.read_cardinal(x.root, x.current_desktop).map(from_x11_index),
        }
    }

    pub fn desktop_names(&self) -> Vec<String> {
        match self {
            Manager::Wayland => Vec::new(),
            Manager::X11(x) => {
                let Ok(cookie) = x.conn.get_property(false, x.root, x.desktop_names, AtomEnum::ANY, 0, 4096) else {
                    return Vec::new();
                };
                let Ok(reply) = cookie.reply() else {
                    return Vec::new();
                };
                if reply.format != 8 {
                    return Vec::new();
                }
                parse_desktop_names(&reply.value)
            }
        }
    }

    pub fn supports_per_space_restore(&self) -> bool {
        matches!(self, Manager::X11(_))
    }

    pub fn uses_native_all_spaces(&self) -> bool {
        matches!(self, Manager::X11(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticky_and_indexed_wm_desktop_decode() {
        let cur = Some(from_x11_index(2));
        assert_eq!(decode_wm_desktop(ALL_DESKTOPS, cur), cur);
        assert_eq!(decode_wm_desktop(ALL_DESKTOPS, None), None);
        assert_eq!(decode_wm_desktop(0, cur), Some(from_x11_index(0)));
        assert_eq!(decode_wm_desktop(4, cur), Some(from_x11_index(4)));

        assert_eq!(is_on_current_desktop(Some(ALL_DESKTOPS), cur), Some(true));
        assert_eq!(is_on_current_desktop(Some(ALL_DESKTOPS), None), Some(true));
        assert_eq!(is_on_current_desktop(Some(2), cur), Some(true));
        assert_eq!(is_on_current_desktop(Some(1), cur), Some(false));
        assert_eq!(is_on_current_desktop(Some(1), None), None);
        assert_eq!(is_on_current_desktop(None, cur), None);
    }

    #[test]
    fn decode_wm_desktop_with_skips_current_when_not_all_desktops() {
        let mut queried = false;
        let out = decode_wm_desktop_with(2, || {
            queried = true;
            Some(from_x11_index(9))
        });
        assert!(!queried, "must not query current desktop when raw != ALL_DESKTOPS");
        assert_eq!(out, Some(from_x11_index(2)));

        let mut queried_all = false;
        let out_all = decode_wm_desktop_with(ALL_DESKTOPS, || {
            queried_all = true;
            Some(from_x11_index(5))
        });
        assert!(queried_all);
        assert_eq!(out_all, Some(from_x11_index(5)));
    }

    #[test]
    fn desktop_names_parse_nul_separated_utf8() {
        assert!(parse_desktop_names(b"").is_empty());
        assert!(parse_desktop_names(b"\0").is_empty());
        assert_eq!(
            parse_desktop_names(b"Main\0Code\0Web\0"),
            vec!["Main", "Code", "Web"]
        );
        assert_eq!(
            parse_desktop_names(b"One\0Two"),
            vec!["One", "Two"]
        );
        assert_eq!(
            parse_desktop_names(b"Alpha\0\0Gamma\0"),
            vec!["Alpha", "", "Gamma"]
        );
        let non_utf8 = parse_desktop_names(b"Valid\0\xFF\xFE\0");
        assert_eq!(non_utf8.len(), 2);
        assert_eq!(non_utf8[0], "Valid");
        assert!(non_utf8[1].contains('\u{FFFD}'));
    }

    #[test]
    fn wayland_manager_refuses_explicitly() {
        let m = Manager::Wayland;
        assert!(!m.supports_per_space_restore());
        assert!(!m.uses_native_all_spaces());
        assert!(m.list().is_empty());
        assert!(m.desktop_names().is_empty());
        assert_eq!(m.current(), None);
        assert_eq!(m.window_desktop(1), None);
        assert_eq!(m.on_current(1), None);
        assert_eq!(m.move_window(1, from_x11_index(0)).unwrap_err(), WAYLAND_UNAVAILABLE);
        assert_eq!(m.pin_all_spaces(1, true).unwrap_err(), WAYLAND_UNAVAILABLE);
        assert_eq!(m.pin_all_spaces(1, false).unwrap_err(), WAYLAND_UNAVAILABLE);
    }

    #[test]
    fn wayland_session_detection_returns_wayland_manager() {
        crate::platform::unix::global_keys::force_session(Some(SessionKind::Wayland));
        let m = Manager::new().expect("Wayland session yields Wayland Manager");
        crate::platform::unix::global_keys::force_session(None);
        assert!(!m.supports_per_space_restore());
        assert_eq!(m.move_window(1, from_x11_index(0)).unwrap_err(), WAYLAND_UNAVAILABLE);
    }

    struct PrivateX {
        display: String,
        xvfb: std::process::Child,
        openbox: std::process::Child,
        _cfg_dir: crate::test_tmp::TempDir,
    }

    impl Drop for PrivateX {
        fn drop(&mut self) {
            let _ = self.openbox.kill();
            let _ = self.openbox.wait();
            let _ = self.xvfb.kill();
            let _ = self.xvfb.wait();
        }
    }

    fn start_private_x() -> Option<PrivateX> {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        for n in 190..215 {
            let (sock, lock) = (format!("/tmp/.X11-unix/X{n}"), format!("/tmp/.X{n}-lock"));
            let in_use = std::fs::read_to_string(&lock)
                .ok()
                .and_then(|t| t.trim().parse::<u32>().ok())
                .is_some_and(|pid| std::path::Path::new(&format!("/proc/{pid}")).exists());
            if in_use {
                continue;
            }
            let _ = std::fs::remove_file(&sock);
            let mut xvfb_cmd = Command::new("Xvfb");
            xvfb_cmd
                .args([&format!(":{n}"), "-screen", "0", "800x600x24", "-nolisten", "tcp"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            unsafe {
                xvfb_cmd.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    Ok(())
                });
            }
            let Ok(mut xvfb) = xvfb_cmd.spawn() else { return None };
            let up = Instant::now();
            while !std::path::Path::new(&sock).exists() && up.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(25));
            }
            if xvfb.try_wait().ok().flatten().is_some() || !std::path::Path::new(&sock).exists() {
                let _ = xvfb.kill();
                let _ = xvfb.wait();
                continue;
            }
            let cfg_dir = crate::test_tmp::TempDir::new("x11-desktops");
            let home = cfg_dir.to_path_buf();
            let _ = std::fs::create_dir_all(&home);
            let rc = home.join("rc.xml");
            let _ = std::fs::write(
                &rc,
                "<?xml version=\"1.0\"?>\n<openbox_config xmlns=\"http://openbox.org/3.4/rc\"><desktops><number>4</number></desktops></openbox_config>\n",
            );
            let mut ob_cmd = Command::new("openbox");
            ob_cmd
                .env("DISPLAY", format!(":{n}"))
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &home)
                .arg("--sm-disable")
                .arg("--config-file")
                .arg(&rc)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            unsafe {
                ob_cmd.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    Ok(())
                });
            }
            let Ok(mut openbox) = ob_cmd.spawn() else {
                let _ = xvfb.kill();
                let _ = xvfb.wait();
                return None;
            };
            let display = format!(":{n}");
            let Ok((conn, screen)) = RustConnection::connect(Some(&display)) else {
                let _ = openbox.kill();
                let _ = openbox.wait();
                let _ = xvfb.kill();
                let _ = xvfb.wait();
                continue;
            };
            let root = conn.setup().roots[screen].root;
            let list_atom = conn.intern_atom(false, b"_NET_CLIENT_LIST").unwrap().reply().unwrap().atom;
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(10) {
                let r = conn.get_property(false, root, list_atom, AtomEnum::WINDOW, 0, 1).unwrap().reply().unwrap();
                if r.type_ != u32::from(AtomEnum::NONE) {
                    return Some(PrivateX { display, xvfb, openbox, _cfg_dir: cfg_dir });
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            let _ = openbox.kill();
            let _ = openbox.wait();
            let _ = xvfb.kill();
            let _ = xvfb.wait();
            return None;
        }
        None
    }

    #[test]
    fn x11_ewmh_lists_moves_and_pins_window() {
        use std::time::{Duration, Instant};
        use x11rb::protocol::xproto::{CreateWindowAux, WindowClass};

        let Some(px) = start_private_x() else {
            eprintln!("Xvfb/openbox unavailable; skipping live X11 desktop test");
            return;
        };
        let x = X11::connect_display(Some(&px.display)).expect("connect to private X11");
        let m = Manager::X11(x);
        assert!(m.supports_per_space_restore());
        assert!(m.uses_native_all_spaces());

        fn wait_until(desc: &str, mut f: impl FnMut() -> bool) {
            // Only the failure exit: openbox under load takes its time to set and to answer.
            let t = Instant::now();
            while !f() {
                assert!(t.elapsed() < Duration::from_secs(120), "timed out waiting for {desc}");
                std::thread::sleep(Duration::from_millis(25));
            }
        }

        wait_until("four desktops", || m.list().len() == 4 && m.desktop_names().len() == 4 && m.current().is_some());
        let list = m.list();
        assert_eq!(m.current(), Some(list[0]));

        let (conn, screen) = RustConnection::connect(Some(&px.display)).unwrap();
        let root = conn.setup().roots[screen].root;
        let wid = conn.generate_id().unwrap();
        conn.create_window(0, wid, root, 10, 10, 200, 100, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new()).unwrap();
        conn.map_window(wid).unwrap();
        conn.sync().unwrap();
        let handle = wid as isize;

        // A window mapped while openbox was still taking the root can stay unmanaged for good
        // (seen under load): map it again every few seconds until openbox manages it.
        let (t, mut mapped) = (Instant::now(), Instant::now());
        while m.window_desktop(handle).is_none() {
            assert!(t.elapsed() < Duration::from_secs(120), "timed out waiting for initial _NET_WM_DESKTOP");
            if mapped.elapsed() > Duration::from_secs(5) {
                conn.unmap_window(wid).unwrap();
                conn.map_window(wid).unwrap();
                conn.sync().unwrap();
                mapped = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(m.window_desktop(handle), Some(list[0]));
        assert_eq!(m.on_current(handle), Some(true));

        m.move_window(handle, list[2]).unwrap();
        wait_until("move to desktop 2", || m.window_desktop(handle) == Some(list[2]));
        assert_eq!(m.on_current(handle), Some(false));

        m.pin_all_spaces(handle, true).unwrap();
        wait_until("pin to all desktops", || m.on_current(handle) == Some(true) && m.window_desktop(handle) == Some(list[0]));

        m.pin_all_spaces(handle, false).unwrap();
        wait_until("unpin stays on current", || m.on_current(handle) == Some(true) && m.window_desktop(handle) == Some(list[0]));
    }
}
