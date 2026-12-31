//! SSH integration at level 2 in the app (milestone 14c): Shell > ssh > Disconnect and its
//! menu title. The framer's other app-side work rides on `App::tick_ssh` and `Pane` effects.

use super::pane_nav_ui::{split_from, SplitFrom};
use super::*;
use crate::conductor::Conductor;
use crate::ssh_secret::Claim;
use crate::store::Store;

/// The Disconnect item's text and whether it is enabled, for the focused session's name
/// (`TV:155-163`): the identity's description with a conductor, else nothing to disconnect.
pub(super) fn disconnect_title(name: Option<&str>) -> (String, bool) {
    disconnect_menu_state(name, name.is_some())
}

/// The Disconnect item's text and enabled flag (`TV:155-163`, `e0f077e36`).
pub(super) fn disconnect_menu_state(name: Option<&str>, can_quit: bool) -> (String, bool) {
    match name {
        Some(name) => (format!("Disconnect from {name}"), can_quit),
        None => ("Disconnect".to_string(), false),
    }
}

/// The profile keys Duplicate Session sets on a session that is not an SSH profile
/// (`PT:2790-2792`).
pub(super) fn duplicate_values(command: &str) -> Vec<(String, Option<toml::Value>)> {
    vec![("Custom Command".to_string(), Some("SSH".into())), ("Command".to_string(), Some(command.into()))]
}

/// The profile keys a split from an ssh session sets (`PS:2948-2953`), read from
/// `ssh_jumps::split_profile`'s result.
fn split_values(base: &crate::profile::Profile, command_line: &str) -> Vec<(String, Option<toml::Value>)> {
    let table = crate::ssh_jumps::split_profile(&base.values.clone().into_iter().collect(), command_line);
    ["Custom Command", "Command", crate::ssh_config::KEY].iter().map(|k| (k.to_string(), table.get(*k).cloned())).collect()
}

/// A session copy of the profile `guid` with `values` on top, its Guid. `from_saved` starts
/// from the saved profile it came from, else from the copy itself (with what the session changed).
fn session_copy(store: &mut Store, guid: &str, from_saved: bool, values: &[(String, Option<toml::Value>)]) -> String {
    let saved = store.shared_guid(guid);
    let shared = store.profiles.iter().find(|p| p.guid() == saved).unwrap_or_else(|| store.default_profile()).clone();
    let fresh = uuid::Uuid::new_v4().to_string().to_uppercase();
    let own = store.sessions.iter().find(|s| s.profile.guid() == guid).cloned();
    let mut copy = match own {
        Some(mut c) if !from_saved => {
            c.profile.set(crate::profile::GUID, toml::Value::String(fresh.clone()));
            c
        }
        _ => crate::session_profile::divorce(&shared, fresh.clone()),
    };
    copy.set(values, &shared);
    store.sessions.push(copy);
    fresh
}

/// The Guid a split of a pane on profile `guid` starts with (`PS:2915-2953`).
pub(super) fn split_guid(store: &mut Store, guid: &str, use_divorced: bool, conductor: Option<&Conductor>) -> String {
    let identity = conductor.and_then(|c| c.split_identity());
    let is_copy = store.sessions.iter().any(|s| s.profile.guid() == guid);
    let from = split_from(use_divorced, is_copy, identity.is_some());
    match identity {
        // A title the host set divorces the session, so this comes before the divorced profile.
        Some(id) if from == SplitFrom::Conductor => {
            let own = use_divorced && is_copy;
            let base = if own { guid.to_string() } else { store.shared_guid(guid) };
            let base = store.get(&base).unwrap_or_else(|| store.default_profile()).clone();
            session_copy(store, guid, !own, &split_values(&base, &id.command_line()))
        }
        _ if from == SplitFrom::Divorced => super::session_ui::new_session_guid(store, guid),
        _ => store.shared_guid(guid),
    }
}

pub(super) const CANT_RECONNECT: &str = "Can\u{2019}t Reconnect to This Host";

// iTerm2's two explanations (47098c584), and Termurion's for a claim it did not keep.
const NOT_LOCAL: &str = if cfg!(target_os = "macos") {
    "This session\u{2019}s SSH Integration connection wasn\u{2019}t made by an it2ssh on this Mac, so a remote host may have chosen its ssh arguments. Termurion won\u{2019}t run them here, so Split Pane, Duplicate Session and workgroup peers won\u{2019}t connect to that host.\n\nTo open sessions on that host, connect to it with it2ssh on this Mac."
} else {
    "This session\u{2019}s SSH Integration connection wasn\u{2019}t made by an it2ssh on this computer, so a remote host may have chosen its ssh arguments. Termurion won\u{2019}t run them here, so Split Pane, Duplicate Session and workgroup peers won\u{2019}t connect to that host.\n\nTo open sessions on that host, connect to it with it2ssh on this computer."
};
const UNBOUND_ADVICE: &str = "This session\u{2019}s SSH Integration connection was probably made by an it2ssh from an earlier version of Termurion, or by one run inside tmux, so Termurion can\u{2019}t confirm which ssh arguments it ran. Termurion won\u{2019}t run them again, so Split Pane, Duplicate Session and workgroup peers won\u{2019}t connect to that host.\n\nTo fix this, use the it2ssh that comes with Termurion instead of an older copy such as ~/.iterm2/it2ssh, then connect again. In tmux, turn on allow-passthrough.";

const CLAIM_LOST: &str = "Termurion can\u{2019}t confirm which ssh arguments this session\u{2019}s SSH Integration connection ran, because Termurion restarted or recovered the connection after it was made. Termurion won\u{2019}t run them again, so Split Pane and Duplicate Session won\u{2019}t connect to that host.\n\nTo open sessions on that host, connect to it with it2ssh again.";

/// Why this connection's ssh will not run again here; None when it may (the same gate as
/// `split_identity`), or its user already knows.
pub(super) fn refusal_text(c: &Conductor) -> Option<&'static str> {
    let first = c.outermost();
    match first.setup.claim {
        _ if first.told_unreachable => None,
        Claim::ClaimedWithBoundArguments => None,
        Claim::Claimed => Some(UNBOUND_ADVICE),
        Claim::Invalid if first.claim_lost => Some(CLAIM_LOST),
        Claim::Invalid => Some(NOT_LOCAL),
    }
}

/// The explanation to show now; the connection counts as told. None during a restore.
pub(super) fn take_refusal(c: &mut Conductor, restoring: bool) -> Option<&'static str> {
    let text = refusal_text(c).filter(|_| !restoring)?;
    c.outermost_mut().told_unreachable = true;
    Some(text)
}

impl App {
    /// A session copy of `pane`'s profile with `values` on top, its Guid (None for a pane that is
    /// gone). `from_saved` starts from the saved profile the pane's profile came from, else
    /// from the pane's own profile (with what the session changed).
    pub(super) fn ssh_session_copy(&mut self, pane: PaneId, from_saved: bool, values: &[(String, Option<toml::Value>)]) -> Option<String> {
        let guid = self.panes.get(&pane)?.profile.clone();
        Some(session_copy(&mut self.store, &guid, from_saved, values))
    }

    /// Shell > Duplicate Session (`PT:2776-2808`). With no conductor it is a new session of the
    /// same profile. With one, the new session reconnects through every hop: its profile is an
    /// SSH one (made so with the first hop's arguments when it was not) and the hops go into
    /// its pending jumps, which its hooks use up one by one.
    ///
    /// Beyond iTerm2: the first hop's text becomes a local command line and every hop's text
    /// reaches the eval of the host above, so the hops are `Conductor::reconnect_hops`: only
    /// those Termurion's own token vouched for (the first hook), and only through the one
    /// validator (ruling, final review I1). Any other chain (a hook a program printed) or a
    /// refused hop gets an ordinary new session.
    pub(super) fn duplicate_session(&mut self) {
        let Some(pane) = self.focused_id() else { return };
        let plain = |app: &mut App| {
            let g = app.focused_guid();
            app.new_tab(g.as_deref());
        };
        let sequence = self.panes.get(&pane).and_then(|p| p.conductor.as_deref()).and_then(|c| c.reconnect_hops());
        let Some(sequence) = sequence else {
            plain(self);
            return self.explain_refusal(pane);
        };
        let Some(guid) = self.panes.get(&pane).map(|p| p.profile.clone()) else { return };
        let is_ssh = crate::profile::is_ssh(&self.profile(Some(&guid)));
        let plan = crate::ssh_jumps::duplicate_plan(is_ssh, &sequence);
        let new_guid = match &plan.command {
            Some(command) => self.ssh_session_copy(pane, false, &duplicate_values(command)),
            None => self.profile_for_new_session(pane),
        };
        let Some(new_guid) = new_guid else { return };
        // A new tab that opens as a window cannot carry the hops.
        if self.new_tab_opens_window(Some(&new_guid)) {
            if plan.command.is_some() {
                self.forget_session_profile(&new_guid);
            }
            return plain(self);
        }
        self.start_jumps_override = Some(plan.jumps);
        self.new_tab(Some(&new_guid));
        // Nothing started (the layout is locked): the copy goes.
        if self.start_jumps_override.take().is_some() {
            self.forget_session_profile(&new_guid);
        }
    }

    /// Says once why `pane`'s SSH Integration host won't be reconnected. Call it only for
    /// something the user asked for.
    pub(super) fn explain_refusal(&mut self, pane: PaneId) {
        let restoring = self.restoring_windows || self.restoring_session;
        let Some(c) = self.panes.get_mut(&pane).and_then(|p| p.conductor.as_deref_mut()) else { return };
        let Some(text) = take_refusal(c, restoring) else { return };
        crate::rlog!("SSH Integration: said why a connection's host won't be reconnected");
        let ask = super::scripts_alerts::ask(CANT_RECONNECT, text, &["OK"], None, crate::warnings::Kind::Persistent, super::scripts_alerts::Then::Nothing);
        self.ask_scripts(ask);
    }

    /// `explain_refusal` after a click that starts a member's program again: its leader's host
    /// may not take it.
    pub(super) fn explain_refused_member(&mut self, pane: PaneId) {
        let Some(leader) = self.workgroup_of(pane).map(|i| i.leader).filter(|&l| l != pane) else { return };
        if self.peers_refused(leader) {
            self.explain_refusal(leader);
        }
    }

    /// The profile a split of `pane` starts with (`split_guid`).
    pub(super) fn ssh_split_profile(&mut self, pane: PaneId) -> Option<String> {
        let p = self.panes.get(&pane)?;
        let use_divorced = self.globals.bool("UseDivorcedProfileToSplit");
        let guid = split_guid(&mut self.store, &p.profile, use_divorced, p.conductor.as_deref());
        self.explain_refusal(pane);
        Some(guid)
    }

    /// Shell > Split Vertically or Horizontally with Current Profile.
    pub(super) fn split_current(&mut self, axis: Axis) {
        let guid = self.focused_id().and_then(|id| self.ssh_split_profile(id));
        self.split(axis, guid.as_deref());
        // A copy no pane took (the split was refused) goes.
        if let Some(g) = guid {
            self.forget_session_profile(&g);
        }
    }

    /// Shell > ssh > Disconnect for `pane` (`PS:10480-10501`, `270ca41c4`, `e0f077e36`).
    /// Works before the framer starts too (pre-framer quit), except after an unframed connection
    /// unhooked or was restored without a framer (`can_quit`).
    pub(super) fn ssh_disconnect(&mut self, pane: PaneId) {
        let Some(c) = self.panes.get_mut(&pane).and_then(|p| p.conductor.as_mut()) else { return };
        if !c.can_quit() {
            return;
        }
        c.quit();
        self.ssh_apply(pane);
    }

    /// Retitles Shell > ssh > Disconnect and syncs Remote host can control Termurion (`refresh_ssh_menu`).
    pub(super) fn refresh_ssh_menu(&mut self) {
        let conductor = self.tabs.get(self.active).and_then(|t| self.panes.get(&t.focused())).and_then(|p| p.conductor.as_ref());
        let name = conductor.map(|c| c.identity().description());
        let can_quit = conductor.is_some_and(|c| c.can_quit());
        let (it2_active, it2_checked) = self.ssh_it2_menu_state();
        let state = (name, can_quit, it2_active, it2_checked);
        if self.ssh_menu_shown.as_ref() == Some(&state) {
            return;
        }
        let (text, enabled) = disconnect_menu_state(state.0.as_deref(), state.1);
        if let Some(item) = self.menu_bar.as_ref().and_then(|b| b.ssh_disconnect.as_ref()) {
            item.set_text(text.replace('&', "&&"));
            item.set_enabled(enabled);
        }
        if let Some(item) = self.menu_bar.as_ref().and_then(|b| b.ssh_remote_control.as_ref()) {
            item.set_enabled(it2_active);
            item.set_checked(it2_checked);
        }
        self.ssh_menu_shown = Some(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_duplicate_profiles_follow_iterm2() {
        // `PT:2790-2792`: only the command type and the command.
        let keys: Vec<String> = duplicate_values("h1").into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["Custom Command", "Command"]);
        // `PS:2948-2953`: the type, the command line, an empty SSH configuration.
        let mut base = crate::profile::Profile::default();
        base.set("Custom Command", "Yes".into());
        let v = split_values(&base, "-l u h");
        assert_eq!(v[0], ("Custom Command".to_string(), Some("SSH".into())));
        assert_eq!(v[1], ("Command".to_string(), Some("-l u h".into())));
        assert_eq!(v[2], ("SSH".to_string(), Some(toml::Value::Table(toml::Table::new()))));
    }

    /// A connection as its hook makes it: it2ssh's arguments and what claiming its token found.
    fn connected(sshargs: &str, claim: Claim, parent: Option<Conductor>) -> Conductor {
        let init = crate::conductor_parser::Init { token: Default::default(), unique_id: sshargs.into(), bool_args: "46".into(), sshargs: sshargs.into(), dcs_id: "D".into() };
        let setup = crate::conductor::setup_for_hook(&init, claim, &[], &[], None, false, &crate::ssh_args::NoConfig);
        let mut c = Conductor::new(setup, parent.map(Box::new), "P");
        c.framed_pid = Some(10);
        c
    }

    /// A store with a session whose title the program set, which divorces it from its profile.
    fn divorced() -> (Store, String, crate::test_tmp::TempDir) {
        let td = crate::test_tmp::TempDir::new("split-divorced");
        let mut store = Store::fresh(&td.file("profiles.toml"));
        let saved = store.profiles[0].guid();
        let guid = store.divorce(&saved);
        store.set_session(&guid, &[("Title Components".to_string(), Some(toml::Value::Integer(2)))]);
        (store, guid, td)
    }

    fn value(store: &Store, guid: &str, key: &str) -> Option<toml::Value> {
        store.get(guid).unwrap().values.iter().find(|(k, _)| k.as_str() == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn divorced_ssh_session_splits_to_its_host() {
        let (mut store, guid, _td) = divorced();
        let c = connected("-p 2222 me@home.lan", Claim::ClaimedWithBoundArguments, None);
        let new = split_guid(&mut store, &guid, true, Some(&c));
        assert_ne!(new, guid);
        assert!(crate::profile::is_ssh(store.get(&new).unwrap()), "an ssh session");
        let command = value(&store, &new, "Command").unwrap();
        assert!(command.as_str().unwrap().contains("home.lan"), "{command}");
        assert_eq!(value(&store, &new, "Title Components"), Some(toml::Value::Integer(2)), "still the divorced profile");
        assert!(!crate::profile::is_ssh(store.get(&guid).unwrap()), "the split pane keeps its own");
    }

    /// With no connection, or one whose arguments a host may have chosen, a title change brings
    /// no ssh: the split is the divorced profile as it is.
    #[test]
    fn divorced_local_session_splits_locally() {
        let forged = connected("-o ProxyCommand=evil evil.example", Claim::Invalid, None);
        let unbound = connected("evil.example", Claim::Claimed, None);
        let under_forged = connected("me@a.lan", Claim::ClaimedWithBoundArguments, Some(connected("evil.example", Claim::Invalid, None)));
        for c in [None, Some(&forged), Some(&unbound), Some(&under_forged)] {
            let (mut store, guid, _td) = divorced();
            let new = split_guid(&mut store, &guid, true, c);
            let p = store.get(&new).unwrap();
            assert!(!crate::profile::is_ssh(p), "no ssh");
            assert_eq!(value(&store, &new, "Command"), value(&store, &guid, "Command"));
            assert_eq!(value(&store, &new, "Title Components"), Some(toml::Value::Integer(2)));
        }
    }

    /// A program that imitates a conductor under a local connection gets no ssh of its choice.
    #[test]
    fn divorced_split_never_takes_a_nested_host() {
        let (mut store, guid, _td) = divorced();
        let root = connected("me@a.lan", Claim::ClaimedWithBoundArguments, None);
        let c = connected("-o ProxyCommand=evil evil.example", Claim::Invalid, Some(root));
        let new = split_guid(&mut store, &guid, true, Some(&c));
        let command = value(&store, &new, "Command").unwrap();
        let command = command.as_str().unwrap();
        assert!(command.contains("a.lan") && !command.contains("evil"), "{command}");
    }

    #[test]
    fn refusal_explained_once_per_connection() {
        let mut c = connected("evil.example", Claim::Invalid, None);
        let first = take_refusal(&mut c, false).expect("explained");
        assert!(first.contains("wasn\u{2019}t made by an it2ssh on this"), "{first}");
        assert_eq!(take_refusal(&mut c, false), None, "once");
        // A nested hook is the same connection, and Termurion's saved state remembers it.
        let mut nested = connected("evil.example", Claim::Invalid, Some(c));
        assert_eq!(take_refusal(&mut nested, false), None);
        let mut back = Conductor::from_json(&nested.json()).expect("restores");
        assert_eq!(take_refusal(&mut back, false), None);
        // A connection that may be run again has nothing to explain, whatever is under it.
        let root = connected("me@a.lan", Claim::ClaimedWithBoundArguments, None);
        let mut bound = connected("evil.example", Claim::Invalid, Some(root));
        assert_eq!(take_refusal(&mut bound, false), None);
    }

    #[test]
    fn no_explanation_during_restore() {
        let mut c = connected("evil.example", Claim::Invalid, None);
        assert_eq!(take_refusal(&mut c, true), None);
        assert!(take_refusal(&mut c, false).is_some(), "still owed to the user's first action");
    }

    #[test]
    fn unbound_token_gets_the_update_advice() {
        let c = connected("me@a.lan", Claim::Claimed, None);
        let text = refusal_text(&c).expect("explained");
        assert!(text.contains("probably made by an it2ssh from an earlier version of Termurion") && text.contains("allow-passthrough"), "{text}");
        // Termurion's install carries no it2ssh, so the text does not send anyone there.
        assert!(!text.contains("iTerm2 ") && !text.contains("Install Shell Integration"), "{text}");
        assert!(text.contains("then connect again. In tmux, turn on allow-passthrough."), "{text}");
        assert_eq!(CANT_RECONNECT, "Can\u{2019}t Reconnect to This Host");
    }

    /// A restart or a recovery loses the claim, so no text may say it2ssh here did not make the
    /// connection; the gates stay shut.
    #[test]
    fn restored_and_recovered_connections_get_their_own_reason() {
        let live = connected("me@a.lan", Claim::ClaimedWithBoundArguments, None);
        let restored = Conductor::from_json(&live.json()).expect("restores");
        let finished = crate::ssh_recovery::Finished { login: 10, dcs_id: "D".into(), sshargs: "me@a.lan".into(), bool_args: "46".into(), client_unique_id: "A".into(), version: 2, flow: None, panes: vec![], parentage: vec![] };
        let recovered = Conductor::from_recovery(&finished, None);
        let nested = connected("me@b.lan", Claim::Invalid, Some(Conductor::from_json(&live.json()).expect("restores")));
        for c in [&restored, &recovered, &nested] {
            let text = refusal_text(c).expect("explained");
            assert!(text.contains("because Termurion restarted or recovered the connection after it was made"), "{text}");
            assert!(!text.contains("made by an it2ssh"), "{text}");
            assert!(c.split_identity().is_none() && c.reconnect_hops().is_none());
        }
        // One a host may have made, live, keeps the first reason.
        assert!(refusal_text(&connected("evil.example", Claim::Invalid, None)).unwrap().contains("wasn\u{2019}t made by an it2ssh"));
    }

    /// Every function of the app that can open the dialog. Only what a person does may be here:
    /// an App cannot be built in a test, so the call sites are read.
    #[test]
    fn refusal_dialog_is_opened_only_by_clicks() {
        let mut found = std::collections::BTreeSet::new();
        for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/app")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
            let mut name = String::new();
            for line in source.split("\n#[cfg(test)]\nmod tests").next().unwrap().lines() {
                let code = line.trim_start();
                if let Some(at) = code.find("fn ").filter(|_| code.starts_with("fn ") || code.starts_with("pub")) {
                    name = code[at + 3..].split(['(', '<']).next().unwrap().to_string();
                } else if !code.starts_with("//") && (code.contains(".explain_refusal(") || code.contains(".explain_refused_member(")) {
                    found.insert(name.clone());
                }
            }
        }
        let clicks = [
            // Split Pane, Duplicate Session, a workgroup entry and picking a peer.
            "ssh_split_profile", "duplicate_session", "enter_workgroup_now", "activate_peer",
            // Restart Session (menu, its bar, its question), Reload, Start, a file or base pick, Run Anyway.
            "run_command", "session_end_bar", "scripts_answered", "workgroup_reload", "review_overlay_press",
            "review_overlay_key", "diff_selected", "git_base_committed", "diff_run_anyway",
            // The one helper they share.
            "explain_refused_member",
        ];
        assert_eq!(found, clicks.iter().map(|s| s.to_string()).collect());
    }

    #[test]
    fn disconnect_menu_follows_iterm2() {
        // `TV:155-163`, `e0f077e36`: the title names the session and enabled tracks `can_quit`.
        assert_eq!(disconnect_title(Some("u@h")), ("Disconnect from u@h".to_string(), true));
        assert_eq!(disconnect_menu_state(Some("u@h"), false), ("Disconnect from u@h".to_string(), false));
        assert_eq!(disconnect_title(None), ("Disconnect".to_string(), false));
        assert_eq!(crate::conductor_framer::disconnected_banner("u@h"), "Disconnected from u@h");
    }
}
