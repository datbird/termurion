//! tmux control mode's first exchange (iTerm2's kickOffTmuxForRestoration and the
//! TmuxController replies it starts): the phony command, the option and UTF-8 checks, the
//! default terminal, the key list, and the version, read from `#{version}` or bracketed by
//! commands that fail in older versions.

use std::time::{Duration, Instant};

use crate::tmux_gateway::{Flags, Gateway, Tag};

/// Each handshake question; its reply comes back under `tag(ask)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Phony,
    Ping,
    AggressiveResize,
    Status,
    Utf8,
    DefaultTerminal,
    ListKeys,
    CopyMode,
    Version,
    Probe23,
    Probe22,
    Probe21,
    Probe18,
    ServerPid,
    SetTitles,
}

const ASKS: [Ask; 15] = [Ask::Phony, Ask::Ping, Ask::AggressiveResize, Ask::Status, Ask::Utf8, Ask::DefaultTerminal, Ask::ListKeys, Ask::CopyMode, Ask::Version, Ask::Probe23, Ask::Probe22, Ask::Probe21, Ask::Probe18, Ask::ServerPid, Ask::SetTitles];

/// Handshake tags sit below this; the rest of the tmux code numbers its own from here.
pub const FIRST_FREE_TAG: Tag = 100;

pub fn tag(ask: Ask) -> Tag {
    ASKS.iter().position(|a| *a == ask).unwrap() as Tag + 1
}

pub fn ask_of(tag: Tag) -> Option<Ask> {
    tag.checked_sub(1).and_then(|i| ASKS.get(i as usize)).copied()
}

/// What `#{version}` says (iTerm2's handleDisplayMessageVersion).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Version {
    /// The version: 2.9a is 2.91, 3.0a is 3.01. `tab_bug`: tmux next-3.4 printed `\t`
    /// in list-windows replies.
    Exact { number: f64, tab_bug: bool },
    /// Empty: the format came in 2.4, so the version is 2.3 or older.
    AtMost(f64),
    /// Not a number, or outside 2.4 to 10: the probes decide.
    Ignored,
}

pub fn parse_version(reply: &str) -> Version {
    match reply {
        "openbsd-7.1" => return parse_version("3.4"),
        "openbsd-6.8" => return parse_version("3.2"),
        "openbsd-6.7" => return parse_version("3.0"),
        "" => return Version::AtMost(2.3),
        _ => {}
    }
    if let Some(n) = reply.strip_prefix("openbsd-") {
        // iTerm2 reports 3.4 and then 3.2 for 7.1 and later; the minimum keeps 3.4.
        let v = if decimal(n).is_some_and(|n| n >= 7.1) { "3.4" } else { "3.2" };
        return parse_version(v);
    }
    let tab_bug = reply == "next-3.4";
    if let Some(rest) = reply.strip_prefix("next-") {
        return match parse_version(rest) {
            Version::Exact { number, .. } => Version::Exact { number, tab_bug },
            v => v,
        };
    }
    let reply = reply.strip_suffix("-rc").unwrap_or(reply);
    match decimal(reply) {
        Some(n) if (2.4..=10.0).contains(&n) => {}
        _ => return Version::Ignored,
    }
    // A letter is a dot release: 2.9a is 2.91 (tmux issue 1712).
    let number = match reply.char_indices().find(|(_, c)| c.is_ascii_lowercase()) {
        None => decimal(reply),
        Some((i, c)) => decimal(&format!("{}{}", &reply[..i], c as u32 - 'a' as u32 + 1)),
    };
    match number {
        Some(number) => Version::Exact { number, tab_bug },
        None => Version::Ignored,
    }
}

/// The leading decimal number of `s`, as NSDecimalNumber reads it (none: NaN).
fn decimal(s: &str) -> Option<f64> {
    let end = s.char_indices().find(|&(i, c)| !(c.is_ascii_digit() || (c == '.' && !s[..i].contains('.')))).map_or(s.len(), |(i, _)| i);
    s[..end].parse().ok()
}

/// Something the handshake needs the session to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// End tmux mode with this alert (title, text).
    Abort(String, String),
    /// The version is known (iTerm2's didGuessVersion).
    VersionKnown,
}

pub const PHONY_WAIT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Handshake {
    pub kicked: bool,
    phony_since: Option<Instant>,
    pub status_bar: bool,
    pub default_terminal: Option<String>,
    /// list-keys, read by the key-binding import (8f).
    pub keys: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
    detected: bool,
    pub known: bool,
    pub tab_bug: bool,
    pub server_pid: Option<u32>,
    /// The server's `#{socket_path}` (tmux 2.2 and later), from the probe's first line.
    pub socket_path: Option<String>,
    pub set_titles: bool,
    /// The server is psmux (native Windows tmux): it answers `phony-command`, which every
    /// tmux refuses as an unknown command.
    pub psmux: bool,
}

/// Whether the tmux server runs on this machine as a process Termurion can see (iTerm2's
/// `didLoadServerPID`: the process behind `#{pid}` is named tmux). `native`: the pid is in this
/// machine's pid space. A Unix tmux server always is; on Windows only psmux is, since the pid
/// of WSL tmux or of tmux over ssh belongs to another pid space and a Windows process with
/// that number would be a stranger. `name` is the file name of the local process with that pid.
pub fn server_is_local(native: bool, pid: Option<u32>, name: Option<&str>) -> bool {
    if !native || pid.is_none() {
        return false;
    }
    let Some(name) = name else { return false };
    let name = name.strip_suffix(" (deleted)").unwrap_or(name);
    let stem = name.rsplit(['\\', '/']).next().unwrap_or(name);
    let stem = stem.strip_suffix(".exe").or_else(|| stem.strip_suffix(".EXE")).unwrap_or(stem).to_ascii_lowercase();
    // psmux installs itself as psmux.exe, pmux.exe and tmux.exe.
    matches!(stem.as_str(), "psmux" | "pmux" | "tmux")
}

/// Whether a tmux pane address is one `session_id_for_tmux_pane` answers (`TmuxPaneLocator.addressIsInRange`):
/// an empty socket path would match a server too old to report one, by pid alone.
pub fn address_in_range(socket_path: &str, server_pid: i64, pane: i64) -> bool {
    !socket_path.is_empty() && server_pid > 0 && server_pid <= i64::from(i32::MAX) && (0..=i64::from(i32::MAX)).contains(&pane)
}

/// Whether a connected server is the one an address names (`servesRequestedServer`): the pid must
/// match, and the socket path too when the server told us its own (tmux before 2.2 has none).
pub fn serves_requested_server(pid: Option<u32>, socket: Option<&str>, req_pid: i64, req_socket: &str) -> bool {
    pid.is_some_and(|p| i64::from(p) == req_pid) && socket.is_none_or(|s| s == req_socket)
}

/// One connected tmux server as `locate_pane` sees it: its pid and socket path, whether it runs on this
/// computer, the SSH conductor origin that owns the gateway (None for local), and the session showing
/// the asked pane (if its gateway has opened it).
pub struct ServerView<'a> {
    pub pid: Option<u32>,
    pub socket: Option<&'a str>,
    pub local: bool,
    pub origin: Option<&'a str>,
    pub shown: Option<u64>,
}

/// `TmuxPaneLocator.session`: the session showing `pane` of the server an address names, or None when no
/// connected server answers to it (the function then answers an empty string).
/// Local requests (`origin == ""`) match only local un-origined servers; remote requests match only
/// gateways belonging to that exact SSH connection (`s.origin == Some(origin)`).
pub fn locate_pane(servers: &[ServerView], socket_path: &str, server_pid: i64, pane: i64, origin: &str) -> Option<u64> {
    if !address_in_range(socket_path, server_pid, pane) {
        return None;
    }
    servers
        .iter()
        .filter(|s| {
            let origin_matches = if origin.is_empty() {
                s.local && s.origin.is_none()
            } else {
                s.origin == Some(origin)
            };
            origin_matches && serves_requested_server(s.pid, s.socket, server_pid, socket_path)
        })
        .find_map(|s| s.shown)
}

/// The name of the foreground job under the gateway pane's shell `pid` (the tmux client, or ssh).
pub fn client_job(pid: Option<u32>) -> Option<String> {
    // The title is argv0's file name: a tmux client's process name reads "tmux: client".
    crate::platform::proc::foreground_job(pid?).map(|j| j.title)
}

/// The file name of the local process `pid`, when this machine has one and it can be read.
pub fn process_name(pid: u32) -> Option<String> {
    crate::platform::proc::process_name(pid)
}

/// Whether `c` is a single-hop local-origin SSH Integration connection targeting loopback
/// (`127.0.0.1`, `::1`, or `localhost` from the local SSH invocation / local `ssh_config`
/// resolution, never remote-supplied hostnames and never `-J` proxy jumps).
pub fn is_vouched_local_loopback(c: &crate::conductor::Conductor) -> bool {
    if c.parent.is_some() || !c.setup.claim.arguments_are_bound() {
        return false;
    }
    let words = crate::ssh_args::shell_words(&c.setup.sshargs);
    if words.iter().any(|w| w == "-J" || w.starts_with("-J")) {
        return false;
    }
    let target = if !c.setup.parsed.hostname.is_empty() {
        c.setup.parsed.hostname.as_str()
    } else {
        c.setup.parsed.host.as_str()
    };
    let host = target.trim().trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

impl Handshake {
    /// The server is local (see `server_is_local`); `name_of` reads a local process's file name and
    /// `client_job` the name of the gateway pane's foreground job.
    pub fn server_local(&self, name_of: &dyn Fn(u32) -> Option<String>, client_job: &dyn Fn() -> Option<String>) -> bool {
        self.server_local_with(false, name_of, client_job)
    }

    /// `server_local` when `local_ssh` reports whether the gateway session is a vouched local
    /// SSH Integration connection (e.g. `it2ssh 127.0.0.1`, `5e01d4fae`).
    pub fn server_local_with(&self, local_ssh: bool, name_of: &dyn Fn(u32) -> Option<String>, client_job: &dyn Fn() -> Option<String>) -> bool {
        self.server_local_on(crate::platform::IS_WINDOWS, local_ssh, name_of, client_job)
    }

    /// `server_local` for a named OS. On Unix the pid alone is not proof (a remote server's pid can
    /// match a local tmux), so the pane's own client must be a local tmux too (or a vouched local
    /// SSH Integration hop): over plain ssh it is ssh. Windows keeps its rule.
    fn server_local_on(&self, windows: bool, local_ssh: bool, name_of: &dyn Fn(u32) -> Option<String>, client_job: &dyn Fn() -> Option<String>) -> bool {
        let name = self.server_pid.and_then(name_of);
        let native = self.psmux || !windows;
        if !server_is_local(native, self.server_pid, name.as_deref()) {
            return false;
        }
        windows || self.psmux || local_ssh || client_job().as_deref().is_some_and(|j| server_is_local(true, Some(1), Some(j)))
    }

    #[cfg(test)]
    pub(crate) fn server_local_on_for_test(
        &self,
        windows: bool,
        local_ssh: bool,
        name_of: &dyn Fn(u32) -> Option<String>,
        client_job: &dyn Fn() -> Option<String>,
    ) -> bool {
        self.server_local_on(windows, local_ssh, name_of, client_job)
    }

    /// The kick-off, in iTerm2's order; the phony command must be first.
    pub fn kick_off(&mut self, gw: &mut Gateway, now: Instant) {
        if self.kicked {
            return;
        }
        self.kicked = true;
        let t = Flags { tolerate: true, ..Default::default() };
        self.phony_since = Some(now);
        gw.send("phony-command", Some(tag(Ask::Phony)), t);
        gw.send("refresh-client -fpause-after=0,wait-exit", Some(tag(Ask::Ping)), t);
        gw.send("show-window-options -g aggressive-resize", Some(tag(Ask::AggressiveResize)), Flags::default());
        gw.send("show-option -g -v status", Some(tag(Ask::Status)), Flags::default());
        gw.send("list-sessions -F \"\t\"", Some(tag(Ask::Utf8)), t);
        gw.send("show-options -v -s default-terminal", Some(tag(Ask::DefaultTerminal)), t);
        gw.send("list-keys", Some(tag(Ask::ListKeys)), Flags::default());
        gw.send("copy-mode -q", None, t);
        // Each probe is its own list, as iTerm2 sends them.
        for (cmd, ask) in [
            ("display-message -p \"#{version}\"", Ask::Version),
            ("show-window-options pane-border-format", Ask::Probe23),
            ("list-windows -F \"#{socket_path}\"", Ask::Probe22),
            ("list-windows -F \"#{pid}\"", Ask::Probe21),
            ("show-options -g message-style", Ask::Probe18),
        ] {
            gw.send_list(vec![(cmd.into(), Some(tag(ask)), t)], false);
        }
    }

    /// The phony command is still unanswered after five seconds: "Slow tmux Response", once.
    pub fn phony_slow(&mut self, now: Instant) -> bool {
        if self.phony_since.is_some_and(|t| now.saturating_duration_since(t) >= PHONY_WAIT) {
            self.phony_since = None;
            return true;
        }
        false
    }

    /// When the phony command's wait runs out, while it is unanswered.
    pub fn phony_due(&self) -> Option<Instant> {
        self.phony_since.map(|t| t + PHONY_WAIT)
    }

    /// A reply to one of the handshake's commands (`None`: it failed).
    pub fn reply(&mut self, ask: Ask, text: Option<&str>, gw: &mut Gateway) -> Vec<Step> {
        let mut steps = Vec::new();
        if ask == Ask::Probe22 {
            self.socket_path = text.and_then(|t| t.lines().next()).map(|l| l.trim().to_string()).filter(|l| !l.is_empty());
        }
        match ask {
            Ask::Phony => {
                self.phony_since = None;
                if text.is_some() {
                    self.psmux = true;
                    gw.psmux = true;
                }
            }
            Ask::Ping | Ask::CopyMode => {}
            Ask::AggressiveResize => {
                for line in text.unwrap_or("").split('\n') {
                    if let [option, value] = line.split(' ').collect::<Vec<_>>()[..]
                        && option == "aggressive-resize" && value == "on" {
                            steps.push(Step::Abort(
                                "Unsupported tmux option".into(),
                                "The \u{201c}aggressive-resize\u{201d} option is turned on in tmux. It is not compatible with the Termurion-tmux integration. Please disable it and try again.".into(),
                            ));
                            return steps;
                        }
                }
            }
            Ask::Status => self.status_bar = text == Some("on"),
            Ask::Utf8 => {
                if text.is_some_and(|t| t.contains('_')) {
                    steps.push(Step::Abort(
                        "UTF-8 Mode Not Detected".into(),
                        "tmux needs a UTF-8 locale and this session has none. Set LANG to a UTF-8 locale such as en_US.UTF-8 (the profile's locale setting does this, and an inherited LC_ALL or LC_CTYPE must not say otherwise), or pass -u to tmux.".into(),
                    ));
                }
            }
            Ask::DefaultTerminal => {
                if let Some(t) = text.filter(|t| !t.is_empty()) {
                    self.default_terminal = Some(t.into());
                }
            }
            Ask::ListKeys => self.keys = text.unwrap_or("").into(),
            Ask::Version => match parse_version(text.unwrap_or("")) {
                // A failed reply reads as empty, as iTerm2's nil string does.
                Version::AtMost(n) => self.lower_max(n),
                Version::Ignored => {}
                Version::Exact { number, tab_bug } => {
                    self.tab_bug |= tab_bug;
                    self.raise_min(number, gw);
                    self.detected = true;
                    self.version_known(gw, &mut steps);
                }
            },
            Ask::ServerPid => self.server_pid = text.and_then(|t| t.trim().parse().ok()).filter(|p| *p > 0),
            Ask::SetTitles => self.set_titles = text == Some("on"),
            _ if self.detected => {}
            Ask::Probe23 => match text {
                None => self.lower_max(2.2),
                Some(_) => self.raise_min(2.3, gw),
            },
            Ask::Probe22 => match text.filter(|t| !t.trim().is_empty()) {
                None => self.lower_max(2.1),
                Some(_) => self.raise_min(2.2, gw),
            },
            Ask::Probe21 => match text.filter(|t| !t.is_empty()) {
                None => self.lower_max(2.0),
                Some(_) => self.raise_min(2.1, gw),
            },
            Ask::Probe18 => {
                match text {
                    Some(_) => self.raise_min(1.9, gw),
                    None => self.lower_max(1.8),
                }
                // The oldest version iTerm2 supports: the version is as known as it gets.
                self.version_known(gw, &mut steps);
            }
        }
        steps
    }

    pub fn at_least(&self, v: f64) -> bool {
        self.min.is_some_and(|m| m >= v)
    }

    fn raise_min(&mut self, v: f64, gw: &mut Gateway) {
        if self.min.is_none_or(|m| m < v) {
            self.min = Some(v);
        }
        gw.v3_2 = self.at_least(3.2);
    }

    fn lower_max(&mut self, v: f64) {
        if self.max.is_none_or(|m| m > v) {
            self.max = Some(v);
        }
    }

    /// iTerm2's didGuessVersion, less pause mode (milestone 8d): the server's pid (2.1+)
    /// and set-titles (2.9+).
    fn version_known(&mut self, gw: &mut Gateway, steps: &mut Vec<Step>) {
        if self.min.unwrap_or(0.0) >= 2.1 {
            gw.send("display-message -p \"#{pid}\"", Some(tag(Ask::ServerPid)), Flags::default());
        }
        if self.at_least(2.9) {
            gw.send_list(vec![("show-options -v -g set-titles".into(), Some(tag(Ask::SetTitles)), Flags::default())], false);
        }
        self.known = true;
        steps.push(Step::VersionKnown);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmux_gateway::Event;

    #[test]
    fn versions_follow_iterm2() {
        let exact = |n| Version::Exact { number: n, tab_bug: false };
        assert_eq!(parse_version("3.4"), exact(3.4));
        assert_eq!(parse_version("3.0a"), exact(3.01));
        assert_eq!(parse_version("2.9a"), exact(2.91));
        assert_eq!(parse_version("3.5-rc"), exact(3.5));
        assert_eq!(parse_version("next-3.4"), Version::Exact { number: 3.4, tab_bug: true });
        assert_eq!(parse_version("next-3.5"), exact(3.5));
        assert_eq!(parse_version("openbsd-7.1"), exact(3.4));
        assert_eq!(parse_version("openbsd-7.4"), exact(3.4));
        assert_eq!(parse_version("openbsd-6.9"), exact(3.2));
        assert_eq!(parse_version("openbsd-6.8"), exact(3.2));
        assert_eq!(parse_version("openbsd-6.7"), exact(3.0));
        assert_eq!(parse_version(""), Version::AtMost(2.3));
        assert_eq!(parse_version("master"), Version::Ignored);
        assert_eq!(parse_version("1.8"), Version::Ignored);
        assert_eq!(parse_version("11.0"), Version::Ignored);
    }

    fn started() -> Gateway {
        let mut g = Gateway::new("\r");
        for l in ["%begin 1 1 0", "%end 1 1 0", "%session-changed $0 main"] {
            g.line(l.as_bytes());
        }
        g
    }

    /// Answers the next queued command with `reply` (None: an error).
    fn answer(g: &mut Gateway, n: u32, reply: Option<&str>) -> Vec<Event> {
        let mut ev = g.line(format!("%begin {n} {n} 1").as_bytes());
        if let Some(r) = reply {
            for l in r.split('\n') {
                ev.extend(g.line(l.as_bytes()));
            }
        }
        let end = if reply.is_some() { "end" } else { "error" };
        ev.extend(g.line(format!("%{end} {n} {n} 1").as_bytes()));
        ev
    }

    fn reply_of(ev: &[Event]) -> Option<(Tag, Option<String>)> {
        ev.iter().find_map(|e| if let Event::Reply { tag, ok, text, .. } = e { Some((*tag, ok.then(|| text.clone()))) } else { None })
    }

    #[test]
    fn handshake_checks_options() {
        let mut g = started();
        let mut h = Handshake::default();
        let t0 = Instant::now();
        h.kick_off(&mut g, t0);
        h.kick_off(&mut g, t0);
        let sent = String::from_utf8(g.take_writes()).unwrap();
        let lines: Vec<&str> = sent.split('\r').filter(|l| !l.is_empty()).collect();
        assert_eq!(
            lines,
            [
                "phony-command",
                "refresh-client -fpause-after=0,wait-exit",
                "show-window-options -g aggressive-resize",
                "show-option -g -v status",
                "list-sessions -F \"\t\"",
                "show-options -v -s default-terminal",
                "list-keys",
                "copy-mode -q",
                "display-message -p \"#{version}\"",
                "show-window-options pane-border-format",
                "list-windows -F \"#{socket_path}\"",
                "list-windows -F \"#{pid}\"",
                "show-options -g message-style",
            ],
            "once, phony first"
        );
        assert_eq!(h.phony_due(), Some(t0 + PHONY_WAIT));
        assert!(!h.phony_slow(t0 + Duration::from_secs(4)));
        assert!(h.phony_slow(t0 + PHONY_WAIT));
        assert!(!h.phony_slow(t0 + PHONY_WAIT * 2), "warned once");
        assert_eq!(h.phony_due(), None);

        let mut steps = Vec::new();
        let replies = [Some(""), Some(""), Some("aggressive-resize off"), Some("on"), Some("\t"), Some("tmux-256color"), Some("bind-key -T prefix c new-window"), None, Some("3.4")];
        for (i, r) in replies.iter().enumerate() {
            // copy-mode -q has no tag: no reply comes back for it.
            let Some((t, text)) = reply_of(&answer(&mut g, i as u32 + 10, *r)) else { continue };
            if let Some(ask) = ask_of(t) {
                steps.extend(h.reply(ask, text.as_deref(), &mut g));
            }
        }
        assert!(steps.is_empty() || steps == [Step::VersionKnown], "{steps:?}");
        assert!(h.status_bar);
        assert_eq!(h.default_terminal.as_deref(), Some("tmux-256color"));
        assert_eq!(h.keys, "bind-key -T prefix c new-window");
        assert_eq!((h.min, h.known), (Some(3.4), true));
        assert!(g.v3_2);
        let follow = String::from_utf8(g.take_writes()).unwrap();
        assert_eq!(follow, "display-message -p \"#{pid}\"\rshow-options -v -g set-titles\r");
        h.reply(Ask::ServerPid, Some("4242"), &mut g);
        h.reply(Ask::SetTitles, Some("on"), &mut g);
        assert_eq!((h.server_pid, h.set_titles), (Some(4242), true), "known versions still read these");
        // Probes after an exact version change nothing.
        assert!(h.reply(Ask::Probe18, None, &mut g).is_empty());
        assert_eq!(h.max, None);

        let mut h = Handshake::default();
        let mut g = started();
        let bad = h.reply(Ask::AggressiveResize, Some("aggressive-resize on"), &mut g);
        assert!(matches!(&bad[..], [Step::Abort(t, m)] if t == "Unsupported tmux option" && m.contains("\u{201c}aggressive-resize\u{201d} option is turned on")));
        let bad = h.reply(Ask::Utf8, Some("_"), &mut g);
        assert!(matches!(&bad[..], [Step::Abort(t, _)] if t == "UTF-8 Mode Not Detected"));
    }

    #[test]
    fn psmux_is_the_server_that_accepts_the_phony_command() {
        let mut g = started();
        let mut h = Handshake::default();
        assert!(h.reply(Ask::Phony, None, &mut g).is_empty(), "tmux: an unknown command");
        assert!(!h.psmux && !g.psmux);
        h.reply(Ask::Phony, Some(""), &mut g);
        assert!(h.psmux && g.psmux, "psmux: it succeeds");
        // psmux says 3.3.8 for its version, which reads as tmux 3.3.
        assert_eq!(parse_version("3.3.8"), Version::Exact { number: 3.3, tab_bug: false });
    }

    /// iTerm2 calls a server local when the process behind `#{pid}` is named tmux. Here only
    /// psmux can be: a WSL or ssh server's pid is not a Windows process.
    #[test]
    fn only_a_psmux_process_is_a_local_server() {
        assert!(server_is_local(true, Some(10), Some("psmux.exe")));
        assert!(server_is_local(true, Some(10), Some("tmux.exe")));
        assert!(server_is_local(true, Some(10), Some("PMUX.EXE")));
        assert!(server_is_local(true, Some(10), Some("C:\\Tools\\psmux.exe")));
        assert!(!server_is_local(true, Some(10), Some("notepad.exe")), "a stranger with that pid");
        assert!(!server_is_local(true, Some(10), None), "no such process here");
        assert!(!server_is_local(true, None, Some("psmux.exe")), "no pid");
        assert!(!server_is_local(false, Some(10), Some("tmux.exe")), "a WSL or ssh server is never local, whatever Windows has at that pid");
        let mut g = started();
        let mut h = Handshake::default();
        h.reply(Ask::Phony, Some(""), &mut g);
        h.reply(Ask::ServerPid, Some("4242"), &mut g);
        assert!(h.server_local(&|pid| (pid == 4242).then(|| "psmux.exe".to_string()), &|| None));
        assert!(!h.server_local(&|_| None, &|| None));
    }

    /// A Unix tmux server runs in this machine's pid space (iTerm2's `didLoadServerPID`): the
    /// process behind its pid, named tmux, makes it local with no psmux in sight.
    #[test]
    fn a_unix_tmux_server_is_local() {
        assert!(server_is_local(true, Some(42), Some("tmux")));
        assert!(!server_is_local(true, Some(42), Some("bash")));
        assert!(!server_is_local(true, None, Some("tmux")));
        let mut g = started();
        let mut h = Handshake::default();
        h.reply(Ask::ServerPid, Some("42"), &mut g);
        assert!(!h.psmux);
        let tmux = |_: u32| Some("tmux".to_string());
        // Unix: the pid names a local tmux and the pane's job is a local tmux client.
        assert!(h.server_local_on(false, false, &tmux, &|| Some("tmux".into())));
        assert!(!h.server_local_on(false, false, &|_| Some("bash".into()), &|| Some("tmux".into())));
        // Over plain ssh or a non-loopback SSH Integration target, the pane's job is ssh even when
        // the remote pid matches a local tmux; only a vouched single-hop loopback connection is local.
        assert!(!h.server_local_on(false, false, &tmux, &|| Some("ssh".into())), "a remote server whose pid matches a local tmux");
        assert!(h.server_local_on(false, true, &tmux, &|| Some("ssh".into())), "it2ssh 127.0.0.1 with local tmux server");
        assert!(!h.server_local_on(false, false, &tmux, &|| None), "no job known");

        let mk_cond = |sshargs: &str, local_origin: bool, parent: Option<Box<crate::conductor::Conductor>>| {
            let setup = crate::conductor::Setup {
                sshargs: sshargs.into(),
                bool_args: "46AaCf".into(),
                parsed: crate::ssh_args::parse(sshargs, "46AaCf", &crate::ssh_args::NoConfig),
                claim: if local_origin { crate::ssh_secret::Claim::ClaimedWithBoundArguments } else { crate::ssh_secret::Claim::Invalid },
                ..crate::conductor::Setup::default()
            };
            crate::conductor::Conductor::new(setup, parent, "P")
        };
        let remote_hop = mk_cond("remote.example", true, None);
        assert!(!is_vouched_local_loopback(&remote_hop), "it2ssh <remote-host> with local_origin must NOT bypass client_job");
        assert!(!h.server_local_on(false, is_vouched_local_loopback(&remote_hop), &tmux, &|| Some("ssh".into())));
        let loopback_ip = mk_cond("127.0.0.1", true, None);
        assert!(is_vouched_local_loopback(&loopback_ip));
        assert!(h.server_local_on(false, is_vouched_local_loopback(&loopback_ip), &tmux, &|| Some("ssh".into())));
        let loopback_name = mk_cond("localhost", true, None);
        assert!(is_vouched_local_loopback(&loopback_name));
        let loopback_v6 = mk_cond("::1", true, None);
        assert!(is_vouched_local_loopback(&loopback_v6));
        let unvouched = mk_cond("127.0.0.1", false, None);
        assert!(!is_vouched_local_loopback(&unvouched));
        let multi_hop = mk_cond("127.0.0.1", true, Some(Box::new(mk_cond("bastion", true, None))));
        assert!(!is_vouched_local_loopback(&multi_hop), "multi-hop jump to 127.0.0.1 is on the bastion, not here");
        let proxy_jump = mk_cond("-J bastion 127.0.0.1", true, None);
        assert!(!is_vouched_local_loopback(&proxy_jump), "-J targets remote loopback");
        // Windows keeps the psmux rule: a non-psmux server is never local, the job is not asked.
        assert!(!h.server_local_on(true, false, &tmux, &|| Some("tmux".into())));
        let mut ps = Handshake::default();
        ps.reply(Ask::Phony, Some(""), &mut g);
        ps.reply(Ask::ServerPid, Some("42"), &mut g);
        assert!(ps.server_local_on(true, false, &|_| Some("psmux.exe".into()), &|| None));
        assert!(server_is_local(true, Some(42), Some("/usr/bin/tmux (deleted)")), "a replaced binary still reads as tmux");
        assert!(process_name(std::process::id()).is_some_and(|n| !n.contains(['/', '\\'])), "the file name, from the platform");
    }

    #[test]
    fn a_pane_address_finds_its_session() {
        let v = |pid, socket, local, shown| ServerView { pid, socket, local, origin: None, shown };
        let vo = |pid, socket, origin, shown| ServerView { pid, socket, local: false, origin: Some(origin), shown };
        let servers = [v(Some(7), Some("/tmp/s/a"), true, None), v(Some(42), Some("/tmp/s/b"), true, Some(9)), v(Some(42), None, true, Some(10))];
        // The server's pid and socket path match: the session showing the pane.
        assert_eq!(locate_pane(&servers, "/tmp/s/b", 42, 3, ""), Some(9));
        assert_eq!(locate_pane(&servers, "/tmp/s/zzz", 42, 3, ""), Some(10), "a server too old to report its socket path matches on pid alone");
        assert_eq!(locate_pane(&servers[..2], "/tmp/s/zzz", 42, 3, ""), None, "wrong socket path");
        assert_eq!(locate_pane(&servers, "/tmp/s/b", 43, 3, ""), None, "wrong pid");
        assert_eq!(locate_pane(&servers[..1], "/tmp/s/a", 7, 0, ""), None, "the server shows no such pane");
        assert_eq!(locate_pane(&[], "/tmp/s/a", 7, 0, ""), None);
        // A server over ssh, an unmatched origin, and an address out of range answer nothing.
        assert_eq!(locate_pane(&[v(Some(42), Some("/tmp/s/b"), false, Some(9))], "/tmp/s/b", 42, 3, ""), None);
        assert_eq!(locate_pane(&servers, "/tmp/s/b", 42, 3, "conductor-1"), None);
        // Matching SSH conductor origin resolves; another conductor's origin does not.
        let remote = [vo(Some(42), Some("/tmp/s/b"), "conductor-1", Some(12))];
        assert_eq!(locate_pane(&remote, "/tmp/s/b", 42, 3, "conductor-1"), Some(12));
        assert_eq!(locate_pane(&remote, "/tmp/s/b", 42, 3, "conductor-2"), None);
        assert_eq!(locate_pane(&remote, "/tmp/s/b", 42, 3, ""), None);
        assert_eq!(locate_pane(&servers, "", 42, 3, ""), None);
        assert_eq!(locate_pane(&servers, "/tmp/s/b", 0, 3, ""), None);
        assert_eq!(locate_pane(&servers, "/tmp/s/b", 42, -1, ""), None);
        // The handshake keeps the first line of the socket path probe.
        let mut g = started();
        let mut h = Handshake::default();
        h.reply(Ask::Probe22, Some("/tmp/tmux-1000/default\n/tmp/tmux-1000/default"), &mut g);
        assert_eq!(h.socket_path.as_deref(), Some("/tmp/tmux-1000/default"));
        h.reply(Ask::Probe22, None, &mut g);
        assert_eq!(h.socket_path, None);
    }

    #[test]
    fn old_servers_are_bracketed_by_probes() {
        let mut g = started();
        let mut h = Handshake::default();
        assert!(h.reply(Ask::Version, Some(""), &mut g).is_empty());
        assert_eq!(h.max, Some(2.3));
        h.reply(Ask::Probe23, None, &mut g);
        h.reply(Ask::Probe22, Some("/tmp/tmux-1000/default"), &mut g);
        h.reply(Ask::Probe21, Some("42"), &mut g);
        assert_eq!(h.reply(Ask::Probe18, Some("message-style bg=yellow"), &mut g), vec![Step::VersionKnown]);
        assert_eq!((h.min, h.max), (Some(2.2), Some(2.2)));
        assert!(!g.v3_2);
        assert_eq!(g.take_writes(), b"display-message -p \"#{pid}\"\r");
        assert_eq!(ask_of(FIRST_FREE_TAG), None);
    }
}
