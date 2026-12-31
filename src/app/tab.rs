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
    /// Sessions that became their tab's focused one: `tab.currentSession.*` moved with them.
    static MOVE_NOTES: RefCell<Vec<PaneId>> = const { RefCell::new(Vec::new()) };
    /// A flush is running: one asked for inside it (the requests it acts on end with one) waits.
    static FLUSHING: Cell<bool> = const { Cell::new(false) };
    /// Rounds run this loop turn, and whether a chain that outran them was logged.
    static ROUNDS: Cell<u32> = const { Cell::new(0) };
    static CAPPED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn set_watched(on: bool) {
    WATCHED.with(|w| w.set(on));
    if !on {
        FOCUS_NOTES.with(|n| n.borrow_mut().clear());
        JOIN_NOTES.with(|n| n.borrow_mut().clear());
        MOVE_NOTES.with(|n| n.borrow_mut().clear());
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

fn note_moved(pane: PaneId) {
    if WATCHED.with(Cell::get) {
        MOVE_NOTES.with(|n| {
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

/// What was noted since the last call.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Notes {
    pub(super) changed: Vec<PaneId>,
    pub(super) joined: Vec<PaneId>,
    /// Sessions the focus moved to.
    pub(super) moved: Vec<PaneId>,
}

pub(super) fn take_notes() -> Notes {
    let take = |n: &RefCell<Vec<PaneId>>| std::mem::take(&mut *n.borrow_mut());
    Notes { changed: FOCUS_NOTES.with(take), joined: JOIN_NOTES.with(take), moved: MOVE_NOTES.with(take) }
}

/// Whether anything is noted (one thread-local read).
pub(super) fn has_notes() -> bool {
    let any = |n: &RefCell<Vec<PaneId>>| !n.borrow().is_empty();
    WATCHED.with(Cell::get) && (FOCUS_NOTES.with(any) || JOIN_NOTES.with(any) || MOVE_NOTES.with(any))
}

/// Rounds of tab-variable checks one loop turn runs. A trigger that feeds itself (Set Title
/// on `tab.title`) goes on at the next turn, which only something else wakes.
pub(super) const ROUNDS_PER_TURN: u32 = 4;

/// Runs `round` with what was noted, again while its own work notes more, up to the turn's
/// budget. Never nests: a flush asked for inside a round returns at once and its notes are
/// taken by the next round, so recursion cannot happen. What is left waits for a later turn.
pub(super) fn flush(mut round: impl FnMut(Notes)) {
    if FLUSHING.with(Cell::get) || !has_notes() {
        return;
    }
    struct Running;
    impl Drop for Running {
        fn drop(&mut self) {
            FLUSHING.with(|f| f.set(false));
        }
    }
    FLUSHING.with(|f| f.set(true));
    let _running = Running;
    while has_notes() && ROUNDS.with(Cell::get) < ROUNDS_PER_TURN {
        ROUNDS.with(|r| r.set(r.get() + 1));
        round(take_notes());
    }
    let waiting = has_notes();
    if waiting && !CAPPED.with(Cell::get) {
        crate::rlog!("Variable Changed triggers on tab variables keep changing them; running {} rounds per event loop turn", ROUNDS_PER_TURN);
    }
    CAPPED.with(|c| c.set(waiting));
}

/// A new loop turn: the round budget starts over.
pub(super) fn new_turn() {
    ROUNDS.with(|r| r.set(0));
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
    /// When this tab was last the selected tab, for the Control-Tab switcher's "Last seen" text.
    pub(super) last_selected: Option<std::time::Instant>,
    /// Floating panes above the tiled layout (empty for normal tabs).
    pub(super) floats: crate::floating::Floats,
    /// Last container size used to lay out floats (None when no floats exist).
    pub(super) last_float_area: Option<(f32, f32)>,
    /// Floating pane leaves from tmux's JSON v2 layout (positioned by `place_tmux_floats`).
    pub(super) tmux_floats: Vec<crate::tmux_layout::FloatingLeaf>,
}

impl Tab {
    /// A tab with no title, not pinned and in no group. Its session joined it.
    pub(super) fn new(id: u64, layout: Layout, focused: PaneId) -> Tab {
        note_joined(focused);
        Tab {
            id,
            layout,
            focused,
            zoomed: None,
            title: None,
            pinned: false,
            group: None,
            tmux_node: None,
            last_selected: None,
            floats: crate::floating::Floats::default(),
            last_float_area: None,
            tmux_floats: Vec::new(),
        }
    }

    /// The same, with Edit Tab Title's text.
    pub(super) fn titled(id: u64, layout: Layout, focused: PaneId, title: Option<String>) -> Tab {
        Tab { title, ..Tab::new(id, layout, focused) }
    }

    pub(super) fn focused(&self) -> PaneId {
        self.focused
    }

    /// The one way the focused session changes. Focus entering a hidden float unhides floats.
    pub(super) fn set_focused(&mut self, pane: PaneId) {
        if self.floats.hidden && self.floats.contains(pane) {
            self.floats.hidden = false;
        }
        if self.focused != pane {
            self.focused = pane;
            note_moved(pane);
        }
    }

    /// Whether this tab is a floats-only tmux tab (`tmux_node` holds no tiled panes).
    pub(super) fn tmux_floats_only(&self) -> bool {
        self.tmux_node.as_ref().is_some_and(crate::tmux_layout::is_floats_only)
    }

    /// Whether this tab belongs to tmux.
    pub(super) fn is_tmux_tab(&self) -> bool {
        self.tmux_node.is_some()
    }

    /// The maximized tiled pane. None while a zoomed tmux float covers the tiled panes, which
    /// stay as they are behind it.
    pub(super) fn tiled_zoom(&self) -> Option<PaneId> {
        self.zoomed.filter(|z| !self.floats.contains(*z))
    }

    /// Every pane in the tab: tiled panes first, then floating panes back-to-front.
    pub(super) fn all_panes(&self) -> Vec<PaneId> {
        if self.tmux_floats_only() {
            return self.floats.panes().collect();
        }
        let mut panes = self.layout.panes();
        if !self.floats.is_empty() {
            panes.extend(self.floats.panes());
        }
        panes
    }

    /// Total number of panes (tiled + floating).
    pub(super) fn pane_count(&self) -> usize {
        if self.tmux_floats_only() {
            self.floats.list.len()
        } else {
            self.layout.pane_count() + self.floats.list.len()
        }
    }

    /// Whether `pane` is in this tab (tiled or floating), without allocating.
    pub(super) fn has_pane(&self, pane: PaneId) -> bool {
        (!self.tmux_floats_only() && self.layout.any_pane(&|p| p == pane)) || self.floats.contains(pane)
    }

    /// Whether any pane (tiled or floating) satisfies `f`, without allocating.
    pub(super) fn any_pane(&self, f: &dyn Fn(PaneId) -> bool) -> bool {
        (!self.tmux_floats_only() && self.layout.any_pane(f)) || self.floats.list.iter().any(|fl| f(fl.pane))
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
