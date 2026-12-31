//! SSH integration in the app: the handshake's requests from a pane's output
//! (`TD:3955-4049`: the connecting state, the conductor bootstrap and EndSSH), and the
//! conductor hook (milestone 14b): what each pane's DCS 2000p hook found, the setup at hook
//! time (`PS:20118-20170`) and the conductor's effects.

use super::*;
use crate::conductor::{hook_banner, setup_for_hook, Conductor};
use crate::conductor_parser::{Init, Token};
use crate::screen::Request;
use crate::ssh_hook::Out;
use crate::ssh_handshake::Handshake;
use crate::platform::ssh_secret::Server;
use crate::ssh_secret::{Claim, Secrets};
use std::sync::{Arc, Mutex};
use crate::ssh_session::Hop;

/// iTerm2's ssh_config search order (`ConfigFile` with `is_user_config` per OpenSSH/NMSSH):
/// Termurion's own ssh_config, the user's `~/.ssh/config`, then the system's files.
/// Relative, network, or symlink-to-network paths are filtered out before any probe.
fn ssh_config_files() -> Vec<crate::ssh_args::ConfigFile> {
    let mut out = Vec::new();
    out.push(crate::ssh_args::ConfigFile { path: crate::platform::paths::config_dir().join("ssh_config"), is_user_config: true });
    if let Some(home) = crate::platform::paths::home_dir() {
        out.push(crate::ssh_args::ConfigFile { path: home.join(".ssh").join("config"), is_user_config: true });
    }
    for sys in crate::platform::paths::system_ssh_config_files() {
        out.push(crate::ssh_args::ConfigFile { path: sys, is_user_config: false });
    }
    out.into_iter()
        .filter(|c| c.path.is_absolute() && crate::scripts::ancestors_stay_local(&c.path, &crate::netpath::read_reparse))
        .collect()
}

/// The word iTerm2's "this Mac" ends in on this OS.
const THIS_COMPUTER: &str = if cfg!(target_os = "macos") { "Mac" } else { "computer" };
// iTerm2's sentences name the token and the bind keys, words a log format may not hold
// (`dlog`); none of them carries a value.
const UNBOUND: &str = "it2ssh’s token is valid, but its arguments weren’t bound to it here, so this connection won’t be reconnected from this";
const REFUSED: &str = "Refused an it2ssh binding: its key or secret is unknown or used, or the secret is already bound";
const SECOND_PIPE: &str = "bind keys";

/// SendConductor: the origin token is claimed here with `it2ssh=`'s arguments, since the hook
/// carries this handshake's nonce in its place, and the answer goes with the nonce. Only the
/// arguments it2ssh bound to the token here are local: the host saw the token.
fn ssh_send_conductor_checked(secrets: &mut Secrets, p: &mut Pane, h: &Handshake) {
    let claim = secrets.claim(&h.token, &h.bound_arguments());
    if claim == Claim::Invalid && p.refuses_it2ssh(true) {
        return;
    }
    if claim == Claim::Claimed {
        // An older it2ssh, a binding that did not arrive, or a host that changed the arguments.
        crate::rlog!("{} {}", UNBOUND, THIS_COMPUTER);
    }
    p.ssh_send_conductor(h, claim);
}

/// `it2sshBind=` while untrusted (iTerm2 b8d060070): nothing is bound, but a binding with a live
/// key and token shows it2ssh ran here, and both are used up so printed text cannot repeat it.
/// The text to announce; an SSH profile's session never had the person run it2ssh.
fn ssh_refused_bind(secrets: &mut Secrets, p: &Pane, value: &str) -> Option<&'static str> {
    let mut parts = value.splitn(3, ' ');
    let genuine = match (parts.next(), parts.next(), parts.next()) {
        (Some(key), Some(token), Some(_)) => secrets.forgo(token, key),
        _ => false,
    };
    if !genuine {
        // The debug log only: output can print any number of these.
        crate::dlog!("Ignored an it2ssh binding while untrusted");
        return None;
    }
    crate::rlog!("it2ssh started here, but SSH Integration is off: the terminal is not trusted");
    Some(if p.ssh.profile_ssh && p.conductor.is_none() { OFF_FOR_PROFILE } else { OFF_FOR_IT2SSH })
}

/// `it2sshBind=`: the key, the token, and the arguments, which have spaces of their own.
fn ssh_bind_checked(secrets: &mut Secrets, value: &str) {
    let mut parts = value.splitn(3, ' ');
    let (Some(key), Some(token), Some(arguments)) = (parts.next(), parts.next(), parts.next()) else {
        crate::rlog!("Malformed it2ssh binding");
        return;
    };
    if !secrets.bind(token, key, arguments) {
        crate::rlog!("{}", REFUSED);
    }
}

/// The announcement for an it2ssh that SSH Integration cannot serve (iTerm2 b8d060070 80a472864).
pub(crate) const IT2SSH_OFF_ID: &str = "SSHIntegrationOffForIt2ssh";
pub(crate) const END_CONNECTION: &str = "End Connection";
const OFF_FOR_IT2SSH: &str = "SSH Integration is off because “Disable potentially insecure escape sequences” is on in Settings > Advanced, so it2ssh can’t finish connecting and this session will stop responding to typing. End the connection to get your shell back, or turn that setting off and run it2ssh again.";
const OFF_FOR_PROFILE: &str = "SSH Integration is off because “Disable potentially insecure escape sequences” is on in Settings > Advanced, so this SSH profile can’t finish connecting and this session will stop responding to typing. End the connection, or turn that setting off and open the profile again.";

/// Queues the announcement on the pane, once. Only a genuine binding gets here, so it skips the
/// cap that output's questions share.
fn announce_it2ssh_off(bars: &mut std::collections::HashMap<PaneId, crate::infobar::Bars>, pane: PaneId, text: &str) {
    let bars = bars.entry(pane).or_default();
    if !bars.has(IT2SSH_OFF_ID) {
        bars.push(crate::infobar::Bar { id: IT2SSH_OFF_ID.into(), text: text.into(), buttons: vec![END_CONNECTION.into()], important: true });
    }
}

/// Whether `root` of `tree` is the process seen before, not another one with its id.
fn was_seen(seen: &[(u32, u64)], root: u32, tree: &[crate::proctree::Proc]) -> bool {
    seen.iter().any(|&(pid, created)| pid == root && tree.iter().any(|p| p.pid == pid && p.created == created))
}

/// End Connection: ends the it2ssh connections under the pane's shell, as the process table has
/// them now. Nothing is typed. The ids it ended.
pub(crate) fn end_it2ssh_connection(shell: u32) -> Vec<u32> {
    end_connection_looking_every(shell, std::time::Duration::from_millis(30))
}

/// The most waits between looks, 90 ms in all: the click waits for this.
const LATE_LOOKS: usize = 3;

/// An ssh may be only starting. So an it2ssh that has none yet gets two waits for it to show, and
/// after the end one more look finds what became ssh meanwhile.
fn end_connection_looking_every(shell: u32, wait: std::time::Duration) -> Vec<u32> {
    let mut ended: Vec<(u32, u64)> = Vec::new();
    // Started by an it2ssh and not ssh so far. Once it2ssh is gone they are not under the shell.
    let mut undecided: Vec<(u32, u64)> = Vec::new();
    for look in 0..=LATE_LOOKS {
        // Git Bash forgets an it2ssh's parent, so the console is asked too.
        let console = crate::jobwatch::it2ssh_on_the_console_of(shell);
        let roots: Vec<u32> = std::iter::once(shell).chain(undecided.iter().chain(&console).map(|p| p.0)).collect();
        let trees = match crate::jobwatch::snapshot_trees(&roots, &roots, &mut Default::default()) {
            Ok((_, trees)) => trees,
            Err(e) => {
                crate::rlog!("End Connection could not read the process table: {}", crate::dlog::private(&e));
                break;
            }
        };
        let (mut ends, mut others, mut has_ssh) = (Vec::new(), Vec::new(), false);
        for root in roots {
            let Some(tree) = trees.get(&root) else { continue };
            // The same process as before, not another with its id, or one the console gave.
            let within = was_seen(&undecided, root, tree) || was_seen(&console, root, tree);
            if root != shell && !within {
                continue;
            }
            let found = crate::proctree::it2ssh_connection(tree, root, within);
            has_ssh |= found.has_ssh;
            let known = |pid: u32| tree.iter().find(|p| p.pid == pid).map(|p| (p.pid, p.created));
            for p in found.ends.into_iter().filter_map(known) {
                if !ended.contains(&p) && !ends.contains(&p) {
                    ends.push(p);
                }
            }
            others.extend(found.others.into_iter().filter_map(known));
        }
        others.sort_unstable();
        others.dedup();
        undecided = others;
        let after = !ended.is_empty();
        let starting = !after && !ends.is_empty() && !has_ssh;
        if !starting || look + 1 >= LATE_LOOKS {
            for (pid, created) in ends {
                match crate::platform::proc::terminate(pid, created) {
                    Ok(()) => ended.push((pid, created)),
                    // An it2ssh may go by itself once its ssh is ended.
                    Err(_) if !crate::platform::proc::process_alive(pid, created) => ended.push((pid, created)),
                    Err(e) => {
                        crate::rlog!("End Connection left process {}: {}", pid, crate::dlog::private(&e));
                    }
                }
            }
            // One look after the end, and more only while something may still become ssh.
            if ended.is_empty() || (after && undecided.is_empty()) {
                break;
            }
        }
        if look < LATE_LOOKS {
            std::thread::sleep(wait);
        }
    }
    crate::rlog!("End Connection ended {} it2ssh processes", ended.len());
    ended.into_iter().map(|p| p.0).collect()
}

/// The handshake's requests that spend origin secrets, for a pane of the app or of a test: the
/// announcement to show, if one. Any other request does nothing.
pub(crate) fn ssh_secret_request(secrets: &mut Secrets, p: &mut Pane, r: Request) -> Option<&'static str> {
    match r {
        Request::SshWillBegin(token) => {
            if secrets.is_live(&token) || !p.refuses_it2ssh(false) {
                p.ssh_will_begin();
            }
        }
        Request::SshBind(value) => ssh_bind_checked(secrets, value.as_str()),
        Request::SshSendConductor(h) => ssh_send_conductor_checked(secrets, p, &h),
        Request::SshRefusedLocalIt2ssh(value) => return ssh_refused_bind(secrets, p, value.as_str()),
        _ => {}
    }
    None
}

/// Tokens still work, but no it2ssh can bind, so no connection is local (iTerm2 254b69486
/// e9fc6f267). The error names the pipe too.
fn bind_keys_unserved(path: &str, error: &str) {
    crate::rlog!(
        "Can’t serve {} at {}: {}. SSH Integration connections won’t be reconnected from this {}.",
        SECOND_PIPE,
        crate::dlog::private(path),
        crate::dlog::private(error),
        THIS_COMPUTER
    );
}

/// The secret pipe and, only beside it, the bind key pipe: keys beside another Termurion's
/// tokens would bind nothing.
fn secret_pipes(secrets: &Arc<Mutex<Secrets>>) -> (Option<Server>, Option<Server>) {
    let tokens = match crate::platform::ssh_secret::start(secrets.clone()) {
        Ok(server) => server,
        Err(e) => {
            let e = crate::platform::ssh_secret::scrub_error(e);
            eprintln!("Termurion: the SSH origin secret pipe did not start: {e}");
            return (None, None);
        }
    };
    let keys = crate::platform::ssh_secret::start_bind_keys(secrets.clone())
        .map_err(|e| bind_keys_unserved(&crate::platform::ipc::bind_key_pipe_name().unwrap_or_default(), &e))
        .ok();
    (Some(tokens), keys)
}

impl App {
    /// Starts serving origin secrets on this user's pipe. A failure (another Termurion of this
    /// user holds the name) sets no banner: it2ssh then sends "none", as off macOS. The pipe
    /// name carries the user SID, so the message leaves it out.
    pub(super) fn ssh_secrets_start(&mut self) {
        (self.ssh_secret_server, self.ssh_bind_key_server) = secret_pipes(&self.ssh_secrets);
    }

    pub(super) fn ssh_request(&mut self, pane: PaneId, r: Request) {
        let Some(p) = self.panes.get_mut(&pane) else { return };
        match r {
            // `PS:20253-20275` (`Pane::end_ssh`, which writes END_WRITE); the banner after
            // the write, as `PS:20269` then `TD:4043-4046`.
            Request::SshEnd(id) => {
                let banner = p.end_ssh(&id);
                debug_assert!(p.ssh_chain_in_step(), "the hops follow the conductors");
                if let Some(banner) = banner {
                    p.own_mut().append_banner(&banner);
                    self.redraw();
                }
                self.ssh_registry_drain(pane);
            }
            r => {
                let refused = ssh_secret_request(&mut self.ssh_secrets.lock().unwrap(), p, r);
                if let Some(text) = refused {
                    announce_it2ssh_off(&mut self.bars, pane, text);
                    self.redraw();
                }
            }
        }
    }

    /// Runs what each pane's SSH hook found, in order. Before `tmux_pump`: output released
    /// here can start tmux control mode. True when anything happened.
    pub(super) fn ssh_pump(&mut self) -> bool {
        let ids: Vec<PaneId> = self.panes.iter().filter(|(_, p)| p.has_ssh() || p.ssh_effects_pending()).map(|(id, _)| *id).collect();
        for id in &ids {
            self.ssh_pump_pane(*id);
        }
        // The remote jobs are read once however many panes and process blocks this pass held
        // (F22).
        self.ssh_jobs_changed(&ids);
        // The shells' directories reach their conductors (`PS:19373-19376`).
        for p in self.panes.values_mut() {
            p.track_ssh_cwd();
        }
        self.flush_framer_panes();
        !ids.is_empty()
    }

    /// `jobs_changed` once when any of `panes` has a remote process list that changed.
    pub(super) fn ssh_jobs_changed(&mut self, panes: &[PaneId]) {
        let dirty = panes.iter().fold(false, |d, id| self.panes.get_mut(id).is_some_and(|p| p.take_jobs_dirty()) | d);
        if dirty {
            self.jobs_changed();
        }
    }

    /// Runs what one pane's SSH hook found, in order. A tmux integration pane is pumped inside
    /// `tmux_pump`, after `ssh_pump`, so its Output arm calls this at once: nothing else wakes
    /// the loop for a conductor waiting on Termurion's next command.
    pub(super) fn ssh_pump_pane(&mut self, pane: PaneId) {
        let outs = self.panes.get_mut(&pane).map(|p| p.take_ssh()).unwrap_or_default();
        let mut batch = crate::ssh_hook::Batch::default();
        for out in outs {
            if batch.drops(&out) {
                continue;
            }
            // Screen bytes, raw bytes, and flow execution markers change no menu; a conductor token can.
            self.menus_dirty |= !matches!(out, Out::Screen(_) | Out::Raw(_) | Out::FlowExecuted { .. });
            match out {
                Out::Screen(bytes) => {
                    if let Some(p) = self.panes.get_mut(&pane) {
                        p.feed_after_ssh(&bytes);
                    }
                    self.api_output(&[pane]);
                }
                // Only for the coprocess tee, which `Pane::hook_output` did at once.
                Out::Raw(_) => {}
                Out::FlowExecuted { depth, bytes } => {
                    if let Some(p) = self.panes.get_mut(&pane) {
                        p.ssh.flow_ledger.record_executed(depth, bytes);
                        if let Some(c) = p.conductor.as_mut() {
                            c.drain_flow_ledger();
                        }
                    }
                }
                Out::Side { text, pid, channel, depth } => {
                    if let Some(c) = self.panes.get_mut(&pane).and_then(|p| p.conductor.as_mut()) {
                        c.handle_side(&text, pid, channel, depth);
                    }
                }
                Out::Pane { pid, data, depth } => {
                    self.deliver_framer_pane_output(pane, pid, &data, depth);
                }
                Out::Ssh(Token::Init(init), depth) => {
                    let made = self.ssh_hooked(pane, init, depth);
                    batch.hooked(depth, made);
                }
                Out::Ssh(Token::InitFailed { unique_id, dcs_id, .. }, depth) => {
                    let prefix = uuid::Uuid::new_v4().hyphenated().to_string().to_uppercase();
                    if let Some(p) = self.panes.get_mut(&pane) {
                        p.fail_init_hook(&unique_id, &dcs_id, depth, &prefix);
                    }
                    self.ssh_registry_drain(pane);
                    self.redraw();
                }
                // By the depth of the parser that lost its output (a conductor that is gone
                // leaves it dropped), not always the innermost conductor.
                Out::Ssh(Token::Error(reason), depth) => {
                    if self.panes.get_mut(&pane).is_some_and(|p| p.ssh_error(depth, &reason)) {
                        self.redraw();
                    }
                }
                // A framer found mid-stream (`TD:4067-4071`) and its lines (`PS:20344-20370`).
                Out::Ssh(Token::BeginFramerRecovery(parent_depth), _) => {
                    if let Some(p) = self.panes.get_mut(&pane) {
                        p.begin_framer_recovery(parent_depth);
                    }
                    self.redraw();
                }
                Out::Ssh(Token::RecoveryLine(line), _) => {
                    let flow_available = self.globals.bool("SshFlowControl");
                    let done = self.panes.get_mut(&pane).is_some_and(|p| p.framer_recovery_line_with_flow(&line, flow_available));
                    self.redraw();
                    if done {
                        // What the batch still holds was read before the hook followed the new
                        // tree: iTerm2 drops it (`T:2761-2767`).
                        self.ssh_apply(pane);
                        break;
                    }
                }
                // Beyond iTerm2 (`PS:20172-20177` has no depth): see `unhook_conductor_with_id_at`.
                Out::Ssh(Token::Unhook(id), depth) => {
                    if let Some(p) = self.panes.get_mut(&pane) {
                        p.unhook_conductor_with_id_at(&id, depth);
                    }
                }
                Out::Ssh(token, depth) => {
                    // A token with no conductor (its setup was refused) is dropped.
                    let Some(p) = self.panes.get_mut(&pane) else { continue };
                    let Some(c) = p.conductor.as_mut() else { continue };
                    match token {
                        Token::Begin(cmd) => c.handle_begin(&cmd, depth),
                        Token::Line(line) => c.handle_line(&line, depth),
                        Token::End { id: cmd, status, kind } => c.handle_end(&cmd, &kind, status, depth),
                        // Routed above by its depth.
                        Token::Unhook(_) => {}
                        // Routed above by its depth.
                        Token::Error(_) => {}
                        Token::Terminate { pid, rc } => c.handle_terminate(pid, rc, depth),
                        Token::It2(text) => c.handle_it2(&text, depth),
                        // The hook turns output into `Out::Side` and `Out::Raw`, and routes the
                        // recovery tokens above.
                        Token::Init(_) | Token::InitFailed { .. } | Token::Output { .. } | Token::BeginFramerRecovery(_) | Token::RecoveryLine(_) => {}
                    }
                }
            }
            self.ssh_apply(pane);
        }
        // Keys handed to a conductor outside its tokens (a coprocess, a write routed to it).
        // The remote job is read by the caller (`ssh_jobs_changed`).
        self.ssh_apply(pane);
    }

    /// A conductor hooked (`TD:3852-3870`, then `PS:20118-20170` without jumps): the banner,
    /// the saved state, the reset, then a new conductor chained onto the pane's current one.
    /// Only when it takes its hook's depth there (`Pane::ssh_init_fits`); false when refused.
    fn ssh_hooked(&mut self, pane: PaneId, init: Init, depth: i32) -> bool {
        // SendConductor claimed the origin token; only the hook with its nonce gets the answer.
        let Some(claim) = self.panes.get_mut(&pane).and_then(|p| p.ssh_admit_hook(&init, depth)) else { return false };
        let cfg = match self.profile_of(pane) {
            Some(p) => crate::ssh_config::from_profile(p),
            None => Default::default(),
        };
        let flow_control_available = self.globals.bool("SshFlowControl");
        let notify = self.notify.clone();
        let Some(p) = self.panes.get_mut(&pane) else { return false };
        let inject = p.ssh.take_inject(&init.unique_id);
        if !p.ssh.recovery_refusals.lock().unwrap_or_else(|e| e.into_inner()).should_accept_hook(depth - 1, Some(&init.unique_id)) {
            p.let_go_ssh_hook(depth);
            return false;
        }
        p.ssh.flow_ledger.set_waker(Some(std::sync::Arc::new(move || notify())));
        let flow_ledger = p.ssh.flow_ledger.clone();
        p.own_mut().append_banner(&hook_banner(&init.sshargs));
        let saved = p.own().ssh_saved();
        // resetForSSH: before the conductor starts, so its replies are not held behind setup.
        p.own_mut().soft_reset();
        p.note_hook(claim);
        // The directory and the start (`PS:20129-20169`): the SSH profile's folder, a pending
        // jump's directory, and the jumps left to make.
        let pwd = if p.ssh.profile_ssh { p.ssh.initial_directory.clone() } else { None };
        let previous_jumps = p.conductor.as_ref().map(|c| c.subsequent_jumps.clone());
        let plan = crate::ssh_jumps::hook_plan(&mut p.pending_jumps, pwd, previous_jumps.is_some(), previous_jumps.as_deref().unwrap_or_default());
        let directory = plan.directory;
        p.ssh_hook_took_over();
        p.note_ssh_cwd();
        let env = p.own().exfiltrated(None);
        let finder = crate::ssh_args::SshConfigs::load_files(ssh_config_files(), crate::ssh_args::LocalSystem::current());
        let mut setup = setup_for_hook(&init, claim, &env, &cfg.environment_variables_to_copy, directory, inject, &finder);
        setup.flow_control_available = flow_control_available;
        setup.flow_ledger = Some(flow_ledger);
        let prefix = uuid::Uuid::new_v4().hyphenated().to_string().to_uppercase();
        let mut c = Conductor::new(setup, p.conductor.take(), &prefix);
        c.saved = Some(saved);
        c.uname_command = self.globals.string("UnameCommand");
        c.add_profile_files(&cfg.files_to_copy, &crate::platform::paths::home_dir().unwrap_or_default());
        match plan.start {
            crate::ssh_jumps::Start::Jump(jumps) => c.start_jumping(jumps),
            crate::ssh_jumps::Start::ParentJumps(jumps) => {
                c.start_jumping(jumps);
                if let Some(parent) = c.parent.as_mut() {
                    parent.child_did_begin_jumping();
                }
            }
            crate::ssh_jumps::Start::Plain => c.start(),
        }
        let hop = Hop { unique_id: c.setup.client_unique_id.clone(), location: c.identity().compact(&crate::ssh_args::local_user()) };
        p.conductor = Some(Box::new(c));
        p.ssh.chain.push(hop);
        debug_assert!(p.ssh_chain_in_step(), "the hops follow the conductors");
        debug_assert_eq!(p.conductor.as_ref().map(|c| c.depth()), Some(depth), "a conductor at its hook's depth");
        self.redraw();
        true
    }

    /// Applies what the pane's conductors asked for (`Pane::apply_ssh_effects`, which runs
    /// a failed conductor's abort, `PS:25587-25601`).
    pub(super) fn ssh_apply(&mut self, pane: PaneId) {
        if self.panes.get_mut(&pane).is_some_and(|p| p.apply_ssh_effects()) {
            self.redraw();
        }
        self.ssh_registry_drain(pane);
        self.ssh_answers_drain(pane);
        self.initial_text_after_login(pane);
        self.ssh_files_drain(pane);
        self.ssh_it2_drain(pane);
        self.ssh_remote_git_drain(pane);
        self.ssh_claude_drain(pane);
        self.ssh_framer_panes_drain(pane);
        self.ssh_search_drain(pane);
        self.ssh_files_settle();
    }

    fn ssh_framer_panes_drain(&mut self, pane: PaneId) {
        let events = self.panes.get_mut(&pane).map(|p| std::mem::take(&mut p.ssh.framer_pane_events)).unwrap_or_default();
        for ev in events {
            match ev {
                crate::ssh_session::FramerPaneEvent::Started { token, guid, pid } => {
                    let target = self
                        .panes
                        .iter()
                        .find(|(_, p)| p.framer_pane_io().is_some_and(|io| io.host_pane == pane && io.conductor_guid == guid && io.launch_token == token))
                        .map(|(&id, _)| id);
                    if let Some(id) = target {
                        match pid {
                            Ok(rpid) => {
                                if let Some(fp) = self.panes.get(&id).and_then(|p| p.framer_pane_io()) {
                                    fp.remote_pid.set(Some(rpid));
                                }
                            }
                            Err(msg) => {
                                if let Some(p) = self.panes.get_mut(&id) {
                                    p.own_mut().append_banner(&format!("Failed to start remote peer: {msg}"));
                                    if let Some(fp) = p.framer_pane_io() {
                                        fp.end(1);
                                    }
                                }
                                self.redraw();
                            }
                        }
                    } else if let Ok(rpid) = pid
                        && let Some(c) = self.panes.get_mut(&pane).and_then(|p| p.conductor.as_deref_mut()).and_then(|c| c.find_by_guid_mut(&guid))
                    {
                        c.kill_framer_pane(rpid);
                    }
                }
                crate::ssh_session::FramerPaneEvent::Exited { guid, pid, rc } => {
                    for p in self.panes.values() {
                        if let Some(fp) = p.framer_pane_io()
                            && fp.host_pane == pane
                            && fp.conductor_guid == guid
                            && fp.remote_pid.get() == Some(pid)
                        {
                            fp.end(u32::try_from(rc).unwrap_or(1));
                        }
                    }
                }
                crate::ssh_session::FramerPaneEvent::PanesList { .. } => {}
            }
        }
        self.flush_framer_panes();
    }

    /// Delivers `PANE_CHANNEL` (channel 3) bytes to the peer pane and notifies the conductor's
    /// flow controller (`flow_pane_did_consume`) so output pacing credits are replenished.
    fn deliver_framer_pane_output(&mut self, host_pane: PaneId, pid: i32, data: &[u8], depth: i32) {
        let guid = {
            let Some(p) = self.panes.get(&host_pane) else { return };
            let mut cur = p.conductor.as_deref();
            let mut found = None;
            while let Some(c) = cur {
                if c.depth() == depth {
                    found = Some(c.guid.clone());
                    break;
                }
                cur = c.parent.as_deref();
            }
            found
        };
        let Some(guid) = guid else { return };
        let peer_id = self
            .panes
            .iter()
            .find(|(_, p)| p.framer_pane_io().is_some_and(|fp| fp.host_pane == host_pane && fp.conductor_guid == guid && fp.remote_pid.get() == Some(pid)))
            .map(|(&id, _)| id);
        if let Some(id) = peer_id
            && let Some(fp) = self.panes.get(&id).and_then(|p| p.framer_pane_io())
        {
            fp.push_output(data);
        }
        if let Some(c) = self.panes.get_mut(&host_pane).and_then(|p| p.conductor.as_deref_mut()).and_then(|c| c.find_by_guid_mut(&guid)) {
            c.flow_pane_did_consume(pid, data.len());
        }
    }

    /// Forwards pending input, resize, and kill requests from `Io::FramerPane` peers to their host conductors.
    fn flush_framer_panes(&mut self) {
        let work: Vec<(PaneId, String, i32, Vec<u8>, Option<(u16, u16)>, bool)> = self
            .panes
            .values()
            .filter_map(|p| {
                let fp = p.framer_pane_io()?;
                let rpid = fp.remote_pid.get()?;
                let input = fp.take_input();
                let resize = fp.take_resize();
                let kill = fp.take_kill();
                if input.is_empty() && resize.is_none() && !kill {
                    return None;
                }
                Some((fp.host_pane, fp.conductor_guid.clone(), rpid, input, resize, kill))
            })
            .collect();
        for (host_pane, guid, rpid, input, resize, kill) in work {
            let Some(c) = self.panes.get_mut(&host_pane).and_then(|p| p.conductor.as_deref_mut()).and_then(|c| c.find_by_guid_mut(&guid)) else {
                continue;
            };
            if let Some((rows, cols)) = resize {
                c.resize_framer_pane(rpid, rows, cols);
            }
            if !input.is_empty() {
                c.send_to_framer_pane(rpid, input);
            }
            if kill {
                c.kill_framer_pane(rpid);
            }
        }
    }

    fn ssh_claude_drain(&mut self, pane: PaneId) {
        let events = self.panes.get_mut(&pane).map(|p| std::mem::take(&mut p.ssh.claude_events)).unwrap_or_default();
        for ev in events {
            self.deliver_remote_claude_event(pane, ev);
        }
    }

    fn ssh_remote_git_drain(&mut self, pane: PaneId) {
        let events = self.panes.get_mut(&pane).map(|p| std::mem::take(&mut p.ssh.remote_git_events)).unwrap_or_default();
        for ev in events {
            self.deliver_remote_git(&ev.guid, &ev.key, &ev.path, ev.fetched);
        }
    }

    /// An SSH profile's Initial Text, once its conductor has logged in (`PS:25565`); the pane
    /// says when it is due (once per session), the profile's own text is typed.
    fn initial_text_after_login(&mut self, pane: PaneId) {
        if !self.panes.get_mut(&pane).is_some_and(|p| p.take_initial_text_due()) {
            return;
        }
        // The profile the session started with, a URL's blanked copy included.
        let Some(guid) = self.panes.get(&pane).map(|p| p.profile.clone()) else { return };
        let p = self.profile(Some(&guid));
        self.send_initial_text(pane, &p);
    }

    /// Delivers what the pane's conductors answered to script calls (`get_time_offset`).
    pub(super) fn ssh_answers_drain(&mut self, pane: PaneId) {
        let answers = self.panes.get_mut(&pane).map(|p| p.take_ssh_answers()).unwrap_or_default();
        self.ssh_answers_deliver(answers);
    }

    fn ssh_answers_deliver(&mut self, answers: Vec<(u64, Result<crate::ssh_clock::Offset, String>)>) {
        for (token, result) in answers {
            let answer = result.map(|o| serde_json::json!({ "offset": o.offset, "tz": o.tz })).map_err(crate::expr::Failure::plain);
            self.api_rpc_done.push_back((token, answer));
        }
    }

    /// Applies the pane's changes to the connected hosts (`Registered` and `Deregistered` from
    /// its conductors, and every conductor that left the pane), then tells the hook once.
    pub(super) fn ssh_registry_drain(&mut self, pane: PaneId) {
        let changes = self.panes.get_mut(&pane).map(|p| p.take_ssh_registry()).unwrap_or_default();
        for ch in &changes {
            if let crate::ssh_registry::Change::Remove(guid) = ch {
                self.claude_remote.forget_guid(guid);
            }
        }
        if self.ssh_registry.apply(changes) {
            self.ssh_hosts_changed();
        }
        // A conductor that left the pane told its file requests; they are routed now.
        self.ssh_files_drain(pane);
        self.ssh_it2_drain(pane);
        self.ssh_files_settle();
    }

    /// A pane that is dropped for good takes each of its conductors out of the connected hosts
    /// (removing an unknown guid is harmless). A pane kept for Undo Close keeps its entries
    /// until its Undo Close expires.
    pub(super) fn ssh_pane_dropped(&mut self, pane: &Pane) {
        let guids = pane.ssh_guids();
        for guid in &guids {
            self.it2_dismiss_prompt(guid);
            self.claude_remote.forget_guid(guid);
        }
        if let Some(fp) = pane.framer_pane_io() {
            fp.end(0);
            if let Some(rpid) = fp.remote_pid.get()
                && let Some(c) = self.panes.get_mut(&fp.host_pane).and_then(|p| p.conductor.as_deref_mut()).and_then(|c| c.find_by_guid_mut(&fp.conductor_guid))
            {
                c.kill_framer_pane(rpid);
            }
        }
        for p in self.panes.values() {
            if let Some(fp) = p.framer_pane_io()
                && fp.host_pane == pane.id
            {
                fp.end(1);
            }
        }
        let changes = guids.into_iter().map(crate::ssh_registry::Change::Remove).collect::<Vec<_>>();
        if self.ssh_registry.apply(changes) {
            self.ssh_hosts_changed();
        }
        // A script call whose pane goes is answered with an error, not left waiting.
        let owed = pane.owed_answers().into_iter().map(|t| (t, Err("Failed to fetch time: the session ended".to_string()))).collect();
        self.ssh_answers_deliver(owed);
        // Its file requests fail (a pane kept for Undo Close does not reach here).
        self.ssh_files_pane_gone(pane.id);
    }

    /// The connected hosts changed (R14de-7: the one place; nothing polls): Shell > ssh > Download
    /// Files follows the registry, and an open panel's hosts follow it too.
    pub(super) fn ssh_hosts_changed(&mut self) {
        self.refresh_download_files_menu();
        self.ssh_panel_hosts_changed();
    }

    /// The conductors' command timers: every pane's current conductor is ticked and its
    /// effects applied. Returns the earliest deadline left.
    pub(super) fn tick_ssh(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let mut redraw = false;
        let mut next: Option<Instant> = None;
        let mut changes = Vec::new();
        let mut published = Vec::new();
        let mut answers = Vec::new();
        let mut files = Vec::new();
        let mut it2 = Vec::new();
        for (id, p) in self.panes.iter_mut().filter(|(_, p)| p.conductor.is_some()) {
            redraw |= p.tick_ssh(now);
            // The remote CPU values, once a second (F8: folded into this tick).
            if p.tick_procs(now) {
                published.push(*id);
            }
            changes.append(&mut p.take_ssh_registry());
            answers.append(&mut p.take_ssh_answers());
            files.extend(p.take_ssh_files().into_iter().map(|f| (*id, f)));
            it2.extend(p.take_ssh_it2_events().into_iter().map(|ev| (*id, ev)));
            next = [next, p.ssh_deadline(), p.procs_due()].into_iter().flatten().min();
        }
        if self.ssh_registry.apply(changes) {
            self.ssh_hosts_changed();
        }
        // The Clocks' server time: each session with a Clock in its bar asks when due (F8: this
        // is the one ssh tick, no timer of its own).
        let clocked: Vec<PaneId> = self.panes.iter().filter(|(_, p)| p.conductor.is_some() || p.ssh_clock.is_remote()).map(|(id, _)| *id).collect();
        for id in clocked {
            if !self.bar_has_clock(id) {
                continue;
            }
            let Some(p) = self.panes.get_mut(&id) else { continue };
            let host = p.own().shell().host.clone();
            p.ssh_clock_tick(now, host.as_deref());
            next = [next, p.clock_due()].into_iter().flatten().min();
            answers.extend(p.take_ssh_answers());
        }
        self.ssh_answers_deliver(answers);
        // A conductor failed by its timer tells its file requests.
        for (pane, (id, content, status)) in files {
            self.ssh_file_done(pane, id, content, status);
        }
        self.ssh_files_settle();
        for (pane, ev) in it2 {
            self.ssh_it2_handle_event(pane, ev);
        }
        // A new remote CPU value redraws only a window whose bar shows it.
        redraw |= published.into_iter().any(|id| self.shows_status_bar(id));
        // A process list that changed or a conductor that left (the pane's job is read again).
        let dirty = self.panes.values_mut().fold(false, |d, p| p.take_jobs_dirty() | d);
        if dirty {
            self.jobs_changed();
        }
        self.flush_framer_panes();
        if redraw {
            self.redraw();
        }
        // Shell > ssh > Disconnect follows the focused session (F8: folded into this tick).
        self.refresh_ssh_menu();
        // Download Files in whichever window is live (P21: every window's bar converges).
        self.refresh_download_files_menu();
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARGS: &str = "LXAgMjIgaC5leGFtcGxlIA=="; // "-p 22 h.example "
    const EVIL: &str = "LXAgMjIgZXZpbC5leGFtcGxlIA=="; // "-p 22 evil.example "

    /// A pane with its own screen, and the requests of `output` run as the app runs them.
    fn show(secrets: &mut Secrets, p: &mut Pane, output: &str) {
        p.own_mut().feed(output.as_bytes());
        let requests = p.own_mut().take_requests();
        for r in requests {
            ssh_secret_request(secrets, p, r);
        }
    }

    fn bind(key: &str, token: &str, args: &str) -> String {
        format!("\x1b]1337;it2sshBind={key} {token} 1 NDY= {args}\x07")
    }

    fn handshake(token: &str, args: &str) -> String {
        format!("\x1b]1337;it2ssh={token} 1 NDY= {args}\x07\x1b]1337;SendConductor=v=3\x07")
    }

    /// The conductor the hook of the last SendConductor makes, as `ssh_hooked` sets it up.
    fn connect(p: &mut Pane, sshargs: &str) -> Conductor {
        let nonce = p.own_mut().ssh_hooks.last_nonce();
        let claim = p.own_mut().ssh_hooks.take_claim(&nonce);
        let init = Init { token: nonce.as_str().into(), unique_id: "1".into(), bool_args: "46".into(), sshargs: sshargs.into(), dcs_id: "D".into() };
        let setup = setup_for_hook(&init, claim, &[], &[], None, false, &crate::ssh_args::NoConfig);
        let mut c = Conductor::new(setup, None, "P");
        c.start();
        c
    }

    fn minted(secrets: &mut Secrets) -> (String, String) {
        (secrets.mint([1; crate::ssh_secret::SECRET_BYTES]), secrets.mint_bind_key([2; crate::ssh_secret::SECRET_BYTES]))
    }

    fn local_after(output: impl Fn(&str, &str) -> String) -> (bool, bool) {
        let (mut secrets, mut p) = (Secrets::default(), Pane::tmux(5, 1, 3, 120, 10));
        let (token, key) = minted(&mut secrets);
        show(&mut secrets, &mut p, &output(&token, &key));
        assert!(!p.tmux_io().unwrap().take_input().is_empty(), "the conductor was typed");
        let c = connect(&mut p, "-p 22 h.example ");
        (c.setup.claim.arguments_are_bound(), c.reconnect_hops().is_some())
    }

    const OFF: &str = "SSH Integration is off because \u{201c}Disable potentially insecure escape sequences\u{201d} is on in Settings > Advanced, so it2ssh can\u{2019}t finish connecting and this session will stop responding to typing. End the connection to get your shell back, or turn that setting off and run it2ssh again.";
    const OFF_PROFILE: &str = "SSH Integration is off because \u{201c}Disable potentially insecure escape sequences\u{201d} is on in Settings > Advanced, so this SSH profile can\u{2019}t finish connecting and this session will stop responding to typing. End the connection, or turn that setting off and open the profile again.";

    type Bars = std::collections::HashMap<PaneId, crate::infobar::Bars>;

    /// As the app: each request of `output`, a refused it2ssh's announcement queued on pane 5.
    fn announced(secrets: &mut Secrets, p: &mut Pane, bars: &mut Bars, output: &str) -> Vec<&'static str> {
        p.own_mut().feed(output.as_bytes());
        let mut texts = Vec::new();
        let requests = p.own_mut().take_requests();
        for r in requests {
            if let Some(text) = ssh_secret_request(secrets, p, r) {
                announce_it2ssh_off(bars, 5, text);
                texts.push(text);
            }
        }
        texts
    }

    fn untrusted() -> (Secrets, Pane, Bars) {
        let p = Pane::tmux(5, 1, 3, 120, 10);
        p.own_mut().trusted = false;
        (Secrets::default(), p, Bars::new())
    }

    #[test]
    fn untrusted_genuine_bind_is_used_up_and_announced() {
        let (mut secrets, mut p, mut bars) = untrusted();
        let (token, key) = minted(&mut secrets);
        // Keys a connection already holds stay held: announcing neither types nor drops them.
        p.ssh_will_begin();
        p.write_session(b"held");
        assert_eq!(announced(&mut secrets, &mut p, &mut bars, &bind(&key, &token, ARGS)), vec![OFF]);
        assert_eq!(p.ssh.connecting.as_deref(), Some(&b"held"[..]));
        assert!(p.tmux_io().unwrap().take_input().is_empty(), "nothing is typed");
        assert!(!secrets.forgo(&token, &key), "used up");
        assert_eq!(secrets.claim(&token, ARGS), Claim::Invalid);
        let bar = bars[&5].front().expect("the announcement");
        assert_eq!((bar.id.as_str(), bar.text.as_str(), bar.important), (IT2SSH_OFF_ID, OFF, true));
        assert_eq!(bar.buttons, ["End Connection"]);
        // Printed again, as by `cat`: the key is gone.
        assert!(announced(&mut secrets, &mut p, &mut bars, &bind(&key, &token, ARGS)).is_empty());
        // Another it2ssh while the announcement shows adds none.
        let (token, key) = (secrets.mint([7; crate::ssh_secret::SECRET_BYTES]), secrets.mint_bind_key([8; crate::ssh_secret::SECRET_BYTES]));
        announced(&mut secrets, &mut p, &mut bars, &bind(&key, &token, ARGS));
        let q = bars.get_mut(&5).unwrap();
        assert!(q.pop().is_some() && q.is_empty(), "shown once");
    }

    #[test]
    fn untrusted_forged_bind_announces_nothing() {
        let (mut secrets, mut p, mut bars) = untrusted();
        let (token, key) = minted(&mut secrets);
        let guessed = "0".repeat(32);
        for forged in [bind(&guessed, &token, ARGS), bind(&token, &token, ARGS), bind(&key, &guessed, ARGS), "\x1b]1337;it2sshBind=malformed\x07".to_string()] {
            assert!(announced(&mut secrets, &mut p, &mut bars, &forged.repeat(50)).is_empty());
        }
        assert!(bars.is_empty());
        assert!(p.tmux_io().unwrap().take_input().is_empty(), "the remote learns nothing");
        // Control: neither was used up, and the genuine one is heard.
        assert_eq!(announced(&mut secrets, &mut p, &mut bars, &bind(&key, &token, ARGS)), vec![OFF]);
        // Control: trusted, it binds and says nothing.
        let (mut secrets, mut p) = (Secrets::default(), Pane::tmux(5, 1, 3, 120, 10));
        let (token, key) = minted(&mut secrets);
        assert!(announced(&mut secrets, &mut p, &mut Bars::new(), &bind(&key, &token, ARGS)).is_empty());
        assert_eq!(secrets.claim(&token, &format!("1 NDY= {ARGS}")), Claim::ClaimedWithBoundArguments);
    }

    #[test]
    fn ssh_profile_session_gets_the_profile_text() {
        let (mut secrets, mut p, mut bars) = untrusted();
        p.start_as_profile(true);
        let (token, key) = minted(&mut secrets);
        assert_eq!(announced(&mut secrets, &mut p, &mut bars, &bind(&key, &token, ARGS)), vec![OFF_PROFILE]);
        assert!(!OFF_PROFILE.contains("run it2ssh again"));
        // Once a connection has been made, a later it2ssh was typed by the user (80a472864).
        let (mut secrets, mut p, mut bars) = untrusted();
        p.start_as_profile(true);
        p.conductor = Some(Box::new(Conductor::new(crate::conductor::Setup::default(), None, "P")));
        let (token, key) = minted(&mut secrets);
        assert_eq!(announced(&mut secrets, &mut p, &mut bars, &bind(&key, &token, ARGS)), vec![OFF]);
    }

    /// A shell that runs a stand-in it2ssh with its ssh, then writes `alive`: all processes of
    /// this test's own. On Unix `script` is the it2ssh; on Windows `late` starts its ssh a second
    /// after it.
    fn it2ssh_under_a_shell(dir: &std::path::Path, script: &str, late: bool) -> std::process::Child {
        let alive = dir.join("alive");
        let mut c = if crate::platform::IS_WINDOWS {
            let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
            let (it2ssh, ssh) = (dir.join("it2ssh.exe"), dir.join("ssh.exe"));
            std::fs::copy(system.join("cmd.exe"), &it2ssh).unwrap();
            std::fs::copy(system.join("PING.EXE"), &ssh).unwrap();
            let batch = dir.join("late.cmd");
            std::fs::write(&batch, format!("@{}\"{}\" -n 60 127.0.0.1\r\n", if late { "ping -n 2 127.0.0.1 >NUL & " } else { "" }, ssh.display())).unwrap();
            let mut c = std::process::Command::new("cmd.exe");
            c.args(["/d", "/c"]).arg(&it2ssh).args(["/d", "/c"]).arg(&batch).args(["&", "echo", "alive>"]).arg(&alive);
            c
        } else {
            let it2ssh = dir.join("it2ssh");
            std::fs::write(&it2ssh, script).unwrap();
            let mut c = std::process::Command::new("sh");
            c.args(["-c", "bash \"$0\"; echo alive > \"$1\""]).arg(&it2ssh).arg(&alive);
            c
        };
        // A console of its own, as a pane's shell has: End Connection asks the console too.
        crate::platform::proc::hide_console(&mut c);
        c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().expect("the shell starts")
    }

    /// Every process under `root`: its id, start time, and whether it is named ssh.
    fn under(root: u32) -> Vec<(u32, u64, bool)> {
        let procs = crate::jobwatch::snapshot_trees(&[root], &[root], &mut Default::default()).map(|(_, mut t)| t.remove(&root).unwrap_or_default()).unwrap_or_default();
        let ssh = |p: &crate::proctree::Proc| crate::proctree::argv0_title(p.cmdline.as_deref().unwrap_or(&p.name)) == "ssh";
        procs.iter().filter(|p| p.pid != root).map(|p| (p.pid, p.created, ssh(p))).collect()
    }

    /// The shell went on after its it2ssh, and none of `made` runs.
    fn only_the_shell_went_on(shell: &mut std::process::Child, dir: &std::path::Path, made: &[(u32, u64, bool)]) {
        let end = Instant::now() + std::time::Duration::from_secs(20);
        let status = loop {
            if let Some(s) = shell.try_wait().unwrap() {
                break Some(s);
            }
            if Instant::now() >= end {
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let _ = shell.kill();
        let _ = shell.wait();
        let left = || made.iter().filter(|(pid, c, _)| crate::platform::proc::process_alive(*pid, *c)).collect::<Vec<_>>();
        while !left().is_empty() && Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let left: Vec<_> = left().into_iter().copied().collect();
        for (pid, created, _) in &left {
            let _ = crate::platform::proc::terminate(*pid, *created);
        }
        assert!(status.is_some_and(|s| s.success()) && dir.join("alive").exists(), "the shell went on: {status:?}");
        assert!(left.is_empty(), "still running: {left:?}");
    }

    /// End Connection ends it2ssh and its ssh, and the shell goes on.
    #[test]
    fn end_connection_ends_a_real_it2ssh_and_leaves_its_shell() {
        let td = crate::test_tmp::TempDir::new("end-connection");
        let mut shell = it2ssh_under_a_shell(td.path(), "bash -c 'exec -a ssh sleep 60' &\nwait\n", false);
        let root = shell.id();
        let end = Instant::now() + std::time::Duration::from_secs(20);
        let mut made = under(root);
        while !made.iter().any(|p| p.2) && Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(50));
            made = under(root);
        }
        let ended = end_it2ssh_connection(root);
        assert!(made.iter().any(|p| p.2), "ssh ran");
        only_the_shell_went_on(&mut shell, td.path(), &made);
        assert_eq!(ended.len(), 2);
        assert!(!ended.contains(&root));
    }

    /// An ssh that starts only as End Connection works is ended too: one that comes a moment
    /// later, and one that it2ssh had forked but that becomes ssh only once it2ssh is gone.
    #[test]
    fn end_connection_ends_an_ssh_that_was_just_starting() {
        let soon = "bash -c 'sleep 1; exec -a ssh sleep 60' &\nwait\n";
        let after = "bash -c 'while kill -0 $1 2>/dev/null; do :; done; exec -a ssh sleep 60' x $$ &\nwait\n";
        for script in if crate::platform::IS_WINDOWS { vec![soon] } else { vec![soon, after] } {
            let td = crate::test_tmp::TempDir::new("end-late");
            let mut shell = it2ssh_under_a_shell(td.path(), script, true);
            let root = shell.id();
            let end = Instant::now() + std::time::Duration::from_secs(20);
            let mut made = under(root);
            while made.len() < 2 && Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(10));
                made = under(root);
            }
            assert!(made.len() >= 2 && !made.iter().any(|p| p.2), "ssh is not there yet: {made:?}");
            let ended = end_connection_looking_every(root, std::time::Duration::from_secs(2));
            // The ssh keeps the id of the process it2ssh forked.
            only_the_shell_went_on(&mut shell, td.path(), &made);
            assert_eq!(ended.len(), 2, "{script}");
            assert!(!ended.contains(&root));
        }
    }

    #[test]
    fn end_connection_terminates_only_the_process_it_saw() {
        let mut cmd = std::process::Command::new(if crate::platform::IS_WINDOWS { "ping" } else { "sleep" });
        cmd.args(if crate::platform::IS_WINDOWS { &["-n", "60", "127.0.0.1"][..] } else { &["60"][..] });
        let mut child = cmd.stdout(std::process::Stdio::null()).spawn().expect("the helper starts");
        let made = crate::platform::proc_table::open(child.id()).expect("open").created();
        let reused = crate::platform::proc::terminate(child.id(), made + 1);
        let running = child.try_wait().unwrap().is_none();
        let ours = crate::platform::proc::terminate(child.id(), made);
        let end = Instant::now() + std::time::Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() && Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let gone = child.try_wait().unwrap().is_some();
        let _ = child.kill();
        let _ = child.wait();
        assert!(reused.is_err() && running, "another process's start time: {reused:?}");
        assert!(ours.is_ok() && gone, "control: {ours:?}");
        for pid in [0, 1, u32::MAX] {
            assert!(crate::platform::proc::terminate(pid, made).is_err(), "{pid}");
        }
    }

    /// A pane on a real pty that runs `cmd`, trusted.
    fn running(cmd: &str, dir: Option<&std::path::Path>) -> Pane {
        let api = crate::platform::pty::test_api();
        let p = Pane::start(1, &api, cmd, dir, &[], 80, 24, Arc::new(|| {})).expect("a pty");
        p.own_mut().trusted = true;
        p
    }

    /// Reads the terminal and shows what is typed.
    fn local_shell() -> Pane {
        running(crate::platform::by_os("cmd.exe /d /q", "/bin/sh -c cat"), None)
    }

    /// Whether the last SendConductor of `p` typed the conductor.
    fn typed_conductor(p: &Pane) -> bool {
        !p.own().ssh_hooks.last_nonce().is_empty()
    }

    fn shows(p: &mut Pane, what: &str) -> bool {
        let end = Instant::now() + std::time::Duration::from_secs(20);
        while Instant::now() < end {
            p.pump();
            if p.screen().all_text().contains(what) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    const BARE: &str = "\x1b]1337;it2ssh=a b c d\x07";

    /// A file with `it2ssh=` and `SendConductor=`, printed where only the local shell reads.
    #[test]
    fn printed_it2ssh_pair_types_nothing_into_a_local_shell() {
        let (mut secrets, mut p) = (Secrets::default(), local_shell());
        show(&mut secrets, &mut p, &handshake("a", ARGS));
        assert!(!typed_conductor(&p));
        assert_eq!(p.ssh.connecting, None);
        p.write_session(b"zq");
        assert!(shows(&mut p, "zq"), "the next key reaches the pty");
        assert!(!p.screen().all_text().contains("CONDUCTOR"));
        // Control: the token of an it2ssh that ran here.
        let (token, key) = minted(&mut secrets);
        show(&mut secrets, &mut p, &(bind(&key, &token, ARGS) + &handshake(&token, ARGS)));
        assert!(typed_conductor(&p) && p.ssh.connecting.is_some(), "control");
    }

    #[test]
    fn printed_bare_it2ssh_holds_no_keys_in_a_local_shell() {
        let (mut secrets, mut p) = (Secrets::default(), local_shell());
        show(&mut secrets, &mut p, BARE);
        assert_eq!(p.ssh.connecting, None);
        p.write_session(b"zq");
        assert!(shows(&mut p, "zq"), "the next key reaches the pty");
        // Control: a real one holds them before its SendConductor, and its token stays good.
        let (token, _) = minted(&mut secrets);
        show(&mut secrets, &mut p, &format!("\x1b]1337;it2ssh={token} 1 NDY= {ARGS}\x07"));
        p.write_session(b"held");
        assert_eq!(p.ssh.connecting.as_deref(), Some(&b"held"[..]), "control");
        assert_eq!(secrets.claim(&token, ARGS), Claim::Claimed, "control");
    }

    #[test]
    fn many_printed_it2ssh_pairs_look_at_the_processes_seldom() {
        let (mut secrets, mut p) = (Secrets::default(), local_shell());
        let start = Instant::now();
        show(&mut secrets, &mut p, &handshake("a", ARGS).repeat(2000));
        let took = start.elapsed();
        assert!(!typed_conductor(&p) && p.ssh.connecting.is_none());
        let most = 1 + took.as_millis() as usize / 250;
        assert!((1..=most).contains(&p.ssh.reader_looks), "{} looks in {took:?}", p.ssh.reader_looks);
        p.write_session(b"zq");
        assert!(shows(&mut p, "zq"));
        let start = Instant::now();
        assert!((0..20).all(|_| crate::jobwatch::only_local_readers(p.shell_pid().unwrap())));
        println!("one look at the processes: {:?}", start.elapsed() / 20);
    }

    /// Controls: whoever else may read the terminal, a bash it2ssh with no token goes on.
    #[test]
    fn an_it2ssh_without_a_token_goes_on_where_another_host_may_read() {
        // Under a framer the lines go to the framed shell.
        let mut secrets = Secrets::default();
        let mut p = local_shell();
        let mut c = Conductor::new(crate::conductor::Setup::default(), None, "P");
        c.set_framed_pid(Some(100));
        p.conductor = Some(Box::new(c));
        assert_ne!(p.ssh_route(), crate::conductor::Route::Direct);
        show(&mut secrets, &mut p, &handshake("none", ARGS));
        assert!(typed_conductor(&p) && p.ssh.connecting.is_some(), "a nested hop");
        // A tmux pane has no process here.
        let mut p = Pane::tmux(5, 1, 3, 120, 10);
        show(&mut secrets, &mut p, &handshake("none", ARGS));
        assert!(!p.tmux_io().unwrap().take_input().is_empty() && p.ssh.connecting.is_some(), "tmux");
        // A plain ssh under the shell, on whose host it2ssh was typed.
        let td = crate::test_tmp::TempDir::new("ssh-child");
        let mut p = if crate::platform::IS_WINDOWS {
            let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
            std::fs::copy(system.join("PING.EXE"), td.path().join("ssh.exe")).unwrap();
            running("cmd.exe /d /c ssh.exe -n 60 127.0.0.1", Some(td.path()))
        } else {
            running("bash -c '(exec -a ssh sleep 60); echo'", None)
        };
        let root = p.shell_pid().expect("a shell");
        let end = Instant::now() + std::time::Duration::from_secs(20);
        while !crate::platform::proc::has_ssh_client(root) {
            assert!(Instant::now() < end, "no ssh");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        show(&mut secrets, &mut p, &handshake("none", ARGS));
        assert!(typed_conductor(&p) && p.ssh.connecting.is_some(), "under ssh");
    }

    /// Git Bash runs ssh as a new process and ends the fork that started it. That ssh is in front.
    #[test]
    fn an_ssh_that_git_bash_runs_is_in_front() {
        if !crate::platform::windows_only("Git Bash, which starts ssh as a new process") {
            return;
        }
        let git = r"C:\Program Files\Git\usr\bin";
        if !std::path::Path::new(git).join("ssh.exe").exists() {
            println!("SKIP no Git Bash");
            return;
        }
        let mut p = running(&format!(r#""{git}\bash.exe" --norc --noprofile -i"#), None);
        let root = p.shell_pid().expect("a shell");
        p.input(b"echo UP-$((20+3))\r");
        assert!(shows(&mut p, "UP-23"), "{}", p.screen().all_text());
        assert!(crate::jobwatch::only_local_readers(root), "control: at the prompt");
        // It waits for the greeting of a server that says nothing.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port().to_string();
        p.input(format!("/usr/bin/ssh -F none -p {port} 127.0.0.1\r").as_bytes());
        let end = Instant::now() + std::time::Duration::from_secs(20);
        let (ssh, parent) = loop {
            let rows = crate::platform::proc_table::rows().unwrap();
            let ours = |r: &&crate::platform::proc_table::Row| {
                r.name.eq_ignore_ascii_case("ssh.exe") && crate::platform::proc_table::open(r.pid).and_then(|h| h.cmdline()).is_some_and(|l| l.contains(&port))
            };
            if let Some(r) = rows.iter().find(ours) {
                break ((r.pid, crate::platform::proc_table::open(r.pid).unwrap().created()), rows.iter().any(|q| q.pid == r.ppid));
            }
            assert!(Instant::now() < end, "no ssh: {}", p.screen().all_text());
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        std::thread::sleep(std::time::Duration::from_millis(500));
        println!("ssh {} on the console of {root}; its parent is listed: {parent}; under the shell: {:?}", ssh.0, under(root));
        assert!(!crate::jobwatch::only_local_readers(root), "ssh reads the terminal");
        show(&mut Secrets::default(), &mut p, &handshake("none", ARGS));
        assert!(typed_conductor(&p) && p.ssh.connecting.is_some(), "a script it2ssh there goes on");
        crate::platform::proc::terminate(ssh.0, ssh.1).expect("ssh ends");
        while !crate::jobwatch::only_local_readers(root) {
            assert!(Instant::now() < end + std::time::Duration::from_secs(20), "still counted: {:?}", under(root));
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[test]
    fn end_connection_takes_a_console_process_only_with_its_start_time() {
        let tree = [crate::proctree::Proc { pid: 7, ppid: 1, name: "ssh".into(), created: 100, gui: false, cmdline: None, background: false }];
        assert!(was_seen(&[(7, 100)], 7, &tree));
        assert!(!was_seen(&[(7, 99)], 7, &tree), "the id was reused");
        assert!(!was_seen(&[(8, 100)], 7, &tree));
        assert!(!was_seen(&[(7, 100)], 7, &[]), "gone");
    }

    /// Types `line` into a cmd pane so that what it starts loses its parent, as Git Bash's does.
    fn orphan(p: &mut Pane, line: &str) {
        p.input(format!("start \"\" /b cmd /d /c start \"\" /b {line}\r").as_bytes());
    }

    /// The live processes on the console of `root` whose command line holds `word`: id and start time.
    fn on_console(root: u32, word: &str) -> Vec<(u32, u64)> {
        use crate::platform::proc_table::{console_host, open, rows};
        let host = console_host(root).expect("a console");
        let ours = |r: &crate::platform::proc_table::Row| {
            let h = open(r.pid).filter(|h| r.pid != root && console_host(r.pid) == Some(host) && h.cmdline().is_some_and(|l| l.contains(word)))?;
            Some((r.pid, h.created())).filter(|&(pid, c)| crate::platform::proc::process_alive(pid, c))
        };
        rows().unwrap().iter().filter_map(ours).collect()
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + std::time::Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// A folder with `ssh.exe` (ping), `it2ssh.exe` (cmd) and a cmd that goes by `ssh.exe` in
    /// `marked`, standing for the ssh of an it2ssh script.
    fn console_programs(dir: &std::path::Path) {
        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        std::fs::create_dir(dir.join("marked")).unwrap();
        std::fs::copy(system.join("PING.EXE"), dir.join("ssh.exe")).unwrap();
        std::fs::copy(system.join("cmd.exe"), dir.join("it2ssh.exe")).unwrap();
        std::fs::copy(system.join("cmd.exe"), dir.join("marked").join("ssh.exe")).unwrap();
    }

    fn end_all(root: u32, words: &[&str]) {
        for (pid, created) in words.iter().flat_map(|w| on_console(root, w)) {
            let _ = crate::platform::proc::terminate(pid, created);
        }
    }

    #[test]
    fn an_orphaned_ssh_on_the_console_is_a_live_client() {
        if !crate::platform::windows_only("the console host that finds an orphan") {
            return;
        }
        let td = crate::test_tmp::TempDir::new("orphan-client");
        console_programs(td.path());
        let other = running("cmd.exe /d /q", Some(td.path()));
        let mut p = running("cmd.exe /d /q", Some(td.path()));
        let (root, else_root) = (p.shell_pid().unwrap(), other.shell_pid().unwrap());
        orphan(&mut p, "ssh.exe -n 90 127.0.0.1 >NUL");
        // ssh itself, not the cmd that is about to start it.
        let ssh_runs = || on_console(root, "-n 90").iter().any(|&(pid, _)| crate::platform::proc_table::rows().unwrap().iter().any(|r| r.pid == pid && r.name.eq_ignore_ascii_case("ssh.exe")));
        until("ssh runs", ssh_runs);
        until("its parent is gone", || !under(root).iter().any(|u| u.2));
        let (here, there) = (p.has_live_ssh_client(), other.has_live_ssh_client());
        end_all(root, &["-n 90"]);
        assert!(here, "an ssh on the pane's console");
        assert!(!there, "not one on another pane's console ({else_root})");
    }

    #[test]
    fn end_connection_ends_an_orphaned_ssh_of_it2ssh_on_the_console() {
        if !crate::platform::windows_only("the console host that finds an orphan") {
            return;
        }
        let td = crate::test_tmp::TempDir::new("orphan-end");
        console_programs(td.path());
        let mut other = running("cmd.exe /d /q", Some(td.path()));
        let mut p = running("cmd.exe /d /q", Some(td.path()));
        let (root, else_root) = (p.shell_pid().unwrap(), other.shell_pid().unwrap());
        // An it2ssh with its ssh, the ssh of an it2ssh script, and a plain ssh of the person's.
        orphan(&mut p, "it2ssh.exe /d /c ssh.exe -n 91 127.0.0.1 >NUL");
        orphan(&mut p, "marked\\ssh.exe /d /c \"ping -n 92 127.0.0.1 >NUL & rem -- BEGIN CONDUCTOR --\"");
        orphan(&mut p, "ssh.exe -n 93 127.0.0.1 >NUL");
        orphan(&mut other, "it2ssh.exe /d /c ping -n 94 127.0.0.1 >NUL");
        let runs = |r: u32, word: &str| !on_console(r, word).is_empty();
        until("all run", || runs(root, "-n 91") && runs(root, "-n 92") && runs(root, "-n 93") && runs(else_root, "-n 94"));
        std::thread::sleep(std::time::Duration::from_millis(500));
        let ended = end_it2ssh_connection(root);
        until("it2ssh and its ssh end", || !runs(root, "-n 91") && !runs(root, "BEGIN CONDUCTOR"));
        let (plain, elsewhere) = (runs(root, "-n 93"), runs(else_root, "-n 94"));
        p.input(b"echo BACK-^42\r");
        let shell = shows(&mut p, "BACK-42");
        end_all(root, &["-n 92", "-n 93"]);
        end_all(else_root, &["-n 94"]);
        assert!(ended.len() >= 3 && !ended.contains(&root), "{ended:?}");
        assert!(plain, "a plain ssh is the person's own");
        assert!(shell, "the shell goes on: {}", p.screen().all_text());
        assert!(elsewhere, "another pane's it2ssh is not this one's");
    }

    /// Git Bash itself: a script named it2ssh runs ssh, and both forks have ended.
    #[test]
    fn end_connection_ends_the_it2ssh_that_git_bash_orphaned() {
        if !crate::platform::windows_only("Git Bash") {
            return;
        }
        let git = r"C:\Program Files\Git\usr\bin";
        if !std::path::Path::new(git).join("ssh.exe").exists() {
            println!("SKIP no Git Bash");
            return;
        }
        let td = crate::test_tmp::TempDir::new("gitbash-end");
        // It waits for the greeting of a server that says nothing.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port().to_string();
        let script = format!("#!/usr/bin/env bash\n/usr/bin/ssh -F none -p {port} 127.0.0.1 'echo \"-- BEGIN CONDUCTOR --\"'\n:\n");
        std::fs::write(td.path().join("it2ssh"), script).unwrap();
        let mut p = running(&format!(r#""{git}\bash.exe" --norc --noprofile -i"#), Some(td.path()));
        let root = p.shell_pid().expect("a shell");
        p.input(b"echo UP-$((20+3))\r");
        assert!(shows(&mut p, "UP-23"), "{}", p.screen().all_text());
        assert!(!p.has_live_ssh_client(), "control: at the prompt");
        p.input(b"PATH=/usr/bin:$PATH ./it2ssh\r");
        let end = Instant::now() + std::time::Duration::from_secs(20);
        while on_console(root, &port).is_empty() {
            p.pump();
            assert!(Instant::now() < end, "no ssh: {}\nunder the shell: {:?}", p.screen().all_text(), under(root));
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        println!("under the shell: {:?}", under(root));
        let live = p.has_live_ssh_client();
        let ended = end_it2ssh_connection(root);
        assert!(live, "its ssh is a live client");
        until("ssh ends", || on_console(root, &port).is_empty());
        assert!(!ended.is_empty() && !ended.contains(&root), "{ended:?}");
        p.input(b"echo BACK-$((40+2))\r");
        assert!(shows(&mut p, "BACK-42"), "the shell goes on: {}", p.screen().all_text());
    }

    /// A host reached by plain ssh prints `it2ssh=`, then SendConductor as its last bytes. The
    /// answer from when its ssh was there does not count.
    #[test]
    fn send_conductor_from_a_host_that_hung_up_types_nothing() {
        let td = crate::test_tmp::TempDir::new("hung-up");
        let mut p = if crate::platform::IS_WINDOWS {
            let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
            std::fs::copy(system.join("PING.EXE"), td.path().join("ssh.exe")).unwrap();
            running("cmd.exe /d /q /k ssh.exe -n 60 127.0.0.1", Some(td.path()))
        } else {
            running("bash -c '(exec -a ssh sleep 60); cat'", None)
        };
        let root = p.shell_pid().expect("a shell");
        let end = Instant::now() + std::time::Duration::from_secs(20);
        let ssh = loop {
            if let Some(p) = under(root).into_iter().find(|p| p.2) {
                break p;
            }
            assert!(Instant::now() < end, "no ssh");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let mut secrets = Secrets::default();
        show(&mut secrets, &mut p, BARE);
        p.write_session(b"remote");
        assert_eq!(p.ssh.connecting.as_deref(), Some(&b"remote"[..]), "ssh is in front");
        // However slow this host is, the answer still holds.
        assert!(p.ssh.reader_look.is_some_and(|(_, refused)| !refused));
        p.ssh.reader_look = Some((Instant::now() + std::time::Duration::from_secs(600), false));
        crate::platform::proc::terminate(ssh.0, ssh.1).expect("ssh ends");
        while crate::platform::proc::process_alive(ssh.0, ssh.1) {
            assert!(Instant::now() < end, "ssh still runs");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        show(&mut secrets, &mut p, "\x1b]1337;SendConductor=v=3\x07");
        assert!(!typed_conductor(&p));
        assert_eq!(p.ssh.connecting, None);
        p.write_session(b"zq");
        assert!(shows(&mut p, "zq"), "the next key reaches the pty");
        assert!(!p.screen().all_text().contains("remote"));
    }

    /// ssh was there at `it2ssh=` and is gone at SendConductor: what was typed was for its host,
    /// so the local shell never gets it, and the keyboard is free again.
    #[test]
    fn keys_held_for_an_ssh_that_ended_are_dropped_at_the_refusal() {
        let (mut secrets, mut p) = (Secrets::default(), local_shell());
        p.ssh_will_begin();
        p.write_session(b"remote");
        show(&mut secrets, &mut p, &handshake("a", ARGS));
        assert!(!typed_conductor(&p));
        p.write_session(b"zq");
        assert!(shows(&mut p, "zq"));
        assert!(!p.screen().all_text().contains("remote"));
    }

    #[test]
    fn server_binding_with_a_live_key_is_local() {
        assert_eq!(local_after(|t, k| bind(k, t, ARGS) + &handshake(t, ARGS)), (true, true));
    }

    #[test]
    fn server_binding_without_a_key_is_refused() {
        let guessed = "0".repeat(32);
        assert_eq!(local_after(|t, _| bind(&guessed, t, EVIL) + &handshake(t, EVIL)), (false, false));
        // Nor with the token as the key.
        assert_eq!(local_after(|t, _| bind(t, t, EVIL) + &handshake(t, EVIL)), (false, false));
    }

    #[test]
    fn server_binding_after_it2sshs_does_not_replace_it() {
        let guessed = "0".repeat(32);
        assert_eq!(local_after(|t, k| bind(k, t, ARGS) + &bind(&guessed, t, EVIL) + &handshake(t, EVIL)), (false, false));
    }

    #[test]
    fn unbound_token_connects_but_is_not_local() {
        assert_eq!(local_after(|t, _| handshake(t, ARGS)), (false, false));
    }

    /// A handshake replaced before its SendConductor, or one that comes late, claims only the
    /// binding made for its own token and arguments.
    #[test]
    fn claim_of_a_replaced_or_late_handshake_takes_no_other_binding() {
        let first = |t: &str| format!("\x1b]1337;it2ssh={t} 1 NDY= {ARGS}\x07");
        assert_eq!(local_after(|t, k| bind(k, t, ARGS) + &first(t) + &handshake(&"0".repeat(32), ARGS)), (false, false), "replaced by another token");
        assert_eq!(local_after(|t, k| bind(k, t, ARGS) + &first(t) + &handshake(t, EVIL)), (false, false), "replaced by other arguments");
        assert_eq!(local_after(|t, k| bind(k, t, ARGS) + &first(t) + &handshake(t, ARGS)), (true, true), "control");
        let (mut secrets, mut p) = (Secrets::default(), Pane::tmux(5, 1, 3, 120, 10));
        let (t1, k1) = minted(&mut secrets);
        let t2 = secrets.mint([3; crate::ssh_secret::SECRET_BYTES]);
        show(&mut secrets, &mut p, &(bind(&k1, &t1, ARGS) + &handshake(&t2, ARGS)));
        assert!(!connect(&mut p, "-p 22 h.example ").setup.claim.arguments_are_bound(), "another it2ssh's binding");
        show(&mut secrets, &mut p, &handshake(&t1, ARGS));
        assert!(connect(&mut p, "-p 22 h.example ").setup.claim.arguments_are_bound(), "its own, late");
        show(&mut secrets, &mut p, &handshake(&t1, ARGS));
        assert!(!connect(&mut p, "-p 22 h.example ").setup.claim.arguments_are_bound(), "once");
    }

    /// The `rlog!` calls in `live` that could put the bind key pipe's name in the ring.
    fn raw_bind_key_pipe_logs(live: &str) -> Vec<String> {
        let mut names = vec!["bind_key_pipe_name".to_string(), "ssh-bindkeys".to_string()];
        let bound = regex::Regex::new(r"let\s+(?:mut\s+)?(\w+)\s*=[^;]*(?:bind_key_pipe_name|ssh-bindkeys)").unwrap();
        names.extend(bound.captures_iter(live).map(|c| c[1].to_string()));
        let named = regex::Regex::new(&format!(r"\b(?:{})\b", names.join("|"))).unwrap();
        let mut raw = Vec::new();
        for call in live.split("rlog!(").skip(1) {
            // The call's arguments: split at the commas outside brackets and strings.
            let (mut depth, mut quoted, mut escaped, mut from) = (0, false, false, 0);
            let mut pieces = Vec::new();
            let mut end = call.len();
            for (i, c) in call.char_indices() {
                match c {
                    _ if escaped => escaped = false,
                    '\\' if quoted => escaped = true,
                    '"' => quoted = !quoted,
                    _ if quoted => {}
                    '(' | '[' | '{' => depth += 1,
                    ')' if depth == 0 => {
                        end = i;
                        break;
                    }
                    ')' | ']' | '}' => depth -= 1,
                    ',' if depth == 0 => {
                        pieces.push(&call[from..i]);
                        from = i + 1;
                    }
                    _ => {}
                }
            }
            pieces.push(&call[from..end]);
            let private = |p: &str| p.starts_with("crate::dlog::private(") || p.starts_with("dlog::private(");
            if pieces.iter().any(|p| named.is_match(p) && !private(p.trim())) {
                raw.push(call[..end].to_string());
            }
        }
        raw
    }

    /// What a connection made after `output` gets, consumer by consumer.
    #[derive(Debug, PartialEq)]
    struct Gets {
        variables: bool,
        files: bool,
        recovery: bool,
        root: bool,
        reconnect: bool,
        split: bool,
        loopback: bool,
    }

    fn gets(output: impl Fn(&str, &str) -> String) -> Gets {
        let (mut secrets, mut p) = (Secrets::default(), Pane::tmux(5, 1, 3, 120, 10));
        let (token, key) = minted(&mut secrets);
        show(&mut secrets, &mut p, &output(&token, &key));
        let nonce = p.own_mut().ssh_hooks.last_nonce();
        let sshargs = "-p 22 127.0.0.1 ";
        let init = Init { token: nonce.as_str().into(), unique_id: "1".into(), bool_args: "46".into(), sshargs: sshargs.into(), dcs_id: "D".into() };
        let claim = p.ssh_admit_hook(&init, 0).expect("admitted");
        p.note_hook(claim);
        let (env, names) = (vec![("A".to_string(), "1".to_string())], vec!["A".to_string()]);
        let mut c = Conductor::new(setup_for_hook(&init, claim, &env, &names, None, false, &crate::ssh_args::NoConfig), None, "P");
        c.add_profile_files(&[("/f".to_string(), "~".to_string())], std::path::Path::new("/home"));
        Gets {
            variables: !c.setup.vars_to_send.is_empty(),
            files: !c.payloads.is_empty(),
            recovery: p.was_ssh_session(),
            root: c.root_is_local(),
            reconnect: c.reconnect_hops().is_some(),
            split: c.split_identity().is_some(),
            loopback: crate::tmux_handshake::is_vouched_local_loopback(&c),
        }
    }

    const fn level(token: bool, bound: bool) -> Gets {
        Gets { variables: token, files: token, recovery: token, root: token, reconnect: bound, split: bound, loopback: bound }
    }

    /// iTerm2 254b69486 `PTYSession.m`: `localOrigin = claim != Invalid` for what goes to the
    /// host; `_conductor.localOrigin = claim == ClaimedWithBoundArguments` for what runs here.
    #[test]
    fn claim_levels_follow_iterm2() {
        assert_eq!(gets(|t, k| bind(k, t, ARGS) + &handshake(t, ARGS)), level(true, true), "bound");
        assert_eq!(gets(|t, _| handshake(t, ARGS)), level(true, false), "valid, not bound");
        assert_eq!(gets(|t, k| bind(k, t, ARGS) + &handshake(t, EVIL)), level(true, false), "other arguments");
        assert_eq!(gets(|_, _| handshake(&"0".repeat(32), ARGS)), level(false, false), "not a token of ours");
    }

    #[test]
    fn bind_key_pipe_scan_catches_every_planted_form() {
        for bad in [
            "crate::rlog!(\"at {}\", bind_key_pipe_name().unwrap_or_default());",
            "crate::rlog!(\n    \"no {}\",\n    \"ssh-bindkeys.sock\"\n);",
            "crate::rlog!(\"no ssh-bindkeys\");",
            "let pipe = crate::platform::ipc::bind_key_pipe_name();\ncrate::rlog!(\"at {}\", pipe);",
            "crate::rlog!(\"at {} for {}\", bind_key_pipe_name(), crate::dlog::private(who));",
        ] {
            assert!(!raw_bind_key_pipe_logs(bad).is_empty(), "not caught: {bad}");
        }
        for good in [
            "crate::rlog!(\"at {}\", crate::dlog::private(&bind_key_pipe_name()?));",
            "let pipe = bind_key_pipe_name();\ncrate::rlog!(\"at {}, {}\", dlog::private(&pipe), n);",
            "let pipe = bind_key_pipe_name();\ncrate::rlog!(\"pipes {}\", pipes);",
            "crate::rlog!(\"Malformed it2ssh binding\");",
        ] {
            assert!(raw_bind_key_pipe_logs(good).is_empty(), "false alarm: {good}");
        }
    }

    /// iTerm2 e9fc6f267: the bind key pipe's path never reaches the retrospective log.
    #[test]
    fn bind_key_path_never_reaches_the_ring() {
        let sources = [include_str!("ssh_app.rs"), include_str!("../platform/unix/ssh_secret.rs"), include_str!("../platform/windows/ssh_secret.rs"), include_str!("../platform/ssh_secret.rs")];
        let mut naming = 0;
        for text in sources {
            let live = text.split("#[cfg(test)]\nmod tests").next().unwrap();
            for call in live.split("rlog!(").skip(1) {
                let call = &call[..call.find(");").expect("the call's end")];
                if call.contains("Can’t serve {} at") {
                    naming += 1;
                    assert_eq!(call.matches("dlog::private(").count(), 2, "{call}");
                }
            }
        }
        assert_eq!(naming, 1);
        let (mut dirs, mut raw) = (vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")], Vec::new());
        while let Some(d) = dirs.pop() {
            for path in std::fs::read_dir(d).unwrap().flatten().map(|e| e.path()) {
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let live = text.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
                    raw.extend(raw_bind_key_pipe_logs(live).into_iter().map(|call| (path.clone(), call)));
                }
            }
        }
        assert!(raw.is_empty(), "{raw:?}");
        let _log = crate::dlog::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::dlog::clear_ring();
        bind_keys_unserved("/private-home/ssh-bindkeys.sock", "could not bind /private-home/ssh-bindkeys.sock: no");
        let logged = crate::dlog::ring_text();
        let from = if cfg!(target_os = "macos") { "Mac" } else { "computer" };
        assert!(logged.contains("Can’t serve bind keys at <private, "), "{logged}");
        assert!(logged.contains(&format!("SSH Integration connections won’t be reconnected from this {from}.")), "{logged}");
        assert!(!logged.contains("private-home"), "{logged}");
    }

    /// iTerm2 254b69486: a bind key pipe that cannot be served leaves tokens working.
    #[test]
    fn bind_key_pipe_that_cannot_listen_leaves_tokens_working() {
        let _suite = crate::suite::SuiteGuard::new(Some("secret-pipes-test"));
        let _log = crate::dlog::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let secrets: Arc<Mutex<Secrets>> = Arc::default();
        let wait = std::time::Duration::from_secs(2);
        let taken = crate::platform::ipc::Listener::bind(&crate::platform::ipc::bind_key_pipe_name().unwrap()).expect("the name, held");
        crate::dlog::clear_ring();
        let (tokens, keys) = secret_pipes(&secrets);
        assert!(tokens.is_some() && keys.is_none());
        assert!(crate::platform::ssh_secret::fetch(wait).is_some(), "tokens still work");
        assert!(crate::dlog::ring_text().contains("Can’t serve bind keys at <private, "));
        drop((tokens, taken));
        let (tokens, keys) = secret_pipes(&secrets);
        assert!(tokens.is_some() && keys.is_some(), "control");
        assert!(crate::platform::ssh_secret::fetch_bind_key(wait).is_some());
        // Another Termurion holds the secret pipe: no bind keys beside its tokens.
        let second = secret_pipes(&secrets);
        assert!(second.0.is_none() && second.1.is_none());
    }

    /// The origin token is checked at SendConductor, and only the hook with that nonce is local.
    #[test]
    fn hook_with_a_local_nonce_comes_from_a_minted_token_only() {
        let mut secrets = Secrets::default();
        let minted = secrets.mint([7; crate::ssh_secret::SECRET_BYTES]);
        let mut p = Pane::tmux(5, 1, 3, 120, 10);
        let send = |secrets: &mut Secrets, p: &mut Pane, token: &str| {
            let h = Handshake { token: token.into(), unique_id: "1".into(), encoded_ba: "YQ==".into(), ssh_args: "Yg==".into(), inject_shell_integration: true };
            let key = secrets.mint_bind_key([9; crate::ssh_secret::SECRET_BYTES]);
            ssh_bind_checked(secrets, &format!("{key} {token} 1 YQ== Yg=="));
            ssh_send_conductor_checked(secrets, p, &h);
            let nonce = p.own_mut().ssh_hooks.last_nonce();
            p.own_mut().ssh_hooks.take_claim(&nonce) == Claim::ClaimedWithBoundArguments
        };
        let unknown = "0".repeat(32);
        assert!(!send(&mut secrets, &mut p, &unknown), "unknown");
        assert!(send(&mut secrets, &mut p, &minted), "a minted token");
        assert!(!send(&mut secrets, &mut p, &minted), "spent");
        assert!(!p.tmux_io().unwrap().take_input().is_empty(), "the conductor was typed");
    }

    #[test]
    fn framer_pane_close_kills_remote_and_skips_undo_capture() {
        let close_src = include_str!("mod.rs");
        let start = close_src.find("fn close_pane(").expect("close_pane");
        let close_body = &close_src[start..start + close_src[start..].find("\n    }\n").unwrap()];
        assert!(close_body.contains("p.framer_pane_io().is_none()"), "undo capture must exclude framer peers");
        assert!(close_body.contains("p.framer_pane_io().is_some()"), "stop_log must treat framer peers like exited/tmux");

        let dropped_src = include_str!("ssh_app.rs");
        let drop_start = dropped_src.find("pub(super) fn ssh_pane_dropped").expect("ssh_pane_dropped");
        let drop_body = &dropped_src[drop_start..drop_start + dropped_src[drop_start..].find("\n    }\n").unwrap()];
        assert!(drop_body.contains("kill_framer_pane("), "dropping a framer peer must kill the remote pid");

        let drain_start = dropped_src.find("fn ssh_framer_panes_drain").expect("ssh_framer_panes_drain");
        let drain_body = &dropped_src[drain_start..drain_start + dropped_src[drain_start..].find("\n    }\n").unwrap()];
        assert!(drain_body.contains("kill_framer_pane("), "late Started event for closed peer must kill the remote pid");

        // Verify Conductor::kill_framer_pane queues Command::FramerKill(rpid) on a framing conductor.
        let mut c = Conductor::new(crate::conductor::Setup { client_unique_id: "A".into(), ..Default::default() }, None, "P");
        c.set_framed_pid(Some(100));
        c.insert_framer_pane_for_test(4242);
        c.kill_framer_pane(4242);
        let effects = c.take_effects();
        assert!(
            effects.iter().any(|e| matches!(e, crate::conductor::Effect::Write(bytes) if {
                let s = String::from_utf8_lossy(bytes);
                s.contains("a2lsbA==") && s.contains("NDI0Mg==")
            })),
            "expected base64 FramerKill(4242) command, got {effects:?}"
        );
    }
}
