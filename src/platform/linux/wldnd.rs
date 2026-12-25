//! Wayland's drag source. `wl_data_device.start_drag` needs the serial of the button press, so a
//! pointer of our own is bound on winit's display before any press (`prepare`); the queue's events
//! are read by winit's loop and handled here on each look.

use std::cell::RefCell;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::WlDataOffer;
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_pointer::{self, ButtonState, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, Capability, WlSeat};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, event_created_child};

use super::super::super::Unsupported;
use super::super::super::drag::{Event, Payload, StartError};

const BTN_LEFT: u32 = 0x110;
/// The threads writing to readers at once, and how long one reader is given.
const MAX_WRITERS: usize = 4;
const WRITE_TIME: Duration = Duration::from_secs(30);
static WRITERS: AtomicUsize = AtomicUsize::new(0);

/// Runs `job` on its own thread unless `MAX_WRITERS` are busy.
fn write_on_thread(busy: &'static AtomicUsize, job: impl FnOnce() + Send + 'static) -> bool {
    struct Slot(&'static AtomicUsize);
    impl Drop for Slot {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    if busy.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < MAX_WRITERS).then_some(n + 1)).is_err() {
        return false;
    }
    let slot = Slot(busy);
    std::thread::Builder::new()
        .name("wl-drag-write".into())
        .spawn(move || {
            let _slot = slot;
            job();
        })
        .is_ok()
}

/// Writes `bytes` to a pipe, giving up on a reader that has not taken them within `time` (one that
/// never reads would hold its thread for good).
fn write_within(mut pipe: std::fs::File, mut bytes: &[u8], time: Duration) {
    let fd = pipe.as_raw_fd();
    // SAFETY: flag calls on an open descriptor.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    let deadline = Instant::now() + time;
    while !bytes.is_empty() {
        match pipe.write(bytes) {
            Ok(0) => return,
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let left = deadline.saturating_duration_since(Instant::now()).as_millis();
                let mut wait = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
                // SAFETY: one descriptor.
                if left == 0 || unsafe { libc::poll(&mut wait, 1, left.min(1000) as i32) } < 0 {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

#[derive(Default)]
struct State {
    pointer: Option<WlPointer>,
    /// The serial of the left button press, while it is down.
    press: Option<u32>,
    events: Vec<Event>,
    /// The running drag's source.
    source: Option<WlDataSource>,
    /// The offers the compositor made us (a selection, a drag over our own window); none is read.
    offers: Vec<WlDataOffer>,
}

impl State {
    fn end(&mut self, canceled: bool) {
        if let Some(source) = self.source.take() {
            source.destroy();
            self.events.push(Event::Finished { canceled });
        }
    }
}

struct Bound {
    display: usize,
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    manager: WlDataDeviceManager,
    device: WlDataDevice,
}

impl Bound {
    /// Handles the events winit's loop has read for this queue.
    fn dispatch(&mut self) {
        let _ = self.queue.dispatch_pending(&mut self.state);
    }
}

thread_local! {
    // Never dropped: the destructor would touch a display winit has freed by then.
    static BOUND: RefCell<Option<std::mem::ManuallyDrop<Bound>>> = const { RefCell::new(None) };
    static REFUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn bind(display: *mut std::ffi::c_void) -> Result<Bound, String> {
    // SAFETY: winit's display lives while the app's windows do; this connection only sends requests
    // on it and owns only its own queue.
    let conn = Connection::from_backend(unsafe { wayland_backend::client::Backend::from_foreign_display(display.cast()) });
    let error = |e: &dyn std::fmt::Display| format!("The Wayland compositor did not answer: {e}");
    let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| error(&e))?;
    let qh = queue.handle();
    let seat: WlSeat = globals.bind(&qh, 1..=5, ()).map_err(|e| error(&e))?;
    let manager: WlDataDeviceManager = globals.bind(&qh, 3..=3, ()).map_err(|e| error(&e))?;
    let device = manager.get_data_device(&seat, &qh, ());
    let mut state = State::default();
    // The seat's capabilities, so a pointer is asked for only where there is one.
    queue.roundtrip(&mut state).map_err(|e| error(&e))?;
    queue.roundtrip(&mut state).map_err(|e| error(&e))?;
    Ok(Bound { display: display as usize, conn, queue, state, manager, device })
}

/// Runs `f` on the binding for `display`, made on the first call.
fn bound<T>(display: *mut std::ffi::c_void, f: impl FnOnce(&mut Bound) -> T) -> Result<T, String> {
    BOUND.with_borrow_mut(|slot| {
        if slot.as_ref().is_none_or(|b| b.display != display as usize) {
            *slot = Some(std::mem::ManuallyDrop::new(bind(display)?));
        }
        let b = slot.as_mut().ok_or("not bound")?;
        b.dispatch();
        Ok(f(b))
    })
}

pub fn prepare(display: *mut std::ffi::c_void) {
    // A compositor without data devices is asked once, not on every look.
    if !REFUSED.get() && bound(display, |_| ()).is_err() {
        REFUSED.set(true);
    }
}

pub fn start(display: *mut std::ffi::c_void, surface: *mut std::ffi::c_void, payload: Payload) -> Result<(), StartError> {
    bound(display, |b| {
        let failed = |e: &dyn std::fmt::Display| StartError::Failed(format!("The window's Wayland surface could not be used: {e}"));
        let serial = b.state.press.ok_or(StartError::GestureGone)?;
        // SAFETY: winit's surface lives while its window does.
        let id = unsafe { wayland_backend::client::ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }.map_err(|e| failed(&e))?;
        let origin = WlSurface::from_id(&b.conn, id).map_err(|e| failed(&e))?;
        let qh = b.queue.handle();
        let formats = super::formats(&payload);
        let data: Arc<Vec<(String, Vec<u8>)>> = Arc::new(formats);
        let source = b.manager.create_data_source(&qh, data.clone());
        for (mime, _) in data.iter() {
            source.offer(mime.clone());
        }
        source.set_actions(match payload.operations {
            2 => DndAction::Move,
            3 => DndAction::Copy | DndAction::Move,
            _ => DndAction::Copy,
        });
        b.device.start_drag(Some(&source), &origin, None, serial);
        // The compositor takes the pointer: the release is not delivered to us.
        b.state.press = None;
        b.state.source = Some(source);
        b.conn.flush().map_err(|e| failed(&e))
    })
    // A compositor without data devices (or none that answers) cannot run a drag.
    .map_err(|_| StartError::Unsupported(Unsupported { feature: "Dragging out of the window", plural: false }))?
}

pub fn poll() -> Vec<Event> {
    BOUND.with_borrow_mut(|slot| {
        let Some(b) = slot.as_mut() else { return Vec::new() };
        b.dispatch();
        let _ = b.conn.flush();
        std::mem::take(&mut b.state.events)
    })
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlSeat, ()> for State {
    fn event(state: &mut Self, seat: &WlSeat, event: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = event
            && c.contains(Capability::Pointer)
            && state.pointer.is_none()
        {
            state.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(state: &mut Self, _: &WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_pointer::Event::Button { serial, button: BTN_LEFT, state: WEnum::Value(pressed), .. } = event {
            state.press = (pressed == ButtonState::Pressed).then_some(serial);
        }
    }
}

impl Dispatch<WlDataDeviceManager, ()> for State {
    fn event(_: &mut Self, _: &WlDataDeviceManager, _: <WlDataDeviceManager as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(state: &mut Self, _: &WlDataDevice, event: wl_data_device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        // Only the newest offer is still the compositor's; the older ones are let go.
        if let wl_data_device::Event::DataOffer { id } = event {
            while state.offers.len() > 2 {
                state.offers.remove(0).destroy();
            }
            state.offers.push(id);
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for State {
    fn event(_: &mut Self, _: &WlDataOffer, _: <WlDataOffer as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlDataSource, Arc<Vec<(String, Vec<u8>)>>> for State {
    fn event(state: &mut Self, source: &WlDataSource, event: wl_data_source::Event, data: &Arc<Vec<(String, Vec<u8>)>>, _: &Connection, _: &QueueHandle<Self>) {
        if state.source.as_ref() != Some(source) {
            return;
        }
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                let data = data.clone();
                // A slow reader must not hold up the window; past the bound the pipe just closes.
                write_on_thread(&WRITERS, move || {
                    if let Some((_, bytes)) = data.iter().find(|(m, _)| *m == mime_type) {
                        write_within(std::fs::File::from(fd), bytes, WRITE_TIME);
                    }
                });
            }
            wl_data_source::Event::DndDropPerformed => state.events.push(Event::Dropped),
            wl_data_source::Event::DndFinished => state.end(false),
            wl_data_source::Event::Cancelled => state.end(true),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn send_writers_are_bounded_and_give_up() {
        static BUSY: AtomicUsize = AtomicUsize::new(0);
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Arc::new(std::sync::Mutex::new(held));
        for _ in 0..MAX_WRITERS {
            let held = held.clone();
            assert!(write_on_thread(&BUSY, move || {
                let _ = held.lock().map(|h| h.recv());
            }));
        }
        assert!(!write_on_thread(&BUSY, || {}), "one past the bound is refused");
        drop(release);
        let began = Instant::now();
        while BUSY.load(Ordering::SeqCst) != 0 {
            assert!(began.elapsed() < Duration::from_secs(10), "slots come back");
            std::thread::sleep(Duration::from_millis(5));
        }
        // A reader that takes nothing is left after the time given.
        let (mut reader, writer) = std::io::pipe().unwrap();
        let began = Instant::now();
        write_within(std::fs::File::from(std::os::fd::OwnedFd::from(writer)), &vec![7; 1 << 20], Duration::from_millis(200));
        assert!(began.elapsed() < Duration::from_secs(10));
        let mut got = Vec::new();
        reader.read_to_end(&mut got).unwrap();
        assert!(!got.is_empty() && got.len() < 1 << 20);
    }
}
