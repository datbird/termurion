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
        scene::lay_float_over(frame, float_frame, full, cell.1, scale);
        float_holes.push(full);
    }
}
