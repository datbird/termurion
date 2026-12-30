//! cc-status (milestone 12f): the hook Claude Code runs on each event, ported from iTerm2's
//! `cc-status/Sources/cc-status/main.swift` (`CS`). It maps a hook event to a Session Status
//! (status, colors, detail, background task count) and reports it to Termurion's Python API as
//! `iterm2.set_status(...)`. Its input is untrusted: any local program can run it and feed it
//! any bytes, so everything shown is capped and every failure is a quiet exit 0. Pure here;
//! `real_main` wires stdin, the environment and the socket.

use serde_json::Value;

/// The status colors (`CS:44-187`, `AgentHookPalette`).
pub const WORKING: &str = "#ff9500";
pub const BACKGROUND: &str = "#af5fff";
pub const WAITING: &str = "#5f87ff";
pub const IDLE_DOT: &str = "#00d75f";
pub const IDLE_TEXT: &str = "#888888";

/// The longest detail (`CS` `condense`'s default limit).
pub const DETAIL_LIMIT: usize = 180;

/// The longest path shown before it is shortened (`CS` `shortPath`).
pub const PATH_LIMIT: usize = 60;

/// The invocation that reads the stored background task count.
pub const GET_COUNT: &str = "iterm2.get_background_task_count()";

/// The invocation that reads the stored status, background task count, and turn state.
pub const GET_STATUS: &str = "iterm2.get_status()";

/// The reason the app gives for a status whose cookie is not its session's (ruling P14); the
/// hook drops it without a word.
pub const DROPPED: &str = "The cookie does not belong to that session.";

/// What one hook event changes. A `None` field is left alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Update {
    pub status: Option<String>,
    pub dot_color: Option<String>,
    pub text_color: Option<String>,
    pub detail: Option<String>,
    pub background_tasks: Option<i64>,
    pub expires_on_progress_end: bool,
    pub turn_open: Option<Option<bool>>,
    pub required_turn_open: Option<bool>,
    pub agent: Option<String>,
    pub tree_changed: bool,
}

impl Update {
    /// `iterm2.set_status(...)` with the fields that are set, in it2's order (`SessionCommand.swift:985-1012`).
    /// Strings are JSON-quoted, so a backslash is doubled and no text can open an interpolation.
    pub fn invocation(&self) -> String {
        let q = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
        let mut args = Vec::new();
        if let Some(v) = &self.status {
            args.push(format!("status: {}", q(v)));
        }
        if let Some(v) = &self.text_color {
            args.push(format!("text_color: {}", q(v)));
        }
        if let Some(v) = &self.dot_color {
            args.push(format!("dot_color: {}", q(v)));
        }
        if let Some(v) = &self.detail {
            args.push(format!("detail: {}", q(v)));
        }
        if let Some(n) = self.background_tasks {
            args.push(format!("background_tasks: {n}"));
        }
        if let Some(t) = self.turn_open {
            match t {
                Some(b) => args.push(format!("turn_open: {b}")),
                None => args.push("turn_open: -1".to_string()),
            }
        }
        if let Some(req) = self.required_turn_open {
            args.push(format!("if_turn_open: {req}"));
        }
        if let Some(agent) = &self.agent {
            args.push(format!("agent: {}", q(agent)));
        }
        if self.tree_changed {
            args.push("tree_changed: true".to_string());
        }
        if self.expires_on_progress_end {
            args.push("expires_on: \"progress-end\"".to_string());
            args.push(format!("then_status: {}", q("idle")));
            args.push(format!("then_text_color: {}", q(IDLE_TEXT)));
            args.push(format!("then_dot_color: {}", q(IDLE_DOT)));
            args.push("then_detail: \"\"".to_string());
        }
        format!("iterm2.set_status({})", args.join(", "))
    }

    fn paint(&mut self, status: &str, dot: &str, text: &str, detail: Option<String>) {
        self.status = Some(status.to_string());
        self.dot_color = Some(dot.to_string());
        self.text_color = Some(text.to_string());
        self.detail = detail;
    }

    fn working(&mut self, detail: String) {
        self.paint("working", WORKING, WORKING, Some(detail));
    }

    fn background(&mut self, detail: String) {
        self.paint("background", BACKGROUND, BACKGROUND, Some(detail));
    }

    fn idle(&mut self, detail: String) {
        self.paint("idle", IDLE_DOT, IDLE_TEXT, Some(detail));
    }
}

/// The session id after the first colon of `TERM_SESSION_ID` (`w0t0p0:<id>`, `CS:5-17`).
pub fn session_id(term_session_id: Option<&str>) -> Option<String> {
    let (_, id) = term_session_id?.split_once(':')?;
    (!id.is_empty()).then(|| id.to_string())
}

fn text<'a>(event: &'a Value, key: &str) -> Option<&'a str> {
    event.get(key).and_then(Value::as_str)
}

/// Whether a hook event is a finished tool call that may have changed files in the working tree.
pub fn tool_may_have_changed_files(event: &Value) -> bool {
    if text(event, "hook_event_name") != Some("PostToolUse") {
        return false;
    }
    let Some(tool) = text(event, "tool_name") else {
        return false;
    };
    matches!(tool, "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "Bash" | "apply_patch") || tool.starts_with("mcp__")
}

/// Maps a hook event using `(background_tasks, turn_open, current_status)` from `read_state`
/// when needed (`d6b8b0d88`).
pub fn map_with_state(event: &Value, read_state: &mut dyn FnMut() -> (i64, Option<bool>, Option<String>)) -> Option<Update> {
    let name = text(event, "hook_event_name")?;
    let mut u = Update::default();
    let last_message = |e: &Value| text(e, "last_assistant_message").map_or_else(String::new, |m| condense(m, DETAIL_LIMIT));
    let subagent_activity = |u: &mut Update, count: Option<i64>, working_detail: String, cur: (i64, Option<bool>, Option<String>)| -> bool {
        let running = count.unwrap_or(cur.0).max(0);
        if cur.1 == Some(false) {
            if running > 0 {
                if count.is_none() && cur.2.as_deref() == Some("background") {
                    return false;
                }
                u.background(background_detail(running));
                u.required_turn_open = Some(false);
                return true;
            }
            if cur.2.as_deref() == Some("waiting") {
                u.background(String::new());
                u.required_turn_open = Some(false);
                return true;
            }
            return false;
        }
        u.working(working_detail);
        u.expires_on_progress_end = true;
        if cur.1 == Some(true) {
            u.required_turn_open = Some(true);
        }
        true
    };
    match name {
        "UserPromptSubmit" => {
            u.working(String::new());
            u.expires_on_progress_end = true;
            u.turn_open = Some(Some(true));
        }
        "PreToolUse" | "PostToolUse" => {
            if text(event, "agent_id").is_some() {
                let cur = read_state();
                if !subagent_activity(&mut u, None, String::new(), cur) {
                    return None;
                }
            } else {
                u.working(String::new());
                u.expires_on_progress_end = true;
                u.turn_open = Some(Some(true));
            }
        }
        "PermissionRequest" => {
            u.paint("waiting", WAITING, WAITING, permission_detail(event));
            u.expires_on_progress_end = true;
        }
        "Notification" => {
            let kind = text(event, "notification_type");
            if kind == Some("idle_prompt") {
                let running = background_count(event, None).unwrap_or_else(|| read_state().0.max(0));
                if running > 0 {
                    u.background(background_detail(running));
                } else {
                    u.idle(last_message(event));
                }
                u.turn_open = Some(Some(false));
            } else {
                let detail = if kind == Some("permission_prompt") { None } else { text(event, "message").map(|m| condense(m, DETAIL_LIMIT)) };
                u.paint("waiting", WAITING, WAITING, detail);
                u.expires_on_progress_end = true;
            }
        }
        "Stop" => {
            let counted = background_count(event, None);
            u.background_tasks = counted;
            match counted.unwrap_or(0) {
                n if n > 0 => u.background(background_detail(n)),
                _ => u.idle(last_message(event)),
            }
            u.turn_open = Some(Some(false));
        }
        "SubagentStop" => {
            let remaining = background_count(event, text(event, "agent_id"))?;
            u.background_tasks = Some(remaining);
            if remaining > 0 {
                let cur = read_state();
                if !subagent_activity(&mut u, Some(remaining), background_detail(remaining), cur) {
                    return Some(Update { background_tasks: Some(remaining), ..Default::default() });
                }
            }
        }
        "StopFailure" => {
            let counted = background_count(event, None);
            u.background_tasks = counted;
            let running = counted.unwrap_or_else(|| read_state().0.max(0));
            if running > 0 {
                u.background(background_detail(running));
            } else {
                u.idle(String::new());
            }
            u.turn_open = Some(Some(false));
        }
        "SessionStart" if text(event, "source") == Some("compact") => return None,
        "SessionStart" | "SessionEnd" => {
            u.idle(String::new());
            u.background_tasks = Some(0);
            u.turn_open = Some(Some(false));
        }
        _ => return None,
    }
    u.detail = u.detail.map(|d| condense(&d, DETAIL_LIMIT));
    Some(u)
}

/// The status for a hook event; `None` is a quiet exit (`CS:44-187`). `stored` reads the stored
/// count and is called only where iTerm2 reads it. Whatever the payload holds, the detail
/// that comes out is at most `DETAIL_LIMIT` characters.
pub fn map(event: &Value, stored: &mut dyn FnMut() -> i64) -> Option<Update> {
    map_with_state(event, &mut || (stored(), None, None))
}

/// Whitespace runs collapsed to one space, cut to `limit` characters with an ellipsis (`CS:430-440`).
pub fn condense(s: &str, limit: usize) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= limit {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(limit.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

/// How many background tasks the payload lists as running, `None` when it has no such field
/// (`CS:274-330`): unknown statuses count as active, `excluding` drops the agent that just stopped,
/// and websocket monitors are left out.
pub fn background_count(event: &Value, excluding: Option<&str>) -> Option<i64> {
    const FINISHED: [&str; 7] = ["completed", "failed", "cancelled", "canceled", "killed", "stopped", "done"];
    match event.get("background_tasks")? {
        Value::Array(items) => {
            let active = items.iter().filter(|e| {
                let Some(o) = e.as_object() else { return true };
                if is_websocket_monitor(o) {
                    return false;
                }
                if let (Some(skip), Some(id)) = (excluding, o.get("id").and_then(Value::as_str))
                    && skip == id {
                        return false;
                    }
                !o.get("status").and_then(Value::as_str).is_some_and(|st| FINISHED.contains(&st.to_lowercase().as_str()))
            });
            Some(active.count() as i64)
        }
        Value::Object(o) => Some(o.len() as i64),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

/// A monitor waiting on a websocket (iTerm2 8d6de11ab). Claude Code opens these itself for a
/// published artifact and they never finish, so they would hold the session at background for
/// good. It takes both the shape (no command, server or tool) and the ID: "s" plus eight of 0-9a-z.
pub fn is_websocket_monitor(entry: &serde_json::Map<String, Value>) -> bool {
    entry.get("type").and_then(Value::as_str) == Some("monitor")
        && !["command", "server", "tool"].iter().any(|k| entry.contains_key(*k))
        && entry.get("id").and_then(Value::as_str).is_some_and(|id| {
            id.len() == 9 && id.starts_with('s') && id.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
        })
}

pub fn background_detail(n: i64) -> String {
    if n == 1 { "1 background task running".to_string() } else { format!("{n} background tasks running") }
}

/// "Allow <tool>: <key field>?" for a PermissionRequest payload (`CS:333-360`).
pub fn permission_detail(event: &Value) -> Option<String> {
    let tool = text(event, "tool_name")?;
    let empty = Value::Null;
    let input = event.get("tool_input").filter(|v| v.is_object()).unwrap_or(&empty);
    if tool == "AskUserQuestion" {
        let asked: Vec<&str> = input.get("questions").and_then(Value::as_array).into_iter().flatten().filter_map(|q| q.get("question").and_then(Value::as_str)).collect();
        if !asked.is_empty() {
            return Some(condense(&asked.join(" "), DETAIL_LIMIT));
        }
    }
    if tool == "ExitPlanMode" {
        return Some("Review proposed plan?".to_string());
    }
    Some(format!("Allow {}?", tool_summary(tool, input)))
}

/// One line naming a tool call by its most identifying field (`CS:363-413`).
pub fn tool_summary(name: &str, input: &Value) -> String {
    let field = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
    match name {
        "Bash" => condense(&format!("Bash: {}", field("command")), DETAIL_LIMIT),
        "Read" | "Edit" | "Write" | "MultiEdit" => format!("{name}: {}", short_path(field("file_path"), PATH_LIMIT)),
        "NotebookEdit" => format!("NotebookEdit: {}", short_path(field("notebook_path"), PATH_LIMIT)),
        "Grep" => {
            let mut s = format!("Grep \u{201C}{}\u{201D}", field("pattern"));
            if !field("glob").is_empty() {
                s.push_str(&format!(" in {}", field("glob")));
            } else if !field("path").is_empty() {
                s.push_str(&format!(" in {}", short_path(field("path"), PATH_LIMIT)));
            }
            s
        }
        "Glob" => format!("Glob: {}", field("pattern")),
        "Agent" | "Task" => format!("{name}: {}", field("description")),
        "WebFetch" => format!("WebFetch: {}", short_url(field("url"))),
        "WebSearch" => format!("WebSearch: {}", field("query")),
        _ => {
            if let Some(rest) = name.strip_prefix("mcp__") {
                let parts: Vec<&str> = rest.split("__").filter(|p| !p.is_empty()).collect();
                if parts.len() >= 2 {
                    return format!("{}/{}", parts[0], parts[parts.len() - 1]);
                }
            }
            humanize(name)
        }
    }
}

/// A PascalCase identifier split into words, acronym runs kept together (`CS:416-441`).
pub fn humanize(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c.is_uppercase() && !current.is_empty() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            if prev.is_lowercase() || prev.is_numeric() || (prev.is_uppercase() && next_lower) {
                words.push(std::mem::take(&mut current));
            }
        }
        current.push(c);
    }
    if !current.is_empty() {
        words.push(current);
    }
    if words.is_empty() { name.to_string() } else { words.join(" ") }
}

/// A long path shortened to `...<sep>parent<sep>file`, split on both separators and joined with the
/// path's own (a backslash when it has one).
pub fn short_path(p: &str, limit: usize) -> String {
    if p.chars().count() <= limit {
        return p.to_string();
    }
    let sep = if p.contains('\\') { '\\' } else { '/' };
    let parts: Vec<&str> = p.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        [] => p.to_string(),
        [file] => format!("\u{2026}{sep}{file}"),
        [.., parent, file] => format!("\u{2026}{sep}{parent}{sep}{file}"),
    }
}

/// A URL shortened to `host/<first path part>`; text that is no URL with a host stays as it is (`CS:466-480`).
pub fn short_url(u: &str) -> String {
    let Some((_, rest)) = u.split_once("://") else { return u.to_string() };
    let (authority, path) = rest.split_once(['/', '?', '#']).map_or((rest, ""), |(a, _)| (a, &rest[a.len()..]));
    let host = authority.rsplit('@').next().unwrap_or("");
    let host = if host.starts_with('[') { host.split_once(']').map_or(host, |(h, _)| &host[..=h.len()]) } else { host.split(':').next().unwrap_or("") };
    if host.is_empty() {
        return u.to_string();
    }
    let first = path.strip_prefix('/').and_then(|p| p.split(['/', '?', '#']).next()).unwrap_or("");
    if first.is_empty() { host.to_string() } else { format!("{host}/{first}") }
}

/// Whether a request whose cookie is `request_cookie` may report for the pane whose own cookie
/// is `pane_cookie` (ruling P14). A hosted shell taken back after a relaunch keeps its old
/// `TERM_SESSION_ID` while pane ids restart, so the id alone could name an unrelated pane; the
/// cookie minted for that pane is the proof.
pub fn may_report(pane_cookie: Option<&str>, request_cookie: Option<&str>) -> bool {
    match (pane_cookie, request_cookie) {
        (Some(a), Some(b)) if !a.is_empty() => crate::api_auth::same_secret(a.as_bytes(), b.as_bytes()),
        _ => false,
    }
}

/// Whether a hook connection (one that upgraded with a cookie) may run an invocation. It acts on the
/// session its cookie was minted for (`owns_session`). The one thing it may ask beyond that is
/// `session_id_for_tmux_pane`, in the app's context: it answers a session id and no session's
/// content, and `it2 --tmux` needs it to find the caller's own session.
pub fn hook_may_invoke(owns_session: bool, app_target: bool, invocation: &str) -> bool {
    owns_session || (app_target && is_tmux_pane_lookup(invocation))
}

/// The functions a hook connection may call: the status hook's own, and what `it2` uses (clippings
/// for the code review agent, `interpolate` for `session list --format`). Nothing else: a hook has
/// no business focusing, pasting, moving or reading the profile of anything.
const HOOK_FUNCTIONS: [&str; 8] = ["set_status", "get_status", "get_background_task_count", "set_agent_conversation", "add_clipping", "archive_clippings", "delete_clipping", "set_workgroup_member_variable"];

/// Pure, read-only helpers a hook may call as well (`it2 session list --format` builds its text
/// with them): they take values and answer a value, and touch no session, window or setting.
/// `get_profile_property` reads a session and is not one of them. A test holds each to the
/// catalog's functions with no side-effect placeholder.
const HOOK_PURE_FUNCTIONS: [&str; 4] = ["count", "with_alpha", "urlEncode", "escape_html"];

/// The arguments that name a session. A hook may name only a session its cookie owns.
const SESSION_LABELS: [&str; 2] = ["session_id", "session"];

/// The arguments that name a tab, a window or a place to move to: a hook never has one.
const TARGET_LABELS: [&str; 4] = ["tab_id", "window_id", "destination", "window"];

/// Whether a hook connection may run `invocation`, decided on the parsed calls (never on the text:
/// the tokenizer skips blanks, so `session_id : "7"` is the same label). Every call anywhere in it,
/// the ones inside an interpolated string and in an argument too, must be one of `HOOK_FUNCTIONS`
/// (or `interpolate`, whose own argument is then walked the same way), with only literal values
/// for the arguments that name a session, and each such session one `owns` says the hook's cookie
/// owns. A tab, window or destination argument, a reference (`&x`) and a call of anything else
/// (a script's registered function included) is refused. Paths are read in the invocation's own
/// scope, which is the hook's own session.
pub fn hook_call_allowed(invocation: &str, owns: &dyn Fn(&str) -> bool) -> bool {
    let Ok(calls) = crate::expr::parse_calls(invocation) else { return false };
    !calls.is_empty() && calls.iter().all(|c| hook_call_ok(c, owns))
}

/// Whether a hook connection may run `invocation` against the session `target` (None for any other
/// target, which a hook never has). The text is parsed and judged first, and only an invocation
/// that is allowed asks `owns_pane` anything. An invocation refused by its functions or its
/// shape reads nothing (the allow-all file among it); one that names a session and is refused
/// on a later argument may already have asked once.
pub fn hook_may_run(invocation: &str, target: Option<crate::layout::PaneId>, owns_pane: &dyn Fn(crate::layout::PaneId) -> bool) -> bool {
    let id_owned = |id: &str| id.parse::<crate::layout::PaneId>().ok().filter(|p| p.to_string() == id).is_some_and(owns_pane);
    hook_call_allowed(invocation, &id_owned) && target.is_some_and(owns_pane)
}

/// A setting read at most once for one invocation (`hook_owns` reads the allow-all file last, and
/// an invocation naming several sessions would otherwise read it for each).
pub struct Once<'a> {
    read: &'a dyn Fn() -> bool,
    value: std::cell::Cell<Option<bool>>,
}

impl<'a> Once<'a> {
    pub fn new(read: &'a dyn Fn() -> bool) -> Once<'a> {
        Once { read, value: std::cell::Cell::new(None) }
    }

    pub fn get(&self) -> bool {
        match self.value.get() {
            Some(v) => v,
            None => {
                let v = (self.read)();
                self.value.set(Some(v));
                v
            }
        }
    }
}

fn hook_call_ok(c: &crate::expr::Call, owns: &dyn Fn(&str) -> bool) -> bool {
    use crate::expr::{Arg, Expr};
    let allowed = c.namespace.as_deref() == Some("iterm2") && (HOOK_FUNCTIONS.contains(&c.name.as_str()) || HOOK_PURE_FUNCTIONS.contains(&c.name.as_str()) || c.name == "interpolate");
    allowed
        && c.args.iter().all(|(label, arg)| {
            let Arg::Value(e) = arg else { return false };
            if SESSION_LABELS.contains(&label.as_str()) {
                // A literal id only: a string or number that is exactly a pane id.
                let id = match e {
                    Expr::Str(parts) => match parts.as_slice() {
                        [crate::expr::Part::Text(t)] => t.clone(),
                        _ => return false,
                    },
                    Expr::Num(n) if n.fract() == 0.0 && *n >= 0.0 && *n < 1e15 => format!("{}", *n as u64),
                    _ => return false,
                };
                return owns(&id);
            }
            !TARGET_LABELS.contains(&label.as_str()) && hook_expr_ok(e, owns)
        })
}

fn hook_expr_ok(e: &crate::expr::Expr, owns: &dyn Fn(&str) -> bool) -> bool {
    use crate::expr::{Expr, Part};
    match e {
        Expr::Num(_) | Expr::Bool(_) | Expr::Null | Expr::Path { .. } => true,
        Expr::Str(parts) => parts.iter().all(|p| match p {
            Part::Text(_) => true,
            Part::Expr(e) => hook_expr_ok(e, owns),
        }),
        Expr::Index { index, .. } => hook_expr_ok(index, owns),
        Expr::Array(items) => items.iter().all(|i| hook_expr_ok(i, owns)),
        Expr::Call(c) => hook_call_ok(c, owns),
        Expr::Not(x) | Expr::Neg(x) | Expr::Opt(x) => hook_expr_ok(x, owns),
        Expr::Bin(l, _, r) => hook_expr_ok(l, owns) && hook_expr_ok(r, owns),
        Expr::Cond(c, t, f) => hook_expr_ok(c, owns) && hook_expr_ok(t, owns) && hook_expr_ok(f, owns),
    }
}

/// Whether a session is one a hook connection owns: with the cookie it presented, the session whose
/// cookie it is (a gateway's own, for its tmux panes: `owning_cookie`); with none, a session that has
/// no cookie of its own, and only while all apps are allowed to connect without one
/// (`allow_all`, read last because it reads a file). The guard that binds a cookie to its session
/// never has anything taken from it (iTerm2 797018cec).
pub fn hook_owns(presented: Option<&str>, session_cookie: Option<&str>, allow_all: &dyn Fn() -> bool) -> bool {
    match presented {
        Some(c) => may_report(session_cookie, Some(c)),
        None => session_cookie.is_none_or(str::is_empty) && allow_all(),
    }
}

/// Exactly `iterm2.session_id_for_tmux_pane(socket_path: "..", server_pid: N, pane: N, origin: "..")`, as it2
/// writes it. Anything looser could carry another call or an interpolation (`\(...)`) that a string
/// literal would evaluate in the app's scope.
pub fn is_tmux_pane_lookup(invocation: &str) -> bool {
    fn string(s: &str) -> Option<&str> {
        let rest = s.strip_prefix('"')?;
        let mut esc = false;
        for (i, c) in rest.char_indices() {
            match (esc, c) {
                (true, '(') => return None,
                (true, _) => esc = false,
                (false, '\\') => esc = true,
                (false, '"') => return Some(&rest[i + 1..]),
                _ => {}
            }
        }
        None
    }
    fn number(s: &str) -> Option<&str> {
        let digits = s.strip_prefix('-').unwrap_or(s);
        let n = digits.bytes().take_while(u8::is_ascii_digit).count();
        (n > 0 && n <= 12).then(|| &digits[n..])
    }
    let Some(s) = invocation.strip_prefix("iterm2.session_id_for_tmux_pane(socket_path: ") else { return false };
    let Some(s) = string(s).and_then(|s| s.strip_prefix(", server_pid: ")).and_then(number) else { return false };
    let Some(s) = s.strip_prefix(", pane: ").and_then(number).and_then(|s| s.strip_prefix(", origin: ")).and_then(string) else { return false };
    s == ")"
}

/// The cookie that owns a session: its own, or for a tmux pane (which runs no shell of its own, so has
/// none) the cookie of its gateway, the session running `tmux -CC`. Nothing broader: another gateway's
/// cookie, or another session's, does not own the pane. One map lookup, only when an invocation arrives.
pub fn owning_cookie(panes: &std::collections::HashMap<crate::layout::PaneId, crate::pane::Pane>, id: crate::layout::PaneId) -> Option<&str> {
    let pane = panes.get(&id)?;
    pane.cookie.as_deref().or_else(|| pane.tmux_io().and_then(|t| panes.get(&t.gateway)).and_then(|g| g.cookie.as_deref()))
}

/// The API as the hook uses it.
pub trait Api {
    fn invoke(&mut self, session: &str, invocation: &str) -> Result<Value, String>;
}

/// Starts the reason of a failure to reach Termurion at all (not running, a socket nobody answers).
/// The hook says nothing then: it is installed in Claude Code's user-level settings, so it also
/// runs where there is no Termurion to report to, and reporting status must never get in the
/// agent's way (iTerm2 2825b1da4).
pub const UNREACHABLE: &str = "cannot reach Termurion: ";

/// The agents whose hooks this handles. Both send the same event names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
}

impl Agent {
    pub fn as_str(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
        }
    }

    pub fn parse(name: &str) -> Option<Agent> {
        match name {
            "claude" => Some(Agent::Claude),
            "codex" => Some(Agent::Codex),
            _ => None,
        }
    }
}

/// The SessionEnd reasons that mean the person quit on purpose. SessionEnd also fires when the agent
/// is killed, as while the computer shuts down, and forgetting the conversation then would defeat
/// resuming it. Claude Code's "clear" and "resume" are followed by a SessionStart that names the new
/// conversation. "exit" is Codex CLI's.
pub const USER_EXIT_REASONS: [&str; 3] = ["prompt_input_exit", "logout", "exit"];

/// What a hook event says about which conversation runs in the session (`AgentConversationChange`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConversationChange {
    /// A conversation started, or the session switched to another one (`/clear`, `/resume`).
    /// A compaction is not a start: it happens mid-conversation and keeps the ID.
    Started { conversation_id: String, directory: Option<String>, transcript: Option<String> },
    /// The conversation ended. Named, not cleared: on `/clear` this end and the new conversation's
    /// start are separate hook processes, and the end may arrive last.
    Ended { conversation_id: String, user_quit: bool },
}

impl ConversationChange {
    /// None when the event changes nothing.
    pub fn from_event(event: &Value) -> Option<ConversationChange> {
        let id = text(event, "session_id").filter(|s| !s.is_empty())?.to_string();
        match text(event, "hook_event_name")? {
            "SessionStart" => {
                if text(event, "source") == Some("compact") {
                    return None;
                }
                let opt = |k: &str| text(event, k).filter(|s| !s.is_empty()).map(str::to_string);
                Some(ConversationChange::Started { conversation_id: id, directory: opt("cwd"), transcript: opt("transcript_path") })
            }
            "SessionEnd" => Some(ConversationChange::Ended { conversation_id: id, user_quit: text(event, "reason").is_some_and(|r| USER_EXIT_REASONS.contains(&r)) }),
            _ => None,
        }
    }

    /// `iterm2.set_agent_conversation(...)`. The session is the invocation's own, never named in it.
    /// `full` adds what the offer to resume needs (agent, directory, transcript).
    pub fn invocation(&self, agent: Agent, full: bool) -> String {
        let q = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
        let mut args;
        match self {
            ConversationChange::Started { conversation_id, directory, transcript } => {
                args = vec![format!("conversation_id: {}", q(conversation_id))];
                if full {
                    args.push(format!("agent: {}", q(agent.as_str())));
                    if let Some(d) = directory {
                        args.push(format!("directory: {}", q(d)));
                    }
                    if let Some(t) = transcript {
                        args.push(format!("transcript: {}", q(t)));
                    }
                }
            }
            ConversationChange::Ended { conversation_id, user_quit } => {
                args = vec![format!("conversation_id: {}", q(conversation_id)), "ended: true".to_string()];
                if *user_quit {
                    args.push("quit: true".to_string());
                }
            }
        }
        format!("iterm2.set_agent_conversation({})", args.join(", "))
    }
}

/// Whether the agent whose hook is running is a one-off run (`claude -p`, `codex exec`), from a
/// script or from a Bash tool call inside an interactive agent. Such runs fire SessionStart like any
/// other, and recording their conversation would replace the one the person is having in the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunMode {
    Headless,
    /// Interactive, or nothing said otherwise.
    Undetermined,
}

/// Classifies a run from its arguments, without argv[0].
pub fn classify_run(agent: Agent, arguments: &[String]) -> RunMode {
    // Everything after `--` is a prompt.
    let options: Vec<&String> = arguments.iter().take_while(|a| a.as_str() != "--").collect();
    match agent {
        Agent::Claude => {
            for a in options.iter().filter(|a| a.starts_with('-')) {
                // An attached value (--print=x) still names the flag.
                let flag = a.split_once('=').map_or(a.as_str(), |(f, _)| f);
                if flag == "-p" || flag == "--print" {
                    return RunMode::Headless;
                }
                // Short flags combine, as in -cp (continue, print).
                if !flag.starts_with("--") && flag.chars().count() > 2 && flag.chars().skip(1).any(|c| c == 'p') {
                    return RunMode::Headless;
                }
            }
            RunMode::Undetermined
        }
        // `codex exec`, or its alias `e`, which counts only as the first argument since anywhere else
        // it may be an option's value.
        Agent::Codex => {
            if options.first().is_some_and(|a| a.as_str() == "e") || options.iter().any(|a| a.as_str() == "exec") {
                RunMode::Headless
            } else {
                RunMode::Undetermined
            }
        }
    }
}

/// The shells an agent may run its hook command through.
const SHELLS: [&str; 10] = ["sh", "bash", "zsh", "dash", "fish", "ksh", "csh", "tcsh", "cmd", "powershell"];

fn shell_name(argv0: &str) -> String {
    let base = argv0.rsplit(['/', '\\']).next().unwrap_or(argv0).trim_start_matches('-').to_ascii_lowercase();
    base.strip_suffix(".exe").map(str::to_string).unwrap_or(base)
}

/// Classifies the agent that ran this hook, found by walking up from `start` (the hook's parent) past
/// any shell the hook command ran in. `facts` gives a process's parent and arguments. Undetermined
/// when the agent cannot be found.
pub fn run_mode_of_agent(agent: Agent, start: u32, facts: &dyn Fn(u32) -> Option<(u32, Vec<String>)>) -> RunMode {
    let mut pid = start;
    for _ in 0..4 {
        let Some((parent, argv)) = (pid > 1).then(|| facts(pid)).flatten() else { return RunMode::Undetermined };
        let Some(argv0) = argv.first() else { return RunMode::Undetermined };
        let name = shell_name(argv0);
        if !(SHELLS.contains(&name.as_str()) || name == "pwsh") {
            return classify_run(agent, &argv[1..]);
        }
        pid = parent;
    }
    RunMode::Undetermined
}

/// A Windows command line as words, by the rules of `CommandLineToArgvW`: blanks separate words
/// outside double quotes; 2n backslashes before a quote are n backslashes and the quote opens or
/// closes a span, 2n+1 are n backslashes and a literal quote; backslashes elsewhere are literal. The
/// program name (the first word) takes no escapes: it runs to the next quote, or the next blank.
pub fn split_windows_command_line(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let (mut words, mut i) = (Vec::new(), 0);
    while i < n && matches!(chars[i], ' ' | '\t') {
        i += 1;
    }
    if i >= n {
        return words;
    }
    // The program name.
    let mut first = String::new();
    if chars[i] == '"' {
        i += 1;
        while i < n && chars[i] != '"' {
            first.push(chars[i]);
            i += 1;
        }
        i += 1;
    } else {
        while i < n && !matches!(chars[i], ' ' | '\t') {
            first.push(chars[i]);
            i += 1;
        }
    }
    words.push(first);
    loop {
        while i < n && matches!(chars[i], ' ' | '\t') {
            i += 1;
        }
        if i >= n {
            return words;
        }
        let (mut word, mut quoted) = (String::new(), false);
        while i < n && (quoted || !matches!(chars[i], ' ' | '\t')) {
            let mut slashes = 0;
            while i < n && chars[i] == '\\' {
                slashes += 1;
                i += 1;
            }
            if i < n && chars[i] == '"' {
                word.extend(std::iter::repeat_n('\\', slashes / 2));
                if slashes % 2 == 1 {
                    word.push('"');
                } else if quoted && chars.get(i + 1) == Some(&'"') {
                    // A doubled quote inside a span is one literal quote.
                    word.push('"');
                    i += 1;
                } else {
                    quoted = !quoted;
                }
                i += 1;
            } else {
                word.extend(std::iter::repeat_n('\\', slashes));
                if i < n && (quoted || !matches!(chars[i], ' ' | '\t')) {
                    word.push(chars[i]);
                    i += 1;
                }
            }
        }
        words.push(word);
    }
}

/// A process's command line as words, when they can be told apart. Windows keeps the one line the
/// program was started with, which splits by `CommandLineToArgvW`'s rules. The Unix process table
/// joins words with a blank and puts a word that holds one in double quotes, so a line that does not
/// split back into the words it was joined from has lost its boundaries and is not read (a prompt
/// with a quote in it would read as flags).
pub fn split_command_line(line: &str) -> Option<Vec<String>> {
    if crate::platform::IS_WINDOWS {
        return Some(split_windows_command_line(line));
    }
    let words = crate::posix_words::split(line).ok()?;
    let joined = words.iter().map(|w| if w.contains(char::is_whitespace) { format!("\"{w}\"") } else { w.clone() }).collect::<Vec<_>>().join(" ");
    (joined == line.trim() && !words.iter().any(|w| w.is_empty() || w.contains(['"', '\\', '\'']))).then_some(words)
}

/// The run mode of this process's agent, read from the process table (only at a session boundary,
/// so one scan per conversation, never per tool call).
pub fn real_run_mode(agent: Agent) -> RunMode {
    let Ok(rows) = crate::platform::proc_table::rows() else { return RunMode::Undetermined };
    let me = std::process::id();
    let Some(start) = rows.iter().find(|r| r.pid == me).map(|r| r.ppid) else { return RunMode::Undetermined };
    run_mode_of_agent(agent, start, &|pid| {
        let ppid = rows.iter().find(|r| r.pid == pid)?.ppid;
        let line = crate::platform::proc_table::open(pid)?.cmdline()?;
        Some((ppid, split_command_line(&line)?))
    })
}

/// Tells Termurion which conversation the session now runs, or that it ended. Quiet and best effort:
/// an older Termurion refuses the new arguments and costs nothing but the offer to resume, so it is
/// never reported. A start that the app refuses with its extra arguments is tried again with only
/// the conversation.
fn note_conversation(api: &mut dyn Api, session: &str, agent: Agent, change: &ConversationChange) {
    let full = change.invocation(agent, true);
    let basic = change.invocation(agent, false);
    if api.invoke(session, &full).is_err() && full != basic {
        let _ = api.invoke(session, &basic);
    }
}

/// One hook run: always 0. Inside Zellij (`ZELLIJ` set) or without `TERM_SESSION_ID`, nothing
/// is reported (`569dde456`). A failure prints one line (never a cookie) unless the app dropped
/// the status or cannot be reached at all. `run_mode` is asked only at a session boundary.
pub fn run_agent_hook(agent: Agent, term_session_id: Option<&str>, zellij: Option<&str>, stdin: &str, api: &mut dyn Api, err: &mut dyn std::io::Write, run_mode: &dyn Fn() -> RunMode) -> i32 {
    if zellij.is_some() {
        return 0;
    }
    let Some(session) = session_id(term_session_id) else { return 0 };
    let Ok(event) = serde_json::from_str::<Value>(stdin) else { return 0 };
    let Some(name) = text(&event, "hook_event_name").map(str::to_string) else { return 0 };
    let mut unreachable = false;
    let mut read_state = || match api.invoke(&session, GET_STATUS) {
        Ok(Value::Object(m)) => {
            let tasks = m.get("background_tasks").and_then(|v| v.as_i64()).unwrap_or(0).max(0);
            let turn_open = m.get("turn_open").and_then(|v| v.as_bool());
            let status = m.get("status").and_then(|v| v.as_str()).map(str::to_string);
            (tasks, turn_open, status)
        }
        Err(reason) if reason.starts_with(UNREACHABLE) => {
            unreachable = true;
            (0, None, None)
        }
        Err(reason) if reason.contains("Undeclared") => {
            let count = match api.invoke(&session, GET_COUNT) {
                Ok(Value::Number(n)) => n.as_i64().unwrap_or(0).max(0),
                Ok(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0).max(0),
                _ => 0,
            };
            (count, None, None)
        }
        _ => (0, None, None),
    };
    let tree_changed = tool_may_have_changed_files(&event);
    let update = map_with_state(&event, &mut read_state);
    if unreachable {
        return 0;
    }
    if let Some(mut update) = update {
        update.agent = Some(agent.as_str().to_string());
        update.tree_changed = tree_changed;
        match api.invoke(&session, &update.invocation()) {
            Err(reason) if reason.starts_with(UNREACHABLE) => return 0,
            Err(reason) if update.tree_changed && reason != DROPPED => {
                update.tree_changed = false;
                match api.invoke(&session, &update.invocation()) {
                    Err(r) if r.starts_with(UNREACHABLE) => return 0,
                    Err(r) if r != DROPPED => {
                        let _ = writeln!(err, "cc-status: could not update Termurion for {}: {r}", crate::inert_files::shown_name(&name));
                    }
                    _ => {}
                }
            }
            Err(reason) if reason != DROPPED => {
                let _ = writeln!(err, "cc-status: could not update Termurion for {}: {reason}", crate::inert_files::shown_name(&name));
            }
            _ => {}
        }
    } else if tree_changed {
        let tree_only = Update {
            agent: Some(agent.as_str().to_string()),
            tree_changed: true,
            ..Default::default()
        };
        if let Err(reason) = api.invoke(&session, &tree_only.invocation())
            && reason.starts_with(UNREACHABLE)
        {
            return 0;
        }
    }
    // A one-off run (`claude -p`, `codex exec`) says nothing either way: it is often started from
    // inside an interactive agent, whose conversation it must not replace or end.
    if let Some(change) = ConversationChange::from_event(&event)
        && run_mode() != RunMode::Headless
    {
        note_conversation(api, &session, agent, &change);
    }
    0
}

/// One Claude hook run without `ZELLIJ` set, whose runs are all undetermined.
pub fn run_with_env(term_session_id: Option<&str>, zellij: Option<&str>, stdin: &str, api: &mut dyn Api, err: &mut dyn std::io::Write) -> i32 {
    run_agent_hook(Agent::Claude, term_session_id, zellij, stdin, api, err, &|| RunMode::Undetermined)
}

/// One hook run without `ZELLIJ` set.
pub fn run(term_session_id: Option<&str>, stdin: &str, api: &mut dyn Api, err: &mut dyn std::io::Write) -> i32 {
    run_with_env(term_session_id, None, stdin, api, err)
}

/// Reports a status over a connection made only when something is sent.
pub struct Lazy {
    cookie: Option<String>,
    key: Option<String>,
    client: Option<Result<crate::api_client::Client, String>>,
}

impl Lazy {
    pub fn new(cookie: Option<String>, key: Option<String>) -> Lazy {
        Lazy { cookie, key, client: None }
    }
}

static ENV_COOKIE_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Api for Lazy {
    fn invoke(&mut self, session: &str, invocation: &str) -> Result<Value, String> {
        if self.client.is_none() {
            let (cookie, key) = if ENV_COOKIE_REFUSED.load(std::sync::atomic::Ordering::Relaxed) {
                (None, None)
            } else {
                (self.cookie.as_deref(), self.key.as_deref())
            };
            match crate::api_client::Client::connect_retrying_cookie(cookie, key, "cc-status", std::time::Duration::from_secs(5)) {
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
        match self.client.as_mut().unwrap() {
            Ok(c) => c.invoke(session, invocation),
            // One failed connect is the answer for the rest of this run: no second wait.
            Err(e) => Err(format!("{UNREACHABLE}{e}")),
        }
    }
}

/// The hook as a program: stdin (read to its end, at most 16 MiB), `TERM_SESSION_ID`, `ZELLIJ`,
/// `ITERM2_COOKIE` and `ITERM2_KEY`, one connection (5 s) made only when `map` gave an update.
pub fn real_main() -> i32 {
    real_main_for(Agent::Claude)
}

/// The same for either agent; `it2 handle-agent-hook --agent codex` runs it for Codex.
pub fn real_main_for(agent: Agent) -> i32 {
    use std::io::Read;
    let mut raw = Vec::new();
    let _ = std::io::stdin().lock().take(16 * 1024 * 1024).read_to_end(&mut raw);
    let stdin = String::from_utf8_lossy(&raw).into_owned();
    let term = std::env::var("TERM_SESSION_ID").ok();
    let zellij = std::env::var("ZELLIJ").ok();
    let nonempty = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
    let mut api = Lazy::new(nonempty("ITERM2_COOKIE"), nonempty("ITERM2_KEY"));
    run_agent_hook(agent, term.as_deref(), zellij.as_deref(), &stdin, &mut api, &mut std::io::stderr(), &|| real_run_mode(agent))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Through the real ownership check: a gateway's cookie owns the tmux panes of that gateway only.
    #[test]
    fn a_gateway_cookie_owns_its_tmux_panes() {
        use crate::pane::Pane;
        let mut panes = std::collections::HashMap::new();
        let mut gw1 = Pane::tmux(1, 0, 0, 10, 4);
        gw1.cookie = Some("GW1".into());
        let mut gw2 = Pane::tmux(2, 0, 0, 10, 4);
        gw2.cookie = Some("GW2".into());
        let mut shell = Pane::tmux(3, 0, 0, 10, 4);
        shell.cookie = Some("SHELL".into());
        // A plain pane that runs no tmux and has no cookie, and a gateway whose cookie is empty
        // (a session started with cookies off) with a pane behind it.
        let mut empty_gw = Pane::tmux(5, 0, 0, 10, 4);
        empty_gw.cookie = Some(String::new());
        panes.extend([(1, gw1), (2, gw2), (3, shell), (4, Pane::chunked_for_test(4, vec![])), (5, empty_gw), (10, Pane::tmux(10, 1, 5, 10, 4)), (11, Pane::tmux(11, 2, 5, 10, 4)), (12, Pane::tmux(12, 99, 5, 10, 4)), (13, Pane::tmux(13, 5, 5, 10, 4))]);
        let may = |pane, cookie: &str| may_report(owning_cookie(&panes, pane), Some(cookie));
        assert!(may(10, "GW1"), "the gateway's cookie reaches its tmux pane");
        assert!(!may(10, "GW2"), "another gateway's cookie does not");
        assert!(!may(10, "SHELL"), "nor another session's");
        assert!(!may(11, "GW1") && may(11, "GW2"));
        assert!(!may(12, "GW1") && !may(12, ""), "a pane whose gateway is gone has no owner");
        assert!(may(1, "GW1") && !may(1, "GW2"), "a session's own cookie, as before");
        assert!(!may(404, "GW1"));
        // A plain pane with no cookie has no owner, and an empty gateway cookie owns nothing, however the request spells it.
        assert!(owning_cookie(&panes, 4).is_none() && !may(4, "GW1") && !may(4, ""));
        assert!(!may(5, "") && !may(13, "") && !may(13, "GW1"), "an empty cookie never matches, not even itself");
        // The allowlist still leaves every other function in another session refused.
        assert!(!hook_may_invoke(may(11, "GW1"), false, "iterm2.interpolate(string: \"x\")"));
    }

    /// The known limit of a gateway's cookie is in the help, where a person who meets it looks.
    #[test]
    fn the_tmux_cookie_limit_is_in_the_help() {
        let help = include_str!("../docs/help/python-api-auth.md");
        assert!(help.contains("a pane of a tmux session inherits the cookie from the shell that started the tmux server"), "the limit is written down");
    }

    /// A cookie-bound connection may ask which session shows a tmux pane, and nothing else beyond its own
    /// session: not `interpolate` or any other function in the app's context, and not another session.
    #[test]
    fn a_hook_may_look_up_a_tmux_pane_and_nothing_else() {
        let lookup = "iterm2.session_id_for_tmux_pane(socket_path: \"/tmp/tmux-501/default\", server_pid: 52533, pane: 3, origin: \"\")";
        assert!(is_tmux_pane_lookup(lookup));
        assert!(hook_may_invoke(false, true, lookup), "in the app's context");
        assert!(!hook_may_invoke(false, false, lookup), "in another session's context it is just another session");
        assert!(hook_may_invoke(true, false, "iterm2.set_status(status: \"idle\")"), "its own session");
        for other in [
            "iterm2.interpolate(string: \"\\(session.path)\")",
            "iterm2.add_clipping(type: \"a\", title: \"b\", detail: \"c\")",
            "iterm2.session_id_for_tmux_pane(socket_path: \"\\(user.x)\", server_pid: 1, pane: 0, origin: \"\")",
            "iterm2.session_id_for_tmux_pane(socket_path: \"a\", server_pid: 1, pane: 0, origin: \"\") + iterm2.count(array: [])",
            "iterm2.session_id_for_tmux_pane(socket_path: \"a\"), iterm2.focus(), server_pid: 1, pane: 0, origin: \"\")",
            "iterm2.session_id_for_tmux_pane(socket_path: \"a\", server_pid: 1, pane: 0, origin: \"\\(x)\")",
            "iterm2.session_id_for_tmux_pane(socket_path: \"a\", server_pid: x, pane: 0, origin: \"\")",
            "iterm2.session_id_for_tmux_pane(socket_path: \"a\", server_pid: 1, pane: 0, origin: \"\") ",
            "iterm2.session_id_for_tmux_pane()",
            "",
        ] {
            assert!(!hook_may_invoke(false, true, other), "{other}");
            assert!(!hook_may_invoke(false, false, other), "{other}");
        }
        // The guard uses it, before anything runs.
        let guard = include_str!("app/api_requests.rs");
        assert!(guard.contains("crate::cc_status::hook_may_invoke(own_session, matches!(target, Target::App)"));
    }
    use serde_json::json;

    /// `map` with a `stored` closure that counts its calls and answers 2.
    fn mapped(event: Value) -> (Option<Update>, usize) {
        let mut calls = 0;
        let mut stored = || {
            calls += 1;
            2
        };
        let u = map(&event, &mut stored);
        (u, calls)
    }

    fn upd(status: &str, dot: &str, text: &str, detail: Option<&str>, tasks: Option<i64>) -> Update {
        Update { status: Some(status.into()), dot_color: Some(dot.into()), text_color: Some(text.into()), detail: detail.map(str::to_string), background_tasks: tasks, expires_on_progress_end: false, turn_open: None, required_turn_open: None, agent: None, tree_changed: false }
    }

    fn turn(status: &str, dot: &str, text: &str, detail: Option<&str>, tasks: Option<i64>) -> Update {
        Update { expires_on_progress_end: true, ..upd(status, dot, text, detail, tasks) }
    }

    fn closed(status: &str, dot: &str, text: &str, detail: Option<&str>, tasks: Option<i64>) -> Update {
        Update { turn_open: Some(Some(false)), ..upd(status, dot, text, detail, tasks) }
    }

    fn opened(status: &str, dot: &str, text: &str, detail: Option<&str>, tasks: Option<i64>) -> Update {
        Update { turn_open: Some(Some(true)), ..turn(status, dot, text, detail, tasks) }
    }

    #[test]
    fn events_follow_iterm2() {
        for name in ["UserPromptSubmit", "PreToolUse", "PostToolUse"] {
            assert_eq!(mapped(json!({"hook_event_name": name})), (Some(opened("working", WORKING, WORKING, Some(""), None)), 0), "{name}");
        }
        let ask = json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash", "tool_input": {"command": "ls"}});
        assert_eq!(mapped(ask).0, Some(turn("waiting", WAITING, WAITING, Some("Allow Bash: ls?"), None)));
        assert_eq!(mapped(json!({"hook_event_name": "PermissionRequest", "tool_name": "ExitPlanMode"})).0.unwrap().detail.as_deref(), Some("Review proposed plan?"));
        let q = json!({"hook_event_name": "PermissionRequest", "tool_name": "AskUserQuestion", "tool_input": {"questions": [{"question": "One  ?"}, {"question": "Two\n?"}]}});
        assert_eq!(mapped(q).0.unwrap().detail.as_deref(), Some("One ? Two ?"));
        // idle_prompt reads the stored count only when the payload has no task list.
        let idle = json!({"hook_event_name": "Notification", "notification_type": "idle_prompt"});
        assert_eq!(mapped(idle), (Some(closed("background", BACKGROUND, BACKGROUND, Some("2 background tasks running"), None)), 1));
        let done = json!({"hook_event_name": "Notification", "notification_type": "idle_prompt", "background_tasks": [], "last_assistant_message": "Done.\n\nAll good"});
        assert_eq!(mapped(done), (Some(closed("idle", IDLE_DOT, IDLE_TEXT, Some("Done. All good"), None)), 0));
        let other = json!({"hook_event_name": "Notification", "notification_type": "other", "message": "Need input"});
        assert_eq!(mapped(other).0, Some(turn("waiting", WAITING, WAITING, Some("Need input"), None)));
        let perm = json!({"hook_event_name": "Notification", "notification_type": "permission_prompt", "message": "m"});
        assert_eq!(mapped(perm).0, Some(turn("waiting", WAITING, WAITING, None, None)));
        // Stop.
        let stop = json!({"hook_event_name": "Stop", "background_tasks": [{"status": "running"}, {"status": "completed"}]});
        assert_eq!(mapped(stop), (Some(closed("background", BACKGROUND, BACKGROUND, Some("1 background task running"), Some(1))), 0));
        let stop = json!({"hook_event_name": "Stop", "last_assistant_message": "ok"});
        assert_eq!(mapped(stop), (Some(closed("idle", IDLE_DOT, IDLE_TEXT, Some("ok"), None)), 0), "no field: no count, the stored count is not read");
        // SubagentStop.
        assert_eq!(mapped(json!({"hook_event_name": "SubagentStop"})), (None, 0));
        let sub = json!({"hook_event_name": "SubagentStop", "agent_id": "a1", "background_tasks": [{"id": "a1"}, {"id": "b"}]});
        assert_eq!(mapped(sub).0, Some(turn("working", WORKING, WORKING, Some("1 background task running"), Some(1))));
        let sub = json!({"hook_event_name": "SubagentStop", "agent_id": "a1", "background_tasks": [{"id": "a1"}]});
        assert_eq!(mapped(sub).0, Some(Update { background_tasks: Some(0), ..Default::default() }));
        // StopFailure reads the stored count without a list.
        assert_eq!(mapped(json!({"hook_event_name": "StopFailure"})), (Some(closed("background", BACKGROUND, BACKGROUND, Some("2 background tasks running"), None)), 1));
        let fail = json!({"hook_event_name": "StopFailure", "background_tasks": []});
        assert_eq!(mapped(fail), (Some(closed("idle", IDLE_DOT, IDLE_TEXT, Some(""), Some(0))), 0));
        for name in ["SessionStart", "SessionEnd"] {
            assert_eq!(mapped(json!({"hook_event_name": name})).0, Some(closed("idle", IDLE_DOT, IDLE_TEXT, Some(""), Some(0))), "{name}");
        }
        for bad in [json!({}), json!({"hook_event_name": 4}), json!({"hook_event_name": "Bogus"}), json!([]), json!("")] {
            assert_eq!(mapped(bad), (None, 0));
        }
        assert_eq!(session_id(Some("w0t0p0:42")).as_deref(), Some("42"));
        assert_eq!(session_id(Some("42")), None);
        assert_eq!(session_id(None), None);
    }

    #[test]
    fn summaries_follow_iterm2() {
        assert_eq!(tool_summary("Bash", &json!({"command": "ls   -la\n x"})), "Bash: ls -la x");
        assert_eq!(tool_summary("Read", &json!({"file_path": "C:\\a\\b.txt"})), "Read: C:\\a\\b.txt");
        let posix = format!("/{}/dir/file.rs", "a".repeat(60));
        assert_eq!(short_path(&posix, PATH_LIMIT), "\u{2026}/dir/file.rs");
        let win = format!("C:\\{}\\dir\\file.rs", "a".repeat(60));
        assert_eq!(short_path(&win, PATH_LIMIT), "\u{2026}\\dir\\file.rs");
        assert_eq!(tool_summary("Grep", &json!({"pattern": "fn x", "glob": "*.rs"})), "Grep \u{201C}fn x\u{201D} in *.rs");
        assert_eq!(tool_summary("Grep", &json!({"pattern": "fn x", "path": "src"})), "Grep \u{201C}fn x\u{201D} in src");
        assert_eq!(tool_summary("Glob", &json!({"pattern": "**/*.rs"})), "Glob: **/*.rs");
        assert_eq!(tool_summary("Task", &json!({"description": "scan"})), "Task: scan");
        assert_eq!(tool_summary("WebFetch", &json!({"url": "https://docs.rs/serde/latest"})), "WebFetch: docs.rs/serde");
        assert_eq!(tool_summary("WebSearch", &json!({"query": "q"})), "WebSearch: q");
        assert_eq!(tool_summary("mcp__github__create_issue", &json!({})), "github/create_issue");
        assert_eq!(tool_summary("AskUserQuestion", &json!({})), "Ask User Question");
        assert_eq!(humanize("URLFetch"), "URL Fetch");
        let long = "a ".repeat(200);
        assert_eq!(condense(&long, DETAIL_LIMIT), format!("{}\u{2026}", &long[..179]));
        assert_eq!(condense(&long, DETAIL_LIMIT).chars().count(), 180);
        let exact = "a".repeat(180);
        assert_eq!(condense(&exact, DETAIL_LIMIT), exact);
        assert_eq!(background_detail(1), "1 background task running");
        assert_eq!(background_detail(3), "3 background tasks running");
        let count = |v: Value| background_count(&json!({"background_tasks": v}), None);
        assert_eq!(count(json!(["x", {"status": "RUNNING"}, {"status": "Completed"}, {"status": "failed"}, {"status": "cancelled"}, {"status": "canceled"}, {"status": "killed"}, {"status": "stopped"}, {"status": "done"}, {}])), Some(3));
        assert_eq!(count(json!({"a": 1, "b": 2})), Some(2));
        assert_eq!(count(json!(5)), Some(5));
        assert_eq!(count(json!("x")), None);
        assert_eq!(background_count(&json!({}), None), None);
    }

    /// Anything the hook displays is bounded, whatever the payload holds.
    #[test]
    fn what_the_hook_sends_is_capped() {
        let huge = "x".repeat(100_000);
        let ask = json!({"hook_event_name": "PermissionRequest", "tool_name": "Glob", "tool_input": {"pattern": huge}});
        let detail = mapped(ask).0.unwrap().detail.unwrap();
        assert!(detail.chars().count() <= DETAIL_LIMIT, "{}", detail.chars().count());
        let msg = json!({"hook_event_name": "Notification", "notification_type": "x", "message": huge});
        assert!(mapped(msg).0.unwrap().detail.unwrap().chars().count() <= DETAIL_LIMIT);
        let name = json!({"hook_event_name": "PermissionRequest", "tool_name": huge});
        assert!(mapped(name).0.unwrap().detail.unwrap().chars().count() <= DETAIL_LIMIT);
    }

    /// A status whose cookie is another pane's changes nothing (ruling P14).
    #[test]
    fn a_wrong_cookie_changes_nothing() {
        assert!(may_report(Some("aaaa"), Some("aaaa")));
        assert!(!may_report(Some("aaaa"), Some("bbbb")), "another pane's cookie");
        assert!(!may_report(Some("aaaa"), None), "no cookie proves nothing");
        assert!(!may_report(None, Some("aaaa")), "a pane with no cookie");
        assert!(!may_report(None, None));
        assert!(!may_report(Some(""), Some("")), "an empty cookie is no cookie");
    }

    #[derive(Default)]
    struct Fake {
        calls: Vec<(String, String)>,
        fail: Option<String>,
        status_reply: Option<Value>,
    }

    impl Api for Fake {
        fn invoke(&mut self, session: &str, invocation: &str) -> Result<Value, String> {
            self.calls.push((session.to_string(), invocation.to_string()));
            match &self.fail {
                Some(e) => Err(e.clone()),
                None if invocation == GET_STATUS => Ok(self.status_reply.clone().unwrap_or_else(|| json!({"background_tasks": 2, "turn_open": null, "status": null}))),
                None if invocation == GET_COUNT => Ok(json!(2)),
                None => Ok(Value::Null),
            }
        }
    }

    fn ran(term: Option<&str>, stdin: &str, api: &mut Fake) -> (i32, String) {
        let mut err = Vec::new();
        let code = run(term, stdin, api, &mut err);
        (code, String::from_utf8(err).unwrap())
    }

    #[test]
    fn invocation_follows_it2() {
        let u = upd("working", "#ff9500", "#ff9500", Some(""), None);
        assert_eq!(u.invocation(), r##"iterm2.set_status(status: "working", text_color: "#ff9500", dot_color: "#ff9500", detail: "")"##);
        assert_eq!(Update { background_tasks: Some(0), ..Default::default() }.invocation(), "iterm2.set_status(background_tasks: 0)");
        let q = Update { detail: Some("say \"hi\"\nthere \\(1+1)".into()), background_tasks: Some(3), ..Default::default() };
        assert_eq!(q.invocation(), r#"iterm2.set_status(detail: "say \"hi\"\nthere \\(1+1)", background_tasks: 3)"#, "quoted as JSON: no escape can open an interpolation");
        // A notification idle_prompt without tasks: GET_COUNT, then the status.
        let mut api = Fake::default();
        let (code, err) = ran(Some("w0t0p0:42"), r#"{"hook_event_name":"Notification","notification_type":"idle_prompt"}"#, &mut api);
        assert_eq!((code, err.as_str()), (0, ""));
        assert_eq!(api.calls.len(), 2);
        assert_eq!(api.calls[0], ("42".to_string(), GET_STATUS.to_string()));
        assert_eq!(api.calls[1].0, "42");
        assert!(api.calls[1].1.starts_with("iterm2.set_status(status: \"background\""));
        // A failing API: one line on stderr, exit 0.
        let mut bad = Fake { fail: Some("no route".into()), ..Default::default() };
        let (code, err) = ran(Some("w0t0p0:42"), r#"{"hook_event_name":"Stop"}"#, &mut bad);
        assert_eq!((code, err.as_str()), (0, "cc-status: could not update Termurion for Stop: no route\n"));
        // A dropped status (another session's cookie) is silent.
        let mut dropped = Fake { fail: Some(DROPPED.into()), ..Default::default() };
        assert_eq!(ran(Some("w0t0p0:42"), r#"{"hook_event_name":"Stop"}"#, &mut dropped), (0, String::new()));
        // No TERM_SESSION_ID, no call.
        let mut none = Fake::default();
        assert_eq!(ran(None, r#"{"hook_event_name":"Stop"}"#, &mut none), (0, String::new()));
        assert_eq!(ran(Some("42"), r#"{"hook_event_name":"Stop"}"#, &mut none), (0, String::new()));
        for junk in ["", "[]", "{", "\u{0}\u{1}", r#"{"hook_event_name":3}"#] {
            assert_eq!(ran(Some("w0t0p0:42"), junk, &mut none), (0, String::new()), "{junk:?}");
        }
        assert!(none.calls.is_empty());
        let headers = crate::api_client::request_headers("localhost", Some("c"), None, "cc-status");
        let has = |k: &str, v: &str| headers.iter().any(|(hk, hv)| hk.eq_ignore_ascii_case(k) && hv == v);
        assert!(has("Sec-WebSocket-Protocol", "api.iterm2.com"));
        assert!(has("Origin", "http://localhost"));
        assert!(has("x-iterm2-library-version", "cc-status 1.0"));
        assert!(has("x-iterm2-advisory-name", "cc-status"));
        assert!(has("x-iterm2-disable-auth-ui", "true"));
        assert!(has("x-iterm2-cookie", "c"));
        assert!(!headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("x-iterm2-key")));
    }

    #[test]
    fn a_turn_over_with_work_running_is_background() {
        assert_eq!(BACKGROUND, "#af5fff");
        // Stop with background work reports background (purple).
        let stop = json!({"hook_event_name": "Stop", "background_tasks": [{"status": "running"}]});
        assert_eq!(mapped(stop), (Some(closed("background", BACKGROUND, BACKGROUND, Some("1 background task running"), Some(1))), 0));
        // StopFailure with stored background work reports background.
        assert_eq!(mapped(json!({"hook_event_name": "StopFailure"})), (Some(closed("background", BACKGROUND, BACKGROUND, Some("2 background tasks running"), None)), 1));
        // Notification idle_prompt with stored background work reports background.
        let idle = json!({"hook_event_name": "Notification", "notification_type": "idle_prompt"});
        assert_eq!(mapped(idle), (Some(closed("background", BACKGROUND, BACKGROUND, Some("2 background tasks running"), None)), 1));
        // SessionStart after compaction does not reset status or turn state.
        let compact = json!({"hook_event_name": "SessionStart", "source": "compact"});
        assert_eq!(mapped(compact), (None, 0));
        // Subagent activity when turn is closed and work remains reports background.
        let sub = json!({"hook_event_name": "SubagentStop", "agent_id": "a1", "background_tasks": [{"id": "a1"}, {"id": "b"}]});
        let u = map_with_state(&sub, &mut || (2, Some(false), None)).unwrap();
        assert_eq!(u.status.as_deref(), Some("background"));
        assert_eq!(u.dot_color.as_deref(), Some(BACKGROUND));
        assert_eq!(u.required_turn_open, Some(false));
        // Workgroups / session_state treat background as working.
        let st = crate::tabstatus::Status { status: Some("background".into()), ..Default::default() };
        assert_eq!(crate::session_state::reported_state(&st), crate::session_state::State::Working);

        // Runtime run_with_env queries turn_open + background_tasks via GET_STATUS so
        // SubagentStop after a closed turn keeps background instead of emitting working.
        let mut bg_api = Fake {
            status_reply: Some(json!({"background_tasks": 2, "turn_open": false, "status": "background"})),
            ..Default::default()
        };
        let mut err = Vec::new();
        let code = run_with_env(
            Some("w0t0p0:42"),
            None,
            r#"{"hook_event_name":"SubagentStop","agent_id":"a1","background_tasks":[{"id":"a1"},{"id":"b"}]}"#,
            &mut bg_api,
            &mut err,
        );
        assert_eq!((code, err.is_empty()), (0, true));
        assert_eq!(bg_api.calls.len(), 2);
        assert_eq!(bg_api.calls[0], ("42".to_string(), GET_STATUS.to_string()));
        assert!(bg_api.calls[1].1.contains("status: \"background\""), "got {}", bg_api.calls[1].1);
    }

    #[test]
    fn agent_status_reports_merge_with_the_hook() {
        use crate::claude_code::{HookFacts, OverlayResolution, ReportState, resolve_overlay};
        let closed_with_msg = HookFacts { turn_open: Some(false), background_tasks: 0, last_message: Some("All set.".into()) };
        assert_eq!(resolve_overlay(ReportState::Done, true, false, &closed_with_msg), OverlayResolution::Detail("All set.".into()));
        assert_eq!(resolve_overlay(ReportState::Idle, true, false, &closed_with_msg), OverlayResolution::Detail("All set.".into()));
        assert_eq!(resolve_overlay(ReportState::Done, true, true, &closed_with_msg), OverlayResolution::AsReported);
        assert_eq!(resolve_overlay(ReportState::Done, false, false, &closed_with_msg), OverlayResolution::AsReported);
        let closed_with_bg = HookFacts { turn_open: Some(false), background_tasks: 2, last_message: Some("Started.".into()) };
        assert_eq!(resolve_overlay(ReportState::Working, true, false, &closed_with_bg), OverlayResolution::Background(2));
        assert_eq!(resolve_overlay(ReportState::Done, true, false, &closed_with_bg), OverlayResolution::Background(2));
        assert_eq!(resolve_overlay(ReportState::Blocked, true, false, &closed_with_bg), OverlayResolution::AsReported);
        assert_eq!(resolve_overlay(ReportState::Error, true, false, &closed_with_bg), OverlayResolution::AsReported);

        // End-to-end session merge: OSC 7501 report + hook last message (in either order) show both.
        let mut sc = crate::screen::Screen::new(20, 4);
        sc.apply_agent_report(ReportState::Done, true, None);
        let hook_stop = crate::tabstatus::Update {
            pairs: vec![("status".into(), "done".into()), ("detail".into(), "All tests pass".into())],
            turn_open: Some(Some(false)),
            background_tasks: Some(0),
            ..Default::default()
        };
        sc.apply_claude_hook_update(hook_stop.clone());
        assert_eq!(sc.tab_status.status.as_deref(), Some("done"));
        assert_eq!(sc.tab_status.detail.as_deref(), Some("All tests pass"));

        // Reverse order: hook arrives before the OSC 7501 report.
        let mut sc2 = crate::screen::Screen::new(20, 4);
        sc2.apply_claude_hook_update(hook_stop);
        sc2.apply_agent_report(ReportState::Done, true, None);
        assert_eq!(sc2.tab_status.status.as_deref(), Some("done"));
        assert_eq!(sc2.tab_status.detail.as_deref(), Some("All tests pass"));

        // With background tasks running after turn ends, merged status is background whether
        // the hook arrives after Working or after Done.
        sc2.apply_claude_hook_update(crate::tabstatus::Update {
            pairs: vec![("status".into(), "background".into()), ("detail".into(), "2 background tasks running".into())],
            turn_open: Some(Some(false)),
            background_tasks: Some(2),
            ..Default::default()
        });
        assert_eq!(sc2.tab_status.status.as_deref(), Some("background"));
        assert_eq!(sc2.tab_status.detail.as_deref(), Some("2 background tasks running"));

        let mut sc3 = crate::screen::Screen::new(20, 4);
        sc3.apply_agent_report(ReportState::Working, true, None);
        sc3.apply_claude_hook_update(crate::tabstatus::Update {
            pairs: vec![("status".into(), "background".into()), ("detail".into(), "2 background tasks running".into())],
            turn_open: Some(Some(false)),
            background_tasks: Some(2),
            ..Default::default()
        });
        assert_eq!(sc3.tab_status.status.as_deref(), Some("background"));
        assert_eq!(sc3.tab_status.detail.as_deref(), Some("2 background tasks running"));
        // Repeating Working while background agents run keeps background.
        sc3.apply_agent_report(ReportState::Working, true, None);
        assert_eq!(sc3.tab_status.status.as_deref(), Some("background"));

        // Going from Done back to Working opens a new turn even if no UserPromptSubmit arrived.
        sc.apply_agent_report(ReportState::Working, true, None);
        assert_eq!(sc.tab_status.status.as_deref(), Some("working"));
        assert_eq!(sc.tab_status.turn_open, None);

        // Raw OSC 7501 bytes fed into Screen::feed parse, answer feature query, and merge with hook.
        let mut sc4 = crate::screen::Screen::new(20, 4);
        let q = sc4.feed(b"\x1b]7501;?\x07");
        assert_eq!(q, b"\x1b]7501;?\x1b\\");
        let _ = sc4.feed(b"\x1b]7501;state=done:app=claude-code\x07");
        assert_eq!(sc4.tab_status.status.as_deref(), Some("done"));
        sc4.apply_claude_hook_update(crate::tabstatus::Update {
            pairs: vec![("status".into(), "done".into()), ("detail".into(), "All tests pass".into())],
            turn_open: Some(Some(false)),
            background_tasks: Some(0),
            ..Default::default()
        });
        assert_eq!(sc4.tab_status.status.as_deref(), Some("done"));
        assert_eq!(sc4.tab_status.detail.as_deref(), Some("All tests pass"));
        let _ = sc4.feed(b"\x1b]7501;state=blocked:app=claude-code:msg=QWxsb3cgZWRpdD8\x07");
        assert_eq!(sc4.tab_status.status.as_deref(), Some("waiting"));
        assert_eq!(sc4.tab_status.detail.as_deref(), Some("Allow edit?"));
    }

    #[test]
    fn inside_zellij_reports_no_status() {
        let mut api = Fake::default();
        let mut err = Vec::new();
        let code = run_with_env(Some("w0t0p0:42"), Some("0"), r#"{"hook_event_name":"UserPromptSubmit"}"#, &mut api, &mut err);
        assert_eq!((code, err.is_empty()), (0, true));
        assert!(api.calls.is_empty(), "inside Zellij: no status sent");

        // Even an empty ZELLIJ value means inside Zellij.
        let code2 = run_with_env(Some("w0t0p0:42"), Some(""), r#"{"hook_event_name":"Stop"}"#, &mut api, &mut err);
        assert_eq!(code2, 0);
        assert!(api.calls.is_empty());

        // Without ZELLIJ, status is sent normally.
        let code3 = run_with_env(Some("w0t0p0:42"), None, r#"{"hook_event_name":"Stop"}"#, &mut api, &mut err);
        assert_eq!(code3, 0);
        assert_eq!(api.calls.len(), 1);
    }

    // ---- the hook without the app, and the agent conversation it reports (iTerm2 2825b1da4, 3b08436fa)

    /// A hook runs where there is no Termurion to report to (not started, another computer's settings
    /// file): it exits 0 at once, says nothing, and does not try again for each question it has.
    #[test]
    fn the_hook_does_nothing_without_the_app() {
        for event in [r#"{"hook_event_name":"UserPromptSubmit"}"#, r#"{"hook_event_name":"Stop"}"#, r#"{"hook_event_name":"SessionStart","session_id":"11111111-2222-3333-4444-555555555555","cwd":"/w"}"#] {
            let mut api = Fake { fail: Some(format!("{UNREACHABLE}connection refused")), ..Default::default() };
            let (code, err) = ran(Some("w0t0p0:42"), event, &mut api);
            assert_eq!((code, err.as_str()), (0, ""), "{event}");
            assert!(api.calls.len() <= 1, "one failed try ends the run: {:?}", api.calls);
        }
        // Outside any Termurion session there is no one to ask at all.
        let mut api = Fake::default();
        assert_eq!(ran(None, r#"{"hook_event_name":"Stop"}"#, &mut api), (0, String::new()));
        assert!(api.calls.is_empty());
        // The connection that failed answers the rest of its run without trying again.
        let mut lazy = Lazy::new(None, None);
        lazy.client = Some(Err("no socket".into()));
        assert_eq!(lazy.invoke("1", "x"), Err(format!("{UNREACHABLE}no socket")));
        assert_eq!(lazy.invoke("1", "y"), Err(format!("{UNREACHABLE}no socket")));
    }

    fn started(id: &str) -> Value {
        json!({"hook_event_name": "SessionStart", "session_id": id, "cwd": "/w/p", "transcript_path": "/t/x.jsonl", "source": "startup"})
    }

    const ID: &str = "0a1b2c3d-0000-4000-8000-000000000001";

    #[test]
    fn a_session_start_and_end_say_which_conversation_runs() {
        assert_eq!(ConversationChange::from_event(&started(ID)), Some(ConversationChange::Started { conversation_id: ID.into(), directory: Some("/w/p".into()), transcript: Some("/t/x.jsonl".into()) }));
        // A compaction keeps the conversation; an event without an id says nothing.
        let mut compact = started(ID);
        compact["source"] = json!("compact");
        assert_eq!(ConversationChange::from_event(&compact), None);
        assert_eq!(ConversationChange::from_event(&json!({"hook_event_name": "SessionStart"})), None);
        assert_eq!(ConversationChange::from_event(&json!({"hook_event_name": "Stop", "session_id": ID})), None);
        // Quitting on purpose is told apart from being killed.
        for (reason, quit) in [("prompt_input_exit", true), ("logout", true), ("exit", true), ("clear", false), ("other", false)] {
            let end = json!({"hook_event_name": "SessionEnd", "session_id": ID, "reason": reason});
            assert_eq!(ConversationChange::from_event(&end), Some(ConversationChange::Ended { conversation_id: ID.into(), user_quit: quit }), "{reason}");
        }
        let change = ConversationChange::from_event(&started(ID)).unwrap();
        assert_eq!(change.invocation(Agent::Claude, true), format!("iterm2.set_agent_conversation(conversation_id: \"{ID}\", agent: \"claude\", directory: \"/w/p\", transcript: \"/t/x.jsonl\")"));
        assert_eq!(change.invocation(Agent::Codex, false), format!("iterm2.set_agent_conversation(conversation_id: \"{ID}\")"));
        let quit = ConversationChange::Ended { conversation_id: ID.into(), user_quit: true };
        assert_eq!(quit.invocation(Agent::Claude, true), format!("iterm2.set_agent_conversation(conversation_id: \"{ID}\", ended: true, quit: true)"));
        // A directory with a quote or a backslash cannot open an interpolation or end the string.
        let odd = ConversationChange::Started { conversation_id: ID.into(), directory: Some("/w/\"\\(x)".into()), transcript: None };
        assert!(hook_call_allowed(&odd.invocation(Agent::Claude, true), &|_| false), "{}", odd.invocation(Agent::Claude, true));
    }

    #[test]
    fn one_off_runs_say_nothing_about_the_conversation() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for yes in [&["-p", "hi"][..], &["--print"], &["--print=x"], &["-cp"], &["--model", "x", "-p"]] {
            assert_eq!(classify_run(Agent::Claude, &a(yes)), RunMode::Headless, "{yes:?}");
        }
        for no in [&[][..], &["--resume", "x"], &["fix it"], &["--", "-p"], &["--prompt"]] {
            assert_eq!(classify_run(Agent::Claude, &a(no)), RunMode::Undetermined, "{no:?}");
        }
        assert_eq!(classify_run(Agent::Codex, &a(&["exec", "x"])), RunMode::Headless);
        assert_eq!(classify_run(Agent::Codex, &a(&["e", "x"])), RunMode::Headless);
        assert_eq!(classify_run(Agent::Codex, &a(&["--model", "e"])), RunMode::Undetermined);
        assert_eq!(classify_run(Agent::Codex, &a(&["resume"])), RunMode::Undetermined);
        // The agent is found past the shell its hook ran in; a process that cannot be read says nothing.
        let table = |pid: u32| match pid {
            30 => Some((20, a(&["-bash", "-c", "hook"]))),
            20 => Some((10, a(&["/usr/bin/claude", "-p", "x"]))),
            11 => Some((10, a(&["claude", "--resume"]))),
            _ => None,
        };
        assert_eq!(run_mode_of_agent(Agent::Claude, 30, &table), RunMode::Headless);
        assert_eq!(run_mode_of_agent(Agent::Claude, 11, &table), RunMode::Undetermined);
        assert_eq!(run_mode_of_agent(Agent::Claude, 99, &table), RunMode::Undetermined);
        assert_eq!(run_mode_of_agent(Agent::Claude, 1, &table), RunMode::Undetermined);
        // The hook's own run: a headless agent reports no conversation, an interactive one does.
        let event = started(ID).to_string();
        for (mode, calls) in [(RunMode::Headless, 1), (RunMode::Undetermined, 2)] {
            let mut api = Fake::default();
            let mut err = Vec::new();
            assert_eq!(run_agent_hook(Agent::Claude, Some("w0t0p0:42"), None, &event, &mut api, &mut err, &move || mode), 0);
            assert_eq!(api.calls.len(), calls, "{mode:?}: {:?}", api.calls);
        }
    }

    /// An app that knows only the conversation refuses the extra arguments; the hook tries again with it.
    #[test]
    fn a_start_an_older_app_refuses_is_sent_again_plain() {
        struct Picky(Vec<String>);
        impl Api for Picky {
            fn invoke(&mut self, _: &str, invocation: &str) -> Result<Value, String> {
                self.0.push(invocation.to_string());
                if invocation.contains("agent:") { Err("Undeclared argument agent".into()) } else { Ok(Value::Null) }
            }
        }
        let mut api = Picky(Vec::new());
        let change = ConversationChange::from_event(&started(ID)).unwrap();
        note_conversation(&mut api, "42", Agent::Claude, &change);
        assert_eq!(api.0.len(), 2);
        assert!(api.0[0].contains("agent:") && !api.0[1].contains("agent:") && api.0[1].contains(ID));
        // An end has nothing more to drop, so it is sent once.
        let mut api = Picky(Vec::new());
        note_conversation(&mut api, "42", Agent::Claude, &ConversationChange::Ended { conversation_id: ID.into(), user_quit: false });
        assert_eq!(api.0.len(), 1);
    }

    /// What a hook connection may run: its own functions, with every session it names one its cookie owns.
    /// Decided on the parsed call, so a blank before the colon, an escape or a nested call changes nothing.
    #[test]
    fn a_hook_names_only_sessions_it_owns() {
        let owns = |id: &str| id == "7" || id == "8";
        let ok = |t: &str| hook_call_allowed(t, &owns);
        for yes in [
            "iterm2.set_status(status: \"idle\", detail: \"a (b) 5\")",
            "iterm2.get_status()",
            "iterm2.get_background_task_count()",
            "iterm2.set_agent_conversation(conversation_id: \"a\", ended: true, quit: true)",
            "iterm2.set_status(background_tasks: 2, turn_open: -1, if_turn_open: false)",
            "iterm2.set_status(session_id: \"7\", status: \"idle\")",
            "iterm2.set_status(session_id : \"7\")",
            "iterm2.set_status(session_id:7)",
            "iterm2.add_clipping(type: \"T\", title: \"a \\\"q\\\"\", detail: \"d\")",
            "iterm2.archive_clippings()",
            "iterm2.delete_clipping(id: \"x\")",
            "iterm2.interpolate(string: \"\\(session.id) and \\(iterm2.get_status())\")",
        ] {
            assert!(ok(yes), "{yes}");
        }
        for no in [
            // Another session, however the label is spelled.
            "iterm2.set_status(session_id: \"9\", status: \"idle\")",
            "iterm2.set_status(session_id : \"9\")",
            "iterm2.get_status(session_id\\t: \"9\")",
            "iterm2.get_status(session_id:\"9\")",
            "iterm2.get_status(session_id: 9)",
            "iterm2.get_background_task_count(session_id: \"7\" + \"1\")",
            "iterm2.get_status(session_id: \"\\(1)\")",
            "iterm2.get_status(session_id: \"07\")",
            "iterm2.add_clipping(session: \"9\", type: \"a\", title: \"b\", detail: \"c\")",
            "iterm2.archive_clippings(session : \"9\")",
            "iterm2.delete_clipping(session: \"9\", id: \"x\")",
            // Functions a hook never needs, and ones a script registered.
            "iterm2.focus(session_id: \"7\")",
            "iterm2.focus()",
            "iterm2.paste()",
            "iterm2.get_profile_property(key: \"x\")",
            "iterm2.move_session(session: \"7\", destination: \"8\")",
            "iterm2.move_session_beside(session: \"7\", destination: \"7\", side: \"left\")",
            "iterm2.move_tab_to_window(tab_id: \"1\")",
            "iterm2.alert(title: \"x\")",
            "myscript.do_it(session_id: \"7\")",
            "do_it()",
            // A second call hidden in the first's arguments or in an interpolated string.
            "iterm2.set_status(detail: iterm2.focus(session_id: \"9\"))",
            "iterm2.set_status(detail: \"\\(iterm2.focus(session_id: \"9\"))\")",
            "iterm2.interpolate(string: \"\\(iterm2.get_status(session_id: \"9\"))\")",
            "iterm2.set_status(detail: &x)",
            "iterm2.set_status(status: \"idle\"",
            "",
        ] {
            assert!(!ok(no), "{no}");
        }
        // What owns a session: the cookie it presented, or with none a session without a cookie while all apps are allowed.
        let off = || false;
        let on = || true;
        assert!(hook_owns(Some("c"), Some("c"), &off));
        assert!(!hook_owns(Some("c"), Some("d"), &on) && !hook_owns(Some("c"), None, &on) && !hook_owns(Some("c"), Some(""), &on));
        assert!(hook_owns(None, None, &on) && hook_owns(None, Some(""), &on));
        assert!(!hook_owns(None, None, &off) && !hook_owns(None, Some("c"), &on));
        // The setting is read last: not at all when a cookie decides.
        assert!(!hook_owns(None, Some("c"), &|| panic!("read the file for a session with a cookie")));
        // The guard in the app: every call is judged by what the cookie owns, before anything runs, and a refusal stays.
        let code = include_str!("app/api_requests.rs").split("#[cfg(test)]").next().unwrap();
        let guard = &code[code.find("if let Some(presented) = self.api_hooks.get(&conn) {").unwrap()..code.find("let scope = match target {").unwrap()];
        assert!(guard.contains("crate::cc_status::hook_may_run(inv,"));
        assert!(guard.contains("hook_may_invoke(own_session, matches!(target, Target::App)") && guard.contains("if !owns {"));
        assert_eq!(code.matches("crate::api_auth::allow_all_apps_now").count(), 1, "one reader of the setting");
    }

    /// `it2 session list --format` builds its text with pure helpers: a hook may call them, in its own
    /// session, and nothing that reads or changes anything else.
    #[test]
    fn a_hook_may_call_the_pure_string_helpers() {
        let owns = |id: &str| id == "7";
        let ok = |t: &str| hook_call_allowed(t, &owns);
        for yes in [
            "iterm2.urlEncode(string: \"a b&c\")",
            "iterm2.urlEncode(string: \"\\(session.name)\")",
            "iterm2.escape_html(string: \"\\(session.name)\")",
            "iterm2.count(array: [1, 2])",
            "iterm2.with_alpha(color: \"#fff\", alpha: 0.5)",
            "iterm2.interpolate(string: \"\\(iterm2.urlEncode(string: session.name))\")",
        ] {
            assert!(ok(yes), "{yes}");
        }
        for no in [
            // A pure helper does not carry a second call out of the allowlist.
            "iterm2.urlEncode(string: iterm2.focus(session_id: \"7\"))",
            "iterm2.urlEncode(string: \"x\", session_id: \"9\")",
            "iterm2.get_profile_property(key: \"Name\")",
            "iterm2.urlEncode(string: &x)",
        ] {
            assert!(!ok(no), "{no}");
        }
        // Each is a catalog function with no side effect to turn off (no placeholder), and takes no session.
        for name in HOOK_PURE_FUNCTIONS {
            let b = crate::builtin_fns::catalog().iter().find(|b| b.name == name && b.on == crate::builtin_fns::On::Function).unwrap_or_else(|| panic!("{name}"));
            assert!(b.placeholder.is_none() && b.defaults.is_empty(), "{name} must be pure and read-only");
        }
    }

    /// The decision parses before it reads anything, and the allow-all file is read at most once per
    /// invocation, however many sessions it names; a hook whose pane has a cookie never reads it.
    #[test]
    fn a_hook_invocation_parses_first_and_reads_the_allow_all_file_once() {
        use std::cell::Cell;
        let reads = Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            true
        };
        let run = |inv: &str, target: Option<u64>, cookie_of: &dyn Fn(u64) -> Option<&'static str>| {
            let once = Once::new(&read);
            hook_may_run(inv, target, &|p| hook_owns(None, cookie_of(p), &|| once.get()))
        };
        let none = |_: u64| None;
        // Refused by its text, however many sessions it names: nothing is read.
        assert!(!run("iterm2.focus(session_id: \"7\")", Some(7), &none));
        assert!(!run("not a call", Some(7), &none));
        assert!(!run("iterm2.set_status(status: \"idle\"", Some(7), &none));
        assert_eq!(reads.get(), 0, "an invocation that is refused reads nothing");
        // Allowed, naming three sessions of its own and a target: one read.
        let inv = "iterm2.set_status(session_id: \"7\", detail: \"\\(iterm2.get_status(session_id: \"7\"))\" + \"\\(iterm2.get_status(session_id: \"7\"))\")";
        assert!(run(inv, Some(7), &none));
        assert_eq!(reads.get(), 1, "one read for the whole invocation");
        // A session with a cookie of its own decides without the file.
        reads.set(0);
        assert!(!run("iterm2.get_status()", Some(7), &|_| Some("c")), "no cookie presented, a cookie on the pane");
        assert_eq!(reads.get(), 0);
        // `Once` itself.
        let once = Once::new(&read);
        assert!(once.get() && once.get() && once.get());
        assert_eq!(reads.get(), 1);
    }

    #[test]
    fn a_windows_command_line_splits_like_commandlinetoargvw() {
        let w = split_windows_command_line;
        assert_eq!(w(r#"claude.exe -p "two words" x"#), ["claude.exe", "-p", "two words", "x"]);
        assert_eq!(w(r#""C:\Program Files\claude\claude.exe" plugin list"#), [r"C:\Program Files\claude\claude.exe", "plugin", "list"]);
        assert_eq!(w(r#"c a\"b"#), ["c", "a\"b"], "backslash-quote is a quote");
        assert_eq!(w(r#"c "a\\" b"#), ["c", r"a\", "b"], "two backslashes before a closing quote are one");
        assert_eq!(w(r#"c a\\b a\b"#), ["c", r"a\\b", r"a\b"], "backslashes elsewhere are literal");
        assert_eq!(w(r#"c "say \"hi -p\" now""#), ["c", "say \"hi -p\" now"]);
        assert_eq!(w(r#"c "" d"#), ["c", "", "d"]);
        assert_eq!(w(r#"c "a ""b"" c""#), ["c", "a \"b\" c"]);
        assert_eq!(w("  c   d  "), ["c", "d"]);
        assert!(w("").is_empty() && w("   ").is_empty());
        assert_eq!(w(r#"c "unclosed one"#), ["c", "unclosed one"]);
    }

    #[test]
    fn tree_changed_reports_file_tools_on_post_tool_use_only() {
        for tool in ["Edit", "Write", "MultiEdit", "NotebookEdit", "Bash", "apply_patch", "mcp__fs__write"] {
            assert!(tool_may_have_changed_files(&serde_json::json!({"hook_event_name": "PostToolUse", "tool_name": tool})), "{tool}");
            assert!(!tool_may_have_changed_files(&serde_json::json!({"hook_event_name": "PreToolUse", "tool_name": tool})), "{tool}");
        }
        for tool in ["Read", "Grep", "Glob", "TodoWrite", "Task", "Agent", "WebFetch"] {
            assert!(!tool_may_have_changed_files(&serde_json::json!({"hook_event_name": "PostToolUse", "tool_name": tool})), "{tool}");
        }
        let u = Update { tree_changed: true, ..Default::default() };
        assert!(u.invocation().contains("tree_changed: true"));
    }

    /// The watches Claude Code opens for a published artifact (iTerm2 8d6de11ab's payloads).
    fn artifact_watches() -> Vec<Value> {
        vec![
            json!({"id": "s3bo587zh", "type": "monitor", "status": "running", "description": "live updates for artifact https://claude.ai/artifact/0b5c3f1e-7d2a-4e8b-9f61-2c4d8a1e5b70 (auto-armed on publish)"}),
            json!({"id": "s7kq2m4xd", "type": "monitor", "status": "running", "description": "presence on artifact https://claude.ai/artifact/0b5c3f1e-7d2a-4e8b-9f61-2c4d8a1e5b70"}),
            json!({"id": "s2nf8r1tc", "type": "monitor", "status": "running", "description": "live updates for artifact https://claude.ai/artifact/9e2d6a4b-1c3f-4b7e-8a05-6f1d2c9b3e48 (watch requested)"}),
            json!({"id": "s8wd4j6ya", "type": "monitor", "status": "running", "description": "deploy events from status.example.com"}),
        ]
    }

    #[test]
    fn artifact_watch_monitors_are_not_background_tasks() {
        assert_eq!(background_count(&json!({"background_tasks": artifact_watches()}), None), Some(0));
        let stop = json!({"hook_event_name": "Stop", "background_tasks": artifact_watches(), "last_assistant_message": "PUBLISHED"});
        let u = mapped(stop).0.unwrap();
        assert_eq!((u.status.as_deref(), u.background_tasks), (Some("idle"), Some(0)));
        // SubagentStop: the agent that stopped is still listed, next to the watches.
        let mut tasks = artifact_watches();
        tasks.push(json!({"id": "agent-1", "type": "subagent", "status": "running", "agent_type": "general-purpose", "description": "sleep then DONE"}));
        assert_eq!(background_count(&json!({"background_tasks": tasks}), Some("agent-1")), Some(0));
    }

    #[test]
    fn bash_monitor_still_counts() {
        let mut tasks = artifact_watches();
        tasks.extend([
            json!({"id": "b1x9v3k7q", "type": "shell", "status": "running", "description": "sleep a minute", "command": "sleep 60"}),
            json!({"id": "b4c8z2j6w", "type": "monitor", "status": "running", "description": "errors in build.log", "command": "tail -f build.log"}),
            json!({"id": "m9t5h1n3r", "type": "monitor", "status": "running", "description": "new items in the review queue", "server": "review", "tool": "watch_queue"}),
            json!({"id": "s5g2p8c3m", "type": "monitor", "status": "running", "description": "a Bash monitor with a websocket-style ID", "command": "tail -f server.log"}),
            json!({"id": "s6v1x4b9e", "type": "monitor", "status": "running", "description": "an MCP monitor with a websocket-style ID", "server": "review", "tool": "watch_queue"}),
            json!({"id": "s9a3k7r2f", "type": "subagent", "status": "running", "description": "a subagent with a websocket-style ID"}),
        ]);
        assert_eq!(background_count(&json!({"background_tasks": tasks}), None), Some(6));
    }

    #[test]
    fn monitor_with_another_id_shape_still_counts() {
        let tasks = [
            json!({"id": "q4d7h2n8v", "type": "monitor", "status": "running", "description": "a monitor of a kind this hook does not know"}),
            json!({"id": "s-watch-1", "type": "monitor", "status": "running", "description": "an ID that is not one Claude Code makes"}),
            json!({"id": "s3bo587z", "type": "monitor", "status": "running", "description": "one short"}),
            json!({"id": "s3bo587zhq", "type": "monitor", "status": "running", "description": "one long"}),
            json!({"id": "s3bo587zH", "type": "monitor", "status": "running", "description": "a capital"}),
        ];
        assert_eq!(background_count(&json!({"background_tasks": tasks}), None), Some(5));
    }
}
