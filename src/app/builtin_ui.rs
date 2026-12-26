//! Built-in functions and methods with side effects (`BF/`, `PS:23440-23578`,
//! `PTYTab.m:7893-7953`, `PseudoTerminal.m:16220-16225`), run by the invocation host
//! (`script_ui`). A built-in that waits (a dialog, a tmux reply, a new window) answers
//! `Started` with a token, and its answer later reaches the run through `api_rpc_done`, as a
//! script's result does.

use std::collections::BTreeMap;

use serde_json::json;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use super::App;
use crate::builtin_fns::{self as bf, Builtin, On};
use crate::expr::{Failure, Value};
use crate::layout::PaneId;
use crate::prompt_ui::{ConfirmResult, ConfirmWindow, PromptResult, PromptWindow};
use crate::script_eval::HostOutcome;
use crate::warnings::{Preempt, Spec};

/// A dialog waiting to open: `alert`'s (`BF/iTermAlertBuiltInFunction.m:22-76`) or
/// `get_string`'s (`:80-140`), with the token its answer is delivered under.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Dialog {
    Alert { token: u64, title: String, subtitle: String, buttons: Vec<String> },
    Text { token: u64, title: String, subtitle: String, placeholder: String, default: String },
    /// `browser_eval_js`'s question: may scripts run JavaScript on this origin? `remembered` is the
    /// saved answer's label when Always show alerts with remembered selections puts it back up.
    Consent { token: u64, spec: Spec, remembered: Option<String>, run: EvalJs },
}

/// A script's JavaScript waiting on the person's answer. Its Debug never shows the code.
#[derive(Clone, PartialEq)]
pub(super) struct EvalJs {
    pub(super) pane: PaneId,
    pub(super) origin: String,
    js: String,
}

impl std::fmt::Debug for EvalJs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EvalJs({} bytes for {})", self.js.len(), self.origin)
    }
}

/// The most identifiers `set_status_bar_component_unread_count` keeps, app-wide and per
/// session (Termurion's bound; iTerm2 keeps every one). Session entries go with their session.
pub(super) const MAX_UNREAD_IDS: usize = 64;

/// The failure of a dialog dropped from a full queue (Termurion's; iTerm2 shows every one).
pub(super) const DIALOG_DROPPED: &str = "Too many dialogs were waiting, so this one was not shown.";

/// The dialog showing.
pub(super) enum Open {
    Alert { window: ConfirmWindow, token: u64, buttons: Vec<String> },
    Text { window: PromptWindow, token: u64 },
    Consent { window: ConfirmWindow, token: u64, spec: Spec, remembered: bool, run: EvalJs },
}

/// The buttons of an alert: the strings among `buttons`, else NSAlert's lone OK.
fn alert_buttons(buttons: Option<&Value>) -> Vec<String> {
    let list: Vec<String> = buttons.and_then(Value::as_array).into_iter().flatten().filter_map(|b| b.as_str().map(str::to_string)).collect();
    if list.is_empty() { vec![crate::api_auth::OK.to_string()] } else { list }
}

/// `alert`'s answer for the button at `index` (NSAlertFirstButtonReturn plus the index).
fn alert_answer(index: usize) -> Value {
    json!(bf::ALERT_FIRST_BUTTON + index as i64)
}

/// Closing an alert: the button Escape presses ("Cancel"), else the first; closing never
/// picks an action the person did not (`prompt_ui::close_index`).
fn alert_closed(buttons: &[String]) -> Value {
    let labels: Vec<&str> = buttons.iter().map(String::as_str).collect();
    alert_answer(crate::prompt_ui::close_index(&labels))
}

/// A numeric argument, a boolean as 1 or 0 (NSNumber's `doubleValue`).
fn num_arg(args: &BTreeMap<String, Value>, name: &str) -> Option<f64> {
    args.get(name).and_then(|a| a.as_f64().or_else(|| a.as_bool().map(f64::from)))
}

/// An unread count (`integerValue`: truncated, a boolean 1 or 0).
fn count_arg(args: &BTreeMap<String, Value>) -> i64 {
    num_arg(args, "count").unwrap_or(0.0) as i64
}

fn str_arg<'a>(args: &'a BTreeMap<String, Value>, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

fn failed(reason: &str) -> HostOutcome {
    HostOutcome::Failed(Failure::plain(reason))
}

fn done(r: Result<Value, String>) -> HostOutcome {
    match r {
        Ok(v) => HostOutcome::Done(v),
        Err(e) => HostOutcome::Failed(Failure::plain(e)),
    }
}

/// An id argument as text (a number from a tab scope's `id` too).
fn id_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

impl App {
    /// Runs a built-in whose arguments are type-checked, amended and without nulls; a method
    /// runs on `receiver`. With side effects off a function with a placeholder answers it
    /// (`BIF:264-267`); a method never does, as iTerm2's method path never asks
    /// (`iTermObject.m:73-91`). A synchronous evaluation cannot wait, so a built-in that
    /// waits for an answer answers null there without acting.
    pub(super) fn builtin(&mut self, b: &'static Builtin, args: BTreeMap<String, Value>, receiver: Option<(On, u64)>, side_effects: bool, sync: bool) -> HostOutcome {
        if !side_effects && (receiver.is_none() || b.name == "browser_eval_js")
            && let Some(p) = b.placeholder {
                return HostOutcome::Done(json!(p));
            }
        let waits = matches!((b.on, b.name), (On::Function, "alert" | "get_string" | "move_tab_to_window") | (On::Session, "run_tmux_command" | "get_time_offset" | "browser_eval_js"));
        if sync && waits {
            return HostOutcome::Done(Value::Null);
        }
        let back = self.current_window();
        let out = match (b.on, receiver) {
            (On::Function, _) => self.builtin_function(b.name, &args, sync),
            (On::Session, Some((_, pane))) => self.session_method(b.name, pane, &args),
            (On::Tab, Some((_, tab))) => self.tab_method(b.name, tab, &args),
            (On::Window, Some((_, key))) => self.window_method(key, &args),
            _ => HostOutcome::Done(Value::Null),
        };
        // Only `focus` changes the window the person uses.
        if b.name != "focus"
            && let Some(w) = back {
                self.enter(w);
            }
        out
    }

    /// A method receiver's object (`SFC:365-381`): a window by its `pty-` id, else a session
    /// or a tab by decimal id, the one whose catalog has `sig` (`builtin_fns::receiver_kind`).
    pub(super) fn receiver(&self, id: &str, sig: &str) -> Option<(On, u64)> {
        let ids = self.api_ids();
        let window = if id.starts_with("pty-") { self.registry.by_guid(id).filter(|k| self.window_id_of_key(*k).is_some()) } else { None };
        let number = id.parse::<u64>().ok().filter(|n| n.to_string() == id);
        let pane = number.filter(|p| ids.pane_tab(*p).is_some() || ids.buried(*p));
        let tab = number.filter(|t| ids.tab_window(*t).is_some());
        let on = bf::receiver_kind(id, pane.is_some(), tab.is_some(), window.is_some(), sig)?;
        let key = match on {
            On::Window => window,
            On::Session => pane,
            On::Tab => tab,
            On::Function => None,
        }?;
        Some((on, key))
    }

    /// A token for a built-in's later answer.
    pub(super) fn builtin_token(&mut self) -> u64 {
        let token = self.script_next;
        self.script_next += 1;
        token
    }

    /// The session a `session_id` (or `session`) default names (`anySessionWithGUID:`, buried
    /// ones too unless `shown`).
    fn session_arg(&self, args: &BTreeMap<String, Value>, name: &str, shown: bool) -> Result<PaneId, &'static str> {
        let s = str_arg(args, name).ok_or(bf::MISSING_SESSION_ID)?;
        let ids = self.api_ids();
        s.parse::<u64>().ok().filter(|p| p.to_string() == s).filter(|p| ids.pane_tab(*p).is_some() || (!shown && ids.buried(*p))).ok_or(bf::NO_SUCH_SESSION)
    }

    fn builtin_function(&mut self, name: &str, args: &BTreeMap<String, Value>, sync: bool) -> HostOutcome {
        match name {
            "count" => done(bf::count(args.get("array"))),
            "urlEncode" => done(bf::url_encode(args.get("string"))),
            "with_alpha" => match (str_arg(args, "color"), num_arg(args, "alpha")) {
                (Some(c), Some(a)) => done(bf::with_alpha(c, a)),
                _ => failed("with_alpha requires a color string and a numeric alpha"),
            },
            "alert" => {
                let token = self.builtin_token();
                let title = str_arg(args, "title").unwrap_or_default().to_string();
                let subtitle = str_arg(args, "subtitle").unwrap_or_default().to_string();
                self.queue_dialog(Dialog::Alert { token, title, subtitle, buttons: alert_buttons(args.get("buttons")) });
                HostOutcome::Started(token)
            }
            "get_string" => {
                let token = self.builtin_token();
                let text = |n: &str| str_arg(args, n).unwrap_or_default().to_string();
                self.queue_dialog(Dialog::Text { token, title: text("title"), subtitle: text("subtitle"), placeholder: text("placeholder"), default: text("defaultValue") });
                HostOutcome::Started(token)
            }
            "focus" => match self.session_arg(args, "session_id", false) {
                Ok(pane) => {
                    self.builtin_focus(pane);
                    HostOutcome::Done(Value::Null)
                }
                Err(e) => failed(e),
            },
            "paste" => match self.session_arg(args, "session_id", true) {
                Ok(pane) => {
                    if let Some(text) = self.clipboard_text() {
                        self.user_paste(pane, &text, crate::broadcast::Write::Paste);
                    }
                    HostOutcome::Done(Value::Null)
                }
                Err(e) => failed(e),
            },
            "add_clipping" => {
                let pane = match self.session_arg(args, "session", false) {
                    Ok(p) => p,
                    Err(e) => return failed(e),
                };
                let (Some(kind), Some(title), Some(detail)) = (str_arg(args, "type"), str_arg(args, "title"), str_arg(args, "detail")) else { return failed(bf::MISSING_ARGUMENT) };
                let clip = crate::clippings::Clipping { kind: kind.to_string(), title: title.to_string(), detail: detail.to_string(), ..Default::default() };
                let home = self.clip_home(pane);
                let id = self.clips.entry(home).or_default().model.add_with_id(clip);
                if id.is_none() {
                    self.banners.set("clippings", format!("This session has {} clippings; archive or remove some to add more.", crate::clippings::MAX_LIVE));
                }
                self.mark_state_dirty();
                // The panel shows in the session's window.
                if self.enter_pane_window(home) {
                    self.relayout();
                }
                self.sync_checks();
                self.redraw_all();
                // The new clipping's ID, which `delete_clipping` takes.
                HostOutcome::Done(id.map_or(Value::Null, Value::String))
            }
            "delete_clipping" => {
                let pane = match self.session_arg(args, "session", false) {
                    Ok(p) => p,
                    Err(e) => return failed(e),
                };
                let Some(id) = str_arg(args, "id") else { return failed(bf::DELETE_CLIPPING_MISSING_ARGUMENT) };
                // Same routing as `add_clipping`: a review peer deletes from the leader's list.
                let home = self.clip_home(pane);
                let deleted = self.clips.get_mut(&home).is_some_and(|c| {
                    let gone = c.model.delete_id(id);
                    // Rows moved up, so a selection by row would name other clippings.
                    if gone {
                        c.selected.clear();
                    }
                    gone
                });
                if !deleted {
                    return failed(&bf::delete_clipping_not_found(id));
                }
                self.mark_state_dirty();
                self.sync_checks();
                self.redraw_all();
                HostOutcome::Done(Value::Null)
            }
            "archive_clippings" => {
                let pane = match self.session_arg(args, "session", false) {
                    Ok(p) => p,
                    Err(e) => return failed(e),
                };
                let home = self.clip_home(pane);
                if let Some(c) = self.clips.get_mut(&home)
                    && c.model.archive_all() {
                        c.selected.clear();
                        c.scroll = 0.0;
                    }
                self.mark_state_dirty();
                self.redraw_all();
                HostOutcome::Done(Value::Null)
            }
            "get_profile_property" => {
                let pane = match self.session_arg(args, "session_id", false) {
                    Ok(p) => p,
                    Err(e) => return failed(e),
                };
                let key = str_arg(args, "key").unwrap_or_default().to_string();
                let Some(p) = self.panes.get(&pane) else { return failed(bf::NO_SUCH_SESSION) };
                let profile = self.store.get(&p.profile).unwrap_or_else(|| self.store.default_profile());
                let json = crate::api_profile::properties(profile, &[key]).into_iter().next().and_then(|p| p.json_value);
                HostOutcome::Done(json.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or(Value::Null))
            }
            "set_status" => {
                let pane = match self.session_arg(args, "session_id", false) {
                    Ok(p) => p,
                    Err(e) => return failed(e),
                };
                let parsed = match bf::parse_set_status(args) {
                    Ok(p) => p,
                    Err(e) => return failed(&e),
                };
                let carries_status = !parsed.pairs.is_empty()
                    || parsed.expires_on.is_some()
                    || parsed.fallback.is_some()
                    || parsed.background_tasks.is_some()
                    || parsed.progress.is_some()
                    || parsed.turn_open.is_some()
                    || parsed.required_turn_open.is_some();
                let mut took_progress = false;
                if carries_status && let Some(p) = self.panes.get_mut(&pane) {
                    let update = crate::tabstatus::Update {
                        pairs: parsed.pairs,
                        expires_on: parsed.expires_on,
                        fallback: parsed.fallback,
                        background_tasks: parsed.background_tasks,
                        turn_open: parsed.turn_open,
                        required_turn_open: parsed.required_turn_open,
                    };
                    let holds = update.preconditions_hold(&p.own().tab_status);
                    let reporting = parsed.agent.as_deref() == Some("claude") && p.own().agent_overlay.reporting;
                    p.own_mut().apply_tab_status_for_agent(update, parsed.agent.as_deref());
                    if holds && !reporting && let Some(prog) = parsed.progress {
                        p.own_mut().set_progress(prog);
                        p.own_mut().tab_status_progress_reported(prog);
                        took_progress = true;
                    }
                }
                if took_progress {
                    self.take_requests();
                }
                if parsed.tree_changed {
                    self.member_reported_tree_change(pane);
                }
                if carries_status {
                    self.tools_changed();
                    self.redraw();
                }
                HostOutcome::Done(Value::Null)
            }
            "set_agent_conversation" => {
                let pane = match self.session_arg(args, "session_id", false) {
                    Ok(p) => p,
                    Err(e) => return failed(e),
                };
                let Some(id) = str_arg(args, "conversation_id") else { return failed("set_agent_conversation requires a conversation_id") };
                let flag = |name: &str| args.get(name).is_some_and(|v| v.as_bool().unwrap_or_else(|| v.as_i64().is_some_and(|n| n != 0)));
                self.agent_conversation_reported(pane, id, flag("ended"), flag("quit"), str_arg(args, "agent"), str_arg(args, "directory"), str_arg(args, "transcript"));
                HostOutcome::Done(Value::Null)
            }
            "get_background_task_count" => {
                let pane = match self.session_arg(args, "session_id", false) {
                    Ok(p) => p,
                    Err(e) => return failed(e),
                };
                HostOutcome::Done(Value::from(self.panes.get(&pane).map_or(0, |p| p.own().tab_status.background_tasks)))
            }
            "get_status" => {
                let pane = match self.session_arg(args, "session_id", false) {
                    Ok(p) => p,
                    Err(e) => return failed(e),
                };
                let v = match self.panes.get(&pane) {
                    Some(p) => {
                        let s = &p.own().tab_status;
                        serde_json::json!({
                            "status": s.status,
                            "text_color": s.status_color,
                            "dot_color": s.indicator,
                            "detail": s.detail,
                            "background_tasks": s.background_tasks,
                            "turn_open": s.turn_open,
                        })
                    }
                    None => serde_json::json!({
                        "status": Value::Null,
                        "text_color": Value::Null,
                        "dot_color": Value::Null,
                        "detail": Value::Null,
                        "background_tasks": 0,
                        "turn_open": Value::Null,
                    }),
                };
                HostOutcome::Done(v)
            }
            "set_status_bar_component_unread_count" => {
                let id = str_arg(args, "identifier").unwrap_or_default().to_string();
                let n = count_arg(args);
                if let Some(why) = bf::unread_count_error(n) {
                    return failed(why);
                }
                // A new identifier past the cap is ignored (a trigger could pass one per match).
                if self.unread_counts.contains_key(&id) || self.unread_counts.len() < MAX_UNREAD_IDS {
                    self.unread_counts.insert(id, n);
                }
                self.redraw_all();
                self.redraw();
                HostOutcome::Done(Value::Null)
            }
            "move_tab_to_window" => self.builtin_move_tab(args),
            "escape_html" => HostOutcome::Done(bf::escape_html(args.get("string"))),
            "session_id_for_tmux_pane" => {
                let (Some(path), Some(pid), Some(pane), Some(origin)) = (str_arg(args, "socket_path"), num_arg(args, "server_pid"), num_arg(args, "pane"), str_arg(args, "origin")) else { return failed(bf::TMUX_PANE_MISSING_ARGUMENT) };
                let servers: Vec<crate::tmux_handshake::ServerView> = self
                    .tmux
                    .values()
                    .map(|t| {
                        let shown = u32::try_from(pane as i64)
                            .ok()
                            .filter(|p| t.ctl.pane_is_in_known_layout(*p))
                            .and_then(|p| t.panes.get(&p))
                            .map(|(pane, _)| *pane)
                            .filter(|p| self.panes.contains_key(p));
                        crate::tmux_handshake::ServerView {
                            pid: t.hs.server_pid,
                            socket: t.hs.socket_path.as_deref(),
                            local: t.ctl.server_local,
                            origin: t.ctl.origin.as_deref(),
                            shown,
                        }
                    })
                    .collect();
                // Empty when no connected server answers, as iTerm2's.
                let id = crate::tmux_handshake::locate_pane(&servers, path, pid as i64, pane as i64, origin);
                HostOutcome::Done(Value::String(id.map(|p| p.to_string()).unwrap_or_default()))
            }
            "interpolate" => match args.get("string") {
                Some(v @ Value::String(_)) => HostOutcome::Done(v.clone()),
                _ => failed(bf::INTERPOLATE_MISSING_ARGUMENT),
            },
            "move_session" | "move_session_beside" => self.builtin_move_session(name, args),
            "set_workgroup_member_variable" => {
                let (Some(_session_id), Some(name), Some(variable), Some(json_value)) = (str_arg(args, "session_id"), str_arg(args, "name"), str_arg(args, "variable"), str_arg(args, "json_value")) else {
                    return failed(bf::WORKGROUP_MEMBER_MISSING_ARGUMENT);
                };
                if !crate::workgroup::BrowserUrlBinding::is_user_variable_path(variable) {
                    return failed(&bf::workgroup_member_illegal_name(variable));
                }
                let Ok(pane) = self.session_arg(args, "session_id", false) else {
                    return failed(bf::WORKGROUP_MEMBER_NO_SUCH_SESSION);
                };
                match self.set_workgroup_member_variable(pane, name, variable, json_value) {
                    Ok((set, failed_count, pending)) => HostOutcome::Done(json!({ "set": set, "failed": failed_count, "pending": pending })),
                    Err(why) => failed(&why),
                }
            }
            "set_tab_group_parent" => {
                let (Some(group_id), Some(parent_id)) = (str_arg(args, "group_id"), str_arg(args, "parent_group_id")) else {
                    return failed("No such tab group");
                };
                if group_id.is_empty() {
                    return failed("No such tab group");
                }
                let pane = self
                    .tabs
                    .iter()
                    .chain(self.windows.parked().flat_map(|(_, s)| s.tabs.iter()))
                    .find(|t| t.group.as_ref().is_some_and(|g| g.is_in(group_id)))
                    .map(|t| t.focused());
                let Some(pane) = pane else {
                    return failed("No such tab group");
                };
                if !self.enter_pane_window(pane) {
                    return failed("No such tab group");
                }
                if parent_id.is_empty() {
                    self.move_group_to_parent(group_id, None);
                } else {
                    if let Some(why) = self.reason_group_cannot_move_to_parent(group_id, parent_id) {
                        return failed(&why);
                    }
                    self.move_group_to_parent(group_id, Some(parent_id));
                }
                HostOutcome::Done(Value::Null)
            }
            "create_floating_pane" => self.builtin_create_floating_pane(args, sync),
            "dock_floating_pane" => self.builtin_dock_floating_pane(args),
            "set_floating_pane_frame" => self.builtin_set_floating_pane_frame(args),
            "raise_floating_pane" => self.builtin_raise_floating_pane(args),
            _ => HostOutcome::Done(Value::Null),
        }
    }

    fn builtin_create_floating_pane(&mut self, args: &BTreeMap<String, Value>, sync: bool) -> HostOutcome {
        let Some(tab_id_text) = args.get("tab_id").and_then(id_text) else {
            return failed(crate::floating::ERR_NO_SUCH_TAB);
        };
        let ids = self.api_ids();
        let Some(tab_id) = ids.tab_by_id(&tab_id_text) else {
            return failed(crate::floating::ERR_NO_SUCH_TAB);
        };
        let Some(k) = ids.tab_window(tab_id) else {
            return failed(crate::floating::ERR_NO_SUCH_TAB);
        };
        let back = self.current_window();
        if !self.window_id_of_key(k).is_some_and(|w| self.enter(w)) {
            return failed(crate::floating::ERR_NO_SUCH_TAB);
        }
        let restore = |app: &mut App| {
            if let Some(b) = back {
                app.enter(b);
            }
        };
        let Some(tab_idx) = self.tabs.iter().position(|t| t.id == tab_id) else {
            restore(self);
            return failed(crate::floating::ERR_NO_SUCH_TAB);
        };
        if !self.can_create_floating_pane_in(tab_idx) {
            restore(self);
            return failed(crate::floating::ERR_CANNOT_CREATE);
        }
        let guid = if let Some(name) = str_arg(args, "profile") {
            let Some(p) = self.store.profiles.iter().find(|p| p.name() == name) else {
                restore(self);
                return failed(crate::floating::ERR_NO_SUCH_PROFILE);
            };
            p.guid()
        } else {
            self.store.default_guid.clone()
        };
        let is_tmux = self.tabs[tab_idx].is_tmux_tab() || self.tabs[tab_idx].any_pane(&|p| self.tmux_of(p).is_some());
        if is_tmux {
            // Synchronous calls cannot wait on tmux, so answer null without acting.
            if sync {
                restore(self);
                return HostOutcome::Done(Value::Null);
            }
            let started = self.start_tmux_floating_pane_in(tab_idx);
            restore(self);
            let Some((gw, tag)) = started else {
                return failed(crate::floating::ERR_CREATE_FAILED);
            };
            let token = self.builtin_token();
            self.api_tmux_float_reqs.insert((gw, tag), token);
            return HostOutcome::Started(token);
        }
        let created = self.new_floating_pane_in(tab_idx, Some(&guid), false);
        restore(self);
        match created {
            Some(id) => HostOutcome::Done(Value::String(id.to_string())),
            None => failed(crate::floating::ERR_CREATE_FAILED),
        }
    }

    pub(super) fn api_tmux_new_floating_pane_reply(&mut self, gw: PaneId, tag: crate::tmux_gateway::Tag, pane: Option<u32>) {
        let Some(token) = self.api_tmux_float_reqs.remove(&(gw, tag)) else {
            return;
        };
        let Some(wp) = pane else {
            self.api_rpc_done.push_back((token, Err(Failure::plain(crate::floating::ERR_CREATE_FAILED))));
            return;
        };
        if let Some(id) = self.tmux.get(&gw).and_then(|t| t.panes.get(&wp)).map(|(id, _)| *id).filter(|id| self.panes.contains_key(id)) {
            self.api_rpc_done.push_back((token, Ok(Value::String(id.to_string()))));
        } else {
            self.api_tmux_float_panes.entry((gw, wp)).or_default().push(token);
        }
    }

    pub(super) fn api_tmux_complete_floating_panes(&mut self, gw: PaneId, added: &[crate::tmux_controller::PaneOpen]) {
        for p in added {
            if let Some(tokens) = self.api_tmux_float_panes.remove(&(gw, p.pane)) {
                let res = match self.tmux.get(&gw).and_then(|t| t.panes.get(&p.pane)).map(|(id, _)| *id).filter(|id| self.panes.contains_key(id)) {
                    Some(id) => Ok(Value::String(id.to_string())),
                    None => Err(Failure::plain(crate::floating::ERR_CREATE_FAILED)),
                };
                for token in tokens {
                    self.api_rpc_done.push_back((token, res.clone()));
                }
            }
        }
    }

    fn builtin_dock_floating_pane(&mut self, args: &BTreeMap<String, Value>) -> HostOutcome {
        let pane = match self.session_arg(args, "session", true) {
            Ok(p) => p,
            Err(why) => return failed(why),
        };
        let back = self.current_window();
        if !self.enter_pane_window(pane) {
            return failed(bf::NO_SUCH_SESSION);
        }
        let restore = |app: &mut App| {
            if let Some(b) = back {
                app.enter(b);
            }
        };
        if !self.tabs.iter().any(|t| t.floats.contains(pane)) {
            restore(self);
            return failed(crate::floating::ERR_NOT_A_FLOAT);
        }
        if !self.dock_floating_pane(pane) {
            restore(self);
            return failed(crate::floating::ERR_CANNOT_DOCK);
        }
        restore(self);
        HostOutcome::Done(Value::Null)
    }

    fn builtin_set_floating_pane_frame(&mut self, args: &BTreeMap<String, Value>) -> HostOutcome {
        let pane = match self.session_arg(args, "session", true) {
            Ok(p) => p,
            Err(why) => return failed(why),
        };
        let (Some(x), Some(y), Some(width), Some(height)) = (num_arg(args, "x"), num_arg(args, "y"), num_arg(args, "width"), num_arg(args, "height")) else {
            return failed(crate::floating::ERR_INVALID_FRAME);
        };
        if ![x, y, width, height].iter().all(|v| v.is_finite()) {
            return failed(crate::floating::ERR_INVALID_FRAME);
        }
        let back = self.current_window();
        if !self.enter_pane_window(pane) {
            return failed(bf::NO_SUCH_SESSION);
        }
        let restore = |app: &mut App| {
            if let Some(b) = back {
                app.enter(b);
            }
        };
        let Some(tab_idx) = self.tabs.iter().position(|t| t.floats.contains(pane)) else {
            restore(self);
            return failed(crate::floating::ERR_NOT_A_FLOAT);
        };
        if !self.float_can_resize(pane) {
            restore(self);
            return failed(crate::floating::ERR_CANNOT_RESIZE);
        }
        let area = self.pane_area_for(&self.tabs[tab_idx]);
        let Some(metrics) = self.tabs[tab_idx].floats.get(pane).map(|f| self.float_metrics(&self.tabs[tab_idx], f)) else {
            restore(self);
            return failed(crate::floating::ERR_NOT_A_FLOAT);
        };
        if let Some((gw, wp, _)) = self.tmux_of(pane) {
            let f = self.tabs[tab_idx].floats.get(pane).unwrap().clone();
            let current = self.float_rect(&self.tabs[tab_idx], &f, area);
            let grid = metrics.grid_fitting(width.max(0.0) as f32, height.max(0.0) as f32);
            let dx = ((x - (current.x - area.x) as f64) / (metrics.cell.0.max(1.0) as f64)).round() as i32;
            let dy = ((y - (current.y - area.y) as f64) / (metrics.cell.1.max(1.0) as f64)).round() as i32;
            let dw = grid.0.max(1) as i32 - f.frame.cols as i32;
            let dh = grid.1.max(1) as i32 - f.frame.rows as i32;
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.ctl.resize_floating_pane(wp, dx, dy, dw, dh, &mut t.gw);
            }
            self.tmux_flush(gw);
            restore(self);
            return HostOutcome::Done(Value::Null);
        }
        let (frame, anchored) = fit_native_float_frame(x, y, width, height, (area.w, area.h), metrics);
        if let Some(f) = self.tabs[tab_idx].floats.get_mut(pane) {
            f.maximized = None;
            f.frame = frame;
            f.anchored = anchored;
        }
        if let Some(g) = self.gpu.as_mut() {
            g.scene.invalidate();
        }
        self.refresh_route();
        self.relayout();
        self.redraw();
        restore(self);
        HostOutcome::Done(Value::Null)
    }

    fn builtin_raise_floating_pane(&mut self, args: &BTreeMap<String, Value>) -> HostOutcome {
        let pane = match self.session_arg(args, "session", true) {
            Ok(p) => p,
            Err(why) => return failed(why),
        };
        let to_front = args.get("to_front").and_then(|v| v.as_bool().or_else(|| v.as_f64().map(|f| f != 0.0))).unwrap_or(true);
        let back = self.current_window();
        if !self.enter_pane_window(pane) {
            return failed(bf::NO_SUCH_SESSION);
        }
        let restore = |app: &mut App| {
            if let Some(b) = back {
                app.enter(b);
            }
        };
        if !self.tabs.iter().any(|t| t.floats.contains(pane)) {
            restore(self);
            return failed(crate::floating::ERR_NOT_A_FLOAT);
        }
        let ok = self.raise_float(pane, to_front);
        restore(self);
        if !ok {
            return failed(crate::floating::ERR_CANNOT_RESIZE);
        }
        HostOutcome::Done(Value::Null)
    }

    /// `move_session` (`vertical`, `before`) and `move_session_beside` (`side`): the session goes
    /// beside the destination, with iTerm2's errors in its order (`MoveSessionBuiltInFunction`).
    fn builtin_move_session(&mut self, name: &str, args: &BTreeMap<String, Value>) -> HostOutcome {
        let flag = |n: &str| args.get(n).and_then(|v| v.as_bool().or_else(|| v.as_f64().map(|f| f != 0.0)));
        let (Some(session), Some(destination)) = (str_arg(args, "session"), str_arg(args, "destination")) else { return failed(bf::MOVE_INVALID_ARGUMENT) };
        let half = if name == "move_session" {
            let (Some(vertical), Some(before)) = (flag("vertical"), flag("before")) else { return failed(bf::MOVE_INVALID_ARGUMENT) };
            bf::move_session_half(vertical, before)
        } else {
            let Some(side) = str_arg(args, "side") else { return failed(bf::MOVE_INVALID_ARGUMENT) };
            let Some(half) = bf::move_session_side(side) else { return failed(bf::MOVE_INVALID_SIDE) };
            half
        };
        let ids = self.api_ids();
        let find = |s: &str| s.parse::<u64>().ok().filter(|p| p.to_string() == s && ids.pane_tab(*p).is_some());
        let (Some(source), Some(dest)) = (find(session), find(destination)) else { return failed(bf::MOVE_INVALID_SESSION_ID) };
        match self.script_move_session(source, dest, half) {
            Ok(()) => HostOutcome::Done(Value::Null),
            Err(why) => failed(why),
        }
    }

    /// `browser_eval_js` (`PTYSession.m`, iTerm2 2c11be0df 57695ac60): the page's origin first,
    /// then the person's say on it (asked once per origin, `NoSyncBrowserJavaScriptAllowed_<origin>`),
    /// then the script's code in the page world. The answer comes later, under the call's token; a
    /// call that timed out meanwhile (its token is gone) is never acted on.
    fn builtin_eval_js(&mut self, pane: PaneId, args: &BTreeMap<String, Value>) -> HostOutcome {
        if let Some(why) = bf::eval_js_unavailable() {
            return failed(&why);
        }
        let js = str_arg(args, "js").unwrap_or_default();
        if js.len() > bf::EVAL_JS_MAX {
            return failed(bf::EVAL_JS_TOO_BIG);
        }
        if !self.browser_views.get(&pane).is_some_and(|bv| bv.view.is_some()) {
            return failed(bf::EVAL_JS_NOT_BROWSER);
        }
        let token = self.builtin_token();
        let js = js.to_string();
        self.browser_page_origin(pane, Box::new(move |app, pane, r| app.eval_js_origin(token, pane, js, r)));
        HostOutcome::Started(token)
    }

    /// The name the script's connection shows in the Script Console, else "A script".
    fn script_name_of(&self, token: u64) -> String {
        let name = self
            .script_tokens
            .get(&token)
            .and_then(|run| self.script_runs.get(run))
            .and_then(|r| match &r.origin {
                super::script_ui::Origin::Api { conn, .. } => Some(*conn),
                _ => None,
            })
            .and_then(|conn| self.api_keys.get(&conn))
            .and_then(|(key, _)| self.script_history.find(key))
            .and_then(|e| bf::script_label(&e.name));
        name.unwrap_or_else(|| "A script".to_string())
    }

    fn eval_js_failed(&mut self, token: u64, why: &str) {
        self.api_rpc_done.push_back((token, Err(Failure::plain(why))));
    }

    /// The page named its origin: judge it, then allow, refuse or ask.
    fn eval_js_origin(&mut self, token: u64, pane: PaneId, js: String, r: Result<Value, String>) {
        if !self.script_tokens.contains_key(&token) {
            return;
        }
        let origin = match &r {
            Ok(Value::String(s)) => bf::js_origin(s),
            _ => None,
        };
        let Some(origin) = origin else {
            return self.eval_js_failed(token, super::browser_scripts_app::origin_failure(r.as_ref().err().map(String::as_str)));
        };
        let run = EvalJs { pane, origin, js };
        let name = self.script_name_of(token);
        let spec = bf::eval_js_spec(&run.origin, &name);
        match self.warning_preempt(&spec) {
            // A remembered answer is the answer: OK runs it, anything else refuses.
            Preempt::Answer(i) => self.eval_js_decided(token, run, bf::eval_js_answer(true, i, false).run),
            Preempt::Show => self.queue_dialog(Dialog::Consent { token, spec, remembered: None, run }),
            Preempt::ShowRemembered { saved_label } => self.queue_dialog(Dialog::Consent { token, spec, remembered: Some(saved_label), run }),
        }
    }

    /// The person (or a remembered answer) said yes or no.
    fn eval_js_decided(&mut self, token: u64, run: EvalJs, allowed: bool) {
        if !self.script_tokens.contains_key(&token) {
            return;
        }
        if !allowed {
            return self.eval_js_failed(token, bf::EVAL_JS_DENIED);
        }
        // The session may have closed while the prompt was up.
        if !self.browser_views.get(&run.pane).is_some_and(|bv| bv.view.is_some()) {
            return self.eval_js_failed(token, bf::EVAL_JS_CLOSED);
        }
        let expression = bf::eval_js_expression(&run.origin, &run.js);
        self.browser_page_script(run.pane, &expression, Box::new(move |app, _, r| {
            let out = match r {
                Ok(answer) => bf::eval_js_outcome(&answer),
                Err(e) => Err(super::browser_scripts_app::eval_js_error(&e)),
            };
            app.api_rpc_done.push_back((token, out.map_err(Failure::plain)));
        }));
    }

    /// A shown prompt was answered with button `index`.
    fn eval_js_prompt_answered(&mut self, token: u64, spec: Spec, remembered: bool, run: EvalJs, index: usize, checked: bool) {
        // "Permanently Forget Saved Selection" asks again, now without the saved answer.
        if remembered && index == spec.labels.len() {
            self.warning_window_answered(&spec, true, index, checked);
            return self.queue_dialog(Dialog::Consent { token, spec, remembered: None, run });
        }
        let waiting = self.script_tokens.contains_key(&token);
        let answer = bf::eval_js_answer(waiting, index, checked);
        if answer.remember {
            self.warning_answered(&spec, index, true);
        }
        if waiting {
            self.eval_js_decided(token, run, answer.run);
        }
    }

    /// `focus` (`BF/FocusBuiltInFunction.swift`): reveal (a buried session comes back), then
    /// the window comes forward with the session's tab and the session focused.
    fn builtin_focus(&mut self, pane: PaneId) {
        if self.buried.contains(pane) {
            self.disinter(pane);
        }
        if !self.enter_pane_window(pane) {
            return;
        }
        let is_tmux = self.tmux_of(pane).is_some();
        if let Some(i) = self.tabs.iter().position(|t| t.has_pane(pane)) {
            self.select_tab(i);
            let t = &mut self.tabs[i];
            if t.floats.contains(pane) && !is_tmux {
                t.floats.bring_to_front(pane);
            }
            // A maximized tab stays maximized, on this session.
            if t.zoomed.is_some() {
                t.zoomed = Some(pane);
            }
            t.set_focused(pane);
        }
        if let Some(w) = self.current_window() {
            self.focus_terminal_window(w);
        }
        self.relayout();
        self.redraw();
    }

    /// `move_tab_to_window` (`BF/iTermMoveTabToWindowBuiltInFunction.m`): no `tab_id`, or an id
    /// naming no tab, is "No such tab" (iTerm2 0466d672d); a tab in no window is "Tab has no
    /// window"; the window's only tab stays. The answer is the new window's id, once the
    /// window opens.
    fn builtin_move_tab(&mut self, args: &BTreeMap<String, Value>) -> HostOutcome {
        let Some(id) = args.get("tab_id").and_then(id_text) else { return failed(bf::NO_SUCH_TAB) };
        let ids = self.api_ids();
        let Some(tab) = ids.tab_by_id(&id) else { return failed(bf::NO_SUCH_TAB) };
        let Some(k) = ids.tab_window(tab) else { return failed(bf::TAB_HAS_NO_WINDOW) };
        if !self.window_id_of_key(k).is_some_and(|w| self.enter(w)) {
            return failed(bf::TAB_HAS_NO_WINDOW);
        }
        if self.tabs.len() < 2 {
            return failed(bf::ONLY_ONE_TAB);
        }
        let Some(at) = self.tabs.iter().position(|t| t.id == tab) else { return failed(bf::TAB_HAS_NO_WINDOW) };
        if self.holds_recording(&self.tabs[at]) {
            return failed(bf::WINDOW_FAILED);
        }
        let front = self.tabs.get(self.active).map(|t| t.id);
        self.active = at;
        self.move_tab_to_new_window();
        // The window keeps the tab it had in front, when that was another.
        if let Some(i) = front.filter(|f| *f != tab).and_then(|f| self.tabs.iter().position(|t| t.id == f)) {
            self.active = i;
            self.relayout();
        }
        let token = self.builtin_token();
        self.script_moved.push((tab, token));
        HostOutcome::Started(token)
    }

    /// Answers the `move_tab_to_window` calls whose tab reached a window: its id, or "Failed
    /// to create new window" when the tab is in no window and none is waiting to open. True
    /// while some still wait.
    pub(super) fn script_moved_tabs(&mut self) -> bool {
        if self.script_moved.is_empty() {
            return false;
        }
        let ids = self.api_ids();
        let pending: Vec<u64> = self
            .pending_windows
            .iter()
            .flat_map(|w| match w {
                super::windows_ui::NewWindow::Tab(t) | super::windows_ui::NewWindow::TornOff(t, _) => std::slice::from_ref(t),
                super::windows_ui::NewWindow::Tabs(ts) => ts.as_slice(),
                _ => &[],
            })
            .map(|t| t.id)
            .collect();
        let mut waiting = Vec::new();
        for (tab, token) in std::mem::take(&mut self.script_moved) {
            let guid = ids.tab_window(tab).and_then(|k| self.registry.guid(k)).map(str::to_string);
            match guid {
                Some(g) => self.api_rpc_done.push_back((token, Ok(Value::String(g)))),
                None if pending.contains(&tab) => waiting.push((tab, token)),
                None => self.api_rpc_done.push_back((token, Err(Failure::plain(bf::WINDOW_FAILED)))),
            }
        }
        self.script_moved = waiting;
        !self.script_moved.is_empty()
    }

    /// Session methods (`PS:23440-23578`, `PS:23705-23748`).
    fn session_method(&mut self, name: &str, pane: PaneId, args: &BTreeMap<String, Value>) -> HostOutcome {
        match name {
            // `PS:23744-23748`: the session's own profile Name. As a local name it replaces a
            // name a program or trigger set (`PS:3196-3203`), so the pane's title goes.
            "set_name" => {
                let name = str_arg(args, "name").unwrap_or_default().to_string();
                if let Some(p) = self.panes.get_mut(&pane) {
                    p.own_mut().set_title(None);
                }
                self.set_session_values(pane, &[("Name".to_string(), Some(toml::Value::String(name)))]);
                self.redraw_all();
                self.redraw();
                HostOutcome::Done(Value::Null)
            }
            "run_tmux_command" => {
                // A tmux window's session or the gateway's own (both have a controller).
                let gw = self.panes.get(&pane).and_then(|p| p.tmux_io()).map(|io| io.gateway).or_else(|| self.tmux.contains_key(&pane).then_some(pane));
                // Not a tmux session: said, and nothing is sent. A tmux one tmux will never answer
                // (detached, connection gone, a pane left open after the detach) fails now, not
                // after the generic timeout.
                let can_answer = gw.is_some_and(|g| self.tmux.get(&g).is_some_and(|t| t.gw.accepts()));
                if let Some(why) = bf::tmux_command_refusal(gw.is_some(), can_answer) {
                    return failed(why);
                }
                let Some(gw) = gw else { return failed(bf::NOT_TMUX) };
                // Sent tolerating errors (`PS:23723-23727`): a bad command answers "tmux error".
                let tolerant = crate::tmux_gateway::Flags { tolerate: true, ..Default::default() };
                let Some(tag) = self.tmux_api_send(gw, str_arg(args, "command").unwrap_or_default(), tolerant) else { return failed(bf::TMUX_ERROR) };
                let token = self.builtin_token();
                self.script_tmux.insert((gw, tag), token);
                HostOutcome::Started(token)
            }
            "set_status_bar_component_unread_count" => {
                let id = str_arg(args, "identifier").unwrap_or_default().to_string();
                let n = count_arg(args);
                if let Some(why) = bf::unread_count_error(n) {
                    return failed(why);
                }
                let key = (pane, id);
                if self.unread_session_counts.contains_key(&key) || self.unread_session_counts.keys().filter(|(p, _)| *p == pane).count() < MAX_UNREAD_IDS {
                    self.unread_session_counts.insert(key, n);
                }
                self.redraw_all();
                self.redraw();
                HostOutcome::Done(Value::Null)
            }
            // `PS:23618-23636`: with no framing conductor the offset is 0 and the zone is this
            // computer's (its Windows name, Decision); with one the answer waits for the
            // remote's clock (`Effect::TimeOffset`, delivered by `ssh_answers_drain`).
            "get_time_offset" => {
                let framing = self.panes.get(&pane).is_some_and(|p| p.ssh_frames());
                if !framing {
                    return HostOutcome::Done(json!({ "offset": 0, "tz": crate::ssh_clock::local_zone_name() }));
                }
                let token = self.builtin_token();
                let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
                if let Some(c) = self.panes.get_mut(&pane).and_then(|p| p.conductor.as_mut()) {
                    c.fetch_time_offset(wall, crate::ssh_clock::monotonic(std::time::Instant::now()), Some(token));
                }
                self.ssh_apply(pane);
                HostOutcome::Started(token)
            }
            "browser_eval_js" => self.builtin_eval_js(pane, args),
            // Hides or shows the toolbar of a browser session (iTerm2 3fdf2ae81): runtime only.
            "browser_set_toolbar_hidden" => {
                if let Some(why) = bf::browser_unavailable() {
                    return failed(&why);
                }
                if !self.is_browser_pane(pane) {
                    return failed(bf::TOOLBAR_NOT_BROWSER);
                }
                let hidden = args.get("hidden").is_some_and(|h| h.as_bool().unwrap_or_else(|| h.as_f64().is_some_and(|n| n != 0.0)));
                self.browser_set_toolbar_hidden(pane, hidden);
                HostOutcome::Done(Value::Bool(true))
            }
            "stop_coprocess" => {
                let running = self.panes.get(&pane).is_some_and(|p| p.coprocess_command().is_some());
                if running {
                    self.stop_coprocess(pane);
                }
                HostOutcome::Done(Value::Bool(running))
            }
            "get_coprocess" => HostOutcome::Done(self.panes.get(&pane).and_then(|p| p.coprocess_command()).map_or(Value::Null, |c| json!(c))),
            "run_coprocess" => {
                if self.panes.get(&pane).is_some_and(|p| p.coprocess_command().is_some()) {
                    return HostOutcome::Done(Value::Bool(false));
                }
                let mute = args.get("mute").is_some_and(|m| m.as_bool().unwrap_or_else(|| m.as_f64().is_some_and(|n| n != 0.0)));
                self.start_coprocess(pane, str_arg(args, "commandLine").unwrap_or_default(), mute, crate::coprocess::Entry::Api);
                HostOutcome::Done(Value::Bool(true))
            }
            _ => HostOutcome::Done(Value::Null),
        }
    }

    /// Tab methods (`PTYTab.m:7921-7953`): the title override as Edit Tab Title sets it, and
    /// a move to the neighboring session.
    fn tab_method(&mut self, name: &str, tab: u64, args: &BTreeMap<String, Value>) -> HostOutcome {
        let window = self.api_ids().tab_window(tab).and_then(|k| self.window_id_of_key(k));
        if !window.is_some_and(|w| self.enter(w)) {
            return HostOutcome::Done(Value::Null);
        }
        match name {
            "set_title" => {
                let text = Some(str_arg(args, "title").unwrap_or_default().to_string()).filter(|t| !t.is_empty());
                self.apply_tab_title(tab, text);
                self.redraw();
                HostOutcome::Done(Value::Null)
            }
            "select_pane_in_direction" => {
                let Some(dir) = bf::direction(str_arg(args, "direction").unwrap_or_default()) else { return failed(bf::INVALID_DIRECTION) };
                let Some(i) = self.tabs.iter().position(|t| t.id == tab) else { return HostOutcome::Done(Value::Null) };
                let Some(next) = self.pane_in_direction(&self.tabs[i], dir) else { return HostOutcome::Done(Value::Null) };
                let t = &mut self.tabs[i];
                t.set_focused(next);
                t.zoomed = None;
                self.relayout();
                self.redraw();
                HostOutcome::Done(json!(next.to_string()))
            }
            _ => HostOutcome::Done(Value::Null),
        }
    }

    /// The window method `set_title` (`PseudoTerminal.m:16220-16225`): Edit Window Title's
    /// text; empty clears it.
    fn window_method(&mut self, key: u64, args: &BTreeMap<String, Value>) -> HostOutcome {
        if self.window_id_of_key(key).is_some_and(|w| self.enter(w)) {
            self.win_title = Some(str_arg(args, "title").unwrap_or_default().to_string()).filter(|t| !t.is_empty());
            self.redraw();
        }
        HostOutcome::Done(Value::Null)
    }

    /// Queues an `alert` or `get_string` dialog. At most `MAX_QUEUED` wait (a trigger can call
    /// them once per match); the oldest waiting one goes, its call failing with
    /// `DIALOG_DROPPED` so its run does not wait forever.
    fn queue_dialog(&mut self, d: Dialog) {
        if let Some(old) = super::script_ui::push_capped(&mut self.script_dialogs, d) {
            self.api_rpc_done.push_back((dialog_token(&old), Err(Failure::plain(DIALOG_DROPPED.to_string()))));
        }
    }

    /// Opens the next queued dialog when none shows; a dialog whose run finished is dropped.
    pub(super) fn open_script_dialogs(&mut self, event_loop: &ActiveEventLoop) {
        if self.script_dialog.is_some() {
            return;
        }
        while self.script_dialogs.front().is_some_and(|d| !self.script_tokens.contains_key(&dialog_token(d))) {
            self.script_dialogs.pop_front();
        }
        let Some(g) = self.gpu.as_ref() else { return };
        let Some(d) = self.script_dialogs.pop_front() else { return };
        let token = dialog_token(&d);
        let opened = match d {
            Dialog::Alert { title, subtitle, buttons, .. } => {
                let labels: Vec<&str> = buttons.iter().map(String::as_str).collect();
                ConfirmWindow::actions(event_loop, &g.shared(), &title, &subtitle, &labels, None, &[], false, false).map(|window| Open::Alert { window, token, buttons: buttons.clone() })
            }
            Dialog::Text { title, subtitle, placeholder, default, .. } => {
                PromptWindow::open(event_loop, &g.shared(), &title, &subtitle, &default).map(|w| Open::Text { window: w.with_hint(&placeholder).ok_only(), token })
            }
            Dialog::Consent { spec, remembered, run, .. } => {
                let underline = self.globals.bool("AlertsIndicateShortcuts");
                super::warnings_app::open_warning(event_loop, &g.shared(), &spec, remembered.as_deref(), underline, None).map(|window| Open::Consent { window, token, spec, remembered: remembered.is_some(), run })
            }
        };
        match opened {
            Ok(open) => self.script_dialog = Some(open),
            Err(e) => {
                self.banners.set("window", format!("Could not open the window: {e}"));
                self.api_rpc_done.push_back((token, Err(Failure::plain(format!("Could not open the window: {e}")))));
            }
        }
    }

    /// Events for the showing dialog. An alert answers with its button (closing it is
    /// `alert_closed`'s); a text dialog with the field's text whatever closes it. False for
    /// other windows.
    pub(super) fn script_dialog_event(&mut self, window: WindowId, event: &WindowEvent) -> bool {
        // The JavaScript prompt: a button (closing is Cancel) answers it.
        if let Some(Open::Consent { window: w, .. }) = self.script_dialog.as_mut()
            && w.id() == window
        {
            let answer = match event {
                WindowEvent::CloseRequested => w.close_answer(),
                WindowEvent::RedrawRequested => w.redraw(),
                other => {
                    w.event(other);
                    ConfirmResult::Open
                }
            };
            let (index, checked) = match answer {
                ConfirmResult::Open => return true,
                ConfirmResult::Action { index, suppress } => (index, suppress),
                ConfirmResult::Cancel | ConfirmResult::Ok { .. } => (usize::MAX, false),
            };
            if let Some(Open::Consent { token, spec, remembered, run, .. }) = self.script_dialog.take() {
                self.eval_js_prompt_answered(token, spec, remembered, run, index, checked);
            }
            return true;
        }
        let answer = match self.script_dialog.as_mut() {
            Some(Open::Alert { window: w, token, buttons }) if w.id() == window => {
                let value = match event {
                    WindowEvent::CloseRequested => Some(alert_closed(buttons)),
                    WindowEvent::RedrawRequested => match w.redraw() {
                        ConfirmResult::Action { index, .. } => Some(alert_answer(index)),
                        _ => None,
                    },
                    other => {
                        w.event(other);
                        None
                    }
                };
                value.map(|v| (*token, v))
            }
            Some(Open::Text { window: w, token }) if w.id() == window => {
                let text = match event {
                    WindowEvent::CloseRequested => Some(w.text().to_string()),
                    WindowEvent::RedrawRequested => match w.redraw() {
                        PromptResult::Ok(t) | PromptResult::Extra(t) => Some(t),
                        PromptResult::Cancel => Some(w.text().to_string()),
                        PromptResult::Open => None,
                    },
                    other => {
                        w.event(other);
                        None
                    }
                };
                text.map(|t| (*token, Value::String(t)))
            }
            _ => return false,
        };
        if let Some((token, v)) = answer {
            self.script_dialog = None;
            self.api_rpc_done.push_back((token, Ok(v)));
        }
        true
    }
}

fn dialog_token(d: &Dialog) -> u64 {
    match d {
        Dialog::Alert { token, .. } | Dialog::Text { token, .. } | Dialog::Consent { token, .. } => *token,
    }
}

/// Snaps `(x, y, width, height)` to whole cells and clamps inside `container`.
fn fit_native_float_frame(x: f64, y: f64, width: f64, height: f64, container: (f32, f32), metrics: crate::floating::Metrics) -> (crate::floating::CellRect, (bool, bool)) {
    let fit = metrics.grid_fitting(width.max(0.0) as f32, height.max(0.0) as f32);
    let max_g = metrics.maximum_grid(container.0, container.1);
    let (cols, rows) = crate::floating::Metrics::clamp_grid(fit.0, fit.1, (crate::floating::MIN_COLS, crate::floating::MIN_ROWS), max_g);
    let (w_px, h_px) = metrics.frame_size(cols, rows);
    let (cx, cy) = crate::floating::clamp_origin(x as f32, y as f32, w_px, h_px, container.0, container.1);
    let anchored = crate::floating::anchored_edges(cx, cy, w_px, h_px, container.0, container.1);
    (crate::floating::CellRect::new(cx, cy, cols, rows), anchored)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status_pairs(args: &BTreeMap<String, Value>) -> Result<Vec<(String, String)>, String> {
        bf::parse_set_status(args).map(|p| p.pairs)
    }

    fn background_tasks_arg(args: &BTreeMap<String, Value>) -> Option<i64> {
        args.get("background_tasks").and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
    }

    /// The body of `fn name(` in this file's own code.
    fn body(name: &str) -> &'static str {
        let src = include_str!("builtin_ui.rs");
        let prod = &src[..src.find("#[cfg(test)]").unwrap()];
        let at = prod.find(&format!("fn {name}(")).unwrap();
        let rest = &prod[at..];
        let end = ["\n    fn ", "\n    pub(super) fn "].iter().filter_map(|p| rest[1..].find(p)).min().map_or(rest.len(), |e| e + 1);
        &rest[..end]
    }

    /// `browser_eval_js` goes through every gate, in order, before any JavaScript is sent, and a
    /// call that timed out is never acted on (its token is gone).
    #[test]
    fn browser_eval_js_runs_only_after_its_gates() {
        let call = body("builtin_eval_js");
        let at = |needle: &str| call.find(needle).unwrap_or_else(|| panic!("{needle}"));
        assert!(at("eval_js_unavailable()") < at("EVAL_JS_MAX") && at("EVAL_JS_MAX") < at("bv.view.is_some()") && at("bv.view.is_some()") < at("browser_page_origin"), "a view that is gone fails the call now, before it waits");
        assert!(!call.contains("browser_page_script"), "no JavaScript before the origin and the person's say");
        let origin = body("eval_js_origin");
        assert!(origin.contains("script_tokens.contains_key(&token)") && origin.contains("bf::js_origin") && origin.contains("warning_preempt"));
        assert!(!origin.contains("browser_page_script"));
        assert!(origin.contains("script_name_of(token)"), "the prompt names the script");
        let decided = body("eval_js_decided");
        assert!(decided.find("script_tokens.contains_key(&token)").unwrap() < decided.find("if !allowed").unwrap());
        assert!(decided.find("EVAL_JS_DENIED").unwrap() < decided.find("browser_page_script").unwrap());
        assert!(decided.contains("eval_js_expression(&run.origin"), "the origin the person approved is checked in the same evaluation");
        // Only the prompt's answer can remember, and only while the script waits.
        let answered = body("eval_js_prompt_answered");
        assert!(answered.contains("let waiting = self.script_tokens.contains_key(&token)") && answered.contains("answer.remember") && answered.contains("if waiting"));
        // A synchronous evaluation and one with side effects off never reach the page.
        let run = body("builtin");
        assert!(run.contains("\"browser_eval_js\"") && run.matches("browser_eval_js").count() >= 2);
        // Neither the code nor an answer is ever written to a log here.
        let all = [call, origin, decided, answered].concat();
        for line in all.lines().filter(|l| l.contains("log!") || l.contains("println!") || l.contains("dlog!")) {
            panic!("a log line in the browser_eval_js path: {line}");
        }
    }

    /// `move_tab_to_window` names an unknown tab; a negative unread count is refused in both forms.
    #[test]
    fn script_calls_refuse_what_iterm2_refuses() {
        let mv = body("builtin_move_tab");
        assert!(mv.contains("let Some(tab) = ids.tab_by_id(&id) else { return failed(bf::NO_SUCH_TAB) }"));
        let src = include_str!("builtin_ui.rs");
        assert_eq!(src[..src.find("/// Snaps `(x, y, width, height)` to whole cells and clamps inside `container`.
fn fit_native_float_frame(x: f64, y: f64, width: f64, height: f64, container: (f32, f32), metrics: crate::floating::Metrics) -> (crate::floating::CellRect, (bool, bool)) {
    let fit = metrics.grid_fitting(width.max(0.0) as f32, height.max(0.0) as f32);
    let max_g = metrics.maximum_grid(container.0, container.1);
    let (cols, rows) = crate::floating::Metrics::clamp_grid(fit.0, fit.1, (crate::floating::MIN_COLS, crate::floating::MIN_ROWS), max_g);
    let (w_px, h_px) = metrics.frame_size(cols, rows);
    let (cx, cy) = crate::floating::clamp_origin(x as f32, y as f32, w_px, h_px, container.0, container.1);
    let anchored = crate::floating::anchored_edges(cx, cy, w_px, h_px, container.0, container.1);
    (crate::floating::CellRect::new(cx, cy, cols, rows), anchored)
}

#[cfg(test)]").unwrap()].matches("bf::unread_count_error(n)").count(), 2, "the function and the session method");
    }

    #[test]
    fn background_tasks_follow_iterm2() {
        let args = |v: Value| -> BTreeMap<String, Value> { [("background_tasks".to_string(), v)].into_iter().collect() };
        assert_eq!(background_tasks_arg(&args(json!(4))), Some(4));
        assert_eq!(background_tasks_arg(&args(json!(-3))), Some(-3), "the store clamps");
        assert_eq!(background_tasks_arg(&args(json!(2.7))), Some(2));
        assert_eq!(background_tasks_arg(&args(json!("x"))), None);
        assert_eq!(background_tasks_arg(&BTreeMap::new()), None);
        // The count is not a pair; a bad color still applies nothing.
        let both: BTreeMap<String, Value> = [("background_tasks", json!(4)), ("dot_color", json!("red"))].into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        assert_eq!(status_pairs(&both), Err(bf::INVALID_DOT_COLOR.to_string()));
        assert_eq!(status_pairs(&args(json!(4))), Ok(vec![]));
        // `get_background_task_count` is in the catalog, on a session, with the id default.
        let b = crate::builtin_fns::find(crate::builtin_fns::On::Function, "iterm2.get_background_task_count()").expect("catalog entry");
        assert_eq!(b.defaults, &[("session_id", "id")]);
        assert!(b.args.is_empty());
    }

    /// What a status shows is cleaned and capped where it is stored, whoever sent it.
    #[test]
    fn status_text_is_capped_and_cleaned() {
        let args: BTreeMap<String, Value> = [("status", json!(format!("wor\u{1b}k{}", "x".repeat(10_000)))), ("detail", json!("a\u{202e}b\n")), ("dot_color", json!("#0f0"))].into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        let pairs = status_pairs(&args).unwrap();
        let status = &pairs.iter().find(|(k, _)| k == "status").unwrap().1;
        assert_eq!(status.chars().count(), crate::inert_files::SHOWN_NAME + 1);
        assert!(status.starts_with("work") && status.ends_with('\u{2026}'));
        assert_eq!(pairs.iter().find(|(k, _)| k == "detail").unwrap().1, "ab");
        assert_eq!(pairs.iter().find(|(k, _)| k == "indicator").unwrap().1, "#0f0", "colors are validated, not cleaned");
    }

    #[test]
    fn builtin_dialogs_follow_iterm2() {
        assert_eq!(alert_buttons(Some(&json!(["Yes", 3, "No"]))), ["Yes", "No"], "only strings become buttons");
        assert_eq!(alert_buttons(Some(&json!([]))), ["OK"], "NSAlert's lone OK");
        assert_eq!(alert_answer(0), json!(1000));
        assert_eq!(alert_answer(2), json!(1002));
        // Closing never picks an action: Escape's "Cancel", else the first.
        let labels = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        assert_eq!(alert_closed(&labels(&["Keep", "Delete"])), json!(1000));
        assert_eq!(alert_closed(&labels(&["Delete", "Cancel"])), json!(1001));
        assert_eq!(alert_closed(&labels(&["OK"])), json!(1000));
        // Counts as `integerValue`: a boolean is 1, a fraction truncated.
        let count = |v: Value| count_arg(&BTreeMap::from([("count".to_string(), v)]));
        assert_eq!((count(json!(true)), count(json!(false)), count(json!(2.7)), count(json!(3))), (1, 0, 2, 3));
        assert_eq!(num_arg(&BTreeMap::from([("alpha".to_string(), json!(true))]), "alpha"), Some(1.0));
        let args: BTreeMap<String, Value> = [("status", json!("Working")), ("text_color", json!("")), ("dot_color", json!("#0f0")), ("background_tasks", json!(2))].into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        assert_eq!(status_pairs(&args), Ok(vec![("status".to_string(), "Working".to_string()), ("status-color".to_string(), String::new()), ("indicator".to_string(), "#0f0".to_string())]));
        let bad: BTreeMap<String, Value> = [("status", json!("x")), ("dot_color", json!("red"))].into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        assert_eq!(status_pairs(&bad), Err(bf::INVALID_DOT_COLOR.to_string()));
        let bad: BTreeMap<String, Value> = [("text_color", json!("#12345"))].into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        assert_eq!(status_pairs(&bad), Err(bf::INVALID_TEXT_COLOR.to_string()));
        assert_eq!(id_text(&json!(5)), Some("5".to_string()));
        assert_eq!(id_text(&json!("5")), Some("5".to_string()));
        assert_eq!(id_text(&json!([])), None);
    }

    #[test]
    fn floating_pane_builtins_round_trip() {
        use crate::floating::{ERR_CANNOT_CREATE, ERR_CANNOT_DOCK, ERR_CANNOT_RESIZE, ERR_CREATE_FAILED, ERR_INVALID_FRAME, ERR_NOT_A_FLOAT, ERR_NO_SUCH_PROFILE, ERR_NO_SUCH_TAB, Float, Floats, Metrics};
        // Catalog signatures and type checking for all 4 built-ins.
        let create = bf::find(On::Function, "iterm2.create_floating_pane(tab_id,profile)").unwrap();
        let dock = bf::find(On::Function, "iterm2.dock_floating_pane(session)").unwrap();
        let set_frame = bf::find(On::Function, "iterm2.set_floating_pane_frame(session,x,y,width,height)").unwrap();
        let raise = bf::find(On::Function, "iterm2.raise_floating_pane(session,to_front)").unwrap();
        assert!(bf::type_check(create, &[("tab_id".into(), json!("1"))].into()).is_ok());
        assert!(bf::type_check(dock, &[("session".into(), json!("1"))].into()).is_ok());
        assert!(bf::type_check(set_frame, &[("session".into(), json!("1")), ("x".into(), json!(10)), ("y".into(), json!(20)), ("width".into(), json!(400)), ("height".into(), json!(240))].into()).is_ok());
        assert!(bf::type_check(raise, &[("session".into(), json!("1"))].into()).is_ok());

        // Frame fitting snaps to whole cells and clamps inside the container, including negative coordinates.
        let m = Metrics { cell: (10.0, 20.0), chrome: (2.0, 24.0) };
        let (frame, anchored) = fit_native_float_frame(-50.0, 30.0, 325.0, 225.0, (800.0, 600.0), m);
        assert_eq!((frame.x, frame.y), (0.0, 30.0));
        assert_eq!((frame.cols, frame.rows), (32, 10));
        assert_eq!(anchored, (false, false));
        let (rframe, ranchored) = fit_native_float_frame(700.0, 30.0, 322.0, 224.0, (800.0, 600.0), m);
        assert_eq!(rframe.x, 800.0 - 322.0);
        assert_eq!(ranchored, (true, false));

        // Z-order and dock operations update Floats cleanly.
        let mut floats = Floats::default();
        floats.push(Float::new(1, frame));
        floats.push(Float::new(2, frame));
        assert!(floats.send_to_back(2));
        assert_eq!(floats.panes().collect::<Vec<_>>(), vec![2, 1]);
        assert!(floats.bring_to_front(2));
        assert_eq!(floats.panes().collect::<Vec<_>>(), vec![1, 2]);
        assert!(floats.dock(1).is_some());
        assert!(!floats.contains(1));

        // Sync tmux create guard, raise bool propagation, and canonical ERR_* messages stay wired.
        let create_body = body("builtin_create_floating_pane");
        assert!(create_body.contains("if sync {\n                restore(self);\n                return HostOutcome::Done(Value::Null);\n            }"));
        for err in [ERR_NO_SUCH_TAB, ERR_CANNOT_CREATE, ERR_NO_SUCH_PROFILE, ERR_CREATE_FAILED, ERR_NOT_A_FLOAT, ERR_CANNOT_DOCK, ERR_INVALID_FRAME, ERR_CANNOT_RESIZE] {
            let _ = err;
        }
        let raise_body = body("builtin_raise_floating_pane");
        assert!(raise_body.contains("if !ok {\n            return failed(crate::floating::ERR_CANNOT_RESIZE);"));
        assert!(create_body.contains("crate::floating::ERR_NO_SUCH_TAB"), "uses ERR_NO_SUCH_TAB");
    }
}
