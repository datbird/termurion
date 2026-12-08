//! Remote `it2` over SSH integration in `App` (`Conductor+IT2.swift`).

use super::*;
use crate::conductor_it2::{IT2ClientContext, IT2RunPolicy, IT2StartRequest};
use crate::it2_host_grants::{
    self, add_grant, grants_for_identity, prompt_buttons, prompt_text, rekey_grant, remove_grant_host, verify_grant_file,
    IT2AuthorizationOutcome, IT2HostGrant,
};
use crate::it2_session::{self, Failure, It2Api, Listed};
use crate::ssh_files::FileSub;
use crate::ssh_session::It2Event;

const API_DISABLED_MSG: &str = "The Termurion Python API is not enabled (Settings > General > Magic).\n";
const PERMISSION_DENIED_MSG: &str = "Permission denied: Termurion API access was not granted for this session.\n";

fn epoch_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn bar_id_for(guid: &str) -> String {
    format!("it2-auth:{guid}")
}

struct AppIt2Api<'a> {
    app: &'a mut App,
}

impl It2Api for AppIt2Api<'_> {
    fn invoke(&mut self, session: Option<&str>, invocation: &str) -> Result<serde_json::Value, Failure> {
        self.app.invoke_sync_for_it2(session, invocation)
    }

    fn list_sessions(&mut self) -> Result<Vec<Listed>, String> {
        Ok(self.app.api_list_sessions_for_it2())
    }

    fn variables(&mut self, session: &str, names: &[&str]) -> Result<Vec<Option<String>>, String> {
        let req = crate::api_proto::pb::VariableRequest {
            scope: Some(crate::api_proto::pb::variable_request::Scope::SessionId(session.to_string())),
            get: names.iter().map(|s| (*s).to_string()).collect(),
            set: Vec::new(),
        };
        let resp = self.app.api_variable(&req);
        if let Some(status) = resp.status
            && status != crate::api_proto::pb::variable_response::Status::Ok as i32
        {
            return Err(format!("Variable request failed (status {status})"));
        }
        Ok(resp.values.into_iter().map(|v| (v != "null").then_some(v)).collect())
    }

    fn set_variables(&mut self, session: &str, sets: &[(&str, &str)]) -> Result<(), String> {
        let scope = if session == "all" {
            crate::api_proto::pb::variable_request::Scope::SessionId("all".to_string())
        } else {
            crate::api_proto::pb::variable_request::Scope::SessionId(session.to_string())
        };
        let req = crate::api_proto::pb::VariableRequest {
            scope: Some(scope),
            get: Vec::new(),
            set: sets
                .iter()
                .map(|(name, value)| crate::api_proto::pb::variable_request::Set {
                    name: Some((*name).to_string()),
                    value: Some((*value).to_string()),
                })
                .collect(),
        };
        let resp = self.app.api_variable(&req);
        if let Some(status) = resp.status
            && status != crate::api_proto::pb::variable_response::Status::Ok as i32
        {
            return Err(format!("Set variable failed (status {status})"));
        }
        Ok(())
    }
}

impl crate::cc_status::Api for AppIt2Api<'_> {
    fn invoke(&mut self, session: &str, invocation: &str) -> Result<serde_json::Value, String> {
        It2Api::invoke(self, Some(session), invocation).map_err(|f| f.reason().to_string())
    }
}

fn collect_node_sessions(node: &crate::api_model::ApiNode, window_id: &str, tab_id: &str, is_tmux: bool, out: &mut Vec<Listed>) {
    match node {
        crate::api_model::ApiNode::Leaf(s) => {
            let (cols, rows) = s.grid.unwrap_or((0, 0));
            out.push(Listed {
                id: s.id.clone(),
                title: s.title.clone(),
                cols,
                rows,
                window_id: window_id.to_string(),
                tab_id: tab_id.to_string(),
                is_tmux,
            });
        }
        crate::api_model::ApiNode::Split { children, .. } => {
            for c in children {
                collect_node_sessions(c, window_id, tab_id, is_tmux, out);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum VerifyStep {
    Ignore,
    RevokeAndContinue,
    RekeyAndApprove { new_host_key: String },
    NextOrFallback,
}

pub(super) fn grant_verify_step(
    globals: &crate::globals::Globals,
    conductor: Option<&crate::conductor::Conductor>,
    grant: &IT2HostGrant,
    content: &str,
    status: i32,
    for_revoke: bool,
    local_user: &str,
) -> VerifyStep {
    if !for_revoke {
        let Some(c) = conductor else {
            return VerifyStep::Ignore;
        };
        if !c.it2_proxy.auth_pending || c.it2_proxy.authorized.is_some() {
            return VerifyStep::Ignore;
        }
    }
    let verified = status == 0 && verify_grant_file(content, grant);
    if !verified {
        return VerifyStep::NextOrFallback;
    }
    if for_revoke {
        return VerifyStep::RevokeAndContinue;
    }
    if !it2_host_grants::grant_still_present(globals, grant) {
        return VerifyStep::NextOrFallback;
    }
    let Some(c) = conductor else {
        return VerifyStep::Ignore;
    };
    VerifyStep::RekeyAndApprove {
        new_host_key: c.identity().string_identifier(local_user),
    }
}

pub(super) fn should_persist_minted_grant(conductor: Option<&crate::conductor::Conductor>) -> bool {
    conductor.is_some_and(|c| c.it2_proxy.authorized == Some(true))
}

impl App {
    pub(super) fn invoke_sync_for_it2(&mut self, session: Option<&str>, invocation: &str) -> Result<serde_json::Value, Failure> {
        use super::script_ui::{Origin, ScopeSpec};
        let scope = match session {
            Some(s) => {
                let Ok(pane) = s.parse::<PaneId>() else {
                    return Err(Failure::Function("No such session".to_string()));
                };
                if pane.to_string() != s || !self.panes.contains_key(&pane) {
                    return Err(Failure::Function("No such session".to_string()));
                }
                ScopeSpec::Session { pane, frame: crate::api_vars::Values::new() }
            }
            None => ScopeSpec::App,
        };
        let key = self.script_next;
        self.script_next += 1;
        let pending = self.invoke(invocation, scope, crate::script_eval::Timeout::Never, true, Origin::RemoteIt2 { key });
        if let Some(result) = self.it2_sync_answers.remove(&key) {
            return result.map_err(|f| Failure::Function(f.reason));
        }
        if let Some(run_id) = pending {
            self.script_runs.remove(&run_id);
        }
        Err(Failure::Function("Invocation did not finish synchronously".to_string()))
    }

    pub(super) fn api_list_sessions_for_it2(&mut self) -> Vec<Listed> {
        let model = self.api_model(true);
        let mut out = Vec::new();
        for w in &model.windows {
            for t in &w.tabs {
                let tab_id = t.id.to_string();
                let is_tmux = t.tmux_window != "-1";
                collect_node_sessions(&t.root, &w.id, &tab_id, is_tmux, &mut out);
                for s in t.minimized.iter().chain(t.floating_panes.iter()) {
                    let (cols, rows) = s.grid.unwrap_or((0, 0));
                    out.push(Listed {
                        id: s.id.clone(),
                        title: s.title.clone(),
                        cols,
                        rows,
                        window_id: w.id.clone(),
                        tab_id: tab_id.clone(),
                        is_tmux,
                    });
                }
            }
        }
        for s in &model.buried {
            out.push(Listed {
                id: s.id.clone(),
                title: s.title.clone(),
                cols: 0,
                rows: 0,
                window_id: String::new(),
                tab_id: String::new(),
                is_tmux: false,
            });
        }
        out
    }

    /// Drains remote `it2` events produced by `pane`'s conductor chain.
    pub(super) fn ssh_it2_drain(&mut self, pane: PaneId) {
        let events = self.panes.get_mut(&pane).map(|p| p.take_ssh_it2_events()).unwrap_or_default();
        for ev in events {
            self.ssh_it2_handle_event(pane, ev);
        }
    }

    pub(super) fn ssh_it2_handle_event(&mut self, pane: PaneId, ev: It2Event) {
        match ev {
            It2Event::StartRun { guid, client_unique_id, display_name, req } => {
                self.it2_start_run(pane, &guid, &client_unique_id, &display_name, req);
            }
            It2Event::Cancel { guid, connid } => {
                if let Some(c) = self.panes.get_mut(&pane).and_then(|p| p.conductor_by_guid_mut(&guid)) {
                    c.it2_waiters.retain(|w| w.connid != connid);
                    c.it2_finish(&connid, 1);
                }
                self.ssh_apply(pane);
            }
            It2Event::GrantMinted { guid, grant } => {
                let conductor = self.panes.get(&pane).and_then(|p| p.conductor_by_guid(&guid));
                if should_persist_minted_grant(conductor) {
                    add_grant(&mut self.globals, grant);
                    self.save_globals();
                }
            }
            It2Event::DismissPrompt { guid } => {
                self.it2_dismiss_prompt(&guid);
            }
        }
    }

    pub(super) fn it2_dismiss_prompt(&mut self, guid: &str) {
        let bar_id = bar_id_for(guid);
        let panes: Vec<PaneId> = self.bars.keys().copied().collect();
        for p in panes {
            if let Some(queue) = self.bars.get_mut(&p)
                && queue.remove_by_id(&bar_id)
            {
                self.redraw();
            }
        }
    }

    fn it2_origin_session_id(&self, ssh_pane: PaneId, ctx: &IT2ClientContext) -> Option<String> {
        if self.tmux.contains_key(&ssh_pane) && ctx.environment.get("TMUX").is_some_and(|v| !v.is_empty()) {
            return None;
        }
        Some(ssh_pane.to_string())
    }

    /// Where an `it2` authorization prompt should appear for `ssh_pane`.
    /// Returns `None` when `ssh_pane` is a tmux gateway and `caller_tmux_pane` names a pane in
    /// another tmux session on the same server (no learned layout of this client holds it,
    /// `e9786b8bd`), so the request is refused at once without remembering a decision.
    fn it2_prompt_target_pane(&self, ssh_pane: PaneId, caller_tmux_pane: Option<&str>) -> Option<PaneId> {
        let Some(raw) = caller_tmux_pane else {
            return Some(ssh_pane);
        };
        let Some(num) = raw.strip_prefix('%').and_then(|s| s.parse::<u32>().ok()) else {
            return Some(ssh_pane);
        };
        let Some(t) = self.tmux.get(&ssh_pane) else {
            return Some(ssh_pane);
        };
        if !t.ctl.pane_is_in_known_layout(num) {
            return None;
        }
        Some(
            t.panes
                .get(&num)
                .map(|(pane_id, _)| *pane_id)
                .filter(|p| self.panes.contains_key(p))
                .unwrap_or(ssh_pane),
        )
    }

    /// Dismisses and fails any pending `it2` authorization prompts on `ssh_pane` when its tmux
    /// client detaches (`e9786b8bd`), so later calls on the connection are not stuck behind them.
    pub(super) fn it2_dismiss_pending_for_pane(&mut self, ssh_pane: PaneId) {
        let guids: Vec<String> = self
            .panes
            .get(&ssh_pane)
            .map(|p| {
                let mut out = Vec::new();
                let mut cur = p.conductor.as_deref();
                while let Some(c) = cur {
                    if c.it2_proxy.auth_pending {
                        out.push(c.guid.clone());
                    }
                    cur = c.parent.as_deref();
                }
                out
            })
            .unwrap_or_default();
        for guid in guids {
            self.it2_dismiss_prompt(&guid);
            self.it2_fail_pending_auth(ssh_pane, &guid);
        }
    }

    fn it2_start_run(&mut self, ssh_pane: PaneId, guid: &str, client_unique_id: &str, display_name: &str, req: IT2StartRequest) {
        let api_enabled = self.globals.bool(super::api_ui::ENABLE_KEY);
        let decision = self
            .panes
            .get(&ssh_pane)
            .and_then(|p| p.conductor_by_guid(guid))
            .and_then(|c| c.it2_proxy.authorized);
        match IT2RunPolicy::decide(&req.argv, api_enabled, decision) {
            IT2RunPolicy::ReportApiDisabled => {
                if let Some(c) = self.panes.get_mut(&ssh_pane).and_then(|p| p.conductor_by_guid_mut(guid)) {
                    c.it2_send_stderr(&req.connid, API_DISABLED_MSG);
                    c.it2_finish(&req.connid, 2);
                }
                self.ssh_apply(ssh_pane);
            }
            IT2RunPolicy::SucceedSilently => {
                if let Some(c) = self.panes.get_mut(&ssh_pane).and_then(|p| p.conductor_by_guid_mut(guid)) {
                    c.it2_finish(&req.connid, 0);
                }
                self.ssh_apply(ssh_pane);
            }
            IT2RunPolicy::PromptThenSucceedSilently => {
                let caller_pane = req.context.environment.get("TMUX_PANE").cloned();
                if let Some(c) = self.panes.get_mut(&ssh_pane).and_then(|p| p.conductor_by_guid_mut(guid)) {
                    c.it2_finish(&req.connid, 0);
                }
                self.ssh_apply(ssh_pane);
                self.it2_request_authorization(ssh_pane, guid, display_name, caller_pane);
            }
            IT2RunPolicy::AuthorizeThenRun => match decision {
                Some(true) => {
                    let origin_session = self.it2_origin_session_id(ssh_pane, &req.context);
                    self.it2_execute_run(ssh_pane, guid, client_unique_id, origin_session.as_deref(), req);
                }
                Some(false) => {
                    if let Some(c) = self.panes.get_mut(&ssh_pane).and_then(|p| p.conductor_by_guid_mut(guid)) {
                        c.it2_send_stderr(&req.connid, PERMISSION_DENIED_MSG);
                        c.it2_finish(&req.connid, 1);
                    }
                    self.ssh_apply(ssh_pane);
                }
                None => {
                    let caller_pane = req.context.environment.get("TMUX_PANE").cloned();
                    if let Some(c) = self.panes.get_mut(&ssh_pane).and_then(|p| p.conductor_by_guid_mut(guid)) {
                        c.it2_waiters.push(req);
                    }
                    self.it2_request_authorization(ssh_pane, guid, display_name, caller_pane);
                }
            },
        }
    }

    fn it2_request_authorization(&mut self, ssh_pane: PaneId, guid: &str, display_name: &str, caller_tmux_pane: Option<String>) {
        let local_user = crate::ssh_args::local_user();
        let (already_pending, identity, home) = {
            let Some(c) = self.panes.get(&ssh_pane).and_then(|p| p.conductor_by_guid(guid)) else {
                return;
            };
            (c.it2_proxy.auth_pending, c.identity(), c.home_directory.clone())
        };
        if already_pending {
            return;
        }
        if let Some(c) = self.panes.get_mut(&ssh_pane).and_then(|p| p.conductor_by_guid_mut(guid)) {
            c.it2_proxy.auth_pending = true;
        }
        let candidates = grants_for_identity(&self.globals, &identity, &local_user);
        if !candidates.is_empty()
            && let Some(home) = home
        {
            self.it2_fetch_candidate_grant(ssh_pane, guid, &home, candidates, 0, caller_tmux_pane, display_name.to_string(), false);
            return;
        }
        self.it2_present_auth_prompt(ssh_pane, guid, display_name, caller_tmux_pane.as_deref());
    }

    fn it2_fetch_candidate_grant(
        &mut self,
        ssh_pane: PaneId,
        guid: &str,
        home: &str,
        candidates: Vec<IT2HostGrant>,
        index: usize,
        caller_tmux_pane: Option<String>,
        display_name: String,
        for_revoke: bool,
    ) {
        let Some(grant) = candidates.get(index) else {
            if !for_revoke {
                self.it2_present_auth_prompt(ssh_pane, guid, &display_name, caller_tmux_pane.as_deref());
            }
            return;
        };
        let Some(rel) = grant.remote_path() else {
            self.it2_fetch_candidate_grant(ssh_pane, guid, home, candidates, index + 1, caller_tmux_pane, display_name, for_revoke);
            return;
        };
        let path = format!("{}/{rel}", home.trim_end_matches('/'));
        let waiter = super::ssh_files_app::Waiter::It2GrantVerify {
            guid: guid.to_string(),
            home: home.to_string(),
            candidates,
            index,
            caller_tmux_pane: caller_tmux_pane.clone(),
            display_name: display_name.clone(),
            for_revoke,
        };
        if !self.ssh_send_to_guid(ssh_pane, guid, FileSub::Fetch { path, chunk: None, unique_id: None }, false, waiter) {
            if !for_revoke {
                self.it2_fail_pending_auth(ssh_pane, guid);
            }
        }
    }

    pub(super) fn it2_grant_verify_answered(
        &mut self,
        ssh_pane: PaneId,
        guid: String,
        home: String,
        candidates: Vec<IT2HostGrant>,
        index: usize,
        caller_tmux_pane: Option<String>,
        display_name: String,
        for_revoke: bool,
        content: String,
        status: i32,
    ) {
        let Some(grant) = candidates.get(index) else {
            return;
        };
        let local_user = crate::ssh_args::local_user();
        let step = {
            let conductor = self.panes.get(&ssh_pane).and_then(|p| p.conductor_by_guid(&guid));
            grant_verify_step(&self.globals, conductor, grant, &content, status, for_revoke, &local_user)
        };
        match step {
            VerifyStep::Ignore => {}
            VerifyStep::RevokeAndContinue => {
                remove_grant_host(&mut self.globals, &grant.host);
                self.save_globals();
                if index + 1 < candidates.len() {
                    self.it2_fetch_candidate_grant(ssh_pane, &guid, &home, candidates, index + 1, caller_tmux_pane, display_name, true);
                }
            }
            VerifyStep::RekeyAndApprove { new_host_key } => {
                rekey_grant(&mut self.globals, grant, &new_host_key);
                self.save_globals();
                self.it2_resolve_authorization(ssh_pane, &guid, true, true);
            }
            VerifyStep::NextOrFallback => {
                if index + 1 < candidates.len() {
                    self.it2_fetch_candidate_grant(ssh_pane, &guid, &home, candidates, index + 1, caller_tmux_pane, display_name, for_revoke);
                } else if !for_revoke {
                    let conductor = self.panes.get(&ssh_pane).and_then(|p| p.conductor_by_guid(&guid));
                    let still_pending = conductor.is_some_and(|c| c.it2_proxy.auth_pending && c.it2_proxy.authorized.is_none());
                    let frames_keys = conductor.is_some_and(|c| c.frames_keys());
                    if still_pending && status == -1 && !frames_keys {
                        self.it2_fail_pending_auth(ssh_pane, &guid);
                    } else if still_pending {
                        self.it2_present_auth_prompt(ssh_pane, &guid, &display_name, caller_tmux_pane.as_deref());
                    }
                }
            }
        }
    }

    fn it2_fail_pending_auth(&mut self, ssh_pane: PaneId, guid: &str) {
        if let Some(c) = self.panes.get_mut(&ssh_pane).and_then(|p| p.conductor_by_guid_mut(guid)) {
            c.it2_proxy.auth_pending = false;
            let waiters = std::mem::take(&mut c.it2_waiters);
            for w in waiters {
                if IT2RunPolicy::is_non_blocking_hook(&w.argv) {
                    c.it2_finish(&w.connid, 0);
                } else {
                    c.it2_send_stderr(&w.connid, PERMISSION_DENIED_MSG);
                    c.it2_finish(&w.connid, 1);
                }
            }
        }
        self.ssh_apply(ssh_pane);
    }

    fn it2_present_auth_prompt(&mut self, ssh_pane: PaneId, guid: &str, display_name: &str, caller_tmux_pane: Option<&str>) {
        if !self.panes.get(&ssh_pane).is_some_and(|p| p.conductor_by_guid(guid).is_some()) {
            return;
        }
        let Some(target) = self.it2_prompt_target_pane(ssh_pane, caller_tmux_pane) else {
            self.it2_fail_pending_auth(ssh_pane, guid);
            return;
        };
        let id = bar_id_for(guid);
        let text = prompt_text(display_name);
        let buttons = prompt_buttons();
        if !self.ask(target, &id, &text, &buttons, true) {
            self.it2_fail_pending_auth(ssh_pane, guid);
        }
    }

    pub(super) fn it2_auth_bar(&mut self, _pane: PaneId, id: &str, button: Option<&str>) -> bool {
        let Some(guid) = id.strip_prefix("it2-auth:") else {
            return false;
        };
        let Some(ssh_pane) = self.find_pane_for_conductor_guid(guid) else {
            return true;
        };
        let outcome = IT2AuthorizationOutcome::from_button(button);
        if outcome.granted && outcome.always_for_host {
            let local_user = crate::ssh_args::local_user();
            let host_key = self
                .panes
                .get(&ssh_pane)
                .and_then(|p| p.conductor_by_guid(guid))
                .map(|c| c.identity().string_identifier(&local_user));
            if let Some(host_key) = host_key {
                let replacing = it2_host_grants::load_from_globals(&self.globals)
                    .into_iter()
                    .find(|g| g.host == host_key)
                    .map(|g| g.id);
                if let Some(c) = self.panes.get_mut(&ssh_pane).and_then(|p| p.conductor_by_guid_mut(guid)) {
                    c.mint_host_grant(&host_key, epoch_secs(), replacing.as_deref());
                }
            }
        }
        self.it2_resolve_authorization(ssh_pane, guid, outcome.granted, outcome.remember);
        true
    }

    fn find_pane_for_conductor_guid(&self, guid: &str) -> Option<PaneId> {
        self.panes.iter().find(|(_, p)| p.conductor_by_guid(guid).is_some()).map(|(id, _)| *id)
    }

    fn it2_resolve_authorization(&mut self, ssh_pane: PaneId, guid: &str, granted: bool, persist: bool) {
        self.it2_dismiss_prompt(guid);
        let (client_unique_id, waiters) = {
            let Some(c) = self.panes.get_mut(&ssh_pane).and_then(|p| p.conductor_by_guid_mut(guid)) else {
                return;
            };
            c.it2_proxy.auth_pending = false;
            if persist {
                c.it2_proxy.authorized = Some(granted);
            }
            (c.setup.client_unique_id.clone(), std::mem::take(&mut c.it2_waiters))
        };
        if granted {
            for w in waiters {
                let origin_session = self.it2_origin_session_id(ssh_pane, &w.context);
                self.it2_execute_run(ssh_pane, guid, &client_unique_id, origin_session.as_deref(), w);
            }
        } else {
            if let Some(c) = self.panes.get_mut(&ssh_pane).and_then(|p| p.conductor_by_guid_mut(guid)) {
                for w in waiters {
                    if IT2RunPolicy::is_non_blocking_hook(&w.argv) {
                        c.it2_finish(&w.connid, 0);
                    } else {
                        c.it2_send_stderr(&w.connid, PERMISSION_DENIED_MSG);
                        c.it2_finish(&w.connid, 1);
                    }
                }
            }
        }
        self.ssh_apply(ssh_pane);
        self.refresh_ssh_menu();
    }

    fn it2_execute_run(&mut self, ssh_pane: PaneId, guid: &str, client_unique_id: &str, origin_session_id: Option<&str>, req: IT2StartRequest) {
        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();
        let code = {
            let mut api = AppIt2Api { app: self };
            it2_session::run_remote(&req.argv, client_unique_id, origin_session_id, &req.context, &mut api, &mut out_buf, &mut err_buf)
        };
        let stdout = String::from_utf8_lossy(&out_buf);
        let stderr = String::from_utf8_lossy(&err_buf);
        if let Some(c) = self.panes.get_mut(&ssh_pane).and_then(|p| p.conductor_by_guid_mut(guid)) {
            if !stdout.is_empty() {
                c.it2_send_stdout(&req.connid, &stdout);
            }
            if !stderr.is_empty() {
                c.it2_send_stderr(&req.connid, &stderr);
            }
            c.it2_finish(&req.connid, code);
        }
        self.ssh_apply(ssh_pane);
    }

    /// Returns `(enabled, checked)` for Shell > ssh > Remote host can control Termurion.
    pub(super) fn ssh_it2_menu_state(&self) -> (bool, bool) {
        let Some(c) = self
            .tabs
            .get(self.active)
            .and_then(|t| self.panes.get(&t.focused()))
            .and_then(|p| p.conductor.as_ref())
        else {
            return (false, false);
        };
        (c.it2_proxy_active(), c.it2_authorized_by_user())
    }

    pub(super) fn toggle_remote_host_control(&mut self) {
        let Some(pane) = self.focused_id() else {
            return;
        };
        let Some((guid, identity, home, was_on)) = self
            .panes
            .get(&pane)
            .and_then(|p| p.conductor.as_ref())
            .filter(|c| c.it2_proxy_active())
            .map(|c| (c.guid.clone(), c.identity(), c.home_directory.clone(), c.it2_authorized_by_user()))
        else {
            return;
        };
        let granted = !was_on;
        if !granted {
            let local_user = crate::ssh_args::local_user();
            let host_key = identity.string_identifier(&local_user);
            self.revoke_it2_host_grant(&host_key);
            if let Some(home) = home {
                let older: Vec<IT2HostGrant> = grants_for_identity(&self.globals, &identity, &local_user)
                    .into_iter()
                    .filter(|g| g.host != host_key)
                    .collect();
                if !older.is_empty() {
                    self.it2_fetch_candidate_grant(pane, &guid, &home, older, 0, None, String::new(), true);
                }
            }
        }
        self.it2_resolve_authorization(pane, &guid, granted, true);
    }

    /// Removes `host_key` from `NoSyncIT2HostGrants` and clears cached `authorized == Some(true)`
    /// across all live conductors connected to that host (`IT2HostGrantStore.revoke`).
    pub(super) fn revoke_it2_host_grant(&mut self, host_key: &str) {
        remove_grant_host(&mut self.globals, host_key);
        self.save_globals();
        let guids = self.ssh_registry.guids_for_host_identifier(host_key, &crate::ssh_args::local_user());
        for p in self.panes.values_mut() {
            for guid in &guids {
                if let Some(c) = p.conductor_by_guid_mut(guid)
                    && c.it2_proxy.authorized == Some(true)
                {
                    c.it2_proxy.authorized = None;
                }
            }
        }
        self.refresh_ssh_menu();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conductor::{Command, Conductor, Setup};
    use crate::it2_host_grants::IT2GrantToken;

    fn framing_conductor(sshargs: &str, parent: Option<Box<Conductor>>) -> Conductor {
        let mut c = Conductor::new(Setup { sshargs: sshargs.into(), client_unique_id: "id".into(), ..Setup::default() }, parent, "P");
        c.framed_pid = Some(100);
        c
    }

    #[test]
    fn verify_answered_guards_toctou_and_grant_revocation() {
        let mut globals = crate::globals::Globals::empty(std::path::Path::new("it2-verify-toctou.toml"));
        let token = IT2GrantToken::mint();
        let grant = token.clone().into_grant("old-host", 10.0);
        add_grant(&mut globals, grant.clone());
        let file = format!("{}:{}\n", token.id, token.secret);

        let mut c = framing_conductor("new.example ", None);
        c.it2_proxy.auth_pending = true;
        c.it2_proxy.authorized = None;

        // Valid pending + present grant -> rekey and approve.
        assert!(matches!(
            grant_verify_step(&globals, Some(&c), &grant, &file, 0, false, "local"),
            VerifyStep::RekeyAndApprove { .. }
        ));

        // Grant revoked while verify was in flight -> refuses RekeyAndApprove (no resurrection).
        remove_grant_host(&mut globals, "old-host");
        assert_eq!(
            grant_verify_step(&globals, Some(&c), &grant, &file, 0, false, "local"),
            VerifyStep::NextOrFallback
        );

        // Conductor already resolved (denied or approved) -> Ignore on both pass and failure (never prompts).
        add_grant(&mut globals, grant.clone());
        c.it2_proxy.authorized = Some(false);
        assert_eq!(grant_verify_step(&globals, Some(&c), &grant, &file, 0, false, "local"), VerifyStep::Ignore);
        assert_eq!(grant_verify_step(&globals, Some(&c), &grant, "bad", 1, false, "local"), VerifyStep::Ignore);

        c.it2_proxy.authorized = None;
        c.it2_proxy.auth_pending = false;
        assert_eq!(grant_verify_step(&globals, Some(&c), &grant, "bad", 1, false, "local"), VerifyStep::Ignore);
    }

    #[test]
    fn nested_hop_grant_fetch_targets_origin_conductor_not_innermost() {
        let outer = framing_conductor("outer.example ", None);
        let outer_guid = outer.guid.clone();
        let inner = framing_conductor("inner.example ", Some(Box::new(outer)));

        let mut pane = Pane::idle(1, 80, 24);
        pane.conductor = Some(Box::new(inner));
        let mut panes = HashMap::new();
        panes.insert(1, pane);

        let mut next_id = 1;
        let mut waiters = HashMap::new();
        let waiter = super::super::ssh_files_app::Waiter::It2GrantVerify {
            guid: outer_guid.clone(),
            home: "/home/u".into(),
            candidates: Vec::new(),
            index: 0,
            caller_tmux_pane: None,
            display_name: "ssh outer.example".into(),
            for_revoke: false,
        };
        let sub = FileSub::Fetch { path: "/home/u/.iterm2/it2-grants/abcd".into(), chunk: None, unique_id: None };
        assert!(super::super::ssh_files_app::send_file_to_guid(&mut panes, 1, &outer_guid, sub, false, waiter, &mut next_id, &mut waiters));
        assert_eq!(waiters.len(), 1);

        let p = panes.get(&1).unwrap();
        let inner_c = p.conductor.as_deref().unwrap();
        let outer_c = inner_c.parent.as_deref().unwrap();
        assert!(inner_c.in_flight().is_none() && inner_c.pending().is_empty(), "innermost hop must NOT receive parent's grant fetch");
        assert!(matches!(outer_c.in_flight(), Some(Command::FramerFile(FileSub::Fetch { path, .. })) if path.contains("it2-grants/abcd")));
    }

    #[test]
    fn cancel_event_finishes_demux_slot_and_teardown_paths_exist() {
        // Active demux slot gets finished & freed on Cancel.
        let mut c = framing_conductor("host.example ", None);
        c.it2_proxy.nonce = Some("0123456789abcdef".into());
        let nonce = c.it2_proxy.nonce.clone().unwrap();
        let req = crate::conductor_it2::ConductorIT2Demux::encode_frame(
            crate::conductor_it2::FRAME_HELLO,
            serde_json::json!({"v": 1, "nonce": nonce, "argv": ["session", "list"]}).to_string().as_bytes(),
        ).unwrap();
        c.handle_it2("conn1 open", 0);
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, req);
        c.handle_it2(&format!("conn1 data {b64}"), 0);
        let fx = c.take_effects();
        assert!(fx.iter().any(|e| matches!(e, crate::conductor::Effect::It2StartRun { .. })));

        // Cancel completes and closes the demux connection slot so it cannot leak.
        c.it2_finish("conn1", 1);
        let cancel_fx = c.take_effects();
        assert!(cancel_fx.iter().any(|e| matches!(e, crate::conductor::Effect::Write(_))));
        assert!(c.it2_demux.cancel_all().is_empty(), "demux slot must be removed by it2_finish");

        // Delayed GrantMinted persists only while conductor stays authorized == Some(true).
        assert!(!should_persist_minted_grant(None));
        assert!(!should_persist_minted_grant(Some(&c)));
        c.it2_proxy.authorized = Some(false);
        assert!(!should_persist_minted_grant(Some(&c)));
        c.it2_proxy.authorized = Some(true);
        assert!(should_persist_minted_grant(Some(&c)));

        // Verify ssh_app wires both tmux prompt dismissal on drop and it2 drain in tick_ssh,
        // and tmux_ui dismisses pending it2 prompts on detach (`e9786b8bd`).
        let ssh_app_src = include_str!("ssh_app.rs");
        assert!(ssh_app_src.contains("self.it2_dismiss_prompt(guid);"));
        assert!(ssh_app_src.contains("p.take_ssh_it2_events()"));
        let tmux_ui_src = include_str!("tmux_ui.rs");
        assert!(tmux_ui_src.contains("self.it2_dismiss_pending_for_pane(pane);"));
    }
}
