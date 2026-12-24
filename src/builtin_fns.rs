//! iTerm2's built-in functions and methods (`BIF`, `BF/`, `PS:23440-23578`,
//! `PTYTab.m:7893-7953`, `PseudoTerminal.m:15993-16225`): the catalog of names, argument
//! types, optional arguments, defaults from the scope and side-effect placeholders, the
//! functions that need no app, and the texts. The app runs the rest (`app::builtin_ui`).

use std::collections::BTreeMap;

use crate::expr::{self, Value};

/// The built-ins' namespace.
pub const NAMESPACE: &str = "iterm2";

/// An argument's type: iTerm2's `NSString`, `NSNumber` (booleans too), `NSArray`, or
/// `NSObject` (anything).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    Str,
    Num,
    Array,
    Any,
}

/// What a built-in runs on: a plain function, or a method of a session, tab or window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum On {
    Function,
    Session,
    Tab,
    Window,
}

/// A built-in: its name in the namespace, what it runs on, its arguments, those that may be
/// left out, the arguments filled from a scope path when not given, and the answer when side
/// effects are off.
#[derive(Debug)]
pub struct Builtin {
    pub name: &'static str,
    pub on: On,
    pub args: &'static [(&'static str, Ty)],
    pub optional: &'static [&'static str],
    pub defaults: &'static [(&'static str, &'static str)],
    pub placeholder: Option<&'static str>,
}

const fn f(name: &'static str, args: &'static [(&'static str, Ty)], optional: &'static [&'static str], defaults: &'static [(&'static str, &'static str)], placeholder: Option<&'static str>) -> Builtin {
    Builtin { name, on: On::Function, args, optional, defaults, placeholder }
}

const fn m(on: On, name: &'static str, args: &'static [(&'static str, Ty)], optional: &'static [&'static str], placeholder: Option<&'static str>) -> Builtin {
    Builtin { name, on, args, optional, defaults: &[], placeholder }
}

/// The ported built-ins (`BIF:164-183`, `PS:815`, `PTYTab.m:335`, and the objects'
/// `objectMethodRegistry`). The session id default is `iTermVariableKeySessionID` ("id"),
/// the tab id's `iTermVariableKeyTabID` ("id").
static CATALOG: [Builtin; 40] = [
    f("add_clipping", &[("type", Ty::Str), ("title", Ty::Str), ("detail", Ty::Str)], &[], &[("session", "id")], Some("[add_clipping]")),
    f("archive_clippings", &[], &[], &[("session", "id")], Some("[archive_clippings]")),
    f("delete_clipping", &[("id", Ty::Str)], &[], &[("session", "id")], Some("[delete_clipping]")),
    f("count", &[("array", Ty::Array)], &[], &[], None),
    f("alert", &[("title", Ty::Str), ("subtitle", Ty::Str), ("buttons", Ty::Array), ("window_id", Ty::Any)], &["window_id"], &[("window_id", "")], Some("[alert]")),
    f("get_string", &[("title", Ty::Str), ("subtitle", Ty::Str), ("placeholder", Ty::Str), ("defaultValue", Ty::Str), ("window_id", Ty::Any)], &["window_id"], &[], Some("[get_string]")),
    f("focus", &[], &[], &[("session_id", "id")], Some("[focus]")),
    f("set_status_bar_component_unread_count", &[("identifier", Ty::Str), ("count", Ty::Num)], &[], &[], Some("[set_status_bar_component_unread_count]")),
    f("paste", &[], &[], &[("session_id", "id")], Some("[paste]")),
    f("get_profile_property", &[("key", Ty::Str)], &[], &[("session_id", "id")], None),
    f("with_alpha", &[("color", Ty::Str), ("alpha", Ty::Num)], &[], &[], None),
    f("urlEncode", &[("string", Ty::Str)], &[], &[], None),
    f(
        "set_status",
        &[
            ("status", Ty::Str),
            ("text_color", Ty::Str),
            ("dot_color", Ty::Str),
            ("detail", Ty::Str),
            ("background_tasks", Ty::Num),
            ("progress", Ty::Str),
            ("expires_on", Ty::Str),
            ("then_status", Ty::Str),
            ("then_text_color", Ty::Str),
            ("then_dot_color", Ty::Str),
            ("then_detail", Ty::Str),
            ("turn_open", Ty::Num),
            ("if_turn_open", Ty::Num),
            ("agent", Ty::Str),
            ("tree_changed", Ty::Num),
        ],
        &["status", "text_color", "dot_color", "detail", "background_tasks", "progress", "expires_on", "then_status", "then_text_color", "then_dot_color", "then_detail", "turn_open", "if_turn_open", "agent", "tree_changed"],
        &[("session_id", "id")],
        Some("[set_status]"),
    ),
    f("get_background_task_count", &[], &[], &[("session_id", "id")], None),
    f("get_status", &[], &[], &[("session_id", "id")], None),
    // The agent hook's report of the conversation a session runs, for the offer to resume it after a
    // restart. Its session is the invocation's own (the default), never named by the hook.
    f(
        "set_agent_conversation",
        &[("conversation_id", Ty::Str), ("ended", Ty::Num), ("quit", Ty::Num), ("agent", Ty::Str), ("directory", Ty::Str), ("transcript", Ty::Str)],
        &["ended", "quit", "agent", "directory", "transcript"],
        &[("session_id", "id")],
        Some("[set_agent_conversation]"),
    ),
    f("move_tab_to_window", &[], &[], &[("tab_id", "id")], Some("[move_tab_to_window]")),
    // A value to show as text: any type, and a null (an unset `name?`) gives an empty string.
    f("escape_html", &[("string", Ty::Any)], &["string"], &[], None),
    f("move_session", &[("session", Ty::Str), ("destination", Ty::Str), ("vertical", Ty::Num), ("before", Ty::Num)], &[], &[], Some("[move_session]")),
    f("move_session_beside", &[("session", Ty::Str), ("destination", Ty::Str), ("side", Ty::Str)], &[], &[], Some("[move_session_beside]")),
    // Its argument, already interpolated in the caller's scope (a string literal in an invocation is an
    // interpolated string); `it2 session list --format` uses it.
    f("interpolate", &[("string", Ty::Str)], &[], &[], None),
    // The session showing a tmux pane (`SetStatusBuiltInFunction.swift`, app context). An empty
    // origin is this computer; it names no conductor, since Termurion has none.
    f("session_id_for_tmux_pane", &[("socket_path", Ty::Str), ("server_pid", Ty::Num), ("pane", Ty::Num), ("origin", Ty::Str)], &[], &[], None),
    f("set_tab_group_parent", &[("group_id", Ty::Str), ("parent_group_id", Ty::Str)], &[], &[], Some("[set_tab_group_parent]")),
    f("set_workgroup_member_variable", &[("session_id", Ty::Str), ("name", Ty::Str), ("variable", Ty::Str), ("json_value", Ty::Str)], &[], &[], Some("[set_workgroup_member_variable]")),
    f("create_floating_pane", &[("tab_id", Ty::Str), ("profile", Ty::Str)], &["profile"], &[], Some("[create_floating_pane]")),
    f("dock_floating_pane", &[("session", Ty::Str)], &[], &[], Some("[dock_floating_pane]")),
    f("set_floating_pane_frame", &[("session", Ty::Str), ("x", Ty::Num), ("y", Ty::Num), ("width", Ty::Num), ("height", Ty::Num)], &[], &[], Some("[set_floating_pane_frame]")),
    f("raise_floating_pane", &[("session", Ty::Str), ("to_front", Ty::Num)], &["to_front"], &[], Some("[raise_floating_pane]")),
    m(On::Session, "set_name", &[("name", Ty::Str)], &[], Some("[set_name]")),
    m(On::Session, "run_tmux_command", &[("command", Ty::Str)], &[], Some("[run_tmux_command]")),
    m(On::Session, "set_status_bar_component_unread_count", &[("identifier", Ty::Str), ("count", Ty::Num)], &[], Some("[set_status_bar_component_unread_count]")),
    m(On::Session, "stop_coprocess", &[], &[], Some("[stop_coprocess]")),
    m(On::Session, "get_coprocess", &[], &[], None),
    m(On::Session, "run_coprocess", &[("commandLine", Ty::Str), ("mute", Ty::Num)], &["mute"], Some("[run_coprocess]")),
    m(On::Session, "get_time_offset", &[], &[], None),
    m(On::Session, "browser_eval_js", &[("js", Ty::Str)], &[], Some("[browser_eval_js]")),
    // Hides or shows a browser session's toolbar (iTerm2 3fdf2ae81). The session is the method's receiver.
    m(On::Session, "browser_set_toolbar_hidden", &[("hidden", Ty::Num)], &[], Some("[browser_set_toolbar_hidden]")),
    m(On::Tab, "set_title", &[("title", Ty::Str)], &[], Some("[set_title]")),
    m(On::Tab, "select_pane_in_direction", &[("direction", Ty::Str)], &[], Some("[select_pane_in_direction]")),
    m(On::Window, "set_title", &[("title", Ty::Str)], &[], Some("[set_title]")),
];

pub fn catalog() -> &'static [Builtin] {
    &CATALOG
}

impl Builtin {
    /// `iterm2.<name>`.
    pub fn fq_name(&self) -> String {
        format!("{NAMESPACE}.{}", self.name)
    }

    fn ty(&self, arg: &str) -> Option<Ty> {
        self.args.iter().find(|(n, _)| *n == arg).map(|(_, t)| *t)
    }
}

/// The built-in on `on` a call's signature names: its fully qualified name, and argument
/// names holding every required argument and only known ones (iTerm2 registers every
/// combination of the optional arguments, `BIF:20-33`, and matches methods the same way,
/// `BIF:494-520`).
pub fn find(on: On, signature: &str) -> Option<&'static Builtin> {
    let (fq, rest) = signature.split_once('(')?;
    let list = rest.strip_suffix(')')?;
    let names: Vec<&str> = if list.is_empty() { Vec::new() } else { list.split(',').collect() };
    CATALOG.iter().find(|b| {
        b.on == on
            && b.fq_name() == fq
            && names.iter().all(|n| b.ty(n).is_some())
            && b.args.iter().all(|(n, _)| b.optional.contains(n) || names.contains(n))
    })
}

/// A signature of a built-in on `on` with fully qualified name `fq`, for the unregistered
/// text's "similarly named function" (`signatureOfAnyRegisteredFunctionWithName:`).
pub fn similar(on: On, fq: &str) -> Option<String> {
    let b = CATALOG.iter().find(|b| b.on == on && b.fq_name() == fq)?;
    let names: Vec<&str> = b.args.iter().map(|(n, _)| *n).collect();
    Some(expr::signature(Some(NAMESPACE), b.name, &names))
}

/// The explicit arguments plus each default not given whose path has a value in the scope
/// (`BIF:251-263`).
pub fn amend(b: &Builtin, explicit: &BTreeMap<String, Value>, scope: &dyn expr::Scope) -> BTreeMap<String, Value> {
    let mut out = explicit.clone();
    for (arg, path) in b.defaults {
        if explicit.contains_key(*arg) {
            continue;
        }
        if let Some(v) = scope.value(path) {
            out.insert(arg.to_string(), v);
        }
    }
    out
}

/// iTerm2's `typeCheckParameters:` (`BIF:106-127`) over the explicit arguments: a null for an
/// optional argument passes, an unknown name is an invalid argument, a value of another type a
/// mismatch.
pub fn type_check(b: &Builtin, explicit: &BTreeMap<String, Value>) -> Result<(), String> {
    for (name, v) in explicit {
        if v.is_null() && b.optional.contains(&name.as_str()) {
            continue;
        }
        let Some(want) = b.ty(name) else { return Err(invalid_argument(name, b.name)) };
        let fits = match want {
            Ty::Str => v.is_string(),
            Ty::Num => v.is_number() || v.is_boolean(),
            Ty::Array => v.is_array(),
            Ty::Any => true,
        };
        if !fits {
            return Err(type_mismatch(name, want, Some(v)));
        }
    }
    Ok(())
}

/// `iterm2.count(array:)` (`BIF:318-338`).
pub fn count(v: Option<&Value>) -> Result<Value, String> {
    match v {
        None | Some(Value::Null) => Err("Array argument must be non-null".into()),
        Some(Value::Array(a)) => Ok(Value::from(a.len())),
        Some(other) => Err(format!("Argument must be an array (was {})", expr::type_name(other))),
    }
}

/// `iterm2.urlEncode(string:)` (`BIF:365-389`): percent-encoded outside
/// `URLQueryAllowedCharacterSet`.
pub fn url_encode(v: Option<&Value>) -> Result<Value, String> {
    let s = match v {
        None | Some(Value::Null) => return Err("string argument must be non-null".into()),
        Some(Value::String(s)) => s,
        Some(other) => return Err(format!("Argument must be a string (was {})", expr::type_name(other))),
    };
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"!$&'()*+,-./:;=?@_~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(Value::String(out))
}

/// `getHashColorRed:green:blue:` (`NSStringITerm.m:2620-2662`): `#rgb`, `#rrggbb` or
/// `#rrrrggggbbbb`, as 16-bit components. Every digit must be hex.
fn hash_color(s: &str) -> Option<[u16; 3]> {
    let digits = s.strip_prefix('#').filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let n = |t: &str| u16::from_str_radix(t, 16).ok();
    match digits.len() {
        3 => {
            let d: Vec<u16> = digits.chars().map(|c| n(&c.to_string()).map(|v| v * 0x1111)).collect::<Option<_>>()?;
            Some([d[0], d[1], d[2]])
        }
        6 => Some([n(&digits[0..2])? * 257, n(&digits[2..4])? * 257, n(&digits[4..6])? * 257]),
        12 => Some([n(&digits[0..4])?, n(&digits[4..8])?, n(&digits[8..12])?]),
        _ => None,
    }
}

/// A color `set_status` accepts (`iTermSRGBColorFromHexString`).
pub fn is_hash_color(s: &str) -> bool {
    hash_color(s).is_some()
}

/// `iterm2.with_alpha(color:, alpha:)` (`BF/ColorAlphaBuiltInFunction.swift:20-54`).
pub fn with_alpha(color: &str, alpha: f64) -> Result<Value, String> {
    // `colorFromHexString:allowingAlpha:YES` (`NSColor+iTerm.m:963-1014`): eight digits carry
    // an alpha, which the new one replaces.
    let rgb = match color.strip_prefix('#') {
        // Checked as characters first: a byte count of 8 may split a multibyte character.
        Some(d) if d.len() == 8 && d.is_ascii() => {
            if !d[6..].bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(cannot_parse_color(color));
            }
            format!("#{}", &d[..6])
        }
        _ => color.to_string(),
    };
    let c = hash_color(&rgb).ok_or_else(|| cannot_parse_color(color))?;
    // `hexStringForDictionary:` truncates each component to 8 bits.
    let byte = |v: u16| (f64::from(v) / 65535.0 * 255.0 + 1e-9) as u8;
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    Ok(Value::String(format!("#{:02x}{:02x}{:02x}{a:02x}", byte(c[0]), byte(c[1]), byte(c[2]))))
}

/// `iterm2.escape_html(string:)` (`BF/EscapeHTMLBuiltInFunction.swift`, iTerm2 3c658db0b): the
/// characters HTML gives a meaning become entities, so a value can sit in lightweight HTML
/// without being read as markup. Any value is shown as plain interpolation shows it; null or
/// nothing is an empty string.
pub fn escape_html(v: Option<&Value>) -> Value {
    let text = v.map(expr::to_text).unwrap_or_default();
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    Value::String(out)
}

// `move_session` and `move_session_beside` (`BF/MoveSessionBuiltInFunction.swift`, adc5b788e).
pub const MOVE_INVALID_ARGUMENT: &str = "Invalid argument";
pub const MOVE_INVALID_SESSION_ID: &str = "Invalid session ID";
pub const MOVE_INCOMPATIBLE: &str = "Sessions are not compatible";
pub const MOVE_NO_TAB: &str = "Session has no tab";
pub const MOVE_LOCKED: &str = "Can't move locked session";
pub const MOVE_DEST_FLOATING: &str = "Can\u{2019}t move a session into a floating pane";
pub const MOVE_INVALID_SIDE: &str = "The side must be left, right, above, or below";

/// Where `move_session` puts the moved session. For a horizontal split `before: true` puts it
/// below the destination, the opposite of what the docs say; scripts may depend on that, so it
/// is kept as it always was and `move_session_beside` is the one to use.
pub fn move_session_half(vertical: bool, before: bool) -> crate::pane_move::Half {
    use crate::pane_move::Half;
    match (vertical, before) {
        (false, false) => Half::North,
        (false, true) => Half::South,
        (true, false) => Half::East,
        (true, true) => Half::West,
    }
}

/// The half of the destination a `move_session_beside` side names.
pub fn move_session_side(side: &str) -> Option<crate::pane_move::Half> {
    use crate::pane_move::Half;
    match side {
        "left" => Some(Half::West),
        "right" => Some(Half::East),
        "above" => Some(Half::North),
        "below" => Some(Half::South),
        _ => None,
    }
}

// `browser_eval_js(js:)` (`PTYSession.m` browserEvalJS, iTerm2 2c11be0df 57695ac60). The first
// use on an origin asks, and the answer is remembered per origin. Only http and https pages
// can be scripted, and the page's own `location.origin` names the origin (never the URL a
// pending navigation points to).

/// The warning identifier prefix, so a remembered answer is `NoSyncBrowserJavaScriptAllowed_<origin>`.
pub const EVAL_JS_ID_PREFIX: &str = "NoSyncBrowserJavaScriptAllowed_";
/// Errors a script sees.
pub const EVAL_JS_NOT_BROWSER: &str = "browser_eval_js is only supported in browser sessions.";
pub const EVAL_JS_NOT_WEB_PAGE: &str = "browser_eval_js requires an http or https page.";
pub const EVAL_JS_DENIED: &str = "The user denied permission to run JavaScript.";
pub const EVAL_JS_CLOSED: &str = "The browser session closed before the JavaScript could run.";
pub const EVAL_JS_MOVED: &str = "The page navigated to a different site before the JavaScript could run.";
pub const EVAL_JS_NO_RESULT: &str = "The JavaScript did not produce a result.";
/// The most JavaScript one call may carry (Termurion's bound).
pub const EVAL_JS_MAX: usize = 1 << 20;
pub const EVAL_JS_TOO_BIG: &str = "The JavaScript is too long.";

/// Why a browser built-in cannot run on this OS: returns `None` when a browser engine is
/// available (`WebView2` on Windows, `WKWebView` on macOS, or `termurion-web-gtk` beside the
/// binary on Linux), else `"Browser is not available on <OS> yet"`.
pub fn browser_unavailable() -> Option<String> {
    crate::platform::browser::available().err().map(|u| u.to_string())
}

/// Why `browser_eval_js` cannot run on this OS (see `browser_unavailable`).
pub fn eval_js_unavailable() -> Option<String> {
    browser_unavailable()
}

/// What `browser_set_toolbar_hidden` says to a session that is not a browser (`PTYSession.m`).
pub const TOOLBAR_NOT_BROWSER: &str = "browser_set_toolbar_hidden is only supported in browser sessions";

/// The origin of a page as the page names it (`location.origin`): scheme, host and a port that is
/// not the scheme's own, lowercased, nothing else. None for any other scheme, an opaque origin
/// ("null"), a user name, a path or anything not shaped like an origin, so one approval never
/// covers more than one scheme, host and port.
pub fn js_origin(text: &str) -> Option<String> {
    let (scheme, rest) = text.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "https" => 443,
        "http" => 80,
        _ => return None,
    };
    let (host, port) = if let Some(v6) = rest.strip_prefix('[') {
        let (addr, tail) = v6.split_once(']')?;
        if addr.is_empty() || !addr.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.') {
            return None;
        }
        let port = match tail {
            "" => None,
            t => Some(t.strip_prefix(':')?),
        };
        (format!("[{}]", addr.to_ascii_lowercase()), port)
    } else {
        let (host, port) = match rest.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (rest, None),
        };
        if host.is_empty() || host.len() > 253 || !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_') {
            return None;
        }
        (host.to_ascii_lowercase(), port)
    };
    let port = match port {
        None | Some("") => default_port,
        Some(p) if p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) => p.parse::<u32>().ok().filter(|n| (1..=65535).contains(n))?,
        Some(_) => return None,
    };
    Some(if port == default_port { format!("{scheme}://{host}") } else { format!("{scheme}://{host}:{port}") })
}

/// The warning that asks whether scripts may run JavaScript on `origin`: OK then Cancel, remembered
/// permanently under `NoSyncBrowserJavaScriptAllowed_<origin>`. A remembered OK means allowed and a
/// remembered Cancel means denied, as iTerm2 (cancelLabel nil).
pub fn eval_js_spec(origin: &str, script: &str) -> crate::warnings::Spec {
    crate::warnings::Spec {
        id: Some(format!("{EVAL_JS_ID_PREFIX}{origin}")),
        kind: crate::warnings::Kind::Permanent,
        heading: format!("{script} wants to run JavaScript in this browser session."),
        text: format!("Allow scripts to read and control pages on {origin}?"),
        labels: vec!["OK".to_string(), "Cancel".to_string()],
        cancel: None,
        never_remember: Vec::new(),
        link: None,
    }
}

/// What an answered prompt does. The call only goes ahead when the person chose OK and the script
/// is still waiting: a prompt answered after the script's call timed out (its token is gone)
/// runs nothing and remembers nothing, so a script that retried never acts twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvalAnswer {
    pub remember: bool,
    pub run: bool,
}

pub fn eval_js_answer(waiting: bool, index: usize, checked: bool) -> EvalAnswer {
    EvalAnswer { remember: waiting && checked, run: waiting && index == 0 }
}

/// The JavaScript a call runs in the page world. The script's text is only ever a JSON string
/// literal, compiled after the origin check as a standalone async function body, so nothing in it
/// can end the wrapper and run outside the guard. The answer is a plain string, never an object:
/// a page that navigated away could otherwise hand back a thenable or an object of its own making
/// and pass for a success. "n" means the page is no longer at `origin` (the one the person
/// approved, checked in this same evaluation), "j" plus the result as JSON text (`undefined` is
/// "null"), "e" plus the exception's text.
pub fn eval_js_expression(origin: &str, js: &str) -> String {
    let lit = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        "(async function() {{\nif (location.origin !== {origin}) {{ return \"n\"; }}\ntry {{\nconst AF = (async function() {{}}).constructor;\nconst r = await AF({body})();\nreturn \"j\" + (JSON.stringify(r === undefined ? null : r) ?? \"null\");\n}} catch (e) {{ return \"e\" + String(e); }}\n}})()",
        origin = lit(origin),
        body = lit(js)
    )
}

/// What a script is told of the page's answer to `eval_js_expression`: the JSON text of the
/// result, or one of iTerm2's error texts. Anything but one of the three tagged strings is no
/// result.
pub fn eval_js_outcome(answer: &Value) -> Result<Value, String> {
    let Some(text) = answer.as_str() else { return Err(EVAL_JS_NO_RESULT.to_string()) };
    match text.split_at_checked(1) {
        Some(("j", json)) => Ok(Value::String(json.to_string())),
        Some(("e", msg)) => Err(eval_js_exception(msg)),
        Some(("n", "")) => Err(EVAL_JS_MOVED.to_string()),
        _ => Err(EVAL_JS_NO_RESULT.to_string()),
    }
}

/// The script name a prompt shows: its characters minus control, format, line and paragraph
/// separator ones (a name could otherwise reorder or hide the question's own text), at most 80,
/// None when nothing visible is left.
pub fn script_label(name: &str) -> Option<String> {
    use unicode_general_category::{get_general_category as cat, GeneralCategory as G};
    let kept: String = name.chars().filter(|&c| !matches!(cat(c), G::Control | G::Format | G::LineSeparator | G::ParagraphSeparator)).take(80).collect();
    Some(kept).filter(|n| !n.trim().is_empty())
}

pub fn eval_js_exception(message: &str) -> String {
    format!("JavaScript exception: {message}")
}

/// `set_status_bar_component_unread_count` refuses a count below zero (iTerm2 7837941a9): the
/// badge cannot show one, and the count would be kept for every later rebuild.
pub const NEGATIVE_UNREAD_COUNT: &str = "The unread count must not be negative";

pub fn unread_count_error(count: i64) -> Option<&'static str> {
    (count < 0).then_some(NEGATIVE_UNREAD_COUNT)
}

/// `select_pane_in_direction`'s direction (`PTYTab.m:7927-7942`).
pub fn direction(s: &str) -> Option<crate::layout::Dir> {
    use crate::layout::Dir;
    match s {
        "left" => Some(Dir::Left),
        "right" => Some(Dir::Right),
        "above" => Some(Dir::Up),
        "below" => Some(Dir::Down),
        _ => None,
    }
}

/// What a method's receiver id names: a window when it starts `pty-`, else a session or a tab,
/// the one whose catalog has the signature (a session when both or neither do).
pub fn receiver_kind(id: &str, pane: bool, tab: bool, window: bool, sig: &str) -> Option<On> {
    if id.starts_with("pty-") {
        return window.then_some(On::Window);
    }
    match (pane, tab) {
        (true, true) if find(On::Session, sig).is_none() && find(On::Tab, sig).is_some() => Some(On::Tab),
        (true, _) => Some(On::Session),
        (false, true) => Some(On::Tab),
        (false, false) => None,
    }
}

/// `NSAlertFirstButtonReturn`: `alert` answers it plus the button's index.
pub const ALERT_FIRST_BUTTON: i64 = 1000;

pub const NO_SUCH_SESSION: &str = "No such session";
pub const MISSING_SESSION_ID: &str = "Missing session_id. This shouldn\u{2019}t happen so please report a bug.";
pub const NO_SUCH_TAB: &str = "No such tab";
pub const TAB_HAS_NO_WINDOW: &str = "Tab has no window";
pub const ONLY_ONE_TAB: &str = "Window has only one tab";
pub const WINDOW_FAILED: &str = "Failed to create new window";
pub const MISSING_ARGUMENT: &str = "Missing required argument";
/// `DeleteClipping.MissingArgument`.
pub const DELETE_CLIPPING_MISSING_ARGUMENT: &str = "Missing required argument";
/// `Interpolate.MissingArgument`.
/// `SessionIDForTmuxPane.MissingArgument`.
pub const TMUX_PANE_MISSING_ARGUMENT: &str = "Missing required argument";
pub const INTERPOLATE_MISSING_ARGUMENT: &str = "interpolate requires a string";

/// `DeleteClipping.NotFound`: the ID is the one `add_clipping` answered.
pub fn delete_clipping_not_found(id: &str) -> String {
    format!("No clipping with ID {id}")
}
pub const INVALID_DIRECTION: &str = "Invalid direction. Should be left, right, above or below.";
pub const INVALID_TEXT_COLOR: &str = "Invalid text_color (expected #rrggbb)";
pub const INVALID_DOT_COLOR: &str = "Invalid dot_color (expected #rrggbb)";
pub const INVALID_THEN_TEXT_COLOR: &str = "Invalid then_text_color (expected #rrggbb)";
pub const INVALID_THEN_DOT_COLOR: &str = "Invalid then_dot_color (expected #rrggbb)";
pub const THEN_WITHOUT_EXPIRES_ON: &str = "The then_ arguments only mean something with expires_on, which was not given.";
pub const NOT_TMUX: &str = "Not a tmux integration session";
/// tmux answered `run_tmux_command` with an error (`PS:23737-23741`).
pub const TMUX_ERROR: &str = "tmux error";

/// Why `run_tmux_command` fails at once, if it does (`PS:23700-23760`, iTerm2 0d9b291e5 6b74bfbbb):
/// a session that is not part of tmux integration says so and sends nothing; one that is, but
/// that tmux will never answer (a detach went out, the connection is over, or the pane stayed
/// open with no connection), gets the same "tmux error" a bad command gets.
pub fn tmux_command_refusal(tmux_session: bool, can_answer: bool) -> Option<&'static str> {
    match (tmux_session, can_answer) {
        (false, _) => Some(NOT_TMUX),
        (true, false) => Some(TMUX_ERROR),
        (true, true) => None,
    }
}

pub fn unknown_expires_on(v: &str) -> String {
    format!("Unknown expires_on \u{201c}{v}\u{201d}. The only supported value is progress-end.")
}

pub fn unknown_progress(v: &str) -> String {
    format!("Unknown progress \u{201c}{v}\u{201d}. The supported values are running and stopped.")
}

/// Validated `iterm2.set_status(...)` arguments (`SetStatusBuiltInFunction.update(from:)`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedSetStatus {
    pub pairs: Vec<(String, String)>,
    pub expires_on: Option<crate::tabstatus::ExpiresOn>,
    pub fallback: Option<Vec<(String, String)>>,
    pub background_tasks: Option<i64>,
    pub progress: Option<crate::progress::Progress>,
    pub turn_open: Option<Option<bool>>,
    pub required_turn_open: Option<bool>,
    pub agent: Option<String>,
    pub tree_changed: bool,
}

fn populate_status_pairs(
    args: &BTreeMap<String, Value>,
    keys: [(&str, &str); 4],
    bad_text: &str,
    bad_dot: &str,
) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    for (arg, field) in keys {
        let Some(v) = args.get(arg).and_then(Value::as_str) else { continue };
        let bad = match field {
            "status-color" => Some(bad_text),
            "indicator" => Some(bad_dot),
            _ => None,
        };
        if let Some(msg) = bad.filter(|_| !v.is_empty() && !is_hash_color(v)) {
            return Err(msg.to_string());
        }
        let cleaned = if bad.is_none() { crate::inert_files::shown_name(v) } else { v.to_string() };
        pairs.push((field.to_string(), cleaned));
    }
    Ok(pairs)
}

/// Parses and validates `iterm2.set_status(...)` arguments (`SetStatusBuiltInFunction.update(from:)`).
pub fn parse_set_status(args: &BTreeMap<String, Value>) -> Result<ParsedSetStatus, String> {
    let pairs = populate_status_pairs(
        args,
        [("status", "status"), ("text_color", "status-color"), ("dot_color", "indicator"), ("detail", "detail")],
        INVALID_TEXT_COLOR,
        INVALID_DOT_COLOR,
    )?;
    let background_tasks = args.get("background_tasks").and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).or_else(|| v.as_bool().map(i64::from)));
    let progress = match args.get("progress").and_then(Value::as_str) {
        Some("running") => Some(crate::progress::Progress::Indeterminate),
        Some("stopped") => Some(crate::progress::Progress::Stopped),
        Some(other) => return Err(unknown_progress(other)),
        None => None,
    };
    let then_keys = [("then_status", "status"), ("then_text_color", "status-color"), ("then_dot_color", "indicator"), ("then_detail", "detail")];
    let has_fallback_args = then_keys.iter().any(|(k, _)| args.get(*k).and_then(Value::as_str).is_some());
    let (expires_on, fallback) = match args.get("expires_on").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        Some("progress-end") => {
            let fb = if has_fallback_args {
                populate_status_pairs(args, then_keys, INVALID_THEN_TEXT_COLOR, INVALID_THEN_DOT_COLOR)?
            } else {
                crate::tabstatus::Update::clear()
            };
            (Some(crate::tabstatus::ExpiresOn::ProgressEnd), Some(fb))
        }
        Some(other) => return Err(unknown_expires_on(other)),
        None if has_fallback_args => return Err(THEN_WITHOUT_EXPIRES_ON.to_string()),
        None => (None, None),
    };
    let turn_open = args.get("turn_open").and_then(|v| {
        if let Some(b) = v.as_bool() {
            Some(Some(b))
        } else {
            v.as_i64().map(|n| if n < 0 { None } else { Some(n != 0) })
        }
    });
    let required_turn_open = args.get("if_turn_open").and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)));
    let agent = args.get("agent").and_then(Value::as_str).map(str::to_string);
    let tree_changed = args.get("tree_changed").is_some_and(|v| v.as_bool().unwrap_or_else(|| v.as_i64().is_some_and(|n| n != 0)));
    Ok(ParsedSetStatus { pairs, expires_on, fallback, background_tasks, progress, turn_open, required_turn_open, agent, tree_changed })
}

pub const WORKGROUP_MEMBER_MISSING_ARGUMENT: &str = "Missing required argument";
pub const WORKGROUP_MEMBER_NO_SUCH_SESSION: &str = "No such session";
pub const WORKGROUP_MEMBER_NOT_IN_WORKGROUP: &str = "This session isn\u{2019}t in a workgroup.";

pub fn workgroup_member_illegal_name(name: &str) -> String {
    format!("\u{201C}{name}\u{201D} can\u{2019}t be set. Only user variables named with letters, digits, and underscores, like user.browserURL, can.")
}

pub fn workgroup_member_no_match(name: &str, existing: &[String]) -> String {
    if existing.is_empty() {
        format!("This workgroup has no member named \u{201C}{name}\u{201D}.")
    } else {
        format!("This workgroup has no member named \u{201C}{name}\u{201D}. Its members are named: {}", existing.join(", "))
    }
}

/// "Undeclared identifier ..." (`BIF:270-276`).
pub fn undeclared(sig: &str) -> String {
    format!("Undeclared identifier {sig}")
}

/// "Type mismatch for argument ..." (`BIF:131-139`); `got` None is a missing value.
pub fn type_mismatch(arg: &str, want: Ty, got: Option<&Value>) -> String {
    let want = match want {
        Ty::Str => "string",
        Ty::Num => "number",
        Ty::Array => "array",
        Ty::Any => "value",
    };
    format!("Type mismatch for argument {arg}. Expected {want} but got {}.", got.map_or("(null)", expr::type_name))
}

/// "Invalid argument ... to ..." (`BIF:141-147`).
pub fn invalid_argument(arg: &str, name: &str) -> String {
    format!("Invalid argument {arg} to {name}")
}

/// A method call whose receiver has no method with the signature (`iTermObject.m:79-88`).
pub fn no_method(on: On, id: &str, sig: &str) -> String {
    let object = match on {
        On::Session | On::Function => "Session",
        On::Tab => "Tab",
        On::Window => "Window",
    };
    format!("No method found on <{object} id={id}> with signature {sig}")
}

/// A method call whose receiver is gone when the call runs (`iTermObject.m:61-67`).
pub fn no_object(id: &str) -> String {
    format!("No object with ID {id}")
}

/// `with_alpha`'s parse failure.
pub fn cannot_parse_color(c: &str) -> String {
    format!("with_alpha could not parse color \u{201c}{c}\u{201d}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    #[test]
    fn catalog_follows_iterm2() {
        let alert = find(On::Function, "iterm2.alert(buttons,subtitle,title)").expect("alert");
        assert_eq!(alert.name, "alert");
        assert_eq!(find(On::Function, "iterm2.alert(buttons,subtitle,title,window_id)").map(|b| b.name), Some("alert"));
        assert!(find(On::Function, "iterm2.alert(title)").is_none());
        assert!(find(On::Function, "iterm2.alert(bogus,buttons,subtitle,title)").is_none());
        assert!(find(On::Function, "alert(buttons,subtitle,title)").is_none(), "the namespace is part of the name");
        assert_eq!(find(On::Function, "iterm2.set_status()").map(|b| b.name), Some("set_status"));
        assert_eq!(find(On::Function, "iterm2.set_status(detail,status)").map(|b| b.name), Some("set_status"));
        assert_eq!(find(On::Function, "iterm2.get_status()").map(|b| b.name), Some("get_status"));
        assert_eq!(find(On::Session, "iterm2.set_name(name)").map(|b| (b.name, b.on)), Some(("set_name", On::Session)));
        assert!(find(On::Tab, "iterm2.set_name(name)").is_none());
        assert!(find(On::Function, "iterm2.set_name(name)").is_none(), "methods are not functions");
        assert_eq!(find(On::Tab, "iterm2.set_title(title)").map(|b| b.on), Some(On::Tab));
        assert_eq!(find(On::Window, "iterm2.set_title(title)").map(|b| b.on), Some(On::Window));
        assert_eq!(find(On::Session, "iterm2.run_coprocess(commandLine)").map(|b| b.name), Some("run_coprocess"));
        assert_eq!(find(On::Session, "iterm2.run_coprocess(commandLine,mute)").map(|b| b.name), Some("run_coprocess"));

        // Defaults from the scope; an explicit value wins; a missing path is left out.
        let focus = find(On::Function, "iterm2.focus()").unwrap();
        let scope = args(&[("id", json!("7"))]);
        assert_eq!(amend(focus, &BTreeMap::new(), &scope), args(&[("session_id", json!("7"))]));
        assert_eq!(amend(focus, &args(&[("session_id", json!("9"))]), &scope), args(&[("session_id", json!("9"))]));
        assert_eq!(amend(focus, &BTreeMap::new(), &BTreeMap::new()), BTreeMap::new());
        assert_eq!(amend(alert, &args(&[("title", json!("t"))]), &scope), args(&[("title", json!("t"))]), "window_id's empty path has no value");

        // Type checks over the explicit arguments.
        let base = |title: Value| args(&[("title", title), ("subtitle", json!("s")), ("buttons", json!(["OK"]))]);
        assert_eq!(type_check(alert, &base(json!(1))), Err("Type mismatch for argument title. Expected string but got number.".to_string()));
        assert_eq!(type_check(alert, &base(json!("t"))), Ok(()));
        let mut bogus = base(json!("t"));
        bogus.insert("bogus".into(), json!(1));
        assert_eq!(type_check(alert, &bogus), Err("Invalid argument bogus to alert".to_string()));
        let mut null_window = base(json!("t"));
        null_window.insert("window_id".into(), Value::Null);
        assert_eq!(type_check(alert, &null_window), Ok(()), "a null for an optional argument passes");
        assert_eq!(type_check(alert, &base(Value::Null)), Err("Type mismatch for argument title. Expected string but got null.".to_string()));
        let set_status = find(On::Function, "iterm2.set_status()").unwrap();
        assert_eq!(type_check(set_status, &args(&[("background_tasks", json!(true))])), Ok(()), "a boolean is a number");
        assert_eq!(type_check(set_status, &args(&[("background_tasks", json!("2"))])), Err("Type mismatch for argument background_tasks. Expected number but got string.".to_string()));
        assert_eq!(type_mismatch("x", Ty::Array, None), "Type mismatch for argument x. Expected array but got (null).");

        assert_eq!(alert.placeholder, Some("[alert]"));
        assert_eq!(find(On::Function, "iterm2.get_profile_property(key)").unwrap().placeholder, None);
        assert_eq!(undeclared("iterm2.x()"), "Undeclared identifier iterm2.x()");
        assert_eq!(similar(On::Function, "iterm2.alert"), Some("iterm2.alert(buttons,subtitle,title,window_id)".to_string()));
        assert_eq!(similar(On::Function, "iterm2.set_name"), None);
        assert_eq!(similar(On::Function, "iterm2.nothing"), None);

        // Exactly the ported names (the Resume notes' "Built-ins").
        let names: Vec<(On, &str)> = catalog().iter().map(|b| (b.on, b.name)).collect();
        let want: Vec<(On, &str)> = [
            "add_clipping",
            "archive_clippings",
            "delete_clipping",
            "count",
            "alert",
            "get_string",
            "focus",
            "set_status_bar_component_unread_count",
            "paste",
            "get_profile_property",
            "with_alpha",
            "urlEncode",
            "set_status",
            "get_background_task_count",
            "get_status",
            "set_agent_conversation",
            "move_tab_to_window",
            "escape_html",
            "move_session",
            "move_session_beside",
            "interpolate",
            "session_id_for_tmux_pane",
            "set_tab_group_parent",
            "set_workgroup_member_variable",
            "create_floating_pane",
            "dock_floating_pane",
            "set_floating_pane_frame",
            "raise_floating_pane",
        ]
        .into_iter()
        .map(|n| (On::Function, n))
        .chain(["set_name", "run_tmux_command", "set_status_bar_component_unread_count", "stop_coprocess", "get_coprocess", "run_coprocess", "get_time_offset", "browser_eval_js", "browser_set_toolbar_hidden"].into_iter().map(|n| (On::Session, n)))
        .chain([(On::Tab, "set_title"), (On::Tab, "select_pane_in_direction"), (On::Window, "set_title")])
        .collect();
        assert_eq!(names, want);
    }

    #[test]
    fn escape_html_follows_iterm2() {
        assert_eq!(escape_html(Some(&json!("<b>\"Tom\" & 'Jerry'</b>"))), json!("&lt;b&gt;&quot;Tom&quot; &amp; &#39;Jerry&#39;&lt;/b&gt;"));
        // A null (an unset `name?`), or no value, is empty; a number shows as interpolation shows it.
        assert_eq!(escape_html(Some(&Value::Null)), json!(""));
        assert_eq!(escape_html(None), json!(""));
        assert_eq!(escape_html(Some(&json!(3))), json!("3"));
        assert_eq!(escape_html(Some(&json!("&amp;"))), json!("&amp;amp;"));
        // The one argument is optional and any type.
        assert!(find(On::Function, "iterm2.escape_html()").is_some());
        assert!(type_check(find(On::Function, "iterm2.escape_html(string)").unwrap(), &args(&[("string", json!([1]))])).is_ok());
    }

    #[test]
    fn moving_a_session_follows_iterm2() {
        use crate::pane_move::Half;
        // `move_session` is frozen: before puts a horizontal split's session below.
        assert_eq!([move_session_half(false, false), move_session_half(false, true), move_session_half(true, false), move_session_half(true, true)], [Half::North, Half::South, Half::East, Half::West]);
        assert_eq!([move_session_side("left"), move_session_side("right"), move_session_side("above"), move_session_side("below")], [Some(Half::West), Some(Half::East), Some(Half::North), Some(Half::South)]);
        assert_eq!(move_session_side("Left"), None);
        assert_eq!(move_session_side(""), None);
        let beside = find(On::Function, "iterm2.move_session_beside(destination,session,side)").expect("move_session_beside");
        assert!(beside.args.iter().all(|(n, _)| !beside.optional.contains(n)));
        assert!(find(On::Function, "iterm2.move_session_beside(destination,session)").is_none());
        assert_eq!(find(On::Function, "iterm2.move_session(before,destination,session,vertical)").map(|b| b.name), Some("move_session"));
    }

    #[test]
    fn eval_js_origins_are_exact() {
        assert_eq!(js_origin("https://example.com").as_deref(), Some("https://example.com"));
        assert_eq!(js_origin("HTTPS://Example.COM:443").as_deref(), Some("https://example.com"));
        assert_eq!(js_origin("http://example.com:80").as_deref(), Some("http://example.com"));
        assert_eq!(js_origin("https://example.com:8443").as_deref(), Some("https://example.com:8443"));
        assert_eq!(js_origin("http://[::1]:3000").as_deref(), Some("http://[::1]:3000"));
        assert_eq!(js_origin("https://[2001:DB8::1]").as_deref(), Some("https://[2001:db8::1]"));
        // Only web pages: a blank page, a file, an opaque origin, Termurion's own pages.
        for no in ["null", "about:blank", "file:///etc/hosts", "ftp://example.com", "javascript://x", "termurion://settings", "chrome://version", "data:text/html,x", "", "https://", "https://:80"] {
            assert_eq!(js_origin(no), None, "{no}");
        }
        // Anything that is not only scheme, host and port.
        for no in ["https://example.com/path", "https://user@example.com", "https://example.com?x", "https://exa mple.com", "https://example.com:0", "https://example.com:65536", "https://example.com:80a", "https://[::1]x", "https://[]", "https://[zz]", "https://example.com\n"] {
            assert_eq!(js_origin(no), None, "{no:?}");
        }
        // Another scheme or port is another origin, so another answer.
        assert_ne!(js_origin("http://example.com"), js_origin("https://example.com"));
        assert_ne!(js_origin("https://example.com:8443"), js_origin("https://example.com"));
    }

    /// An answer is asked once per origin: remembered under its own key, never shared with another
    /// scheme, host or port, and a Cancel is never remembered.
    #[test]
    fn eval_js_asks_once_per_origin() {
        use crate::warnings::{self, Preempt};
        let mut g = crate::globals::Globals::empty(std::path::Path::new("unused.toml"));
        let a = eval_js_spec("https://a.example", "A script");
        assert_eq!(a.id.as_deref(), Some("NoSyncBrowserJavaScriptAllowed_https://a.example"));
        assert_eq!((a.labels.as_slice(), a.heading.as_str(), a.text.as_str()), (&["OK".to_string(), "Cancel".to_string()][..], "A script wants to run JavaScript in this browser session.", "Allow scripts to read and control pages on https://a.example?"));
        assert_eq!(warnings::preempt(&a, &g, 0.0, false), Preempt::Show, "the first use asks");
        // Cancel with the box checked is a permanent deny (iTerm2: cancelLabel nil).
        warnings::remember(&a, &mut g, 1, true, 0.0);
        assert_eq!(warnings::preempt(&a, &g, 5.0e9, false), Preempt::Answer(1));
        // OK with the box checked is kept for good: the next call is answered, never shown.
        warnings::remember(&a, &mut g, 0, true, 0.0);
        assert_eq!(warnings::preempt(&a, &g, 5.0e9, false), Preempt::Answer(0));
        // OK without the box is a one-off.
        let b = eval_js_spec("https://b.example", "A script");
        warnings::remember(&b, &mut g, 0, false, 0.0);
        assert_eq!(warnings::preempt(&b, &g, 0.0, false), Preempt::Show);
        // The same host over plain HTTP, or on another port, is another origin.
        for other in ["http://a.example", "https://a.example:8443", "https://sub.a.example"] {
            assert_eq!(warnings::preempt(&eval_js_spec(other, "x"), &g, 0.0, false), Preempt::Show, "{other}");
        }
        // The stored key is the identifier itself.
        assert_eq!(g.get("NoSyncBrowserJavaScriptAllowed_https://a.example"), Some(toml::Value::Boolean(true)));
    }

    /// A prompt answered after the script gave up (its call timed out) never runs the JavaScript
    /// and never records the answer.
    #[test]
    fn eval_js_refuses_after_a_timeout_answer() {
        assert_eq!(eval_js_answer(true, 0, false), EvalAnswer { remember: false, run: true });
        assert_eq!(eval_js_answer(true, 0, true), EvalAnswer { remember: true, run: true });
        assert_eq!(eval_js_answer(true, 1, true), EvalAnswer { remember: true, run: false }, "Cancel runs nothing");
        assert_eq!(eval_js_answer(false, 0, true), EvalAnswer { remember: false, run: false });
        assert_eq!(eval_js_answer(false, 0, false), EvalAnswer { remember: false, run: false });
        // The close button answers Cancel's index, so it is a refusal as well.
        let labels = ["OK", "Cancel"];
        assert!(!eval_js_answer(true, crate::prompt_ui::close_index(&labels), false).run);
    }

    #[test]
    fn eval_js_reports_no_browser_only_without_engine() {
        let got = eval_js_unavailable();
        if crate::platform::browser::available().is_ok() {
            assert_eq!(got, None, "a browser engine is available");
        } else {
            assert_eq!(got, Some(format!("Browser is not available on {} yet", crate::platform::OS_NAME)));
        }
        // It is a method of a session, with the one required argument.
        let b = find(On::Session, "iterm2.browser_eval_js(js)").expect("browser_eval_js");
        assert!(find(On::Session, "iterm2.browser_eval_js()").is_none() && find(On::Function, "iterm2.browser_eval_js(js)").is_none());
        assert_eq!(b.placeholder, Some("[browser_eval_js]"));
    }

    #[test]
    fn eval_js_runs_only_at_the_approved_origin() {
        let e = eval_js_expression("https://a.example", "return await fetch('/x').then(r => r.status);");
        assert!(e.starts_with("(async function() {\nif (location.origin !== \"https://a.example\") { return \"n\"; }"));
        assert!(e.ends_with("\n})()"));
        // The script's text is a string literal, compiled after the guard.
        assert!(e.contains("await AF(\"return await fetch('/x')"));
        assert!(e.find("location.origin").unwrap() < e.find("AF(").unwrap());
        assert!(e.contains("JSON.stringify(r === undefined ? null : r) ?? \"null\""));
        // Every way out hands back a string, never an object a page could forge.
        assert!(!e.contains("return {") && !e.contains("return { "), "{e}");
    }

    /// A body that tries to close the wrapper and run code of its own stays inside a string literal.
    #[test]
    fn a_breakout_body_never_runs_outside_the_guard() {
        for evil in ["}), (async () => { EVIL() })(), (function() {", "}})(); EVIL(); (async function() {{", "`; EVIL(); `", "\"); EVIL(); (\"", "\n})()\nEVIL()\n(async()=>{\n"] {
            let e = eval_js_expression("https://a.example", evil);
            let lit = serde_json::to_string(evil).unwrap();
            assert_eq!(e.matches(&lit).count(), 1, "{evil}");
            assert!(!e.replace(&lit, "\"\"").contains("EVIL"), "the body's text appears only as a string literal: {evil}");
            // Everything around the literal is the fixed wrapper, whatever the body is.
            let fixed = eval_js_expression("https://a.example", "");
            assert_eq!(e.replace(&lit, "\"\""), fixed, "{evil}");
        }
    }

    #[test]
    fn eval_js_answers_follow_iterm2() {
        // The result is JSON text: "hello" comes back as "\"hello\"", undefined as "null".
        assert_eq!(eval_js_outcome(&json!("j\"hello\"")), Ok(json!("\"hello\"")));
        assert_eq!(eval_js_outcome(&json!("jnull")), Ok(json!("null")));
        assert_eq!(eval_js_outcome(&json!("eTypeError: x is not a function")), Err("JavaScript exception: TypeError: x is not a function".to_string()));
        assert_eq!(eval_js_outcome(&json!("n")), Err("The page navigated to a different site before the JavaScript could run.".to_string()));
        assert_eq!(eval_js_outcome(&json!(5)), Err("The JavaScript did not produce a result.".to_string()));
        assert_eq!(eval_js_outcome(&Value::Null), Err(EVAL_JS_NO_RESULT.to_string()));
        assert_eq!(eval_js_outcome(&json!("")), Err(EVAL_JS_NO_RESULT.to_string()));
        assert_eq!(eval_js_outcome(&json!("nope")), Err(EVAL_JS_NO_RESULT.to_string()), "only a bare n is the navigated answer");
    }

    /// A page that navigated away runs the wrapper's code no more, but it can still answer the
    /// evaluation with anything (an object, a thenable). Only a tagged string counts.
    #[test]
    fn a_forged_object_answer_is_never_a_result() {
        for forged in [json!({"json": "\"yes\""}), json!({"navigated": false}), json!({"then": 1}), json!({"error": "x"}), json!(["j1"]), json!(true)] {
            assert_eq!(eval_js_outcome(&forged), Err(EVAL_JS_NO_RESULT.to_string()), "{forged}");
        }
    }

    /// A script's name in the prompt: no control, format (bidi overrides and isolates, zero-width),
    /// line or paragraph separator characters, so it cannot reorder or hide the text around it.
    #[test]
    fn a_script_name_loses_invisible_and_reordering_characters() {
        let hostile = "Safe\u{202e}tpircs\u{2066}\u{200b}\u{200d}\u{feff}\u{2028}\u{2029}\u{7}\u{85}!";
        assert_eq!(script_label(hostile).as_deref(), Some("Safetpircs!"));
        assert_eq!(script_label("\u{202e}\u{200b} \u{2028}"), None, "a name of nothing visible is no name");
        assert_eq!(script_label("Caf\u{e9} \u{4e2d}\u{6587}").as_deref(), Some("Caf\u{e9} \u{4e2d}\u{6587}"));
        assert_eq!(script_label(&"x".repeat(200)).map(|n| n.chars().count()), Some(80));
    }

    #[test]
    fn a_negative_unread_count_is_refused() {
        assert_eq!(unread_count_error(-1), Some("The unread count must not be negative"));
        assert_eq!(unread_count_error(i64::MIN), Some(NEGATIVE_UNREAD_COUNT));
        assert_eq!((unread_count_error(0), unread_count_error(7)), (None, None));
        assert_eq!(NO_SUCH_TAB, "No such tab");
    }

    #[test]
    fn pure_builtins_follow_iterm2() {
        assert_eq!(count(Some(&json!([1, 2]))), Ok(json!(2)));
        assert_eq!(count(None), Err("Array argument must be non-null".to_string()));
        assert_eq!(count(Some(&json!("x"))), Err("Argument must be an array (was string)".to_string()));
        assert_eq!(url_encode(Some(&json!("a b&c"))), Ok(json!("a%20b&c")));
        assert_eq!(url_encode(Some(&json!("x=1?/:@!$'()*+,;~-._"))), Ok(json!("x=1?/:@!$'()*+,;~-._")), "the query-allowed set");
        assert_eq!(url_encode(Some(&json!("%#[]\"<>\u{e9}"))), Ok(json!("%25%23%5B%5D%22%3C%3E%C3%A9")));
        assert_eq!(url_encode(None), Err("string argument must be non-null".to_string()));
        assert_eq!(url_encode(Some(&json!(3))), Err("Argument must be a string (was number)".to_string()));
        assert_eq!(with_alpha("#ff0000", 0.5), Ok(json!("#ff000080")));
        assert_eq!(with_alpha("#ff0000", 2.0), Ok(json!("#ff0000ff")));
        assert_eq!(with_alpha("#ff0000", -1.0), Ok(json!("#ff000000")));
        assert_eq!(with_alpha("#f00", 1.0), Ok(json!("#ff0000ff")), "the short form");
        assert_eq!(with_alpha("#11223344", 1.0), Ok(json!("#112233ff")), "an alpha given is replaced");
        assert_eq!(with_alpha("#ffff80800000", 1.0), Ok(json!("#ff8000ff")), "the 16-bit form");
        assert_eq!(with_alpha("bogus", 1.0), Err("with_alpha could not parse color \u{201c}bogus\u{201d}".to_string()));
        assert_eq!(with_alpha("#ff00zz", 1.0), Err(cannot_parse_color("#ff00zz")));
        assert_eq!(with_alpha("#fffff\u{e9}f", 1.0), Err(cannot_parse_color("#fffff\u{e9}f")), "eight bytes, not eight digits");
        assert_eq!(with_alpha("#\u{e9}\u{e9}\u{e9}", 1.0), Err(cannot_parse_color("#\u{e9}\u{e9}\u{e9}")));
        assert_eq!(direction("left"), Some(crate::layout::Dir::Left));
        assert_eq!(direction("right"), Some(crate::layout::Dir::Right));
        assert_eq!(direction("above"), Some(crate::layout::Dir::Up));
        assert_eq!(direction("below"), Some(crate::layout::Dir::Down));
        assert_eq!(direction("up"), None);
        assert_eq!(invalid_argument("a", "b"), "Invalid argument a to b");
    }

    #[test]
    fn receivers_follow_iterm2() {
        assert_eq!(receiver_kind("pty-A", false, false, true, "iterm2.set_title(title)"), Some(On::Window));
        assert_eq!(receiver_kind("pty-A", false, false, false, "iterm2.set_title(title)"), None);
        assert_eq!(receiver_kind("7", true, true, false, "iterm2.set_name(name)"), Some(On::Session));
        assert_eq!(receiver_kind("7", true, true, false, "iterm2.set_title(title)"), Some(On::Tab));
        assert_eq!(receiver_kind("7", true, true, false, "iterm2.select_pane_in_direction(direction)"), Some(On::Tab));
        assert_eq!(receiver_kind("7", true, true, false, "iterm2.bogus()"), Some(On::Session), "neither has it: the session");
        assert_eq!(receiver_kind("7", false, true, false, "iterm2.set_name(name)"), Some(On::Tab));
        assert_eq!(receiver_kind("7", true, false, false, "iterm2.set_title(title)"), Some(On::Session));
        assert_eq!(receiver_kind("7", false, false, false, "iterm2.set_name(name)"), None);
        assert_eq!(crate::script_eval::object_not_found("7"), "Object with identifier \u{201c}7\u{201d} not found");
        assert_eq!(no_method(On::Session, "7", "iterm2.x()"), "No method found on <Session id=7> with signature iterm2.x()");
        assert_eq!(no_object("7"), "No object with ID 7");
    }

    #[test]
    fn catalog_has_get_time_offset() {
        let b = find(On::Session, "iterm2.get_time_offset()").expect("get_time_offset");
        assert!(b.args.is_empty() && b.placeholder.is_none() && b.defaults.is_empty());
        assert!(find(On::Function, "iterm2.get_time_offset()").is_none(), "a session method");
        assert_eq!(catalog().len(), 40);
    }

    #[test]
    fn catalog_has_set_workgroup_member_variable() {
        let b = find(On::Function, "iterm2.set_workgroup_member_variable(json_value,name,session_id,variable)").expect("set_workgroup_member_variable");
        assert_eq!(b.placeholder, Some("[set_workgroup_member_variable]"));
        assert!(b.optional.is_empty() && b.defaults.is_empty());
        assert!(find(On::Function, "iterm2.set_workgroup_member_variable(name,session_id,variable)").is_none());
        assert_eq!(workgroup_member_no_match("Browser", &[]), "This workgroup has no member named \u{201C}Browser\u{201D}.");
        assert_eq!(workgroup_member_no_match("Browser", &["Diff".into(), "Code Review".into()]), "This workgroup has no member named \u{201C}Browser\u{201D}. Its members are named: Diff, Code Review");
    }

    /// A script's run_tmux_command that tmux will never answer fails at once, and a session that is
    /// not tmux's says so and sends nothing (iTerm2 0d9b291e5 6b74bfbbb).
    #[test]
    fn run_tmux_command_fails_when_tmux_will_never_answer() {
        assert_eq!(tmux_command_refusal(false, false), Some(NOT_TMUX));
        assert_eq!(tmux_command_refusal(false, true), Some(NOT_TMUX), "never sent, so never completed a second time");
        assert_eq!(tmux_command_refusal(true, false), Some(TMUX_ERROR), "detached, disconnected, or a pane left open after the detach");
        assert_eq!(tmux_command_refusal(true, true), None);
        // The gateway is the judge of "can answer": not after a detach, not once it let go.
        let mut g = crate::tmux_gateway::Gateway::new("\r");
        assert!(g.accepts());
        g.detach();
        assert!(!g.accepts());
        let mut g = crate::tmux_gateway::Gateway::new("\r");
        g.force_disconnect();
        assert!(!g.accepts());
        // And the connection ending before tmux replies fails what waits: every way it ends goes
        // through the one that answers the waiting calls.
        let ui = include_str!("app/tmux_ui.rs");
        let gone = &ui[ui.find("pub(super) fn tmux_disconnected(").unwrap()..];
        assert!(gone[..gone.find("self.tmux.remove(&pane)").unwrap()].contains("self.api_tmux_gone(pane);"));
        let api = include_str!("app/api_requests.rs");
        let gone = &api[api.find("pub(super) fn api_tmux_gone(").unwrap()..];
        assert!(gone.contains("self.script_tmux.remove(&k)") && gone.contains("crate::builtin_fns::TMUX_ERROR"));
        assert!(include_str!("app/mod.rs").contains("if self.tmux.contains_key(&id) {\n            self.api_tmux_gone(id);"), "the gateway's own pane closing");
        let run = include_str!("app/builtin_ui.rs");
        assert!(run.contains("bf::tmux_command_refusal(gw.is_some(), can_answer)"));
    }

    #[test]
    fn floating_pane_builtins_in_catalog() {
        let create_req = find(On::Function, "iterm2.create_floating_pane(tab_id)").expect("profile optional");
        let create_full = find(On::Function, "iterm2.create_floating_pane(tab_id,profile)").expect("profile accepted");
        assert_eq!(create_req.name, create_full.name);
        assert!(find(On::Function, "iterm2.dock_floating_pane(session)").is_some());
        assert!(find(On::Function, "iterm2.set_floating_pane_frame(session,x,y,width,height)").is_some());
        assert!(find(On::Function, "iterm2.raise_floating_pane(session)").is_some());
        assert!(find(On::Function, "iterm2.raise_floating_pane(session,to_front)").is_some());
        assert!(type_check(create_full, &args(&[("tab_id", json!("1")), ("profile", json!("Default"))])).is_ok());
    }
}
