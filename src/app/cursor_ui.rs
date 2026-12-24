//! The text cursor on screen: what `scene::pane_with` is told to draw for each pane, and the
//! clocks behind it.

use super::*;
use crate::cursor_anim::{self, Metrics};
use crate::cursor_look::{CursorLook, Geometry};

impl App {
    /// How the cursor of `pane` is drawn. `visible` is whether it is shown at all (an Auto
    /// Composer's cover); the blink phase is folded in here. `App.cursor` is the mouse pointer,
    /// never read here.
    pub(super) fn cursor_look_for(&self, pane: PaneId, focused: bool, visible: bool) -> CursorLook {
        let hide_unfocused = self.panes.get(&pane).and_then(|p| self.store.get(&p.profile)).is_some_and(|p| p.bool("Cursor Hidden When Unfocused"));
        // Smooth blink: the cursor is drawn at the fade's alpha whatever the on/off phase.
        let smooth = self.cursor_alpha.filter(|_| focused);
        // Smart Cursor Color (light or dark variant); the scene applies it to a focused box only,
        // whatever shape a program asked for.
        let dark = self.dark();
        let smart = self.panes.get(&pane).and_then(|p| self.store.get(&p.profile)).filter(|p| p.bool_for("Smart Cursor Color", dark)).map(|_| {
            let t = |key: &str, default: f64| self.globals.number(key).unwrap_or(default).clamp(0.0, 1.0) as f32;
            (t("SmartCursorColorBgThreshold", 0.5), t("SmartCursorColorFgThreshold", 0.75))
        });
        // Cursor Boost (light or dark variant, 0 to 0.8), Cursor Shadow, and the outline.
        let profile = self.panes.get(&pane).and_then(|p| self.store.get(&p.profile));
        let boost = profile.map_or(0.0, |p| p.float_for("Cursor Boost", dark).clamp(0.0, 0.8) as f32);
        let shadow = profile.is_some_and(|p| p.bool("Cursor Shadow"));
        let outline = self.globals.bool("DrawOutlineAroundCursor");
        let offset = self.panes.get(&pane).and_then(|p| p.motion.slide.as_ref()).and_then(|s| s.offset(Instant::now(), self.slide_duration())).unwrap_or((0.0, 0.0));
        let smear = self.panes.get(&pane).and_then(|p| p.motion.smear.as_ref()).and_then(|s| s.polygon(Instant::now(), self.smear_duration()));
        CursorLook {
            offset,
            smear,
            boost,
            shadow,
            outline,
            hide_unfocused,
            esc_flash: self.esc_flashing(pane),
            alpha: smooth.unwrap_or(1.0),
            smart,
            geometry: Geometry::from_globals(&self.globals, self.scale(), self.pane_base_cell(pane)),
            ime: self.ime_drawn(pane).filter(|_| focused),
            ..CursorLook::shown(visible && (smooth.is_some() || self.cursor_visible_now(pane, focused)))
        }
    }

    /// True when the on/off blink clock should run: the key window's focused pane's cursor
    /// blinks (and the smooth blink is not fading it instead), or blinking text is on show.
    /// The terminal's own style is read, not the profile: it carries a program's change where
    /// "Allow Change Cursor Blink" lets it.
    pub(super) fn blink_clock_needed(&self) -> bool {
        let cursor = self.focused && self.cursor_alpha.is_none() && self.tabs.get(self.active).and_then(|t| self.panes.get(&t.focused())).is_some_and(|p| scene::cursor_blinks_shown(&*p.screen()));
        blink_needed(cursor, self.focused && self.text_blinking)
    }

    /// Whether the key window shows a pane whose profile allows blinking text and whose screen
    /// has some (iTerm2's `textViewWillNeedUpdateForBlink`). An unfocused window's blinking
    /// text rests visible. A walk of every visible cell: `tick_cursor` runs it once per pass and
    /// the answer waits in `text_blinking` for the clock and the frame cadence.
    fn scan_text_blinks(&self) -> bool {
        self.focused && self.tabs.get(self.active).is_some_and(|t| self.visible(t).into_iter().any(|(id, _)| self.panes.get(&id).is_some_and(|p| {
            let screen = p.screen();
            screen.blink_allowed && screen.has_blinking_text()
        })))
    }

    /// Whether the blink phase leaves `pane`'s cursor drawn. Only the key window's focused pane
    /// (`focused`) can meet the blink condition; every other pane answers true.
    pub(super) fn cursor_visible_now(&self, pane: PaneId, focused: bool) -> bool {
        let Some(p) = self.panes.get(&pane) else { return true };
        let still = p.motion.since_moved(Instant::now());
        !cursor_anim::blink_condition(p.screen().cursor_blinks(), focused, still) || self.blink.visible
    }

    /// Advances the blink clock and asks for a redraw when the phase flips. Returns the next
    /// flip, or None when nothing blinks (the loop then sleeps).
    pub(super) fn tick_cursor(&mut self) -> Option<Instant> {
        let now = Instant::now();
        self.text_blinking = self.scan_text_blinks();
        let slide = self.tick_slides(now);
        let blink = self.tick_blink(now);
        self.cursor_due = [slide, blink].into_iter().flatten().min();
        self.cursor_due
    }

    /// `CursorSlideAnimationDuration` as a Duration (default 0.05 s).
    fn slide_duration(&self) -> Duration {
        Duration::try_from_secs_f64(self.globals.number("CursorSlideAnimationDuration").unwrap_or(0.05)).unwrap_or(Duration::ZERO)
    }

    /// `CursorSmearAnimationDuration` as a Duration (default 0.1 s).
    fn smear_duration(&self) -> Duration {
        Duration::try_from_secs_f64(self.globals.number("CursorSmearAnimationDuration").unwrap_or(0.1)).unwrap_or(Duration::ZERO)
    }

    /// Keeps frames coming while a slide or smear runs (one clock for both): a frame each
    /// `FAST_GAP`, and a last one at rest when it ends. Returns the next frame's time, None
    /// when nothing runs.
    fn tick_slides(&mut self, now: Instant) -> Option<Instant> {
        let duration = self.slide_duration();
        let smear_duration = self.smear_duration();
        // Panes are shared by every window: a slide in a background window still runs out
        // (its own window repaints for it), whichever window's clock this is.
        let mut running: Vec<PaneId> = Vec::new();
        let mut ended: Vec<PaneId> = Vec::new();
        for (id, p) in self.panes.iter_mut() {
            let a = p.motion.advance(now, duration, smear_duration);
            if a.running {
                running.push(*id);
            }
            if a.ended {
                ended.push(*id);
            }
        }
        for id in ended {
            self.redraw_pane_window(id);
        }
        if running.is_empty() {
            self.anim_frame = None;
            return None;
        }
        let due = self.anim_frame.unwrap_or(now);
        if now >= due {
            for id in running {
                self.redraw_pane_window(id);
            }
            self.anim_frame = Some(now + crate::cadence::FAST_GAP);
        }
        self.anim_frame
    }

    /// The blink clocks: the smooth blink's (the cursor's fade) and the on/off blink's (the
    /// cursor without a fade, and blinking text, which keeps its clock under a smooth blink).
    /// Returns the earlier due time.
    fn tick_blink(&mut self, now: Instant) -> Option<Instant> {
        let text = self.text_blinking;
        let smooth = self.tick_smooth_blink(now, text).flatten();
        let onoff = self.tick_onoff_blink(now);
        [smooth, onoff].into_iter().flatten().min()
    }

    /// The on/off blink: flips the phase while `blink_clock_needed`, else rests it visible.
    fn tick_onoff_blink(&mut self, now: Instant) -> Option<Instant> {
        if self.blink_clock_needed() {
            let half = cursor_anim::half_period(self.globals.number("TimeBetweenBlinks").unwrap_or(0.5));
            let (changed, next) = self.blink.tick(now, half);
            if changed {
                self.redraw_here();
            }
            Some(next)
        } else {
            // Nothing blinks: the phase rests visible, and a later start begins a fresh period.
            if !self.blink.visible {
                self.blink.visible = true;
                self.redraw_here();
            }
            self.blink.flipped = now;
            None
        }
    }

    /// The smooth blink (`iTermCursorBlinkFadeAnimator`): None when the focused pane's profile
    /// has it off (the on/off blink runs instead), else Some(the next frame, if any). The alpha
    /// is stored for drawing; a redraw is asked only when it changed, so a dwell sleeps and a
    /// fade runs frame by frame (`FAST_GAP`).
    fn tick_smooth_blink(&mut self, now: Instant, text_blinks: bool) -> Option<Option<Instant>> {
        let pane = self.tabs.get(self.active).map(|t| t.focused());
        let p = pane.and_then(|id| self.panes.get(&id));
        let smooth = p.and_then(|p| self.store.get(&p.profile)).filter(|prof| prof.bool("Cursor Smooth Blink")).map(crate::cursor_anim::FadeTimes::from_profile);
        let (Some(p), Some(times)) = (p, smooth) else {
            self.blink_fade = Default::default();
            self.cursor_alpha = None;
            return None;
        };
        // The fade owns the cursor's look: the on/off phase rests visible, so turning smooth
        // blink off never starts with the cursor hidden. Blinking text keeps the phase moving.
        if smooth_pins_phase(text_blinks) {
            self.blink.visible = true;
            self.blink.flipped = now;
        }
        let blinks = scene::cursor_blinks_shown(&*p.screen());
        let since = p.motion.since_moved(now);
        let condition = cursor_anim::blink_condition(blinks, self.focused, since);
        let (alpha, next) = self.blink_fade.alpha(condition, now, &times);
        let changed = self.cursor_alpha != Some(alpha);
        self.cursor_alpha = Some(alpha);
        if changed {
            self.redraw_here();
        }
        let wake = if condition {
            next.map(|d| now + d.max(crate::cadence::FAST_GAP))
        } else if self.focused && blinks && since != Duration::MAX && since <= cursor_anim::MOVE_HOLD {
            // Solid after a move: wake when the hold ends and the blink may start.
            Some(now + (cursor_anim::MOVE_HOLD - since) + Duration::from_millis(1))
        } else {
            None
        };
        Some(wake)
    }

    /// Feeds the cursor of every visible pane of the active tab to its `Motion`, before the
    /// frame's pane loop borrows the tab (the loop only reads `Motion`).
    pub(super) fn prepare_cursors(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let panes: Vec<(PaneId, Rect)> = self.visible(tab).into_iter().map(|(id, rect)| (id, self.text_rect(id, rect))).collect();
        self.ime_sync();
        let now = Instant::now();
        let shown: Vec<PaneId> = panes.iter().map(|(id, _)| *id).collect();
        for (id, inner) in panes {
            self.note_cursor_moves(id, inner, now);
        }
        // A pane of this window that is not on screen (another tab) forgets its place, so showing
        // it again never animates from a stale rect. Other windows' panes are left to their own
        // frames.
        let own: Vec<PaneId> = self.tabs.iter().flat_map(|t| t.layout.panes()).collect();
        for id in cursor_anim::to_forget(&own, &shown) {
            if let Some(p) = self.panes.get_mut(&id) {
                p.motion.forget();
            }
        }
    }

    /// Notes `pane`'s cursor for a frame. iTerm2 compares the screen-relative grid point
    /// (`PTYTextView.m:2098`, `iTermTextDrawingHelper.m:3896`), so scrolling output under a
    /// cursor on the last row is no move; a hidden cursor leaves the stored cell alone. Then it
    /// starts a slide for a move of the pixel rect that qualifies (`PTYTextView.m:1590-1644`).
    fn note_cursor_moves(&mut self, pane: PaneId, inner: Rect, now: Instant) {
        let (cell, base, scale) = (self.pane_cell(pane), self.pane_base_cell(pane), self.scale());
        let focused = self.focused && self.tabs.get(self.active).is_some_and(|t| t.focused() == pane);
        let geometry = Geometry::from_globals(&self.globals, scale, base);
        let duration = self.slide_duration();
        let max_cells = self.globals.int("CursorSlideAnimationMaxCells");
        let min_distance = self.globals.number("CursorAnimationMinDistance").unwrap_or(150.0) as f32 * scale;
        let input_window = self.globals.number("CursorAnimationInputWindow").unwrap_or(1.0);
        let slide_on = self.panes.get(&pane).and_then(|p| self.store.get(&p.profile)).is_some_and(|p| p.bool("Cursor Smooth Slide"));
        let (animate, interactive_only) = self.panes.get(&pane).and_then(|p| self.store.get(&p.profile)).map_or((false, false), |p| (p.bool("Animate Movement"), p.bool("Animate Movement Only in Interactive Apps")));
        let hide_unfocused = self.panes.get(&pane).and_then(|p| self.store.get(&p.profile)).is_some_and(|p| p.bool("Cursor Hidden When Unfocused"));
        // A cursor that just moved is solid (the blink restarts), so only a hidden one is not drawn.
        let drawn = !(hide_unfocused && !focused);
        let Some(p) = self.panes.get_mut(&pane) else { return };
        let key_cursor = focused && p.at_password_prompt();
        let (alt, shape, scrolled, screen_cell, point) = {
            let screen = p.screen();
            let content = screen.term().renderable_content();
            (screen.alt_screen(), content.cursor.shape, content.display_offset, scene::cursor_cell(&screen), screen.term().grid().cursor.point)
        };
        let hidden_cell = screen_cell.map(|_| (i64::from(point.line.0), point.column.0));
        p.motion.note(hidden_cell, now);
        p.motion.metrics_changed(Metrics { cell, base, scale, pane: inner, scrolled, alt });
        let Some((row, col, wide)) = screen_cell else {
            p.motion.last_rect = None;
            return;
        };
        let rect = crate::cursor_look::cursor_rect(&geometry, shape, (inner.x, inner.y), cell, row, col, wide);
        let slide_ok = slide_on && cursor_anim::slide_allowed(shape, focused, drawn, key_cursor);
        // iTerm2 animates only a solid rectangle: a bar, an underline or a focused box (the
        // blink phase does not matter); a hollow box forgets where it was
        // (`PTYTextView.m:1600`, `iTermTextDrawingHelper.m:3804`).
        let solid_line = matches!(shape, alacritty_terminal::vte::ansi::CursorShape::Underline | alacritty_terminal::vte::ansi::CursorShape::Beam);
        let solid = drawn && !key_cursor && (solid_line || (focused && shape == alacritty_terminal::vte::ansi::CursorShape::Block));
        let smear_ok = solid && animate && cursor_anim::smear_gate_is_open(interactive_only, alt, p.last_user_input, now, input_window);
        let rule = cursor_anim::MoveRule { slide_ok, max_cells, cell_w: cell.0, smear_ok, min_distance };
        match p.motion.classify(rect, inner, rule) {
            Some(cursor_anim::Started::Slide(from, to)) => p.motion.begin_slide(from, to, now, duration),
            Some(cursor_anim::Started::Smear(from, to)) => p.motion.begin_smear(from, to, now),
            None => {}
        }
        if !solid {
            p.motion.last_rect = None;
        }
    }
}

/// Whether the blink clock runs: the cursor blinks on and off, or text blinks. One clock serves
/// both (iTerm2 flips one `blinkingItemsVisible`), so a steady cursor over blinking text still
/// asks `tick_cursor` for the next flip.
pub(super) fn blink_needed(cursor_blinks: bool, text_blinks: bool) -> bool {
    cursor_blinks || text_blinks
}

/// Whether the smooth blink pins the on/off phase visible. It does unless text blinks, which
/// needs the phase to move while the fading cursor ignores it.
fn smooth_pins_phase(text_blinks: bool) -> bool {
    !text_blinks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blink_timer_follows_blinking_text() {
        assert!(!blink_needed(false, false));
        assert!(blink_needed(true, false));
        // A steady cursor over blinking text still asks for the next flip.
        assert!(blink_needed(false, true));
        assert!(blink_needed(true, true));
    }

    #[test]
    fn smooth_blink_does_not_stop_text_blink() {
        // Smooth blink owns the cursor, so the on/off clock serves the text alone.
        let (smooth, steady_cursor) = (true, false);
        assert!(blink_needed(steady_cursor && !smooth, true), "text blinks under smooth blink");
        assert!(!smooth_pins_phase(true), "the phase is left to the text clock");
        // Without blinking text the phase rests visible, as 13k ruled.
        assert!(!blink_needed(true && !smooth, false));
        assert!(smooth_pins_phase(false));
    }

    #[test]
    fn input_window_and_user_input_routes_are_wired() {
        let cursor_ui = include_str!("cursor_ui.rs").split("#[cfg(test)]").next().unwrap();
        let note = &cursor_ui[cursor_ui.find("fn note_cursor_moves").unwrap()..];
        assert!(note.contains("CursorAnimationInputWindow"));
        assert!(note.contains("p.last_user_input"));
        assert!(note.contains("cursor_anim::smear_gate_is_open("));
        assert!(note.contains("cursor_anim::slide_allowed("));
        let broadcast = include_str!("broadcast_ui.rs").split("#[cfg(test)]").next().unwrap();
        let domain = &broadcast[broadcast.find("fn write_to_domain").unwrap()..];
        let domain = &domain[..domain.find("\n    /// Shell > Broadcast").unwrap()];
        assert!(domain.contains("p.note_user_input()"));
        let mouse = include_str!("mouse_ui.rs").split("#[cfg(test)]").next().unwrap();
        let report = &mouse[mouse.find("fn write_mouse_report").unwrap()..];
        let report = &report[..report.find("\n    /// DEC mode 2048").unwrap()];
        assert!(report.contains("p.note_user_input()"));
        let tmux_tabs = include_str!("tmux_tabs_ui.rs").split("#[cfg(test)]").next().unwrap();
        let tmux_key = &tmux_tabs[tmux_tabs.find("fn tmux_key_by_name").unwrap()..];
        let tmux_key = &tmux_key[..tmux_key.find("\n    /// A tmux pane that takes focus").unwrap()];
        assert!(tmux_key.contains("p.note_user_input()"));
    }
}
