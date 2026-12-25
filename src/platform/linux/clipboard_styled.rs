//! A styled copy on Linux. arboard offers HTML and text only, so the selection with `text/rtf` in
//! it is served here: Wayland's data-control when the session has it, else an X11 owner thread.

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt, CreateWindowAux, EventMask, PropMode, Property, SelectionNotifyEvent, SelectionRequestEvent, Timestamp, Window, WindowClass, SELECTION_NOTIFY_EVENT};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

type Flavors = Vec<(&'static str, Vec<u8>)>;

/// Data over this goes by INCR, a piece for each time the requestor takes the last one.
const INCR_PIECE: usize = 256 << 10;
/// An INCR requestor that takes nothing for this long is given up, so it cannot keep the thread
/// and the copied data alive.
const INCR_STALL: Duration = Duration::from_secs(10);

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
    offer_x11(flavors, None, INCR_STALL).map_err(|e| format!("could not set the clipboard ({e})"))
}

fn offer_wayland(flavors: &Flavors) -> Result<(), String> {
    use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
    let sources = flavors.iter().map(|(name, data)| MimeSource { source: Source::Bytes(data.clone().into_boxed_slice()), mime_type: MimeType::Specific((*name).to_string()) }).collect();
    Options::new().copy_multi(sources).map_err(|e| e.to_string())
}

struct Atoms {
    clipboard: Atom,
    targets: Atom,
    timestamp: Atom,
    multiple: Atom,
    atom_pair: Atom,
    incr: Atom,
    manager: Atom,
    save: Atom,
    flavors: Vec<Atom>,
}

fn atom(conn: &RustConnection, name: &str) -> Result<Atom, String> {
    Ok(conn.intern_atom(false, name.as_bytes()).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?.atom)
}

/// The server's time now, which ICCCM wants for taking a selection: read off a property change.
fn server_time(conn: &RustConnection, window: Window) -> Result<Timestamp, String> {
    conn.change_property8(PropMode::APPEND, window, AtomEnum::WM_NAME, AtomEnum::STRING, &[]).map_err(|e| e.to_string())?;
    conn.flush().map_err(|e| e.to_string())?;
    loop {
        if let Event::PropertyNotify(p) = conn.wait_for_event().map_err(|e| e.to_string())? {
            return Ok(p.time);
        }
    }
}

/// Takes CLIPBOARD on `display` (None: `DISPLAY`) and serves it until another program takes it.
fn offer_x11(flavors: Flavors, display: Option<&str>, stall: Duration) -> Result<(), String> {
    let e = |e: &dyn std::fmt::Display| e.to_string();
    let (conn, screen) = RustConnection::connect(display).map_err(|x| e(&x))?;
    let window = conn.generate_id().map_err(|x| e(&x))?;
    let root = conn.setup().roots[screen].root;
    let aux = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    conn.create_window(0, window, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &aux).map_err(|x| e(&x))?;
    let atoms = Atoms {
        clipboard: atom(&conn, "CLIPBOARD")?,
        targets: atom(&conn, "TARGETS")?,
        timestamp: atom(&conn, "TIMESTAMP")?,
        multiple: atom(&conn, "MULTIPLE")?,
        atom_pair: atom(&conn, "ATOM_PAIR")?,
        incr: atom(&conn, "INCR")?,
        manager: atom(&conn, "CLIPBOARD_MANAGER")?,
        save: atom(&conn, "SAVE_TARGETS")?,
        flavors: flavors.iter().map(|(n, _)| atom(&conn, n)).collect::<Result<_, _>>()?,
    };
    let time = server_time(&conn, window)?;
    conn.set_selection_owner(window, atoms.clipboard, time).map_err(|x| e(&x))?;
    let held = conn.get_selection_owner(atoms.clipboard).map_err(|x| e(&x))?.reply().map_err(|x| e(&x))?.owner;
    if held != window {
        return Err("another program holds the clipboard".into());
    }
    let conn = Arc::new(conn);
    let (tx, saved) = std::sync::mpsc::channel();
    let serving = Serving { conn: conn.clone(), atoms, flavors, time, transfers: HashMap::new(), stall };
    std::thread::Builder::new().name("clipboard".into()).spawn(move || serving.run(&tx)).map_err(|x| e(&x))?;
    *OWNER.lock().unwrap_or_else(|x| x.into_inner()) = Some(Owner { conn, window, saved });
    Ok(())
}

struct Serving {
    conn: Arc<RustConnection>,
    atoms: Atoms,
    flavors: Flavors,
    time: Timestamp,
    /// INCR transfers under way, by requestor and property: the flavor, how far it is, and when
    /// the requestor last took a piece.
    transfers: HashMap<(Window, Atom), (usize, usize, Instant)>,
    stall: Duration,
}

impl Serving {
    fn run(mut self, saved: &Sender<()>) {
        let conn = self.conn.clone();
        let mut lost = false;
        // A lost selection still finishes the transfers it began.
        while !(lost && self.transfers.is_empty()) {
            let Ok(event) = self.next_event(&conn) else { break };
            let Some(event) = event else { continue };
            match event {
                Event::SelectionRequest(r) if r.selection == self.atoms.clipboard && !lost => {
                    // A requestor that went away mid-answer only loses its own answer.
                    let _ = self.answer(&r);
                }
                Event::PropertyNotify(p) if p.state == Property::DELETE => {
                    let _ = self.next_piece(p.window, p.atom);
                }
                Event::DestroyNotify(d) => self.transfers.retain(|(w, _), _| *w != d.window),
                // The next copy, ours or another program's.
                Event::SelectionClear(c) if c.selection == self.atoms.clipboard => lost = true,
                // The clipboard manager has its copy.
                Event::SelectionNotify(n) if n.selection == self.atoms.manager => {
                    let _ = saved.send(());
                }
                _ => {}
            }
        }
    }

    /// The next event. With transfers under way the wait ends when the first of them would
    /// stall; stalled ones are dropped (None, so the caller looks again at whether it is done).
    fn next_event(&mut self, conn: &RustConnection) -> Result<Option<Event>, x11rb::errors::ConnectionError> {
        if self.transfers.is_empty() {
            return conn.wait_for_event().map(Some);
        }
        let (stall, before) = (self.stall, self.transfers.len());
        self.transfers.retain(|_, (_, _, last)| last.elapsed() < stall);
        if self.transfers.len() != before {
            return Ok(None);
        }
        if let Some(event) = conn.poll_for_event()? {
            return Ok(Some(event));
        }
        let left = self.transfers.values().map(|(_, _, last)| stall.saturating_sub(last.elapsed())).min().unwrap_or(stall);
        let mut fd = libc::pollfd { fd: conn.stream().as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one descriptor, the connection's own, open while `conn` lives.
        unsafe { libc::poll(&mut fd, 1, left.as_millis().min(60_000) as libc::c_int + 1) };
        Ok(None)
    }

    fn answer(&mut self, r: &SelectionRequestEvent) -> Result<(), x11rb::errors::ReplyOrIdError> {
        // An obsolete requestor names no property.
        let property = if r.property == x11rb::NONE { r.target } else { r.property };
        let done = if r.target == self.atoms.multiple {
            r.property != x11rb::NONE && self.multiple(r.requestor, property)?
        } else {
            self.convert(r.requestor, r.target, property)?
        };
        let property = if done { property } else { x11rb::NONE };
        let notify = SelectionNotifyEvent { response_type: SELECTION_NOTIFY_EVENT, sequence: 0, time: r.time, requestor: r.requestor, selection: r.selection, target: r.target, property };
        self.conn.send_event(false, r.requestor, EventMask::NO_EVENT, notify)?;
        self.conn.flush()?;
        Ok(())
    }

    /// Each (target, property) pair the requestor listed; a refused one has its property cleared.
    fn multiple(&mut self, requestor: Window, property: Atom) -> Result<bool, x11rb::errors::ReplyOrIdError> {
        let list = self.conn.get_property(false, requestor, property, AtomEnum::ANY, 0, 1024)?.reply()?;
        let Some(mut pairs) = list.value32().map(Iterator::collect::<Vec<u32>>) else { return Ok(false) };
        for pair in pairs.chunks_exact_mut(2) {
            if !self.convert(requestor, pair[0], pair[1])? {
                pair[1] = x11rb::NONE;
            }
        }
        self.conn.change_property32(PropMode::REPLACE, requestor, property, self.atoms.atom_pair, &pairs)?;
        Ok(true)
    }

    /// Puts `target` in `property` of `requestor`; false when we do not offer it.
    fn convert(&mut self, requestor: Window, target: Atom, property: Atom) -> Result<bool, x11rb::errors::ReplyOrIdError> {
        let conn = &self.conn;
        if target == self.atoms.targets {
            let mut list = vec![self.atoms.targets, self.atoms.timestamp, self.atoms.multiple, self.atoms.save];
            list.extend(&self.atoms.flavors);
            conn.change_property32(PropMode::REPLACE, requestor, property, AtomEnum::ATOM, &list)?;
        } else if target == self.atoms.timestamp {
            conn.change_property32(PropMode::REPLACE, requestor, property, AtomEnum::INTEGER, &[self.time])?;
        } else if let Some(i) = self.atoms.flavors.iter().position(|a| *a == target) {
            let data = &self.flavors[i].1;
            if data.len() > self.piece() {
                let mask = EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY;
                conn.change_window_attributes(requestor, &ChangeWindowAttributesAux::new().event_mask(mask))?;
                conn.change_property32(PropMode::REPLACE, requestor, property, self.atoms.incr, &[data.len() as u32])?;
                self.transfers.insert((requestor, property), (i, 0, Instant::now()));
            } else {
                conn.change_property8(PropMode::REPLACE, requestor, property, target, data)?;
            }
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn piece(&self) -> usize {
        self.conn.maximum_request_bytes().saturating_sub(64).clamp(1024, INCR_PIECE)
    }

    /// The requestor took the last piece: the next one, and an empty one ends the transfer.
    fn next_piece(&mut self, requestor: Window, property: Atom) -> Result<(), x11rb::errors::ReplyOrIdError> {
        let step = self.piece();
        let Some((i, at, last)) = self.transfers.get_mut(&(requestor, property)) else { return Ok(()) };
        *last = Instant::now();
        let data = &self.flavors[*i].1;
        let piece = &data[*at..data.len().min(*at + step)];
        self.conn.change_property8(PropMode::REPLACE, requestor, property, self.atoms.flavors[*i], piece)?;
        *at += piece.len();
        if piece.is_empty() {
            self.transfers.remove(&(requestor, property));
        }
        self.conn.flush()?;
        Ok(())
    }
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
    use std::process::{Child, Command, Stdio};

    /// A private X server: the person's clipboard is never touched.
    struct Server(Child, String);

    impl Server {
        fn start() -> Server {
            use std::io::Read;
            let mut child = Command::new("Xvfb").args(["-displayfd", "1", "-nolisten", "tcp"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("this test needs Xvfb: install it");
            let mut out = child.stdout.take().unwrap();
            let (mut number, mut byte) = (String::new(), [0u8; 1]);
            while out.read(&mut byte).is_ok_and(|n| n == 1) && byte[0] != b'\n' {
                number.push(byte[0] as char);
            }
            Server(child, format!(":{number}"))
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Another program pasting.
    struct Reader(RustConnection, Window);

    impl Reader {
        fn new(display: &str) -> Reader {
            let (conn, screen) = RustConnection::connect(Some(display)).unwrap();
            let window = conn.generate_id().unwrap();
            let aux = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
            conn.create_window(0, window, conn.setup().roots[screen].root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &aux).unwrap();
            Reader(conn, window)
        }

        fn atom(&self, name: &str) -> Atom {
            atom(&self.0, name).unwrap()
        }

        fn event(&self) -> Event {
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(e) = self.0.poll_for_event().unwrap() {
                    return e;
                }
                assert!(Instant::now() < end, "the owner did not answer");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        /// The property named by the notify, or None when refused.
        fn ask(&self, target: &str) -> Option<Atom> {
            let (clipboard, property) = (self.atom("CLIPBOARD"), self.atom("PASTE"));
            self.0.convert_selection(self.1, clipboard, self.atom(target), property, x11rb::CURRENT_TIME).unwrap();
            self.0.flush().unwrap();
            loop {
                if let Event::SelectionNotify(n) = self.event() {
                    return (n.property != x11rb::NONE).then_some(n.property);
                }
            }
        }

        fn take(&self, property: Atom) -> x11rb::protocol::xproto::GetPropertyReply {
            self.0.get_property(true, self.1, property, AtomEnum::ANY, 0, u32::MAX / 4).unwrap().reply().unwrap()
        }

        /// The bytes of `target`, following INCR.
        fn read(&self, target: &str) -> Option<Vec<u8>> {
            let property = self.ask(target)?;
            // Events of the first write are queued before the notify; only new ones count below.
            while self.0.poll_for_event().unwrap().is_some() {}
            let first = self.take(property);
            if first.type_ != self.atom("INCR") {
                return Some(first.value);
            }
            let mut all = Vec::new();
            loop {
                if let Event::PropertyNotify(p) = self.event()
                    && p.atom == property
                    && p.state == Property::NEW_VALUE
                {
                    let piece = self.take(property).value;
                    if piece.is_empty() {
                        return Some(all);
                    }
                    all.extend(piece);
                }
            }
        }
    }

    #[test]
    fn an_x11_owner_serves_rtf_beside_text() {
        let server = Server::start();
        // Big enough to go by INCR.
        let big: Vec<u8> = (0..3u32 << 20).map(|i| (i % 251) as u8).collect();
        offer_x11(vec![("UTF8_STRING", b"plain".to_vec()), ("text/rtf", b"{\\rtf1 a}".to_vec()), ("text/html", big.clone())], Some(&server.1), INCR_STALL).unwrap();
        let reader = Reader::new(&server.1);
        assert_eq!(reader.read("UTF8_STRING").as_deref(), Some(&b"plain"[..]));
        assert_eq!(reader.read("text/rtf").as_deref(), Some(&b"{\\rtf1 a}"[..]));
        assert!(reader.read("text/html") == Some(big), "INCR");
        assert_eq!(reader.read("image/png"), None);

        let targets: Vec<Atom> = reader.take(reader.ask("TARGETS").unwrap()).value32().unwrap().collect();
        for name in ["TARGETS", "TIMESTAMP", "MULTIPLE", "text/rtf"] {
            assert!(targets.contains(&reader.atom(name)), "{name}");
        }
        let time: Vec<u32> = reader.take(reader.ask("TIMESTAMP").unwrap()).value32().unwrap().collect();
        assert!(time[0] != 0, "the time the selection was taken");

        let pairs = [reader.atom("UTF8_STRING"), reader.atom("A"), reader.atom("image/png"), reader.atom("B")];
        let pair_type = reader.atom("ATOM_PAIR");
        reader.0.change_property32(PropMode::REPLACE, reader.1, reader.atom("PASTE"), pair_type, &pairs).unwrap();
        let property = reader.ask("MULTIPLE").unwrap();
        let answered: Vec<u32> = reader.take(property).value32().unwrap().collect();
        assert_eq!(answered, [pairs[0], pairs[1], pairs[2], x11rb::NONE], "a refused pair is cleared");
        assert_eq!(reader.take(pairs[1]).value, b"plain");
    }

    #[test]
    fn a_stalled_incr_does_not_keep_a_lost_owner_alive() {
        let server = Server::start();
        let stall = Duration::from_millis(300);
        offer_x11(vec![("UTF8_STRING", vec![b'x'; 1 << 20])], Some(&server.1), stall).unwrap();
        let reader = Reader::new(&server.1);
        let first = reader.0.get_selection_owner(reader.atom("CLIPBOARD")).unwrap().reply().unwrap().owner;
        // Asked for and never taken.
        reader.ask("UTF8_STRING").unwrap();
        offer_x11(vec![("UTF8_STRING", b"next".to_vec())], Some(&server.1), stall).unwrap();
        // The first owner's window goes when its thread ends and closes the connection.
        let end = Instant::now() + Duration::from_secs(10);
        while reader.0.get_window_attributes(first).unwrap().reply().is_ok() {
            assert!(Instant::now() < end, "the first owner is still serving");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
