//! A styled copy on Linux. arboard offers HTML and text only, so the selection with `text/rtf` in
//! it is served here: Wayland's data-control when the session has it, else an X11 owner thread.

use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass, SELECTION_NOTIFY_EVENT};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

type Flavors = Vec<(&'static str, Vec<u8>)>;

/// The owner now serving, for the exit hand-off.
struct Owner {
    conn: Arc<RustConnection>,
    window: Window,
    saved: Receiver<()>,
}

static OWNER: Mutex<Option<Owner>> = Mutex::new(None);

pub fn offer(flavors: Flavors) -> Result<(), String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        match offer_wayland(&flavors) {
            Ok(()) => return Ok(()),
            Err(e) => crate::dlog!("No data-control copy: {}", crate::dlog::private(&e)),
        }
    }
    offer_x11(flavors, None).map_err(|e| format!("could not set the clipboard ({e})"))
}

fn offer_wayland(flavors: &Flavors) -> Result<(), String> {
    use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
    let sources = flavors.iter().map(|(name, data)| MimeSource { source: Source::Bytes(data.clone().into_boxed_slice()), mime_type: MimeType::Specific((*name).to_string()) }).collect();
    Options::new().copy_multi(sources).map_err(|e| e.to_string())
}

struct Atoms {
    clipboard: Atom,
    targets: Atom,
    manager: Atom,
    save: Atom,
    flavors: Vec<Atom>,
}

fn atom(conn: &RustConnection, name: &str) -> Result<Atom, String> {
    Ok(conn.intern_atom(false, name.as_bytes()).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?.atom)
}

/// Takes CLIPBOARD on `display` (None: `DISPLAY`) and serves it until another program takes it.
fn offer_x11(flavors: Flavors, display: Option<&str>) -> Result<(), String> {
    let e = |e: &dyn std::fmt::Display| e.to_string();
    let (conn, screen) = RustConnection::connect(display).map_err(|x| e(&x))?;
    let window = conn.generate_id().map_err(|x| e(&x))?;
    let root = conn.setup().roots[screen].root;
    conn.create_window(0, window, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new()).map_err(|x| e(&x))?;
    let atoms = Atoms {
        clipboard: atom(&conn, "CLIPBOARD")?,
        targets: atom(&conn, "TARGETS")?,
        manager: atom(&conn, "CLIPBOARD_MANAGER")?,
        save: atom(&conn, "SAVE_TARGETS")?,
        flavors: flavors.iter().map(|(n, _)| atom(&conn, n)).collect::<Result<_, _>>()?,
    };
    conn.set_selection_owner(window, atoms.clipboard, x11rb::CURRENT_TIME).map_err(|x| e(&x))?;
    let held = conn.get_selection_owner(atoms.clipboard).map_err(|x| e(&x))?.reply().map_err(|x| e(&x))?.owner;
    if held != window {
        return Err("another program holds the clipboard".into());
    }
    let conn = Arc::new(conn);
    let (tx, saved) = std::sync::mpsc::channel();
    let serving = conn.clone();
    std::thread::Builder::new().name("clipboard".into()).spawn(move || serve(&serving, &atoms, &flavors, &tx)).map_err(|x| e(&x))?;
    *OWNER.lock().unwrap_or_else(|x| x.into_inner()) = Some(Owner { conn, window, saved });
    Ok(())
}

fn serve(conn: &RustConnection, atoms: &Atoms, flavors: &Flavors, saved: &Sender<()>) {
    while let Ok(event) = conn.wait_for_event() {
        match event {
            Event::SelectionRequest(r) if r.selection == atoms.clipboard => {
                // A requestor that went away mid-answer only loses its own answer.
                let _ = answer(conn, atoms, flavors, &r);
            }
            // The next copy, ours or another program's.
            Event::SelectionClear(c) if c.selection == atoms.clipboard => break,
            // The clipboard manager has its copy.
            Event::SelectionNotify(n) if n.selection == atoms.manager => {
                let _ = saved.send(());
            }
            _ => {}
        }
    }
}

fn answer(conn: &RustConnection, atoms: &Atoms, flavors: &Flavors, r: &SelectionRequestEvent) -> Result<(), x11rb::errors::ReplyOrIdError> {
    let mut property = if r.property == x11rb::NONE { r.target } else { r.property };
    if r.target == atoms.targets {
        let mut list = vec![atoms.targets, atoms.save];
        list.extend(&atoms.flavors);
        conn.change_property32(PropMode::REPLACE, r.requestor, property, AtomEnum::ATOM, &list)?;
    } else if let Some(i) = atoms.flavors.iter().position(|a| *a == r.target) {
        // Appended in pieces that each fit a request; the requestor reads only after the notify.
        let data = &flavors[i].1;
        let step = conn.maximum_request_bytes().saturating_sub(64).max(1024);
        conn.change_property8(PropMode::REPLACE, r.requestor, property, r.target, &data[..data.len().min(step)])?;
        for piece in data.chunks(step).skip(1) {
            conn.change_property8(PropMode::APPEND, r.requestor, property, r.target, piece)?;
        }
    } else {
        property = x11rb::NONE;
    }
    let notify = SelectionNotifyEvent { response_type: SELECTION_NOTIFY_EVENT, sequence: 0, time: r.time, requestor: r.requestor, selection: r.selection, target: r.target, property };
    conn.send_event(false, r.requestor, EventMask::NO_EVENT, notify)?;
    conn.flush()?;
    Ok(())
}

/// At exit: asks a clipboard manager, if one runs, to take a copy we still own, and waits briefly.
pub fn hand_off() {
    let Some(owner) = OWNER.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let ask = || -> Option<()> {
        let conn = &owner.conn;
        let (clipboard, manager, save) = (atom(conn, "CLIPBOARD").ok()?, atom(conn, "CLIPBOARD_MANAGER").ok()?, atom(conn, "SAVE_TARGETS").ok()?);
        let holds = |s| conn.get_selection_owner(s).ok()?.reply().ok().map(|r| r.owner);
        if holds(clipboard)? != owner.window || holds(manager)? == x11rb::NONE {
            return None;
        }
        conn.convert_selection(owner.window, manager, save, save, x11rb::CURRENT_TIME).ok()?;
        conn.flush().ok()
    };
    if ask().is_some() {
        let _ = owner.saved.recv_timeout(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    /// A private X server: the person's clipboard is never touched. Skipped without Xvfb or xclip.
    #[test]
    fn an_x11_owner_serves_rtf_beside_text() {
        use std::io::Read;
        let Ok(mut server) = Command::new("Xvfb").args(["-displayfd", "1", "-nolisten", "tcp"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return };
        let mut number = String::new();
        let mut out = server.stdout.take().unwrap();
        let mut byte = [0u8; 1];
        while out.read(&mut byte).is_ok_and(|n| n == 1) && byte[0] != b'\n' {
            number.push(byte[0] as char);
        }
        let display = format!(":{number}");
        // Bigger than one X request, so the pieces are appended.
        let big = vec![b'x'; 20 << 20];
        let offered = offer_x11(vec![("UTF8_STRING", b"plain".to_vec()), ("text/rtf", b"{\\rtf1 a}".to_vec()), ("text/html", big.clone())], Some(&display));
        let read = |target: &str| Command::new("xclip").args(["-display", &display, "-selection", "clipboard", "-o", "-t", target]).output().map(|o| o.stdout);
        let got = [read("UTF8_STRING"), read("text/rtf"), read("text/html"), read("TARGETS")];
        let _ = server.kill();
        let _ = server.wait();
        offered.unwrap();
        let [text, rtf, html, targets] = got;
        let Ok(text) = text else { return };
        assert_eq!(text, b"plain");
        assert_eq!(rtf.unwrap(), b"{\\rtf1 a}");
        assert_eq!(html.unwrap().len(), big.len());
        assert!(String::from_utf8_lossy(&targets.unwrap()).lines().any(|l| l == "text/rtf"));
    }
}
