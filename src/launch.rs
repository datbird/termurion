//! The command line and the message a second `termurion.exe` hands to the running one (m13v1 Task 1).
//! Both are untrusted: the message arrives on a pipe any program of the same user can open, so
//! `decode` is a strict parser of a closed set of kinds (never serde on foreign bytes) and a
//! request names no command to run.

use std::path::{Path, PathBuf};

/// What a second `termurion.exe` asks the running one to do. A closed set: none names a command, a
/// directory or an environment to run (P3); a profile or arrangement is looked up in Termurion's own
/// store by the app (P22).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// A bare start: iTerm2's reopen (the dock click).
    Reopen,
    Open { paths: Vec<PathBuf> },
    Url { url: String },
    NewWindow { guid: Option<String> },
    NewTab { guid: Option<String> },
    Arrangement { name: String },
    /// COM starting Termurion to take a console hand-off: handled by this process, never forwarded.
    Embedding,
}

/// The program name shown in usage text and passed as argv0 to the URL argument parser.
pub const PROGRAM: &str = if crate::platform::IS_WINDOWS { "termurion.exe" } else { "termurion" };

/// The usage message for the given OS family.
pub const fn usage_for(windows: bool) -> &'static str {
    if windows {
        "Usage: termurion.exe [--url URL | --new-window [GUID] | --new-tab [GUID] | --arrangement NAME | PATH...]"
    } else {
        "Usage: termurion [--url URL | --new-window [GUID] | --new-tab [GUID] | --arrangement NAME | PATH...]"
    }
}

pub const USAGE: &str = usage_for(crate::platform::IS_WINDOWS);

/// A flag that prints and ends: it opens no window and never reaches a running Termurion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintExit {
    Version,
    Help,
}

pub const VERSION_FLAGS: &[&str] = &["--version", "-v"];
pub const HELP_FLAGS: &[&str] = &["--help", "-h", "-?"];

/// The print-and-exit flag on a command line, if any: one standing as an argument of its own (not
/// the value of `--url`, `--arrangement` or `-suite`), before a `--`.
pub fn print_exit(args: &[String]) -> Option<PrintExit> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            return None;
        }
        if VERSION_FLAGS.contains(&a) {
            return Some(PrintExit::Version);
        }
        if HELP_FLAGS.contains(&a) {
            return Some(PrintExit::Help);
        }
        i += if matches!(a, "--url" | "--arrangement" | "-suite" | "--suite") { 2 } else { 1 };
    }
    None
}

/// What a print-and-exit flag prints.
pub fn print_exit_text(p: PrintExit) -> String {
    match p {
        PrintExit::Version => format!("Termurion {}\n", env!("CARGO_PKG_VERSION")),
        PrintExit::Help => format!(
            "{USAGE}\n\n  PATH...              open a window in each folder, or the folder of each file\n  --url URL            open a URL (ssh:, telnet:, x-man-page: and the like)\n  --new-window [GUID]  open a window with the default profile, or the profile GUID\n  --new-tab [GUID]     open a tab with the default profile, or the profile GUID\n  --arrangement NAME   restore a saved window arrangement\n  -suite NAME          run as the isolated instance NAME\n  --version, -v        print the version and exit\n  --help, -h           print this help and exit\n"
        ),
    }
}

/// What `termurion-host` prints for a print-and-exit flag: Termurion starts it with no arguments.
pub fn host_print_exit_text(p: PrintExit) -> String {
    match p {
        PrintExit::Version => format!("termurion-host {}\n", env!("CARGO_PKG_VERSION")),
        PrintExit::Help => "Usage: termurion-host\n\nThe session host Termurion starts for its shells. It takes no arguments.\n".to_string(),
    }
}

/// The whole message at most this long (P2); the 8 KiB URL cap stays inside `url_launch::url_ok`.
pub const MAX_MESSAGE: usize = 16 * 1024;
/// Paths one `Open` carries (P2): an Explorer selection opens the first 16.
pub const MAX_PATHS: usize = 16;
/// A path is at most this many UTF-16 units (the Windows extended limit).
pub const MAX_PATH_UNITS: usize = 32_767;
/// An arrangement name, in characters.
pub const MAX_NAME: usize = 1024;
/// A profile guid, in characters.
pub const MAX_GUID: usize = 64;

/// A request is forwarded to a running Termurion unless it is the COM start.
pub fn forwardable(r: &Request) -> bool {
    !matches!(r, Request::Embedding)
}

/// `forwardable` for a process start: the relaunch after Import All Settings (`WAIT_PID_VAR`)
/// waited for the old Termurion to end and must run, never hand its request to the one it replaced (B2).
pub fn forwardable_start(r: &Request, relaunch: bool) -> bool {
    forwardable(r) && !relaunch
}

/// The banner for requests dropped by the flood cap.
pub fn ignored_banner(n: usize) -> String {
    format!("{n} launch request{} ignored", if n == 1 { "" } else { "s" })
}

fn is_embedding(arg: &str) -> bool {
    arg.eq_ignore_ascii_case("-embedding") || arg.eq_ignore_ascii_case("/embedding")
}

fn guid_ok(g: &str) -> bool {
    (1..=MAX_GUID).contains(&g.chars().count())
        && g.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '{')
        && g.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '{' | '}'))
}

pub(crate) fn name_ok(n: &str) -> bool {
    n.chars().count() <= MAX_NAME && crate::pathnav::safe_text(n).is_some()
}

fn path_ok(p: &str) -> bool {
    !p.is_empty() && p.encode_utf16().count() <= MAX_PATH_UNITS && !p.contains('"') && crate::pathnav::safe_text(p).is_some()
}

/// Whether a request holds only what the pipe and the command line accept.
fn valid(r: &Request) -> bool {
    match r {
        Request::Reopen => true,
        Request::Open { paths } => {
            (1..=MAX_PATHS).contains(&paths.len()) && paths.iter().all(|p| p.to_str().is_some_and(path_ok))
        }
        Request::Url { url } => crate::url_launch::url_ok(url),
        Request::NewWindow { guid } | Request::NewTab { guid } => guid.as_deref().is_none_or(guid_ok),
        Request::Arrangement { name } => name_ok(name),
        Request::Embedding => false,
    }
}

/// Extracts `-suite <name>`, `--suite <name>`, `--suite=<name>`, and `-suite=<name>` anywhere
/// before positional arguments (or as the sole flag). Fails fast with usage text on a missing
/// value, an invalid suite name, or conflicting suite flags.
pub fn split_suite(args: &[String]) -> Result<(Option<String>, Vec<String>), String> {
    let mut suite: Option<String> = None;
    let mut rest: Vec<String> = Vec::with_capacity(args.len());
    let mut i = 0;
    let mut take_suite = |name: &str| -> Result<(), String> {
        if !crate::suite::validate(name) {
            return Err(format!("Invalid suite name {name:?}.\n{USAGE}"));
        }
        if let Some(prev) = &suite
            && prev != name
        {
            return Err(format!("Conflicting suite names {prev:?} and {name:?}.\n{USAGE}"));
        }
        suite = Some(name.to_string());
        Ok(())
    };
    while i < args.len() {
        let arg = &args[i];
        if arg == "-suite" || arg == "--suite" {
            let Some(name) = args.get(i + 1) else {
                return Err(format!("Missing suite name after {arg}.\n{USAGE}"));
            };
            take_suite(name)?;
            i += 2;
            continue;
        }
        if let Some(name) = arg.strip_prefix("--suite=").or_else(|| arg.strip_prefix("-suite=")) {
            take_suite(name)?;
            i += 1;
            continue;
        }
        if arg == "--url" || arg == "--arrangement" {
            rest.push(arg.clone());
            if let Some(val) = args.get(i + 1) {
                rest.push(val.clone());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if arg == "--new-window" || arg == "--new-tab" {
            rest.push(arg.clone());
            if let Some(next) = args.get(i + 1)
                && !next.starts_with('-')
                && guid_ok(next)
            {
                rest.push(next.clone());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if arg == "--" {
            rest.extend_from_slice(&args[i + 1..]);
            break;
        }
        if is_embedding(arg) || arg.starts_with('-') {
            rest.push(arg.clone());
            i += 1;
            continue;
        }
        rest.extend_from_slice(&args[i..]);
        break;
    }
    Ok((suite, rest))
}

/// Parses the arguments after argv0 into `(suite_name, request)`.
pub fn parse_cli(args: &[String], cwd: &Path) -> Result<(Option<String>, Request), String> {
    let (suite, rest) = split_suite(args)?;
    let req = parse_request(&rest, cwd)?;
    Ok((suite, req))
}

/// The request for the arguments after argv0. `--url` is exactly `url_launch::url_argument`'s one
/// rule; `-Embedding` or `/Embedding` (any case) only as the sole argument, or twice (P24; COM appends
/// it to the registered command); anything that
/// is not a flag is a path, joined to `cwd` when relative. Explorer's `"D:\"` reaches the argv
/// parser as `D:"`: that one shape is repaired, any other quote refuses.
pub fn parse(args: &[String], cwd: &Path) -> Result<Request, String> {
    parse_cli(args, cwd).map(|(_, req)| req)
}

fn parse_request(args: &[String], cwd: &Path) -> Result<Request, String> {
    let usage = || Err(USAGE.to_string());
    let Some(first) = args.first() else { return Ok(Request::Reopen) };
    if first == "--arrangement" {
        return match args {
            [_, name] if name_ok(name) => Ok(Request::Arrangement { name: name.clone() }),
            _ => usage(),
        };
    }
    let argv: Vec<std::ffi::OsString> = std::iter::once(PROGRAM.into()).chain(args.iter().map(std::ffi::OsString::from)).collect();
    match crate::url_launch::url_argument(&argv) {
        crate::url_launch::UrlArg::Url(url) => return Ok(Request::Url { url }),
        crate::url_launch::UrlArg::Refused(_) => return usage(),
        crate::url_launch::UrlArg::None => {}
    }
    // COM appends `-Embedding` to the registered command; a value that already ended in it (an
    // older Termurion's registration) gives it twice, which is still the one COM start.
    if args.iter().any(|a| is_embedding(a)) {
        return if args.len() <= 2 && args.iter().all(|a| is_embedding(a)) { Ok(Request::Embedding) } else { usage() };
    }
    if first == "--new-window" || first == "--new-tab" {
        let guid = match &args[1..] {
            [] => None,
            [g] if guid_ok(g) => Some(g.clone()),
            _ => return usage(),
        };
        return Ok(if first == "--new-window" { Request::NewWindow { guid } } else { Request::NewTab { guid } });
    }
    let mut paths = Vec::new();
    for arg in args {
        if arg.starts_with("--") {
            return usage();
        }
        // Explorer's drive-root quirk (`"D:\"` reads as `D:"`) is Windows' alone; elsewhere `D:"` is just a
        // quote in a name, which `path_ok` refuses.
        let repaired = match arg.as_bytes() {
            [d, b':', b'"'] if crate::platform::IS_WINDOWS && d.is_ascii_alphabetic() => format!("{}:\\", *d as char),
            _ => arg.clone(),
        };
        if !path_ok(&repaired) {
            return usage();
        }
        let path = PathBuf::from(&repaired);
        paths.push(if path.is_absolute() { path } else { cwd.join(path) });
    }
    paths.truncate(MAX_PATHS);
    let request = Request::Open { paths };
    if valid(&request) { Ok(request) } else { usage() }
}

/// The message for `r`: a kind word, then one payload line per field, each line ending in "\n"
/// (`open-url\nURL\n` is 14e's framing). None for `Embedding` and for a request that holds
/// anything `decode` would refuse.
pub fn encode(r: &Request) -> Option<Vec<u8>> {
    if !valid(r) {
        return None;
    }
    let text = match r {
        Request::Reopen => "reopen\n".to_string(),
        Request::Url { url } => format!("open-url\n{url}\n"),
        Request::NewWindow { guid } => format!("new-window\n{}\n", guid.as_deref().unwrap_or("")),
        Request::NewTab { guid } => format!("new-tab\n{}\n", guid.as_deref().unwrap_or("")),
        Request::Arrangement { name } => format!("arrangement\n{name}\n"),
        Request::Open { paths } => {
            let mut s = format!("open\n{}\n", paths.len());
            for p in paths {
                s.push_str(p.to_str()?);
                s.push('\n');
            }
            s
        }
        Request::Embedding => return None,
    };
    (text.len() <= MAX_MESSAGE).then(|| text.into_bytes())
}

/// The one request a message is, or None: unknown kind, a missing or extra line, bad UTF-8, a
/// control, bidi or zero-width character in a line, a second message, or more than `MAX_MESSAGE`.
pub fn decode(bytes: &[u8]) -> Option<Request> {
    if bytes.len() > MAX_MESSAGE {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let lines: Vec<&str> = text.strip_suffix('\n')?.split('\n').collect();
    let (kind, payload) = lines.split_first()?;
    let request = match (*kind, payload) {
        ("reopen", []) => Request::Reopen,
        ("open-url", [url]) => Request::Url { url: url.to_string() },
        ("new-window", [g]) => Request::NewWindow { guid: (!g.is_empty()).then(|| g.to_string()) },
        ("new-tab", [g]) => Request::NewTab { guid: (!g.is_empty()).then(|| g.to_string()) },
        ("arrangement", [name]) => Request::Arrangement { name: name.to_string() },
        ("open", [count, paths @ ..]) => {
            let n: usize = count.parse().ok().filter(|n| count.bytes().all(|b| b.is_ascii_digit()) && *n == paths.len())?;
            if n == 0 {
                return None;
            }
            Request::Open { paths: paths.iter().map(PathBuf::from).collect() }
        }
        _ => return None,
    };
    // A line with a control character is hostile whatever the kind (the payload lines never hold
    // a newline, so a control here is a tab, an escape or a NUL).
    (valid(&request) && payload.iter().all(|l| crate::pathnav::safe_text(l).is_some())).then_some(request)
}

/// An XDG activation token, at most this long.
pub const MAX_TOKEN: usize = 512;

/// Whether `t` may be used as an XDG activation token: printable ASCII, no space, bounded. A
/// token only lets a window ask to come front, so nothing more is checked of it.
pub fn token_ok(t: &str) -> bool {
    (1..=MAX_TOKEN).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_graphic())
}

/// A start's request id, at most this long: its retries carry the same one.
pub const MAX_ID: usize = 32;

/// Whether `id` may name a request: 1 to `MAX_ID` ASCII letters and digits.
pub fn id_ok(id: &str) -> bool {
    (1..=MAX_ID).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// A request as the Linux socket carries it: the request, the start's id (the same on every
/// retry, so a request the server already took is not run twice), and the desktop's token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope {
    pub request: Request,
    pub id: Option<String>,
    pub token: Option<String>,
}

/// The Linux socket's message: an optional `id` line pair, an optional `activation` line pair
/// carrying the token the desktop gave the second start (so the window it wakes may come front;
/// Windows' AllowSetForegroundWindow has no message part), then the request as `encode` writes it.
pub fn encode_envelope(r: &Request, id: Option<&str>, token: Option<&str>) -> Option<Vec<u8>> {
    let body = encode(r)?;
    let mut out = Vec::new();
    if let Some(i) = id.filter(|i| id_ok(i)) {
        out.extend_from_slice(format!("id\n{i}\n").as_bytes());
    }
    if let Some(t) = token.filter(|t| token_ok(t)) {
        out.extend_from_slice(format!("activation\n{t}\n").as_bytes());
    }
    out.extend_from_slice(&body);
    (out.len() <= MAX_MESSAGE).then_some(out)
}

pub fn encode_with_token(r: &Request, token: Option<&str>) -> Option<Vec<u8>> {
    encode_envelope(r, None, token)
}

/// `decode` of a message that may start with the id and activation pairs, in that order. A bad
/// id or token drops the whole message, as any other bad line does.
pub fn decode_envelope(bytes: &[u8]) -> Option<Envelope> {
    if bytes.len() > MAX_MESSAGE {
        return None;
    }
    // One `name\nvalue\n` pair, when the message starts with `name`.
    fn pair<'a>(bytes: &'a [u8], name: &str, ok: fn(&str) -> bool) -> Option<(Option<String>, &'a [u8])> {
        let Some(rest) = bytes.strip_prefix(format!("{name}\n").as_bytes()) else { return Some((None, bytes)) };
        let end = rest.iter().position(|b| *b == b'\n')?;
        let value = std::str::from_utf8(&rest[..end]).ok().filter(|v| ok(v))?;
        Some((Some(value.to_string()), &rest[end + 1..]))
    }
    let (id, rest) = pair(bytes, "id", id_ok)?;
    let (token, rest) = pair(rest, "activation", token_ok)?;
    decode(rest).map(|request| Envelope { request, id, token })
}

pub fn decode_with_token(bytes: &[u8]) -> Option<(Request, Option<String>)> {
    decode_envelope(bytes).map(|e| (e.request, e.token))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn strs(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    /// Every print-and-exit flag is found alone, after other flags and after a suite; never as the
    /// value of `--url`, `--arrangement` or `-suite`, nor after `--`. A plain start has none.
    #[test]
    fn each_print_and_exit_flag_is_found() {
        for (flags, want) in [(VERSION_FLAGS, PrintExit::Version), (HELP_FLAGS, PrintExit::Help)] {
            for &f in flags {
                assert_eq!(print_exit(&strs(&[f])), Some(want), "{f}");
                assert_eq!(print_exit(&strs(&["--new-window", f])), Some(want), "{f}");
                assert_eq!(print_exit(&strs(&["-suite", "dev", f])), Some(want), "{f}");
                assert_eq!(print_exit(&strs(&["--suite=dev", f, "x"])), Some(want), "{f}");
                assert_eq!(print_exit(&strs(&["--arrangement", f])), None, "{f}");
                assert_eq!(print_exit(&strs(&["--url", f])), None, "{f}");
                assert_eq!(print_exit(&strs(&["-suite", f])), None, "{f}");
                assert_eq!(print_exit(&strs(&["--", f])), None, "{f}");
            }
        }
        for plain in [&[][..], &["--new-tab"], &["a", "b"], &["--url", "ssh://h"], &["-Embedding"], &["--versions"], &["-vv"]] {
            assert_eq!(print_exit(&strs(plain)), None, "{plain:?}");
        }
    }

    #[test]
    fn print_and_exit_texts() {
        assert_eq!(print_exit_text(PrintExit::Version), format!("Termurion {}\n", env!("CARGO_PKG_VERSION")));
        let help = print_exit_text(PrintExit::Help);
        assert!(help.starts_with(USAGE), "{help}");
        for f in ["--url", "--new-window", "--new-tab", "--arrangement", "-suite", "--version", "--help"] {
            assert!(help.contains(f), "{f} missing from help");
        }
        assert_eq!(host_print_exit_text(PrintExit::Version), format!("termurion-host {}\n", env!("CARGO_PKG_VERSION")));
        assert!(host_print_exit_text(PrintExit::Help).starts_with("Usage: termurion-host"));
    }

    /// The terminal and the session host look for a print-and-exit flag before anything else: before
    /// the suite, the desktop entry, a hand-over to a running Termurion, the event loop or a dialog.
    /// A refused command line goes to the caller's terminal first, a dialog only when there is none.
    #[test]
    fn print_and_exit_runs_before_any_window_or_hand_over() {
        let app = include_str!("app/mod.rs");
        let run = &app[app.find("\npub fn run() {").unwrap()..];
        let run = &run[..run.find("\n}\n").unwrap()];
        let at = |needle: &str| run.find(needle).unwrap_or_else(|| panic!("{needle} not in run()"));
        let check = at("crate::launch::print_exit(&");
        for later in ["mark_main_thread", "split_suite", "install_app_entry", "hand_to_running", "EventLoop::", "message_box(", "usage_error("] {
            assert!(check < at(later), "print_exit must come before {later}");
        }
        assert!(!run.contains("return message_box(&usage)") && !run.contains("message_box(crate::launch::USAGE)"), "a usage error goes through usage_error");
        let ue = &app[app.find("fn usage_error(").unwrap()..];
        let ue = &ue[..ue.find("\n}\n").unwrap()];
        assert!(ue.find("write_to_caller").unwrap() < ue.find("message_box").unwrap());
        let host = include_str!("bin/termurion-host.rs");
        let main = &host[host.find("fn main()").unwrap()..];
        assert!(main.find("termurion::launch::print_exit(&").unwrap() < main.find("std::process::exit(run())").unwrap());
    }

    /// A start's id travels first, so a retry of a request the server already took is known.
    #[test]
    fn an_id_travels_before_the_token_and_the_request() {
        let r = Request::Reopen;
        let m = encode_envelope(&r, Some("a1B2"), Some("tok")).unwrap();
        assert_eq!(m, b"id\na1B2\nactivation\ntok\nreopen\n".to_vec());
        assert_eq!(decode_envelope(&m), Some(Envelope { request: r.clone(), id: Some("a1B2".into()), token: Some("tok".into()) }));
        assert_eq!(decode_envelope(b"id\nx9\nreopen\n").map(|e| (e.id, e.token)), Some((Some("x9".into()), None)));
        assert_eq!(decode_envelope(b"reopen\n").map(|e| e.id), Some(None));
        for bad in [&b"id\n\nreopen\n"[..], b"id\na-b\nreopen\n", b"activation\ntok\nid\nx\nreopen\n", b"id\nx\n"] {
            assert_eq!(decode_envelope(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
        assert!(!id_ok(&"a".repeat(MAX_ID + 1)));
        assert_eq!(encode_envelope(&r, Some("bad id"), None), encode(&r), "an unusable id is left out");
    }

    /// The Linux socket carries the desktop's activation token before the request; the request
    /// itself is the Windows pipe's message unchanged.
    #[test]
    fn a_token_travels_before_the_request() {
        let r = Request::NewTab { guid: None };
        assert_eq!(encode_with_token(&r, None), encode(&r), "no token: the Windows message");
        let m = encode_with_token(&r, Some("gnome-shell/Termurion/1234-5-host_TIME42")).unwrap();
        assert_eq!(m, b"activation\ngnome-shell/Termurion/1234-5-host_TIME42\nnew-tab\n\n".to_vec());
        assert_eq!(decode_with_token(&m), Some((r.clone(), Some("gnome-shell/Termurion/1234-5-host_TIME42".to_string()))));
        assert_eq!(decode_with_token(b"reopen\n"), Some((Request::Reopen, None)));
        assert_eq!(encode_with_token(&r, Some("has space")), encode(&r), "an unusable token is left out");
        for bad in [&b"activation\n\nreopen\n"[..], b"activation\na b\nreopen\n", b"activation\ntok\n", b"activation\ntok\nreopen\nextra\n", b"activation\ntok", b"activation\n\x1b[31m\nreopen\n"] {
            assert_eq!(decode_with_token(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
        assert!(!token_ok(&"a".repeat(MAX_TOKEN + 1)));
        assert!(token_ok(&"a".repeat(MAX_TOKEN)));
    }

    /// The Windows argv rules (CommandLineToArgvW for the cases `quote_arg` produces): a quote
    /// toggles, `2n` backslashes before a quote are `n`, `2n+1` are `n` and a literal quote.
    fn split_args(line: &str) -> Vec<String> {
        let chars: Vec<char> = line.chars().collect();
        let (mut out, mut cur, mut open, mut have, mut i) = (Vec::new(), String::new(), false, false, 0);
        while i < chars.len() {
            match chars[i] {
                '\\' => {
                    let mut n = 0;
                    while i < chars.len() && chars[i] == '\\' {
                        n += 1;
                        i += 1;
                    }
                    have = true;
                    if i < chars.len() && chars[i] == '"' {
                        cur.extend(std::iter::repeat_n('\\', n / 2));
                        if n % 2 == 1 {
                            cur.push('"');
                            i += 1;
                        }
                    } else {
                        cur.extend(std::iter::repeat_n('\\', n));
                    }
                    continue;
                }
                '"' => {
                    open = !open;
                    have = true;
                }
                ' ' if !open => {
                    if have {
                        out.push(std::mem::take(&mut cur));
                        have = false;
                    }
                }
                c => {
                    cur.push(c);
                    have = true;
                }
            }
            i += 1;
        }
        if have {
            out.push(cur);
        }
        out
    }

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    /// Review Focus 1: the command line is a closed set of shapes.
    #[test]
    fn requests_follow_the_command_line() {
        let w = crate::platform::w;
        let cwd_text = w(r"C:\w");
        let cwd = Path::new(&cwd_text);
        assert_eq!(parse(&[], cwd), Ok(Request::Reopen));
        assert_eq!(parse(&args(&["a.ps1"]), cwd), Ok(Request::Open { paths: vec![PathBuf::from(w(r"C:\w\a.ps1"))] }));
        assert_eq!(parse(&args(&[&w(r"D:\x"), "e.sh"]), cwd), Ok(Request::Open { paths: vec![PathBuf::from(w(r"D:\x")), PathBuf::from(w(r"C:\w\e.sh"))] }));
        assert_eq!(parse(&args(&["--url", "ssh://h"]), cwd), Ok(Request::Url { url: "ssh://h".into() }));
        assert_eq!(parse(&args(&["--url"]), cwd), Err(USAGE.to_string()));
        assert_eq!(parse(&args(&["--new-window"]), cwd), Ok(Request::NewWindow { guid: None }));
        assert_eq!(parse(&args(&["--new-tab", "G"]), cwd), Ok(Request::NewTab { guid: Some("G".into()) }));
        assert_eq!(parse(&args(&["--arrangement", "Dev"]), cwd), Ok(Request::Arrangement { name: "Dev".into() }));
        for e in ["-Embedding", "/embedding", "-EMBEDDING"] {
            assert_eq!(parse(&args(&[e]), cwd), Ok(Request::Embedding), "{e}");
        }
        assert_eq!(parse(&args(&["--bogus"]), cwd), Err(USAGE.to_string()));
        assert!(!forwardable(&Request::Embedding));
        for r in [Request::Reopen, Request::Open { paths: vec![] }, Request::Url { url: "ssh://h".into() }, Request::NewWindow { guid: None }, Request::NewTab { guid: None }, Request::Arrangement { name: "a".into() }] {
            assert!(forwardable(&r), "{r:?}");
        }
        assert_eq!(USAGE, usage_for(crate::platform::IS_WINDOWS));
    }

    #[test]
    fn usage_names_the_os_program() {
        assert_eq!(
            usage_for(true),
            "Usage: termurion.exe [--url URL | --new-window [GUID] | --new-tab [GUID] | --arrangement NAME | PATH...]"
        );
        assert_eq!(
            usage_for(false),
            "Usage: termurion [--url URL | --new-window [GUID] | --new-tab [GUID] | --arrangement NAME | PATH...]"
        );
        assert_eq!(USAGE, usage_for(crate::platform::IS_WINDOWS));
        assert_eq!(parse(&args(&["--bogus"]), Path::new(".")), Err(USAGE.to_string()));
    }

    /// P24: `-Embedding` only alone; the Explorer drive-root quirk is repaired, any other quote refused.
    #[test]
    fn hostile_command_lines_are_refused() {
        let cwd_text = crate::platform::w(r"C:\w");
        let cwd = Path::new(&cwd_text);
        for bad in [
            &["-Embedding", "a.ps1"][..],
            &["a.ps1", "/Embedding"],
            &["--new-window", "G", "H"],
            &["--new-tab", "a b"],
            &["--new-tab", "-x"],
            &["--arrangement"],
            &["--arrangement", "a", "b"],
            &["--arrangement", "a\u{202e}b"],
            &["a\"b"],
            &["a\u{1b}b"],
            &["a\nb"],
            &["--url", "ssh://h", "x"],
            &["ssh://h"],
            &["--bogus", "a.ps1"],
        ] {
            assert_eq!(parse(&args(bad), cwd), Err(USAGE.to_string()), "{bad:?}");
        }
        // Explorer on a drive root passes `"D:\"`, which the argv parser reads as `D:"`.
        if crate::platform::IS_WINDOWS {
            assert_eq!(parse(&args(&["D:\""]), cwd), Ok(Request::Open { paths: vec![PathBuf::from(r"D:\")] }));
        } else {
            // Off Windows the quirk does not exist: `D:"` is a quote in a name and is refused, never rewritten.
            assert_eq!(parse(&args(&["D:\""]), cwd), Err(USAGE.to_string()));
        }
        assert_eq!(parse(&args(&["DD:\""]), cwd), Err(USAGE.to_string()));
        let long = "a".repeat(32_768);
        assert!(parse(&args(&[&long]), cwd).is_err());
        let many: Vec<String> = (0..20).map(|i| format!("f{i}.sh")).collect();
        match parse(&many, cwd) {
            Ok(Request::Open { paths }) => assert_eq!(paths.len(), MAX_PATHS, "an Explorer selection opens the first 16"),
            other => panic!("{other:?}"),
        }
    }

    /// B10: a Jump List name goes through `quote_arg`, then the parser, and comes back the same.
    #[test]
    fn jump_list_args_round_trip_through_the_parser() {
        let cwd = Path::new(r"C:\w");
        for name in ["a\"b", "a\\", "a b\\", "--url", "--new-window", "", &"n".repeat(300)] {
            let mut line = String::from("--arrangement ");
            crate::ssh_probe::quote_arg(name, &mut line);
            let parsed = split_args(&line);
            assert_eq!(parse(&parsed, cwd), Ok(Request::Arrangement { name: name.to_string() }), "{name:?}");
        }
    }

    #[test]
    fn forwarding_round_trips() {
        for r in [
            Request::Reopen,
            Request::Open { paths: vec![PathBuf::from(r"C:\w\a.ps1"), PathBuf::from(r"\\?\C:\x")] },
            Request::Url { url: "ssh://u@h:22/x".into() },
            Request::NewWindow { guid: None },
            Request::NewWindow { guid: Some("ABC-123".into()) },
            Request::NewTab { guid: None },
            Request::NewTab { guid: Some("ABC-123".into()) },
            Request::Arrangement { name: "My Dev".into() },
            Request::Arrangement { name: String::new() },
        ] {
            let bytes = encode(&r).unwrap_or_else(|| panic!("{r:?}"));
            assert_eq!(decode(&bytes), Some(r.clone()), "{r:?}");
        }
        assert_eq!(encode(&Request::Reopen).as_deref(), Some(&b"reopen\n"[..]));
        assert_eq!(encode(&Request::Url { url: "ssh://h".into() }).as_deref(), Some(&b"open-url\nssh://h\n"[..]));
        assert_eq!(encode(&Request::Embedding), None, "Embedding is never forwarded");
        assert_eq!(decode(b"junk"), None);
        assert_eq!(decode(b""), None);
    }

    /// P2: a hostile message of any kind is dropped whole.
    #[test]
    fn decode_refuses_hostile_messages() {
        let long = format!("arrangement\n{}\n", "a".repeat(MAX_MESSAGE));
        let paths: String = (0..17).map(|i| format!("C:\\f{i}\n")).collect();
        for bad in [
            b"nonsense\nx\n".to_vec(),
            b"reopen\nextra\n".to_vec(),
            b"reopen\nreopen\n".to_vec(),
            b"reopen".to_vec(),
            b"open-url\nssh://h\nssh://h2\n".to_vec(),
            b"open-url\nhttp://h\n".to_vec(),
            b"arrangement\na\0b\n".to_vec(),
            "arrangement\na\u{202e}b\n".as_bytes().to_vec(),
            "arrangement\na\u{200b}b\n".as_bytes().to_vec(),
            b"arrangement\n\xff\xfe\n".to_vec(),
            b"arrangement\nx\ny\n".to_vec(),
            b"new-tab\n".to_vec(),
            b"new-tab\nbad guid\n".to_vec(),
            b"new-window\nA\nB\n".to_vec(),
            b"open\n0\n".to_vec(),
            b"open\n2\nC:\\a\n".to_vec(),
            b"open\n1\nC:\\a\nC:\\b\n".to_vec(),
            b"open\n1\nC:\\a\"b\n".to_vec(),
            b"open\nx\nC:\\a\n".to_vec(),
            format!("open\n17\n{paths}").into_bytes(),
            long.into_bytes(),
        ] {
            assert_eq!(decode(&bad), None, "{:?}", String::from_utf8_lossy(&bad[..bad.len().min(60)]));
        }
    }

    /// B2: a restart after Import All Settings never forwards; a bare start does.
    #[test]
    fn restart_after_import_never_forwards() {
        assert!(forwardable_start(&Request::Reopen, false));
        assert!(!forwardable_start(&Request::Reopen, true));
        assert!(!forwardable_start(&Request::Embedding, false));
        assert!(forwardable_start(&Request::NewTab { guid: None }, false));
    }

    #[test]
    fn the_ignored_banner_counts() {
        assert_eq!(ignored_banner(1), "1 launch request ignored");
        assert_eq!(ignored_banner(3), "3 launch requests ignored");
    }

    /// P3: no request kind starts a program from this module.
    #[test]
    fn no_request_runs_a_command() {
        let src = include_str!("launch.rs");
        let code = &src[..src.find("#[cfg(test)]").unwrap()];
        for word in [concat!("Command", "::new"), concat!("Shell", "Execute"), concat!("Create", "Process"), concat!("cmd", ".exe")] {
            assert!(!code.contains(word), "{word}");
        }
    }

    #[test]
    fn parse_cli_extracts_and_validates_suite() {
        let tmp = crate::test_tmp::TempDir::new("launch_suite");
        let cwd = tmp.path().to_path_buf();
        assert_eq!(parse_cli(&args(&["-suite", "dev"]), &cwd), Ok((Some("dev".into()), Request::Reopen)));
        assert_eq!(parse_cli(&args(&["--suite", "dev"]), &cwd), Ok((Some("dev".into()), Request::Reopen)));
        assert_eq!(parse_cli(&args(&["--suite=dev"]), &cwd), Ok((Some("dev".into()), Request::Reopen)));
        assert_eq!(parse_cli(&args(&["-suite=dev"]), &cwd), Ok((Some("dev".into()), Request::Reopen)));
        assert_eq!(
            parse_cli(&args(&["-suite", "dev", "--new-window"]), &cwd),
            Ok((Some("dev".into()), Request::NewWindow { guid: None }))
        );
        assert_eq!(
            parse_cli(&args(&["--new-tab", "G1", "--suite=dev"]), &cwd),
            Ok((Some("dev".into()), Request::NewTab { guid: Some("G1".into()) }))
        );
        assert_eq!(
            parse_cli(&args(&["--url", "ssh://h", "-suite", "dev"]), &cwd),
            Ok((Some("dev".into()), Request::Url { url: "ssh://h".into() }))
        );
        assert_eq!(
            parse_cli(&args(&["-suite", "dev", "a.ps1"]), &cwd),
            Ok((Some("dev".into()), Request::Open { paths: vec![cwd.join("a.ps1")] }))
        );
        // Same suite repeated is accepted.
        assert_eq!(
            parse_cli(&args(&["-suite", "dev", "--suite=dev"]), &cwd),
            Ok((Some("dev".into()), Request::Reopen))
        );
        // `--` stops suite flag extraction and passes remaining arguments positionally.
        assert_eq!(
            parse_cli(&args(&["--", "-suite", "foo"]), &cwd),
            Ok((None, Request::Open { paths: vec![cwd.join("-suite"), cwd.join("foo")] }))
        );
        assert_eq!(
            parse_cli(&args(&["-suite", "dev", "--", "-suite", "foo"]), &cwd),
            Ok((Some("dev".into()), Request::Open { paths: vec![cwd.join("-suite"), cwd.join("foo")] }))
        );
        // Arrangement named -suite is kept as the arrangement name.
        assert_eq!(
            parse_cli(&args(&["--arrangement", "-suite"]), &cwd),
            Ok((None, Request::Arrangement { name: "-suite".into() }))
        );
        // Missing, invalid, or conflicting suite names fail fast with usage text.
        for bad in [
            &["-suite"][..],
            &["--suite"],
            &["-suite="],
            &["--suite="],
            &["-suite", "../bad"],
            &["--suite=a/b"],
            &["-suite", ".."],
            &["-suite", "."],
            &["-suite", "a", "-suite", "b"],
            &["--suite=a", "--suite=b"],
        ] {
            let err = parse_cli(&args(bad), &cwd).unwrap_err();
            assert!(err.contains(USAGE), "{bad:?}: {err}");
        }
    }
}
