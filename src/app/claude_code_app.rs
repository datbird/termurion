//! The Claude Code integration in the app (Termurion > Install, Reinstall and Uninstall Claude
//! Code Integration): the setup window and its steps, the hook install and removal, the four
//! questions (every one closes to its safe answer, P10), the health monitor that runs once
//! per launch (`HM`) and the announcement bar at three Claude sessions (`CWT`, `NAG`). The
//! person's `settings.json` is read, merged and replaced by `claude_code`'s pure functions;
//! nothing here writes it any other way.

use super::scripts_alerts::{ask, Ask, Then};
use super::*;
use crate::cc_onboarding_ui::{OnboardAct, OnboardingWindow};
use crate::claude_code::{self as cc, Step};
use crate::toolbelt::ToolId;
use crate::warnings::Kind;
use std::collections::HashSet;
use std::path::Path;

/// The settings.json question for the alerts.
fn failed_ask(text: &str) -> Ask {
    ask(cc::HOOK_FAILED, text, &[crate::api_auth::OK], None, Kind::Persistent, Then::Nothing)
}

/// "Uninstall Claude Code Integration?": a closed window cancels.
fn uninstall_ask(path: &Path) -> Ask {
    ask(cc::UNINSTALL_HEADING, &cc::uninstall_text(path), &[cc::UNINSTALL, crate::api_auth::CANCEL], None, Kind::Persistent, Then::ClaudeUninstall)
}

/// "Couldn't Remove Hooks": a closed window cancels.
fn remove_failed_ask(detail: &str) -> Ask {
    ask(cc::REMOVE_FAILED_HEADING, &cc::remove_failed(detail), &[cc::CONTINUE_BUTTON, crate::api_auth::CANCEL], None, Kind::Persistent, Then::ClaudeHooksFailed)
}

/// "Disable the Python API?": a closed window leaves it enabled.
fn disable_api_ask() -> Ask {
    ask(cc::DISABLE_API_HEADING, cc::DISABLE_API_TEXT, &[cc::LEAVE_ENABLED, cc::DISABLE], None, Kind::Persistent, Then::ClaudeDisableApi)
}

/// "Claude Code Integration Looks Broken": silenceable for good under `REPAIR_ID`, a closed
/// window is Not Now, and Reinstall is never remembered.
fn repair_ask(path: &Path) -> Ask {
    ask(cc::BROKEN_HEADING, &cc::broken_text(path), &[cc::REINSTALL, cc::NOT_NOW], Some(cc::REPAIR_ID), Kind::Permanent, Then::ClaudeRepair)
}

/// "Remove the Claude Code workgroup?" when the person's own copy differs from the installer's:
/// a closed window keeps it (P8).
fn edited_workgroup_ask() -> Ask {
    ask(
        "Remove the Claude Code Workgroup?",
        "The \u{201c}Claude Code\u{201d} workgroup in your settings is not the one the installer adds: you or an import changed it. Keep it, or remove it too?",
        &["Keep It", "Remove"],
        None,
        Kind::Persistent,
        Then::ClaudeEditedWorkgroup,
    )
}

/// "Enable Session Cookies?": a closed window cancels.
fn cookie_ask() -> Ask {
    ask(cc::COOKIE_HEADING, cc::COOKIE_TEXT, &cc::COOKIE_BUTTONS, None, Kind::Persistent, Then::ClaudeCookie)
}

/// What the watcher has decided about one claude.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClaudeState {
    Pending,
    /// An interactive session: counts toward the offer.
    Interactive,
    /// Not a session (a `claude -p` that outlived the dwell): never counts.
    OneOff,
}

/// One claude the watcher is judging: when it began, and what is decided.
#[derive(Clone, Copy, Debug)]
pub(super) struct ClaudeCheck {
    pub(super) since: Instant,
    pub(super) state: ClaudeState,
}

/// In-memory per-connection facts and active remote Claude Code operations (`ClaudeCodeRemoteConnectionFacts`).
/// Never written to disk so a connection's remote settings remain the sole source of truth.
#[derive(Default)]
pub(super) struct RemoteClaudeManager {
    next_op_id: u64,
    pub(super) config_dirs: HashMap<String, String>,
    pub(super) hook_present: HashMap<String, bool>,
    pub(super) it2_checked: HashSet<String>,
    pub(super) health_checked: HashSet<String>,
    pub(super) uninstalls: Vec<ActiveRemoteUninstall>,
    pub(super) ops: Vec<ActiveRemoteOp>,
}

pub(super) struct ActiveRemoteUninstall {
    pub(super) pane: PaneId,
    pub(super) guid: String,
    pub(super) label: String,
    pub(super) shell: Option<String>,
    pub(super) machine: cc::RemoteUninstallMachine,
}

pub(super) struct ActiveRemoteOp {
    pub(super) pane: PaneId,
    pub(super) guid: String,
    pub(super) label: String,
    pub(super) shell: Option<String>,
    pub(super) shell_version: Option<u32>,
    pub(super) machine: cc::RemoteHookOpMachine,
}

impl RemoteClaudeManager {
    pub(super) fn alloc_op(&mut self) -> u64 {
        self.next_op_id = self.next_op_id.wrapping_add(1).max(1);
        self.next_op_id
    }

    pub(super) fn forget_guid(&mut self, guid: &str) {
        self.config_dirs.remove(guid);
        self.hook_present.remove(guid);
        self.it2_checked.remove(guid);
        self.health_checked.remove(guid);
    }

    pub(super) fn next_due(&self) -> Option<Instant> {
        let u_due = self.uninstalls.iter().filter_map(|u| u.machine.next_due()).min();
        let o_due = self.ops.iter().filter_map(|o| o.machine.next_due()).min();
        [u_due, o_due].into_iter().flatten().min()
    }
}

/// Whether the foreground job is a `claude` whose command line says it never becomes a session here
/// (`claude -p`, `claude plugin list`): not worth an offer of the integration (iTerm2 afce7c434). The
/// command line is only known for the foreground job itself; a claude that is not it (a hook, a tool
/// call in front of it) is judged an interactive one.
fn claude_is_one_off(shell: &crate::marks::Shell) -> bool {
    shell.job.as_ref().is_some_and(|j| crate::proctree::same_job(&j.name, "claude") && cc::classify_claude_cmdline(&j.cmdline) == cc::ClaudeInvocation::NonInteractive)
}

impl App {
    /// The cookie setting and whether Termurion turned it on.
    fn claude_cookie(&self) -> cc::CookieState {
        cc::CookieState { on: self.globals.bool(super::api_ui::SET_COOKIE_KEY), by_termurion: self.globals.bool(cc::COOKIE_BY_KEY) }
    }

    fn claude_set_cookie(&mut self, state: cc::CookieState) {
        self.globals.set(super::api_ui::SET_COOKIE_KEY, toml::Value::Boolean(state.on));
        self.globals.set(cc::COOKIE_BY_KEY, toml::Value::Boolean(state.by_termurion));
        self.save_globals();
    }

    /// Turns the cookie back off when Termurion is the one who turned it on (a person's own
    /// setting is never touched): the Disable answer, and a setup closed before the hook is in.
    fn claude_revert_cookie(&mut self) {
        let now = self.claude_cookie();
        if now.reverted() != now {
            self.claude_set_cookie(now.reverted());
        }
    }

    /// Claude Code's settings.json: `CLAUDE_CONFIG_DIR` from Termurion's own environment, else the
    /// profile folder's `.claude`. (Returns the folder and the file.)
    fn claude_paths(&self) -> Result<(PathBuf, PathBuf), String> {
        let profile = crate::platform::paths::home_dir().ok_or_else(|| cc::NO_PROFILE.to_string())?;
        let dir = cc::config_dir(std::env::var("CLAUDE_CONFIG_DIR").ok().as_deref(), &profile);
        let file = cc::settings_path(&dir);
        Ok((dir, file))
    }

    /// The integration is installed as far as the menu knows.
    fn claude_known(&self) -> bool {
        cc::known(self.globals.bool(cc::HOOKS_KEY), self.claude_workgroup_installed(), self.globals.bool(cc::TRIGGERS_INSTALLED_KEY), self.globals.bool(cc::COMPLETED_KEY))
    }

    /// Enables Install, Reinstall and Uninstall by `known` in every window's menu bar.
    pub(super) fn refresh_claude_menu(&mut self) {
        let enabled = cc::menu_enabled(self.claude_known());
        for bar in self.menu_bars_mut() {
            // Install and Reinstall are not in the bar while LLM APIs are disallowed; Uninstall still follows.
            for (item, on) in bar.claude_items.iter().zip(enabled) {
                if let Some(item) = item {
                    item.set_enabled(on);
                }
            }
        }
    }

    /// Install and Reinstall: opens the setup window, or brings the open one forward.
    pub(super) fn install_claude_code(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(w) = &self.cc_onboarding {
            w.focus();
            return;
        }
        if self.gpu.is_none() {
            return;
        }
        // The cached triggers flag is read again from the profiles first: they may have changed since launch.
        self.reconcile_triggers_cache();
        let Some(g) = self.gpu.as_ref() else { return };
        let shown = match self.claude_paths() {
            Ok((_, file)) => file,
            Err(e) => return self.ask_scripts(failed_ask(&e)),
        };
        let steps = cc::steps(self.globals.bool(super::api_ui::ENABLE_KEY), self.globals.bool(super::api_ui::SET_COOKIE_KEY));
        let dark = self.dark();
        match OnboardingWindow::open(event_loop, &g.shared(), steps, &shown, dark) {
            Ok(mut w) => {
                w.focus();
                self.claude_sync_steps(&mut w);
                self.cc_onboarding = Some(w);
            }
            Err(e) => self.banners.set("window", format!("Could not open the window: {e}")),
        }
    }

    /// Marks the steps whose work is already done (the API on, the hook in, the Session Status
    /// tool showing), so a Reinstall shows them with their check mark.
    fn claude_sync_steps(&self, w: &mut OnboardingWindow) {
        let api = self.globals.bool(super::api_ui::ENABLE_KEY);
        let cookie = self.globals.bool(super::api_ui::SET_COOKIE_KEY);
        let hook = self.globals.bool(cc::HOOKS_KEY);
        let belt = self.belt.visible && self.toolbelt_tools().contains(&ToolId::SessionStatus);
        for (step, done) in [(Step::EnablePythonApi, api), (Step::EnableCookie, cookie), (Step::InstallHook, hook), (Step::ShowToolbelt, belt)] {
            if done {
                w.mark_done(step);
            }
        }
        for step in cc::pre_completed(self.claude_workgroup_installed(), self.globals.bool(cc::TRIGGERS_INSTALLED_KEY)) {
            w.mark_done(step);
        }
    }

    /// Each pass: a setup an answer asked for opens, and the open setup window shows what has
    /// become done (the Enable alert answered, say).
    ///
    /// Returns the one wake it needs: a claude's check that waits for its settle time, or the end of
    /// a resume's wait for a prompt. Nothing else is polled.
    pub(super) fn claude_tick(&mut self, event_loop: &ActiveEventLoop) -> Option<Instant> {
        let resume_due = self.agent_resume_tick();
        let now = Instant::now();
        self.claude_remote_poll_deadlines(now);
        if self.claude_check_due.is_some_and(|t| now >= t) {
            self.claude_check_due = None;
            self.claude_jobs_changed();
        }
        if std::mem::take(&mut self.claude_install_due) {
            self.install_claude_code(event_loop);
        }
        if let Some(mut w) = self.cc_onboarding.take() {
            self.claude_sync_steps(&mut w);
            self.cc_onboarding = Some(w);
        }
        let remote_due = self.claude_remote.next_due();
        [self.claude_check_due, resume_due, remote_due].into_iter().flatten().min()
    }

    /// Events for the setup window. False when `window` is not it.
    pub(super) fn cc_onboarding_event(&mut self, window: WindowId, event: &WindowEvent) -> bool {
        let Some(w) = self.cc_onboarding.as_mut().filter(|w| w.id() == window) else { return false };
        let acts = match event {
            WindowEvent::CloseRequested => vec![OnboardAct::Closed],
            WindowEvent::RedrawRequested => w.redraw(),
            other => {
                w.event(other);
                Vec::new()
            }
        };
        for act in acts {
            match act {
                OnboardAct::DoIt(step) => self.claude_do_step(step),
                OnboardAct::Picked(guids) => self.claude_install_triggers_picked(&guids),
                OnboardAct::Learn => {
                    if let Err(e) = super::semantic_ui::shell_open(cc::HELP_URL, false) {
                        self.banners.set("action", format!("Could not open {}: {e}", cc::HELP_URL));
                    }
                }
                OnboardAct::Closed => {
                    self.cc_onboarding = None;
                    // A setup left before the hook went in leaves nothing Termurion turned on.
                    if !self.globals.bool(cc::HOOKS_KEY) {
                        self.claude_revert_cookie();
                    }
                    break;
                }
            }
        }
        true
    }

    /// The current step's button.
    pub(super) fn claude_do_step(&mut self, step: Step) {
        match step {
            Step::EnablePythonApi => {
                // The forced "Enable Python API?" alert, only while the API is off (iTerm2 returns
                // early when it is on); the step is done once the API reads on.
                if !self.globals.bool(super::api_ui::ENABLE_KEY) {
                    self.queue_api_alert(super::api_ui::Alert::Enable);
                }
            }
            // The cookie has its own question; only its Enable answer turns it on.
            Step::EnableCookie => self.ask_scripts(cookie_ask()),
            Step::InstallHook => match self.install_hook() {
                Ok(_) => {
                    if let Some(w) = self.cc_onboarding.as_mut() {
                        w.mark_done(Step::InstallHook);
                    }
                }
                Err(e) => self.ask_scripts(failed_ask(&e)),
            },
            Step::InstallWorkgroup => match self.install_workgroup() {
                Ok(()) => {
                    if let Some(w) = self.cc_onboarding.as_mut() {
                        w.mark_done(Step::InstallWorkgroup);
                    }
                }
                Err(e) => self.ask_scripts(failed_ask(&e)),
            },
            // The profile picker opens in the setup window; its Install button does the work.
            Step::InstallTriggers => {
                let rows = self.claude_trigger_profiles();
                if rows.is_empty() {
                    self.ask_scripts(failed_ask("No profile can take the triggers: a dynamic profile has to be marked rewritable first."));
                } else if let Some(w) = self.cc_onboarding.as_mut() {
                    w.pick_profiles(rows);
                }
            }
            Step::ShowToolbelt => {
                // Shown when hidden, the Session Status tool added when absent; never toggled off.
                if !self.belt.visible {
                    self.set_toolbelt_visible(true, true);
                }
                if !self.toolbelt_tools().contains(&ToolId::SessionStatus) {
                    self.toggle_toolbelt_tool(ToolId::SessionStatus);
                }
                if let Some(w) = self.cc_onboarding.as_mut() {
                    w.mark_done(Step::ShowToolbelt);
                }
            }
        }
    }

    /// Writes the hook into Claude Code's settings.json; the file the hook went into. A failure
    /// is its one text and leaves the file as it was.
    pub(super) fn install_hook(&mut self) -> Result<PathBuf, String> {
        let (dir, file) = self.claude_paths()?;
        let exe = std::env::current_exe().map_err(|e| cc::read_failed(Path::new(cc::EXE), e))?.with_file_name(cc::EXE);
        if !exe.is_file() {
            return Err(cc::missing_exe(&exe));
        }
        cc::install_to(&file, &cc::hook_command(&exe))?;
        // The folder it went into before, when it differs (best effort: the new hook is in).
        // (Never the file just written: `old_folder_settings` compares folders by final path.)
        if let Some(old) = cc::old_folder_settings(&self.globals.string(cc::DIR_KEY), &file).filter(|old| !cc::same_path(old, &file)) {
            let _ = cc::uninstall_from(&old);
        }
        self.globals.set(cc::DIR_KEY, toml::Value::String(dir.to_string_lossy().into_owned()));
        self.globals.set(cc::HOOKS_KEY, toml::Value::Boolean(true));
        self.globals.set(cc::COMPLETED_KEY, toml::Value::Boolean(true));
        self.save_globals();
        self.refresh_claude_menu();
        self.start_remote_claude_installs();
        Ok(file)
    }

    /// Uninstall: the confirm question first.
    pub(super) fn uninstall_claude_code(&mut self) {
        match self.claude_paths() {
            Ok((_, file)) => self.ask_scripts(uninstall_ask(&file)),
            Err(e) => self.ask_scripts(failed_ask(&e)),
        }
    }

    /// "Uninstall" pressed: strips the hook (a missing file is success); a failure asks whether
    /// to go on.
    pub(super) fn claude_uninstall_confirmed(&mut self) {
        let (_, file) = match self.claude_paths() {
            Ok(p) => p,
            Err(e) => return self.ask_scripts(failed_ask(&e)),
        };
        match cc::uninstall_from(&file) {
            Ok(()) => {
                // The folder it was installed in before a change of CLAUDE_CONFIG_DIR, best effort.
                if let Some(old) = cc::old_folder_settings(&self.globals.string(cc::DIR_KEY), &file) {
                    let _ = cc::uninstall_from(&old);
                }
                self.claude_uninstalled();
                // A hook command that also runs the person's own programs stays: say so, or they
                // would think the hook is gone while it keeps running.
                let text = cc::read_settings(crate::localfs::judge_io(&file).and_then(|f| crate::localfs::read(&f)), &file).ok().flatten();
                let kept = cc::hook_commands_in(text.as_deref());
                if !kept.is_empty() {
                    self.globals.set(cc::HOOKS_KEY, toml::Value::Boolean(true));
                    self.save_globals();
                    self.refresh_claude_menu();
                    self.ask_scripts(ask(cc::KEPT_HEADING, &cc::kept_text(&file, &kept), &[crate::api_auth::OK], None, Kind::Persistent, Then::Nothing));
                }
                self.start_remote_claude_uninstalls();
            }
            Err(e) => self.ask_scripts(remove_failed_ask(&e.text(&file))),
        }
    }

    /// Collects distinct active SSH framing hosts with a non-empty home directory.
    fn remote_framing_targets(&self) -> Vec<(PaneId, String, String, String, Option<String>, Option<u32>)> {
        let mut seen_guids = HashSet::new();
        self.panes
            .iter()
            .filter_map(|(&pane, p)| {
                let c = p.conductor.as_deref()?.innermost_framing()?;
                let home = c.home_directory.as_deref().filter(|h| !h.is_empty())?.to_string();
                if !seen_guids.insert(c.guid.clone()) {
                    return None;
                }
                let label = c.identity().description();
                let own = p.own();
                let sh = own.shell();
                let shell = c.shell.clone().or_else(|| sh.shell.clone());
                Some((pane, c.guid.clone(), home, label, shell, sh.version))
            })
            .collect()
    }

    /// Starts non-blocking remote Claude Code hook installation across active SSH framing hosts.
    fn start_remote_claude_installs(&mut self) {
        let now = Instant::now();
        for (pane, guid, home, label, shell, shell_version) in self.remote_framing_targets() {
            if self.claude_remote.ops.iter().any(|o| o.guid == guid && o.machine.kind == cc::RemoteOpKind::Install) {
                continue;
            }
            let op_id = self.claude_remote.alloc_op();
            let sentinel = format!("IT2CCDIR{op_id}");
            let (machine, step) = cc::RemoteHookOpMachine::start(cc::RemoteOpKind::Install, op_id, home, sentinel, now);
            self.claude_remote.ops.push(ActiveRemoteOp { pane, guid: guid.clone(), label, shell, shell_version, machine });
            self.dispatch_remote_op_step(pane, &guid, op_id, step);
        }
    }

    /// Starts deadline-bounded remote Claude Code hook uninstall across active SSH framing hosts
    /// (`CONFIRMATION_CHECK_DEADLINE = 3s`, refusing loopback hosts via machine-token check).
    fn start_remote_claude_uninstalls(&mut self) {
        let now = Instant::now();
        for (pane, guid, home, label, shell, _) in self.remote_framing_targets() {
            if self.claude_remote.uninstalls.iter().any(|u| u.guid == guid) {
                continue;
            }
            let op_id = self.claude_remote.alloc_op();
            let sentinel = format!("IT2CCDIR{op_id}");
            let (machine, step) = cc::RemoteUninstallMachine::start(op_id, home, sentinel, now);
            self.claude_remote.uninstalls.push(ActiveRemoteUninstall { pane, guid: guid.clone(), label, shell, machine });
            self.dispatch_remote_uninstall_step(pane, &guid, step);
        }
    }

    fn dispatch_remote_op_step(&mut self, pane: PaneId, guid: &str, active_op_id: u64, step: cc::RemoteOpStep) {
        match step {
            cc::RemoteOpStep::RunPy { op_id, statements } => {
                if let Some(c) = self.panes.get_mut(&pane).and_then(|p| p.conductor.as_deref_mut()).and_then(|c| c.find_by_guid_mut(guid)) {
                    c.run_claude_py(op_id, statements);
                }
            }
            cc::RemoteOpStep::RunCmd { op_id, command } => {
                if let Some(c) = self.panes.get_mut(&pane).and_then(|p| p.conductor.as_deref_mut()).and_then(|c| c.find_by_guid_mut(guid)) {
                    c.run_claude_cmd(op_id, command);
                }
            }
            cc::RemoteOpStep::InstallDone { result, config_dir } => {
                self.finish_remote_install(guid, active_op_id, result, config_dir);
            }
            cc::RemoteOpStep::StatusDone { status, config_dir } => {
                self.finish_remote_status(guid, active_op_id, status, config_dir);
            }
        }
    }

    fn finish_remote_install(&mut self, guid: &str, op_id: u64, result: cc::RemoteInstallResult, config_dir: Option<String>) {
        let Some(pos) = self.claude_remote.ops.iter().position(|o| o.guid == guid && o.machine.op_id == op_id) else { return };
        let entry = self.claude_remote.ops.remove(pos);
        if let Some(dir) = config_dir {
            self.claude_remote.config_dirs.insert(guid.to_string(), dir);
        }
        match result {
            cc::RemoteInstallResult::Installed => {
                self.claude_remote.hook_present.insert(guid.to_string(), true);
                self.warn_remote_it2_reachability(&entry);
            }
            cc::RemoteInstallResult::ThisMachine => {}
            cc::RemoteInstallResult::HostNotResponding => {
                self.banners.set("claude-remote", format!("Could not install Claude Code hooks on {}: the host did not respond in time.", entry.label));
                self.redraw();
            }
            cc::RemoteInstallResult::It2Missing => {
                self.banners.set("claude-remote", format!("Could not install Claude Code hooks on {}: ~/.iterm2/bin/it2 was not found.", entry.label));
                self.redraw();
            }
            cc::RemoteInstallResult::IdentityUnknown => {
                self.banners.set("claude-remote", format!("Could not install Claude Code hooks on {}: could not confirm whether the host is this computer.", entry.label));
                self.redraw();
            }
            cc::RemoteInstallResult::Unreadable => {
                self.banners.set("claude-remote", format!("Could not install Claude Code hooks on {}: could not read settings.json.", entry.label));
                self.redraw();
            }
            cc::RemoteInstallResult::Malformed => {
                self.banners.set("claude-remote", format!("Could not install Claude Code hooks on {}: remote settings.json is not valid JSON.", entry.label));
                self.redraw();
            }
            cc::RemoteInstallResult::EditRefused => {
                self.banners.set("claude-remote", format!("Could not install Claude Code hooks on {}: existing hooks prevented editing settings.json.", entry.label));
                self.redraw();
            }
            cc::RemoteInstallResult::WriteFailed => {
                self.banners.set("claude-remote", format!("Could not install Claude Code hooks on {}: could not write settings.json.", entry.label));
                self.redraw();
            }
        }
    }

    fn finish_remote_status(&mut self, guid: &str, op_id: u64, status: cc::RemoteHookStatus, config_dir: Option<String>) {
        let Some(pos) = self.claude_remote.ops.iter().position(|o| o.guid == guid && o.machine.op_id == op_id) else { return };
        let entry = self.claude_remote.ops.remove(pos);
        if let Some(dir) = config_dir {
            self.claude_remote.config_dirs.insert(guid.to_string(), dir);
        }
        match status {
            cc::RemoteHookStatus::Healthy => {
                self.claude_remote.hook_present.insert(guid.to_string(), true);
                self.warn_remote_it2_reachability(&entry);
            }
            cc::RemoteHookStatus::Broken => {
                self.claude_remote.hook_present.insert(guid.to_string(), false);
                if self.globals.bool(cc::COMPLETED_KEY) {
                    self.banners.set("claude-remote", format!("Claude Code integration hooks on {} look broken and may need reinstalling.", entry.label));
                    self.redraw();
                }
            }
            cc::RemoteHookStatus::NotInstalled => {
                self.claude_remote.hook_present.insert(guid.to_string(), false);
            }
            cc::RemoteHookStatus::Unknown => {}
        }
    }

    fn warn_remote_it2_reachability(&mut self, entry: &ActiveRemoteOp) {
        if !self.claude_remote.it2_checked.insert(entry.guid.clone()) {
            return;
        }
        let it2_ok = entry.machine.wrapper_ok.unwrap_or(false);
        match cc::check_it2_reachability(entry.shell.as_deref(), entry.shell_version, it2_ok) {
            cc::It2Reachability::NeedsUpgrade { shell, .. } => {
                self.banners.set("claude-remote", format!("Upgrade shell integration on {} ({shell}) so Claude Code hooks can find it2.", entry.label));
                self.redraw();
            }
            cc::It2Reachability::UnsupportedShell(shell) => {
                self.banners.set("claude-remote", format!("Shell {shell} on {} may not support automatic PATH setup for Claude Code hooks.", entry.label));
                self.redraw();
            }
            cc::It2Reachability::Reachable | cc::It2Reachability::Unknown => {}
        }
    }

    fn dispatch_remote_uninstall_step(&mut self, pane: PaneId, guid: &str, step: cc::RemoteUninstallStep) {
        match step {
            cc::RemoteUninstallStep::RunPy { op_id, statements } => {
                if let Some(c) = self.panes.get_mut(&pane).and_then(|p| p.conductor.as_deref_mut()).and_then(|c| c.find_by_guid_mut(guid)) {
                    c.run_claude_py(op_id, statements);
                }
            }
            cc::RemoteUninstallStep::RunCmd { op_id, command } => {
                if let Some(c) = self.panes.get_mut(&pane).and_then(|p| p.conductor.as_deref_mut()).and_then(|c| c.find_by_guid_mut(guid)) {
                    c.run_claude_cmd(op_id, command);
                }
            }
            cc::RemoteUninstallStep::Finished(res) => {
                self.finish_remote_uninstall(guid, res);
            }
        }
    }

    fn finish_remote_uninstall(&mut self, guid: &str, res: cc::RemoteUninstallResult) {
        let Some(pos) = self.claude_remote.uninstalls.iter().position(|u| u.guid == guid) else { return };
        let entry = self.claude_remote.uninstalls.remove(pos);
        if res == cc::RemoteUninstallResult::Success {
            self.claude_remote.hook_present.insert(guid.to_string(), false);
            return;
        }
        let reason = match res {
            cc::RemoteUninstallResult::Success => return,
            cc::RemoteUninstallResult::HostNotResponding => "the host did not respond in time",
            cc::RemoteUninstallResult::HostIdentityUnknown => "could not confirm whether the host is this computer",
            cc::RemoteUninstallResult::Unreadable => "could not read ~/.claude/settings.json on the remote host",
            cc::RemoteUninstallResult::Malformed => "remote settings.json is not valid JSON",
            cc::RemoteUninstallResult::WriteFailed => "could not write settings.json on the remote host",
        };
        self.banners.set("claude-remote", format!("Could not remove Claude Code hooks on {}: {reason}.", entry.label));
        self.redraw();
    }

    fn claude_remote_poll_deadlines(&mut self, now: Instant) {
        let expired: Vec<(String, cc::RemoteUninstallResult)> = self
            .claude_remote
            .uninstalls
            .iter_mut()
            .filter_map(|u| u.machine.poll_deadline(now).map(|res| (u.guid.clone(), res)))
            .collect();
        for (guid, res) in expired {
            self.finish_remote_uninstall(&guid, res);
        }
        let expired_ops: Vec<(PaneId, String, u64, cc::RemoteOpStep)> = self
            .claude_remote
            .ops
            .iter_mut()
            .filter_map(|o| {
                let op_id = o.machine.op_id;
                o.machine.poll_deadline(now).map(|step| (o.pane, o.guid.clone(), op_id, step))
            })
            .collect();
        for (pane, guid, op_id, step) in expired_ops {
            self.dispatch_remote_op_step(pane, &guid, op_id, step);
        }
    }

    /// Handles `RemoteClaudeEvent` replies drained from `pane`'s SSH conductors.
    pub(super) fn deliver_remote_claude_event(&mut self, pane: PaneId, ev: crate::ssh_session::RemoteClaudeEvent) {
        let now = Instant::now();
        let ours = crate::host_identity::current_ours();
        match ev {
            crate::ssh_session::RemoteClaudeEvent::PyDone { guid, op_id, ok, output } => {
                if let Some(idx) = self.claude_remote.uninstalls.iter().position(|u| u.pane == pane && u.guid == guid && u.machine.op_id == op_id) {
                    let shell = self.claude_remote.uninstalls[idx].shell.clone();
                    let cached = self.claude_remote.config_dirs.get(&guid).cloned();
                    let step = self.claude_remote.uninstalls[idx].machine.on_py(ok, &output, ours.as_deref(), shell.as_deref(), cached.as_deref(), now);
                    self.dispatch_remote_uninstall_step(pane, &guid, step);
                } else if let Some(idx) = self.claude_remote.ops.iter().position(|o| o.pane == pane && o.guid == guid && o.machine.op_id == op_id) {
                    let shell = self.claude_remote.ops[idx].shell.clone();
                    let cached = self.claude_remote.config_dirs.get(&guid).cloned();
                    let step = self.claude_remote.ops[idx].machine.on_py(ok, &output, ours.as_deref(), shell.as_deref(), cached.as_deref(), now);
                    let next_op_id = self.claude_remote.ops[idx].machine.op_id;
                    self.dispatch_remote_op_step(pane, &guid, next_op_id, step);
                }
            }
            crate::ssh_session::RemoteClaudeEvent::CmdDone { guid, op_id, output, status } => {
                if let Some(idx) = self.claude_remote.uninstalls.iter().position(|u| u.pane == pane && u.guid == guid && u.machine.op_id == op_id) {
                    let step = self.claude_remote.uninstalls[idx].machine.on_cmd(status, &output, now);
                    self.dispatch_remote_uninstall_step(pane, &guid, step);
                } else if let Some(idx) = self.claude_remote.ops.iter().position(|o| o.pane == pane && o.guid == guid && o.machine.op_id == op_id) {
                    let step = self.claude_remote.ops[idx].machine.on_cmd(status, &output, now);
                    let next_op_id = self.claude_remote.ops[idx].machine.op_id;
                    self.dispatch_remote_op_step(pane, &guid, next_op_id, step);
                }
            }
        }
    }

    /// The hook is gone (or the person went on anyway): the flags clear, the menu follows, and
    /// with the API on it is offered off.
    pub(super) fn claude_uninstalled(&mut self) {
        // The workgroup and the triggers go with the hook (`CCM:finishUninstall`).
        self.uninstall_workgroup();
        self.uninstall_triggers();
        self.globals.set(cc::COMPLETED_KEY, toml::Value::Boolean(false));
        self.globals.set(cc::HOOKS_KEY, toml::Value::Boolean(false));
        self.save_globals();
        self.refresh_claude_menu();
        if self.globals.bool(super::api_ui::ENABLE_KEY) {
            self.ask_scripts(disable_api_ask());
        }
    }

    /// "Disable" pressed: the API goes off and its server stops.
    pub(super) fn claude_disable_api(&mut self) {
        self.set_api_enabled(false);
        self.sync_api_server();
        // The cookie Termurion turned on for the hook goes with the API; the person's own stays.
        self.claude_revert_cookie();
    }

    /// Whether another question shows or waits (the health monitor never stacks on one).
    fn claude_alert_busy(&self) -> bool {
        self.scripts_alert.is_some() || !self.scripts_alerts.is_empty() || !self.api_alerts.is_empty() || self.script_alert.is_some() || self.ai_alert.is_some() || !self.ai_asks.is_empty()
    }

    /// The jobs changed: the health monitor and the announcement look at the panes running
    /// Claude. Only a local foreground job counts: the local hook cannot report a remote
    /// claude (P13).
    pub(super) fn claude_jobs_changed(&mut self) {
        let claude: Vec<PaneId> = self
            .panes
            .iter()
            .filter(|(_, p)| p.exited.is_none() && p.conductor.is_none() && p.remote_job().is_none() && p.tmux_io().is_none())
            .filter(|(_, p)| {
                let own = p.own();
                crate::session_state::kind(&own.shell().job_ancestors, own.alt_screen()) == crate::session_state::Kind::ClaudeCode && !claude_is_one_off(own.shell())
            })
            .map(|(id, _)| *id)
            .collect();
        // A claude that left takes its check with it, so a relaunch starts a new one.
        self.claude_checks.retain(|p, _| claude.contains(p));
        if claude.is_empty() {
            self.claude_check_due = None;
        } else {
            let offered = self.claude_decide(&claude);
            // The health monitor: once per launch, on the first Claude pane, while the integration
            // is recorded as installed and no other question is up (it waits for the next change).
            if !self.claude_health_done && crate::ai_gate::llm_allowed(&self.globals) && self.globals.bool(cc::COMPLETED_KEY) && !self.claude_alert_busy() {
                self.claude_health_done = true;
                if let Ok((_, file)) = self.claude_paths() {
                    let text = cc::read_settings(crate::localfs::judge_io(&file).and_then(|f| crate::localfs::read(&f)), &file).ok().flatten();
                    if !cc::healthy(text.as_deref(), &cc::runnable_path) {
                        self.ask_scripts(repair_ask(&file));
                    }
                }
            }
            // The announcement: three or more panes run an interactive Claude, and nothing says the
            // person knows the integration.
            let last_use = self.globals.number(crate::status_tool::LAST_USE_KEY).unwrap_or(0.0);
            let visible = self.belt.visible && self.toolbelt_tools().contains(&ToolId::SessionStatus);
            if offered >= cc::WATCHER_THRESHOLD && crate::ai_gate::llm_allowed(&self.globals) && cc::watcher_enabled(self.globals.bool(cc::WATCHER_OFF_KEY), last_use, visible) && !self.claude_watcher_off {
                let live: Vec<PaneId> = self.panes.iter().filter(|(_, p)| p.exited.is_none()).map(|(id, _)| *id).collect();
                for pane in live {
                    if !self.bars.get(&pane).is_some_and(|b| b.has(cc::WATCHER_BAR)) {
                        self.ask(pane, cc::WATCHER_BAR, cc::WATCHER_TEXT, &cc::WATCHER_BUTTONS, false);
                    }
                }
            }
        }
        self.check_remote_claude_jobs();
    }

    /// Triggers one-time remote Claude hook health + `it2` reachability checks when a remote
    /// framing pane starts running an interactive Claude Code job.
    fn check_remote_claude_jobs(&mut self) {
        // Nothing about Claude Code is offered or repaired while LLM APIs are disallowed; the check is
        // not used up, so it runs when they are allowed again (iTerm2 98339d24f).
        if !crate::ai_gate::llm_allowed(&self.globals) {
            return;
        }
        let mut to_check: Vec<(PaneId, String, String, String, Option<String>, Option<u32>)> = Vec::new();
        for (&pane, p) in &self.panes {
            if p.exited.is_some() || p.tmux_io().is_some() {
                continue;
            }
            let Some(c) = p.conductor.as_deref().and_then(|c| c.innermost_framing()) else {
                continue;
            };
            let Some(home) = c.home_directory.as_deref().filter(|h| !h.is_empty()) else {
                continue;
            };
            let own = p.own();
            let alt = own.alt_screen();
            let remote_running = p.remote_job().is_some_and(|(job, ancestors)| {
                let is_one_off = job.is_some_and(|j| crate::proctree::same_job(&j.name, "claude") && cc::classify_claude_cmdline(&j.cmdline) == cc::ClaudeInvocation::NonInteractive);
                !is_one_off && crate::session_state::kind(&ancestors, alt) == crate::session_state::Kind::ClaudeCode
            });
            if !remote_running || self.claude_remote.health_checked.contains(&c.guid) || self.claude_remote.ops.iter().any(|o| o.guid == c.guid) {
                continue;
            }
            let sh = own.shell();
            let shell = c.shell.clone().or_else(|| sh.shell.clone());
            to_check.push((pane, c.guid.clone(), home.to_string(), c.identity().description(), shell, sh.version));
        }
        if to_check.is_empty() {
            return;
        }
        let now = Instant::now();
        for (pane, guid, home, label, shell, shell_version) in to_check {
            if !self.claude_remote.health_checked.insert(guid.clone()) {
                continue;
            }
            let op_id = self.claude_remote.alloc_op();
            let sentinel = format!("IT2CCDIR{op_id}");
            let (machine, step) = cc::RemoteHookOpMachine::start(cc::RemoteOpKind::Status, op_id, home, sentinel, now);
            self.claude_remote.ops.push(ActiveRemoteOp { pane, guid: guid.clone(), label, shell, shell_version, machine });
            self.dispatch_remote_op_step(pane, &guid, op_id, step);
        }
    }

    /// Decides, for each claude not yet decided, whether it is an interactive session worth counting
    /// toward the offer (iTerm2 afce7c434): its tty must be in raw mode once it has run `SETTLE`; a
    /// tty that cannot be read counts after `FALLBACK_DWELL`; one that stays canonical is given up on
    /// at `GIVE_UP`. Looked at on the job events that bring claude here, and once more at each
    /// deadline (`claude_check_due`, the one wake), never on a cadence: at most three reads of the
    /// tty per claude. Returns how many are interactive.
    fn claude_decide(&mut self, claude: &[PaneId]) -> usize {
        let now = Instant::now();
        let mut due: Option<Instant> = None;
        for pane in claude {
            let check = self.claude_checks.entry(*pane).or_insert(ClaudeCheck { since: now, state: ClaudeState::Pending });
            if check.state != ClaudeState::Pending {
                continue;
            }
            let since = check.since;
            let elapsed = now.saturating_duration_since(since);
            // claude is in the foreground job's ancestry (that is how it is found here), so its own
            // group has the tty.
            let decision = cc::decide(cc::ClaudeInvocation::Undetermined, self.claude_tty_mode(*pane), Some(true), elapsed);
            let state = match decision {
                cc::Decision::Offer => ClaudeState::Interactive,
                cc::Decision::Decline => ClaudeState::OneOff,
                cc::Decision::CheckAt(at) => {
                    due = Some(due.map_or(since + at, |d| d.min(since + at)));
                    ClaudeState::Pending
                }
            };
            if let Some(c) = self.claude_checks.get_mut(pane) {
                c.state = state;
            }
        }
        self.claude_check_due = due;
        self.claude_checks.values().filter(|c| c.state == ClaudeState::Interactive).count()
    }

    /// The mode of the tty claude runs on: read off the pty on Unix and macOS (`tcgetattr`). Windows
    /// has the console's input mode too (`console_mode_unless` attaches to the pane's console), but
    /// that is the job watcher's work on its own thread, not this one's, so there it is unknown and
    /// the dwell decides, as upstream does when a tty cannot be read.
    fn claude_tty_mode(&self, pane: PaneId) -> cc::TtyMode {
        if crate::platform::IS_WINDOWS {
            return cc::TtyMode::Unknown;
        }
        let Some(p) = self.panes.get(&pane) else { return cc::TtyMode::Unknown };
        let (Some(pid), Some(paused)) = (p.shell_pid(), p.console_pause_flag()) else { return cc::TtyMode::Unknown };
        crate::platform::pty::console_mode_unless(pid, &paused).map_or(cc::TtyMode::Unknown, cc::TtyMode::of_console_mode)
    }

    /// The announcement bar's answer. False for other bars.
    pub(super) fn claude_watcher_bar(&mut self, _pane: PaneId, id: &str, button: Option<&str>) -> bool {
        if id != cc::WATCHER_BAR {
            return false;
        }
        let [yes, never, _later] = cc::WATCHER_BUTTONS;
        match button {
            Some(b) if b == yes || b == never => {
                self.globals.set(cc::WATCHER_OFF_KEY, toml::Value::Boolean(true));
                self.save_globals();
                // Yes opens the setup on the next pass (the bar has no event loop).
                self.claude_install_due |= b == yes;
            }
            // Ask Later, or the bar closed: quiet until the next launch.
            _ => self.claude_watcher_off = true,
        }
        // Any answer takes the bar from every pane.
        for bars in self.bars.values_mut() {
            bars.retain(|b| b.id != cc::WATCHER_BAR);
        }
        self.redraw();
        true
    }

    /// An answer to one of the four questions.
    pub(super) fn claude_answered(&mut self, then: &Then, index: usize) {
        match (then, index) {
            (Then::ClaudeUninstall, 0) => self.claude_uninstall_confirmed(),
            (Then::ClaudeHooksFailed, 0) => self.claude_uninstalled(),
            // Remove: the person's edited copy goes too, on their answer.
            (Then::ClaudeEditedWorkgroup, 1) => self.remove_claude_workgroup(),
            (Then::ClaudeDisableApi, 1) => self.claude_disable_api(),
            (Then::ClaudeRepair, 0) => self.claude_install_due = true,
            // Enable: the one place the cookie is turned on, and only by the person's answer.
            (Then::ClaudeCookie, 0) => {
                let next = self.claude_cookie().enabled();
                self.claude_set_cookie(next);
            }
            _ => {}
        }
    }
}

// ---- resuming agent conversations a restart ended (iTerm2 3b08436fa)

use crate::announce::{self as an, ResumeEffect};

impl App {
    /// `iterm2.set_agent_conversation(...)` from the agent hook, in the session it came from.
    pub(super) fn agent_conversation_reported(&mut self, pane: PaneId, conversation_id: &str, ended: bool, quit: bool, agent: Option<&str>, directory: Option<&str>, transcript: Option<&str>) {
        self.workgroup_agent_conversation_reported(pane, conversation_id, ended);
        let effects = if ended {
            self.agent_resume.conversation_did_end(pane, conversation_id, quit)
        } else if let Some(agent) = agent {
            // An agent on a remote host, or in a tmux pane, would not run in a relaunched shell here.
            let can_resume = self.panes.get(&pane).is_some_and(|p| p.conductor.is_none() && p.remote_job().is_none() && p.tmux_io().is_none());
            self.agent_resume.conversation_did_start(pane, conversation_id, agent, directory, transcript, can_resume)
        } else {
            Vec::new()
        };
        self.apply_resume_effects(effects);
    }

    fn resume_enabled(&self) -> bool {
        self.globals.get(an::RESUME_SETTING).and_then(|v| v.as_bool()).unwrap_or(true)
    }

    /// Restoring `pane` started a new shell with its saved contents. `launch_dir` is where the new
    /// shell starts; `session` is the saved table.
    pub(super) fn agent_session_relaunched(&mut self, pane: PaneId, launch_dir: Option<String>, session: &toml::Value) {
        let ancestors = crate::restore_state::load_foreground_ancestors(session);
        let live = |p: PaneId| self.panes.get(&p).is_some_and(|x| x.exited.is_none());
        let effects = self.agent_resume.session_did_relaunch(pane, launch_dir, &ancestors, self.resume_enabled(), &live);
        self.apply_resume_effects(effects);
    }

    /// Launch-time restoration has created its sessions: the offers waiting for it go up.
    pub(super) fn agent_resume_restoration_done(&mut self) {
        let live = |p: PaneId| self.panes.get(&p).is_some_and(|x| x.exited.is_none());
        let effects = self.agent_resume.restoration_did_finish(&live);
        self.apply_resume_effects(effects);
    }

    /// A button of the offer's banner, or its closing. False for other bars.
    pub(super) fn agent_resume_bar(&mut self, pane: PaneId, id: &str, button: Option<&str>) -> bool {
        if id != an::RESUME_ID {
            return false;
        }
        let panes = &self.panes;
        let live = |p: PaneId| panes.get(&p).is_some_and(|x| x.exited.is_none());
        let ready = |p: PaneId| panes.get(&p).is_some_and(|x| x.own().at_prompt() != Some(false));
        let effects = self.agent_resume.answered(pane, button, &live, &ready);
        self.apply_resume_effects(effects);
        true
    }

    /// The session drew a prompt that a waiting resume asked to hear of: the command is typed now.
    pub(super) fn agent_resume_prompt(&mut self, pane: PaneId) {
        let live = |p: PaneId| self.panes.get(&p).is_some_and(|x| x.exited.is_none());
        let effects = self.agent_resume.prompt_did_show(pane, &live);
        self.apply_resume_effects(effects);
    }

    /// Each pass: gives up a resume that waited too long for a prompt (`announce::AWAIT_LIMIT`); the
    /// wake for the oldest one still waiting. Nothing while none waits.
    pub(super) fn agent_resume_tick(&mut self) -> Option<Instant> {
        let due = self.agent_resume.next_expiry()?;
        if Instant::now() >= due {
            self.agent_resume.expire_awaiting(Instant::now());
            return self.agent_resume.next_expiry();
        }
        Some(due)
    }

    fn apply_resume_effects(&mut self, effects: Vec<ResumeEffect>) {
        for effect in effects {
            match effect {
                ResumeEffect::Show { pane, text, buttons } => {
                    if let Some(b) = self.bars.get_mut(&pane) {
                        b.retain(|x| x.id != an::RESUME_ID);
                    }
                    if !self.ask(pane, an::RESUME_ID, text, &buttons, false) {
                        self.agent_resume.not_shown(pane);
                    }
                }
                ResumeEffect::Dismiss { pane } => {
                    if let Some(b) = self.bars.get_mut(&pane) {
                        b.retain(|x| x.id != an::RESUME_ID);
                    }
                    self.redraw();
                }
                ResumeEffect::Type { pane, record, launch_dir } => {
                    // Never into a session that ended or is asking for a password.
                    let typable = self.panes.get(&pane).is_some_and(|p| p.exited.is_none() && !p.ended && !p.at_password_prompt());
                    if !typable {
                        continue;
                    }
                    let shell = crate::pathnav::shell_of(self.composer_shell(pane).as_deref());
                    let line = format!("{}\n", record.command(launch_dir.as_deref(), shell));
                    self.user_write(pane, line.as_bytes(), crate::broadcast::Write::SendTextLocal);
                }
                ResumeEffect::WatchPrompt { pane } => {
                    if let Some(p) = self.panes.get_mut(&pane) {
                        p.own_mut().prompt_wanted = true;
                    }
                }
                ResumeEffect::Disable => {
                    self.globals.set(an::RESUME_SETTING, toml::Value::Boolean(false));
                    self.save_globals();
                }
            }
        }
    }
}

impl App {
    /// The workgroup the installer adds is in Termurion's workgroups (`workgroupAlreadyInstalled`).
    fn claude_workgroup_installed(&self) -> bool {
        self.workgroup_model.get(crate::workgroup::claude_code::WORKGROUP).is_some()
    }

    /// Install Workgroup (`installWorkgroupIfNeeded`): adds the Claude Code workgroup unless one with
    /// its id is there. A copy the person edited, or an import's, is never replaced. Nothing is added
    /// over a saved list Termurion could not read (the add would replace it).
    pub(super) fn install_workgroup(&mut self) -> Result<(), String> {
        if self.claude_workgroup_installed() {
            return Ok(());
        }
        if self.workgroup_model.is_undecodable() {
            return Err("Your saved workgroups could not be read, so the Claude Code workgroup was not added. Fix them in Settings > Arrangements > Workgroups first.".into());
        }
        if self.workgroup_model.workgroups.len() >= crate::workgroup::MAX_WORKGROUPS {
            return Err("There are too many workgroups to add another. Remove one in Settings > Arrangements > Workgroups first.".into());
        }
        // Termurion's own constant, added by the person's click: theirs, as the menu's New Workgroup is.
        self.workgroup_model.add(crate::workgroup::claude_code::config());
        self.workgroup_model.save(&mut self.globals);
        if !self.claude_workgroup_installed() {
            return Err("The Claude Code workgroup could not be stored.".into());
        }
        self.save_globals();
        self.menus_dirty = true;
        self.refresh_claude_menu();
        Ok(())
    }

    /// Uninstall's workgroup step (`uninstallWorkgroup`): the installer's own copy goes; one the person
    /// or an import changed is asked about, and a closed question keeps it (P8).
    pub(super) fn uninstall_workgroup(&mut self) {
        let Some(w) = self.workgroup_model.get(crate::workgroup::claude_code::WORKGROUP) else { return };
        if *w == crate::workgroup::claude_code::config() {
            self.remove_claude_workgroup();
        } else {
            self.ask_scripts(edited_workgroup_ask());
        }
    }

    pub(super) fn remove_claude_workgroup(&mut self) {
        self.workgroup_model.remove(crate::workgroup::claude_code::WORKGROUP);
        self.workgroup_model.save(&mut self.globals);
        self.save_globals();
        self.menus_dirty = true;
        self.refresh_claude_menu();
    }

    /// The profiles the installer may write triggers into: saved ones, and dynamic ones only when
    /// rewritable (their file is rewritten through the one write-back). Bonjour hosts and browser
    /// profiles never run triggers, so they are not offered.
    fn claude_trigger_profiles(&self) -> Vec<crate::cc_onboarding_ui::PickRow> {
        self.store
            .profiles
            .iter()
            .filter(|p| cc::eligible(p) && !self.store.transient.contains(&p.guid()) && !crate::browser::is_browser(&p.string("Custom Command")))
            .map(|p| crate::cc_onboarding_ui::PickRow { guid: p.guid(), name: crate::profile_list::display_text(&p.name()), dynamic: p.bool(crate::dynamic_profiles::DYNAMIC_KEY) })
            .collect()
    }

    /// The picker's Install: both triggers go into each chosen profile after the older copies are
    /// stripped (`addClaudeWorkgroupTriggers`), through `Profile::set` (the one write point) and, for a
    /// dynamic profile, the write-back queue. The step is done once every chosen profile holds them.
    fn claude_install_triggers_picked(&mut self, guids: &[String]) {
        let mut done = Vec::new();
        let mut full = Vec::new();
        for guid in guids {
            let Some(p) = self.store.get_mut(guid).filter(|p| cc::eligible(p)) else { continue };
            let stored = p.get("Triggers");
            match cc::with_ours(stored.as_ref()) {
                Some(list) => {
                    p.set("Triggers", list);
                    if cc::has_both(p.get("Triggers").as_ref()) {
                        done.push(guid.clone());
                    } else {
                        full.push(crate::profile_list::display_text(&p.name()));
                    }
                }
                None => full.push(crate::profile_list::display_text(&p.name())),
            }
        }
        self.claude_triggers_written(&done);
        // Session copies that override the triggers do not follow their profile: they get the pair too.
        let copies: Vec<String> = self.store.sessions.iter().filter(|s| done.contains(&s.original_guid()) && !cc::has_both(s.profile.get("Triggers").as_ref())).map(|s| s.profile.guid()).collect();
        for copy in copies {
            let stored = self.store.get(&copy).and_then(|p| p.get("Triggers"));
            if let Some(list) = cc::with_ours(stored.as_ref()) {
                self.store.set_session(&copy, &[("Triggers".to_string(), Some(list))]);
            }
        }
        self.refresh_panes();
        self.reconcile_triggers_cache();
        if !full.is_empty() {
            self.ask_scripts(failed_ask(&format!("These profiles have too many triggers to add two more: {}.", full.join(", "))));
        }
        if full.is_empty() && !done.is_empty()
            && let Some(w) = self.cc_onboarding.as_mut() {
                w.mark_done(Step::InstallTriggers);
            }
        self.refresh_claude_menu();
    }

    /// Saved, followed by the sessions, and the dynamic files queued (`dynamic_edited` ignores the rest).
    fn claude_triggers_written(&mut self, guids: &[String]) {
        for guid in guids {
            self.dynamic_edited(guid);
        }
        self.store.merge_sessions();
        self.save_due = Some(Instant::now() + SAVE_DELAY);
    }

    /// Uninstall's triggers step (`uninstallTriggers`): ours out of every profile the installer could
    /// write (a non-rewritable dynamic one is regenerated from its file, so it is skipped) and out of
    /// every session copy; nothing else in any list moves. The cache is recomputed.
    pub(super) fn uninstall_triggers(&mut self) {
        let mut changed = Vec::new();
        for p in self.store.profiles.iter_mut().filter(|p| cc::eligible(p)) {
            let Some(stored) = p.get("Triggers") else { continue };
            let Some(list) = stored.as_array() else { continue };
            let kept = cc::strip_ours(list);
            if kept.len() != list.len() {
                p.set("Triggers", toml::Value::Array(kept));
                changed.push(p.guid());
            }
        }
        self.claude_triggers_written(&changed);
        let copies: Vec<(String, Vec<toml::Value>)> = self
            .store
            .sessions
            .iter()
            .filter_map(|s| {
                let stored = s.profile.get("Triggers")?;
                let list = stored.as_array()?;
                let kept = cc::strip_ours(list);
                (kept.len() != list.len()).then(|| (s.profile.guid(), kept))
            })
            .collect();
        for (copy, kept) in copies {
            self.store.set_session(&copy, &[("Triggers".to_string(), Some(toml::Value::Array(kept)))]);
        }
        self.refresh_panes();
        self.reconcile_triggers_cache();
        self.refresh_claude_menu();
    }

    /// `triggersInstalledOnDisk`: every eligible profile holds both triggers, and there is one.
    fn triggers_installed_in_profiles(&self) -> bool {
        let mut any = false;
        for p in self.store.profiles.iter().filter(|p| cc::eligible(p) && !self.store.transient.contains(&p.guid())) {
            any = true;
            if !cc::has_both(p.get("Triggers").as_ref()) {
                return false;
            }
        }
        any
    }

    /// Reseeds the cached flag the menu reads (`reconcileTriggersCache`).
    pub(super) fn reconcile_triggers_cache(&mut self) {
        let on = self.triggers_installed_in_profiles();
        if self.globals.bool(cc::TRIGGERS_INSTALLED_KEY) != on {
            self.globals.set(cc::TRIGGERS_INSTALLED_KEY, toml::Value::Boolean(on));
            self.save_globals();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::scripts_alerts::{on_close, Answer};
    use super::*;

    /// The answer a closed window gives, as the label of the button it presses.
    fn closes_to(a: &Ask) -> String {
        let labels: Vec<&str> = a.spec.labels.iter().map(String::as_str).collect();
        match on_close(&a.then, crate::prompt_ui::close_index(&labels)) {
            Answer::Button(i) => labels[i].to_string(),
            Answer::Closed => "closed".into(),
        }
    }

    /// P10: every question closes to the answer that changes nothing, whatever the window's
    /// own close answer is.
    #[test]
    fn claude_questions_close_to_their_safe_answer() {
        let p = Path::new(r"C:\c\settings.json");
        assert_eq!(closes_to(&uninstall_ask(p)), "Cancel");
        assert_eq!(closes_to(&remove_failed_ask("x")), "Cancel");
        assert_eq!(closes_to(&disable_api_ask()), "Leave Enabled");
        assert_eq!(closes_to(&repair_ask(p)), "Not Now");
        assert_eq!(closes_to(&cookie_ask()), "Cancel");
        assert_eq!(closes_to(&edited_workgroup_ask()), "Keep It", "a closed window never removes the person's edited workgroup");
        let a = cookie_ask();
        assert_eq!((a.spec.heading.as_str(), a.spec.labels.clone(), a.spec.id), ("Enable Session Cookies?", vec!["Enable".to_string(), "Cancel".to_string()], None));
    }

    #[test]
    fn claude_questions_follow_iterm2() {
        let p = Path::new(r"C:\c\settings.json");
        let a = uninstall_ask(p);
        assert_eq!((a.spec.heading.as_str(), a.spec.labels.clone(), a.spec.cancel), ("Uninstall Claude Code Integration?", vec!["Uninstall".to_string(), "Cancel".to_string()], Some(1)));
        assert_eq!(a.spec.id, None, "never silenced");
        let a = remove_failed_ask("Could not read x.");
        assert_eq!((a.spec.heading.as_str(), a.spec.labels.clone()), ("Couldn\u{2019}t Remove Hooks", vec!["Continue".to_string(), "Cancel".to_string()]));
        assert!(a.spec.text.starts_with("Could not read x. Continue removing the workgroup and triggers anyway?"));
        let a = disable_api_ask();
        assert_eq!((a.spec.heading.as_str(), a.spec.labels.clone(), a.spec.id), ("Disable the Python API?", vec!["Leave Enabled".to_string(), "Disable".to_string()], None));
        // The repair prompt is silenceable for good, but never with Reinstall.
        let a = repair_ask(p);
        assert_eq!((a.spec.id.as_deref(), a.spec.kind, a.spec.heading.as_str()), (Some("NoSyncSuppressClaudeCodeIntegrationRepairPrompt"), Kind::Permanent, "Claude Code Integration Looks Broken"));
        assert_eq!(a.spec.never_remember, [0]);
        assert!(!a.spec.rememberable(0) && a.spec.rememberable(1));
        let a = failed_ask("Could not write to x: y");
        assert_eq!((a.spec.heading.as_str(), a.spec.labels.clone()), ("Failed to install hook", vec!["OK".to_string()]));
    }

    #[test]
    fn remote_claude_install_status_and_guarded_uninstall_are_wired() {
        let src = include_str!("claude_code_app.rs");
        let install_start = src.find("pub(super) fn install_hook").expect("install_hook");
        let install_body = &src[install_start..install_start + src[install_start..].find("\n    }").unwrap()];
        assert!(install_body.contains("start_remote_claude_installs()"));

        let uninst_start = src.find("pub(super) fn claude_uninstall_confirmed").expect("claude_uninstall_confirmed");
        let uninst_body = &src[uninst_start..uninst_start + src[uninst_start..].find("\n    }").unwrap()];
        let ok_pos = uninst_body.find("Ok(()) =>").expect("Ok arm");
        let err_pos = uninst_body.rfind("Err(e) =>").expect("Err arm");
        let call_pos = uninst_body.find("start_remote_claude_uninstalls()").expect("remote uninstall call");
        assert!(call_pos > ok_pos && call_pos < err_pos, "remote uninstall must only run inside Ok(())");

        assert!(src.contains("check_remote_claude_jobs") && src.contains("check_it2_reachability"));
    }
}
