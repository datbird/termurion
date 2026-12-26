//! The wheel path of one pane and the alternate-scroll question (milestone 13j): which of
//! arrows, a swallowed event, mouse reports or the history a wheel event does, and the bar
//! that offers to turn arrows on. Only the person's wheel and keys reach it: arrows and the
//! inferrer never see an API call, a program's output, or a pane the pointer is not over.

use super::*;
use crate::alt_infer::{self, Change};
use crate::wheel::{self, AltScroll, AltSwitches};

impl App {
    /// The switches that can turn alternate scroll on for `id` right now.
    fn alt_switches(&self, id: PaneId) -> AltSwitches {
        let Some(p) = self.panes.get(&id) else {
            return AltSwitches { advanced: false, profile_auto: false, profile_vertical_only: false, term_1007: false };
        };
        let profile = self.store.get(&p.profile).unwrap_or_else(|| self.store.default_profile());
        AltSwitches {
            advanced: self.globals.bool("AlternateMouseScroll"),
            profile_auto: profile.bool("Automatically Enable Alternate Mouse Scroll"),
            profile_vertical_only: profile.bool("Restrict Alternate Mouse Scroll to Vertical"),
            term_1007: p.screen().alternate_scroll_mode(),
        }
    }

    /// Ctrl+wheel as the pinch gesture (`PseudoTerminal.m:1751-1773`): true when the event was
    /// the pinch's. One notch is one font step. Only `wheel` calls it, after every UI wheel
    /// handler and the overlay hold, over a pane (P15).
    pub(super) fn pinch(&mut self, ev: wheel::Event) -> bool {
        if !wheel::is_pinch(self.mods, self.globals.bool("PinchToChangeFontSizeDisabled")) {
            return false;
        }
        let step = self.magnifier.add(wheel::pinch_amount(ev.dy, WHEEL_LINES as f64), Instant::now());
        if step != 0 {
            self.adjust_font_size(step);
            self.redraw();
        }
        true
    }

    /// The pointer entered this window (`WindowEvent::CursorEntered`, the window already
    /// current): with focus follows mouse it makes the window key while Termurion is active, or
    /// takes the foreground for it when `StealKeyFocus` says so (`FFM:107-165`). Never from a
    /// Termurion dialog, a password prompt or a waiting approval, and never for a hidden hotkey
    /// window. The pane under the pointer is focused by `mouse_move` as before.
    pub(super) fn ffm_enter(&mut self) {
        self.ffm_entered = false;
        let ffm = self.globals.bool("FocusFollowsMouse");
        if !ffm || !matches!(self.drag, Drag::None) {
            return;
        }
        let now = pointer_screen();
        // The refusal point (the pointer where Termurion became active) holds until it moves.
        let moved = self.ffm_saved.is_none_or(|s| Some(s) != now);
        if moved {
            self.ffm_saved = None;
        }
        let enter = mouse::ffm_on_enter(ffm, self.globals.bool("StealKeyFocus"), self.app_active, moved);
        let Some(hwnd) = self.hwnd() else { return };
        let front = hotkey_ui::foreground();
        if front == hwnd || self.windows.current().is_some_and(|k| self.hidden_hotkey_key(k)) {
            return;
        }
        if !mouse::ffm_may_act(enter, self.ffm_front(front), self.focused_password_prompt(), !self.orch_waits.is_empty(), self.ffm_composing()) {
            return;
        }
        match enter {
            mouse::Enter::MakeKey => {
                if let Some(id) = self.current_window() {
                    self.focus_terminal_window(id);
                }
            }
            mouse::Enter::Steal => {
                // Windows may refuse and flash the taskbar button instead; that is its rule.
                crate::platform::window::set_foreground(hwnd);
            }
            mouse::Enter::Nothing => {}
        }
    }

    /// True while an IME composition is open in any Termurion window (13k's IME state is per
    /// window: the live one and every parked one): focus follows mouse never moves the keyboard
    /// away from it.
    fn ffm_composing(&self) -> bool {
        self.ime.composing() || self.windows.parked().any(|(_, w)| w.ime.composing())
    }

    /// Plain focus follows mouse inside a window, on a pointer move over pane `id`
    /// (`PaneFocusFollowsMouse.pointerMoved`): `ffm::decide` says whether the pointer entered a
    /// pane, or with "FFM Including Subviews" a field in it; moving within one thing changes
    /// nothing, so a field the person is typing in keeps focus. Only in the key window with no
    /// dialog or approval waiting (`iTermFocusFollowsMouse.swift:118-158`), never at a password
    /// prompt (Termurion's own guard), never while composing (13k). A pane entered while an
    /// approval is open is focused when it ends (`ffm_sheet_ended`).
    pub(super) fn ffm_pane_focus(&mut self, id: PaneId, at: (f32, f32)) {
        if !self.globals.bool("FocusFollowsMouse") {
            return;
        }
        let include = self.globals.bool(crate::ffm::SUBVIEWS_KEY);
        let view = if include { self.ffm_view_at(at.0, at.1) } else { crate::ffm::View::Nothing };
        let now = crate::ffm::Target::new(id, view);
        if self.ffm.check_frozen(at, now) {
            return;
        }
        let (prev, still, dragging) = (self.ffm.prev, self.ffm.at == Some(at), self.pointer_down.is_some());
        self.ffm.at = Some(at);
        if !dragging {
            self.ffm.prev = now;
        }
        let Some(go) = crate::ffm::decide(prev, now, include, dragging, still) else { return };
        if !mouse::ffm_pane_may_focus(self.focused, !self.orch_waits.is_empty(), self.focused_password_prompt(), self.ffm_composing()) {
            self.ffm.blocked = (self.focused && !self.orch_waits.is_empty()).then_some(id);
            return;
        }
        self.ffm.blocked = None;
        self.ffm_go(go);
    }

    /// Freezes focus follows mouse at the pointer's current location until it moves.
    pub(super) fn ffm_freeze(&mut self) {
        if !self.globals.bool("FocusFollowsMouse") {
            return;
        }
        self.ffm.freeze(self.ffm.at);
    }

    /// Updates the FFM baseline after layout settles if a freeze requested one.
    pub(super) fn ffm_rebaseline_if_needed(&mut self) {
        if !self.ffm.needs_rebaseline {
            return;
        }
        let at = self.ffm.frozen_at;
        let target = at.map_or_else(crate::ffm::Target::default, |(x, y)| {
            if let Some((id, _)) = self.pane_at(x, y) {
                let view = if self.globals.bool(crate::ffm::SUBVIEWS_KEY) {
                    self.ffm_view_at(x, y)
                } else {
                    crate::ffm::View::Nothing
                };
                crate::ffm::Target::new(id, view)
            } else {
                crate::ffm::Target::default()
            }
        });
        self.ffm.rebaseline(target, at);
    }

    /// The pointer is over something that is not a pane. Coming back to a pane that is not the
    /// focused one counts as entering it; coming back to the focused one does not.
    pub(super) fn ffm_left_panes(&mut self) {
        if !self.globals.bool("FocusFollowsMouse") {
            return;
        }
        self.ffm.blocked = None;
        self.ffm.at = None;
        self.ffm.frozen_at = None;
        self.ffm.needs_rebaseline = false;
        if self.ffm.prev.pane.is_some_and(|p| Some(p) != self.focused_id()) {
            self.ffm.prev = crate::ffm::Target::default();
        }
    }

    /// What the pointer is over inside a pane: a field that takes focus, another overlay, or the
    /// terminal. Reads the rectangles the last draw recorded; it builds no list per move.
    fn ffm_view_at(&self, x: f32, y: f32) -> crate::ffm::View {
        use crate::ffm::View;
        use crate::mouse::Overlay;
        if self.find_bar_rect.is_some_and(|r| r.contains(x, y)) {
            return View::Find;
        }
        match self.overlay_drawn.iter().find(|(_, r)| r.contains(x, y)) {
            Some((Overlay::Composer, _)) => View::Composer,
            Some(_) => View::Nothing,
            None => View::Terminal,
        }
    }

    /// What has the keyboard in `pane` now.
    fn ffm_current_view(&self, pane: PaneId) -> crate::ffm::View {
        use crate::ffm::View;
        if self.finds.get(&pane).is_some_and(|f| f.open && f.typing) {
            View::Find
        } else if self.panes.get(&pane).is_some_and(|p| p.composer.focused || p.composer.field_focused) {
            View::Composer
        } else {
            View::Terminal
        }
    }

    /// Moves focus to `t`: the pane (what it had when the pointer left it, for `View::Nothing`)
    /// and the field in it.
    fn ffm_go(&mut self, t: crate::ffm::Target) {
        use crate::ffm::View;
        let Some(id) = t.pane else { return };
        let focused = self.focused_id();
        if let Some(left) = focused.filter(|f| *f != id) {
            let was = self.ffm_current_view(left);
            if was == View::Terminal {
                self.ffm.memory.forget(left);
            } else {
                self.ffm.memory.remember(left, was);
            }
        }
        let Some(view) = crate::ffm::resolve_entry(t, focused, self.ffm_current_view(id), &mut self.ffm.memory) else { return };
        if focused != Some(id) {
            self.focus_stamped(id);
        }
        match view {
            View::Find if self.finds.get(&id).is_some_and(|f| f.open) => {
                self.composer_yield_keys_but(None);
                self.belt_yield_keys();
                if let Some(f) = self.finds.get_mut(&id) {
                    find_takes_keys(f);
                }
            }
            View::Composer if self.composer_shown(id) => self.composer_take_keys(id),
            _ => {
                if let Some(f) = self.finds.get_mut(&id) {
                    f.typing = false;
                }
                if focused == Some(id) {
                    self.composer_yield_keys_but(None);
                }
            }
        }
        self.refresh_route();
        self.redraw();
    }

    /// An approval ended (`sheetDidEnd`): the pane the pointer entered meanwhile takes focus if
    /// the pointer is still in it.
    pub(super) fn ffm_sheet_ended(&mut self) {
        if self.ffm.blocked.is_none() || !self.orch_waits.is_empty() {
            return;
        }
        let under = self.pane_at(self.cursor.0, self.cursor.1).map(|p| p.0);
        let Some(id) = crate::ffm::after_sheet(self.ffm.blocked.take(), under, self.focused_id()) else { return };
        if !self.globals.bool("FocusFollowsMouse") || !self.focused || self.pointer_down.is_some() {
            return;
        }
        self.ffm.prev = crate::ffm::Target::new(id, crate::ffm::View::Nothing);
        self.ffm_go(crate::ffm::Target::new(id, crate::ffm::View::Nothing));
    }

    /// Termurion lost the foreground: the pointer is remembered (`FFMC:99-102`).
    pub(super) fn ffm_became_inactive(&mut self) {
        self.ffm_saved = pointer_screen();
    }

    /// Termurion became active (`FFMC:40-94`): with Aggressive Focus Follows Mouse the Termurion
    /// window under the pointer comes forward and its pane takes focus, unless the pointer is
    /// where it was when Termurion resigned; otherwise the pointer is the refusal point.
    pub(super) fn ffm_became_active(&mut self) {
        let ffm = self.globals.bool("FocusFollowsMouse");
        let Some(now) = pointer_screen() else { return };
        let go = mouse::ffm_on_activate(ffm, self.globals.bool("AggressiveFocusFollowsMouse"), self.ffm_saved, now);
        if !go {
            if ffm {
                self.ffm_saved = Some(now);
            }
            return;
        }
        self.ffm_saved = None;
        let front = hotkey_ui::foreground();
        if self.ffm_front(front) != mouse::Front::Terminal || self.focused_password_prompt() || !self.orch_waits.is_empty() || self.ffm_composing() {
            return;
        }
        let Some((id, hwnd)) = self.terminal_window_under(now) else { return };
        if hwnd != front {
            self.focus_terminal_window(id);
        }
        // The pane is resolved in the window under the pointer, whichever was current.
        if !self.enter(id) {
            return;
        }
        self.focus_pane_at_screen(hwnd, now);
    }

    /// What is in front, as focus follows mouse needs it.
    fn ffm_front(&self, front: isize) -> mouse::Front {
        if !hotkey_ui::ours(front) {
            mouse::Front::Elsewhere
        } else if self.is_terminal_hwnd(front) {
            mouse::Front::Terminal
        } else {
            mouse::Front::OtherTermurion
        }
    }

    fn is_terminal_hwnd(&self, h: isize) -> bool {
        self.hwnd() == Some(h) || self.windows.parked().any(|(_, s)| s.gpu.as_ref().and_then(|g| menu::hwnd_of(&g.window)) == Some(h))
    }

    /// A focused pane of any window sits at a password prompt.
    fn focused_password_prompt(&self) -> bool {
        let mut tabs = self.tabs.iter().chain(self.windows.parked().flat_map(|(_, s)| s.tabs.iter()));
        tabs.any(|t| self.panes.get(&t.focused()).is_some_and(|p| p.at_password_prompt()))
    }

    /// The Termurion terminal window under the screen point: its id and handle.
    fn terminal_window_under(&self, screen: (f64, f64)) -> Option<(winit::window::WindowId, isize)> {
        let under = crate::platform::window::root_at(screen.0 as i32, screen.1 as i32)?;
        let here = self.gpu.as_ref().filter(|g| menu::hwnd_of(&g.window) == Some(under)).map(|g| g.window.id());
        here.or_else(|| self.windows.parked().find_map(|(_, s)| s.gpu.as_ref().filter(|g| menu::hwnd_of(&g.window) == Some(under)).map(|g| g.window.id()))).map(|id| (id, under))
    }

    /// Focuses the pane of the (current) window under the screen point, as focus follows mouse.
    fn focus_pane_at_screen(&mut self, hwnd: isize, screen: (f64, f64)) {
        let Some((px, py)) = crate::platform::window::screen_to_client(hwnd, screen.0 as i32, screen.1 as i32) else { return };
        if let Some((id, _)) = self.pane_at(px as f32, py as f32) {
            // Activation focuses the pane under the pointer even if the pointer was already in it.
            self.ffm.prev = crate::ffm::Target::default();
            self.ffm.at = None;
            self.ffm_pane_focus(id, (px as f32, py as f32));
        }
    }

    /// Every Termurion overlay inside the terminal rectangle or over the window, in ONE list (B5).
    /// The info bars, completion list, composers and popups, toast, banner and Move Pane pick
    /// are the rectangles their draw code recorded in `overlay_drawn` (never recomputed here);
    /// portholes, block pills, session pickers, AI indicators and the focused pane's find bar
    /// are read from the lists their draws fill. A new overlay records its rectangle from its
    /// draw; `termurion_ui_at` and the report gate read only this list.
    fn ui_rects(&self) -> mouse::UiRects {
        use mouse::Overlay;
        let mut ui = mouse::UiRects::default();
        // The kinds the draw code records (info bar, completion, composer and popup, toast,
        // banner, Move Pane pick): the rectangles the last frame painted, nothing recomputed.
        for (kind, r) in &self.overlay_drawn {
            ui.push(*kind, *r);
        }
        for h in &self.porthole_hits {
            ui.push(Overlay::Porthole, h.3);
        }
        for b in &self.block_buttons {
            ui.push(Overlay::Pill, b.0);
        }
        for h in &self.picker_hits {
            ui.push(Overlay::Picker, h.1);
        }
        // The command buttons are pills too: a click on one is Termurion's, never the program's.
        for h in &self.cmd_button_hits {
            ui.push(Overlay::Pill, h.1);
        }
        for h in &self.chat_indicator_hits {
            ui.push(Overlay::Indicator, h.1);
        }
        if self.focused_id().is_some_and(|id| self.finds.get(&id).is_some_and(|f| f.open)) {
            for r in self.find_bar_rect.into_iter().chain(self.find_mode_rect).chain(self.find_old_buttons.into_iter().flat_map(|o| [o.previous, o.next, o.close])) {
                ui.push(Overlay::Find, r);
            }
        }
        ui
    }

    /// Builds the two drawn I-beam cursors (the 2x images above a scale of 1.5) once for every
    /// window; the hot spot is the center, as iTerm2's. None when the system refuses an image.
    pub(super) fn load_cursors(&mut self, event_loop: &ActiveEventLoop) {
        use crate::pointer_shape as ps;
        let scale2 = self.scale() > 1.5;
        let make = |(rgba, w, h): (Vec<u8>, u16, u16)| {
            let (hx, hy) = ps::hot_spot(w, h);
            let source = winit::window::CustomCursor::from_rgba(rgba, w, h, hx, hy).ok();
            // macOS sizes a cursor in points, so the 2x image must say so or it shows twice as big.
            #[cfg(target_os = "macos")]
            let source = source.map(|s| winit::platform::macos::CustomCursorSourceExtMacOS::with_scale(s, if scale2 { 2.0 } else { 1.0 }));
            source.map(|c| event_loop.create_custom_cursor(c))
        };
        self.cursors = make(ps::draw_ibeam(scale2)).zip(make(ps::draw_ibeam_circle(scale2))).map(|(ibeam, ibeam_circle)| ps::Cursors { ibeam, ibeam_circle });
    }

    /// What is under the pointer, for the shape (`PTYTextView+ARC.m:728-771`): the divider and
    /// side bar handle resize shapes first (Termurion's), then `pointer_shape::choose`'s inputs.
    /// Overlays are the one list (`termurion_ui_at`) and the program's claim is `report_gate`.
    fn pointer_over(&self) -> Result<crate::pointer_shape::Over, crate::pointer_shape::Shape> {
        use crate::pointer_shape::{Over, Shape};
        let (x, y) = self.cursor;
        if let Drag::FloatResize { edges, .. } = &self.drag {
            return Err(edges.shape());
        }
        if matches!(self.drag, Drag::None)
            && self.pane_move.is_none()
            && let Some((_, edges)) = self.float_resize_at(x, y)
        {
            return Err(edges.shape());
        }
        if self.side_handle_hover || matches!(self.drag, Drag::SideBar { .. }) {
            return Err(Shape::ResizeH);
        }
        let axis = match &self.drag {
            Drag::Divider { axis, .. } => Some(*axis),
            Drag::None => self.divider_at(x, y).map(|d| d.axis),
            _ => None,
        };
        if let Some(axis) = axis {
            return Err(if axis == crate::layout::Axis::Row { Shape::ResizeH } else { Shape::ResizeV });
        }
        // Over a scrollbar (or holding its thumb) the pointer is the arrow, a program that tracks
        // the mouse notwithstanding.
        if matches!(self.drag, Drag::Scrollbar { .. }) || self.scrollbar_at(x, y).is_some() {
            return Err(Shape::Arrow);
        }
        let mut o = Over { rect_mods: self.mods.ctrl && self.mods.alt, action_with_win: self.hover_hand && self.pointer_mods().cmd && !self.pointer_mods().alt, alt: self.mods.alt, button: self.termurion_ui_at(x, y), ..Over::default() };
        if let Some((id, rect)) = self.pane_at(x, y) {
            o.terminal = true;
            let (col, row, _) = self.cell_at(id, rect, x, y);
            let point = self.grid_point(id, col, row);
            o.image = self.panes.get(&id).is_some_and(|p| p.screen().term().grid()[point].image().is_some());
            o.fold = self.fold_at_point(id, point).is_some();
            o.reporting = self.report_gate(id, mouse::Kind::Click);
            o.program = self.panes.get(&id).and_then(|p| p.screen().pointer);
        }
        Ok(o)
    }

    /// The window's pointer shape, and the ONLY writer of it: set when the shape changed.
    pub(super) fn refresh_pointer_shape(&mut self) {
        use crate::pointer_shape::{choose, Shape};
        use winit::window::{Cursor, CursorIcon};
        let shape = self.pointer_over().map_or_else(|s| s, choose);
        if self.gpu.as_ref().is_none_or(|g| g.shape == Some(shape)) {
            return;
        }
        let system = self.globals.bool("UseSystemCursorWhenPossible");
        let drawn = |c: Option<&winit::window::CustomCursor>| c.cloned().map_or(Cursor::Icon(CursorIcon::Text), Cursor::Custom);
        let cursor = match shape {
            Shape::Arrow => Cursor::Icon(CursorIcon::Default),
            Shape::IBeam if system => Cursor::Icon(CursorIcon::Text),
            Shape::IBeam => drawn(self.cursors.as_ref().map(|c| &c.ibeam)),
            Shape::IBeamWithCircle => drawn(self.cursors.as_ref().map(|c| &c.ibeam_circle)),
            Shape::PointingHand => Cursor::Icon(CursorIcon::Pointer),
            Shape::Crosshair => Cursor::Icon(CursorIcon::Crosshair),
            Shape::ResizeH => Cursor::Icon(CursorIcon::EwResize),
            Shape::ResizeV => Cursor::Icon(CursorIcon::NsResize),
            Shape::ResizeNwse => Cursor::Icon(CursorIcon::NwseResize),
            Shape::ResizeNesw => Cursor::Icon(CursorIcon::NeswResize),
            Shape::NotAllowed => Cursor::Icon(CursorIcon::NotAllowed),
            Shape::ResizeUp => Cursor::Icon(CursorIcon::NResize),
            Shape::ResizeDown => Cursor::Icon(CursorIcon::SResize),
            Shape::ResizeLeft => Cursor::Icon(CursorIcon::WResize),
            Shape::ResizeRight => Cursor::Icon(CursorIcon::EResize),
            Shape::Grab => Cursor::Icon(CursorIcon::Grab),
            Shape::ZoomIn => Cursor::Icon(CursorIcon::ZoomIn),
            Shape::ZoomOut => Cursor::Icon(CursorIcon::ZoomOut),
        };
        if let Some(g) = self.gpu.as_mut() {
            g.window.set_cursor(cursor);
            g.shape = Some(shape);
        }
    }

    /// The split divider whose grab zone holds the point (the zone every button's press belongs
    /// to: the left starts a drag, the others do nothing).
    pub(super) fn divider_at(&self, x: f32, y: f32) -> Option<crate::layout::Divider> {
        let area = self.content_area();
        let grab = 3.0 * self.scale();
        let tab = self.tabs.get(self.active)?;
        if tab.zoomed.is_some() {
            return None;
        }
        if self.floats_visible(tab) {
            let pane_area = self.pane_area_for(tab);
            if tab.floats.list.iter().any(|f| self.float_rect(tab, f, pane_area).contains(x, y)) {
                return None;
            }
        }
        tab.layout.dividers(area, self.gap()).into_iter().find(|d| mouse::divider_grab(d.rect, grab).contains(x, y))
    }

    /// A button a program drew on a line of its output (Termurion acts on it, not the program).
    fn inline_button_at(&self, x: f32, y: f32) -> bool {
        let Some((id, rect)) = self.pane_at(x, y) else { return false };
        let (col, row, _) = self.cell_at(id, rect, x, y);
        let Some(p) = self.panes.get(&id) else { return false };
        let line = row as i32 - p.screen().term().grid().display_offset() as i32;
        crate::blocks::button_hit(&p.screen().buttons_on_line(line), col as usize).is_some()
    }

    /// Takes the first-mouse flag of the window in front of the event: true once after a
    /// client-area click that activated it (`firstmouse_win`).
    pub(super) fn first_mouse(&mut self) -> bool {
        self.hwnd().is_some_and(crate::platform::input::first_mouse_take)
    }

    /// The point is on one of Termurion's overlays inside a pane: no program ever sees a click,
    /// drag or hover there, whatever the button (B5).
    pub(super) fn termurion_ui_at(&self, x: f32, y: f32) -> bool {
        self.ui_rects().hit(x, y) || self.inline_button_at(x, y)
    }

    /// The one answer to "would this event reach the program" (B7): the pane's modes (reporting
    /// on, restricted to the alternate screen, Alt), the profile's click and wheel gates, the
    /// horizontal setting, and for a press or hover the overlay under the pointer. A drag or
    /// release continues a click the program already saw, so an overlay it ends over does not
    /// hold it back.
    pub(super) fn report_gate(&self, pane: PaneId, kind: mouse::Kind) -> bool {
        self.report_gate_with(pane, kind, self.mods)
    }

    /// `report_gate` for the modifiers `mods` instead of the ones held (Alt-click asks whether
    /// the click would have gone to the program without Alt).
    pub(super) fn report_gate_with(&self, pane: PaneId, kind: mouse::Kind, mods: mouse::Mods) -> bool {
        let profile = self.panes.get(&pane).and_then(|p| self.store.get(&p.profile)).unwrap_or_else(|| self.store.default_profile());
        let (x, y) = self.cursor;
        let gates = mouse::Gates {
            clicks: profile.bool("Mouse Reporting allow clicks and drags"),
            wheel: profile.bool("Mouse Reporting allow mouse wheel"),
            horizontal: self.globals.bool("ReportHorizontalScrollEvents"),
            first_mouse_blocks: self.first_mouse_down && !self.globals.bool("ReportOnFirstMouse"),
            ui_over: !matches!(kind, mouse::Kind::Drag) && (self.termurion_ui_at(x, y) || self.scrollbar_at(x, y).is_some()),
            view_focused: self.focused && self.tabs.get(self.active).is_some_and(|t| t.focused() == pane),
        };
        mouse::should_report(self.modes(pane), mods, kind, gates)
    }

    /// Every mouse report goes to its pane through here.
    pub(super) fn write_mouse_report(&mut self, pane: PaneId, bytes: &[u8]) {
        // `PS:14033-14041`: watch for the echo unless detection is off, the question is
        // silenced, or its bar is already up.
        let watch = self.globals.bool("AutodetectMouseReportingStuck")
            && !self.globals.bool("NoSyncNeverAskAboutMouseReportingFrustration")
            && !self.bars.get(&pane).is_some_and(|b| b.has(super::host_offers_ui::bar_id(super::host_offers_ui::Offer::Mouse)));
        if let Some(p) = self.panes.get_mut(&pane)
            && watch {
                p.state().stuck.get_or_insert_with(Default::default).armed(bytes, Instant::now());
            }
        if let Some(p) = self.panes.get_mut(&pane) {
            p.note_user_input();
            p.input(bytes);
        }
    }

    /// DEC mode 2048's resize report goes to the program (`Pane::reply`: conductor-routed, never
    /// held by Buffer Input), and its echo is watched for as a mouse report's is
    /// (`PS:4664`, `detectTurdsForReportData:type:PTYSessionTurdTypeDEC2048`). Not gated by
    /// AutodetectMouseReportingStuck, which gates mouse reports only (`PS:14033-14038`).
    pub(super) fn write_resize_report(&mut self, pane: PaneId, bytes: &[u8]) {
        use super::host_offers_ui::{Offer, bar_id};
        let watch = !self.globals.bool("NoSyncNeverAskAboutDEC2048Frustration") && !self.bars.get(&pane).is_some_and(|b| b.has(bar_id(Offer::Dec2048)));
        if let Some(p) = self.panes.get_mut(&pane) {
            if watch {
                p.state().stuck.get_or_insert_with(Default::default).armed_as(bytes, Instant::now(), crate::stuck_mouse::Turd::Dec2048);
            }
            p.reply(bytes);
        }
    }

    /// DEC mode 2031's light/dark report goes to the program (`Pane::reply`), and its echo is
    /// watched for as mouse and DEC 2048 reports are (`dcaf334ad`).
    pub(super) fn write_dark_mode_report(&mut self, pane: PaneId, bytes: &[u8]) {
        use super::host_offers_ui::{Offer, bar_id};
        let watch = !self.globals.bool("NoSyncNeverAskAboutDEC2031Frustration") && !self.bars.get(&pane).is_some_and(|b| b.has(bar_id(Offer::DarkModeReporting)));
        if let Some(p) = self.panes.get_mut(&pane) {
            if watch {
                p.state().stuck.get_or_insert_with(Default::default).armed_as(bytes, Instant::now(), crate::stuck_mouse::Turd::Dec2031);
            }
            p.reply(bytes);
        }
    }

    /// A pane whose output echoed a report back: reporting is on for a program that has gone
    /// (`PS:14102-14133`). The saved answer decides, else 13b's offer asks. Each notice is taken
    /// here, and the detector is spent per match, so one occurrence asks once.
    pub(super) fn stuck_tick(&mut self) {
        use super::host_offers_ui::{Offer, bar_id, offer_buttons, offer_key, offer_text};
        use crate::stuck_mouse::Turd;
        let seen: Vec<(PaneId, Turd)> = self.panes.iter_mut().filter_map(|(id, p)| p.state().stuck_seen.take().map(|k| (*id, k))).collect();
        for (id, kind) in seen {
            let (offer, never_ask, on) = match kind {
                Turd::Mouse => (Offer::Mouse, "NoSyncNeverAskAboutMouseReportingFrustration", self.mouse_allowed(id) && self.modes(id).tracking != mouse::Tracking::Off),
                Turd::Dec2048 => (Offer::Dec2048, "NoSyncNeverAskAboutDEC2048Frustration", self.panes.get(&id).is_some_and(|p| p.own().resize_reports())),
                Turd::Dec2031 => (Offer::DarkModeReporting, "NoSyncNeverAskAboutDEC2031Frustration", self.panes.get(&id).is_some_and(|p| p.own().color_scheme_reports())),
            };
            if self.globals.bool(never_ask) || !on {
                continue;
            }
            match crate::stuck_mouse::next(self.globals.optional_bool(offer_key(offer))) {
                crate::stuck_mouse::Next::TurnOff => self.turn_off(id, offer),
                crate::stuck_mouse::Next::Offer => {
                    if !self.bars.get(&id).is_some_and(|b| b.has(bar_id(offer))) {
                        self.ask(id, bar_id(offer), offer_text(offer), offer_buttons(offer), false);
                    }
                }
                crate::stuck_mouse::Next::Nothing => {}
            }
        }
    }

    /// The whole wheel path for one pane at a cell: `dy` lines up and `dx` steps left (both
    /// positive), after the accumulators. A vertical event is one with `|dx| < |dy|`
    /// (`NSEvent+iTerm.m:197-199`, strict).
    pub(super) fn route_wheel(&mut self, id: PaneId, col: u32, row: u32, ev: wheel::Event) {
        let (dx, dy) = (ev.dx, ev.dy);
        if dy == 0.0 && dx == 0.0 {
            return;
        }
        let vertical = dx.abs() < dy.abs();
        let mods = self.mods;
        let modes = self.modes(id);
        let reporting = self.report_gate(id, mouse::Kind::Wheel { horizontal: !vertical });
        let switches = self.alt_switches(id);
        let strings_set = !self.globals.string("AlternateMouseScrollStringForUp").is_empty() || !self.globals.string("AlternateMouseScrollStringForDown").is_empty();
        let horizontal_reports = self.globals.bool("ReportHorizontalScrollEvents");
        let prefs = wheel::Prefs::from_globals(&self.globals);
        let affects = self.globals.bool("NaturalScrollingAffectsHorizontalMouseReporting");
        let (proportional, double) = (self.globals.bool("ProportionalScrollWheelReporting"), self.globals.bool("DoubleReportScrollWheel"));
        let (cw, ch) = self.pane_cell(id);
        let scale = self.scale() as f64;
        let cell_pt = (cw as f64 / scale, ch as f64 / scale);
        let Some(p) = self.panes.get_mut(&id) else { return };
        let mode = *p.screen().term().mode();
        let writable = p.exited.is_none() && !p.gateway;
        let decision = wheel::alternate(mode.contains(TermMode::ALT_SCREEN), writable, reporting, mods.alt, vertical, switches, strings_set);
        match decision {
            AltScroll::Arrows { .. } => {
                let delta = if vertical { p.wheel.report.take(dy, ev.precise, cell_pt.1, &prefs) } else { p.wheel.horizontal.take(dx, ev.precise, cell_pt.0, &prefs) };
                if delta == 0.0 {
                    return;
                }
                let bytes = input::alt_arrows(delta >= 0.0, vertical, mods, mode.contains(TermMode::APP_CURSOR), wheel::arrow_count(delta));
                p.clear_selection();
                // Arrows are keys: they follow broadcast input as iTerm2's do (reports stay local).
                self.user_write(id, &bytes, crate::broadcast::Write::WheelArrows);
                return self.redraw();
            }
            AltScroll::Swallow => {
                let delta = if vertical { p.wheel.report.take(dy, ev.precise, cell_pt.1, &prefs) } else { 0.0 };
                if delta == 0.0 {
                    return;
                }
                let key = if delta >= 0.0 { "AlternateMouseScrollStringForUp" } else { "AlternateMouseScrollStringForDown" };
                let expanded = crate::paste::expand_vim(&self.globals.string(key));
                let bytes = expanded.as_bytes().repeat(wheel::arrow_count(delta));
                p.clear_selection();
                if !bytes.is_empty() {
                    self.user_write(id, &bytes, crate::broadcast::Write::WheelArrows);
                }
                return self.redraw();
            }
            AltScroll::Discard => {
                self.swipe_tabs(dx, ev.precise);
                return;
            }
            AltScroll::NoAndInfer => {
                let change = self.alt_infer.entry(id).or_default().scroll(dy, dx);
                self.alt_infer_changed(id, change);
            }
            AltScroll::No => {}
        }
        if reporting {
            let Some(p) = self.panes.get_mut(&id) else { return };
            // Positive x moves the content right: the view scrolls left.
            let bytes = if vertical {
                let chosen = wheel::report_delta(p.wheel.report.take(dy, ev.precise, cell_pt.1, &prefs), ev.precise, cell_pt.1, prefs.fast_trackpad);
                let steps = if chosen == 0.0 { 0 } else { wheel::report_steps(chosen, proportional, double) as i32 };
                input::wheel_reports_with(modes, mods, if chosen > 0.0 { steps } else { -steps }, col, row)
            } else {
                let n = wheel::report_delta(p.wheel.horizontal.take(dx, ev.precise, cell_pt.0, &prefs), ev.precise, cell_pt.0, prefs.fast_trackpad);
                let steps = if n == 0.0 { 0 } else { wheel::report_steps(n, proportional, double) as i32 };
                let natural = wheel::needs_touchpad_setting(ev.precise, affects) && touchpad_natural();
                let left = wheel::natural_swap(n > 0.0, ev.precise, natural, affects);
                input::horizontal_wheel_reports(modes, mods, steps, left, horizontal_reports, col, row)
            };
            if !bytes.is_empty() {
                self.write_mouse_report(id, &bytes);
                if !vertical {
                    self.horizontal_scroll_note(id);
                }
            }
        } else if !vertical {
            self.swipe_tabs(dx, ev.precise);
        } else if vertical {
            let Some(p) = self.panes.get_mut(&id) else { return };
            let lines = p.wheel.scroll.take(dy, ev.precise, cell_pt.1, &prefs);
            if lines != 0.0 {
                p.scroll(Scroll::Delta(lines as i32));
            }
        }
        self.redraw();
    }

    /// What the inferrer said: ask the question once, or take it back.
    fn alt_infer_changed(&mut self, id: PaneId, change: Change) {
        match change {
            Change::None => {}
            Change::Infer(true) => {
                if !self.globals.bool(alt_infer::NEVER_KEY) {
                    self.ask(id, alt_infer::ASK_ID, alt_infer::ASK_TEXT, &[alt_infer::YES, alt_infer::DONT_ASK], true);
                }
            }
            Change::Infer(false) => {
                if let Some(bars) = self.bars.get_mut(&id) {
                    bars.retain(|b| b.id != alt_infer::ASK_ID);
                }
                self.redraw();
            }
        }
    }

    /// A key the person pressed in the focused pane: up and down arrows (any modifiers) are
    /// `Some(true)` and `Some(false)`, every other key `None`.
    pub(super) fn alt_infer_key(&mut self, ev: &KeyEvent) {
        let Some(id) = self.focused_id() else { return };
        let arrow = arrow_key(&ev.logical_key);
        let Some(inf) = self.alt_infer.get_mut(&id) else { return };
        let change = inf.key(arrow);
        self.alt_infer_changed(id, change);
    }

    /// A click or drag in the pane under the pointer (`nonScrollWheelEvent:`).
    pub(super) fn alt_infer_non_scroll(&mut self, id: PaneId) {
        let Some(inf) = self.alt_infer.get_mut(&id) else { return };
        let change = inf.non_scroll();
        self.alt_infer_changed(id, change);
    }

    /// The keyboard moved to another pane (`firstResponderDidChange`): the old pane's guess ends.
    pub(super) fn alt_infer_focus_moved(&mut self) {
        let now = self.focused_id();
        if now == self.alt_infer_focus {
            return;
        }
        self.dead_key.clear();
        self.ime_handback = None;
        if let Some(old) = std::mem::replace(&mut self.alt_infer_focus, now)
            && let Some(inf) = self.alt_infer.get_mut(&old) {
                let change = inf.reset();
                self.alt_infer_changed(old, change);
            }
    }

    /// Leaving the alternate screen (`screenSoftAlternateScreenModeDidChangeTo:NO`): forget any
    /// scroll in progress and dismiss a showing offer.
    pub(super) fn alt_infer_left_alt(&mut self, id: PaneId) {
        let Some(inf) = self.alt_infer.get_mut(&id) else { return };
        let change = inf.reset();
        self.alt_infer_changed(id, change);
    }

    /// The question's answer. False for other bars. Yes turns the Advanced switch on; Don't
    /// Ask Again is remembered (`iTermNaggingController.m:408-420`); a close does nothing.
    pub(super) fn alt_scroll_bar(&mut self, _pane: PaneId, id: &str, button: Option<&str>) -> bool {
        if id != alt_infer::ASK_ID {
            return false;
        }
        match button {
            Some(b) if b == alt_infer::YES => {
                self.globals.set("AlternateMouseScroll", toml::Value::Boolean(true));
                self.save_globals();
            }
            Some(b) if b == alt_infer::DONT_ASK => {
                self.globals.set(alt_infer::NEVER_KEY, toml::Value::Boolean(true));
                self.save_globals();
            }
            _ => {}
        }
        true
    }
}

/// The find field takes the keyboard back where it was: the query stays as typed and the caret
/// stays at its end, nothing is selected (iTerm2 restores the field editor's selection).
/// Up is `Some(true)`, Down `Some(false)`, any other key `None` (what the scroll inferrer counts).
fn arrow_key(key: &winit::keyboard::Key) -> Option<bool> {
    match key {
        winit::keyboard::Key::Named(winit::keyboard::NamedKey::ArrowUp) => Some(true),
        winit::keyboard::Key::Named(winit::keyboard::NamedKey::ArrowDown) => Some(false),
        _ => None,
    }
}

fn find_takes_keys(f: &mut super::find_ui::FindState) {
    f.typing = true;
}

/// The pointer's screen point as floats.
pub(super) fn pointer_screen() -> Option<(f64, f64)> {
    tab_drag_ui::cursor_screen().map(|(x, y)| (x as f64, y as f64))
}

/// The touchpad's natural scrolling.
fn touchpad_natural() -> bool {
    crate::platform::input::touchpad_natural()
}

#[cfg(test)]
mod tests {
    /// The text of `fn name` in `src`: from its signature to the next method of the same impl.
    fn body(src: &'static str, name: &str) -> &'static str {
        let production = src.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let start = production.find(&format!("fn {name}(")).unwrap_or_else(|| panic!("fn {name} missing"));
        let rest = &production[start..];
        let end = [rest[1..].find("\n    fn "), rest[1..].find("\n    pub(super) fn ")].into_iter().flatten().min().map_or(rest.len(), |e| e + 1);
        &rest[..end]
    }

    const MOD: &str = include_str!("mod.rs");
    const UI: &str = include_str!("mouse_ui.rs");

    const SEMANTIC: &str = include_str!("semantic_ui.rs");

    /// P13: the window's pointer shape has one writer, and every hover path asks it.
    #[test]
    fn refresh_pointer_shape_is_the_only_cursor_writer() {
        let prod = |s: &'static str| s.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let writers: usize = [MOD, UI, SEMANTIC].into_iter().map(|s| prod(s).matches(".set_cursor(").count()).sum();
        assert_eq!(writers, 1, "one set_cursor call in the whole app");
        assert!(body(UI, "refresh_pointer_shape").contains(".set_cursor("));
        for (src, f) in [(SEMANTIC, "update_hover"), (MOD, "update_side_handle_hover")] {
            assert!(body(src, f).contains("refresh_pointer_shape()"), "{f}");
        }
        assert!(body(MOD, "mouse_move").contains("self.update_hover()"), "a move refreshes the shape once, through update_hover");
    }

    #[test]
    fn the_pointer_shape_reads_the_one_overlay_list_and_the_gate() {
        let b = body(UI, "pointer_over");
        for needle in ["termurion_ui_at(", "report_gate(", "divider_at(", "fold_at_point(", ".image()", "self.hover"] {
            assert!(b.contains(needle), "{needle}");
        }
        assert!(!b.contains("app_owns_mouse("), "the gate decides, not a private copy");
    }

    #[test]
    fn the_cursors_are_built_once_in_resumed() {
        assert!(body(MOD, "resumed").contains("load_cursors("));
        assert!(body(UI, "load_cursors").contains("create_custom_cursor"));
        assert!(MOD.contains("cursors: Option<crate::pointer_shape::Cursors>"));
    }

    /// B7: every reader of "would this event be reported" asks `report_gate`, one test each.
    #[test]
    fn press_reads_report_gate() {
        let b = body(MOD, "mouse_press");
        assert!(b.contains("report_gate("), "mouse_press");
        assert!(!b.contains("app_owns_mouse("), "mouse_press keeps its own copy of the rule");
    }

    /// TWEAKS 9 review I1: the program is told the physical modifiers (Ctrl+Shift+click reports
    /// Ctrl and Shift), the same for press, release and motion; `pointer_mods` is for Cmd decisions.
    #[test]
    fn mouse_reports_carry_the_physical_modifiers() {
        let press = body(MOD, "mouse_press");
        assert!(press.contains("mouse::report_event(mb, mouse::Action::Press, self.mods,"), "press reports self.mods");
        assert!(!press.contains("mouse::Event {"), "no hand-built report event in press");
        assert!(body(MOD, "mouse_release").contains("mouse::report_event(button, mouse::Action::Release, self.mods,"));
        assert!(body(MOD, "send_motion").contains("mouse::report_event(") && !body(MOD, "send_motion").contains("pointer_mods"));
    }

    #[test]
    fn release_pointer_action_reads_report_gate() {
        let b = body(MOD, "mouse_release");
        assert!(b.matches("report_gate(").count() >= 2, "on_up and the app drag's frustration both read it");
        assert!(!b.contains("app_owns_mouse("));
    }

    #[test]
    fn drag_frustration_reads_report_gate() {
        let b = body(MOD, "mouse_move");
        assert!(b.contains("report_gate("));
        assert!(!b.contains("app_owns_mouse("));
    }

    #[test]
    fn hover_motion_reads_report_gate() {
        assert!(body(MOD, "mouse_move").contains("Kind::Hover"));
        assert!(body(MOD, "send_motion").contains("report_gate("));
    }

    #[test]
    fn wheel_reads_report_gate() {
        let b = body(UI, "route_wheel");
        assert!(b.contains("report_gate("));
        assert!(!b.contains("app_owns_mouse("));
    }

    /// The stuck-reporting watch is armed in `write_mouse_report` under its two settings and the
    /// open bar, asks through 13b's host offer (B2, no second bar), and runs after the pump.
    #[test]
    fn stuck_detection_is_wired_to_the_host_offer() {
        let w = body(UI, "write_mouse_report");
        for needle in ["AutodetectMouseReportingStuck", "NoSyncNeverAskAboutMouseReportingFrustration", "bar_id(", ".armed("] {
            assert!(w.contains(needle), "{needle}");
        }
        let t = body(UI, "stuck_tick");
        for needle in ["mouse_allowed(", "Tracking::Off", "offer_key(", "offer_text(", "self.turn_off(", "Turd::Dec2048", "resize_reports()"] {
            assert!(t.contains(needle), "{needle}");
        }
        let second_bar = format!("fn {}_bar", "stuck");
        assert!(!MOD.contains(&second_bar) && !UI.contains(&second_bar));
        assert!(body(MOD, "pump_tail").contains("self.stuck_tick()"));
    }

    /// Fix round 2, 1: the wheel over an overlay stops before the program's wheel path (no
    /// report and no alternate-scroll arrows), in `App::wheel` after the UI wheel handlers.
    #[test]
    fn the_wheel_over_an_overlay_reaches_no_program() {
        let b = body(MOD, "wheel");
        let ui = b.find("termurion_ui_at(").expect("wheel asks the overlay list");
        assert!(b.find("porthole_wheel(").unwrap() < ui && ui < b.find("route_wheel(").unwrap());
    }

    /// Fix round 2, 2 and structural: the Move Pane pick joins the one list from `pick_rects`
    /// (the rects `draw_pane_move` paints), and the completion hit uses the box the draw uses.
    #[test]
    fn overlay_hits_are_the_drawn_rects() {
        let u = body(UI, "ui_rects");
        assert!(u.contains("overlay_drawn") && !u.contains("pane_move_hit_rects"));
        let c = include_str!("completion_ui.rs");
        let production = c.split("\n#[cfg(test)]").next().unwrap();
        assert!(!MOD.contains("draw_completion(&mut frame, id, self.text_rect(id, rect)"), "the draw takes the pane rect");
        assert!(production.contains("self.text_rect(pane, rect)"), "the shared box applies the inset once");
    }

    /// Task 6 review, Important 1 and 2: `mouse_press` follows `press_follow_up`.
    #[test]
    fn mouse_press_follows_press_follow_up() {
        let b = body(MOD, "mouse_press");
        assert!(b.contains("press_follow_up("));
    }

    /// Every mouse report is written through `write_mouse_report` (Task 7 arms the detector there).
    #[test]
    fn every_mouse_report_goes_through_write_mouse_report() {
        for (src, name) in [(MOD, "mouse_press"), (MOD, "mouse_release"), (MOD, "send_motion"), (UI, "route_wheel")] {
            let b = body(src, name);
            assert!(b.contains("write_mouse_report("), "{name}");
            assert!(!b.contains(".input(&bytes)"), "{name} writes straight to the pane");
        }
    }

    /// B5: the overlay swallow sits before the pane section, and every overlay list feeds it.
    #[test]
    fn overlays_are_swallowed_before_the_pane_section() {
        let b = body(MOD, "mouse_press");
        let swallow = b.find("termurion_ui_at(").expect("mouse_press swallows presses on overlays");
        let pane = b.find("let Some((id, rect)) = self.pane_at").unwrap();
        assert!(swallow < pane);
    }

    #[test]
    fn termurion_ui_at_reads_every_overlay_list() {
        let b = body(UI, "ui_rects");
        let recorded = [crate::mouse::Overlay::InfoBar, crate::mouse::Overlay::Completion, crate::mouse::Overlay::Composer, crate::mouse::Overlay::ComposerPopup, crate::mouse::Overlay::Toast, crate::mouse::Overlay::Banner, crate::mouse::Overlay::PaneMove, crate::mouse::Overlay::CommandInfo];
        let frame = body(MOD, "build_frame");
        for kind in crate::mouse::Overlay::ALL {
            let name = format!("Overlay::{kind:?}");
            if recorded.contains(&kind) {
                assert!(frame.contains(&name) || include_str!("composer_ui.rs").contains(&name), "{kind:?} is not recorded by its draw");
            } else {
                assert!(b.contains(&name), "{kind:?} is not pushed into the one list");
            }
        }
        for needle in ["overlay_drawn", "porthole_hits", "block_buttons", "picker_hits", "chat_indicator_hits", "find_bar_rect", "find_mode_rect"] {
            assert!(b.contains(needle), "{needle} is not read");
        }
        assert!(body(UI, "termurion_ui_at").contains("inline_button_at"), "inline buttons too");
        assert!(!body(UI, "termurion_ui_at").contains("completion") && !body(UI, "termurion_ui_at").contains("composer"), "no per-site special cases");
    }

    /// Review fix 1: the overlay under the pointer holds every kind of event but a drag's end.
    #[test]
    fn the_gate_asks_the_overlay_list_for_every_kind() {
        let b = body(UI, "report_gate_with");
        assert!(b.contains("!matches!(kind, mouse::Kind::Drag)") && b.contains("self.termurion_ui_at(x, y)"));
        assert!(!b.contains("Kind::Click | mouse::Kind::Hover"));
    }

    /// Review fix 2: Alt-click reads the raw mode, not the gate.
    #[test]
    fn alt_click_reads_the_raw_mouse_mode() {
        let b = body(MOD, "alt_click_moves_cursor");
        assert!(b.contains("alt_click_may_move_cursor(") && b.contains("mouse_modes()"));
        assert!(!b.contains("report_gate"), "profile gates and the toggle do not matter");
    }

    /// The `body` helper stops at the nearer next method, private or `pub(super)`.
    #[test]
    fn body_stops_at_the_nearest_method() {
        let b = body(UI, "termurion_ui_at");
        assert!(!b.contains("fn report_gate_with"), "{b}");
    }

    /// Every mouse-report path takes `report_cell` (mapping visual column to logical cell on a
    /// bidi-reordered line), never `cell_at`, while `visual_pos` keeps the visual column.
    #[test]
    fn mouse_reports_map_visual_column_to_logical() {
        for name in ["send_motion", "mouse_release", "wheel"] {
            let b = body(MOD, name);
            assert!(b.contains("self.report_cell("), "{name}: {b}");
            assert!(!b.contains("self.cell_at("), "{name} reports through cell_at");
        }
        let press = body(MOD, "mouse_press");
        assert!(press.contains("self.report_cell("), "the press report takes report_cell");
        assert!(press.contains("self.mods, rcol, rrow"), "the press event carries it");
        let b = body(MOD, "report_cell");
        assert!(b.contains("mouse::cell_at(") && b.contains("mouse_report_coord("), "{b}");
        let v = body(MOD, "visual_pos");
        assert!(v.contains("mouse::cell_at(") && !v.contains("mouse_report_coord("), "{v}");
    }

    /// NaturalWidthComplexScripts (iTerm2 33ea85c75): clicks, mouse reports and visual drags take
    /// the column whose glyphs are drawn under the pointer, before any bidi mapping.
    #[test]
    fn every_pointer_cell_follows_natural_width_columns() {
        for name in ["cell_at", "report_cell", "visual_pos"] {
            let b = body(MOD, name);
            let natural = b.find("self.natural_col(").unwrap_or_else(|| panic!("{name} asks the natural-width layout: {b}"));
            for bidi in ["logical_col(", "mouse_report_coord("] {
                if let Some(at) = b.find(bidi) {
                    assert!(natural < at, "{name} maps the drawn column before {bidi}");
                }
            }
        }
        // The column comes from the layouts the frame was drawn with, never a second layout.
        let n = body(MOD, "natural_col");
        assert!(n.contains("self.drawn_layout(") && n.contains("natural_width::pointer("), "{n}");
        let d = body(MOD, "drawn_layout");
        assert!(d.contains(".drawn(") && !d.contains("row_layout("), "{d}");
    }

    #[test]
    fn globals_changed_propagates_bidi_rules_and_redraws() {
        let g = body(MOD, "globals_changed");
        assert!(g.contains("Rules::from_globals(&self.globals)"), "{g}");
        assert!(g.contains("p.set_bidi_rules("), "{g}");
        assert!(g.contains("self.redraw();"), "{g}");
        let ar = include_str!("arrange_ui.rs");
        let restore = &ar[ar.find("crate::restore_state::load_bidi_state(").unwrap()..];
        let feed = restore.find("feed_restored_sized(").unwrap();
        assert!(restore.find("set_bidi_state(").unwrap() < feed, "restore applies saved bidi state before feeding lines");
    }

    /// 13m Task 7 and 9 App side (B5): every pane-scoped site that draws or hit-tests the grid
    /// takes the pane's one `text_rect`, and every pixel-to-grid conversion takes the room
    /// through `grid_size_for`, `tmux_cols` or the window's scrollbar room: tmux, resize,
    /// snap, screenshots and the pointer agree.
    #[test]
    fn one_text_rect_per_pane() {
        for name in ["cell_at", "report_cell", "visual_pos", "build_frame"] {
            let b = body(MOD, name);
            assert!(!b.contains("self.inner("), "{name} insets the pane without its room");
            assert!(b.contains("text_rect("), "{name}");
        }
        for src in ["badge_ui.rs", "completion_ui.rs", "porthole_ui.rs", "cursor_ui.rs", "composer_ui.rs", "ime_ui.rs", "blocks_ui.rs", "view_ui.rs"] {
            let text = match src {
                "badge_ui.rs" => include_str!("badge_ui.rs"),
                "completion_ui.rs" => include_str!("completion_ui.rs"),
                "porthole_ui.rs" => include_str!("porthole_ui.rs"),
                "cursor_ui.rs" => include_str!("cursor_ui.rs"),
                "composer_ui.rs" => include_str!("composer_ui.rs"),
                "ime_ui.rs" => include_str!("ime_ui.rs"),
                "blocks_ui.rs" => include_str!("blocks_ui.rs"),
                _ => include_str!("view_ui.rs"),
            };
            let production = text.split("\n#[cfg(test)]\nmod tests").next().unwrap();
            assert!(!production.contains("self.inner("), "{src} insets a pane without its room");
        }
        assert!(body(MOD, "relayout").contains("self.relayout_from(None)"), "relayout delegates through relayout_from");
        assert!(body(MOD, "relayout_from").contains("grid_size_for("), "each pane's pty is sized by its own room");
        assert!(body(MOD, "spawn_pane").contains("pane_room_for("), "a new pane starts with its room");
        assert!(body(MOD, "size_window").contains("scroll_room()"), "a new window opens with its columns");
        assert!(include_str!("sizing_ui.rs").contains("scroll_room()"), "the edge snap counts the strip once");
        assert!(body(include_str!("windows_ui.rs"), "apply_window_style").contains("scroll_room()"), "a styled window opens with its columns beside the bar");
        assert!(include_str!("tmux_tabs_ui.rs").contains("margins::tmux_cols("), "tmux is told the narrower width");
        assert!(include_str!("statusbar_ui.rs").contains("rooms,"), "a window compares each pane's room before a frame");
        assert!(body(MOD, "grid_size_in").contains("margins::pane_grid("), "the one path");
    }

    /// 13n final 2: a restored or replayed pane starts at the grid its room leaves (13m's scrollbar
    /// strip and timestamp column), or its first layout resizes the shell (a second SIGWINCH and
    /// a reflow). Every pixel-to-grid conversion goes through `grid_size_in`, never `grid_for`.
    #[test]
    fn restored_and_replayed_panes_start_at_their_room() {
        let restore = body(include_str!("restore_ui.rs"), "attach_pane");
        assert!(restore.contains("grid_size_in(") && restore.contains("pane_room_for("), "a restored shell starts less its room");
        let replay = body(include_str!("replay_ui.rs"), "import_recording");
        assert!(replay.contains("grid_size_in(") && replay.contains("pane_room_for("), "a replayed recording starts less its room");
        for (name, text) in [("mod.rs", MOD), ("restore_ui.rs", include_str!("restore_ui.rs")), ("replay_ui.rs", include_str!("replay_ui.rs")), ("sizing_ui.rs", include_str!("sizing_ui.rs")), ("windows_ui.rs", include_str!("windows_ui.rs")), ("tmux_tabs_ui.rs", include_str!("tmux_tabs_ui.rs"))] {
            let production = text.split("\n#[cfg(test)]\nmod tests").next().unwrap();
            assert!(!production.contains("grid_for("), "{name} sizes a grid without the room");
        }
    }

    /// 13m Task 7: the bar is drawn per pane, routes its press, drag and wheel before the report
    /// path, keeps the arrow over it, and follows a style change at the places Windows tells us.
    #[test]
    fn the_scrollbar_is_drawn_and_routed_per_pane() {
        let frame = body(MOD, "build_frame");
        assert!(frame.contains("draw_scrollbar("), "drawn in each pane's turn, so popups drawn later cut it");
        let press = body(MOD, "mouse_press");
        let (ui, bar, pane) = (press.find("self.termurion_ui_at("), press.find("self.scroll_press("), press.find("self.pane_at("));
        assert!(ui < bar && bar < pane, "after Termurion's own overlays, before the program or the selection");
        assert!(press[ui.unwrap()..bar.unwrap()].contains("self.bar_press_only_activates("), "the click that activates a window only activates it, on the bar too");
        let wheel = body(MOD, "wheel");
        let (ui, bar, pane) = (wheel.find("self.termurion_ui_at("), wheel.find("self.scroll_wheel("), wheel.find("self.pane_at("));
        assert!(ui < bar && bar < pane, "the wheel over the bar scrolls the pane, never a report");
        assert!(body(UI, "report_gate_with").contains("self.scrollbar_at("), "an any-motion hover over the bar is not the program's");
        assert!(body(MOD, "mouse_move").contains("self.scroll_drag_to("), "the thumb follows the pointer");
        assert!(body(MOD, "mouse_release").contains("Drag::Scrollbar"), "the drag ends with the press");
        assert!(body(UI, "pointer_over").contains("scrollbar_at("), "the arrow shows over the bar");
        let theme = include_str!("chrome_ui.rs");
        assert!(body(theme, "reapply_forced_theme").contains("refresh_scroll_style("), "WM_SETTINGCHANGE re-reads the style");
        assert!(body(MOD, "globals_changed").contains("refresh_scroll_style("), "so does a settings change");
        assert!(MOD.contains("WindowEvent::ThemeChanged(_) => {\n                self.theme_applied = Some(self.dark());\n                self.refresh_scroll_style("), "and a light or dark change");
    }

    /// 13m final 5: the blink phase is app-wide, so a window that is not the key window rests its
    /// blinking text visible (P4) instead of drawing whatever phase the key window is in.
    #[test]
    fn an_unfocused_window_rests_its_blinking_text_visible() {
        let frame = body(MOD, "build_frame");
        assert!(frame.contains("text_blink_on: self.blink.visible || !self.focused"), "{frame}");
    }

    /// 13m final minor 1: the scan for blinking text runs once per `tick_cursor`; the blink clock
    /// and the frame cadence read its answer instead of walking every visible cell again.
    #[test]
    fn blinking_text_is_scanned_once_per_tick() {
        let cursor = include_str!("cursor_ui.rs");
        assert!(body(cursor, "tick_cursor").contains("self.text_blinking = self.scan_text_blinks()"), "the one scan");
        assert!(!body(cursor, "blink_clock_needed").contains("scan_text_blinks()"), "the clock reads the answer");
        assert!(!body(cursor, "tick_blink").contains("scan_text_blinks()"));
        let production = cursor.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        assert_eq!(production.matches("scan_text_blinks()").count(), 1, "one call site beside the definition");
        assert!(!include_str!("frames_ui.rs").contains("scan_text_blinks"), "the cadence asks the clock");
    }

    /// 13m final minors 7 and 9: Find Cursor points at the cell where the row draws the cursor,
    /// and the Auto Composer's separator is a linear color like every other quad.
    #[test]
    fn find_cursor_and_the_composer_rule_use_drawn_positions_and_linear_colors() {
        assert!(body(include_str!("view_ui.rs"), "draw_find_cursor").contains("visual_col("), "an RTL row draws the cursor elsewhere");
        let composer = include_str!("composer_ui.rs");
        let sep = composer.lines().find(|l| l.contains("separator: auto.then(")).unwrap();
        assert!(!sep.contains("mark_rgba(") && sep.contains("scene::rgba(scene::mark_color("), "{sep}");
    }

    /// 13m Task 8 App side: the ticks come from one collection (`scrollbar::collect`) over the
    /// buffer's marks, the notes and the open find bar's matches, drawn on the minimap rect, and
    /// the two keys are read when a pane starts, not on every frame.
    #[test]
    fn scrollbar_ticks_are_collected_once_per_pane() {
        let view = include_str!("view_ui.rs");
        let b = body(view, "scrollbar_series");
        assert!(b.contains("scrollbar::collect(") && b.contains("series_of_mark(") && b.contains("note_cells(") && b.contains("f.open"), "{b}");
        let d = body(view, "draw_scrollbar");
        assert!(d.contains("scene::scrollbar_ticks(") && d.contains(".minimap(") && d.contains("scrollbar_series("), "{d}");
        assert!(!d.contains("globals.bool(\"Show"), "the keys are read at pane start");
        assert!(b.contains("scroll_series") && b.contains("tick_digest()") && b.contains("ALT_SCREEN"), "the walk is cached, and the alternate screen shows no marks: {b}");
        assert!(include_str!("windows_ui.rs").contains("swap(&mut self.text_blinking, &mut s.text_blinking)"), "text_blinking is per window: swap_live");
        assert!(body(MOD, "restart_confirmed").contains("forget_scrollbar("), "Restart Session reuses the id: the old ticks go");
        assert!(body(view, "forget_scrollbar").contains("scroll_ticks.remove(") && body(MOD, "close_pane").contains("forget_scrollbar("), "a closed pane's entries go");
        let s = body(MOD, "install_pane");
        assert!(s.contains("scroll_ticks.insert(") && s.contains("ShowLocationsInScrollbar") && s.contains("ShowMarksInScrollbar"), "{s}");
    }

    /// 13m Task 9 App side: the Adjacent column is the rect between the text and the bar, the
    /// timestamps draw into it, and a toggle (or a profile's style) relays out at once.
    #[test]
    fn adjacent_timestamps_are_wired_through_the_pane_room() {
        let view = include_str!("view_ui.rs");
        let extras = body(view, "draw_view_extras");
        assert!(extras.contains("self.stamp_column(id, rect)") && !extras.contains("cell, None,"), "{extras}");
        let toggle = body(view, "run_view_command");
        assert!(toggle.contains("self.relayout()"), "the grid narrows and widens at once: {toggle}");
        assert!(body(view, "stamp_room").contains("stamps::room("));
        assert!(body(MOD, "build_frame").contains("stamp_column("), "the column is filled with the pane color");
        assert!(!include_str!("../commands.rs").split("\n#[cfg(test)]").next().unwrap().contains("(\"toggleShowTimestamps:\", \"Next to contents"));
    }

    /// Review Focus 2: every pointer-to-cell path goes through `cell_at`, which maps the visual
    /// cell to the logical one (and turns the cell's halves over in a right-to-left run); the
    /// copy-mode cursor and the IME caret draw through the same order.
    #[test]
    fn pointer_goes_through_the_display_order() {
        let b = body(MOD, "cell_at");
        assert!(b.contains("screen.logical_col("), "{b}");
        assert!(b.contains("right != rtl"), "the halves turn over in an RTL cell");
        assert!(MOD.contains("screen().visual_col(row, col)"), "the copy-mode cursor draws at its visual cell");
        assert!(include_str!("ime_ui.rs").contains("screen.visual_col("), "the IME area follows the order");
    }

    /// R3, B6: the flag is taken at the very top of `mouse_press`, `first_click` runs only after
    /// `pane_at` (after every UI hit test), and the report gate reads `first_mouse_down`.
    #[test]
    fn first_mouse_is_applied_after_the_ui_hit_tests() {
        let b = body(MOD, "mouse_press");
        let take = b.find("self.first_mouse()").expect("the flag is taken in mouse_press");
        let clear = b.find("self.first_mouse_down = false").expect("the next press clears the old flag");
        let find = b.find("self.find_press(").expect("find_press");
        let pane_at = b.find("self.pane_at(x, y)").expect("pane_at");
        let apply = b.find("first_click(").expect("first_click");
        let cell = b.find("self.cell_at(").expect("cell_at");
        let title = b.find("self.title_press(").expect("title_press");
        assert!(take < b.find("self.composer_press(").unwrap(), "taken before any hit test");
        assert!(clear < b.find("self.composer_press(").unwrap());
        assert!(title < apply && find < apply && pane_at < apply, "a title, find or divider press is never first mouse");
        assert!(apply < cell, "before the focus and cell block");
        assert!(b.contains("FirstClick::ActivateOnly") && b.contains("FirstClick::FocusOnly"));
        assert!(b.contains("self.first_mouse_down = counts"), "Normal stores the returned flag");
    }

    #[test]
    fn report_gate_reads_the_first_mouse_flag() {
        let b = body(UI, "report_gate_with");
        assert!(b.contains("first_mouse_blocks: self.first_mouse_down && !self.globals.bool(\"ReportOnFirstMouse\")"));
    }

    /// Final review 1: the pointer-entered flag belongs to one window, so another window's late
    /// CursorLeft never clears it.
    #[test]
    fn ffm_entered_is_per_window() {
        let w = include_str!("windows_ui.rs");
        assert!(w.contains("swap(&mut self.ffm_entered, &mut s.ffm_entered)"));
        assert!(w.matches("ffm_entered: false").count() >= 2, "WinSlot::new and new_empty");
        assert!(w.contains("    ffm_entered: bool,"), "a WinSlot field");
    }

    #[test]
    fn cursor_left_clears_ffm_pointer_state() {
        let arm = MOD.split("WindowEvent::CursorLeft").nth(1).unwrap().split("WindowEvent::CursorMoved").next().unwrap();
        assert!(arm.contains("self.ffm_left_panes()"), "CursorLeft must clear ffm pointer state");
        // Same local (x, y) in Window B after leaving Window A: with at cleared, still is false.
        let prev = crate::ffm::Target::new(1, crate::ffm::View::Terminal);
        let now = crate::ffm::Target::new(2, crate::ffm::View::Terminal);
        assert_eq!(crate::ffm::decide(prev, now, false, false, false), Some(crate::ffm::Target::new(2, crate::ffm::View::Nothing)));
        assert_eq!(crate::ffm::decide(prev, now, false, false, true), None, "stale at would skip FFM");
    }

    /// Final review 2, 3, 5: the pane focus asks the pure decision with the live window's
    /// state; the wheel report divides a touchpad's lines once; the pointer shape is refreshed
    /// once per move; a preference change forgets every window's cached shape.
    #[test]
    fn final_review_wiring() {
        let f = body(UI, "ffm_pane_focus");
        assert!(f.contains("mouse::ffm_pane_may_focus(self.focused") && f.contains("orch_waits.is_empty()") && f.contains("focused_password_prompt()"));
        let wheel = body(UI, "route_wheel");
        assert!(wheel.contains("ev.precise, cell_pt.1, prefs.fast_trackpad") && wheel.contains("ev.precise, cell_pt.0, prefs.fast_trackpad"));
        assert!(!body(MOD, "mouse_move").contains("refresh_pointer_shape"), "update_hover refreshes it");
        assert!(body(UI, "report_gate_with").contains("view_focused:"));
        let p = include_str!("prefs_ui.rs");
        assert!(body(p, "prefs_changed").contains("shape = None"), "UseSystemCursorWhenPossible");
    }

    #[test]
    fn first_mouse_down_is_per_window() {
        let w = include_str!("windows_ui.rs");
        assert!(w.contains("swap(&mut self.first_mouse_down, &mut s.first_mouse_down)"));
        assert!(w.matches("first_mouse_down: false").count() >= 2, "WinSlot::new and new_empty");
        assert!(MOD.contains("first_mouse_down: bool"));
    }

    #[test]
    fn every_window_is_watched_for_first_mouse() {
        let w = include_str!("windows_ui.rs");
        assert!(body(w, "open_window_with").contains("first_mouse_watch"), "windows opened later");
        assert!(MOD.contains("first_mouse_watch"), "the first window, in resumed");
        assert!(include_str!("transparency_ui.rs").contains("first_mouse_watch"), "a recreated window");
        assert!(body(w, "drop_current_window").contains("window_gone("), "which forgets the first-mouse watch");
        assert!(include_str!("menu.rs").split("fn window_gone").nth(1).unwrap().contains("first_mouse_forget"));
    }
    /// Task 8: Ctrl+wheel is the pinch after every UI wheel handler and the overlay hold,
    /// over a pane only (P15).
    #[test]
    fn pinch_runs_after_the_ui_wheel_handlers() {
        let b = body(MOD, "wheel");
        let ui = b.find("self.porthole_wheel(").expect("the UI handlers");
        let held = b.find("self.termurion_ui_at(").expect("the overlay hold");
        let pane = b.find("self.pane_at(x, y)").expect("pane_at");
        let pinch = b.find("self.pinch(").expect("pinch is called from wheel");
        assert!(ui < pinch && held < pinch, "never over a bar or an overlay");
        assert!(pane < pinch, "only over a pane");
        assert!(body(UI, "pinch").contains("is_pinch(") && body(UI, "pinch").contains("PinchToChangeFontSizeDisabled"), "Ctrl alone and the Advanced switch");
        assert!(body(UI, "pinch").contains("adjust_font_size("), "the menu's command on the pane and its broadcast group");
        let fonts = include_str!("fonts_ui.rs");
        assert!(body(fonts, "adjust_font_size").contains("self.resize_text(") && body(fonts, "resize_text").contains("self.change_font_size("), "adjust -> change");
        assert!(body(fonts, "write_font_size").contains("self.store.set_session("), "change -> the pane's session copy");
    }

    /// B3: the activation edge is the existing `app_active` edge; no second field, no Focused
    /// heuristic. The pointer is saved on the falling edge.
    #[test]
    fn activation_edge_is_the_app_active_edge() {
        let b = body(MOD, "about_to_wait");
        let edge = b.find("let active = hotkey_ui::termurion_in_front()").unwrap();
        let set = b.find("self.app_active = active").unwrap();
        let (up, down) = (b.find("self.ffm_became_active()").expect("rising edge"), b.find("self.ffm_became_inactive()").expect("falling edge"));
        assert!(edge < up && up < set && edge < down && down < set, "both before the flag is overwritten");
        assert_eq!(MOD.matches("app_active: bool").count(), 1);
        assert!(MOD.contains("ffm_saved: Option<(f64, f64)>") && MOD.contains("magnifier: crate::wheel::Magnifier"));
        let w = include_str!("windows_ui.rs");
        assert!(!w.contains("ffm_saved") && !w.contains("magnifier"), "both are app-wide, not per window");
    }

    /// The pointer entering a window is a `CursorEntered` event; the plain-FFM pane focus in
    /// `mouse_move` is the one `ffm_enter` also serves.
    #[test]
    fn cursor_entered_runs_ffm_enter() {
        assert!(MOD.contains("WindowEvent::CursorEntered"));
        let enter = body(UI, "ffm_enter");
        for needle in ["ffm_on_enter(", "ffm_may_act(", "focus_terminal_window(", "set_foreground(", "hidden_hotkey_key", "StealKeyFocus"] {
            assert!(enter.contains(needle), "{needle}");
        }
        assert!(!enter.contains("Drag::App"), "a held press keeps its pane");
        let act = body(UI, "ffm_became_active");
        assert!(act.contains("ffm_on_activate(") && act.contains("AggressiveFocusFollowsMouse"));
        assert!(!body(MOD, "mouse_move").contains("self.tabs[self.active].set_focused(id)"), "the pane focus moved into one helper");
    }

    /// 13j task 8 round 1: focus follows mouse reacts to a pointer over a terminal pane with no
    /// overlay on it, never to the window's chrome (iTerm2's text view tracking area).
    #[test]
    fn focus_follows_mouse_acts_over_a_terminal_only() {
        let arm = MOD.split("WindowEvent::CursorEntered").nth(1).unwrap().split("WindowEvent::CursorLeft").next().unwrap();
        assert!(!arm.contains("self.ffm_enter()"), "the entry only arms the decision");
        assert!(arm.contains("ffm_entered = true"));
        let mv = body(MOD, "mouse_move");
        let at = mv.find("self.ffm_enter()").expect("mouse_move decides");
        assert!(mv[..at].contains("pane_at(x, y)") && mv[..at].contains("termurion_ui_at(x, y)") && mv[..at].contains("ffm_entered"));
        assert!(body(UI, "ffm_enter").contains("self.ffm_entered = false"), "one decision per entry");
    }

    /// Property: the pointer resting on or crossing a field or overlay never moves focus by
    /// itself. Only the pure decider says when a pane or, with subviews on, a field is entered
    /// (iTerm2 3.7), and the pointer events read the overlay rectangles the draw recorded.
    #[test]
    fn hovering_an_overlay_never_moves_focus() {
        let b = body(UI, "ffm_pane_focus");
        assert!(body(UI, "ffm_view_at").contains("overlay_drawn") && !body(UI, "ffm_view_at").contains("ui_rects()"), "the recorded rectangles, no list per move");
        assert!(b.contains("crate::ffm::decide(") && b.contains("self.ffm_go(go)") && !b.contains("focus_stamped"), "the pure decision");
        assert!(b.contains("ffm_composing()"), "the 13k seam");
        assert!(body(UI, "focus_pane_at_screen").contains("ffm_pane_focus(id, "));
    }

    /// 13k merge: the composing seam reads 13k's per-window IME state, the live window's and
    /// every parked window's, and every focus follows mouse path checks it: MakeKey and Steal
    /// (`ffm_may_act`), aggressive activation, and the hover pane focus.
    #[test]
    fn focus_follows_mouse_waits_for_a_composition() {
        let c = body(UI, "ffm_composing");
        assert!(c.contains("self.ime.composing()"), "the live window");
        assert!(c.contains("self.windows.parked()") && c.contains("ime.composing()"), "every parked window");
        assert!(!c.contains("false\n"), "no stub");
        assert!(body(UI, "ffm_enter").contains("self.ffm_composing())"), "MakeKey and Steal");
        let act = body(UI, "ffm_became_active");
        let (gate, raise) = (act.find("self.ffm_composing()").expect("aggressive activation waits"), act.find("focus_terminal_window(").unwrap());
        assert!(gate < raise, "before any window comes forward");
        assert!(body(UI, "ffm_pane_focus").contains("self.ffm_composing()"), "hover pane focus");
    }

    #[test]
    fn activation_enters_the_window_before_resolving_its_pane() {
        let b = body(UI, "ffm_became_active");
        let (enter, focus) = (b.find("self.enter(id)").expect("enters the window"), b.find("focus_pane_at_screen(").unwrap());
        assert!(enter < focus, "the pane is resolved in the right window");
    }

    /// 13k merge (seam S11), per pane (13n, P3): a Ctrl+wheel or menu font change writes the pane's
    /// own profile copy, `refresh_panes` measures its face (`ensure_faces`), and 13k's cursor frame
    /// compares the pane's cell, base cell and scale every frame, so a zoom snaps that pane's text
    /// cursor (no slide or smear from a stale pixel rect) and no other pane's.
    #[test]
    fn a_font_change_snaps_only_that_panes_cursor() {
        let fonts = include_str!("fonts_ui.rs");
        assert!(body(fonts, "resize_text").contains("self.refresh_panes()"));
        assert!(body(MOD, "refresh_panes").contains("self.ensure_faces()"));
        assert!(body(fonts, "pane_base_cell").contains("face_base("), "the pane's own face");
        let frame = include_str!("cursor_ui.rs");
        assert!(frame.contains("(self.pane_cell(pane), self.pane_base_cell(pane), self.scale())"), "the pane's metrics");
        assert!(frame.contains("metrics_changed(Metrics { cell, base, scale,"), "the snap reads the live metrics");
        assert!(!MOD.contains("font_offset"), "no app-wide font offset is left");
    }

    #[test]
    fn dividers_follow_the_zoom() {
        assert!(body(UI, "divider_at").contains("zoomed"), "a zoomed tab hides its dividers");
    }

    /// The menu's bigger, smaller and normal text use the one chain: `adjust_font_size`.
    #[test]
    fn menu_font_arms_use_adjust_font_size() {
        let m = include_str!("menu.rs");
        assert!(m.contains("\"biggerFont:\" => self.adjust_font_size(1)"));
        assert!(m.contains("\"smallerFont:\" => self.adjust_font_size(-1)"));
        assert!(m.contains("\"returnToDefaultSize:\" => self.return_to_default_size()"));
    }

    /// 13j round 3 (structural ruling): the seven overlays that used to be recomputed here are
    /// recorded FROM THEIR DRAW CODE each frame into the window's list, and `ui_rects` reads
    /// only recorded lists. A kind recomputed in `ui_rects` can differ from the painted frame.
    #[test]
    fn overlays_are_recorded_by_their_draw() {
        let u = body(UI, "ui_rects");
        for banned in ["infobar::layout", "completion_rect(", "composer_layout", "composer_popup_rect", "toast_rect", "banner_rect", "pane_move_hit_rects", "self.visible("] {
            assert!(!u.contains(banned), "ui_rects recomputes {banned}");
        }
        assert!(u.contains("overlay_drawn"));
        let b = body(MOD, "build_frame");
        for kind in ["InfoBar", "Completion", "Toast", "Banner", "PaneMove"] {
            assert!(b.contains(&format!("Overlay::{kind}")), "build_frame does not record {kind}");
        }
        let c = body(include_str!("composer_ui.rs"), "draw_composer");
        assert!(c.contains("Overlay::Composer,") && c.contains("Overlay::ComposerPopup,"), "the composer draw records its panel and popup");
        assert!(b.contains("self.draw_composer("), "build_frame stores them");
        assert!(b.contains("self.overlay_drawn = "), "stored for the events");
        let w = include_str!("windows_ui.rs");
        assert!(w.contains("swap(&mut self.overlay_drawn, &mut s.overlay_drawn)"), "per window");
        assert!(w.matches("overlay_drawn: ").count() >= 2, "WinSlot::new and new_empty");
        assert!(MOD.contains("overlay_drawn: Vec<(mouse::Overlay, Rect)>"));
    }

    /// The draw fns hand back what they drew.
    #[test]
    fn draw_fns_return_their_rects() {
        assert!(include_str!("infobar_ui.rs").contains("fn draw_info_bar(&self, frame: &mut Frame, pane: PaneId, rect: Rect, cell: (f32, f32)) -> Option<Rect>"));
        assert!(include_str!("completion_ui.rs").contains("-> Option<Rect> {\n        let (rows, selected, footer, at, bounds) = self.completion_box(pane, rect, cell)?;"));
        assert!(include_str!("composer_ui.rs").contains("fn draw_composer(&self, frame: &mut Frame, pane: PaneId, rect: Rect, cell: (f32, f32)) -> Vec<(crate::mouse::Overlay, Rect)>"));
        assert!(include_str!("pane_move_ui.rs").contains("fn draw_pane_move(&self, frame: &mut scene::Frame, cell: (f32, f32)) -> Vec<Rect>"));
    }

    /// 13i seams S2, P20, P21, S9: a click, a first-mouse FocusOnly click and focus follows mouse
    /// focus through the one stamped helper (last use counts; a locked pane is not refused), and
    /// the inferrer's focus reset rides on 13i's per-pass focus check, run again after 13j's
    /// active edge.
    #[test]
    fn pane_focus_goes_through_13i() {
        const NAV: &str = include_str!("pane_nav_ui.rs");
        let press = body(MOD, "mouse_press");
        assert!(press.matches("self.focus_stamped(id)").count() >= 2, "click and FocusOnly");
        assert!(body(UI, "ffm_go").contains("self.focus_stamped(id)"), "focus follows mouse moves focus in ffm_go");
        for b in [press, body(UI, "ffm_pane_focus"), body(UI, "ffm_go")] {
            assert!(!b.contains("focus_quietly") && !b.contains("pane_locked"));
        }
        let stamped = body(NAV, "focus_stamped");
        assert!(!stamped.contains("pane_seen") && !stamped.contains("locked"), "a stamp, no lock check");
        assert!(body(NAV, "sync_pane_activity").contains("self.alt_infer_focus_moved()"));
        let wait = body(MOD, "about_to_wait");
        assert!(!wait.contains("alt_infer_focus_moved"), "one focus-change check, inside 13i's");
        let edge = wait.find("self.ffm_became_active()").unwrap();
        assert!(wait[edge..].contains("self.sync_pane_activity()"), "a focus change at the edge stamps in this pass");
    }

    /// A right or middle press on a divider's grab zone is Termurion's too.
    #[test]
    fn a_divider_press_never_reaches_the_program() {
        let b = body(MOD, "mouse_press");
        let grab = b.find("self.divider_at(x, y)").expect("one grab test for every button");
        let pane = b.find("self.pane_at(x, y)").unwrap();
        assert!(grab < pane);
        let after = &b[grab..];
        assert!(after.contains("button == MouseButton::Left"), "only the left button starts the drag");
        assert!(body(UI, "divider_at").contains("divider_grab("));
        // 13i: the grab zone sits around a divider as wide as SplitPaneDividerWidth.
        assert!(body(UI, "divider_at").contains("self.gap()"), "divider_at reads 13i's gap()");
    }

    #[test]
    fn frozen_ffm_ignores_layout_shift_until_pointer_moves() {
        let pt = (100.0, 100.0);
        let mut state = crate::ffm::State {
            prev: crate::ffm::Target::new(1, crate::ffm::View::Terminal),
            at: Some(pt),
            ..Default::default()
        };
        state.freeze(Some(pt));
        assert!(state.is_frozen_at(pt));
        assert!(state.needs_rebaseline);

        // Layout shift puts pane 2 under `pt`; rebaseline settles `prev`.
        let new_target = crate::ffm::Target::new(2, crate::ffm::View::Terminal);
        state.rebaseline(new_target, Some(pt));
        assert!(!state.needs_rebaseline);
        assert!(state.check_frozen(pt, new_target), "same resting point must stay frozen");

        // Moving to a new point in another pane unfreezes and follows normally.
        let pt2 = (300.0, 100.0);
        let other = crate::ffm::Target::new(3, crate::ffm::View::Terminal);
        assert!(!state.check_frozen(pt2, other));
        assert_eq!(crate::ffm::decide(state.prev, other, false, false, false), Some(crate::ffm::Target::new(3, crate::ffm::View::Nothing)));

        // App wiring: ffm_pane_focus checks freeze before decide; relayout_from freezes and rebaselines.
        let focus_fn = body(UI, "ffm_pane_focus");
        let check = focus_fn.find("self.ffm.check_frozen(").expect("check_frozen in ffm_pane_focus");
        let decide = focus_fn.find("crate::ffm::decide(").expect("decide in ffm_pane_focus");
        assert!(check < decide);
        let relayout = body(MOD, "relayout_from");
        let freeze_at = relayout.find("self.ffm_freeze()").expect("relayout_from freezes");
        let rebaseline_at = relayout.find("self.ffm_rebaseline_if_needed()").expect("relayout_from rebaselines");
        assert!(freeze_at < rebaseline_at);
        let wait = body(MOD, "about_to_wait");
        assert!(wait.contains("self.ffm_rebaseline_if_needed()"));
        let rebaseline_fn = body(UI, "ffm_rebaseline_if_needed");
        assert!(rebaseline_fn.trim_start().contains("if !self.ffm.needs_rebaseline {\n            return;\n        }"));
    }

    #[test]
    fn non_mouse_focus_change_freezes_at_resting_pointer() {
        let pt = (80.0, 120.0);
        let mut tab = crate::app::Tab::new(1, crate::layout::Layout::new(1), 1);
        assert!(tab.join(1, crate::layout::Axis::Row, 2));
        let mut state = crate::ffm::State {
            prev: crate::ffm::Target::new(1, crate::ffm::View::Terminal),
            at: Some(pt),
            ..Default::default()
        };

        // Keyboard switch moves focus to pane 2 while the pointer rests over pane 1.
        tab.set_focused(2);
        state.freeze(state.at);
        let under_pointer = crate::ffm::Target::new(1, crate::ffm::View::Terminal);
        state.rebaseline(under_pointer, Some(pt));
        assert!(state.check_frozen(pt, under_pointer), "resting pointer must not bounce focus back to pane 1");
        assert_eq!(tab.focused(), 2);

        // Moving inside pane 1 clears freeze without stealing focus back from pane 2.
        let pt2 = (84.0, 120.0);
        assert!(!state.check_frozen(pt2, under_pointer));
        assert_eq!(crate::ffm::decide(state.prev, under_pointer, false, false, false), None);
        assert_eq!(tab.focused(), 2);

        // Moving onto pane 2 (or another pane) follows focus normally.
        let onto_two = crate::ffm::Target::new(2, crate::ffm::View::Terminal);
        assert_eq!(crate::ffm::decide(state.prev, onto_two, false, false, false), Some(crate::ffm::Target::new(2, crate::ffm::View::Nothing)));

        // App wiring: non-mouse focus and tab switch sites freeze FFM, while ffm_go does not.
        assert!(body(MOD, "select_tab").contains("self.ffm_freeze()"));
        assert!(body(include_str!("actions.rs"), "select_pane_dir").contains("self.ffm_freeze()"));
        assert!(body(include_str!("pane_nav_ui.rs"), "focus_quietly").contains("self.ffm_freeze()"));
        assert!(!body(UI, "ffm_go").contains("self.ffm_freeze()"));
    }

/// Focus follows mouse: the find field's caret.
mod ffm_focus {
    use crate::app::find_ui::{BarKey, FindState};
    use super::super::find_takes_keys;

    #[test]
    fn the_find_caret_is_restored_not_selected() {
        let mut f = FindState { open: true, query: "abc".into(), ..Default::default() };
        // Away and back: the bar has the keyboard again with its text as it was.
        f.typing = false;
        find_takes_keys(&mut f);
        assert!(f.typing && f.open);
        assert_eq!(f.query, "abc", "nothing replaced or cleared");
        // The next key goes after the text instead of replacing a selection.
        f.key(BarKey::Text("d".into()), std::time::Instant::now());
        assert_eq!(f.query, "abcd");
    }
}

    #[test]
    fn arrow_offer_text_names_key_equivalents() {
        assert_eq!(
            crate::alt_infer::ASK_TEXT,
            "Do you want the scroll wheel to move the cursor in interactive programs like this?"
        );
        assert_eq!(crate::alt_infer::ASK_ID, "AskAboutAlternateMouseScroll");
        use winit::keyboard::{Key, NamedKey};
        assert_eq!(super::arrow_key(&Key::Named(NamedKey::ArrowUp)), Some(true));
        assert_eq!(super::arrow_key(&Key::Named(NamedKey::ArrowDown)), Some(false));
        assert_eq!(super::arrow_key(&Key::Named(NamedKey::ArrowLeft)), None);
        assert_eq!(super::arrow_key(&Key::Character("k".into())), None);
        // App::key needs a live window, so the order stays pinned in its source.
        let key_fn = body(MOD, "key");
        let infer_at = key_fn.find("self.alt_infer_key(ev);").expect("App::key notifies alt_infer_key");
        let dispatch_at = key_fn.find("self.dispatch(").expect("App::key dispatches");
        assert!(infer_at < dispatch_at, "inferrer sees keys before dispatch");
        let mac_claim = include_str!("../platform/macos/key_claim.rs");
        assert!(mac_claim.contains("performKeyEquivalent:") && mac_claim.contains("keyDown:"));
    }
}
