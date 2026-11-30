//! iTerm2's offers to turn modes off after a host change (`PS:17929-18176`, `NC:528-567`,
//! `PSA:228-242`): when shell integration reports another host, mouse reporting, focus
//! reporting and paste bracketing a program on the previous host left on are turned off,
//! offered in a pane bar, or left alone, as each optional bool says.
//!
//! Carve-out: these offers are announcements, not `iTermWarning`s. Always and Never write a
//! plain optional bool, never `warnings::Spec` or the Suppressed Alerts catalog, so they are
//! not listed in Termurion > Suppressed Alerts (as in iTerm2); the Advanced pane's Unspecified
//! asks again. The Capture Output announcements are the same kind of exception.

use super::*;
use crate::marks::{HostPolicy, LeftOn};

/// A mode an offer turns off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Offer {
    Focus,
    Mouse,
    Paste,
    /// DEC mode 2048 (resize reports), offered by 13o's stuck-report detector.
    Dec2048,
    /// DEC mode 2031 (light/dark mode change reports), offered by stuck-report detection.
    DarkModeReporting,
    /// Kitty key reporting flags left on by a command (`1acab0d1d`).
    KeyReporting,
}

const OFFERS: [Offer; 6] = [Offer::Focus, Offer::Mouse, Offer::Paste, Offer::Dec2048, Offer::DarkModeReporting, Offer::KeyReporting];

/// Paste bracketing's Help button (`NC:560`).
pub(super) const PASTE_HELP_URL: &str = crate::links::HELP_PASTE_BRACKETING;

/// The optional bool that answers an offer for good (`PS:245-246`, `NC:33`).
pub(super) fn offer_key(o: Offer) -> &'static str {
    match o {
        Offer::Focus => "NoSyncTurnOffFocusReportingOnHostChange",
        Offer::Mouse => "NoSyncTurnOffMouseReportingOnHostChange",
        Offer::Paste => "NoSyncTurnOffBracketedPasteOnHostChange",
        Offer::Dec2048 => "NoSyncTurnOffDEC2048OnHostChange",
        Offer::DarkModeReporting => "NoSyncTurnOffDEC2031OnHostChange",
        Offer::KeyReporting => "NoSyncResetKeyReportingModeOnPrompt",
    }
}

/// iTerm2's announcement identifier, the bar's id (`PS:250-251`, `NC:28`).
pub(super) fn bar_id(o: Offer) -> &'static str {
    match o {
        Offer::Focus => "TurnOffFocusReportingOnHostChange",
        Offer::Mouse => "TurnOffMouseReportingOnHostChange",
        Offer::Paste => "TurnOffBracketedPasteOnHostChange",
        Offer::Dec2048 => "TurnOffDEC2048OnHostChange",
        Offer::DarkModeReporting => "TurnOffDEC2031OnHostChange",
        Offer::KeyReporting => "ResetKeyReportingMode",
    }
}

pub(super) fn offer_text(o: Offer) -> &'static str {
    match o {
        Offer::Focus => "Looks like focus reporting was left on when an ssh session ended unexpectedly or an app misbehaved. Turn it off?",
        Offer::Mouse => "Looks like mouse reporting was left on when an ssh session ended unexpectedly or an app misbehaved. Turn it off?",
        Offer::Paste => "Looks like paste bracketing was left on when an ssh session ended unexpectedly or an app misbehaved. Turn it off?",
        Offer::Dec2048 => "Looks like resize reporting was left on when an ssh session ended unexpectedly or an app misbehaved. Turn it off?",
        Offer::DarkModeReporting => "Looks like light/dark mode change reporting was left on when an ssh session ended unexpectedly or an app misbehaved. Turn it off?",
        Offer::KeyReporting => "The key reporting mode may have been left in an unusual setting when an ssh session died or an app crashed. Restore?",
    }
}

pub(super) fn offer_buttons(o: Offer) -> &'static [&'static str] {
    match o {
        Offer::Focus | Offer::Mouse | Offer::Dec2048 | Offer::DarkModeReporting | Offer::KeyReporting => &["_Yes", "Always", "Never"],
        Offer::Paste => &["_Yes", "Always", "Never", "Help"],
    }
}

/// An answer: the value to store (None stores nothing) and whether to turn the mode off now.
/// Every offer answers alike; Help and a close do neither (`PS:18090-18108`, `NC:538-563`).
pub(super) fn answer(button: Option<&str>) -> (Option<bool>, bool) {
    match button {
        Some("_Yes") => (None, true),
        Some("Always") => (Some(true), true),
        Some("Never") => (Some(false), false),
        _ => (None, false),
    }
}

/// The Terminal State toggle an offer turns off.
fn toggle_label(o: Offer) -> Option<&'static str> {
    match o {
        Offer::Focus => Some("Focus Reporting"),
        Offer::Mouse => Some("Mouse Reporting"),
        Offer::Paste => Some("Paste Bracketing"),
        // No toggle: the mode is switched off on the screen itself.
        Offer::Dec2048 | Offer::DarkModeReporting | Offer::KeyReporting => None,
    }
}

impl App {
    /// The pane's shell integration reported another account. A waiting outdated scripts
    /// notice goes (`PS:17909`). At a host change the screen found modes the previous host
    /// left on and turned off those whose answer is saved
    /// (`marks::Screen::reset_modes_on_host_change`); the rest are offered here, in iTerm2's
    /// order.
    pub(super) fn host_changed(&mut self, pane: PaneId, left_on: LeftOn) {
        self.drop_shell_version_notice(pane);
        let asked = [(left_on.mouse, Offer::Mouse), (left_on.focus, Offer::Focus), (left_on.paste, Offer::Paste)];
        for (_, o) in asked.into_iter().filter(|(on, _)| *on) {
            // A waiting offer with the same id is replaced, so one waits per mode.
            self.ask(pane, bar_id(o), offer_text(o), offer_buttons(o), true);
        }
    }

    /// The saved answers and mouse permission each screen decides a host change with, pushed
    /// before output is read.
    pub(super) fn sync_host_policy(&mut self) {
        let saved = |o| self.globals.optional_bool(offer_key(o));
        let (focus, mouse, paste) = (saved(Offer::Focus), saved(Offer::Mouse), saved(Offer::Paste));
        // The fake name and fake boot identity are read from the settings each pass.
        crate::host_identity::set_fakes(&self.globals.string("FakeFullyQualifiedDomainName"), &self.globals.string("FakeBootSessionUUID"));
        let local_names: std::sync::Arc<[String]> = super::statusbar_content::local_names().into();
        let ours: Option<std::sync::Arc<str>> = crate::host_identity::current_ours().map(Into::into);
        let allowed: Vec<(PaneId, bool)> = self.panes.keys().map(|id| (*id, self.mouse_allowed(*id))).collect();
        for (id, mouse_allowed) in allowed {
            if let Some(p) = self.panes.get_mut(&id) {
                p.own_mut().host_policy = HostPolicy { focus, mouse, paste, mouse_allowed, local_names: local_names.clone(), ours: ours.clone() };
            }
        }
    }

    /// An offer's answer. False for other bars.
    pub(super) fn host_offer_bar(&mut self, pane: PaneId, id: &str, button: Option<&str>) -> bool {
        let Some(o) = OFFERS.into_iter().find(|o| bar_id(*o) == id) else { return false };
        let (store, off) = answer(button);
        if let Some(v) = store {
            self.globals.set(offer_key(o), toml::Value::Boolean(v));
            self.save_globals();
        }
        if off {
            self.turn_off(pane, o);
        }
        if o == Offer::Paste && button == Some("Help")
            && let Err(e) = super::semantic_ui::shell_open(PASTE_HELP_URL, false) {
                self.banners.set("action", format!("Could not open {PASTE_HELP_URL}: {e}"));
            }
        true
    }

    /// Turns a mode off with its Terminal State toggle's "off" sequence.
    pub(super) fn turn_off(&mut self, pane: PaneId, o: Offer) {
        if let Some(p) = self.panes.get_mut(&pane) {
            match toggle_label(o) {
                Some(label) => {
                    p.own_mut().feed(crate::marks::toggle_off(label));
                }
                None => match o {
                    Offer::Dec2048 => p.own_mut().set_resize_reports(false),
                    Offer::DarkModeReporting => p.own_mut().set_color_scheme_reports(false),
                    Offer::KeyReporting => p.own_mut().reset_key_reporting_locally(),
                    _ => {}
                },
            }
            self.redraw();
        }
    }

    /// Offers to reset kitty key reporting when a command left it enabled (`1acab0d1d`).
    pub(super) fn offer_key_reporting_reset(&mut self, pane: PaneId) {
        if self.panes.get(&pane).is_some_and(|p| p.own().keys.profile_csi_u) {
            return;
        }
        match crate::stuck_mouse::next(self.globals.optional_bool(offer_key(Offer::KeyReporting))) {
            crate::stuck_mouse::Next::TurnOff => self.turn_off(pane, Offer::KeyReporting),
            crate::stuck_mouse::Next::Offer => {
                if !self.bars.get(&pane).is_some_and(|b| b.has(bar_id(Offer::KeyReporting))) {
                    self.ask(pane, bar_id(Offer::KeyReporting), offer_text(Offer::KeyReporting), offer_buttons(Offer::KeyReporting), true);
                }
            }
            crate::stuck_mouse::Next::Nothing => {}
        }
    }

    /// Dismisses any pending key reporting reset offer when key reporting is restored or another command starts.
    pub(super) fn dismiss_key_reporting_offer(&mut self, pane: PaneId) {
        if let Some(b) = self.bars.get_mut(&pane)
            && b.has(bar_id(Offer::KeyReporting))
        {
            b.retain(|bar| bar.id != bar_id(Offer::KeyReporting));
            self.redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The offers' texts, buttons, keys and answers (`PS:17953-18176`, `NC:528-567`).
    #[test]
    fn offers_follow_iterm2() {
        use Offer::*;
        use crate::marks::{HostStep, host_step};
        assert_eq!(host_step(Some(true)), HostStep::Off);
        assert_eq!(host_step(None), HostStep::Offer);
        assert_eq!(host_step(Some(false)), HostStep::Nothing);
        let left_on = |what: &str| format!("Looks like {what} was left on when an ssh session ended unexpectedly or an app misbehaved. Turn it off?");
        assert_eq!(offer_text(Focus), left_on("focus reporting"));
        assert_eq!(offer_text(Mouse), left_on("mouse reporting"));
        assert_eq!(offer_text(Paste), left_on("paste bracketing"));
        assert_eq!(offer_buttons(Focus), ["_Yes", "Always", "Never"]);
        assert_eq!(offer_buttons(Mouse), ["_Yes", "Always", "Never"]);
        assert_eq!(offer_buttons(Paste), ["_Yes", "Always", "Never", "Help"]);
        assert_eq!(offer_key(Focus), "NoSyncTurnOffFocusReportingOnHostChange");
        assert_eq!(offer_key(Mouse), "NoSyncTurnOffMouseReportingOnHostChange");
        assert_eq!(offer_key(Paste), "NoSyncTurnOffBracketedPasteOnHostChange");
        assert_eq!(bar_id(Focus), "TurnOffFocusReportingOnHostChange");
        assert_eq!(bar_id(Mouse), "TurnOffMouseReportingOnHostChange");
        assert_eq!(bar_id(Paste), "TurnOffBracketedPasteOnHostChange");
        assert_eq!(answer(Some("_Yes")), (None, true));
        assert_eq!(answer(Some("Always")), (Some(true), true));
        assert_eq!(answer(Some("Never")), (Some(false), false));
        assert_eq!(answer(None), (None, false), "closed");
        assert_eq!(answer(Some("Help")), (None, false));
        // 13o Task 6 (B3): DEC mode 2048's offer shares the answers; iTerm2 has no Advanced row for its key.
        assert_eq!(offer_text(Dec2048), left_on("resize reporting"));
        assert_eq!(offer_buttons(Dec2048), ["_Yes", "Always", "Never"]);
        assert_eq!(offer_key(Dec2048), "NoSyncTurnOffDEC2048OnHostChange");
        assert_eq!(bar_id(Dec2048), "TurnOffDEC2048OnHostChange");
        assert!(crate::schema::find_global("NoSyncTurnOffDEC2048OnHostChange").is_none());
        assert_eq!(offer_text(DarkModeReporting), left_on("light/dark mode change reporting"));
        assert_eq!(offer_buttons(DarkModeReporting), ["_Yes", "Always", "Never"]);
        assert_eq!(offer_key(DarkModeReporting), "NoSyncTurnOffDEC2031OnHostChange");
        assert_eq!(bar_id(DarkModeReporting), "TurnOffDEC2031OnHostChange");
        assert!(crate::schema::find_global("NoSyncTurnOffDEC2031OnHostChange").is_none());
        assert_eq!(offer_text(KeyReporting), "The key reporting mode may have been left in an unusual setting when an ssh session died or an app crashed. Restore?");
        assert_eq!(offer_buttons(KeyReporting), ["_Yes", "Always", "Never"]);
        assert_eq!(offer_key(KeyReporting), "NoSyncResetKeyReportingModeOnPrompt");
        assert_eq!(bar_id(KeyReporting), "ResetKeyReportingMode");
        assert!(crate::schema::find_global("NoSyncResetKeyReportingModeOnPrompt").is_none());
        assert_eq!(PASTE_HELP_URL, "https://github.com/datbird/termurion/blob/main/docs/help/paste-bracketing.md");
    }

    #[test]
    fn an_echoed_997_report_offers_to_turn_2031_off() {
        use std::time::{Duration, Instant};
        use crate::screen::Screen;
        use crate::stuck_mouse::{Detector, Turd};

        let mut s = Screen::new(40, 10);
        s.feed(b"\x1b[?2031h");
        assert!(s.color_scheme_reports());
        let report = s.feed(b"\x1b]11;rgb:ffff/ffff/ffff\x07");
        assert_eq!(report, b"\x1b[?997;2n");
        let report_dark = s.feed(b"\x1b]111\x07");
        assert_eq!(report_dark, b"\x1b[?997;1n");

        let t = Instant::now();
        let mut d = Detector::default();
        d.armed_as(&report_dark, t, Turd::Dec2031);
        assert!(d.is_armed(t), "6-byte 997;1n arms DEC 2031 detector");
        assert_eq!(d.kind(), Turd::Dec2031);
        assert!(d.output(b"$ 997;1n", t + Duration::from_millis(20)));
        assert!(!d.output(b"$ 997;1n", t + Duration::from_millis(30)), "offer appears once");

        assert_eq!(offer_text(Offer::DarkModeReporting), "Looks like light/dark mode change reporting was left on when an ssh session ended unexpectedly or an app misbehaved. Turn it off?");
        assert_eq!(offer_key(Offer::DarkModeReporting), "NoSyncTurnOffDEC2031OnHostChange");
        assert_eq!(bar_id(Offer::DarkModeReporting), "TurnOffDEC2031OnHostChange");
        assert_eq!(offer_buttons(Offer::DarkModeReporting), ["_Yes", "Always", "Never"]);
        assert_eq!(answer(Some("_Yes")), (None, true));

        let mouse_ui = include_str!("mouse_ui.rs");
        assert!(mouse_ui.contains("Turd::Dec2031 => (Offer::DarkModeReporting, \"NoSyncNeverAskAboutDEC2031Frustration\""), "stuck_tick wires DEC 2031 offer");
        assert!(include_str!("mod.rs").contains("self.write_dark_mode_report("), "restyle arms DEC 2031 detector");

        s.set_color_scheme_reports(false);
        assert!(!s.color_scheme_reports());
        assert_eq!(s.feed(b"\x1b]11;rgb:ffff/ffff/ffff\x07"), b"");
    }

    #[test]
    fn a_host_change_turns_2031_off() {
        let mut s = crate::screen::Screen::new(40, 10);
        s.feed(b"\x1b[?2031h\x1b]1337;RemoteHost=u@a\x07");
        assert!(s.color_scheme_reports(), "first host keeps 2031 on");
        s.feed(b"\x1b]1337;RemoteHost=u@a\x07\x1b]1337;RemoteHost=v@a\x07");
        assert!(s.color_scheme_reports(), "same host, another user keeps 2031 on");
        s.feed(b"\x1b]1337;RemoteHost=u@b\x07");
        assert!(!s.color_scheme_reports(), "new host turns 2031 off");
        assert_eq!(s.feed(b"\x1b]11;rgb:ffff/ffff/ffff\x07"), b"");
    }

    #[test]
    fn the_suppress_setting_skips_the_offer() {
        let s = crate::schema::find_global("NoSyncNeverAskAboutDEC2031Frustration").expect("NoSyncNeverAskAboutDEC2031Frustration in schema");
        assert_eq!((s.tab.as_str(), s.section.as_str(), s.kind), ("Advanced", "Warnings", crate::schema::Kind::Bool));
        assert_eq!(s.default, Some(toml::Value::Boolean(false)));
        assert_eq!(s.label, "Suppress the notification asking if you want to disable light/dark mode change reporting");
        assert_eq!(s.help, "Suppress the notification asking if you want to disable light/dark mode change reporting");

        let mouse_ui = include_str!("mouse_ui.rs");
        assert!(mouse_ui.contains("!self.globals.bool(\"NoSyncNeverAskAboutDEC2031Frustration\")"), "watch respects suppress setting");
        assert!(mouse_ui.contains("if self.globals.bool(never_ask) || !on {"), "stuck_tick respects suppress setting");
    }

    #[test]
    fn a_shell_that_writes_the_whole_key_mode_gets_no_offer() {
        use crate::screen::{Request, Screen};
        let prompt = b"\x1b]133;A\x07$ \x1b]133;B\x07";
        let cmd_start = b"\r\n\x1b]133;C\x07";
        let cmd_end = b"\x1b]133;D;0\x07";
        let offers = |s: &mut Screen| s.take_requests().into_iter().filter(|r| matches!(r, Request::OfferKeyReportingReset)).count();

        let mut s = Screen::new(80, 24);
        // Unmanaged command cycle first.
        s.feed(prompt);
        s.feed(cmd_start);
        s.feed(cmd_end);
        assert_eq!(offers(&mut s), 0);

        // Between FTCS D and the next FTCS C the shell sends CSI = 0 ; 1 u.
        s.feed(b"\x1b[=0;1u");
        s.feed(prompt);
        s.feed(cmd_start);
        // App then turns flags on and exits without restoring.
        s.feed(b"\x1b[=15u");
        s.feed(cmd_end);
        assert_eq!(offers(&mut s), 0, "shell owns the key reporting mode: no offer");

        // Managing shell replaces the leftover flags at its next prompt (CSI = 5 u) and disarms
        // (CSI = 0 ; 1 u) before FTCS C.
        s.feed(b"\x1b[=5u");
        s.feed(prompt);
        s.feed(b"\x1b[=0;1u");
        s.feed(cmd_start);
        s.feed(cmd_end);
        assert_eq!(offers(&mut s), 0);

        // Switching to a shell that does NOT write the mode restores the offer on the following command.
        s.feed(prompt);
        s.feed(cmd_start);
        s.feed(cmd_end);
        assert_eq!(offers(&mut s), 0);

        s.feed(prompt);
        s.feed(cmd_start);
        s.feed(b"\x1b[=15u");
        s.feed(cmd_end);
        assert_eq!(offers(&mut s), 1, "unmanaged shell after managed one offers again");

        // Termurion's own reset must not teach that the shell owns the mode.
        s.reset_key_reporting_locally();
        s.feed(prompt);
        s.feed(cmd_start);
        s.feed(b"\x1b[=15u");
        s.feed(cmd_end);
        assert_eq!(offers(&mut s), 1, "local reset is not evidence of shell ownership");

        // Dismisses a pending offer immediately when key reporting is restored to 0 at the prompt.
        s.feed(b"\x1b[=0u");
        assert!(s.take_requests().iter().any(|r| matches!(r, Request::DismissKeyReportingOffer)), "CSI = 0 u dismisses pending offer");

        // Dismisses a pending offer when a new command starts (FTCS C) while an offer is pending.
        let mut s2 = Screen::new(80, 24);
        s2.feed(prompt);
        s2.feed(cmd_start);
        s2.feed(b"\x1b[=15u");
        s2.feed(cmd_end);
        assert_eq!(offers(&mut s2), 1);
        s2.feed(prompt);
        s2.feed(cmd_start);
        assert!(s2.take_requests().iter().any(|r| matches!(r, Request::DismissKeyReportingOffer)), "FTCS C dismisses pending offer");
        s2.feed(cmd_end);
        s2.reset_key_reporting_locally();

        // soft_reset while an offer is pending clears stuck_keys and dismisses the offer.
        s2.feed(prompt);
        s2.feed(cmd_start);
        s2.feed(b"\x1b[=15u");
        s2.feed(cmd_end);
        assert_eq!(offers(&mut s2), 1);
        s2.soft_reset();
        assert!(s2.take_requests().iter().any(|r| matches!(r, Request::DismissKeyReportingOffer)), "soft_reset dismisses pending offer");

        // Profiles with Use libtickit protocol (CSI u) never offer.
        let mut tickit = Screen::with_look(80, 24, Default::default(), crate::screen::Look { csi_u: true, ..Default::default() });
        tickit.feed(prompt);
        tickit.feed(cmd_start);
        tickit.feed(b"\x1b[=15u");
        tickit.feed(cmd_end);
        assert_eq!(offers(&mut tickit), 0, "profile CSI u mode skips the offer");
    }

    #[test]
    fn push_and_pop_do_not_count_as_the_shell_owning_it() {
        use crate::screen::{Request, Screen};
        let prompt = b"\x1b]133;A\x07$ \x1b]133;B\x07";
        let cmd_start = b"\r\n\x1b]133;C\x07";
        let cmd_end = b"\x1b]133;D;0\x07";
        let offers = |s: &mut Screen| s.take_requests().into_iter().filter(|r| matches!(r, Request::OfferKeyReportingReset)).count();

        let mut s = Screen::new(80, 24);
        // Shell brackets its prompt with push/pop (CSI > 5 u / CSI < u), leaving flags 0 at C.
        s.feed(prompt);
        s.feed(b"\x1b[>5u\x1b[<u");
        s.feed(cmd_start);
        s.feed(cmd_end);
        assert_eq!(offers(&mut s), 0);

        // Next command leaks flags: offer must still fire.
        s.feed(prompt);
        s.feed(b"\x1b[>5u\x1b[<u");
        s.feed(cmd_start);
        s.feed(b"\x1b[=15u");
        s.feed(cmd_end);
        assert_eq!(offers(&mut s), 1, "push and pop do not count as whole-value writes");

        // Merge modes (=5;2u / =5;3u) also do not count as whole-value writes.
        s.reset_key_reporting_locally();
        s.feed(prompt);
        s.feed(b"\x1b[=5;2u\x1b[=5;3u");
        s.feed(cmd_start);
        s.feed(cmd_end);
        assert_eq!(offers(&mut s), 0);

        s.feed(prompt);
        s.feed(b"\x1b[=5;2u\x1b[=5;3u");
        s.feed(cmd_start);
        s.feed(b"\x1b[=15u");
        s.feed(cmd_end);
        assert_eq!(offers(&mut s), 1, "merge modes 2 and 3 do not count as whole-value writes");
    }
}
