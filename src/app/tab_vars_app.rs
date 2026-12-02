//! Variable Changed triggers on tab variables (`tab.title`, `tab.user.x`, iTerm2 1e66fea95 and
//! the 3.7.8 note). A tab's variables change only when something writes one: a title (a
//! program's, a trigger's, Edit Tab Title, tmux's), the focused session, a job, an API set, or
//! a session joining the tab. Each of those calls `tab_vars_check` or `tab_session_joined`.
//! Both start with one flag test, so with no trigger watching a tab variable (the usual case)
//! a write costs a compare, and output bytes cost nothing.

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

impl App {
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

    /// Whether any session watches a tab variable. Run when triggers are loaded, never per write.
    pub(super) fn note_tab_watchers(&mut self) {
        self.tab_watchers = self.panes.values().any(|p| p.own().watches_tab_vars());
        if !self.tab_watchers {
            self.tab_var_seen.clear();
        }
    }

    /// A write to one of `pane`'s tab's variables (or something one is made from): sessions of
    /// the tab whose triggers watch the changed path run them. A value that did not change
    /// fires nothing.
    pub(super) fn tab_vars_check(&mut self, pane: PaneId) {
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
        let moved = step(&mut self.tab_var_seen, tab, now);
        if moved.is_empty() {
            return;
        }
        for (path, value) in &moved {
            for id in &watchers {
                if let Some(p) = self.panes.get_mut(id) {
                    p.own_mut().tab_variable_changed(path, value.clone());
                }
            }
        }
        self.take_requests();
    }

    /// A new session joined its tab (a split): every `tab.` path gets the tab's value for it, as
    /// iTerm2's observers do when the session's scope gains the tab, so a Variable Changed trigger
    /// on a tab variable runs for the new pane.
    pub(super) fn tab_session_joined(&mut self, pane: PaneId) {
        if !self.tab_watchers || !self.panes.get(&pane).is_some_and(|p| p.own().watches_tab_vars()) {
            return;
        }
        let now = self.tab_snapshot(pane);
        if let Some((tab, _)) = self.tab_holding(pane) {
            self.tab_var_seen.entry(tab).or_insert_with(|| now.clone());
        }
        if let Some(p) = self.panes.get_mut(&pane) {
            let mut s = p.own_mut();
            for (path, value) in now {
                s.tab_variable_changed(&path, value);
            }
        }
        self.take_requests();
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

    /// Every writer of a tab variable asks for the compare, and the compare starts with a flag.
    #[test]
    fn the_tab_variable_writers_check_for_a_trigger() {
        let src = |f: &str, from: &str| -> String { f[f.find(from).unwrap_or_else(|| panic!("{from}"))..].chars().take(2500).collect() };
        assert!(src(include_str!("requests_ui.rs"), "fn share_window_title(").contains("self.tab_vars_check(pane);"));
        assert!(src(include_str!("triggers_ui.rs"), "TriggerRequest::SetTitle(title)").contains("self.tab_vars_check(pane);"));
        assert!(src(include_str!("windows_ui.rs"), "fn apply_tab_title(").contains("self.tab_vars_check(first);"));
        assert!(src(include_str!("jobs_ui.rs"), "fn jobs_changed(").contains("self.tab_vars_check(id);"));
        assert!(src(include_str!("pane_nav_ui.rs"), "fn focus_stamped(").contains("self.tab_vars_check(pane);"));
        assert!(src(include_str!("pane_nav_ui.rs"), "fn focus_quietly(").contains("self.tab_vars_check(pane);"));
        assert!(src(include_str!("api_requests.rs"), "fn api_variable(").contains("self.tab_vars_check(first);"));
        assert!(src(include_str!("mod.rs"), "fn split_as(").contains("self.tab_session_joined(id);"));
        assert!(include_str!("api_requests.rs").contains("self.tab_session_joined(id);"));
        let check = src(include_str!("tab_vars_app.rs"), "pub(super) fn tab_vars_check(");
        assert!(check[..check.find("let Some").unwrap()].contains("if !self.tab_watchers"), "one flag test first");
    }
}
