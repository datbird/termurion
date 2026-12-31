//! Entering and exiting a workgroup (milestone 13y1, Task 3): the live instances, spawning the
//! members, tearing them down, Shell > Workgroups and the close warning. The pure side is
//! `workgroup_run`.
//!
//! Citations: `WC` `iTermWorkgroupController.swift`, `WI` `iTermWorkgroupInstance.swift`, `WSS`
//! `WorkgroupSessionSpawner.swift` under `~/gitrepos/iterm2-ref/sources/Workgroups`.

use super::*;
use crate::workgroup::{Mode, SessionConfig, Workgroup};
use crate::workgroup_peers as peers;
use crate::workgroup_run::{self as run, Mechanism, SpawnStep};
use std::collections::BTreeMap;

enum RemotePeerLaunch {
    FramerPane(PaneId),
    SshJumps {
        ssh_guid: String,
        jumps: Vec<crate::ssh_jumps::Reconnection>,
    },
    Refused,
}

/// iTerm2's error for a member it will not start (`PTYSession.swift`, 47098c584).
const PEER_HOST_UNREACHABLE: &str = if cfg!(target_os = "macos") {
    "This session\u{2019}s SSH connection wasn\u{2019}t made by it2ssh on this Mac, so Termurion can\u{2019}t open another session on its host."
} else {
    "This session\u{2019}s SSH connection wasn\u{2019}t made by it2ssh on this computer, so Termurion can\u{2019}t open another session on its host."
};

/// Live instances at most (a hostile host printing a trigger's text after every exit cannot fan
/// out sessions without end, P3).
pub(super) const MAX_INSTANCES: usize = 8;
/// A trigger enters one workgroup per session this often at most (P3).
const TRIGGER_GAP: Duration = Duration::from_secs(5);

/// A trigger's request, held until the trigger pass is over (iTerm2's callback scheduler: entering
/// spawns sessions, which must not happen inside the pass that matched the output).
#[derive(Clone, Debug, PartialEq)]
pub(super) enum TriggerWork {
    /// Enter Workgroup: the stored parameter (empty: the first workgroup by name).
    Enter(String),
    /// Exit Workgroup, leader-only or from any member.
    Exit(bool),
    /// A browser trigger's Enter Workgroup (page text, never the person's consent): the same queue,
    /// dedupe, declined and restoring guards as the terminal trigger, entered as `BrowserTrigger`.
    EnterBrowser(String),
    /// A browser trigger's Exit Workgroup (`XWB`: no leader-only option).
    ExitBrowser,
}

/// Requests held at most (a trigger's text printed in a loop cannot grow the queue).
const MAX_TRIGGER_QUEUE: usize = 16;

/// Live bound browser member (`WorkgroupBrowserURLBinding`).
pub(super) struct BoundBrowser {
    pub member_id: String,
    pub binding: crate::workgroup::BrowserUrlBinding,
}

/// One entered workgroup.
pub(super) struct Instance {
    pub id: String,
    pub workgroup: Workgroup,
    pub leader: PaneId,
    /// Config id and its session: the root first (the leader), then its peers; None is a peer that
    /// has not started (a Diff or Code Review peer waits, Tasks 6 and 7). A peer lives in
    /// `App.panes` with `Pane.workgroup` set and in no layout; it is never in `App.buried` (B2).
    pub peers: Vec<(String, Option<PaneId>)>,
    /// The config id of the member shown in the leader's place (`activate_peer` swaps it).
    pub active: String,
    /// Splits and tabs, in the order they started.
    pub non_peers: Vec<(String, PaneId)>,
    /// The workgroup-wide base ref (Task 6), code review model, and who started the entry (Task 10).
    pub git_base: String,
    pub code_review_model: String,
    pub provenance: String,
    /// The leader's name before the root's display name replaced it.
    pub leader_title: Option<String>,
    /// The entry tab's group before the workgroup's: Some(None) was no group.
    pub group_before: Option<Option<crate::tab_groups::TabGroup>>,
    pub torn_down: bool,
    /// When it was entered, counting from 1 (`Instances::add` sets it): the Cockpit lists instances in this order.
    pub seq: u64,
    /// AI Usage items' reports and runs, by item key (Task 5); dropped with the instance.
    pub usage: HashMap<String, super::workgroup_toolbar_ui::UsageSlot>,
    /// Every command the person answered for or owns (`run::approved`): the only commands a runner starts.
    pub approved: run::Approved,
    /// The git poller, the changed-file lists and the Diff members' deferred launches (Task 6); None
    /// when no member is in Diff mode and no item needs git (`WI:930-960`).
    pub git: Option<super::workgroup_git_app::GitSide>,
    /// Code Review members' overlays, one-shot prompts and temp files (Task 7).
    pub review: super::code_review_app::ReviewSide,
    /// Browser members whose URL is a user-variable template, keyed by pane.
    pub browser_bindings: HashMap<PaneId, BoundBrowser>,
    /// Variables set by `--peer-name` on members not yet spawned, keyed by config id.
    pub pending_variables: HashMap<String, Vec<(String, serde_json::Value)>>,
    /// Active agent conversation reported for the leader, if any.
    pub leader_conversation_id: Option<String>,
    /// Gateway owning this instance when its leader is a tmux Integration pane.
    pub tmux_gateway: Option<PaneId>,
    /// True when another tmux client ended this instance on the server.
    pub tmux_ended_elsewhere: bool,
}

impl Instance {
    /// The pane of the member `config` (None for a peer that has not started).
    pub fn pane_of(&self, config: &str) -> Option<PaneId> {
        self.peers.iter().find(|(c, _)| c == config).and_then(|(_, p)| *p)
    }

    /// The config id `pane` is a peer-group member as.
    pub fn config_of(&self, pane: PaneId) -> Option<&str> {
        self.peers.iter().find(|(_, p)| *p == Some(pane)).map(|(c, _)| c.as_str())
    }

    /// Whether member `config` started (a peer with a pane, or a split or tab).
    pub fn members_of(&self, config: &str) -> bool {
        self.peers.iter().any(|(k, p)| k == config && p.is_some()) || self.non_peers.iter().any(|(k, _)| k == config)
    }

    /// The peer-switch shortcut of the peer `pane` is (Session Status, `ToolStatus.peerSwitchShortcutLabel`);
    /// None for a pane that is no peer of this group, or a peer with no shortcut.
    pub fn switch_label_of(&self, pane: PaneId) -> Option<String> {
        peers::switch_label(&self.workgroup, self.config_of(pane)?)
    }

    /// The pane shown in the group's slot now.
    pub fn shown_pane(&self) -> Option<PaneId> {
        self.pane_of(&self.active)
    }

    /// Every live member's pane, the leader first, each once.
    pub fn members(&self) -> Vec<PaneId> {
        let mut out = vec![self.leader];
        for p in self.peers.iter().filter_map(|(_, p)| *p).chain(self.non_peers.iter().map(|(_, p)| *p)) {
            if !out.contains(&p) {
                out.push(p);
            }
        }
        out
    }

    /// Distinct configured display names of live members, for error messages.
    pub fn live_member_names(&self) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for (config_id, _) in self.member_panes() {
            if let Some(name) = self.workgroup.session(&config_id).map(|c| &c.display_name).filter(|n| !n.is_empty())
                && seen.insert(name.clone())
            {
                out.push(name.clone());
            }
        }
        out
    }

    pub fn install_browser_binding(
        &mut self,
        pane: PaneId,
        cfg: &SessionConfig,
        is_browser_pane: bool,
        api_vars: &mut crate::api_vars::Store,
        globals: &mut crate::globals::Globals,
        navigations: &mut Vec<(PaneId, String)>,
    ) -> bool {
        self.browser_bindings.remove(&pane);
        let member_id = cfg.unique_identifier.clone();
        if is_browser_pane
            && let Some(binding) = crate::workgroup::BrowserUrlBinding::new(&cfg.url_string, &|p| lookup_user_var(api_vars, pane, p))
        {
            self.browser_bindings.insert(pane, BoundBrowser { member_id: member_id.clone(), binding });
        }
        let mut memory_changed = false;
        let pending = self.pending_variables.remove(&member_id).unwrap_or_default();
        let had_pending = !pending.is_empty();
        if had_pending {
            if let Some(b) = self.browser_bindings.get_mut(&pane) {
                b.binding.set_restoring(true);
            }
            for (var, val) in pending {
                let _ = api_vars.set_user(crate::api_vars::Scope::Session, &pane.to_string(), &var, val);
            }
            if let Some(b) = self.browser_bindings.get_mut(&pane) {
                b.binding.set_restoring(false);
            }
            memory_changed |= self.notify_browser_var_changed(pane, is_browser_pane, api_vars, globals, navigations);
        }
        let needs_restore = self.browser_bindings.get(&pane).is_some_and(|b| !b.binding.has_page(&|p| lookup_user_var(api_vars, pane, p)));
        if !had_pending && needs_restore
            && let Some(conv) = self.leader_conversation_id.clone()
            && let Some(values) = crate::workgroup::browser_memory_values(globals, &conv, &member_id)
        {
            memory_changed |= self.restore_browser_page(pane, &values, is_browser_pane, api_vars, globals, navigations);
        }
        memory_changed
    }

    pub fn notify_browser_var_changed(
        &mut self,
        pane: PaneId,
        is_browser_pane: bool,
        api_vars: &crate::api_vars::Store,
        globals: &mut crate::globals::Globals,
        navigations: &mut Vec<(PaneId, String)>,
    ) -> bool {
        if !is_browser_pane {
            return false;
        }
        let Some(bound) = self.browser_bindings.get_mut(&pane) else { return false };
        let Some(url) = bound.binding.candidate_navigation(&|p| lookup_user_var(api_vars, pane, p)) else {
            return false;
        };
        navigations.push((pane, url.clone()));
        bound.binding.mark_applied(url);
        if let Some(conv) = &self.leader_conversation_id
            && let Some(values) = bound.binding.values(&|p| lookup_user_var(api_vars, pane, p))
        {
            return crate::workgroup::record_browser_memory(globals, &values, conv, &bound.member_id);
        }
        false
    }

    pub fn restore_browser_page(
        &mut self,
        pane: PaneId,
        values: &BTreeMap<String, String>,
        is_browser_pane: bool,
        api_vars: &mut crate::api_vars::Store,
        globals: &mut crate::globals::Globals,
        navigations: &mut Vec<(PaneId, String)>,
    ) -> bool {
        let paths = {
            let Some(bound) = self.browser_bindings.get(&pane) else { return false };
            let paths = bound.binding.variable_paths();
            if !paths.iter().all(|p| values.contains_key(p)) || bound.binding.template().evaluate(|p| values.get(p).cloned()).is_none() {
                return false;
            }
            paths
        };
        if let Some(bound) = self.browser_bindings.get_mut(&pane) {
            bound.binding.set_restoring(true);
        }
        for path in paths {
            if let Some(v) = values.get(&path) {
                let _ = api_vars.set_user(crate::api_vars::Scope::Session, &pane.to_string(), &path, serde_json::Value::String(v.clone()));
            }
        }
        if let Some(bound) = self.browser_bindings.get_mut(&pane) {
            bound.binding.set_restoring(false);
        }
        self.notify_browser_var_changed(pane, is_browser_pane, api_vars, globals, navigations)
    }

    pub fn set_member_variable(
        &mut self,
        name: &str,
        variable: &str,
        value: serde_json::Value,
        is_browser: &dyn Fn(PaneId) -> bool,
        starting_is_browser: &dyn Fn(&SessionConfig) -> bool,
        api_vars: &mut crate::api_vars::Store,
        globals: &mut crate::globals::Globals,
        navigations: &mut Vec<(PaneId, String)>,
    ) -> Result<(usize, usize, usize, Vec<PaneId>, bool), String> {
        let want = name.to_lowercase();
        let mut set = 0usize;
        let mut failed = 0usize;
        let mut pending = 0usize;
        let mut changed_panes = Vec::new();
        let mut memory_changed = false;

        let live: Vec<PaneId> = self
            .member_panes()
            .into_iter()
            .filter_map(|(config_id, pane)| {
                let cfg = self.workgroup.session(&config_id)?;
                (!cfg.display_name.is_empty() && cfg.display_name.to_lowercase() == want).then_some(pane)
            })
            .collect();

        let root_id = self.workgroup.root().map(|r| r.unique_identifier.as_str()).unwrap_or("");
        let pending_ids: Vec<String> = self
            .workgroup
            .sessions
            .iter()
            .filter(|cfg| {
                cfg.unique_identifier != root_id
                    && !cfg.display_name.is_empty()
                    && cfg.display_name.to_lowercase() == want
                    && !self.members_of(&cfg.unique_identifier)
                    && self.peers.iter().any(|(id, slot)| id == &cfg.unique_identifier && slot.is_none())
            })
            .map(|cfg| cfg.unique_identifier.clone())
            .collect();

        // A page that is only this variable would ignore a value that is no web address:
        // refuse it before anything is set. A live member is judged by the binding it has,
        // one still starting by its configured URL.
        let live_follows = live.iter().any(|p| {
            self.browser_bindings.get(p).is_some_and(|b| matches!(b.binding.template().pieces.as_slice(), [crate::workgroup::UrlPiece::Variable(v)] if v == variable))
        });
        let starting_follows = pending_ids.iter().filter_map(|id| self.workgroup.session(id)).any(|cfg| {
            crate::workgroup::BrowserUrlBinding::sole_variable(&cfg.url_string).as_deref() == Some(variable) && starting_is_browser(cfg)
        });
        if live_follows || starting_follows {
            let refusal = match &value {
                serde_json::Value::Null => None,
                serde_json::Value::String(s) => crate::workgroup::browser_url_refusal(s),
                other => crate::workgroup::browser_url_refusal(&other.to_string()),
            };
            if let Some(why) = refusal {
                return Err(why);
            }
        }

        for pane in live {
            if api_vars.set_user(crate::api_vars::Scope::Session, &pane.to_string(), variable, value.clone()).is_ok() {
                set += 1;
                changed_panes.push(pane);
                memory_changed |= self.notify_browser_var_changed(pane, is_browser(pane), api_vars, globals, navigations);
            } else {
                failed += 1;
            }
        }

        for id in pending_ids {
            let list = self.pending_variables.entry(id).or_default();
            list.retain(|(n, _)| n != variable);
            list.push((variable.to_string(), value.clone()));
            pending += 1;
        }
        Ok((set, failed, pending, changed_panes, memory_changed))
    }

    pub fn agent_conversation_did_start(
        &mut self,
        is_browser: &dyn Fn(PaneId) -> bool,
        api_vars: &mut crate::api_vars::Store,
        globals: &mut crate::globals::Globals,
        navigations: &mut Vec<(PaneId, String)>,
    ) -> bool {
        let Some(conv) = self.leader_conversation_id.clone() else { return false };
        let bound: Vec<(PaneId, String)> = self.browser_bindings.iter().map(|(p, b)| (*p, b.member_id.clone())).collect();
        let mut memory_changed = false;
        for (pane, member_id) in bound {
            if let Some(values) = crate::workgroup::browser_memory_values(globals, &conv, &member_id) {
                memory_changed |= self.restore_browser_page(pane, &values, is_browser(pane), api_vars, globals, navigations);
            } else if let Some(values) = self.browser_bindings.get(&pane).and_then(|b| b.binding.values(&|p| lookup_user_var(api_vars, pane, p))) {
                memory_changed |= crate::workgroup::record_browser_memory(globals, &values, &conv, &member_id);
            }
        }
        memory_changed
    }
}

fn lookup_user_var(store: &crate::api_vars::Store, pane: PaneId, path: &str) -> Option<String> {
    let key = path.strip_prefix("user.")?;
    store
        .user(crate::api_vars::Scope::Session, &pane.to_string())
        .get(key)
        .filter(|v| !v.is_null())
        .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
}

/// The live instances by id, and what the next tick closes.
#[derive(Default)]
pub(super) struct Instances {
    map: BTreeMap<String, Instance>,
    /// Instances entered so far (`Instance::seq`).
    entered: u64,
    /// Members a teardown ends; closed on the next tick (the leader's own close must finish first,
    /// `WI:deferredClose`), by `tick_workgroups`.
    to_close: Vec<PaneId>,
    /// When a trigger last entered a workgroup on a session.
    recent: HashMap<PaneId, Instant>,
    /// Trigger requests to run after the pass (Task 8), each session and request once.
    trigger_due: Vec<(PaneId, TriggerWork)>,
    /// The one open pulldown (changed files, recent bases, review models) and the active toolbar text fields.
    pub(super) menu: Option<super::workgroup_git_app::OpenMenu>,
    pub(super) base_edit: Option<super::workgroup_git_app::BaseEdit>,
    pub(super) model_menu: Option<super::code_review_app::ModelMenu>,
    pub(super) model_edit: Option<super::code_review_app::ModelEdit>,
    pub(super) tip_hover: Option<String>,
    /// The Code Review prompt manager and name sheet (egui windows) and the open Prompts pulldown.
    pub(super) review: super::code_review_app::ReviewWindows,
    /// The anchors a restore brought back, until each is adopted (Task 9).
    pub(super) restoring: super::workgroup_restore_app::Restoring,
    /// Agent conversation reported per session before or during a workgroup.
    conversations: HashMap<PaneId, String>,
}

impl Instances {
    pub fn get(&self, id: &str) -> Option<&Instance> {
        self.map.get(id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Instance> {
        self.map.get_mut(id)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Instance> {
        self.map.values_mut()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn values(&self) -> impl Iterator<Item = &Instance> {
        self.map.values()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.map.contains_key(id)
    }

    /// The base of the instance `pane` leads: iTerm2's session variable gitBase, on the leader only.
    pub fn git_base_of_leader(&self, pane: PaneId) -> Option<&str> {
        self.map.values().find(|i| i.leader == pane).map(|i| i.git_base.as_str())
    }

    /// Registers an instance a restore rebuilt (its id was resolved against the live ones).
    pub fn add(&mut self, mut inst: Instance) {
        self.entered += 1;
        inst.seq = self.entered;
        self.map.insert(inst.id.clone(), inst);
    }

    /// The live instances in the order they were entered (`allInstances`).
    pub fn in_order(&self) -> Vec<&Instance> {
        let mut all: Vec<&Instance> = self.map.values().collect();
        all.sort_by_key(|i| i.seq);
        all
    }

    /// Queues a pane the next tick closes.
    pub fn close_later(&mut self, pane: PaneId) {
        if !self.to_close.contains(&pane) {
            self.to_close.push(pane);
        }
    }

    pub fn conversation_for(&self, pane: PaneId) -> Option<&str> {
        self.conversations.get(&pane).map(String::as_str)
    }

    pub fn forget_pane(&mut self, pane: PaneId) {
        self.conversations.remove(&pane);
    }
}

/// What restarting a member starts.
pub(super) enum MemberLaunch {
    NotMember,
    Refused,
    Run { command: Option<String>, env: Vec<String> },
}

/// What starting one member did.
enum Made {
    Pane(PaneId),
    /// Not started, with its reason already shown (a refused profile or command).
    Skipped,
    /// Could not start: the entry is abandoned.
    Failed,
}

/// What starting a browser member does: on platforms with an embedded browser, starts it
/// (failing entry if it cannot start); on platforms without one (`!platform::browser::available()`),
/// falls back to a stand-in pane without returning `Made::Failed` for the workgroup.
fn browser_member_outcome(available: Result<(), String>, start: impl FnOnce(Option<&str>) -> Option<PaneId>) -> Made {
    match available {
        Ok(()) => start(None).map_or(Made::Failed, Made::Pane),
        Err(why) => start(Some(&why)).map_or(Made::Skipped, Made::Pane),
    }
}

/// Where a member goes.
enum Place {
    Peer,
    Split { parent: PaneId, vertical: bool, before: bool, fraction: f64 },
    Tab,
}

/// Classifies a workgroup leader pane (`WorkgroupPeerStartingDirectory.LeaderKind`).
pub(super) fn leader_kind_of(
    leader: Option<&Pane>,
    framing: bool,
    gw_local: impl FnOnce(PaneId) -> bool,
    runs_on_remote_host: bool,
) -> run::LeaderKind {
    let gw = leader.and_then(|p| p.tmux_io()).map(|io| io.gateway);
    let is_tmux_client = gw.is_some();
    // Non-tmux SSH Integration leaders always belong to their remote host, even in `diff` or
    // fallback branches where `runs_on_remote_host` is false; outside peers of a remote tmux
    // server remain `TmuxOtherServer` -> `HomeDirectory`.
    let has_remote_host = runs_on_remote_host || (!is_tmux_client && framing);
    let tmux_server_known_to_be_local = gw.is_some_and(gw_local);
    run::WorkgroupPeerStartingDirectory::leader_kind(has_remote_host, is_tmux_client, tmux_server_known_to_be_local)
}

impl App {
    /// The instance a session belongs to.
    pub(super) fn workgroup_of(&self, pane: PaneId) -> Option<&Instance> {
        self.workgroups.get(self.panes.get(&pane)?.workgroup.as_deref()?)
    }

    /// (instance id, its workgroup id, `pane` is its leader), the form `run::disposition` takes.
    fn workgroup_facts(&self, pane: PaneId) -> Option<(String, String, bool)> {
        self.workgroup_of(pane).map(|i| (i.id.clone(), i.workgroup.unique_identifier.clone(), i.leader == pane))
    }

    /// Whether `pane` is a tmux Integration pane whose server is older than tmux 3.2 (or psmux).
    pub(super) fn is_tmux_too_old(&self, pane: PaneId) -> bool {
        let Some(p) = self.panes.get(&pane) else { return false };
        if let Some(io) = p.tmux_io() {
            return !self.tmux.get(&io.gateway).is_some_and(|t| t.ctl.supports_subscriptions());
        }
        false
    }

    /// Enters the workgroup `id` on `pane` (`WC:enter`). An import or a trigger asks first, and the
    /// answer enters; true means the session is in the workgroup now.
    pub(super) fn enter_workgroup(&mut self, id: &str, pane: PaneId, how: Mechanism) -> bool {
        let Some(w) = self.workgroup_model.get(id).cloned() else {
            self.banners.set("workgroup", "That workgroup no longer exists.");
            return false;
        };
        let source = self.workgroup_model.source_of(id);
        let facts = self.workgroup_facts(pane);
        let tmux_too_old = self.is_tmux_too_old(pane);
        let d = run::disposition_tmux(Some(&w), facts.as_ref().map(|(i, g, l)| (i.as_str(), g.as_str(), *l)), self.is_restoring_anchor(pane), tmux_too_old);
        match d {
            run::Disposition::AlreadyEntered => return true,
            run::Disposition::Refused(r) => {
                let text = match r {
                    run::Refusal::Restoring => "This session is being restored into a workgroup.".to_string(),
                    run::Refusal::Unusable => "That workgroup has no main session.".to_string(),
                    run::Refusal::NonLeader(_) => "Exit the workgroup from its main session before entering another.".to_string(),
                    run::Refusal::TmuxTooOld => crate::workgroup::TMUX_TOO_OLD_TEXT.to_string(),
                };
                self.banners.set("workgroup", text.clone());
                if matches!(r, run::Refusal::TmuxTooOld) && matches!(how, Mechanism::Menu | Mechanism::Onboarding) {
                    self.ask_scripts(scripts_alerts::ask(
                        crate::workgroup::CANNOT_ENTER_HEADING,
                        &text,
                        &["OK"],
                        None,
                        crate::warnings::Kind::Persistent,
                        scripts_alerts::Then::Nothing,
                    ));
                }
                return false;
            }
            run::Disposition::Proceed { .. } => {}
        }
        if let Some(why) = self.entry_refusal(pane, how) {
            self.banners.set("workgroup", why);
            return false;
        }
        let profiles = |g: Option<&str>| self.member_profile_of(g);
        let approved = run::Approved::of(&w, &profiles);
        if run::needs_ask(source, how, w.sessions.len()) {
            let Some((heading, body)) = run::ask_text(&w, how, &profiles) else {
                self.banners.set("workgroup", "This workgroup's commands are too long to show in full, so it is not started. Read them in Settings > Arrangements > Workgroups and trust it there.");
                return false;
            };
            let then = scripts_alerts::Then::EnterWorkgroup { workgroup: Box::new(w), pane, how, approved };
            let ask = scripts_alerts::ask(&heading, &body, &run::ASK_LABELS, None, crate::warnings::Kind::Persistent, then);
            self.ask_scripts(ask);
            return false;
        }
        self.enter_workgroup_now(w, pane, how, approved)
    }

    /// Why this session cannot enter a workgroup now (P6, P3): the standing refusals, then a trigger's
    /// own gap.
    fn entry_refusal(&mut self, pane: PaneId, how: Mechanism) -> Option<String> {
        if let Some(why) = self.standing_refusal(pane) {
            return Some(why);
        }
        if matches!(how, Mechanism::Trigger | Mechanism::BrowserTrigger) {
            let now = Instant::now();
            if self.workgroups.recent.get(&pane).is_some_and(|t| now.saturating_duration_since(*t) < TRIGGER_GAP) {
                return Some("A trigger entered a workgroup in this session a moment ago.".into());
            }
            self.workgroups.recent.retain(|_, t| now.saturating_duration_since(*t) < TRIGGER_GAP);
            self.workgroups.recent.insert(pane, now);
        }
        None
    }

    /// Enters `w` on `pane` without asking: the menu's own entry, or an answered question. The
    /// question carried the workgroup it showed; the saved workgroup runs only while its commands are
    /// the answered ones (`run::to_enter`).
    pub(super) fn enter_workgroup_now(&mut self, w: Workgroup, pane: PaneId, how: Mechanism, approved: run::Approved) -> bool {
        // What runs is the saved workgroup as it is now, and only when its commands are the answered ones.
        let profiles = |g: Option<&str>| self.member_profile_of(g);
        let w = match run::to_enter(&approved, &w, self.workgroup_model.get(&w.unique_identifier), &profiles) {
            Ok(w) => w,
            Err(why) => {
                self.banners.set("workgroup", why);
                return false;
            }
        };
        let facts = self.workgroup_facts(pane);
        let d = run::disposition_tmux(Some(&w), facts.as_ref().map(|(i, g, l)| (i.as_str(), g.as_str(), *l)), false, self.is_tmux_too_old(pane));
        let exit_first = match d {
            run::Disposition::AlreadyEntered => return true,
            run::Disposition::Refused(_) => return false,
            run::Disposition::Proceed { exit_first } => exit_first,
        };
        if let Some(why) = self.entry_refusal_quiet(pane) {
            self.banners.set("workgroup", why);
            return false;
        }
        if let Some(old) = exit_first {
            self.teardown_workgroup(&old, None);
        }
        if !self.enter_pane_window(pane) {
            return false;
        }
        let Some(root) = w.root().cloned() else { return false };
        let Some(entry_tab) = self.tabs.iter().position(|t| t.layout.panes().contains(&pane)) else { return false };
        let tmux_leader = self.tmux_of(pane);
        let instance_id = run::mint_instance_id();
        let mut inst = Instance {
            id: instance_id.clone(),
            workgroup: w.clone(),
            leader: pane,
            peers: vec![(root.unique_identifier.clone(), Some(pane))],
            active: root.unique_identifier.clone(),
            non_peers: Vec::new(),
            git_base: "HEAD".into(),
            code_review_model: crate::code_review::default_model_for_new_workgroups(&self.globals),
            provenance: how.provenance(&self.session_guid_of(pane)),
            leader_title: None,
            group_before: None,
            torn_down: false,
            seq: 0,
            usage: HashMap::new(),
            approved,
            git: super::workgroup_git_app::GitSide::for_workgroup(&w),
            review: Default::default(),
            browser_bindings: HashMap::new(),
            pending_variables: HashMap::new(),
            leader_conversation_id: self.workgroups.conversation_for(pane).map(str::to_string),
            tmux_gateway: tmux_leader.map(|(gw, ..)| gw),
            tmux_ended_elsewhere: false,
        };
        if let Some((gw, leader_tpane, _)) = tmux_leader {
            let Some(skeleton) = crate::workgroup::TmuxSkeleton::from_workgroup(&w) else {
                self.banners.set("workgroup", "This workgroup cannot be saved on the tmux server.");
                return false;
            };
            let Some(planned_spawns) = self.plan_tmux_workgroup_spawns(gw, leader_tpane, &w, &instance_id, &inst.approved) else {
                return false;
            };
            let record = crate::tmux_persist::WgInstanceRecord {
                version: crate::tmux_persist::WG_VERSION,
                workgroup_id: w.unique_identifier.clone(),
                git_base: inst.git_base.clone(),
                skeleton,
                code_review_model: Some(inst.code_review_model.clone()),
                unknown_fields: Default::default(),
            };
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.ctl.publish_workgroup(&instance_id, leader_tpane, &record, &mut t.gw);
            }
            for step in run::spawn_plan(&w) {
                if let SpawnStep::Peer { config } = &step {
                    inst.peers.push((config.clone(), None));
                }
            }
            self.dispatch_tmux_workgroup_spawns(gw, leader_tpane, &w, &instance_id, planned_spawns);
            self.tmux_flush(gw);
            if let Some(p) = self.panes.get_mut(&pane) {
                p.workgroup = Some(instance_id.clone());
                p.force_default_end_action = true;
            }
            crate::rlog!("workgroup entered: instance {} members {}", crate::dlog::name(&instance_id), inst.members().len());
            self.workgroups.add(inst);
            self.menus_dirty = true;
            self.relayout();
            return true;
        }
        // config id -> the pane that hosts its children
        let mut hosts: HashMap<String, PaneId> = HashMap::from([(root.unique_identifier.clone(), pane)]);
        let mut spawned_tabs: Vec<u64> = Vec::new();
        let mut failed = false;
        // No member of a leader whose host can't be reached again: it must not run here instead.
        let refused = self.peers_refused(pane);
        for step in run::spawn_plan(&w) {
            let (config, place) = match &step {
                SpawnStep::Peer { config } => (config, Place::Peer),
                SpawnStep::Split { config, parent, vertical, before, fraction } => {
                    let Some(&host) = hosts.get(parent) else { continue };
                    (config, Place::Split { parent: host, vertical: *vertical, before: *before, fraction: *fraction })
                }
                SpawnStep::Tab { config, parent } => {
                    if !hosts.contains_key(parent) {
                        continue;
                    }
                    (config, Place::Tab)
                }
            };
            let Some(cfg) = w.session(config).cloned() else { continue };
            if refused {
                // A peer stays in the switcher, so picking it can say why it is not there.
                if let SpawnStep::Peer { config } = step {
                    inst.peers.push((config, None));
                }
                continue;
            }
            // A Diff member starts idle and waits for changes; a Code Review member starts idle and waits for Start.
            match self.spawn_member(&w, &cfg, &instance_id, pane, place, entry_tab, spawned_tabs.len(), &inst.approved) {
                Made::Pane(id) => {
                    match step {
                        SpawnStep::Peer { .. } => inst.peers.push((config.clone(), Some(id))),
                        SpawnStep::Split { .. } => {
                            inst.non_peers.push((config.clone(), id));
                            hosts.insert(config.clone(), id);
                        }
                        SpawnStep::Tab { .. } => {
                            inst.non_peers.push((config.clone(), id));
                            hosts.insert(config.clone(), id);
                            if let Some(t) = self.tabs.iter().find(|t| t.layout.panes().contains(&id)) {
                                spawned_tabs.push(t.id);
                            }
                        }
                    }
                }
                Made::Skipped => {}
                Made::Failed => {
                    failed = true;
                    break;
                }
            }
        }
        // Every Diff member waits for changes before it runs (State A).
        let diffs: Vec<String> = w.sessions.iter().filter(|c| c.mode == Mode::Diff && inst.members_of(&c.unique_identifier)).map(|c| c.unique_identifier.clone()).collect();
        if let Some(git) = inst.git.as_mut() {
            for d in diffs {
                git.wait_for_changes(&d);
            }
        }
        // Every Code Review member waits behind its prompt overlay until Start (`PCR`).
        let reviews: Vec<String> = w.sessions.iter().filter(|c| c.mode == Mode::CodeReview && inst.members_of(&c.unique_identifier)).map(|c| c.unique_identifier.clone()).collect();
        if !reviews.is_empty() {
            self.review_entry_overlays(&mut inst, &reviews);
        }
        if failed {
            // A member that could not start abandons the entry; it is not registered (`WC:61-70`).
            for p in inst.members().into_iter().filter(|p| *p != pane) {
                if let Some(m) = self.panes.get_mut(&p) {
                    m.workgroup = None;
                }
                self.workgroups.to_close.push(p);
            }
            return false;
        }
        // Gather the entry tab and the spawned tabs into one group named for the workgroup.
        if !spawned_tabs.is_empty() {
            let entry_id = self.tabs[entry_tab].id;
            inst.group_before = Some(self.tabs[entry_tab].group.clone());
            let count = crate::tab_groups::groups_in_window(self.tabs.iter().map(|t| t.group.as_ref())).len();
            let group = crate::tab_groups::TabGroup { id: crate::tab_groups::fresh_id(), name: crate::inert_files::display_text(crate::workgroup::display_name(&w), 128, false), color: crate::tab_groups::next_color(count), collapsed: false, parent: None };
            for tab_id in std::iter::once(entry_id).chain(spawned_tabs) {
                if let Some(at) = self.tabs.iter().position(|t| t.id == tab_id) {
                    self.tabs[at].group = Some(group.clone());
                    self.set_tab_group(at, Some(group.id.clone()));
                }
            }
            self.group_changed();
        }
        // The leader takes the root's display name; its own is put back at exit.
        if !root.display_name.is_empty() {
            let name = crate::inert_files::display_text(&root.display_name, 128, false);
            inst.leader_title = self.panes.get(&pane).and_then(|p| self.store.get(&p.profile)).map(|p| p.name());
            self.set_session_values(pane, &[(crate::profile::NAME.to_string(), Some(toml::Value::String(name)))]);
        }
        if let Some(p) = self.panes.get_mut(&pane) {
            p.workgroup = Some(instance_id.clone());
        }
        crate::rlog!("workgroup entered: instance {} members {}", crate::dlog::name(&instance_id), inst.members().len());
        self.workgroups.add(inst);
        self.install_workgroup_browser_bindings(&instance_id);
        self.menus_dirty = true;
        self.relayout();
        // Only an entry the user asked for: never a trigger's or a restore's.
        if refused && w.sessions.len() > 1 && matches!(how, Mechanism::Menu | Mechanism::Onboarding) {
            self.explain_refusal(pane);
        }
        true
    }

    /// The refusals checked again at the answer: every standing one (each can change while the question
    /// is up); only a trigger's rate limit is not, since the first look counted it.
    fn entry_refusal_quiet(&self, pane: PaneId) -> Option<String> {
        self.standing_refusal(pane)
    }

    /// The refusals that hold whenever an entry is asked or answered (any can change while a question is
    /// up): a closed session, tmux, a replay or archive, a locked layout, the cap.
    fn standing_refusal(&self, pane: PaneId) -> Option<String> {
        let Some(p) = self.panes.get(&pane) else { return Some("That session has closed.".into()) };
        if let Some(io) = p.tmux_io()
            && !self.tmux.get(&io.gateway).is_some_and(|t| t.ctl.supports_subscriptions())
        {
            return Some(crate::workgroup::TMUX_TOO_OLD_TEXT.into());
        }
        if self.in_instant_replay() || p.archived || p.dvr.read_only {
            return Some("A workgroup cannot start in a replay or an archive.".into());
        }
        if !self.layout_allowed_quiet(crate::winmodel::LayoutOp::Split) {
            return Some("The layout is locked, so the workgroup cannot add its sessions.".into());
        }
        if self.workgroups.len() >= MAX_INSTANCES {
            return Some(format!("{MAX_INSTANCES} workgroups are running; exit one first."));
        }
        None
    }

    /// The profile a member with `guid` starts with, as `spawn_member` resolves it (a missing one is
    /// the default), for the question and the approval (`run::Profiles`, final review minor 4).
    pub(super) fn member_profile_of(&self, guid: Option<&str>) -> run::MemberProfile {
        run::MemberProfile::of(&self.profile(guid.filter(|g| self.store.get(g).is_some())))
    }

    fn session_guid_of(&self, pane: PaneId) -> String {
        self.panes.get(&pane).map(|p| p.session_guid.clone()).unwrap_or_default()
    }

    /// Starts one member beside `leader`. A peer joins no layout; a split goes beside its parent at
    /// its fraction; a tab goes after the entry tab (and the tabs this entry already added).
    #[allow(clippy::too_many_arguments)]
    fn spawn_member(&mut self, w: &Workgroup, cfg: &SessionConfig, instance_id: &str, leader: PaneId, place: Place, entry_tab: usize, added_tabs: usize, approved: &run::Approved) -> Made {
        if !approved.allows(&cfg.command) {
            self.banners.set("workgroup", "A member's command was not in the list that was shown, so it did not start.");
            return Made::Skipped;
        }
        if !run::valid_instance_id(instance_id) {
            return Made::Failed;
        }
        // A dynamic or Bonjour profile never takes part in a crowd (P4); a missing one is the default.
        let guid = cfg.profile_guid.clone().filter(|g| self.store.get(g).is_some());
        if w.sessions.len() > 1
            && let Some(p) = guid.as_deref().and_then(|g| self.store.get(g))
                && (p.bool(crate::dynamic_profiles::DYNAMIC_KEY) || self.is_bonjour_profile(p)) {
                    self.banners.set("workgroup", format!("A member was left out: its profile {} is not a saved one.", crate::inert_files::display_text(&p.name(), 64, false)));
                    return Made::Skipped;
                }
        // A Diff member has no program until git reports changes (`WI:1316-1385`).
        let diff = matches!(cfg.mode, Mode::Diff | Mode::CodeReview);
        let command = match (diff, self.plan_command(&cfg.command, "HEAD")) {
            (true, _) => None,
            (_, Ok(c)) => c,
            (_, Err(why)) => {
                self.banners.set("workgroup", why);
                return Made::Skipped;
            }
        };
        let Some(t) = self.tabs.iter().position(|t| t.layout.panes().contains(&leader)) else { return Made::Failed };
        let area = self.content_area();
        let leader_rect = self.tabs[t].layout.rect_of(leader, area, self.gap()).unwrap_or(area);
        let rect = match &place {
            Place::Peer => leader_rect,
            Place::Tab => area,
            Place::Split { parent, vertical, .. } => {
                let r = self.tabs.iter().find_map(|t| t.layout.rect_of(*parent, area, self.gap())).unwrap_or(leader_rect);
                if *vertical { Rect { w: r.w / 2.0, ..r } } else { Rect { h: r.h / 2.0, ..r } }
            }
        };
        let profile = self.profile(guid.as_deref());
        self.start_extra_env = vec![format!("ITERM_WORKGROUP_ID={instance_id}")];
        self.start_command_override = command.clone();
        (self.start_object, self.start_from) = (crate::start_dir::Object::Pane, Some(leader));
        let started = if diff {
            let id = self.start_idle_pane(rect, guid.as_deref());
            let kind = self.workgroup_leader_kind(leader, false);
            if let Some(pid) = id
                && let Some(dir) = self.workgroup_peer_start_path(leader, kind)
                && let Some(p) = self.panes.get_mut(&pid)
            {
                p.start_dir = Some(dir);
            }
            id
        } else if command.is_none() && self.is_browser_profile(&profile) {
            match self.spawn_browser_member(cfg, rect, guid.as_deref(), &profile) {
                Made::Pane(id) => Some(id),
                Made::Skipped => return Made::Skipped,
                Made::Failed => return Made::Failed,
            }
        } else if let Some(remote) = self.try_spawn_remote_peer(rect, guid.as_deref(), leader, instance_id, command.as_deref(), &cfg.command, approved) {
            match remote {
                RemotePeerLaunch::Refused => None,
                RemotePeerLaunch::FramerPane(remote_id) => Some(remote_id),
                RemotePeerLaunch::SshJumps { ssh_guid, jumps } => {
                    self.start_command_override = None;
                    self.start_jumps_override = Some(jumps);
                    self.start_dir_override = self.workgroup_peer_start_folder(leader, true);
                    self.start_tab = Some(t);
                    let id = self.start_pane(rect, Some(&ssh_guid));
                    self.start_tab = None;
                    self.start_dir_override = None;
                    if self.start_jumps_override.take().is_some() {
                        self.forget_session_profile(&ssh_guid);
                    }
                    id
                }
            }
        } else {
            self.start_dir_override = self.workgroup_peer_start_folder(leader, false);
            self.start_tab = Some(t);
            let id = self.start_pane(rect, guid.as_deref());
            self.start_tab = None;
            self.start_dir_override = None;
            id
        };
        (self.start_object, self.start_from) = (crate::start_dir::Object::Tab, None);
        self.start_command_override = None;
        self.start_extra_env.clear();
        let Some(id) = started else { return Made::Failed };
        if let Some(p) = self.panes.get_mut(&id) {
            p.workgroup = Some(instance_id.to_string());
        }
        match place {
            Place::Peer => {}
            Place::Split { parent, vertical, before, fraction } => {
                let axis = if vertical { Axis::Row } else { Axis::Column };
                let at = self.tabs.iter().position(|t| t.layout.panes().contains(&parent)).unwrap_or(t);
                if !self.tabs[at].join_at(parent, axis, id, before, fraction as f32) {
                    self.workgroups.to_close.push(id);
                    return Made::Failed;
                }
                self.tabs[at].zoomed = None;
            }
            Place::Tab => {
                let active = self.tabs.get(self.active).map(|t| t.id);
                let at = (entry_tab + 1 + added_tabs).min(self.tabs.len());
                self.tabs.insert(at, Tab::new(self.next_tab_id, Layout::new(id), id));
                self.next_tab_id += 1;
                if let Some(a) = active.and_then(|a| self.tabs.iter().position(|t| t.id == a)) {
                    self.active = a;
                }
            }
        }
        Made::Pane(id)
    }

    /// Classifies `leader` for `WorkgroupPeerStartingDirectory` (`4178cc858`).
    /// A non-tmux framing SSH Integration leader stays `SshIntegration` even when the caller
    /// checks a `diff` or fallback branch (`runs_on_remote_host == false`), while an outside
    /// peer of a remote tmux pane stays `TmuxOtherServer` -> `HomeDirectory`.
    pub(super) fn workgroup_leader_kind(&self, leader: PaneId, runs_on_remote_host: bool) -> run::LeaderKind {
        let pane = self.panes.get(&leader);
        let framing = self.pane_has_framing_conductor(leader);
        let gw_local = |gw: PaneId| self.tmux.get(&gw).is_some_and(|t| t.hs.server_pid.is_some() && t.ctl.server_local);
        leader_kind_of(pane, framing, gw_local, runs_on_remote_host)
    }

    fn workgroup_leader_local_dir(&self, leader: PaneId, kind: run::LeaderKind) -> Option<PathBuf> {
        let probe = |d: &std::path::Path| crate::start_dir::probe_ok(d, &|p| crate::localfs::is_local_dir(p));
        match kind {
            run::LeaderKind::LocalShell => {
                let pushed = self.pane_dir(leader);
                let polled = || self.panes.get(&leader).and_then(|p| p.shell_pid()).and_then(crate::jobwatch::foreground_shell_dir);
                let resolved = |p: &std::path::Path| crate::localfs::judge(p).and_then(|j| crate::localfs::canonicalize(&j)).map(|j| j.into_path_buf());
                let same = |a: &std::path::Path, b: &std::path::Path| resolved(a).zip(resolved(b)).is_some_and(|(a, b)| a == b);
                crate::start_dir::workgroup_local_dir(pushed, polled, &same, &probe)
            }
            run::LeaderKind::TmuxLocalServer => {
                let tmux_cwd = self
                    .panes
                    .get(&leader)
                    .and_then(|p| p.tmux_io())
                    .map(|io| io.info.borrow().cwd.clone())
                    .filter(|s| !s.trim().is_empty())
                    .and_then(|s| crate::profile::local_path(&s));
                tmux_cwd.filter(|d| probe(d)).or_else(|| self.pane_dir(leader).filter(|d| probe(d)))
            }
            run::LeaderKind::SshIntegration | run::LeaderKind::TmuxOtherServer => None,
        }
    }

    fn workgroup_peer_start_path(&self, leader: PaneId, kind: run::LeaderKind) -> Option<PathBuf> {
        let choice = run::WorkgroupPeerStartingDirectory::for_leader(kind);
        let home = crate::profile::home();
        let probe = |d: &std::path::Path| crate::start_dir::probe_ok(d, &|p| crate::localfs::is_local_dir(p));
        crate::start_dir::workgroup_peer_dir(choice, || self.workgroup_leader_local_dir(leader, kind), &home, &probe)
    }

    fn workgroup_peer_start_folder(&self, leader: PaneId, runs_on_remote_host: bool) -> Option<crate::arrangement::Folder> {
        let kind = self.workgroup_leader_kind(leader, runs_on_remote_host);
        match run::WorkgroupPeerStartingDirectory::for_leader(kind) {
            run::WorkgroupPeerStartingDirectory::LeadersDirectoryOnHost => None,
            run::WorkgroupPeerStartingDirectory::HomeDirectory => Some(crate::arrangement::Folder::Home),
            run::WorkgroupPeerStartingDirectory::LeadersCurrentDirectory => {
                let home = crate::profile::home();
                let probe = |d: &std::path::Path| crate::start_dir::probe_ok(d, &|p| crate::localfs::is_local_dir(p));
                let resolved = crate::start_dir::workgroup_peer_dir(
                    run::WorkgroupPeerStartingDirectory::LeadersCurrentDirectory,
                    || self.workgroup_leader_local_dir(leader, kind),
                    &home,
                    &probe,
                );
                Some(match resolved {
                    Some(d) => crate::arrangement::Folder::Forced(d.to_string_lossy().into_owned()),
                    None => crate::arrangement::Folder::Home,
                })
            }
        }
    }

    fn next_framer_pane_token() -> u64 {
        static NEXT_FRAMER_PANE_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT_FRAMER_PANE_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// Creates a `Pane::framer_pane` and sends `start_framer_pane` on the host conductor.
    #[allow(clippy::too_many_arguments)]
    fn prepare_framer_pane_and_start(
        &mut self,
        id: PaneId,
        rect: Rect,
        guid: Option<&str>,
        host_pane: PaneId,
        conductor_guid: String,
        cwd: String,
        command: String,
        instance_id: &str,
    ) -> (Pane, crate::profile::Profile) {
        let p = self.profile(guid);
        let cell = self.profile_cell(&p);
        let (cols, rows) = self.grid_size_in(rect, cell, self.pane_room_for(id, &p));
        let token = Self::next_framer_pane_token();
        let pane = Pane::framer_pane(id, host_pane, conductor_guid.clone(), token, cols, rows);
        let env = vec![
            ("ITERM_WORKGROUP_ID".to_string(), instance_id.to_string()),
            ("TERM_SESSION_ID".to_string(), format!("w0t0p{}:{}", id, conductor_guid)),
        ];
        if let Some(c) = self.panes.get_mut(&host_pane).and_then(|p| p.conductor.as_deref_mut()).and_then(|c| c.find_by_guid_mut(&conductor_guid)) {
            c.start_framer_pane(token, rows.max(1), cols.max(1), cwd, command, env);
        }
        (pane, p)
    }

    fn prepare_ssh_jumps_launch(&mut self, leader: PaneId, plan: &run::RemoteLaunchPlan) -> Option<(String, Vec<crate::ssh_jumps::Reconnection>)> {
        let jumps: Vec<crate::ssh_jumps::Reconnection> = plan
            .jumps
            .iter()
            .map(|h| crate::ssh_jumps::Reconnection {
                sshargs: h.sshargs.clone(),
                initial_directory: h.initial_directory.clone(),
                boolargs: h.boolargs.clone(),
            })
            .collect();
        let ssh_guid = self.ssh_session_copy(leader, false, &super::ssh_framer_app::duplicate_values(&plan.first_hop_arguments))?;
        Some((ssh_guid, jumps))
    }

    /// Whether `leader` is on an SSH Integration host where no peer may be made.
    pub(super) fn peers_refused(&self, leader: PaneId) -> bool {
        let conductor = self.panes.get(&leader).and_then(|p| p.conductor.as_deref());
        conductor.and_then(|c| c.innermost_framing()).is_some_and(run::peer_host_unreachable)
    }

    fn leader_remote_route(&self, leader: PaneId, cmd_str: &str) -> Option<run::PeerLaunchRoute> {
        if self.peers_refused(leader) {
            return Some(run::PeerLaunchRoute::Refused);
        }
        let (host_pane, c_guid, resyncing, dir, remote_host) = {
            let lp = self.panes.get(&leader)?;
            let c = lp.conductor.as_deref()?.innermost_framing()?;
            let dir = self.git_directory(leader).or_else(|| c.current_directory.clone());
            let rh = run::WorkgroupRemoteHost::from_conductor(c, dir.clone());
            (leader, c.guid.clone(), c.waiting_to_resync, dir, rh)
        };
        let route = run::choose_peer_route(Some((host_pane, c_guid)), remote_host.as_ref(), resyncing, dir.as_deref(), cmd_str);
        (!matches!(route, run::PeerLaunchRoute::Local)).then_some(route)
    }

    /// When `leader` runs on a remote SSH framing conductor, starts the peer on that host over
    /// `PANE_CHANNEL` (`framer.py` `pane`) or via `PeerLaunchRoute::SshJumps` replay.
    #[allow(clippy::too_many_arguments)]
    fn try_spawn_remote_peer(
        &mut self,
        rect: Rect,
        guid: Option<&str>,
        leader: PaneId,
        instance_id: &str,
        command: Option<&str>,
        raw_command: &str,
        approved: &run::Approved,
    ) -> Option<RemotePeerLaunch> {
        if !approved.allows(raw_command) {
            return None;
        }
        let cmd_str = command.unwrap_or("");
        match self.leader_remote_route(leader, cmd_str)? {
            run::PeerLaunchRoute::FramerPane { host_pane, conductor_guid, cwd, command } => {
                let id = self.next_id;
                let (pane, profile) = self.prepare_framer_pane_and_start(id, rect, guid, host_pane, conductor_guid, cwd, command, instance_id);
                self.install_pane(id, pane, &profile, false);
                self.next_id += 1;
                Some(RemotePeerLaunch::FramerPane(id))
            }
            run::PeerLaunchRoute::SshJumps(plan) => {
                self.prepare_ssh_jumps_launch(leader, &plan).map(|(ssh_guid, jumps)| RemotePeerLaunch::SshJumps { ssh_guid, jumps })
            }
            run::PeerLaunchRoute::Refused => Some(RemotePeerLaunch::Refused),
            run::PeerLaunchRoute::Local => None,
        }
    }

    /// When restarting a workgroup member whose leader runs on a remote SSH framing conductor,
    /// spawns the restarted session on that remote host (`FramerPane` or `SshJumps`).
    pub(super) fn try_restart_remote_workgroup_member(
        &mut self,
        id: PaneId,
        rect: Rect,
        guid: Option<&str>,
    ) -> Option<Result<(Pane, crate::profile::Profile), String>> {
        let (instance_id, config) = self.member_config(id)?;
        let (leader, raw_command, is_diff, approved) = {
            let inst = self.workgroups.get(&instance_id)?;
            let cfg = inst.workgroup.session(&config)?;
            (inst.leader, cfg.command.clone(), matches!(cfg.mode, Mode::Diff | Mode::CodeReview), inst.approved.clone())
        };
        if !approved.allows(&raw_command) {
            return Some(Err("That command was not in the list the workgroup was entered with.".into()));
        }
        if is_diff && self.start_command_override.is_none() {
            return None;
        }
        let cmd_str = self.start_command_override.clone().unwrap_or_default();
        match self.leader_remote_route(leader, &cmd_str)? {
            run::PeerLaunchRoute::FramerPane { host_pane, conductor_guid, cwd, command } => {
                Some(Ok(self.prepare_framer_pane_and_start(id, rect, guid, host_pane, conductor_guid, cwd, command, &instance_id)))
            }
            run::PeerLaunchRoute::SshJumps(plan) => {
                let Some((ssh_guid, jumps)) = self.prepare_ssh_jumps_launch(leader, &plan) else {
                    return Some(Err("Could not copy SSH session profile for remote restart.".into()));
                };
                let prev_override = self.start_command_override.take();
                self.start_jumps_override = Some(jumps);
                let res = self.spawn_pane(id, rect, Some(&ssh_guid), None);
                if self.start_jumps_override.take().is_some() {
                    self.forget_session_profile(&ssh_guid);
                }
                if prev_override.is_some() {
                    self.start_command_override = prev_override;
                }
                Some(res)
            }
            // Timers, git and the API come here too: the clicks explain (`explain_refused_member`).
            run::PeerLaunchRoute::Refused => Some(Err(PEER_HOST_UNREACHABLE.into())),
            run::PeerLaunchRoute::Local => None,
        }
    }

    /// Starts a Diff or Code Review peer that was waiting when the window was saved, as entering starts
    /// it: idle, with no program, under its overlay or waiting for changes (`WRC`: a pending peer is
    /// spawned fresh). Any other member is never started by a restore.
    pub(super) fn spawn_restored_peer(&mut self, w: &Workgroup, cfg: &SessionConfig, instance_id: &str, leader: PaneId, approved: &run::Approved) -> Option<PaneId> {
        if !matches!(cfg.mode, Mode::Diff | Mode::CodeReview) {
            return None;
        }
        match self.spawn_member(w, cfg, instance_id, leader, Place::Peer, 0, 0, approved) {
            Made::Pane(id) => Some(id),
            _ => None,
        }
    }

    fn spawn_browser_member(&mut self, cfg: &SessionConfig, rect: Rect, guid: Option<&str>, profile: &Profile) -> Made {
        let avail = crate::platform::browser::available().map_err(|u| u.to_string());
        let mut stand_in_why = None;
        let result = browser_member_outcome(avail, |why| match why {
            None => {
                let id = self.next_id;
                let ok = self.start_browser_pane(id, rect, &run::member_profile(profile, &cfg.url_string));
                if ok {
                    self.next_id += 1;
                }
                ok.then_some(id)
            }
            Some(why) => {
                stand_in_why = Some(why.to_string());
                self.banners.set_standing("webview2", why.to_string(), "the runtime is looked for at start");
                let stand_in = self.start_idle_pane(rect, guid);
                if let Some(id) = stand_in
                    && let Some(p) = self.panes.get_mut(&id)
                {
                    p.feed_output(format!("{why}\r\n").as_bytes());
                }
                stand_in
            }
        });
        if stand_in_why.is_some() {
            crate::rlog!("workgroup browser stand-in: member {} (unavailable on {})", crate::dlog::name(&cfg.unique_identifier), crate::platform::OS_NAME);
        }
        result
    }

    pub(super) fn install_workgroup_browser_bindings(&mut self, instance_id: &str) {
        let Some(inst) = self.workgroups.get(instance_id) else { return };
        let root_id = inst.workgroup.root().map(|r| r.unique_identifier.clone()).unwrap_or_default();
        let members: Vec<(SessionConfig, PaneId, bool)> = inst
            .member_panes()
            .into_iter()
            .filter(|(c, _)| *c != root_id)
            .filter_map(|(c, pane)| {
                let cfg = inst.workgroup.session(&c)?.clone();
                let is_browser = self.is_browser_pane(pane) && self.browser_views.contains_key(&pane);
                Some((cfg, pane, is_browser))
            })
            .collect();
        let mut navigations = Vec::new();
        let mut memory_changed = false;
        if let Some(inst) = self.workgroups.get_mut(instance_id) {
            for (cfg, pane, is_browser) in &members {
                memory_changed |= inst.install_browser_binding(*pane, cfg, *is_browser, &mut self.api_vars, &mut self.globals, &mut navigations);
            }
        }
        for (pane, url) in navigations {
            self.browser_navigate(pane, &url);
        }
        if memory_changed {
            self.save_globals();
        }
    }

    pub(super) fn workgroup_browser_var_changed(&mut self, pane: PaneId) {
        let Some(inst_id) = self.panes.get(&pane).and_then(|p| p.workgroup.clone()) else { return };
        let is_browser = self.is_browser_pane(pane) && self.browser_views.contains_key(&pane);
        let mut navigations = Vec::new();
        let memory_changed = self
            .workgroups
            .get_mut(&inst_id)
            .is_some_and(|inst| inst.notify_browser_var_changed(pane, is_browser, &self.api_vars, &mut self.globals, &mut navigations));
        for (p, url) in navigations {
            self.browser_navigate(p, &url);
        }
        if memory_changed {
            self.save_globals();
        }
    }

    pub(super) fn set_workgroup_member_variable(&mut self, pane: PaneId, name: &str, variable: &str, json_value: &str) -> Result<(usize, usize, usize), String> {
        let Some(inst_id) = self.workgroup_of(pane).map(|i| i.id.clone()) else {
            return Err(crate::builtin_fns::WORKGROUP_MEMBER_NOT_IN_WORKGROUP.to_string());
        };
        let value = crate::api_vars::set_value(json_value);
        let browser_panes: std::collections::HashSet<PaneId> = self.browser_views.keys().copied().filter(|p| self.is_browser_pane(*p)).collect();
        let mut navigations = Vec::new();
        let default_is_browser = self.is_browser_profile(self.store.default_profile());
        let browser_members: std::collections::HashSet<String> = self.workgroups.get(&inst_id).map_or_else(Default::default, |inst| {
            inst.workgroup
                .sessions
                .iter()
                .filter(|c| crate::workgroup::resolved_profile_is_browser(c, |g| self.store.get(g).map(|p| self.is_browser_profile(p)), default_is_browser))
                .map(|c| c.unique_identifier.clone())
                .collect()
        });
        let (set, failed, pending, changed_panes, memory_changed, existing) = {
            let Some(inst) = self.workgroups.get_mut(&inst_id) else {
                return Err(crate::builtin_fns::WORKGROUP_MEMBER_NOT_IN_WORKGROUP.to_string());
            };
            let (set, failed, pending, changed_panes, memory_changed) = inst.set_member_variable(
                name,
                variable,
                value,
                &|p| browser_panes.contains(&p),
                &|c| browser_members.contains(&c.unique_identifier),
                &mut self.api_vars,
                &mut self.globals,
                &mut navigations,
            )?;
            let existing = if set + failed + pending == 0 { inst.live_member_names() } else { Vec::new() };
            (set, failed, pending, changed_panes, memory_changed, existing)
        };
        if set + failed + pending == 0 {
            return Err(crate::builtin_fns::workgroup_member_no_match(name, &existing));
        }
        for p in changed_panes {
            super::tab::note_changed(p);
        }
        for (p, url) in navigations {
            self.browser_navigate(p, &url);
        }
        if memory_changed {
            self.save_globals();
        }
        self.redraw();
        self.redraw_all();
        Ok((set, failed, pending))
    }

    pub(super) fn workgroup_agent_conversation_reported(&mut self, pane: PaneId, conversation_id: &str, ended: bool) {
        if conversation_id.is_empty() {
            return;
        }
        if ended {
            if self.workgroups.conversations.get(&pane).map(String::as_str) == Some(conversation_id) {
                self.workgroups.conversations.remove(&pane);
            }
            for inst in self.workgroups.values_mut() {
                if inst.leader == pane && inst.leader_conversation_id.as_deref() == Some(conversation_id) {
                    inst.leader_conversation_id = None;
                }
            }
            return;
        }
        self.workgroups.conversations.insert(pane, conversation_id.to_string());
        let leader_inst: Option<String> = self.workgroups.values().find(|i| i.leader == pane).map(|i| i.id.clone());
        let Some(inst_id) = leader_inst else { return };
        let browser_panes: std::collections::HashSet<PaneId> = self.browser_views.keys().copied().filter(|p| self.is_browser_pane(*p)).collect();
        let mut navigations = Vec::new();
        let memory_changed = if let Some(inst) = self.workgroups.get_mut(&inst_id) {
            inst.leader_conversation_id = Some(conversation_id.to_string());
            inst.agent_conversation_did_start(&|p| browser_panes.contains(&p), &mut self.api_vars, &mut self.globals, &mut navigations)
        } else {
            false
        };
        for (p, url) in navigations {
            self.browser_navigate(p, &url);
        }
        if memory_changed {
            self.save_globals();
        }
    }

    /// Plans a tmux member's command without requiring remote binaries to exist on local `PATH`.
    /// Still enforces `command_plan`, `refuse_git`, and batch checks.
    pub(super) fn plan_command_tmux(&self, template: &str, git_base: &str) -> Result<Option<String>, String> {
        let path = std::env::var_os("PATH");
        plan_command_tmux_with(template, git_base, &|p| crate::semantic::resolve_on_path(p, path.as_deref()))
    }

    /// The command line a member's `template` starts with `git_base` for `\(gitBase)`: None is the
    /// profile's own shell. An error is the banner text and nothing starts (B4: values are arguments).
    pub(super) fn plan_command(&self, template: &str, git_base: &str) -> Result<Option<String>, String> {
        let path = std::env::var_os("PATH");
        run::member_line(run::command_plan(template, git_base)?, &|p| crate::semantic::resolve_on_path(p, path.as_deref()))
    }

    /// What a restart of `pane` starts when it is a workgroup member: its own command through
    /// `plan_command` (a Diff member through the Diff launcher), with the instance id for its
    /// environment. The one place a restart takes a member's command from.
    pub(super) fn workgroup_launch(&mut self, pane: PaneId) -> MemberLaunch {
        let Some((instance, config, base, template, diff, mode)) = self.workgroup_of(pane).and_then(|i| {
            let config = i.config_of(pane).map(str::to_string).or_else(|| i.non_peers.iter().find(|(_, p)| *p == pane).map(|(c, _)| c.clone()))?;
            let cfg = i.workgroup.session(&config)?;
            // A Diff member, or one with a changed-file selector, runs as the Diff launcher makes it.
            let diff = !cfg.command.trim().is_empty() && (cfg.mode == Mode::Diff || i.git.as_ref().is_some_and(|g| g.selectors.contains_key(&config)));
            Some((i.id.clone(), config, i.git_base.clone(), cfg.command.clone(), diff, cfg.mode))
        }) else {
            return MemberLaunch::NotMember;
        };
        // The command comes from the approval stored with the answer (the one list the person saw).
        if !self.workgroups.get(&instance).is_some_and(|i| i.approved.allows(&template)) {
            self.banners.set("workgroup", "That command was not in the list the workgroup was entered with, so it did not start.");
            return MemberLaunch::Refused;
        }
        if mode == Mode::CodeReview {
            return self.review_launch(&instance, &config, &template);
        }
        let line = if diff { self.diff_launch_line(&instance, &config) } else { self.plan_command(&template, &base).map(|c| (c, Vec::new())) };
        match line {
            Ok((command, mut env)) => {
                env.insert(0, format!("ITERM_WORKGROUP_ID={instance}"));
                MemberLaunch::Run { command, env }
            }
            Err(why) => {
                self.banners.set("workgroup", why);
                MemberLaunch::Refused
            }
        }
    }

    fn is_bonjour_profile(&self, p: &Profile) -> bool {
        !super::bonjour_ui::without_bonjour(&self.store, vec![p.guid()]).contains(&p.guid())
    }

    /// Exit Workgroup (`WC:exit(on:)`): every peer and child ends, the leader stays in its place as a
    /// plain session. The ends happen on the next tick.
    pub(super) fn exit_workgroup(&mut self, pane: PaneId) {
        let Some(id) = self.workgroup_of(pane).map(|i| i.id.clone()) else {
            self.banners.set("workgroup", "This session is not in a workgroup.");
            return;
        };
        self.teardown_workgroup(&id, None);
        self.menus_dirty = true;
        self.relayout();
    }

    /// Any member ending tears the instance down (`WI:257-296`); the closing pane itself is left to
    /// close. A leader that ends takes the rest with it; any other member ends and the leader
    /// stays as a plain session.
    pub(super) fn workgroup_member_ended(&mut self, pane: PaneId) {
        self.workgroups.restoring.forget_pane(pane);
        if let Some(id) = self.panes.get(&pane).and_then(|p| p.workgroup.clone()) {
            self.teardown_workgroup(&id, Some(pane));
        }
    }

    /// The synchronous half of a teardown (`WI:teardown`): unregister, clear every back-pointer,
    /// put the leader's name and the entry tab's group back, and queue the members to end, in spawn
    /// order. `skip` is the member whose close drove it.
    pub(super) fn teardown_workgroup(&mut self, id: &str, skip: Option<PaneId>) {
        let Some(mut inst) = self.workgroups.map.remove(id) else { return };
        if self.workgroups.model_edit.as_ref().is_some_and(|e| e.instance == id) {
            self.workgroups.model_edit = None;
        }
        if self.workgroups.model_menu.as_ref().is_some_and(|m| m.instance == id) {
            self.workgroups.model_menu = None;
        }
        if self.workgroups.tip_hover.is_some() {
            self.refresh_workgroup_toolbar_tip();
        }
        if inst.torn_down {
            return;
        }
        inst.torn_down = true;
        let mut review = std::mem::take(&mut inst.review);
        self.code_review_teardown(id, &mut review);
        // A peer shown in the leader's place goes back out first, so the leader is left in its pane
        // (`WI:666-790`); a leader that is itself ending is not put back, and when the closing member
        // is the shown one its slot is closing too, so the leader goes with the group.
        // Tmux workgroups leave in-tab swap-back to tmux (`ending_leaves_peers_to_tmux`).
        let shown = inst.shown_pane().filter(|s| self.panes.contains_key(s));
        let mut leader_closes = false;
        if inst.tmux_gateway.is_none() && self.panes.contains_key(&inst.leader) {
            match run::leader_fate(skip, inst.leader, shown) {
                run::LeaderFate::SwapBack => {
                    let swapped = shown.is_some_and(|shown| self.swap_slot(shown, inst.leader));
                    // A swap that failed leaves the leader in no layout of any window: it is never left hidden.
                    // The tab list is the current window's only, so a group in a background
                    // window is looked up across windows (the leader is never closed for that).
                    leader_closes = !swapped && self.pane_window_id(inst.leader).is_none();
                }
                run::LeaderFate::Close => leader_closes = true,
                run::LeaderFate::Stay => {}
            }
        }
        let non_peers: Vec<String> = inst.non_peers.iter().map(|(c, _)| c.clone()).collect();
        let by_config: HashMap<&str, PaneId> = inst.non_peers.iter().map(|(c, p)| (c.as_str(), *p)).collect();
        let mut ending: Vec<PaneId> = inst.peers.iter().filter_map(|(_, p)| *p).collect();
        ending.extend(run::teardown_order(&non_peers).iter().filter_map(|c| by_config.get(c.as_str()).copied()));
        for p in inst.members() {
            if let Some(m) = self.panes.get_mut(&p) {
                m.workgroup = None;
            }
        }
        if let Some(gw) = inst.tmux_gateway {
            let connected = self.tmux.contains_key(&gw);
            if !inst.tmux_ended_elsewhere && connected {
                let leader_tpane = self.panes.get(&inst.leader).and_then(|p| p.tmux_io()).map(|io| io.pane);
                if let Some(t) = self.tmux.get_mut(&gw) {
                    t.wg_ended_here.insert(id.to_string());
                    t.wg_pending_children.retain(|c| c.instance_id != id);
                    t.ctl.remove_workgroup_from_server(id, leader_tpane, &mut t.gw);
                }
                self.tmux_flush(gw);
            }
            let keep_parked_leader = connected && !inst.tmux_ended_elsewhere;
            for p in ending {
                let keep = crate::workgroup_peers::should_keep_peer_on_teardown(
                    true,
                    p == inst.leader && keep_parked_leader,
                    self.pane_window_id(p).is_some(),
                );
                if Some(p) != skip && !keep && !self.workgroups.to_close.contains(&p) {
                    self.workgroups.to_close.push(p);
                }
            }
        } else {
            for p in ending {
                if (p != inst.leader || leader_closes) && Some(p) != skip && !self.workgroups.to_close.contains(&p) {
                    self.workgroups.to_close.push(p);
                }
            }
        }
        // The leader's own name, and the entry tab's own group.
        if skip != Some(inst.leader) && self.panes.contains_key(&inst.leader) {
            if let Some(name) = inst.leader_title.take() {
                self.set_session_values(inst.leader, &[(crate::profile::NAME.to_string(), Some(toml::Value::String(name)))]);
            }
            if let Some(before) = inst.group_before.take() {
                // The leader's tab may sit in another window now (the shown member was moved, or its
                // tab torn off): the group goes back where the leader is.
                let home = self.current_window();
                if self.enter_pane_window(inst.leader)
                    && let Some(at) = self.tabs.iter().position(|t| t.layout.panes().contains(&inst.leader)) {
                        let gid = before.as_ref().map(|g| g.id.clone());
                        self.tabs[at].group = before;
                        self.set_tab_group(at, gid);
                        self.group_changed();
                    }
                if let Some(h) = home.filter(|h| self.current_window() != Some(*h)) {
                    self.enter(h);
                }
            }
        }
        self.workgroups.recent.remove(&inst.leader);
        self.menus_dirty = true;
        crate::rlog!("workgroup exited: instance {}", crate::dlog::name(id));
    }

    /// Holds a trigger's Enter or Exit Workgroup until the pass is over (`EWT:performAction`, the
    /// trigger callback scheduler). One of each per session, and a short queue.
    pub(super) fn queue_workgroup_trigger(&mut self, pane: PaneId, work: TriggerWork) {
        let due = &mut self.workgroups.trigger_due;
        if due.len() < MAX_TRIGGER_QUEUE && !due.iter().any(|(p, w)| *p == pane && *w == work) {
            due.push((pane, work));
        }
    }

    /// The workgroup a queued Enter may ask about, or None. Enter is a no-op in a session a restore is
    /// rebuilding (the flag is read when the trigger fires, `PS:25381-25390`), refused (and logged) in
    /// a session already in a workgroup or where entering would not go ahead (`BVC:1666-1673`), not
    /// asked again after a Cancel for this session (not every 5 s), and not asked while a question for
    /// this very entry is up or waiting.
    fn trigger_enter_id(&mut self, pane: PaneId, param: &str, what: &'static str) -> Option<String> {
        if self.is_restoring_session(pane) {
            return None;
        }
        let list: Vec<(String, String)> = self.workgroup_model.workgroups.iter().map(|w| (w.unique_identifier.clone(), w.name.clone())).collect();
        let id = crate::triggers::effective_workgroup(param, &list)?;
        let in_group = self.workgroup_of(pane).is_some();
        let d = run::disposition_tmux(self.workgroup_model.get(&id), None, self.is_restoring_anchor(pane), self.is_tmux_too_old(pane));
        if !run::can_enter_from_ui(in_group, &d) {
            // iTerm2 is silent for a terminal trigger in a session already in a workgroup; logging every pass would write a line per tick.
            if in_group && what == "enterWorkgroupTrigger" {
                return None;
            }
            // Once per session, workgroup and trigger: the trigger fires again every pass.
            if !self.workgroup_refused_logged.insert((pane, id.clone(), what)) {
                return None;
            }
            let guid = self.panes.get(&pane).map(|p| p.session_guid.clone()).unwrap_or_default();
            crate::rlog!("{}: refused for workgroup {} on session {}", what, crate::dlog::name(&id), crate::dlog::name(&guid));
            return None;
        }
        if self.workgroups.restoring.declined(pane, &id) {
            return None;
        }
        let pending = scripts_alerts::waits(self.scripts_alert.as_ref().map(|(_, a)| a), &self.scripts_alerts, |t| {
            matches!(t, scripts_alerts::Then::EnterWorkgroup { workgroup, pane: p, .. } if *p == pane && workgroup.unique_identifier == id)
        });
        (!pending).then_some(id)
    }

    /// The queued triggers, after the pass. Enter is a no-op in a session that is already in a
    /// workgroup (iTerm2: the menu disables itself there too) and never runs a command unasked:
    /// `enter_workgroup` asks for every trigger (`needs_ask`) and the answer enters. Exit leaves
    /// from any member, or, leader-only, from the leader alone (`PS:triggerSideEffectExitWorkgroupLeaderOnly:`).
    fn run_workgroup_triggers(&mut self) {
        for (pane, work) in std::mem::take(&mut self.workgroups.trigger_due) {
            if !self.panes.contains_key(&pane) {
                continue;
            }
            match work {
                TriggerWork::Enter(param) => {
                    let Some(id) = self.trigger_enter_id(pane, &param, "enterWorkgroupTrigger") else { continue };
                    self.enter_workgroup(&id, pane, Mechanism::Trigger);
                }
                TriggerWork::EnterBrowser(param) => {
                    let Some(id) = self.trigger_enter_id(pane, &param, "browserTriggerEnterWorkgroup") else { continue };
                    self.enter_workgroup(&id, pane, Mechanism::BrowserTrigger);
                }
                TriggerWork::ExitBrowser => {
                    if self.workgroup_of(pane).is_some() {
                        self.exit_workgroup(pane);
                    }
                }
                TriggerWork::Exit(leader_only) => {
                    let Some(inst) = self.workgroup_of(pane) else { continue };
                    if leader_only && inst.leader != pane {
                        continue;
                    }
                    self.exit_workgroup(pane);
                }
            }
        }
    }

    /// Ends the members a teardown queued (once the closing pane's own close has finished).
    pub(super) fn tick_workgroups(&mut self, event_loop: &ActiveEventLoop) -> Option<Instant> {
        self.run_workgroup_triggers();
        self.usage_tick();
        let restore_due = self.adopt_workgroups();
        let due = [self.workgroup_git_tick(), restore_due].into_iter().flatten().min();
        if self.workgroups.to_close.is_empty() {
            return due;
        }
        for id in std::mem::take(&mut self.workgroups.to_close) {
            if self.panes.contains_key(&id) {
                self.close_pane(id, event_loop);
            }
        }
        self.redraw();
        due
    }

    /// The close confirmation's extra line when closing `panes` would take other members of a
    /// workgroup with them (`WI:closeCascadeWarning`).
    pub(super) fn workgroup_close_warning(&self, panes: &[PaneId]) -> Option<String> {
        let groups: Vec<(String, usize)> = self
            .workgroups
            .values()
            .filter(|i| i.members().iter().any(|m| panes.contains(m)))
            .map(|i| {
                let extra = i.members().into_iter().filter(|m| !panes.contains(m) && self.panes.get(m).is_some_and(|p| p.exited.is_none())).count();
                (crate::workgroup::display_name(&i.workgroup).to_string(), extra)
            })
            .collect();
        run::close_warning(&groups)
    }

    // --- Peers (Task 4): `PSPP` `PTYSessionPeerPort.swift`, `WPP` `iTermWorkgroupPeerPort.swift` ---

    /// The instance `pane` is the shown member of: the only pane the peer commands act on.
    pub(super) fn peer_group_of(&self, pane: PaneId) -> Option<&Instance> {
        self.workgroup_of(pane).filter(|i| i.shown_pane() == Some(pane))
    }

    /// Whether Previous Peer and Next Peer are enabled for `pane` (`PTYTextView.m:555-560`).
    pub(super) fn peer_menu_enabled(&self, pane: Option<PaneId>) -> bool {
        pane.and_then(|p| self.peer_group_of(p)).is_some_and(|i| peers::menu_enabled(i.peers.len()))
    }

    /// Puts `to` in the layout slot `from` holds (the window that shows `from` is entered for the
    /// change and the window that was current is current again after). Focus and a zoom follow only
    /// when `from` had them, and the group's clippings go with the slot (they are the leader's, and
    /// whichever member is shown carries them, `PSPP:30-55`). The pty is resized by `relayout`.
    fn swap_slot(&mut self, from: PaneId, to: PaneId) -> bool {
        let home = self.current_window();
        if !self.enter_pane_window(from) {
            return false;
        }
        let swapped = match self.tabs.iter().position(|t| t.layout.panes().contains(&from)) {
            Some(t) if self.tabs[t].layout.replace(from, to) => {
                let tab = &mut self.tabs[t];
                if tab.focused() == from {
                    tab.set_focused(to);
                }
                if tab.zoomed == Some(from) {
                    tab.zoomed = Some(to);
                }
                true
            }
            _ => false,
        };
        if swapped {
            if let Some(state) = self.clips.remove(&from) {
                self.clips.insert(to, state);
            } else {
                self.clips.remove(&to);
            }
            self.relayout();
        }
        if let Some(h) = home.filter(|h| self.current_window() != Some(*h)) {
            self.enter(h);
        }
        swapped
    }

    /// Whether member `config` of `inst` can be shown now: its session exists (a peer that has not
    /// started is not yet, Tasks 6 and 7 start theirs on activation).
    fn peer_activatable(&self, inst: &Instance, config: &str) -> bool {
        inst.pane_of(config).is_some_and(|p| self.panes.contains_key(&p))
    }

    /// Shows member `id` of `instance` in the group's slot: the shown member goes out of the layout
    /// alive and hidden, the target takes its place (`Layout::replace`), and the toolbar follows
    /// with the slot. Never activates another window or changes the selected tab. False when the
    /// member cannot be shown; the shown member stays.
    pub(super) fn activate_peer(&mut self, instance: &str, id: &str) -> bool {
        let Some(inst) = self.workgroups.get(instance) else { return false };
        if inst.active == id {
            return inst.shown_pane().is_some();
        }
        if !self.peer_activatable(inst, id) {
            // Picking a refused peer would otherwise seem to do nothing.
            let leader = inst.leader;
            if self.peers_refused(leader) {
                self.explain_refusal(leader);
            }
            return false;
        }
        let (Some(target), Some(shown)) = (inst.pane_of(id), inst.shown_pane()) else { return false };
        if let Some(gw) = inst.tmux_gateway {
            let (Some(shown_tp), Some(target_tp)) = (
                self.panes.get(&shown).and_then(|p| p.tmux_io()).map(|io| io.pane),
                self.panes.get(&target).and_then(|p| p.tmux_io()).map(|io| io.pane),
            ) else {
                return false;
            };
            let inst_id = inst.id.clone();
            let Some(t) = self.tmux.get_mut(&gw) else { return false };
            t.ctl.switch_tmux_peer(&inst_id, shown_tp, target_tp, &mut t.gw);
            self.tmux_flush(gw);
            self.peer_did_swap_in(&inst_id, target);
            self.menus_dirty = true;
            self.redraw();
            return true;
        }
        if !self.panes.contains_key(&shown) || !self.swap_slot(shown, target) {
            return false;
        }
        if let Some(i) = self.workgroups.map.get_mut(instance) {
            i.active = id.to_string();
        }
        self.peer_did_swap_in(instance, target);
        self.menus_dirty = true;
        self.redraw();
        true
    }

    pub(super) fn same_peer_group(&self, a: PaneId, b: PaneId) -> bool {
        let (Some(ia), Some(ib)) = (self.workgroup_of(a), self.workgroup_of(b)) else {
            return false;
        };
        ia.id == ib.id && ia.config_of(a).is_some() && ia.config_of(b).is_some()
    }

    pub(super) fn note_workgroup_pane_shown(&mut self, pane: PaneId) {
        let Some(id) = self.workgroup_of(pane).map(|i| i.id.clone()) else { return };
        if let Some(inst) = self.workgroups.map.get_mut(&id)
            && let Some(cfg) = inst.config_of(pane).map(str::to_string)
        {
            inst.active = cfg;
            self.menus_dirty = true;
        }
    }

    /// Previous (-1) and Next (1) Peer for the group `pane` shows (`WPP:543-575`).
    pub(super) fn peer_offset(&mut self, pane: PaneId, offset: i32) -> bool {
        let Some(inst) = self.peer_group_of(pane) else { return false };
        let ids: Vec<String> = inst.peers.iter().map(|(c, _)| c.clone()).collect();
        let (instance, active) = (inst.id.clone(), inst.active.clone());
        let Some(target) = peers::by_offset(&ids, &active, offset, &|c| self.peer_activatable(inst, c)) else { return false };
        self.activate_peer(&instance, &target)
    }

    /// A peer's own shortcut pressed in the group `pane` shows. True when the key is the group's
    /// (consumed even when that member cannot be shown: it must not reach the shell, `WPP:466-480`).
    pub(super) fn peer_shortcut(&mut self, pane: PaneId, key: &crate::keystroke::Keystroke) -> bool {
        let Some(inst) = self.peer_group_of(pane) else { return false };
        let hit = peers::members(&inst.workgroup).into_iter().find(|(_, _, s)| s.as_ref().is_some_and(|s| peers::shortcut_matches(s, key)));
        let Some((config, _, _)) = hit else { return false };
        let instance = inst.id.clone();
        self.activate_peer(&instance, &config);
        true
    }

    /// Alt+Shift+Win+`digit` pressed in the group `pane` shows (`WPP:461-485`). True when the digit
    /// names a member (a member that cannot be shown consumes it).
    pub(super) fn peer_digit(&mut self, pane: PaneId, digit: u32) -> bool {
        let Some(inst) = self.peer_group_of(pane) else { return false };
        let Some(at) = peers::by_digit(inst.peers.len(), digit) else { return false };
        let (instance, config) = (inst.id.clone(), inst.peers[at].0.clone());
        self.activate_peer(&instance, &config);
        true
    }

    /// The keys a workgroup takes after global bindings and before the toolbar and the menu: a
    /// peer's custom shortcut, then Alt+Shift+Win+digit (`WI:1689-1790`). True when consumed.
    pub(super) fn peer_key(&mut self, stroke: &crate::keystroke::Keystroke, chord: Option<&crate::menus::Chord>) -> bool {
        let Some(pane) = self.focused_id() else { return false };
        if self.peer_group_of(pane).is_none() {
            return false;
        }
        if self.peer_shortcut(pane, stroke) {
            return true;
        }
        chord.and_then(peers::chord_digit).is_some_and(|d| self.peer_digit(pane, d))
    }

    /// Shows `pane` in its group's slot when it is a hidden peer, without ordering its window front
    /// or changing the selected tab (`PS:16451-16480`).
    pub(super) fn reveal_as_peer(&mut self, pane: PaneId) {
        let Some((instance, config)) = self.workgroup_of(pane).filter(|i| i.shown_pane() != Some(pane)).and_then(|i| i.config_of(pane).map(|c| (i.id.clone(), c.to_string()))) else { return };
        self.activate_peer(&instance, &config);
    }

    /// The pane whose `ClipState` is the group's clippings now: the member shown in the slot.
    pub(super) fn clip_home(&self, pane: PaneId) -> PaneId {
        let inst = self.workgroup_of(pane);
        let shown = inst.and_then(|i| i.shown_pane()).filter(|p| self.panes.contains_key(p));
        peers::clip_home(inst.is_some_and(|i| i.config_of(pane).is_some()), shown, pane)
    }

    /// What the keyboard hook must take for peers: whether any group has more than one peer, and the
    /// forms of every custom shortcut that has Win in it.
    pub(super) fn peer_route_keys(&self) -> (bool, std::collections::HashSet<String>) {
        let mut keys = std::collections::HashSet::new();
        let mut digits = false;
        for inst in self.workgroups.values().filter(|i| peers::menu_enabled(i.peers.len())) {
            digits = true;
            for (_, _, s) in peers::members(&inst.workgroup) {
                if let Some(k) = s.and_then(|s| crate::keystroke::parse(&s.serialized)).filter(|k| k.flags & crate::keystroke::COMMAND != 0) {
                    keys.insert(k.legacy());
                    keys.insert(k.modified_key());
                }
            }
        }
        (digits, keys)
    }

    /// Shell > Workgroups: the workgroups above the separator, checked for the current one, and
    /// Exit Workgroup enabled in a workgroup. The separator is out while there are none.
    pub(super) fn refresh_workgroups_menu(&mut self) {
        let focused = self.tabs.get(self.active).map(|t| t.focused()).filter(|p| self.panes.contains_key(p));
        let facts = focused.and_then(|p| self.workgroup_facts(p));
        let tmux_too_old = focused.is_some_and(|p| self.is_tmux_too_old(p));
        let entries = run::menu_entries_with_tmux(&self.workgroup_model.workgroups, facts.as_ref().map(|(i, g, l)| (i.as_str(), g.as_str(), *l)), focused.is_some(), false, tmux_too_old);
        let in_workgroup = facts.is_some();
        let peers_on = self.peer_menu_enabled(focused);
        let Some(bar) = &mut self.menu_bar else { return };
        for item in &bar.peer_items {
            item.set_enabled(peers_on);
        }
        let Some(menu) = &mut bar.workgroups else { return };
        if let Some(exit) = &menu.exit {
            exit.set_enabled(in_workgroup);
        }
        let shown: Vec<(String, String, bool, bool)> = entries.iter().map(|e| (e.id.clone(), e.label.clone(), e.enabled, e.checked)).collect();
        if menu.shown == shown {
            return;
        }
        for _ in 0..menu.shown.len() {
            let _ = menu.sub.remove_at(0);
        }
        for (i, e) in entries.iter().enumerate() {
            let _ = menu.sub.insert(&muda::CheckMenuItem::with_id(e.id.clone(), e.label.clone(), e.enabled, e.checked, None), i);
        }
        // The separator sits between the entries and Exit Workgroup, and only with entries.
        if let Some(sep) = &menu.separator {
            if menu.sep_shown && entries.is_empty() {
                let _ = menu.sub.remove(sep);
                menu.sep_shown = false;
            } else if !menu.sep_shown && !entries.is_empty() {
                let _ = menu.sub.insert(sep, entries.len());
                menu.sep_shown = true;
            }
        }
        menu.shown = shown;
    }

    /// A pick from Shell > Workgroups. False for other ids.
    pub(super) fn workgroup_picked(&mut self, id: &str) -> bool {
        let Some(wid) = id.strip_prefix(run::MENU_ID) else { return false };
        if let Some(pane) = self.tabs.get(self.active).map(|t| t.focused()) {
            self.enter_workgroup(wid, pane, Mechanism::Menu);
        }
        true
    }

    /// Planned tmux member launch ready to dispatch once its parent tmux pane is known.
    fn plan_tmux_workgroup_spawns(
        &mut self,
        gw: PaneId,
        leader_tpane: u32,
        w: &Workgroup,
        instance_id: &str,
        approved: &run::Approved,
    ) -> Option<Vec<PlannedTmuxSpawn>> {
        let dir = self
            .panes
            .iter()
            .find(|(_, p)| p.tmux_io().is_some_and(|io| io.gateway == gw && io.pane == leader_tpane))
            .and_then(|(id, _)| self.git_directory(*id));
        match plan_tmux_spawns_inner(w, instance_id, dir.as_deref(), approved, &|cmd| self.plan_command_tmux(cmd, "HEAD")) {
            Ok(planned) => planned,
            Err(why) => {
                self.banners.set("workgroup", why);
                None
            }
        }
    }

    fn dispatch_tmux_workgroup_spawns(
        &mut self,
        gw: PaneId,
        leader_tpane: u32,
        w: &Workgroup,
        instance_id: &str,
        planned: Vec<PlannedTmuxSpawn>,
    ) {
        let root_id = w.root().map(|r| r.unique_identifier.clone()).unwrap_or_default();
        let slot_size = self
            .tmux
            .get(&gw)
            .and_then(|t| t.panes.get(&leader_tpane).and_then(|(id, _)| self.panes.get(id)).map(|p| p.own_size()))
            .map(|(c, r)| (c as u32, r as u32))
            .unwrap_or((80, 24));
        if let Some(t) = self.tmux.get_mut(&gw) {
            dispatch_tmux_spawns_to(t, leader_tpane, &root_id, slot_size, instance_id, planned);
        }
    }

    /// Spawns child splits/tabs waiting on `parent_config_id` once tmux reports `parent_tpane`.
    pub(super) fn spawn_pending_tmux_children(
        &mut self,
        gw: PaneId,
        instance_id: &str,
        parent_config_id: &str,
        parent_tpane: u32,
    ) {
        let live = self.workgroups.map.contains_key(instance_id);
        if let Some(t) = self.tmux.get_mut(&gw) {
            spawn_pending_tmux_children_in(t, instance_id, parent_config_id, parent_tpane, live);
        }
    }

    /// Applies server-derived workgroups on `gw` (`TmuxWorkgroupAttacher.perform`).
    pub(super) fn adopt_tmux_workgroups(&mut self, gw: PaneId, derivation: crate::tmux_persist::WgDerivation) {
        let present: std::collections::HashSet<String> = derivation
            .instances
            .iter()
            .map(|i| i.instance_id.clone())
            .chain(derivation.undecodable_instance_ids.iter().cloned())
            .collect();
        let mut adopted_here: std::collections::BTreeSet<String> = self
            .workgroups
            .values()
            .filter(|i| i.tmux_gateway == Some(gw))
            .map(|i| i.id.clone())
            .collect();
        if let Some(t) = self.tmux.get_mut(&gw) {
            t.wg_ended_here.retain(|id| present.contains(id));
            adopted_here.extend(t.wg_ended_here.iter().cloned());
        }
        let steps = crate::tmux_persist::plan_wg_adoption(&derivation, &self.workgroup_model.workgroups, &adopted_here);
        let mut unmatched = Vec::new();
        for step in steps {
            match step {
                crate::tmux_persist::WgAdoptionStep::Adopt(adoption) => {
                    self.adopt_tmux_workgroup_instance(gw, adoption);
                }
                crate::tmux_persist::WgAdoptionStep::Choose { instance, candidates } => {
                    self.choose_tmux_workgroup(gw, instance, candidates);
                }
                crate::tmux_persist::WgAdoptionStep::Unmatched(id) => {
                    unmatched.push(id);
                }
                crate::tmux_persist::WgAdoptionStep::RemoveFromServer(id) => {
                    if let Some(t) = self.tmux.get_mut(&gw) {
                        t.wg_ended_here.insert(id.clone());
                        t.ctl.remove_workgroup_from_server(&id, None, &mut t.gw);
                    }
                    self.tmux_flush(gw);
                }
                crate::tmux_persist::WgAdoptionStep::Forget(id) => {
                    if let Some(inst) = self.workgroups.map.get_mut(&id) {
                        inst.tmux_ended_elsewhere = true;
                    }
                    self.teardown_workgroup(&id, None);
                }
                crate::tmux_persist::WgAdoptionStep::CleanUpOrphans { kill_pane_ids, untag_pane_ids } => {
                    if let Some(t) = self.tmux.get_mut(&gw) {
                        t.ctl.clean_up_workgroup_orphans(&kill_pane_ids, &untag_pane_ids, &mut t.gw);
                    }
                    self.tmux_flush(gw);
                }
            }
        }
        if !unmatched.is_empty()
            && self.tmux.get(&gw).is_some_and(|t| !t.wg_told_unmatched)
        {
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.wg_told_unmatched = true;
            }
            let session_name = self
                .tmux
                .get(&gw)
                .and_then(|t| t.ctl.session.as_ref().map(|(_, n)| crate::inert_files::shown_name(n)))
                .unwrap_or_default();
            self.banners.set(
                "workgroup",
                format!("No local workgroup matches the workgroup in tmux session \u{201c}{session_name}\u{201d}."),
            );
        }
        // Refresh membership for already-adopted tmux workgroups whose panes arrived late.
        for inst_state in &derivation.instances {
            let Some(wg) = self.workgroups.get(&inst_state.instance_id).filter(|i| i.tmux_gateway == Some(gw)).map(|i| i.workgroup.clone()) else {
                continue;
            };
            if let Some(crate::tmux_persist::WgAdoptionStep::Adopt(adoption)) = crate::tmux_persist::wg_adopt_step(inst_state, &wg)
                && let Some(t) = self.tmux.get_mut(&gw)
                && let Some(inst) = self.workgroups.map.get_mut(&inst_state.instance_id)
                && apply_late_tmux_adoption(t, inst, &mut self.panes, &adoption)
            {
                self.menus_dirty = true;
                self.relayout();
            }
        }
    }

    fn adopt_tmux_workgroup_instance(&mut self, gw: PaneId, adoption: crate::tmux_persist::WgAdoption) {
        if let Some(t) = self.tmux.get_mut(&gw) {
            record_missing_adopt_panes(t, &adoption);
        }
        let Some(leader) = self.tmux.get(&gw).and_then(|t| t.panes.get(&adoption.leader_pane_id)).map(|(id, _)| *id) else {
            return;
        };
        if self.workgroup_of(leader).is_some() {
            return;
        }
        let w = adoption.workgroup;
        let root_id = w.root().map(|r| r.unique_identifier.clone()).unwrap_or_default();
        let profiles = |g: Option<&str>| self.member_profile_of(g);
        let approved = run::Approved::of(&w, &profiles);
        let mut peers = vec![(root_id.clone(), Some(leader))];
        for step in run::spawn_plan(&w) {
            if let SpawnStep::Peer { config } = step {
                let pid = adoption.peer_pane_ids.get(&config).and_then(|tp| self.tmux.get(&gw).and_then(|t| t.panes.get(tp)).map(|(id, _)| *id));
                peers.push((config, pid));
            }
        }
        let mut non_peers = Vec::new();
        for (cid, tp) in &adoption.member_pane_ids {
            if let Some(pid) = self.tmux.get(&gw).and_then(|t| t.panes.get(tp)).map(|(id, _)| *id) {
                non_peers.push((cid.clone(), pid));
            }
        }
        let session_name = self
            .tmux
            .get(&gw)
            .and_then(|t| t.ctl.session.as_ref().map(|(_, n)| crate::inert_files::shown_name(n)))
            .unwrap_or_default();
        let git_base = if run::base_ok(&adoption.git_base) { adoption.git_base } else { "HEAD".into() };
        let code_review_model = adoption
            .code_review_model
            .filter(|m| !m.is_empty() && !m.chars().any(char::is_control))
            .unwrap_or_else(|| crate::code_review::default_model_for_new_workgroups(&self.globals));
        let inst = Instance {
            id: adoption.instance_id.clone(),
            workgroup: w.clone(),
            leader,
            peers,
            active: if adoption.active_config_id.is_empty() { root_id } else { adoption.active_config_id },
            non_peers,
            git_base,
            code_review_model,
            provenance: format!("Adopted from tmux session {session_name} when Termurion attached to it."),
            leader_title: None,
            group_before: None,
            torn_down: false,
            seq: 0,
            usage: HashMap::new(),
            approved,
            git: super::workgroup_git_app::GitSide::for_workgroup(&w),
            review: Default::default(),
            browser_bindings: HashMap::new(),
            pending_variables: HashMap::new(),
            leader_conversation_id: self.workgroups.conversation_for(leader).map(str::to_string),
            tmux_gateway: Some(gw),
            tmux_ended_elsewhere: false,
        };
        for p in inst.members() {
            if let Some(pane) = self.panes.get_mut(&p) {
                pane.workgroup = Some(adoption.instance_id.clone());
                pane.force_default_end_action = true;
            }
        }
        crate::rlog!("workgroup entered: instance {} members {}", crate::dlog::name(&adoption.instance_id), inst.members().len());
        self.workgroups.add(inst);
        self.menus_dirty = true;
        self.relayout();
    }

    fn choose_tmux_workgroup(&mut self, gw: PaneId, instance: crate::tmux_persist::WgInstance, candidates: Vec<Workgroup>) {
        if self.tmux.get(&gw).is_some_and(|t| t.wg_declined.contains(&instance.instance_id)) {
            return;
        }
        if choose_tmux_workgroup_waits(
            self.scripts_alert.as_ref().map(|(_, a)| a),
            &self.scripts_alerts,
            gw,
            &instance.instance_id,
        ) {
            return;
        }
        let Some(&leader_tpane) = instance.pane_for_position.get(&0) else { return };
        if self.tmux.get(&gw).and_then(|t| t.panes.get(&leader_tpane)).is_none() {
            if let Some(t) = self.tmux.get_mut(&gw) {
                for &tp in instance.pane_for_position.values() {
                    if !t.panes.contains_key(&tp) {
                        t.wg_pending_adopt_panes.insert(tp);
                    }
                }
            }
            return;
        }
        let offered: Vec<Workgroup> = candidates.into_iter().take(6).collect();
        let session_name = self
            .tmux
            .get(&gw)
            .and_then(|t| t.ctl.session.as_ref().map(|(_, n)| crate::inert_files::shown_name(n)))
            .unwrap_or_default();
        let body = format!(
            "tmux session \u{201c}{session_name}\u{201d} has a workgroup that more than one of your workgroups match. Which one should it use?"
        );
        let mut labels: Vec<String> = offered.iter().map(|w| crate::inert_files::shown_name(&w.name)).collect();
        labels.push("Leave as Ordinary Panes".to_string());
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let then = scripts_alerts::Then::ChooseTmuxWorkgroup {
            gw,
            instance: Box::new(instance),
            candidates: offered,
            session_name,
        };
        let ask = scripts_alerts::ask("Choose a Workgroup", &body, &label_refs, None, crate::warnings::Kind::Persistent, then);
        self.ask_scripts(ask);
    }

    pub(super) fn choose_tmux_workgroup_answered(
        &mut self,
        gw: PaneId,
        instance: crate::tmux_persist::WgInstance,
        candidates: &[Workgroup],
        _session_name: &str,
        index: usize,
    ) {
        if let Some(chosen) = candidates.get(index)
            && let Some(crate::tmux_persist::WgAdoptionStep::Adopt(adoption)) = crate::tmux_persist::wg_adopt_step(&instance, chosen)
        {
            self.adopt_tmux_workgroup_instance(gw, adoption);
            return;
        }
        if let Some(t) = self.tmux.get_mut(&gw) {
            t.wg_declined.insert(instance.instance_id);
        }
    }
}

// --- The Cockpit, orchestration and status (Task 10): the facts they read ---

impl Instance {
    /// Every live member: (config id, pane), the leader first, then the peers that started, then
    /// the splits and tabs in the order they started.
    pub fn member_panes(&self) -> Vec<(String, PaneId)> {
        let mut out: Vec<(String, PaneId)> = Vec::new();
        for (c, p) in self.peers.iter().filter_map(|(c, p)| p.map(|p| (c.clone(), p))).chain(self.non_peers.iter().cloned()) {
            if !out.iter().any(|(_, q)| *q == p) {
                out.push((c, p));
            }
        }
        out
    }
}

impl App {
    /// The instance and the config of the member `pane` is.
    pub(super) fn member_of(&self, pane: PaneId) -> Option<(&Instance, &SessionConfig)> {
        let (instance, config) = self.member_config(pane)?;
        let inst = self.workgroups.get(&instance)?;
        Some((inst, inst.workgroup.session(&config)?))
    }

    /// The role a member's title carries (`cockpitSessionRolePrefix`).
    pub(super) fn member_role_prefix(&self, pane: PaneId) -> Option<String> {
        let (_, cfg) = self.member_of(pane)?;
        crate::cockpit_rows::role_prefix(&cfg.kind, cfg.mode, &cfg.display_name)
    }

    /// The scope a write to `pane` claims under: its instance for a member (approving a workgroup
    /// once approves all its roles, `claimScope(forSessionGuid:)`), else its own `session:` scope; a
    /// web browser pane always its own (`orch_tools::session_claim_scope`, Task 9 review I1).
    pub(super) fn claim_scope_of(&self, pane: PaneId) -> String {
        let stable = self.panes.get(&pane).map(|p| p.stable_id.clone()).unwrap_or_default();
        crate::orch_tools::session_claim_scope(self.workgroup_of(pane).map(|i| i.id.as_str()), self.is_browser_pane(pane), &stable)
    }

    /// The live instances, in the order they were entered, with their live members (a member whose
    /// pane is gone is left out).
    pub(super) fn workgroup_world(&self) -> Vec<crate::cockpit_rows::WorkgroupFact> {
        use crate::cockpit_rows::{MemberFact, WorkgroupFact};
        self.workgroups
            .in_order()
            .into_iter()
            .map(|i| WorkgroupFact {
                id: i.id.clone(),
                name: i.workgroup.name.clone(),
                members: i
                    .member_panes()
                    .into_iter()
                    .filter_map(|(config, pane)| {
                        let p = self.panes.get(&pane)?;
                        let cfg = i.workgroup.session(&config)?;
                        Some(MemberFact { pane, stable_id: p.stable_id.clone(), role: cfg.display_name.clone(), mode: cfg.mode, config })
                    })
                    .collect(),
            })
            .collect()
    }

    /// The pane whose `ClipState` holds the clippings of the workgroup `id` (an instance id, `wg-`):
    /// the leader's group, which the shown member carries (`WorkgroupIntrospection.swift:366-389`).
    /// None for an id no live instance has.
    pub(super) fn workgroup_clippings(&self, id: &str) -> Option<PaneId> {
        if !id.starts_with(run::INSTANCE_PREFIX) {
            return None;
        }
        let inst = self.workgroups.get(id).filter(|i| self.panes.contains_key(&i.leader))?;
        Some(self.clip_home(inst.leader))
    }
}

struct PlannedTmuxSpawn {
    config_id: String,
    parent_id: Option<String>,
    position: usize,
    waiting: bool,
    split: Option<crate::workgroup::SplitSettings>,
    script: String,
}

fn plan_command_tmux_with(
    template: &str,
    git_base: &str,
    resolve: &dyn Fn(&std::path::Path) -> Option<std::path::PathBuf>,
) -> Result<Option<String>, String> {
    run::member_line(run::command_plan(template, git_base)?, &|p| {
        Some(resolve(p).unwrap_or_else(|| p.to_path_buf()))
    })
}

fn plan_tmux_spawns_inner(
    w: &Workgroup,
    instance_id: &str,
    dir: Option<&str>,
    approved: &run::Approved,
    plan_cmd: &dyn Fn(&str) -> Result<Option<String>, String>,
) -> Result<Option<Vec<PlannedTmuxSpawn>>, String> {
    let Some(pos_ids) = crate::workgroup::TmuxSkeleton::config_ids_by_position(w) else {
        return Ok(None);
    };
    let mut out = Vec::new();
    for step in run::spawn_plan(w) {
        let (config_id, parent_id, split) = match step {
            SpawnStep::Peer { config } => (config, None, None),
            SpawnStep::Split { config, parent, vertical, before, fraction } => {
                let settings = crate::workgroup::SplitSettings {
                    orientation: if vertical { crate::workgroup::Orientation::Vertical } else { crate::workgroup::Orientation::Horizontal },
                    side: if before { crate::workgroup::Side::LeadingOrTop } else { crate::workgroup::Side::TrailingOrBottom },
                    location: fraction,
                };
                (config, Some(parent), Some(settings))
            }
            SpawnStep::Tab { config, parent } => (config, Some(parent), None),
        };
        let Some(cfg) = w.session(&config_id) else { continue };
        if !approved.allows(&cfg.command) {
            continue;
        }
        let Some(position) = pos_ids.iter().position(|id| id == &config_id) else { continue };
        let waiting = crate::workgroup::TmuxSkeleton::starts_waiting(cfg.mode);
        let cmd = if waiting {
            crate::tmux_persist::WG_WAITING_SCRIPT.to_string()
        } else {
            plan_cmd(&cfg.command)?.unwrap_or_default()
        };
        let script = crate::tmux_persist::wg_member_script(&cmd, dir, instance_id);
        out.push(PlannedTmuxSpawn { config_id, parent_id, position, waiting, split, script });
    }
    Ok(Some(out))
}

fn dispatch_tmux_spawns_to(
    t: &mut super::tmux_ui::TmuxGw,
    leader_tpane: u32,
    root_id: &str,
    slot_size: (u32, u32),
    instance_id: &str,
    planned: Vec<PlannedTmuxSpawn>,
) {
    let Some((session_id, _)) = t.ctl.session else { return };
    let leader_win = t.panes.get(&leader_tpane).map(|(_, win)| *win);
    for item in planned {
        let tag = crate::tmux_persist::WgPaneTag {
            instance_id: instance_id.to_string(),
            position: item.position,
            waiting: item.waiting,
        };
        match item.parent_id {
            None => {
                let cmds = crate::tmux_persist::wg_create_parked_peer_commands(
                    session_id,
                    instance_id,
                    item.position,
                    slot_size.0,
                    slot_size.1,
                    &item.script,
                    item.waiting,
                );
                t.ctl.spawn_workgroup_cmds(instance_id, &item.config_id, cmds, None, &mut t.gw);
            }
            Some(ref parent) if parent == root_id => {
                if let Some(settings) = item.split {
                    let cmds = crate::tmux_persist::wg_split_window_commands(
                        leader_tpane,
                        leader_win,
                        &settings,
                        &item.script,
                        &tag,
                    );
                    let tag_on_create = leader_win.is_none().then_some(tag);
                    t.ctl.spawn_workgroup_cmds(instance_id, &item.config_id, cmds, tag_on_create, &mut t.gw);
                } else {
                    let cmds = crate::tmux_persist::wg_new_window_commands(session_id, &item.script, &tag);
                    t.ctl.spawn_workgroup_cmds(instance_id, &item.config_id, cmds, None, &mut t.gw);
                }
            }
            Some(parent_config_id) => {
                t.wg_pending_children.push(super::tmux_ui::PendingTmuxMember {
                    instance_id: instance_id.to_string(),
                    config_id: item.config_id,
                    parent_config_id,
                    position: item.position,
                    waiting: item.waiting,
                    split: item.split,
                    script: item.script,
                });
            }
        }
    }
}

fn spawn_pending_tmux_children_in(
    t: &mut super::tmux_ui::TmuxGw,
    instance_id: &str,
    parent_config_id: &str,
    parent_tpane: u32,
    live: bool,
) {
    if !live {
        t.wg_pending_children.retain(|c| c.instance_id != instance_id);
        return;
    }
    let mut ready = Vec::new();
    let mut rest = Vec::new();
    for item in std::mem::take(&mut t.wg_pending_children) {
        if item.instance_id == instance_id && item.parent_config_id == parent_config_id {
            ready.push(item);
        } else {
            rest.push(item);
        }
    }
    t.wg_pending_children = rest;
    let Some((session_id, _)) = t.ctl.session else { return };
    let parent_win = t.panes.get(&parent_tpane).map(|(_, win)| *win);
    for item in ready {
        let tag = crate::tmux_persist::WgPaneTag {
            instance_id: instance_id.to_string(),
            position: item.position,
            waiting: item.waiting,
        };
        if let Some(settings) = item.split {
            let cmds = crate::tmux_persist::wg_split_window_commands(
                parent_tpane,
                parent_win,
                &settings,
                &item.script,
                &tag,
            );
            let tag_on_create = parent_win.is_none().then_some(tag);
            t.ctl.spawn_workgroup_cmds(instance_id, &item.config_id, cmds, tag_on_create, &mut t.gw);
        } else {
            let cmds = crate::tmux_persist::wg_new_window_commands(session_id, &item.script, &tag);
            t.ctl.spawn_workgroup_cmds(instance_id, &item.config_id, cmds, None, &mut t.gw);
        }
    }
}

fn record_missing_adopt_panes(t: &mut super::tmux_ui::TmuxGw, adoption: &crate::tmux_persist::WgAdoption) {
    for tpane in std::iter::once(adoption.leader_pane_id)
        .chain(adoption.peer_pane_ids.values().copied())
        .chain(adoption.member_pane_ids.iter().map(|(_, tp)| *tp))
    {
        if !t.panes.contains_key(&tpane) {
            t.wg_pending_adopt_panes.insert(tpane);
        }
    }
}

fn apply_late_tmux_adoption(
    t: &mut super::tmux_ui::TmuxGw,
    inst: &mut Instance,
    panes: &mut HashMap<PaneId, Pane>,
    adoption: &crate::tmux_persist::WgAdoption,
) -> bool {
    let mut linked = false;
    for (cid, tpane) in &adoption.member_pane_ids {
        if let Some(&(pid, _)) = t.panes.get(tpane) {
            if !inst.non_peers.iter().any(|(_, p)| *p == pid) {
                inst.non_peers.push((cid.clone(), pid));
                linked = true;
            }
            if let Some(p) = panes.get_mut(&pid) {
                p.workgroup = Some(inst.id.clone());
                p.force_default_end_action = true;
            }
        } else {
            t.wg_pending_adopt_panes.insert(*tpane);
        }
    }
    for (cid, tpane) in &adoption.peer_pane_ids {
        if let Some(&(pid, _)) = t.panes.get(tpane) {
            if let Some((_, slot)) = inst.peers.iter_mut().find(|(c, _)| c == cid)
                && *slot != Some(pid)
            {
                *slot = Some(pid);
                linked = true;
            }
            if let Some(p) = panes.get_mut(&pid) {
                p.workgroup = Some(inst.id.clone());
                p.force_default_end_action = true;
            }
        } else {
            t.wg_pending_adopt_panes.insert(*tpane);
        }
    }
    linked
}

fn choose_tmux_workgroup_waits(
    showing: Option<&scripts_alerts::Ask>,
    queued: &std::collections::VecDeque<scripts_alerts::Ask>,
    gw: PaneId,
    instance_id: &str,
) -> bool {
    scripts_alerts::waits(showing, queued, |t| matches!(
        t,
        scripts_alerts::Then::ChooseTmuxWorkgroup { gw: qgw, instance: qinst, .. }
            if *qgw == gw && qinst.instance_id == instance_id
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 13x5 final review M7: a refused trigger writes its log line once per session, workgroup and
    /// trigger (the trigger fires again every pass), and the pane's entries go with the pane.
    #[test]
    fn a_refused_workgroup_trigger_logs_once() {
        let src = include_str!("workgroup_app.rs").split("#[cfg(test)]").next().unwrap();
        let f = &src[src.find("fn trigger_enter_id(").unwrap()..];
        let f = &f[..f.find("if self.workgroups.restoring.declined").unwrap()];
        assert!(f.find("workgroup_refused_logged.insert((pane, id.clone(), what))").unwrap() < f.find("rlog!").unwrap(), "{f}");
        let gone = include_str!("mod.rs");
        let gone = &gone[gone.find("pub(super) fn pane_gone(").unwrap()..];
        assert!(gone[..gone.find("self.close_browser_view(id);").unwrap()].contains("self.workgroup_refused_logged.retain("));
    }

    fn inst(id: &str, leader: PaneId) -> Instance {
        let w = crate::workgroup::presets::coding_agent_plus_diff_plus_code_review(Some(("builtin.claudeCode", "MAIN", "DIFF", "REVIEW")), Some("Claude Code"));
        Instance {
            id: id.into(),
            leader,
            peers: vec![("MAIN".into(), Some(leader)), ("DIFF".into(), Some(leader + 1)), ("REVIEW".into(), None)],
            active: "MAIN".into(),
            non_peers: vec![("TAB".into(), leader + 2), ("DUP".into(), leader)],
            git_base: "HEAD".into(),
            code_review_model: crate::code_review::DEFAULT_MODEL.into(),
            provenance: String::new(),
            leader_title: None,
            group_before: None,
            torn_down: false,
            seq: 0,
            usage: HashMap::new(),
            approved: run::Approved::of(&w, &|_| run::MemberProfile::default()),
            git: None,
            review: Default::default(),
            browser_bindings: HashMap::new(),
            pending_variables: HashMap::new(),
            leader_conversation_id: None,
            tmux_gateway: None,
            tmux_ended_elsewhere: false,
            workgroup: w,
        }
    }

    /// The Cockpit and the snapshot list instances in the order they were entered, and a member once.
    #[test]
    fn instances_list_in_entry_order() {
        let mut all = Instances::default();
        for (id, leader) in [("wg-Z", 10), ("wg-A", 20), ("wg-M", 30)] {
            all.add(inst(id, leader));
        }
        assert_eq!(all.in_order().iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["wg-Z", "wg-A", "wg-M"], "entry order, not id order");
        let first = all.get("wg-Z").unwrap();
        assert_eq!(first.member_panes(), vec![("MAIN".to_string(), 10), ("DIFF".to_string(), 11), ("TAB".to_string(), 12)], "the leader first, a peer that has not started left out, a pane once");
        // Restoring an instance again gives it a later place.
        all.add(inst("wg-Z", 40));
        assert_eq!(all.in_order().last().map(|i| i.id.as_str()), Some("wg-Z"));
    }

    /// Final review minor 8: the answer to an entry question meets the same refusals as the question did
    /// (tmux, a replay or archive, the layout lock, the cap), any of which can change while it is up.
    #[test]
    fn the_answer_rechecks_every_entry_refusal() {
        let live = include_str!("workgroup_app.rs").split("#[cfg(test)]").next().unwrap();
        let quiet = &live[live.find("fn entry_refusal_quiet(").unwrap()..];
        let quiet = &quiet[..quiet.find("\n    }\n").unwrap()];
        for needed in ["tmux_io()", "in_instant_replay()", "layout_allowed_quiet(", "MAX_INSTANCES"] {
            assert!(quiet.contains(needed) || (quiet.contains("self.standing_refusal(pane)") && live.contains(needed)), "{needed}: {quiet}");
        }
        assert!(quiet.contains("self.standing_refusal(pane)"), "{quiet}");
        let asked = &live[live.find("fn entry_refusal(").unwrap()..];
        assert!(asked[..asked.find("\n    }\n").unwrap()].contains("self.standing_refusal(pane)"), "one list of refusals");
    }

    /// Final review 3a: Session Status labels a peer of the focused session's group with its peer-switch
    /// shortcut (`ToolStatus.shortcutString`, `peerSwitchShortcutLabel`), and any other hidden peer with the
    /// shortcut of the member shown in its slot, never with a tab or pane of its own.
    #[test]
    fn a_hidden_peers_status_row_names_its_own_shortcut() {
        let i = inst("wg-A", 10);
        assert_eq!(i.switch_label_of(10).as_deref(), peers::digit_label(1).as_deref(), "the leader is peer 1");
        assert_eq!(i.switch_label_of(11).as_deref(), peers::digit_label(2).as_deref(), "Diff is peer 2");
        assert_eq!(i.switch_label_of(12), None, "a tab is no peer");
        let ui = include_str!("toolbelt_more_ui.rs");
        let rows = &ui[ui.find("pub(super) fn status_rows(").unwrap()..ui.find("/// What Session Status shows").unwrap()];
        assert!(rows.contains("focus_group.and_then(|g| g.switch_label_of(id))"), "the focused group's peers show their peer label: {rows}");
        assert!(rows.contains("ordinal_of(&ordered, visible)"), "a hidden peer takes the shown member's place: {rows}");
    }

    /// Final review 3b: the base is iTerm2's built-in session variable gitBase on the leader, read from
    /// the live instance (so it is gone when the instance is, and a failed entry leaves none); no user
    /// variable is written for it.
    #[test]
    fn the_base_is_the_leaders_git_base_variable() {
        let mut all = Instances::default();
        let mut i = inst("wg-A", 10);
        i.git_base = "main".into();
        all.add(i);
        assert_eq!(all.git_base_of_leader(10), Some("main"));
        assert_eq!(all.git_base_of_leader(11), None, "only the leader carries it");
        assert_eq!(all.git_base_of_leader(99), None);
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for dir in [root.clone(), root.join("app")] {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let text = std::fs::read_to_string(e.path()).unwrap_or_default();
                let live = text.split("#[cfg(test)]").next().unwrap();
                assert!(!live.contains("\"user.gitBase\""), "{}", e.path().display());
            }
        }
        let vars = include_str!("prompted_ui.rs");
        assert!(vars.contains("git_base: self.workgroups.git_base_of_leader(pane)"), "the session variable reads the live instance");
        assert!(vars.contains("if let Some(base) = inputs.git_base {\n        v.session.insert(\"gitBase\", base);"), "the session variable comes from the live instance");
    }

    /// The facts the Cockpit, the snapshot and the clipping tools read come from one place.
    #[test]
    fn the_facts_are_wired() {
        let app = include_str!("workgroup_app.rs");
        let world = &app[app.find("pub(super) fn workgroup_world(").unwrap()..];
        assert!(world.contains("self.workgroups.in_order()") && world.contains("member_panes()"));
        let cockpit = include_str!("cockpit_app.rs");
        assert!(cockpit.contains("world.workgroups = self.workgroup_world()") && cockpit.contains("role: self.member_role_prefix(pane)"));
        let watch = include_str!("orch_watch_app.rs");
        assert!(watch.contains("self.orch_identity(&target)"), "watchers carry the real workgroup id and role");
    }

    /// A swap-back that worked never closes the leader, even when the group is in a background window
    /// (`self.tabs` is the current window's tabs only).
    #[test]
    fn swap_back_never_reads_the_current_windows_tabs() {
        let src = include_str!("workgroup_app.rs");
        let arm = &src[src.find("run::LeaderFate::SwapBack =>").unwrap()..src.find("run::LeaderFate::Close =>").unwrap()];
        assert!(!arm.contains("self.tabs"), "{arm}");
        assert!(arm.contains("leader_closes = !swapped && self.pane_window_id(inst.leader).is_none();"), "{arm}");
    }
    const MOD: &str = include_str!("mod.rs");
    const THIS: &str = include_str!("workgroup_app.rs");

    /// B1: the new one-shot is read once and emptied; the REPL's override and its four guards are untouched.
    #[test]
    fn workgroup_env_keeps_session_guards() {
        assert_eq!(MOD.matches("self.start_command_override.is_none() && self.start_env_override.is_none()").count(), 4, "the guards: the restart, the locale ask, start_pane_as and the injection");
        assert_eq!(MOD.matches("std::mem::take(&mut self.start_extra_env)").count(), 1, "read once and emptied");
        assert!(THIS.contains("self.start_extra_env = vec![format!(\"ITERM_WORKGROUP_ID={instance_id}\")]"));
        assert!(THIS.contains("run::valid_instance_id(instance_id)"), "only a minted id reaches the environment");
    }

    /// B2: a peer never enters the buried store.
    #[test]
    fn peers_are_never_buried() {
        let production = THIS.split("#[cfg(test)]").next().unwrap();
        for banned in ["bury_pane", "self.buried", "Burial", "disinter"] {
            assert!(!production.contains(banned), "{banned}");
        }
    }

    /// P18: nothing a program or a file supplies is logged.
    #[test]
    fn workgroup_logs_carry_only_names() {
        for line in THIS.lines().filter(|l| l.trim_start().starts_with("crate::rlog!(")) {
            assert!(line.contains("dlog::name("), "{line}");
        }
    }

    /// Every pane close reaches the teardown; the menu pick, the exit command and the close warning are wired.
    #[test]
    fn the_hooks_are_wired() {
        assert!(MOD.contains("self.workgroup_member_ended(id);"));
        // A program ending is not a termination (`iTermSessionWillTerminate` is the close): a Diff member's
        // command ends all the time and the group goes on.
        assert!(!include_str!("session_end_ui.rs").contains("workgroup_member_exited"));
        assert!(include_str!("menu.rs").contains("\"exitWorkgroup:\" =>"));
        assert!(include_str!("menu.rs").contains("self.workgroup_picked(id)"));
        assert!(include_str!("close_ui.rs").contains("self.workgroup_close_warning("));
        assert!(include_str!("scripts_alerts.rs").contains("Then::EnterWorkgroup { workgroup, pane, how, approved } =>"));
    }

    /// Task 8: a trigger only queues; the queue runs after the pass, an Enter never skips the question
    /// (`enter_workgroup` asks for every trigger), and an Exit never runs from outside a workgroup.
    #[test]
    fn workgroup_triggers_queue_and_ask() {
        let production = THIS.split("#[cfg(test)]").next().unwrap();
        let queue = &production[production.find("fn run_workgroup_triggers").unwrap()..production.find("/// Ends the members a teardown queued").unwrap()];
        assert!(queue.contains("self.enter_workgroup(&id, pane, Mechanism::Trigger)"), "{queue}");
        assert!(!queue.contains("enter_workgroup_now"), "a trigger never enters unasked");
        assert!(queue.contains("inst.leader != pane"), "leader-only exits only from the leader");
        assert!(queue.contains("self.workgroup_of(pane).is_some()"), "Enter is a no-op in a session already in a workgroup");
        let ui = include_str!("triggers_ui.rs");
        assert!(ui.contains("self.queue_workgroup_trigger(pane, super::workgroup_app::TriggerWork::Enter(param))"));
        assert!(!ui.contains("enter_workgroup("), "the pass itself never enters");
        assert!(production.contains("run_workgroup_triggers();\n        self.usage_tick();"), "after the pass, in the workgroup tick");
        // An imported or dynamic profile's trigger of these classes arrives off (13w).
        assert!(crate::triggers::IMPORT_OFF.contains(&"iTermEnterWorkgroupTrigger") && crate::triggers::IMPORT_OFF.contains(&"iTermExitWorkgroupTrigger"));
        // Any entry from a trigger asks: the trust ruling.
        assert!(crate::workgroup_run::needs_ask(crate::workgroup::Source::Person, crate::workgroup_run::Mechanism::Trigger, 1));
    }

    /// The peer swap: only `Layout::replace`, never a close or a reopen of layout space, never the
    /// buried store; the shown member's slot, focus and clippings travel; the teardown puts the leader back.
    #[test]
    fn peers_swap_in_place() {
        let production = THIS.split("#[cfg(test)]").next().unwrap();
        assert!(production.contains("layout.replace(from, to)"));
        assert!(production.contains("self.swap_slot(shown, inst.leader)"), "the teardown puts the leader back before the peers end");
        assert!(production.contains("self.clips.insert(to, state)"), "the group's clippings follow the slot");
        assert!(!production.contains("select_tab") && !production.contains("bring_forward"), "a swap never changes the selected tab or the window");
        assert!(include_str!("alerts_ui.rs").contains("self.reveal_as_peer(pane);"), "reveal shows a hidden peer first");
        assert!(MOD.contains("if self.peer_key(&press.stroke, chord) {"), "peer keys come after the global bindings");
        assert!(MOD.contains("(snapshot.peer_digits, snapshot.peer_keys) = self.peer_route_keys();"), "the hook takes the peers' chords");
    }

    /// `previousWorkgroupPeer:` and `nextWorkgroupPeer:` start disabled and the menu refresh enables them.
    #[test]
    fn peer_menu_follows_iterm2() {
        use crate::workgroup_peers::menu_enabled;
        // A pane in no workgroup has no peer group, a workgroup with one peer cannot cycle, two can.
        assert!(!menu_enabled(0) && !menu_enabled(1) && menu_enabled(2));
        let menu = include_str!("menu.rs");
        assert!(menu.contains("&& !matches!(item.selector.as_str(), \"previousWorkgroupPeer:\" | \"nextWorkgroupPeer:\")"), "disabled until a group is focused");
        assert!(THIS.contains("self.peer_menu_enabled(focused)"));
        assert!(THIS.contains("peers::menu_enabled(i.peers.len())"));
        assert!(menu.contains("self.peer_offset(id, if item.selector == \"nextWorkgroupPeer:\" { 1 } else { -1 })"));
        // The shortcuts stay Alt+Win+[ and ].
        for (selector, key) in [("previousWorkgroupPeer:", "["), ("nextWorkgroupPeer:", "]")] {
            let item = crate::menus::items().iter().find(|i| i.selector == selector).expect(selector);
            assert_eq!((item.key.as_str(), item.mods.clone()), (key, vec!["opt".to_string(), "cmd".to_string()]));
            assert!(!crate::commands::status(item).unavailable(), "{selector} is built");
        }
    }

    fn browser_wg() -> (Workgroup, String) {
        let mut w = Workgroup::new_empty("Browser Group");
        let root_id = w.sessions[0].unique_identifier.clone();
        w.sessions[0].display_name = "Chat".into();
        let peer_id = "PEER-B".to_string();
        w.sessions.push(SessionConfig {
            unique_identifier: peer_id.clone(),
            parent_id: Some(root_id),
            kind: crate::workgroup::Kind::Peer,
            profile_guid: None,
            command: String::new(),
            per_file_command: String::new(),
            url_string: "\\(user.browserURL)".into(),
            toolbar_items: vec![crate::workgroup::ToolbarItem::ModeSwitcher],
            display_name: "Browser".into(),
            mode: Mode::Regular,
            peer_switch_shortcut: None,
        });
        (w, peer_id)
    }

    fn browser_inst(w: Workgroup, leader: PaneId, peer_slot: Option<PaneId>) -> Instance {
        let root_id = w.sessions[0].unique_identifier.clone();
        let peer_id = w.sessions[1].unique_identifier.clone();
        Instance {
            id: "wg-browser-test".into(),
            leader,
            peers: vec![(root_id.clone(), Some(leader)), (peer_id, peer_slot)],
            active: root_id,
            non_peers: Vec::new(),
            git_base: "HEAD".into(),
            code_review_model: crate::code_review::DEFAULT_MODEL.into(),
            provenance: String::new(),
            leader_title: None,
            group_before: None,
            torn_down: false,
            seq: 1,
            usage: HashMap::new(),
            approved: run::Approved::of(&w, &|_| run::MemberProfile::default()),
            git: None,
            review: Default::default(),
            browser_bindings: HashMap::new(),
            pending_variables: HashMap::new(),
            leader_conversation_id: None,
            tmux_gateway: None,
            tmux_ended_elsewhere: false,
            workgroup: w,
        }
    }

    #[test]
    fn a_browser_url_with_a_variable_follows_it() {
        let (w, _) = browser_wg();
        let peer_cfg = w.sessions[1].clone();
        let mut inst = browser_inst(w, 10, Some(11));
        let mut api_vars = crate::api_vars::Store::default();
        let mut globals = Globals::empty(std::path::Path::new("wg-browser-nav-test.toml"));
        let mut navs = Vec::new();
        inst.install_browser_binding(11, &peer_cfg, true, &mut api_vars, &mut globals, &mut navs);
        assert!(navs.is_empty(), "initial unset variable navigates nowhere");

        // Rejects non-http/https and missing host.
        for bad in ["javascript:alert(1)", "file:///etc/passwd", "iterm2-about:history", "https://", "http:///path"] {
            let got = inst.set_member_variable("Browser", "user.browserURL", serde_json::json!(bad), &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs);
            assert!(got.is_err(), "refused {bad}");
            // The binding ignores it too, however the variable came to hold it.
            api_vars.set_user(crate::api_vars::Scope::Session, "11", "user.browserURL", serde_json::json!(bad)).unwrap();
            inst.notify_browser_var_changed(11, true, &api_vars, &mut globals, &mut navs);
            assert!(navs.is_empty(), "rejected {bad}");
        }

        // Valid URL navigates once, and repeating the same URL does not re-navigate.
        inst.set_member_variable("Browser", "user.browserURL", serde_json::json!("https://example.com/one"), &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs).unwrap();
        assert_eq!(navs, vec![(11, "https://example.com/one".to_string())]);
        inst.set_member_variable("Browser", "user.browserURL", serde_json::json!("https://example.com/one"), &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs).unwrap();
        assert_eq!(navs.len(), 1, "same URL does not reload");
        inst.set_member_variable("Browser", "user.browserURL", serde_json::json!("https://example.com/two"), &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs).unwrap();
        assert_eq!(navs, vec![(11, "https://example.com/one".to_string()), (11, "https://example.com/two".to_string())]);
    }

    #[test]
    fn an_unset_variable_loads_nothing() {
        let (w, _) = browser_wg();
        let peer_cfg = w.sessions[1].clone();
        let mut inst = browser_inst(w, 10, Some(11));
        let mut api_vars = crate::api_vars::Store::default();
        let mut globals = Globals::empty(std::path::Path::new("wg-unset-test.toml"));
        let mut navs = Vec::new();
        inst.install_browser_binding(11, &peer_cfg, true, &mut api_vars, &mut globals, &mut navs);
        assert!(navs.is_empty());
        inst.set_member_variable("Browser", "user.browserURL", serde_json::json!(""), &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs).unwrap();
        assert!(navs.is_empty());
        inst.set_member_variable("Browser", "user.browserURL", serde_json::Value::Null, &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs).unwrap();
        assert!(navs.is_empty());
        // Setting null after a valid page leaves the page alone rather than blanking it.
        inst.set_member_variable("Browser", "user.browserURL", serde_json::json!("https://example.com/kept"), &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs).unwrap();
        inst.set_member_variable("Browser", "user.browserURL", serde_json::Value::Null, &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs).unwrap();
        assert_eq!(navs, vec![(11, "https://example.com/kept".to_string())]);
    }

    #[test]
    fn set_var_peer_name_reaches_the_peer() {
        let (w, peer_id) = browser_wg();
        let peer_cfg = w.sessions[1].clone();
        // Unspawned peer queues pending variables, case-insensitive name lookup.
        let mut inst = browser_inst(w, 10, None);
        inst.leader_conversation_id = Some("conv-1".into());
        let mut api_vars = crate::api_vars::Store::default();
        let mut globals = Globals::empty(std::path::Path::new("wg-peer-test.toml"));
        let mut navs = Vec::new();
        let (set, failed, pending, _, _) = inst.set_member_variable("bRoWsEr", "user.browserURL", serde_json::json!("https://example.com/pending"), &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs).unwrap();
        assert_eq!((set, failed, pending), (0, 0, 1));
        assert!(navs.is_empty());
        // Peer joins and receives pending variable, navigating and recording into conversation memory.
        inst.peers[1].1 = Some(11);
        let saved = inst.install_browser_binding(11, &peer_cfg, true, &mut api_vars, &mut globals, &mut navs);
        assert!(saved);
        assert_eq!(navs, vec![(11, "https://example.com/pending".to_string())]);
        assert_eq!(crate::workgroup::browser_memory_values(&globals, "conv-1", &peer_id).unwrap()["user.browserURL"], "https://example.com/pending");

        // Fresh instance resuming conv-1 brings back the remembered URL.
        let (w2, _) = browser_wg();
        let mut inst2 = browser_inst(w2, 20, Some(21));
        inst2.leader_conversation_id = Some("conv-1".into());
        let mut navs2 = Vec::new();
        inst2.install_browser_binding(21, &peer_cfg, true, &mut api_vars, &mut globals, &mut navs2);
        assert_eq!(navs2, vec![(21, "https://example.com/pending".to_string())]);
    }

    #[test]
    fn browser_member_falls_back_only_without_engine() {
        let why_os = format!("Browser is not available on {} yet", crate::platform::OS_NAME);
        let mut pane = crate::pane::Pane::idle(42, 80, 24);
        let mut banner_shown = None;
        let made = browser_member_outcome(Err(why_os.clone()), |why| {
            let why = why.expect("unavailable reason");
            banner_shown = Some(why.to_string());
            pane.feed_output(format!("{why}\r\n").as_bytes());
            Some(42)
        });
        assert!(matches!(made, Made::Pane(42)));
        assert_eq!(banner_shown.as_deref(), Some(why_os.as_str()));
        let text = pane.screen().line_text(0);
        assert!(text.contains(&why_os), "stand-in pane reports reason: {text:?}");
        // Even if stand-in fails to allocate, browser unavailability never returns Made::Failed for the group.
        let skipped = browser_member_outcome(Err(why_os.clone()), |_| None);
        assert!(matches!(skipped, Made::Skipped));
        // When an engine is available, starting returns Made::Pane and a start failure returns Made::Failed.
        let started = browser_member_outcome(Ok(()), |why| {
            assert!(why.is_none());
            Some(99)
        });
        assert!(matches!(started, Made::Pane(99)));
        assert!(matches!(browser_member_outcome(Ok(()), |_| None), Made::Failed));

        // Workgroup variable browser binding follows whether a real browser pane spawned (never on a stand-in).
        let (w, _) = browser_wg();
        let peer_cfg = w.sessions[1].clone();
        let mut inst = browser_inst(w, 10, Some(11));
        let mut api_vars = crate::api_vars::Store::default();
        let mut globals = Globals::empty(std::path::Path::new("wg-avail-test.toml"));
        let mut navs = Vec::new();
        let avail = crate::platform::browser::available().map_err(|u| u.to_string());
        if matches!(crate::platform::OS_NAME, "Windows" | "macOS") {
            assert!(avail.is_ok());
        }
        let is_browser = avail.is_ok();
        inst.install_browser_binding(11, &peer_cfg, is_browser, &mut api_vars, &mut globals, &mut navs);
        inst.set_member_variable("Browser", "user.browserURL", serde_json::json!("https://example.com/ok"), &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs).unwrap();
        if is_browser {
            assert_eq!(navs, vec![(11, "https://example.com/ok".to_string())]);
        } else {
            assert_eq!(avail.unwrap_err(), why_os);
            assert!(navs.is_empty());
        }
    }

    #[test]
    fn remote_peer_ssh_jumps_and_restart_are_wired() {
        let src = include_str!("workgroup_app.rs");
        let spawn_fn = &src[src.find("fn spawn_member(").unwrap()..src.find("fn next_framer_pane_token(").unwrap()];
        assert!(spawn_fn.contains("RemotePeerLaunch::SshJumps") && spawn_fn.contains("start_jumps_override"));

        let restart_fn = &src[src.find("pub(super) fn try_restart_remote_workgroup_member(").unwrap()..];
        let restart_fn = &restart_fn[..restart_fn.find("\n    }").unwrap()];
        assert!(restart_fn.contains("PeerLaunchRoute::FramerPane") && restart_fn.contains("PeerLaunchRoute::SshJumps"));
    }

    fn mk_session(id: &str, parent_id: Option<&str>, kind: crate::workgroup::Kind) -> crate::workgroup::SessionConfig {
        crate::workgroup::SessionConfig {
            unique_identifier: id.into(),
            parent_id: parent_id.map(str::to_string),
            kind,
            profile_guid: None,
            command: String::new(),
            per_file_command: String::new(),
            url_string: String::new(),
            toolbar_items: Vec::new(),
            display_name: String::new(),
            mode: crate::workgroup::Mode::Regular,
            peer_switch_shortcut: None,
        }
    }

    #[test]
    fn tmux_member_commands_report_errors_route_splits_and_skip_local_path() {
        use crate::workgroup::{Kind, Orientation, Side, SplitSettings, Workgroup};

        // 1. Remote binary missing from local PATH still plans safely; git & bad expressions error.
        let plan_remote = |tpl: &str| {
            super::plan_command_tmux_with(tpl, "main", &|p| {
                let s = p.to_string_lossy();
                (s == "git").then(|| std::path::PathBuf::from("/usr/bin/git"))
            })
        };
        assert_eq!(plan_remote("remote-tool --base \\(gitBase)").unwrap().as_deref(), Some("remote-tool --base main"));
        assert!(plan_remote("git diff \\(gitBase)").is_err());
        assert!(plan_remote("remote-tool \\(badExpr)").is_err());

        let plain_profile = |_: Option<&str>| run::MemberProfile::default();
        let default_split = || SplitSettings { orientation: Orientation::Vertical, side: Side::TrailingOrBottom, location: 0.5 };
        let mut s_bad = mk_session("S1", Some("R"), Kind::Split(default_split()));
        s_bad.command = "git log".into();
        let wg_bad = Workgroup {
            unique_identifier: "wg-bad".into(),
            name: "Bad".into(),
            sessions: vec![
                mk_session("R", None, Kind::Root),
                s_bad,
            ],
        };
        let approved_bad = run::Approved::of(&wg_bad, &plain_profile);
        let err = super::plan_tmux_spawns_inner(&wg_bad, "wg-inst-1", Some("/tmp/repo"), &approved_bad, &|cmd| plan_remote(cmd));
        assert!(err.is_err(), "command errors must be reported, not swallowed");

        // 2. Nested split routes to its parent split once tmux creates S1's pane, and scripts export ITERM_WORKGROUP_ID.
        let mut s1 = mk_session(
            "S1",
            Some("R"),
            Kind::Split(SplitSettings { orientation: Orientation::Vertical, side: Side::TrailingOrBottom, location: 0.5 }),
        );
        s1.command = "remote-a --base \\(gitBase)".into();
        let mut s2 = mk_session(
            "S2",
            Some("S1"),
            Kind::Split(SplitSettings { orientation: Orientation::Horizontal, side: Side::LeadingOrTop, location: 0.25 }),
        );
        s2.command = "remote-b".into();
        let wg_nested = Workgroup {
            unique_identifier: "wg-nest".into(),
            name: "Nested".into(),
            sessions: vec![
                mk_session("R", None, Kind::Root),
                s1,
                s2,
            ],
        };
        let approved_ok = run::Approved::of(&wg_nested, &plain_profile);
        let planned = super::plan_tmux_spawns_inner(&wg_nested, "wg-inst-9", Some("/tmp/dir"), &approved_ok, &|cmd| plan_remote(cmd))
            .expect("ok")
            .expect("plan");
        assert!(planned.iter().all(|p| p.script.contains("export ITERM_WORKGROUP_ID='wg-inst-9'")));

        let mut ctl = crate::tmux_controller::Controller::new(100);
        let mut gw_init = crate::tmux_gateway::Gateway::new("\r");
        ctl.version_known(Some(3.4), false, false, &mut gw_init);
        ctl.session = Some((0, "main".into()));
        let mut t = crate::app::tmux_ui::TmuxGw::new("\r", true, "c".into(), ctl, "d".into());
        t.gw.enable_writes();
        t.panes.insert(10, (100, 3)); // leader %10 in window @3
        t.gw.take_writes();

        super::dispatch_tmux_spawns_to(&mut t, 10, "R", (80, 24), "wg-inst-9", planned);
        let first_out = String::from_utf8_lossy(&t.gw.take_writes()).to_string();
        assert!(first_out.contains("split-window -P -F '#{pane_id}' -h -l 50% -t %10 "), "{first_out}");
        assert!(first_out.contains("set -p -t @3 @iterm2_wg "), "{first_out}");
        assert!(first_out.contains("select-pane -t %10"), "{first_out}");
        assert!(!first_out.contains("-l 25%"), "nested S2 waits for S1 pane id: {first_out}");
        assert_eq!(t.wg_pending_children.len(), 1);
        assert_eq!(t.wg_pending_children[0].parent_config_id, "S1");

        // Once tmux replies %42 for S1, S2 dispatches targeting %42 (NOT %10!).
        super::spawn_pending_tmux_children_in(&mut t, "wg-inst-9", "S1", 42, true);
        let child_out = String::from_utf8_lossy(&t.gw.take_writes()).to_string();
        assert!(child_out.contains("split-window -P -F '#{pane_id}' -v -b -l 25% -t %42 "), "{child_out}");
        assert!(child_out.contains("select-pane -t %42"), "{child_out}");
        assert!(t.wg_pending_children.is_empty());
    }

    #[test]
    fn late_tmux_member_and_peer_panes_link_after_opening() {
        use crate::workgroup::{Kind, Orientation, Side, SplitSettings, Workgroup};
        let wg = Workgroup {
            unique_identifier: "wg-late".into(),
            name: "Late".into(),
            sessions: vec![
                mk_session("R", None, Kind::Root),
                mk_session("P1", Some("R"), Kind::Peer),
                mk_session(
                    "S1",
                    Some("R"),
                    Kind::Split(SplitSettings { orientation: Orientation::Vertical, side: Side::TrailingOrBottom, location: 0.5 }),
                ),
            ],
        };
        let mut t = crate::app::tmux_ui::TmuxGw::new(
            "\r",
            true,
            "c".into(),
            crate::tmux_controller::Controller::new(100),
            "d".into(),
        );
        t.panes.insert(1, (101, 0)); // only leader %1 is open initially
        let adoption = crate::tmux_persist::WgAdoption {
            instance_id: "wg-inst-late".into(),
            workgroup: wg.clone(),
            git_base: "HEAD".into(),
            leader_pane_id: 1,
            member_pane_ids: [("S1".into(), 5)].into_iter().collect(),
            peer_pane_ids: [("P1".into(), 6)].into_iter().collect(),
            active_config_id: "R".into(),
            nested_active_config_ids: Default::default(),
            code_review_model: None,
        };
        super::record_missing_adopt_panes(&mut t, &adoption);
        assert!(t.wg_pending_adopt_panes.contains(&5), "missing split pane tracked");
        assert!(t.wg_pending_adopt_panes.contains(&6), "missing peer pane tracked");

        let mut panes = HashMap::new();
        panes.insert(101, crate::pane::Pane::idle(101, 80, 24));
        panes.insert(105, crate::pane::Pane::idle(105, 80, 24));
        panes.insert(106, crate::pane::Pane::idle(106, 80, 24));
        let mut inst = Instance {
            id: "wg-inst-late".into(),
            workgroup: wg,
            leader: 101,
            peers: vec![("R".into(), Some(101)), ("P1".into(), None)],
            active: "R".into(),
            non_peers: Vec::new(),
            git_base: "HEAD".into(),
            code_review_model: String::new(),
            provenance: String::new(),
            leader_title: None,
            group_before: None,
            torn_down: false,
            seq: 1,
            usage: HashMap::new(),
            approved: run::Approved::of(&Workgroup::new_empty("Late"), &|_| run::MemberProfile::default()),
            git: None,
            review: Default::default(),
            browser_bindings: HashMap::new(),
            pending_variables: HashMap::new(),
            leader_conversation_id: None,
            tmux_gateway: Some(1),
            tmux_ended_elsewhere: false,
        };

        // Simulate tmux_pane registering %5 and %6 and removing them from wg_pending_adopt_panes.
        t.panes.insert(5, (105, 0));
        t.panes.insert(6, (106, 1));
        assert!(t.wg_pending_adopt_panes.remove(&5));
        assert!(t.wg_pending_adopt_panes.remove(&6));
        super::apply_late_tmux_adoption(&mut t, &mut inst, &mut panes, &adoption);

        assert_eq!(inst.non_peers, vec![("S1".into(), 105)]);
        assert_eq!(inst.pane_of("P1"), Some(106));
        assert_eq!(panes[&105].workgroup.as_deref(), Some("wg-inst-late"));
        assert_eq!(panes[&106].workgroup.as_deref(), Some("wg-inst-late"));
        assert!(t.wg_pending_adopt_panes.is_empty());
    }

    #[test]
    fn choose_tmux_workgroup_does_not_stack_duplicate_dialogs() {
        let mk_ask = |gw: PaneId, inst_id: &str| {
            let inst = crate::tmux_persist::WgInstance {
                instance_id: inst_id.into(),
                record: crate::tmux_persist::WgInstanceRecord {
                    version: 1,
                    workgroup_id: "wg".into(),
                    git_base: "HEAD".into(),
                    skeleton: crate::workgroup::TmuxSkeleton::from_workgroup(&Workgroup::new_empty("WG")).unwrap(),
                    code_review_model: None,
                    unknown_fields: Default::default(),
                },
                pane_for_position: [(0, 1)].into_iter().collect(),
                size_for_position: Default::default(),
                peer_groups: Default::default(),
                waiting_positions: Default::default(),
                missing_positions: Default::default(),
                parked_window_ids: Default::default(),
                problems: Vec::new(),
            };
            super::scripts_alerts::ask(
                "Choose a Workgroup",
                "body",
                &["A", "Leave as Ordinary Panes"],
                None,
                crate::warnings::Kind::Persistent,
                super::scripts_alerts::Then::ChooseTmuxWorkgroup {
                    gw,
                    instance: Box::new(inst),
                    candidates: Vec::new(),
                    session_name: "main".into(),
                },
            )
        };

        let mut queued = std::collections::VecDeque::new();
        assert!(!super::choose_tmux_workgroup_waits(None, &queued, 10, "inst-1"));
        queued.push_back(mk_ask(10, "inst-1"));
        assert!(super::choose_tmux_workgroup_waits(None, &queued, 10, "inst-1"), "already queued");
        assert!(!super::choose_tmux_workgroup_waits(None, &queued, 10, "inst-2"), "different instance still asks");
        assert!(!super::choose_tmux_workgroup_waits(None, &queued, 20, "inst-1"), "different gateway still asks");
        let showing = mk_ask(10, "inst-1");
        assert!(super::choose_tmux_workgroup_waits(Some(&showing), &std::collections::VecDeque::new(), 10, "inst-1"), "already showing");
    }

    #[test]
    fn detaching_keeps_the_peer_and_leader_in_view() {
        let tui = include_str!("tmux_ui.rs").split("#[cfg(test)]").next().unwrap();
        let disc = tui.split("pub(super) fn tmux_disconnected(").nth(1).unwrap().split("\n    }\n").next().unwrap();
        assert!(disc.contains("force_default_end_action = true"));
        assert!(disc.contains("teardown_workgroup"));
        assert!(disc.find("self.tmux.remove(&pane)").unwrap() < disc.find("teardown_workgroup").unwrap());
        assert!(disc.find("teardown_workgroup").unwrap() < disc.find("tmux_end_panes").unwrap());
        assert!(disc.contains("mark_state_dirty"));

        // When disconnected, in-tab panes (shown peer, non-peer split) stay in view, while parked
        // hidden panes (even a parked leader when tmux is disconnected) close rather than leak.
        assert!(crate::workgroup_peers::should_keep_peer_on_teardown(true, false, true));
        assert!(!crate::workgroup_peers::should_keep_peer_on_teardown(true, false, false));
        assert!(crate::workgroup_peers::should_keep_peer_on_teardown(true, true, false));
    }

    #[test]
    fn a_late_leader_window_adopts_the_workgroup() {
        let wg = crate::workgroup::Workgroup {
            unique_identifier: "wg-def".into(),
            name: "Late Leader".into(),
            sessions: vec![
                mk_session("root", None, crate::workgroup::Kind::Root),
                mk_session("peer", Some("root"), crate::workgroup::Kind::Peer),
                mk_session(
                    "split",
                    Some("root"),
                    crate::workgroup::Kind::Split(crate::workgroup::SplitSettings {
                        orientation: crate::workgroup::Orientation::Vertical,
                        side: crate::workgroup::Side::TrailingOrBottom,
                        location: 0.5,
                    }),
                ),
            ],
        };
        let ctl = crate::tmux_controller::Controller::new(1);
        let mut t = super::super::tmux_ui::TmuxGw::new("\r", true, "c".into(), ctl, "dcs".into());
        // Leader tmux pane 0 is missing, peer 2 already opened parked.
        t.panes.insert(2, (20, 102));
        let adoption = crate::tmux_persist::WgAdoption {
            instance_id: "inst-late".into(),
            workgroup: wg.clone(),
            git_base: "HEAD".into(),
            leader_pane_id: 0,
            member_pane_ids: [("split".into(), 1)].into_iter().collect(),
            peer_pane_ids: [("peer".into(), 2)].into_iter().collect(),
            active_config_id: "root".into(),
            nested_active_config_ids: Default::default(),
            code_review_model: None,
        };
        super::record_missing_adopt_panes(&mut t, &adoption);
        assert!(t.wg_pending_adopt_panes.contains(&0));
        assert!(t.wg_pending_adopt_panes.contains(&1));
        assert!(!t.wg_pending_adopt_panes.contains(&2));

        // Later leader pane 0 arrives: late adoption links members and pins end action.
        t.panes.insert(0, (10, 100));
        t.panes.insert(1, (11, 100));
        let mut panes = HashMap::from([
            (10, crate::pane::Pane::tmux(10, 99, 0, 80, 24)),
            (11, crate::pane::Pane::tmux(11, 99, 1, 40, 24)),
            (20, crate::pane::Pane::tmux(20, 99, 2, 40, 24)),
        ]);
        let mut inst = Instance {
            id: "inst-late".into(),
            workgroup: wg.clone(),
            leader: 10,
            peers: vec![("root".into(), Some(10)), ("peer".into(), None)],
            active: "root".into(),
            non_peers: Vec::new(),
            git_base: "HEAD".into(),
            code_review_model: String::new(),
            provenance: String::new(),
            leader_title: None,
            group_before: None,
            torn_down: false,
            seq: 0,
            usage: HashMap::new(),
            approved: run::Approved::default(),
            git: super::workgroup_git_app::GitSide::for_workgroup(&adoption.workgroup),
            review: Default::default(),
            browser_bindings: HashMap::new(),
            pending_variables: HashMap::new(),
            leader_conversation_id: None,
            tmux_gateway: Some(99),
            tmux_ended_elsewhere: false,
        };
        assert!(super::apply_late_tmux_adoption(&mut t, &mut inst, &mut panes, &adoption));
        assert_eq!(inst.peers[1].1, Some(20));
        assert_eq!(inst.non_peers, vec![("split".to_string(), 11)]);
        assert!(panes[&11].force_default_end_action);
        assert!(panes[&20].force_default_end_action);
        let src = include_str!("workgroup_app.rs").split("#[cfg(test)]").next().unwrap();
        let adopt_fn = src.split("fn adopt_tmux_workgroup_instance(").nth(1).unwrap().split("\n    }\n").next().unwrap();
        assert!(adopt_fn.contains("self.relayout()"));
    }

    #[test]
    fn ending_leaves_peers_to_tmux() {
        let src = include_str!("workgroup_app.rs").split("#[cfg(test)]").next().unwrap();
        let td = src.split("fn teardown_workgroup(").nth(1).unwrap().split("\n    }\n").next().unwrap();
        assert!(td.contains("if inst.tmux_gateway.is_none()"), "tmux workgroups must not locally swap_slot on teardown");
        assert!(td.contains("should_keep_peer_on_teardown"), "in-tab peers stay for tmux to tear down while parked ones close");
        let act = src.split("pub(super) fn activate_peer(").nth(1).unwrap().split("\n    }\n").next().unwrap();
        assert!(act.contains("switch_tmux_peer"), "tmux peer switch sends tmux command rather than local swap_slot");
    }

    #[test]
    fn filter_stand_ins_fit_their_view() {
        let mut p = crate::pane::Pane::tmux(1, 99, 5, 80, 24);
        assert_eq!(p.own_size(), (80, 24));
        assert!(!p.in_view());
        p.show_view(crate::screen::Screen::new(80, 24));
        assert!(p.in_view());
        assert!(p.resize(80, 27), "stand-in view must resize even when tmux pins own_size at 80x24");
        assert_eq!(p.screen().term().columns(), 80);
        assert_eq!(p.screen().term().screen_lines(), 27);
        assert_eq!(p.own_size(), (80, 24), "pane's own live screen keeps tmux's size");
        let tb = include_str!("workgroup_toolbar_ui.rs").split("#[cfg(test)]").next().unwrap();
        let member_fn = tb.split("pub(super) fn workgroup_toolbar_member(").nth(1).unwrap().split("\n    }\n").next().unwrap();
        assert!(member_fn.contains("!p.in_view()"), "workgroup toolbar hides on filtered stand-ins");
        assert!(!member_fn.contains("tmux_io().is_none()"), "tmux workgroup members wear their toolbar when not filtered");
    }

    #[test]
    fn tmux_peer_switch_waits_for_layout_change_before_updating_active() {
        let src = include_str!("workgroup_app.rs").split("#[cfg(test)]").next().unwrap();
        let act = src.split("pub(super) fn activate_peer(").nth(1).unwrap().split("\n    }\n").next().unwrap();
        let tmux_arm = act.split("if let Some(gw) = inst.tmux_gateway").nth(1).unwrap().split("return true;").next().unwrap();
        assert!(tmux_arm.contains("switch_tmux_peer"));
        assert!(!tmux_arm.contains("i.active = id.to_string()"), "tmux switch must not overwrite inst.active before %layout-change confirms");
        let late_arm = src.split("Refresh membership for already-adopted").nth(1).unwrap().split("fn adopt_tmux_workgroup_instance").next().unwrap();
        assert!(late_arm.contains("self.menus_dirty = true;"));
    }

    #[test]
    fn workgroup_peer_starting_directory_is_wired_by_leader_kind() {
        use crate::workgroup_run::{LeaderKind, WorkgroupPeerStartingDirectory};

        let local_shell = Pane::idle(1, 80, 24);
        let local_tmux = Pane::tmux(2, 10, 0, 80, 24);
        let remote_tmux = Pane::tmux(3, 20, 0, 80, 24);
        let mut ssh_leader = Pane::idle(4, 80, 24);
        let mut cond = crate::conductor::Conductor::new(crate::conductor::Setup::default(), None, "P");
        cond.framed_pid = Some(100);
        ssh_leader.conductor = Some(Box::new(cond));

        let gw_local = |gw: PaneId| gw == 10;

        // 1. Local shell -> LocalShell -> LeadersCurrentDirectory.
        assert_eq!(super::leader_kind_of(Some(&local_shell), false, gw_local, false), LeaderKind::LocalShell);

        // 2. Non-tmux SSH Integration leader -> SshIntegration even when runs_on_remote_host == false
        //    (e.g. diff / fallback branch in spawn_member).
        assert_eq!(super::leader_kind_of(Some(&ssh_leader), true, gw_local, false), LeaderKind::SshIntegration);
        assert_eq!(super::leader_kind_of(Some(&ssh_leader), true, gw_local, true), LeaderKind::SshIntegration);
        assert_eq!(
            WorkgroupPeerStartingDirectory::for_leader(LeaderKind::SshIntegration),
            WorkgroupPeerStartingDirectory::LeadersDirectoryOnHost
        );

        // 3. Local tmux server -> TmuxLocalServer -> LeadersCurrentDirectory.
        assert_eq!(super::leader_kind_of(Some(&local_tmux), false, gw_local, false), LeaderKind::TmuxLocalServer);

        // 4. Remote tmux server (including over SSH Integration) -> TmuxOtherServer for outside
        //    peers (`runs_on_remote_host == false`) -> HomeDirectory, and SshIntegration for remote
        //    host peers (`runs_on_remote_host == true`).
        assert_eq!(super::leader_kind_of(Some(&remote_tmux), false, gw_local, false), LeaderKind::TmuxOtherServer);
        assert_eq!(super::leader_kind_of(Some(&remote_tmux), true, gw_local, false), LeaderKind::TmuxOtherServer);
        assert_eq!(
            WorkgroupPeerStartingDirectory::for_leader(LeaderKind::TmuxOtherServer),
            WorkgroupPeerStartingDirectory::HomeDirectory
        );
        assert_eq!(super::leader_kind_of(Some(&remote_tmux), true, gw_local, true), LeaderKind::SshIntegration);

        let src = include_str!("workgroup_app.rs").split("#[cfg(test)]").next().unwrap();
        let spawn_fn = &src[src.find("fn spawn_member(").unwrap()..src.find("pub(super) fn workgroup_leader_kind(").unwrap()];
        assert!(spawn_fn.contains("workgroup_peer_start_folder(leader, false)"));
        assert!(spawn_fn.contains("workgroup_peer_start_folder(leader, true)"));
        assert!(spawn_fn.contains("workgroup_peer_start_path(leader, kind)"));
        let mod_rs = include_str!("mod.rs");
        assert!(mod_rs.contains("Some(crate::arrangement::Folder::Home) => (profile::home(), None)"));
    }

    fn file_url_refusal() -> String {
        let computer = if crate::platform::OS_NAME == "macOS" { "Mac" } else { "computer" };
        format!("\u{201c}file:///x\u{201d} can\u{2019}t be shown in the workgroup browser, which shows only http and https URLs. To show a local file, serve its folder from this {computer} with a command like python3 -m http.server --bind 127.0.0.1 and use the http://127.0.0.1 URL it prints.")
    }

    #[test]
    fn workgroup_browser_refuses_a_file_url() {
        let (w, _) = browser_wg();
        let peer_cfg = w.sessions[1].clone();
        let mut globals = Globals::empty(std::path::Path::new("wg-refuse-test.toml"));
        let mut navs = Vec::new();
        let value = serde_json::json!("file:///x");

        // A live member is judged by the binding it has: nothing is set.
        let mut inst = browser_inst(w.clone(), 10, Some(11));
        let mut api_vars = crate::api_vars::Store::default();
        inst.install_browser_binding(11, &peer_cfg, true, &mut api_vars, &mut globals, &mut navs);
        let got = inst.set_member_variable("Browser", "user.browserURL", value.clone(), &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs);
        assert_eq!(got.unwrap_err(), file_url_refusal());
        assert_eq!(lookup_user_var(&api_vars, 11, "user.browserURL"), None);
        // A variable the page does not follow takes anything.
        let got = inst.set_member_variable("Browser", "user.other", value.clone(), &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs);
        assert_eq!(got.unwrap().0, 1);
        // So does a live member with no binding (a terminal).
        let mut inst = browser_inst(w.clone(), 10, Some(12));
        let got = inst.set_member_variable("Browser", "user.browserURL", value.clone(), &|_| false, &|_| true, &mut api_vars, &mut globals, &mut navs);
        assert_eq!(got.unwrap().0, 1);

        // A member still starting is judged by its configured URL: nothing is queued.
        let mut inst = browser_inst(w.clone(), 10, None);
        let got = inst.set_member_variable("Browser", "user.browserURL", value.clone(), &|_| false, &|c| c.url_string == "\\(user.browserURL)", &mut api_vars, &mut globals, &mut navs);
        assert_eq!(got.unwrap_err(), file_url_refusal());
        assert!(inst.pending_variables.is_empty());
        // Unless it will not be a browser.
        let got = inst.set_member_variable("Browser", "user.browserURL", value.clone(), &|_| false, &|_| false, &mut api_vars, &mut globals, &mut navs);
        assert_eq!(got.unwrap().2, 1);
        // A URL the variable is only part of takes a path.
        let mut part = w;
        part.sessions[1].url_string = "https://github.com/\\(user.browserURL)".into();
        let mut inst = browser_inst(part, 10, None);
        let got = inst.set_member_variable("Browser", "user.browserURL", value, &|_| false, &|_| true, &mut api_vars, &mut globals, &mut navs);
        assert_eq!(got.unwrap().2, 1);
        assert!(navs.is_empty());
    }

    #[test]
    fn empty_value_still_unsets() {
        let (w, _) = browser_wg();
        let peer_cfg = w.sessions[1].clone();
        let mut inst = browser_inst(w, 10, Some(11));
        let mut api_vars = crate::api_vars::Store::default();
        let mut globals = Globals::empty(std::path::Path::new("wg-empty-value-test.toml"));
        let mut navs = Vec::new();
        inst.install_browser_binding(11, &peer_cfg, true, &mut api_vars, &mut globals, &mut navs);
        for value in [serde_json::json!(""), serde_json::json!("  \n"), serde_json::Value::Null] {
            let got = inst.set_member_variable("Browser", "user.browserURL", value, &|p| p == 11, &|_| true, &mut api_vars, &mut globals, &mut navs);
            assert_eq!(got.unwrap().0, 1);
        }
        assert!(navs.is_empty());
        assert!(crate::workgroup::browser_url_refusal("https://example.com/").is_none());
        assert!(crate::workgroup::browser_url_refusal("http://127.0.0.1:8000/a.html").is_none());
        assert!(crate::workgroup::browser_url_refusal("/Users/me/a.html").is_some());
        // A large value is not repeated whole.
        let long = crate::workgroup::browser_url_refusal(&format!("file:///{}", "a".repeat(5000))).unwrap();
        assert!(long.contains("file:///aaa") && long.chars().count() < 600, "{long}");
    }
}
