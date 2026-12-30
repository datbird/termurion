//! Finds the OSC sequences alacritty does not handle (133 prompt marks, 7 location,
//! 1337 key=value) in the pty output, and where each one ends, so the screen can act
//! on it at the exact cursor position. The bytes still go to alacritty unchanged.

/// The longest payload kept. Longer ones (an inline image, say) are not ours and are dropped.
const LIMIT: usize = 64 * 1024;

/// OSC 72 bodies: a MIME list may pass 64 KiB (to be refused), a chunk is 4 KiB.
const DND_LIMIT: usize = 128 * 1024;

/// OSC 1337 files (inline images, downloads) may be this large.
const FILE_LIMIT: usize = 512 << 20;

/// iTerm2 caps any other OSC at 1 MiB, cutting it there (OSC 52 keeps what fits).
const OSC_CAP: usize = 1 << 20;

fn limit_for(buf: &[u8]) -> usize {
    if [b"1337;File=".as_slice(), b"1337;MultipartFile=", b"1337;FilePart=", b"1337;Copy="].iter().any(|p| buf.starts_with(p)) {
        FILE_LIMIT
    } else if buf.starts_with(b"52;") {
        OSC_CAP
    } else if buf.starts_with(b"72;") {
        // A registration list over 64 KiB must reach the controller to be answered EFBIG.
        DND_LIMIT
    } else {
        LIMIT
    }
}

/// Payloads cut at their cap instead of dropped.
fn cut_at_cap(buf: &[u8]) -> bool {
    buf.starts_with(b"52;")
}

/// The start of a Clone Session report, the value of which is secret.
const CLONE_REPORT: &[u8] = b"1337;CloneState=";

/// OSC payload prefixes Termurion acts on.
const WANTED: [&[u8]; 9] = [b"133;", b"7;", b"1337;", b"52;", b"21337;", b"9;", b"72;", b"22;", b"7501;"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    Initial,
    Secondary,
    Continuation,
    Right,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Osc {
    /// 133;A, N (fresh line), or P (no fresh line).
    Prompt { kind: PromptKind, aid: Option<String>, fresh_line: bool },
    /// 133;B: the prompt ended; the command starts at the cursor.
    CommandStart,
    /// 133;C: the command was entered; output starts.
    OutputStart,
    /// 133;D: the command finished.
    CommandEnd { code: Option<i32>, aid: Option<String> },
    /// OSC 7: a file:// URL with the user, host, and directory.
    Location(String),
    /// OSC 1337 key=value.
    Kv(String, String),
    /// A sixel image: the DCS body after `q`.
    Sixel(Vec<u8>),
    /// A kitty graphics command: the APC body after `G`.
    Kitty(Vec<u8>),
    /// OSC 21337: tab status fields.
    TabStatus(String),
    /// OSC 22: the X11 cursor name the program wants over its pane (empty puts the default back).
    Pointer(String),
    /// OSC 52: the payload after `52;`.
    Clipboard(Vec<u8>),
    /// A report request alacritty does not answer.
    Query(crate::reports::Query),
    /// `DCS = 1 s` (true) or `DCS = 2 s`: synchronized output begins or ends.
    Sync(bool),
    /// OSC 9: a notification's text.
    Notify(String),
    /// OSC 9;4: a progress bar (its state and value).
    Progress(Option<String>),
    /// A sequence a setting may drop or rewrite (milestone 13o).
    Held(crate::emu::Held),
    /// OSC 72: the kitty drag-and-drop protocol, everything after `72;` (13o Task 9).
    KittyDnd(Vec<u8>),
    /// OSC 7501: program status protocol report (or `?` capability query).
    ProgramStatus(String),
    /// DECSTR (`CSI ! p`) or DECSCL (`CSI Ps " p`): the parser may have soft reset, and the
    /// screen resets its own share (`softReset`) when it did.
    SoftReset,
}

use alacritty_terminal::vte::{self, Params, Perform, State as VState};

/// A control sequence as the parser finished it: the first value of each parameter group (what
/// alacritty reads), the marker and intermediate bytes in order, the parser's ignore flag, and the
/// final byte.
struct Csi {
    vals: Vec<u16>,
    inters: Vec<u8>,
    ignore: bool,
    fin: u8,
}

/// A DCS string's header as the parser hooked it.
struct Hook {
    vals: Vec<u16>,
    inters: Vec<u8>,
    ignore: bool,
    action: u8,
}

/// What one byte did in the parser. The scanner runs its own `vte::Parser` (the very state machine
/// that runs the screen) over the same bytes and records only what it needs, so it can never
/// disagree with it about where a sequence starts or ends (milestone 13o, B1).
#[derive(Default)]
struct Tap {
    csi: Option<Csi>,
    hook: Option<Hook>,
    unhook: bool,
    osc_end: bool,
    enq: bool,
}

fn firsts(params: &Params) -> Vec<u16> {
    params.iter().map(|g| g.first().copied().unwrap_or(0)).collect()
}

impl Perform for Tap {
    fn execute(&mut self, byte: u8) {
        if byte == 0x05 {
            self.enq = true;
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        self.csi = Some(Csi { vals: firsts(params), inters: intermediates.to_vec(), ignore, fin: action as u8 });
    }

    fn hook(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        self.hook = Some(Hook { vals: firsts(params), inters: intermediates.to_vec(), ignore, action: action as u8 });
    }

    fn unhook(&mut self) {
        self.unhook = true;
    }

    fn osc_dispatch(&mut self, _params: &[&[u8]], _bell_terminated: bool) {
        self.osc_end = true;
    }
}

impl Csi {
    /// The held sequence this control sequence is, if any, read exactly as alacritty reads it.
    fn held(&self, cup_armed: bool) -> Option<Osc> {
        use crate::emu::Held;
        if self.ignore {
            return None;
        }
        let vals = &self.vals[..];
        let first = vals.first().copied().unwrap_or(0);
        let held = match (self.inters.as_slice(), self.fin) {
            ([], b'b') => Held::Rep(first),
            ([], b'J') if first == 3 => Held::ClearHistory,
            ([b'?'], b'h' | b'l') if vals.iter().any(|v| matches!(v, 47 | 1047 | 1048 | 1049)) => {
                Held::AltScreen { params: vals.to_vec(), set: self.fin == b'h' }
            }
            ([], b't') if matches!(first, 20 | 21) => Held::TitleReport(first as u8),
            ([], b't') if first == 14 => Held::WinPixelSize,
            ([], b'i') => Held::Print(first),
            ([], b'H' | b'f') if cup_armed => Held::Cup { params: vals.to_vec(), fin: self.fin },
            ([b'*'], b'y') => Held::Decrqcra(vals.to_vec()),
            _ => return None,
        };
        Some(Osc::Held(held))
    }

    /// DECSTR or DECSCL, both a soft reset in iTerm2 (`softReset`, `executeSetConformanceLevel:`).
    fn soft_reset(&self) -> Option<Osc> {
        (!self.ignore && self.fin == b'p' && matches!(self.inters.as_slice(), [b'!'] | [b'"'])).then_some(Osc::SoftReset)
    }

    /// The query this control sequence asks, if Termurion answers it.
    fn query(&self) -> Option<Osc> {
        use crate::reports::Query;
        if self.ignore {
            return None;
        }
        Some(Osc::Query(match (self.inters.as_slice(), self.vals.as_slice(), self.fin) {
            ([b'>'], [0], b'q') => Query::XtVersion,
            ([], [1337], b'n') => Query::ITerm2Version,
            ([], vals, b't') if vals.first() == Some(&16) => Query::CellSizePixels,
            ([b'?'], [996], b'n') => Query::ColorScheme,
            ([b'?'], [2031], b'h') => Query::ColorSchemeReports(true),
            ([b'?'], [2031], b'l') => Query::ColorSchemeReports(false),
            ([b'#'], vals, b'|') => Query::XtReportSgr(vals.to_vec()),
            _ => return None,
        }))
    }
}

/// The event a finished DCS string stands for.
fn dcs_event(hook: &Hook, body: Vec<u8>) -> Option<Osc> {
    use crate::reports::Query;
    if hook.ignore {
        return None;
    }
    match (hook.inters.as_slice(), hook.vals.as_slice(), hook.action) {
        ([b'='], [1], b's') if body.is_empty() => Some(Osc::Sync(true)),
        ([b'='], [2], b's') if body.is_empty() => Some(Osc::Sync(false)),
        ([b'$'], _, b'q') => Some(Osc::Query(Query::Decrqss(body))),
        ([b'+'], _, b'q') => Some(Osc::Query(Query::XtGetTcap(body))),
        ([b'+'], _, b'Q') => Some(Osc::Query(Query::XtGetXres(body))),
        ([], _, b'q') => Some(Osc::Sixel(body)),
        _ => None,
    }
}

/// A DCS string kept up to this size (a large sixel image).
const DCS_LIMIT: usize = 64 << 20;

/// The most bytes of an APC string that are kept (kitty's own limit). A longer one is dropped:
/// the byte that would take it past the limit, and everything after, is read as output.
const APC_LIMIT: usize = 1 << 20;

/// A DECRQSS (`DCS $ q`) or XTGETTCAP (`DCS + q`) request is a few names: past this it is
/// dropped, not buffered (13o pre-flight P9).
const QUERY_LIMIT: usize = 4096;

/// How much of a DCS string is kept: a query's few names, or an image.
fn dcs_limit(hook: &Hook) -> usize {
    match (hook.inters.as_slice(), hook.action) {
        ([b'$'], b'q') | ([b'+'], b'q' | b'Q') => QUERY_LIMIT,
        _ => DCS_LIMIT,
    }
}

/// The payload of an OSC string being read.
const FRAMER_HDRS: [&[u8]; 7] = [
    b"134;:%output",
    b"134;:%autopoll",
    b"134;:%end",
    b"134;:%notif",
    b"134;:%terminate",
    b"134;:%ping",
    b"134;:%it2",
];

struct OscBuf {
    /// The string was a Clone Session report when its bytes were let go.
    report: bool,
    buf: Vec<u8>,
    keep: bool,
    cut: bool,
    len: usize,
    swallow: bool,
    framer_hdr: [u8; 16],
    framer_len: u8,
    framer_done: bool,
    framer_matched: bool,
}

impl OscBuf {
    fn new() -> Self {
        Self {
            report: false,
            buf: Vec::new(),
            keep: true,
            cut: false,
            len: 0,
            swallow: false,
            framer_hdr: [0; 16],
            framer_len: 0,
            framer_done: false,
            framer_matched: false,
        }
    }

    fn feed_framer(&mut self, b: u8) {
        if self.framer_done || self.framer_matched {
            return;
        }
        let len = self.framer_len as usize;
        if b == b' ' {
            if FRAMER_HDRS.iter().any(|h| *h == &self.framer_hdr[..len]) {
                self.framer_matched = true;
            } else {
                self.framer_done = true;
            }
            return;
        }
        if len >= self.framer_hdr.len() {
            self.framer_done = true;
            return;
        }
        self.framer_hdr[len] = b;
        self.framer_len += 1;
        let next = &self.framer_hdr[..self.framer_len as usize];
        if !FRAMER_HDRS.iter().any(|h| h.starts_with(next)) {
            self.framer_done = true;
        }
    }

    fn matches_framer_at_eol(&self) -> bool {
        self.framer_matched
            || (!self.framer_done
                && FRAMER_HDRS.iter().any(|h| *h == &self.framer_hdr[..self.framer_len as usize]))
    }
}

fn osc_stop(string: &Str) -> &'static [u8] {
    if matches!(string, Str::Osc(o) if !o.framer_done) {
        &[0x07, 0x18, 0x1a, 0x1b, b'\r', b'\n']
    } else {
        &[0x07, 0x18, 0x1a, 0x1b]
    }
}

/// The string the parser is inside, if any.
#[derive(Default)]
enum Str {
    #[default]
    None,
    Osc(OscBuf),
    /// `ESC X` (SOS) or `ESC ^` (PM): a string to ST that ignores everything, ENQ included.
    Sos,
    /// `ESC P`: a DCS string (sixel images are kept).
    Dcs { buf: Vec<u8>, hook: Hook, over: bool },
    /// `ESC _`: an APC string (kitty graphics commands are kept).
    Apc { buf: Vec<u8>, esc: ApcEsc },
}

/// Whether an ESC at the end of the last read, inside an APC string, waits for the byte that
/// shows what it is. The emulator was not given it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ApcEsc {
    No,
    Held,
}

/// An event that waits for the `\` of its string terminator.
struct Deferred {
    ev: Osc,
    began: usize,
}

pub struct Scanner {
    parser: vte::Parser,
    tap: Tap,
    string: Str,
    /// Where the string being read began in the current read (0 when in an earlier one).
    sbegan: usize,
    deferred: Option<Deferred>,
    /// After a scan: where an unfinished escape sequence began in those bytes (0 when it
    /// began in an earlier read), or None when the bytes ended between sequences.
    pub pending: Option<usize>,
    /// Report `CSI Pl;Pc H` and `f` as held cursor moves (armed by the screen while a command
    /// runs, milestone 13o Task 4).
    pub cup_armed: bool,
    /// Step over whole SGR sequences without the parser (off is the tests' oracle).
    pub fast_sgr: bool,
    /// Chunks `scan_spans` skipped whole (tests only).
    #[cfg(test)]
    skips: usize,
}

impl Default for Scanner {
    fn default() -> Self {
        Scanner {
            parser: vte::Parser::default(),
            tap: Tap::default(),
            string: Str::None,
            sbegan: 0,
            deferred: None,
            pending: None,
            cup_armed: false,
            fast_sgr: true,
            #[cfg(test)]
            skips: 0,
        }
    }
}

fn could_be_wanted(buf: &[u8]) -> bool {
    WANTED.iter().any(|w| buf.starts_with(w) || w.starts_with(buf))
}

/// How many bytes at the front of `bytes` the parser can take in one step while it is between
/// sequences: all up to the first ESC or ENQ, the only bytes that begin something the scanner
/// reports (every other byte is text or a control the parser acts on by itself).
fn ground_run(bytes: &[u8]) -> usize {
    memchr::memchr2(0x1b, 0x05, bytes).unwrap_or(bytes.len())
}

/// The bytes that end a run inside a DCS: 0x9C only where C1 controls are recognized.
fn dcs_stop(parser: &vte::Parser) -> &'static [u8] {
    if parser.c1_controls() { &[0x18, 0x1a, 0x1b, 0x9c] } else { &[0x18, 0x1a, 0x1b] }
}

/// How many bytes at the front of `bytes` are ASCII (below 0x80).
fn ascii_prefix(bytes: &[u8]) -> usize {
    const HIGH: u128 = u128::from_ne_bytes([0x80; 16]);
    let mut at = 0;
    while let Some(block) = bytes.get(at..at + 16) {
        if u128::from_ne_bytes(block.try_into().unwrap()) & HIGH != 0 {
            break;
        }
        at += 16;
    }
    at + bytes[at..].iter().take_while(|b| **b < 0x80).count()
}

/// The length of the whole SGR sequence (`ESC [`, digits, `;` and `:`, then `m`) that `bytes`
/// starts with. None for anything else: a marker or an intermediate, or a sequence cut short.
pub(crate) fn sgr_run(bytes: &[u8]) -> Option<usize> {
    if !bytes.starts_with(b"\x1b[") {
        return None;
    }
    let n = 2 + csi_param_run(&bytes[2..]);
    (bytes.get(n) == Some(&b'm')).then_some(n + 1)
}

/// How many bytes at the front of `bytes` are the digits, `;` and `:` of a control sequence's
/// parameters: they only add to the parameters, whatever state the parser is in.
fn csi_param_run(bytes: &[u8]) -> usize {
    bytes.iter().take_while(|b| (0x30..=0x3b).contains(*b)).count()
}

impl Scanner {
    /// What was read of an escape or OSC string that is still open and may be a Clone Session
    /// report, for a log that starts now: the log filter takes it from here. Empty otherwise.
    pub fn open_report(&self) -> Vec<u8> {
        match (self.parser.state(), &self.string) {
            (VState::Escape, _) => b"\x1b".to_vec(),
            (VState::OscString, Str::Osc(o)) if o.report || o.buf.starts_with(CLONE_REPORT) => [b"\x1b]", CLONE_REPORT].concat(),
            (VState::OscString, Str::Osc(o)) if o.keep => [b"\x1b]", &o.buf[..o.buf.len().min(CLONE_REPORT.len())]].concat(),
            _ => Vec::new(),
        }
    }

    /// Whether an OSC 1337 `File` or `MultipartFile` string is open and still being read: the
    /// terminal is receiving a file (`terminalReceivingFile`, `VT100Terminal.m:4071`).
    pub fn receiving_file(&self) -> bool {
        matches!(&self.string, Str::Osc(o) if o.keep && !o.swallow && (o.buf.starts_with(b"1337;File=") || o.buf.starts_with(b"1337;MultipartFile=")))
    }

    /// Stops reading the open file string: the rest of it up to its terminator is dropped, and
    /// no download follows (`stopReceivingFile`). False when none is open.
    pub fn abort_file(&mut self) -> bool {
        if !self.receiving_file() {
            return false;
        }
        if let Str::Osc(o) = &mut self.string {
            o.swallow = true;
            o.buf.clear();
        }
        true
    }

    /// Back between sequences, as after Termurion wrote an ESC of its own that cancelled the one
    /// the program left open. The armed state stays.
    pub fn restart(&mut self) {
        let c1 = self.parser.c1_controls();
        *self = Scanner { cup_armed: self.cup_armed, fast_sgr: self.fast_sgr, ..Scanner::default() };
        self.set_c1_controls(c1);
    }

    /// As the screen's parser is set (`vte::Parser::set_c1_controls`).
    pub fn set_c1_controls(&mut self, on: bool) {
        self.parser.set_c1_controls(on);
    }

    pub fn c1_controls(&self) -> bool {
        self.parser.c1_controls()
    }

    /// The events in `bytes`, each with the offset just past its terminator.
    pub fn scan(&mut self, bytes: &[u8]) -> Vec<(usize, Osc)> {
        self.scan_spans(bytes).into_iter().map(|(_, end, osc)| (end, osc)).collect()
    }

    /// Whether `bytes` cannot make an event: the parser is between sequences with nothing open,
    /// no cursor move is armed, and the bytes hold no ENQ and no ESC except the start of a whole
    /// SGR after a text byte. (C1 bytes only reach the tap as `execute`, which looks for ENQ alone.)
    fn nothing_to_report(&self, bytes: &[u8]) -> bool {
        if !self.fast_sgr
            || self.cup_armed
            || self.deferred.is_some()
            || !matches!(self.string, Str::None)
            || self.parser.state() != VState::Ground
        {
            return false;
        }
        let mut at = 0;
        while let Some(p) = memchr::memchr2(0x1b, 0x05, &bytes[at..]) {
            let i = at + p;
            if bytes[i] != 0x1b || i == 0 || bytes[i - 1] >= 0x80 {
                return false;
            }
            match sgr_run(&bytes[i..]) {
                Some(n) => at = i + n,
                None => return false,
            }
        }
        true
    }

    /// The events in `bytes`, each with where its sequence began and the offset just past
    /// its terminator.
    pub fn scan_spans(&mut self, bytes: &[u8]) -> Vec<(usize, usize, Osc)> {
        if self.nothing_to_report(bytes) {
            // The parser still sees the last text byte (and any half character after it), so a
            // character cut across two reads is read as the walk would read it.
            let from = bytes.iter().rposition(|b| *b < 0x80).unwrap_or(0);
            self.parser.advance(&mut self.tap, &bytes[from..]);
            self.pending = None;
            self.sbegan = 0;
            #[cfg(test)]
            {
                self.skips += 1;
            }
            return Vec::new();
        }
        let mut out = Vec::new();
        // Where the escape sequence being read began (0 when it began in an earlier read).
        let mut began = 0;
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(d) = self.deferred.take()
                && b == b'\\' {
                    out.push((d.began, i + 1, d.ev));
                }
            let mut before = self.parser.state();
            if before == VState::SosPmApcString && matches!(self.string, Str::Apc { .. }) {
                i += self.apc_step(bytes, i, &mut began, &mut out);
                continue;
            }
            // Runs the parser would only buffer or print are taken at once; the parser sees the
            // byte that ends them, so it never holds a string's text.
            let stop: &[u8] = match before {
                VState::Ground => {
                    let run = ground_run(&bytes[i..]);
                    if run > 0 {
                        let text = ascii_prefix(&bytes[i..i + run]);
                        let taken = if text > 0 {
                            // ASCII leaves the parser between sequences and reaches the tap only as
                            // ENQ, which is not in this run. The parser is given its first byte, which
                            // ends a character half held from the last read, and not the rest.
                            self.parser.advance(&mut self.tap, &bytes[i..=i]);
                            text
                        } else {
                            let wide = bytes[i..i + run].iter().take_while(|b| **b >= 0x80).count();
                            self.parser.advance(&mut self.tap, &bytes[i..i + wide]);
                            wide
                        };
                        i += taken;
                        continue;
                    }
                    &[]
                }
                VState::CsiEntry | VState::CsiParam => {
                    let n = csi_param_run(&bytes[i..]);
                    if n > 0 {
                        self.parser.advance(&mut self.tap, &bytes[i..i + n]);
                        i += n;
                        continue;
                    }
                    &[]
                }
                VState::OscString => osc_stop(&self.string),
                VState::DcsPassthrough => dcs_stop(&self.parser),
                VState::SosPmApcString => &[0x18, 0x1a, 0x1b],
                _ => &[],
            };
            if !stop.is_empty() {
                let n = bytes[i..].iter().position(|c| stop.contains(c)).unwrap_or(bytes.len() - i);
                if n > 0 {
                    self.string_run(i, &bytes[i..i + n], &mut out);
                    i += n;
                    if before == VState::DcsPassthrough && self.parser.c1_controls() {
                        // The parser needs the lead byte of a 0x9C that may come next.
                        self.parser.advance(&mut self.tap, &bytes[i - 1..i]);
                    }
                    continue;
                }
            }
            if before == VState::OscString && (b == b'\r' || b == b'\n') {
                before = self.maybe_cancel_cut_framer(before, i, &mut out);
            }
            if b == 0x1b {
                began = i;
                // A whole SGR leaves the parser between sequences and is never an event (no held
                // or query arm ends in `m` without an intermediate). After an ASCII byte no half
                // character can be held, so the parser needs none of it.
                if self.fast_sgr && before == VState::Ground && i > 0 && bytes[i - 1] < 0x80
                    && let Some(n) = sgr_run(&bytes[i..]) {
                        i += n;
                        continue;
                    }
            }
            self.parser.advance(&mut self.tap, &bytes[i..=i]);
            let after = self.parser.state();
            self.react(before, after, b, i, began, &mut out);
            i += 1;
        }
        self.pending = (self.parser.state() != VState::Ground).then_some(began);
        self.sbegan = 0;
        if let Some(d) = &mut self.deferred {
            d.began = 0;
        }
        out
    }

    /// What the byte at `i` did in the parser.
    fn react(&mut self, before: VState, after: VState, b: u8, i: usize, began: usize, out: &mut Vec<(usize, usize, Osc)>) {
        let tap = std::mem::take(&mut self.tap);
        if let Some(csi) = &tap.csi
            && let Some(ev) = csi.held(self.cup_armed).or_else(|| csi.query()).or_else(|| csi.soft_reset()) {
                out.push((began, i + 1, ev));
            }
        if tap.enq && before == VState::Ground {
            out.push((i, i + 1, Osc::Held(crate::emu::Held::Enq)));
        }
        if before == VState::OscString && after != VState::OscString {
            self.end_osc(b, i, out);
        }
        if tap.unhook {
            self.end_dcs(b, i, out);
        } else if b == 0x9c && before == VState::DcsPassthrough {
            // A 0x9C that ended nothing is payload, fed alone past the run.
            self.string_run(i, &[b], out);
        }
        if before == VState::SosPmApcString && after != VState::SosPmApcString {
            self.end_apc(b);
        }
        if after == VState::OscString && before != VState::OscString {
            self.string = Str::Osc(OscBuf::new());
            self.sbegan = began;
        }
        if let Some(hook) = tap.hook {
            self.string = Str::Dcs { buf: Vec::new(), hook, over: false };
            self.sbegan = began;
        }
        if after == VState::SosPmApcString && before != VState::SosPmApcString {
            self.string = if b == b'_' {
                // The emulator behind does not read an APC string (it would end it at ESC `]`
                // and run an OSC): it leaves it here, and the bytes of the string are dropped.
                out.push((began, i + 1, Osc::Held(crate::emu::Held::CancelApc)));
                Str::Apc { buf: Vec::new(), esc: ApcEsc::No }
            } else {
                Str::Sos
            };
            self.sbegan = began;
        }
    }

    fn maybe_cancel_cut_framer(&mut self, before: VState, i: usize, out: &mut Vec<(usize, usize, Osc)>) -> VState {
        if let Str::Osc(o) = &mut self.string {
            if o.matches_framer_at_eol() {
                self.parser.advance(&mut self.tap, &[0x18]);
                self.tap = Tap::default();
                self.string = Str::None;
                out.push((i, i, Osc::Held(crate::emu::Held::CancelString)));
                return self.parser.state();
            }
            o.framer_done = true;
        }
        before
    }

    /// The parser ended an OSC string at the byte `b`.
    fn end_osc(&mut self, b: u8, i: usize, out: &mut Vec<(usize, usize, Osc)>) {
        let Str::Osc(o) = std::mem::take(&mut self.string) else { return };
        if o.swallow {
            // Cancelled at the cap: the rest was dropped up to its terminator, and a BEL with it.
            if b == 0x07 {
                out.push((i, i + 1, Osc::Held(crate::emu::Held::Drop)));
            }
            return;
        }
        if !o.keep {
            return;
        }
        let Some(ev) = finish(&o.buf) else { return };
        match b {
            0x07 => out.push((self.sbegan, i + 1, ev)),
            0x1b => self.deferred = Some(Deferred { ev, began: self.sbegan }),
            _ => {}
        }
    }

    /// The parser ended a DCS string at the byte `b`.
    fn end_dcs(&mut self, b: u8, i: usize, out: &mut Vec<(usize, usize, Osc)>) {
        let Str::Dcs { mut buf, hook, over } = std::mem::take(&mut self.string) else { return };
        // The terminator was C2 9C: its first half was taken as payload.
        if b == 0x9c && buf.last() == Some(&0xc2) {
            buf.pop();
        }
        // A query past the cap is answered as an invalid one (an error reply), not dropped.
        let buf = match (over, dcs_limit(&hook) == QUERY_LIMIT) {
            (true, true) => b"zz".to_vec(),
            (true, false) => return,
            _ => buf,
        };
        let Some(ev) = dcs_event(&hook, buf) else { return };
        match b {
            0x9c => out.push((self.sbegan, i + 1, ev)),
            0x1b => self.deferred = Some(Deferred { ev, began: self.sbegan }),
            _ => {}
        }
    }

    /// One step inside an APC string, which ends only at ESC `\\` or BEL (as kitty reads it): ESC `]`
    /// and every byte of 0x80 or more are data. Returns how many bytes it took; 0 means the
    /// string is over and the byte at `i` is read again from the ground (or escape) state.
    /// Leaves the parser out of the string whenever the string ends. The emulator never sees the
    /// string: what the string takes is dropped, and what is given back (the byte past the limit
    /// and the rest, an ESC that begins something else, CAN and SUB) is fed as output.
    fn apc_step(&mut self, bytes: &[u8], i: usize, began: &mut usize, out: &mut Vec<(usize, usize, Osc)>) -> usize {
        use crate::emu::Held;
        let b = bytes[i];
        let Str::Apc { buf, esc } = &mut self.string else { return 0 };
        let held = *esc == ApcEsc::Held;
        if b == 0x1b || held {
            // The ESC and the byte after it are read together.
            let next = if held { i } else { i + 1 };
            let Some(&c) = bytes.get(next) else {
                // The read ends after the ESC: it is kept back until the next read shows what it is.
                out.push((i, i + 1, Osc::Held(Held::Drop)));
                *esc = ApcEsc::Held;
                return 1;
            };
            let taken = next + 1 - i;
            *esc = ApcEsc::No;
            if c == b'\\' || (c == b']' && buf.len() + 2 <= APC_LIMIT) {
                out.push((i, i + taken, Osc::Held(Held::Drop)));
                if c == b']' {
                    buf.extend_from_slice(b"\x1b]");
                    return taken;
                }
                let body = buf.strip_prefix(b"G").map(<[u8]>::to_vec);
                self.leave_apc(&[0x1b, b'\\']);
                if let Some(body) = body {
                    out.push((self.sbegan, i + taken, Osc::Kitty(body)));
                }
                return taken;
            }
            // ESC `]` that would pass the limit (given back as a pair), or an ESC that begins
            // something else: the string is dropped and the ESC starts afresh.
            if held {
                out.push((i, i, Osc::Held(Held::Esc)));
                self.leave_apc(&[0x1b]);
                *began = 0;
                return 0;
            }
            self.leave_apc(&[0x1b]);
            *began = i;
            return 1;
        }
        match b {
            0x07 => {
                let body = buf.strip_prefix(b"G").map(<[u8]>::to_vec);
                self.leave_apc(&[0x18]);
                out.push((i, i + 1, Osc::Held(Held::Drop)));
                if let Some(body) = body {
                    out.push((self.sbegan, i + 1, Osc::Kitty(body)));
                }
                1
            }
            0x18 | 0x1a => {
                self.leave_apc(&[b]);
                1
            }
            _ => {
                let rest = &bytes[i..];
                // memchr has no four-byte search: the first of BEL, CAN, ESC, then SUB before it.
                let end = memchr::memchr3(0x07, 0x18, 0x1b, rest).unwrap_or(rest.len());
                let run = memchr::memchr(0x1a, &rest[..end]).unwrap_or(end);
                let room = APC_LIMIT - buf.len();
                if run <= room {
                    buf.extend_from_slice(&rest[..run]);
                    out.push((i, i + run, Osc::Held(Held::Drop)));
                    return run;
                }
                // The byte that would pass the limit and the rest are output.
                if room > 0 {
                    out.push((i, i + room, Osc::Held(Held::Drop)));
                }
                self.leave_apc(&[0x18]);
                room
            }
        }
    }

    /// Drops the APC string and takes the parser out of it with `feed`.
    fn leave_apc(&mut self, feed: &[u8]) {
        self.string = Str::None;
        self.parser.advance(&mut self.tap, &[0x18]);
        if feed != [0x18] {
            self.parser.advance(&mut self.tap, feed);
        }
        self.tap = Tap::default();
    }

    /// The parser ended an SOS or PM string.
    fn end_apc(&mut self, _b: u8) {
        self.string = Str::None;
    }

    /// Bytes inside the string the parser is in, up to (not including) its terminator.
    fn string_run(&mut self, base: usize, run: &[u8], out: &mut Vec<(usize, usize, Osc)>) {
        match &mut self.string {
            Str::Osc(o) => {
                if o.swallow {
                    out.push((base, base + run.len(), Osc::Held(crate::emu::Held::Drop)));
                    return;
                }
                let mut p = 0;
                while p < run.len() {
                    if !o.keep {
                        if !o.framer_done && !o.framer_matched {
                            o.feed_framer(run[p]);
                            if !o.framer_done && !o.framer_matched {
                                o.len += 1;
                                p += 1;
                                continue;
                            }
                        }
                        // Not ours: skipped, but counted, so a string past the cap is cut (vte
                        // would buffer all of it).
                        let n = run.len() - p;
                        if o.len + n > OSC_CAP {
                            let k = base + p + OSC_CAP.saturating_sub(o.len);
                            out.push((k, k + 1, Osc::Held(crate::emu::Held::CancelString)));
                            o.swallow = true;
                            if k + 1 < base + run.len() {
                                out.push((k + 1, base + run.len(), Osc::Held(crate::emu::Held::Drop)));
                            }
                        } else {
                            o.len += n;
                        }
                        return;
                    }
                    if o.buf.len() >= 24 || o.cut {
                        // The prefix is known: take the whole run at once (a large inline image
                        // streams by).
                        o.len += run.len() - p;
                        if o.cut {
                            // An OSC 52 string past its cut: the rest is not fed (vte would
                            // buffer all of it); its terminator still ends the string.
                            out.push((base + p, base + run.len(), Osc::Held(crate::emu::Held::Drop)));
                            return;
                        }
                        let before = o.buf.len();
                        o.buf.extend_from_slice(&run[p..]);
                        let limit = limit_for(&o.buf);
                        if o.buf.len() > limit {
                            if cut_at_cap(&o.buf) {
                                o.buf.truncate(limit);
                                o.cut = true;
                                // What fits is fed; the rest of this run is not.
                                let k = base + p + limit.saturating_sub(before);
                                if k < base + run.len() {
                                    out.push((k, base + run.len(), Osc::Held(crate::emu::Held::Drop)));
                                }
                            } else {
                                o.keep = false;
                                o.report |= o.buf.starts_with(CLONE_REPORT);
                                o.buf.clear();
                            }
                        }
                        return;
                    }
                    o.len += 1;
                    o.feed_framer(run[p]);
                    o.buf.push(run[p]);
                    if o.buf.len() > limit_for(&o.buf) || !could_be_wanted(&o.buf) {
                        o.keep = false;
                        o.buf.clear();
                    }
                    p += 1;
                }
            }
            Str::Dcs { buf, over, hook } => {
                if *over {
                    return;
                }
                let limit = dcs_limit(hook);
                // The parser passes on every byte but DEL (and, in a C1 session, C1 controls,
                // which are kept here and end nothing).
                let n = run.iter().filter(|c| **c != 0x7f).count();
                if buf.len() + n <= limit {
                    buf.extend(run.iter().copied().filter(|c| *c != 0x7f));
                } else {
                    buf.clear();
                    *over = true;
                }
            }
            Str::Apc { .. } | Str::Sos | Str::None => {}
        }
    }
}

fn finish(buf: &[u8]) -> Option<Osc> {
    if !WANTED.iter().any(|w| buf.starts_with(w)) {
        return None;
    }
    parse(&String::from_utf8_lossy(buf))
}

fn arg<'a>(args: &[&'a str], key: &str) -> Option<&'a str> {
    args.iter().find_map(|a| a.strip_prefix(key).and_then(|r| r.strip_prefix('=')))
}

/// How many characters of an OSC 22 name are kept (the longest table name is 17).
const POINTER_NAME_KEPT: usize = 32;

/// How many characters of an OSC 9;4 body are kept (state, value and a few more fields).
const PROGRESS_KEPT: usize = 64;

/// Reads one OSC payload (the part between `ESC ]` and the terminator).
pub fn parse(payload: &str) -> Option<Osc> {
    let (head, rest) = payload.split_once(';')?;
    match head {
        "133" => {
            let args: Vec<&str> = rest.split(';').collect();
            let letter = args[0];
            if letter.chars().count() != 1 {
                return None;
            }
            let aid = arg(&args, "aid").map(str::to_string);
            Some(match letter {
                "A" | "N" | "P" => {
                    let kind = match arg(&args, "k") {
                        None | Some("") | Some("i") => PromptKind::Initial,
                        Some("s") => PromptKind::Secondary,
                        Some("c") => PromptKind::Continuation,
                        Some("r") => PromptKind::Right,
                        Some(_) => PromptKind::Unknown,
                    };
                    Osc::Prompt { kind, aid, fresh_line: letter != "P" }
                }
                "B" => Osc::CommandStart,
                "C" => Osc::OutputStart,
                "D" => {
                    // A bare D does nothing; otherwise the first integer argument is the code.
                    if args.len() < 2 {
                        return None;
                    }
                    let code = args[1..].iter().filter(|a| !a.contains('=')).find_map(|a| a.trim().parse().ok()).unwrap_or(0);
                    Osc::CommandEnd { code: Some(code), aid }
                }
                _ => return None,
            })
        }
        "7" => Some(Osc::Location(rest.to_string())),
        "9" => {
            // OSC 9;4 (`TDEL:1607-1660`): the first field reads as the number 4; a bare `9;4`
            // has no more and stops the bar. Only the fields progress reads are kept.
            let (n, tail) = match rest.split_once(';') {
                Some((n, tail)) => (n, Some(tail)),
                None => (rest, None),
            };
            if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && n.trim_start_matches('0') == "4" {
                return Some(Osc::Progress(tail.map(|t| t.chars().take(PROGRESS_KEPT).collect())));
            }
            // ConEmu's subcommands (`9;<n>;...`, which Windows shells send): 9;9 reports the
            // current folder (quoted or not); the others are not notifications.
            let (n, arg) = rest.split_once(';').unwrap_or((rest, ""));
            if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
                return (n == "9").then(|| {
                    let path = arg.strip_prefix('"').and_then(|a| a.strip_suffix('"')).unwrap_or(arg);
                    Osc::Kv("CurrentDir".into(), path.to_string())
                });
            }
            Some(Osc::Notify(rest.to_string()))
        }
        "52" => Some(Osc::Clipboard(rest.as_bytes().to_vec())),
        "21337" => Some(Osc::TabStatus(rest.to_string())),
        "7501" => Some(Osc::ProgramStatus(rest.to_string())),
        "22" => Some(Osc::Pointer(rest.chars().take(POINTER_NAME_KEPT).collect())),
        "72" => Some(Osc::KittyDnd(rest.as_bytes().to_vec())),
        "1337" => {
            let (k, v) = rest.split_once('=').unwrap_or((rest, ""));
            Some(Osc::Kv(k.to_string(), v.to_string()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Scanner {
        /// The scan as it was before the ground run was found by memchr: kept as the oracle.
        fn scan_spans_walk(&mut self, bytes: &[u8]) -> Vec<(usize, usize, Osc)> {
            let mut out = Vec::new();
            // Where the escape sequence being read began (0 when it began in an earlier read).
            let mut began = 0;
            let mut i = 0;
            while i < bytes.len() {
                let b = bytes[i];
                if let Some(d) = self.deferred.take()
                    && b == b'\\' {
                        out.push((d.began, i + 1, d.ev));
                    }
                let mut before = self.parser.state();
                if before == VState::SosPmApcString && matches!(self.string, Str::Apc { .. }) {
                    i += self.apc_step(bytes, i, &mut began, &mut out);
                    continue;
                }
                // Runs the parser would only buffer or print are taken at once; the parser sees the
                // byte that ends them, so it never holds a string's text.
                let stop: &[u8] = match before {
                    VState::Ground => {
                        let n = bytes[i..].iter().take_while(|c| (0x20..=0x7e).contains(*c)).count();
                        if n > 0 {
                            self.parser.advance(&mut self.tap, &bytes[i..i + n]);
                            i += n;
                            continue;
                        }
                        &[]
                    }
                    VState::OscString => osc_stop(&self.string),
                    VState::DcsPassthrough => dcs_stop(&self.parser),
                    VState::SosPmApcString => &[0x18, 0x1a, 0x1b],
                    _ => &[],
                };
                if !stop.is_empty() {
                    let n = bytes[i..].iter().position(|c| stop.contains(c)).unwrap_or(bytes.len() - i);
                    if n > 0 {
                        self.string_run(i, &bytes[i..i + n], &mut out);
                        i += n;
                        if before == VState::DcsPassthrough && self.parser.c1_controls() {
                            self.parser.advance(&mut self.tap, &bytes[i - 1..i]);
                        }
                        continue;
                    }
                }
                if before == VState::OscString && (b == b'\r' || b == b'\n') {
                    before = self.maybe_cancel_cut_framer(before, i, &mut out);
                }
                if b == 0x1b {
                    began = i;
                }
                self.parser.advance(&mut self.tap, &bytes[i..=i]);
                let after = self.parser.state();
                self.react(before, after, b, i, began, &mut out);
                i += 1;
            }
            self.pending = (self.parser.state() != VState::Ground).then_some(began);
            self.sbegan = 0;
            if let Some(d) = &mut self.deferred {
                d.began = 0;
            }
            out
        }
    }

    /// 13p (R3): a bare `9;4` means "stopped" (`TDEL:1655-1657`); it was read as a ConEmu
    /// subcommand and dropped, leaving a bar up.
    #[test]
    fn bare_progress_stops() {
        let mut s = Scanner::default();
        let ev = s.scan(b"\x1b]9;4\x07\x1b]9;4;\x07\x1b]9;4;1;5\x07");
        assert_eq!(ev.len(), 3);
        assert!(matches!(&ev[0].1, Osc::Progress(None)));
        assert!(matches!(&ev[1].1, Osc::Progress(Some(b)) if b.is_empty()));
        assert!(matches!(&ev[2].1, Osc::Progress(Some(b)) if b == "1;5"));
        // The ConEmu forms around it are unchanged: 9;9 reports the folder, 9;5 is dropped.
        let ev = s.scan(b"\x1b]9;5\x07\x1b]9;9;\"C:\\x\"\x07");
        assert_eq!(ev.len(), 1);
        assert!(matches!(&ev[0].1, Osc::Kv(k, v) if k == "CurrentDir" && v == "C:\\x"));
    }

    #[test]
    fn osc_7501_is_scanned() {
        let mut s = Scanner::default();
        let ev = s.scan(b"\x1b]7501;state=done:app=claude-code\x07\x1b]7501;?\x1b\\");
        assert_eq!(ev.len(), 2);
        assert!(matches!(&ev[0].1, Osc::ProgramStatus(p) if p == "state=done:app=claude-code"));
        assert!(matches!(&ev[1].1, Osc::ProgramStatus(p) if p == "?"));
    }

    #[test]
    fn finds_133_7_and_1337() {
        let mut s = Scanner::default();
        let ev = s.scan(b"a\x1b]133;A;aid=1\x07b\x1b]7;file://h/x\x1b\\c\x1b]1337;CurrentDir=/tmp\x07");
        assert_eq!(ev.len(), 3);
        assert_eq!(ev[0].0, 15);
        assert!(matches!(&ev[0].1, Osc::Prompt { kind: PromptKind::Initial, aid: Some(a), fresh_line: true } if a == "1"));
        assert!(matches!(&ev[1].1, Osc::Location(u) if u == "file://h/x"));
        assert!(matches!(&ev[2].1, Osc::Kv(k, v) if k == "CurrentDir" && v == "/tmp"));
    }

    #[test]
    fn an_osc_split_across_reads_is_one_event() {
        let mut s = Scanner::default();
        assert!(s.scan(b"\x1b]13").is_empty());
        let ev = s.scan(b"3;A\x07rest");
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].0, 4);
        // A terminator split between ESC and backslash.
        let mut s = Scanner::default();
        assert!(s.scan(b"\x1b]133;B\x1b").is_empty());
        assert_eq!(s.scan(b"\\").len(), 1);
    }

    #[test]
    fn other_oscs_are_skipped() {
        let mut s = Scanner::default();
        assert!(s.scan(b"\x1b]0;title\x07\x1b]8;;http://x\x1b\\").is_empty());
        assert!(s.scan(b"\x1b]1337x\x07").is_empty());
    }

    #[test]
    fn a_huge_payload_is_dropped() {
        let mut s = Scanner::default();
        let mut big = b"\x1b]1337;SetUserVar=".to_vec();
        big.extend(std::iter::repeat_n(b'A', 70_000));
        big.push(7);
        big.extend(b"\x1b]133;C\x07");
        let ev = s.scan(&big);
        assert_eq!(ev.len(), 1);
        assert!(matches!(ev[0].1, Osc::OutputStart));
        // Files (inline images) may be far larger, and are kept.
        let mut file = b"\x1b]1337;File=".to_vec();
        file.extend(std::iter::repeat_n(b'A', 70_000));
        file.push(7);
        assert!(matches!(&s.scan(&file)[0].1, Osc::Kv(k, _) if k == "File"));
    }

    #[test]
    fn command_end_takes_the_first_integer() {
        assert!(matches!(parse("133;D;2;aid=4"), Some(Osc::CommandEnd { code: Some(2), aid: Some(a) }) if a == "4"));
        assert!(matches!(parse("133;D;aid=4"), Some(Osc::CommandEnd { code: Some(0), .. })));
        assert!(parse("133;D").is_none());
        assert!(matches!(parse("133;A;k=s"), Some(Osc::Prompt { kind: PromptKind::Secondary, .. })));
        assert!(matches!(parse("133;P"), Some(Osc::Prompt { fresh_line: false, .. })));
        assert!(matches!(parse("133;B"), Some(Osc::CommandStart)));
        assert!(matches!(parse("1337;SetMark"), Some(Osc::Kv(k, v)) if k == "SetMark" && v.is_empty()));
        assert!(matches!(parse("1337;SetUserVar=a=Yg=="), Some(Osc::Kv(k, v)) if k == "SetUserVar" && v == "a=Yg=="));
    }

    /// The spans of the held events in `bytes`.
    fn held_in(bytes: &[u8]) -> Vec<(usize, usize, crate::emu::Held)> {
        let mut s = Scanner::default();
        s.scan_spans(bytes).into_iter().filter_map(|(a, b, o)| if let Osc::Held(h) = o { Some((a, b, h)) } else { None }).collect()
    }

    /// 13o Task 6 (P9): DECRQSS and XTGETTCAP requests are cut at 4 KiB; an image is not.
    #[test]
    fn dcs_queries_are_capped() {
        use crate::reports::Query;
        let events = |head: &[u8], n: usize| {
            let mut bytes = head.to_vec();
            bytes.extend(std::iter::repeat_n(b'm', n));
            bytes.extend_from_slice(b"\x1b\\");
            let mut s = Scanner::default();
            s.scan_spans(&bytes).into_iter().map(|(_, _, o)| o).collect::<Vec<_>>()
        };
        assert!(matches!(events(b"\x1bP$q", 4096).as_slice(), [Osc::Query(Query::Decrqss(b))] if b.len() == 4096));
        assert!(matches!(events(b"\x1bP$q", 4097).as_slice(), [Osc::Query(Query::Decrqss(b))] if b == b"zz"), "past the cap it is an invalid query");
        assert!(matches!(events(b"\x1bP+q", 4096).as_slice(), [Osc::Query(Query::XtGetTcap(_))]));
        assert!(matches!(events(b"\x1bP+q", 100_000).as_slice(), [Osc::Query(Query::XtGetTcap(b))] if b == b"zz"));
        assert!(matches!(events(b"\x1bPq", 100_000).as_slice(), [Osc::Sixel(b)] if b.len() == 100_000), "an image keeps its size");
    }

    /// A UTF-8 continuation byte is payload, not C1 ST (iTerm2 `c7f29ab63`).
    #[test]
    fn dcs_keeps_utf8_continuation_bytes() {
        use crate::reports::Query;
        // é is C3 A9 and Ĝ is C4 9C.
        let bytes = "\x1bP$qm\u{e9}\u{11c}\x1b\\".as_bytes();
        for chunk in [bytes.len(), 1] {
            let mut s = Scanner::default();
            let events: Vec<Osc> = bytes.chunks(chunk).flat_map(|c| s.scan_spans(c)).map(|(_, _, o)| o).collect();
            assert!(matches!(events.as_slice(), [Osc::Query(Query::Decrqss(b))] if b == "m\u{e9}\u{11c}".as_bytes()), "chunks of {chunk}: {events:?}");
            let mut screen = crate::screen::Screen::new(20, 3);
            for c in bytes.chunks(chunk) {
                screen.feed(c);
            }
            screen.feed(b"ok");
            assert_eq!(screen.text().trim_end(), "ok", "chunks of {chunk}");
        }
    }

    #[test]
    fn held_sequences_are_found() {
        use crate::emu::Held;
        let parts: [(&[u8], Held); 7] = [
            (b"\x1b[5b", Held::Rep(5)),
            (b"\x1b[3J", Held::ClearHistory),
            (b"\x1b[?1;1049h", Held::AltScreen { params: vec![1, 1049], set: true }),
            (b"\x1b[21t", Held::TitleReport(21)),
            (b"\x1b[1;1;1;1;2;2*y", Held::Decrqcra(vec![1, 1, 1, 1, 2, 2])),
            (b"\x1b[5i", Held::Print(5)),
            (b"\x05", Held::Enq),
        ];
        let mut bytes = b"x".to_vec();
        let mut want = Vec::new();
        for (text, held) in &parts {
            want.push((bytes.len(), bytes.len() + text.len(), held.clone()));
            bytes.extend_from_slice(text);
        }
        assert_eq!(held_in(&bytes), want);
        // Not held: other erases and modes, other window reports, an ENQ inside a string.
        for text in [&b"\x1b[2J"[..], b"\x1b[?25h", b"\x1b[18t", b"\x1b]0;a\x05b\x07", b"\x1bPqa\x05\x1b\\", b"\x1b^a\x05b\x1b\\", b"\x1bXa\x05b\x1b\\", b"\x1b[?5i", b"\x1b[1;5H"] {
            assert_eq!(held_in(text), vec![], "{:?}", String::from_utf8_lossy(text));
        }
        // An ENQ right after a string is held again.
        assert_eq!(held_in(b"\x1b^a\x1b\\\x05"), vec![(5, 6, Held::Enq)]);
    }

    /// B1: the scanner reads numbers as vte does, so padding cannot hide a sequence.
    #[test]
    fn held_sequences_read_numbers() {
        use crate::emu::Held;
        let one = |text: &[u8]| {
            let mut v = held_in(text);
            assert_eq!(v.len(), 1, "{:?}", String::from_utf8_lossy(text));
            let (a, b, h) = v.remove(0);
            assert_eq!((a, b), (0, text.len()));
            h
        };
        assert_eq!(one(b"\x1b[000000000000000000000000000000000003J"), Held::ClearHistory);
        assert_eq!(one(b"\x1b[3:1J"), Held::ClearHistory);
        assert_eq!(one(b"\x1b[3;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0J"), Held::ClearHistory);
        assert_eq!(one(b"\x1b[?0001049h"), Held::AltScreen { params: vec![1049], set: true });
        assert_eq!(one(b"\x1b[?25;47l"), Held::AltScreen { params: vec![25, 47], set: false });
        assert_eq!(one(b"\x1b[?1049:2h"), Held::AltScreen { params: vec![1049], set: true });
        assert_eq!(one(b"\x1b[b"), Held::Rep(0));
        assert_eq!(one(b"\x1b[99999999b"), Held::Rep(u16::MAX));
        assert_eq!(one(b"\x1b[i"), Held::Print(0));
        assert_eq!(one(b"\x1b[20;1t"), Held::TitleReport(20));
        // 33 values: vte ignores the sequence, so nothing is held.
        let mut long = b"\x1b[3".to_vec();
        for _ in 0..32 {
            long.extend(b";0");
        }
        long.push(b'J');
        assert_eq!(held_in(&long), vec![]);
        // Not an erase 3: another first value, a marker, a misplaced marker, an intermediate.
        for text in [&b"\x1b[;3J"[..], b"\x1b[?3J", b"\x1b[0;3J", b"\x1b[3$J", b"\x1b[3?J", b"\x1b[?5:1049h", b"\x1b[>1049h", b"\x1b[1049h", b"\x1b[?1049$h", b"\x1b[5;1b\x1b[3 b"] {
            let got = held_in(text);
            assert!(got.iter().all(|(_, _, h)| !matches!(h, Held::ClearHistory | Held::AltScreen { .. })), "{:?}", String::from_utf8_lossy(text));
        }
        // The cursor moves are held only while armed.
        assert_eq!(held_in(b"\x1b[3;4H"), vec![]);
        let mut s = Scanner::default();
        s.cup_armed = true;
        let ev = s.scan_spans(b"\x1b[3;4H\x1b[f");
        assert_eq!(ev[0].2, Osc::Held(Held::Cup { params: vec![3, 4], fin: b'H' }));
        assert_eq!(ev[1].2, Osc::Held(Held::Cup { params: vec![0], fin: b'f' }));
    }

    #[test]
    fn held_sequences_split_across_reads_start_at_zero() {
        use crate::emu::Held;
        let mut s = Scanner::default();
        assert!(s.scan_spans(b"ab\x1b[3").is_empty());
        assert_eq!(s.pending, Some(2));
        let ev = s.scan_spans(b"Jx");
        assert_eq!(ev, vec![(0, 1, Osc::Held(Held::ClearHistory))]);
    }

    #[test]
    fn a_huge_osc_is_cancelled() {
        use crate::emu::Held;
        let mut s = Scanner::default();
        let mut big = b"\x1b]0;".to_vec();
        big.extend(std::iter::repeat_n(b'A', OSC_CAP + 10));
        big.extend(b"\x07z\x1b]0;ok\x07");
        let ev = s.scan_spans(&big);
        let cancel = ev.iter().position(|e| e.2 == Osc::Held(Held::CancelString)).expect("cancelled");
        assert_eq!(ev[cancel].1 - ev[cancel].0, 1);
        assert!(ev[cancel].0 <= 4 + OSC_CAP + 1);
        // Everything after the cut up to the terminator is dropped; the next OSC is untouched.
        let dropped: usize = ev[cancel + 1..].iter().filter(|e| e.2 == Osc::Held(Held::Drop)).map(|e| e.1 - e.0).sum();
        let bel = 4 + OSC_CAP + 10;
        assert_eq!(dropped, bel - ev[cancel].1 + 1);
        assert!(s.pending.is_none());
    }

    /// 13o final review I6: an OSC 52 string past the 1 MiB cut is not fed to the screen's parser
    /// (vte would buffer all of it), and its terminator still ends it, so a `cat` of a file that
    /// opens one and never closes it costs 1 MiB, not gigabytes.
    #[test]
    fn osc52_past_the_cap_is_not_buffered() {
        use crate::emu::Held;
        let mut s = Scanner::default();
        let (fed, total) = (std::cell::Cell::new(0usize), std::cell::Cell::new(0usize));
        let spans = |s: &mut Scanner, bytes: &[u8]| {
            let ev = s.scan_spans(bytes);
            let dropped: usize = ev.iter().filter(|e| e.2 == Osc::Held(Held::Drop)).map(|e| e.1 - e.0).sum();
            fed.set(fed.get() + bytes.len() - dropped);
            total.set(total.get() + bytes.len());
            ev
        };
        spans(&mut s, b"\x1b]52;c;");
        let chunk = vec![b'A'; 64 * 1024];
        for _ in 0..48 {
            spans(&mut s, &chunk);
        }
        assert_eq!(total.get(), 7 + 48 * 64 * 1024, "3 MiB went in");
        assert!(fed.get() <= OSC_CAP + 64, "{} bytes reached the parser", fed.get());
        let ev = spans(&mut s, b"\x07");
        let Some(Osc::Clipboard(text)) = ev.iter().map(|e| &e.2).find(|e| matches!(e, Osc::Clipboard(_))) else { panic!("{ev:?}") };
        assert_eq!(text.len(), OSC_CAP - 3, "the clipboard string is cut to the cap");
        assert!(s.pending.is_none());
        // The next sequence is untouched.
        let ev = spans(&mut s, b"\x1b]52;c;QQ==\x07");
        assert!(ev.iter().any(|e| matches!(&e.2, Osc::Clipboard(t) if t == b"c;QQ==")));
    }

    /// An APC string of `len` bytes (the `G` counts), padded with `=` after a small image.
    fn apc_of(len: usize, id: u32, tail: &[u8]) -> Vec<u8> {
        let head = format!("Ga=t,i={id},f=24,s=1,v=1;AAAA");
        let mut v = b"\x1b_".to_vec();
        v.extend_from_slice(head.as_bytes());
        v.resize(2 + len, b'=');
        v.extend_from_slice(tail);
        v
    }

    fn kitty_only(ev: Vec<(usize, Osc)>) -> Vec<(usize, Osc)> {
        ev.into_iter().filter(|e| matches!(e.1, Osc::Kitty(_))).collect()
    }

    fn first_line(s: &crate::screen::Screen) -> String {
        s.line_text(0)
    }

    /// iTerm2 testAPCOfExactlyTheLimitIsExecuted.
    #[test]
    fn apc_of_exactly_1_mib_is_executed() {
        let mut s = crate::screen::Screen::new(20, 4);
        let reply = s.feed(&apc_of(APC_LIMIT, 7, b"\x1b\\"));
        assert_eq!(String::from_utf8(reply).unwrap(), "\x1b_Gi=7;OK\x1b\\");
    }

    /// iTerm2 testByteCrossingTheLimitIsPrinted: the APC is dropped, the byte past the limit
    /// and everything after it is output.
    #[test]
    fn apc_over_1_mib_is_dropped_and_the_crossing_byte_is_printed() {
        let mut s = crate::screen::Screen::new(20, 4);
        let mut apc = apc_of(APC_LIMIT, 7, b"");
        apc.extend_from_slice(b"Q\x1b\\XYZ");
        let reply = s.feed(&apc);
        assert!(reply.is_empty(), "{reply:?}");
        assert!(!s.kitty.images.contains_key(&7));
        assert!(first_line(&s).starts_with("QXYZ"), "{:?}", first_line(&s));
    }

    /// 7ae95b41a: only ESC `\` and BEL end an APC, so ESC `]` is data.
    #[test]
    fn esc_bracket_inside_apc_is_data() {
        let mut sc = Scanner::default();
        let ev = kitty_only(sc.scan(b"\x1b_Ga=q;\x1b]x\x1b\\after"));
        assert_eq!(ev, [(12, Osc::Kitty(b"a=q;\x1b]x".to_vec()))]);
        // Split anywhere, the same body arrives.
        let all = b"\x1b_Ga=q;\x1b]x\x1b\\";
        for cut in 1..all.len() {
            let mut sc = Scanner::default();
            let mut ev = kitty_only(sc.scan(&all[..cut]));
            ev.extend(kitty_only(sc.scan(&all[cut..])).into_iter().map(|(e, o)| (e + cut, o)));
            assert_eq!(ev.len(), 1, "cut {cut}: {ev:?}");
            assert_eq!(ev[0].1, Osc::Kitty(b"a=q;\x1b]x".to_vec()), "cut {cut}");
        }
        // The C1 OSC byte is data too.
        let ev = kitty_only(Scanner::default().scan(b"\x1b_Ga=q;\x9dx\x1b\\"));
        assert_eq!(ev[0].1, Osc::Kitty(b"a=q;\x9dx".to_vec()));
    }

    /// The emulator behind the scanner never sees what is inside an APC string: ESC `]` is data
    /// to kitty, so it sets no title, prints nothing and asks nothing. Split at every offset.
    #[test]
    fn apc_content_never_reaches_the_emulator() {
        // The BEL ends the APC (as in kitty), so "junk" after it is output; the ESC `]` before it is
        // data. With ESC `\` only the text after the string prints.
        for (probe, shown) in [
            (&b"\x1b_Ga=q,i=5;\x1b]0;EVIL\x07junk\x1b\\tail"[..], "junktail"),
            (b"\x1b_Ga=q,i=5;\x1b]0;EVIL junk\x1b\\tail", "tail"),
        ] {
            for cut in 0..=probe.len() {
                let mut s = crate::screen::Screen::new(20, 4);
                let mut reply = s.feed(&probe[..cut]);
                reply.extend(s.feed(&probe[cut..]));
                assert_eq!(s.title(), None, "cut {cut}");
                assert!(first_line(&s).starts_with(shown), "cut {cut}: {:?}", first_line(&s));
                assert!(!first_line(&s).contains("EVIL"), "cut {cut}");
                // The kitty command still ran (a query of an image that is not there is answered).
                assert!(String::from_utf8(reply).unwrap().starts_with("\x1b_Gi=5;"), "cut {cut}");
            }
        }
    }

    #[test]
    fn color_query_inside_apc_gets_no_reply() {
        let probe: &[u8] = b"\x1b_Ga=t,i=6,f=24,s=1,v=1;AAAA\x1b]10;?\x07\x1b\\";
        for cut in 0..=probe.len() {
            let mut s = crate::screen::Screen::new(20, 4);
            let mut reply = s.feed(&probe[..cut]);
            reply.extend(s.feed(&probe[cut..]));
            // BEL ends the APC at the same place, so the bytes after are output; only the kitty
            // reply is written.
            assert_eq!(String::from_utf8(reply).unwrap(), "\x1b_Gi=6;OK\x1b\\", "cut {cut}");
        }
    }

    /// An ESC that begins something else ends the string and is output, also when the read ends
    /// right after the ESC.
    #[test]
    fn esc_after_apc_data_that_begins_something_else_is_output() {
        let probe: &[u8] = b"\x1b_Ga=q,i=5;x\x1b[1mAB";
        for cut in 0..=probe.len() {
            let mut s = crate::screen::Screen::new(20, 4);
            s.feed(&probe[..cut]);
            s.feed(&probe[cut..]);
            assert!(first_line(&s).starts_with("AB"), "cut {cut}: {:?}", first_line(&s));
        }
    }

    /// 7ae95b41a: ESC `]` is kept or given back as a pair.
    #[test]
    fn esc_bracket_crossing_the_limit_is_given_back_as_a_pair() {
        // Both bytes past the limit, and with one byte of room (the ESC alone would fit): the APC
        // is dropped and the pair starts an OSC (a title), so only the text after it prints.
        for len in [APC_LIMIT, APC_LIMIT - 1] {
            let mut s = crate::screen::Screen::new(20, 4);
            let reply = s.feed(&apc_of(len, 8, b"\x1b]0;T\x07XYZ"));
            assert!(reply.is_empty(), "{len}: {reply:?}");
            assert!(!s.kitty.images.contains_key(&8), "{len}");
            assert!(first_line(&s).starts_with("XYZ"), "{len}: {:?}", first_line(&s));
            assert_eq!(s.title(), Some("T"), "{len}: the pair began an OSC");
        }
        // Guard: an APC that reaches exactly the limit with ESC `]` as its last two bytes runs.
        let mut s = crate::screen::Screen::new(20, 4);
        let reply = s.feed(&apc_of(APC_LIMIT - 2, 7, b"\x1b]\x1b\\"));
        assert_eq!(String::from_utf8(reply).unwrap(), "\x1b_Gi=7;OK\x1b\\");
        // The pair split across two reads is given back the same way.
        let mut s = crate::screen::Screen::new(20, 4);
        let mut first = apc_of(APC_LIMIT, 8, b"");
        first.push(0x1b);
        assert!(s.feed(&first).is_empty());
        assert!(s.feed(b"]0;T\x07XYZ").is_empty());
        assert!(first_line(&s).starts_with("XYZ"), "{:?}", first_line(&s));
        assert_eq!(s.title(), Some("T"));
    }

    #[test]
    fn apc_ends_at_bel() {
        let mut sc = Scanner::default();
        let ev = kitty_only(sc.scan(b"\x1b_Ga=q,i=1;x\x07rest"));
        assert_eq!(ev, [(13, Osc::Kitty(b"a=q,i=1;x".to_vec()))]);
        // The screen runs it and the text after the BEL is output, not swallowed by the APC.
        let mut s = crate::screen::Screen::new(20, 4);
        let reply = s.feed(b"\x1b_Ga=t,i=3,f=24,s=1,v=1;AAAA\x07XYZ");
        assert_eq!(String::from_utf8(reply).unwrap(), "\x1b_Gi=3;OK\x1b\\");
        assert!(first_line(&s).starts_with("XYZ"), "{:?}", first_line(&s));
    }

    /// 7ae95b41a: the payload decodes up to the first bad byte; the command is not dropped.
    #[test]
    fn invalid_utf8_in_apc_decodes_up_to_the_first_bad_byte() {
        for bad in [&b"\xff"[..], b"\xc0\xaf", b"\xe2\x82"] {
            let mut s = crate::screen::Screen::new(20, 4);
            let mut apc = b"\x1b_Ga=t,i=4,f=24,s=1,v=1;AAAA".to_vec();
            apc.extend_from_slice(bad);
            apc.extend_from_slice(b"AAAA\x1b\\");
            let reply = s.feed(&apc);
            assert_eq!(String::from_utf8(reply).unwrap(), "\x1b_Gi=4;OK\x1b\\", "{bad:?}");
            assert!(s.kitty.images.contains_key(&4), "{bad:?}");
        }
    }

    /// The cap is per APC string: 300 chunks of 4 KiB are over 1 MiB together and load.
    #[test]
    fn chunked_upload_over_1_mib_total_loads() {
        let mut s = crate::screen::Screen::new(20, 4);
        let chunk = "A".repeat(4096);
        let mut reply = Vec::new();
        for n in 0..300 {
            let keys = match n {
                0 => "a=t,i=9,f=24,s=640,v=480,m=1",
                299 => "m=0",
                _ => "m=1",
            };
            reply.extend(s.feed(format!("\x1b_G{keys};{chunk}\x1b\\").as_bytes()));
        }
        assert_eq!(String::from_utf8(reply).unwrap(), "\x1b_Gi=9;OK\x1b\\");
        assert!(s.kitty.images.contains_key(&9));
    }

    /// 13o Task 2 fix (B1): the scanner reads the stream as vte does, so every spelling vte takes
    /// as a held sequence is found, with its span from the ESC.
    #[test]
    fn held_sequences_are_found_in_every_vte_spelling() {
        use crate::emu::Held;
        let one = |text: &[u8]| {
            let mut s = Scanner::default();
            let ev = s.scan_spans(text);
            let held: Vec<_> = ev.iter().filter(|e| matches!(e.2, Osc::Held(_))).collect();
            assert_eq!(held.len(), 1, "{text:?}: {ev:?}");
            (held[0].0, held[0].1, held[0].2.clone())
        };
        for form in [&b"\x1b\x00[3J"[..], b"\x1b\x07[3J", b"\x1b\r[3J", b"\x1b\x7f[3J", b"\x1b\xc3[3J", b"\x1b\x00\x7f\xff[3J", b"\x1b[\x003J", b"\x1b[3\x7fJ"] {
            let mut text = b"ab".to_vec();
            text.extend(form);
            let (start, end, held) = one(&text);
            assert_eq!((start, end, held), (2, text.len(), Osc::Held(Held::ClearHistory)), "{form:?}");
        }
        let (_, _, held) = one(b"\x1b\x00[?1049h");
        assert_eq!(held, Osc::Held(Held::AltScreen { params: vec![1049], set: true }));
        let (_, _, held) = one(b"\x1b\x7f[5b");
        assert_eq!(held, Osc::Held(Held::Rep(5)));
        // ESC inside a sequence starts a new one.
        let (start, _, held) = one(b"\x1b[1\x1b\x00[3J");
        assert_eq!((start, held), (3, Osc::Held(Held::ClearHistory)));
        // Queries too.
        let mut s = Scanner::default();
        assert_eq!(s.scan(b"\x1b\x00[>q").len(), 1);
    }

    /// 13o Task 9: OSC 72 reaches the screen, split reads and both terminators.
    #[test]
    fn finds_osc_72() {
        let mut s = Scanner::default();
        let ev = s.scan(b"a\x1b]72;t=a;text/uri-list\x1b\\b\x1b]72;t=q:i=1\x07");
        let bodies: Vec<&Osc> = ev.iter().map(|(_, o)| o).collect();
        assert_eq!(bodies, [&Osc::KittyDnd(b"t=a;text/uri-list".to_vec()), &Osc::KittyDnd(b"t=q:i=1".to_vec())]);
        let mut s = Scanner::default();
        assert!(s.scan(b"\x1b]72;t=a;te").is_empty());
        assert_eq!(s.scan(b"xt\x07").len(), 1);
        assert!(Scanner::default().scan(b"\x1b]72x\x07").is_empty());
        // A list over 64 KiB still arrives, so the controller can answer EFBIG.
        let mut long = b"\x1b]72;t=a;".to_vec();
        long.extend(std::iter::repeat_n(b'x', 70 * 1024));
        long.push(7);
        assert_eq!(Scanner::default().scan(&long).len(), 1);
    }

    /// A random stream of terminal output: text, UTF-8 and bad bytes, control bytes, CSI, OSC,
    /// DCS and APC sequences, and ENQ.
    fn random_output(seed: &mut u64) -> Vec<u8> {
        let mut next = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        };
        const PIECES: &[&[u8]] = &[
            b"plain text here", b"a much longer run of plain text that is over thirty two bytes long, with 12345", b"\n", b"\r\n", b"\t", b"caf\xc3\xa9 \xe3\x81\x82", b"\xc3", b"\x80", b"\x9b", b"\xff", b"\x05", b"\x07", b"\x18", b"\x1a",
            b"\x1b[38;2;10;20;30m", b"\x1b[0m", b"\x1b[3J", b"\x1b[5n", b"\x1b[20t", b"\x1b[?1049h", b"\x1b[3;4H", b"\x1b[2b", b"\x1b[c", b"\x1b[", b"\x1b", b"\x7f", b"\x1b[1;2;3:4m", b"\x1b[?25l", b"\x1b[38:2::1:2:3m", b"\x1b[99999999999;1m", b"\x1b[;;;;m", b"\x1b[1\x18", b"\x1b[1\x1b[2m", b"\x1b[1?2m", b"\x1b[12", b";34",
            b"\x1b]0;a title\x07", b"\x1b]7;file://h/dir\x1b\\", b"\x1b]1337;SetMark\x07", b"\x1b]52;c;aGk=\x07", b"\x1b]", b"\x1bP$qm\x1b\\", b"\x1bP1000p", b"\x1b_Gi=1;AAAA\x1b\\", b"\x1bX junk \x1b\\", b"\x1b\\",
            b"\x1b]133;A\x07", b"\x1b]133;B\x07", b"\x1b]133;C\x1b\\", b"\x1b]133;D;0\x1b\\", b"\x1b]7;file://h/d\x07", b"\x1b]1337;CurrentDir=/x\x1b\\", b"\x1b]52;c;aGk=\x1b\\", b"\x1b]9;hi\x07", b"\x1bPq#0~-\x1b\\", b"\x1b_Ga=q;AAAA\x1b\\", b"\x9d", b"\x90", b"\x9b31m",
            b"\x1b[m", b"\x1b[1;31m", b"\x1b[>4;2m", b"\x1b[?1m", b"\x1b[31", b"\xc3\x1b[0m", b"x\x1b[0mx",
        ];
        let mut out = Vec::new();
        for _ in 0..1 + next() % 60 {
            out.extend_from_slice(PIECES[next() as usize % PIECES.len()]);
        }
        out
    }

    #[test]
    fn sgr_run_finds_whole_sgr_sequences() {
        assert_eq!(sgr_run(b"\x1b[1;31mx"), Some(7));
        assert_eq!(sgr_run(b"\x1b[m"), Some(3));
        assert_eq!(sgr_run(b"\x1b[38:2::1:2:3m"), Some(14));
        for no in [&b"\x1b[>4;2m"[..], b"\x1b[?1m", b"\x1b[31", b"\x1b[3 m", b"\x1b]0;x\x07", b"\x1b[0K"] {
            assert_eq!(sgr_run(no), None, "{:?}", String::from_utf8_lossy(no));
        }
    }

    /// The scanner takes a run of ground bytes in one step: it ends at the first ESC or ENQ, and
    /// finds every event, at the same offsets, as the byte at a time walk did, with the same
    /// unfinished sequence left over, for any cut of the stream.
    #[test]
    fn osc_prescan_matches_the_byte_walk() {
        assert_eq!(ground_run(b"abc\n\x1b[m"), 4);
        assert_eq!(ground_run(b"ab\x05"), 2);
        assert_eq!(ground_run(b"\x1b"), 0);
        assert_eq!(ground_run(b"plain"), 5);
        assert_eq!(ascii_prefix(b""), 0);
        assert_eq!(ascii_prefix(b"ascii only text of over sixteen bytes"), 37);
        assert_eq!(ascii_prefix("0123456789abcdef\u{e9}x".as_bytes()), 16);
        assert_eq!(ascii_prefix("0123456789abcde\u{e9}x".as_bytes()), 15);
        assert_eq!(ascii_prefix(b"\x80abc"), 0);
        let mut seed = 0x1234_5678_9abc_def1u64;
        for round in 0..3000 {
            let stream = random_output(&mut seed);
            let (mut new, mut old) = (Scanner::default(), Scanner::default());
            new.cup_armed = round % 2 == 0;
            old.cup_armed = new.cup_armed;
            let mut at = 0;
            while at < stream.len() {
                let take = (1 + (seed.rotate_left(17) ^ at as u64) as usize % 37).min(stream.len() - at);
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let chunk = &stream[at..at + take];
                assert_eq!(new.scan_spans(chunk), old.scan_spans_walk(chunk), "round {round} at {at} of {:?}", String::from_utf8_lossy(&stream));
                assert_eq!(new.pending, old.pending, "round {round} at {at}");
                at += take;
            }
        }
    }

    /// What the scanner reports for `stream` cut into chunks of `size`: events (with the stream
    /// offset of each chunk added) and the `pending` after every chunk.
    fn scan_cut(stream: &[u8], size: usize, armed: bool, walk: bool) -> (Vec<(usize, usize, Osc)>, Vec<Option<usize>>) {
        let mut s = Scanner::default();
        s.cup_armed = armed;
        let (mut events, mut pending) = (Vec::new(), Vec::new());
        for (n, chunk) in stream.chunks(size).enumerate() {
            let found = if walk { s.scan_spans_walk(chunk) } else { s.scan_spans(chunk) };
            events.extend(found.into_iter().map(|(a, b, o)| (a + n * size, b + n * size, o)));
            pending.push(s.pending);
        }
        (events, pending)
    }

    /// The skip never loses an event: the flood block, the agent captures and random mixes, cut
    /// at every size from 1 to 64, give what the byte walk gives.
    #[test]
    fn the_skip_matches_the_walk() {
        let mut streams: Vec<Vec<u8>> = vec![crate::fast_parse_tests::flood_block(120)[..40_000].to_vec()];
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agents");
        for f in std::fs::read_dir(dir).unwrap() {
            let path = f.unwrap().path();
            if path.extension().is_some_and(|e| e == "ansi" || e == "raw") {
                streams.push(std::fs::read(path).unwrap());
            }
        }
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..300 {
            streams.push(random_output(&mut seed));
        }
        for stream in &streams {
            for size in 1..=64 {
                for armed in [false, true] {
                    assert_eq!(scan_cut(stream, size, armed, false), scan_cut(stream, size, armed, true), "size {size} armed {armed} of {:?}", String::from_utf8_lossy(&stream[..stream.len().min(200)]));
                }
            }
        }
    }

    /// An OSC cut at any byte between two chunks is still found, once, with its span.
    #[test]
    fn an_osc_split_at_every_byte_is_found() {
        for osc in [&b"\x1b]133;A\x07"[..], b"\x1b]1337;CurrentDir=/x\x1b\\"] {
            let mut stream = b"plain \x1b[31mred\x1b[0m text ".to_vec();
            let at = stream.len();
            stream.extend_from_slice(osc);
            stream.extend_from_slice(b" more \x1b[1mx\x1b[0m");
            for cut in 1..stream.len() {
                let mut s = Scanner::default();
                let mut events = s.scan_spans(&stream[..cut]);
                events.extend(s.scan_spans(&stream[cut..]).into_iter().map(|(a, b, o)| (a + cut, b + cut, o)));
                assert_eq!(events.len(), 1, "cut {cut} of {:?}", String::from_utf8_lossy(osc));
                let (a, b, _) = events[0];
                // A span that began in an earlier read starts at the top of the read that ends it.
                let start = if cut > at && cut < at + osc.len() { cut } else { at };
                assert_eq!((a, b), (start, at + osc.len()), "cut {cut}");
            }
        }
    }

    /// A chunk of colored text and nothing else is skipped whole.
    #[test]
    fn a_colored_flood_takes_the_skip() {
        let block = crate::fast_parse_tests::flood_block(120);
        let mut s = Scanner::default();
        let mut chunks = 0;
        for chunk in block.chunks(64 << 10) {
            // A chunk that begins mid-sequence or ends in one falls back to the walk.
            let whole = chunk.iter().rposition(|b| *b == b'\n').unwrap() + 1;
            let first = chunk.iter().position(|b| *b == b'\n').unwrap() + 1;
            s.scan_spans(&chunk[first..whole]);
            chunks += 1;
        }
        assert_eq!(s.skips, chunks);
    }

    /// What the skip must leave to the walk.
    #[test]
    fn the_skip_is_refused_when_something_may_be_reported() {
        let mut s = Scanner::default();
        for no in [&b"a\x05b"[..], b"a\x1b]0;t\x07", b"a\x1b[0K", b"\x1b[0mx", b"\xc3\xa9\x1b[0m", b"a\x1b[31", b"a\x1b"] {
            assert!(!s.nothing_to_report(no), "{:?}", String::from_utf8_lossy(no));
        }
        assert!(s.nothing_to_report(b"plain \x1b[0m text \x1b[1;32mgreen\x1b[m \xc3\xa9\r\n"));
        s.cup_armed = true;
        assert!(!s.nothing_to_report(b"plain"));
        s.cup_armed = false;
        s.scan_spans(b"x\x1b]0;half");
        assert!(!s.nothing_to_report(b"plain"));
    }

    /// Reads cut at random offsets, as a pty gives them: the skip still fires on most chunks, and
    /// the events still match the walk.
    #[test]
    fn the_skip_fires_on_unaligned_reads() {
        let block = crate::fast_parse_tests::flood_block(120);
        let (mut s, mut w) = (Scanner::default(), Scanner::default());
        let (mut at, mut n, mut seed) = (0, 0, 0x2545_f491_4f6c_dd1du64);
        while at < block.len() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let take = (1000 + seed as usize % 60_000).min(block.len() - at);
            let chunk = &block[at..at + take];
            assert_eq!(s.scan_spans(chunk), w.scan_spans_walk(chunk), "at {at}");
            assert_eq!(s.pending, w.pending);
            at += take;
            n += 1;
        }
        println!("skip fired on {} of {n} chunks", s.skips);
        assert!(s.skips * 10 >= n * 7, "{} of {n}", s.skips);
    }

    #[test]
    fn an_apc_start_is_one_span_with_its_esc() {
        let mut s = Scanner::default();
        let ev = s.scan_spans(b"x\x1b_Gq\x1b\\");
        assert_eq!(ev.iter().find(|e| e.2 == Osc::Held(crate::emu::Held::CancelApc)).map(|e| (e.0, e.1)), Some((1, 3)));
        // The ESC in an earlier read: the span starts this read.
        let mut s = Scanner::default();
        assert!(s.scan_spans(b"x\x1b").is_empty());
        let ev = s.scan_spans(b"_Gq\x1b\\");
        assert_eq!(ev.iter().find(|e| e.2 == Osc::Held(crate::emu::Held::CancelApc)).map(|e| (e.0, e.1)), Some((0, 1)));
        // A C0 control in the escape state does not leave it: the span holds it too.
        let mut s = Scanner::default();
        let ev = s.scan_spans(b"x\x1b\r_Gq\x1b\\");
        assert_eq!(ev.iter().find(|e| e.2 == Osc::Held(crate::emu::Held::CancelApc)).map(|e| (e.0, e.1)), Some((1, 4)));
    }

    #[test]
    fn apc_runs_are_scanned_in_bulk() {
        let src = include_str!("osc.rs");
        let from = src.find("fn apc_step(").unwrap();
        let body = &src[from..from + src[from..].find("\n    }\n").unwrap()];
        assert!(!body.contains(".position("), "SUB is searched with memchr like the other terminators");
        // SUB still ends the string wherever it falls in a long run.
        for at in [0usize, 1, 4095, 70_000] {
            let mut s = Scanner::default();
            let mut b = b"\x1b_G".to_vec();
            b.extend(std::iter::repeat_n(b'A', at));
            b.push(0x1a);
            b.extend(b"\x1b\\");
            let ev = s.scan_spans(&b);
            assert!(!ev.iter().any(|e| matches!(e.2, Osc::Kitty(_))), "SUB at {at} fails the string");
        }
    }

    #[test]
    fn cut_off_framer_header_is_cancelled_at_newline() {
        let mut s = Scanner::default();
        let bytes = b"\x1b]134;:%output 100\r\nlocal$ ";
        let ev = s.scan_spans(bytes);
        let cancel_at = ev.iter().find_map(|(a, b, o)| (*o == Osc::Held(crate::emu::Held::CancelString)).then_some((*a, *b)));
        assert_eq!(cancel_at, Some((18, 18)));
        assert_eq!(s.pending, None);
        // A non-framer OSC with a newline inside is not cancelled early.
        let mut s2 = Scanner::default();
        let ev2 = s2.scan_spans(b"\x1b]7;file://host/\npath\x07");
        assert!(ev2.iter().any(|(_, _, o)| matches!(o, Osc::Location(_))));
        assert!(!ev2.iter().any(|(_, _, o)| *o == Osc::Held(crate::emu::Held::CancelString)));
    }
}
