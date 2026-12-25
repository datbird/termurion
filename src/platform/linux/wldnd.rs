//! Wayland's drag source. `wl_data_device.start_drag` needs the serial of the button press, so a
//! pointer of our own is bound on winit's display before any press (`prepare`); the queue's events
//! are read by winit's loop and handled here on each look.

use std::cell::RefCell;
use std::io::Write;
use std::sync::Arc;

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
                // A slow reader must not hold up the window.
                std::thread::spawn(move || {
                    if let Some((_, bytes)) = data.iter().find(|(m, _)| *m == mime_type) {
                        let _ = std::fs::File::from(fd).write_all(bytes);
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
