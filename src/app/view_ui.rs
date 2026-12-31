//! View > Show Timestamps, Show Cursor Guide, and Find Cursor.

use std::time::{Duration, Instant};

use super::*;
use crate::scrollbar;
use crate::stamps;

/// Find Cursor stays at least this long, and while Win is held.
const FIND_CURSOR_HOLD: Duration = Duration::from_secs(1);
/// iTerm2's clear circle around the cursor, in pixels at 100%.
const FIND_CURSOR_RADIUS: f32 = 30.0;

impl App {
    /// The View commands here. Returns false for other selectors.
    pub(super) fn run_view_command(&mut self, selector: &str) -> bool {
        let Some(id) = self.focused_id() else { return false };
        // Greyed in the menu is refused from every entry point (a binding, the API).
        if !crate::browser_find::menu_enabled_on(selector, self.is_browser_pane(id)) {
            return true;
        }
        match selector {
            "toggleShowTimestamps:" => {
                let on = !self.stamps_on(id);
                self.show_stamps.insert(id, on);
                // An Adjacent column takes room or gives it back: the pty and tmux follow now.
                self.relayout();
            }
            "toggleCursorGuide:" => {
                let on = !self.guide_on(id);
                self.show_guide.insert(id, on);
            }
            "findCursor:" => self.find_cursor_until = Some(Instant::now() + FIND_CURSOR_HOLD),
            _ => return false,
        }
        self.sync_checks();
        self.redraw();
        true
    }

    pub(super) fn profile_of(&self, id: PaneId) -> Option<&Profile> {
        self.panes.get(&id).and_then(|p| self.store.get(&p.profile))
    }

    /// Timestamps show in a pane: its own choice, else its profile's Timestamps Visible.
    pub(super) fn stamps_on(&self, id: PaneId) -> bool {
        self.show_stamps.get(&id).copied().unwrap_or_else(|| self.profile_of(id).is_some_and(|p| p.bool("Timestamps Visible")))
    }

    /// The pane's Adjacent-timestamp mode while its timestamps show (`profile` is its profile when
    /// the pane is not in `panes` yet).
    fn stamp_mode_with(&self, id: PaneId, profile: Option<&Profile>) -> Option<stamps::Mode> {
        let on = self.show_stamps.get(&id).copied().unwrap_or_else(|| profile.is_some_and(|p| p.bool("Timestamps Visible")));
        on.then(|| stamps::Mode::from_style(profile.map_or(1, |p| p.int("Timestamps Style"))))
    }

    /// The width a pane's grid gives up for Adjacent timestamps, in pixels (0 for Over, Hover,
    /// or timestamps off).
    pub(super) fn stamp_room(&self, id: PaneId) -> f32 {
        self.stamp_mode_with(id, self.profile_of(id)).map_or(0.0, |m| stamps::room(m, self.scale()))
    }

    /// The width every pane's grid gives up to a legacy scrollbar (`HideScrollbar` and the
    /// overlay style give none): the part of a pane's room the window itself must plan for.
    pub(super) fn scroll_room(&self) -> f32 {
        scrollbar::room(self.scroll_style, self.globals.bool("HideScrollbar"), self.scale())
    }

    /// What pane `id` gives up at its right edge: the scrollbar's strip and the timestamp column.
    pub(super) fn pane_room(&self, id: PaneId) -> f32 {
        self.pane_room_with(id, self.profile_of(id))
    }

    /// `pane_room` for a pane that is not in `panes` yet (it is being started with `profile`).
    pub(super) fn pane_room_for(&self, id: PaneId, profile: &Profile) -> f32 {
        self.pane_room_with(id, Some(profile))
    }

    fn pane_room_with(&self, id: PaneId, profile: Option<&Profile>) -> f32 {
        margins::pane_room(self.scroll_style, self.globals.bool("HideScrollbar"), self.stamp_mode_with(id, profile), self.scale())
    }

    /// The pane's rectangle less its scrollbar and timestamp column: the margin painter's outer.
    pub(super) fn text_outer(&self, id: PaneId, rect: Rect) -> Rect {
        margins::text_outer(rect, self.pane_room(id))
    }

    /// The pane's text area: THE rectangle the grid, the pointer and everything drawn on the
    /// text share (B5), so tmux, resizes, snaps and hit tests agree with what is drawn.
    pub(super) fn text_rect(&self, id: PaneId, rect: Rect) -> Rect {
        margins::text_rect(rect, self.margins(), self.pane_room(id))
    }

    /// The Adjacent column: between the text and the scrollbar, the text's height.
    pub(super) fn stamp_column(&self, id: PaneId, rect: Rect) -> Option<Rect> {
        let room = self.stamp_room(id);
        if room <= 0.0 {
            return None;
        }
        let text = self.text_rect(id, rect);
        Some(Rect { x: rect.x + rect.w - self.scroll_room() - room, y: text.y, w: room, h: text.h })
    }

    /// The pane's scrollbar under (`x`, `y`): its pane, the pane's rectangle and the bar's
    /// geometry. None when the bar is hidden (`HideScrollbar`), when an overlay bar has no
    /// history to show, or when the point is on no bar.
    pub(super) fn scrollbar_at(&self, x: f32, y: f32) -> Option<(PaneId, Rect, scrollbar::Geometry)> {
        let (id, rect) = self.pane_at(x, y)?;
        let g = self.scrollbar_geometry(id, rect)?;
        let t = g.track;
        (x >= t.x && x < t.x + t.w && y >= t.y && y < t.y + t.h).then_some((id, rect, g))
    }

    /// The pane's scrollbar geometry now: None while hidden, or an overlay bar with nothing to
    /// scroll.
    fn scrollbar_geometry(&self, id: PaneId, rect: Rect) -> Option<scrollbar::Geometry> {
        if self.globals.bool("HideScrollbar") {
            return None;
        }
        let screen = self.panes.get(&id)?.screen();
        let g = screen.term().grid();
        scrollbar::geometry(rect, self.scroll_style, self.scale(), g.history_size(), g.screen_lines(), g.display_offset())
    }

    /// Whether the overlay style shows its thumb: under the pointer, while dragged, or for a
    /// second after the view moved. The legacy style always shows.
    fn scrollbar_shown(&self, id: PaneId) -> bool {
        self.scroll_style == scrollbar::Style::Legacy
            || self.scroll_hover == Some(id)
            || matches!(self.drag, Drag::Scrollbar { pane, .. } if pane == id)
            || self.scroll_seen.get(&id).is_some_and(|(_, until)| Instant::now() < *until)
    }

    /// The ticks along pane `id`'s bar (buffer lines, 0 the oldest): the open find bar's matches,
    /// then the buffer's marks by exit code, then the notes (`scrollbar::collect`). The two keys
    /// are the ones read when the pane started.
    ///
    /// Cached per pane: the buffer is walked only when the key changes (the find matches, the
    /// marks, notes, scrollback or screen: `Screen::tick_digest`), not on every frame.
    fn scrollbar_series(&self, id: PaneId) -> std::rc::Rc<scrollbar::Ticks> {
        let Some(p) = self.panes.get(&id) else { return Default::default() };
        let (locations, show_marks) = self.scroll_ticks.get(&id).copied().unwrap_or_else(|| (self.globals.bool("ShowLocationsInScrollbar"), self.globals.bool("ShowMarksInScrollbar")));
        if !locations {
            return Default::default();
        }
        let yellow = self.globals.bool("ShowYellowMarkForJobStoppedBySignal");
        // Marks and notes belong to the main screen: a full-screen app's screen shows none (and
        // its line count is not theirs).
        let alt = p.screen().term().mode().contains(alacritty_terminal::term::TermMode::ALT_SCREEN);
        let found = self.finds.get(&id).filter(|f| f.open).map(|f| &f.results.matches[..]).unwrap_or_default();
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (locations, show_marks, yellow, alt, p.screen().tick_digest(), found.len()).hash(&mut h);
            for m in found {
                m.start.row.hash(&mut h);
            }
            h.finish()
        };
        self.scroll_series.borrow_mut().entry(id).or_default().get(key, || {
            let history = p.screen().term().primary_grid().history_size() as i32;
            let search: Vec<usize> = found.iter().map(|m| m.start.row).collect();
            let (marks, notes) = if show_marks && !alt {
                let marks = {
                    let screen = p.screen();
                    screen.row_marks().into_iter().filter_map(|(line, mid)| Some((scrollbar::series_of_mark(screen.mark_code(mid)?, yellow), (line + history).max(0) as usize))).collect()
                };
                (marks, self.note_cells(id).into_iter().map(|(m, _, _)| m.start.row).collect())
            } else {
                (Vec::new(), Vec::new())
            };
            scrollbar::collect(locations, show_marks, &search, &marks, &notes)
        })
    }

    /// Drops a closed pane's scrollbar bookkeeping.
    pub(super) fn forget_scrollbar(&mut self, id: PaneId) {
        self.scroll_ticks.remove(&id);
        self.scroll_seen.remove(&id);
        self.scroll_series.get_mut().remove(&id);
    }

    /// Draws pane `id`'s scrollbar at the right edge of `rect`, in its own layer (popups drawn
    /// later cut it).
    pub(super) fn draw_scrollbar(&self, frame: &mut Frame, id: PaneId, rect: Rect, _cell: (f32, f32)) {
        let Some(g) = self.scrollbar_geometry(id, rect) else { return };
        if !self.scrollbar_shown(id) {
            return;
        }
        let hover = self.scroll_hover == Some(id) || matches!(self.drag, Drag::Scrollbar { pane, .. } if pane == id);
        scene::scrollbar(frame, &g, self.scroll_style, self.dark(), hover);
        // The ticks ride the bar, on its minimap rect (already narrow for the overlay style).
        let series = self.scrollbar_series(id);
        if !series.is_empty() {
            let screen = self.panes[&id].screen();
            let grid = screen.term().grid();
            let total = grid.history_size() + grid.screen_lines();
            scene::scrollbar_ticks(frame, g.minimap(self.dark(), self.scale()), &series, total, self.scale());
        }
    }

    /// A press on a scrollbar that only activates the window (or, under focus follows mouse,
    /// only focuses the pane) is consumed here: the bar does not page or start a drag for it.
    pub(super) fn bar_press_only_activates(&mut self, first: bool, x: f32, y: f32) -> bool {
        let Some((pane, _, _)) = self.scrollbar_at(x, y) else { return false };
        let (kind, counts) = mouse::first_click(first, self.pointer_mods().cmd, self.globals.bool("AlwaysAcceptFirstMouse"), self.globals.bool("FocusFollowsMouse"), self.focused_id() == Some(pane));
        self.first_mouse_down = counts;
        match kind {
            mouse::FirstClick::ActivateOnly => true,
            mouse::FirstClick::FocusOnly => {
                self.focus_stamped(pane);
                self.redraw();
                true
            }
            mouse::FirstClick::Normal => false,
        }
    }

    /// A press on a scrollbar: the thumb starts a drag, the track pages a screen; with nothing
    /// to scroll the press is swallowed (`scrollbar::press`). Any button is the bar's, never the
    /// program's or a selection's.
    pub(super) fn scroll_press(&mut self, button: MouseButton, x: f32, y: f32) -> bool {
        let Some((id, _, g)) = self.scrollbar_at(x, y) else { return false };
        let history = self.panes.get(&id).map_or(0, |p| p.screen().term().grid().history_size());
        if button != MouseButton::Left {
            return true;
        }
        self.focus_stamped(id);
        match scrollbar::press(&g, x, y, history) {
            scrollbar::Press::Pass | scrollbar::Press::Swallow => {}
            scrollbar::Press::Drag(grab) => self.drag = Drag::Scrollbar { pane: id, grab },
            scrollbar::Press::Page(up) => {
                if let Some(p) = self.panes.get_mut(&id) {
                    p.scroll(if up > 0 { Scroll::PageUp } else { Scroll::PageDown });
                }
            }
        }
        self.redraw();
        true
    }

    /// The thumb of pane `pane` follows the pointer to `y`.
    pub(super) fn scroll_drag_to(&mut self, pane: PaneId, grab: f32, y: f32) {
        let Some(rect) = self.pane_rect(pane) else { return };
        let Some(g) = self.scrollbar_geometry(pane, rect) else { return };
        let Some(p) = self.panes.get_mut(&pane) else { return };
        let (history, offset) = {
            let screen = p.screen();
            (screen.term().grid().history_size(), screen.term().grid().display_offset())
        };
        let target = scrollbar::offset_for_drag(&g, grab, y, history);
        if target != offset {
            p.scroll(Scroll::Delta(target as i32 - offset as i32));
            self.redraw();
        }
    }

    /// The wheel over a scrollbar scrolls its pane by the usual rule (acceleration included).
    /// Returns whether it was over one.
    pub(super) fn scroll_wheel(&mut self, dy: f32, precise: bool) -> bool {
        let (x, y) = self.cursor;
        let Some((id, _, _)) = self.scrollbar_at(x, y) else { return false };
        let prefs = crate::wheel::Prefs::from_globals(&self.globals);
        // The pane's own line height (its face, 13n).
        let ch = self.pane_cell(id).1 as f64 / self.scale() as f64;
        if let Some(p) = self.panes.get_mut(&id) {
            let lines = p.wheel.scroll.take(dy as f64, precise, ch, &prefs);
            if lines != 0.0 {
                p.scroll(Scroll::Delta(lines as i32));
            }
        }
        self.redraw();
        true
    }

    /// Notices a pane's view moving: an overlay bar then shows for a second. Redraws when the
    /// time is up, and says when to look next.
    pub(super) fn tick_scrollbars(&mut self) -> Option<Instant> {
        const SHOWN: Duration = Duration::from_secs(1);
        let now = Instant::now();
        let seen: Vec<(PaneId, usize)> = self.tabs.get(self.active).map(|t| t.layout.panes()).unwrap_or_default().into_iter().filter_map(|id| Some((id, self.panes.get(&id)?.screen().term().grid().display_offset()))).collect();
        self.scroll_seen.retain(|id, _| self.panes.contains_key(id));
        let mut moved = false;
        for (id, offset) in seen {
            match self.scroll_seen.get_mut(&id) {
                Some((last, until)) if *last != offset => {
                    (*last, *until) = (offset, now + SHOWN);
                    moved = true;
                }
                Some(_) => {}
                // First sight: the position, not a move.
                None => {
                    self.scroll_seen.insert(id, (offset, now));
                }
            }
        }
        let (due, expired) = scrollbar::fade_pass(self.scroll_seen.values_mut().map(|(_, until)| until), now);
        if moved || (expired && self.scroll_style == scrollbar::Style::Overlay) {
            self.redraw();
        }
        due
    }

    /// Windows' "Always show scrollbars" now: the style the panes size for. A change gives or
    /// takes the strip in every window (their ptys and tmux's report follow).
    pub(super) fn refresh_scroll_style(&mut self) {
        let style = scrollbar::current_style();
        if style != self.scroll_style {
            self.scroll_style = style;
            self.relayout_changed_windows();
        }
    }

    /// The cursor guide shows in a pane: its own choice, else its profile's Use Cursor Guide.
    pub(super) fn guide_on(&self, id: PaneId) -> bool {
        self.show_guide.get(&id).copied().unwrap_or_else(|| self.profile_of(id).is_some_and(|p| p.bool("Use Cursor Guide")))
    }

    /// Draws a pane's cursor guide and timestamps.
    pub(super) fn draw_view_extras(&self, frame: &mut Frame, id: PaneId, rect: Rect, cell: (f32, f32)) {
        let Some(p) = self.panes.get(&id) else { return };
        let inner = self.text_rect(id, rect);
        let (offset, lines, cursor_line, fg, bg) = {
            let screen = p.screen();
            let grid = screen.term().grid();
            (grid.display_offset() as i32, grid.screen_lines() as i32, grid.cursor.point.line.0, screen.palette.fg, screen.palette.bg)
        };
        if self.guide_on(id) {
            let row = cursor_line + offset;
            if (0..lines).contains(&row) {
                let dark = self.dark();
                let profile = self.profile_of(id);
                let color = profile.map_or(crate::palette::rgb(0xa6, 0xe8, 0xff), |pr| pr.color_for("Cursor Guide Color", dark));
                let alpha = profile
                    .and_then(|pr| pr.get("Cursor Guide Color"))
                    .and_then(|v| v.get("a").and_then(|a| a.as_float()))
                    .unwrap_or(0.25) as f32;
                scene::cursor_guide(frame, inner, cell, row as usize, rgba(color, alpha));
            }
        }
        if self.stamps_on(id) {
            // Hover (2) shows them only while the pointer is over the right edge of the pane.
            let mode = stamps::Mode::from_style(self.profile_of(id).map_or(1, |pr| pr.int("Timestamps Style")));
            let (x, y) = self.cursor;
            let near = x >= inner.x + inner.w - 12.0 * cell.0 && x <= inner.x + inner.w && y >= inner.y && y <= inner.y + inner.h;
            if mode != stamps::Mode::Hover || near {
                let labels = self.stamp_labels(id);
                scene::timestamps(frame, &labels, inner, cell, self.stamp_column(id, rect).filter(|_| mode == stamps::Mode::Adjacent), (fg, bg));
            }
        }
    }

    /// The timestamp labels of the pane's screen rows: the time of day by age, or with a baseline set
    /// (from the timestamp margin's menu) the distance from it (`iTermTimestampDrawHelper.m:416-427`).
    pub(super) fn stamp_labels(&self, id: PaneId) -> Vec<(usize, String)> {
        let Some(p) = self.panes.get(&id) else { return Vec::new() };
        let screen = p.screen();
        let grid = screen.term().grid();
        let (offset, lines) = (grid.display_offset() as i32, grid.screen_lines() as i32);
        let baseline = self.ts_baseline.get(&id).copied().unwrap_or(0.0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        (0..lines)
            .filter_map(|row| {
                let t = screen.row_time(row - offset) as u64;
                (t > 0).then(|| (row as usize, if baseline != 0.0 { stamps::relative(t as f64 - baseline) } else { stamps::label(now.saturating_sub(t), &stamps::local(t)) }))
            })
            .collect()
    }

    /// The pane's relative-timestamp baseline: set to the time a row was written, or cleared with 0.
    pub(super) fn set_timestamp_baseline(&mut self, id: PaneId, baseline: f64) {
        if baseline == 0.0 {
            self.ts_baseline.remove(&id);
        } else {
            self.ts_baseline.insert(id, baseline);
        }
        self.redraw();
    }

    /// The menu of a right click on the timestamps in the margin (`contextMenuClickIsOnTimestamps:`,
    /// `PTYTextView+ARC.m:2722-2748`): when the pointer is over a label block of a row that has a time,
    /// Set Baseline for Relative Timestamps and Disable Relative Timestamps. None elsewhere.
    pub(super) fn timestamp_menu(&mut self, id: PaneId) -> Option<Vec<crate::ctx_menu::Row>> {
        if !self.stamps_on(id) {
            return None;
        }
        let (x, y) = self.cursor;
        let (hit, rect) = self.pane_at(x, y)?;
        if hit != id {
            return None;
        }
        let cell = self.pane_cell(id);
        let inner = self.text_rect(id, rect);
        let mode = stamps::Mode::from_style(self.profile_of(id).map_or(1, |pr| pr.int("Timestamps Style")));
        let near = x >= inner.x + inner.w - 12.0 * cell.0;
        if mode == stamps::Mode::Hover && !near {
            return None;
        }
        let labels = self.stamp_labels(id);
        let row = ((y - inner.y) / cell.1).floor();
        if row < 0.0 || !labels.iter().any(|(r, _)| *r as f32 == row) {
            return None;
        }
        // The block: Adjacent ends at the column's right edge, the others at the pane's.
        let left = match self.stamp_column(id, rect).filter(|_| mode == stamps::Mode::Adjacent) {
            Some(col) => (col.x + col.w - stamps::block_width(cell.0, &labels)).max(inner.x),
            None => {
                let widest = labels.iter().map(|(_, t)| t.chars().count()).max().unwrap_or(0) as f32;
                inner.x + inner.w - (widest + 2.0) * cell.0
            }
        };
        if x < left {
            return None;
        }
        let p = self.panes.get(&id)?;
        let offset = p.screen().term().grid().display_offset() as i32;
        let clicked = p.screen().row_time(row as i32 - offset) as f64;
        if clicked == 0.0 {
            return None;
        }
        let mut pend = super::ctx_menu_app::CtxPending::for_pane(id, Vec::new());
        pend.set_stamp(clicked);
        self.ctx_pending = Some(pend);
        Some(crate::ctx_menu::timestamp_rows(self.ts_baseline.get(&id).copied().unwrap_or(0.0), clicked))
    }

    /// The pointer is within 12 columns of the right edge of a pane that shows Hover
    /// timestamps.
    pub(super) fn near_stamp_edge(&self) -> bool {
        let (x, y) = self.cursor;
        let Some((id, rect)) = self.pane_at(x, y) else { return false };
        let cell = self.pane_cell(id);
        if !self.stamps_on(id) || self.profile_of(id).map_or(1, |p| p.int("Timestamps Style")) != 2 {
            return false;
        }
        let inner = self.text_rect(id, rect);
        x >= inner.x + inner.w - 12.0 * cell.0
    }

    /// Shows a short message at the bottom of the window for 3 seconds.
    pub(super) fn show_toast(&mut self, text: &str) {
        self.toast = Some((text.to_string(), Instant::now() + Duration::from_secs(3)));
        self.redraw();
    }

    /// When the toast goes away; redraws once it has.
    pub(super) fn toast_due(&mut self) -> Option<Instant> {
        let until = self.toast.as_ref()?.1;
        if Instant::now() >= until {
            self.toast = None;
            self.redraw();
            return None;
        }
        Some(until)
    }

    /// Draws synchronized updates whose time ran out (a program that never ended one), and
    /// says when the next one is due.
    pub(super) fn flush_due_syncs(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let mut flushed = false;
        for p in self.panes.values_mut() {
            flushed |= p.flush_due_sync(now);
        }
        if flushed {
            self.redraw();
        }
        self.panes.values().filter_map(|p| p.sync_deadline()).min()
    }

    /// Animated images on screen: redraws when a frame is due, and says when the next one is.
    pub(super) fn next_animation_frame(&mut self) -> Option<Instant> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let tab = self.tabs.get(self.active)?;
        let next = tab
            .layout
            .panes()
            .iter()
            .filter_map(|id| self.panes.get(id))
            // Stop Animating holds an image on its frame: it has no next one.
            .filter_map(|p| p.screen().images.by_id.values().filter_map(|img| if img.paused.is_some() { None } else { scene::ms_to_next_frame(&img.frames, now) }).min())
            .min()?;
        if self.anim_due.is_some_and(|due| Instant::now() >= due) {
            self.redraw();
        }
        // Frames shorter than 20 ms (a GIF quirk) draw at 50 frames a second.
        let due = Instant::now() + Duration::from_millis(next.max(20));
        self.anim_due = Some(due);
        Some(due)
    }

    /// Kitty animations run while a window on screen draws their image: redraws the window
    /// whose image shows another frame, and says when to look again.
    pub(super) fn tick_kitty_animations(&mut self) -> Option<Instant> {
        let now = Instant::now();
        if self.kitty_wake.wake_at().is_some_and(|t| now >= t) {
            self.kitty_wake.wake_fired();
        }
        // Nothing animated is on screen: no lock is taken.
        if self.kitty_drawn.is_empty() && self.windows.parked().all(|(_, s)| s.kitty_drawn.is_empty()) {
            self.kitty_wake.wake_fired();
            return None;
        }
        let hz = self.gpu.as_ref().and_then(|g| g.display_hz);
        let period = crate::cadence::shortest_interval(&self.cadence_prefs(), hz);
        if let Some(t) = self.kitty_moved_at.map(|t| t + period).filter(|&t| now < t) {
            return Some(t);
        }
        let on_screen = |g: &Gpu| frames_ui::window_on_screen(g.window.is_visible(), g.window.is_minimized(), None);
        let clock = crate::anim_refresh::now();
        let (mut next, mut moved): (Option<f64>, bool) = (None, false);
        let panes = &self.panes;
        // Only the panes that drew an animation are locked.
        let mut advance = |drawn: &[u64], drew: &[PaneId]| {
            let mut changed = false;
            for p in drew.iter().filter_map(|id| panes.get(id)) {
                let (c, due) = p.screen().advance_kitty_animations(drawn, clock);
                changed |= c;
                next = next.into_iter().chain(due).reduce(f64::min);
            }
            moved |= changed;
            changed
        };
        let shown = !self.resident && self.gpu.as_ref().is_some_and(on_screen) && self.hotkey.as_ref().is_none_or(|h| h.shown);
        let redraw_here = shown && !self.kitty_drawn.is_empty() && advance(&self.kitty_drawn, &self.kitty_panes);
        for (_, s) in self.windows.parked() {
            if let Some(g) = s.gpu.as_ref().filter(|g| on_screen(g))
                && s.hotkey.as_ref().is_none_or(|h| h.shown)
                && !s.kitty_drawn.is_empty()
                && advance(&s.kitty_drawn, &s.kitty_panes)
            {
                g.redraw();
            }
        }
        if redraw_here {
            self.redraw();
        }
        if moved {
            self.kitty_moved_at = Some(now);
        }
        let wait = next.map(|due| Duration::try_from_secs_f64(due - clock).unwrap_or_default().max(Duration::from_millis(1)));
        crate::anim_refresh::next_wake(&mut self.kitty_wake, now, wait, period)
    }

    /// Draws Find Cursor over the whole window while it is up.
    pub(super) fn draw_find_cursor(&self, frame: &mut Frame, area: Rect, cell: (f32, f32)) {
        if self.find_cursor_until.is_none() {
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else { return };
        let Some((_, rect)) = self.visible(tab).into_iter().find(|(id, _)| *id == tab.focused()) else { return };
        let Some(p) = self.panes.get(&tab.focused()) else { return };
        let inner = self.text_rect(tab.focused(), rect);
        let screen = p.screen();
        let grid = screen.term().grid();
        let row = grid.cursor.point.line.0 + grid.display_offset() as i32;
        // Where the row draws the cursor's cell (a right-to-left row reorders it).
        let col = if row >= 0 { screen.visual_col(row as usize, grid.cursor.point.column.0) } else { grid.cursor.point.column.0 };
        drop(screen);
        // The middle of the cell as drawn: a natural-width row can draw it narrower or wider (3d08ff7c9).
        let layout = u32::try_from(row).ok().and_then(|r| self.drawn_layout(tab.focused(), inner, r));
        let center = (inner.x + scene::cell_middle(layout.as_deref(), col, cell.0), inner.y + (row as f32 + 0.5) * cell.1);
        scene::find_cursor(frame, area, center, FIND_CURSOR_RADIUS * self.scale());
    }

    /// Ends Find Cursor once its time is up and Win is no longer held. Returns when to
    /// look again.
    pub(super) fn tick_find_cursor(&mut self) -> Option<Instant> {
        let until = self.find_cursor_until?;
        if Instant::now() < until {
            return Some(until);
        }
        if self.pointer_mods().cmd {
            // Held: look again soon, and end when Win comes up.
            return Some(Instant::now() + Duration::from_millis(100));
        }
        self.find_cursor_until = None;
        self.redraw();
        None
    }
}
