//! Secure Keyboard Entry (`iTermSecureKeyboardEntryController.m`): the model that decides when the
//! system's secure event input mode is on. It is on while Termurion is in front and the person
//! chose it (or a session sits at a password prompt and the automatic setting is on), and off the
//! moment Termurion loses focus, so other programs get their keys back.

use crate::warnings::{Kind, Spec};

/// iTerm2's user default for the menu choice (`iTermSecureKeyboardEntryEnabledUserDefaultsKey`).
pub const KEY: &str = "Secure Input";
/// Turn it on at password prompts without the person asking (`enableSecureKeyboardEntryAutomatically`).
pub const AUTO_KEY: &str = "EnableSecureKeyboardEntryAutomatically";
/// The corner key glyph (`showSecureKeyboardEntryIndicator`).
pub const INDICATOR_KEY: &str = "ShowSecureKeyboardEntryIndicator";
/// The saved answer of the macOS 12 warning.
pub const WARNING_ID: &str = "NoSyncMontereySecureKeyboardEntryWarning";
pub const WARNING_HEADING: &str = "Secure Keyboard Entry Enabled";
pub const WARNING_BODY: &str = "Secure keyboard entry is enabled.\n\nIn macOS 12 and later, enabling Secure Keyboard Entry prevents other programs from being activated. This affects the `open` command as well as the panel shown when using Touch ID for sudo.";

/// `Indicator.SecureKeyboardEntryUser` and `...Forced` (the link is not followed).
pub const USER_HELP: &str = "Secure Keyboard Entry is enabled. Select Termurion > Secure Keyboard Entry to disable.\n[Disable this indicator.](iterm2:disable-secure-keyboard-entry-indicator)";
pub const FORCED_HELP: &str = "Secure Keyboard Entry is enabled because another app has turned it on.\n[Disable this indicator.](iterm2:disable-secure-keyboard-entry-indicator)";

/// The warning: OK leaves it on; Cancel turns it back off (`showMontereyWarning`).
pub fn warning_spec() -> Spec {
    Spec {
        id: Some(WARNING_ID.to_string()),
        kind: Kind::Permanent,
        heading: WARNING_HEADING.to_string(),
        text: WARNING_BODY.to_string(),
        labels: vec![crate::api_auth::OK.to_string(), crate::api_auth::CANCEL.to_string()],
        cancel: Some(1),
        never_remember: Vec::new(),
    }
}

/// What the system call should do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    Nothing,
    Enable,
    Disable,
}

#[derive(Clone, Debug, Default)]
pub struct Controller {
    /// The menu choice (`_enabledByUserDefault`).
    pub enabled_by_user: bool,
    /// Calls to Enable not yet matched by a Disable (`_count`).
    count: u32,
    warning_shown: bool,
}

impl Controller {
    pub fn new(enabled_by_user: bool) -> Controller {
        Controller { enabled_by_user, ..Default::default() }
    }

    /// `isDesired`: the choice, or a password prompt while the automatic setting is on.
    pub fn desired(&self, at_prompt: bool, auto: bool) -> bool {
        self.enabled_by_user || (auto && at_prompt)
    }

    /// `update`: on only while Termurion is in front, and only a change is a step.
    pub fn plan(&self, app_active: bool, at_prompt: bool, auto: bool) -> Plan {
        let secure = self.desired(at_prompt, auto) && app_active;
        match (secure, self.count > 0) {
            (true, false) => Plan::Enable,
            (false, true) => Plan::Disable,
            _ => Plan::Nothing,
        }
    }

    /// The system's answer to a step: a refused call changes nothing.
    pub fn applied(&mut self, plan: Plan, ok: bool) {
        match (plan, ok) {
            (Plan::Enable, true) => self.count += 1,
            (Plan::Disable, true) => self.count = self.count.saturating_sub(1),
            _ => {}
        }
    }

    /// Whether the warning is due after turning it on: once per launch, the person's choice only,
    /// and not for a prompt that asked for it (`warnIfNeeded`, `showMontereyWarning`).
    pub fn warning_due(&mut self, at_prompt: bool, system_on: bool) -> bool {
        if at_prompt || !self.enabled_by_user || !system_on || self.warning_shown {
            return false;
        }
        self.warning_shown = true;
        true
    }

    /// The menu check: on while the system mode is on and wanted.
    pub fn checked(&self, system_on: bool, at_prompt: bool, auto: bool) -> bool {
        system_on && self.desired(at_prompt, auto)
    }

    /// The corner indicator: (the person's choice, forced by another app or a prompt).
    pub fn indicator(&self, system_on: bool, show: bool) -> (bool, bool) {
        (system_on && self.enabled_by_user && show, system_on && !self.enabled_by_user && show)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_input_follows_the_setting_on_focus() {
        let mut c = Controller::new(true);
        assert_eq!(c.plan(true, false, false), Plan::Enable, "in front with the setting on");
        c.applied(Plan::Enable, true);
        assert_eq!(c.plan(true, false, false), Plan::Nothing, "already on");
        assert_eq!(c.plan(false, false, false), Plan::Disable, "off when Termurion loses focus");
        c.applied(Plan::Disable, true);
        assert_eq!(c.plan(true, false, false), Plan::Enable, "back on when it returns");
        c.applied(Plan::Enable, false);
        assert_eq!(c.plan(true, false, false), Plan::Enable, "a refused call is tried again");
        c.enabled_by_user = false;
        assert_eq!(c.plan(true, false, false), Plan::Nothing);
        assert_eq!(Controller::new(false).plan(true, true, true), Plan::Enable, "a password prompt asks for it");
        assert_eq!(Controller::new(false).plan(true, true, false), Plan::Nothing, "unless the automatic setting is off");
        assert_eq!(Controller::new(true).plan(false, false, false), Plan::Nothing, "never on while behind");
    }

    #[test]
    fn secure_input_warning_text_matches_upstream() {
        let s = warning_spec();
        assert_eq!(s.heading, "Secure Keyboard Entry Enabled");
        assert_eq!(s.text, "Secure keyboard entry is enabled.\n\nIn macOS 12 and later, enabling Secure Keyboard Entry prevents other programs from being activated. This affects the `open` command as well as the panel shown when using Touch ID for sudo.");
        assert_eq!(s.labels, vec!["OK", "Cancel"]);
        assert_eq!(s.id.as_deref(), Some("NoSyncMontereySecureKeyboardEntryWarning"));
        assert_eq!(s.kind, Kind::Permanent);
        assert_eq!(USER_HELP, "Secure Keyboard Entry is enabled. Select Termurion > Secure Keyboard Entry to disable.\n[Disable this indicator.](iterm2:disable-secure-keyboard-entry-indicator)");
        assert_eq!(FORCED_HELP, "Secure Keyboard Entry is enabled because another app has turned it on.\n[Disable this indicator.](iterm2:disable-secure-keyboard-entry-indicator)");
        let mut c = Controller::new(true);
        assert!(c.warning_due(false, true) && !c.warning_due(false, true), "once");
        assert!(!Controller::new(true).warning_due(true, true), "not for a password prompt");
        assert!(!Controller::new(false).warning_due(false, true), "only the person's choice");
    }

    #[test]
    fn secure_input_indicator_and_check_follow_state() {
        let c = Controller::new(true);
        assert_eq!(c.indicator(true, true), (true, false));
        assert_eq!(c.indicator(true, false), (false, false), "the setting hides it");
        assert_eq!(Controller::new(false).indicator(true, true), (false, true));
        assert_eq!(c.indicator(false, true), (false, false));
        assert!(c.checked(true, false, false) && !c.checked(false, false, false));
    }
}
