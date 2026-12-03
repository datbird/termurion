//! Variable Changed triggers on tab variables (`tab.title`, `tab.user.x`, iTerm2 1e66fea95 and
//! the 3.7.8 note). A tab's variables change only when something writes one: a title (a
//! program's, a trigger's, Edit Tab Title, tmux's), the focused session, a job, an API set, or
//! a session joining the tab. Each of those notes the tab (`tab::note_changed`, `set_focused`,
//! `Tab::join`) only while a trigger watches a tab variable, and `flush_tab_vars` runs the
//! checks; with none (the usual case) a write costs a flag test, and output bytes cost nothing.

use std::collections::BTreeMap;

use super::App;
use crate::layout::PaneId;

/// A tab's `tab.*` variables as text, by their session-scope path.
pub(super) type TabVars = BTreeMap<String, String>;

pub(super) fn text_of(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The names whose value differs, with the new value (a name that went away is empty).
pub(super) fn changed(before: &TabVars, now: &TabVars) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = now.iter().filter(|(k, v)| before.get(*k) != Some(*v)).map(|(k, v)| (k.clone(), v.clone())).collect();
    out.extend(before.keys().filter(|k| !now.contains_key(*k)).map(|k| (k.clone(), String::new())));
    out
}

/// A tab's variables as just read against those last seen for it: the paths that changed with
/// their new value. The first read of a tab is its baseline and changes nothing; a read that
/// differs in nothing changes nothing.
pub(super) fn step(seen: &mut std::collections::HashMap<u64, TabVars>, tab: u64, now: TabVars) -> Vec<(String, String)> {
    match seen.insert(tab, now.clone()) {
        Some(before) => changed(&before, &now),
        None => Vec::new(),
    }
}

/// iTerm2 makes `tab.currentSession` a reference to the focused session's scope, and setting it
/// to another session fires every observer of a path through it, whether or not the value
/// differs (`PTYTab.m:1285`, `iTermVariables didChangeNonterminalValueWithPath:`).
pub(super) fn focus_moved(now: &TabVars, moved: &mut Vec<(String, String)>) {
    const PATH: &str = "tab.currentSession";
    let mut add = |k: &str, v: &str| {
        if !moved.iter().any(|(m, _)| m == k) {
            moved.push((k.to_string(), v.to_string()));
        }
    };
    // The reference itself is a scope, read as text it is empty.
    add(PATH, "");
    for (k, v) in now.iter().filter(|(k, _)| k.strip_prefix(PATH).is_some_and(|r| r.starts_with('.'))) {
        add(k, v);
    }
}

/// A session's own variables may have moved (`moved`, the screen's flag after an output
/// batch): its tab is checked when it is the tab's focused session, whose names are the tab's
/// `tab.currentSession.*` (iTerm2 resolves those through the focused session's scope at once).
pub(super) fn note_own_change(pane: PaneId, moved: bool, focused: impl FnOnce() -> bool) {
    if moved && focused() {
        super::tab::note_changed(pane);
    }
}

impl App {
    /// After output: each pane whose screen says one of its own variables may have moved (a cd,
    /// SetUserVar, a host or job report) notes its tab when it is the focused session. One flag
    /// read per pane per batch, and only while a trigger watches a tab variable.
    pub(super) fn own_vars_after_output(&mut self, outputs: &[PaneId]) {
        if !self.tab_watchers {
            return;
        }
        for &id in outputs {
            let moved = self.panes.get(&id).is_some_and(|p| p.own_mut().take_own_vars_moved());
            note_own_change(id, moved, || self.focused_in_its_tab(id));
        }
    }

    /// Whether `pane` is the focused session of the tab holding it, in any window.
    fn focused_in_its_tab(&self, pane: PaneId) -> bool {
        self.tabs.iter().chain(self.windows.parked().flat_map(|(_, s)| s.tabs.iter())).find(|t| t.layout.panes().contains(&pane)).is_some_and(|t| t.focused() == pane)
    }

    /// The tab holding `pane`, with its sessions.
    fn tab_holding(&self, pane: PaneId) -> Option<(u64, Vec<PaneId>)> {
        let ids = self.api_ids();
        ids.windows.iter().flat_map(|(_, _, tabs)| tabs.iter()).find(|(_, panes)| panes.contains(&pane)).map(|(tab, panes)| (*tab, panes.clone()))
    }

    /// What `pane` sees under `tab.`, with the tab's `tab.window.` ones.
    fn tab_snapshot(&self, pane: PaneId) -> TabVars {
        let v = self.variables(pane);
        crate::api_vars::scope_values(&v, crate::api_vars::Scope::Session).into_iter().filter(|(k, _)| k.starts_with("tab.")).map(|(k, v)| (k, text_of(&v))).collect()
    }

    /// Runs what the tabs noted since the last pass: a focus or title change checks its tab, a
    /// session that joined one gets the join, then the requests those fires made are acted on.
    /// Called once per request batch and per loop turn, so a flood of title writes is one
    /// compare, not one per write. A flush never nests: the requests' own notes wait for the
    /// next round (`tab::flush`). One thread-local read when nothing is noted.
    pub(super) fn flush_tab_vars(&mut self) {
        super::tab::flush(|notes| {
            for pane in notes.changed {
                self.tab_vars_check(pane, false);
            }
            for pane in notes.moved {
                self.tab_vars_check(pane, true);
            }
            for pane in notes.joined {
                self.tab_session_joined(pane);
            }
            self.take_requests();
        });
    }

    /// Whether any session watches a tab variable. Run when triggers are loaded, never per write.
    pub(super) fn note_tab_watchers(&mut self) {
        self.tab_watchers = self.panes.values().any(|p| p.own().watches_tab_vars());
        super::tab::set_watched(self.tab_watchers);
        if !self.tab_watchers {
            self.tab_var_seen.clear();
        }
    }

    /// A write to one of `pane`'s tab's variables (or something one is made from): sessions of
    /// the tab whose triggers watch the changed path run them. A value that did not change
    /// fires nothing, except that a focus move (`focus`) fires every `tab.currentSession` path.
    /// What the fires ask for is acted on by the caller (`flush_tab_vars`).
    fn tab_vars_check(&mut self, pane: PaneId, focus: bool) {
        if !self.tab_watchers {
            return;
        }
        let Some((tab, panes)) = self.tab_holding(pane) else { return };
        let watchers: Vec<PaneId> = panes.into_iter().filter(|p| self.panes.get(p).is_some_and(|x| x.own().watches_tab_vars())).collect();
        let Some(first) = watchers.first().copied() else {
            self.tab_var_seen.remove(&tab);
            return;
        };
        let now = self.tab_snapshot(first);
        let mut moved = step(&mut self.tab_var_seen, tab, now.clone());
        if focus {
            focus_moved(&now, &mut moved);
        }
        for (path, value) in &moved {
            for id in &watchers {
                if let Some(p) = self.panes.get_mut(id) {
                    p.own_mut().tab_variable_changed(path, value.clone());
                }
            }
        }
    }

    /// A new session joined its tab (a split): every `tab.` path gets the tab's value for it, as
    /// iTerm2's observers do when the session's scope gains the tab, so a Variable Changed trigger
    /// on a tab variable runs for the new pane.
    pub(super) fn tab_session_joined(&mut self, pane: PaneId) {
        if !self.tab_watchers || !self.panes.get(&pane).is_some_and(|p| p.own().watches_tab_vars()) {
            return;
        }
        let Some((tab, _)) = self.tab_holding(pane) else { return };
        let now = self.tab_snapshot(pane);
        self.tab_var_seen.entry(tab).or_insert_with(|| now.clone());
        if let Some(p) = self.panes.get_mut(&pane) {
            let mut s = p.own_mut();
            for (path, value) in now {
                s.tab_variable_changed(&path, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::{Request, Screen};
    use crate::trigger_eval::{TriggerPrefs, TriggerRequest};
    use crate::trigger_events::EventKind;
    use crate::triggers::Trigger;

    fn watching(path: &str, text: &str) -> Trigger {
        let mut extra = toml::Table::new();
        extra.insert("eventParams".into(), toml::Value::Table(toml::Table::from_iter([("variableName".to_string(), toml::Value::String(path.into()))])));
        Trigger { regex: String::new(), action: "AlertTrigger".into(), parameter: text.into(), instant: false, enabled: true, name: String::new(), job: String::new(), match_type: EventKind::VariableChanged.match_type(), extra }
    }

    fn alerts(s: &mut Screen) -> Vec<String> {
        s.take_requests().into_iter().filter_map(|r| match r {
            Request::Trigger(TriggerRequest::Alert { text, .. }) => Some(text),
            _ => None,
        }).collect()
    }

    fn vars(pairs: &[(&str, &str)]) -> TabVars {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// Runs what a tab's write found against a session's triggers, as `tab_vars_check` does.
    fn deliver(s: &mut Screen, moved: Vec<(String, String)>) {
        for (path, value) in moved {
            s.tab_variable_changed(&path, value);
        }
    }

    #[test]
    fn a_trigger_on_tab_title_fires_when_the_title_changes() {
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![watching("tab.title", "title \\(matches[0])")], TriggerPrefs { interpolated: true, ..Default::default() });
        assert!(s.watches_tab_vars());
        let mut seen = std::collections::HashMap::new();
        assert!(step(&mut seen, 3, vars(&[("tab.title", "a"), ("tab.id", "3")])).is_empty(), "the first look is the baseline");
        let moved = step(&mut seen, 3, vars(&[("tab.title", "build"), ("tab.id", "3")]));
        assert_eq!(moved, vec![("tab.title".to_string(), "build".to_string())], "only what changed");
        deliver(&mut s, moved);
        assert_eq!(alerts(&mut s), vec!["title build"]);
    }

    #[test]
    fn an_unchanged_tab_write_fires_no_trigger() {
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![watching("tab.title", "t"), watching("tab.user.mode", "m")], TriggerPrefs::default());
        let mut seen = std::collections::HashMap::new();
        step(&mut seen, 3, vars(&[("tab.title", "a"), ("tab.user.mode", "x")]));
        let moved = step(&mut seen, 3, vars(&[("tab.title", "a"), ("tab.user.mode", "x")]));
        assert!(moved.is_empty());
        deliver(&mut s, moved);
        assert!(alerts(&mut s).is_empty());
        // A variable that went away is a change to nothing; another tab's value is its own.
        assert_eq!(step(&mut seen, 3, vars(&[("tab.title", "a")])), vec![("tab.user.mode".to_string(), String::new())]);
        assert!(step(&mut seen, 4, vars(&[("tab.title", "z")])).is_empty());
    }

    /// A trigger watching a tab variable runs for a pane that joins the tab: each `tab.` path
    /// gets the tab's value for the new session, once its setup is done.
    #[test]
    fn a_trigger_on_a_tab_variable_runs_for_the_pane_a_split_adds() {
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![watching("tab.user.mode", "mode \\(matches[0])")], TriggerPrefs { interpolated: true, ..Default::default() });
        s.hold_firing();
        // What `tab_session_joined` hands the new session: every tab path with its value.
        deliver(&mut s, vars(&[("tab.id", "3"), ("tab.title", "t"), ("tab.user.mode", "7")]).into_iter().collect());
        assert!(alerts(&mut s).is_empty(), "the pane is not ready");
        s.resume_firing();
        assert_eq!(alerts(&mut s), vec!["mode 7"], "only the path it watches");
    }

    /// A focus change (a close, a click, a script) is a `set_focused`: it notes the session once,
    /// and the check fires every `tab.currentSession` path, as iTerm2 re-points the reference
    /// and runs each observer through it, even when the new session's value is the same.
    #[test]
    fn a_trigger_on_the_current_session_fires_when_the_focus_moves() {
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![watching("tab.currentSession.path", "now \\(matches[0])"), watching("tab.currentSession", "moved")], TriggerPrefs { interpolated: true, ..Default::default() });
        let mut seen = std::collections::HashMap::new();
        step(&mut seen, 3, vars(&[("tab.currentSession.path", "/x"), ("tab.title", "t")]));
        // The close of pane 6 hands the focus to pane 5, in the same directory.
        let now = vars(&[("tab.currentSession.path", "/x"), ("tab.title", "t")]);
        let mut moved = step(&mut seen, 3, now.clone());
        assert!(moved.is_empty(), "no value differs");
        focus_moved(&now, &mut moved);
        deliver(&mut s, moved);
        let mut got = alerts(&mut s);
        got.sort();
        assert_eq!(got, vec!["moved", "now /x"]);
        // A title write that is not a focus move fires nothing for an unchanged path.
        deliver(&mut s, step(&mut seen, 3, now));
        assert!(alerts(&mut s).is_empty());
    }

    /// Stands in for the app around `tab::flush`: a round checks the noted tab, delivers what
    /// moved, acts on the requests (Set Title writes the title and notes the tab again) and,
    /// as `take_requests` does, ends with a flush.
    struct Loop {
        s: Screen,
        title: String,
        seen: std::collections::HashMap<u64, TabVars>,
        depth: u32,
        deepest: u32,
        rounds: u32,
        alerts: Vec<String>,
    }

    impl Loop {
        fn new(t: Trigger) -> Loop {
            let mut s = Screen::new(40, 4);
            s.set_triggers(vec![t], TriggerPrefs { interpolated: true, ..Default::default() });
            let mut seen = std::collections::HashMap::new();
            step(&mut seen, 1, vars(&[("tab.title", "a")]));
            Loop { s, title: "a".into(), seen, depth: 0, deepest: 0, rounds: 0, alerts: Vec::new() }
        }

        fn flush(&mut self) {
            super::super::tab::flush(|notes| self.round(notes));
        }

        fn round(&mut self, notes: super::super::tab::Notes) {
            self.depth += 1;
            self.deepest = self.deepest.max(self.depth);
            self.rounds += 1;
            for _ in notes.changed {
                let moved = step(&mut self.seen, 1, vars(&[("tab.title", self.title.as_str())]));
                deliver(&mut self.s, moved);
            }
            for r in self.s.take_requests() {
                match r {
                    Request::Trigger(TriggerRequest::SetTitle(t)) if t != self.title => {
                        self.title = t;
                        // Stops a runaway (the old nesting) instead of overflowing the stack.
                        if self.rounds < 50 {
                            super::super::tab::note_changed(1);
                        }
                    }
                    Request::Trigger(TriggerRequest::Alert { text, .. }) => self.alerts.push(text),
                    _ => {}
                }
            }
            self.flush();
            self.depth -= 1;
        }
    }

    fn set_title_on_tab_title() -> Trigger {
        Trigger { action: "iTermSetTitleTrigger".into(), ..watching("tab.title", "\\(matches[0])!") }
    }

    /// Set Title "\(matches[0])!" on `tab.title` feeds itself. A flush never runs inside a
    /// flush, a turn runs a bounded number of rounds, and the rest waits for a later turn.
    #[test]
    fn a_self_feeding_tab_trigger_never_nests_and_runs_bounded_rounds_per_turn() {
        use super::super::tab::{has_notes, new_turn, note_changed, set_watched, ROUNDS_PER_TURN};
        set_watched(true);
        new_turn();
        let mut l = Loop::new(set_title_on_tab_title());
        l.title = "b".into();
        note_changed(1);
        l.flush();
        assert_eq!(l.deepest, 1, "a flush never nests");
        assert_eq!(l.rounds, ROUNDS_PER_TURN);
        assert_eq!(l.title, format!("b{}", "!".repeat(ROUNDS_PER_TURN as usize)));
        assert!(has_notes(), "the chain is not dropped, it waits");
        l.flush();
        assert_eq!(l.rounds, ROUNDS_PER_TURN, "this turn's rounds are spent");
        new_turn();
        l.flush();
        assert_eq!((l.rounds, l.deepest), (2 * ROUNDS_PER_TURN, 1));
        set_watched(false);
    }

    /// The usual case: one write, one fire, done in one round.
    #[test]
    fn a_single_tab_trigger_fire_still_runs() {
        use super::super::tab::{has_notes, new_turn, note_changed, set_watched};
        set_watched(true);
        new_turn();
        let mut l = Loop::new(watching("tab.title", "title \\(matches[0])"));
        l.title = "build".into();
        note_changed(1);
        l.flush();
        assert_eq!(l.alerts, vec!["title build"]);
        assert_eq!((l.rounds, l.deepest), (1, 1));
        assert!(!has_notes());
        set_watched(false);
    }

    /// A cd (OSC 7) in the tab's focused session moves `tab.currentSession.path` with no other
    /// write; the same cd in another session of the tab notes nothing.
    #[test]
    fn a_trigger_on_tab_current_session_path_fires_on_the_focused_session_cd() {
        use super::super::tab::{set_watched, take_notes};
        set_watched(true);
        take_notes();
        let mut watcher = Screen::new(40, 4);
        watcher.set_triggers(vec![watching("tab.currentSession.path", "cd \\(matches[0])")], TriggerPrefs { interpolated: true, ..Default::default() });
        let mut seen = std::collections::HashMap::new();
        step(&mut seen, 3, vars(&[("tab.currentSession.path", "/old")]));
        let (mut focused, mut other) = (Screen::new(40, 4), Screen::new(40, 4));
        focused.take_own_vars_moved();
        other.take_own_vars_moved();
        focused.feed(b"\x1b]7;file://box/home/new\x07");
        other.feed(b"\x1b]7;file://box/elsewhere\x07");
        note_own_change(2, other.take_own_vars_moved(), || false);
        assert_eq!(take_notes().changed, Vec::<PaneId>::new(), "an unfocused session's cd notes nothing");
        note_own_change(1, focused.take_own_vars_moved(), || true);
        assert_eq!(take_notes().changed, vec![1], "the focused session's cd notes its tab");
        // The check that note runs: the tab now reads the focused session's new directory.
        let path = focused.shell().cwd.clone().unwrap_or_default();
        deliver(&mut watcher, step(&mut seen, 3, vars(&[("tab.currentSession.path", path.as_str())])));
        assert_eq!(alerts(&mut watcher), vec![format!("cd {path}")]);
        assert!(path.ends_with("new"));
        set_watched(false);
    }

    /// The class is the type: the shell's fields are private to `Screen`, and the one way to
    /// write them (`shell_mut`) sets the flag, so a writer cannot skip it. A read sets nothing,
    /// and a report that writes no shell field sets nothing.
    #[test]
    fn a_shell_write_sets_the_flag_and_a_read_does_not() {
        let mut s = crate::screen::Screen::new(20, 4);
        assert!(!s.take_own_vars_moved());
        let _ = (s.shell().cwd.clone(), s.shell().vars.len());
        assert!(!s.take_own_vars_moved(), "a read moves nothing");
        s.feed(b"\x1b]0;a title\x07");
        assert!(!s.take_own_vars_moved(), "a report with no shell field moves nothing");
        s.feed(b"\x1b]7;file://host/tmp/new\x07");
        assert!(s.take_own_vars_moved(), "a directory report writes a shell field");
        s.set_user_var("k", "v".into());
        assert!(s.take_own_vars_moved());
        s.set_user_var("k", "v".into());
        assert!(!s.take_own_vars_moved(), "the same value again moves nothing");
        // The input path: no variable changes, so nothing is marked (a typed key, a prompt mark,
        // a command start and end with no record, the same directory again).
        s.note_typed();
        assert!(!s.take_own_vars_moved(), "a typed key moves nothing");
        s.feed(b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;D;0\x07");
        assert!(!s.take_own_vars_moved(), "prompt and command marks move nothing");
        s.feed(b"\x1b]7;file://host/tmp/new\x07");
        assert!(!s.take_own_vars_moved(), "the same directory again moves nothing");
        s.feed(b"\x1b]7;file://host/tmp/other\x07");
        assert!(s.take_own_vars_moved(), "another directory does");
        s.shell_mut().host = Some("h".into());
        assert!(s.take_own_vars_moved(), "a direct write through the setter");
        assert!(!s.take_own_vars_moved(), "the flag is taken once");
    }

    /// The app's own writers note the tab directly.
    #[test]
    fn the_jobs_writers_note_their_tab() {
        let jobs = include_str!("jobs_ui.rs");
        assert!(jobs.split("#[cfg(test)]").next().unwrap().matches("note_changed(").count() >= 2, "jobs_ui: the job and its root");
    }

    /// The class: no code outside `Tab` puts a session into a layout or reads the focus field.
    #[test]
    fn no_trigger_tab_write_bypasses_the_tab_methods() {
        for (name, text) in [("mod.rs", include_str!("mod.rs")), ("api_requests.rs", include_str!("api_requests.rs")), ("bury_ui.rs", include_str!("bury_ui.rs")), ("undo_ui.rs", include_str!("undo_ui.rs")), ("pane_move_ui.rs", include_str!("pane_move_ui.rs")), ("workgroup_app.rs", include_str!("workgroup_app.rs"))] {
            let code = text.split("#[cfg(test)]").next().unwrap();
            assert!(!code.contains(".layout.split(") && !code.contains(".layout.split_at("), "{name}");
        }
    }

    /// An empty variable name watches nothing (iTerm2 skips such a trigger).
    #[test]
    fn a_trigger_with_no_variable_name_watches_nothing() {
        let mut s = Screen::new(40, 4);
        let mut named = watching("", "empty");
        named.extra.clear();
        s.set_triggers(vec![watching("", "empty"), named], TriggerPrefs::default());
        assert!(!s.watches_tab_vars());
        s.tab_variable_changed("tab.title", "x".into());
        s.set_user_var("x", "1".into());
        assert!(alerts(&mut s).is_empty());
    }
}
