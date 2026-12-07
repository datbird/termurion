//! Floating panes in the window: metrics, relayout, and compositing over tiled panes.

use super::*;
use crate::floating::{Float, Metrics, OUTLINE_PT};

impl App {
    pub(super) fn float_outline_px(&self) -> f32 {
        (OUTLINE_PT * self.scale()).round().max(1.0)
    }

    pub(super) fn float_inner_rect(&self, full: Rect) -> Rect {
        full.inset(self.float_outline_px())
    }

    pub(super) fn float_metrics_for(&self, tab: &Tab, id: PaneId, title_bar: bool) -> Metrics {
        let cell = self.pane_cell(id);
        let outline = 2.0 * self.float_outline_px();
        let probe = Rect { x: 0.0, y: 0.0, w: 10_000.0, h: 10_000.0 };
        let bar = (self.per_pane_bars(tab) && self.shows_status_bar(id)).then(|| (self.status_bar_height(), self.status_bar_position()));
        let c = super::pane_title_ui::chrome(probe, self.title_height(), title_bar, bar, self.scale());
        let toolbar = self.workgroup_toolbar_member(id).then_some(crate::workgroup_toolbar::TOOLBAR_H * self.scale());
        let is_browser = self.is_browser_pane(id);
        let browser = crate::browser::toolbar_strip(is_browser, is_browser && self.browser_toolbar_hidden(id), self.scale());
        let c = super::pane_title_ui::take_strips(c, toolbar, browser);
        let rest = self.gutter_split(id, c.rest).0;
        let text = self.text_rect(id, rest);
        Metrics { cell, chrome: (outline + (probe.w - text.w), outline + (probe.h - text.h)) }
    }

    pub(super) fn float_metrics(&self, tab: &Tab, f: &Float) -> Metrics {
        self.float_metrics_for(tab, f.pane, f.title_bar)
    }

    pub(super) fn float_rect(&self, tab: &Tab, f: &Float, area: Rect) -> Rect {
        f.rect(area, self.float_metrics(tab, f))
    }

    /// Outline color for a floating pane (`FloatingPaneOutlineView` + `updateFloatingPaneOutlineColor`).
    pub(super) fn float_border_color(&self, id: PaneId, active: bool) -> crate::palette::Rgb {
        let dark = self.dark();
        if active
            && let Some(profile) = self.panes.get(&id).and_then(|p| self.store.get(&p.profile))
            && profile.bool_for("Use Active Pane Border", dark)
        {
            return profile.color_for("Active Pane Border Color", dark);
        }
        if dark { crate::palette::rgb(130, 130, 138) } else { crate::palette::rgb(165, 165, 172) }
    }

    /// Updates float geometries on every tab that has floats; returns `(pane, cols, rows, cell)`
    /// for hidden floats so their PTYs resize too (visible floats are resized via `App::visible`).
    /// Does zero work when no tab has floats.
    pub(super) fn relayout_floats(&mut self) -> Vec<(PaneId, (u16, u16), (f32, f32))> {
        let mut hidden_sizes = Vec::new();
        for i in 0..self.tabs.len() {
            if self.tabs[i].floats.is_empty() {
                self.tabs[i].last_float_area = None;
                continue;
            }
            let area = self.pane_area_for(&self.tabs[i]);
            let old = self.tabs[i].last_float_area.unwrap_or((area.w, area.h));
            let metrics: Vec<(PaneId, Metrics)> = self.tabs[i]
                .floats
                .list
                .iter()
                .map(|f| (f.pane, self.float_metrics(&self.tabs[i], f)))
                .collect();
            let fallback = Metrics { cell: self.cell(), chrome: (0.0, 0.0) };
            self.tabs[i].floats.relayout(old, (area.w, area.h), |f| {
                metrics.iter().find(|(p, _)| *p == f.pane).map_or(fallback, |(_, m)| *m)
            });
            self.tabs[i].last_float_area = Some((area.w, area.h));
            if self.tabs[i].floats.hidden {
                for f in &self.tabs[i].floats.list {
                    hidden_sizes.push((f.pane, (f.frame.cols, f.frame.rows), self.pane_cell(f.pane)));
                }
            }
        }
        hidden_sizes
    }

    /// Computes the `(full, inner, rect)` layout rectangles for a floating pane.
    pub(super) fn float_layout_rects(&self, tab: &Tab, f: &Float, area: Rect) -> (Rect, Rect, Rect) {
        let full = self.float_rect(tab, f, area);
        let inner = self.float_inner_rect(full);
        let (bar_rest, _) = self.pane_bar_split(tab, f.pane, inner);
        let rect = self.gutter_split(f.pane, bar_rest).0;
        (full, inner, rect)
    }

    /// Finishes one floating pane's `float_frame` (title bar, per-pane status bar, find bar,
    /// outline border, resize handles, drop shadow) and composites it over `frame`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish_float_frame(
        &mut self,
        frame: &mut Frame,
        mut float_frame: Frame,
        tab_index: usize,
        f: &Float,
        area: Rect,
        cell: (f32, f32),
        alphas: &[(PaneId, f32)],
        ordered: &[PaneId],
        distinct: bool,
        bview: &crate::broadcast::View,
        float_holes: &mut Vec<Rect>,
    ) {
        let Some(tab_snap) = self.tabs.get(tab_index).cloned() else { return };
        let full = self.float_rect(&tab_snap, f, area);
        let inner = self.float_inner_rect(full);
        let (bar_rest, bar_rect) = self.pane_bar_split(&tab_snap, f.pane, inner);
        let rect = self.gutter_split(f.pane, bar_rest).0;
        let bare = self.per_pane_bars(&tab_snap) && self.status_bar_position() == crate::statusbar_layout::Position::Top;
        let per_pane_bars = self.per_pane_bars(&tab_snap);
        let focused = tab_snap.focused();
        let outline_px = self.float_outline_px();
        let scale = self.scale();

        if f.title_bar
            && let Some(entry) = self.draw_one_title_bar(&mut float_frame, &tab_snap, f.pane, inner, cell, ordered, distinct, alphas, bview)
        {
            self.title_bars.push(entry);
        }
        if per_pane_bars && let Some(bar_rect) = bar_rect {
            self.draw_one_status_bar(&mut float_frame, super::statusbar_ui::Bar { pane: f.pane, rect: bar_rect }, bare, cell);
        }
        if f.pane == focused
            && self.bar_find_host(f.pane).is_none()
            && !self.is_browser_pane(f.pane)
            && let Some(find) = self.finds.get(&f.pane).filter(|find| find.open)
        {
            let count = if find.filter { "Filter".to_string() } else { find.results.label(self.globals.bool("SwapFindNextPrevious")) };
            let mode = self.find_mode();
            let restricted = self.panes.get_mut(&f.pane).is_some_and(|p| super::find_ui::find_restricted(p.search_region().is_some(), find.filter, p.state().live.is_some()));
            let palette_selection = self.panes.get(&f.pane).map_or_else(|| crate::palette::Palette::default().selection, |p| p.screen().palette.selection);
            let bar = scene::FindBar { query: &find.query, count: &count, mode: mode.label(), error: find.error.is_some(), notice: restricted.then_some(crate::cmdsel::NOTICE), progress: find.progress, selection: palette_selection };
            let first_quad = float_frame.mark(scene::List::Quads);
            let (mode_rect, old) = if self.dropdown_views.old_style() {
                let o = scene::find_bar_old(&mut float_frame, &bar, rect, cell, scale);
                (o.mode, Some(o))
            } else {
                (scene::find_bar(&mut float_frame, &bar, rect, cell), None)
            };
            self.find_bar_rect = float_frame.quads.get(float_frame.at(first_quad)).map(|q| q.rect);
            self.find_mode_rect = Some(mode_rect);
            self.find_old_buttons = old;
        }
        let border_color = self.float_border_color(f.pane, f.pane == focused);
        scene::draw_float_chrome(&mut float_frame, full, outline_px, border_color, scale, f.pane == focused);
        if matches!(self.drag, Drag::FloatResize { pane, .. } if pane == f.pane) {
            scene::draw_float_size_readout(&mut float_frame, full, f.frame.cols, f.frame.rows, cell, scale, self.popups_dark());
        }
        scene::lay_float_over(frame, float_frame, full, cell.1, scale);
        float_holes.push(full);
    }

    /// True while a pane drag is hiding floats temporarily so tiled panes underneath can be
    /// targeted when Control is held.
    pub(super) fn floats_hidden_for_drag(&self) -> bool {
        self.pane_move.as_ref().is_some_and(|pm| pm.floats_hidden_for_drag)
    }

    /// Whether `tab`'s floating panes are currently visible. Zero work when `tab.floats.list` is empty.
    pub(super) fn floats_visible(&self, tab: &Tab) -> bool {
        !tab.floats.is_empty() && !tab.floats.hidden && !self.floats_hidden_for_drag()
    }

    /// Front-to-back hit test against visible floating panes in the active tab.
    pub(super) fn float_at(&self, x: f32, y: f32) -> Option<(PaneId, Rect)> {
        let tab = self.tabs.get(self.active).filter(|t| self.floats_visible(t))?;
        let area = self.pane_area_for(tab);
        tab.floats.hit_test(x, y, area, |f| self.float_metrics(tab, f))
    }

    /// Occlusion-aware resize-band hit test across visible floats in the active tab.
    pub(super) fn float_resize_at(&self, x: f32, y: f32) -> Option<(PaneId, crate::floating::Edges)> {
        let tab = self.tabs.get(self.active).filter(|t| self.floats_visible(t))?;
        let area = self.pane_area_for(tab);
        let scale = self.scale();
        for f in tab.floats.list.iter().rev() {
            if !self.panes.contains_key(&f.pane) {
                continue;
            }
            let full = self.float_rect(tab, f, area);
            if !f.is_maximized() && self.float_can_resize(f.pane) {
                let title_rect = if f.title_bar {
                    self.pane_chrome(tab, f.pane, self.float_inner_rect(full)).title
                } else {
                    None
                };
                let edges = crate::floating::edges_at(full, area, title_rect, x, y, scale);
                if !edges.is_empty() {
                    return Some((f.pane, edges));
                }
            }
            if full.contains(x, y) {
                return None;
            }
        }
        None
    }

    /// Whether the user may move or resize float `pane` (`PTYTab floatingPaneCanMoveOrResize:`).
    pub(super) fn float_can_move_or_resize(&self, pane: PaneId) -> bool {
        !self.pane_window_forbids(pane, crate::winmodel::LayoutOp::MovePane) && !self.pane_locked(pane) && !self.tmux.contains_key(&pane)
    }

    /// Whether the user may resize or escalate float `pane` (`PTYTab floatingPaneCanResize:`).
    pub(super) fn float_can_resize(&self, pane: PaneId) -> bool {
        self.float_can_move_or_resize(pane) && self.panes.get(&pane).is_some_and(|p| p.replay.is_none() && !p.dvr.read_only)
    }

    /// Raises any visible float hit at `(x, y)` to the front of z-order, and starts a resize
    /// drag if the left press lands in a float's resize band (`ptyWindow:willDeliverMouseDown:`).
    pub(super) fn float_raise_and_resize_press(&mut self, button: MouseButton, x: f32, y: f32) -> bool {
        if self.tabs.get(self.active).is_none_or(|t| !self.floats_visible(t)) {
            return false;
        }
        if let Some((fp, edges)) = self.float_resize_at(x, y) {
            if let Some(tab) = self.tabs.get_mut(self.active)
                && tab.floats.bring_to_front(fp)
            {
                if let Some(g) = self.gpu.as_mut() {
                    g.scene.invalidate();
                }
                self.redraw();
            }
            if button == MouseButton::Left
                && self.float_can_resize(fp)
                && let Some(start) = self.tabs.get(self.active).and_then(|t| t.floats.get(fp)).map(|f| f.frame)
            {
                self.drag = Drag::FloatResize { pane: fp, edges, from: (x, y), start };
                self.refresh_pointer_shape();
                self.redraw();
            }
            return true;
        }
        if let Some((fp, _)) = self.float_at(x, y)
            && let Some(tab) = self.tabs.get_mut(self.active)
            && tab.floats.bring_to_front(fp)
        {
            if let Some(g) = self.gpu.as_mut() {
                g.scene.invalidate();
            }
            self.redraw();
        }
        false
    }

    /// Moves a floating pane by its title bar, escalating to a pane drag if the pointer leaves
    /// the tab's pane area or Control is held (`iTermFloatingPaneView continueMove`).
    pub(super) fn float_drag_move(&mut self, pane: PaneId, from: (f32, f32), start: crate::floating::CellRect, began: bool, x: f32, y: f32) {
        if !began {
            if !super::pane_move_ui::drag_began(from, (x, y), self.scale()) {
                return;
            }
            if let Drag::FloatMove { began: ref mut flag, .. } = self.drag {
                *flag = true;
            }
        }
        let Some(tab) = self.tabs.get(self.active) else { return };
        if !tab.floats.contains(pane) {
            self.drag = Drag::None;
            return;
        }
        let area = self.pane_area_for(tab);
        if (!area.contains(x, y) || self.mods.ctrl) && self.float_can_resize(pane) {
            self.escalate_float_drag(pane, from, start, x, y);
            return;
        }
        let Some(metrics) = self.tabs.get(self.active).and_then(|t| t.floats.get(pane).map(|f| self.float_metrics(t, f))) else { return };
        if let Some(t) = self.tabs.get_mut(self.active)
            && t.floats.move_from(pane, start, x - from.0, y - from.1, (area.w, area.h), metrics)
        {
            if let Some(g) = self.gpu.as_mut() {
                g.scene.invalidate();
            }
            self.redraw();
        }
    }

    /// Resizes a floating pane along `edges`, snapped to whole cells.
    pub(super) fn float_drag_resize(&mut self, pane: PaneId, edges: crate::floating::Edges, from: (f32, f32), start: crate::floating::CellRect, x: f32, y: f32) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        if !tab.floats.contains(pane) {
            self.drag = Drag::None;
            return;
        }
        let area = self.pane_area_for(tab);
        let Some(metrics) = tab.floats.get(pane).map(|f| self.float_metrics(tab, f)) else { return };
        if let Some(t) = self.tabs.get_mut(self.active)
            && t.floats.resize_from(pane, start, edges, x - from.0, y - from.1, (area.w, area.h), metrics)
        {
            if let Some(g) = self.gpu.as_mut() {
                g.scene.invalidate();
            }
            self.relayout();
            self.redraw();
        }
    }

    /// Cancels an active float move or resize drag (called on focus loss and Escape).
    pub(super) fn float_drag_cancel(&mut self) {
        let was_resize = matches!(self.drag, Drag::FloatResize { .. });
        if !was_resize && !matches!(self.drag, Drag::FloatMove { .. }) {
            return;
        }
        self.drag = Drag::None;
        if let Some(g) = self.gpu.as_mut() {
            g.scene.invalidate();
        }
        if was_resize {
            self.relayout();
        }
        self.refresh_pointer_shape();
        self.redraw();
    }

    /// Ends a float move or resize drag when capture is lost or Escape is pressed.
    pub(super) fn float_drag_lost(&mut self, event: super::pane_move_ui::DragLost) -> bool {
        if !super::pane_move_ui::drag_lost(event) {
            return false;
        }
        match self.drag {
            Drag::FloatMove { pane, start, .. } | Drag::FloatResize { pane, start, .. } => {
                if matches!(event, super::pane_move_ui::DragLost::Escape)
                    && let Some(tab) = self.tabs.get_mut(self.active)
                    && let Some(f) = tab.floats.get_mut(pane)
                {
                    f.frame = start;
                }
                self.float_drag_cancel();
                true
            }
            _ => false,
        }
    }

    pub(super) fn can_create_floating_pane(&self) -> bool {
        self.tabs.get(self.active).is_some()
            && !self.win_locks.forbids(crate::winmodel::LayoutOp::Split)
            && self.native_split_allowed()
            && !self.in_instant_replay()
    }

    pub(super) fn new_floating_pane(&mut self, guid: Option<&str>, by_person: bool) -> Option<PaneId> {
        if !self.can_create_floating_pane() {
            find_ui::beep();
            return None;
        }
        self.pane_move_event(pane_move_ui::PickEvent::NewSession { by_person });
        let target = self.tabs[self.active].focused();
        let area = self.pane_area_for(&self.tabs[self.active]);
        self.start_tab = Some(self.active);
        (self.start_object, self.start_from) = (crate::start_dir::Object::Pane, Some(target));
        let started = self.start_pane(area, guid);
        (self.start_object, self.start_from) = (crate::start_dir::Object::Tab, None);
        self.start_tab = None;
        let id = started?;
        let metrics = self.float_metrics_for(&self.tabs[self.active], id, true);
        let frame = metrics.initial_placement(area.w, area.h);
        let (w_px, h_px) = metrics.frame_size(frame.cols, frame.rows);
        let mut float = Float::new(id, frame);
        float.anchored = crate::floating::anchored_edges(frame.x, frame.y, w_px, h_px, area.w, area.h);
        self.tabs[self.active].floats.push(float);
        if super::pane_nav_ui::focus_new_split(
            self.globals.bool("FocusFollowsMouse"),
            self.globals.bool("FocusNewSplitPaneWithFocusFollowsMouse"),
            true,
        ) {
            self.tabs[self.active].set_focused(id);
        }
        self.check_alpha_surfaces();
        if let Some(g) = self.gpu.as_mut() {
            g.scene.invalidate();
        }
        self.refresh_route();
        self.relayout();
        self.redraw();
        Some(id)
    }

    pub(super) fn new_floating_pane_with_current_profile(&mut self) {
        let guid = self.focused_id().and_then(|id| self.ssh_split_profile(id));
        self.new_floating_pane(guid.as_deref(), true);
        if let Some(g) = guid {
            self.forget_session_profile(&g);
        }
    }

    pub(super) fn raise_active_float(&mut self, to_front: bool) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let pane = tab.focused();
        if !tab.floats.contains(pane) || tab.tmux_node.is_some() || self.tmux.contains_key(&pane) {
            return;
        }
        let changed = if to_front {
            self.tabs[self.active].floats.bring_to_front(pane)
        } else {
            self.tabs[self.active].floats.send_to_back(pane)
        };
        if changed {
            if let Some(g) = self.gpu.as_mut() {
                g.scene.invalidate();
            }
            self.refresh_route();
            self.redraw();
        }
    }

    pub(super) fn next_floating_pane(&self) -> Option<PaneId> {
        let tab = self.tabs.get(self.active)?;
        tab.floats.select_next(tab.focused())
    }

    pub(super) fn select_next_floating_pane(&mut self) {
        let Some(next) = self.next_floating_pane() else { return };
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        tab.floats.bring_to_front(next);
        tab.set_focused(next);
        if let Some(g) = self.gpu.as_mut() {
            g.scene.invalidate();
        }
        self.refresh_route();
        self.relayout();
        self.redraw();
    }

    pub(super) fn can_dock_floating_pane(&self, pane: PaneId) -> bool {
        let Some(tab) = self.tabs.iter().find(|t| t.floats.contains(pane)) else {
            return false;
        };
        !self.win_locks.forbids(crate::winmodel::LayoutOp::MovePane)
            && !self.pane_locked(pane)
            && tab.tmux_node.is_none()
            && !self.tmux.contains_key(&pane)
            && !self.in_instant_replay()
            && self.panes.get(&pane).is_none_or(|p| p.replay.is_none() && !p.dvr.read_only)
    }

    pub(super) fn dock_floating_pane(&mut self, pane: PaneId) {
        if !self.can_dock_floating_pane(pane) {
            return;
        }
        let Some(tab_idx) = self.tabs.iter().position(|t| t.floats.contains(pane)) else {
            return;
        };
        let tiled = self.tabs[tab_idx].layout.panes();
        let Some(target) = crate::layout::most_recent(&tiled, &|id| self.panes.get(&id).map_or(0, |p| p.activity)).or_else(|| tiled.first().copied()) else {
            return;
        };
        let was_active = self.tabs[tab_idx].focused() == pane;
        self.tabs[tab_idx].floats.dock(pane);
        self.tabs[tab_idx].zoomed = None;
        self.tabs[tab_idx].join(target, Axis::Row, pane);
        let takes_focus = was_active
            || super::pane_nav_ui::focus_new_split(
                self.globals.bool("FocusFollowsMouse"),
                self.globals.bool("FocusNewSplitPaneWithFocusFollowsMouse"),
                true,
            );
        if takes_focus {
            self.tabs[tab_idx].set_focused(pane);
        }
        self.check_alpha_surfaces();
        self.apply_width_pins();
        if let Some(g) = self.gpu.as_mut() {
            g.scene.invalidate();
        }
        self.refresh_route();
        self.relayout();
        self.redraw();
    }

    pub(super) fn dock_active_float(&mut self) {
        if let Some(pane) = self.focused_id() {
            self.dock_floating_pane(pane);
        }
    }

    pub(super) fn can_float_tiled_pane(&self, pane: PaneId) -> bool {
        let Some(tab) = self.tabs.iter().find(|t| t.layout.any_pane(&|p| p == pane)) else {
            return false;
        };
        !self.win_locks.forbids(crate::winmodel::LayoutOp::MovePane)
            && !self.pane_locked(pane)
            && !self.is_workgroup_member(pane)
            && tab.layout.pane_count() >= 2
            && tab.tmux_node.is_none()
            && !self.tmux.contains_key(&pane)
            && !self.in_instant_replay()
            && self.panes.get(&pane).is_none_or(|p| p.replay.is_none() && !p.dvr.read_only)
    }

    pub(super) fn float_tiled_pane(&mut self, pane: PaneId) {
        if !self.can_float_tiled_pane(pane) {
            return;
        }
        let Some(tab_idx) = self.tabs.iter().position(|t| t.layout.any_pane(&|p| p == pane)) else {
            return;
        };
        let was_active = self.tabs[tab_idx].focused() == pane;
        self.tabs[tab_idx].floats.hidden = false;
        self.tabs[tab_idx].zoomed = None;
        self.tabs[tab_idx].layout.remove(pane);
        let area = self.pane_area_for(&self.tabs[tab_idx]);
        let metrics = self.float_metrics_for(&self.tabs[tab_idx], pane, true);
        let frame = metrics.initial_placement(area.w, area.h);
        let (w_px, h_px) = metrics.frame_size(frame.cols, frame.rows);
        let mut float = Float::new(pane, frame);
        float.anchored = crate::floating::anchored_edges(frame.x, frame.y, w_px, h_px, area.w, area.h);
        self.tabs[tab_idx].floats.push(float);
        let takes_focus = was_active
            || super::pane_nav_ui::focus_new_split(
                self.globals.bool("FocusFollowsMouse"),
                self.globals.bool("FocusNewSplitPaneWithFocusFollowsMouse"),
                true,
            );
        if takes_focus {
            self.tabs[tab_idx].set_focused(pane);
        }
        self.ffm_freeze();
        self.check_alpha_surfaces();
        if let Some(g) = self.gpu.as_mut() {
            g.scene.invalidate();
        }
        self.refresh_route();
        self.relayout();
        self.redraw();
    }

    pub(super) fn float_active_tiled_pane(&mut self) {
        if let Some(pane) = self.focused_id() {
            self.float_tiled_pane(pane);
        }
    }

    pub(super) fn toggle_floating_panes_hidden(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        if tab.floats.is_empty() {
            return;
        }
        let hiding = !tab.floats.hidden;
        tab.floats.hidden = hiding;
        let next = if hiding && tab.floats.contains(tab.focused()) {
            let tiled = tab.layout.panes();
            crate::layout::most_recent(&tiled, &|id| self.panes.get(&id).map_or(0, |p| p.activity)).or_else(|| tiled.first().copied())
        } else {
            None
        };
        if let Some(next) = next {
            self.tabs[self.active].set_focused(next);
        }
        if let Some(g) = self.gpu.as_mut() {
            g.scene.invalidate();
        }
        self.refresh_route();
        self.relayout();
        self.redraw();
    }

    pub(super) fn move_active_float(&mut self, dcols: i32, drows: i32) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let pane = tab.focused();
        if !tab.floats.contains(pane) || !self.float_can_move_or_resize(pane) {
            return;
        }
        let area = self.pane_area_for(tab);
        let Some(metrics) = tab.floats.get(pane).map(|f| self.float_metrics(tab, f)) else { return };
        if self.tabs[self.active].floats.move_by_cells(pane, dcols, drows, (area.w, area.h), metrics) {
            if let Some(g) = self.gpu.as_mut() {
                g.scene.invalidate();
            }
            self.refresh_route();
            self.redraw();
        }
    }
}
