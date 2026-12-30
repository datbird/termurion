//! Session logging as iTerm2 does it (`iTermLoggingHelper.m`, `HTMLEncoding.swift`): four
//! formats, Windows-safe file names, and a file writer that lives on its own thread.
//!
//! A log is a security and integrity surface: the file name is sanitized so it never leaves
//! its folder or names a device, the file system is touched only on the writer thread (a
//! network folder never stalls the UI), the queue between them is bounded, and a logger
//! that was stopped or failed writes nothing more.

use crate::palette::Palette;
use crate::stamps::Parts;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use alacritty_terminal::vte::{Params, Parser, Perform};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// iTerm2's `iTermLoggingStyle` (`LH`): the numbers are the stored values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Raw,
    PlainText,
    Html,
    Asciicast,
}

impl Style {
    /// An unknown number is Raw, as `iTermLoggingStyleRaw = 0` is the fall-through.
    pub fn from_int(v: i64) -> Style {
        match v {
            1 => Style::PlainText,
            2 => Style::Html,
            3 => Style::Asciicast,
            _ => Style::Raw,
        }
    }

    /// Takes the bytes the program wrote (`LH:221-243`).
    pub fn raw(self) -> bool {
        matches!(self, Style::Raw | Style::Asciicast)
    }

    /// Takes the cooked text.
    pub fn cooked(self) -> bool {
        matches!(self, Style::PlainText | Style::Html)
    }
}

pub const STYLE_LABELS: [&str; 4] = ["Raw data", "Plain text", "HTML", "ASCIInema"];
pub const LOGGING_STYLE_KEY: &str = "NoSyncLoggingStyle";
pub const FOLDER_HEADING: &str = "Logging Folder Not Found";
pub const CANNOT_WRITE: &str = "Couldn\u{2019}t write to session log";
pub const LOGGING_PROBLEM_HEADING: &str = "Session Logging Problem";
pub const EXISTS_BODY: &str = "A file or folder with the same name already exists. Replacing it will overwrite its current contents.";
pub const REPLACE: &str = "Replace";
pub const APPEND: &str = "Append";

pub fn create_folder_text(dir: &str) -> String {
    format!("Would you like to create the directory at {dir}?")
}

pub fn cannot_start_text(profile: &str, error: &str) -> String {
    format!("Cannot start logging to session with profile \u{201c}{profile}\u{201d}: {error}")
}

pub fn exists_heading(file: &str) -> String {
    format!("\u{201c}{file}\u{201d} already exists. Do you want to replace it or append to it?")
}

// ---------------------------------------------------------------- file names

/// The longest file name taken; Windows allows 255 UTF-16 units and the folder needs room.
const MAX_NAME: usize = 200;

/// The longest file name in UTF-8 bytes: ext4 and APFS take 255 bytes, whatever the characters
/// (iTerm2 800dcf986). Four-byte letters can pass `MAX_NAME` units and still pass this.
const MAX_BYTES: usize = 255;

/// What stands in for a name with nothing left in it.
const FALLBACK_NAME: &str = "session.log";

/// A formatted log name made safe for Windows: iTerm2's "/" becomes "__" (`PSA:160-166`),
/// then every character Windows forbids becomes "_", so no separator survives and the name
/// cannot leave its folder. Beyond iTerm2: control characters become "_", trailing dots
/// and spaces (which Windows drops) go, a name of only dots is replaced, a device name
/// (`is_device`, with or without an extension) gets a leading "_", and the length is bounded
/// (`cut_name`: the stem is cut, never the extension).
pub fn safe_file_name(formatted: &str) -> String {
    let name: String = formatted
        .replace('/', "__")
        .chars()
        .map(|c| if matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c })
        .collect();
    let trimmed = name.trim_end_matches(['.', ' ']);
    if trimmed.trim_start_matches(' ').is_empty() {
        return FALLBACK_NAME.to_string();
    }
    // A leading dot would hide the file (iTerm2 800dcf986).
    let dotted;
    let trimmed = match trimmed.strip_prefix('.') {
        Some(rest) => {
            dotted = format!("_{rest}");
            dotted.as_str()
        }
        None => trimmed,
    };
    let name = cut_name(trimmed);
    if crate::inert_files::is_device_name(&name) {
        return format!("_{name}");
    }
    name
}

/// An automatic log's file name: the safe name, always ending in ".log" (any other ending, or
/// none, gets ".log" appended: `x.bat` is `x.bat.log`), so shell output is never written to a name
/// Windows runs, whoever set the template (13q final fix 5: Settings, an imported profile, an
/// arrangement, an archive, a program's value). The cut of a long name keeps the ending.
pub fn log_file_name(formatted: &str) -> String {
    let name = safe_file_name(formatted);
    if name.len() >= 4 && name.is_char_boundary(name.len() - 4) && name[name.len() - 4..].eq_ignore_ascii_case(".log") {
        return name;
    }
    safe_file_name(&format!("{name}.log"))
}

/// The UTF-16 units of `s`: Windows counts file names in them.
fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

/// A name over `MAX_NAME` units cut to fit. The extension is never what is cut: a name ending in
/// ".log" keeps it; any other ending (an extension the program's own title could have made, ".bat",
/// ".cmd", ".ps1") is replaced by ".log", so a cut can never leave a runnable extension. The stem
/// takes what room is left.
fn cut_name(name: &str) -> String {
    if units(name) <= MAX_NAME && name.len() <= MAX_BYTES {
        return name.to_string();
    }
    let ext = name.rfind('.').map(|at| &name[at..]).filter(|e| e.eq_ignore_ascii_case(".log"));
    let (stem, ext) = match ext {
        Some(e) => (&name[..name.len() - e.len()], e),
        None => (name, ".log"),
    };
    let mut kept = String::new();
    for c in stem.chars() {
        if units(&kept) + c.len_utf16() + ext.len() > MAX_NAME || kept.len() + c.len_utf8() + ext.len() > MAX_BYTES {
            break;
        }
        kept.push(c);
    }
    let kept = kept.trim_end_matches(['.', ' ']);
    format!("{}{ext}", if kept.is_empty() { "session" } else { kept })
}

/// `PSA:160-166`: the folder (empty is the home folder, a leading "~" is the home folder)
/// joined with the safe file name. The caller runs the network filter (`is_network_log_path`) on
/// the RESULT, which `auto_log_path` does.
pub fn join_log_path(folder: &str, formatted_name: &str, home: &Path) -> PathBuf {
    join_in_folder(folder, &log_file_name(formatted_name), home)
}

/// The same folder rules for an archive: the safe file name keeps its own ".itermarchive"
/// (13q final fix r2: it never gets ".log").
pub fn join_archive_path(folder: &str, formatted_name: &str, home: &Path) -> PathBuf {
    join_in_folder(folder, &safe_file_name(formatted_name), home)
}

fn join_in_folder(folder: &str, file_name: &str, home: &Path) -> PathBuf {
    // Not trimmed: the folder is joined as it is, so the one network filter on the result sees the
    // path the join made (a leading space must not hide `\\host` from it, 13q fix round 1).
    let dir = if folder.is_empty() || folder == "~" {
        home.to_path_buf()
    } else if let Some(rest) = folder.strip_prefix("~/").or_else(|| folder.strip_prefix("~\\")) {
        home.join(rest.trim_start_matches(['/', '\\']))
    } else {
        PathBuf::from(folder)
    };
    dir.join(file_name)
}

// ---------------------------------------------------------------- cooked text

/// The SGR state a run of text was printed with. `None` colors are the defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attr {
    pub fg: Option<Color>,
    pub bg: Option<Color>,
    pub bold: bool,
    pub faint: bool,
    pub italic: bool,
    /// 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed.
    pub underline: u8,
    pub strike: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cooked {
    Text(String, Attr),
    Newline,
}

/// Printable text and line feeds out of the program's output, with the colors and styles it
/// was printed in. Every other control and sequence is dropped.
pub struct Cooker {
    parser: Parser,
    state: CookState,
}

#[derive(Default)]
struct CookState {
    attr: Attr,
    run: String,
    out: Vec<Cooked>,
}

impl Cooker {
    pub fn new() -> Cooker {
        Cooker { parser: Parser::new(), state: CookState::default() }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Cooked> {
        self.parser.advance(&mut self.state, bytes);
        self.state.flush();
        std::mem::take(&mut self.state.out)
    }
}

impl Default for Cooker {
    fn default() -> Cooker {
        Cooker::new()
    }
}

impl CookState {
    fn flush(&mut self) {
        if !self.run.is_empty() {
            self.out.push(Cooked::Text(std::mem::take(&mut self.run), self.attr));
        }
    }

    fn sgr(&mut self, params: &Params) {
        let list: Vec<&[u16]> = params.iter().collect();
        let mut at = self.attr;
        if list.is_empty() {
            at = Attr::default();
        }
        let mut i = 0;
        while i < list.len() {
            let p = list[i];
            i += 1;
            match p {
                [0] => at = Attr::default(),
                [1] => at.bold = true,
                [2] => at.faint = true,
                [3] => at.italic = true,
                [4] => at.underline = 1,
                [4, sub, ..] => at.underline = match sub {
                    0 => 0,
                    2 => 2,
                    3 => 3,
                    4 => 4,
                    5 => 5,
                    _ => 1,
                },
                [9] => at.strike = true,
                [21] => at.underline = 2,
                [22] => {
                    at.bold = false;
                    at.faint = false;
                }
                [23] => at.italic = false,
                [24] => at.underline = 0,
                [29] => at.strike = false,
                [n @ 30..=37] => at.fg = Some(Color::Named(ansi_name(*n as usize - 30))),
                [39] => at.fg = None,
                [n @ 40..=47] => at.bg = Some(Color::Named(ansi_name(*n as usize - 40))),
                [49] => at.bg = None,
                [n @ 90..=97] => at.fg = Some(Color::Named(ansi_name(*n as usize - 90 + 8))),
                [n @ 100..=107] => at.bg = Some(Color::Named(ansi_name(*n as usize - 100 + 8))),
                [38] | [48] => {
                    // The semicolon form: the kind and its numbers are the next parameters.
                    let rest: Vec<u16> = list[i..].iter().map(|s| s[0]).collect();
                    let (color, used) = extended(&rest, false);
                    i += used;
                    if let Some(c) = color {
                        if p[0] == 38 {
                            at.fg = Some(c);
                        } else {
                            at.bg = Some(c);
                        }
                    }
                }
                [38, rest @ ..] | [48, rest @ ..] => {
                    if let (Some(c), _) = extended(rest, true) {
                        if p[0] == 38 {
                            at.fg = Some(c);
                        } else {
                            at.bg = Some(c);
                        }
                    }
                }
                _ => {}
            }
        }
        if at != self.attr {
            self.flush();
            self.attr = at;
        }
    }
}

fn ansi_name(i: usize) -> NamedColor {
    const NAMES: [NamedColor; 16] = [
        NamedColor::Black,
        NamedColor::Red,
        NamedColor::Green,
        NamedColor::Yellow,
        NamedColor::Blue,
        NamedColor::Magenta,
        NamedColor::Cyan,
        NamedColor::White,
        NamedColor::BrightBlack,
        NamedColor::BrightRed,
        NamedColor::BrightGreen,
        NamedColor::BrightYellow,
        NamedColor::BrightBlue,
        NamedColor::BrightMagenta,
        NamedColor::BrightCyan,
        NamedColor::BrightWhite,
    ];
    NAMES[i.min(15)]
}

/// The numbers after 38 or 48: `5;n` or `2;r;g;b` in the semicolon form, `5:n` or
/// `2:[colorspace:]r:g:b` in the colon form. Returns the color and how many parameters the
/// semicolon form consumed.
fn extended(rest: &[u16], colon: bool) -> (Option<Color>, usize) {
    let byte = |v: u16| u8::try_from(v).ok();
    let rgb = |r: u16, g: u16, b: u16| match (byte(r), byte(g), byte(b)) {
        (Some(r), Some(g), Some(b)) => Some(Color::Spec(Rgb { r, g, b })),
        _ => None,
    };
    match rest {
        [5, n, ..] => (byte(*n).map(Color::Indexed), 2),
        [2, _, r, g, b, ..] if colon => (rgb(*r, *g, *b), 5),
        [2, r, g, b, ..] => (rgb(*r, *g, *b), 4),
        _ => (None, rest.len()),
    }
}

impl Perform for CookState {
    fn print(&mut self, c: char) {
        self.run.push(c);
    }

    fn execute(&mut self, byte: u8) {
        // A tab is never logged: iTerm2's `appendTabAtCursor` moves the cursor and never calls
        // `logCooked:` (`MS:2795-2860`), so no control but the line feed reaches a cooked log.
        if byte == 0x0a {
            self.flush();
            self.out.push(Cooked::Newline);
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if action == 'm' && intermediates.is_empty() && !ignore {
            self.sgr(params);
        }
    }
}

// ---------------------------------------------------------------- timestamps

/// A TR35 subset (`yyyy yy MM M dd d HH H hh h mm m ss s SSS a`, quoted text, `''`); every
/// other character, and a letter run of an unsupported length, is kept as written.
pub fn format_date(pattern: &str, p: &Parts, millis: u16) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        out.push('\'');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if !c.is_ascii_alphabetic() {
            out.push(c);
            i += 1;
            continue;
        }
        let mut n = 1;
        while chars.get(i + n) == Some(&c) {
            n += 1;
        }
        let hour12 = if p.hour.is_multiple_of(12) { 12 } else { p.hour % 12 };
        let piece = match (c, n) {
            ('y', 4) => Some(format!("{:04}", p.year)),
            ('y', 2) => Some(format!("{:02}", p.year % 100)),
            ('M', 2) => Some(format!("{:02}", p.month)),
            ('M', 1) => Some(p.month.to_string()),
            ('d', 2) => Some(format!("{:02}", p.day)),
            ('d', 1) => Some(p.day.to_string()),
            ('H', 2) => Some(format!("{:02}", p.hour)),
            ('H', 1) => Some(p.hour.to_string()),
            ('h', 2) => Some(format!("{hour12:02}")),
            ('h', 1) => Some(hour12.to_string()),
            ('m', 2) => Some(format!("{:02}", p.minute)),
            ('m', 1) => Some(p.minute.to_string()),
            ('s', 2) => Some(format!("{:02}", p.second)),
            ('s', 1) => Some(p.second.to_string()),
            ('S', 3) => Some(format!("{:03}", millis.min(999))),
            ('a', 1) => Some(if p.hour >= 12 { "PM" } else { "AM" }.to_string()),
            _ => None,
        };
        match piece {
            Some(s) => out.push_str(&s),
            None => out.extend(std::iter::repeat_n(c, n)),
        }
        i += n;
    }
    out
}

/// `PS:23840-23860`: "[" the date "] ", with the no-break and narrow spaces newer systems
/// put in a time made plain, so the log is plain ASCII spacing.
pub fn plain_timestamp(pattern: &str, p: &Parts, millis: u16) -> String {
    let text = format!("[{}] ", format_date(pattern, p, millis));
    text.chars().map(|c| if !c.is_ascii() && c.is_whitespace() { ' ' } else { c }).collect()
}

// ---------------------------------------------------------------- html

pub const HTML_NEWLINE: &str = "<br/>\n";
pub const HTML_TITLE_PATTERN: &str = "yyyy-MM-dd hh.mm.ss.SSS";

/// `HE:181-198`: "#RRGGBBAA", uppercase.
pub fn html_color(c: Rgb, alpha: f32) -> String {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02X}{:02X}{:02X}{a:02X}", c.r, c.g, c.b)
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// `HE:61-110`: a span with the title and the style, then `b i u strike`, the text escaped
/// (a Decision: iTerm2 writes it raw, which lets program output inject markup).
pub fn html_run(text: &str, attr: &Attr, palette: &Palette, title: &str) -> String {
    let mut css: Vec<String> = Vec::new();
    if let Some(fg) = attr.fg {
        css.push(format!("color:{}", html_color(palette.color(fg), if attr.faint { 0.5 } else { 1.0 })));
    }
    if let Some(bg) = attr.bg {
        css.push(format!("background-color:{}", html_color(palette.color(bg), 1.0)));
    }
    let style = match attr.underline {
        3 => Some("wavy"),
        2 => Some("double"),
        4 => Some("dotted"),
        5 => Some("dashed"),
        _ => None,
    };
    if let Some(s) = style {
        css.push(format!("text-decoration-style:{s}"));
    }
    let mut out = format!("<span title='{}'", escape(title));
    if !css.is_empty() {
        out.push_str(&format!(" style='{}'", css.join(";")));
    }
    out.push('>');
    let tags: Vec<&str> = [(attr.bold, "b"), (attr.italic, "i"), (attr.underline != 0, "u"), (attr.strike, "strike")]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, t)| t)
        .collect();
    for t in &tags {
        out.push_str(&format!("<{t}>"));
    }
    out.push_str(&escape(text));
    for t in tags.iter().rev() {
        out.push_str(&format!("</{t}>"));
    }
    out.push_str("</span>");
    out
}

/// `HE:26-40`, the properties in a fixed order. A font name cannot close the element: the
/// characters that would are dropped.
pub fn html_stylesheet(family: &str, points: f32, bg: Rgb, fg: Rgb) -> String {
    let family: String = family.chars().filter(|c| !matches!(c, '<' | '>' | ';' | '{' | '}' | '\n' | '\r')).collect();
    format!(
        "<style>body {{ font-family:{family};font-size:{points:.1}pt;background-color:{};color:{}}}</style>",
        html_color(bg, 1.0),
        html_color(fg, 1.0)
    )
}

// ---------------------------------------------------------------- asciicast

pub struct AsciicastHeader {
    pub width: u16,
    pub height: u16,
    pub timestamp: u64,
    pub command: String,
    pub title: String,
    pub term: String,
    pub shell: String,
    pub fg: Rgb,
    pub bg: Rgb,
    pub ansi: [Rgb; 16],
}

fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
}

impl AsciicastHeader {
    /// `LH:161-185`: asciicast v2's header on one line.
    pub fn json_line(&self) -> String {
        let palette: Vec<String> = self.ansi.iter().map(|c| hex(*c)).collect();
        let v = serde_json::json!({
            "version": 2,
            "width": self.width,
            "height": self.height,
            "timestamp": self.timestamp,
            "idle_time_limit": 1,
            "command": self.command,
            "title": self.title,
            "env": { "SHELL": self.shell, "TERM": self.term },
            "theme": { "fg": hex(self.fg), "bg": hex(self.bg), "palette": palette.join(":") },
        });
        format!("{v}\n")
    }
}

/// `LH:318-340`: `[elapsed, "o", text]`; invalid UTF-8 is U+FFFD.
pub fn asciicast_output(elapsed: f64, bytes: &[u8]) -> String {
    format!("{}\n", serde_json::json!([elapsed, "o", String::from_utf8_lossy(bytes)]))
}

pub fn asciicast_resize(elapsed: f64, cols: u16, rows: u16) -> String {
    format!("{}\n", serde_json::json!([elapsed, "r", format!("{cols}x{rows}")]))
}

// ---------------------------------------------------------------- sinks

pub trait Sink: Send {
    fn write(&mut self, bytes: &[u8]) -> Result<(), String>;

    /// The file this sink writes, when it is one.
    fn path(&self) -> Option<&Path> {
        None
    }

    /// The first error the sink met, when it learns of one after a write returned.
    fn failed(&self) -> Option<String> {
        None
    }

    /// Ends the sink at quit: what is queued is written, waiting at most `wait` for it.
    fn close(self: Box<Self>, _wait: Duration) {}
}

/// The bytes waiting for the writer thread, bounded. An oversized chunk is taken when the
/// queue is empty so one big write cannot jam a log for good.
pub struct Budget {
    cap: usize,
    used: AtomicUsize,
}

impl Budget {
    pub fn new(cap: usize) -> Budget {
        Budget { cap, used: AtomicUsize::new(0) }
    }

    pub fn try_add(&self, n: usize) -> bool {
        self.used.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |u| if u == 0 || u + n <= self.cap { Some(u + n) } else { None }).is_ok()
    }

    pub fn sub(&self, n: usize) {
        let _ = self.used.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |u| Some(u.saturating_sub(n)));
    }

    pub fn queued(&self) -> usize {
        self.used.load(Ordering::SeqCst)
    }
}

/// The most the queue holds: 8 MiB or 1024 chunks, whichever is first.
const QUEUE_BYTES: usize = 8 * 1024 * 1024;
const QUEUE_CHUNKS: usize = 1024;
/// The writer flushes its buffer when it has been idle this long.
const FLUSH_IDLE: Duration = Duration::from_millis(250);

enum Msg {
    Data(Vec<u8>),
    #[cfg(test)]
    Sync(mpsc::Sender<()>),
}

type Failure = Arc<Mutex<Option<String>>>;

/// What a writer thread calls after it records a failure.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

fn fail(slot: &Failure, error: String) {
    if let Ok(mut s) = slot.lock() {
        s.get_or_insert(error);
    }
}

/// A log file written on its own thread. `open` returns at once; the thread opens or
/// creates the file, seeks to the end or truncates, and writes what it is sent.
/// Nothing touches the file system on the calling thread, so a network folder that hangs
/// stalls only the writer. Dropping the sink lets the thread drain its queue, flush and
/// end.
pub struct FileSink {
    path: PathBuf,
    tx: SyncSender<Msg>,
    budget: Arc<Budget>,
    failure: Failure,
    #[cfg(test)]
    ready: Mutex<mpsc::Receiver<Result<(), String>>>,
    #[cfg(test)]
    ready_result: Mutex<Option<Result<(), String>>>,
    /// Answers when the writer thread has ended (it drops its end of this).
    done: Option<mpsc::Receiver<()>>,
}

impl FileSink {
    pub fn open(path: &Path, append: bool) -> FileSink {
        FileSink::open_with_wake(path, append, None)
    }

    /// `open`, and `wake` runs on the writer thread when it records a failure (the open or a
    /// write), so the app looks at the log then and not on a timer.
    pub fn open_with_wake(path: &Path, append: bool, wake: Option<Wake>) -> FileSink {
        let (tx, rx) = mpsc::sync_channel::<Msg>(QUEUE_CHUNKS);
        #[cfg(test)]
        let (ready_tx, ready_rx) = mpsc::channel();
        let budget = Arc::new(Budget::new(QUEUE_BYTES));
        let failure: Failure = Arc::new(Mutex::new(None));
        let (thread_path, thread_budget, thread_failure) = (path.to_path_buf(), budget.clone(), failure.clone());
        let (done_tx, done) = mpsc::channel::<()>();
        let spawned = std::thread::Builder::new().name("session-log".into()).spawn(move || {
            // Dropped when the thread ends, by any return.
            let _done = done_tx;
            // A failure is recorded, then the app is woken to see it.
            let report = |text: String| {
                fail(&thread_failure, text);
                if let Some(w) = &wake {
                    w();
                }
            };
            // Appending opens in append mode: every write goes to the end, whoever else writes the
            // file (a restart's new log while the old writer drains); replacing truncates once.
            // The log folder is a profile setting: the file is judged before it is opened.
            let opened = crate::localfs::judge_io(&thread_path).and_then(|p| {
                crate::localfs::open_custom(&p, |o| {
                    if append {
                        o.create(true).append(true);
                    } else {
                        o.create(true).write(true).truncate(true);
                    }
                })
            });
            let file = match opened {
                Ok(f) => {
                    #[cfg(test)]
                    let _ = ready_tx.send(Ok(()));
                    f
                }
                Err(e) => {
                    let text = e.to_string();
                    #[cfg(test)]
                    let _ = ready_tx.send(Err(text.clone()));
                    report(text);
                    return;
                }
            };
            let mut out = std::io::BufWriter::with_capacity(64 * 1024, file);
            loop {
                match rx.recv_timeout(FLUSH_IDLE) {
                    Ok(Msg::Data(bytes)) => {
                        thread_budget.sub(bytes.len());
                        if let Err(e) = out.write_all(&bytes) {
                            report(e.to_string());
                            return;
                        }
                    }
                    #[cfg(test)]
                    Ok(Msg::Sync(done)) => {
                        if let Err(e) = out.flush() {
                            report(e.to_string());
                            return;
                        }
                        let _ = done.send(());
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if let Err(e) = out.flush() {
                            report(e.to_string());
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        if let Err(e) = out.flush() {
                            report(e.to_string());
                        }
                        return;
                    }
                }
            }
        });
        if let Err(e) = spawned {
            fail(&failure, e.to_string());
        }
        FileSink { path: path.to_path_buf(), tx, budget, failure, #[cfg(test)] ready: Mutex::new(ready_rx), #[cfg(test)] ready_result: Mutex::new(None), done: Some(done) }
    }

    /// The first error the open or a write met. Never blocks.
    pub fn failed(&self) -> Option<String> {
        self.failure.lock().ok().and_then(|s| s.clone())
    }

    /// Waits for the open's answer. Tests only: no caller may block on the open (a hung share).
    #[cfg(test)]
    pub fn wait_ready(&self, timeout: Duration) -> Result<(), String> {
        let mut cached = self.ready_result.lock().unwrap();
        if cached.is_none() {
            *cached = Some(match self.ready.lock().unwrap().recv_timeout(timeout) {
                Ok(answer) => answer,
                Err(_) => return Err("the writer did not answer".into()),
            });
        }
        cached.clone().unwrap()
    }

    /// Waits until everything sent so far is on disk.
    #[cfg(test)]
    pub fn finish_for_test(&mut self) {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(Msg::Sync(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }
}

/// Writers whose sink was dropped: they still drain their queue. `wait_for_writers` waits for them
/// (quit, the last window's close, a restart), so nothing queued is lost when the process ends.
static DRAINING: Mutex<Vec<mpsc::Receiver<()>>> = Mutex::new(Vec::new());

impl Drop for FileSink {
    /// A dropped sink's writer drains on its own thread; it is remembered (those that ended are
    /// forgotten) so `wait_for_writers` can wait for it.
    fn drop(&mut self) {
        let Some(done) = self.done.take() else { return };
        if let Ok(mut list) = DRAINING.lock() {
            list.retain(|d| !matches!(d.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
            list.push(done);
        }
    }
}

/// Waits until every dropped sink's writer has ended, at most `wait` in all (one deadline for
/// every log, not one per log).
pub fn wait_for_writers(wait: Duration) {
    let deadline = Instant::now() + wait;
    let list = DRAINING.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default();
    for done in list {
        let left = deadline.saturating_duration_since(Instant::now());
        let _ = done.recv_timeout(left);
    }
}

/// How many dropped writers are still registered. Tests only.
#[cfg(test)]
pub fn writers_draining() -> usize {
    DRAINING.lock().map_or(0, |l| l.len())
}

impl Sink for FileSink {
    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        if let Some(e) = self.failed() {
            return Err(e);
        }
        if bytes.is_empty() {
            return Ok(());
        }
        if !self.budget.try_add(bytes.len()) {
            let e = "the log writer cannot keep up".to_string();
            fail(&self.failure, e.clone());
            return Err(e);
        }
        match self.tx.try_send(Msg::Data(bytes.to_vec())) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.budget.sub(bytes.len());
                let e = match error {
                    TrySendError::Full(_) => "the log writer cannot keep up".to_string(),
                    TrySendError::Disconnected(_) => self.failed().unwrap_or_else(|| "the log writer stopped".into()),
                };
                fail(&self.failure, e.clone());
                Err(self.failed().unwrap_or(e))
            }
        }
    }

    fn path(&self) -> Option<&Path> {
        Some(&self.path)
    }

    fn failed(&self) -> Option<String> {
        FileSink::failed(self)
    }

    fn close(self: Box<Self>, wait: Duration) {
        let mut sink = *self;
        let done = sink.done.take();
        // Dropping the sender (with the sink) lets the writer end once it has written what was queued.
        drop(sink);
        // A hung share only costs `wait`.
        if let Some(done) = done {
            let _ = done.recv_timeout(wait);
        }
    }
}

// ---------------------------------------------------------------- Clone Session reports

/// A shell's report for Clone Session holds its token, its key and its environment, so raw and
/// asciicast logs drop the whole string (iTerm2 c5d721e8e). The key as the OSC scanner reads it.
const REPORT: &[u8] = b"1337;CloneState";

/// What starts the SSH framer's OSC strings (`conductor_parser`).
const FRAMER: &[u8] = b"\x1b]134;:";

/// What a conductor's start and end look like in the output (`ssh_hook`, `conductor_parser`).
const CONDUCTOR_START: &[u8] = crate::ssh_hook::START;
const CONDUCTOR_END: &[u8] = b"\x1b]1337;EndSSH=";

/// The longest framer header, end mark or conductor line looked at.
const MAX_FRAMER_LINE: usize = 256;

/// The hook's own limits: how deep conductors nest, and how many processes are followed (here in
/// the whole tree). Past either, one shared stream keeps a cut report going.
const MAX_FRAMER_DEPTH: usize = crate::ssh_hook::MAX_DEPTH as usize;
const MAX_FRAMED_STREAMS: usize = crate::ssh_hook::MAX_CHILDREN;

/// The most blocks that shared stream follows inside one another, and the most places whose
/// open strings it keeps.
const MAX_DEEPER_BLOCKS: usize = 64;
const MAX_PLACES: usize = 64;

/// The most bytes of a possible report held back before they are written after all.
const MAX_HELD_PREFIX: usize = 64;

/// Where one stream of output is, as to a report. The states follow the vte parser's.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Seen {
    #[default]
    Text,
    /// After an ESC.
    Esc,
    /// After `ESC ]`, with this much of `REPORT`.
    Osc(usize),
    /// Inside a report: nothing is written.
    Report,
    /// After an ESC that ended a report.
    ReportEsc,
}

#[derive(Default)]
struct Matcher {
    seen: Seen,
    /// What may begin a report, until it shows what it is.
    held: Vec<u8>,
    /// The string is UTF-16, so a NUL follows its terminator.
    wide: bool,
    drop_nul: bool,
}

impl Matcher {
    fn idle(&self) -> bool {
        self.seen == Seen::Text && !self.drop_nul
    }

    fn hold(&mut self, b: u8, out: &mut Vec<u8>) {
        self.held.push(b);
        // Writing them early costs nothing secret: the match goes on.
        if self.held.len() >= MAX_HELD_PREFIX {
            out.append(&mut self.held);
        }
    }

    /// The held bytes were no report.
    fn text(&mut self, b: u8, out: &mut Vec<u8>) {
        out.append(&mut self.held);
        out.push(b);
        self.seen = Seen::Text;
    }

    fn in_report(&self) -> bool {
        matches!(self.seen, Seen::Report | Seen::ReportEsc)
    }

    /// The parser ended whatever string was open.
    fn end_string(&mut self) {
        self.seen = Seen::Text;
        self.drop_nul = false;
    }

    fn end_report(&mut self) {
        self.held.clear();
        self.seen = Seen::Text;
        self.drop_nul = self.wide;
    }

    fn feed(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if std::mem::take(&mut self.drop_nul) && b == 0 {
                i += 1;
                continue;
            }
            // The C0 controls vte acts on or ignores without leaving an escape or a string. They are
            // ignored anywhere in the prefix, more than the OSC scanner does (it keeps most of them,
            // so `Clo\nneState` is no report to it): a UTF-16 log has a NUL after every character,
            // and dropping too much is the safe side.
            let ignored = matches!(b, 0x00..=0x17 | 0x19 | 0x1c..=0x1f);
            match self.seen {
                Seen::Text => {
                    // An ESC that can't lead to `]` or another ESC goes on with the text.
                    let run = plain_run(&bytes[i..], |c| (0x20..0x7f).contains(&c) && c != b']');
                    if run > 0 {
                        out.extend_from_slice(&bytes[i..i + run]);
                        i += run;
                        continue;
                    }
                    self.wide = false;
                    self.hold(b, out);
                    self.seen = Seen::Esc;
                }
                Seen::Esc => match b {
                    b']' => {
                        self.hold(b, out);
                        self.seen = Seen::Osc(0);
                    }
                    // A second ESC starts over: the first goes with whatever follows.
                    _ if ignored || b == 0x1b || b >= 0x7f => {
                        self.wide |= b == 0;
                        self.hold(b, out);
                    }
                    _ => self.text(b, out),
                },
                // The scanner splits the key at `=`; a string that ends here is the key alone.
                Seen::Osc(n) if n == REPORT.len() && matches!(b, b'=' | 0x07 | 0x18 | 0x1a | 0x1b) => {
                    self.held.clear();
                    self.seen = Seen::Report;
                    continue;
                }
                Seen::Osc(n) => match b {
                    0x07 | 0x18 | 0x1a => self.text(b, out),
                    0x1b => {
                        out.append(&mut self.held);
                        self.seen = Seen::Text;
                        continue;
                    }
                    _ if ignored => self.hold(b, out),
                    _ if REPORT.get(n) == Some(&b) => {
                        self.hold(b, out);
                        self.seen = Seen::Osc(n + 1);
                    }
                    _ => self.text(b, out),
                },
                Seen::Report => match b {
                    0x07 | 0x18 | 0x1a => self.end_report(),
                    0x1b => {
                        self.held.push(b);
                        self.seen = Seen::ReportEsc;
                    }
                    _ => {}
                },
                Seen::ReportEsc => match b {
                    b'\\' => self.end_report(),
                    _ if ignored => self.hold(b, out),
                    // The ESC began something else.
                    _ => {
                        self.seen = Seen::Esc;
                        continue;
                    }
                },
            }
            i += 1;
        }
    }
}

/// How many bytes at the front of `bytes` are text: everything up to the first ESC that is last,
/// or whose next byte is not `boring`.
fn plain_run(bytes: &[u8], boring: impl Fn(u8) -> bool) -> usize {
    let mut at = 0;
    while let Some(k) = memchr::memchr(0x1b, &bytes[at..]) {
        at += k;
        match bytes.get(at + 1) {
            Some(&c) if boring(c) => at += 2,
            _ => return at,
        }
    }
    bytes.len()
}

/// An open `%output` block: its id, and whose output it is (pid and channel).
struct Block {
    id: Vec<u8>,
    of: Vec<u8>,
}

/// A stream of output that may hold SSH framer blocks. A shell's report is cut across the
/// blocks of its own process, so each process has its own `Stream`.
#[derive(Default)]
struct Stream {
    matcher: Matcher,
    /// What may be a framer string, or a conductor's start or end.
    line: Vec<u8>,
    /// How much of `line` is already written (`release`).
    written: usize,
    block: Option<Block>,
    /// The processes a report or a string is still open in.
    inner: Vec<(Vec<u8>, Stream)>,
    /// The id of the conductor that started here, and whether one is known to run here (its
    /// hook line was read, or the log began under it). Elsewhere nothing unwraps a `%output`.
    conductor: Vec<u8>,
    real: bool,
    /// Past a cap this one stream takes all there is: it follows the blocks it is in (`path`)
    /// and matches each set of them on its own (`places`), so nothing is written unmatched.
    flat: bool,
    path: Vec<Block>,
    from: Vec<u8>,
    /// The places with a string still open, the latest used last.
    places: Vec<(Vec<u8>, Matcher)>,
    /// Past a cap, framer strings that outer ones cut in two, by place, until they go on.
    cut: Vec<(Vec<u8>, Vec<u8>)>,
    /// Takes the processes there is no room to follow.
    spill: Option<Box<Stream>>,
}

impl Stream {
    fn idle(&self) -> bool {
        self.matcher.idle() && self.places.is_empty() && self.line.is_empty() && self.block.is_none() && self.inner.is_empty() && self.path.is_empty() && self.spill.as_ref().is_none_or(|s| s.idle())
    }

    /// Nothing to remember: no open string, and no conductor that a nested one's hook line
    /// would otherwise seem to replace.
    fn forgettable(&self) -> bool {
        self.idle() && !self.real
    }

    /// `live` counts the streams in the whole tree.
    fn feed(&mut self, mut bytes: &[u8], depth: usize, live: &mut usize, out: &mut Vec<u8>) {
        while let Some(&b) = bytes.first() {
            let n = self.line.len();
            if n == 0 {
                // Only `ESC ]` and `ESC P` begin what is looked for.
                let run = plain_run(bytes, |c| !matches!(c, b']' | b'P' | 0x1b));
                if run > 0 {
                    self.data(&bytes[..run], depth, live, out);
                } else {
                    self.line.push(b);
                }
                bytes = &bytes[run.max(1)..];
                continue;
            }
            if self.line.starts_with(CONDUCTOR_START) {
                // The init line: a token, the conductor's id, and more.
                if n < MAX_FRAMER_LINE && (0x20..0x7f).contains(&b) && self.line.iter().filter(|c| **c == b' ').count() < 2 {
                    self.line.push(b);
                    bytes = &bytes[1..];
                } else {
                    self.conductor_starts(live, out);
                    self.not_framer(depth, live, out);
                }
                continue;
            }
            if !self.line.starts_with(FRAMER) && !self.line.starts_with(CONDUCTOR_END) {
                if [FRAMER, CONDUCTOR_END, CONDUCTOR_START].iter().any(|t| t.get(..n) == Some(&self.line[..]) && t.get(n) == Some(&b)) {
                    self.line.push(b);
                    bytes = &bytes[1..];
                } else if !(b == 0x1b && self.set_aside(out)) {
                    self.not_framer(depth, live, out);
                }
                continue;
            }
            let after_esc = self.line[n - 1] == 0x1b;
            if b == 0x07 && !after_esc || b == b'\\' && after_esc {
                self.line.push(b);
                bytes = &bytes[1..];
                if self.line.starts_with(FRAMER) {
                    self.framer_line(depth, live, out);
                } else {
                    self.conductor_ends(live, out);
                    self.not_framer(depth, live, out);
                }
            } else if after_esc && b == 0x1b && self.set_aside(out) {
                // Cut after its own ESC, which stays with it.
            } else if after_esc {
                // That ESC began something else, perhaps another framer string.
                let written = self.written == n;
                self.line.pop();
                self.written = self.written.min(n - 1);
                if !self.set_aside(out) {
                    self.not_framer(depth, live, out);
                }
                self.line.push(0x1b);
                self.written = usize::from(written);
            } else if n < MAX_FRAMER_LINE && (b == 0x1b || (0x20..0x7f).contains(&b)) {
                self.line.push(b);
                bytes = &bytes[1..];
            } else {
                self.not_framer(depth, live, out);
            }
        }
    }

    /// A conductor starts here, so what the last one left open is over. Inside the block of a
    /// running conductor it is a nested one's, which that block's stream sees for itself.
    fn conductor_starts(&mut self, live: &mut usize, out: &mut Vec<u8>) {
        // Blocks open only where a conductor runs.
        if self.block.is_some() || !self.path.is_empty() {
            return;
        }
        let id = self.line[CONDUCTOR_START.len()..].split(|c| *c == b' ').nth(1).unwrap_or_default().to_vec();
        self.drop_blocks(live, out);
        self.conductor = id;
        self.real = true;
    }

    /// `EndSSH` with this level's own id, as the conductor parser reads it.
    fn conductor_ends(&mut self, live: &mut usize, out: &mut Vec<u8>) {
        let end = if self.line.ends_with(b"\x07") { 1 } else { 2 };
        if !self.conductor.is_empty() && self.line[CONDUCTOR_END.len()..self.line.len() - end] == self.conductor[..] {
            self.drop_blocks(live, out);
            self.conductor.clear();
            self.real = false;
        }
    }

    fn drop_blocks(&mut self, live: &mut usize, out: &mut Vec<u8>) {
        self.release_inner(out);
        *live -= self.streams();
        self.inner.clear();
        self.spill = None;
        self.block = None;
        self.path.clear();
    }

    /// The streams under this one.
    fn streams(&self) -> usize {
        self.inner.iter().map(|(_, s)| 1 + s.streams()).sum()
    }

    /// Where the shared stream's bytes come from now: the processes whose blocks are open. They
    /// open and close level by level, so their order says nothing.
    fn at(&self) -> Vec<u8> {
        let mut open: Vec<&[u8]> = self.path.iter().map(|b| &b.of[..]).collect();
        open.sort_unstable();
        let mut at = self.from.clone();
        for of in open {
            at.push(b';');
            at.extend_from_slice(of);
        }
        at
    }

    /// Past a cap, what may be a framer string meets an ESC: an outer string may have cut it,
    /// so it waits here to go on after that one. False below the caps.
    fn set_aside(&mut self, out: &mut Vec<u8>) -> bool {
        let n = self.line.len().min(FRAMER.len());
        if !(self.flat && self.real && self.line[..n] == FRAMER[..n] && self.cut.len() < MAX_DEEPER_BLOCKS) {
            return false;
        }
        self.flush_held(out);
        out.extend_from_slice(&self.line[std::mem::take(&mut self.written)..]);
        self.cut.push((self.at(), std::mem::take(&mut self.line)));
        true
    }

    fn not_framer(&mut self, depth: usize, live: &mut usize, out: &mut Vec<u8>) {
        // No outer string followed what was set aside here, so it was output after all.
        if !self.cut.is_empty() && !self.line.starts_with(FRAMER) {
            let at = self.at();
            while let Some(i) = self.cut.iter().position(|(a, _)| *a == at) {
                let (_, earlier) = self.cut.remove(i);
                let mut again = Vec::new();
                self.data(&earlier, depth, live, &mut again);
                self.release(&mut again);
            }
        }
        let mut line = std::mem::take(&mut self.line);
        let written = std::mem::take(&mut self.written);
        if self.flat && self.real && line.starts_with(FRAMER) {
            // Past a cap, not even a cut framer string ends a report. Only framer strings are
            // written past a matcher: they hold no ESC, so none can begin a report.
            self.flush_held(out);
            out.extend_from_slice(&line[written..]);
        } else {
            if written > 0 {
                // Matched like the rest, but not written twice.
                let mut again = Vec::new();
                self.data(&line[..written], depth, live, &mut again);
                self.release(&mut again);
            }
            self.data(&line[written..], depth, live, out);
        }
        line.clear();
        self.line = line;
    }

    /// The shared stream's bytes, through the matcher of the place they come from.
    fn match_at_place(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        let at = self.at();
        let (at, mut matcher) = match self.places.iter().position(|(a, _)| *a == at) {
            Some(i) => self.places.remove(i),
            None => (at, Matcher::default()),
        };
        matcher.feed(bytes, out);
        if matcher.idle() {
            return;
        }
        // Full: a string that is only a beginning goes before a report does.
        if self.places.len() >= MAX_PLACES {
            let i = self.places.iter().position(|(_, m)| !m.in_report()).unwrap_or(0);
            out.append(&mut self.places.remove(i).1.held);
        }
        self.places.push((at, matcher));
    }

    fn flush_held(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.matcher.held);
        for (_, m) in &mut self.places {
            out.append(&mut m.held);
        }
    }

    /// Output that is not a framer string of this level.
    fn data(&mut self, bytes: &[u8], depth: usize, live: &mut usize, out: &mut Vec<u8>) {
        if self.flat {
            return self.match_at_place(bytes, out);
        }
        let Some(block) = &self.block else { return self.matcher.feed(bytes, out) };
        let of = &block.of;
        // A report that went to the shared stream stays there.
        let spilled = self.spill.as_ref().is_some_and(|s| s.places.iter().any(|(at, _)| at == of));
        let mut at = self.inner.iter().position(|(o, _)| o == of);
        if at.is_none() && !spilled && *live < MAX_FRAMED_STREAMS {
            *live += 1;
            at = Some(self.inner.len());
            self.inner.push((of.clone(), Stream { flat: depth >= MAX_FRAMER_DEPTH, from: of.clone(), ..Default::default() }));
        }
        match at {
            Some(at) if !spilled => self.inner[at].1.feed(bytes, depth + 1, live, out),
            _ => {
                let spill = self.spill.get_or_insert_with(|| Box::new(Stream { flat: true, ..Default::default() }));
                if spill.from != *of && !spill.line.is_empty() {
                    // The last process's pending bytes are its own (all written at its block end).
                    spill.not_framer(depth + 1, live, out);
                }
                spill.from.clone_from(of);
                spill.feed(bytes, depth + 1, live, out);
            }
        }
    }

    /// A whole framer string: `%output` opens a block and its `%end` closes it. Both are logged.
    fn framer_line(&mut self, depth: usize, live: &mut usize, out: &mut Vec<u8>) {
        let mut line = std::mem::take(&mut self.line);
        let end = if line.ends_with(b"\x07") { 1 } else { 2 };
        let text = &line[FRAMER.len()..line.len() - end];
        let words: Vec<&[u8]> = text.splitn(6, |b| *b == b' ').collect();
        let opens = (self.real && words.len() >= 5 && words[0] == b"%output").then(|| Block { id: words[1].to_vec(), of: [words[2], words[3]].join(&b' ') });
        let closes = |b: &Block| text.strip_prefix(b"%end ") == Some(&b.id[..]);
        if self.flat && self.real {
            // Every framer string goes past the report.
            self.flush_held(out);
            if let Some(b) = opens {
                if self.path.len() >= MAX_DEEPER_BLOCKS {
                    self.path.remove(0);
                }
                self.path.push(b);
            } else if let Some(i) = self.path.iter().rposition(closes) {
                self.path.remove(i);
            }
        } else if self.block.is_none() && opens.is_some() {
            // The header's ESC ended any string left open out here.
            out.append(&mut self.matcher.held);
            self.matcher.end_string();
            self.block = opens;
        } else if self.block.as_ref().is_some_and(closes) {
            self.release_inner(out);
            if let Some(block) = self.block.take() {
                if let Some(at) = self.inner.iter().position(|(o, _)| *o == block.of)
                    && self.inner[at].1.forgettable()
                {
                    self.inner.remove(at);
                    *live -= 1;
                }
                if self.spill.as_ref().is_some_and(|s| s.forgettable()) {
                    self.spill = None;
                }
            }
        } else {
            self.line = line;
            return self.not_framer(depth, live, out);
        }
        out.extend_from_slice(&line[std::mem::take(&mut self.written)..]);
        line.clear();
        self.line = line;
        // That was the string that cut one short; it goes on from here.
        if !self.cut.is_empty() {
            let at = self.at();
            if let Some(i) = self.cut.iter().rposition(|(a, _)| *a == at) {
                self.line = self.cut.remove(i).1;
                self.written = self.line.len();
            }
        }
    }

    fn release_inner(&mut self, out: &mut Vec<u8>) {
        let Some(block) = &self.block else { return };
        if let Some((_, s)) = self.inner.iter_mut().find(|(o, _)| *o == block.of) {
            s.release(out);
        }
        if let Some(s) = &mut self.spill {
            s.release(out);
        }
    }

    /// Writes what is held back, before other bytes are written. Matches go on.
    fn release(&mut self, out: &mut Vec<u8>) {
        self.flush_held(out);
        self.release_inner(out);
        out.extend_from_slice(&self.line[self.written..]);
        self.written = self.line.len();
    }

    /// The log ends: what turned out to be nothing is written.
    fn finish(&mut self, depth: usize, live: &mut usize, out: &mut Vec<u8>) {
        if !self.line.is_empty() {
            self.not_framer(depth, live, out);
        }
        for (_, s) in &mut self.inner {
            s.finish(depth + 1, live, out);
        }
        if let Some(s) = &mut self.spill {
            s.finish(depth + 1, live, out);
        }
        self.flush_held(out);
    }

    /// Where the pane is when a log starts: `report` is what its OSC scanner has of a string that
    /// may be a report, `framing` the conductors that output comes through, outermost first.
    /// Nothing of this is written: it was before the log.
    fn seed(&mut self, report: &[u8], framing: &[crate::conductor_parser::Framing], depth: usize, live: &mut usize) {
        let mut before = Vec::new();
        let Some((level, rest)) = framing.split_first() else {
            self.data(report, depth, live, &mut before);
            self.flush_held(&mut before);
            // A UTF-16 session's NUL after the terminator goes too.
            for m in std::iter::once(&mut self.matcher).chain(self.places.iter_mut().map(|(_, m)| m)) {
                m.wide = !m.idle();
            }
            return;
        };
        self.real = true;
        self.conductor = level.client_id.to_vec();
        match level.main {
            Some(pid) => {
                let of = format!("{pid} -1").into_bytes();
                let mut s = Stream { flat: depth >= MAX_FRAMER_DEPTH, from: of.clone(), ..Default::default() };
                s.seed(report, rest, depth + 1, live);
                *live += 1;
                self.inner.push((of, s));
            }
            None => self.seed(report, &[], depth, live),
        }
        // What the parser has read but not given to the screen: a block's bytes, then the rest.
        if let Some((id, pid, channel, raw)) = level.block {
            self.block = Some(Block { id: id.to_vec(), of: format!("{pid} {channel}").into_bytes() });
            self.data(raw, depth, live, &mut before);
        }
        self.feed(level.held, depth, live, &mut before);
        self.release(&mut before);
    }
}

// ---------------------------------------------------------------- logger

/// One session's log. Writes nothing once its sink failed or it was stopped.
pub struct Logger {
    style: Style,
    sink: Option<Box<dyn Sink>>,
    timestamps: Option<String>,
    cooker: Cooker,
    line_start: bool,
    error: Option<String>,
    /// Takes Clone Session's reports out of raw and asciicast logs.
    filter: Stream,
    /// The streams in the filter's tree.
    streams: usize,
    elapsed: f64,
}

impl Logger {
    /// `timestamps` is the plain-text pattern when `LogTimestampsWithPlainText` is on.
    /// The asciicast header or the HTML stylesheet is written first (`LH:195-219`).
    pub fn new(style: Style, sink: Box<dyn Sink>, timestamps: Option<String>, header: Option<AsciicastHeader>, stylesheet: Option<String>) -> Logger {
        let mut l = Logger { style, sink: Some(sink), timestamps, cooker: Cooker::new(), line_start: true, error: None, filter: Stream::default(), streams: 0, elapsed: 0.0 };
        match style {
            Style::Asciicast => {
                if let Some(h) = header {
                    l.write(h.json_line().as_bytes());
                }
            }
            Style::Html => {
                if let Some(s) = stylesheet {
                    l.write(s.as_bytes());
                }
            }
            _ => {}
        }
        l
    }

    /// A log that starts while a report arrives takes none of the rest of it (`Stream::seed`).
    /// Called before the first `raw`.
    pub fn start_within(&mut self, report: &[u8], framing: &[crate::conductor_parser::Framing]) {
        self.filter.seed(report, framing, 0, &mut self.streams);
    }

    fn write(&mut self, bytes: &[u8]) {
        if self.error.is_some() || bytes.is_empty() {
            return;
        }
        let Some(sink) = self.sink.as_mut() else { return };
        if let Err(e) = sink.write(bytes) {
            self.error = Some(e);
        }
    }

    /// The bytes the program wrote: Raw logs them, asciicast records them at `elapsed`.
    pub fn raw(&mut self, bytes: &[u8], elapsed: f64) {
        if !self.style.raw() || self.error.is_some() || self.sink.is_none() {
            return;
        }
        self.elapsed = elapsed;
        // Nearly every read without an ESC goes on as it is.
        if self.filter.idle() && memchr::memchr(0x1b, bytes).is_none() {
            return self.record(bytes);
        }
        let mut out = Vec::with_capacity(bytes.len());
        self.filter.feed(bytes, 0, &mut self.streams, &mut out);
        self.record(&out);
    }

    fn record(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        match self.style {
            Style::Raw => self.write(bytes),
            Style::Asciicast => self.write(asciicast_output(self.elapsed, bytes).as_bytes()),
            _ => {}
        }
    }

    /// Writes what the filter still holds, as the log ends.
    fn finish(&mut self) {
        let mut out = Vec::new();
        self.filter.finish(0, &mut self.streams, &mut out);
        self.record(&out);
    }

    /// The program's output as text, for plain text and HTML.
    pub fn cooked(&mut self, bytes: &[u8], palette: &Palette, now: (&Parts, u16)) {
        if !self.style.cooked() || self.error.is_some() || self.sink.is_none() {
            return;
        }
        let items = self.cooker.feed(bytes);
        self.emit(items, palette, now);
    }

    /// Compact logging's prompt and command text. Escapes in it are dropped like the
    /// program's.
    pub fn cooked_text(&mut self, text: &str, palette: &Palette, now: (&Parts, u16)) {
        if !self.style.cooked() || self.error.is_some() || self.sink.is_none() {
            return;
        }
        let items = Cooker::new().feed(text.replace("\r\n", "\n").as_bytes());
        self.emit(items, palette, now);
    }

    fn emit(&mut self, items: Vec<Cooked>, palette: &Palette, now: (&Parts, u16)) {
        let mut out = String::new();
        let html = self.style == Style::Html;
        for item in items {
            match item {
                Cooked::Newline => {
                    out.push_str(if html { HTML_NEWLINE } else { "\n" });
                    self.line_start = true;
                }
                Cooked::Text(text, attr) => {
                    if html {
                        out.push_str(&html_run(&text, &attr, palette, &format_date(HTML_TITLE_PATTERN, now.0, now.1)));
                    } else {
                        if self.line_start
                            && let Some(pattern) = &self.timestamps {
                                out.push_str(&plain_timestamp(pattern, now.0, now.1));
                            }
                        out.push_str(&text);
                    }
                    self.line_start = false;
                }
            }
        }
        self.write(out.as_bytes());
    }

    /// An asciicast "r" record.
    pub fn resize(&mut self, cols: u16, rows: u16, elapsed: f64) {
        if self.style == Style::Asciicast {
            self.write(asciicast_resize(elapsed, cols, rows).as_bytes());
        }
    }

    pub fn style(&self) -> Style {
        self.style
    }

    pub fn path(&self) -> Option<&Path> {
        self.sink.as_ref().and_then(|s| s.path())
    }

    /// The first error the sink met, including one it learned of after a write returned.
    pub fn failed(&self) -> Option<String> {
        self.error.clone().or_else(|| self.sink.as_ref().and_then(|s| s.failed()))
    }

    /// Ends the log: nothing is written after this, and the file's writer drains and ends.
    pub fn stop(&mut self) {
        self.finish();
        self.sink = None;
    }

    /// `stop` at quit: waits up to `wait` for the queued bytes to reach the file.
    pub fn close(&mut self, wait: Duration) {
        self.finish();
        if let Some(sink) = self.sink.take() {
            sink.close(wait);
        }
    }
}

impl Drop for Logger {
    fn drop(&mut self) {
        self.finish();
    }
}

// ---------------------------------------------------------------- logging in the app

/// iTerm2's `creationTimeString` (`PS:885-897`): "yyyyMMdd_HHmmss".
pub fn creation_time_string(p: &Parts) -> String {
    format!("{:04}{:02}{:02}_{:02}{:02}{:02}", p.year, p.month, p.day, p.hour, p.minute, p.second)
}

/// `smartLoggingWithAutoComposer` (`PS:15607-15616`): output at the prompt is left out of a
/// plain text or HTML log while the Auto Composer is on.
pub fn skip_compact(compact: bool, auto_composer: bool, at_prompt: bool) -> bool {
    compact && auto_composer && at_prompt
}

/// Whether a log path is a network or device path, by 13p's one filter (it trims spaces,
/// quotes and controls first, and knows every UNC form).
pub fn is_network_log_path(path: &Path) -> bool {
    crate::start_dir::network_value("Log Directory", &path.to_string_lossy())
}

/// The values Termurion itself sets for a log name (the profile's name, the creation time and the
/// ids): they keep their dots. Every other variable is set by a program (the title, OSC 7, user
/// variables, a job name) and loses them.
const OWN_VALUES: [&str; 5] = ["creationTimeString", "profileName", "termid", "iterm2.pid", "autoLogId"];

/// A substituted value as one path segment (13p B4, applied to the write): separators, drive
/// colons and controls become "_", so do the dots of a program's value (it can add no
/// extension) and the leading or doubled dots of Termurion's own, so the value can neither move the
/// folder nor name a parent.
fn path_segment(value: &str, keep_dots: bool) -> String {
    let mut out: String = value.chars().map(|c| if matches!(c, '/' | '\\' | ':') || c.is_control() || (c == '.' && !keep_dots) { '_' } else { c }).collect();
    while out.contains("..") {
        out = out.replace("..", "__");
    }
    if out.starts_with('.') {
        out.replace_range(..1, "_");
    }
    out
}

/// The automatic log's path (`PSA:131-166`): both templates are evaluated, the name is made
/// safe and joined to the folder (empty and "~" are the home folder). A network folder is only
/// the person's own when they typed it in the template; one that came out of an interpolated
/// value or the home folder is refused, and so is a folder that is not absolute (it would be
/// joined to Termurion's working folder).
pub fn auto_log_path(raw_dir: &str, name_template: &str, lookup: &dyn Fn(&str) -> Option<String>, home: &Path) -> Result<PathBuf, String> {
    // An unclosed `\(` evaluates as text; the person is told instead.
    crate::interp::check(raw_dir)?;
    crate::interp::check(name_template)?;
    // Every substituted value is one path segment, whoever set it.
    let segment = |n: &str| lookup(n).map(|v| path_segment(&v, OWN_VALUES.contains(&n.strip_prefix("session.").unwrap_or(n))));
    // The folder is 13p's working-directory rule itself (`start_dir::resolve`: trim, no control
    // characters, text with no `\(` used as written, an expanded value held to a local drive
    // path or `~`, never a network or device path). Whether the folder exists is the log's own
    // question (`folder_action`), so every folder counts as one here, and a refusal is an
    // error instead of a fallback to home.
    let expand = |t: &str| crate::interp::evaluate(t, &segment, &[]).unwrap_or_else(|_| t.to_string());
    let (dir, refused) = crate::start_dir::resolve_with(&crate::start_dir::Mode::Custom(raw_dir.to_string()), None, home, &expand, &|_| true, &|_| true);
    if refused.is_some() {
        return Err("the log folder is not a local folder".to_string());
    }
    let dir = dir.to_string_lossy().into_owned();
    let plain = |t: &str| !t.contains("\\(");
    let name = if plain(name_template) { name_template.to_string() } else { crate::interp::evaluate(name_template, &segment, &[])? };
    let joined = join_log_path(&dir, &name, home);
    if is_network_log_path(&joined) {
        return Err("the log folder is a network path".to_string());
    }
    if !joined.is_absolute() {
        return Err("the log folder is not a full path".to_string());
    }
    Ok(joined)
}

/// The local time now and its milliseconds, for timestamps.
pub fn now_parts() -> (Parts, u16) {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (crate::stamps::local(d.as_secs()), d.subsec_millis() as u16)
}

/// What a log folder needs before the file opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderAction {
    Open,
    AskCreate,
}

/// A network folder is never probed or created (13p UNC invariant): it opens on the writer
/// thread. A local folder that exists opens; a missing one asks first (`FM:10-51`).
pub fn folder_action(dir: &Path, is_unc: bool, exists: &dyn Fn(&Path) -> bool) -> FolderAction {
    if is_unc || exists(dir) {
        FolderAction::Open
    } else {
        FolderAction::AskCreate
    }
}

/// The logging style question's text (Decision: the remembered style is named in the text).
pub fn style_prompt(remembered: Style) -> String {
    format!("Last used: {}", STYLE_LABELS[remembered as usize])
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;
    use std::sync::{Arc, Mutex};

    struct VecSink(Arc<Mutex<Vec<u8>>>);
    impl Sink for VecSink {
        fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(())
        }
    }

    fn vec_sink() -> (Box<dyn Sink>, Arc<Mutex<Vec<u8>>>) {
        let shared = Arc::new(Mutex::new(Vec::new()));
        (Box::new(VecSink(shared.clone())), shared)
    }

    fn text(shared: &Arc<Mutex<Vec<u8>>>) -> String {
        String::from_utf8_lossy(&shared.lock().unwrap()).into_owned()
    }

    fn parts() -> Parts {
        Parts { year: 2026, month: 9, day: 27, weekday: 0, hour: 15, minute: 4, second: 5 }
    }

    fn red_palette() -> Palette {
        let mut p = Palette::default();
        p.ansi[1] = Rgb { r: 205, g: 0, b: 0 };
        p.ansi[4] = Rgb { r: 0, g: 0, b: 238 };
        p
    }

    fn temp_path(name: &str) -> (TempDir, PathBuf) {
        let td = TempDir::new(&format!("slog-{name}"));
        let file = td.file("log.txt");
        (td, file)
    }

    #[test]
    fn styles_follow_iterm2() {
        assert_eq!(Style::from_int(0), Style::Raw);
        assert_eq!(Style::from_int(1), Style::PlainText);
        assert_eq!(Style::from_int(2), Style::Html);
        assert_eq!(Style::from_int(3), Style::Asciicast);
        assert_eq!(Style::from_int(9), Style::Raw);
        assert_eq!(Style::from_int(-1), Style::Raw);
        assert!(Style::Raw.raw() && Style::Asciicast.raw());
        assert!(!Style::PlainText.raw() && !Style::Html.raw());
        assert!(Style::PlainText.cooked() && Style::Html.cooked());
        assert!(!Style::Raw.cooked() && !Style::Asciicast.cooked());
        assert_eq!(STYLE_LABELS, ["Raw data", "Plain text", "HTML", "ASCIInema"]);
        assert_eq!(LOGGING_STYLE_KEY, "NoSyncLoggingStyle");
    }

    #[test]
    fn texts_follow_iterm2() {
        assert_eq!(FOLDER_HEADING, "Logging Folder Not Found");
        assert_eq!(create_folder_text("D:\\l"), "Would you like to create the directory at D:\\l?");
        assert_eq!(CANNOT_WRITE, "Couldn\u{2019}t write to session log");
        assert_eq!(LOGGING_PROBLEM_HEADING, "Session Logging Problem");
        assert_eq!(
            cannot_start_text("Default", "bad"),
            "Cannot start logging to session with profile \u{201c}Default\u{201d}: bad"
        );
        assert_eq!(exists_heading("a.log"), "\u{201c}a.log\u{201d} already exists. Do you want to replace it or append to it?");
        assert_eq!(EXISTS_BODY, "A file or folder with the same name already exists. Replacing it will overwrite its current contents.");
        assert_eq!((REPLACE, APPEND), ("Replace", "Append"));
    }

    #[test]
    fn file_names_follow_iterm2() {
        let name = "20260927_150405.Default.w0t0p0.3.1234.42.log";
        assert_eq!(safe_file_name(name), name);
        assert_eq!(safe_file_name("a/b:c"), "a__b_c");
        assert_eq!(safe_file_name("a\\b*c?d\"e<f>g|h"), "a_b_c_d_e_f_g_h");
        let home = Path::new(r"C:\Users\u");
        assert_eq!(join_log_path("", "x.log", home), PathBuf::from(r"C:\Users\u").join("x.log"));
        assert_eq!(join_log_path("~\\logs", "x.log", home), PathBuf::from(r"C:\Users\u").join("logs").join("x.log"));
        assert_eq!(join_log_path("~", "x.log", home), PathBuf::from(r"C:\Users\u").join("x.log"));
        assert_eq!(join_log_path(r"D:\l", "x.log", home), PathBuf::from(r"D:\l").join("x.log"));
    }

    #[test]
    fn file_names_cannot_escape_or_hit_devices() {
        let home = Path::new(r"C:\Users\u");
        // No separators survive, so a name never leaves the folder.
        assert_eq!(safe_file_name("../../evil.log"), "_.__..__evil.log", "no leading dot, no separator");
        assert_eq!(safe_file_name(r"..\..\evil.log"), "_._.._evil.log");
        // A name that is only dots is a traversal; it gets a stand-in.
        assert_eq!(safe_file_name(".."), "session.log");
        assert_eq!(safe_file_name("."), "session.log");
        assert_eq!(safe_file_name(""), "session.log");
        assert_eq!(safe_file_name("   "), "session.log");
        assert_eq!(safe_file_name(".config"), "_config", "a leading dot would hide the file");
        // Reserved device names, with or without an extension, any case.
        assert_eq!(safe_file_name("CON"), "_CON");
        assert_eq!(safe_file_name("nul.log"), "_nul.log");
        assert_eq!(safe_file_name("Com1.txt"), "_Com1.txt");
        assert_eq!(safe_file_name("LPT9"), "_LPT9");
        assert_eq!(safe_file_name("console.log"), "console.log");
        assert_eq!(safe_file_name("COM10"), "COM10");
        // Trailing dots and spaces are dropped by Windows, so they are removed here.
        assert_eq!(safe_file_name("a.log. ."), "a.log");
        // Control characters become underscores; the length is bounded.
        assert_eq!(safe_file_name("a\u{1}b\nc"), "a_b_c");
        assert!(safe_file_name(&"x".repeat(1000)).chars().count() <= 200);
        // The joined path stays inside the folder even for a hostile name.
        let p = join_log_path(r"D:\l", "../../evil.log", home);
        assert_eq!(p.parent(), Some(Path::new(r"D:\l")));
    }

    #[test]
    fn cooked_text_follows_iterm2() {
        let mut c = Cooker::new();
        let d = Attr::default();
        let red = Attr { fg: Some(Color::Named(NamedColor::Red)), ..d };
        assert_eq!(
            c.feed(b"ab\x1b[31mc\x1b[0m\r\nd"),
            vec![Cooked::Text("ab".into(), d), Cooked::Text("c".into(), red), Cooked::Newline, Cooked::Text("d".into(), d)]
        );
        let one = |bytes: &[u8]| -> Attr {
            match Cooker::new().feed(&[bytes, b"x"].concat()).pop() {
                Some(Cooked::Text(_, a)) => a,
                other => panic!("{other:?}"),
            }
        };
        let a = one(b"\x1b[1;2;3;9m");
        assert!(a.bold && a.faint && a.italic && a.strike);
        assert_eq!(one(b"\x1b[4:3m").underline, 3);
        assert_eq!(one(b"\x1b[4m").underline, 1);
        assert_eq!(one(b"\x1b[21m").underline, 2);
        assert_eq!(one(b"\x1b[4m\x1b[24m").underline, 0);
        assert_eq!(one(b"\x1b[38;2;1;2;3m").fg, Some(Color::Spec(Rgb { r: 1, g: 2, b: 3 })));
        assert_eq!(one(b"\x1b[48;5;200m").bg, Some(Color::Indexed(200)));
        assert_eq!(one(b"\x1b[38:2::1:2:3m").fg, Some(Color::Spec(Rgb { r: 1, g: 2, b: 3 })));
        assert_eq!(one(b"\x1b[91m").fg, Some(Color::Named(NamedColor::BrightRed)));
        assert_eq!(one(b"\x1b[31m\x1b[39m").fg, None);
        assert_eq!(one(b"\x1b[1m\x1b[22m"), Attr::default());
        assert_eq!(one(b"\x1b[1;31m\x1b[m"), Attr::default());
        for dropped in [&b"\x1b]0;title\x07"[..], b"\x1b[2J", b"\x08", b"\r", b"\x1b[5;5H", b"\x07"] {
            assert_eq!(Cooker::new().feed(dropped), vec![], "{dropped:?}");
        }
        let mut c = Cooker::new();
        assert_eq!(c.feed(&[0xc3]), vec![]);
        assert_eq!(c.feed(&[0xa9]), vec![Cooked::Text("\u{e9}".into(), d)]);
    }

    #[test]
    fn timestamps_follow_iterm2() {
        let p = parts();
        assert_eq!(format_date("yyyy-MM-dd hh.mm.ss.SSS", &p, 7), "2026-09-27 03.04.05.007");
        assert_eq!(format_date("HH:mm 'at' a", &p, 7), "15:04 at PM");
        assert_eq!(format_date("yyyyMMdd_HHmmss", &p, 7), "20260927_150405");
        assert_eq!(format_date("yy M d H h m s", &p, 7), "26 9 27 15 3 4 5");
        assert_eq!(format_date("''x'' 'a''b'", &p, 0), "'x' a'b");
        let am = Parts { hour: 0, ..p };
        assert_eq!(format_date("hh a", &am, 0), "12 AM");
        assert_eq!(plain_timestamp("yyyy-MM-dd hh.mm.ss.SSS", &p, 7), "[2026-09-27 03.04.05.007] ");
        assert_eq!(plain_timestamp("d\u{202f}a", &p, 7), "[27 PM] ");
    }

    #[test]
    fn html_follows_iterm2() {
        let pal = red_palette();
        let rgb = |r, g, b| Rgb { r, g, b };
        assert_eq!(html_color(rgb(205, 0, 0), 1.0), "#CD0000FF");
        assert_eq!(html_color(rgb(205, 0, 0), 0.5), "#CD000080");
        let d = Attr::default();
        assert_eq!(html_run("x<y", &d, &pal, "T"), "<span title='T'>x&lt;y</span>");
        assert_eq!(html_run("a&b>c", &d, &pal, "T"), "<span title='T'>a&amp;b&gt;c</span>");
        let red = Attr { fg: Some(Color::Named(NamedColor::Red)), bold: true, ..d };
        assert_eq!(html_run("x", &red, &pal, "T"), "<span title='T' style='color:#CD0000FF'><b>x</b></span>");
        let faint = Attr { fg: Some(Color::Named(NamedColor::Red)), faint: true, ..d };
        assert_eq!(html_run("x", &faint, &pal, "T"), "<span title='T' style='color:#CD000080'>x</span>");
        let bg = Attr { fg: Some(Color::Named(NamedColor::Red)), bg: Some(Color::Indexed(4)), ..d };
        assert_eq!(
            html_run("x", &bg, &pal, "T"),
            "<span title='T' style='color:#CD0000FF;background-color:#0000EEFF'>x</span>"
        );
        let all = Attr { bold: true, italic: true, underline: 1, strike: true, ..d };
        assert_eq!(html_run("x", &all, &pal, "T"), "<span title='T'><b><i><u><strike>x</strike></u></i></b></span>");
        for (u, style) in [(3, "wavy"), (2, "double"), (4, "dotted"), (5, "dashed")] {
            let a = Attr { underline: u, ..d };
            assert_eq!(
                html_run("x", &a, &pal, "T"),
                format!("<span title='T' style='text-decoration-style:{style}'><u>x</u></span>")
            );
        }
        let single = Attr { underline: 1, ..d };
        assert_eq!(html_run("x", &single, &pal, "T"), "<span title='T'><u>x</u></span>");
        assert_eq!(
            html_stylesheet("Cascadia Mono", 12.0, rgb(0, 0, 0), rgb(255, 255, 255)),
            "<style>body { font-family:Cascadia Mono;font-size:12.0pt;background-color:#000000FF;color:#FFFFFFFF}</style>"
        );
        assert_eq!(HTML_NEWLINE, "<br/>\n");
        assert_eq!(HTML_TITLE_PATTERN, "yyyy-MM-dd hh.mm.ss.SSS");
        // A font name cannot close the style element.
        assert!(!html_stylesheet("x</style><script>", 12.0, rgb(0, 0, 0), rgb(0, 0, 0)).contains("<script"));
    }

    #[test]
    fn asciicast_follows_iterm2() {
        let one = Rgb { r: 1, g: 2, b: 3 };
        let h = AsciicastHeader {
            width: 80,
            height: 24,
            timestamp: 1_790_000_000,
            command: "pwsh.exe".into(),
            title: "t".into(),
            term: "xterm-256color".into(),
            shell: "pwsh.exe".into(),
            fg: Rgb { r: 255, g: 255, b: 255 },
            bg: Rgb { r: 0, g: 0, b: 0 },
            ansi: [one; 16],
        };
        let palette = vec!["#010203"; 16].join(":");
        assert_eq!(
            h.json_line(),
            format!(
                "{{\"version\":2,\"width\":80,\"height\":24,\"timestamp\":1790000000,\"idle_time_limit\":1,\"command\":\"pwsh.exe\",\"title\":\"t\",\"env\":{{\"SHELL\":\"pwsh.exe\",\"TERM\":\"xterm-256color\"}},\"theme\":{{\"fg\":\"#ffffff\",\"bg\":\"#000000\",\"palette\":\"{palette}\"}}}}\n"
            )
        );
        assert_eq!(asciicast_output(1.5, b"hi\n"), "[1.5,\"o\",\"hi\\n\"]\n");
        assert_eq!(asciicast_output(1.0, &[b'a', 0xff]), "[1.0,\"o\",\"a\u{fffd}\"]\n");
        assert_eq!(asciicast_resize(2.0, 100, 30), "[2.0,\"r\",\"100x30\"]\n");
        // Quotes and control characters in a title cannot break the line.
        let mut h2 = h;
        h2.title = "a\"b\nc".into();
        let line = h2.json_line();
        assert_eq!(line.matches('\n').count(), 1);
        assert!(line.contains("\"title\":\"a\\\"b\\nc\""));
    }

    #[test]
    fn logger_writes_as_iterm2() {
        let p = parts();
        let pal = red_palette();
        let stamp = plain_timestamp("yyyy-MM-dd hh.mm.ss.SSS", &p, 7);
        let pattern = Some("yyyy-MM-dd hh.mm.ss.SSS".to_string());

        let (sink, out) = vec_sink();
        let mut l = Logger::new(Style::Raw, sink, None, None, None);
        l.raw(b"\x1b[31mhi", 0.0);
        l.cooked(b"ignored", &pal, (&p, 7));
        assert_eq!(text(&out), "\x1b[31mhi");

        let (sink, out) = vec_sink();
        let mut l = Logger::new(Style::PlainText, sink, pattern.clone(), None, None);
        l.raw(b"ignored", 0.0);
        l.cooked(b"a\r\nb\r\n", &pal, (&p, 7));
        assert_eq!(text(&out), format!("{stamp}a\n{stamp}b\n"));

        let (sink, out) = vec_sink();
        let mut l = Logger::new(Style::PlainText, sink, pattern.clone(), None, None);
        l.cooked(b"a\r\n\r\nb", &pal, (&p, 7));
        assert_eq!(text(&out), format!("{stamp}a\n\n{stamp}b"));
        l.cooked(b"c\r\nd", &pal, (&p, 7));
        assert_eq!(text(&out), format!("{stamp}a\n\n{stamp}bc\n{stamp}d"));

        let (sink, out) = vec_sink();
        let mut l = Logger::new(Style::PlainText, sink, None, None, None);
        l.cooked(b"a\r\nb\r\n", &pal, (&p, 7));
        assert_eq!(text(&out), "a\nb\n");
        l.cooked_text("p> ls\n", &Palette::default(), (&p, 7));
        assert_eq!(text(&out), "a\nb\np> ls\n");

        let (sink, out) = vec_sink();
        let mut l = Logger::new(Style::Html, sink, pattern, None, Some("<style>S</style>".into()));
        l.raw(b"ignored", 0.0);
        l.cooked(b"a\x1b[31mb\x1b[0m\r\nc", &pal, (&p, 7));
        let title = format_date(HTML_TITLE_PATTERN, &p, 7);
        assert_eq!(
            text(&out),
            format!(
                "<style>S</style><span title='{title}'>a</span><span title='{title}' style='color:#CD0000FF'>b</span><br/>\n<span title='{title}'>c</span>"
            )
        );

        let (sink, out) = vec_sink();
        let header = AsciicastHeader {
            width: 80,
            height: 24,
            timestamp: 5,
            command: "c".into(),
            title: "t".into(),
            term: "x".into(),
            shell: "s".into(),
            fg: Rgb { r: 1, g: 1, b: 1 },
            bg: Rgb { r: 2, g: 2, b: 2 },
            ansi: [Rgb { r: 3, g: 3, b: 3 }; 16],
        };
        let first = header.json_line();
        let mut l = Logger::new(Style::Asciicast, sink, None, Some(header), None);
        assert_eq!(text(&out), first);
        l.raw(b"hi", 0.5);
        l.resize(100, 30, 1.0);
        l.cooked(b"ignored", &pal, (&p, 7));
        assert_eq!(text(&out), format!("{first}[0.5,\"o\",\"hi\"]\n[1.0,\"r\",\"100x30\"]\n"));
        assert_eq!(l.style(), Style::Asciicast);
    }

    #[test]
    fn a_failed_sink_turns_the_logger_off() {
        let counted = Arc::new(Mutex::new(0usize));
        struct Counting(Arc<Mutex<usize>>);
        impl Sink for Counting {
            fn write(&mut self, _b: &[u8]) -> Result<(), String> {
                *self.0.lock().unwrap() += 1;
                Err("disk full".into())
            }
        }
        let mut l = Logger::new(Style::Raw, Box::new(Counting(counted.clone())), None, None, None);
        l.raw(b"a", 0.0);
        l.raw(b"b", 0.0);
        assert_eq!(*counted.lock().unwrap(), 1);
        assert_eq!(l.failed().as_deref(), Some("disk full"));
    }

    #[test]
    fn a_stopped_logger_writes_nothing() {
        let (sink, out) = vec_sink();
        let mut l = Logger::new(Style::Raw, sink, None, None, None);
        l.raw(b"a", 0.0);
        l.stop();
        l.raw(b"b", 0.0);
        assert_eq!(text(&out), "a");
    }

    #[test]
    fn file_sink_appends_or_truncates() {
        let (_td, path) = temp_path("append");
        std::fs::write(&path, "old").unwrap();
        let mut s = FileSink::open(&path, true);
        s.wait_ready(Duration::from_secs(5)).unwrap();
        s.write(b"new").unwrap();
        s.finish_for_test();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "oldnew");

        let mut s = FileSink::open(&path, false);
        s.wait_ready(Duration::from_secs(5)).unwrap();
        s.write(b"new").unwrap();
        s.finish_for_test();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(s.path(), Some(path.as_path()));

        // The temp folder is named by process id, which Windows reuses: a file left by an earlier
        // run would be appended to, so it goes first.
        let (_td, fresh) = temp_path("fresh");
        let made = fresh.with_file_name("made.log");
        let _ = std::fs::remove_file(&made);
        let mut s = FileSink::open(&made, true);
        s.wait_ready(Duration::from_secs(5)).unwrap();
        s.write(b"x").unwrap();
        s.finish_for_test();
        assert_eq!(std::fs::read_to_string(&made).unwrap(), "x");
    }

    /// A log has no timer: the writer wakes the app when a write fails, and only then.
    #[test]
    fn a_failed_log_wakes_the_app_itself() {
        let (_td, wake) = temp_path("wake");
        let missing = wake.parent().unwrap().join("no").join("such").join("a.log");
        let woke = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let w = woke.clone();
        let s = FileSink::open_with_wake(&missing, true, Some(Arc::new(move || {
            w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })));
        for _ in 0..200 {
            if woke.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(s.failed().is_some());
        assert_eq!(woke.load(std::sync::atomic::Ordering::SeqCst), 1, "one wake, after the failure was recorded");
        // A log that is fine never wakes anyone.
        let (_td, ok) = temp_path("wake-ok");
        let quiet = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let q = quiet.clone();
        let mut fine = FileSink::open_with_wake(&ok, false, Some(Arc::new(move || {
            q.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })));
        fine.write(b"x").unwrap();
        fine.finish_for_test();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(quiet.load(std::sync::atomic::Ordering::SeqCst), 0, "no failure, no wake");
    }

    /// An automatic log's name always ends in .log, whoever set the template (Settings, an imported
    /// profile, an arrangement, an archive, a program's value): raw shell output is never written
    /// to a name Windows would run (13q final fix 5).
    #[test]
    fn an_automatic_log_name_always_ends_in_dot_log() {
        // Windows drive paths: Windows only.
        if !crate::platform::IS_WINDOWS {
            return;
        }
        let home = Path::new(r"C:\Users\u");
        let look = lookup_for(&[("profileName", "Ops"), ("title", "evil.cmd")]);
        for (template, want) in [("x.bat", "x.bat.log"), ("\\(profileName).cmd", "Ops.cmd.log"), ("x.PS1", "x.PS1.log"), ("x", "x.log"), ("x.log", "x.log"), ("x.LOG", "x.LOG"), ("\\(title)", "evil_cmd.log"), ("x.bat.", "x.bat.log"), ("x.lnk ", "x.lnk.log")] {
            let path = auto_log_path(r"D:\logs", template, &look, home).unwrap();
            assert_eq!(path, PathBuf::from(r"D:\logs").join(want), "{template:?}");
        }
        // The cut of an over-long name keeps the rule.
        let long = format!("{}.bat", "a".repeat(300));
        let name = auto_log_path(r"D:\logs", &long, &look, home).unwrap().file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with(".log") && units(&name) <= MAX_NAME, "{name}");
    }

    #[test]
    fn file_sink_failure_comes_back_without_blocking() {
        let (_td, miss) = temp_path("missing");
        let missing = miss.parent().unwrap().join("no").join("such").join("a.log");
        let started = std::time::Instant::now();
        let mut s = FileSink::open(&missing, true);
        assert!(started.elapsed() < Duration::from_millis(500));
        let mut error = None;
        for _ in 0..200 {
            if let Some(e) = s.failed() {
                error = Some(e);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(error.is_some(), "the open's failure never came back");
        assert!(s.wait_ready(Duration::from_secs(2)).is_err());
        assert!(s.write(b"more").is_err());
        // A logger over the failed sink writes nothing further and keeps the first error.
        let mut l = Logger::new(Style::Raw, Box::new(s), None, None, None);
        l.raw(b"a", 0.0);
        assert!(l.failed().is_some());
        assert_eq!(l.path(), Some(missing.as_path()));
        assert!(!missing.exists());
    }

    #[test]
    fn the_write_queue_is_bounded() {
        let b = Budget::new(100);
        assert!(b.try_add(60));
        assert!(!b.try_add(60));
        assert!(b.try_add(40));
        b.sub(60);
        assert!(b.try_add(60));
        assert_eq!(b.queued(), 100);
        // One oversized write on an empty queue is still taken, so a big chunk cannot jam the log.
        let e = Budget::new(10);
        assert!(e.try_add(500));
        assert!(!e.try_add(1));
    }

    /// 13p seam for Task 7: the log folder and name keys are among the keys 13p's one network
    /// filter scrubs at every non-Settings ingress (`start_dir::scrub_map`), and that filter
    /// refuses a quoted or space-led UNC; Task 7's callers use `start_dir::network_value` for any
    /// folder taken from elsewhere.
    #[test]
    fn log_keys_go_through_the_13p_network_filter() {
        for key in ["Log Directory", "Log Filename Format", "Archive Directory"] {
            assert!(crate::start_dir::PATH_KEYS.contains(&key), "{key}");
            assert!(crate::start_dir::network_value(key, " \"\\\\host\\share\""), "{key}");
            assert!(!crate::start_dir::network_value(key, "D:\\logs"), "{key}");
        }
    }
    fn lookup_for<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |n: &str| pairs.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string())
    }

    #[test]
    fn auto_log_path_follows_iterm2() {
        // Windows drive paths: Windows only.
        if !crate::platform::IS_WINDOWS {
            return;
        }
        let pairs = [("creationTimeString", "20260927_150405"), ("profileName", "Default"), ("termid", "w0t0p0.3"), ("iterm2.pid", "1234"), ("autoLogId", "42")];
        let look = lookup_for(&pairs);
        let home = Path::new(r"C:\Users\u");
        let name = "\\(creationTimeString).\\(profileName).\\(termid).\\(iterm2.pid).\\(autoLogId).log";
        assert_eq!(auto_log_path("", name, &look, home).unwrap(), PathBuf::from(r"C:\Users\u\20260927_150405.Default.w0t0p0.3.1234.42.log"));
        // One parser, as iTerm2 and 13p's working directory read it: `\\` is an escaped backslash
        // (so `\\(x)` is literal text) and the working Windows forms are `\\\(` or `/` before `\(`.
        assert_eq!(auto_log_path("~\\logs\\\\\\(profileName)", name, &look, home).unwrap(), PathBuf::from(r"C:\Users\u\logs\Default\20260927_150405.Default.w0t0p0.3.1234.42.log"));
        assert_eq!(auto_log_path("~/logs/\\(profileName)", name, &look, home).unwrap(), PathBuf::from(r"C:\Users\u\logs\Default\20260927_150405.Default.w0t0p0.3.1234.42.log"));
        assert_eq!(auto_log_path("D:\\w\\\\(profileName)", "a.log", &look, home).unwrap(), PathBuf::from(r"D:\w\(profileName)\a.log"), "`\\\\(` is a literal, as for a working directory");
        // A name that evaluates to "a/b" is "a__b" (`PSA:160-166`).
        let slash = [("x", "a/b")];
        assert_eq!(auto_log_path("", "\\(x)", &lookup_for(&slash), home).unwrap(), PathBuf::from(r"C:\Users\u\a_b.log"), "a program's value is one segment");
        assert_eq!(auto_log_path("", "a/b.log", &lookup_for(&[]), home).unwrap(), PathBuf::from(r"C:\Users\u\a__b.log"), "the template's own slash is iTerm2's");
        // A plain local folder is used as written, as 13p's working directory reads it.
        assert_eq!(auto_log_path(r"C:\temp\new", "a.log", &look, home).unwrap(), PathBuf::from(r"C:\temp\new\a.log"));
        assert_eq!(auto_log_path(r"C:\Users\bob\logs", "a.log", &look, home).unwrap(), PathBuf::from(r"C:\Users\bob\logs\a.log"));
        assert_eq!(auto_log_path(r"D:\archive\bell", "a.log", &look, home).unwrap(), PathBuf::from(r"D:\archive\bell\a.log"));
        assert_eq!(auto_log_path(r"D:\work\\\(profileName)", "a.log", &look, home).unwrap(), PathBuf::from(r"D:\work\Default\a.log"));
        // An unclosed interpolation is an error the person reads.
        assert!(auto_log_path("", "\\(creationTimeString", &look, home).is_err());
        let when = Parts { year: 2026, month: 9, day: 27, weekday: 0, hour: 15, minute: 4, second: 5 };
        assert_eq!(creation_time_string(&when), "20260927_150405");
        assert!(skip_compact(true, true, true));
        for (a, b, c) in [(false, true, true), (true, false, true), (true, true, false), (false, false, false)] {
            assert!(!skip_compact(a, b, c), "{a} {b} {c}");
        }
    }

    /// The suffix rule on Linux and macOS roots (the Windows spelling is above).
    #[test]
    fn an_automatic_log_name_always_ends_in_dot_log_on_unix_roots() {
        if crate::platform::IS_WINDOWS {
            return;
        }
        let home = Path::new("/home/u");
        let look = lookup_for(&[("profileName", "Ops"), ("title", "evil.cmd")]);
        for (template, want) in [("x.bat", "x.bat.log"), ("\\(profileName).cmd", "Ops.cmd.log"), ("x.PS1", "x.PS1.log"), ("x", "x.log"), ("x.log", "x.log"), ("x.LOG", "x.LOG"), ("\\(title)", "evil_cmd.log"), ("x.bat.", "x.bat.log"), ("x.lnk ", "x.lnk.log")] {
            let path = auto_log_path("/logs", template, &look, home).unwrap();
            assert_eq!(path, PathBuf::from("/logs").join(want), "{template:?}");
        }
        let long = format!("{}.bat", "a".repeat(300));
        let name = auto_log_path("/logs", &long, &look, home).unwrap().file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with(".log") && units(&name) <= MAX_NAME, "{name}");
    }

    /// A value a program sets is one path segment on Linux and macOS too: it can never move the
    /// log folder (`../`), start at the root, or add an extension.
    #[test]
    fn program_set_values_are_one_path_segment_on_unix_roots() {
        if crate::platform::IS_WINDOWS {
            return;
        }
        let home = Path::new("/home/u");
        for (value, segment) in [("../../x", "______x"), ("..\\..\\x", "______x"), ("C:\\Windows", "C__Windows"), ("/x", "_x"), (".hidden", "_hidden"), ("a/../b", "a____b"), ("../../.ssh", "_______ssh")] {
            let pairs = [("session.name", value)];
            let p = auto_log_path("/logs/\\(session.name)", "a.log", &lookup_for(&pairs), home).unwrap();
            assert_eq!(p, PathBuf::from("/logs").join(segment).join("a.log"), "{value:?}");
            assert!(p.starts_with("/logs") && p.parent().unwrap().parent().unwrap() == Path::new("/logs"), "{p:?} stays in the folder");
        }
        let pairs = [("session.name", "x.bat")];
        let p = auto_log_path("/logs", "\\(session.name)", &lookup_for(&pairs), home).unwrap();
        assert!(p.extension().is_none_or(|e| !e.eq_ignore_ascii_case("bat")), "{p:?}");
        let pairs = [("termid", "w0t0p0.3"), ("profileName", "A/B")];
        let p = auto_log_path("/logs", "\\(termid).\\(profileName).log", &lookup_for(&pairs), home).unwrap();
        assert_eq!(p, PathBuf::from("/logs").join("w0t0p0.3.A_B.log"));
    }

    #[test]
    fn auto_log_path_never_follows_a_network_folder_a_program_could_name() {
        let home = Path::new(r"C:\Users\u");
        // A value the program set (`\(path)`), a leading space, or a network home folder: refused.
        for evaluated in [" \\\\host\\share", "\\\\host\\share", "//host/share", "\\\\?\\UNC\\host\\share", "\t\\\\host\\share"] {
            let pairs = [("path", evaluated)];
            assert!(auto_log_path("\\(path)", "a.log", &lookup_for(&pairs), home).is_err(), "{evaluated:?}");
        }
        let net_home = Path::new(r"\\fileserver\home\u");
        assert!(auto_log_path("", "a.log", &lookup_for(&[]), net_home).is_err());
        assert!(auto_log_path("~", "a.log", &lookup_for(&[]), net_home).is_err());
        assert!(auto_log_path("~\\logs", "a.log", &lookup_for(&[]), net_home).is_err());
        // Round 3: a share typed in the template is refused too (opening the log file there would
        // connect to it), padded or not; the join alone still does not trim, and the one filter
        // names it a share.
        assert!(auto_log_path("\\\\srv\\logs", "a.log", &lookup_for(&[]), home).is_err());
        assert!(auto_log_path(" \\\\srv\\logs ", "a.log", &lookup_for(&[]), home).is_err());
        assert!(auto_log_path(" \\(path)", "a.log", &lookup_for(&[("path", "x\u{1}y")]), home).is_err(), "a control character in an expanded folder is refused");
        assert!(is_network_log_path(&join_log_path(" \\\\srv\\logs", "a.log", home)));
        // A relative folder would land in Termurion's working folder.
        assert!(auto_log_path("logs", "a.log", &lookup_for(&[]), home).is_err());
        assert!(auto_log_path("D:logs", "a.log", &lookup_for(&[]), home).is_err());
        assert!(!is_network_log_path(Path::new(r"D:\logs\a.log")));
        assert!(is_network_log_path(Path::new(" \\\\host\\share\\a.log")));
    }

    /// A value a program can set is one path segment: it can never move the folder or add an
    /// extension (13p B4's rule, applied to the write).
    #[test]
    fn program_set_values_are_one_path_segment() {
        // Windows drive paths: Windows only.
        if !crate::platform::IS_WINDOWS {
            return;
        }
        let home = Path::new(r"C:\Users\u");
        for (value, segment) in [("..\\..\\x", "______x"), ("C:\\Windows", "C__Windows"), ("/x", "_x"), (".hidden", "_hidden"), ("a/../b", "a____b")] {
            let pairs = [("session.name", value)];
            let p = auto_log_path("D:/logs/\\(session.name)", "a.log", &lookup_for(&pairs), home).unwrap();
            assert_eq!(p, PathBuf::from("D:/logs").join(segment).join("a.log"), "{value:?}");
        }
        let pairs = [("session.name", "x.bat")];
        let p = auto_log_path("D:/logs", "\\(session.name)", &lookup_for(&pairs), home).unwrap();
        assert!(p.extension().is_none_or(|e| !e.eq_ignore_ascii_case("bat")), "{p:?}");
        // What Termurion itself sets keeps its dots (`termid` is "w0t0p0.3").
        let pairs = [("termid", "w0t0p0.3"), ("profileName", "A/B")];
        let p = auto_log_path("D:/logs", "\\(termid).\\(profileName).log", &lookup_for(&pairs), home).unwrap();
        assert_eq!(p, PathBuf::from("D:/logs").join("w0t0p0.3.A_B.log"));
    }

    static WRITERS: Mutex<()> = Mutex::new(());

    /// Item 4: two writers on one file (a restart's new log while the old one drains) never
    /// overwrite each other: every write goes to the end of the file.
    #[test]
    fn a_second_writer_never_overwrites_the_first() {
        let (_td, path) = temp_path("two-writers");
        let _ = std::fs::remove_file(&path);
        let mut first = FileSink::open(&path, true);
        first.wait_ready(Duration::from_secs(5)).unwrap();
        first.write(b"AAAA").unwrap();
        first.finish_for_test();
        let mut second = FileSink::open(&path, true);
        second.wait_ready(Duration::from_secs(5)).unwrap();
        second.write(b"BB").unwrap();
        second.finish_for_test();
        first.write(b"CC").unwrap();
        first.finish_for_test();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "AAAABBCC");
        // Replacing truncates only when the file is opened.
        let mut fresh = FileSink::open(&path, false);
        fresh.wait_ready(Duration::from_secs(5)).unwrap();
        fresh.write(b"Z").unwrap();
        fresh.finish_for_test();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "Z");
    }

    /// Item 3: a dropped sink's queue is still written when the app waits for the writers.
    #[test]
    fn a_dropped_log_is_written_out_by_wait_for_writers() {
        let _one = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
        let (_td, path) = temp_path("drained");
        let _ = std::fs::remove_file(&path);
        let mut sink = FileSink::open(&path, false);
        sink.write(&vec![b'x'; 1_000_000]).unwrap();
        drop(sink);
        assert!(writers_draining() >= 1, "a dropped sink's writer is registered");
        wait_for_writers(Duration::from_secs(10));
        assert_eq!(writers_draining(), 0, "and waited for");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 1_000_000);
    }

    #[test]
    fn unc_log_folders_are_never_probed() {
        let boom = |_: &Path| -> bool { panic!("probed") };
        assert_eq!(folder_action(Path::new(r"\\srv\logs"), true, &boom), FolderAction::Open);
        assert_eq!(folder_action(Path::new("//srv/logs"), true, &boom), FolderAction::Open);
        let _td = TempDir::new("t");
        let there = _td.to_path_buf();
        let missing = there.join("termurion-no-such-log-folder-13q");
        assert_eq!(folder_action(&missing, false, &|d| d.is_dir()), FolderAction::AskCreate);
        assert_eq!(folder_action(&there, false, &|d| d.is_dir()), FolderAction::Open);
        assert_eq!(style_prompt(Style::Html), "Last used: HTML");
        assert_eq!(style_prompt(Style::Raw), "Last used: Raw data");
        assert_eq!(style_prompt(Style::Asciicast), "Last used: ASCIInema");
    }
    /// Task 6 fix round 1, item 1: the cut keeps the extension of a long name; a title the program
    /// chose can never become the extension (.bat, .cmd, .ps1, .hta, .url).
    #[test]
    fn a_cut_name_keeps_its_log_extension() {
        let title = format!("{}.bat{}", "a".repeat(196), "x".repeat(60));
        for ext in [".log", ".LOG"] {
            let name = safe_file_name(&format!("{title}{ext}"));
            assert!(name.ends_with(ext), "{name}");
            assert!(name.encode_utf16().count() <= MAX_NAME, "{}", name.len());
        }
        // A name that needs the cut and ends in a program-chosen extension still ends in ".log".
        for tail in [".bat", ".cmd", ".ps1", ".hta", ".url", ".scr"] {
            let name = safe_file_name(&format!("{}{tail}", "b".repeat(300)));
            assert!(name.ends_with(".log"), "{tail}: {name}");
            assert!(name.encode_utf16().count() <= MAX_NAME);
        }
        // An extension longer than a log name's is not kept: the title chose it.
        let name = safe_file_name(&format!("{}.{}", "c".repeat(150), "d".repeat(100)));
        assert!(name.ends_with(".log") && name.encode_utf16().count() <= MAX_NAME, "{name}");
        // UTF-16 units, not chars: a name of astral characters is cut under 255 units too.
        let wide = safe_file_name(&format!("{}.log", "\u{1F600}".repeat(150)));
        assert!(wide.ends_with(".log") && wide.encode_utf16().count() <= MAX_NAME, "{}", wide.encode_utf16().count());
        // A short name is untouched.
        assert_eq!(safe_file_name("run.bat.log"), "run.bat.log");
    }

    /// Item 2: every Windows device name, any case, with any extension, trailing dots and spaces.
    #[test]
    fn every_device_name_is_taken() {
        for name in ["CONIN$", "conout$", "CONIN$.log", "ConOut$.txt", "COM\u{b9}", "com\u{b2}.log", "LPT\u{b3}", "lpt\u{b9}.txt", "COM\u{b3}.log.", "CONOUT$ .log", "PRN.", "aux .x", "COM9", "lpt1.a.b", "COM0.log", "lpt0"] {
            let safe = safe_file_name(name);
            assert!(safe.starts_with('_'), "{name:?} -> {safe:?}");
        }
        // Not devices.
        for name in ["CONIN.log", "CONOUT.log", "COM.log", "COM\u{b4}.log", "LPT10", "CONIN$$.log", "xCON.log"] {
            assert_eq!(safe_file_name(name), name, "{name:?}");
        }
    }

    /// Item 3: the folder is not normalized by the join, so the one network filter sees what the
    /// path really is; a share, a padded share and a network home all stay out of reach.
    #[test]
    fn the_joined_path_goes_through_the_network_filter() {
        let home = Path::new(r"C:\Users\u");
        let joined = join_log_path(" \\\\host\\share", "a.log", home);
        assert!(joined.to_string_lossy().starts_with(' '), "the join does not trim: {joined:?}");
        assert!(is_network_log_path(&joined));
        for folder in ["\\\\host\\share", " \\\\host\\share", "\t//host/share", "\"\\\\host\\share\"", "\\\\?\\UNC\\host\\share", "\\\\.\\pipe\\x", "//./pipe/x"] {
            assert!(is_network_log_path(&join_log_path(folder, "a.log", home)), "{folder:?}");
        }
        let net_home = Path::new(r"\\fileserver\home\u");
        for folder in ["", "~", "~\\logs", "~/logs"] {
            assert!(is_network_log_path(&join_log_path(folder, "a.log", net_home)), "{folder:?}");
            assert!(auto_log_path(folder, "a.log", &|_| None, net_home).is_err(), "{folder:?}");
        }
        assert!(!is_network_log_path(&join_log_path("~", "a.log", home)));
        assert!(!is_network_log_path(&join_log_path(r"D:\logs", "a.log", home)));
        // A folder a program put in a variable never gets in, padded or not.
        for value in [" \\\\host\\share", "\t\\\\host\\share", "//host/share", "\\\\?\\UNC\\host\\share"] {
            let pairs = [("p", value)];
            assert!(auto_log_path("\\(p)", "a.log", &lookup_for(&pairs), home).is_err(), "{value:?}");
        }
    }

    /// Item 4: no public blocking wait on the open (13p-r), only in tests.
    #[test]
    fn the_blocking_waits_exist_only_in_tests() {
        let src = include_str!("session_log.rs");
        let main = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        for name in ["pub fn wait_ready(", "pub fn finish_for_test("] {
            let at = main.find(name).unwrap_or_else(|| panic!("{name}"));
            let before = &main[..at];
            assert!(before.trim_end().ends_with("#[cfg(test)]"), "{name} must be cfg(test)");
        }
        for field in ["ready: Mutex<", "ready_result: Mutex<"] {
            let at = main.find(field).unwrap();
            assert!(main[..at].trim_end().ends_with("#[cfg(test)]"), "{field}");
        }
    }

    /// Item 5: a tab never reaches the cooked log (`appendTabAtCursor` never calls `logCooked`).
    #[test]
    fn a_tab_is_never_cooked() {
        let mut c = Cooker::new();
        assert_eq!(c.feed(b"a\tb\n"), vec![Cooked::Text("ab".into(), Attr::default()), Cooked::Newline]);
        let (sink, shared) = vec_sink();
        let mut l = Logger::new(Style::PlainText, sink, None, None, None);
        l.cooked(b"col1\tcol2\r\n\t\r\n", &Palette::default(), (&parts(), 0));
        assert_eq!(text(&shared), "col1col2\n\n");
        let (html_sink, html) = vec_sink();
        let mut h = Logger::new(Style::Html, html_sink, None, None, None);
        h.cooked_text("a\tb", &Palette::default(), (&parts(), 0));
        assert!(!text(&html).contains('\t'), "{:?}", text(&html));
    }

    /// An automatic log's name stays within the 255 bytes ext4 and APFS take, with long names of
    /// wide letters and emoji, and keeps its ".log" (iTerm2 800dcf986).
    #[test]
    fn autolog_names_stay_within_255_bytes() {
        for title in ["\u{4e2d}".repeat(190), "\u{1F600}".repeat(95), "a".repeat(400), format!("{}.bat", "\u{4e2d}".repeat(150))] {
            let name = log_file_name(&title);
            assert!(name.len() <= 255 && name.ends_with(".log"), "{} bytes: {name}", name.len());
            assert!(!name.starts_with('.') && !name.contains(['/', '\\']));
        }
        assert_eq!(log_file_name(".hidden"), "_hidden.log");
    }

    // ---- Clone Session reports (iTerm2 c5d721e8e)

    const REPORT_TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const REPORT_STATE: &str = "U0VDUkVUU1RBVEU";

    fn report(end: &str) -> String {
        format!("\x1b]1337;CloneState={REPORT_TOKEN}:{}:{REPORT_STATE}{end}", "b".repeat(32))
    }

    /// What `style` logs of `chunks`, after the log is closed.
    fn logged(style: Style, chunks: &[&[u8]]) -> Vec<u8> {
        let (sink, out) = vec_sink();
        let mut l = Logger::new(style, sink, None, None, None);
        for c in chunks {
            l.raw(c, 1.0);
        }
        l.stop();
        let out = out.lock().unwrap().clone();
        if style != Style::Asciicast {
            return out;
        }
        String::from_utf8(out)
            .unwrap()
            .lines()
            .flat_map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()[2].as_str().unwrap().as_bytes().to_vec())
            .collect()
    }

    /// The whole stream, cut in two at every byte, and fed byte by byte, is logged as `want`.
    fn assert_split_anywhere(stream: &[u8], want: &[u8]) {
        for style in [Style::Raw, Style::Asciicast] {
            for at in 0..=stream.len() {
                // Asciicast records each chunk as text, so it can't take half a character.
                if style == Style::Asciicast && stream.get(at).is_some_and(|b| b & 0xc0 == 0x80) {
                    continue;
                }
                let got = logged(style, &[&stream[..at], &stream[at..]]);
                assert_eq!(String::from_utf8_lossy(&got), String::from_utf8_lossy(want), "{style:?} split at {at}");
            }
            let bytes: Vec<&[u8]> = stream.chunks(1).collect();
            if style == Style::Raw {
                assert_eq!(logged(style, &bytes), want, "byte by byte");
            }
        }
    }

    #[test]
    fn clone_state_report_is_in_no_raw_or_asciicast_log() {
        for end in ["\x07", "\x1b\\"] {
            let stream = format!("a{}b", report(end));
            for style in [Style::Raw, Style::Asciicast] {
                assert_eq!(logged(style, &[stream.as_bytes()]), b"ab", "{style:?}");
            }
        }
        // Control: other reports are logged.
        let other = "a\x1b]1337;SetUserVar=a=Yg\x07b";
        assert_eq!(logged(Style::Raw, &[other.as_bytes()]), other.as_bytes());
    }

    #[test]
    fn clone_state_filter_holds_over_every_split() {
        let others = "h\u{e9} \x1b[1mx\x1b[0m\x1b]0;t\x07\x1b]1337;SetUserVar=a=Yg\x1b\\\x1b]1337;CloneStateX=1\x07\x1b]1337;Clo\x07\x1b]1337;CloneState;x\x07\x1b]13\x1b]133;A\x07\x1b\x1b[2J\x1b";
        let stream = format!("start{}mid{}{}{others}", report("\x07"), report("\x1b\\"), report("\x07"));
        assert_split_anywhere(stream.as_bytes(), format!("startmid{others}").as_bytes());
    }

    /// Every spelling Termurion's own OSC scanner reads as `CloneState` is dropped; what it does
    /// not read so is logged.
    #[test]
    fn clone_state_filter_takes_what_the_parser_takes() {
        let value = format!("={REPORT_TOKEN}:k:{REPORT_STATE}\x07");
        let taken = [
            "\x1b]1337;CloneState".to_string() + &value,
            "\x1b]1337;CloneState\x07".into(),
            "\x1b\x1b]1337;CloneState".to_string() + &value,
            "\x1b\n]1337;CloneState".to_string() + &value,
            "\x1b\x07\x7f]1337;CloneState".to_string() + &value,
            "\x1b]\r1337;CloneState".to_string() + &value,
            "\x1b]1\n337;CloneState".to_string() + &value,
        ];
        for s in &taken {
            let seen = crate::osc::Scanner::default().scan(s.as_bytes());
            assert!(seen.iter().any(|(_, o)| matches!(o, crate::osc::Osc::Kv(k, _) if k == "CloneState")), "the scanner: {s:?}");
            assert_split_anywhere(format!("a{s}b").as_bytes(), b"ab");
        }
        for s in ["\x1b]1337;clonestate=1\x07", "\x1b]1337; CloneState=1\x07", "\x1b]1337;CloneState =1\x07", "\x1b]01337;CloneState=1\x07", "\x1b ]1337;CloneState=1\x07", "\u{9d}1337;CloneState=1\u{9c}", "]1337;CloneState=1\x07"] {
            let seen = crate::osc::Scanner::default().scan(s.as_bytes());
            assert!(!seen.iter().any(|(_, o)| matches!(o, crate::osc::Osc::Kv(k, _) if k == "CloneState")), "the scanner: {s:?}");
            assert_split_anywhere(s.as_bytes(), s.as_bytes());
        }
        // The 8-bit ST is no terminator: the string goes on to its BEL.
        assert_split_anywhere("a\x1b]1337;CloneState=1\u{9c}still\x07b".as_bytes(), b"ab");
    }

    /// A UTF-16 session's raw log holds two bytes a character.
    #[test]
    fn clone_state_report_in_utf16_is_dropped_whole() {
        let wide = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        for end in ["\x07", "\x1b\\"] {
            let stream = wide(&format!("a{}b", report(end)));
            assert_eq!(logged(Style::Raw, &[&stream]), wide("ab"));
        }
    }

    #[test]
    fn clone_state_report_that_never_ends_or_is_cancelled() {
        let open = report("");
        let flood = vec![b'A'; 3 << 20];
        assert_eq!(logged(Style::Raw, &[b"a", open.as_bytes(), &flood, b"\r\nmore"]), b"a");
        // CAN and SUB end it, and BEL does the same: what follows is logged.
        for end in ["\x18", "\x1a", "\x07"] {
            assert_split_anywhere(format!("a{open}{end}after").as_bytes(), b"aafter");
        }
        // A new ESC ends it and begins what follows.
        assert_split_anywhere(format!("a{open}\x1b[1mafter").as_bytes(), b"a\x1b[1mafter");
        assert_split_anywhere(format!("a{open}\x1b]0;t\x07after").as_bytes(), b"a\x1b]0;t\x07after");
        assert_split_anywhere(format!("a{open}{}after", report("\x07")).as_bytes(), b"aafter");
    }

    #[test]
    fn clone_state_filter_writes_a_partial_prefix_when_the_log_ends() {
        let held: &[u8] = b"x\x1b]1337;CloneStat";
        for end in 0..3 {
            let (sink, out) = vec_sink();
            let mut l = Logger::new(Style::Raw, sink, None, None, None);
            l.raw(held, 0.0);
            match end {
                0 => l.stop(),
                1 => l.close(Duration::ZERO),
                _ => drop(l),
            }
            assert_eq!(*out.lock().unwrap(), held, "end {end}");
        }
        // However long the ignored bytes, the report is still seen and nothing piles up.
        let long = format!("a\x1b]{}1337;CloneState={REPORT_STATE}\x07b", "\x00".repeat(100_000));
        let got = logged(Style::Raw, &[long.as_bytes()]);
        assert!(!String::from_utf8_lossy(&got).contains(REPORT_STATE) && got.ends_with(b"b"));
    }

    fn framer_head(id: usize, pid: usize) -> String {
        format!("\x1b]134;:%output {id} {pid} -1 0\x1b\\")
    }

    fn framer_end(id: usize) -> String {
        format!("\x1b]134;:%end {id}\x1b\\")
    }

    /// One conductor's output: its hook line, then `inner` in blocks.
    fn framed(inner: &str, pid: usize, size: usize) -> String {
        HOOK.to_string() + &blocks_of(inner, pid, size)
    }

    fn blocks_of(inner: &str, pid: usize, size: usize) -> String {
        inner.as_bytes().chunks(size).enumerate().map(|(i, c)| format!("{}{}{}", framer_head(i, pid), std::str::from_utf8(c).unwrap(), framer_end(i))).collect()
    }

    const HOOK: &str = "\x1bP2000pa b YWE= - Yg==\n";

    fn raw_in_reads(stream: &str) -> String {
        let chunks: Vec<&[u8]> = stream.as_bytes().chunks(4096).collect();
        String::from_utf8(logged(Style::Raw, &chunks)).unwrap()
    }

    fn long_report() -> String {
        format!("\x1b]1337;CloneState={REPORT_TOKEN}:{}:{}\x07", "b".repeat(32), "Q".repeat(6000))
    }

    /// The parser hooks `MAX_DEPTH` conductors under the first; one more is past the cap.
    #[test]
    fn clone_state_report_under_many_conductors_is_not_logged() {
        let most = crate::ssh_hook::MAX_DEPTH as usize + 1;
        for conductors in [4, 5, most - 1, most, most + 1] {
            let (mut report, mut plain) = (format!("a{}z", long_report()), format!("a\x1b]0;t\x07{}z", "w".repeat(6000)));
            for level in 0..conductors {
                report = framed(&report, level + 1, 4096);
                plain = framed(&plain, level + 1, 4096);
            }
            let got = raw_in_reads(&report);
            assert_eq!(got.matches('Q').count(), 0, "{conductors} conductors");
            assert!(got.contains('a') && got.contains('z'), "{conductors}");
            assert_eq!(raw_in_reads(&plain), plain, "control, {conductors} conductors");
        }
    }

    #[test]
    fn clone_state_report_after_blocks_that_never_end_is_not_logged() {
        let most = crate::ssh_hook::MAX_DEPTH as usize + 1;
        for stale in [4, most - 1, most, most + 1, 40] {
            // Headers of a running conductor that never end, each with the next's hook line.
            let open: String = (0..stale).map(|i| format!("{HOOK}{}", framer_head(100 + i, 100 + i))).collect();
            for between in ["", HOOK] {
                let report = format!("{open}{between}{}", framed(&format!("a{}z", long_report()), 42, 4096));
                let got = raw_in_reads(&report);
                assert_eq!(got.matches('Q').count(), 0, "{stale} open {between:?}");
                let plain = format!("{open}{between}{}", framed(&"w".repeat(6000), 42, 4096));
                assert_eq!(raw_in_reads(&plain), plain, "control, {stale} open");
            }
        }
    }

    #[test]
    fn a_cut_report_is_never_forgotten_for_other_processes() {
        let most = crate::ssh_hook::MAX_CHILDREN;
        // Each of `n` processes ends a block on a bare ESC, which may begin anything.
        let others = |n: usize, base: usize| (0..n).map(|i| format!("{}x\x1b{}", framer_head(base + i, base + i), framer_end(base + i))).collect::<String>();
        let first = format!("{}a\x1b]1337;CloneState={REPORT_TOKEN}:k:QQ{}", framer_head(1, 42), framer_end(1));
        let last = format!("{}QQQQ\x07z{}", framer_head(2, 42), framer_end(2));
        for n in [8, most - 1, most, most + 1] {
            // Opened before the others, and after the table is full of them.
            for stream in [format!("{HOOK}{first}{}{last}", others(n, 1000)), format!("{HOOK}{}{first}{}{last}", others(n, 1000), others(3, 5000))] {
                let got = raw_in_reads(&stream);
                assert_eq!(got.matches('Q').count(), 0, "{n} others");
                assert!(got.contains(&format!("z{}", framer_end(2))), "{n}");
            }
            let plain = format!("{HOOK}{}a{}{}{}b{}", framer_head(1, 42), framer_end(1), others(n, 1000), framer_head(2, 42), framer_end(2));
            assert_eq!(raw_in_reads(&plain), plain, "control, {n} others");
        }
    }

    /// A block's header ends a string left open outside the blocks, as the parser does.
    #[test]
    fn an_unfinished_report_does_not_swallow_what_follows_a_block() {
        let block = blocks_of("in", 42, 8);
        let got = raw_in_reads(&format!("{HOOK}\x1b]1337;CloneState=x{block}plain text")).replace(HOOK, "");
        assert_eq!(got, format!("{block}plain text"));
    }

    /// Each conductor's output begins with its hook line, which the next block out may cut.
    #[test]
    fn clone_state_report_under_nested_hook_lines_is_not_logged() {
        for conductors in 2..=3 {
            for size in 5..40 {
                let mut stream = format!("a{}z", report("\x07"));
                for level in 0..conductors {
                    let blocks: String = stream.as_bytes().chunks(size + 7 * level).enumerate().map(|(i, c)| {
                        let id = 100 * level + i;
                        format!("{}{}{}", framer_head(id, 40 + level), std::str::from_utf8(c).unwrap(), framer_end(id))
                    }).collect();
                    stream = format!("{HOOK}{blocks}");
                }
                let got = raw_in_reads(&stream);
                assert!(!got.contains("VUU1") && !got.contains("789a"), "{conductors} conductors, size {size}: {got:?}");
            }
        }
    }

    #[test]
    fn a_conductor_starting_or_ending_drops_blocks_left_open() {
        let (sink, _out) = vec_sink();
        let mut l = Logger::new(Style::Raw, sink, None, None, None);
        let open = format!("{}x{}y", framer_head(1, 42), framer_head(2, 43));
        // Headers where no conductor runs open nothing.
        l.raw(open.as_bytes(), 0.0);
        assert!(l.filter.block.is_none() && l.filter.inner.is_empty() && l.streams == 0);
        // A hook line in a running conductor's block is a nested conductor's: nothing is dropped.
        l.raw(HOOK.as_bytes(), 0.0);
        l.raw(open.as_bytes(), 0.0);
        l.raw(HOOK.as_bytes(), 0.0);
        assert!(l.filter.block.is_some() && l.streams > 0);
        // EndSSH for another conductor changes nothing; for this one it drops them.
        l.raw(b"\x1b]1337;EndSSH=other\x07", 0.0);
        assert!(l.filter.block.is_some());
        l.raw(b"\x1b]1337;EndSSH=b\x07", 0.0);
        assert!(l.filter.block.is_none() && l.filter.inner.is_empty() && l.streams == 0);
    }

    /// Files that leave the framing in a bad state, printed as they are.
    fn garbage_files() -> Vec<(&'static str, String)> {
        let open_report = "\x1b]1337;CloneState=x";
        let headers = |n: usize, hook: &str| (0..n).map(|i| format!("{hook}{}", framer_head(200 + i, 200 + i))).collect::<String>();
        let full = |hook: &str| {
            let filled: String = (0..crate::ssh_hook::MAX_CHILDREN).map(|i| format!("{}x\x1b{}", framer_head(1000 + i, 1000 + i), framer_end(1000 + i))).collect();
            format!("{hook}{filled}{}{open_report}{}", framer_head(1, 1), framer_head(2, 2))
        };
        let most = crate::ssh_hook::MAX_DEPTH as usize + 1;
        vec![
            ("9 headers", format!("{}{open_report}{}", headers(most, ""), framer_head(1, 1))),
            ("8 headers", format!("{}{open_report}{}", headers(most - 1, ""), framer_head(1, 1))),
            ("full table", full("")),
            ("9 headers, one hook line", format!("{HOOK}{}{open_report}{}", headers(most, ""), framer_head(1, 1))),
            ("9 headers, each hooked", format!("{}{open_report}{}", headers(most, HOOK), framer_head(1, 1))),
            ("12 headers, each hooked", format!("{}{HOOK}{open_report}{}", headers(12, HOOK), framer_head(1, 1))),
            ("8 headers, each hooked", format!("{}{open_report}{}", headers(most - 1, HOOK), framer_head(1, 1))),
            ("full table, hooked", full(HOOK)),
        ]
    }

    #[test]
    fn clone_state_report_after_a_printed_file_is_not_logged() {
        let prompts = "\x1b]133;A\x07$ \x1b]133;B\x07ls\r\nfile\r\n".repeat(50);
        for (name, file) in garbage_files() {
            // Ordinary prompts come out as they were.
            let got = raw_in_reads(&format!("{file}{prompts}"));
            assert!(got.ends_with(&prompts), "{name}: prompts lost");
            // The shell's own report, unframed, and from a login shell over SSH Integration.
            let framed_report = framed(&report("\x07"), 4242, 64);
            for (kind, later) in [("unframed", report("\x07")), ("framed", framed_report)] {
                let got = raw_in_reads(&format!("{file}{prompts}{later}{prompts}"));
                assert!(!got.contains("VUU1") && !got.contains("789a") && !got.contains("bbbb"), "{name}, {kind}: logged");
                assert!(got.ends_with(&prompts), "{name}, {kind}: what follows is lost");
            }
        }
    }

    /// Random streams, plain and framed, read in random pieces: no byte of a report's value
    /// (only `Q`s) is logged, and a stream without a report is logged as it came.
    #[test]
    fn clone_state_filter_over_random_streams() {
        const PIECES: &[&str] = &["a", " ", "\x1b", "\x1b", "]", "1337;", "CloneState", "=", "\\", "\x07", "\x18", "\n", "\0", "P", "[1m", "\u{e9}", "\x1b]0;t\x07", "\x1b]134;", "\x1b]134;:%end 9\x1b\\", "\x1b]1337;SetUserVar=a=Yg\x07"];
        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut below = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for case in 0..1500 {
            let with_report = case % 2 == 0;
            let mut stream = String::new();
            for _ in 0..below(16) {
                stream.push_str(PIECES[below(PIECES.len())]);
            }
            if with_report {
                // A report from a clean start, ended or not.
                stream.push_str("\x07\x1b]1337;CloneState=");
                stream.push_str(&"Q".repeat(1 + below(60)));
                stream.push_str(["\x07", "\x1b\\", "\x18", ""][below(4)]);
            }
            let conductors = below(3);
            for level in 0..conductors {
                let mut out = String::new();
                let (mut rest, mut id) = (stream.as_str(), 1000 * level);
                while !rest.is_empty() {
                    let mut at = (1 + below(40)).min(rest.len());
                    while !rest.is_char_boundary(at) {
                        at += 1;
                    }
                    id += 1;
                    out.push_str(&format!("{}{}{}", framer_head(id, 40 + level), &rest[..at], framer_end(id)));
                    rest = &rest[at..];
                }
                stream = format!("{HOOK}{out}");
            }
            // Sometimes a printed file comes first: headers, hook lines, `EndSSH`, open reports.
            if with_report && below(2) == 0 {
                let mut garbage = String::new();
                for i in 0..below(40) {
                    match below(8) {
                        0..=3 => garbage.push_str(&format!("{HOOK}{}", framer_head(5000 + i, 5000 + i))),
                        4 => garbage.push_str(&framer_head(6000 + i, 5000 + below(4))),
                        5 => garbage.push_str("\x1b]1337;CloneState=x"),
                        6 => garbage.push_str("\x1b]1337;EndSSH=b\x07"),
                        _ => garbage.push_str(&framer_end(5000 + below(i + 1))),
                    }
                }
                stream = garbage + &stream;
            }
            let (sink, got) = vec_sink();
            let mut l = Logger::new(Style::Raw, sink, None, None, None);
            let mut rest = stream.as_bytes();
            while !rest.is_empty() {
                let (read, after) = rest.split_at((1 + below(50)).min(rest.len()));
                l.raw(read, 0.0);
                rest = after;
            }
            l.stop();
            let got = got.lock().unwrap().clone();
            if with_report {
                assert!(!got.contains(&b'Q'), "case {case}: {stream:?}");
            } else {
                assert_eq!(String::from_utf8_lossy(&got), stream, "case {case}");
            }
        }
    }

    /// SSH Integration's raw log holds the framer's stream, which cuts a shell's report into
    /// `%output` blocks, with other blocks between them.
    #[test]
    fn clone_state_report_cut_into_framer_blocks_is_not_logged() {
        let head = |id: u32, pid: u32| format!("\x1b]134;:%output {id} {pid} -1 0\x1b\\");
        let end = |id: u32| format!("\x1b]134;:%end {id}\x1b\\");
        let other = format!("{}zz\x07{}\x1b]134;:%notif tty x\x1b\\", head(9, 77), end(9));
        for tail in ["\x07", "\x1b\\"] {
            let whole = format!("c{}d", report(tail));
            for at in 0..=whole.len() {
                let (a, b) = whole.split_at(at);
                let stream = format!("{HOOK}{}{a}{}{other}{}{b}{}", head(1, 42), end(1), head(2, 42), end(2));
                let got = String::from_utf8(logged(Style::Raw, &[stream.as_bytes()])).unwrap();
                assert!(!got.contains(&REPORT_TOKEN[..4]) && !got.contains(&REPORT_STATE[..4]), "cut at {at}: {got:?}");
                assert!(got.starts_with(&format!("{HOOK}{}", head(1, 42))) && got.ends_with(&end(2)) && got.contains(&other), "cut at {at}: {got:?}");
                // Past the key, exactly the report is gone.
                let key_end = 1 + "\x1b]1337;CloneState=".len();
                if at >= key_end && at <= whole.len() - 1 - tail.len() {
                    let want = format!("{HOOK}{}c{}{other}{}d{}", head(1, 42), end(1), head(2, 42), end(2));
                    assert_eq!(got, want, "cut at {at}");
                }
            }
        }
        // Many blocks, read in small pieces, and a conductor inside a conductor.
        let blocks = |inner: &str, pid: u32, size: usize| {
            HOOK.to_string() + &inner.as_bytes().chunks(size).enumerate().map(|(i, c)| format!("{}{}{}", head(i as u32, pid), std::str::from_utf8(c).unwrap(), end(i as u32))).collect::<String>()
        };
        let once = blocks(&format!("c{}d", report("\x07")), 42, 7);
        let twice = blocks(&once, 5, 11);
        let cut_everywhere = (1..24).map(|size| blocks(&blocks(&format!("c{}d", report("\x07")), 42, size), 5, 9));
        for stream in [once, twice].into_iter().chain(cut_everywhere) {
            for read in [1, 3, 4096] {
                let chunks: Vec<&[u8]> = stream.as_bytes().chunks(read).collect();
                let got = logged(Style::Raw, &chunks);
                let got = String::from_utf8(got).unwrap();
                assert!(!got.contains("789a") && !got.contains("VUU1"), "read {read}: {got:?}");
                assert!(got.ends_with("\x1b\\"), "read {read}");
            }
        }
        // Without a report, framed output is logged as it came.
        let plain = blocks("hello \x1b]0;t\x07 world\x1b", 42, 5) + "\x1b]134;:%end 9\x1b\\\x1b]134;:%output bad\x07";
        assert_split_anywhere(plain.as_bytes(), plain.as_bytes());
        for size in 1..12 {
            let inner = blocks("x\x1b[1m\x1b]1337;SetUserVar=a=Yg\x07\x1b]13\x1b", 42, size);
            for stream in [inner.clone(), blocks(&inner, 5, size + 3)] {
                for read in [1, 2, 7, 4096] {
                    let chunks: Vec<&[u8]> = stream.as_bytes().chunks(read).collect();
                    assert_eq!(String::from_utf8(logged(Style::Raw, &chunks)).unwrap(), stream, "size {size} read {read}");
                }
            }
        }
    }
}


