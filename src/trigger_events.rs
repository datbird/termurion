//! Event triggers (iTerm2's match types 100 to 115): which events exist, their filters, and
//! the strings they capture.

use std::time::{Instant, SystemTime};

use crate::screen::Screen;
use crate::trigger_eval::{Firing, MAX_HELD_FIRES};
use crate::triggers;

/// iTerm2's events, in match-type order from 100.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventKind {
    PromptDetected,
    CommandFinished,
    DirectoryChanged,
    HostChanged,
    UserChanged,
    Idle,
    ActivityAfterIdle,
    SessionEnded,
    BellReceived,
    LongRunningCommand,
    CustomEscapeSequence,
    NotificationPosted,
    ProgressBarChanged,
    JobStarted,
    JobEnded,
    VariableChanged,
}

impl EventKind {
    pub const ALL: [EventKind; 16] = [
        EventKind::PromptDetected, EventKind::CommandFinished, EventKind::DirectoryChanged, EventKind::HostChanged,
        EventKind::UserChanged, EventKind::Idle, EventKind::ActivityAfterIdle, EventKind::SessionEnded,
        EventKind::BellReceived, EventKind::LongRunningCommand, EventKind::CustomEscapeSequence, EventKind::NotificationPosted,
        EventKind::ProgressBarChanged, EventKind::JobStarted, EventKind::JobEnded, EventKind::VariableChanged,
    ];

    pub fn match_type(self) -> i64 {
        100 + Self::ALL.iter().position(|k| *k == self).unwrap_or(0) as i64
    }

    pub fn from_match_type(n: i64) -> Option<EventKind> {
        usize::try_from(n - 100).ok().and_then(|i| Self::ALL.get(i).copied())
    }

    pub fn name(self) -> &'static str {
        match self {
            EventKind::PromptDetected => "Prompt Detected",
            EventKind::CommandFinished => "Command Finished",
            EventKind::DirectoryChanged => "Directory Changed",
            EventKind::HostChanged => "Host Changed",
            EventKind::UserChanged => "User Changed",
            EventKind::Idle => "Idle (Silence)",
            EventKind::ActivityAfterIdle => "Activity After Idle",
            EventKind::SessionEnded => "Session Ended",
            EventKind::BellReceived => "Bell Received",
            EventKind::LongRunningCommand => "Long-Running Command",
            EventKind::CustomEscapeSequence => "Custom Escape Sequence",
            EventKind::NotificationPosted => "Notification Posted",
            EventKind::ProgressBarChanged => "Progress Bar Changed",
            EventKind::JobStarted => "Job Started",
            EventKind::JobEnded => "Job Ended",
            EventKind::VariableChanged => "Variable Changed",
        }
    }

    /// The milestone that brings it, when it is not here yet (every event is here).
    pub fn later(self) -> Option<u8> {
        None
    }
}

/// Command Finished's exit code filter: `*` or empty any, `0`, `!0`, or a number; anything
/// else matches.
pub fn exit_code_matches(filter: Option<&str>, code: i32) -> bool {
    match filter.map(str::trim) {
        None | Some("*") | Some("") => true,
        Some("!0") => code != 0,
        Some(f) => f.parse::<i32>().map_or(true, |n| n == code),
    }
}

/// A filter pattern: no pattern matches; a bad pattern matches as a substring (or exactly).
pub fn regex_param_matches(pattern: Option<&str>, value: &str, exact_fallback: bool) -> bool {
    let Some(p) = pattern.filter(|p| !p.is_empty()) else { return true };
    match regex::Regex::new(p) {
        Ok(re) => re.is_match(value),
        Err(_) if exact_fallback => value == p,
        Err(_) => value.contains(p),
    }
}

/// Job Started and Job Ended: the names that entered and left the job's ancestors
/// (iTerm2 diffs the sets, case-insensitively). Each keeps its first spelling.
pub fn job_events(before: &[String], after: &[String]) -> (Vec<String>, Vec<String>) {
    let set = |v: &[String]| v.iter().map(|s| s.to_lowercase()).collect::<std::collections::HashSet<String>>();
    let (b, a) = (set(before), set(after));
    let only = |from: &[String], other: &std::collections::HashSet<String>| {
        let mut seen = std::collections::HashSet::new();
        from.iter().filter(|n| !other.contains(&n.to_lowercase()) && seen.insert(n.to_lowercase())).cloned().collect::<Vec<String>>()
    };
    (only(after, &b), only(before, &a))
}

/// A trigger's Job field: empty passes; else the job must be among the ancestors.
pub fn job_gate(job: &str, ancestors: &[String]) -> bool {
    job.trim().is_empty() || ancestors.iter().any(|a| crate::proctree::same_job(a, job))
}

/// What an event is about, for its filters.
#[derive(Clone, Debug, Default)]
pub struct EventFacts {
    pub exit_code: Option<i32>,
    /// The folder, host, user, command, message, or variable value.
    pub value: String,
    /// The variable's name or the sequence id.
    pub name: String,
    pub appeared: bool,
}

fn param<'a>(params: Option<&'a toml::Table>, key: &str) -> Option<&'a str> {
    params?.get(key)?.as_str()
}

/// A number parameter (`timeout`, `threshold`).
pub fn param_secs(params: Option<&toml::Table>, key: &str, default: f64) -> f64 {
    params.and_then(|p| p.get(key)).and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64))).unwrap_or(default)
}

/// How deep events an action causes may go.
const MAX_EVENT_DEPTH: u8 = 3;

/// The longest wait an event trigger takes: a year.
const LONGEST_WAIT: f64 = 365.0 * 86400.0;

fn user_name(n: &str) -> String {
    format!("user.{}", n.strip_prefix("user.").unwrap_or(n))
}

/// A watched variable's name: a tab variable is written as `tab.user.x`, anything else is a
/// session user variable with or without its `user.` prefix.
fn variable_key(n: &str) -> String {
    if n.starts_with("tab.") {
        n.to_string()
    } else {
        user_name(n)
    }
}

/// Whether a trigger's filters pass for an event.
pub fn passes(kind: EventKind, params: Option<&toml::Table>, f: &EventFacts) -> bool {
    match kind {
        EventKind::CommandFinished => exit_code_matches(param(params, "exitCodeFilter"), f.exit_code.unwrap_or(0)),
        EventKind::DirectoryChanged => regex_param_matches(param(params, "directoryRegex"), &f.value, false),
        EventKind::HostChanged => regex_param_matches(param(params, "hostRegex"), &f.value, false),
        EventKind::UserChanged => regex_param_matches(param(params, "userRegex"), &f.value, false),
        EventKind::LongRunningCommand => regex_param_matches(param(params, "commandRegex"), &f.value, false),
        EventKind::CustomEscapeSequence => regex_param_matches(param(params, "sequenceId"), &f.name, true),
        EventKind::NotificationPosted => regex_param_matches(param(params, "messageRegex"), &f.value, false),
        EventKind::ProgressBarChanged => match param(params, "progressBarFilter") {
            Some("appeared") => f.appeared,
            Some("disappeared") => !f.appeared,
            _ => true,
        },
        EventKind::JobStarted | EventKind::JobEnded => param(params, "jobName").is_some_and(|j| !j.trim().is_empty() && crate::proctree::same_job(j, &f.name)),
        EventKind::VariableChanged => {
            param(params, "variableName").is_some_and(|n| !n.is_empty() && variable_key(n) == variable_key(&f.name))
                && regex_param_matches(param(params, "variableValueRegex"), &f.value, false)
        }
        _ => true,
    }
}

/// Timer state an event trigger keeps (idle spells, the command it fired for).
#[derive(Clone, Debug, Default)]
pub struct EventState {
    /// The quiet spell for Idle and Activity After Idle has begun.
    pub quiet: bool,
    /// Long-Running Command fired for this command's mark.
    pub long_fired: Option<u32>,
}

impl Screen {
    /// A session being set up cannot act on triggers yet (a split pane joins its tab, which
    /// changes a variable, before the pane is ready): fires wait until `resume_firing`.
    /// A session restarted in place holds again (it was stopped when it ended).
    pub fn hold_firing(&mut self) {
        self.triggers.firing = Firing::Held;
    }

    /// Delivers what was held, in order. After `stop_firing` it makes the session live again.
    pub fn resume_firing(&mut self) {
        let held = std::mem::take(&mut self.triggers.held);
        if self.triggers.firing == Firing::Live {
            return;
        }
        self.triggers.firing = Firing::Live;
        // Held by place in the list (`set_triggers` dropped the ones whose trigger changed), so
        // two identical triggers both fire.
        for (i, captures) in held {
            self.fire_trigger_with(i, &captures);
        }
    }

    /// The session ended: held fires, timers and variable events stop (Session Ended triggers
    /// have run first).
    pub fn stop_firing(&mut self) {
        self.triggers.firing = Firing::Stopped;
        self.triggers.held.clear();
    }

    /// Runs the triggers for an event. `captures` are `\0`, `\1`, and on.
    pub(crate) fn fire_event(&mut self, kind: EventKind, facts: &EventFacts, captures: &[String]) {
        // Output an action injects runs no triggers, and an event an action causes (a
        // variable it sets) goes only a few levels deep: a trigger cannot feed itself forever.
        if self.triggers.busy || self.triggers.event_depth >= MAX_EVENT_DEPTH || self.triggers.firing == Firing::Stopped {
            return;
        }
        self.triggers.event_depth += 1;
        self.fire_event_inner(kind, facts, captures);
        self.triggers.event_depth -= 1;
    }

    fn fire_event_inner(&mut self, kind: EventKind, facts: &EventFacts, captures: &[String]) {
        let wanted: Vec<usize> = self
            .triggers
            .list
            .iter()
            .enumerate()
            .filter(|(_, c)| c.trigger.match_type == kind.match_type() && c.trigger.enabled && !c.off_here && job_gate(&c.trigger.job, &self.shell().job_ancestors))
            .filter(|(_, c)| passes(kind, c.trigger.extra.get("eventParams").and_then(|v| v.as_table()), facts))
            .map(|(i, _)| i)
            .collect();
        for i in wanted {
            if self.fire_trigger_with(i, captures) {
                break;
            }
        }
    }

    /// Output arrived: Activity After Idle fires for triggers whose quiet spell had begun,
    /// and every quiet spell ends.
    pub(crate) fn events_on_output(&mut self) {
        self.last_output = Some(Instant::now());
        if self.triggers.firing == Firing::Stopped {
            return;
        }
        let back: Vec<usize> = self
            .triggers
            .list
            .iter()
            .enumerate()
            .filter(|(_, c)| c.events.quiet && c.trigger.match_type == EventKind::ActivityAfterIdle.match_type() && c.trigger.enabled && !c.off_here)
            .map(|(i, _)| i)
            .collect();
        for c in self.triggers.list.iter_mut() {
            c.events.quiet = false;
        }
        for i in back {
            self.fire_trigger_with(i, &[]);
        }
    }

    /// Idle (Silence) after each trigger's timeout without output, and Long-Running Command.
    pub fn check_event_timers(&mut self, now: Instant) {
        if self.triggers.firing == Firing::Stopped {
            return;
        }
        let idle = [EventKind::Idle.match_type(), EventKind::ActivityAfterIdle.match_type()];
        let running = self.marks.last_command.and_then(|id| self.marks.records.get(&id).filter(|m| m.end.is_none()).map(|m| (id, m.command.clone(), m.start)));
        for i in 0..self.triggers.list.len() {
            let c = &self.triggers.list[i];
            if !c.trigger.enabled || c.off_here {
                continue;
            }
            let params = c.trigger.extra.get("eventParams").and_then(|v| v.as_table()).cloned();
            let t = c.trigger.match_type;
            if idle.contains(&t) && !c.events.quiet {
                let wait = crate::alerts::safe_secs(param_secs(params.as_ref(), "timeout", 30.0), 0.0, LONGEST_WAIT);
                let timeout = wait.as_secs_f64();
                if self.last_output.is_some_and(|l| now.saturating_duration_since(l) >= wait) {
                    self.triggers.list[i].events.quiet = true;
                    if t == EventKind::Idle.match_type() {
                        self.fire_trigger_with(i, &[format!("{}", timeout as i64)]);
                    }
                }
            }
            if t == EventKind::LongRunningCommand.match_type() {
                let Some((id, command, Some(start))) = running.clone() else { continue };
                let threshold = crate::alerts::safe_secs(param_secs(params.as_ref(), "threshold", 60.0), 0.0, LONGEST_WAIT).as_secs_f64();
                let elapsed = SystemTime::now().duration_since(start).unwrap_or_default().as_secs_f64();
                let facts = EventFacts { value: command.clone(), ..Default::default() };
                if elapsed >= threshold && self.triggers.list[i].events.long_fired != Some(id) && passes(EventKind::LongRunningCommand, params.as_ref(), &facts) {
                    self.triggers.list[i].events.long_fired = Some(id);
                    self.fire_trigger_with(i, &[command, format!("{}", elapsed as i64)]);
                }
            }
        }
    }

    /// Whether a Variable Changed trigger watches a `tab.` variable (or every variable): the
    /// app then compares a tab's variables when one of them is written, and not otherwise.
    pub fn watches_tab_vars(&self) -> bool {
        self.triggers.tab_watch
    }

    /// Whether any trigger waits on time (the window's timer checks back).
    pub fn has_timed_events(&self) -> bool {
        let timed = [EventKind::Idle.match_type(), EventKind::ActivityAfterIdle.match_type(), EventKind::LongRunningCommand.match_type()];
        self.triggers.firing != Firing::Stopped && self.triggers.list.iter().any(|c| c.trigger.enabled && timed.contains(&c.trigger.match_type))
    }

    /// The window saw the foreground job change.
    /// The one setter of `session.jobName` and its kin: what a remote host or tmux called a
    /// job is stored as the person reads it (`inert_files::clean_name`), so no reader of
    /// `shell.job` sees a control or bidirectional character.
    pub fn set_job(&mut self, job: Option<crate::proctree::Job>, ancestors: Vec<String>) {
        let (job, ancestors) = cleaned_job(job, ancestors);
        let (started, ended) = job_events(&self.shell().job_ancestors, &ancestors);
        self.set_shell_var(|s| &mut s.job, job);
        self.set_shell_var(|s| &mut s.job_ancestors, ancestors);
        for (kind, names) in [(EventKind::JobStarted, started), (EventKind::JobEnded, ended)] {
            for n in names {
                let facts = EventFacts { name: n.clone(), ..Default::default() };
                self.fire_event(kind, &facts, &[n]);
            }
        }
    }

    /// Whether `set_job` would change anything: the stored job is the cleaned one, so a raw job
    /// with a hidden character is compared after the same cleaning (13p minor; it was re-stored
    /// every pass).
    pub fn job_differs(&self, job: &Option<crate::proctree::Job>, ancestors: &[String]) -> bool {
        let (job, ancestors) = cleaned_job(job.clone(), ancestors.to_vec());
        self.shell().job != job || self.shell().job_ancestors != ancestors
    }

    /// A tab variable's write, named by its session-scope path as iTerm2 names it (`tab.title`,
    /// `tab.user.x`): Variable Changed for every trigger watching that path. The caller checked
    /// that the value changed. Only a write calls this, so output pays nothing for it (the 3.7.8
    /// note, iTerm2 1e66fea95).
    pub fn tab_variable_changed(&mut self, full: &str, value: String) {
        let full = full.to_string();
        let facts = EventFacts { value: value.clone(), name: full.clone(), ..Default::default() };
        self.fire_event(EventKind::VariableChanged, &facts, &[value, full]);
    }

    /// A user variable set (SetUserVar, a trigger): Variable Changed when its value changed.
    pub(crate) fn set_user_var(&mut self, name: &str, value: String) {
        let changed = self.shell().vars.get(name) != Some(&value);
        // An unchanged value moves nothing: the flag is not set for it.
        if changed {
            self.shell_mut().vars.insert(name.to_string(), value.clone());
            let full = format!("user.{name}");
            let facts = EventFacts { value: value.clone(), name: full.clone(), ..Default::default() };
            self.fire_event(EventKind::VariableChanged, &facts, &[value, full]);
        }
    }
}

fn cleaned_job(job: Option<crate::proctree::Job>, ancestors: Vec<String>) -> (Option<crate::proctree::Job>, Vec<String>) {
    use crate::inert_files::clean_name;
    let job = job.map(|j| crate::proctree::Job { name: clean_name(&j.name), title: clean_name(&j.title), cmdline: clean_name(&j.cmdline), pid: j.pid });
    (job, ancestors.iter().map(|a| clean_name(a)).collect())
}

impl Screen {
    /// Runs one trigger's action with captured strings (event triggers); with none there is
    /// one empty one, for the parameter and the action alike (`VT100Screen.m:2169-2176`).
    /// True to stop the rest.
    pub(crate) fn fire_trigger_with(&mut self, i: usize, captures: &[String]) -> bool {
        let Some(c) = self.triggers.list.get(i) else { return false };
        if c.inert {
            return false;
        }
        match self.triggers.firing {
            Firing::Live => {}
            Firing::Held => {
                if self.triggers.held.len() < MAX_HELD_FIRES {
                    self.triggers.held.push((i, captures.to_vec()));
                }
                return false;
            }
            Firing::Stopped => return false,
        }
        let param = c.trigger.parameter.clone();
        let groups: Vec<Option<&str>> = if captures.is_empty() { vec![Some("")] } else { captures.iter().map(|s| Some(s.as_str())).collect() };
        let value = if crate::trigger_eval::raw_parameter(&c.trigger.action) {
            param.clone()
        } else if self.triggers.prefs.interpolated && param.contains("\\(") {
            // A command line through the one builder: its values refused or quoted (B3).
            let var = |n: &str| self.trigger_var(n, 0);
            let runs = triggers::runs_command(&c.trigger.action);
            let local = if runs { None } else { c.local.as_deref().and_then(|p| crate::interp::fill_local(p, &groups, 0)) };
            let evaluated = if let Some(v) = local {
                Ok(v)
            } else if runs {
                crate::interp::evaluate_cmd(&param, &var, &groups, true)
            } else {
                crate::interp::evaluate(&param, &var, &groups)
            };
            match evaluated {
                Ok(v) => v,
                Err(e) => {
                    if self.triggers.list[i].error.as_ref() != Some(&e) {
                        self.requests.push(crate::screen::Request::Trigger(crate::trigger_eval::TriggerRequest::ParameterError { trigger: i, text: e.clone() }));
                        self.triggers.list[i].error = Some(e);
                    }
                    return false;
                }
            }
        } else if triggers::runs_command(&c.trigger.action) {
            match triggers::substitute_cmd(&param, &groups) {
                Some(v) => v,
                None => {
                    self.refuse_command(i);
                    return false;
                }
            }
        } else {
            triggers::substitute(&param, &groups)
        };
        self.run_event_action(i, &value, &groups)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::{Request, Screen};
    use crate::trigger_eval::{TriggerPrefs, TriggerRequest};
    use crate::triggers::Trigger;

    fn event(kind: EventKind, param: &str, params: &[(&str, toml::Value)]) -> Trigger {
        let mut extra = toml::Table::new();
        if !params.is_empty() {
            extra.insert("eventParams".into(), toml::Value::Table(params.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()));
        }
        Trigger { regex: String::new(), action: "AlertTrigger".into(), parameter: param.into(), instant: false, enabled: true, name: String::new(), job: String::new(), match_type: kind.match_type(), extra }
    }

    fn alerts(s: &mut Screen) -> Vec<String> {
        s.take_requests().into_iter().filter_map(|r| match r {
            Request::Trigger(TriggerRequest::Alert { text, .. }) => Some(text),
            _ => None,
        }).collect()
    }

    #[test]
    fn events_match_their_triggers() {
        let mut s = Screen::new(40, 6);
        s.set_triggers(vec![
            event(EventKind::CommandFinished, "code \\0", &[]),
            event(EventKind::DirectoryChanged, "dir \\0", &[]),
            event(EventKind::BellReceived, "bell", &[]),
            event(EventKind::NotificationPosted, "note \\0", &[]),
            event(EventKind::PromptDetected, "prompt", &[]),
        ], TriggerPrefs::default());
        s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07out\r\n\x1b]133;D;1\x07");
        assert_eq!(alerts(&mut s), vec!["prompt", "code 1"]);
        s.feed(b"\x1b]1337;CurrentDir=/tmp\x07\x07\x1b]9;hi\x07");
        assert_eq!(alerts(&mut s), vec!["dir /tmp", "bell", "note hi"]);
        s.feed(b"\x1b]1337;CurrentDir=/tmp\x07");
        assert!(alerts(&mut s).is_empty(), "the same folder is not a change");
        assert_eq!(EventKind::Idle.name(), "Idle (Silence)");
        assert_eq!(EventKind::from_match_type(113), Some(EventKind::JobStarted));
        assert_eq!(EventKind::JobStarted.later(), None, "jobs are known from 6c");
    }

    #[test]
    fn exit_code_filters() {
        assert!(exit_code_matches(None, 3));
        assert!(exit_code_matches(Some("*"), 3) && exit_code_matches(Some(""), 3));
        assert!(exit_code_matches(Some("0"), 0) && !exit_code_matches(Some("0"), 1));
        assert!(exit_code_matches(Some("!0"), 2) && !exit_code_matches(Some("!0"), 0));
        assert!(exit_code_matches(Some("3"), 3) && !exit_code_matches(Some("3"), 4));
        assert!(exit_code_matches(Some("abc"), 9), "not a number: matches");
    }

    #[test]
    fn regex_filters_fall_back_to_substring() {
        assert!(regex_param_matches(None, "anything", false));
        assert!(regex_param_matches(Some(""), "anything", false));
        assert!(regex_param_matches(Some("^/home/"), "/home/me", false));
        assert!(!regex_param_matches(Some("^/home/"), "/tmp", false));
        assert!(regex_param_matches(Some("a(b"), "xa(by", false), "a bad pattern is a substring");
        assert!(!regex_param_matches(Some("a(b"), "xa(by", true), "or exact, for sequence ids");
        assert!(regex_param_matches(Some("a(b"), "a(b", true));
    }

    #[test]
    fn idle_event_fires_once_per_quiet_spell() {
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![event(EventKind::Idle, "idle \\0", &[("timeout", toml::Value::Integer(1))]), event(EventKind::ActivityAfterIdle, "back", &[("timeout", toml::Value::Integer(1))])], TriggerPrefs::default());
        let t0 = std::time::Instant::now();
        s.feed(b"x");
        s.last_output = Some(t0);
        s.check_event_timers(t0 + std::time::Duration::from_millis(500));
        assert!(alerts(&mut s).is_empty());
        s.check_event_timers(t0 + std::time::Duration::from_millis(1500));
        assert_eq!(alerts(&mut s), vec!["idle 1"]);
        s.check_event_timers(t0 + std::time::Duration::from_secs(3));
        assert!(alerts(&mut s).is_empty(), "once per quiet spell");
        s.feed(b"y");
        assert_eq!(alerts(&mut s), vec!["back"], "output after the quiet spell");
        s.last_output = Some(t0 + std::time::Duration::from_secs(4));
        s.check_event_timers(t0 + std::time::Duration::from_secs(6));
        assert_eq!(alerts(&mut s), vec!["idle 1"], "a new quiet spell");
    }

    /// An event with no captured strings has one empty one, which the parameter reads as the
    /// action does (`VT100Screen.m:2169-2176`).
    #[test]
    fn empty_event_captures_follow_iterm2() {
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![event(EventKind::BellReceived, "[\\(matches[0] == \"\")]", &[])], TriggerPrefs { interpolated: true, ..Default::default() });
        s.feed(b"\x07");
        assert_eq!(alerts(&mut s), vec!["[1]"], "matches is [\"\"], not undefined");
        s.set_triggers(vec![event(EventKind::BellReceived, "[\\0]", &[])], TriggerPrefs::default());
        s.feed(b"\x07");
        assert_eq!(alerts(&mut s), vec!["[]"], "a backreference too");
    }

    #[test]
    fn custom_sequence_needs_trust() {
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![event(EventKind::CustomEscapeSequence, "\\0 says \\1", &[("sequenceId", toml::Value::String("me".into()))])], TriggerPrefs::default());
        s.feed(b"\x1b]1337;Custom=id=me:hello\x07\x1b]1337;Custom=id=other:x\x07");
        assert_eq!(alerts(&mut s), vec!["me says hello"]);
        s.trusted = false;
        s.feed(b"\x1b]1337;Custom=id=me:hello\x07");
        assert!(alerts(&mut s).is_empty());
    }

    #[test]
    fn variable_and_progress_events() {
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![
            event(EventKind::VariableChanged, "\\1=\\0", &[("variableName", toml::Value::String("user.build".into()))]),
            event(EventKind::ProgressBarChanged, "bar \\0", &[("progressBarFilter", toml::Value::String("appeared".into()))]),
        ], TriggerPrefs::default());
        use base64::Engine;
        let v = base64::engine::general_purpose::STANDARD.encode("ok");
        s.feed(format!("\x1b]1337;SetUserVar=build={v}\x07\x1b]1337;SetUserVar=other={v}\x07\x1b]9;4;1;50\x07\x1b]9;4;0\x07").as_bytes());
        assert_eq!(alerts(&mut s), vec!["user.build=ok", "bar appeared"]);
    }

    #[test]
    fn events_cannot_feed_themselves() {
        let mut s = Screen::new(40, 4);
        let mut t = event(EventKind::VariableChanged, "n\u{1}\\0.", &[("variableName", toml::Value::String("user.n".into()))]);
        t.action = "iTermSetUserVariableTrigger".into();
        s.set_triggers(vec![t], TriggerPrefs::default());
        use base64::Engine;
        s.feed(format!("\x1b]1337;SetUserVar=n={}\x07", base64::engine::general_purpose::STANDARD.encode("a")).as_bytes());
        assert!(s.shell().vars["n"].len() <= 4, "a bounded chain, not a stack overflow: {:?}", s.shell().vars["n"]);
        let mut b = Screen::new(40, 4);
        let mut t = event(EventKind::BellReceived, "\\a", &[]);
        t.action = "iTermInjectTrigger".into();
        b.set_triggers(vec![t], TriggerPrefs::default());
        b.feed(b"\x07");
        assert!(b.bell_count <= 3, "{}", b.bell_count);
    }

    #[test]
    fn bad_timeouts_do_not_panic() {
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![event(EventKind::Idle, "x", &[("timeout", toml::Value::Float(-1.0))]), event(EventKind::LongRunningCommand, "y", &[("threshold", toml::Value::Float(f64::NAN))])], TriggerPrefs::default());
        s.feed(b"x");
        s.check_event_timers(std::time::Instant::now() + std::time::Duration::from_secs(5));
    }

    #[test]
    fn job_variables_interpolate() {
        let mut s = Screen::new(40, 4);
        let job = crate::proctree::Job { name: "vim".into(), title: "vim".into(), cmdline: "vim a.txt".into(), pid: 42 };
        s.set_job(Some(job), vec!["vim".into(), "cmd".into()]);
        assert_eq!(s.trigger_var("session.jobName", 0).as_deref(), Some("vim"));
        assert_eq!(s.trigger_var("session.commandLine", 0).as_deref(), Some("vim a.txt"));
        assert_eq!(s.trigger_var("session.jobPid", 0).as_deref(), Some("42"));
        assert_eq!(s.trigger_var("session.processTitle", 0).as_deref(), Some("vim"));
        assert_eq!(s.trigger_var("session.foregroundJobAncestors", 0).as_deref(), Some("vim\ncmd"));
    }

    #[test]
    fn a_job_the_remote_named_is_stored_without_hidden_characters() {
        let mut s = Screen::new(40, 4);
        let job = crate::proctree::Job { name: "vi\u{202e}m".into(), title: "v\u{7}im".into(), cmdline: format!("vim {}\u{200b}x", "a".repeat(250)), pid: 1 };
        s.set_job(Some(job), vec!["v\u{1b}im".into(), "cmd".into()]);
        let j = s.shell().job.as_ref().unwrap();
        assert_eq!((j.name.as_str(), j.title.as_str()), ("vim", "vim"));
        assert_eq!(j.cmdline.chars().count(), 255, "a command line is cleaned, not cut");
        assert_eq!(s.trigger_var("session.jobName", 0).as_deref(), Some("vim"));
        assert_eq!(s.trigger_var("session.foregroundJobAncestors", 0).as_deref(), Some("vim\ncmd"));
    }

    #[test]
    fn a_job_with_hidden_characters_is_not_a_change_again() {
        let mut s = Screen::new(40, 4);
        let job = Some(crate::proctree::Job { name: "vi\u{202e}m".into(), title: "vim".into(), cmdline: "vim".into(), pid: 1 });
        let anc = vec!["v\u{1b}im".to_string()];
        assert!(s.job_differs(&job, &anc));
        s.set_job(job.clone(), anc.clone());
        assert!(!s.job_differs(&job, &anc), "the stored job is the cleaned one: the same raw job is no change");
        assert!(s.job_differs(&None, &anc));
    }

    #[test]
    fn job_events_diff_names() {
        let before: Vec<String> = vec!["cmd".into()];
        let after: Vec<String> = vec!["Vim".into(), "cmd".into(), "cmd".into()];
        assert_eq!(job_events(&before, &after), (vec!["Vim".to_string()], vec![]));
        assert_eq!(job_events(&after, &before), (vec![], vec!["Vim".to_string()]));
        assert_eq!(job_events(&["CMD".to_string()], &before), (vec![], vec![]), "case does not make a change");
    }

    /// An event's Capture Output command goes through the one cmd.exe refusal too (a directory
    /// a program reported, plain or interpolated).
    #[test]
    fn event_capture_commands_pass_the_cmd_refusal() {
        let _cmd = crate::semantic::cmd_shell_in_test();
        for (param, interpolated) in [("notepad \\0", false), ("notepad \\(matches[0])", true), ("notepad \\(session.path)", true)] {
            let mut s = Screen::new(40, 6);
            let mut t = event(EventKind::DirectoryChanged, param, &[]);
            t.action = "CaptureTrigger".into();
            s.set_triggers(vec![t], TriggerPrefs { interpolated, ..Default::default() });
            s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07");
            s.feed(b"\x1b]1337;CurrentDir=/a&calc\x07");
            let commands: Vec<Option<String>> = s.last_command_mark().map(|m| m.captured.iter().map(|c| c.command.clone()).collect()).unwrap_or_default();
            let got: Vec<TriggerRequest> = s.take_requests().into_iter().filter_map(|r| match r {
                Request::Trigger(t) => Some(t),
                _ => None,
            }).collect();
            assert!(commands.iter().all(|c| c.as_deref().is_none_or(|c| !c.contains('&'))), "{param}: {commands:?}");
            assert!(got.iter().any(|r| matches!(r, TriggerRequest::ParameterError { text, .. } if text == crate::semantic::CMD_REFUSED)), "{param}: {got:?}");
        }
    }

    #[test]
    fn job_filter_is_exact() {
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![
            event(EventKind::JobStarted, "started \\0", &[("jobName", toml::Value::String("VIM.exe".into()))]),
            event(EventKind::JobEnded, "ended \\0", &[("jobName", toml::Value::String("vim".into()))]),
            event(EventKind::JobStarted, "never", &[("jobName", toml::Value::String(String::new()))]),
            event(EventKind::JobStarted, "never vi", &[("jobName", toml::Value::String("vi".into()))]),
        ], TriggerPrefs::default());
        s.set_job(None, vec!["vim".into(), "cmd".into()]);
        assert_eq!(alerts(&mut s), vec!["started vim"]);
        s.set_job(None, vec!["vim".into(), "cmd".into()]);
        assert!(alerts(&mut s).is_empty(), "no change, no event");
        s.set_job(None, vec![]);
        assert_eq!(alerts(&mut s), vec!["ended vim"]);
    }

    /// iTerm2 1e66fea95: a session still being set up holds its event triggers, delivers them
    /// in order once it is ready, and after it ended nothing fires.
    #[test]
    fn event_triggers_wait_for_setup_and_stop_at_termination() {
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![event(EventKind::BellReceived, "bell", &[]), event(EventKind::DirectoryChanged, "dir \\0", &[])], TriggerPrefs::default());
        s.hold_firing();
        s.feed(b"\x1b]1337;CurrentDir=/a\x07\x07");
        assert!(alerts(&mut s).is_empty(), "held");
        s.resume_firing();
        assert_eq!(alerts(&mut s), vec!["dir /a", "bell"], "in the order they came");
        s.resume_firing();
        assert!(alerts(&mut s).is_empty(), "delivered once");
        // The queue is bounded.
        s.hold_firing();
        for _ in 0..(MAX_HELD_FIRES + 50) {
            s.feed(b"\x07");
        }
        s.resume_firing();
        assert_eq!(alerts(&mut s).len(), MAX_HELD_FIRES);
        // Stopped: held fires are dropped, no event fires, no timer wakes the window.
        let mut idle = event(EventKind::Idle, "idle", &[]);
        idle.extra.insert("eventParams".into(), toml::Value::Table(toml::Table::from_iter([("timeout".to_string(), toml::Value::Integer(1))])));
        s.set_triggers(vec![event(EventKind::BellReceived, "bell", &[]), idle], TriggerPrefs::default());
        assert!(s.has_timed_events());
        s.hold_firing();
        s.feed(b"\x07");
        s.stop_firing();
        s.feed(b"\x07");
        s.check_event_timers(Instant::now() + std::time::Duration::from_secs(60));
        assert!(alerts(&mut s).is_empty(), "nothing fires after the session ended");
        assert!(!s.has_timed_events(), "and no timer wakes the window");
        // A session brought back to life fires again, and does not replay what it dropped.
        s.resume_firing();
        assert!(alerts(&mut s).is_empty());
        s.feed(b"\x07");
        assert_eq!(alerts(&mut s), vec!["bell"]);
    }

    /// The 3.7.8 note: a Variable Changed trigger on a tab variable also runs for a new split pane.
    /// The pane joins its tab, and the variable changes, before the pane is ready; the fire waits
    /// and then runs instead of being lost. A session variable of the same name is another variable.
    #[test]
    fn variable_changed_on_a_tab_runs_for_a_new_split() {
        let watch = [("variableName", toml::Value::String("tab.user.mode".into()))];
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![event(EventKind::VariableChanged, "tab \\(matches[0]) is \\(matches[1])", &watch)], TriggerPrefs { interpolated: true, ..Default::default() });
        s.hold_firing();
        s.tab_variable_changed("tab.user.mode", "7".into());
        s.tab_variable_changed("tab.user.other", "1".into());
        s.set_user_var("mode", "9".into());
        assert!(alerts(&mut s).is_empty(), "the new pane is not ready");
        s.resume_firing();
        assert_eq!(alerts(&mut s), vec!["tab 7 is tab.user.mode"], "only the tab variable it watches");
        s.tab_variable_changed("tab.user.mode", "8".into());
        assert_eq!(alerts(&mut s), vec!["tab 8 is tab.user.mode"], "live again");
        // A trigger watching the session variable ignores the tab's.
        let watch = [("variableName", toml::Value::String("user.mode".into()))];
        s.set_triggers(vec![event(EventKind::VariableChanged, "session", &watch)], TriggerPrefs::default());
        s.tab_variable_changed("tab.user.mode", "1".into());
        assert!(alerts(&mut s).is_empty());
        s.set_user_var("mode", "2".into());
        assert_eq!(alerts(&mut s), vec!["session"]);
    }

    /// Two identical triggers are two triggers: a held fire belongs to the one it came from.
    #[test]
    fn held_event_triggers_are_matched_by_place_not_by_value() {
        let mut s = Screen::new(40, 4);
        let bell = event(EventKind::BellReceived, "bell", &[]);
        s.set_triggers(vec![bell.clone(), bell.clone()], TriggerPrefs::default());
        s.hold_firing();
        s.feed(b"\x07");
        s.resume_firing();
        assert_eq!(alerts(&mut s), vec!["bell", "bell"]);
        // A reload that changes a trigger drops its held fire and keeps the other's.
        s.hold_firing();
        s.feed(b"\x07");
        s.set_triggers(vec![bell.clone(), event(EventKind::BellReceived, "changed", &[])], TriggerPrefs::default());
        s.resume_firing();
        assert_eq!(alerts(&mut s), vec!["bell"]);
    }
}
