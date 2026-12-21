//! Secure Keyboard Entry in the window (`iTermSecureKeyboardEntryController`): the menu item, the
//! check mark, the warning and the corner key. The mode follows the app-wide front/back edge.

use super::scripts_alerts::{Ask, Then};
use super::{App, Instant, PaneId};
use crate::secure_keyboard::{self as sk, Plan};

impl App {
    /// A password prompt in the focused pane of the key window, with the automatic setting on.
    fn secure_at_prompt(&self) -> bool {
        self.focused && self.app_active && self.focused_pane_id().and_then(|id| self.panes.get(&id)).is_some_and(|p| p.text_is_secure())
    }

    /// Brings the system mode in line with the model; run on every pass, it does nothing unless
    /// something changed. Where the OS has no such mode it never acts.
    pub(super) fn secure_keyboard_tick(&mut self, edge: bool) {
        if crate::platform::secure_input::available().is_err() {
            return;
        }
        // The Settings row writes the same key as the menu: follow it, so the two stay in step.
        let chosen = self.globals.bool(sk::KEY);
        if chosen != self.secure_kb.enabled_by_user {
            self.secure_kb.enabled_by_user = chosen;
            self.secure_kb.event();
            self.menus_dirty = true;
        }
        // Activation and resignation are iTerm2's events: a refused step is tried again on them.
        if edge {
            self.secure_kb.event();
            if !self.app_active {
                self.open_detectors.clear();
                self.open_timers.clear();
            }
        }
        crate::secure_keyboard::set_watching(crate::platform::secure_input::active());
        self.open_detectors.retain(|id, _| self.panes.contains_key(id));
        self.open_timers.retain(|id, _| self.panes.contains_key(id));
        self.open_timer_tick();
        let auto = self.globals.bool(sk::AUTO_KEY);
        let at_prompt = self.secure_at_prompt();
        let plan = self.secure_kb.plan(self.app_active, at_prompt, auto);
        if plan == Plan::Nothing {
            return;
        }
        let ok = matches!(crate::platform::secure_input::apply(plan == Plan::Enable), Ok(0));
        if !ok {
            // Once per refusal: the model waits for an event before it tries again.
            crate::rlog!("Secure keyboard entry change was refused");
        }
        self.secure_kb.applied(plan, ok);
        if ok {
            self.menus_dirty = true;
        }
        if plan == Plan::Enable && self.secure_kb.warning_due(at_prompt, crate::platform::secure_input::active()) {
            self.ask_scripts(Ask::new(sk::warning_spec(), Then::SecureKeyboard));
        }
    }

    /// Termurion > Secure Keyboard Entry: flips the choice and keeps it, whether or not the system
    /// accepted it.
    pub(super) fn toggle_secure_keyboard(&mut self) {
        self.secure_kb.enabled_by_user = !self.secure_kb.enabled_by_user;
        self.secure_kb.event();
        self.globals.set(sk::KEY, toml::Value::Boolean(self.secure_kb.enabled_by_user));
        self.save_globals();
        self.secure_keyboard_tick(false);
        self.menus_dirty = true;
    }

    /// The warning's answer: Cancel (the second button) turns the mode back off.
    pub(super) fn secure_keyboard_warning_answered(&mut self, index: usize) {
        if index == 1 && self.secure_kb.enabled_by_user {
            self.toggle_secure_keyboard();
        }
    }

    pub(super) fn secure_keyboard_checked(&self) -> bool {
        self.secure_kb.checked(crate::platform::secure_input::active(), self.secure_at_prompt(), self.globals.bool(sk::AUTO_KEY))
    }

    /// The corner key: (the person's choice, forced by a prompt or another program).
    pub(super) fn secure_keyboard_indicator(&self) -> (bool, bool) {
        self.secure_kb.indicator(crate::platform::secure_input::active(), self.globals.bool(sk::INDICATOR_KEY))
    }

    /// A command started (`Some`) or ended (`None`) in `pane` while the mode is on.
    pub(super) fn open_watch(&mut self, pane: PaneId, command: Option<String>) {
        let on = crate::platform::secure_input::active();
        match command {
            Some(text) => self.open_detectors.entry(pane).or_default().executed(&text, on),
            None => {
                if self.open_detectors.get_mut(&pane).is_some_and(|d| d.finished(on)) {
                    self.open_timers.insert(pane, Instant::now() + crate::secure_keyboard::OPEN_WAIT);
                }
            }
        }
    }

    /// The timer of a finished `open`: still secure after the wait, say why nothing came forward.
    fn open_timer_tick(&mut self) {
        let now = Instant::now();
        let due: Vec<PaneId> = self.open_timers.iter().filter(|(_, t)| **t <= now).map(|(p, _)| *p).collect();
        for pane in due {
            self.open_timers.remove(&pane);
            if !self.open_detectors.get_mut(&pane).is_some_and(|d| d.timer(crate::platform::secure_input::active())) {
                continue;
            }
            self.open_warning(pane);
        }
    }

    fn open_warning(&mut self, pane: PaneId) {
        // `openCommandDidFailWithSecureInputEnabled`: the setting, else a saved "Don't Remind Me Again".
        if !self.globals.bool(sk::OPEN_KEY) && self.announcement_suppressed(sk::OPEN_KEY, sk::OPEN_TEXT) {
            return;
        }
        self.ask(pane, sk::OPEN_ID, sk::OPEN_TEXT, &sk::OPEN_BUTTONS, false);
    }

    /// The announcement's answer: stop reminding (`warnAboutSecureKeyboardInputWithOpenCommand = NO`).
    pub(super) fn open_bar_answered(&mut self, button: Option<&str>) {
        if button == Some(sk::OPEN_BUTTONS[0]) {
            self.globals.set(sk::OPEN_KEY, toml::Value::Boolean(false));
            self.save_globals();
            self.announcement_chosen(sk::OPEN_KEY, sk::OPEN_TEXT, sk::OPEN_BUTTONS[0]);
        }
    }

    /// The indicator popover's link: hides the key (`disable-secure-keyboard-entry-indicator`).
    pub(super) fn disable_secure_indicator(&mut self) {
        self.globals.set(sk::INDICATOR_KEY, toml::Value::Boolean(false));
        self.save_globals();
        self.redraw();
    }
}
