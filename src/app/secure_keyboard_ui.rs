//! Secure Keyboard Entry in the window (`iTermSecureKeyboardEntryController`): the menu item, the
//! check mark, the warning and the corner key. The mode follows the app-wide front/back edge.

use super::scripts_alerts::{Ask, Then};
use super::App;
use crate::secure_keyboard::{self as sk, Plan};

impl App {
    /// A password prompt in the focused pane of the key window, with the automatic setting on.
    fn secure_at_prompt(&self) -> bool {
        self.focused && self.app_active && self.focused_pane_id().and_then(|id| self.panes.get(&id)).is_some_and(|p| p.text_is_secure())
    }

    /// Brings the system mode in line with the model; run on every pass, it does nothing unless
    /// something changed. Where the OS has no such mode it never acts.
    pub(super) fn secure_keyboard_tick(&mut self) {
        if crate::platform::secure_input::available().is_err() {
            return;
        }
        let auto = self.globals.bool(sk::AUTO_KEY);
        let at_prompt = self.secure_at_prompt();
        let plan = self.secure_kb.plan(self.app_active, at_prompt, auto);
        if plan == Plan::Nothing {
            return;
        }
        let ok = matches!(crate::platform::secure_input::apply(plan == Plan::Enable), Ok(0));
        if !ok {
            crate::rlog!("Secure keyboard entry change was refused");
        }
        self.secure_kb.applied(plan, ok);
        self.menus_dirty = true;
        if plan == Plan::Enable && self.secure_kb.warning_due(at_prompt, crate::platform::secure_input::active()) {
            self.ask_scripts(Ask::new(sk::warning_spec(), Then::SecureKeyboard));
        }
    }

    /// Termurion > Secure Keyboard Entry: flips the choice and keeps it, whether or not the system
    /// accepted it.
    pub(super) fn toggle_secure_keyboard(&mut self) {
        self.secure_kb.enabled_by_user = !self.secure_kb.enabled_by_user;
        self.globals.set(sk::KEY, toml::Value::Boolean(self.secure_kb.enabled_by_user));
        self.save_globals();
        self.secure_keyboard_tick();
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
}
