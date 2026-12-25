//! Drags out of the window for a program that offers them (OSC 72 `t=o:x=1`): the person's drag over
//! a mouse-reporting pane is told to the program, which may answer with something to drag; the OS
//! drag then runs and its outcome goes back to the program.

use std::time::{Duration, Instant};

use super::*;
use crate::platform::drag::{Event, StartError};

/// How often a running OS drag is asked what happened.
const POLL: Duration = Duration::from_millis(30);

/// The one pointer's gesture and the one OS drag (app wide, not per window).
#[derive(Default)]
pub(super) struct KittyDrag {
    /// Where the button went down.
    from: (f32, f32),
    /// The pane told of this press's drag gesture.
    gesture: Option<PaneId>,
    /// The pane whose offer is being dragged; a drop back onto it is not read.
    source: Option<PaneId>,
    /// The drag ended; the drop events it left behind are handled first.
    ended: bool,
    /// The person was told that drops do not reach programs here.
    told_no_drops: bool,
}

impl KittyDrag {
    pub(super) fn source(&self) -> Option<PaneId> {
        self.source
    }
}

impl App {
    /// A button went down in a mouse-reporting pane.
    pub(super) fn kdnd_press(&mut self, at: (f32, f32)) {
        self.kdnd_release();
        self.kdnd.from = at;
    }

    /// The button came up with no OS drag.
    pub(super) fn kdnd_release(&mut self) {
        if let Some(p) = self.kdnd.gesture.take().and_then(|id| self.panes.get_mut(&id)) {
            p.own_mut().dnd.gesture_ended();
        }
    }

    /// The left button moved in a mouse-reporting pane: past the threshold, once a press and
    /// without Alt, a program that offers drags is told where it began (`PTYMouseHandler.m:857`).
    pub(super) fn kdnd_motion(&mut self, id: PaneId, x: f32, y: f32) {
        if self.kdnd.gesture.is_some() || self.pointer_mods().alt || !selection_ui::drag_threshold_met(self.kdnd.from, (x, y), self.scale()) {
            return;
        }
        let Some(rect) = self.pane_rect(id) else { return };
        let (col, row, _) = self.cell_at(id, rect, x, y);
        let inner = self.text_rect(id, rect);
        let px = ((x - inner.x).max(0.0) as i64, (y - inner.y).max(0.0) as i64);
        let Some(p) = self.panes.get_mut(&id) else { return };
        let replies = {
            let mut own = p.own_mut();
            if !own.trusted || !own.dnd.offering() {
                return;
            }
            own.dnd.gesture((i64::from(col), i64::from(row)), px)
        };
        self.kdnd.gesture = Some(id);
        Self::dnd_send(p, replies);
    }

    /// Starts the drag a program is ready with and reports the running one. Returns when to look
    /// again.
    pub(super) fn kdnd_pump(&mut self) -> Option<Instant> {
        if std::mem::take(&mut self.kdnd.ended) {
            self.kdnd.source = None;
        }
        let mut ready = None;
        let mut offering = None;
        let mut accepting = false;
        for p in self.panes.values() {
            let own = p.own();
            accepting |= own.dnd_accepting();
            if own.trusted && own.dnd.offering() {
                offering = Some(p.id);
                if own.dnd.drag_ready() {
                    ready = Some(p.id);
                }
            }
        }
        if let Some(window) = offering.and(self.gpu.as_ref()).map(|g| g.window.clone()) {
            crate::platform::drag::prepare(&window);
        }
        if accepting && !self.kdnd.told_no_drops {
            self.kdnd_tell_no_drops();
        }
        if self.kdnd.source.is_none()
            && let Some(id) = ready
        {
            self.kdnd_start(id);
        }
        // Asked on every look: Wayland's queue fills with pointer events whether or not a drag runs.
        let events = crate::platform::drag::poll();
        let source = self.kdnd.source?;
        for event in events {
            self.kdnd.ended |= matches!(event, Event::Finished { .. });
            if let Some(p) = self.panes.get_mut(&source) {
                let replies = p.own_mut().dnd.drag_event(event);
                Self::dnd_send(p, replies);
            }
        }
        Some(Instant::now() + if self.kdnd.ended { Duration::ZERO } else { POLL })
    }

    /// A program registered for drops where none can arrive: said once.
    fn kdnd_tell_no_drops(&mut self) {
        let Some(window) = self.gpu.as_ref().map(|g| g.window.clone()) else { return };
        self.kdnd.told_no_drops = true;
        if let Err(u) = crate::platform::drag::drops(&window) {
            crate::dlog!("{} {} not available on {} yet", u.feature, u.verb(), crate::platform::OS_NAME);
            self.banners.set("drop-in", u.to_string());
            self.redraw();
        }
    }

    fn kdnd_start(&mut self, id: PaneId) {
        self.enter_pane_window(id);
        let remote = self.remote_text(id);
        let Some(window) = self.gpu.as_ref().map(|g| g.window.clone()) else { return };
        let Some(p) = self.panes.get_mut(&id) else { return };
        let taken = p.own_mut().dnd.take_drag(remote);
        let payload = match taken {
            None => return,
            Some(Err(reply)) => return Self::dnd_send(p, vec![reply]),
            Some(Ok(payload)) => payload,
        };
        let started = crate::platform::drag::start(&window, payload);
        match &started {
            Err(StartError::Unsupported(u)) => {
                crate::dlog!("{} {} not available on {} yet", u.feature, u.verb(), crate::platform::OS_NAME);
                self.banners.set("drag-out", u.to_string());
            }
            Err(StartError::Failed(why)) => {
                crate::dlog!("kitty drag did not start: {}", crate::dlog::private(why));
                self.banners.set("drag-out", format!("The drag could not start: {why}"));
            }
            Err(StartError::GestureGone) | Ok(()) => {}
        }
        let ok = started.is_ok();
        let Some(p) = self.panes.get_mut(&id) else { return };
        // Sent before the drag runs: on Windows it holds this thread until the drop.
        let replies = p.own_mut().dnd.drag_started(started);
        Self::dnd_send(p, replies);
        if ok {
            self.kdnd.source = Some(id);
            self.kdnd.gesture = None;
            self.kdnd_swallowed_release(id);
        }
    }

    /// The OS drag owns the pointer, so the button's release never arrives: the program is told of
    /// it now (`PTYMouseHandler.m:1420`).
    fn kdnd_swallowed_release(&mut self, id: PaneId) {
        if !matches!(self.drag, Drag::App { pane, button: Button::Left, .. } if pane == id) {
            return;
        }
        self.drag = Drag::None;
        let (x, y) = self.cursor;
        if let Some(rect) = self.pane_rect(id) {
            let (col, row) = self.report_cell(id, rect, x, y);
            let modes = self.modes(id);
            let ev = mouse::report_event(Button::Left, mouse::Action::Release, self.mods, col, row);
            if let Some(bytes) = mouse::encode(modes, ev) {
                self.write_mouse_report(id, &bytes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// The wiring: a press records its point, motion offers the gesture, the release ends it, a
    /// drop onto the dragging pane is not read, and the pump runs after the parsed output.
    #[test]
    fn a_program_drag_is_wired_through_the_app() {
        let app = include_str!("mod.rs");
        assert!(app.contains("self.kdnd_press((x, y));"));
        assert!(app.contains("self.kdnd_motion(pane, x, y);"));
        assert!(app.contains("self.kdnd_release();"));
        assert!(app.find("self.pump_panes(event_loop);").unwrap() < app.find("let kdnd_due = self.kdnd_pump();").unwrap());
        assert!(app.contains("kdnd_due, sel_scroll_due, "), "a running drag wakes the loop");
        assert!(include_str!("emu_ui.rs").contains("self.kdnd.source() == Some(pane)"));
    }

    /// R-F2b: the log lines are `Unsupported`'s own text, which picks "is" or "are".
    #[test]
    fn unsupported_drags_log_the_unsupported_text() {
        let src = include_str!("kitty_drag_ui.rs");
        let code = &src[..src.find("#[cfg(test)]").unwrap()];
        assert!(!code.contains(concat!("is not available", " on")), "a hard-coded verb");
        assert_eq!(code.matches("u.feature, u.verb(), crate::platform::OS_NAME").count(), 2);
    }
}
