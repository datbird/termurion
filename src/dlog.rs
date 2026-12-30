//! The debug log (iTerm2's `DebugLogging.m`): `dlog!` lines kept in memory while Toggle Debug
//! Logging is on, written as one file when it goes off. The file is the one place Termurion writes
//! what it did, so it holds no secret: every argument of `dlog!` must be a `LogSafe` value (a
//! number, a flag, a literal, `name(..)`, which keeps a short plain-ASCII word, or
//! `private(..)`, which writes a path, host or profile name in full here and only as a length in
//! the always-on ring), a format string never captures a variable inline, and the call sites are
//! listed (`CALL_SITES`).
//!
//! The file lives in `log_dirs()`: `%TEMP%` when the path judge accepts it, else Local AppData.
//! It is made owner-only, never follows a link, is appended to only when it is this user's own
//! single-link file, and is capped with one `.old` generation. The write runs off the UI thread
//! (`dlog_ui`) or, at exit, inside `teardown_process`.

use std::collections::VecDeque;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::{SystemTime, UNIX_EPOCH};

/// In-memory text past this loses its oldest half (`DL:452-457`).
pub const MAX_LOG: usize = 200 * 1024 * 1024;
/// The retrospective ring's bound (`DL:36-38`).
pub const RING_MAX: usize = 10 * 1024 * 1024;
/// The file never grows past this; the next write starts a new file and keeps the old one once.
pub const MAX_FILE: u64 = 256 * 1024 * 1024;
pub const TRUNCATED: &str = "*GIANT LOG TRUNCATED*\n";
pub const FILE_NAME: &str = "debuglog.txt";
pub const OLD_NAME: &str = "debuglog.old.txt";

pub const ENABLED_HEADING: &str = "Debug Logging Enabled";
pub const ENABLED_TEXT: &str = "Please reproduce the bug. Then toggle debug logging again to save the log.";
pub const STOPPED_HEADING: &str = "Debug Logging Stopped";
pub const SAVE_PROBLEM_HEADING: &str = "Problem Saving Debug Log";
pub const AUTO_TITLE: &str = "Debug logging turned on";
pub const AUTO_DETAIL: &str = "You may notice worse performance while debug logging is on.";
/// The hover text of the top-right indicator (`IH:389`).
pub const INDICATOR_HOVER: &str = "Debug logging is enabled.";

pub fn stopped_text(path: &Path) -> String {
    format!("Please send {} to the developers.", path.display())
}

pub fn save_failed_text(reason: &str) -> String {
    format!("Failed to save debug log: {reason}")
}

pub fn could_not_open(path: &Path) -> String {
    format!("could not open {} for writing", path.display())
}

/// The log file in a folder (`temp\debuglog.txt`).
pub fn file_path(temp: &Path) -> PathBuf {
    temp.join(FILE_NAME)
}

/// One entry (`DL:447-448`).
pub fn entry(secs: i64, micros: u32, file: &str, line: u32, module: &str, thread: &str, text: &str) -> String {
    format!("{secs}.{micros:06} {file}:{line} ({module}) {thread}: {text}\n")
}

/// What goes to the debug output with `LogToSyslog`: the prefix only, never the text (`DL:411-419`).
pub fn syslog_prefix(secs: i64, micros: u32, file: &str, line: u32, module: &str) -> String {
    format!("TermurionDebugLog: {secs}.{micros:06} {file}:{line} ({module}): ")
}

/// A value that cannot carry a secret: only these are accepted as arguments of `dlog!`.
/// A `String` or a borrowed `&str` is not one, so typed text, a title, a path or a token cannot
/// be passed by accident; `name(..)` turns a short identifier into one.
pub trait LogSafe {}

macro_rules! log_safe {
    ($($t:ty),* $(,)?) => { $(impl LogSafe for $t {})* };
}
log_safe!(u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize, f32, f64, bool, char, std::time::Duration, Name);
impl LogSafe for &'static str {}

/// Identity, so the macro can demand `LogSafe` of each argument.
#[doc(hidden)]
pub fn safe<T: LogSafe + ?Sized>(t: &T) -> &T {
    t
}

/// A short word for a log line: ASCII letters, digits and `. _ - space` as they are, anything
/// else `?`, cut at 64 characters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name(String);

pub fn name(s: &str) -> Name {
    Name(s.chars().take(64).map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ' ') { c } else { '?' }).collect())
}

/// A list of short words (program names in a job ancestry): each one passed through `name`, shown
/// as `["a", "b"]`. The only way to make one is `names`, so it holds nothing unsanitized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names(Vec<Name>);

pub fn names(items: &[String]) -> Names {
    Names(items.iter().map(|s| name(s)).collect())
}

impl LogSafe for Names {}

impl fmt::Display for Names {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[")?;
        for (i, n) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "\"{n}\"")?;
        }
        f.write_str("]")
    }
}

thread_local! {
    /// Set while the ring's line is being formatted: a `Private` value prints its placeholder.
    static FOR_RING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks the ring's formatting for its scope and puts the earlier state back on drop, even on a
/// panic or a nested line.
struct RingFormat(bool);

impl RingFormat {
    fn begin() -> Self {
        RingFormat(FOR_RING.with(|r| r.replace(true)))
    }
}

impl Drop for RingFormat {
    fn drop(&mut self) {
        FOR_RING.with(|r| r.set(self.0));
    }
}

/// A private value (a path, host, title, URL, profile name): the opt-in debug log keeps it whole,
/// the always-on retrospective ring keeps only its length (`<private, N chars>`). The choice is
/// made by the line being written (`emit_retro` marks the ring's formatting), never by a later
/// look at the switch, so turning logging on mid-line cannot put a value in the ring. Control
/// characters become `?` so a value cannot split a log line.
#[derive(Clone, PartialEq, Eq)]
pub struct Private(String);

pub fn private(s: &str) -> Private {
    Private(s.to_string())
}

impl LogSafe for Private {}

impl fmt::Display for Private {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if FOR_RING.with(|r| r.get()) {
            return write!(f, "<private, {} chars>", self.0.chars().count());
        }
        for c in self.0.chars().take(PRIVATE_CAP) {
            fmt::Write::write_char(f, if inert(c) { c } else { '?' })?;
        }
        if self.0.chars().count() > PRIVATE_CAP {
            f.write_char('\u{2026}')?;
        }
        Ok(())
    }
}

/// How much of a private value the debug log keeps.
const PRIVATE_CAP: usize = 1024;

/// Whether a character may go into a log line as it is: not a control, a line or paragraph
/// separator, or a format character (bidi marks and overrides, zero-width marks, the BOM).
fn inert(c: char) -> bool {
    !(c.is_control() || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}' | '\u{feff}'))
}

/// Never the value: a stray `{:?}` shows the same placeholder the ring does.
impl fmt::Debug for Private {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<private, {} chars>", self.0.chars().count())
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether a format string captures a variable inline (`{secret}`), which skips the `LogSafe`
/// check on that value. Only `{}`, `{:..}` and the escapes `{{` and `}}` are allowed.
pub const fn has_capture(fmt: &str) -> bool {
    let b = fmt.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{' {
            if i + 1 >= b.len() {
                return true;
            }
            match b[i + 1] {
                b'{' => i += 1,
                b'}' | b':' => {}
                _ => return true,
            }
        }
        i += 1;
    }
    false
}

/// Whether the notification the person clicked is still the automatic-start notice: it was the
/// last one shown (`recorded` is `notify::shown_count()` right after it).
pub fn same_notice(recorded: Option<u64>, shown_now: u64) -> bool {
    recorded == Some(shown_now)
}

/// Fails the build when a log format captures a variable inline: the guarantee that every
/// logged value passed `LogSafe` is the type system's, for every spelling of the macro.
#[doc(hidden)]
pub const fn no_capture(fmt: &str) {
    assert!(!has_capture(fmt), "a log format may not capture a variable inline; pass it as an argument");
}

/// A URL as a log name: its scheme and host only (13x B8, the 13w merge): never the user
/// information, port, path, query or fragment, which can carry a token or what a page was given.
/// A URL with no host (`data:`, `about:blank`) is its scheme alone.
pub fn origin(url: &str) -> Name {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once(':') else { return name("") };
    if scheme.is_empty() || !scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
        return name("");
    }
    let scheme = scheme.to_ascii_lowercase();
    let Some(rest) = rest.strip_prefix("//") else { return name(&scheme) };
    let authority = &rest[..rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len())];
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if hostport.starts_with('[') {
        hostport.split_once(']').map_or(hostport, |(h, _)| &hostport[..h.len() + 1])
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    name(&format!("{scheme} {}", host.to_ascii_lowercase()))
}

/// The program a command line starts, as a log name: the first word (or quoted path), its file
/// name without folder or ".exe". Arguments are never part of it.
pub fn program(cmd: &str) -> Name {
    let cmd = cmd.trim_start();
    let first = match cmd.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(""),
        None => cmd.split_whitespace().next().unwrap_or(""),
    };
    let file = first.rsplit(['/', '\\']).next().unwrap_or("");
    name(file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file))
}

/// A list of short words (job names) as a private value: the ring gets its length, the debug
/// log the list in `names` spelling.
pub fn private_names(items: &[String]) -> Private {
    Private(names(items).to_string())
}

/// `origin` as a private value: the page's scheme and host, a length in the ring.
pub fn private_origin(url: &str) -> Private {
    Private(origin(url).0)
}

/// `program` as a private value: the ring gets its length, the debug log the program name.
pub fn private_program(cmd: &str) -> Private {
    Private(program(cmd).0)
}

/// Words a log format must never name (the call-site test reads every `dlog!` format).
pub const FORBIDDEN_WORDS: &[&str] = &["text", "input", "key", "cookie", "token", "password", "secret", "env", "clip", "title", "url", "argv", "typed", "chars"];

/// Words an argument expression of a log call may not name: raw terminal input, a paste, a title,
/// a URL, an environment value or a secret never reaches a log, whatever its type.
pub const FORBIDDEN_ARG_WORDS: &[&str] = &["text", "input", "typed", "key", "paste", "clip", "password", "passwd", "token", "cookie", "secret", "env", "url", "argv", "bytes", "chars", "title", "data", "cmdline", "args"];

/// The retrospective log's texts (`AD:3345-3373`).
pub const NO_RING_HEADING: &str = "No Retrospective Logs";
pub const NO_RING_TEXT: &str = "No retrospective debug logs have been recorded yet.";
pub const RING_FILE: &str = "retrospective-debuglog.txt";
pub const RING_SAVE_TITLE: &str = "Save Retrospective Debug Logs";
pub const RING_SAVE_FAILED_HEADING: &str = "Could Not Save";

pub fn ring_save_failed(e: &str) -> String {
    format!("Failed to save retrospective debug logs: {e}")
}

/// One retrospective entry: the debug log's without the thread (`DL:350-351`).
pub fn ring_entry(secs: i64, micros: u32, file: &str, line: u32, module: &str, text: &str) -> String {
    format!("{secs}.{micros:06} {file}:{line} ({module}): {text}\n")
}

/// The ring's scrub (`DL:288-311`): the text inside `chars="..."` and `unmodchars="..."` (a key
/// event's characters) becomes `[redacted]`. Termurion also redacts the shapes of a secret (P2):
/// `password=`/`token=`/`secret=` values, a bearer token, a cookie header and URL userinfo.
pub fn scrub(text: &str) -> String {
    use regex::Regex;
    static RES: OnceLock<[(Regex, &'static str); 5]> = OnceLock::new();
    let res = RES.get_or_init(|| {
        let re = |p: &str| Regex::new(p).expect("scrub pattern");
        [
            (re(r#"chars="[^"]*""#), "chars=\"[redacted]\""),
            (re(r"(?i)\b(password|passwd|token|secret|apikey|api_key)(\s*[=:]\s*)\S+"), "$1$2[redacted]"),
            (re(r"(?i)\b(bearer)(\s+)\S+"), "$1$2[redacted]"),
            (re(r"(?i)\b(cookie)(\s*:\s*)[^\r\n]+"), "$1$2[redacted]"),
            (re(r"://[^/\s@]+@"), "://[redacted]@"),
        ]
    });
    let mut out = std::borrow::Cow::Borrowed(text);
    for (r, with) in res {
        if let std::borrow::Cow::Owned(s) = r.replace_all(&out, *with) {
            out = std::borrow::Cow::Owned(s);
        }
    }
    out.into_owned()
}

/// Every file holding `dlog!` calls and how many: a new call site is a review of what it passes.
pub const CALL_SITES: &[(&str, usize)] = &[
    ("app/access_app.rs", 2),
    ("app/adblock_app.rs", 5),
    ("app/api_ui.rs", 2),
    ("app/bell_ui.rs", 2),
    ("app/browser_app.rs", 3),
    ("app/browser_autofill_app.rs", 5),
    ("app/browser_db_app.rs", 1),
    ("app/browser_marks_app.rs", 13),
    ("app/browser_overlay_app.rs", 1),
    ("app/browser_perms_app.rs", 2),
    ("app/browser_reader_app.rs", 1),
    ("app/browser_scripts_app.rs", 5),
    ("app/browser_triggers_app.rs", 1),
    ("app/chat_window_app.rs", 3),
    ("app/clipboard_ui.rs", 1),
    ("app/dynamic_profiles_app.rs", 1),
    // The effects' cursor rectangle, color and focus: numbers only.
    ("app/fx_ui.rs", 1),
    // A surface mode change: fixed words and the headroom and SDR scale numbers.
    ("app/hdr_ui.rs", 1),
    ("app/hotkey_ui.rs", 3),
    // Why a drag out could not start: a feature name (fixed text) or the OS error as `private`.
    ("app/kitty_drag_ui.rs", 3),
    // A gesture setup failure (`private`).
    ("app/macinput_app.rs", 1),
    // The menu bar and menu command texts are Termurion's own fixed strings, a selector `name(..)` and window counts.
    ("app/menu.rs", 4),
    ("app/mod.rs", 10),
    ("app/open_with_app.rs", 1),
    ("app/page_saver_app.rs", 1),
    ("app/parse_thread.rs", 1),
    ("app/requests_ui.rs", 1),
    ("app/restore_ui.rs", 3),
    ("app/secure_keyboard_ui.rs", 1),
    ("app/selection_ui.rs", 1),
    ("app/session_end_ui.rs", 1),
    // Fixed sentences; the bind key pipe and its error go through `private`.
    ("app/ssh_app.rs", 9),
    // The tab variable round limit: a constant number.
    ("app/tab.rs", 1),
    // A feature the OS lacks (fixed words).
    ("app/tab_switcher_ui.rs", 4),
    ("app/tmux_ui.rs", 3),
    ("app/tool_web_ui.rs", 2),
    ("app/transparency_ui.rs", 5),
    ("app/triggers_ui.rs", 1),
    ("app/view_source_app.rs", 2),
    ("app/web_popover_app.rs", 4),
    ("app/webhost_app.rs", 8),
    // Window numbers, and fixed refusal texts (Lock Location, Cascade Windows under Wayland).
    ("app/windows_ui.rs", 5),
    ("app/workgroup_app.rs", 6),
    ("app/workgroup_restore_app.rs", 3),
    // The bell sound fallbacks: fixed sentences, no value of the setting.
    ("bell.rs", 2),
    ("bell_sound.rs", 2),
    ("browser_onboarding.rs", 1),
    ("browser_pages.rs", 3),
    ("browser_settings_page.rs", 1),
    // The resource list cap: a fixed sentence.
    ("devtools.rs", 1),
    ("egui_host.rs", 1),
    ("file_serve.rs", 1),
    ("globals.rs", 1),
    // The handover and the host link: session ids, protocol numbers, byte counts, errno and `name(..)` of an error.
    ("host_client.rs", 15),
    ("jobwatch.rs", 2),
    // Why a kitty file transmission was refused: fixed words, the medium letter and two byte
    // counts, never the name.
    ("kitty.rs", 5),
    ("pane.rs", 3),
    ("perm_queue.rs", 1),
    // A drag type left off (private) and the cap (a constant).
    ("platform/drag.rs", 1),
    ("platform/linux/app_entry.rs", 7),
    ("platform/linux/browser/frames.rs", 10),
    ("platform/linux/browser/helper.rs", 19),
    ("platform/linux/clipboard_styled.rs", 1),
    ("platform/linux/hotkey.rs", 1),
    ("platform/linux/metrics.rs", 1),
    ("platform/linux/notify.rs", 1),
    ("platform/linux/quarantine.rs", 2),
    ("platform/linux/tray.rs", 5),
    // What the OS has not (fixed words).
    ("platform/mac_input.rs", 1),
    // A class and selector name the screen reader hooks found already answered (fixed names).
    ("platform/macos/a11y.rs", 1),
    ("platform/macos/blur.rs", 1),
    ("platform/macos/browser/adblock.rs", 1),
    // The resource list cap: a fixed sentence.
    ("platform/macos/browser/resources.rs", 1),
    ("platform/macos/browser/store.rs", 2),
    ("platform/macos/color_panel.rs", 1),
    // The event tap call that failed (a fixed name).
    ("platform/macos/hotkey.rs", 1),
    // A missing private framework (fixed words).
    ("platform/macos/input_extras.rs", 1),
    ("platform/macos/notify.rs", 1),
    ("platform/secure_input.rs", 1),
    ("platform/unix/clipboard.rs", 2),
    ("platform/unix/clock.rs", 2),
    ("platform/unix/dialog.rs", 4),
    ("platform/unix/ipc.rs", 4),
    ("platform/unix/pty.rs", 3),
    ("platform/unix/shell_open.rs", 2),
    ("platform/windows/pty.rs", 1),
    ("settings_keys.rs", 2),
    // Refusals of an untrusted terminal: fixed sentences.
    ("ssh_hook.rs", 3),
    ("tmux_controller.rs", 3),
    ("trigger_eval.rs", 1),
    ("view_source.rs", 1),
    ("webhost_win.rs", 22),
];


/// The text of the log in memory, and the retrospective ring beside it.
#[derive(Debug)]
pub struct Log {
    on: bool,
    body: String,
    header: String,
    ring: VecDeque<String>,
    ring_bytes: usize,
    cap: usize,
    ring_cap: usize,
}

impl Default for Log {
    fn default() -> Log {
        Log::new()
    }
}

impl Log {
    pub const fn new() -> Log {
        Log::with_cap(MAX_LOG)
    }

    /// A log with its own cap in bytes (tests).
    pub const fn with_cap(cap: usize) -> Log {
        Log::with_caps(cap, RING_MAX)
    }

    /// A log with its own body and ring caps in bytes (tests).
    pub const fn with_caps(cap: usize, ring_cap: usize) -> Log {
        Log { on: false, body: String::new(), header: String::new(), ring: VecDeque::new(), ring_bytes: 0, cap, ring_cap }
    }

    /// Starts logging from empty with this header (`DL:554-583`).
    pub fn start(&mut self, header: String) {
        self.on = true;
        self.header = header;
        self.body.clear();
    }

    /// Stops: the header and the body, or None when it was off.
    pub fn stop(&mut self) -> Option<(String, String)> {
        if !self.on {
            return None;
        }
        self.on = false;
        Some((std::mem::take(&mut self.header), std::mem::take(&mut self.body)))
    }

    pub fn is_on(&self) -> bool {
        self.on
    }

    /// Keeps one entry while on; past the cap the oldest half becomes `TRUNCATED` (`DL:452-457`).
    pub fn append(&mut self, e: &str) {
        if !self.on {
            return;
        }
        self.body.push_str(e);
        if self.body.len() > self.cap {
            let mut cut = self.cap / 2;
            while !self.body.is_char_boundary(cut) {
                cut += 1;
            }
            self.body.replace_range(..cut, TRUNCATED);
        }
    }

    /// A retrospective line: the debug log's own while logging is on, else the newest 10 MB of
    /// the ring (`DL:333-366`).
    pub fn remember(&mut self, e: &str) {
        if self.on {
            return self.append(e);
        }
        let e = scrub(e);
        self.ring_bytes += e.len();
        self.ring.push_back(e);
        while self.ring_bytes > self.ring_cap && self.ring.len() > 1 {
            if let Some(old) = self.ring.pop_front() {
                self.ring_bytes -= old.len();
            }
        }
    }

    /// The ring's lines, oldest first.
    pub fn ring_text(&self) -> String {
        self.ring.iter().map(String::as_str).collect()
    }

    /// Forgets the ring.
    pub fn clear_ring(&mut self) {
        self.ring.clear();
        self.ring_bytes = 0;
    }

    /// How many lines the ring holds.
    pub fn ring_len(&self) -> usize {
        self.ring.len()
    }
}

/// The file operations a save needs (a fake in tests, the owner-only disk for real).
pub trait Write3 {
    /// A new, empty file in place of any old one.
    fn create(&mut self, p: &Path) -> std::io::Result<()>;
    /// More bytes at the end of an existing file.
    fn append(&mut self, p: &Path, chunk: &[u8]) -> std::io::Result<()>;
}

/// Header, body and footer as three writes (`DL:198-239`): onto the end of an existing file only
/// when `append`, else after a fresh `create` (also when appending to a file that is not there).
pub fn write(path: &Path, header: &str, body: &str, footer: &str, append: bool, exists: bool, fs: &mut dyn Write3) -> Result<(), String> {
    if !(append && exists) {
        fs.create(path).map_err(|_| could_not_open(path))?;
    }
    for chunk in [header, body, footer] {
        fs.append(path, chunk.as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// What the header and the footer say, in iTerm2's layout (`DL:98-150`). Counts and numbers
/// only: no window title, tab title, folder or command line, which can hold a secret.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub version: String,
    pub date: String,
    pub unix: i64,
    pub machine: String,
    pub screens: Vec<String>,
    pub os: String,
    pub key_window: Option<usize>,
    pub windows: Vec<WindowFact>,
    pub order: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowFact {
    pub number: usize,
    pub tabs: usize,
    pub panes: usize,
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

fn joined<T: ToString>(items: &[T]) -> String {
    if items.is_empty() { "none".into() } else { items.iter().map(T::to_string).collect::<Vec<_>>().join(", ") }
}

fn screens_line(f: &Facts) -> String {
    if f.screens.is_empty() { "none".into() } else { f.screens.join("; ") }
}

fn windows_line(f: &Facts) -> String {
    if f.windows.is_empty() {
        return "none".into();
    }
    f.windows.iter().map(|w| format!("{} ({}, {})", w.number, plural(w.tabs, "tab"), plural(w.panes, "pane"))).collect::<Vec<_>>().join("; ")
}

pub fn header(f: &Facts) -> String {
    let key = f.key_window.map_or("none".to_string(), |n| n.to_string());
    format!(
        "Termurion version: {}\nDate: {} ({})\nMachine: {}\nScreens: {}\nOS version: {}\nKey window: {}\nWindows: {}\nOrdered windows: {}\nPinned messages: \n------ END HEADER ------\n\n",
        f.version,
        f.date,
        f.unix,
        f.machine,
        screens_line(f),
        f.os,
        key,
        windows_line(f),
        joined(&f.order)
    )
}

pub fn footer(f: &Facts) -> String {
    format!("------ BEGIN FOOTER -----\nScreens: {}\nWindows: {}\nOrdered windows: {}\n", screens_line(f), windows_line(f), joined(&f.order))
}

/// The footer of a log saved while Termurion ends: no window is left to describe.
pub const EXIT_FOOTER: &str = "------ BEGIN FOOTER -----\nTermurion was ending; no window facts were taken.\n";

// ---- the process-wide log ----

static LOG: Mutex<Log> = Mutex::new(Log::new());
static ON: AtomicBool = AtomicBool::new(false);
static APPEND: AtomicBool = AtomicBool::new(false);
static SYSLOG: AtomicBool = AtomicBool::new(false);
static MAIN: OnceLock<ThreadId> = OnceLock::new();

/// One atomic load: `dlog!` does nothing and formats nothing while this is false.
pub fn is_on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Records the event loop's thread, so entries name it "main" (`run` calls it first).
pub fn mark_main_thread() {
    let _ = MAIN.set(std::thread::current().id());
}

/// `LogToSyslog`: entries also send their prefix to the debug output.
pub fn set_syslog(on: bool) {
    SYSLOG.store(on, Ordering::Relaxed);
}

/// Starts the log from empty. Without `append` the old file goes first (`DL:554-579`).
pub fn start_logging(header: String, append: bool) {
    if !append {
        crate::platform::log_store::remove_old_files();
    }
    let mut l = LOG.lock().unwrap_or_else(|e| e.into_inner());
    APPEND.store(append, Ordering::Relaxed);
    l.start(header);
    ON.store(true, Ordering::Relaxed);
}

/// Stops the log and hands back its header, body and whether the file is appended to. None when
/// it was off. Nothing is written here: the caller saves where it may take time.
pub fn stop() -> Option<(String, String, bool)> {
    let mut l = LOG.lock().unwrap_or_else(|e| e.into_inner());
    ON.store(false, Ordering::Relaxed);
    let append = APPEND.load(Ordering::Relaxed);
    l.stop().map(|(h, b)| (h, b, append))
}

/// Stops and writes on this thread; the file's path when logging was on.
pub fn stop_logging(footer: &dyn Fn() -> String) -> Result<Option<PathBuf>, String> {
    match stop() {
        None => Ok(None),
        Some((h, b, append)) => save(&h, &b, &footer(), append).map(Some),
    }
}

/// The one teardown's step (`AD:1130`, P21): stops and writes silently, on every way out, a panic
/// on the main thread included. The panic hook runs before the stack unwinds, so a thread that
/// panicked inside the log's own lock must not wait for it: `try_lock`, or give up.
pub fn stop_at_exit() {
    if !is_on() {
        return;
    }
    let taken = {
        let mut l = match LOG.try_lock() {
            Ok(l) => l,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        ON.store(false, Ordering::Relaxed);
        l.stop()
    };
    crate::platform::log_store::save_at_exit(taken, &|| APPEND.load(Ordering::Relaxed));
}

fn thread_name() -> &'static str {
    if MAIN.get() == Some(&std::thread::current().id()) { "main" } else { "other" }
}

/// What `dlog!` calls once it knows logging is on.
#[doc(hidden)]
pub fn emit(file: &str, line: u32, module: &str, args: fmt::Arguments<'_>) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let (secs, micros) = (now.as_secs() as i64, now.subsec_micros());
    let file = file.rsplit(['/', '\\']).next().unwrap_or(file);
    if SYSLOG.load(Ordering::Relaxed) {
        debug_output(&syslog_prefix(secs, micros, file, line, module));
    }
    let e = entry(secs, micros, file, line, module, thread_name(), &args.to_string());
    // Never held across a call out: the entry is built first.
    LOG.lock().unwrap_or_else(|e| e.into_inner()).append(&e);
}

/// What `rlog!` calls: while logging, the line goes to the debug log as `dlog!` would; else it
/// is scrubbed into the ring (`DLH:109-128`).
#[doc(hidden)]
pub fn emit_retro(file: &str, line: u32, module: &str, args: fmt::Arguments<'_>) {
    if is_on() {
        return emit(file, line, module, args);
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let file = file.rsplit(['/', '\\']).next().unwrap_or(file);
    let text = {
        let _ring = RingFormat::begin();
        args.to_string()
    };
    let e = ring_entry(now.as_secs() as i64, now.subsec_micros(), file, line, module, &text);
    LOG.lock().unwrap_or_else(|e| e.into_inner()).remember(&e);
}

/// The ring's text, oldest line first.
pub fn ring_text() -> String {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).ring_text()
}

pub fn clear_ring() {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).clear_ring();
}

/// `RLogRedact` (`DL:313-331`): the full text only while debug logging is on, else the redacted
/// one. For a value a developer needs but a retrospective log may not keep.
pub fn redact<'a>(full: &'a str, redacted: &'a str) -> &'a str {
    if is_on() { full } else { redacted }
}

/// The debug output (`OutputDebugStringW`): slow while a debugger listens, so only the two keys
/// that ask for it call this, and only the prefix of a log entry or a number table goes (any
/// process of the session can read it).
pub fn debug_output(text: &str) {
    crate::platform::log_store::debug_output(text);
}

/// A debug log line. Costs one atomic load while logging is off and formats nothing; every
/// argument must be `LogSafe` and the format may not capture a variable (`{name}`).
#[macro_export]
macro_rules! dlog {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {
        if $crate::dlog::is_on() {
            const _: () = $crate::dlog::no_capture($fmt);
            $crate::dlog::emit(file!(), line!(), module_path!(), format_args!($fmt $(, $crate::dlog::safe(&$arg))*));
        }
    };
}

/// A retrospective log line (`RLog`): kept in a 10 MB ring while debug logging is off, in the
/// debug log while it is on. Same rules as `dlog!`: every argument `LogSafe`, no inline capture.
#[macro_export]
macro_rules! rlog {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {
        {
            const _: () = $crate::dlog::no_capture($fmt);
            $crate::dlog::emit_retro(file!(), line!(), module_path!(), format_args!($fmt $(, $crate::dlog::safe(&$arg))*));
        }
    };
}

// ---- the file ----

pub use crate::platform::log_store::{log_dirs, log_dirs_with, save, save_private};

/// The process-wide log and ring are shared: a test that reads or starts them holds this lock.
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[cfg(windows)]
    use crate::localfs;
    #[cfg(windows)]
    use crate::platform::windows::log_store::{prepare, remove_old_files, save_in, save_in_capped, Prepared, SAVE};

    /// The process-wide log is shared by tests that start it.
    pub(crate) fn global_guard() -> std::sync::MutexGuard<'static, ()> {
        super::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A fake disk: records each call, and fails on request.
    #[derive(Default)]
    struct Fake {
        calls: Vec<String>,
        fail_create: bool,
        fail_append: bool,
    }

    impl Write3 for Fake {
        fn create(&mut self, p: &Path) -> std::io::Result<()> {
            self.calls.push(format!("create {}", p.display()));
            if self.fail_create { Err(std::io::Error::other("no")) } else { Ok(()) }
        }
        fn append(&mut self, p: &Path, chunk: &[u8]) -> std::io::Result<()> {
            self.calls.push(format!("append {} {}", p.display(), String::from_utf8_lossy(chunk)));
            if self.fail_append { Err(std::io::Error::other("disk full")) } else { Ok(()) }
        }
    }

    /// `DL:395-461`: the entry, the system log prefix, and the on/off life of a log.
    #[test]
    fn log_entries_follow_iterm2() {
        assert_eq!(entry(1700000000, 42, "bell_ui.rs", 33, "termurion::app::bell_ui", "main", "Beep"), "1700000000.000042 bell_ui.rs:33 (termurion::app::bell_ui) main: Beep\n");
        assert_eq!(syslog_prefix(1700000000, 42, "bell_ui.rs", 33, "termurion::app::bell_ui"), "TermurionDebugLog: 1700000000.000042 bell_ui.rs:33 (termurion::app::bell_ui): ");
        let mut log = Log::default();
        assert!(!log.is_on());
        log.append("dropped\n");
        assert_eq!(log.stop(), None, "off: nothing kept, nothing to stop");
        log.start("HEAD\n".into());
        assert!(log.is_on());
        log.append("one\n");
        log.append("two\n");
        assert_eq!(log.stop(), Some(("HEAD\n".to_string(), "one\ntwo\n".to_string())));
        assert!(!log.is_on());
        assert_eq!(log.stop(), None, "a second stop has nothing");
        log.start("H2\n".into());
        assert_eq!(log.stop(), Some(("H2\n".to_string(), String::new())), "a new start begins empty");
    }

    /// `DL:452-457`: past the cap the oldest half becomes the truncation line.
    #[test]
    fn giant_log_truncates() {
        let mut log = Log::with_cap(100);
        log.start(String::new());
        let a = "a".repeat(60);
        let b = "b".repeat(60);
        log.append(&a);
        log.append(&b);
        let (_, body) = log.stop().unwrap();
        assert_eq!(body, format!("{TRUNCATED}{}{}", "a".repeat(10), b), "the first 50 bytes went");
        assert_eq!(TRUNCATED, "*GIANT LOG TRUNCATED*\n");
        assert_eq!(MAX_LOG, 200 * 1024 * 1024);
        // A cut never splits a character.
        let mut log = Log::with_cap(10);
        log.start(String::new());
        log.append("\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}");
        assert!(log.stop().unwrap().1.starts_with(TRUNCATED));
    }

    /// `DL:198-239`: header, body, footer in that order; append only to an existing file.
    #[test]
    fn flush_follows_iterm2() {
        let path = Path::new("C:\\t\\debuglog.txt");
        let mut f = Fake::default();
        write(path, "H", "B", "F", false, true, &mut f).unwrap();
        assert_eq!(f.calls, vec!["create C:\\t\\debuglog.txt", "append C:\\t\\debuglog.txt H", "append C:\\t\\debuglog.txt B", "append C:\\t\\debuglog.txt F"]);
        let mut f = Fake::default();
        write(path, "H", "B", "F", true, true, &mut f).unwrap();
        assert_eq!(f.calls.len(), 3, "append onto an existing file: no create");
        assert!(f.calls.iter().all(|c| c.starts_with("append")));
        let mut f = Fake::default();
        write(path, "H", "B", "F", true, false, &mut f).unwrap();
        assert!(f.calls[0].starts_with("create"), "append but no file yet: create");
        let mut f = Fake { fail_create: true, ..Default::default() };
        assert_eq!(write(path, "H", "B", "F", false, true, &mut f), Err(could_not_open(path)));
        assert_eq!(could_not_open(path), "could not open C:\\t\\debuglog.txt for writing");
        let mut f = Fake { fail_append: true, ..Default::default() };
        assert_eq!(write(path, "H", "B", "F", false, true, &mut f), Err("disk full".to_string()), "a write failure gives the system's reason");
        assert_eq!(ENABLED_HEADING, "Debug Logging Enabled");
        assert_eq!(ENABLED_TEXT, "Please reproduce the bug. Then toggle debug logging again to save the log.");
        assert_eq!(STOPPED_HEADING, "Debug Logging Stopped");
        assert_eq!(stopped_text(path), "Please send C:\\t\\debuglog.txt to the developers.");
        assert_eq!(SAVE_PROBLEM_HEADING, "Problem Saving Debug Log");
        assert_eq!(save_failed_text("disk full"), "Failed to save debug log: disk full");
        assert_eq!(AUTO_TITLE, "Debug logging turned on");
        assert_eq!(AUTO_DETAIL, "You may notice worse performance while debug logging is on.");
        assert_eq!(file_path(Path::new("C:\\Temp")), PathBuf::from("C:\\Temp").join("debuglog.txt"));
    }

    /// P2: only values that cannot carry a secret reach the log; a name is cleaned.
    #[test]
    fn log_arguments_are_log_safe() {
        assert_eq!(name("menu.copy-1 ok").to_string(), "menu.copy-1 ok");
        // The 13w x 13x merge: a URL is logged as its scheme and host only.
        assert_eq!(origin("https://user:pw@Example.COM:8443/p/a?token=x#f").to_string(), "https example.com");
        assert_eq!(origin("http://[::1]:80/x").to_string(), "http ???1?", "brackets are not name characters");
        assert_eq!(origin("data:text/html,<b>secret</b>").to_string(), "data");
        assert_eq!(origin("about:blank").to_string(), "about");
        assert_eq!(origin("iterm2-about:history").to_string(), "iterm2-about");
        assert_eq!(origin("https://a.test\\x/y").to_string(), "https a.test");
        assert_eq!(origin("not a url").to_string(), "");
        assert_eq!(origin("https://h\u{202e}x.test/").to_string(), "https h?x.test");
        assert_eq!(name("a/b:c\u{202e}\r\nx").to_string(), "a?b?c???x");
        assert_eq!(name(&"x".repeat(200)).to_string().len(), 64);
        assert_eq!(format!("{}", name("")), "");
        // The compile-time half: a `String` or a non-static `&str` is no `LogSafe`.
        fn takes<T: LogSafe + ?Sized>(_: &T) {}
        takes(&7u64);
        takes(&true);
        takes(&'c');
        takes(&"literal");
        takes(&std::time::Duration::from_secs(1));
        takes(&name("x"));
    }

    /// The header and footer: Termurion's facts in iTerm2's layout, counts and numbers only (P3).
    #[test]
    fn header_and_footer_follow_iterm2() {
        let facts = Facts {
            version: "1.2.3".into(),
            date: "2026-10-06 12:00:00".into(),
            unix: 1790000000,
            machine: "x86_64 Some CPU".into(),
            screens: vec!["0,0 1920x1080 @ 1.00".into(), "1920,0 2560x1440 @ 1.50".into()],
            os: "Windows 11 Pro build 26100".into(),
            key_window: Some(2),
            windows: vec![WindowFact { number: 1, tabs: 3, panes: 5 }, WindowFact { number: 2, tabs: 1, panes: 1 }],
            order: vec![2, 1],
        };
        let h = header(&facts);
        assert_eq!(
            h,
            "Termurion version: 1.2.3\nDate: 2026-10-06 12:00:00 (1790000000)\nMachine: x86_64 Some CPU\nScreens: 0,0 1920x1080 @ 1.00; 1920,0 2560x1440 @ 1.50\nOS version: Windows 11 Pro build 26100\nKey window: 2\nWindows: 1 (3 tabs, 5 panes); 2 (1 tab, 1 pane)\nOrdered windows: 2, 1\nPinned messages: \n------ END HEADER ------\n\n"
        );
        let f = footer(&facts);
        assert_eq!(f, "------ BEGIN FOOTER -----\nScreens: 0,0 1920x1080 @ 1.00; 1920,0 2560x1440 @ 1.50\nWindows: 1 (3 tabs, 5 panes); 2 (1 tab, 1 pane)\nOrdered windows: 2, 1\n");
        let none = Facts { key_window: None, windows: vec![], order: vec![], ..facts };
        assert!(header(&none).contains("Key window: none\nWindows: none\nOrdered windows: none\n"));
    }

    /// The retrospective ring keeps the newest lines within its byte bound.
    #[test]
    fn remember_keeps_the_newest() {
        let mut log = Log::default();
        let line = "x".repeat(1024 * 1024);
        for _ in 0..12 {
            log.remember(&line);
        }
        assert_eq!(log.ring_len(), 10, "10 MB of 1 MB lines");
        let mut on = Log::default();
        on.start(String::new());
        on.remember("goes to the debug log\n");
        assert_eq!(on.ring_len(), 0, "never while debug logging is on");
        assert_eq!(on.stop().unwrap().1, "goes to the debug log\n");
    }

    /// The macro costs nothing and formats nothing while off, and writes while on.
    #[test]
    fn the_macro_is_free_while_off() {
        fn boom() -> u64 {
            panic!("formatted while off")
        }
        let _g = global_guard();
        assert!(!is_on());
        crate::dlog!("never built {}", boom());
        start_logging("HEAD\n".into(), true);
        assert!(is_on());
        crate::dlog!("hello {}", 5u64);
        let (_, body, _) = stop().unwrap();
        assert!(body.contains(" dlog.rs:"), "the file name, not the path: {body}");
        assert!(body.contains("(termurion::dlog::tests) "), "{body}");
        assert!(body.ends_with(": hello 5\n"), "{body}");
        assert!(!is_on());
    }

    /// A program's name only: no folder, no `.exe`, no arguments.
    #[test]
    fn program_names_carry_no_arguments() {
        assert_eq!(program(r#""C:\Program Files\PowerShell\pwsh.exe" -NoLogo -Command secret"#).to_string(), "pwsh");
        assert_eq!(program("ssh user@host -i key").to_string(), "ssh");
        assert_eq!(program("").to_string(), "");
    }

    /// `{}` and `{:..}` are plain; `{secret}` and `{0}` capture or index a named value.
    #[test]
    fn inline_captures_are_found() {
        assert!(!has_capture("a {} b {:?} c {:x} {{literal}}"));
        assert!(has_capture("typed {secret}"));
        assert!(has_capture("{0} twice"));
        assert!(has_capture("{secret:?}"));
        assert!(has_capture("open {"));
        // The macro itself runs the check in a `const`, so every spelling gets it.
        let src = include_str!("dlog.rs").split("#[cfg(test)]").next().unwrap();
        assert_eq!(src.matches("const _: () = $crate::dlog::no_capture($fmt);").count(), 2, "dlog! and rlog! check their format at compile time");
    }

    /// Resume notes "Log sites": a Settings edit (any writer: the window, a script, remote
    /// settings) logs its setting's name and the kind of value, never the value.
    #[test]
    fn settings_edits_are_logged_by_name_only() {
        let _g = global_guard();
        let mut globals = crate::globals::Globals::empty(Path::new("never-written.toml"));
        start_logging("H\n".into(), true);
        globals.set("SomeTextSetting", toml::Value::String("hunter2-value".into()));
        globals.set("SomeFlagSetting", toml::Value::Boolean(true));
        let (_, body, _) = stop().unwrap();
        assert!(body.contains("setting changed: SomeTextSetting (text)\n"), "{body}");
        assert!(body.contains("setting changed: SomeFlagSetting (bool)\n"), "{body}");
        assert!(!body.contains("hunter2"), "{body}");
    }

    /// The sites the Resume notes list that were missing: restored windows (count), focus changes
    /// between panes, the trigger index.
    #[test]
    fn listed_log_sites_exist() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let read = |f: &str| std::fs::read_to_string(src.join(f)).unwrap();
        assert!(read("app/restore_ui.rs").contains("rlog!(\"restoring saved windows: {}\""));
        assert!(read("app/mod.rs").contains("dlog!(\"pane focus changed to {}\""));
        assert!(read("trigger_eval.rs").contains("dlog!(\"trigger {} fired: {}\", i, info.class)"));
        assert!(!read("app/api_requests.rs").contains("setting changed by a script"), "one site for every writer");
    }

    /// P2, review of Task 2: no public function turns an arbitrary `String` into a log-safe value.
    /// The `LogSafe` implementors are the numbers, `&'static str` and three types whose only
    /// constructors sanitize or build from numbers: `Name`/`Names` (`name`, `names`) and the
    /// timer `Table` (`perf::log_table`); none has a public `fn (String) -> Self`.
    #[test]
    fn no_string_becomes_log_safe_by_a_constructor() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut implementors = Vec::new();
        let mut dirs = vec![src];
        let impl_for = regex::Regex::new(r"LogSafe for ([A-Za-z_&' ]+?)\s*\{").unwrap();
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let t = std::fs::read_to_string(&p).unwrap();
                    let live = t.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
                    for c in impl_for.captures_iter(live) {
                        implementors.push(c[1].to_string());
                    }
                    assert!(!live.contains("pub fn built("), "{p:?}: a public String-to-LogSafe constructor");
                }
            }
        }
        implementors.sort();
        assert_eq!(implementors, ["&'static str", "Names", "Private", "Table"], "the LogSafe implementors");
        let own = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/dlog.rs")).unwrap();
        let macro_list = own.lines().find(|l| l.starts_with("log_safe!(")).unwrap();
        assert!(!macro_list.contains("Built"), "{macro_list}");
        assert_eq!(names(&["claude".to_string(), "a b\"c".to_string()]).to_string(), "[\"claude\", \"a b?c\"]", "sanitized, in iTerm2's list spelling");
    }

    /// The class (Task 2 round 2): no public function that returns a log-safe type takes a runtime
    /// string, whatever it is called. Only `name`, `names` and `program` may (they sanitize and bound; `program` keeps one file name); every other
    /// constructor takes `&'static str`, numbers or other log-safe values.
    #[test]
    fn every_log_safe_constructor_refuses_runtime_strings() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let sig = regex::Regex::new(r"(?s)pub(?:\([a-z]+\))? fn (\w+)\s*(?:<[^>]*>)?\(([^)]*)\)\s*->\s*([^{;]+)").unwrap();
        let ret = regex::Regex::new(r"\b(Name|Names|Private|Table|Box<dyn LogSafe>|impl LogSafe)\b").unwrap();
        let runtime = regex::Regex::new(r"&\s*(?:'[a-z]+\s+)?(?:mut\s+)?str\b|\bString\b|AsRef<|Into<|Display|ToString|\bimpl\b|\bT\b|&\[\s*String").unwrap();
        let (mut checked, mut dirs) = (Vec::new(), vec![src]);
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let t = std::fs::read_to_string(&p).unwrap();
                    let live = t.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
                    for c in sig.captures_iter(live) {
                        // `Table` is perf's log-safe table; other files' `Table` types are not ours.
                        let ours = ret.captures(&c[3]).is_some_and(|m| &m[1] != "Table" || p.ends_with("perf.rs"));
                        if !ours {
                            continue;
                        }
                        checked.push(c[1].to_string());
                        let args = c[2].replace("&'static str", "");
                        let allowed = matches!(&c[1], "name" | "names" | "program" | "origin" | "private" | "private_program" | "private_names" | "private_origin");
                        assert!(allowed || !runtime.is_match(&args), "{p:?}: `{}` returns a log-safe value from a runtime string ({})", &c[1], &c[2]);
                    }
                }
            }
        }
        checked.sort();
        assert_eq!(checked, ["log_table", "name", "names", "origin", "private", "private_names", "private_origin", "private_program", "program"], "the log-safe constructors");
    }

    /// T2 m5: `emit` and `emit_retro` are public for the macros only; no other code calls them, so
    /// nothing reaches the log without `LogSafe` arguments and a checked format.
    #[test]
    fn emit_is_called_only_by_the_macros() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut dirs = vec![src.clone()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") && !p.ends_with("dlog.rs") {
                    let t = std::fs::read_to_string(&p).unwrap();
                    let live = t.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
                    assert!(!live.contains("dlog::emit(") && !live.contains("dlog::emit_retro("), "{p:?} calls the log's emit directly");
                }
            }
        }
    }

    /// Every live `dlog!` and `rlog!` call: (file, macro, format string, argument text).
    fn live_sites() -> Vec<(String, &'static str, String, String)> {
        let call = regex::Regex::new(r"\b(dlog|rlog)!\s*[(\[{]").unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        let mut dirs = vec![src.clone()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                    continue;
                }
                if p.extension().is_none_or(|x| x != "rs") {
                    continue;
                }
                let rel = p.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
                let text = std::fs::read_to_string(&p).unwrap();
                // Tests and docs mention the macros; only the code above them counts. The split is
                // at the test module, not the first `#[cfg(test)]` (a test-only static above live
                // code hid webhost_win.rs's sites: the 13w x 13x merge).
                let live = text.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
                for m in call.captures_iter(live) {
                    let mac: &'static str = if &m[1] == "dlog" { "dlog" } else { "rlog" };
                    let rest = &live[m.get(0).unwrap().end()..];
                    // The call ends at its matching bracket.
                    let mut depth = 1;
                    let mut end = rest.len();
                    for (i, c) in rest.char_indices() {
                        match c {
                            '(' | '[' | '{' => depth += 1,
                            ')' | ']' | '}' => {
                                depth -= 1;
                                if depth == 0 {
                                    end = i;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    let body = &rest[..end];
                    let fmt = body.split('"').nth(1).unwrap_or("").to_string();
                    let args = body.rsplit_once('"').map_or(String::new(), |(_, a)| a.to_string());
                    found.push((rel.clone(), mac, fmt, args));
                }
            }
        }
        found
    }

    /// Every `dlog!` and `rlog!` call site is listed; a format string never names a secret-shaped
    /// word and never captures a variable inline (an inline capture skips the `LogSafe` check);
    /// and no argument is raw terminal input, a paste, a title, a URL, an environment value or a
    /// token: only a number, a flag, a literal or `name(..)` of a selector or a program.
    #[test]
    fn log_call_sites_are_listed_and_safe() {
        let sites = live_sites();
        let mut counts: Vec<(String, usize)> = Vec::new();
        for (rel, _, fmt, args) in &sites {
            for bad in FORBIDDEN_WORDS {
                assert!(!fmt.to_ascii_lowercase().contains(bad), "{rel}: a log format names `{bad}`: {fmt}");
            }
            assert!(!has_capture(fmt), "{rel}: an inline capture in a log format: {fmt}");
            for bad in FORBIDDEN_ARG_WORDS {
                assert!(!args.to_ascii_lowercase().contains(bad), "{rel}: a log argument names `{bad}` (raw input, a paste, a title, a url or a secret): {args}");
            }
            match counts.iter_mut().find(|(f, _)| f == rel) {
                Some((_, n)) => *n += 1,
                None => counts.push((rel.clone(), 1)),
            }
        }
        counts.sort();
        let want: Vec<(String, usize)> = CALL_SITES.iter().map(|(f, n)| (f.to_string(), *n)).collect();
        assert_eq!(counts, want, "a new dlog!/rlog! call site needs a line in CALL_SITES after a secrets review");
    }

    /// B3: the state size files are made by the same owner-only helper: replaced when present,
    /// one allow entry for the user.
    #[cfg(windows)]
    #[test]
    fn private_files_are_owner_only_and_replaced() {
        let name = format!("statesize.test-{}.txt", std::process::id());
        let first = save_private(&name, b"first\n").unwrap();
        let second = save_private(&name, b"2\n").unwrap();
        assert_eq!(first, second);
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "2\n", "replaced, not appended");
        let dir = log_dirs().into_iter().find(|d| second.starts_with(d.path())).unwrap();
        let sddl = localfs::dacl_sddl(&dir.unfollowed(&name).unwrap()).unwrap();
        assert_eq!(sddl.matches("(A;").count(), 1, "{sddl}");
        let _ = localfs::remove_unfollowed(&dir.unfollowed(&name).unwrap());
        assert!(save_private("..\\x.txt", b"x").is_err() || !Path::new("..\\x.txt").exists());
    }

    /// The scrub and the ring (`DL:288-366`): keystroke fields are redacted, and secret shapes
    /// go too (P2).
    #[test]
    fn scrub_follows_iterm2() {
        assert_eq!(scrub("key chars=\"ab\" unmodchars=\"c\" x"), "key chars=\"[redacted]\" unmodchars=\"[redacted]\" x");
        assert_eq!(scrub("no keystrokes here"), "no keystrokes here");
        assert_eq!(scrub("chars=abc"), "chars=abc", "no quote, no scrub");
        assert_eq!(scrub("login password=hunter2 ok"), "login password=[redacted] ok");
        assert_eq!(scrub("Authorization: Bearer abc.def"), "Authorization: Bearer [redacted]");
        assert_eq!(scrub("cookie: sid=1"), "cookie: [redacted]");
        assert_eq!(scrub("open https://me:pw@host/x"), "open https://[redacted]@host/x");
    }

    /// `DL:333-366`: the ring keeps the newest lines that fit, never fewer than one; while
    /// logging the line goes to the body.
    #[test]
    fn ring_follows_iterm2() {
        assert_eq!(RING_MAX, 10 * 1024 * 1024);
        assert_eq!(ring_entry(1700000000, 42, "bell_ui.rs", 33, "termurion::app::bell_ui", "Beep"), "1700000000.000042 bell_ui.rs:33 (termurion::app::bell_ui): Beep\n");
        let mut log = Log::with_caps(MAX_LOG, 30);
        for i in 0..5 {
            log.remember(&format!("line number{i}\n"));
        }
        assert_eq!(log.ring_len(), 2, "two 13-byte lines fit in 30");
        assert_eq!(log.ring_text(), "line number3\nline number4\n");
        let mut tiny = Log::with_caps(MAX_LOG, 5);
        tiny.remember("a line longer than the cap\n");
        assert_eq!(tiny.ring_len(), 1, "never fewer than one");
        tiny.remember("next\n");
        assert_eq!(tiny.ring_text(), "next\n");
        let mut log = Log::default();
        log.remember("chars=\"q\" typed\n");
        assert_eq!(log.ring_text(), "chars=\"[redacted]\" typed\n", "the ring scrubs");
        log.clear_ring();
        assert_eq!(log.ring_text(), "");
        let mut on = Log::default();
        on.start(String::new());
        on.remember("to the body\n");
        assert_eq!(on.ring_len(), 0);
        assert_eq!(on.stop().unwrap().1, "to the body\n");
    }

    /// `RLogRedact` (`DL:313-331`): the full text only while logging; and `rlog!` keeps a line
    /// in the ring while off and in the log while on.
    #[test]
    fn rlog_and_redact_follow_iterm2() {
        let _g = global_guard();
        clear_ring();
        assert_eq!(redact("full", "redacted"), "redacted");
        crate::rlog!("kept {}", 3u64);
        assert!(ring_text().ends_with(": kept 3\n"), "{}", ring_text());
        assert!(ring_text().contains(" dlog.rs:"));
        start_logging("H\n".into(), true);
        assert_eq!(redact("full", "redacted"), "full");
        crate::rlog!("while on {}", 4u64);
        let (_, body, _) = stop().unwrap();
        assert!(body.ends_with(": while on 4\n"), "{body}");
        assert!(!ring_text().contains("while on"), "never in the ring while logging");
        clear_ring();
        assert_eq!(ring_text(), "");
        assert_eq!(NO_RING_HEADING, "No Retrospective Logs");
        assert_eq!(NO_RING_TEXT, "No retrospective debug logs have been recorded yet.");
        assert_eq!(RING_FILE, "retrospective-debuglog.txt");
        assert_eq!(RING_SAVE_TITLE, "Save Retrospective Debug Logs");
        assert_eq!(RING_SAVE_FAILED_HEADING, "Could Not Save");
        assert_eq!(ring_save_failed("disk full"), "Failed to save retrospective debug logs: disk full");
    }

    /// iTerm2 d482a3091: the always-on ring keeps a private value's length only.
    #[test]
    fn ring_redacts_private_values() {
        let _g = global_guard();
        clear_ring();
        crate::rlog!("dir {}", private("/home/x/secret"));
        let ring = ring_text();
        assert!(ring.contains("dir <private, 14 chars>"), "{ring}");
        assert!(!ring.contains("secret") && !ring.contains("/home/x"), "{ring}");
        assert_eq!(format!("{:?}", private("/home/x/secret")), "<private, 14 chars>");
        clear_ring();
    }

    /// Review focus 5: logging turned on later still gets the whole value; only the ring is redacted.
    #[test]
    fn debug_log_keeps_full_values_ring_does_not() {
        let _g = global_guard();
        clear_ring();
        start_logging("H\n".into(), true);
        crate::rlog!("dir {}", private("/home/x/secret"));
        crate::rlog!("odd {}", private("a\nb\u{1b}c"));
        let (_, body, _) = stop().unwrap();
        assert!(body.contains(": dir /home/x/secret\n"), "{body}");
        assert!(body.contains(": odd a?b?c\n"), "a value cannot split or escape a line: {body}");
        assert!(!ring_text().contains("secret"), "{}", ring_text());
        crate::rlog!("dir {}", private("/home/x/secret"));
        assert!(ring_text().contains("<private, 14 chars>") && !ring_text().contains("secret"));
        clear_ring();
    }

    /// The `rlog!` calls of one source text, joined across lines: (line, format, args split at
    /// top-level commas, call text, exempt by a `// Not private:` comment just above).
    fn calls_in(live: &str) -> Vec<(usize, String, Vec<String>, String, bool)> {
        let call = regex::Regex::new(r"\brlog!\s*[(\[{]").unwrap();
        let mut found = Vec::new();
        for m in call.find_iter(live) {
            let line_start = live[..m.start()].rfind('\n').map_or(0, |i| i + 1);
            if live[line_start..m.start()].trim_start().starts_with("//") {
                continue;
            }
            let rest = &live[m.end()..];
            let (mut depth, mut end, mut in_str, mut esc) = (1, rest.len(), false, false);
            let (mut args, mut cur) = (Vec::new(), String::new());
            for (i, c) in rest.char_indices() {
                if in_str {
                    cur.push(c);
                    if esc {
                        esc = false;
                    } else if c == '\\' {
                        esc = true;
                    } else if c == '"' {
                        in_str = false;
                    }
                    continue;
                }
                match c {
                    '"' => {
                        in_str = true;
                        cur.push(c);
                    }
                    '(' | '[' | '{' => {
                        depth += 1;
                        cur.push(c);
                    }
                    ')' | ']' | '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = i;
                            break;
                        }
                        cur.push(c);
                    }
                    ',' if depth == 1 => args.push(std::mem::take(&mut cur)),
                    _ => cur.push(c),
                }
            }
            if !cur.trim().is_empty() {
                args.push(cur);
            }
            let mut args: Vec<String> = args.iter().map(|a| a.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
            let fmt = if args.is_empty() { String::new() } else { args.remove(0) };
            let line = live[..m.start()].matches('\n').count() + 1;
            let above = live[..line_start].lines().last().unwrap_or("").trim();
            let call_text = live[m.start()..m.end() + end].split_whitespace().collect::<Vec<_>>().join(" ");
            found.push((line, fmt, args, call_text, above.starts_with("// Not private:")));
        }
        found
    }

    /// The text of a call's argument list from `open` (just after a `(`) to its closing paren.
    fn balanced(text: &str) -> &str {
        let mut depth = 1;
        for (i, c) in text.char_indices() {
            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &text[..i];
                    }
                }
                _ => {}
            }
        }
        text
    }

    /// Every identifier an expression uses, including a `{name}` inside a string literal and
    /// the names a `format!` captures; the words inside a literal are not identifiers.
    fn idents(expr: &str) -> Vec<String> {
        let lit = regex::Regex::new(r#""(?:[^"\\]|\\.)*""#).unwrap();
        let word = regex::Regex::new(r"[A-Za-z_][A-Za-z0-9_]*").unwrap();
        let cap = regex::Regex::new(r"\{([A-Za-z_][A-Za-z0-9_]*)").unwrap();
        let mut out: Vec<String> = Vec::new();
        for l in lit.find_iter(expr) {
            out.extend(cap.captures_iter(l.as_str()).map(|c| c[1].to_string()));
        }
        let bare = lit.replace_all(expr, "\"\"");
        out.extend(word.find_iter(&bare).map(|w| w.as_str().to_string()));
        out
    }

    /// The rules of the private-value scan, for one source text (the live part of a file): every
    /// offender as `file:line: why`. A helper (`name`, `names`, `program`, `origin`) must not
    /// wrap anything that is named like a private value, in any segment, method call or
    /// `format!`; `program(`, `origin(` and `names(` never go in an `rlog!` raw; the word before
    /// a `{}` names its argument, and an argument that is a bare variable or field under a private
    /// word needs `private(..)` (or a `// Not private:` comment above the call); and a `Name`
    /// bound with `let` from a private value must not reach an `rlog!` of the file.
    fn private_offenses(file: &str, live: &str) -> Vec<String> {
        let private_word = regex::Regex::new(r"(?i)title|path|dir|folder|host|user|url|origin|command|cmd|query|text|profile|notification|status|regex|subject|job|script").unwrap();
        let helper = regex::Regex::new(r"\b(?:name|names|program|origin)\(").unwrap();
        let direct = regex::Regex::new(r"\b(?:program|origin|names)\(").unwrap();
        let hole = regex::Regex::new(r"\{[^{}]*\}").unwrap();
        let word = regex::Regex::new(r"[A-Za-z]+").unwrap();
        let bare = regex::Regex::new(r"^&?\s*\*?\s*[A-Za-z_][A-Za-z0-9_]*(?:\s*(?:\.|::)\s*[A-Za-z_][A-Za-z0-9_]*(?:\(\))?)*$").unwrap();
        let private_in = |expr: &str| idents(expr).into_iter().find(|i| private_word.is_match(i));
        let calls = calls_in(live);
        let mut out = Vec::new();
        for (line, fmt, args, call, exempt) in &calls {
            // `// Not private:` vouches for the bare variables only; every other rule still holds.
            let mut bad: Vec<String> = Vec::new();
            for h in helper.find_iter(call) {
                let inner = balanced(&call[h.end()..]);
                if let Some(i) = private_in(inner) {
                    bad.push(format!("{} wraps `{i}`", h.as_str()));
                }
            }
            for d in direct.find_iter(call) {
                bad.push(format!("{} in an rlog!", d.as_str()));
            }
            // The nearest word before the Nth `{}` names the Nth argument (None when there is none).
            let plain = fmt.replace("{{", "  ").replace("}}", "  ");
            // An inline `{name}` (or `{0}`) is a hole with no argument, which would shift the walk.
            for m in hole.find_iter(&plain) {
                let inner = &m.as_str()[1..m.as_str().len() - 1];
                if !inner.split(':').next().unwrap_or("").trim().is_empty() {
                    bad.push(format!("inline `{}` in the format", m.as_str()));
                }
            }
            let mut at = 0;
            for (n, m) in hole.find_iter(&plain).enumerate() {
                let before = &plain[at..m.start()];
                at = m.end();
                let w = word.find_iter(before).last().map(|w| w.as_str().to_string());
                let (Some(w), Some(arg)) = (w, args.get(n)) else { continue };
                if !private_word.is_match(&w) || arg.contains("private(") || arg.contains("private_program(") || arg.contains("private_names(") || arg.contains("private_origin(") {
                    continue;
                }
                if helper.is_match(arg) || (!*exempt && bare.is_match(arg.trim())) {
                    bad.push(format!("`{w} {{}}` gets {arg} (use dlog::private)"));
                }
            }
            bad.dedup();
            if !bad.is_empty() {
                out.push(format!("{file}:{line}: {}", bad.join("; ")));
            }
        }
        // A `Name` bound ahead of the call.
        let bound = regex::Regex::new(r"let\s+(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(?:crate::)?(?:dlog::)?(?:name|names|program|origin)\(").unwrap();
        for b in bound.captures_iter(live) {
            let inner = balanced(&live[b.get(0).unwrap().end()..]);
            let Some(why) = private_in(inner).or_else(|| (b[0].contains("program(") || b[0].contains("origin(")).then(|| "program/origin".to_string())) else { continue };
            let var = regex::Regex::new(&format!(r"\b{}\b", &b[1])).unwrap();
            if let Some((line, ..)) = calls.iter().find(|(_, _, args, ..)| args.iter().any(|a| var.is_match(a))) {
                out.push(format!("{file}:{line}: `{}` was made from `{why}` and is logged", &b[1]));
            }
        }
        out
    }

    /// What in `text` would put Clone Session's token or state where it is saved, logged or put
    /// on a command line (iTerm2 c5d721e8e e43adb458).
    fn clone_state_offenses(rel: &str, text: &str) -> Vec<String> {
        const NAMES: [&str; 5] = ["clone_state", "ITERM2_CLONE_TOKEN", "ITERM2_CLONE_STATE", "TOKEN_VAR", "STATE_VAR"];
        let named = |code: &str| NAMES.iter().any(|n| code.contains(n));
        // From `rest`'s start to the bracket that closes the first one opened.
        let span = |rest: &str| {
            let (mut depth, mut quoted, mut escaped) = (0i32, false, false);
            for (i, c) in rest.char_indices() {
                if quoted {
                    quoted = escaped || c != '"';
                    escaped = !escaped && c == '\\';
                    continue;
                }
                match c {
                    '"' => quoted = true,
                    '(' | '{' => depth += 1,
                    ')' | '}' => {
                        depth -= 1;
                        if depth <= 0 {
                            return i + 1;
                        }
                    }
                    ';' if depth == 0 => return i,
                    _ => {}
                }
            }
            rest.len()
        };
        let sites = regex::Regex::new(r"\b(?:dlog|rlog)!\s*[(\[{]|\.args?\(|derive\([^)]*\b(?:Serialize|Deserialize)\b[^)]*\)\]").unwrap();
        let mut out = Vec::new();
        for m in sites.find_iter(text) {
            let from = if m.as_str().starts_with("derive") { m.end() } else { m.start() };
            let code = &text[from..from + span(&text[from..])];
            if named(code) {
                out.push(format!("{rel}: {}", m.as_str()));
            }
        }
        for line in text.lines().filter(|l| (l.contains("arrangement") || l.contains("restore_state")) && named(l)) {
            out.push(format!("{rel}: {}", line.trim()));
        }
        if (rel.contains("arrangement") || rel.contains("restore")) && named(text) {
            out.push(format!("{rel}: a saved-state file names it"));
        }
        out
    }

    #[test]
    fn clone_state_reaches_no_saved_or_logged_place() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let (mut offenders, mut seen, mut dirs) = (Vec::new(), 0, vec![src.clone()]);
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let rel = p.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
                    let text = std::fs::read_to_string(&p).unwrap();
                    let live = text.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
                    seen += 1;
                    offenders.extend(clone_state_offenses(&rel, live));
                    // The registry's own file logs, serializes by derive and starts nothing.
                    if rel == "clone_state.rs" {
                        for word in ["rlog!", "dlog!", "println!", "Serialize", "Command", "std::fs"] {
                            assert!(!live.contains(word), "clone_state.rs has {word}");
                        }
                        assert!(live.contains("pub struct Registry"), "the scan read the registry");
                    }
                }
            }
        }
        assert!(seen > 300, "the scan found only {seen} files");
        assert!(offenders.is_empty(), "Clone Session's secrets:\n{}", offenders.join("\n"));
        for bad in [
            "crate::rlog!(\"{}\",\n    crate::clone_state::STATE_VAR);",
            "crate::dlog!(\"{:?}\", std::env::var(\"ITERM2_CLONE_TOKEN\"));",
            "cmd.arg(format!(\"ITERM2_CLONE_STATE={s}\"));",
            "cmd.args([\"-e\", TOKEN_VAR]);",
            "#[derive(Debug, serde::Serialize)]\nstruct Saved {\n    registry: crate::clone_state::Registry,\n}",
            "arrangement.insert(clone_state::STATE_VAR, v);",
            "self.restore_state(env[\"ITERM2_CLONE_STATE\"]);",
            "crate::rlog!(\"a) {}\", TOKEN_VAR);",
        ] {
            assert!(!clone_state_offenses("plant.rs", bad).is_empty(), "not caught: {bad}");
        }
        assert!(!clone_state_offenses("arrangement.rs", "let k = \"ITERM2_CLONE_STATE\";").is_empty());
        for good in ["cmd.env_remove(crate::clone_state::TOKEN_VAR);", "crate::rlog!(\"a\"); let r = clone_state::Registry::new(now);", "#[derive(Serialize)]\nstruct A { b: u8 }\nuse crate::clone_state::Issuer;"] {
            assert!(clone_state_offenses("plant.rs", good).is_empty(), "caught: {good}");
        }
    }

    /// iTerm2 5a8bb341f's source scan: no `rlog!` in `src/` passes a private value through a
    /// log-name helper. Error text stays plain by the owner's decision, as upstream.
    #[test]
    fn rlog_never_names_private_values() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let (mut offenders, mut calls, mut dirs) = (Vec::new(), 0, vec![src.clone()]);
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let rel = format!("src/{}", p.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/"));
                    let text = std::fs::read_to_string(&p).unwrap();
                    let live = text.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
                    calls += calls_in(live).len();
                    offenders.extend(private_offenses(&rel, live));
                }
            }
        }
        offenders.sort();
        assert!(calls > 100, "the scan found only {calls} rlog! calls");
        assert!(offenders.is_empty(), "these rlog! calls pass a private value through a log name; use dlog::private(..), a length or a bool, or put `// Not private: why` above the call:\n{}", offenders.join("\n"));
    }

    /// The scan's own rules on planted code: each form must be reported.
    #[test]
    fn the_private_scan_catches_every_planted_form() {
        let plant = |code: &str| private_offenses("plant.rs", code);
        for bad in [
            "crate::rlog!(\n    \"opened {}\",\n    crate::dlog::name(&self.tab.title)\n);",
            "crate::rlog!(\"opened {}\", crate::dlog::name(&p.working_directory));",
            "crate::rlog!(\"opened {}\", crate::dlog::name(&tab.profile_name));",
            "crate::rlog!(\"x {}\", dlog::name(host.as_str()));",
            "crate::rlog!(\"x {}\", dlog::name(&tab.title.clone()));",
            "crate::rlog!(\"x {}\", dlog::name(&path.to_string()));",
            "crate::rlog!(\"{} opened host {}\", n, dlog::name(&h));",
            "crate::rlog!(\"x {}\", dlog::name(&format!(\"{}\", path)));",
            "crate::rlog!(\"x {}\", dlog::name(&format!(\"{path}\")));",
            "let shown = dlog::name(&window_title);\ncrate::rlog!(\"window {}\", shown);",
            "crate::rlog!(\"opened host {}\", host);",
            "crate::rlog!(\"x {}\", dlog::origin(&u));",
            "crate::rlog!(\"x {}\", dlog::program(&c));",
            "crate::rlog!(\"x {}\", dlog::names(&jobs));",
            // The hatch covers the bare variable, not a second leak in the same call.
            "// Not private: a fixed word\ncrate::rlog!(\"host {} at {}\", host, dlog::name(&p.title));",
            "// Not private: a fixed word\ncrate::rlog!(\"host {}\", dlog::origin(&u));",
            "let shown = dlog::name(&window_title);\n// Not private: a fixed word\ncrate::rlog!(\"window {}\", shown);",
            "crate::rlog!(\"opened {path} at {}\", n);",
            "crate::rlog!(\"opened {0} at {}\", n);",
        ] {
            assert!(!plant(bad).is_empty(), "not caught: {bad}");
        }
        for good in [
            "crate::rlog!(\"opened {}\", dlog::private(&self.tab.title));",
            "crate::rlog!(\"x {}\", dlog::name(&e));",
            "crate::rlog!(\"{} opened host {}\", n, dlog::private(&h));",
            "// Not private: a fixed word\ncrate::rlog!(\"host {}\", host);",
            "crate::rlog!(\"windows {}\", self.registry.order().len());",
            "let kind = dlog::name(&k);\ncrate::rlog!(\"kind {}\", kind);",
            "crate::rlog!(\"x {}\", dlog::private_program(&c));",
            "crate::rlog!(\"x {:?} {{literal}}\", n);",
        ] {
            assert!(plant(good).is_empty(), "false alarm on: {good}: {:?}", plant(good));
        }
        assert!(plant("crate::rlog!(\"a\");\ncrate::rlog!(\"opened {}\",\n  dlog::name(&p.title));")[0].starts_with("plant.rs:2:"), "the line is the call's");
    }

    /// Debug-log values are masked and capped: line and bidi controls cannot reorder or split a log.
    #[test]
    fn private_values_are_inert_in_the_debug_log() {
        let shown = format!("{}", private("a\u{2028}b\u{202e}c\u{200f}d\u{feff}e"));
        assert_eq!(shown, "a?b?c?d?e");
        let long = format!("{}", private(&"x".repeat(5000)));
        assert_eq!(long.chars().count(), 1025);
        assert!(long.ends_with('\u{2026}'));
    }

    /// A click on a notification stops the log only when the automatic-start notice is still the
    /// last notification shown; every notification goes through `notify::show_with`, which counts.
    #[test]
    fn only_the_debug_notice_click_stops_logging() {
        assert!(same_notice(Some(4), 4));
        assert!(!same_notice(Some(4), 5), "another notification was shown since");
        assert!(!same_notice(None, 4));
        let n = include_str!("platform/windows/notify.rs");
        assert!(n.split("pub fn show_with(").nth(1).unwrap().split("\n}").next().unwrap().contains("SHOWN.fetch_add"), "show_with counts every notification");
        let a = include_str!("app/alerts_ui.rs");
        assert!(a.split("fn reveal_newest(").nth(1).unwrap().split("\n    }").next().unwrap().contains("same_notice("), "the click compares");
    }

    /// `AD:1130`, P21: the one teardown stops the log and writes the file, and a panic reaches
    /// it through the panic hook.
    #[test]
    fn the_teardown_saves_the_log() {
        let m = include_str!("app/mod.rs");
        let teardown = m.split("pub(crate) fn teardown_process()").nth(1).and_then(|r| r.split("\n}").next()).expect("teardown_process");
        assert!(teardown.contains("crate::dlog::stop_at_exit()"), "teardown writes the debug log");
        let run = m.split("pub fn run()").nth(1).unwrap();
        assert!(run.contains("crate::dlog::mark_main_thread()"), "the event loop's thread is recorded");
    }

    /// The pure choice of the log folder: `%TEMP%` only when the judge accepts it (B3).
    #[cfg(windows)]
    #[test]
    fn temp_on_a_share_falls_back() {
        let _td = crate::test_tmp::TempDir::new("t");
        let local = _td.to_path_buf();
        std::fs::create_dir_all(local.join("TermurionDlogTest")).unwrap();
        let env = |share: bool| {
            let local = local.clone();
            move |k: &str| match k {
                "TEMP" if share => Some(r"\\srv\share\tmp".to_string()),
                "TEMP" => Some(local.to_string_lossy().to_string()),
                "LOCALAPPDATA" => Some(local.join("TermurionDlogTest").to_string_lossy().to_string()),
                _ => None,
            }
        };
        let dirs: Vec<PathBuf> = log_dirs_with(&env(false)).into_iter().map(|d| d.into_path_buf()).collect();
        assert_eq!(dirs[0], local, "a local TEMP is the first choice");
        let dirs: Vec<PathBuf> = log_dirs_with(&env(true)).into_iter().map(|d| d.into_path_buf()).collect();
        assert!(dirs.iter().all(|d| !d.to_string_lossy().starts_with(r"\\")), "a share is never a candidate: {dirs:?}");
        assert!(dirs.first().is_some_and(|d| d.ends_with(r"TermurionDlogTest\Termurion\Logs")), "Local AppData is the fallback: {dirs:?}");
    }

    #[cfg(windows)]
    fn scratch(tag: &str) -> (crate::test_tmp::TempDir, localfs::LocalPath) {
        let td = crate::test_tmp::TempDir::new(&format!("dlog-{tag}"));
        let local = localfs::LocalPath::judge(&td).expect("a temp folder is local");
        (td, local)
    }

    /// B3: a new file has exactly one allow ACE, for this user; a planted link is refused and
    /// the entry renamed away; the file is the user's own.
    #[cfg(windows)]
    #[test]
    fn log_file_is_owner_only_and_unfollowed() {
        let (_td, dir) = scratch("acl");
        let path = save_in(&dir, "H\n", "body\n", "F\n", false).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "H\nbody\nF\n");
        let sddl = localfs::dacl_sddl(&dir.unfollowed(FILE_NAME).unwrap()).unwrap();
        assert_eq!(sddl.matches("(A;").count(), 1, "one allow ACE: {sddl}");
        assert!(sddl.contains(&crate::platform::windows::ipc::user_sid().unwrap()) && sddl.starts_with("D:P"), "for the user, protected: {sddl}");
        // A planted junction at the file's name is not followed and not written through.
        let (_td, target) = scratch("acl-target");
        let _ = std::fs::remove_file(&path);
        let status = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&path).arg(target.path()).output().unwrap();
        assert!(status.status.success(), "mklink: {}", String::from_utf8_lossy(&status.stdout));
        let saved = save_in(&dir, "H2\n", "b2\n", "F2\n", true).unwrap();
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "H2\nb2\nF2\n", "a fresh file stands at the name");
        assert!(std::fs::read_dir(target.path()).unwrap().next().is_none(), "nothing was written through the junction");
        let stale = std::fs::read_dir(dir.path()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("debuglog.stale-")).count();
        assert_eq!(stale, 1, "the planted entry was renamed away");
        let _ = std::fs::remove_dir_all(dir.path());
        let _ = std::fs::remove_dir_all(target.path());
    }

    /// T1 m1: one lock serializes every disk write of the log: `remove_old_files` (on the UI thread, at
    /// start) waits for a save that is running instead of deleting the file under it.
    #[cfg(windows)]
    #[test]
    fn saves_are_serialized() {
        let held = SAVE.lock().unwrap_or_else(|e| e.into_inner());
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let d = done.clone();
        let t = std::thread::spawn(move || {
            remove_old_files();
            d.store(true, Ordering::SeqCst);
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!done.load(Ordering::SeqCst), "remove_old_files must wait for a save in progress");
        drop(held);
        t.join().unwrap();
        assert!(done.load(Ordering::SeqCst));
    }

    /// T1 m3: an existing log whose DACL is wider than the one owner-only entry (inherited from the
    /// folder) is not appended to: it is renamed away and a fresh owner-only file starts.
    #[cfg(windows)]
    #[test]
    fn a_log_with_a_wider_dacl_is_not_appended_to() {
        let (_td, dir) = scratch("wide");
        // Our own file (owner is the user, one ACE), then a second allow entry for Everyone.
        let first = save_in(&dir, "OLD\n", "", "", false).unwrap();
        let grant = std::process::Command::new("icacls").arg(&first).args(["/grant", "*S-1-1-0:R"]).output().unwrap();
        assert!(grant.status.success(), "icacls: {}", String::from_utf8_lossy(&grant.stdout));
        let wide = localfs::dacl_sddl(&dir.unfollowed(FILE_NAME).unwrap()).unwrap();
        assert!(wide.matches("(A;").count() > 1, "the file now has a wider DACL: {wide}");
        let saved = save_in(&dir, "H\n", "b\n", "F\n", true).unwrap();
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "H\nb\nF\n", "a fresh file, not appended");
        let sddl = localfs::dacl_sddl(&dir.unfollowed(FILE_NAME).unwrap()).unwrap();
        assert_eq!(sddl.matches("(A;").count(), 1, "{sddl}");
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// T1 m2: the file `prepare` judged is the handle the chunks go through (the name is not opened again).
    #[cfg(windows)]
    #[test]
    fn prepare_hands_back_the_judged_handle() {
        use std::io::Write;
        let (_td, dir) = scratch("handle");
        let file = dir.unfollowed(FILE_NAME).unwrap();
        assert!(matches!(prepare(&dir, &file, true, 1, 1 << 20), Ok(Prepared::Fresh)), "no file yet");
        save_in(&dir, "one\n", "", "", false).unwrap();
        match prepare(&dir, &file, true, 1, 1 << 20) {
            Ok(Prepared::Append(mut f)) => f.write_all(b"two\n").unwrap(),
            _ => panic!("our own file is appended to through its handle"),
        }
        assert_eq!(std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap(), "one\ntwo\n");
        let _ = std::fs::remove_dir_all(dir.path());
    }

    /// B3: appending never grows the file past the cap; the old one is kept as `.old` once.
    #[cfg(windows)]
    #[test]
    fn append_is_capped() {
        let (_td, dir) = scratch("cap");
        save_in_capped(&dir, "H1\n", "one\n", "F1\n", false, 64).unwrap();
        save_in_capped(&dir, "H2\n", "two\n", "F2\n", true, 64).unwrap();
        let p = dir.path().join(FILE_NAME);
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("H1") && text.contains("H2"), "under the cap it appends: {text}");
        let big = "x".repeat(100);
        save_in_capped(&dir, "H3\n", &big, "F3\n", true, 64).unwrap();
        let now = std::fs::read_to_string(&p).unwrap();
        assert!(now.starts_with("H3") && !now.contains("H1"), "over the cap a fresh file starts: {}", now.len());
        let old = std::fs::read_to_string(dir.path().join(OLD_NAME)).unwrap();
        assert!(old.contains("H1") && old.contains("H2"), "the earlier file is the one generation kept");
        save_in_capped(&dir, "H4\n", &big, "F4\n", true, 64).unwrap();
        let old = std::fs::read_to_string(dir.path().join(OLD_NAME)).unwrap();
        assert!(old.contains("H3") && !old.contains("H1"), "a second rotation replaces the first .old");
        let _ = std::fs::remove_dir_all(dir.path());
    }
}

#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use tests::global_guard;
