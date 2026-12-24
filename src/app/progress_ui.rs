//! OSC 9;4 progress bars (13p): the inline bar at a pane's top edge, the tab cell's bar, and the
//! frames that keep them moving (`SV:2120-2184`, `PT:9168-9192`, `TAB:7827-7846`,
//! `TBC:305-356`). The state, the colors and the clock are in `progress`; `scene::progress_bar`
//! draws one.

use super::*;
use crate::progress::{self, Progress};

/// The bars that can be seen: of the animating candidates, only those in a window that is on
/// screen (front tab, or any tab when the tab bar shows progress). A stuck indeterminate bar in a
/// minimized or hidden window, another tab or a buried pane asks for no frames.
fn drawn(candidates: Vec<PaneId>, on_screen: &std::collections::HashSet<PaneId>) -> Vec<PaneId> {
    candidates.into_iter().filter(|id| on_screen.contains(id)).collect()
}

impl App {
    /// Moves every pane's animation clock to what its program last reported. The clock counts
    /// in fractions of the bar, so a resize never restarts an ease. Run at the start of a frame,
    /// so the tab bar and the panes read the same clocks.
    pub(super) fn update_progress_anims(&mut self, now: Instant) {
        for p in self.panes.values_mut() {
            let shown = p.screen().progress;
            p.progress_anim.update(shown, 1.0, now);
        }
    }

    /// The scheme's name and Enable Progress Bars for the pane's profile.
    fn progress_profile(&self, id: PaneId) -> (bool, String) {
        match self.profile_of(id) {
            Some(p) => (p.bool("Enable Progress Bars"), p.string("Progress Bar Color Scheme")),
            None => (true, "default".to_string()),
        }
    }

    /// The tab's bar for its cell (`PTYTab progress`, `TBC cellShouldShowTabProgressBar`): the
    /// active pane's progress when visible, else the first other visible one, drawn in the
    /// active pane's scheme and only with more than one tab and the active pane's Enable.
    pub(super) fn tab_progress_look(&self, t: &Tab) -> Option<scene::ProgressLook> {
        let state = |id: &PaneId| self.panes.get(id).map_or(Progress::Stopped, |p| p.screen().progress);
        let ids = t.layout.panes();
        let others: Vec<PaneId> = ids.iter().copied().filter(|id| *id != t.focused()).collect();
        let shown = progress::tab_progress(state(&t.focused()), &others.iter().map(state).collect::<Vec<_>>());
        let (enabled, scheme) = self.progress_profile(t.focused());
        if !progress::tab_shown(self.tabs.len(), enabled, shown) {
            return None;
        }
        // The pane the state came from carries the clock.
        let from = if state(&t.focused()).visible() { Some(t.focused()) } else { others.iter().copied().find(|id| state(id).visible()) };
        let anim = from.and_then(|id| self.panes.get(&id)).map(|p| p.progress_anim.clone())?;
        Some((shown, anim, scheme, self.dark()))
    }

    /// Draws pane `id`'s own bar over the top edge of `rect` when the rules put it there: the
    /// pane's full width, `Progress Bar Height` points (cut to the top margin), over the
    /// profile's background (`SV:1307-1316`).
    pub(super) fn draw_inline_progress(&self, frame: &mut Frame, id: PaneId, rect: Rect) {
        let Some(p) = self.panes.get(&id) else { return };
        let Some(tab) = self.tabs.get(self.active) else { return };
        let (enabled, scheme) = self.progress_profile(id);
        // The tab's cell shows the bar unless the tab has no cell in the bar (collapsed away or
        // in the overflow menu), where the inline bar stands in (`isHiddenInBar`).
        let in_bar = self.tab_bar_rect().is_some() && self.tab_bar.cells.iter().any(|(i, _, _)| *i == self.active);
        if !progress::inline_shown(enabled, p.screen().progress, self.tabs.len(), tab.layout.panes().len(), in_bar) {
            return;
        }
        let points = self.profile_of(id).map_or(2.0, |pr| pr.float("Progress Bar Height"));
        let height = (progress::bar_height(points, self.globals.int("TerminalVMargin").max(0) as f64) as f32 * self.scale()).round().max(1.0);
        let bar = Rect { h: height, ..rect };
        let bg = p.screen().palette.bg;
        let dark = crate::tab_theme::hsp(bg) < 0.5;
        scene::progress_bar(frame, bar, &(p.screen().progress, p.progress_anim.clone(), scheme, dark), Some(bg), rect, Instant::now());
    }

    /// Reads `ProgressReportTimeout` from global settings, falling back to 15 s.
    pub(super) fn progress_timeout_from_globals(&self) -> f64 {
        self.globals.number("ProgressReportTimeout").unwrap_or(progress::Timeout::DEFAULT_SECS)
    }

    /// Arms or moves each pane's OSC 9;4 expiration deadline when its screen reported or restored
    /// progress since the app last looked, and clears it when stopped.
    pub(super) fn sync_progress_timers(&mut self, now: Instant) {
        let secs = self.progress_timeout_secs;
        let mut redraw = Vec::new();
        for (id, p) in self.panes.iter_mut() {
            let (prog, generation) = {
                let s = p.own();
                (s.progress, s.progress_gen)
            };
            if p.progress_gen_seen == generation {
                continue;
            }
            p.progress_gen_seen = generation;
            if prog.visible() {
                p.progress_timeout.report(now, secs);
                redraw.push(*id);
            } else {
                p.progress_timeout.clear();
            }
        }
        for id in redraw {
            self.redraw_pane_window(id);
        }
    }

    /// Re-arms or clears active OSC 9;4 expiration timers when `ProgressReportTimeout` changes
    /// live in Settings.
    pub(super) fn progress_timeout_changed(&mut self, now: Instant) {
        let secs = self.progress_timeout_from_globals();
        if (secs - self.progress_timeout_secs).abs() <= f64::EPSILON {
            return;
        }
        self.progress_timeout_secs = secs;
        for p in self.panes.values_mut() {
            if p.own().progress.visible() {
                p.progress_timeout.report(now, secs);
            } else {
                p.progress_timeout.clear();
            }
        }
    }

    /// Asks for the frames bars need: a redraw of each animating pane's window each `FAST_GAP`,
    /// and nothing at all (the loop sleeps) when no bar moves. Also expires stale OSC 9;4 bars.
    /// Run in `about_to_wait`.
    pub(super) fn tick_progress(&mut self) {
        let now = Instant::now();
        self.sync_progress_timers(now);
        let expired: Vec<(PaneId, Progress, u64)> = self
            .panes
            .iter_mut()
            .filter_map(|(id, p)| {
                if !p.progress_timeout.expired(now) {
                    return None;
                }
                p.progress_timeout.clear();
                let s = p.own();
                Some((*id, s.progress, s.progress_gen))
            })
            .collect();
        let mut any_expired = false;
        let mut redraw = Vec::new();
        for (id, expected, generation) in expired {
            if let Some(p) = self.panes.get_mut(&id) {
                let did = p.own_mut().expire_progress(expected, generation);
                let next_gen = p.own().progress_gen;
                p.progress_gen_seen = next_gen;
                if did {
                    any_expired = true;
                    redraw.push(id);
                }
            }
        }
        if any_expired {
            self.take_requests();
            for id in redraw {
                self.redraw_pane_window(id);
            }
        }
        let candidates: Vec<PaneId> = self.panes.iter().filter(|(id, p)| p.screen().progress.visible() && p.progress_anim.animating(now) && self.progress_profile(**id).0).map(|(id, _)| *id).collect();
        let running = if candidates.is_empty() { candidates } else { drawn(candidates, &self.panes_on_screen()) };
        if running.is_empty() {
            self.progress_frame = None;
            return;
        }
        if self.progress_frame.is_none_or(|due| now >= due) {
            for id in running {
                self.redraw_pane_window(id);
            }
            self.progress_frame = Some(now + crate::cadence::FAST_GAP);
        }
    }

    /// The panes whose bar can be seen: in this window and in each parked window that is on
    /// screen (not minimized or hidden), the front tab's panes, and the other tabs' too when the
    /// tab bar shows (its cell draws their bar). A buried or stashed pane is in no tab.
    fn panes_on_screen(&self) -> std::collections::HashSet<PaneId> {
        let mut out = std::collections::HashSet::new();
        let (front, back) = self.tab_panes_here();
        out.extend(seen_tabs(front, back, self.tabs.len(), self.tab_bar_rect().is_some()));
        for (_, s) in self.windows.parked() {
            let up = s.gpu.as_ref().is_some_and(|g| super::frames_ui::window_on_screen(g.window.is_visible(), g.window.is_minimized(), s.hotkey.as_ref().map(|h| h.shown)));
            if up {
                let (front, back) = super::frames_ui::split_tabs(s.tabs.iter().map(|t| t.layout.panes()).collect(), s.active);
                let full = s.gpu.as_ref().is_some_and(|g| crate::platform::window::is_full_screen(&g.window));
                let bar = self.window_bar_visible(full, false, s.tabs.len());
                out.extend(seen_tabs(front, back, s.tabs.len(), bar));
            }
        }
        out
    }

    /// When the next bar frame or OSC 9;4 expiration timeout is due, None when idle.
    pub(super) fn progress_wake(&self) -> Option<Instant> {
        self.panes.values().filter_map(|p| p.progress_timeout.deadline).chain(self.progress_frame).min()
    }
}

/// The panes of one window whose bar can be seen: the front tab's, and the other tabs' only
/// when the tab bar shows (its cell draws their bar). A hidden bar (full screen without
/// Show tab bar in fullscreen) shows nothing of a background tab.
fn seen_tabs(front: Vec<PaneId>, back: Vec<PaneId>, tabs: usize, bar_shown: bool) -> Vec<PaneId> {
    let mut out = front;
    if tabs > 1 && bar_shown {
        out.extend(back);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_background_tabs_bar_is_seen_only_through_a_shown_tab_bar() {
        assert_eq!(seen_tabs(vec![1], vec![2], 2, true), vec![1, 2]);
        assert_eq!(seen_tabs(vec![1], vec![2], 2, false), vec![1], "tab bar hidden: no frames for a bar nobody sees");
        assert_eq!(seen_tabs(vec![1], vec![], 1, false), vec![1]);
    }

    /// A bar nobody can see asks for no frames (review of Task 7, item 1).
    #[test]
    fn only_a_seen_bar_asks_for_frames() {
        let seen: std::collections::HashSet<PaneId> = [1, 2].into_iter().collect();
        assert_eq!(drawn(vec![1, 3], &seen), vec![1]);
        assert!(drawn(vec![3], &seen).is_empty(), "a hidden window's indeterminate bar");
        assert!(drawn(vec![1], &Default::default()).is_empty(), "nothing on screen");
    }

    /// The bars' wiring: the clocks move before the tab bar's looks are made, the inline bar
    /// is drawn inside the pane's iteration, and the frame deadline joins the one `wake`
    /// minimum (no second timer) and stops when nothing animates.
    #[test]
    fn progress_is_wired_into_the_frame_and_the_wake() {
        let m = include_str!("mod.rs");
        let (anims, looks) = (m.find("self.update_progress_anims(Instant::now());").unwrap(), m.find("let mut looks: Vec<scene::TabLook>").unwrap());
        assert!(anims < looks, "clocks first");
        assert!(m.contains("self.draw_inline_progress(&mut frame, id, rect);"));
        assert!(m.contains("let progress_due = self.progress_wake();"));
        assert!(m.contains("sel_scroll_due, frame_due, flicker_due, progress_due, sleep_due,"), "folded into the one wake array");
        assert!(m.contains("progress_frame: Option<Instant>,") && m.contains("progress_frame: None,"));
        let me = include_str!("progress_ui.rs").split("#[cfg(test)]").next().unwrap();
        assert!(me.contains("self.progress_frame = None;"), "a still bar lets the loop sleep");
        assert!(!me.contains("thread::spawn") && !me.contains("set_timer"), "no second timer");
        let req = include_str!("requests_ui.rs");
        assert!(req.contains("Request::Progress(_) => self.redraw_pane_window(pane),"));
        let look_fn = &req[req.find("pub(super) fn tab_look_with(").unwrap()..];
        let look_fn = &look_fn[..look_fn.find("\n    }\n").unwrap()];
        assert!(look_fn.contains("progress: self.tab_progress_look(t)"));
        assert!(include_str!("frames_ui.rs").contains("|| self.progress_frame.is_some()"));
        assert!(me.contains("progress_timeout.expired(now)") && me.contains("expire_progress"));
        assert!(me.contains("progress_timeout.deadline") && m.contains("progress_timeout_changed"));
        assert!(m.contains("sync_progress_timers(now)"));
        assert!(include_str!("arrange_ui.rs").contains("restore_progress(") && include_str!("arrange_ui.rs").contains("save_progress("));
    }
}
