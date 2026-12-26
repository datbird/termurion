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
/// The `open` command warning's setting, and the announcement it hides (`iTermNaggingController`).
pub const OPEN_KEY: &str = "WarnAboutSecureKeyboardInputWithOpenCommand";
pub const OPEN_ID: &str = "WarnAboutSecureKeyboardInputWithOpenCommand";
pub const OPEN_TEXT: &str = "The open command doesn’t activate other apps when Secure Keyboard Input is enabled.";
pub const OPEN_BUTTONS: [&str; 1] = ["Don’t Remind Me Again"];

/// The saved answer of the macOS 12 warning.
pub const WARNING_ID: &str = "NoSyncMontereySecureKeyboardEntryWarning";
pub const WARNING_HEADING: &str = "Secure Keyboard Entry Enabled";
pub const WARNING_BODY: &str = "Secure keyboard entry is enabled.\n\nIn macOS 12 and later, enabling Secure Keyboard Entry prevents other programs from being activated. This affects the `open` command as well as the panel shown when using Touch ID for sudo.";

/// `Indicator.SecureKeyboardEntryUser` and `...Forced` (the link is not followed).
pub const USER_HELP: &str = "Secure Keyboard Entry is enabled. Select Termurion > Secure Keyboard Entry to disable.\n[Disable this indicator.](iterm2:disable-secure-keyboard-entry-indicator)";
/// The same, as the hover shows it: a link is its label.
pub const USER_HOVER: &str = "Secure Keyboard Entry is enabled. Select Termurion > Secure Keyboard Entry to disable.\nDisable this indicator.";
pub const FORCED_HOVER: &str = "Secure Keyboard Entry is enabled because another app has turned it on.\nDisable this indicator.";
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
        link: None,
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
    /// The system refused the last step: no new try until an event (a toggle, activation or
    /// resignation), as iTerm2 tries only on those.
    refused: bool,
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
        if self.refused {
            return Plan::Nothing;
        }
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
        self.refused = !ok && plan != Plan::Nothing;
    }

    /// An event that tries again after a refusal.
    pub fn event(&mut self) {
        self.refused = false;
    }

    /// The stored choice changed elsewhere (the Settings row, another window's menu): the model
    /// takes it and a refused step may be tried again. True when it changed.
    pub fn follow_setting(&mut self, chosen: bool) -> bool {
        if chosen == self.enabled_by_user {
            return false;
        }
        self.enabled_by_user = chosen;
        self.event();
        true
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

    /// The menu item's state (`validateMenuItem:` for `toggleSecureInput:`): on while wanted,
    /// mixed while the system mode is on without Termurion wanting it, else off.
    pub fn menu_check(&self, system_on: bool, at_prompt: bool, auto: bool) -> MenuCheck {
        if self.desired(at_prompt, auto) {
            MenuCheck::On
        } else if system_on {
            MenuCheck::Mixed
        } else {
            MenuCheck::Off
        }
    }

    /// The menu check mark. The native menus have no mixed mark, so mixed shows unchecked.
    pub fn checked(&self, system_on: bool, at_prompt: bool, auto: bool) -> bool {
        self.menu_check(system_on, at_prompt, auto) == MenuCheck::On
    }

    /// The corner indicator: (the person's choice, forced by another app or a prompt).
    pub fn indicator(&self, system_on: bool, show: bool) -> (bool, bool) {
        (system_on && self.enabled_by_user && show, system_on && !self.enabled_by_user && show)
    }
}

/// The Secure Keyboard Entry menu item's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuCheck {
    On,
    Mixed,
    Off,
}

/// Whether the app is watching commands for a failed `open` (set while the system mode is on, so
/// a screen pays nothing otherwise).
static WATCHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn watching() -> bool {
    WATCHING.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_watching(on: bool) {
    WATCHING.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// How long after an `open` finishes the mode must still be on for the warning (3 s upstream).
pub const OPEN_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// `AppSwitchingPreventionDetector`: an `open` command that ends while secure input is on, and
/// secure input still on three seconds later, probably could not activate its app.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Detector {
    #[default]
    Ground,
    Pending,
    Waiting,
}

impl Detector {
    /// A command started running (`didExecute`).
    pub fn executed(&mut self, command: &str, system_on: bool) {
        if !system_on {
            return;
        }
        let valid = crate::ssh_args::shell_words(command).first().is_some_and(|w| w == "open") && crate::ssh_args::shell_words(command).len() > 1;
        *self = match (&*self, valid) {
            (Detector::Ground | Detector::Pending, true) => Detector::Pending,
            (Detector::Pending, false) => Detector::Ground,
            (other, _) => other.clone(),
        };
    }

    /// The command ended or was aborted (`commandDidFinish`): true when the timer starts.
    pub fn finished(&mut self, system_on: bool) -> bool {
        match self {
            Detector::Ground => false,
            Detector::Pending if system_on => {
                *self = Detector::Waiting;
                true
            }
            _ => {
                *self = Detector::Ground;
                false
            }
        }
    }

    /// The timer fired: true when the warning is due.
    pub fn timer(&mut self, system_on: bool) -> bool {
        if *self != Detector::Waiting {
            return false;
        }
        *self = Detector::Ground;
        system_on
    }

    /// Termurion lost focus: nothing is pending.
    pub fn resigned(&mut self) {
        *self = Detector::Ground;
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
        assert_eq!(c.plan(true, false, false), Plan::Nothing, "a refused call waits for an event");
        c.event();
        assert_eq!(c.plan(true, false, false), Plan::Enable, "and is tried again then");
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
        assert!(c.checked(true, false, false));
    }

    /// iTerm2 `iTermApplicationDelegate.m` validateMenuItem: wanted is On whether or not the system
    /// mode took; the mode on without being wanted (another app, or a refused off) is Mixed.
    #[test]
    fn the_menu_state_follows_iterm2() {
        let on = Controller::new(true);
        let off = Controller::new(false);
        assert_eq!(on.menu_check(true, false, false), MenuCheck::On);
        assert_eq!(on.menu_check(false, false, false), MenuCheck::On);
        assert_eq!(off.menu_check(true, false, false), MenuCheck::Mixed);
        assert_eq!(off.menu_check(false, false, false), MenuCheck::Off);
        assert_eq!(off.menu_check(false, true, true), MenuCheck::On, "a password prompt with the automatic setting");
        assert!(!off.checked(true, false, false), "mixed shows unchecked");
    }

    #[test]
    fn secure_input_open_detector_follows_upstream() {
        let mut d = Detector::default();
        d.executed("open", true);
        assert_eq!(d, Detector::Ground, "a bare open names nothing");
        d.executed("ls", true);
        assert_eq!(d, Detector::Ground);
        d.executed("open -a Safari", false);
        assert_eq!(d, Detector::Ground, "only while secure input is on");
        d.executed("open -a Safari", true);
        assert_eq!(d, Detector::Pending);
        d.executed("ls", true);
        assert_eq!(d, Detector::Ground, "another command clears it");
        d.executed("open x", true);
        assert!(d.finished(true), "the timer starts");
        assert!(!d.timer(false), "off again: no warning");
        d.executed("open x", true);
        assert!(d.finished(true) && d.timer(true), "still on after the wait: warn");
        assert_eq!(d, Detector::Ground);
        d.executed("open x", true);
        d.finished(true);
        d.resigned();
        assert!(!d.timer(true), "losing focus cancels");
        d.executed("open x", true);
        assert!(!d.finished(false), "off at the end: nothing");
        assert_eq!(OPEN_TEXT, "The open command doesn\u{2019}t activate other apps when Secure Keyboard Input is enabled.");
        assert_eq!(OPEN_BUTTONS, ["Don\u{2019}t Remind Me Again"]);
    }

    /// The settings rows work on macOS (greyed out and hidden from search elsewhere), with iTerm2's defaults.
    #[test]
    fn secure_input_rows_are_enabled_on_macos() {
        for (key, default) in [(KEY, false), (AUTO_KEY, true), (INDICATOR_KEY, true), (OPEN_KEY, true)] {
            let row = crate::schema::find_global(key).unwrap_or_else(|| panic!("{key}"));
            assert_eq!(row.default.as_ref().and_then(|v| v.as_bool()), Some(default), "{key}");
            assert!(!row.macos_only && row.only_on.as_deref() == Some("macos"), "{key}");
            assert_eq!(row.unavailable_here(), !cfg!(target_os = "macos"), "{key}");
        }
    }

    #[test]
    fn secure_input_indicator_hover_is_plain_and_the_link_routes() {
        assert_eq!(USER_HOVER, crate::scene::plain_markdown(USER_HELP));
        assert_eq!(FORCED_HOVER, crate::scene::plain_markdown(FORCED_HELP));
        let r = crate::chat_routes::Route::DisableSecureIndicator("s1".into());
        assert_eq!(crate::chat_routes::format(&r), "iterm2:disable-secure-keyboard-entry-indicator?s=s1");
        assert_eq!(crate::chat_routes::parse("iterm2:disable-secure-keyboard-entry-indicator?s=s1&t=x"), Some(r));
        assert!(include_str!("app/chat_session_app.rs").contains("IndicatorKind::SecureUser | IndicatorKind::SecureForced => chat_routes::secure_routes(&reference)"));
    }

    /// The Settings row and the menu share one key; the tick follows the key, and each pane has its own detector.
    #[test]
    fn secure_input_row_follows_the_menu_and_detectors_are_per_pane() {
        let mut c = Controller::new(false);
        c.applied(Plan::Enable, false);
        assert!(c.follow_setting(true), "the row turned it on");
        assert!(c.enabled_by_user && !c.refused, "a refused step is tried again");
        assert!(!c.follow_setting(true), "no change, nothing to do");
        assert!(c.follow_setting(false) && !c.enabled_by_user);
        // The tick reads the key each pass (App glue, which no test can build).
        let ui = include_str!("app/secure_keyboard_ui.rs");
        let tick = &ui[ui.find("fn secure_keyboard_tick").unwrap()..ui.find("pub(super) fn toggle_secure_keyboard").unwrap()];
        assert!(tick.contains("self.secure_kb.follow_setting(self.globals.bool(sk::KEY))"));
        assert!(ui.contains("open_detectors.entry(pane)") && !ui.contains("self.open_detector."));
        let keys = include_str!("settings_keys.rs");
        assert!(!keys.contains(concat!("s.macos", "_only")), "Toggle Setting asks the per-OS rule");
    }
}
