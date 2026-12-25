//! OLE drags. `DoDragDrop` blocks in a modal loop, so `start` only takes the offer and `poll` runs
//! the drag, after the program has been told it started.

use std::cell::RefCell;

use winit::window::Window;

use super::super::Unsupported;
use super::super::drag::{Event, Payload, StartError};

thread_local! {
    static PENDING: RefCell<Option<Payload>> = const { RefCell::new(None) };
}

pub fn drag_text(text: &str) -> Result<bool, Unsupported> {
    Ok(crate::dragtext_win::drag_text(text))
}

/// Windows asks for the screen pointer instead (`platform::window::cursor_pos`).
pub fn pointer_in(_window: &Window) -> Option<(f32, f32)> {
    None
}

pub fn drops(_window: &Window) -> Result<(), Unsupported> {
    Ok(())
}

pub fn prepare(_window: &Window) {}

pub fn start(_window: &Window, payload: Payload) -> Result<(), StartError> {
    let (swapped, left, right) = super::keys::mouse_buttons();
    if !(if swapped { right } else { left }) {
        return Err(StartError::GestureGone);
    }
    PENDING.set(Some(payload));
    Ok(())
}

pub fn poll() -> Vec<Event> {
    let Some(payload) = PENDING.take() else { return Vec::new() };
    if crate::dragtext_win::drag_payload(&payload) {
        vec![Event::Dropped, Event::Finished { canceled: false }]
    } else {
        vec![Event::Finished { canceled: true }]
    }
}
