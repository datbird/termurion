//! Trigger actions the window runs, the Instant-trigger timer, and Session > Triggers.

use std::time::{Duration, Instant};

use super::*;
use crate::trigger_eval::{TriggerPrefs, TriggerRequest};
use crate::triggers::{self, Trigger};

/// The least gap between two notification triggers in a pane, whatever
/// `UserNotificationTriggerRateLimit` says (B5/P18: a default of 0 is no flood guard).
const NOTIFY_FLOOR: Duration = Duration::from_millis(250);
const ALERT_BAR: &str = "trigger-alert";
/// The slow-triggers offer (`NaggingController.m:689-738`): its id, the stored "Stop Asking", its
/// buttons (a leading underscore marks the shortcut key) and text.
const SLOW_BAR: &str = "kTurnOffSlowTriggersOfferUserDefaultsKey";
const SLOW_KEY: &str = "kTurnOffSlowTriggersOfferUserDefaultsKey";
const SLOW_TEXT: &str = "This session\u{2019}s triggers are pretty slow. Disable them in interactive apps?";
const SLOW_BUTTONS: [&str; 4] = ["_Yes", "Stop Asking", "View Stats", "Help"];
/// The notifications after Yes (`PTYSession.m:24059-24071`).
pub(super) const SESSION_UPDATED: &str = "Session Updated";
pub(super) const PROFILE_UPDATED: &str = "Profile Updated";
pub(super) const TRIGGERS_OFF_SESSION: &str = "Triggers disabled in interactive apps. You can change this in Edit Session > Advanced.";
pub(super) const TRIGGERS_OFF_PROFILE: &str = "Triggers disabled in interactive apps. You can change this in Settings > Profiles > Advanced.";
/// The parameter error (`Trigger.m:477-488`): its heading, the stored silence id and the text.
pub(super) const PARAMETER_HEADING: &str = "Error in Trigger Parameter";
pub(super) const PARAMETER_ID: &str = "NoSyncErrorInTriggerParameter";

/// `Trigger.ParameterEvaluationFailed`.
pub(super) fn parameter_text(title: &str, expression: &str, error: &str) -> String {
    format!("The following parameter for a \u{201c}{title}\u{201d} trigger could not be evaluated:\n\n{expression}\n\nThe error was:\n\n{error}")
}

/// `AlertTriggerRateLimit` and `UserNotificationTriggerRateLimit` (iTerm2: 1 s and 0 s), read
/// each time a trigger fires so a change applies at once.
pub(super) fn trigger_limits_from(globals: &crate::globals::Globals) -> (Duration, Duration) {
    let secs = |key: &str| crate::alerts::safe_secs(globals.number(key).unwrap_or(0.0), 0.0, 3600.0);
    (secs("AlertTriggerRateLimit"), secs("UserNotificationTriggerRateLimit"))
}

/// Whether a notification trigger may post now: its own limit, and the pane's floor.
fn notify_allowed(limits: &mut crate::triggers::RateLimit<(PaneId, usize)>, pane: PaneId, trigger: usize, now: Instant, limit: Duration) -> bool {
    // The trigger's own limit is asked first without recording, so a refusal there leaves the pane's floor unspent.
    limits.would_allow(&(pane, trigger), now, limit) && limits.allow((pane, usize::MAX), now, NOTIFY_FLOOR) && limits.allow((pane, trigger), now, limit)
}

/// A profile's triggers and switches.
/// Menu ids of Session > Triggers' per-trigger items.
pub(super) const SESSION_TRIGGER_ID: &str = "session-trigger:";

/// The title of a trigger with nothing to call it (`PTYSession.UnnamedTrigger`, `PS:4498-4500`).
pub(super) const UNNAMED_TRIGGER: &str = "(Unnamed trigger)";

/// A trigger's title in Session > Triggers (`triggerTuples`, `PS:4485-4504`): its name, else its
/// regex, else what its action is called; "(Unnamed trigger)" when there is none.
pub(super) fn trigger_menu_title(t: &Trigger) -> String {
    if !t.name.is_empty() {
        t.name.clone()
    } else if !t.regex.is_empty() {
        t.regex.clone()
    } else {
        triggers::action_info(&t.action).map_or_else(|| UNNAMED_TRIGGER.to_string(), |a| a.title.to_string())
    }
}

pub(super) fn triggers_of(p: &crate::profile::Profile) -> (Vec<Trigger>, TriggerPrefs) {
    // A terminal screen never evaluates a browser action, and a browser pane's screen evaluates
    // nothing (the browser list is read by the page engine).
    let list = if crate::browser::is_browser(&p.string("Custom Command")) {
        Vec::new()
    } else {
        p.get("Triggers").map(|v| triggers::parse_list(&v)).unwrap_or_default().into_iter().filter(|t| !triggers::is_browser_action(&t.action)).collect()
    };
    let prefs = TriggerPrefs { interactive: p.bool("Enable Triggers in Interactive Apps"), interpolated: p.bool("Triggers Use Interpolated Strings"), ..TriggerPrefs::default() };
    (list, prefs)
}

/// Runs a command for Run Command: hidden, through the platform shell, output discarded.
fn start_command(cmd: &str) -> std::io::Result<std::process::Child> {
    let mut c = crate::platform::proc::command_for_line(cmd).map_err(std::io::Error::other)?;
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    crate::platform::proc::hide_console(&mut c);
    c.spawn()
}

/// A command waiting for the login shell's PATH.
pub(super) enum PathWaiting {
    Trigger(PaneId, String),
    Semantic(String, Option<crate::localfs::LocalPath>),
}

/// How often a held command looks again (the read takes a shell start, the give-up 5 s).
const PATH_WAIT_POLL: std::time::Duration = std::time::Duration::from_millis(50);

impl App {
    /// Starts the held commands, in order, once the PATH is settled; else when to look again.
    pub(super) fn tick_path_waiting(&mut self) -> Option<Instant> {
        if self.path_waiting.is_empty() {
            return None;
        }
        if !crate::platform::proc::command_path_settled() {
            return Some(Instant::now() + PATH_WAIT_POLL);
        }
        for w in std::mem::take(&mut self.path_waiting) {
            match w {
                PathWaiting::Trigger(pane, cmd) => self.run_trigger_command(pane, cmd),
                PathWaiting::Semantic(line, dir) => self.run_semantic_command(line, dir),
            }
        }
        None
    }

    pub(super) fn trigger_request(&mut self, pane: PaneId, r: TriggerRequest) {
        // The action class only, never the matched text or what the action carries.
        let class = match &r {
            TriggerRequest::Alert { .. } => "alert",
            TriggerRequest::Notify { .. } => "notification",
            TriggerRequest::Bell => "bell",
            TriggerRequest::Bounce { .. } => "bounce",
            TriggerRequest::SendText(_) => "send",
            TriggerRequest::RunCommand(_) => "run",
            TriggerRequest::EnterWorkgroup { .. } | TriggerRequest::ExitWorkgroup { .. } => "workgroup",
            _ => "other",
        };
        crate::dlog!("trigger fired in pane {}: {}", pane, class);
        match r {
            TriggerRequest::Alert { trigger, text } => {
                let (alert_every, _) = trigger_limits_from(&self.globals);
                if self.trigger_limits.allow((pane, trigger), Instant::now(), alert_every) && self.ask(pane, ALERT_BAR, &text, &["OK", "Disable This Alert"], true) {
                    self.trigger_alerts.insert(pane, trigger);
                }
            }
            TriggerRequest::Notify { trigger, text } => {
                let (_, every) = trigger_limits_from(&self.globals);
                if notify_allowed(&mut self.trigger_limits, pane, trigger, Instant::now(), every) {
                    self.post_alert(pane, crate::alerts::AlertKind::Trigger(crate::alerts::safe_text(&text)));
                }
            }
            TriggerRequest::Bell => self.ring_bell(pane, 1),
            TriggerRequest::Bounce { until_active } => self.flash_taskbar(until_active),
            // The live session's own write: it reaches the shell during a replay too.
            TriggerRequest::SendText(text) => {
                if let Some(p) = self.panes.get_mut(&pane) {
                    p.live_input(text.as_bytes());
                }
            }
            TriggerRequest::RunCommand(cmd) => {
                if let Some(now) = self.trigger_pool.submit(cmd) {
                    self.run_trigger_command(pane, now);
                }
                let dropped = self.trigger_pool.take_dropped();
                if dropped > 0 {
                    self.tell_once(pane, "commands-dropped", "Too many Run Command triggers were waiting; the newest were not run.");
                }
            }
            TriggerRequest::SetTitle(title) => {
                if let Some(p) = self.panes.get_mut(&pane) {
                    p.own_mut().set_title(Some(title));
                }
                self.tools_changed();
                self.redraw();
                super::tab::note_changed(pane);
            }
            TriggerRequest::TabStatus { status, dot, text } => {
                let word = crate::status_tool::display_status(&status);
                let pairs = [("indicator", dot), ("status", word), ("status-color", text)].map(|(k, v)| (k.to_string(), v));
                if let Some(p) = self.panes.get_mut(&pane) {
                    p.own_mut().apply_tab_status(&pairs);
                }
                self.redraw();
            }
            TriggerRequest::BufferInput(on) => {
                if let Some(p) = self.panes.get_mut(&pane) {
                    if on {
                        p.buffer.on = true;
                    } else {
                        let held = p.buffer.release();
                        p.live_input(&held);
                    }
                }
                self.redraw();
            }
            TriggerRequest::ProfileSetting { key, on } => {
                self.set_session_values(pane, &[(key, Some(toml::Value::Boolean(on)))]);
            }
            TriggerRequest::Coprocess { cmd, silent } => self.start_coprocess(pane, &cmd, silent, crate::coprocess::Entry::Trigger),
            TriggerRequest::Captured { needs_shell_integration } => self.capture_fired(pane, needs_shell_integration),
            // `triggerSideEffectOpenPasswordManagerToAccountName:`: opened on the next pass,
            // over the window of the session it matched in.
            TriggerRequest::OpenPasswordManager(value) => self.open_password_manager(crate::pwm_prompt::trigger_param(&value), Some(pane)),
            TriggerRequest::CapturedCleared => {
                self.tools_changed();
                self.redraw();
            }
            // `PS:25443-25452`: the session's scope with the trigger's values, no timeout.
            TriggerRequest::Invoke { invocation, captures, ranges, input, line } => {
                let frame = crate::script_eval::trigger_frame(&captures, &ranges, &input, line);
                let scope = super::script_ui::ScopeSpec::Session { pane, frame };
                self.invoke(&invocation, scope, crate::script_eval::Timeout::Never, true, super::script_ui::Origin::Report(super::script_ui::TRIGGER.into()));
            }
            // Held until the pass is over; Enter asks the person before any command runs.
            TriggerRequest::EnterWorkgroup { param } => self.queue_workgroup_trigger(pane, super::workgroup_app::TriggerWork::Enter(param)),
            TriggerRequest::ExitWorkgroup { leader_only } => self.queue_workgroup_trigger(pane, super::workgroup_app::TriggerWork::Exit(leader_only)),
            TriggerRequest::ParameterError { trigger, text } => {
                // Said once for each trigger; a temporarily silenceable warning, as iTerm2's.
                if self.trigger_told.insert((pane, format!("parameter-{trigger}"))) {
                    let (title, expression) = self.panes.get(&pane).and_then(|p| p.screen().trigger_title_and_parameter(trigger)).unwrap_or(("", String::new()));
                    let text = parameter_text(title, &expression, &text);
                    self.ask_scripts(super::scripts_alerts::ask(PARAMETER_HEADING, &text, &[crate::api_auth::OK], Some(PARAMETER_ID), crate::warnings::Kind::Temporary, super::scripts_alerts::Then::Nothing));
                }
            }
            TriggerRequest::SlowOffer { stats } => {
                if self.globals.optional_bool(SLOW_KEY) != Some(false) {
                    self.slow_stats.insert(pane, stats);
                    self.ask(pane, SLOW_BAR, SLOW_TEXT, &SLOW_BUTTONS, true);
                }
            }
            TriggerRequest::TooSlow => self.tell_once(pane, "too-slow", "Triggers are taking too long and were skipped for some output."),
            TriggerRequest::PatternTooSlow { trigger } => self.tell_once(pane, &format!("pattern-slow-{trigger}"), &format!("The pattern of trigger {} took too long to match, so the trigger was turned off for this session.", trigger + 1)),
            TriggerRequest::Unavailable { title, milestone, .. } => {
                let text = if milestone == 0 { format!("The trigger action \u{201c}{title}\u{201d} is not available in Termurion yet.") } else { format!("The trigger action \u{201c}{title}\u{201d} comes in milestone {milestone}.") };
                self.tell_once(pane, &title, &text);
            }
        }
    }

    /// The slow-triggers offer's answer (`offerToDisableTriggersInInteractiveAppsWithStats:`): Yes
    /// turns the profile's (or a private copy's) interactive triggers off and says so; Stop Asking
    /// is remembered; View Stats opens the numbers and asks again; Help opens the triggers page.
    fn slow_offer_answered(&mut self, pane: PaneId, button: Option<&str>) {
        match button {
            Some("_Yes") | Some("Yes") => {
                let divorced = self.panes.get(&pane).is_some_and(|p| self.store.shared_guid(&p.profile) != p.profile);
                let key = "Enable Triggers in Interactive Apps";
                if divorced {
                    self.set_session_values(pane, &[(key.to_string(), Some(toml::Value::Boolean(false)))]);
                } else if let Some(guid) = self.panes.get(&pane).map(|p| p.profile.clone()) {
                    if let Some(p) = self.store.get_mut(&guid) {
                        p.set(key, toml::Value::Boolean(false));
                    }
                    self.store.merge_sessions();
                    self.refresh_panes();
                    self.save_due = Some(Instant::now());
                }
                let (title, body) = if divorced { (SESSION_UPDATED, TRIGGERS_OFF_SESSION) } else { (PROFILE_UPDATED, TRIGGERS_OFF_PROFILE) };
                let _ = self.show_notification(title, body, self.globals.bool("SilentUserNotifications"));
                self.slow_stats.remove(&pane);
            }
            Some("Stop Asking") => {
                self.globals.set(SLOW_KEY, toml::Value::Boolean(false));
                self.save_globals();
                self.slow_stats.remove(&pane);
            }
            Some("View Stats") => {
                if let Some(stats) = self.slow_stats.get(&pane).cloned() {
                    self.show_trigger_stats(&stats);
                    self.ask(pane, SLOW_BAR, SLOW_TEXT, &SLOW_BUTTONS, true);
                }
            }
            Some("Help") => {
                if let Err(e) = super::semantic_ui::shell_open(crate::links::HELP_TRIGGERS, false) {
                    self.banners.set("action", e);
                }
                self.slow_stats.remove(&pane);
            }
            _ => {
                self.slow_stats.remove(&pane);
            }
        }
    }

    /// `showStats:`: the numbers in a text file in one text file in the temporary folder (each click overwrites it), opened in the default editor.
    fn show_trigger_stats(&mut self, stats: &str) {
        let path = std::env::temp_dir().join("trigger-stats.txt");
        let result = crate::localfs::LocalPath::judge(&path).ok_or_else(|| "the temporary folder is not a local folder".to_string()).and_then(|lp| {
            crate::localfs::write(&lp, stats).map_err(|e| e.to_string())?;
            crate::localfs::open_with_shell(&lp, None, false).map_err(|e| e.to_string())
        });
        if let Err(e) = result {
            self.banners.set("action", format!("Could not show the statistics: {e}"));
        }
    }

    /// A message shown once per pane and action.
    pub(super) fn tell_once(&mut self, pane: PaneId, key: &str, text: &str) {
        if self.trigger_told.insert((pane, key.to_string())) {
            self.ask(pane, &format!("trigger-told-{key}"), text, &["OK"], false);
        }
    }

    fn run_trigger_command(&mut self, pane: PaneId, cmd: String) {
        // Its pool slot stays taken while it waits.
        if !crate::platform::proc::command_path_settled() {
            return self.path_waiting.push(PathWaiting::Trigger(pane, cmd));
        }
        match start_command(&cmd) {
            Ok(child) => self.trigger_children.push((pane, cmd, child)),
            Err(e) => {
                self.ask(pane, "trigger-command", &format!("Run Command Trigger Failed: {cmd}: {e}"), &["OK"], false);
                if let Some(next) = self.trigger_pool.finished() {
                    self.run_trigger_command(pane, next);
                }
            }
        }
    }

    /// Bounce Dock Icon: the taskbar button flashes until Termurion is in front, or once.
    pub(super) fn flash_taskbar(&mut self, until_active: bool) {
        use crate::platform::window::Flash;
        if until_active { self.flash_taskbar_raw(Flash::UntilFront) } else { self.flash_taskbar_raw(Flash::OnceAll) }
    }

    /// The one `FlashWindowEx` call (B6): every taskbar flash (this trigger, RequestAttention)
    /// goes through the per-window floor; only a stop is never held back.
    pub(super) fn flash_taskbar_raw(&mut self, how: crate::platform::window::Flash) {
        let Some(hwnd) = self.hwnd() else { return };
        if how != crate::platform::window::Flash::Stop && !self.bell_limiter.taskbar(hwnd, std::time::Instant::now()) {
            return;
        }
        crate::platform::window::flash(hwnd, how);
    }

    /// The bar answers for Show Alert: Disable This Alert turns that trigger off in this
    /// session only (iTerm2 does not save it), and the slow-triggers offer. False for other bars.
    pub(super) fn trigger_bar(&mut self, pane: PaneId, id: &str, button: Option<&str>) -> bool {
        if id == SLOW_BAR {
            self.slow_offer_answered(pane, button);
            return true;
        }
        if id != ALERT_BAR {
            return false;
        }
        if let (Some("Disable This Alert"), Some(i)) = (button, self.trigger_alerts.remove(&pane))
            && let Some(p) = self.panes.get_mut(&pane) {
                p.own_mut().disable_trigger_here(i);
            }
        true
    }

    /// Timer work: variables for interpolated strings, Instant triggers, and finished Run
    /// Command processes. When to come back.
    pub(super) fn tick_triggers(&mut self) -> Option<Instant> {
        self.handlers_finished();
        let now = Instant::now();
        let mut wake = None;
        let names: Vec<(PaneId, String, String)> = self
            .panes
            .iter()
            .map(|(id, p)| {
                let profile = self.store.get(&p.profile).map(|pr| pr.string("Name")).unwrap_or_default();
                let title = p.own().title().map(str::to_string).unwrap_or_else(|| profile.clone());
                (*id, title, profile)
            })
            .collect();
        for (id, title, profile) in names {
            let Some(p) = self.panes.get_mut(&id) else { continue };
            let browser = p.browser_io().is_some();
            let mut s = p.own_mut();
            s.app_vars.insert("session.name".into(), title);
            s.app_vars.insert("session.profileName".into(), profile);
            let bells = s.bell_count.to_string();
            s.app_vars.insert("session.bellCount".into(), bells);
            // 13w seam S11: a browser pane has no terminal text, so its profile's triggers never
            // run and never keep the loop awake.
            if browser {
                continue;
            }
            if s.triggers.list.iter().any(|c| c.trigger.instant && c.trigger.enabled) {
                s.check_instant_triggers(now);
                wake = Some(now + Duration::from_millis(500));
            }
            // Idempotent mode rides the same timer (`performPeriodicTriggerCheck`).
            if s.idempotent_wake() {
                s.check_idempotent_triggers(now);
                wake = Some(wake.unwrap_or(now + Duration::from_millis(500)));
            }
            if s.has_timed_events() {
                s.check_event_timers(now);
                wake = Some(wake.map_or(now + Duration::from_secs(1), |w: Instant| w.min(now + Duration::from_secs(1))));
            }
        }
        self.take_requests();
        let mut done = Vec::new();
        self.trigger_children.retain_mut(|(pane, cmd, child)| match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    done.push((*pane, Some(format!("Run Command Trigger Failed: {cmd} ended with {status}."))));
                } else {
                    done.push((*pane, None));
                }
                false
            }
            Ok(None) => true,
            Err(e) => {
                done.push((*pane, Some(format!("Run Command Trigger Failed: {cmd}: {e}"))));
                false
            }
        });
        for (pane, failure) in done {
            if let Some(text) = failure {
                self.ask(pane, "trigger-command", &text, &["OK"], false);
            }
            if let Some(next) = self.trigger_pool.finished() {
                self.run_trigger_command(pane, next);
            }
        }
        if !self.trigger_children.is_empty() {
            wake = Some(wake.map_or(now + Duration::from_millis(250), |w: Instant| w.min(now + Duration::from_millis(250))));
        }
        wake
    }

    /// Session > Triggers, below its fixed items: a line and one check item per trigger of the
    /// focused session's profile (`menuNeedsUpdate:`, `AD:4277-4298`), checked while enabled.
    pub(super) fn refresh_triggers_menu(&mut self) {
        let items: Vec<(usize, String, bool)> = self
            .focused_id()
            .and_then(|pane| self.profile_of(pane))
            .and_then(|p| p.get("Triggers"))
            .map(|v| triggers::parse_indexed(&v).into_iter().map(|(i, t)| (i, trigger_menu_title(&t), t.enabled)).collect())
            .unwrap_or_default();
        for bar in self.menu_bars_mut() {
            if bar.trigger_items == items {
                continue;
            }
            let Some((sub, fixed)) = &bar.triggers else { continue };
            while sub.remove_at(*fixed).is_some() {}
            if !items.is_empty() {
                let _ = sub.append(&muda::PredefinedMenuItem::separator());
            }
            for (i, title, on) in &items {
                let _ = sub.append(&muda::CheckMenuItem::with_id(format!("{SESSION_TRIGGER_ID}{i}"), title.replace('&', "&&"), true, *on, None));
            }
            bar.trigger_items = items.clone();
        }
    }

    /// A pick from the per-trigger items: that trigger's `disabled` flips in the session's profile
    /// (`toggleTriggerEnabled:`). False for other ids.
    pub(super) fn trigger_item_picked(&mut self, id: &str) -> bool {
        let Some(index) = id.strip_prefix(SESSION_TRIGGER_ID).and_then(|i| i.parse::<usize>().ok()) else { return false };
        if let Some(pane) = self.focused_id() {
            self.toggle_session_trigger(pane, index);
        }
        // The pick toggled its own check: the items are rebuilt from the profile.
        for bar in self.menu_bars_mut() {
            bar.trigger_items.clear();
        }
        self.refresh_triggers_menu();
        true
    }

    /// Session > Triggers commands. False for other selectors.
    pub(super) fn run_trigger_command_menu(&mut self, selector: &str, event_loop: &ActiveEventLoop) -> bool {
        let Some(id) = self.focused_id() else { return false };
        match selector {
            "addTrigger:" => {
                let text = self.panes.get(&id).and_then(|p| p.screen().selection_text()).unwrap_or_default();
                let Some(guid) = self.panes.get(&id).map(|p| self.store.shared_guid(&p.profile)) else { return true };
                let browser = self.panes.get(&id).is_some_and(|p| p.browser_io().is_some());
                if let Some(profile) = self.store.get_mut(&guid) {
                    let stored = profile.get("Triggers");
                    let mut list = stored.as_ref().map(triggers::parse_list).unwrap_or_default();
                    let line = text.lines().next().unwrap_or("").to_string();
                    if browser {
                        // iTerm2's add-trigger panel in a browser starts at URL Regex (`TC:229-230`).
                        list.push(Trigger { match_type: triggers::URL_REGEX, ..crate::settings_triggers::browser_default() });
                    } else {
                        list.push(Trigger { regex: triggers::escape_regex(&line), action: "BounceTrigger".into(), parameter: "0".into(), instant: false, enabled: true, name: line, job: String::new(), match_type: 0, extra: toml::Table::new() });
                    }
                    profile.set("Triggers", triggers::merge_list(stored.as_ref(), &list));
                    crate::settings_triggers::focus_last();
                }
                self.save_due = Some(Instant::now() + SAVE_DELAY);
                self.refresh_panes();
                self.open_settings(event_loop, Mode::Settings);
            }
            "editTriggers:" => {
                crate::settings_triggers::focus_first();
                self.open_settings(event_loop, Mode::Settings);
            }
            "toggleEnableTriggersInInteractiveApps:" => {
                let on = !self.panes.get(&id).is_some_and(|p| p.own().triggers.prefs.interactive);
                self.set_session_values(id, &[("Enable Triggers in Interactive Apps".into(), Some(toml::Value::Boolean(on)))]);
            }
            "toggleNotifyOnStatusChange:" => self.status_armed = !self.status_armed,
            "enableAllTriggers:" | "disableAllTriggers:" => {
                let on = selector == "enableAllTriggers:";
                // In place: entries Termurion cannot read, and every other key, stay as stored.
                // Enable All leaves Inject Javascript, Reload, Reader Mode and the workgroup actions off: each
                // is turned on only by its own confirm in the Triggers editor (R13x5-12).
                let stored = self.profile_of(id).and_then(|p| p.get("Triggers"));
                let left_off = if on { stored.as_ref().map_or(0, triggers::left_off_by_enable_all) } else { 0 };
                if let Some(list) = stored.and_then(|v| triggers::set_all_disabled(&v, !on)) {
                    self.set_session_values(id, &[("Triggers".into(), Some(list))]);
                }
                if left_off > 0 {
                    self.ask(id, "enable-all-left-off", &format!("{left_off} trigger(s) that run script, reload a page, enter reader mode or change a workgroup were left off. Turn each on in Settings > Triggers, where you can read what it does."), &["OK"], false);
                }
            }
            _ => return false,
        }
        self.sync_checks();
        true
    }
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;

    /// `triggerTuples` (`PS:4485-4504`): the name, else the regex, else the action's title, else
    /// "(Unnamed trigger)" for an action nobody knows.
    #[test]
    fn session_trigger_titles_follow_iterm2() {
        let t = |name: &str, regex: &str, action: &str| Trigger { regex: regex.into(), action: action.into(), parameter: String::new(), instant: false, enabled: true, name: name.into(), job: String::new(), match_type: 0, extra: toml::Table::new() };
        assert_eq!(trigger_menu_title(&t("Build", "error", "BounceTrigger")), "Build");
        assert_eq!(trigger_menu_title(&t("", "error", "BounceTrigger")), "error");
        let known = triggers::action_info("BounceTrigger").unwrap().title;
        assert_eq!(trigger_menu_title(&t("", "", "BounceTrigger")), known);
        assert_eq!(trigger_menu_title(&t("", "", "NoSuchTrigger")), "(Unnamed trigger)");
        assert_eq!(UNNAMED_TRIGGER, "(Unnamed trigger)");
    }

    #[test]
    fn browser_actions_skip_terminals() {
        let t = |a: &str| triggers::Trigger { regex: "x".into(), action: a.into(), parameter: String::new(), instant: false, enabled: true, name: String::new(), job: String::new(), match_type: 0, extra: toml::Table::new() };
        let mut p = crate::profile::Profile::new("t");
        p.set("Triggers", triggers::to_value(&[t("HighlightTrigger"), t("iTerm2SharedARC.HighlightBrowserTrigger"), t("ReloadBrowserTrigger")]));
        let (list, _) = triggers_of(&p);
        assert_eq!(list.iter().map(|t| t.action.as_str()).collect::<Vec<_>>(), ["HighlightTrigger"]);
        p.set("Custom Command", toml::Value::String("Browser".into()));
        assert!(triggers_of(&p).0.is_empty());
    }

    /// T7 m3: a trigger refused by its own limit does not spend the pane's floor.
    #[test]
    fn a_refused_trigger_does_not_spend_the_pane_floor() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut l = crate::triggers::RateLimit::default();
        assert!(notify_allowed(&mut l, 1, 0, t0, Duration::from_secs(1)));
        assert!(!notify_allowed(&mut l, 1, 0, t0 + ms(300), Duration::from_secs(1)), "its own limit refuses");
        assert!(notify_allowed(&mut l, 1, 1, t0 + ms(400), Duration::from_secs(1)), "another trigger: the floor was last spent at t0, 400 ms ago");
    }

    #[test]
    fn trigger_limits_follow_iterm2() {
        let _td = TempDir::new("trigger-limits");
        let dir = _td.to_path_buf();
        let mut g = crate::globals::Globals::empty(&dir.join("settings.toml"));
        assert_eq!(trigger_limits_from(&g), (Duration::from_secs(1), Duration::ZERO));
        g.set("AlertTriggerRateLimit", toml::Value::Float(f64::NAN));
        g.set("UserNotificationTriggerRateLimit", toml::Value::Float(-4.0));
        let (a, n) = trigger_limits_from(&g);
        assert!(a <= Duration::from_secs(3600) && n == Duration::ZERO);
        let t0 = Instant::now();
        let mut l = crate::triggers::RateLimit::default();
        // Limit 0: the pane's floor still holds (P18), a quarter second later both post.
        assert!(notify_allowed(&mut l, 1, 0, t0, Duration::ZERO));
        assert!(!notify_allowed(&mut l, 1, 0, t0, Duration::ZERO), "two at once make one toast");
        assert!(notify_allowed(&mut l, 1, 0, t0 + Duration::from_millis(300), Duration::ZERO));
        // A 1 s limit on top: 300 ms later is still one.
        let mut l = crate::triggers::RateLimit::default();
        assert!(notify_allowed(&mut l, 1, 0, t0, Duration::from_secs(1)));
        assert!(!notify_allowed(&mut l, 1, 0, t0 + Duration::from_millis(300), Duration::from_secs(1)));
        assert!(notify_allowed(&mut l, 1, 0, t0 + Duration::from_millis(1100), Duration::from_secs(1)));
        // Another pane is its own.
        assert!(notify_allowed(&mut l, 2, 0, t0 + Duration::from_millis(1100), Duration::from_secs(1)));
        // An Alert keeps its per-trigger limit (the same table, its own key).
        let mut l = crate::triggers::RateLimit::default();
        assert!(l.allow((1, 5), t0, a) && !l.allow((1, 5), t0 + Duration::from_millis(500), a));
    }

    #[test]
    fn run_command_args_are_the_one_cmd_builder() {
        // Run Command reaches cmd.exe through platform::proc::command_for_line, which uses this builder.
        assert_eq!(crate::semantic::cmd_args(r#"run "foo&calc""#), r#"/d /v:off /s /c "run "foo&calc"""#);
    }
}
