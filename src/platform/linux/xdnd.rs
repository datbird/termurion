//! XDND from the source's side. winit holds the pointer's implicit grab, so this runs on its own
//! connection in its own thread and asks where the pointer and button are instead of grabbing.

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::{Atom, AtomEnum, ClientMessageEvent, ConnectionExt, CreateWindowAux, EventMask, KeyButMask, PropMode, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::super::super::drag::{Event, Payload, StartError};

const STEP: Duration = Duration::from_millis(10);
/// How long a target has to answer the last position and to finish a drop.
const ANSWER: Duration = Duration::from_millis(500);
const FINISH: Duration = Duration::from_secs(10);
/// A drag nothing ends.
const LONGEST: Duration = Duration::from_secs(600);
const ESCAPE: u32 = 0xff1b;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        XdndAware, XdndProxy, XdndEnter, XdndPosition, XdndStatus, XdndLeave, XdndDrop, XdndFinished,
        XdndSelection, XdndTypeList, XdndActionCopy, XdndActionMove, TARGETS,
    }
}

thread_local! {
    static RUNNING: RefCell<Option<Receiver<Event>>> = const { RefCell::new(None) };
    static POINTER: RefCell<Option<RustConnection>> = const { RefCell::new(None) };
}

pub fn poll() -> Vec<Event> {
    RUNNING.with_borrow_mut(|r| {
        let Some(rx) = r.as_ref() else { return Vec::new() };
        let events: Vec<Event> = rx.try_iter().collect();
        if events.iter().any(|e| matches!(e, Event::Finished { .. })) {
            *r = None;
        }
        events
    })
}

pub fn start(payload: Payload) -> Result<(), StartError> {
    let source = Source::new(&payload).map_err(StartError::Failed)?;
    if !source.pointer().map_err(StartError::Failed)?.2 {
        return Err(StartError::GestureGone);
    }
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("xdnd".into())
        .spawn(move || {
            let canceled = !source.run(&tx).unwrap_or(false);
            let _ = tx.send(Event::Finished { canceled });
        })
        .map_err(|e| StartError::Failed(e.to_string()))?;
    RUNNING.set(Some(rx));
    Ok(())
}

/// The pointer in `window`'s own pixels.
/// One connection serves every ask (a drop asks once per file); a broken one is made again.
pub fn pointer_in(window: Window) -> Option<(f32, f32)> {
    POINTER.with_borrow_mut(|kept| {
        if kept.is_none() {
            *kept = x11rb::connect(None).ok().map(|c| c.0);
        }
        let reply = kept.as_ref()?.query_pointer(window).ok().and_then(|c| c.reply().ok());
        if reply.is_none() {
            *kept = None;
        }
        reply.map(|p| (f32::from(p.win_x), f32::from(p.win_y)))
    })
}

/// The window under the pointer that takes drops.
#[derive(Clone, Copy, PartialEq)]
struct Target {
    window: Window,
    /// Where its messages go (itself, or its `XdndProxy`).
    send_to: Window,
    version: u32,
}

struct Source {
    conn: RustConnection,
    atoms: Atoms,
    root: Window,
    window: Window,
    /// Each offered type and its bytes.
    types: Vec<(Atom, Vec<u8>)>,
    action: Atom,
    escape: Option<u8>,
}

impl Source {
    fn new(payload: &Payload) -> Result<Source, String> {
        Source::on(None, payload)
    }

    /// `new` on a named display (None is `$DISPLAY`).
    fn on(display: Option<&str>, payload: &Payload) -> Result<Source, String> {
        let text = |e: &dyn std::fmt::Display| format!("The X server did not answer: {e}");
        let (conn, screen) = x11rb::connect(display).map_err(|e| text(&e))?;
        let atoms = Atoms::new(&conn).map_err(|e| text(&e))?.reply().map_err(|e| text(&e))?;
        let root = conn.setup().roots[screen].root;
        let window = conn.generate_id().map_err(|e| text(&e))?;
        conn.create_window(0, window, root, -1, -1, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new()).map_err(|e| text(&e))?;
        let mut types = Vec::new();
        for (name, bytes) in super::formats(payload) {
            let atom = conn.intern_atom(false, name.as_bytes()).map_err(|e| text(&e))?.reply().map_err(|e| text(&e))?.atom;
            types.push((atom, bytes));
        }
        let list: Vec<Atom> = types.iter().map(|t| t.0).collect();
        conn.change_property32(PropMode::REPLACE, window, atoms.XdndTypeList, AtomEnum::ATOM, &list).map_err(|e| text(&e))?;
        conn.set_selection_owner(window, atoms.XdndSelection, x11rb::CURRENT_TIME).map_err(|e| text(&e))?;
        let setup = conn.setup();
        let (first, count) = (setup.min_keycode, setup.max_keycode - setup.min_keycode + 1);
        let map = conn.get_keyboard_mapping(first, count).map_err(|e| text(&e))?.reply().map_err(|e| text(&e))?;
        let escape = map.keysyms.chunks(map.keysyms_per_keycode.max(1) as usize).position(|k| k.contains(&ESCAPE)).map(|i| first + i as u8);
        let action = if payload.operations == 2 { atoms.XdndActionMove } else { atoms.XdndActionCopy };
        conn.flush().map_err(|e| text(&e))?;
        Ok(Source { conn, atoms, root, window, types, action, escape })
    }

    /// The pointer on the root window, and whether the first button is down.
    fn pointer(&self) -> Result<(i16, i16, bool), String> {
        let p = self.conn.query_pointer(self.root).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
        Ok((p.root_x, p.root_y, p.mask.contains(KeyButMask::BUTTON1)))
    }

    fn escape_down(&self) -> bool {
        let Some(code) = self.escape else { return false };
        self.conn.query_keymap().ok().and_then(|c| c.reply().ok()).is_some_and(|k| k.keys[usize::from(code / 8)] & (1 << (code % 8)) != 0)
    }

    fn property(&self, window: Window, name: Atom, kind: AtomEnum) -> Option<u32> {
        self.conn.get_property(false, window, name, kind, 0, 1).ok()?.reply().ok()?.value32()?.next()
    }

    /// Walks down from the root to the first window under the point that says it takes drops.
    fn target(&self, x: i16, y: i16) -> Option<Target> {
        let mut window = self.root;
        for _ in 0..32 {
            window = self.conn.translate_coordinates(self.root, window, x, y).ok()?.reply().ok()?.child;
            if window == 0 {
                return None;
            }
            // A proxy must name itself, or it is a stale property.
            let proxy = self.property(window, self.atoms.XdndProxy, AtomEnum::WINDOW).filter(|p| self.property(*p, self.atoms.XdndProxy, AtomEnum::WINDOW) == Some(*p));
            if let Some(version) = self.property(proxy.unwrap_or(window), self.atoms.XdndAware, AtomEnum::ATOM) {
                return Some(Target { window, send_to: proxy.unwrap_or(window), version: version.min(5) });
            }
        }
        None
    }

    fn send(&self, to: Target, kind: Atom, data: [u32; 4]) {
        let event = ClientMessageEvent::new(32, to.window, kind, [self.window, data[0], data[1], data[2], data[3]]);
        let _ = self.conn.send_event(false, to.send_to, EventMask::NO_EVENT, event);
        let _ = self.conn.flush();
    }

    fn enter(&self, t: Target) {
        let name = |i: usize| self.types.get(i).map_or(0, |a| a.0);
        self.send(t, self.atoms.XdndEnter, [(t.version << 24) | u32::from(self.types.len() > 3), name(0), name(1), name(2)]);
    }

    /// Hands a target the bytes of one type through the property it names.
    fn serve(&self, r: SelectionRequestEvent) {
        let property = if r.property == 0 { r.target } else { r.property };
        let done = if r.target == self.atoms.TARGETS {
            let mut list: Vec<Atom> = self.types.iter().map(|t| t.0).collect();
            list.push(self.atoms.TARGETS);
            self.conn.change_property32(PropMode::REPLACE, r.requestor, property, AtomEnum::ATOM, &list).is_ok()
        } else {
            // Past the server's request size the data would need INCR; it is refused instead.
            let room = self.conn.maximum_request_bytes().saturating_sub(64);
            self.types.iter().find(|t| t.0 == r.target && t.1.len() <= room).is_some_and(|t| self.conn.change_property8(PropMode::REPLACE, r.requestor, property, r.target, &t.1).is_ok())
        };
        let notify = SelectionNotifyEvent { response_type: SELECTION_NOTIFY_EVENT, sequence: 0, time: r.time, requestor: r.requestor, selection: r.selection, target: r.target, property: if done { property } else { 0 } };
        let _ = self.conn.send_event(false, r.requestor, EventMask::NO_EVENT, notify);
        let _ = self.conn.flush();
    }

    /// Runs the drag to its end; true when a target took the drop.
    fn run(&self, events: &Sender<Event>) -> Result<bool, String> {
        let began = Instant::now();
        let mut over: Option<Target> = None;
        let mut accepted = false;
        // The position sent and not yet answered, and the last point told.
        let mut waiting: Option<Instant> = None;
        let mut told = None;
        let mut released: Option<Instant> = None;
        let mut dropped: Option<Instant> = None;
        loop {
            while let Some(event) = self.conn.poll_for_event().map_err(|e| e.to_string())? {
                match event {
                    XEvent::SelectionRequest(r) => self.serve(r),
                    XEvent::ClientMessage(m) => {
                        let data = m.data.as_data32();
                        if over.is_some_and(|t| data[0] == t.window) {
                            if m.type_ == self.atoms.XdndStatus {
                                accepted = data[1] & 1 != 0;
                                waiting = None;
                            } else if m.type_ == self.atoms.XdndFinished && dropped.is_some() {
                                // Before version 5 finishing says nothing of success.
                                return Ok(over.is_some_and(|t| t.version < 5 || data[1] & 1 != 0));
                            }
                        }
                    }
                    _ => {}
                }
            }
            std::thread::sleep(STEP);
            if let Some(at) = dropped {
                if at.elapsed() > FINISH {
                    return Ok(false);
                }
                continue;
            }
            if waiting.is_some_and(|at| at.elapsed() > ANSWER) {
                waiting = None;
            }
            if released.is_none() {
                let (x, y, down) = self.pointer()?;
                if self.escape_down() || began.elapsed() > LONGEST {
                    if let Some(t) = over {
                        self.send(t, self.atoms.XdndLeave, [0; 4]);
                    }
                    return Ok(false);
                }
                let target = self.target(x, y);
                if target != over {
                    if let Some(t) = over {
                        self.send(t, self.atoms.XdndLeave, [0; 4]);
                    }
                    if let Some(t) = target {
                        self.enter(t);
                    }
                    (over, accepted, waiting, told) = (target, false, None, None);
                }
                if let Some(t) = over
                    && waiting.is_none()
                    && told != Some((x, y))
                {
                    let point = (u32::from(x as u16) << 16) | u32::from(y as u16);
                    self.send(t, self.atoms.XdndPosition, [0, point, x11rb::CURRENT_TIME, self.action]);
                    (waiting, told) = (Some(Instant::now()), Some((x, y)));
                }
                if !down {
                    released = Some(Instant::now());
                }
            }
            if released.is_some() && waiting.is_none() {
                match over.filter(|_| accepted) {
                    Some(t) => {
                        self.send(t, self.atoms.XdndDrop, [0, x11rb::CURRENT_TIME, 0, 0]);
                        let _ = events.send(Event::Dropped);
                        dropped = Some(Instant::now());
                    }
                    None => {
                        if let Some(t) = over {
                            self.send(t, self.atoms.XdndLeave, [0; 4]);
                        }
                        return Ok(false);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::process::{Child, Command, Stdio};
    use x11rb::protocol::xtest::ConnectionExt as _;

    /// A private X server with no screen; None where Xvfb is not installed.
    struct Server(Child, String);

    impl Server {
        fn start() -> Option<Server> {
            let mut child = Command::new("Xvfb").args(["-displayfd", "1", "-screen", "0", "640x480x24", "-nolisten", "tcp"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
            let mut line = String::new();
            std::io::BufReader::new(child.stdout.take()?).read_line(&mut line).ok()?;
            Some(Server(child, format!(":{}", line.trim())))
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// The whole exchange against a window that takes drops as a file manager does: enter,
    /// position, drop, the selection asked for, the file copied to the "desktop", finished.
    #[test]
    fn xdnd_drag_writes_the_file_to_the_drop_target() {
        let Some(server) = Server::start() else {
            eprintln!("skipped: no Xvfb");
            return;
        };
        let td = crate::test_tmp::TempDir::new("xdnd");
        let file = td.join("a b.txt");
        std::fs::write(&file, b"payload").unwrap();
        std::fs::create_dir(td.join("desktop")).unwrap();

        let (conn, screen) = x11rb::connect(Some(&server.1)).unwrap();
        let atoms = Atoms::new(&conn).unwrap().reply().unwrap();
        let root = conn.setup().roots[screen].root;
        let target = conn.generate_id().unwrap();
        conn.create_window(0, target, root, 100, 100, 200, 200, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new()).unwrap();
        conn.change_property32(PropMode::REPLACE, target, atoms.XdndAware, AtomEnum::ATOM, &[5]).unwrap();
        conn.map_window(target).unwrap();
        let uri_list = conn.intern_atom(false, b"text/uri-list").unwrap().reply().unwrap().atom;
        // Button 1 goes down away from the target, as in the source window.
        conn.xtest_fake_input(6, 0, 0, root, 10, 10, 0).unwrap();
        conn.xtest_fake_input(4, 1, 0, root, 0, 0, 0).unwrap();
        conn.sync().unwrap();

        let payload = Payload { files: vec![file], data: Vec::new(), operations: 1, image: None };
        // The source connects to the display named here, not to the person's.
        let source = Source::on(Some(&server.1), &payload).unwrap();
        let (tx, rx) = channel();
        let runner = std::thread::spawn(move || source.run(&tx).unwrap());

        std::thread::sleep(Duration::from_millis(50));
        conn.xtest_fake_input(6, 0, 0, root, 150, 150, 0).unwrap();
        conn.sync().unwrap();
        let mut from = 0;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < deadline, "the drag did not finish");
            let Some(event) = conn.poll_for_event().unwrap() else {
                std::thread::sleep(STEP);
                continue;
            };
            let reply = |kind: Atom, to: Window| {
                let event = ClientMessageEvent::new(32, to, kind, [target, 1, 0, 0, atoms.XdndActionCopy]);
                conn.send_event(false, to, EventMask::NO_EVENT, event).unwrap();
                conn.flush().unwrap();
            };
            match event {
                XEvent::ClientMessage(m) if m.type_ == atoms.XdndPosition => {
                    from = m.data.as_data32()[0];
                    reply(atoms.XdndStatus, from);
                    conn.xtest_fake_input(5, 1, 0, root, 0, 0, 0).unwrap();
                    conn.flush().unwrap();
                }
                XEvent::ClientMessage(m) if m.type_ == atoms.XdndDrop => {
                    conn.convert_selection(target, atoms.XdndSelection, uri_list, uri_list, x11rb::CURRENT_TIME).unwrap();
                    conn.flush().unwrap();
                }
                XEvent::SelectionNotify(n) => {
                    assert_ne!(n.property, 0, "the list was served");
                    let value = conn.get_property(true, target, uri_list, AtomEnum::ANY, 0, 4096).unwrap().reply().unwrap().value;
                    let list = String::from_utf8(value).unwrap();
                    let path = std::path::PathBuf::from(list.trim().strip_prefix("file://").unwrap().replace("%20", " "));
                    std::fs::copy(&path, td.join("desktop").join(path.file_name().unwrap())).unwrap();
                    reply(atoms.XdndFinished, from);
                    break;
                }
                _ => {}
            }
        }
        assert!(runner.join().unwrap(), "the drop was taken");
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![Event::Dropped]);
        assert_eq!(std::fs::read(td.join("desktop").join("a b.txt")).unwrap(), b"payload");
    }
}
