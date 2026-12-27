//! Orca and other AT-SPI clients read the panes through AccessKit's Unix adapter: one adapter per
//! window, fed the tree `a11y_text` builds. The adapter's handlers run on its own thread and only
//! post (an Attach when a screen reader turns up) or flip an atomic.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use accesskit::{ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, Rect, TreeUpdate};
use accesskit_unix::Adapter as AtSpi;

use super::super::Unsupported;
use super::super::a11y::{Request, WindowSnapshot, deliver, mark_reading, readers};
use crate::a11y_text::{Speech, route};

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

/// The last published snapshot, read by the action handler on the adapter's thread (never under
/// the host's own lock, which is held while the adapter is updated).
type Shown = Arc<Mutex<Arc<WindowSnapshot>>>;

/// A client's action goes to the window thread as the request the Windows provider sends.
struct Actions {
    shown: Shown,
    send: Sink,
}

impl ActionHandler for Actions {
    fn do_action(&mut self, request: ActionRequest) {
        let snap = self.shown.lock().unwrap_or_else(|e| e.into_inner()).clone();
        deliver(&*self.send, route(&snap, &request));
    }
}

struct Inner {
    adapter: AtSpi,
    speech: Speech,
    focused: Option<bool>,
    rect: Option<(i32, i32, i32, i32)>,
}

/// The tree of one window.
pub struct Host {
    inner: Mutex<Inner>,
    active: Arc<AtomicBool>,
    shown: Shown,
}

impl Host {
    pub fn install(_view: isize, send: Box<dyn Fn(Request) + Send + Sync>) -> Result<Host, String> {
        let send: Sink = Arc::from(send);
        let active = Arc::new(AtomicBool::new(false));
        let shown = Shown::default();
        let actions = Actions { shown: shown.clone(), send: send.clone() };
        let adapter = AtSpi::new(Activation { send, active: active.clone() }, actions, Deactivation { active: active.clone() });
        Ok(Host { inner: Mutex::new(Inner { adapter, speech: Speech::default(), focused: None, rect: None }), active, shown })
    }

    fn with(&self, f: impl FnOnce(&mut Inner)) {
        f(&mut self.inner.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub fn publish(&self, snap: WindowSnapshot) {
        let reading = self.active.load(std::sync::atomic::Ordering::SeqCst);
        self.with(|i| {
            i.speech.set_reading(reading);
            i.speech.publish(snap);
            *self.shown.lock().unwrap_or_else(|e| e.into_inner()) = i.speech.snapshot();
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
    pub fn raise_focus(&self, _pane: u64) -> bool {
        true
    }

    /// A screen reader reads some window.
    /// Whether a client may still read this window. AccessKit's adapters build only on request,
    /// so a window here is never dropped from the asked set.
    pub fn has_clients(&self, _quiet: std::time::Duration) -> bool {
        true
    }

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

    /// Every action AT-SPI can send reaches the window thread as a request, or as the Unsupported
    /// text, never nowhere.
    #[test]
    fn linux_actions_are_routed() {
        let got: Arc<Mutex<Vec<Request>>> = Arc::default();
        let g = got.clone();
        let shown = Shown::default();
        *shown.lock().unwrap() = Arc::new(crate::a11y_text::sample_window());
        let mut a = Actions { shown, send: Arc::new(move |r| g.lock().unwrap().push(r)) };
        for r in crate::a11y_text::sample_requests() {
            a.do_action(r);
        }
        assert_eq!(*got.lock().unwrap(), crate::a11y_text::sample_routes());
    }
}
