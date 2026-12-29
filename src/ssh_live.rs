//! The live SSH Integration check: a real `it2ssh` in a real pty, over ssh to a real host, with
//! the pane's own handshake, hook and conductor. Nothing opens a window. Ignored by default.
//!
//! Run by hand: `scripts/check-unix --linux-only --test ssh_live -- --ignored --nocapture`.
//! `TERMURION_SSH_LIVE_ARGS` holds it2ssh's arguments (ssh options and the host, separated by
//! spaces; the login must work without a prompt). Unset, the check prints `LIVE SKIP` and passes.
//! With `TERMURION_SSH_LIVE_NESTED` set, when that host is this computer, it then runs a second
//! it2ssh inside the framed shell.

use std::time::{Duration, Instant};

use crate::conductor::{Conductor, setup_for_hook};
use crate::conductor_parser::Token;
use crate::pane::Pane;
use crate::screen::Request;
use crate::ssh_hook::Out;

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
fn pump(p: &mut Pane, log: &mut Vec<String>) {
    p.pump();
    let requests = p.own_mut().take_requests();
    for r in requests {
        match r {
            Request::SshWillBegin => p.ssh_will_begin(),
            Request::SshSendConductor(h) => {
                log.push("SendConductor".into());
                p.ssh_send_conductor(&h, false);
            }
            _ => {}
        }
    }
    for out in p.take_ssh() {
        match out {
            Out::Screen(bytes) => p.feed_after_ssh(&bytes),
            Out::Ssh(Token::Init(init), depth) => {
                log.push(format!("hook accepted at depth {depth}"));
                let inject = p.ssh.take_inject(&init.unique_id);
                let setup = setup_for_hook(&init, false, &[], &[], None, inject, &crate::ssh_args::NoConfig);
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
            _ => {}
        }
        p.apply_ssh_effects();
    }
    p.apply_ssh_effects();
}

fn until(p: &mut Pane, log: &mut Vec<String>, what: &str, done: impl Fn(&Pane) -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !done(p) {
        assert!(Instant::now() < end, "LIVE timed out waiting for {what}; {log:?}\n{}", p.screen().all_text().trim_end());
        pump(p, log);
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
    let env = [
        format!("{}={}", crate::util_it2ssh::TRANSPORT_VAR, crate::ssh_transport::label(crate::ssh_transport::CHOSEN)),
        "TERM=xterm-256color".to_string(),
        format!("{ARGS}={args}"),
    ];
    let notify: crate::platform::pty::Notify = std::sync::Arc::new(|| {});
    let api = crate::platform::pty::test_api();
    let mut p = Pane::start(1, &api, &cmdline, None, &env, 200, 2000, notify).expect("a pty");
    p.own_mut().trusted = true;
    let mut log = Vec::new();
    until(&mut p, &mut log, "the hook", |p| p.conductor.is_some());
    until(&mut p, &mut log, "the login", |p| p.ssh.connecting.is_none());
    // What the remote shell has on its command line would end up in this line's output.
    p.input(b"echo LIVE-$((40+2))\r");
    until(&mut p, &mut log, "the shell's answer", |p| p.screen().all_text().lines().any(|l| l.trim() == "LIVE-42"));
    p.input(b"uname -s; readlink -f /bin/sh\r");
    until(&mut p, &mut log, "uname", |p| p.screen().all_text().lines().any(|l| l.trim().starts_with('/') && l.contains("sh")));
    // Typing this long goes to the framer in continuation chunks.
    let long = format!("v={}; echo LEN-${{#v}}\r", "x".repeat(300));
    p.input(long.as_bytes());
    until(&mut p, &mut log, "the long command", |p| p.screen().all_text().lines().any(|l| l.trim() == "LEN-300"));
    // A framer found mid-stream, as when the parser lost sync: the recover request is typed.
    if p.ssh_frames() {
        p.note_ssh_session();
        p.unhook_ssh();
        p.input(b"echo LOST\r");
        // What the framer sent meanwhile is dropped, so only the next command proves it.
        until(&mut p, &mut log, "the recovery", |p| p.ssh_frames() && p.conductor.as_ref().is_some_and(|c| c.line_prefix().is_empty()));
        p.input(b"echo BACK-$((2+3))\r");
        until(&mut p, &mut log, "the recovered shell's answer", |p| p.screen().all_text().lines().any(|l| l.trim() == "BACK-5"));
    }
    let text = p.screen().all_text();
    println!("LIVE {log:?} level {}\nLIVE screen:\n{}", p.ssh_level(), text.trim_end());
    for stray in ["^U", "^C", "\u{15}", "not found", "BEGIN CONDUCTOR"] {
        assert!(!text.contains(stray), "LIVE stray {stray:?}");
    }
    if std::env::var_os("TERMURION_SSH_LIVE_NESTED").is_some() {
        let inner = format!("{} {ARGS}='{args}' {cmdline}\r", env[0]);
        p.input(inner.as_bytes());
        until(&mut p, &mut log, "the nested hook", |p| p.conductor.as_ref().is_some_and(|c| c.depth() == 1));
        until(&mut p, &mut log, "the nested login", |p| p.ssh.connecting.is_none());
        p.input(b"echo NEST-$((1+2))\r");
        until(&mut p, &mut log, "the nested shell's answer", |p| p.screen().all_text().lines().any(|l| l.trim() == "NEST-3"));
        let text = p.screen().all_text();
        println!("LIVE {log:?}\nLIVE nested screen:\n{}", text.trim_end());
        for stray in ["^U", "^C", "\u{15}", "not found", "BEGIN CONDUCTOR"] {
            assert!(!text.contains(stray), "LIVE stray {stray:?}");
        }
        p.input(b"exit\r");
    }
    p.input(b"exit\r");
}
