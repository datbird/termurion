//! The Mac's Services, trackpad gestures, fn key and esc feedback in the window
//! (`crate::macinput` decides, `platform::mac_input` hears).

use std::sync::Arc;

use super::*;
use crate::macinput::{self, EscSettings, Force, MacInput, Press, Tap};
use crate::platform::mac_input;

#[derive(Default)]
pub(super) struct MacState {
    force: macinput::ForceStage,
    /// A three-finger click in progress: the button it stands for, or the action its release runs.
    three: Option<Press>,
    /// fn as the modifiers were last read.
    fn_seen: bool,
    /// The view and pane Services were last pointed at.
    services: Option<(isize, PaneId)>,
}

impl App {
    /// A terminal view offers Services and hears gestures (macOS; a log line elsewhere).
    pub(super) fn install_mac_input(&mut self, view: isize) {
        let proxy = self.proxy.clone();
        let sink: mac_input::Sink = Arc::new(move |view, input| {
            let _ = proxy.lock().unwrap_or_else(|e| e.into_inner()).send_event(UserEvent::MacInput(view, input));
        });
        if let Err(e) = mac_input::install(view, sink) {
            crate::dlog!("gesture setup: {}", crate::dlog::private(&e));
        }
        self.mac.services = None;
    }

    /// Services read the focused pane of the view they are asked on.
    pub(super) fn services_follow_focus(&mut self) {
        if !cfg!(target_os = "macos") {
            return;
        }
        let (Some(view), Some(pane)) = (self.view(), self.focused_id()) else { return };
        if self.mac.services == Some((view, pane)) {
            return;
        }
        let Some(p) = self.panes.get(&pane) else { return };
        self.mac.services = Some((view, pane));
        let (a, b) = (p.screen_cell(), p.screen_cell());
        let cap = self.globals.int("MaximumBytesToProvideToServices");
        mac_input::set_services_source(
            view,
            mac_input::Source {
                has_selection: Box::new(move || !crate::screen_cell::ScreenRef::shown(a.lock()).subs().is_empty()),
                selection: Box::new(move || macinput::services_selection(crate::screen_cell::ScreenRef::shown(b.lock()).selection_text(), cap)),
            },
        );
    }

    pub(super) fn mac_input(&mut self, view: isize, input: MacInput, event_loop: &ActiveEventLoop) {
        if let Some(w) = self.terminal_window_of_hwnd(view) {
            self.enter(w);
        }
        match input {
            MacInput::FnChanged => self.sync_fn(),
            // As typed (`insertText:`).
            MacInput::ServicesText(text) => self.send_to_focused(text.as_bytes()),
            MacInput::Swipe(dx, dy) => {
                let map = self.globals.table("PointerActions");
                let Some(binding) = macinput::swipe_gesture(dx, dy).and_then(|g| macinput::gesture_binding(&map, g, self.pointer_mods())) else { return };
                if let Some(pane) = self.focused_id() {
                    self.run_pointer_action(&binding, pane, (0, 0), event_loop);
                    self.relayout();
                }
            }
            MacInput::ThreeFingerTap => {
                let map = self.globals.table("PointerActions");
                let system = Some(mac_input::system_three_finger_tap());
                match macinput::three_finger_tap(self.globals.bool("ThreeFingerEmulates"), &map, self.pointer_mods(), system) {
                    Tap::MiddleClick => {
                        self.mouse_press(MouseButton::Middle, event_loop);
                        self.mouse_release(MouseButton::Middle, event_loop);
                    }
                    Tap::Perform(binding) => {
                        if let Some((pane, cell)) = self.pane_under_pointer() {
                            self.run_pointer_action(&binding, pane, cell, event_loop);
                            self.relayout();
                        }
                    }
                    Tap::QuickLook => self.force_quick_look(event_loop),
                    Tap::Nothing => {}
                }
            }
        }
    }

    fn pane_under_pointer(&self) -> Option<(PaneId, (u32, u32))> {
        let (x, y) = self.cursor;
        let (id, rect) = self.pane_at(x, y)?;
        let (col, row, _) = self.cell_at(id, rect, x, y);
        Some((id, (col, row)))
    }

    /// A real click: three fingers make it a middle click or the gesture's action. None when the
    /// event is used up.
    pub(super) fn three_finger_button(&mut self, button: MouseButton, pressed: bool, event_loop: &ActiveEventLoop) -> Option<MouseButton> {
        if pressed {
            mac_input::cancel_tap();
            if button != MouseButton::Left {
                return Some(button);
            }
            let map = self.globals.table("PointerActions");
            let press = macinput::three_finger_press(mac_input::fingers(), self.globals.bool("ThreeFingerEmulates"), &map, self.pointer_mods());
            self.mac.three = (press != Press::Native).then(|| press.clone());
            return match press {
                Press::Middle => Some(MouseButton::Middle),
                Press::Bound(_) => None,
                Press::Native => Some(button),
            };
        }
        if button != MouseButton::Left {
            return Some(button);
        }
        match self.mac.three.take() {
            Some(Press::Middle) => Some(MouseButton::Middle),
            Some(Press::Bound(binding)) => {
                if let Some((pane, cell)) = self.pane_under_pointer() {
                    self.run_pointer_action(&binding, pane, cell, event_loop);
                    self.relayout();
                }
                None
            }
            _ => Some(button),
        }
    }

    /// pressureChangeWithEvent: the step to the second stage is a force click.
    pub(super) fn touchpad_pressure(&mut self, stage: i64, event_loop: &ActiveEventLoop) {
        if !self.mac.force.feed(stage) {
            return;
        }
        let map = self.globals.table("PointerActions");
        match macinput::force_click(&map, self.pointer_mods(), mac_input::system_force_click()) {
            Force::Perform(binding) => {
                if let Some((pane, cell)) = self.pane_under_pointer() {
                    self.run_pointer_action(&binding, pane, cell, event_loop);
                    self.relayout();
                }
            }
            Force::QuickLook => self.force_quick_look(event_loop),
            Force::Nothing => {}
        }
    }

    /// Quick Look of the web link under the pointer, else the dictionary's look up of the word
    /// there (`finishHandlingQuickLookWithEvent:`).
    fn force_quick_look(&mut self, event_loop: &ActiveEventLoop) {
        let Some((pane, (col, row))) = self.pane_under_pointer() else { return };
        let point = self.grid_point(pane, col, row);
        let link = self.target_at(pane, point).and_then(|(_, t, _)| match t {
            crate::semantic::Target::Link(u) | crate::semantic::Target::Url(u) => crate::web_popover::quick_look_target(&u),
            _ => None,
        });
        if let Some(url) = link {
            let at = self.pointer_screen();
            return self.quick_look_url(&url, at, event_loop);
        }
        if !self.globals.bool("PerformDictionaryLookupOnQuickLook") {
            return;
        }
        let word = self.panes.get(&pane).map(|p| {
            let screen = p.screen();
            let term = screen.term();
            term.bounds_to_string(term.semantic_search_left(point), term.semantic_search_right(point))
        });
        let (x, y) = self.cursor;
        let scale = self.scale();
        if let (Some(word), Some(view)) = (word.filter(|w| !w.trim().is_empty()), self.view()) {
            mac_input::show_definition(view, word.trim(), f64::from(x / scale), f64::from(y / scale));
        }
    }

    /// fn may stand for the shortcut key though the system's own modifiers were not remapped.
    pub(super) fn fn_is_held(&self) -> bool {
        self.mac.fn_seen
    }

    /// fn went down or up: the modifiers are read again.
    pub(super) fn sync_fn(&mut self) {
        let held = macinput::fn_held();
        if held != self.mac.fn_seen {
            self.mac.fn_seen = held;
            self.apply_remapped_mods();
        }
    }

    /// The esc key's click, tap and flash on a Touch Bar keyboard (`mitigateTouchBarStupidityForEvent:`).
    pub(super) fn esc_feedback(&mut self, ev: &KeyEvent) {
        if ev.state != ElementState::Pressed || ev.logical_key != winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape) {
            return;
        }
        let settings = EscSettings { haptic: self.globals.bool("HapticFeedbackForEsc"), sound: self.globals.bool("SoundForEsc"), visual: self.globals.bool("VisualIndicatorForEsc") };
        if settings == EscSettings::default() {
            return;
        }
        let Some(keyboard) = mac_input::keyboard_type() else { return };
        let act = macinput::esc_feedback(settings, true, ev.repeat, keyboard);
        if act.haptic {
            mac_input::haptic();
        }
        if act.sound {
            crate::platform::clock::beep();
        }
        if act.visual {
            self.flash_cursor();
        }
    }

    /// The cursor takes another shape for a fifteenth of a second.
    fn flash_cursor(&mut self) {
        let Some(pane) = self.focused_id() else { return };
        let Some(p) = self.panes.get(&pane) else { return };
        if std::mem::replace(&mut p.screen().esc_flash, true) {
            return;
        }
        let cell = p.screen_cell();
        let proxy = self.proxy.clone();
        self.redraw();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(67));
            crate::screen_cell::ScreenRef::shown(cell.lock()).esc_flash = false;
            let _ = proxy.lock().unwrap_or_else(|e| e.into_inner()).send_event(UserEvent::Redraw);
        });
    }
}
