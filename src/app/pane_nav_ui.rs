//! Ordered panes and last use in the app: the one order every Next Pane, Previous Pane,
//! pane number, swap-with-next and Status ordinal reads, and the activity stamps behind
//! last-use order (`PTYTab orderedSessions`, `setActiveSession:`).

use super::{App, Tab};
use crate::layout::{most_recent, Axis, Dir, PaneId, Rect, Tree};
use crate::pane_order;
use crate::scene;

/// The stamps a focus change takes: the pane that was seen and the pane focused now both get
/// fresh counters (`setActiveSession:`, `TAB:907-914`). None when the focus did not change.
/// With nothing seen yet the new pane takes both (the caller's last write wins).
pub(super) fn activity_step(seen: Option<PaneId>, focused: PaneId, seq: u64) -> Option<[(PaneId, u64); 2]> {
    if seen == Some(focused) {
        return None;
    }
    Some([(seen.unwrap_or(focused), seq + 1), (focused, seq + 2)])
}

/// The pane a direction key picks: the most recently used adjacent pane, else with WrapFocus
/// the most recently used pane at the far edge (`sessionAdjacentTo:`, `TAB:1541-1567`).
pub(super) fn pick_direction(adjacent: &[PaneId], wrap: &[PaneId], wrap_focus: bool, activity: &dyn Fn(PaneId) -> u64) -> Option<PaneId> {
    most_recent(adjacent, activity).or_else(|| if wrap_focus { most_recent(wrap, activity) } else { None })
}

/// Whether a new split pane takes focus (`PT:11365-11370`): only when the split pane was the
/// active one, and then unless focus follows mouse is on with
/// FocusNewSplitPaneWithFocusFollowsMouse off.
pub(super) fn focus_new_split(focus_follows_mouse: bool, key: bool, target_is_active: bool) -> bool {
    target_is_active && (!focus_follows_mouse || key)
}

/// Where a split's profile comes from (`profileForSplit`, `PS:2915-2953`).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SplitFrom {
    /// The pane's own copy, local changes and all (UseDivorcedProfileToSplit).
    Divorced,
    /// An SSH profile to the pane's host (14b), made from the pane's own copy with
    /// UseDivorcedProfileToSplit, else from its saved profile.
    Conductor,
    /// The pane's saved profile.
    Saved,
}

/// The rule behind `split_guid`: a host to reconnect to, then the divorced profile, then saved.
pub(super) fn split_from(use_divorced: bool, is_copy: bool, has_conductor: bool) -> SplitFrom {
    if has_conductor {
        SplitFrom::Conductor
    } else if use_divorced && is_copy {
        SplitFrom::Divorced
    } else {
        SplitFrom::Saved
    }
}

/// A divider's thickness in pixels (`PTYSplitView dividerThickness`, `PTYSplitView.m:102-119`):
/// SplitPaneDividerWidth when above 0, capped at 5 points, else 1 point; scaled, rounded, at
/// least one pixel.
pub(super) fn divider_px(width_pt: f64, scale: f32) -> f32 {
    let points = if width_pt > 0.0 { width_pt.min(5.0) } else { 1.0 };
    (points as f32 * scale).round().max(1.0)
}

/// The divider color: a valid `#` color from SplitPaneColor overrides `theme`, the color the
/// window's decoration control gives (`PTYSplitView.m:110-119`).
pub(super) fn divider_rgb(custom: &str, theme: crate::palette::Rgb) -> crate::palette::Rgb {
    crate::hexcolor::parse(custom).filter(|_| custom.starts_with('#')).unwrap_or(theme)
}

/// The panes of `order` a step or a number key may go to from `focused`.
pub(super) fn reachable(mut order: Vec<PaneId>, floats: &crate::floating::Floats, focused: PaneId) -> Vec<PaneId> {
    // iTerm2 orders every session, but typing must not go to a float that stays hidden.
    order.retain(|&p| p == focused || !floats.contains(p) || floats.shows_once_focused(p));
    order
}

/// Which order the key picks: reading order with NavigatePanesInReadingOrder, else last use.
pub(super) fn order_source(reading: bool) -> &'static str {
    if reading { "reading" } else { "activity" }
}

impl App {
    /// The divider thickness in pixels: the one gap drawing, hit testing, tmux sizes and the API
    /// share (`SplitPaneDividerWidth`).
    pub(super) fn gap(&self) -> f32 {
        divider_px(self.globals.number("SplitPaneDividerWidth").unwrap_or(0.0), self.scale())
    }

    /// The tab's panes in the order Next Pane, Previous Pane, pane numbers, swap with next
    /// and the Status tool's ordinals share (`PTYTab orderedSessions`).
    pub(super) fn ordered_panes(&self, tab: &Tab) -> Vec<PaneId> {
        let order = if order_source(self.globals.bool("NavigatePanesInReadingOrder")) == "reading" {
            let side_by_side = matches!(tab.layout.tree(), Tree::Split { axis: Axis::Row, .. });
            let mut order = pane_order::reading_order(&tab.layout.rects(self.pane_area_for(tab), self.gap()), side_by_side, self.scale());
            if !tab.floats.is_empty() {
                order.extend(tab.floats.panes());
            }
            order
        } else {
            pane_order::activity_order(&tab.all_panes(), &|id| self.panes.get(&id).map_or(0, |p| p.activity))
        };
        reachable(order, &tab.floats, tab.focused())
    }

    /// The pane `offset` places from the tab's focus in the one order, wrapping.
    pub(super) fn pane_in_order(&self, tab: &Tab, offset: isize) -> Option<PaneId> {
        pane_order::step(&self.ordered_panes(tab), tab.focused(), offset)
    }

    /// The pane a number key picks (9 is the last pane).
    pub(super) fn pane_by_number(&self, tab: &Tab, digit: u8) -> Option<PaneId> {
        pane_order::by_number(&self.ordered_panes(tab), digit)
    }

    /// The pane in direction `dir` from the tab's focus (`sessionAdjacentTo:`): the most recent
    /// adjacent pane, else the far edge with WrapFocus. The margin is 1 point times the scale.
    pub(super) fn pane_in_direction(&self, tab: &Tab, dir: Dir) -> Option<PaneId> {
        let (area, margin) = (self.pane_area_for(tab), self.scale());
        let activity = |id: PaneId| self.panes.get(&id).map_or(0, |p| p.activity);
        let adjacent = tab.layout.adjacent(tab.focused(), dir, area, self.gap(), margin);
        let wrap = if adjacent.is_empty() { tab.layout.wraparound(tab.focused(), dir, area, self.gap(), margin) } else { Vec::new() };
        pick_direction(&adjacent, &wrap, self.globals.bool("WrapFocus"), &activity)
    }

    /// Stamps every focus change of this window's tabs since the last pass (every click,
    /// directional pick, new split and API select stamps; quiet moves record themselves).
    pub(super) fn sync_pane_activity(&mut self) {
        for i in 0..self.tabs.len() {
            let (tab_id, focused) = (self.tabs[i].id, self.tabs[i].focused());
            if let Some(stamps) = activity_step(self.pane_seen.get(&tab_id).copied(), focused, self.activity_seq) {
                for (id, n) in stamps {
                    if let Some(p) = self.panes.get_mut(&id) {
                        p.activity = n;
                    }
                }
                self.activity_seq += 2;
                self.pane_seen.insert(tab_id, focused);
            }
        }
        // 13j: the keyboard's pane moved (a stamped or a quiet change, another tab or window):
        // the old pane's alternate-scroll guess ends (`firstResponderDidChange`). It compares the
        // app-wide focused pane, which a quiet Next Pane or a tab switch changes too (P20).
        self.alt_infer_focus_moved();
    }

    /// Focuses a pane of the current tab with a stamp (`updateActivityCounter:YES`): a click,
    /// a first-mouse FocusOnly click and focus follows mouse all come here, so the move counts
    /// as last use (13j P21, never `focus_quietly`). A locked pane takes focus like any other.
    pub(super) fn focus_stamped(&mut self, pane: PaneId) {
        let Some(t) = self.tabs.get_mut(self.active) else { return };
        if t.focused() != pane {
            self.dead_key.clear();
        }
        t.set_focused(pane);
        self.refresh_route();
    }

    /// Focuses a pane without a stamp (iTerm2's `updateActivityCounter:NO`): the tab's focus
    /// changes, a zoomed tab unzooms (a tmux one moves its zoom), and the pane is recorded as
    /// seen.
    pub(super) fn focus_quietly(&mut self, tab: usize, pane: PaneId) {
        let moved = self.tmux_move_zoom(tab, pane);
        let Some(t) = self.tabs.get_mut(tab) else { return };
        if t.focused() != pane {
            self.dead_key.clear();
        }
        t.set_focused(pane);
        if !moved {
            t.zoomed = None;
        }
        let id = t.id;
        self.pane_seen.insert(id, pane);
        self.refresh_route();
        self.ffm_freeze();
    }
}

/// The four strips of the active pane border inside `r`, `w` pixels thick: top, bottom, left,
/// right (`iTermActivePaneBorderView`, a stroke around the terminal area, square corners).
pub(super) fn border_edges(r: Rect, w: f32) -> [Rect; 4] {
    [
        Rect { x: r.x, y: r.y, w: r.w, h: w },
        Rect { x: r.x, y: r.y + r.h - w, w: r.w, h: w },
        Rect { x: r.x, y: r.y, w, h: r.h },
        Rect { x: r.x + r.w - w, y: r.y, w, h: r.h },
    ]
}

/// The border's alpha factor: half in a window without focus (`SV:2582-2586`).
pub(super) fn border_alpha(window_focused: bool) -> f32 {
    if window_focused { 1.0 } else { 0.5 }
}

/// Whether a pane shows the border: the tab's active pane with the profile's setting on, a lone
/// pane too (`SV:2563-2570`).
pub(super) fn shows_border(use_border: bool, is_active: bool) -> bool {
    use_border && is_active
}

impl App {
    /// The active pane's border, in the overlay (no text) over the pane's content and its dim
    /// quad, around the terminal area `rect` (below a title bar, above a bottom status bar).
    pub(super) fn draw_active_border(&self, frame: &mut scene::Frame, tab: &Tab, id: PaneId, rect: Rect) {
        if !tab.floats.is_empty() && tab.floats.contains(id) {
            return;
        }
        let Some(profile) = self.panes.get(&id).and_then(|p| self.store.get(&p.profile)) else { return };
        let dark = self.dark();
        if !shows_border(profile.bool_for("Use Active Pane Border", dark), id == tab.focused()) {
            return;
        }
        let color = profile.color_for("Active Pane Border Color", dark);
        let alpha = profile.alpha_for("Active Pane Border Color", dark) * border_alpha(self.focused);
        for edge in border_edges(rect, 2.0 * self.scale()) {
            frame.overlay.push(scene::Quad { rect: edge, color: scene::rgba(color, alpha) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pane_order::by_number;

    #[test]
    fn active_border_follows_iterm2() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        // iTermActivePaneBorderView: a 2 point stroke inside the terminal area, square corners.
        assert_eq!(border_edges(r(0.0, 0.0, 100.0, 50.0), 2.0), [r(0.0, 0.0, 100.0, 2.0), r(0.0, 48.0, 100.0, 2.0), r(0.0, 0.0, 2.0, 50.0), r(98.0, 0.0, 2.0, 50.0)]);
        assert_eq!(border_edges(r(10.0, 20.0, 100.0, 50.0), 4.0)[3], r(106.0, 20.0, 4.0, 50.0));
        // SV:2582-2586: half alpha in a window without focus.
        assert_eq!(border_alpha(true), 1.0);
        assert_eq!(border_alpha(false), 0.5);
        // SV:2563-2570: only the active pane with the setting on, a lone pane too.
        assert!(shows_border(true, true));
        assert!(!shows_border(true, false));
        assert!(!shows_border(false, true));
        assert!(!shows_border(false, false));
        let app = include_str!("mod.rs");
        assert!(app.contains("self.draw_active_border(&mut frame, tab, id, rect)"), "the render loop draws the border");
        let me = include_str!("pane_nav_ui.rs");
        assert!(me.contains("alpha_for(\"Active Pane Border Color\""), "the profile color keeps its alpha (P7)");
    }

    #[test]
    fn direction_pick_follows_iterm2() {
        let stamps = |id: PaneId| if id == 2 { 5 } else { 9 };
        assert_eq!(pick_direction(&[2, 3], &[1], true, &stamps), Some(3), "the adjacent pick wins");
        assert_eq!(pick_direction(&[], &[2, 3], true, &stamps), Some(3), "wrap with WrapFocus");
        assert_eq!(pick_direction(&[], &[2, 3], false, &stamps), None, "no wrap without it");
        assert_eq!(pick_direction(&[], &[], true, &stamps), None);
        let (actions, menu, builtin, app) =
            (include_str!("actions.rs"), include_str!("menu.rs"), include_str!("builtin_ui.rs"), include_str!("mod.rs"));
        for (name, src) in [("actions.rs", actions), ("menu.rs", menu), ("builtin_ui.rs", builtin), ("mod.rs", app)] {
            assert!(!src.contains("layout.neighbor("), "{name} still picks by center distance");
        }
        assert!(actions.contains("pane_in_direction"), "select_pane_dir and swap 53..=56");
        assert!(builtin.contains("pane_in_direction"), "the script API pick");
        assert!(menu.contains("select_pane_dir("), "the menu shares select_pane_dir");
        assert!(app.contains("select_pane_dir("), "Action::Focus shares select_pane_dir");
    }

    #[test]
    fn split_focus_follows_iterm2() {
        assert!(focus_new_split(false, true, true));
        assert!(focus_new_split(true, true, true));
        assert!(!focus_new_split(true, false, true));
        assert!(focus_new_split(false, false, true));
        assert!(!focus_new_split(false, true, false), "a split of a pane that is not active never takes focus");
        let (app, api) = (include_str!("mod.rs"), include_str!("api_requests.rs"));
        assert!(app.contains("focus_new_split("), "split uses the rule");
        assert!(api.contains("focus_new_split("), "the API split uses the rule");
        // PT:11364: the target must be the window's CURRENT tab's active pane, not a background tab's.
        assert!(api.contains("index == self.active && self.tabs[index].focused() == target"), "an API split of a background tab keeps its focus");
    }

    #[test]
    fn split_profile_follows_iterm2() {
        // A host to reconnect to (14b), then the divorced profile (iTerm2 47098c584), then saved.
        assert_eq!(split_from(true, true, false), SplitFrom::Divorced);
        assert_eq!(split_from(true, true, true), SplitFrom::Conductor, "a divorced pane still splits to its host");
        assert_eq!(split_from(false, true, true), SplitFrom::Conductor, "key off: the ssh profile");
        assert_eq!(split_from(false, true, false), SplitFrom::Saved);
        assert_eq!(split_from(true, false, true), SplitFrom::Conductor);
        assert_eq!(split_from(true, false, false), SplitFrom::Saved);
    }

    #[test]
    fn next_pane_never_lands_on_a_float_that_is_not_on_screen() {
        use crate::floating::{CellRect, Float, Floats};
        let float = |pane, hidden_by_tmux| {
            let mut f = Float::new(pane, CellRect { x: 0.0, y: 0.0, cols: 20, rows: 5 });
            f.hidden_by_tmux = hidden_by_tmux;
            f
        };
        let mut floats = Floats { list: vec![float(102, true), float(103, false), float(104, false)], hidden: false };
        let all = vec![100, 101, 102, 103, 104];
        for offset in [1, -1] {
            let mut at = 100;
            let mut seen = std::collections::BTreeSet::new();
            for _ in 0..10 {
                at = crate::pane_order::step(&reachable(all.clone(), &floats, at), at, offset).unwrap();
                seen.insert(at);
            }
            assert_eq!(seen.into_iter().collect::<Vec<_>>(), vec![100, 101, 103, 104]);
        }
        // Floats the person hid stay in reach: taking the focus shows them again.
        floats.hidden = true;
        assert_eq!(reachable(all, &floats, 100), vec![100, 101, 103, 104]);
        assert!(!floats.shows(103));
    }

    #[test]
    fn ordered_panes_drive_every_path() {
        // The old pane and the new one both take fresh stamps (TAB:907-914).
        assert_eq!(activity_step(Some(1), 2, 7), Some([(1, 8), (2, 9)]));
        assert_eq!(activity_step(Some(2), 2, 7), None);
        assert_eq!(activity_step(None, 2, 7), Some([(2, 8), (2, 9)]));
        assert_eq!(order_source(true), "reading");
        assert_eq!(order_source(false), "activity");
        // Pane numbers (P3: one digit rule, 9 is the last pane).
        let eight: Vec<u64> = (1..=8).collect();
        assert_eq!(by_number(&eight, 8), Some(8));
        assert_eq!(by_number(&eight, 9), Some(8));
        assert_eq!(by_number(&eight, 1), Some(1));
        let ten: Vec<u64> = (1..=10).collect();
        assert_eq!(by_number(&ten, 9), Some(10));
        assert_eq!(by_number(&ten, 8), Some(8));
        let three: Vec<u64> = (1..=3).collect();
        assert_eq!(by_number(&three, 5), None);
        assert_eq!(by_number(&three, 9), Some(3));
        // No second order is left (B2): the stepping callers all read the one order.
        let actions = include_str!("actions.rs");
        let menu = include_str!("menu.rs");
        let app = include_str!("mod.rs");
        for (name, src) in [("actions.rs", actions), ("menu.rs", menu), ("mod.rs", app)] {
            assert!(!src.contains("layout.next("), "{name} still steps in tree order");
        }
        assert!(actions.contains("pane_in_order"), "step_pane and swap 67/68 use pane_in_order");
        assert!(menu.contains("step_pane("), "the menu calls step_pane");
        assert!(app.contains("pane_by_number("), "Route::SelectPane uses pane_by_number");
        assert!(app.contains("self.step_pane("), "Action::NextPane|PrevPane use step_pane");
        let status = include_str!("toolbelt_more_ui.rs");
        assert!(status.contains("ordered_panes("), "the Status tool ordinal reads ordered_panes");
    }

    #[test]
    fn divider_follows_iterm2() {
        // PTYSplitView.m:102-119: a width above 0 is capped at 5 points, else 1 point.
        assert_eq!(divider_px(0.0, 1.0), 1.0);
        assert_eq!(divider_px(0.0, 1.5), 2.0, "1.5 rounds up");
        assert_eq!(divider_px(3.0, 1.0), 3.0);
        assert_eq!(divider_px(9.0, 1.0), 5.0);
        assert_eq!(divider_px(-2.0, 1.0), 1.0);
        assert_eq!(divider_px(2.5, 2.0), 5.0);
        assert_eq!(divider_px(0.1, 1.0), 1.0, "never below one pixel");
        let t = crate::palette::rgb(170, 170, 170);
        assert_eq!(divider_rgb("#ff0000", t), crate::palette::rgb(255, 0, 0));
        assert_eq!(divider_rgb("", t), t);
        assert_eq!(divider_rgb("ff0000", t), t, "only a # color overrides");
        assert_eq!(divider_rgb("#zzz", t), t);
        // PTYSplitView.m:112 tests hasPrefix:@"#" on the untrimmed string.
        assert_eq!(divider_rgb(" #ff0000", t), t, "a leading space is refused");
        assert_eq!(divider_rgb("#ff0000 ", t), t, "so is a trailing one");
        assert_eq!(divider_rgb("p3#ff0000", t), t, "p3# is not a # prefix");
    }

    #[test]
    fn title_ordinals_follow_the_pick_order() {
        // S1: the title bar labels the panes in the order Alt+digit picks them, with
        // 13h's ninth-pane rule (an eighth pane is labelled 9 and digit 9 picks it).
        let titles = include_str!("pane_title_ui.rs");
        assert!(titles.contains("let panes = self.ordered_panes(tab);"), "title ordinals read ordered_panes");
        let order: Vec<u64> = vec![5, 3, 8, 1, 2, 7, 4, 6];
        let labels = crate::pane_title::ordinals(order.len());
        assert_eq!(labels[7], 9);
        assert_eq!(pane_order::by_number(&order, labels[7] as u8), Some(6));
        for (i, &l) in labels.iter().enumerate().take(7) {
            assert_eq!(pane_order::by_number(&order, l as u8), Some(order[i]));
        }
    }

    #[test]
    fn one_gap_for_every_reader() {
        // S6/S7/P13: the constant is gone, so a reader that kept it does not compile.
        let app = include_str!("mod.rs");
        assert!(!app.contains("const GAP"), "mod.rs still defines GAP");
        for (name, src) in [
            ("mod.rs", app),
            ("menu.rs", include_str!("menu.rs")),
            ("statusbar_ui.rs", include_str!("statusbar_ui.rs")),
            ("clippings_ui.rs", include_str!("clippings_ui.rs")),
            ("api_requests.rs", include_str!("api_requests.rs")),
            ("inline_chat_ui.rs", include_str!("inline_chat_ui.rs")),
            ("mouse_ui.rs", include_str!("mouse_ui.rs")),
        ] {
            let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
            let reads = src.lines().filter(|l| !l.trim_start().starts_with("//")).any(|l| {
                l.match_indices("GAP").any(|(i, _)| !word(l[..i].chars().last()) && !word(l[i + 3..].chars().next()))
            });
            assert!(!reads, "{name} still reads GAP");
        }
        assert!(app.contains("self.gap()"), "the grab zone and dividers read gap()");
        assert!(app.contains("divider_rgb("), "divider_color answers SplitPaneColor");
        let settings = include_str!("mod.rs");
        assert!(settings.contains("relayout_changed_windows"), "a settings change relays out every window");
    }
}
