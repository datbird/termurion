//! A tab: its layout and the session in front. The focused session is private so that every
//! change of it passes one setter, which tells the tab-variable check (`tab_vars_app`): a
//! tab's `tab.currentSession.*` and `tab.title` follow it. A session joining a tab goes through
//! `Tab::join` or `Tab::new` for the same reason.

use std::cell::{Cell, RefCell};

use crate::layout::{Axis, Layout, PaneId};

thread_local! {
    /// Set while some session's triggers watch a tab variable (`tab_vars_app`); until then the
    /// notes below cost one test.
    static WATCHED: Cell<bool> = const { Cell::new(false) };
    /// Sessions whose tab's focus changed, and sessions that joined a tab, since the app last
    /// looked (once per request batch and per loop turn).
    static FOCUS_NOTES: RefCell<Vec<PaneId>> = const { RefCell::new(Vec::new()) };
    static JOIN_NOTES: RefCell<Vec<PaneId>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn set_watched(on: bool) {
    WATCHED.with(|w| w.set(on));
    if !on {
        FOCUS_NOTES.with(|n| n.borrow_mut().clear());
        JOIN_NOTES.with(|n| n.borrow_mut().clear());
    }
}

/// A tab variable's source changed for the tab holding `pane` (a title, the focus).
pub(super) fn note_changed(pane: PaneId) {
    if WATCHED.with(Cell::get) {
        FOCUS_NOTES.with(|n| {
            let mut n = n.borrow_mut();
            if !n.contains(&pane) {
                n.push(pane);
            }
        });
    }
}

fn note_joined(pane: PaneId) {
    if WATCHED.with(Cell::get) {
        JOIN_NOTES.with(|n| n.borrow_mut().push(pane));
    }
}

/// What was noted since the last call: (changed, joined).
pub(super) fn take_notes() -> (Vec<PaneId>, Vec<PaneId>) {
    (FOCUS_NOTES.with(|n| std::mem::take(&mut *n.borrow_mut())), JOIN_NOTES.with(|n| std::mem::take(&mut *n.borrow_mut())))
}

/// Whether anything is noted (one thread-local read).
pub(super) fn has_notes() -> bool {
    WATCHED.with(Cell::get) && (FOCUS_NOTES.with(|n| !n.borrow().is_empty()) || JOIN_NOTES.with(|n| !n.borrow().is_empty()))
}

#[derive(Clone)]
pub(in crate::app) struct Tab {
    /// Stable across moves, for the most-recently-used order.
    pub(super) id: u64,
    pub(super) layout: Layout,
    focused: PaneId,
    /// Maximize Active Pane: this pane fills the tab.
    pub(super) zoomed: Option<PaneId>,
    /// Edit Tab Title's text, instead of the session title.
    pub(super) title: Option<String>,
    /// Pinned tabs stay at the front of the bar (`PTS:355-416`).
    pub(super) pinned: bool,
    /// The tab's group; its definition rides every member (`TABH:99-115`).
    pub(super) group: Option<crate::tab_groups::TabGroup>,
    /// A tmux tab's window layout as tmux last sent it: what the tab draws at when it is smaller
    /// than the area (the filler fills the rest, 13u Task 10).
    pub(super) tmux_node: Option<crate::tmux_layout::Node>,
}

impl Tab {
    /// A tab with no title, not pinned and in no group. Its session joined it.
    pub(super) fn new(id: u64, layout: Layout, focused: PaneId) -> Tab {
        note_joined(focused);
        Tab { id, layout, focused, zoomed: None, title: None, pinned: false, group: None, tmux_node: None }
    }

    /// The same, with Edit Tab Title's text.
    pub(super) fn titled(id: u64, layout: Layout, focused: PaneId, title: Option<String>) -> Tab {
        Tab { title, ..Tab::new(id, layout, focused) }
    }

    pub(super) fn focused(&self) -> PaneId {
        self.focused
    }

    /// The one way the focused session changes.
    pub(super) fn set_focused(&mut self, pane: PaneId) {
        if self.focused != pane {
            self.focused = pane;
            note_changed(pane);
        }
    }

    /// Puts `new` beside `target` in the layout: the one way a session joins an existing tab.
    pub(super) fn join(&mut self, target: PaneId, axis: Axis, new: PaneId) -> bool {
        let joined = self.layout.split(target, axis, new);
        if joined {
            note_joined(new);
        }
        joined
    }

    /// As `join`, beside `target` with a share of its room (a workgroup's session).
    pub(super) fn join_at(&mut self, target: PaneId, axis: Axis, new: PaneId, before: bool, fraction: f32) -> bool {
        let joined = self.layout.split_at(target, axis, new, before, fraction);
        if joined {
            note_joined(new);
        }
        joined
    }
}
