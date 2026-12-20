//! `it2 session list`, `add-clipping`, `archive-clippings` and `delete-clipping` (milestone 13y1, Task 7, B7;
//! Task 26 of 1.1.16): the verbs of iTerm2's Swift `it2` (`SessionCommand.swift`) that the code review agent
//! and scripts use. They call the app's `iterm2.add_clipping(...)`, `iterm2.archive_clippings()` and
//! `iterm2.delete_clipping(id:)` over the authenticated Python API with the calling session's cookie, so a
//! cookie can only touch its own session's clippings (the hook guard in `api_invoke_function`); no new
//! listener and no new authentication. Every field is bounded here and again by `Clippings::add`.

use serde_json::{Value, json};

use crate::clippings::{MAX_DETAIL, MAX_TITLE, MAX_TYPE};

/// The tmux pane a clippings verb may name instead of a session (`TmuxPaneOptions`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tmux {
    /// The value of `$TMUX`.
    pub tmux: Option<String>,
    /// The value of `$TMUX_PANE`.
    pub pane: Option<String>,
    /// Exit 0 without a message when the pane cannot be resolved.
    pub quiet: bool,
}

/// What `it2 session ...` asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Add { session: Option<String>, tmux: Tmux, kind: String, title: String, detail: String },
    Archive { session: Option<String>, tmux: Tmux },
    Delete { session: Option<String>, tmux: Tmux, id: String },
    List { json: bool, format: Option<String> },
    SetVar { session: Option<String>, tmux: Tmux, peer_name: Option<String>, variable: String, value: String },
}

const USAGE: &str = "Usage: it2 session list [--json] [--format STRING]\n         (--format fills in only the session that runs it2; other sessions show blank)\n       it2 session add-clipping [--session=ID] [--tmux=VALUE --tmux-pane=PANE] [--quiet-if-unresolved] TYPE TITLE DETAIL\n       it2 session archive-clippings [--session=ID] [--tmux=VALUE --tmux-pane=PANE] [--quiet-if-unresolved]\n       it2 session delete-clipping [--session=ID] [--tmux=VALUE --tmux-pane=PANE] [--quiet-if-unresolved] ID\n       it2 session set-var [--session=ID] [--tmux=VALUE --tmux-pane=PANE] [--quiet-if-unresolved] [--peer-name=NAME] VAR VAL";

/// `TmuxPaneOptions.malformedMessage`.
const TMUX_MALFORMED: &str = "Could not parse the tmux pane address. --tmux should be the value of $TMUX (\u{201C}<socket path>,<server pid>,<session id>\u{201D}) and --tmux-pane the value of $TMUX_PANE (\u{201C}%0\u{201D}); both are required together.";

/// A session id as given: after the first colon of a `TERM_SESSION_ID` (`w0t0p0:<id>`), else as it is.
fn session_of(v: &str) -> String {
    crate::cc_status::session_id(Some(v)).unwrap_or_else(|| v.to_string())
}

/// A tmux pane as a process inside it names itself.
#[derive(Debug, PartialEq)]
struct Address {
    socket_path: String,
    server_pid: i32,
    pane: i32,
}

enum Resolution {
    NotRequested,
    Malformed,
    Address(Address),
}

impl Tmux {
    /// Empty strings count as absent; a half-empty pair is malformed (`TmuxPaneOptions.resolution`).
    fn resolution(&self) -> Resolution {
        let (t, p) = (self.tmux.as_deref().unwrap_or(""), self.pane.as_deref().unwrap_or(""));
        if t.is_empty() && p.is_empty() {
            return Resolution::NotRequested;
        }
        let pane = p.strip_prefix('%').and_then(|n| n.parse::<i32>().ok()).filter(|n| *n >= 0);
        match (address_of(t), pane) {
            (Some((socket_path, server_pid)), Some(pane)) => Resolution::Address(Address { socket_path, server_pid, pane }),
            _ => Resolution::Malformed,
        }
    }
}

/// The socket path and pid of a `$TMUX` (`TmuxAddress.server(inTMUX:)`). A socket path may hold commas, so
/// it is everything before the last two fields. The session id is checked, not kept.
fn address_of(tmux: &str) -> Option<(String, i32)> {
    let fields: Vec<&str> = tmux.split(',').collect();
    if fields.len() < 3 {
        return None;
    }
    let path = fields[..fields.len() - 2].join(",");
    let pid: i32 = fields[fields.len() - 2].parse().ok().filter(|p| *p > 0)?;
    let _: i32 = fields[fields.len() - 1].parse().ok().filter(|s| *s >= 0)?;
    (!path.is_empty()).then_some((path, pid))
}

/// Parses the arguments after `it2`. `--session=ID`, `--session ID` and `-s ID` name the session; `--`
/// ends the options.
pub fn parse(args: &[String], _term_session_id: Option<&str>) -> Result<Command, String> {
    let usage = || USAGE.to_string();
    if args.first().map(String::as_str) != Some("session") {
        return Err(usage());
    }
    let verb = args.get(1).map(String::as_str).ok_or_else(usage)?;
    let mut session = None;
    let mut tmux = Tmux::default();
    let (mut json, mut format) = (false, None);
    let mut peer_name: Option<String> = None;
    let mut peer_count = 0usize;
    let (mut has_session_flag, mut has_tmux_flag) = (false, false);
    // Which option family was used, so a verb refuses the other's options.
    let (mut list_opts, mut clip_opts) = (false, false);
    let mut positional: Vec<String> = Vec::new();
    let mut rest = args[2..].iter();
    let mut options = true;
    while let Some(a) = rest.next() {
        if options && a == "--" {
            options = false;
            continue;
        }
        if !options || !a.starts_with('-') || a.len() == 1 {
            positional.push(a.clone());
            continue;
        }
        // `--name=value`, or `--name value` for the options that take one.
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = || inline.clone().or_else(|| rest.next().cloned()).ok_or_else(usage);
        match name {
            "--session" | "-s" => {
                session = Some(session_of(&value()?));
                has_session_flag = true;
                clip_opts = true;
            }
            "--tmux" => {
                tmux.tmux = Some(value()?);
                has_tmux_flag = true;
                clip_opts = true;
            }
            "--tmux-pane" => {
                tmux.pane = Some(value()?);
                has_tmux_flag = true;
                clip_opts = true;
            }
            "--quiet-if-unresolved" if inline.is_none() => {
                tmux.quiet = true;
                clip_opts = true;
            }
            "--peer-name" => {
                peer_name = Some(value()?);
                peer_count += 1;
                clip_opts = true;
            }
            "--json" if inline.is_none() => {
                json = true;
                list_opts = true;
            }
            "--format" => {
                format = Some(value()?);
                list_opts = true;
            }
            _ => return Err(format!("it2: unknown option {}\n{USAGE}", crate::inert_files::shown_name(a))),
        }
    }
    match (verb, positional.as_slice()) {
        ("list", []) if !clip_opts => Ok(Command::List { json, format }),
        ("add-clipping", [kind, title, detail]) if !list_opts && peer_count == 0 => {
            if kind.chars().count() > MAX_TYPE {
                return Err(format!("it2: the type is longer than {MAX_TYPE} characters"));
            }
            if title.chars().count() > MAX_TITLE {
                return Err(format!("it2: the title is longer than {MAX_TITLE} characters"));
            }
            if detail.len() > MAX_DETAIL {
                return Err(format!("it2: the detail is longer than {} KiB", MAX_DETAIL / 1024));
            }
            checked(&tmux)?;
            Ok(Command::Add { session, tmux, kind: kind.clone(), title: title.clone(), detail: detail.clone() })
        }
        ("archive-clippings", []) if !list_opts && peer_count == 0 => {
            checked(&tmux)?;
            Ok(Command::Archive { session, tmux })
        }
        ("delete-clipping", [id]) if !list_opts && peer_count == 0 => {
            checked(&tmux)?;
            Ok(Command::Delete { session, tmux, id: id.clone() })
        }
        ("set-var", [variable, value]) if !list_opts => {
            if peer_count > 1 {
                return Err("it2: --peer-name can be given only once.".to_string());
            }
            checked(&tmux)?;
            if has_session_flag && has_tmux_flag {
                return Err("it2: --session and --tmux cannot be used together.".to_string());
            }
            if !crate::workgroup::BrowserUrlBinding::is_user_variable_path(variable) {
                return Err(format!("it2: {}", crate::builtin_fns::workgroup_member_illegal_name(variable)));
            }
            if peer_name.is_some() {
                if session.as_deref() == Some("active") {
                    return Err("it2: With --peer-name, leave out --session to use the session it2 is running in. \u{201C}active\u{201D} is whichever session has focus, which may be in another workgroup.".to_string());
                }
                if session.as_deref() == Some("all") {
                    return Err("it2: \u{201C}all\u{201D} is not a target for this command; it acts on one session. Name a session ID, or omit --session for the active one.".to_string());
                }
            }
            Ok(Command::SetVar { session, tmux, peer_name, variable: variable.clone(), value: value.clone() })
        }
        _ => Err(usage()),
    }
}

/// A malformed tmux address is a usage error, even beside an explicit `--session` (`validate()`).
fn checked(t: &Tmux) -> Result<(), String> {
    match t.resolution() {
        Resolution::Malformed => Err(format!("it2: {TMUX_MALFORMED}")),
        _ => Ok(()),
    }
}

/// `jsonString`: a JSON string literal, so no text can open an interpolation.
fn q(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

/// Quotes the body of an interpolated string (`\(session.path) "x"`) as a string literal: a bare quote or a
/// trailing backslash in the literal text is escaped, `\(...)` is copied as it is, since quotes in there
/// belong to the embedded expression (`swiftyStringLiteral`).
pub fn swifty_literal(body: &str) -> String {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        Literal,
        Expression,
        ExpressionString,
        ExpressionStringEscape,
    }
    let mut state = State::Literal;
    let mut parens = 0usize;
    let mut stack: Vec<usize> = Vec::new();
    let mut out = String::from("\"");
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match state {
            State::Literal => {
                if c == '\\' {
                    let Some(&next) = chars.get(i) else {
                        out.push_str("\\\\");
                        continue;
                    };
                    i += 1;
                    out.push(c);
                    out.push(next);
                    if next == '(' {
                        parens = 1;
                        state = State::Expression;
                    }
                } else if c == '"' {
                    out.push_str("\\\"");
                } else {
                    out.push(c);
                }
            }
            State::Expression => {
                out.push(c);
                match c {
                    '(' => parens += 1,
                    ')' => {
                        parens = parens.saturating_sub(1);
                        if parens == 0 {
                            match stack.pop() {
                                Some(outer) => {
                                    parens = outer;
                                    state = State::ExpressionString;
                                }
                                None => state = State::Literal,
                            }
                        }
                    }
                    '"' => state = State::ExpressionString,
                    _ => {}
                }
            }
            State::ExpressionString => {
                out.push(c);
                if c == '\\' {
                    state = State::ExpressionStringEscape;
                } else if c == '"' {
                    state = State::Expression;
                }
            }
            State::ExpressionStringEscape => {
                out.push(c);
                if c == '(' {
                    stack.push(parens);
                    parens = 1;
                    state = State::Expression;
                } else {
                    state = State::ExpressionString;
                }
            }
        }
    }
    out.push('"');
    out
}

/// The API takes the value as JSON and ignores one that doesn't parse, so a plain word like a
/// URL becomes a JSON string (`Session.SetVar.jsonValue`).
pub fn json_value(value: &str) -> String {
    if serde_json::from_str::<Value>(value).is_ok() { value.to_string() } else { q(value) }
}

pub fn set_var_invocation(session_id: &str, peer_name: &str, variable: &str, value: &str) -> String {
    format!(
        "iterm2.set_workgroup_member_variable(session_id: {}, name: {}, variable: {}, json_value: {})",
        q(session_id),
        q(peer_name),
        q(variable),
        q(&json_value(value)),
    )
}

/// The invocation the app evaluates for a verb. Strings are JSON-quoted (as `jsonString` does).
pub fn invocation(c: &Command) -> String {
    match c {
        Command::Add { kind, title, detail, .. } => format!("iterm2.add_clipping(type: {}, title: {}, detail: {})", q(kind), q(title), q(detail)),
        Command::Archive { .. } => "iterm2.archive_clippings()".to_string(),
        Command::Delete { id, .. } => format!("iterm2.delete_clipping(id: {})", q(id)),
        Command::List { format, .. } => format.as_deref().map(|f| format!("iterm2.interpolate(string: {})", swifty_literal(f))).unwrap_or_default(),
        Command::SetVar { session, peer_name: Some(peer), variable, value, .. } => set_var_invocation(session.as_deref().unwrap_or(""), peer, variable, value),
        Command::SetVar { .. } => String::new(),
    }
}

/// Why a call failed: the function reported it, or the exchange broke (the app quit, a timeout).
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    Function(String),
    Transport(String),
}

impl Failure {
    pub fn reason(&self) -> &str {
        match self {
            Failure::Function(r) | Failure::Transport(r) => r,
        }
    }
}

/// One session of `session list`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listed {
    pub id: String,
    pub title: String,
    pub cols: i32,
    pub rows: i32,
    pub window_id: String,
    pub tab_id: String,
    pub is_tmux: bool,
}

/// What it2 asks of the app: an invocation in a session's context (or the app's), the session list, and a
/// session's variables.
pub trait It2Api {
    fn invoke(&mut self, session: Option<&str>, invocation: &str) -> Result<Value, Failure>;
    fn list_sessions(&mut self) -> Result<Vec<Listed>, String>;
    /// Each variable's JSON text, in order; None when unset.
    fn variables(&mut self, session: &str, names: &[&str]) -> Result<Vec<Option<String>>, String>;
    /// Sets `(name, json_value)` pairs on `session`.
    fn set_variables(&mut self, session: &str, sets: &[(&str, &str)]) -> Result<(), String>;
}

fn say(err: &mut dyn std::io::Write, text: &str) {
    let _ = writeln!(err, "it2: {}", crate::inert_files::shown_name(text));
}

/// The session a clippings verb acts on. An explicit `--session` wins (and `all` is no target), then a
/// tmux pane, then the caller's own session. Ok(None) is a pane that did not resolve under
/// `--quiet-if-unresolved`. Never falls back to another session: a pane that was asked for and not
/// found fails rather than land on whatever is current.
fn target(session: &Option<String>, tmux: &Tmux, term: Option<&str>, origin: &str, api: &mut dyn It2Api) -> Result<Option<String>, String> {
    if let Some(s) = session.as_deref().filter(|s| !s.is_empty()) {
        if s == "all" {
            return Err("\u{201C}all\u{201D} is not a target for this command; it acts on one session. Name a session ID, or omit --session for the active one.".to_string());
        }
        return Ok(Some(s.to_string()));
    }
    match tmux.resolution() {
        Resolution::NotRequested => crate::cc_status::session_id(term).map(Some).ok_or_else(|| "no session: pass --session or run it inside a Termurion session".to_string()),
        Resolution::Malformed => Err(TMUX_MALFORMED.to_string()),
        Resolution::Address(a) => {
            let call = format!("iterm2.session_id_for_tmux_pane(socket_path: {}, server_pid: {}, pane: {}, origin: {})", q(&a.socket_path), a.server_pid, a.pane, q(origin));
            let missing = match api.invoke(None, &call) {
                Ok(v) => match v.as_str().filter(|s| !s.is_empty()) {
                    Some(id) => return Ok(Some(id.to_string())),
                    None => "No session is showing that tmux pane.".to_string(),
                },
                Err(f) => format!("Tmux pane lookup failed: {}", f.reason()),
            };
            if tmux.quiet { Ok(None) } else { Err(missing) }
        }
    }
}

/// Runs one command: 0, or 1 with one line on `err` (never a cookie).
pub fn run(c: &Command, term_session_id: Option<&str>, api: &mut dyn It2Api, out: &mut dyn std::io::Write, err: &mut dyn std::io::Write) -> i32 {
    run_with_origin(c, term_session_id, "", api, out, err)
}

pub fn run_with_origin(c: &Command, term_session_id: Option<&str>, origin: &str, api: &mut dyn It2Api, out: &mut dyn std::io::Write, err: &mut dyn std::io::Write) -> i32 {
    let result = match c {
        Command::List { json, format } => list(*json, format.as_deref(), term_session_id, api, out, err),
        Command::Add { session, tmux, .. } | Command::Archive { session, tmux } | Command::Delete { session, tmux, .. } => clippings(c, session, tmux, term_session_id, origin, api, out),
        Command::SetVar { session, tmux, peer_name, variable, value } => set_var(session, tmux, peer_name.as_deref(), variable, value, term_session_id, origin, api, out),
    };
    match result {
        Ok(()) => 0,
        Err(reason) => {
            say(err, &reason);
            1
        }
    }
}

/// Executes an `it2` invocation received from a remote host over SSH integration.
pub fn run_remote<A: It2Api + crate::cc_status::Api>(
    args: &[String],
    origin: &str,
    origin_session_id: Option<&str>,
    context: &crate::conductor_it2::IT2ClientContext,
    api: &mut A,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> i32 {
    let env_tmux = || {
        let t = context.environment.get("TMUX").filter(|s| !s.is_empty()).cloned();
        let p = context.environment.get("TMUX_PANE").filter(|s| !s.is_empty()).cloned();
        (t, p)
    };
    let in_tmux = context.environment.get("TMUX").is_some_and(|s| !s.is_empty());
    let remote_term = context.environment.get("TERM_SESSION_ID").map(String::as_str).filter(|s| !s.is_empty());
    let origin_term = origin_session_id
        .filter(|s| !s.is_empty())
        .map(|s| if s.contains(':') { s.to_string() } else { format!("w0t0p0:{s}") });
    match hook_run(args) {
        HookRun::NotHook => {}
        HookRun::Bad => return 0,
        HookRun::Agent(agent) => {
            let stdin = context.stdin.as_deref().map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
            let zellij = context.environment.get("ZELLIJ").map(String::as_str);
            let (t, p) = env_tmux();
            let resolved_tmux = if t.is_some() && p.is_some() {
                let tmux = Tmux { tmux: t, pane: p, quiet: true };
                target(&None, &tmux, None, origin, api).ok().flatten()
            } else {
                None
            };
            let term_owned = resolved_tmux.or_else(|| {
                if in_tmux {
                    None
                } else {
                    origin_term.clone().or_else(|| remote_term.map(str::to_string))
                }
            });
            return handle_agent_hook(agent, term_owned.as_deref(), zellij, &stdin, api, err, &|| crate::cc_status::RunMode::Undetermined);
        }
    }
    let mut cmd = match parse(args, origin_session_id.filter(|s| !s.is_empty())) {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return 2;
        }
    };
    // Supply remote TMUX/TMUX_PANE defaults when neither --session nor --tmux was passed.
    let (t, p) = env_tmux();
    if t.is_some() || p.is_some() {
        match &mut cmd {
            Command::Add { session, tmux, .. }
            | Command::Archive { session, tmux }
            | Command::Delete { session, tmux, .. }
            | Command::SetVar { session, tmux, .. } => {
                if session.is_none() && matches!(tmux.resolution(), Resolution::NotRequested) {
                    tmux.tmux = t;
                    tmux.pane = p;
                }
            }
            Command::List { .. } => {}
        }
    }
    let term = if in_tmux && origin_term.is_none() {
        None
    } else {
        origin_term.as_deref().or(remote_term)
    };
    run_with_origin(&cmd, term, origin, api, out, err)
}

fn set_var(
    session: &Option<String>,
    tmux: &Tmux,
    peer_name: Option<&str>,
    variable: &str,
    value: &str,
    term: Option<&str>,
    origin: &str,
    api: &mut dyn It2Api,
    out: &mut dyn std::io::Write,
) -> Result<(), String> {
    if !crate::workgroup::BrowserUrlBinding::is_user_variable_path(variable) {
        return Err(crate::builtin_fns::workgroup_member_illegal_name(variable));
    }
    if session.as_deref().is_some_and(|s| !s.is_empty()) && !matches!(tmux.resolution(), Resolution::NotRequested) {
        return Err("--session and --tmux cannot be used together.".to_string());
    }
    let Some(peer) = peer_name else {
        let session_id = if session.as_deref() == Some("all") {
            "all".to_string()
        } else {
            let Some(id) = target(session, tmux, term, origin, api)? else { return Ok(()) };
            id
        };
        api.set_variables(&session_id, &[(variable, &json_value(value))])?;
        let _ = writeln!(out, "Set {variable} = {value}");
        return Ok(());
    };
    let explicit = session.as_deref().is_some_and(|s| !s.is_empty()) || !matches!(tmux.resolution(), Resolution::NotRequested);
    let caller = crate::cc_status::session_id(term);
    let seems_in_session = term.is_some_and(|t| !t.is_empty());
    if !explicit && caller.is_none() && seems_in_session {
        return Err("it2 couldn\u{2019}t tell which session it is running in, so it can\u{2019}t find the workgroup member named by --peer-name.".to_string());
    }
    if session.as_deref() == Some("active") {
        return Err("With --peer-name, leave out --session to use the session it2 is running in. \u{201C}active\u{201D} is whichever session has focus, which may be in another workgroup.".to_string());
    }
    let Some(session_id) = target(session, tmux, term, origin, api)? else { return Ok(()) };
    if explicit {
        let allowed = match caller.as_deref() {
            Some(c) => c.eq_ignore_ascii_case(&session_id),
            None => !seems_in_session,
        };
        if !allowed {
            return Err("With --peer-name, --session and --tmux can only name the session it2 is running in, since the peer is looked up in that session\u{2019}s workgroup.".to_string());
        }
    }
    let inv = set_var_invocation(&session_id, peer, variable, value);
    let result = api.invoke(Some(&session_id), &inv).map_err(|f| format!("Couldn\u{2019}t set {variable} on workgroup member {peer}: {}", f.reason()))?;
    let count = |k: &str| result.get(k).and_then(Value::as_i64).unwrap_or(0);
    let (set, failed, pending) = (count("set"), count("failed"), count("pending"));
    if set > 0 {
        let _ = writeln!(out, "Set {variable} = {value} on {set} workgroup member{} named {peer}", if set == 1 { "" } else { "s" });
    }
    if pending > 0 {
        let _ = writeln!(out, "The workgroup member named {peer} hasn\u{2019}t started yet. It gets {variable} = {value} when it does.");
    }
    if failed > 0 {
        return Err(format!("Couldn\u{2019}t set {variable} on {failed} workgroup member{} named {peer}", if failed == 1 { "" } else { "s" }));
    }
    Ok(())
}

fn clippings(c: &Command, session: &Option<String>, tmux: &Tmux, term: Option<&str>, origin: &str, api: &mut dyn It2Api, out: &mut dyn std::io::Write) -> Result<(), String> {
    let Some(session) = target(session, tmux, term, origin, api)? else { return Ok(()) };
    let failure = match c {
        Command::Add { .. } => "Add clipping failed",
        Command::Archive { .. } => "Archive clippings failed",
        _ => "Delete clipping failed",
    };
    let answer = api.invoke(Some(&session), &invocation(c)).map_err(|f| format!("{failure}: {}", f.reason()))?;
    // `add_clipping` answers the new clipping's ID.
    if matches!(c, Command::Add { .. })
        && let Some(id) = answer.as_str().filter(|s| !s.is_empty())
    {
        let _ = writeln!(out, "{id}");
    }
    Ok(())
}

/// The text of a JSON-encoded string value; empty for anything else.
fn plain(json: Option<&str>) -> String {
    json.and_then(|j| serde_json::from_str::<Value>(j).ok()).and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

fn list(as_json: bool, format: Option<&str>, term: Option<&str>, api: &mut dyn It2Api, out: &mut dyn std::io::Write, err: &mut dyn std::io::Write) -> Result<(), String> {
    let sessions = api.list_sessions()?;
    let formatted = match format {
        Some(f) => Some(format_all(f, &sessions, term, api, err)?),
        None => None,
    };
    // A formatted line replaces the columns.
    if let (Some(lines), false) = (&formatted, as_json) {
        for l in lines {
            let _ = writeln!(out, "{l}");
        }
        return Ok(());
    }
    let mut rows = Vec::new();
    for (i, s) in sessions.iter().enumerate() {
        let vars = api.variables(&s.id, &["session.name", "session.tty"]).unwrap_or_default();
        let (name, tty) = (plain(vars.first().and_then(|v| v.as_deref())), plain(vars.get(1).and_then(|v| v.as_deref())));
        let mut entry = json!({"id": s.id, "name": name, "title": s.title, "tty": tty, "cols": s.cols, "rows": s.rows, "window_id": s.window_id, "tab_id": s.tab_id, "is_tmux": s.is_tmux});
        if let Some(lines) = &formatted {
            entry["formatted"] = Value::String(lines[i].clone());
        }
        rows.push(entry);
    }
    if as_json {
        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&rows).unwrap_or_default());
    } else {
        for r in &rows {
            let t = |k: &str| r[k].as_str().unwrap_or_default().to_string();
            let _ = writeln!(out, "{}\t{}\t{}\t{}x{}\t{}", t("id"), t("name"), t("title"), r["cols"], r["rows"], t("tty"));
        }
    }
    Ok(())
}

/// The `--format` string evaluated in each session's context, in order. An app without
/// `iterm2.interpolate` fails the probe, so nothing is evaluated. Past that, a session whose evaluation
/// the function reports failing gets an empty string and each distinct reason is noted once on stderr;
/// when every session fails the format itself is at fault, so that is an error. A failure of the exchange
/// (the app quit mid-listing) is an error, not a blank for the remaining sessions.
fn format_all(format: &str, sessions: &[Listed], term: Option<&str>, api: &mut dyn It2Api, err: &mut dyn std::io::Write) -> Result<Vec<String>, String> {
    // The probe runs in a session: a hook connection may only act on its own session.
    let own = crate::cc_status::session_id(term);
    let probe = sessions.iter().find(|s| Some(&s.id) == own.as_ref()).or(sessions.first());
    if let Some(p) = probe {
        api.invoke(Some(&p.id), "iterm2.interpolate(string: \"\")").map_err(|f| match f {
            // A stale TERM_SESSION_ID can land the probe on a session this cookie does not own: say so.
            Failure::Function(r) if r == crate::cc_status::DROPPED => format!("Could not evaluate --format: {r}"),
            f => format!("This version of Termurion doesn\u{2019}t support --format: {}", f.reason()),
        })?;
    }
    let call = format!("iterm2.interpolate(string: {})", swifty_literal(format));
    let mut values = Vec::new();
    let mut failures: Vec<(String, String)> = Vec::new();
    for s in sessions {
        match api.invoke(Some(&s.id), &call) {
            Ok(v) => values.push(v.as_str().unwrap_or_default().to_string()),
            Err(Failure::Function(reason)) => {
                failures.push((s.id.clone(), format!("Could not evaluate --format: {reason}")));
                values.push(String::new());
            }
            Err(Failure::Transport(reason)) => return Err(format!("Could not evaluate --format: {reason}")),
        }
    }
    if let Some((_, first)) = failures.first()
        && failures.len() == sessions.len()
    {
        return Err(first.clone());
    }
    let mut reported: Vec<&str> = Vec::new();
    for (id, reason) in &failures {
        if !reported.contains(&reason.as_str()) {
            reported.push(reason);
            say(err, &format!("{reason} (session {id})"));
        }
    }
    Ok(values)
}

/// What `it2 handle-agent-hook [--agent claude|codex]` asks for (iTerm2 911c38938): the hook an agent
/// runs on every event, the same code as `cc-status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookRun {
    /// Not the hook command.
    NotHook,
    /// The hook command with options it does not understand: it still does nothing and exits 0.
    Bad,
    Agent(crate::cc_status::Agent),
}

/// Reads the hook command's arguments.
pub fn hook_run(args: &[String]) -> HookRun {
    if args.first().map(String::as_str) != Some(HOOK_COMMAND) {
        return HookRun::NotHook;
    }
    let mut agent = crate::cc_status::Agent::Claude;
    let mut rest = args[1..].iter();
    while let Some(a) = rest.next() {
        let value = match a.as_str() {
            "--agent" => rest.next().map(String::as_str),
            other => other.strip_prefix("--agent="),
        };
        match value.and_then(crate::cc_status::Agent::parse) {
            Some(parsed) => agent = parsed,
            None => return HookRun::Bad,
        }
    }
    HookRun::Agent(agent)
}

/// The agent hook's command name. It always exits 0: it is installed in the agent's
/// user-level settings, so it also runs where there is no Termurion to report to, and a nonzero
/// status there would show an error on every event, or with 2 block every prompt (iTerm2 2825b1da4).
pub const HOOK_COMMAND: &str = "handle-agent-hook";

/// One run of the hook with what the environment gave it; the same call `cc-status` makes.
pub fn handle_agent_hook(agent: crate::cc_status::Agent, term: Option<&str>, zellij: Option<&str>, stdin: &str, api: &mut dyn crate::cc_status::Api, err: &mut dyn std::io::Write, run_mode: &dyn Fn() -> crate::cc_status::RunMode) -> i32 {
    crate::cc_status::run_agent_hook(agent, term, zellij, stdin, api, err, run_mode)
}

/// The utility: `ITERM2_COOKIE` and `ITERM2_KEY` from the environment authenticate it as the session that
/// started it; one connection of 5 seconds.
pub fn it2(args: &[String], io: &mut crate::util_cli::Io) -> i32 {
    match hook_run(args) {
        HookRun::NotHook => {}
        HookRun::Bad => return 0,
        HookRun::Agent(agent) => {
            use std::io::Read;
            let mut raw = Vec::new();
            let _ = (&mut *io.input).take(16 * 1024 * 1024).read_to_end(&mut raw);
            let stdin = String::from_utf8_lossy(&raw).into_owned();
            let nonempty = |n: &str| (io.env)(n).filter(|v| !v.is_empty());
            let mut api = crate::cc_status::Lazy::new(nonempty("ITERM2_COOKIE"), nonempty("ITERM2_KEY"));
            let (term, zellij) = ((io.env)("TERM_SESSION_ID"), (io.env)("ZELLIJ"));
            return handle_agent_hook(agent, term.as_deref(), zellij.as_deref(), &stdin, &mut api, io.err, &|| crate::cc_status::real_run_mode(agent));
        }
    }
    let cmd = match parse(args, None) {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(io.err, "{e}");
            return 2;
        }
    };
    let nonempty = |n: &str| (io.env)(n).filter(|v| !v.is_empty());
    let (cookie, key, term) = (nonempty("ITERM2_COOKIE"), nonempty("ITERM2_KEY"), nonempty("TERM_SESSION_ID"));
    let mut api = Lazy { cookie, key, client: None };
    run(&cmd, term.as_deref(), &mut api, io.out, io.err)
}

/// Standalone `it2` binary entrypoint.
pub fn real_main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match hook_run(&args) {
        HookRun::NotHook => {}
        HookRun::Bad => return 0,
        HookRun::Agent(agent) => return crate::cc_status::real_main_for(agent),
    }
    let cmd = match parse(&args, None) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let nonempty = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
    let (cookie, key, term) = (nonempty("ITERM2_COOKIE"), nonempty("ITERM2_KEY"), nonempty("TERM_SESSION_ID"));
    let mut api = Lazy { cookie, key, client: None };
    run(&cmd, term.as_deref(), &mut api, &mut std::io::stdout(), &mut std::io::stderr())
}

/// A connection made only when a request is sent.
struct Lazy {
    cookie: Option<String>,
    key: Option<String>,
    client: Option<Result<crate::api_client::Client, String>>,
}

static ENV_COOKIE_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Lazy {
    fn client(&mut self) -> Result<&mut crate::api_client::Client, String> {
        if self.client.is_none() {
            let (cookie, key) = if ENV_COOKIE_REFUSED.load(std::sync::atomic::Ordering::Relaxed) {
                (None, None)
            } else {
                (self.cookie.as_deref(), self.key.as_deref())
            };
            match crate::api_client::Client::connect_retrying_cookie(cookie, key, "it2", std::time::Duration::from_secs(5)) {
                Ok((client, dropped)) => {
                    if dropped {
                        self.cookie = None;
                        self.key = None;
                        ENV_COOKIE_REFUSED.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    self.client = Some(Ok(client));
                }
                Err(e) => self.client = Some(Err(e)),
            }
        }
        self.client.as_mut().unwrap().as_mut().map_err(|e| e.clone())
    }
}

impl It2Api for Lazy {
    fn invoke(&mut self, session: Option<&str>, invocation: &str) -> Result<Value, Failure> {
        match self.client().map_err(Failure::Transport)?.invoke_in(session, invocation) {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(reason)) => Err(Failure::Function(reason)),
            Err(reason) => Err(Failure::Transport(reason)),
        }
    }

    fn list_sessions(&mut self) -> Result<Vec<Listed>, String> {
        use crate::api_proto::pb;
        use pb::client_originated_message::Submessage as Req;
        use pb::server_originated_message::Submessage as Resp;
        let Resp::ListSessionsResponse(r) = self.client()?.round_trip(Req::ListSessionsRequest(pb::ListSessionsRequest {}))? else { return Err("No list sessions response".to_string()) };
        fn walk(node: &pb::SplitTreeNode, visit: &mut dyn FnMut(&pb::SessionSummary)) {
            use pb::split_tree_node::split_tree_link::Child;
            for link in &node.links {
                match &link.child {
                    Some(Child::Session(s)) => visit(s),
                    Some(Child::Node(n)) => walk(n, visit),
                    None => {}
                }
            }
        }
        let mut out = Vec::new();
        for w in &r.windows {
            for t in &w.tabs {
                let is_tmux = t.tmux_window_id.as_deref().is_some_and(|id| id != "-1");
                let mut add = |s: &pb::SessionSummary| {
                    let (cols, rows) = s.grid_size.as_ref().map_or((0, 0), |g| (g.width.unwrap_or(0), g.height.unwrap_or(0)));
                    out.push(Listed { id: s.unique_identifier.clone().unwrap_or_default(), title: s.title.clone().unwrap_or_default(), cols, rows, window_id: w.window_id.clone().unwrap_or_default(), tab_id: t.tab_id.clone().unwrap_or_default(), is_tmux });
                };
                if let Some(root) = &t.root {
                    walk(root, &mut add);
                }
                for f in &t.floating_panes {
                    if let Some(s) = &f.session {
                        add(s);
                    }
                }
            }
        }
        Ok(out)
    }

    fn variables(&mut self, session: &str, names: &[&str]) -> Result<Vec<Option<String>>, String> {
        use crate::api_proto::pb;
        use pb::client_originated_message::Submessage as Req;
        use pb::server_originated_message::Submessage as Resp;
        let request = pb::VariableRequest { set: Vec::new(), get: names.iter().map(|n| n.to_string()).collect(), scope: Some(pb::variable_request::Scope::SessionId(session.to_string())) };
        let Resp::VariableResponse(r) = self.client()?.round_trip(Req::VariableRequest(request))? else { return Err("No variable response".to_string()) };
        if r.status.unwrap_or(0) != pb::variable_response::Status::Ok as i32 {
            return Err("variable request failed".to_string());
        }
        Ok((0..names.len()).map(|i| r.values.get(i).cloned()).collect())
    }

    fn set_variables(&mut self, session: &str, sets: &[(&str, &str)]) -> Result<(), String> {
        use crate::api_proto::pb;
        use pb::client_originated_message::Submessage as Req;
        use pb::server_originated_message::Submessage as Resp;
        let scope = if session == "all" {
            pb::variable_request::Scope::SessionId("all".to_string())
        } else {
            pb::variable_request::Scope::SessionId(session.to_string())
        };
        let request = pb::VariableRequest {
            set: sets.iter().map(|(n, v)| pb::variable_request::Set { name: Some(n.to_string()), value: Some(v.to_string()) }).collect(),
            get: Vec::new(),
            scope: Some(scope),
        };
        let Resp::VariableResponse(r) = self.client()?.round_trip(Req::VariableRequest(request))? else { return Err("No variable response".to_string()) };
        if let Some(status) = r.status
            && status != pb::variable_response::Status::Ok as i32
        {
            return Err(format!("Set variable failed with status {status}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn tmux() -> Tmux {
        Tmux::default()
    }

    fn add(session: Option<&str>, kind: &str, title: &str, detail: &str) -> Command {
        Command::Add { session: session.map(String::from), tmux: tmux(), kind: kind.into(), title: title.into(), detail: detail.into() }
    }

    /// `it2 session add-clipping` and `archive-clippings` (`SessionCommand.swift:807-906`).
    #[test]
    fn it2_session_follows_iterm2() {
        let cmd = parse(&args(&["session", "add-clipping", "--session=w0t0p0:ABC-1", "Code Review Comment", "A title", "The detail"]), None).unwrap();
        assert_eq!(cmd, add(Some("ABC-1"), "Code Review Comment", "A title", "The detail"));
        // The short form, the separate form, and no session (the caller's own).
        let a = |v: &[&str]| parse(&args(v), None).unwrap();
        assert_eq!(a(&["session", "add-clipping", "-s", "X", "t", "u", "d"]), add(Some("X"), "t", "u", "d"));
        assert_eq!(a(&["session", "add-clipping", "--session", "w1t2p3:Y", "t", "u", "d"]), add(Some("Y"), "t", "u", "d"));
        assert_eq!(a(&["session", "add-clipping", "t", "u", "d"]), add(None, "t", "u", "d"));
        assert_eq!(a(&["session", "archive-clippings", "--session=w0t0p0:Z"]), Command::Archive { session: Some("Z".into()), tmux: tmux() });
        assert_eq!(a(&["session", "archive-clippings"]), Command::Archive { session: None, tmux: tmux() });
        assert_eq!(a(&["session", "delete-clipping", "-s", "Q", "ID-1"]), Command::Delete { session: Some("Q".into()), tmux: tmux(), id: "ID-1".into() });
        assert_eq!(a(&["session", "list"]), Command::List { json: false, format: None });
        assert_eq!(a(&["session", "list", "--json", "--format", "\\(session.id)"]), Command::List { json: true, format: Some("\\(session.id)".into()) });
        assert_eq!(a(&["session", "list", "--format=x"]), Command::List { json: false, format: Some("x".into()) });
        for bad in [
            &["session"][..],
            &["session", "add-clipping", "t", "u"],
            &["session", "add-clipping", "t", "u", "d", "e"],
            &["session", "nope"],
            &["list"],
            &["session", "archive-clippings", "extra"],
            &["session", "add-clipping", "--wat", "t", "u", "d"],
            &["session", "delete-clipping"],
            &["session", "delete-clipping", "a", "b"],
            &["session", "list", "extra"],
            &["session", "list", "--session=1"],
            &["session", "archive-clippings", "--json"],
            &["session", "list", "--format"],
        ] {
            assert!(parse(&args(bad), None).is_err(), "{bad:?}");
        }
        // The invocations: strings are JSON-quoted, so no text can open an interpolation.
        assert_eq!(invocation(&Command::Archive { session: None, tmux: tmux() }), "iterm2.archive_clippings()");
        let c = add(None, "T", "a \"q\" \\(x)", "l1\nl2 \\");
        assert_eq!(invocation(&c), "iterm2.add_clipping(type: \"T\", title: \"a \\\"q\\\" \\\\(x)\", detail: \"l1\\nl2 \\\\\")");
    }

    /// B7/P16: each field is bounded at the tool as at the app.
    #[test]
    fn it2_session_bounds_its_arguments() {
        let long = |n: usize| "x".repeat(n);
        let a = |t: &str, ti: &str, d: &str| parse(&args(&["session", "add-clipping", t, ti, d]), None);
        assert!(a(&long(64), &long(200), &long(64 * 1024)).is_ok());
        assert!(a(&long(65), "t", "d").is_err());
        assert!(a("t", &long(201), "d").is_err());
        assert!(a("t", "t", &long(64 * 1024 + 1)).is_err());
    }

    /// A fake app: a session list, per-session variables, and a function that answers every invocation.
    struct Fake {
        calls: Vec<(Option<String>, String)>,
        sessions: Vec<Listed>,
        vars: Vec<(String, String)>,
        var_sets: Vec<(String, String, String)>,
        reply: Box<dyn FnMut(Option<&str>, &str) -> Result<Value, Failure>>,
    }

    fn listed(id: &str, title: &str) -> Listed {
        Listed { id: id.into(), title: title.into(), cols: 80, rows: 24, window_id: "pty-w0".into(), tab_id: "1".into(), is_tmux: false }
    }

    fn fake(reply: impl FnMut(Option<&str>, &str) -> Result<Value, Failure> + 'static) -> Fake {
        Fake { calls: Vec::new(), sessions: Vec::new(), vars: Vec::new(), var_sets: Vec::new(), reply: Box::new(reply) }
    }

    fn ok_null() -> Fake {
        fake(|_, _| Ok(Value::Null))
    }

    impl It2Api for Fake {
        fn invoke(&mut self, session: Option<&str>, invocation: &str) -> Result<Value, Failure> {
            self.calls.push((session.map(String::from), invocation.to_string()));
            (self.reply)(session, invocation)
        }

        fn list_sessions(&mut self) -> Result<Vec<Listed>, String> {
            Ok(self.sessions.clone())
        }

        fn variables(&mut self, session: &str, _names: &[&str]) -> Result<Vec<Option<String>>, String> {
            let i = self.sessions.iter().position(|s| s.id == session).ok_or("no such session")?;
            let (name, tty) = self.vars[i].clone();
            Ok(vec![Some(serde_json::to_string(&name).unwrap()), Some(serde_json::to_string(&tty).unwrap())])
        }

        fn set_variables(&mut self, session: &str, sets: &[(&str, &str)]) -> Result<(), String> {
            for (n, v) in sets {
                self.var_sets.push((session.to_string(), (*n).to_string(), (*v).to_string()));
            }
            Ok(())
        }
    }

    /// Runs a command; the exit code, what it printed and what it said on stderr.
    fn go(cmd: &Command, term: Option<&str>, api: &mut Fake) -> (i32, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(cmd, term, api, &mut out, &mut err);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }

    fn cmd(v: &[&str]) -> Command {
        parse(&args(v), None).unwrap()
    }

    /// The session is `--session`'s id (the part after the first colon), else the caller's `TERM_SESSION_ID`;
    /// the answer is the exit code and one line on failure.
    #[test]
    fn it2_session_runs_over_the_api() {
        let mut api = ok_null();
        let c = cmd(&["session", "add-clipping", "--session=w0t0p0:ID9", "T", "t", "d"]);
        assert_eq!(go(&c, Some("w9t9p9:OTHER"), &mut api).0, 0);
        assert_eq!(api.calls[0].0.as_deref(), Some("ID9"), "--session wins");
        let c = cmd(&["session", "archive-clippings"]);
        assert_eq!(go(&c, Some("w9t9p9:OTHER"), &mut api).0, 0);
        assert_eq!(api.calls[1], (Some("OTHER".to_string()), "iterm2.archive_clippings()".to_string()));
        let (code, _, err) = go(&c, None, &mut api);
        assert_eq!(code, 1, "no session at all");
        assert!(err.contains("session"));
        assert_eq!(api.calls.len(), 2, "nothing was sent");
        let mut failing = fake(|_, _| Err(Failure::Function("The cookie does not belong to that session.".into())));
        let (code, _, err) = go(&c, Some("w0t0p0:A"), &mut failing);
        assert_eq!(code, 1);
        assert_eq!(err, "it2: Archive clippings failed: The cookie does not belong to that session.\n");
    }

    /// A session that closed fails cleanly: the call goes to that session and no other, and nothing
    /// lands on the caller's own session instead.
    #[test]
    fn a_closed_session_fails_without_acting_elsewhere() {
        let mut api = fake(|s, _| if s == Some("GONE") { Err(Failure::Function("No such session".into())) } else { Ok(Value::Null) });
        let c = cmd(&["session", "delete-clipping", "--session=GONE", "ID"]);
        let (code, out, err) = go(&c, Some("w0t0p0:MINE"), &mut api);
        assert_eq!((code, out.as_str()), (1, ""));
        assert_eq!(err, "it2: Delete clipping failed: No such session\n");
        assert_eq!(api.calls.len(), 1);
        assert_eq!(api.calls[0].0.as_deref(), Some("GONE"));
        // `all` is no target for a clippings verb.
        let all = cmd(&["session", "archive-clippings", "--session=all"]);
        let (code, _, err) = go(&all, Some("w0t0p0:MINE"), &mut api);
        assert_eq!(code, 1);
        assert!(err.contains("is not a target for this command"), "{err}");
        assert_eq!(api.calls.len(), 1);
    }

    #[test]
    fn list_prints_plain_values() {
        let mut api = ok_null();
        api.sessions = vec![listed("S1", "title one")];
        api.vars = vec![("a/b".into(), "/dev/ttys001".into())];
        let (code, out, err) = go(&cmd(&["session", "list"]), None, &mut api);
        assert_eq!((code, err.as_str()), (0, ""));
        assert_eq!(out, "S1\ta/b\ttitle one\t80x24\t/dev/ttys001\n");
        // JSON keeps the slashes as they are: no `\/`.
        let (_, out, _) = go(&cmd(&["session", "list", "--json"]), None, &mut api);
        assert!(out.contains("\"/dev/ttys001\"") && out.contains("\"a/b\""), "{out}");
        assert!(!out.contains("\\/"), "{out}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v[0]["id"], "S1");
        assert_eq!((v[0]["cols"].as_i64(), v[0]["rows"].as_i64(), v[0]["is_tmux"].as_bool()), (Some(80), Some(24), Some(false)));
        assert_eq!((v[0]["window_id"].as_str(), v[0]["tab_id"].as_str()), (Some("pty-w0"), Some("1")));
        assert!(v[0].get("formatted").is_none());
    }

    fn two_sessions() -> Fake {
        let mut api = fake(|s, inv| if inv == "iterm2.interpolate(string: \"\")" { Ok(json!("")) } else { Ok(json!(format!("line for {}", s.unwrap_or("?")))) });
        api.sessions = vec![listed("S1", "one"), listed("S2", "two")];
        api.vars = vec![("n1".into(), "/dev/pts/1".into()), ("n2".into(), "/dev/pts/2".into())];
        api
    }

    #[test]
    fn format_prints_one_line_per_session() {
        let mut api = two_sessions();
        let (code, out, err) = go(&cmd(&["session", "list", "--format", "\\(session.id) \"q\""]), Some("w0t0p0:S2"), &mut api);
        assert_eq!((code, err.as_str()), (0, ""));
        assert_eq!(out, "line for S1\nline for S2\n");
        // The probe, then one evaluation per session, in order, each in its own session; the literal's bare
        // quote is escaped and the expression is copied as it is.
        assert_eq!(api.calls[0], (Some("S2".into()), "iterm2.interpolate(string: \"\")".into()), "the probe runs in the caller's own session");
        assert_eq!(api.calls[1], (Some("S1".into()), "iterm2.interpolate(string: \"\\(session.id) \\\"q\\\"\")".into()));
        assert_eq!(api.calls[2].0.as_deref(), Some("S2"));
        assert_eq!(api.calls.len(), 3);
    }

    #[test]
    fn format_with_json_adds_formatted() {
        let mut api = two_sessions();
        let (code, out, _) = go(&cmd(&["session", "list", "--json", "--format", "x"]), None, &mut api);
        assert_eq!(code, 0);
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v[0]["formatted"], "line for S1");
        assert_eq!(v[1]["formatted"], "line for S2");
        assert_eq!(v[1]["name"], "n2", "the columns' values stay");
    }

    #[test]
    fn a_failing_session_gets_an_empty_line() {
        let mut api = fake(|s, inv| match (s, inv) {
            (_, "iterm2.interpolate(string: \"\")") => Ok(json!("")),
            (Some("S2" | "S3"), _) => Err(Failure::Function("boom".into())),
            (s, _) => Ok(json!(format!("ok {}", s.unwrap()))),
        });
        api.sessions = vec![listed("S1", ""), listed("S2", ""), listed("S3", "")];
        let (code, out, err) = go(&cmd(&["session", "list", "--format", "x"]), None, &mut api);
        assert_eq!(code, 0);
        assert_eq!(out, "ok S1\n\n\n");
        // The same reason is noted once.
        assert_eq!(err, "it2: Could not evaluate --format: boom (session S2)\n");
        // Every session failing means the format itself is at fault.
        let mut all = fake(|_, inv| if inv == "iterm2.interpolate(string: \"\")" { Ok(json!("")) } else { Err(Failure::Function("syntax".into())) });
        all.sessions = vec![listed("S1", ""), listed("S2", "")];
        let (code, out, err) = go(&cmd(&["session", "list", "--format", "x"]), None, &mut all);
        assert_eq!((code, out.as_str()), (1, ""));
        assert_eq!(err, "it2: Could not evaluate --format: syntax\n");
        // The app quitting mid-listing is an error, not a blank for the rest.
        let mut quits = fake(|s, inv| if inv == "iterm2.interpolate(string: \"\")" || s == Some("S1") { Ok(json!("a")) } else { Err(Failure::Transport("closed".into())) });
        quits.sessions = vec![listed("S1", ""), listed("S2", ""), listed("S3", "")];
        let (code, _, err) = go(&cmd(&["session", "list", "--format", "x"]), None, &mut quits);
        assert_eq!(code, 1);
        assert_eq!(err, "it2: Could not evaluate --format: closed\n");
        assert_eq!(quits.calls.len(), 3, "S3 was never asked");
    }

    #[test]
    fn an_older_app_without_interpolate_fails_cleanly() {
        let mut api = fake(|_, _| Err(Failure::Function("Undeclared identifier iterm2.interpolate()".into())));
        api.sessions = vec![listed("S1", ""), listed("S2", "")];
        let (code, out, err) = go(&cmd(&["session", "list", "--json", "--format", "x"]), None, &mut api);
        assert_eq!((code, out.as_str()), (1, ""));
        assert_eq!(err, "it2: This version of Termurion doesn\u{2019}t support --format: Undeclared identifier iterm2.interpolate()\n");
        assert_eq!(api.calls.len(), 1, "only the probe ran");
    }

    #[test]
    fn add_clipping_prints_its_id() {
        let mut api = fake(|_, _| Ok(json!("0F3A-ID")));
        let (code, out, err) = go(&cmd(&["session", "add-clipping", "--session=7", "T", "title", "detail"]), None, &mut api);
        assert_eq!((code, out.as_str(), err.as_str()), (0, "0F3A-ID\n", ""));
        // An app that answers nothing prints nothing, and still succeeds.
        let mut older = ok_null();
        let (code, out, _) = go(&cmd(&["session", "add-clipping", "--session=7", "T", "title", "detail"]), None, &mut older);
        assert_eq!((code, out.as_str()), (0, ""));
    }

    #[test]
    fn delete_clipping_removes_by_id() {
        let mut api = ok_null();
        let (code, out, _) = go(&cmd(&["session", "delete-clipping", "--session=7", "AB\"C"]), None, &mut api);
        assert_eq!((code, out.as_str()), (0, ""));
        assert_eq!(api.calls[0], (Some("7".into()), "iterm2.delete_clipping(id: \"AB\\\"C\")".into()));
        // The app's model: a live clipping goes by ID, an archived one stays, and the others keep theirs.
        let mut k = crate::clippings::Clippings::default();
        let clip = |t: &str| crate::clippings::Clipping { title: t.into(), ..Default::default() };
        let (a, b, c) = (k.add_with_id(clip("a")).unwrap(), k.add_with_id(clip("b")).unwrap(), k.add_with_id(clip("c")).unwrap());
        assert!(a != b && b != c && a != c, "IDs are unique");
        assert!(k.delete_id(&b));
        assert_eq!(k.live.iter().map(|x| x.id.clone()).collect::<Vec<_>>(), vec![a.clone(), c.clone()]);
        assert!(!k.delete_id(&b), "gone");
        k.archive_all();
        assert!(!k.delete_id(&a), "an archived clipping is not deleted");
        assert_eq!(k.archive[0].len(), 2);
        // A delete that arrives while an archive shows is not made behind it: the live list comes back.
        let d = k.add_with_id(clip("d")).unwrap();
        let e = k.add_with_id(clip("e")).unwrap();
        k.view = Some(0);
        assert!(!k.viewing_live());
        assert!(k.delete_id(&d));
        assert!(k.viewing_live() && k.view.is_none(), "the person sees the live list the clipping left");
        assert_eq!(k.live.iter().map(|x| x.id.clone()).collect::<Vec<_>>(), vec![e]);
    }

    #[test]
    fn delete_clipping_errors_follow_iterm2() {
        assert_eq!(crate::builtin_fns::DELETE_CLIPPING_MISSING_ARGUMENT, "Missing required argument");
        assert_eq!(crate::builtin_fns::delete_clipping_not_found("X-1"), "No clipping with ID X-1");
        assert_eq!(crate::builtin_fns::INTERPOLATE_MISSING_ARGUMENT, "interpolate requires a string");
        // The app's refusal comes back through it2 with its failure line in front.
        let mut api = fake(|_, _| Err(Failure::Function(crate::builtin_fns::delete_clipping_not_found("X-1"))));
        let (code, _, err) = go(&cmd(&["session", "delete-clipping", "--session=7", "X-1"]), None, &mut api);
        assert_eq!(code, 1);
        assert_eq!(err, "it2: Delete clipping failed: No clipping with ID X-1\n");
        // `delete_clipping(id:)` and `interpolate(string:)` are built-ins with the right shape.
        use crate::builtin_fns::{On, find};
        assert!(find(On::Function, "iterm2.delete_clipping(id)").is_some() && find(On::Function, "iterm2.interpolate(string)").is_some());
        assert_eq!(find(On::Function, "iterm2.delete_clipping(id)").unwrap().placeholder, Some("[delete_clipping]"));
        assert_eq!(find(On::Function, "iterm2.interpolate(string)").unwrap().placeholder, None);
    }

    #[test]
    fn clippings_take_tmux_and_tmux_pane() {
        let t = |v: &[&str]| parse(&args(v), None);
        let ok = t(&["session", "add-clipping", "--tmux", "/tmp/tmux-501/default,52533,0", "--tmux-pane=%3", "T", "t", "d"]).unwrap();
        assert_eq!(ok, Command::Add { session: None, tmux: Tmux { tmux: Some("/tmp/tmux-501/default,52533,0".into()), pane: Some("%3".into()), quiet: false }, kind: "T".into(), title: "t".into(), detail: "d".into() });
        // A socket path may hold commas; empty strings count as absent.
        assert!(t(&["session", "archive-clippings", "--tmux=/a,b/default,5,0", "--tmux-pane=%0"]).is_ok());
        assert!(t(&["session", "archive-clippings", "--tmux=", "--tmux-pane="]).is_ok());
        // A half pair, a bad pane or a bad $TMUX is a usage error, even beside --session.
        for bad in [
            &["--tmux=/a/default,5,0"][..],
            &["--tmux-pane=%0"],
            &["--tmux=/a/default,5,0", "--tmux-pane=0"],
            &["--tmux=/a/default,5,0", "--tmux-pane=%-1"],
            &["--tmux=/a/default,0,0", "--tmux-pane=%0"],
            &["--tmux=/a/default,5", "--tmux-pane=%0"],
        ] {
            let mut v = vec!["session", "archive-clippings"];
            v.extend_from_slice(bad);
            assert!(t(&v).unwrap_err().contains("Could not parse the tmux pane address"), "{bad:?}");
        }
        assert!(t(&["session", "archive-clippings", "--session=9", "--tmux=junk", "--tmux-pane=%0"]).is_err());

        // The pane resolves through the app; the clippings call then goes to the session it names.
        let c = cmd(&["session", "add-clipping", "--tmux=/tmp/tmux-501/default,52533,0", "--tmux-pane=%3", "T", "t", "d"]);
        let mut api = fake(|s, inv| if s.is_none() && inv.starts_with("iterm2.session_id_for_tmux_pane(") { Ok(json!("S9")) } else { Ok(json!("NEWID")) });
        let (code, out, _) = go(&c, Some("w0t0p0:MINE"), &mut api);
        assert_eq!((code, out.as_str()), (0, "NEWID\n"));
        assert_eq!(api.calls[0], (None, "iterm2.session_id_for_tmux_pane(socket_path: \"/tmp/tmux-501/default\", server_pid: 52533, pane: 3, origin: \"\")".into()));
        assert_eq!(api.calls[1].0.as_deref(), Some("S9"));

        // Not found: an error, never the caller's own session; with --quiet-if-unresolved, a silent 0.
        let mut none = fake(|_, _| Ok(json!("")));
        let (code, _, err) = go(&c, Some("w0t0p0:MINE"), &mut none);
        assert_eq!((code, err.as_str()), (1, "it2: No session is showing that tmux pane.\n"));
        assert_eq!(none.calls.len(), 1, "nothing was sent to another session");
        let quiet = cmd(&["session", "add-clipping", "--tmux=/tmp/tmux-501/default,52533,0", "--tmux-pane=%3", "--quiet-if-unresolved", "T", "t", "d"]);
        let (code, out, err) = go(&quiet, Some("w0t0p0:MINE"), &mut none);
        assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
        assert_eq!(none.calls.len(), 2, "only the lookup");
        // A failed lookup follows the same policy, with its reason.
        let mut broken = fake(|_, _| Err(Failure::Function("Undeclared identifier".into())));
        let (code, _, err) = go(&c, None, &mut broken);
        assert_eq!((code, err.as_str()), (1, "it2: Tmux pane lookup failed: Undeclared identifier\n"));
        assert_eq!(go(&quiet, None, &mut broken).0, 0);
        // An explicit --session wins over the pane and sends no lookup.
        let both = cmd(&["session", "archive-clippings", "--session=4", "--tmux=/t/s,5,0", "--tmux-pane=%0"]);
        let mut api = ok_null();
        assert_eq!(go(&both, None, &mut api).0, 0);
        assert_eq!(api.calls, vec![(Some("4".to_string()), "iterm2.archive_clippings()".to_string())]);
    }

    /// A probe that a cookie-bound connection is refused is reported as the refusal, not as an old app.
    #[test]
    fn a_refused_probe_is_reported_as_refused() {
        let mut api = fake(|_, _| Err(Failure::Function(crate::cc_status::DROPPED.into())));
        api.sessions = vec![listed("S1", "")];
        let (code, out, err) = go(&cmd(&["session", "list", "--format", "x"]), Some("w0t0p0:STALE"), &mut api);
        assert_eq!((code, out.as_str()), (1, ""));
        assert_eq!(err, "it2: Could not evaluate --format: The cookie does not belong to that session.\n");
        assert!(USAGE.contains("--format fills in only the session that runs it2; other sessions show blank"));
    }

    #[test]
    fn the_format_literal_is_quoted_like_iterm2() {
        assert_eq!(swifty_literal("plain"), "\"plain\"");
        assert_eq!(swifty_literal("a \"b\" c"), "\"a \\\"b\\\" c\"");
        assert_eq!(swifty_literal("\\(session.id)\\t\\(session.path)"), "\"\\(session.id)\\t\\(session.path)\"");
        // Quotes inside an expression belong to it.
        assert_eq!(swifty_literal("\\(a ? \"x\" : \"y\") \"z\""), "\"\\(a ? \"x\" : \"y\") \\\"z\\\"\"");
        assert_eq!(swifty_literal("nested \\(f(\"\\(g)\"))"), "\"nested \\(f(\"\\(g)\"))\"");
        assert_eq!(swifty_literal("trailing \\"), "\"trailing \\\\\"");
    }

    /// The connection is a hook connection (the app's cookie guard applies): its library version is the
    /// one `api_ui` keys the guard on, and it asks for no authorization dialog.
    #[test]
    fn it2_connects_as_a_cookie_bound_hook() {
        let h = crate::api_client::request_headers("localhost", Some("c"), None, "it2");
        let get = |k: &str| h.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("x-iterm2-library-version"), Some(crate::api_client::LIBRARY_VERSION));
        assert_eq!(get("x-iterm2-advisory-name"), Some("it2"));
        assert_eq!(get("x-iterm2-disable-auth-ui"), Some("true"));
        assert!(include_str!("app/api_ui.rs").contains("p.upgrade.library_version == crate::api_client::LIBRARY_VERSION"));
    }

    #[test]
    fn it2_is_a_utility() {
        assert!(crate::util_cli::NAMES.contains(&"it2"));
        assert_eq!(crate::util_cli::name_of("C:\\t\\utilities\\IT2.EXE"), Some("it2"));
        assert!(include_str!("util_cli.rs").contains("\"it2\" => crate::it2_session::it2(args, io)"));
    }

    #[test]
    fn it2_runs_on_all_oses() {
        let mut h = crate::util_cli::Harness::default();
        let code = h.with_io(&mut |io| it2(&args(&["session", "archive-clippings"]), io));
        assert_eq!(code, 1);
        let err = String::from_utf8(h.err).unwrap();
        assert!(!err.contains("Windows only"), "{err}");
        assert!(err.contains("no session"), "{err}");
        assert!(include_str!("bin/it2.rs").contains("termurion::it2_session::real_main()"));
    }

    /// A fake app for the hook: every call is recorded, status reads answer a fixed state.
    #[derive(Default)]
    struct HookApi(Vec<(String, String)>);

    impl crate::cc_status::Api for HookApi {
        fn invoke(&mut self, session: &str, invocation: &str) -> Result<Value, String> {
            self.0.push((session.to_string(), invocation.to_string()));
            Ok(if invocation == crate::cc_status::GET_STATUS { json!({"background_tasks": 0, "turn_open": null, "status": null}) } else { Value::Null })
        }
    }

    /// `it2 handle-agent-hook` is the same code as `cc-status`: the same events make the same calls,
    /// for Claude Code and (with `--agent codex`) for Codex, and it always exits 0.
    #[test]
    fn handle_agent_hook_matches_cc_status() {
        use crate::cc_status::{Agent, RunMode};
        assert_eq!(hook_run(&args(&["handle-agent-hook"])), HookRun::Agent(Agent::Claude));
        assert_eq!(hook_run(&args(&["handle-agent-hook", "--agent", "codex"])), HookRun::Agent(Agent::Codex));
        assert_eq!(hook_run(&args(&["handle-agent-hook", "--agent=claude"])), HookRun::Agent(Agent::Claude));
        for bad in [&["handle-agent-hook", "--agent", "other"][..], &["handle-agent-hook", "--agent"], &["handle-agent-hook", "x"]] {
            assert_eq!(hook_run(&args(bad)), HookRun::Bad, "{bad:?}");
        }
        assert_eq!(hook_run(&args(&["session", "list"])), HookRun::NotHook);
        for event in [r#"{"hook_event_name":"UserPromptSubmit"}"#, r#"{"hook_event_name":"Stop","last_assistant_message":"done"}"#, r#"{"hook_event_name":"SessionStart","session_id":"0a1b2c3d-0000-4000-8000-000000000001","cwd":"/w"}"#] {
            let (mut via_it2, mut via_cc, mut err) = (HookApi::default(), HookApi::default(), Vec::new());
            let a = handle_agent_hook(Agent::Claude, Some("w0t0p0:42"), None, event, &mut via_it2, &mut err, &|| RunMode::Undetermined);
            let b = crate::cc_status::run(Some("w0t0p0:42"), event, &mut via_cc, &mut err);
            assert_eq!((a, b), (0, 0));
            assert_eq!(via_it2.0, via_cc.0, "{event}");
        }
        // Codex tags its status as Codex's.
        let mut api = HookApi::default();
        handle_agent_hook(Agent::Codex, Some("w0t0p0:42"), None, r#"{"hook_event_name":"UserPromptSubmit"}"#, &mut api, &mut Vec::new(), &|| RunMode::Undetermined);
        assert!(api.0.iter().any(|(_, i)| i.contains("agent: \"codex\"")), "{:?}", api.0);
        // The utility runs it from stdin and the environment, and says nothing and exits 0 with no app.
        let mut h = crate::util_cli::Harness::default();
        h.input = br#"{"hook_event_name":"Stop"}"#.to_vec();
        let code = h.with_io(&mut |io| it2(&args(&["handle-agent-hook"]), io));
        assert_eq!(code, 0);
        assert!(h.err.is_empty(), "{}", String::from_utf8_lossy(&h.err));
        assert!(h.with_io(&mut |io| it2(&args(&["handle-agent-hook", "--bogus"]), io)) == 0);
        // Another command that cannot reach the app is a client failure, 1, never the 2 that blocks a hook.
        let mut h = crate::util_cli::Harness::default();
        assert_eq!(h.with_io(&mut |io| it2(&args(&["session", "archive-clippings"]), io)), 1);
        assert!(include_str!("bin/it2.rs").contains("termurion::it2_session::real_main()"));
        assert!(include_str!("bin/cc-status.rs").contains("termurion::cc_status::real_main()"));
    }

    #[test]
    fn set_var_peer_name_reaches_the_peer() {
        assert_eq!(json_value("https://example.com/"), "\"https://example.com/\"");
        assert_eq!(json_value("null"), "null");
        assert_eq!(json_value("123"), "123");

        // Rejects invalid variable names, duplicate --peer-name, and conflicting --session/--tmux.
        for bad in [
            &["session", "set-var", "--peer-name", "Browser", "session.name", "x"][..],
            &["session", "set-var", "--peer-name", "Browser", "user.a.b", "x"],
            &["session", "set-var", "--peer-name", "Browser", "user.1x", "x"],
            &["session", "set-var", "--peer-name", "a", "--peer-name", "b", "user.x", "v"],
            &["session", "set-var", "--peer-name", "Browser", "--session=4", "--tmux=/t/s,5,0", "--tmux-pane=%0", "user.x", "v"],
            &["session", "set-var", "--peer-name", "Browser", "--session=active", "user.x", "v"],
            &["session", "set-var", "--peer-name", "Browser", "--session=all", "user.x", "v"],
        ] {
            assert!(parse(&args(bad), None).is_err(), "{bad:?}");
        }

        // Plain set-var without --peer-name uses VariableRequest.
        let mut api = ok_null();
        let plain_cmd = cmd(&["session", "set-var", "user.browserURL", "https://example.com/"]);
        let (code, out, err) = go(&plain_cmd, Some("w0t0p0:10"), &mut api);
        assert_eq!((code, err.as_str()), (0, ""));
        assert_eq!(out, "Set user.browserURL = https://example.com/\n");
        assert_eq!(api.var_sets, vec![("10".into(), "user.browserURL".into(), "\"https://example.com/\"".into())]);

        // --peer-name invokes iterm2.set_workgroup_member_variable on caller's session.
        let mut peer_api = fake(|_, _| Ok(json!({ "set": 1, "failed": 0, "pending": 0 })));
        let c = cmd(&["session", "set-var", "--peer-name", "browser", "user.browserURL", "https://example.com/"]);
        let (code, out, err) = go(&c, Some("w0t0p0:10"), &mut peer_api);
        assert_eq!((code, err.as_str()), (0, ""));
        assert_eq!(out, "Set user.browserURL = https://example.com/ on 1 workgroup member named browser\n");
        assert_eq!(
            peer_api.calls,
            vec![(Some("10".into()), "iterm2.set_workgroup_member_variable(session_id: \"10\", name: \"browser\", variable: \"user.browserURL\", json_value: \"\\\"https://example.com/\\\"\")".into())]
        );

        // Pending member output.
        let mut pending_api = fake(|_, _| Ok(json!({ "set": 0, "failed": 0, "pending": 1 })));
        let (code, out, _) = go(&c, Some("w0t0p0:10"), &mut pending_api);
        assert_eq!(code, 0);
        assert_eq!(out, "The workgroup member named browser hasn\u{2019}t started yet. It gets user.browserURL = https://example.com/ when it does.\n");

        // Refuses naming another session when inside a session.
        let other = cmd(&["session", "set-var", "--peer-name", "Browser", "--session=99", "user.browserURL", "https://example.com/"]);
        let (code, _, err) = go(&other, Some("w0t0p0:10"), &mut peer_api);
        assert_eq!(code, 1);
        assert!(err.contains("only name the session it2 is running in"), "{err}");

        // Allows --session naming own session (case-insensitive).
        let own = cmd(&["session", "set-var", "--peer-name", "Browser", "--session=abc", "user.browserURL", "https://example.com/"]);
        assert_eq!(go(&own, Some("w0t0p0:ABC"), &mut peer_api).0, 0);
    }

    impl crate::cc_status::Api for Fake {
        fn invoke(&mut self, session: &str, invocation: &str) -> Result<Value, String> {
            It2Api::invoke(self, Some(session), invocation).map_err(|f| f.reason().to_string())
        }
    }

    #[test]
    fn remote_it2_without_a_session_acts_on_its_own() {
        let mut api = ok_null();
        let ctx = crate::conductor_it2::IT2ClientContext::default();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_remote(
            &args(&["session", "set-var", "user.hello", "world"]),
            "origin-1",
            Some("42"),
            &ctx,
            &mut api,
            &mut out,
            &mut err,
        );
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
        assert_eq!(api.var_sets, vec![("42".into(), "user.hello".into(), "\"world\"".into())]);

        // When no origin session is available (e.g. unplaced tmux gateway), fails without targeting anything.
        let (mut out2, mut err2) = (Vec::new(), Vec::new());
        let code2 = run_remote(
            &args(&["session", "archive-clippings"]),
            "origin-1",
            None,
            &ctx,
            &mut api,
            &mut out2,
            &mut err2,
        );
        assert_eq!(code2, 1);
        assert!(api.calls.is_empty());
    }

    #[test]
    fn a_tmux_pane_this_connection_does_not_show_is_refused() {
        use crate::tmux_handshake::{locate_pane, ServerView};
        let servers = [
            ServerView { pid: Some(42), socket: Some("/tmp/tmux-1000/default"), local: false, origin: Some("conn-A"), shown: Some(99) },
            ServerView { pid: Some(42), socket: Some("/tmp/tmux-1000/default"), local: false, origin: Some("conn-B"), shown: None },
        ];
        let mut api = fake(move |_, inv| {
            if inv.contains("session_id_for_tmux_pane") {
                let marker = "origin: \"";
                let start = inv.find(marker).unwrap() + marker.len();
                let end = inv[start..].find('"').unwrap() + start;
                let origin = &inv[start..end];
                let id = locate_pane(&servers, "/tmp/tmux-1000/default", 42, 3, origin);
                return Ok(Value::String(id.map(|p| p.to_string()).unwrap_or_default()));
            }
            Ok(Value::Null)
        });
        let mut ctx = crate::conductor_it2::IT2ClientContext::default();
        ctx.environment.insert("TMUX".into(), "/tmp/tmux-1000/default,42,0".into());
        ctx.environment.insert("TMUX_PANE".into(), "%3".into());

        // Connection B does NOT show %3: refused cleanly, archive_clippings never fires.
        let (mut out_b, mut err_b) = (Vec::new(), Vec::new());
        let code_b = run_remote(&args(&["session", "archive-clippings"]), "conn-B", None, &ctx, &mut api, &mut out_b, &mut err_b);
        assert_eq!(code_b, 1);
        assert!(String::from_utf8_lossy(&err_b).contains("No session is showing that tmux pane"));
        assert!(!api.calls.iter().any(|(_, c)| c.contains("archive_clippings")), "{:?}", api.calls);

        // Connection A DOES show %3 -> session 99: succeeds.
        let (mut out_a, mut err_a) = (Vec::new(), Vec::new());
        let code_a = run_remote(&args(&["session", "archive-clippings"]), "conn-A", None, &ctx, &mut api, &mut out_a, &mut err_a);
        assert_eq!((code_a, String::from_utf8_lossy(&err_a).as_ref()), (0, ""));
        assert!(api.calls.iter().any(|(s, c)| s.as_deref() == Some("99") && c == "iterm2.archive_clippings()"), "{:?}", api.calls);
    }

    #[test]
    fn remote_env_empty_tmux_and_origin_precedence() {
        // Empty TMUX does not suppress origin_session_id, and origin_session_id beats spoofed remote TERM_SESSION_ID.
        let mut api = ok_null();
        let mut ctx = crate::conductor_it2::IT2ClientContext::default();
        ctx.environment.insert("TMUX".into(), String::new());
        ctx.environment.insert("TERM_SESSION_ID".into(), "w0t0p0:999".into());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_remote(
            &args(&["session", "set-var", "user.k", "v"]),
            "origin-1",
            Some("42"),
            &ctx,
            &mut api,
            &mut out,
            &mut err,
        );
        assert_eq!((code, String::from_utf8_lossy(&err).as_ref()), (0, ""));
        assert_eq!(api.var_sets, vec![("42".into(), "user.k".into(), "\"v\"".into())]);

        // On a tmux gateway (non-empty TMUX, origin_session_id == None), remote TERM_SESSION_ID is never a fallback.
        let mut api_gw = ok_null();
        let mut gw_ctx = crate::conductor_it2::IT2ClientContext::default();
        gw_ctx.environment.insert("TMUX".into(), "/tmp/tmux-1000/default,42,0".into());
        gw_ctx.environment.insert("TERM_SESSION_ID".into(), "w0t0p0:999".into());
        let (mut out_gw, mut err_gw) = (Vec::new(), Vec::new());
        let code_gw = run_remote(
            &args(&["session", "set-var", "user.k", "v"]),
            "origin-1",
            None,
            &gw_ctx,
            &mut api_gw,
            &mut out_gw,
            &mut err_gw,
        );
        assert_eq!(code_gw, 1);
        assert!(api_gw.var_sets.is_empty());

        // Same gateway check for handle-agent-hook: empty TERM_SESSION_ID / non-empty TMUX must not resolve to 999.
        let mut hook_api = ok_null();
        let (mut out_h, mut err_h) = (Vec::new(), Vec::new());
        let code_h = run_remote(
            &args(&["handle-agent-hook", "--vendor", "claude", "--hook", "UserPromptSubmit"]),
            "origin-1",
            None,
            &gw_ctx,
            &mut hook_api,
            &mut out_h,
            &mut err_h,
        );
        assert_eq!(code_h, 0);
        assert!(hook_api.calls.is_empty(), "gateway hook must not target spoofed TERM_SESSION_ID: {:?}", hook_api.calls);
    }
}
