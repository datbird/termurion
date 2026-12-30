//! The live SSH Integration check: a real `it2ssh` in a real pty, over ssh to a real host, with
//! the pane's own handshake, hook and conductor. Nothing opens a window. Ignored by default.
//!
//! Run by hand: `scripts/check-unix --linux-only --test ssh_live -- --ignored --nocapture`.
//! `TERMURION_SSH_LIVE_ARGS` holds it2ssh's arguments (ssh options and the host, separated by
//! spaces; the login must work without a prompt). Unset, the check prints `LIVE SKIP` and passes.
//! With `TERMURION_SSH_LIVE_NESTED` set, when that host is this computer, it then runs a second
//! it2ssh inside the framed shell.
//! The origin token and bind key are real: this test serves both pipes under a suite name of its
//! own, and the claim must call the connection local, so it2ssh's arguments may hold only what a
//! reconnection takes (`ssh_jumps::safe_hops`: `-p`, `-l`, `-J` and the host; put the rest in a
//! config file and name an ssh wrapper in `SSH`). With `TERMURION_SSH_LIVE_FORGED` set, the host
//! is hostile (it reprints it2ssh's OSCs with its own binding and arguments), and the connection
//! must not be local. With `TERMURION_SSH_LIVE_UNBOUND` set, no bind key is served: the token
//! is still ours (variables, files, recovery), and nothing may be reconnected.
//!
//! `ssh_integration_off_ends_it2ssh` is the check of an untrusted terminal and End Connection.
//! `TERMURION_SSH_LIVE_IT2SSH` is the it2ssh to type into the pane's shell
//! (`TERMURION_SSH_LIVE_SHELL`), `SSH` its ssh. With `TERMURION_SSH_LIVE_DROPPED` that ssh fails
//! at once, so only it2ssh waits. With `TERMURION_SSH_LIVE_NO_BIND` (an it2ssh that fetches no
//! bind key) no announcement is expected.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::conductor::{Conductor, setup_for_hook};
use crate::conductor_parser::Token;
use crate::pane::Pane;
use crate::screen::Request;
use crate::ssh_hook::Out;
use crate::ssh_secret::Secrets;

const ARGS: &str = "TERMURION_SSH_LIVE_ARGS";

/// The it2ssh process of the check below: this test binary, run again inside the pane's pty.
#[test]
#[ignore]
fn it2ssh_child() {
    let Ok(args) = std::env::var(ARGS) else { return };
    let args: Vec<String> = args.split_whitespace().map(str::to_string).collect();
    crate::util_console::with_console_io(&mut |io| crate::util_cli::run("it2ssh", &args, io));
}

/// What `App::ssh_pump_pane` does with one batch, without the app.
fn pump(secrets: &Mutex<Secrets>, p: &mut Pane, log: &mut Vec<String>) {
    p.pump();
    let requests = p.own_mut().take_requests();
    for r in requests {
        match r {
            Request::SshBind(_) => log.push("bind".into()),
            Request::SshSendConductor(_) => log.push("SendConductor".into()),
            Request::SshEnd(ref id) => {
                p.end_ssh(id);
            }
            _ => {}
        }
        if let Some(text) = crate::app::ssh_app::ssh_secret_request(&mut secrets.lock().unwrap(), p, r) {
            log.push(format!("announce: {text}"));
        }
    }
    for out in p.take_ssh() {
        match out {
            Out::Screen(bytes) => p.feed_after_ssh(&bytes),
            Out::Ssh(Token::Init(init), depth) => {
                let Some(claim) = p.ssh_admit_hook(&init, depth) else { continue };
                log.push(format!("hook accepted at depth {depth}"));
                p.note_hook(claim);
                let inject = p.ssh.take_inject(&init.unique_id);
                let setup = setup_for_hook(&init, claim, &[], &[], None, inject, &crate::ssh_args::NoConfig);
                let mut c = Conductor::new(setup, p.conductor.take(), "LIVE");
                c.start();
                p.ssh.chain.push(crate::ssh_session::Hop { unique_id: c.setup.client_unique_id.clone(), location: "live".into() });
                p.conductor = Some(Box::new(c));
            }
            Out::Ssh(Token::Unhook(id), depth) => p.unhook_conductor_with_id_at(&id, depth),
            Out::Ssh(Token::Error(reason), _) => log.push(format!("error: {reason}")),
            Out::Ssh(Token::BeginFramerRecovery(parent_depth), _) => {
                log.push("recovery asked".into());
                p.begin_framer_recovery(parent_depth);
            }
            Out::Ssh(Token::RecoveryLine(line), _) => {
                if p.framer_recovery_line_with_flow(&line, false) {
                    log.push("recovered".into());
                    p.apply_ssh_effects();
                    // As `ssh_pump_pane`: what the batch still holds is dropped.
                    break;
                }
            }
            Out::Ssh(token, depth) => {
                let Some(c) = p.conductor.as_mut() else { continue };
                match token {
                    Token::Begin(cmd) => c.handle_begin(&cmd, depth),
                    Token::Line(line) => c.handle_line(&line, depth),
                    Token::End { id, status, kind } => c.handle_end(&id, &kind, status, depth),
                    Token::Terminate { pid, rc } => c.handle_terminate(pid, rc, depth),
                    Token::It2(text) => c.handle_it2(&text, depth),
                    _ => {}
                }
            }
            Out::Side { text, pid, channel, depth } => {
                if let Some(c) = p.conductor.as_mut() {
                    c.handle_side(&text, pid, channel, depth);
                }
            }
            Out::FlowExecuted { depth, bytes } => {
                p.ssh.flow_ledger.record_executed(depth, bytes);
                if let Some(c) = p.conductor.as_mut() {
                    c.drain_flow_ledger();
                }
            }
            _ => {}
        }
        p.apply_ssh_effects();
    }
    p.tick_ssh(Instant::now());
    p.apply_ssh_effects();
}

fn until(secrets: &Mutex<Secrets>, p: &mut Pane, log: &mut Vec<String>, what: &str, done: impl Fn(&Pane) -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !done(p) {
        assert!(Instant::now() < end, "LIVE timed out waiting for {what}; {log:?}\n{}", p.screen().all_text().trim_end());
        pump(secrets, p, log);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore]
fn ssh_integration_connects() {
    let Ok(args) = std::env::var(ARGS) else {
        println!("LIVE SKIP {ARGS} is unset");
        return;
    };
    let exe = std::env::current_exe().expect("the test binary");
    let cmdline = format!("'{}' ssh_live::it2ssh_child --exact --ignored --nocapture --test-threads=1", exe.display());
    let suite = format!("ssh-live-{}", std::process::id());
    let _suite = crate::suite::SuiteGuard::new(Some(&suite));
    let secrets: Arc<Mutex<Secrets>> = Arc::default();
    let _tokens = crate::platform::ssh_secret::start(secrets.clone()).expect("the secret pipe");
    let unbound = std::env::var_os("TERMURION_SSH_LIVE_UNBOUND").is_some();
    let _keys = (!unbound).then(|| crate::platform::ssh_secret::start_bind_keys(secrets.clone()).expect("the bind key pipe"));
    let env = [
        format!("{}={suite}", crate::suite::ENV_VAR),
        format!("{}={}", crate::util_it2ssh::TRANSPORT_VAR, crate::ssh_transport::label(crate::ssh_transport::CHOSEN)),
        "TERM=xterm-256color".to_string(),
        format!("{ARGS}={args}"),
    ];
    let notify: crate::platform::pty::Notify = std::sync::Arc::new(|| {});
    let api = crate::platform::pty::test_api();
    let mut p = Pane::start(1, &api, &cmdline, None, &env, 200, 2000, notify).expect("a pty");
    p.own_mut().trusted = true;
    let mut log = Vec::new();
    until(&secrets, &mut p, &mut log, "the hook", |p| p.conductor.is_some());
    until(&secrets, &mut p, &mut log, "the login", |p| p.ssh.connecting.is_none());
    // What the remote shell has on its command line would end up in this line's output.
    p.input(b"echo LIVE-$((40+2))\r");
    until(&secrets, &mut p, &mut log, "the shell's answer", |p| p.screen().all_text().lines().any(|l| l.trim() == "LIVE-42"));
    // What Duplicate Session and Split Pane ask of the connection.
    let c = p.conductor.as_deref().expect("connected");
    let (local, hops, split) = (c.setup.claim.arguments_are_bound(), c.reconnect_hops(), c.split_identity());
    let (ours, recovery) = (c.setup.claim.token_is_ours(), p.was_ssh_session());
    let proof = format!("token ours {ours}, recovery {recovery}, arguments bound {local}, reconnect hops {:?}, split to a host {}", hops.as_ref().map(|h| h.len()), split.is_some());
    println!("LIVE {log:?}; {proof}");
    assert_eq!(log.iter().filter(|l| *l == "SendConductor").count(), 1, "LIVE");
    // The token it2ssh fetched here, whatever was bound to it.
    assert!(ours && recovery, "LIVE {proof}");
    if unbound {
        assert!(!log.iter().any(|l| l == "bind") && !local && hops.is_none() && split.is_none(), "LIVE {log:?}; {proof}");
        p.input(b"exit\r");
        return;
    }
    if std::env::var_os("TERMURION_SSH_LIVE_FORGED").is_some() {
        assert!(log.iter().filter(|l| *l == "bind").count() == 3, "LIVE it2ssh's binding and the host's two: {log:?}");
        assert!(!local && hops.is_none() && split.is_none(), "LIVE {proof}");
        p.input(b"exit\r");
        return;
    }
    assert!(local && hops.is_some_and(|h| h.len() == 1) && split.is_some(), "LIVE {proof}");
    p.input(b"uname -s; readlink -f /bin/sh\r");
    until(&secrets, &mut p, &mut log, "uname", |p| p.screen().all_text().lines().any(|l| l.trim().starts_with('/') && l.contains("sh")));
    // Typing this long goes to the framer in continuation chunks.
    let long = format!("v={}; echo LEN-${{#v}}\r", "x".repeat(300));
    p.input(long.as_bytes());
    until(&secrets, &mut p, &mut log, "the long command", |p| p.screen().all_text().lines().any(|l| l.trim() == "LEN-300"));
    // Printed framer output: the hook one depth down reads it, where no conductor frames, so
    // nothing starts and nothing is typed (254b69486).
    if p.ssh_frames() {
        p.input(b"printf '\\033]134;:%%output 1 2 -1 0\\007'; echo DEEP-$((3+3))\r");
        until(&secrets, &mut p, &mut log, "the printed OSC", |p| p.screen().all_text().lines().any(|l| l.trim() == "DEEP-6"));
        let depth = p.conductor.as_ref().map(|c| c.depth());
        println!("LIVE printed OSC 134 at depth 1: {log:?}, innermost depth {depth:?}");
        assert!(!log.iter().any(|l| l == "recovery asked") && depth == Some(0) && !p.screen().all_text().contains(crate::ssh_recovery::RECOVERING), "LIVE {log:?}");
    }
    // A framer found mid-stream, as when the parser lost sync: the recover request is typed.
    if p.ssh_frames() {
        p.note_ssh_session();
        p.unhook_ssh();
        p.input(b"echo LOST\r");
        // What the framer sent meanwhile is dropped, so only the next command proves it.
        until(&secrets, &mut p, &mut log, "the recovery", |p| p.ssh_frames() && p.conductor.as_ref().is_some_and(|c| c.line_prefix().is_empty()));
        p.input(b"echo BACK-$((2+3))\r");
        until(&secrets, &mut p, &mut log, "the recovered shell's answer", |p| p.screen().all_text().lines().any(|l| l.trim() == "BACK-5"));
    }
    let text = p.screen().all_text();
    println!("LIVE {log:?} level {}\nLIVE screen:\n{}", p.ssh_level(), text.trim_end());
    for stray in ["^U", "^C", "\u{15}", "not found", "BEGIN CONDUCTOR"] {
        assert!(!text.contains(stray), "LIVE stray {stray:?}");
    }
    if std::env::var_os("TERMURION_SSH_LIVE_NESTED").is_some() {
        // The nested it2ssh needs the same ssh wrapper, when one is named.
        let ssh = std::env::var("SSH").map(|s| format!("SSH='{s}' ")).unwrap_or_default();
        let inner = format!("{ssh}{} {} {ARGS}='{args}' {cmdline}\r", env[0], env[1]);
        p.input(inner.as_bytes());
        until(&secrets, &mut p, &mut log, "the nested hook", |p| p.conductor.as_ref().is_some_and(|c| c.depth() == 1));
        until(&secrets, &mut p, &mut log, "the nested login", |p| p.ssh.connecting.is_none());
        p.input(b"echo NEST-$((1+2))\r");
        until(&secrets, &mut p, &mut log, "the nested shell's answer", |p| p.screen().all_text().lines().any(|l| l.trim() == "NEST-3"));
        let text = p.screen().all_text();
        println!("LIVE {log:?}\nLIVE nested screen:\n{}", text.trim_end());
        for stray in ["^U", "^C", "\u{15}", "not found", "BEGIN CONDUCTOR"] {
            assert!(!text.contains(stray), "LIVE stray {stray:?}");
        }
        // An app restart: the saved conductors and tree are restored into the pane, and the
        // nested shell goes on. The restored framers may recover, and nothing deeper.
        let c = p.conductor.as_deref().expect("nested");
        let (json, dcs_id, tree) = (c.json(), c.setup.dcs_id.clone(), c.tree());
        p.unhook_ssh();
        p.conductor = None;
        assert!(p.restore_conductor(&json, &dcs_id, &tree), "LIVE restore");
        p.note_ssh_session();
        let rights: Vec<bool> = (0..3).map(|d| p.state().ssh_hook.recovery_allowed_at(d)).collect();
        p.input(b"echo AFTER-$((4+4))\r");
        until(&secrets, &mut p, &mut log, "the restored nested shell's answer", |p| p.screen().all_text().lines().any(|l| l.trim() == "AFTER-8"));
        println!("LIVE restart: rights at depth 0..3 {rights:?}");
        assert_eq!(rights, [true, true, false], "LIVE");
        // Both parsers lost, the nested shell idle: only the root framer says something (the
        // answer to a request of its own). Both levels come back with nothing typed.
        let before = log.len();
        p.unhook_ssh();
        let root = p.conductor.as_mut().and_then(|c| c.parent.as_mut()).expect("the root");
        root.fetch_time_offset(0.0, 0.0, None);
        p.apply_ssh_effects();
        let recovered = |log: &[String]| log[before..].iter().filter(|l| *l == "recovered").count();
        let end = Instant::now() + Duration::from_secs(30);
        while recovered(&log) < 2 {
            assert!(Instant::now() < end, "LIVE timed out waiting for both levels' recovery; {log:?}");
            pump(&secrets, &mut p, &mut log);
            std::thread::sleep(Duration::from_millis(10));
        }
        let c = p.conductor.as_deref().expect("both back");
        assert!(c.depth() == 1 && c.framing() && c.parent.as_ref().is_some_and(|q| q.framing()), "LIVE");
        p.input(b"echo BOTH-$((6+1))\r");
        until(&secrets, &mut p, &mut log, "the recovered nested shell's answer", |p| p.screen().all_text().lines().any(|l| l.trim() == "BOTH-7"));
        println!("LIVE both lost: {:?}", &log[before..]);
        p.input(b"exit\r");
    }
    p.input(b"exit\r");
}

/// `exit` and Disconnect each end the connection: ssh goes and the shell before it answers, the
/// local one after a first hop, the first host's after a nested one
/// (`TERMURION_SSH_LIVE_NESTED`). `TERMURION_SSH_LIVE_SHELL` is a bash; on Windows, Git Bash.
#[test]
#[ignore]
fn exit_and_disconnect_end_the_connection() {
    let Ok(args) = std::env::var(ARGS) else {
        println!("LIVE SKIP {ARGS} is unset");
        return;
    };
    let suite = format!("ssh-live-{}", std::process::id());
    let _suite = crate::suite::SuiteGuard::new(Some(&suite));
    let secrets: Arc<Mutex<Secrets>> = Arc::default();
    let _tokens = crate::platform::ssh_secret::start(secrets.clone()).expect("the secret pipe");
    let _keys = crate::platform::ssh_secret::start_bind_keys(secrets.clone()).expect("the bind key pipe");
    let ssh = std::env::var("SSH").map(|s| format!("SSH='{s}' ")).unwrap_or_default();
    let transport = crate::ssh_transport::label(crate::ssh_transport::CHOSEN);
    let exe = std::env::current_exe().expect("the test binary");
    let it2ssh = format!(
        "{ssh}{}={suite} {}={transport} {ARGS}='{args}' '{}' ssh_live::it2ssh_child --exact --ignored --nocapture --test-threads=1\r",
        crate::suite::ENV_VAR,
        crate::util_it2ssh::TRANSPORT_VAR,
        exe.display()
    );
    let api = crate::platform::pty::test_api();
    // A nested hop runs this same binary, so only when the host is this computer.
    let shell = std::env::var("TERMURION_SSH_LIVE_SHELL").unwrap_or_else(|_| "bash --norc --noprofile -i".into());
    let both = std::env::var_os("TERMURION_SSH_LIVE_NESTED").is_some();
    for nested in if both { vec![false, true] } else { vec![false] } {
        for disconnect in [false, true] {
            let what = format!("nested {nested}, disconnect {disconnect}");
            let mut p = Pane::start_transport(1, &api, crate::ssh_transport::CHOSEN, &shell, None, &["TERM=xterm-256color".into()], 200, 2000, Arc::new(|| {})).expect("a pty");
            p.own_mut().trusted = true;
            let mut log = Vec::new();
            let root = p.shell_pid().expect("a shell");
            // Which shell answers: each gets its own AT.
            let at = |p: &mut Pane, log: &mut Vec<String>, name: &str, n: u32| answers(&secrets, p, log, &format!("echo $AT-$(({n}+1))\r"), &format!("{name}-{}", n + 1), 20);
            let hops = if nested { 2 } else { 1 };
            let names = ["local", "first", "second"];
            p.input(b"AT=local\r");
            for hop in 1..=hops {
                p.input(it2ssh.as_bytes());
                until(&secrets, &mut p, &mut log, "a hook", |p| p.conductor.as_ref().is_some_and(|c| c.depth() == hop - 1));
                until(&secrets, &mut p, &mut log, "a login", |p| p.ssh.connecting.is_none() && p.ssh_frames());
                p.input(format!("AT={}\r", names[hop as usize]).as_bytes());
                assert!(at(&mut p, &mut log, names[hop as usize], 10 * hop as u32), "LIVE {what}: {log:?} {}", p.screen().all_text().trim_end());
            }
            for hop in (1..=hops).rev() {
                let start = Instant::now();
                if disconnect {
                    p.conductor.as_mut().unwrap().quit();
                    p.apply_ssh_effects();
                } else {
                    p.input(b"exit\r");
                }
                let end = start + Duration::from_secs(20);
                let mut gone = false;
                while !gone && Instant::now() < end {
                    settle(&secrets, &mut p, &mut log, 50);
                    // it2ssh swallows what comes before its end, which the test harness reports.
                    let done = p.screen().all_text().matches("test result: ok").count();
                    gone = p.ssh.chain.hops.len() == hop as usize - 1 && done == (hops - hop + 1) as usize && (hop > 1 || !crate::platform::proc::has_ssh_client(root));
                }
                assert!(gone, "LIVE {what}: hop {hop} still there: {log:?} {}", p.screen().all_text().trim_end());
                let took = start.elapsed();
                assert!(at(&mut p, &mut log, names[hop as usize - 1], 100 * hop as u32), "LIVE {what}: no shell before hop {hop}: {}", p.screen().all_text().trim_end());
                println!("LIVE {what}: hop {hop} ended in {took:?}");
            }
            assert!(p.conductor.is_none() && p.ssh_chain_in_step());
            let text = p.screen().all_text();
            for stray in ["not found", "BEGIN CONDUCTOR", "cXVpdA"] {
                assert!(!text.contains(stray), "LIVE {what}: stray {stray:?}: {}", text.trim_end());
            }
            println!("LIVE {what} screen:\n{}", text.trim_end());
        }
    }
    println!("LIVE PASS");
}

/// it2ssh typed on a host reached by plain ssh: it has no token of ours, and connects because an
/// ssh runs in the pane.
#[test]
#[ignore]
fn a_bash_it2ssh_on_a_plain_ssh_host_connects() {
    let (Ok(args), Ok(it2ssh)) = (std::env::var(ARGS), std::env::var("TERMURION_SSH_LIVE_IT2SSH")) else {
        println!("LIVE SKIP {ARGS} or TERMURION_SSH_LIVE_IT2SSH is unset");
        return;
    };
    let ssh = std::env::var("SSH").unwrap_or_else(|_| "ssh".into());
    let api = crate::platform::pty::test_api();
    let mut p = Pane::start(1, &api, "bash --norc --noprofile -i", None, &["TERM=xterm-256color".into()], 200, 2000, Arc::new(|| {})).expect("a pty");
    p.own_mut().trusted = true;
    let (secrets, mut log) = (Mutex::<Secrets>::default(), Vec::new());
    p.input(format!("'{ssh}' {args}\r").as_bytes());
    settle(&secrets, &mut p, &mut log, 2000);
    assert!(answers(&secrets, &mut p, &mut log, "echo HOST-$((1+1))-${SSH_CONNECTION:+far}\r", "HOST-2-far", 30), "LIVE plain ssh: {}", p.screen().all_text().trim_end());
    p.input(format!("SSH='{ssh}' bash '{it2ssh}' {args}\r").as_bytes());
    until(&secrets, &mut p, &mut log, "the hook", |p| p.conductor.is_some());
    until(&secrets, &mut p, &mut log, "the login", |p| p.ssh.connecting.is_none());
    assert!(answers(&secrets, &mut p, &mut log, "echo IN-$((40+2))\r", "IN-42", 30), "LIVE {log:?}");
    assert!(!p.conductor.as_ref().unwrap().setup.claim.token_is_ours());
    println!("LIVE PASS {log:?}");
}

/// `cat` of a file with a printed `it2ssh=` and `SendConductor=` in a real shell: nothing runs,
/// not even a program at the path one of the conductor's lines spells, and the shell goes on.
#[test]
fn a_printed_it2ssh_pair_leaves_a_real_shell_usable() {
    let td = crate::test_tmp::TempDir::new("printed-it2ssh");
    let dir = td.path();
    std::fs::write(dir.join("README"), "\x1b]1337;it2ssh=a b c d\x07\x1b]1337;SendConductor=v=3\x07read\r\n").unwrap();
    if !crate::platform::IS_WINDOWS {
        let h = crate::ssh_handshake::Handshake { token: "a".into(), unique_id: "b".into(), encoded_ba: "c".into(), ssh_args: "d".into(), inject_shell_integration: true };
        let bytes = crate::ssh_session::conductor_bytes(&h, "n", true).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        let paths: Vec<&str> = text.lines().filter(|l| l.contains('/') && !l.starts_with('/')).collect();
        assert!(!paths.is_empty(), "a line is a path");
        for line in paths {
            let program = dir.join(line);
            std::fs::create_dir_all(program.parent().unwrap()).unwrap();
            std::fs::write(&program, format!("#!/bin/sh\necho ran > '{}'\n", dir.join("ran").display())).unwrap();
        }
    }
    let api = crate::platform::pty::test_api();
    let shell = crate::platform::by_os("cmd.exe /d", "bash --norc --noprofile -i");
    let mut p = Pane::start(1, &api, shell, Some(dir), &[], 100, 400, Arc::new(|| {})).expect("a pty");
    p.own_mut().trusted = true;
    let (secrets, mut log) = (Mutex::<Secrets>::default(), Vec::new());
    p.input(crate::platform::by_os("type README\r", "chmod -R u+x . && cat README\r").as_bytes());
    let end = Instant::now() + Duration::from_secs(30);
    while !log.iter().any(|l| l == "SendConductor") {
        assert!(Instant::now() < end, "never printed: {}", p.screen().all_text().trim_end());
        settle(&secrets, &mut p, &mut log, 20);
    }
    settle(&secrets, &mut p, &mut log, 1500);
    // cmd prints the sum without a new line.
    let line = crate::platform::by_os("set /a 40+2\r", "echo $((40+2))\r");
    let usable = answers(&secrets, &mut p, &mut log, line, "42", 10) || p.screen().all_text().contains("42");
    let text = p.screen().all_text();
    assert!(!dir.join("ran").exists(), "a printed file ran a program");
    // Control: the shell can run what was planted.
    if !crate::platform::IS_WINDOWS {
        answers(&secrets, &mut p, &mut log, "for f in */*; do ./\"$f\"; done; echo $((50+5))\r", "55", 10);
        assert!(dir.join("ran").exists(), "control: {}", p.screen().all_text().trim_end());
    }
    assert!(usable, "the shell answers: {}", text.trim_end());
    assert!(!text.contains("CONDUCTOR") && !text.contains("not found"), "{}", text.trim_end());
}

/// The pane runs what is typed: it answers `what` within `secs`.
fn answers(secrets: &Mutex<Secrets>, p: &mut Pane, log: &mut Vec<String>, line: &str, what: &str, secs: u64) -> bool {
    p.input(line.as_bytes());
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        pump(secrets, p, log);
        if p.screen().all_text().lines().any(|l| l.trim() == what) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn settle(secrets: &Mutex<Secrets>, p: &mut Pane, log: &mut Vec<String>, ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        pump(secrets, p, log);
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The it2ssh and ssh under the pane's shell now.
fn connection(shell: u32) -> Vec<u32> {
    let procs = crate::jobwatch::snapshot_trees(&[shell], &[shell], &mut Default::default()).map(|(_, mut t)| t.remove(&shell).unwrap_or_default()).unwrap_or_default();
    crate::proctree::it2ssh_connection_pids(&procs, shell)
}

#[test]
#[ignore]
fn ssh_integration_off_ends_it2ssh() {
    let (Ok(args), Ok(it2ssh)) = (std::env::var(ARGS), std::env::var("TERMURION_SSH_LIVE_IT2SSH")) else {
        println!("LIVE SKIP {ARGS} or TERMURION_SSH_LIVE_IT2SSH is unset");
        return;
    };
    let windows = crate::platform::IS_WINDOWS;
    let dropped = std::env::var_os("TERMURION_SSH_LIVE_DROPPED").is_some();
    let bound = std::env::var_os("TERMURION_SSH_LIVE_NO_BIND").is_none();
    let shell = std::env::var("TERMURION_SSH_LIVE_SHELL").unwrap_or_else(|_| crate::platform::by_os("powershell.exe -NoLogo -NoProfile", "bash --norc --noprofile -i").into());
    // On Windows the shell is cmd or a PowerShell.
    let cmd = shell.starts_with("cmd");
    let powershell = windows && !cmd;
    let suite = format!("ssh-live-{}", std::process::id());
    let _suite = crate::suite::SuiteGuard::new(Some(&suite));
    let secrets: Arc<Mutex<Secrets>> = Arc::default();
    let _tokens = crate::platform::ssh_secret::start(secrets.clone()).expect("the secret pipe");
    let _keys = crate::platform::ssh_secret::start_bind_keys(secrets.clone()).expect("the bind key pipe");
    let env = [
        format!("{}={suite}", crate::suite::ENV_VAR),
        format!("{}={}", crate::util_it2ssh::TRANSPORT_VAR, crate::ssh_transport::label(crate::ssh_transport::CHOSEN)),
        "TERM=xterm-256color".to_string(),
        "IT2_SUITE=".to_string() + &suite,
    ];
    let notify: crate::platform::pty::Notify = std::sync::Arc::new(|| {});
    let api = crate::platform::pty::test_api();
    let mut p = Pane::start_transport(1, &api, crate::ssh_transport::CHOSEN, &shell, None, &env, 200, 2000, notify).expect("a pty");
    p.own_mut().trusted = false;
    let mut log = Vec::new();
    // The sum is typed, so the answer is the shell's and not the typed line.
    let sum = |word: &str, a: u32| {
        if cmd { (format!("echo {word}-{a}\r"), format!("{word}-{a}")) } else if powershell { (format!("echo {word}-$({a}+1)\r"), format!("{word}-{}", a + 1)) } else { (format!("echo {word}-$(({a}+1))\r"), format!("{word}-{}", a + 1)) }
    };
    let (line, want) = sum("READY", 1);
    assert!(answers(&secrets, &mut p, &mut log, &line, &want, 60), "LIVE the shell: {}", p.screen().all_text());
    let root = p.shell_pid().expect("a shell");
    // Ctrl+C here before it2ssh ran: a harness whose processes inherit it ignored cannot show it.
    let long = if cmd { "ping -n 12 127.0.0.1 >NUL\r" } else if powershell { "Start-Sleep 12\r" } else { "sleep 12\r" };
    let interrupts = |secrets: &Mutex<Secrets>, p: &mut Pane, log: &mut Vec<String>, (line, want): &(String, String)| {
        p.input(long.as_bytes());
        settle(secrets, p, log, 2000);
        p.input(b"\x03");
        settle(secrets, p, log, 1000);
        let soon = answers(secrets, p, log, line, want, 4);
        if !soon {
            assert!(answers(secrets, p, log, "", want, 20), "LIVE the shell never came back");
        }
        soon
    };
    let before_interrupts = interrupts(&secrets, &mut p, &mut log, &sum("BEFORE", 6));
    println!("LIVE Ctrl+C interrupts before it2ssh: {before_interrupts}");
    assert!(windows || before_interrupts, "LIVE Ctrl+C before it2ssh");
    // A plain ssh of the person's own, which End Connection leaves.
    let bystander = !windows && !dropped;
    if bystander {
        let ssh = std::env::var("SSH").unwrap_or_else(|_| "ssh".into());
        let (line, want) = sum("PLAIN", 2);
        p.input(format!("'{ssh}' {args} sleep 300 </dev/null >/dev/null 2>&1 & PLAIN=$!\r").as_bytes());
        assert!(answers(&secrets, &mut p, &mut log, &line, &want, 30), "LIVE the bystander");
        assert!(connection(root).is_empty(), "LIVE a plain ssh is not it2ssh's");
    }
    let call = if powershell { format!("& '{it2ssh}' {args}\r") } else { format!("\"{it2ssh}\" {args}\r") };
    p.input(call.as_bytes());
    let expect = if dropped { 1 } else { 2 };
    let end = Instant::now() + Duration::from_secs(60);
    while connection(root).len() < expect || (bound && !log.iter().any(|l| l.starts_with("announce: "))) {
        assert!(Instant::now() < end, "LIVE no it2ssh: {log:?} {}\n{}", connection(root).len(), p.screen().all_text().trim_end());
        settle(&secrets, &mut p, &mut log, 100);
    }
    settle(&secrets, &mut p, &mut log, 6000);
    println!("LIVE {log:?}");
    // Stuck: neither typing nor Ctrl+C gets the shell back. With ssh gone, it2ssh's own wait
    // takes ^C or a blank line as its answer, so only typing is tried there.
    if !dropped {
        p.input(b"\x03");
    }
    let (line, want) = sum("STUCK", 3);
    assert!(!answers(&secrets, &mut p, &mut log, &line, &want, 3), "LIVE the session still answered");
    let before = connection(root);
    println!("LIVE connection processes before: {}", before.len());
    // The bash it2ssh waiting for its answer is two: itself and the subshell that reads.
    assert!(before.len() >= expect, "LIVE Ctrl+C ended it: {}", p.screen().all_text());
    let ended = crate::app::ssh_app::end_it2ssh_connection(root);
    assert_eq!(ended, before, "LIVE");
    settle(&secrets, &mut p, &mut log, 2000);
    assert!(connection(root).is_empty(), "LIVE still running");
    if dropped && it2ssh.ends_with("resources/ssh/it2ssh") {
        // The bash it2ssh leaves its `dd` reading, neither it2ssh nor ssh (as iTerm2): it takes
        // the next byte typed.
        p.input(b" ");
        settle(&secrets, &mut p, &mut log, 500);
    }
    let (line, want) = sum("BACK", 40);
    assert!(answers(&secrets, &mut p, &mut log, &line, &want, 20), "LIVE no shell: {}", p.screen().all_text());
    let typed = line.trim_end();
    let shown = p.screen().all_text();
    assert!(shown.contains(typed), "LIVE no echo of {typed:?}: {shown}");
    if !windows {
        assert!(answers(&secrets, &mut p, &mut log, "stty -a | tr ' ;' '\\n\\n' | grep -xE -- '-?(echo|isig|icanon)' | sort | tr '\\n' ' '; echo\r", "echo icanon isig", 10), "LIVE modes: {}", p.screen().all_text());
    }
    let after = interrupts(&secrets, &mut p, &mut log, &sum("AFTER", 5));
    assert_eq!(after, before_interrupts, "LIVE Ctrl+C: {}", p.screen().all_text());
    if bystander {
        assert!(answers(&secrets, &mut p, &mut log, "kill $PLAIN && echo LEFT-$((8+1))\r", "LEFT-9", 10), "LIVE the plain ssh was ended");
    }
    println!("LIVE screen:\n{}", p.screen().all_text().trim_end());
    let announced = log.iter().filter(|l| l.starts_with("announce: ")).count();
    assert_eq!(announced, usize::from(bound), "LIVE {log:?}");
    println!("LIVE PASS ended {} processes, announced {announced}", ended.len());
    p.input(b"exit\r");
    settle(&secrets, &mut p, &mut log, 500);
}
