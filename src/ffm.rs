//! Focus Follows Mouse decisions (iTerm2's PaneFocusFollowsMouse): what the pointer moving onto
//! a pane, or onto a field inside it, should focus. Pure and cheap: it runs on every pointer move
//! with the setting on, so it holds no allocation and no work beyond a few compares.
//!
//! By default focus moves only between panes. Entering a pane restores whatever had focus in it
//! last, and moving within a pane changes nothing. With "FFM Including Subviews" focus also
//! follows the pointer onto the find bar and the composer, and back onto the terminal.

use crate::layout::PaneId;

/// The global setting that lets focus follow onto fields in a pane.
pub const SUBVIEWS_KEY: &str = "FFM Including Subviews";

/// What in a pane has the keyboard, or is under the pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    /// Nothing that takes focus is under the pointer (a title bar, a toast), or the pane's
    /// own last focus is wanted.
    #[default]
    Nothing,
    Terminal,
    Find,
    Composer,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Target {
    /// None: the pointer is not over a pane.
    pub pane: Option<PaneId>,
    pub view: View,
}

impl Target {
    pub fn new(pane: PaneId, view: View) -> Target {
        Target { pane: Some(pane), view }
    }
}

/// The target to focus, or None to leave focus alone. A returned `View::Nothing` means the pane's
/// last focus (`Memory::recall`).
///
/// - A button held (a drag) never switches, so a drag that drifts into another pane finishes
///   where it started.
/// - A pointer that has not moved never takes focus.
/// - Entering a pane focuses the view under the pointer when subviews count, else the pane's
///   last focus.
/// - Within a pane only a move onto another view counts, and only with subviews on.
pub fn decide(prev: Target, now: Target, include_views: bool, dragging: bool, still: bool) -> Option<Target> {
    if dragging || still {
        return None;
    }
    let pane = now.pane?;
    if prev.pane != now.pane {
        let view = if include_views { now.view } else { View::Nothing };
        return Some(Target::new(pane, view));
    }
    (include_views && now.view != View::Nothing && now.view != prev.view).then_some(now)
}

/// The most panes whose last focus is kept; the oldest goes first.
const REMEMBERED: usize = 64;

/// What had focus in each pane when the pointer left it.
#[derive(Debug, Default)]
pub struct Memory {
    seen: Vec<(PaneId, View)>,
}

impl Memory {
    pub fn remember(&mut self, pane: PaneId, view: View) {
        if let Some(e) = self.seen.iter_mut().find(|(p, _)| *p == pane) {
            e.1 = view;
            return;
        }
        if self.seen.len() == REMEMBERED {
            self.seen.remove(0);
        }
        self.seen.push((pane, view));
    }

    /// Drops what is kept for the pane.
    pub fn forget(&mut self, pane: PaneId) {
        self.seen.retain(|(p, _)| *p != pane);
    }

    /// The pane's last focus; the terminal when nothing is kept.
    pub fn recall(&self, pane: PaneId) -> View {
        self.seen.iter().find(|(p, _)| *p == pane).map_or(View::Terminal, |e| e.1)
    }
}

/// What to focus when entering a pane for its last focus: what has the keyboard in it now (a
/// find bar keeps it when the pane was left by a click or the keyboard), else what the pointer
/// remembers from leaving it (a composer lets go when its pane loses focus).
pub fn last_focus(live: View, remembered: View) -> View {
    if live == View::Terminal || live == View::Nothing { remembered } else { live }
}

/// Resolves which view in `target.pane` should take focus on an FFM transition, clearing any
/// stale remembered view for `target.pane` on every entry (including concrete-view entries so a
/// later click-leave and overlay re-enter never recalls a stale composer focus). Returns `None`
/// when `target.view == View::Nothing` over the already-focused pane.
pub fn resolve_entry(target: Target, focused: Option<PaneId>, live: View, memory: &mut Memory) -> Option<View> {
    let id = target.pane?;
    match target.view {
        View::Nothing if focused == Some(id) => None,
        View::Nothing => {
            let view = last_focus(live, memory.recall(id));
            memory.forget(id);
            Some(view)
        }
        v => {
            memory.forget(id);
            Some(v)
        }
    }
}

/// What focus follows mouse remembers between moves.
#[derive(Debug, Default)]
pub struct State {
    /// Where the pointer was last known to be.
    pub prev: Target,
    pub at: Option<(f32, f32)>,
    pub memory: Memory,
    /// A pane the pointer entered while a dialog kept focus from following it.
    pub blocked: Option<PaneId>,
    /// Pointer location where FFM froze after a layout or non-mouse focus change.
    pub frozen_at: Option<(f32, f32)>,
    /// True after `freeze` until post-layout `rebaseline` settles `prev`.
    pub needs_rebaseline: bool,
}

impl State {
    /// Freezes FFM at `at` until the pointer moves elsewhere, queueing a post-layout rebaseline.
    pub fn freeze(&mut self, at: Option<(f32, f32)>) {
        self.frozen_at = at;
        self.needs_rebaseline = true;
    }

    /// Rebaselines `prev` and `at` after layout settles if the pointer is still frozen at `at`.
    pub fn rebaseline(&mut self, target: Target, at: Option<(f32, f32)>) {
        self.needs_rebaseline = false;
        if self.frozen_at == at {
            self.prev = target;
            self.at = at;
        }
    }

    /// Returns true while the pointer remains at `frozen_at`, updating `prev` and `at` without moving focus.
    pub fn check_frozen(&mut self, at: (f32, f32), now: Target) -> bool {
        if self.frozen_at == Some(at) {
            self.prev = now;
            self.at = Some(at);
            true
        } else {
            self.frozen_at = None;
            self.needs_rebaseline = false;
            false
        }
    }

    /// True if FFM is currently frozen at `at`.
    pub fn is_frozen_at(&self, at: (f32, f32)) -> bool {
        self.frozen_at == Some(at)
    }
}

/// A dialog ended: the pane the pointer entered meanwhile gets focus if the pointer is still in
/// it and it is not already focused.
pub fn after_sheet(blocked: Option<PaneId>, under_pointer: Option<PaneId>, focused: Option<PaneId>) -> Option<PaneId> {
    let b = blocked?;
    (under_pointer == Some(b) && focused != Some(b)).then_some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(pane: PaneId, view: View) -> Target {
        Target::new(pane, view)
    }

    #[test]
    fn moving_within_a_pane_changes_nothing() {
        assert_eq!(decide(t(1, View::Terminal), t(1, View::Terminal), false, false, false), None);
        // Onto the find bar, with subviews off: the field is left alone.
        assert_eq!(decide(t(1, View::Terminal), t(1, View::Find), false, false, false), None);
        assert_eq!(decide(t(1, View::Find), t(1, View::Terminal), false, false, false), None);
        // A pointer that rests on a field never takes focus either.
        assert_eq!(decide(t(1, View::Terminal), t(2, View::Terminal), true, false, true), None);
        assert_eq!(decide(t(1, View::Terminal), Target::default(), true, false, false), None);
    }

    #[test]
    fn entering_a_pane_restores_its_last_focus() {
        let mut m = Memory::default();
        m.remember(2, View::Find);
        // Subviews off: whatever is under the pointer, the pane's last focus is wanted.
        for over in [View::Terminal, View::Find, View::Composer, View::Nothing] {
            let go = decide(t(1, View::Terminal), t(2, over), false, false, false).unwrap();
            assert_eq!((go.pane, go.view), (Some(2), View::Nothing));
            assert_eq!(m.recall(2), View::Find);
        }
        // A pane not seen before falls back to the terminal, and a later change replaces it.
        assert_eq!(m.recall(9), View::Terminal);
        m.remember(2, View::Composer);
        assert_eq!(m.recall(2), View::Composer);
        // With subviews on, entering over something that takes focus focuses that.
        assert_eq!(decide(t(1, View::Terminal), t(2, View::Composer), true, false, false), Some(t(2, View::Composer)));
        // Over something that does not, the last focus is wanted again.
        assert_eq!(decide(t(1, View::Terminal), t(2, View::Nothing), true, false, false), Some(t(2, View::Nothing)));
        // Memory is bounded.
        for p in 0..200 {
            m.remember(p, View::Find);
        }
        assert!(m.seen.len() <= REMEMBERED);
    }

    #[test]
    fn a_pane_left_by_click_with_its_find_bar_focused_gets_it_back() {
        let m = Memory::default();
        // Left by a click: the pointer remembers nothing, but the find bar still types.
        assert_eq!(last_focus(View::Find, m.recall(2)), View::Find);
        // A composer let go when focus moved: the pointer's memory brings it back.
        let mut m = Memory::default();
        m.remember(2, View::Composer);
        assert_eq!(last_focus(View::Terminal, m.recall(2)), View::Composer);
        // A stale entry never beats what the pane has now, and a forgotten one is the terminal.
        assert_eq!(last_focus(View::Find, m.recall(2)), View::Find);
        m.forget(2);
        assert_eq!(last_focus(View::Terminal, m.recall(2)), View::Terminal);
        // The app asks the pane first through `resolve_entry`.
        let ui = include_str!("app/mouse_ui.rs");
        let go = &ui[ui.find("fn ffm_go").unwrap()..];
        assert!(go[..go.find("fn ffm_sheet_ended").unwrap()].contains("crate::ffm::resolve_entry(t, focused, self.ffm_current_view(id), &mut self.ffm.memory)"));
    }

    #[test]
    fn terminal_reentry_forgets_remembered_composer_before_click_leave() {
        let mut mem = Memory::default();
        let mut prev = t(2, View::Composer);
        // 1. FFM leaves pane 2 (composer had focus) to pane 1 -> remembers Composer for pane 2.
        let go = decide(prev, t(1, View::Terminal), true, false, false).unwrap();
        assert_eq!(go, t(1, View::Terminal));
        mem.remember(2, View::Composer);
        prev = t(1, View::Terminal);
        // 2. FFM re-enters pane 2 over the terminal (concrete View::Terminal): memory must be
        // forgotten so a later click-leave does not leave stale Composer memory behind.
        let go = decide(prev, t(2, View::Terminal), true, false, false).unwrap();
        assert_eq!(resolve_entry(go, Some(1), View::Terminal, &mut mem), Some(View::Terminal));
        assert_eq!(mem.recall(2), View::Terminal);
        // 3. Click-leave to pane 1 (no FFM leave), then FFM enters pane 2 over a non-focus overlay.
        let go = decide(t(1, View::Terminal), t(2, View::Nothing), true, false, false).unwrap();
        assert_eq!(resolve_entry(go, Some(1), View::Terminal, &mut mem), Some(View::Terminal));
    }

    #[test]
    fn with_views_on_focus_follows_onto_the_find_field_and_back() {
        let on = |a, b| decide(a, b, true, false, false);
        assert_eq!(on(t(1, View::Terminal), t(1, View::Find)), Some(t(1, View::Find)));
        assert_eq!(on(t(1, View::Find), t(1, View::Terminal)), Some(t(1, View::Terminal)));
        assert_eq!(on(t(1, View::Find), t(1, View::Composer)), Some(t(1, View::Composer)));
        // Staying on the field, or crossing something that takes no focus, does nothing.
        assert_eq!(on(t(1, View::Find), t(1, View::Find)), None);
        assert_eq!(on(t(1, View::Find), t(1, View::Nothing)), None);
    }

    #[test]
    fn no_switch_while_dragging() {
        assert_eq!(decide(t(1, View::Terminal), t(2, View::Terminal), true, true, false), None);
        assert_eq!(decide(t(1, View::Terminal), t(2, View::Terminal), false, true, false), None);
        assert_eq!(decide(t(1, View::Terminal), t(1, View::Find), true, true, false), None);
        assert!(decide(t(1, View::Terminal), t(2, View::Terminal), false, false, false).is_some(), "and moves again after");
    }

    #[test]
    fn a_pane_pointed_at_during_a_sheet_gets_focus_when_it_closes() {
        assert_eq!(after_sheet(Some(2), Some(2), Some(1)), Some(2));
        assert_eq!(after_sheet(Some(2), Some(2), Some(2)), None, "already focused");
        assert_eq!(after_sheet(Some(2), Some(3), Some(1)), None, "the pointer moved on");
        assert_eq!(after_sheet(Some(2), None, Some(1)), None, "or left the panes");
        assert_eq!(after_sheet(None, Some(2), Some(1)), None, "nothing was held back");
    }

    #[test]
    fn the_subviews_row_is_dimmed_when_ffm_is_off() {
        let mut g = crate::globals::Globals::empty(std::path::Path::new("ffm-row-test.toml"));
        // From the first show, before anyone touches Focus Follows Mouse.
        assert!(!crate::settings_keys::row_enabled_with(&g, SUBVIEWS_KEY, false));
        g.set("FocusFollowsMouse", toml::Value::Boolean(true));
        assert!(crate::settings_keys::row_enabled_with(&g, SUBVIEWS_KEY, false));
        g.set("FocusFollowsMouse", toml::Value::Boolean(false));
        assert!(!crate::settings_keys::row_enabled_with(&g, SUBVIEWS_KEY, false));
        let s = crate::schema::find_global(SUBVIEWS_KEY).expect("the row exists");
        assert_eq!((s.tab.as_str(), s.label.as_str()), ("Pointer", "\u{2026}even to views like Search or Composer"));
        assert_eq!(s.default, Some(toml::Value::Boolean(false)));
    }

    fn simulate_move(s: &mut State, at: (f32, f32), now: Target, include_views: bool, dragging: bool) -> Option<Target> {
        if s.check_frozen(at, now) {
            return None;
        }
        let (prev, still) = (s.prev, s.at == Some(at));
        s.at = Some(at);
        if !dragging {
            s.prev = now;
        }
        decide(prev, now, include_views, dragging, still)
    }

    #[test]
    fn frozen_ffm_ignores_layout_shift_until_pointer_moves() {
        let pt = (120.0, 80.0);
        let mut s = State { prev: t(1, View::Terminal), at: Some(pt), ..Default::default() };
        s.freeze(Some(pt));
        assert!(s.needs_rebaseline);
        assert!(s.is_frozen_at(pt));

        // Layout shifts so pane 2 is now under `pt`; rebaseline updates `prev` without losing the freeze.
        let new_target = t(2, View::Terminal);
        s.rebaseline(new_target, Some(pt));
        assert!(!s.needs_rebaseline);
        assert_eq!(s.prev, new_target);
        assert!(s.is_frozen_at(pt));

        // A mouse move at the same resting `pt` stays ignored.
        assert_eq!(simulate_move(&mut s, pt, new_target, true, false), None);
        assert!(s.is_frozen_at(pt));

        // Moving to a new point within `new_target` unfreezes without bouncing focus.
        let pt2 = (125.0, 80.0);
        assert_eq!(simulate_move(&mut s, pt2, new_target, true, false), None);
        assert!(!s.is_frozen_at(pt));
        assert_eq!(s.frozen_at, None);

        // Once unfrozen, focus follows normally onto a subview or another pane.
        let pt3 = (125.0, 30.0);
        assert_eq!(simulate_move(&mut s, pt3, t(2, View::Find), true, false), Some(t(2, View::Find)));
        let pt4 = (400.0, 80.0);
        assert_eq!(simulate_move(&mut s, pt4, t(3, View::Terminal), true, false), Some(t(3, View::Terminal)));

        // A stale rebaseline after the pointer already moved clears `needs_rebaseline` without overwriting `prev`.
        s.freeze(Some(pt4));
        assert_eq!(simulate_move(&mut s, (410.0, 80.0), t(3, View::Terminal), false, false), None);
        s.rebaseline(t(1, View::Terminal), Some(pt4));
        assert!(!s.needs_rebaseline);
        assert_eq!(s.prev, t(3, View::Terminal));
    }
}
