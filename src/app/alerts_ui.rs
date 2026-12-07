//! Notifications in the window: which post, their texts, the click that reveals the session,
//! Session Ended, escape-sequence alerts, Notify on Status Change, and the idle code.

use std::time::{Duration, Instant};

use super::*;
use crate::alerts::{self, AlertKind, AlertPrefs};

/// Escape-sequence alerts: at most one a second per session.
const TERMINAL_EVERY: Duration = Duration::from_secs(1);
pub(super) const STATUS_BAR: &str = "status-change";

/// Every pane has an entry in `last` and it equals the pane's status now, and `last` holds no
/// pane that is gone.
fn statuses_unchanged<'a, S: std::borrow::Borrow<Option<String>>>(last: &HashMap<PaneId, Option<String>>, mut now: impl ExactSizeIterator<Item = (&'a PaneId, S)>) -> bool {
    last.len() == now.len() && now.all(|(id, status)| last.get(id).is_some_and(|before| before == status.borrow()))
}

/// `tick_status_change` has nothing to do: no watch waits and no status moved.
fn status_idle<'a, S: std::borrow::Borrow<Option<String>>>(watches: usize, last: &HashMap<PaneId, Option<String>>, now: impl ExactSizeIterator<Item = (&'a PaneId, S)>) -> bool {
    watches == 0 && statuses_unchanged(last, now)
}

impl App {
    fn alert_prefs(&self, pane: PaneId) -> AlertPrefs {
        let p = self.panes.get(&pane).and_then(|p| self.store.get(&p.profile));
        let b = |k: &str| p.is_some_and(|p| p.bool(k));
        AlertPrefs {
            enabled: b("BM Growl"),
            bell: b("Send Bell Alert"),
            idle: b("Send Idle Alert"),
            new_output: b("Send New Output Alert"),
            session_ended: b("Send Session Ended Alert"),
            terminal: b("Send Terminal Generated Alerts"),
            suppress_active: b("Suppress Alerts in Active Session"),
        }
    }

    /// A session's name (its title, else its profile's name) and its tab's number (from 1).
    pub(super) fn session_label(&self, pane: PaneId) -> (String, usize) {
        let name = self.panes.get(&pane).map(|p| p.own().title().map(str::to_string).unwrap_or_else(|| self.store.get(&p.profile).map(|pr| pr.string("Name")).unwrap_or_default())).unwrap_or_default();
        let tab = self.tabs.iter().position(|t| t.layout.panes().contains(&pane)).map_or(1, |i| i + 1);
        (name, tab)
    }

    /// The one way the app shows a notification: a failure puts the red bar up, and the next
    /// notification that shows clears it (permission turned on again, say).
    pub(super) fn show_notification(&mut self, title: &str, body: &str, silent: bool) -> Result<(), String> {
        let r = crate::platform::notify::show_with(title, body, silent);
        if self.banners.notify_result(&r) {
            self.redraw();
        }
        r
    }

    /// Posts an alert when the profile and the user's view allow it.
    /// True when the balloon was shown.
    pub(super) fn post_alert(&mut self, pane: PaneId, kind: AlertKind) -> bool {
        let shown = self.tabs.get(self.active).is_some_and(|t| t.layout.panes().contains(&pane));
        let looking = alerts::looked_at(self.focused, shown);
        if !alerts::should_post(&kind, self.alert_prefs(pane), looking, self.looking_at(pane)) {
            return false;
        }
        let (name, tab) = self.session_label(pane);
        let (title, body) = alerts::text(&kind, &name, tab, self.globals.bool("SimpleNotifications"), &self.globals.string("SessionEndMessageText"));
        let r = self.show_notification(&title, &body, self.globals.bool("SilentUserNotifications"));
        // An Err that tells the earlier show's failure still queued this one.
        let went = crate::platform::notify::went_out(&r);
        if went {
            self.notified_pane(pane);
            // The balloon holds one notification: a web one it replaces is told it closed.
            self.web_note_replaced();
        }
        went
    }

    /// OSC 9 and OSC 1337 Notification.
    pub(super) fn terminal_alert(&mut self, pane: PaneId, title: Option<String>, message: String) {
        if self.alert_limits.allow(pane, Instant::now(), TERMINAL_EVERY) {
            self.post_alert(pane, AlertKind::Terminal { title, message });
        }
    }

    /// A notification about `pane` was just shown: a click on it reveals that session.
    pub(super) fn notified_pane(&mut self, pane: PaneId) {
        self.last_notified = Some(pane);
        self.last_notified_script = None;
        self.last_notified_debug = None;
        remember_notified(&mut self.notified, crate::platform::notify::shown_count(), pane);
    }

    /// A click on a notification: Termurion comes forward on the session it named, or on the
    /// Script Console entry of the script that failed. An older notification (Linux keeps
    /// several clickable) reveals its own session.
    pub(super) fn reveal_notified(&mut self, click: crate::platform::notify::Click) {
        self.activation = click.activation;
        let newest = crate::platform::notify::shown_count();
        if click.shown != newest {
            // One that named no session (a script failure, a debug notice, a link) still brings
            // Termurion forward.
            match older_click(&self.notified, click.shown) {
                OlderClick::Session(pane) => self.reveal_notified_pane(pane),
                OlderClick::Forward => self.bring_forward(),
            }
            self.activation = None;
            return;
        }
        self.reveal_newest(newest);
        self.activation = None;
    }

    fn reveal_newest(&mut self, newest: u64) {
        if let Some((at, url)) = self.last_notified_link.take()
            && crate::platform::notify::still_shown(at, newest) {
                if let Err(e) = super::semantic_ui::shell_open(&url, false) {
                    self.banners.set("action", e);
                }
                return;
            }
        if crate::dlog::same_notice(self.last_notified_debug, newest) {
            return self.disable_debug_logging_from_notice();
        }
        if let Some(id) = self.last_notified_script.clone() {
            return self.reveal_script_entry(&id);
        }
        let Some(pane) = self.last_notified else { return };
        self.reveal_notified_pane(pane);
    }

    /// A click on a notification about `pane` (a session's stable id, which survives tabs and
    /// windows moving or closing around it): reveals the session where it is now, and does nothing
    /// when it is gone (a016587a1). It never lands on another session or tab.
    fn reveal_notified_pane(&mut self, pane: PaneId) {
        let here = self.tabs.iter().map(|t| t.layout.panes()).collect::<Vec<_>>();
        let parked: Vec<Vec<PaneId>> = self.windows.parked().flat_map(|(_, s)| s.tabs.iter().map(|t| t.layout.panes())).collect();
        if click_target(pane, here.iter().chain(parked.iter()).flatten().copied(), |p| self.panes.contains_key(&p)).is_some() {
            self.reveal_pane(pane);
        }
    }

    /// Brings a pane to the front: its tab, the pane, the window.
    pub(super) fn reveal_pane(&mut self, pane: PaneId) {
        // A hidden workgroup peer takes its group's slot first (`PS:reveal`).
        self.reveal_as_peer(pane);
        self.enter_pane_window(pane);
        if let Some(w) = self.current_window() {
            self.last_window = Some(w);
        }
        if let Some(i) = self.tabs.iter().position(|t| t.layout.panes().contains(&pane)) {
            self.select_tab(i);
            self.tabs[i].set_focused(pane);
        }
        // A minimized window takes no focus until it is restored; a hidden hotkey window shows.
        self.bring_forward();
        self.relayout();
    }

    /// Session Ended, for a pane whose process exited.
    pub(super) fn session_ended(&mut self, pane: PaneId) {
        self.code_review_member_ended(pane);
        self.post_alert(pane, AlertKind::SessionEnded);
    }

    /// Fires any expired `expires-on=progress-end` tab statuses, prunes snoozes whose status
    /// changed, wakes expired timed snoozes, and returns the earliest remaining deadline.
    pub(super) fn tick_tab_status(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let mut wake: Option<Instant> = None;
        let mut expired = Vec::new();
        for (id, p) in self.panes.iter_mut() {
            let mut s = p.own_mut();
            if s.tick_tab_status(now) {
                expired.push(*id);
            }
            if let Some(d) = s.tab_status_deadline() {
                wake = Some(wake.map_or(d, |w| w.min(d)));
            }
        }
        if let Some(d) = self.tick_program_status(now) {
            wake = Some(wake.map_or(d, |w| w.min(d)));
        }
        if !expired.is_empty() {
            self.tools_changed();
            for id in expired {
                self.invalidate_and_redraw_pane_window(id);
            }
        }
        if !self.snoozes.is_empty() {
            self.prune_snoozes();
            let woken = self.snoozes.wake_expired(now);
            if !woken.is_empty() {
                self.tools_changed();
                for id in woken {
                    self.invalidate_and_redraw_pane_window(id);
                }
            }
            if let Some(d) = self.snoozes.next_deadline() {
                wake = Some(wake.map_or(d, |w| w.min(d)));
            }
        }
        wake
    }

    /// Held OSC 7501 notifications whose interval ended go out, one text for all of a session's
    /// records. Returns the earliest deadline still waiting.
    pub(super) fn tick_program_status(&mut self, now: Instant) -> Option<Instant> {
        let patterns = self.status_patterns();
        let mut wake: Option<Instant> = None;
        let mut posts: Vec<(PaneId, String)> = Vec::new();
        for (id, p) in self.panes.iter_mut() {
            let mut s = p.own_mut();
            if s.program_status_deadline().is_none() {
                continue;
            }
            // A record that left a notifying state since its notice was held is no longer news.
            let notifying = crate::status_tool::notifying_keys(&s.program_status_display(), &patterns);
            s.program_status.notifier.retain(&notifying);
            if let Some(text) = s.program_status.notifier.tick(now) {
                posts.push((*id, text));
            }
            if let Some(d) = s.program_status_deadline() {
                wake = Some(wake.map_or(d, |w| w.min(d)));
            }
        }
        for (pane, text) in posts {
            self.post_program_status_notice(pane, &text);
        }
        wake
    }

    /// Records the program moved into a new state: each one whose status notifies posts its
    /// own notification, rate limited per session (`programStatusRecordDidChangeState`).
    pub(super) fn program_status_announced(&mut self, pane: PaneId, records: Vec<(String, Option<String>, bool, String)>) {
        let patterns = self.status_patterns();
        let now = Instant::now();
        let mut posts = Vec::new();
        if let Some(p) = self.panes.get_mut(&pane) {
            let mut s = p.own_mut();
            for (key, label, is_root, status) in records {
                if !crate::status_tool::should_notify(Some(&status), &patterns) {
                    continue;
                }
                let text = crate::program_status::notice_text(label.as_deref(), is_root, &status);
                if let Some(now_text) = s.program_status.notifier.notify(now, &key, text) {
                    posts.push(now_text);
                }
            }
            let notifying = crate::status_tool::notifying_keys(&s.program_status_display(), &patterns);
            s.program_status.notifier.retain(&notifying);
        }
        for text in posts {
            self.post_program_status_notice(pane, &text);
        }
        self.tools_changed();
    }

    fn post_program_status_notice(&mut self, pane: PaneId, text: &str) {
        let (title, _) = crate::status_tool::notify_text(&self.session_label(pane).0, "");
        match self.show_notification(&title, text, self.globals.bool("SilentUserNotifications")) {
            Ok(()) => self.notified_pane(pane),
            Err(_) => {}
        }
    }

    /// Status changes, seen once per pass: the pattern notifications, the Session Status
    /// bell's watch, and Window > Notify on Status Change (armed, the next change of a
    /// session's status shows a bar, then it disarms) (`status_changes`).
    pub(super) fn tick_status_change(&mut self) {
        if self.status_change_idle() {
            return;
        }
        let now: Vec<(PaneId, Option<String>)> = self.panes.iter().map(|(id, p)| (*id, p.own().tab_status.status.clone())).collect();
        let mut changes = Vec::new();
        for (id, status) in &now {
            // A pane seen for the first time had no status before.
            let before = self.last_status.get(id).cloned().unwrap_or(None);
            if before != *status {
                changes.push((*id, before, status.clone()));
            }
        }
        self.last_status = now.into_iter().collect();
        // Sessions whose status is the highest-priority pattern are waiting (`PTYTab.m:7729-7737`).
        if !changes.is_empty() {
            let patterns = self.status_patterns();
            let priorities: Vec<&str> = patterns.iter().map(|p| p.pattern.as_str()).collect();
            for (id, _, status) in &changes {
                let waiting = crate::bell_badge::is_waiting(status.as_deref(), &priorities);
                self.bell_badge.waiting(&id.to_string(), waiting, self.app_active);
            }
        }
        if !changes.is_empty() || !self.status_watches.is_empty() {
            self.status_changes(&changes);
        }
        self.orch_status_changed(&changes);
        self.code_review_status_changed(&changes);
    }

    /// Nothing for `tick_status_change` to do: no watch waits and every pane's status is what
    /// it was last pass, so no change could be found and no list needs rebuilding.
    pub(super) fn status_change_idle(&self) -> bool {
        status_idle(self.status_watches.len(), &self.last_status, self.panes.iter().map(|(id, p)| (id, p.own().tab_status.status.clone())))
    }

    /// The status bar's answer. False for other bars.
    pub(super) fn status_bar(&mut self, pane: PaneId, id: &str, button: Option<&str>) -> bool {
        if id != STATUS_BAR {
            return false;
        }
        if button == Some("Reveal") {
            self.reveal_pane(pane);
        }
        true
    }

    /// "Periodically send an ASCII code when idle". When to come back.
    pub(super) fn tick_idle_codes(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let mut wake: Option<Instant> = None;
        let due: Vec<(PaneId, u8, Duration)> = self
            .panes
            .iter()
            .filter_map(|(id, p)| {
                let pr = self.store.get(&p.profile)?;
                pr.bool("Send Code When Idle").then(|| (*id, pr.int("Idle Code").clamp(0, 255) as u8, alerts::safe_secs(pr.float("Idle Period"), 1.0, 86400.0)))
            })
            .collect();
        for (id, code, period) in due {
            let last_output = self.activity.get(&id).and_then(|a| a.last_output()).unwrap_or(self.started);
            let sent = self.idle_sent.get(&id).copied();
            // iTerm2's doAntiIdle skips a tmux gateway: the code would land in tmux's commands.
            if alerts::idle_code_due(last_output, sent, now, period) && !self.tmux.contains_key(&id) {
                if let Some(p) = self.panes.get_mut(&id) {
                    p.reply(&[code]);
                }
                self.idle_sent.insert(id, now);
            }
            let next = sent.map_or(last_output, |s| s.max(last_output)) + period;
            wake = Some(wake.map_or(next, |w| w.min(next)));
        }
        wake
    }
}

/// How many notifications' sessions are kept for their clicks (Linux keeps 64 clickable).
const NOTIFIED_CAP: usize = 64;

fn remember_notified(list: &mut std::collections::VecDeque<(u64, PaneId)>, shown: u64, pane: PaneId) {
    list.push_back((shown, pane));
    if list.len() > NOTIFIED_CAP {
        list.pop_front();
    }
}

/// The session the notification shown as `shown` was about.
fn notified_session(list: &std::collections::VecDeque<(u64, PaneId)>, shown: u64) -> Option<PaneId> {
    list.iter().rev().find(|(n, _)| *n == shown).map(|(_, p)| *p)
}

/// The session a click on a notification reveals: `pane` when it is still a live session in one
/// of the windows' tabs (`in_tabs` lists the panes they hold), else nothing (a016587a1: "A click
/// reveals the session in a tab with that ID, or does nothing").
fn click_target(pane: PaneId, mut in_tabs: impl Iterator<Item = PaneId>, alive: impl Fn(PaneId) -> bool) -> Option<PaneId> {
    (alive(pane) && in_tabs.any(|p| p == pane)).then_some(pane)
}

/// What a click on an older notification does.
#[derive(Debug, PartialEq)]
enum OlderClick {
    /// Reveals the session it was about.
    Session(PaneId),
    /// It named no session: Termurion comes forward.
    Forward,
}

fn older_click(list: &std::collections::VecDeque<(u64, PaneId)>, shown: u64) -> OlderClick {
    notified_session(list, shown).map_or(OlderClick::Forward, OlderClick::Session)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statuses(list: &[(PaneId, Option<&str>)]) -> HashMap<PaneId, Option<String>> {
        list.iter().map(|(id, s)| (*id, s.map(str::to_string))).collect()
    }

    /// a016587a1: a notification names its session by its stable id, so a click finds it after tabs
    /// moved or closed, in any window; a session that is gone is not stood in for by another one.
    #[test]
    fn a_notification_click_finds_its_session_by_id() {
        use std::collections::VecDeque;
        let mut list: VecDeque<(u64, PaneId)> = VecDeque::new();
        remember_notified(&mut list, 1, 30);
        remember_notified(&mut list, 2, 50);
        // Tabs reordered and an earlier tab closed: pane 30 is now the first of the window's tabs,
        // but the click still names pane 30, not "tab 3".
        let live = |p: PaneId| [10, 30, 50].contains(&p);
        let tabs = || vec![30, 10, 50].into_iter();
        assert_eq!(notified_session(&list, 1), Some(30));
        assert_eq!(click_target(30, tabs(), live), Some(30));
        // The session moved to another window (its panes are in that window's tabs now): found.
        assert_eq!(click_target(50, vec![10, 30].into_iter().chain([50]), live), Some(50));
        // Closed: nothing, whichever panes the tabs hold now.
        let gone = |p: PaneId| [10, 50].contains(&p);
        assert_eq!(click_target(30, vec![10, 50].into_iter(), gone), None);
        // A pane id that a tab still lists but the session table dropped is nothing too.
        assert_eq!(click_target(30, tabs(), gone), None);
        // A click with no window at all (every tab closed).
        assert_eq!(click_target(30, std::iter::empty(), live), None);
        // Both click paths, the newest notification's and an older one's, reveal through it, and
        // never `reveal_pane` on a stale id directly.
        let src = include_str!("alerts_ui.rs").split("#[cfg(test)]").next().unwrap();
        let click = &src[src.find("fn reveal_notified(").unwrap()..];
        let click = &click[..click.find("\n    }\n").unwrap()];
        assert!(click.contains("self.reveal_notified_pane(pane)") && !click.contains("self.reveal_pane("), "{click}");
        let newest = &src[src.find("fn reveal_newest(").unwrap()..];
        let newest = &newest[..newest.find("\n    }\n").unwrap()];
        assert!(newest.contains("self.reveal_notified_pane(pane)") && !newest.contains("self.reveal_pane("), "{newest}");
    }

    #[test]
    fn tick_status_change_does_nothing_when_nothing_is_due() {
        let last = statuses(&[(1, Some("Busy")), (2, None)]);
        let now = statuses(&[(1, Some("Busy")), (2, None)]);
        assert!(statuses_unchanged(&last, now.iter()), "the same statuses leave nothing to find");
        assert!(statuses_unchanged(&HashMap::new(), HashMap::new().iter()), "no panes, no work");
        assert!(status_idle(0, &last, now.iter()), "no watch, no change");
    }

    #[test]
    fn a_waiting_status_watch_keeps_tick_status_change_running() {
        let last = statuses(&[(1, Some("Busy"))]);
        assert!(!status_idle(1, &last, last.iter()), "a watch waits for the next change");
    }

    #[test]
    fn tick_status_change_still_acts_when_due() {
        let last = statuses(&[(1, Some("Busy")), (2, None)]);
        let moved = statuses(&[(1, Some("Idle")), (2, None)]);
        assert!(!statuses_unchanged(&last, moved.iter()), "a status that moved");
        let cleared = statuses(&[(1, None), (2, None)]);
        assert!(!statuses_unchanged(&last, cleared.iter()), "a status that cleared");
        let added = statuses(&[(1, Some("Busy")), (2, None), (3, None)]);
        assert!(!statuses_unchanged(&last, added.iter()), "a new pane is entered once, even with no status");
        let gone = statuses(&[(1, Some("Busy"))]);
        assert!(!statuses_unchanged(&last, gone.iter()), "a closed pane leaves the list");
        let swapped = statuses(&[(1, Some("Busy")), (3, None)]);
        assert!(!statuses_unchanged(&last, swapped.iter()), "same count, other panes");
    }

    /// Two sessions each posted: a click on the first notification names the first session.
    #[test]
    fn a_click_on_an_older_notification_names_its_own_session() {
        let mut list = std::collections::VecDeque::new();
        remember_notified(&mut list, 4, 10);
        remember_notified(&mut list, 5, 11);
        assert_eq!(notified_session(&list, 4), Some(10));
        assert_eq!(notified_session(&list, 5), Some(11));
        assert_eq!(notified_session(&list, 3), None, "not one of ours");
        for n in 0..NOTIFIED_CAP as u64 {
            remember_notified(&mut list, 100 + n, 12);
        }
        assert_eq!(notified_session(&list, 4), None, "the oldest are forgotten");
    }

    /// m3: a click on an older notification that named no session (a script failure, a debug
    /// notice, a link) still brings Termurion forward.
    #[test]
    fn an_older_click_with_no_session_brings_the_window_forward() {
        let mut list = std::collections::VecDeque::new();
        remember_notified(&mut list, 4, 10);
        assert_eq!(older_click(&list, 4), OlderClick::Session(10));
        assert_eq!(older_click(&list, 3), OlderClick::Forward);
    }

    /// m6: a show whose call tells the earlier show's failure was queued itself, so its click
    /// reveals its own session.
    #[test]
    fn a_show_that_tells_the_earlier_failure_is_recorded() {
        let src = include_str!("alerts_ui.rs");
        let body = &src[src.find("    pub(super) fn post_alert(").unwrap()..];
        let body = &body[..body.find("\n    }\n").unwrap()];
        let went = body.find("notify::went_out(&r)").expect("post_alert asks whether this show went out");
        assert!(went < body.find("self.notified_pane(pane)").unwrap());
    }
}
