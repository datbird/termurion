//! Orca and other AT-SPI clients read the panes through AccessKit's Unix adapter: one adapter per
//! window, fed the tree `a11y_text` builds. The adapter's handlers run on its own thread and only
//! post (an Attach when a screen reader turns up) or flip an atomic.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use accesskit::{ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, Rect, TreeUpdate};
use accesskit_unix::Adapter;

use super::super::Unsupported;
use super::super::a11y::{Request, WindowSnapshot, mark_reading, readers};
use crate::a11y_text::Speech;

pub fn available() -> Result<(), Unsupported> {
    Ok(())
}

type Sink = Arc<dyn Fn(Request) + Send + Sync>;

struct Activation {
    send: Sink,
    active: Arc<AtomicBool>,
}

impl ActivationHandler for Activation {
    /// The tree is built on the window thread: say a reader is here and let the next publish
    /// bring the whole tree.
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        mark_reading(&self.active, true);
        (self.send)(Request::Attach);
        None
    }
}

struct Deactivation {
    active: Arc<AtomicBool>,
}

impl DeactivationHandler for Deactivation {
    fn deactivate_accessibility(&mut self) {
        mark_reading(&self.active, false);
    }
}

/// Clients read; nothing they ask changes Termurion yet.
struct Actions;

impl ActionHandler for Actions {
    fn do_action(&mut self, _request: ActionRequest) {}
}

struct Inner {
    adapter: Adapter,
    speech: Speech,
    focused: Option<bool>,
    rect: Option<(i32, i32, i32, i32)>,
}

/// The tree of one window.
pub struct Host {
    inner: Mutex<Inner>,
    active: Arc<AtomicBool>,
}

impl Host {
    pub fn install(_view: isize, send: Box<dyn Fn(Request) + Send + Sync>) -> Result<Host, String> {
        let send: Sink = Arc::from(send);
        let active = Arc::new(AtomicBool::new(false));
        let adapter = Adapter::new(Activation { send, active: active.clone() }, Actions, Deactivation { active: active.clone() });
        Ok(Host { inner: Mutex::new(Inner { adapter, speech: Speech::default(), focused: None, rect: None }), active })
    }

    fn with(&self, f: impl FnOnce(&mut Inner)) {
        f(&mut self.inner.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub fn publish(&self, snap: WindowSnapshot) {
        let reading = self.active.load(std::sync::atomic::Ordering::SeqCst);
        self.with(|i| {
            i.speech.set_reading(reading);
            i.speech.publish(snap);
            let focused = i.speech.focused();
            if i.focused != Some(focused) {
                i.focused = Some(focused);
                i.adapter.update_window_focus_state(focused);
            }
            let r = i.speech.rect();
            if i.rect != Some(r) {
                i.rect = Some(r);
                // Only X11 lets a client read the window's place; the inner rectangle stands for both.
                let b = Rect::new(f64::from(r.0), f64::from(r.1), f64::from(r.2), f64::from(r.3));
                i.adapter.set_root_window_bounds(b, b);
            }
            let Inner { adapter, speech, .. } = i;
            adapter.update_if_active(|| speech.tree());
        });
    }

    pub fn raise(&self, pane: u64, e: &crate::access::Event) {
        let reading = self.active.load(std::sync::atomic::Ordering::SeqCst);
        self.with(|i| {
            i.speech.set_reading(reading);
            if i.speech.raise(pane, e) {
                let Inner { adapter, speech, .. } = i;
                adapter.update_if_active(|| speech.tree());
            }
        });
    }

    /// The focus is part of every published tree.
    pub fn raise_focus(&self, _pane: u64) {}

    /// A screen reader reads some window.
    pub fn listening() -> bool {
        readers() > 0
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        mark_reading(&self.active, false);
    }
}

/// Each adapter leaves the bus when its window's host is dropped.
pub fn disconnect_all() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_a11y_is_available() {
        assert!(available().is_ok());
    }
}
