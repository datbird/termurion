//! The Program Status Protocol (OSC 7501, iTerm2 `iTermProgramStatus.swift`). A program reports
//! what it is doing (idle, working, blocked on the user, done or failed) as `key=value` pairs and
//! the terminal keeps one record per id. The most urgent record drives the tab status and the
//! progress bar; the rest are listed under the session in Session Status.
//!
//! Everything here is pure: `Controller` returns what to change and `Screen` (see the glue at
//! the bottom) applies it, so the rules are tested without a window.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use alacritty_terminal::vte::ansi::Rgb;
use unicode_general_category::{GeneralCategory, get_general_category};

use crate::claude_code::{HookFacts, OverlayResolution, ReportState, resolve_overlay};
use crate::progress::Progress;

/// The fixed answer to `OSC 7501 ; ?`. Nothing else is ever written back.
pub const QUERY_REPLY: &[u8] = b"\x1b]7501;?\x1b\\";
/// Records one session keeps (`ProgramStatusRecords.defaultCapacity`).
pub const MAX_RECORDS: usize = 256;
/// Child rows Session Status lists under a session before it says "+N".
pub const MAX_CHILD_ROWS: usize = 4;
/// The app name Claude Code gives in its reports.
pub const CLAUDE_CODE_APP: &str = "claude-code";
/// The quietest interval between one session's notifications (`ProgramStatusNotifier.defaultInterval`).
pub const NOTICE_INTERVAL: Duration = Duration::from_secs(3);

const MAX_SEQUENCE_BYTES: usize = 4096;
// ESC ] 7501 ; ... BEL is the shortest framing around the body.
const MIN_FRAMING_BYTES: usize = 8;
const MAX_KEY_BYTES: usize = 16;
const MAX_MSG_ENCODED: usize = 2732;
const MAX_MSG_DECODED: usize = 2048;
const MAX_TITLE_ENCODED: usize = 256;
const MAX_TITLE_DECODED: usize = 192;
const MAX_APP_BYTES: usize = 32;
const MAX_ID_BYTES: usize = 128;
const MAX_ID_SEGMENT: usize = 32;
const MAX_ID_DEPTH: usize = 8;

/// Why a blocked program waits (`ProgramStatusReport.Kind`), as the detail line says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    NeedsAnswer,
    NeedsApproval,
    NeedsLogin,
}

impl Reason {
    /// `ProgramStatus.NeedsAnswer` and its two siblings.
    pub fn text(self) -> &'static str {
        match self {
            Reason::NeedsAnswer => "Waiting for an answer",
            Reason::NeedsApproval => "Waiting for approval",
            Reason::NeedsLogin => "Waiting for login",
        }
    }
}

/// A record's state. A blocked record may not say why (`kind` is optional).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Working,
    Blocked(Option<Reason>),
    Done,
    Error,
}

impl State {
    fn from_wire(state: ReportState, kind: Option<Reason>) -> Option<State> {
        Some(match state {
            ReportState::Idle => State::Idle,
            ReportState::Working => State::Working,
            ReportState::Blocked => State::Blocked(kind),
            ReportState::Done => State::Done,
            ReportState::Error => State::Error,
            ReportState::Clear => return None,
        })
    }

    /// How much the user is needed, most first (`ProgramStatusRecords.urgency`).
    fn urgency(self) -> u8 {
        match self {
            State::Blocked(_) => 5,
            State::Error => 4,
            State::Done => 3,
            State::Working => 2,
            State::Idle => 1,
        }
    }

    /// The wire state the tab status is written from.
    pub fn wire(self) -> ReportState {
        match self {
            State::Idle => ReportState::Idle,
            State::Working => ReportState::Working,
            State::Blocked(_) => ReportState::Blocked,
            State::Done => ReportState::Done,
            State::Error => ReportState::Error,
        }
    }

    fn same_state(self, other: State) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }
}

/// One parsed, validated OSC 7501 report. A report that breaks any rule is never built, so
/// nothing downstream rechecks it.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub state: ReportState,
    /// Path segments of the record's id; empty is the root record.
    pub id: Vec<String>,
    pub kind: Option<Reason>,
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

impl Report {
    pub fn key(&self) -> String {
        self.id.join("/")
    }
}

/// Whether the body is the feature query (`isFeatureQuery`).
pub fn is_query(body: &str) -> bool {
    trim_ws(body) == "?"
}

// Foundation's `.whitespaces`: tab and the space separators.
fn is_ws(c: char) -> bool {
    c == '\t' || get_general_category(c) == GeneralCategory::SpaceSeparator
}

fn trim_ws(s: &str) -> &str {
    s.trim_matches(is_ws)
}

fn is_alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

// value := [A-Za-z0-9_.,+/=-]*
fn is_value_byte(b: u8) -> bool {
    is_alnum(b) || b"_.,+/=-".contains(&b)
}

// segment := [A-Za-z0-9_.+-]{1,32}, which is also the grammar for app.
fn is_segment(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_ID_SEGMENT && s.bytes().all(|b| is_alnum(b) || b"_.+-".contains(&b))
}

fn within_limits(key: &str, value: &str) -> bool {
    match key {
        "msg" => value.len() <= MAX_MSG_ENCODED,
        "title" => value.len() <= MAX_TITLE_ENCODED,
        "app" => value.len() <= MAX_APP_BYTES,
        "id" => value.len() <= MAX_ID_BYTES && value.split('/').count() <= MAX_ID_DEPTH,
        _ => true,
    }
}

fn parse_id(value: &str) -> Option<Vec<String>> {
    let segments: Vec<String> = value.split('/').map(str::to_string).collect();
    segments.iter().all(|s| is_segment(s)).then_some(segments)
}

enum Decoded {
    Absent,
    Invalid,
    Text(String),
}

fn decode_text(encoded: Option<&str>, max_decoded: usize) -> Decoded {
    use base64::Engine;
    use base64::alphabet::STANDARD;
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    let Some(encoded) = encoded.filter(|e| !e.is_empty()) else { return Decoded::Absent };
    // Padding is optional on the wire; add what the decoder wants.
    let mut padded = encoded.to_string();
    match padded.len() % 4 {
        1 => return Decoded::Invalid,
        0 => {}
        r => padded.push_str(&"=".repeat(4 - r)),
    }
    const DECODER: GeneralPurpose = GeneralPurpose::new(&STANDARD, GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::RequireCanonical).with_decode_allow_trailing_bits(true));
    let Ok(bytes) = DECODER.decode(padded) else { return Decoded::Invalid };
    if bytes.len() > max_decoded {
        return Decoded::Invalid;
    }
    let Ok(text) = String::from_utf8(bytes) else { return Decoded::Invalid };
    if text.chars().any(|c| (c as u32) <= 0x1f || (0x7f..=0x9f).contains(&(c as u32))) {
        return Decoded::Invalid;
    }
    Decoded::Text(text)
}

/// Parses the body of an OSC 7501 report (what follows `7501;`). None when the report must be
/// ignored or discarded (`ProgramStatusReport.parse`).
pub fn parse(body: &str) -> Option<Report> {
    if body.len() + MIN_FRAMING_BYTES > MAX_SEQUENCE_BYTES {
        return None;
    }
    let mut pairs: HashMap<&str, &str> = HashMap::new();
    for raw in body.split(':') {
        let Some((key, value)) = raw.split_once('=') else { continue };
        let (key, value) = (trim_ws(key), trim_ws(value));
        // A limit, not a syntax rule: it discards the whole report.
        if key.len() > MAX_KEY_BYTES {
            return None;
        }
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_lowercase()) {
            continue;
        }
        if !value.bytes().all(is_value_byte) {
            continue;
        }
        // Every occurrence is checked, so an earlier pair over a limit still discards.
        if !within_limits(key, value) {
            return None;
        }
        pairs.insert(key, value);
    }
    let state = match *pairs.get("state")? {
        "idle" => ReportState::Idle,
        "working" => ReportState::Working,
        "done" => ReportState::Done,
        "blocked" => ReportState::Blocked,
        "error" => ReportState::Error,
        "clear" => ReportState::Clear,
        _ => return None,
    };
    let id = match pairs.get("id") {
        Some(v) => parse_id(v)?,
        None => Vec::new(),
    };
    // Text is decoded for every report that carries it: undecodable text discards the report.
    let title = match decode_text(pairs.get("title").copied(), MAX_TITLE_DECODED) {
        Decoded::Invalid => return None,
        Decoded::Absent => None,
        Decoded::Text(t) => Some(t),
    };
    let msg = match decode_text(pairs.get("msg").copied(), MAX_MSG_DECODED) {
        Decoded::Invalid => return None,
        Decoded::Absent => None,
        Decoded::Text(t) => Some(t),
    };
    let kind = if state == ReportState::Blocked {
        pairs.get("kind").and_then(|k| match *k {
            "permission" => Some(Reason::NeedsApproval),
            "question" => Some(Reason::NeedsAnswer),
            "auth" => Some(Reason::NeedsLogin),
            _ => None,
        })
    } else {
        None
    };
    let progress = if matches!(state, ReportState::Working | ReportState::Blocked) {
        pairs.get("progress").filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).and_then(|p| p.parse::<u32>().ok()).filter(|n| *n <= 100).map(|n| n as u8)
    } else {
        None
    };
    let app = pairs.get("app").filter(|a| is_segment(a)).map(|a| a.to_string());
    Some(Report { state, id, kind, progress, app, title, msg })
}

/// One record: the latest report for an id, kept whole.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// The id path joined with `/`; empty for the root record.
    pub id: String,
    pub path: Vec<String>,
    pub state: State,
    pub message: Option<String>,
    pub progress: Option<u8>,
    pub title: Option<String>,
    pub app: Option<String>,
    /// When it was last written, for eviction and for breaking ties between equally urgent ones.
    pub serial: u64,
    pub updated: Instant,
}

/// What a batch did to the records.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Anything about the records differs.
    pub changed: bool,
    /// Records the program moved into a state they were not in (or rewrote after a clear), by
    /// key, in the order first reported, each in the state it ended in.
    pub announce: Vec<String>,
}

/// The records a session holds, one per id.
#[derive(Clone, Debug)]
pub struct Records {
    map: HashMap<String, Record>,
    serial: u64,
    capacity: usize,
}

impl Default for Records {
    fn default() -> Self {
        Records::with_capacity(MAX_RECORDS)
    }
}

impl Records {
    pub fn with_capacity(capacity: usize) -> Records {
        Records { map: HashMap::new(), serial: 0, capacity }
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn get(&self, key: &str) -> Option<&Record> {
        self.map.get(key)
    }

    pub fn keys(&self) -> HashSet<String> {
        self.map.keys().cloned().collect()
    }

    /// The serial of the most recent write.
    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// Applies reports in order and says what changed. A batch makes one change however many
    /// reports it holds.
    pub fn apply(&mut self, batch: &[Report]) -> Changes {
        if batch.is_empty() {
            return Changes::default();
        }
        // The state each reported record was in before the batch, read up front: which records an
        // earlier report evicted depends on how the batch was coalesced. Only reported keys are
        // looked at, so a flush costs by its reports, not by every record held.
        let mut reported: Vec<String> = Vec::new();
        let mut before: HashMap<String, Option<State>> = HashMap::new();
        for report in batch {
            let key = report.key();
            if !before.contains_key(&key) {
                before.insert(key.clone(), self.map.get(&key).map(|r| r.state));
                reported.push(key);
            }
        }
        let mut changed = false;
        for report in batch {
            changed |= self.apply_one(report);
        }
        let order = ClearOrder::new(batch);
        let mut announce = Vec::new();
        for key in reported {
            // A later report in the batch may have removed the record.
            let Some(record) = self.map.get(&key) else { continue };
            if before[&key].is_none_or(|b| !b.same_state(record.state)) || order.written_after_a_clear(&record.path) {
                announce.push(key);
            }
        }
        Changes { changed, announce }
    }

    /// Applies one report. True when what the records say changed: a record added, removed or
    /// rewritten with other content (a rewrite that says the same is not a change).
    fn apply_one(&mut self, report: &Report) -> bool {
        let key = report.key();
        let Some(state) = State::from_wire(report.state, report.kind) else {
            let before = self.map.len();
            if report.id.is_empty() {
                self.map.clear();
            } else {
                let prefix = format!("{key}/");
                self.map.retain(|k, _| *k != key && !k.starts_with(&prefix));
            }
            return self.map.len() != before;
        };
        let mut changed = false;
        if !self.map.contains_key(&key)
            && self.map.len() >= self.capacity
            && let Some(oldest) = self.map.values().min_by_key(|r| r.serial).map(|r| r.id.clone())
        {
            self.map.remove(&oldest);
            changed = true;
        }
        changed |= self.map.get(&key).is_none_or(|old| old.state != state || old.message != report.msg || old.progress != report.progress || old.title != report.title || old.app != report.app);
        self.serial += 1;
        self.map.insert(
            key.clone(),
            Record { id: key, path: report.id.clone(), state, message: report.msg.clone(), progress: report.progress, title: report.title.clone(), app: report.app.clone(), serial: self.serial, updated: Instant::now() },
        );
        changed
    }

    /// Removes records in these states written no later than `through`. True when any went.
    pub fn remove_states(&mut self, transient: bool, through: u64) -> bool {
        let before = self.map.len();
        self.map.retain(|_, r| {
            let is_transient = matches!(r.state, State::Working | State::Blocked(_) | State::Idle);
            is_transient != transient || r.serial > through
        });
        self.map.len() != before
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// Turns finished and failed records idle, keeping their text. The program did not write
    /// this, so they keep their serials. True when any changed.
    pub fn mark_seen(&mut self) -> bool {
        let mut changed = false;
        for r in self.map.values_mut() {
            if matches!(r.state, State::Done | State::Error) {
                r.state = State::Idle;
                changed = true;
            }
        }
        changed
    }

    /// A name a person can read: the titles (or, lacking those, the id segments) along the
    /// record's path, so a child reads as part of its parent. None for the root record.
    pub fn path_label(&self, record: &Record) -> Option<String> {
        if record.path.is_empty() {
            return None;
        }
        let mut names = Vec::new();
        for depth in 1..=record.path.len() {
            let title = if depth == record.path.len() { record.title.as_deref() } else { self.map.get(&record.path[..depth].join("/")).and_then(|r| r.title.as_deref()) };
            let name = title.map(sanitized).unwrap_or_default();
            names.push(if name.is_empty() { record.path[depth - 1].clone() } else { name });
        }
        Some(names.join(" \u{203A} "))
    }

    /// The app a record is shown with: its own, or its nearest ancestor's.
    pub fn effective_app(&self, record: &Record) -> Option<String> {
        record.app.clone().or_else(|| self.inherited_app(&record.path))
    }

    fn inherited_app(&self, path: &[String]) -> Option<String> {
        (0..path.len()).rev().find_map(|depth| self.map.get(&path[..depth].join("/")).and_then(|r| r.app.clone()))
    }

    /// The record most in need of the user; among equals the most recently written.
    pub fn most_urgent(&self) -> Option<&Record> {
        self.map.values().max_by_key(|r| (r.state.urgency(), r.serial))
    }

    /// Every record, oldest write first.
    pub fn ordered(&self) -> Vec<&Record> {
        let mut all: Vec<&Record> = self.map.values().collect();
        all.sort_by_key(|r| r.serial);
        all
    }
}

/// Tells which records were written after a clear of themselves or an ancestor within a batch.
/// Such a record is new even in the state the old one was. It depends only on the order of
/// writes and clears, not on what eviction did, so it comes out the same for a coalesced batch.
struct ClearOrder {
    first_clear: HashMap<String, usize>,
    last_write: HashMap<String, usize>,
}

impl ClearOrder {
    fn new(batch: &[Report]) -> ClearOrder {
        let (mut first_clear, mut last_write) = (HashMap::new(), HashMap::new());
        for (i, r) in batch.iter().enumerate() {
            if r.state == ReportState::Clear {
                first_clear.entry(r.key()).or_insert(i);
            } else {
                last_write.insert(r.key(), i);
            }
        }
        ClearOrder { first_clear, last_write }
    }

    fn written_after_a_clear(&self, path: &[String]) -> bool {
        let Some(write) = self.last_write.get(&path.join("/")) else { return false };
        // The root, each ancestor, and the record itself.
        (0..=path.len()).any(|depth| self.first_clear.get(&path[..depth].join("/")).is_some_and(|clear| clear < write))
    }
}

/// Reports the parser has read that have not been applied yet. A program can report as fast as
/// it can write, so reports with no other effect between them share one batch and one update
/// (`ProgramStatusReportBatch`). Each report replaces its record whole, so only a record's
/// latest matters, and it keeps its place at the position of its last write. A clear may remove
/// records other than its own, so nothing moves across one, except that a clear of everything
/// makes all before it moot and a repeated clear is a no-op. A flood cycling among a few
/// records holds one report per record however long it runs.
#[derive(Debug, Default)]
pub struct Batch {
    // In arrival order; None marks a report a later one for its record replaced.
    slots: Vec<Option<Report>>,
    live: usize,
    // Where each record's latest report is, for the reports since the last clear.
    by_key: HashMap<String, usize>,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Slots in use, replaced reports not yet reclaimed included. For tests.
    pub fn storage_count(&self) -> usize {
        self.slots.len()
    }

    /// Adds a report that came after every report already here.
    pub fn add(&mut self, report: Report) {
        let key = report.key();
        if report.state == ReportState::Clear {
            if self.slots.last().and_then(|s| s.as_ref()).is_some_and(|last| last.state == ReportState::Clear && last.id == report.id) {
                // Nothing was written since the same clear.
                return;
            }
            self.by_key.clear();
            if report.id.is_empty() {
                // Clears every record, so nothing earlier can matter.
                self.slots.clear();
                self.live = 0;
            }
            self.slots.push(Some(report));
            self.live += 1;
            return;
        }
        if let Some(prev) = self.by_key.get(&key).copied() {
            self.slots[prev] = None;
            self.live -= 1;
        }
        self.by_key.insert(key, self.slots.len());
        self.slots.push(Some(report));
        self.live += 1;
        if self.slots.len() > 2 * self.live {
            self.compact();
        }
    }

    /// The reports in the order they arrived; the batch is empty after.
    pub fn take(&mut self) -> Vec<Report> {
        let out: Vec<Report> = self.slots.drain(..).flatten().collect();
        self.by_key.clear();
        self.live = 0;
        out
    }

    fn compact(&mut self) {
        self.slots.retain(|s| s.is_some());
        self.by_key.clear();
        // Only reports after the last clear may be replaced.
        for (i, slot) in self.slots.iter().enumerate().rev() {
            let Some(report) = slot else { break };
            if report.state == ReportState::Clear {
                break;
            }
            self.by_key.entry(report.key()).or_insert(i);
        }
    }
}

/// The status text and colors for a state, as `cc-status` writes them (hex): a program using the
/// protocol looks like Claude Code with its hooks installed.
pub fn palette(state: ReportState) -> (&'static str, &'static str, &'static str) {
    use crate::cc_status::{IDLE_DOT, IDLE_TEXT, WAITING, WORKING};
    match state {
        ReportState::Idle => ("idle", IDLE_DOT, IDLE_TEXT),
        ReportState::Working => ("working", WORKING, WORKING),
        ReportState::Blocked => ("waiting", WAITING, WAITING),
        ReportState::Done => ("done", IDLE_DOT, IDLE_DOT),
        ReportState::Error | ReportState::Clear => ("error", "#ff3b30", "#ff3b30"),
    }
}

/// Removes invisible formatting characters (text direction overrides) and line separators, since
/// this text shows outside the terminal grid. Keeps the joiners that build emoji and shape
/// Persian and Indic text, and the tag characters in subdivision flags (`sanitized`).
pub fn sanitized(text: &str) -> String {
    text.chars()
        .filter(|c| match get_general_category(*c) {
            GeneralCategory::Format => matches!(*c as u32, 0x200C | 0x200D | 0xE0020..=0xE007F),
            GeneralCategory::LineSeparator | GeneralCategory::ParagraphSeparator => false,
            _ => true,
        })
        .collect()
}

fn reason_text(state: State) -> Option<String> {
    match state {
        State::Blocked(Some(r)) => Some(r.text().to_string()),
        _ => None,
    }
}

/// The detail a record shows: its message (or why it is blocked), and for a child its title too.
/// The root record's label is the window title already, so only a child's title adds anything.
pub fn detail_for(record: &Record) -> Option<String> {
    let message = record.message.as_deref().map(sanitized).or_else(|| reason_text(record.state));
    let title = record.title.as_deref().map(sanitized).filter(|t| !t.is_empty());
    let Some(title) = title.filter(|_| !record.path.is_empty()) else { return message };
    match message.filter(|m| !m.is_empty()) {
        None => Some(title),
        Some(m) => Some(format!("{title}: {m}")),
    }
}

/// One record as the tool shows it: what to call it and what it says, already sanitized and in
/// the session status vocabulary.
#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    pub key: String,
    pub is_root: bool,
    /// The path label, or for the root record its program's name.
    pub label: Option<String>,
    pub status: String,
    pub dot: Option<Rgb>,
    pub text: Option<Rgb>,
    pub progress: Option<u8>,
    pub detail: Option<String>,
    pub updated: Instant,
}

/// What to write to the tab status for the record that matters.
#[derive(Clone, Debug, PartialEq)]
pub enum StatusEffect {
    None,
    Show(Top),
    Clear,
}

/// The most urgent record, as the tab status takes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Top {
    pub state: ReportState,
    pub is_root: bool,
    /// The detail line (message, reason, or a child's title), None for none.
    pub detail: Option<String>,
    /// Claude Code is reporting and this record is its: the hook's facts combine with it.
    pub claude: bool,
}

/// What one change to the records asks of the screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Effects {
    pub status: StatusEffect,
    /// Set the bar to this (without telling the status's progress watchers).
    pub progress: Option<Progress>,
    /// The records that changed state, for notifications.
    pub announce: Vec<String>,
    pub changed: bool,
    /// Claude Code went back to working after the hook closed the turn: the turn flag is unknown.
    pub began_turn: bool,
    /// Claude Code is reporting its own status now.
    pub claude: bool,
}

impl Default for Effects {
    fn default() -> Self {
        Effects { status: StatusEffect::None, progress: None, announce: Vec::new(), changed: false, began_turn: false, claude: false }
    }
}

/// Owns a session's records and decides what the tab status and progress bar become
/// (`ProgramStatusController`). The tab status is shared with OSC 21337, triggers and the API:
/// whichever wrote last is what shows.
#[derive(Debug, Default)]
pub struct Controller {
    records: Records,
    /// Whether the tab status showing came from a record. Once something else writes it, changes
    /// the program did not report (a prompt, a keypress) must not overwrite it.
    pub showing: bool,
    /// Claude Code is reporting its own status. While it is, its hook's writes are facts
    /// combined with the records instead of a second writer. It starts with the first report
    /// that names Claude Code and lasts until it clears its own record, the program exits, a
    /// later prompt begins, or the terminal resets.
    claude: bool,
    claude_serial: u64,
    /// The progress a record last put on the bar; None when the bar is not the records' to change.
    owned: Option<Progress>,
    /// When the records changed a bar they did not put there (pausing or reddening an OSC 9;4
    /// bar), what it was, so it can be given back.
    borrowed: Option<Progress>,
}

impl Controller {
    pub fn new(capacity: usize) -> Controller {
        Controller { records: Records::with_capacity(capacity), ..Default::default() }
    }

    pub fn records(&self) -> &Records {
        &self.records
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn claude_reporting(&self) -> bool {
        self.claude
    }

    /// The serial of the most recent record write (for `command_did_end`).
    pub fn serial(&self) -> u64 {
        self.records.serial()
    }

    /// Reports from the program, in order. The records change once, the status is set once, and
    /// a record whose state changed is announced once, in the state it ended in.
    /// `screen` is the bar now; `turn_open` is the Claude Code hook's turn flag.
    pub fn handle(&mut self, reports: &[Report], screen: Progress, turn_open: Option<bool>) -> Effects {
        if reports.is_empty() {
            return Effects { claude: self.claude, ..Default::default() };
        }
        let root_before = self.records.get("").map(|r| r.state);
        let changes = self.records.apply(reports);
        self.note_claude(reports);
        let began_turn = self.claude
            && matches!(root_before, Some(State::Done | State::Idle))
            && self.records.get("").is_some_and(|r| r.state == State::Working && self.records.effective_app(r).as_deref() == Some(CLAUDE_CODE_APP))
            && turn_open == Some(false);
        let mut fx = self.refresh(true, screen);
        fx.announce = changes.announce;
        fx.changed = changes.changed;
        fx.began_turn = began_turn;
        fx
    }

    fn note_claude(&mut self, reports: &[Report]) {
        for r in reports {
            if r.state == ReportState::Clear && r.id.is_empty() {
                // Claude Code clears everything as it exits.
                self.claude = false;
            } else if r.app.as_deref() == Some(CLAUDE_CODE_APP) {
                self.claude = true;
                self.claude_serial = self.records.serial();
            }
        }
    }

    /// The program exited or a new prompt began after the write with serial `through`: working,
    /// blocked and idle records end with it; done and error stay until the user has seen them.
    /// The caller has cleared the tab status, so whatever survives is shown again.
    pub fn command_did_end(&mut self, through: u64, screen: Progress) -> Effects {
        if self.claude_serial <= through {
            self.claude = false;
        }
        let changed = self.records.remove_states(true, through);
        let mut fx = self.status_was_cleared(screen);
        fx.changed = changed;
        fx
    }

    /// Something cleared the tab status without saying anything about the records.
    pub fn status_was_cleared(&mut self, screen: Progress) -> Effects {
        self.showing = false;
        let show = !self.records.is_empty();
        self.refresh(show, screen)
    }

    /// The user pressed a key: results that waited for them have been seen.
    pub fn user_did_press_key(&mut self, screen: Progress) -> Effects {
        if !self.records.mark_seen() {
            return Effects { claude: self.claude, ..Default::default() };
        }
        let showing = self.showing;
        let mut fx = self.refresh(showing, screen);
        fx.changed = true;
        fx
    }

    /// A full reset (RIS) or a restarted program removes every record.
    pub fn remove_all(&mut self, screen: Progress) -> Effects {
        self.claude = false;
        let changed = !self.records.is_empty();
        self.records.clear();
        let showing = self.showing;
        let mut fx = self.refresh(showing, screen);
        fx.changed = changed;
        fx
    }

    /// Something other than a record set the tab status.
    pub fn other_writer_did_set_status(&mut self) {
        self.showing = false;
    }

    /// A reset stopped the bar behind this controller's back: forget what it set and put the bar
    /// back for whatever records survived.
    pub fn progress_was_reset(&mut self) -> Effects {
        self.owned = None;
        self.borrowed = None;
        self.refresh(false, Progress::Stopped)
    }

    /// The program reported progress through OSC 9;4, which now owns the bar.
    pub fn progress_protocol_did_report(&mut self) {
        self.owned = None;
        self.borrowed = None;
    }

    fn top(&self, record: &Record) -> Top {
        Top { state: record.state.wire(), is_root: record.path.is_empty(), detail: detail_for(record), claude: self.claude && self.records.effective_app(record).as_deref() == Some(CLAUDE_CODE_APP) }
    }

    /// Brings the bar, and the tab status when `showing_status`, in line with the most urgent
    /// record. With no records left, a status the records put up is cleared.
    fn refresh(&mut self, showing_status: bool, screen: Progress) -> Effects {
        let record = self.records.most_urgent().cloned();
        let mut fx = Effects { claude: self.claude, ..Default::default() };
        if showing_status {
            if let Some(r) = &record {
                fx.status = StatusEffect::Show(self.top(r));
                self.showing = true;
            } else if self.showing {
                fx.status = StatusEffect::Clear;
                self.showing = false;
            }
        }
        fx.progress = match &record {
            Some(r) => self.update_bar(r, screen),
            None => self.release_bar(),
        };
        fx
    }

    fn update_bar(&mut self, record: &Record, screen: Progress) -> Option<Progress> {
        let current = self.owned.unwrap_or(screen);
        let pct = current.percentage();
        match record.state {
            State::Working => match (record.progress, self.borrowed) {
                (Some(p), _) => self.take_bar(Progress::Success(p)),
                // The block or error that changed someone else's bar is gone: give it back.
                (None, Some(b)) => self.give_back(b),
                // Each report replaces its record whole, so no progress shows none.
                (None, None) => self.release_bar(),
            },
            State::Blocked(_) => match (record.progress, pct) {
                (Some(p), _) => self.take_bar(Progress::Warning(p)),
                // Keep the percentage showing and mark it paused, as OSC 9;4;4 does.
                (None, Some(c)) => self.borrow_bar(Progress::Warning(c), screen),
                // A spinner has no amount to keep, so it pauses as a spinner.
                (None, None) if current.visible() => self.borrow_bar(Progress::PausedIndeterminate, screen),
                (None, None) => None,
            },
            State::Error => {
                if self.owned.is_some() {
                    match pct {
                        Some(c) => self.borrow_bar(Progress::ErrorAt(c), screen),
                        None => self.borrow_bar(Progress::Error, screen),
                    }
                } else {
                    None
                }
            }
            State::Done | State::Idle => self.release_bar(),
        }
    }

    fn take_bar(&mut self, p: Progress) -> Option<Progress> {
        self.borrowed = None;
        self.set_owned(p)
    }

    /// Changes how the bar looks without being its source. Remembers what it was if the
    /// records did not put it there.
    fn borrow_bar(&mut self, p: Progress, screen: Progress) -> Option<Progress> {
        if self.owned.is_none() {
            self.borrowed = Some(screen);
        }
        self.set_owned(p)
    }

    fn set_owned(&mut self, p: Progress) -> Option<Progress> {
        if self.owned == Some(p) {
            return None;
        }
        self.owned = Some(p);
        Some(p)
    }

    /// Restores a bar the records borrowed and stops being responsible for it.
    fn give_back(&mut self, original: Progress) -> Option<Progress> {
        let changed = self.owned != Some(original);
        self.owned = None;
        self.borrowed = None;
        changed.then_some(original)
    }

    /// The records are done with the bar. One they put up comes down; one they only paused or
    /// reddened goes back to what its owner last said.
    fn release_bar(&mut self) -> Option<Progress> {
        self.owned?;
        if let Some(b) = self.borrowed {
            return self.give_back(b);
        }
        self.owned = None;
        Some(Progress::Stopped)
    }

    /// Every record as the tool shows it, oldest write first. `facts` are the hook's, given only
    /// while Claude Code reports; the root record then says what the tab says.
    pub fn display(&self, facts: Option<&HookFacts>) -> Vec<Display> {
        self.records.ordered().into_iter().map(|r| self.display_one(r, facts)).collect()
    }

    fn display_one(&self, record: &Record, facts: Option<&HookFacts>) -> Display {
        let (mut status, mut dot, mut text) = palette(record.state.wire());
        let is_root = record.path.is_empty();
        let label = if is_root { self.records.effective_app(record) } else { self.records.path_label(record) };
        let mut detail = record.message.as_deref().map(sanitized).or_else(|| reason_text(record.state));
        // Claude Code's own row says what the tab says; its agents' rows are theirs.
        if is_root && let Some(facts) = facts.filter(|_| self.claude && self.records.effective_app(record).as_deref() == Some(CLAUDE_CODE_APP)) {
            match resolve_overlay(record.state.wire(), true, record.message.as_deref().is_some_and(|m| !m.is_empty()), facts) {
                OverlayResolution::AsReported => {}
                OverlayResolution::Background(n) => {
                    (status, dot, text) = ("background", crate::cc_status::BACKGROUND, crate::cc_status::BACKGROUND);
                    detail = Some(crate::cc_status::background_detail(n));
                }
                OverlayResolution::Detail(m) => detail = Some(m),
            }
        }
        Display {
            key: record.id.clone(),
            is_root,
            label,
            status: status.to_string(),
            dot: crate::status_tool::srgb_color(dot),
            text: crate::status_tool::srgb_color(text),
            progress: record.progress,
            detail,
            updated: record.updated,
        }
    }
}

/// Rate-limits the notifications one session's records cause: a program can change state as fast
/// as it can write. The first goes out at once. Later ones inside the interval are held, newest
/// per record, and go out together as one notification with a line per record when the interval
/// ends, so no task that needs the user is lost behind another (`ProgramStatusNotifier`).
#[derive(Debug)]
pub struct Notifier {
    interval: Duration,
    last_post: Option<Instant>,
    // Held descriptions, in the order their records first changed.
    keys: Vec<String>,
    held: HashMap<String, String>,
    // When the one outstanding timer fires. Tracked apart from `held`, which `retain` can empty
    // while the timer is still due; a second timer for that deadline would post twice at once.
    due: Option<Instant>,
}

impl Default for Notifier {
    fn default() -> Self {
        Notifier::new(NOTICE_INTERVAL)
    }
}

impl Notifier {
    pub fn new(interval: Duration) -> Notifier {
        Notifier { interval, last_post: None, keys: Vec::new(), held: HashMap::new(), due: None }
    }

    /// A record changed state. Returns the text to post now, or holds it.
    pub fn notify(&mut self, now: Instant, key: &str, description: String) -> Option<String> {
        if self.due.is_none() && self.last_post.is_none_or(|p| now.saturating_duration_since(p) >= self.interval) {
            self.last_post = Some(now);
            return Some(description);
        }
        if self.held.insert(key.to_string(), description).is_none() {
            self.keys.push(key.to_string());
        }
        if self.due.is_none() {
            let from = self.last_post.unwrap_or(now);
            self.due = Some(from + self.interval);
        }
        None
    }

    /// Drops what is held for records other than these: a held notification describes a state its
    /// record may since have left, or the record may be gone.
    pub fn retain(&mut self, keys: &HashSet<String>) {
        if self.held.is_empty() {
            return;
        }
        self.keys.retain(|k| keys.contains(k));
        self.held.retain(|k, _| keys.contains(k));
    }

    /// When held notifications are due, if any timer waits.
    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }

    /// Posts what is held once its time has come: one text, a line per record.
    pub fn tick(&mut self, now: Instant) -> Option<String> {
        if self.due.is_none_or(|d| d > now) {
            return None;
        }
        self.due = None;
        let lines: Vec<String> = self.keys.drain(..).filter_map(|k| self.held.remove(&k)).collect();
        self.held.clear();
        if lines.is_empty() {
            return None;
        }
        self.last_post = Some(now);
        Some(lines.join("\n"))
    }
}

/// What a notification says about one record (`programStatusRecordDidChangeState`): the status
/// alone for the root record, the task's name too for a child.
pub fn notice_text(label: Option<&str>, is_root: bool, status: &str) -> String {
    let shown = crate::status_tool::display_status(status);
    match label.filter(|l| !l.is_empty() && !is_root) {
        None => format!("Status changed to \u{201c}{shown}\u{201d}"),
        Some(l) => format!("{l} changed to \u{201c}{shown}\u{201d}"),
    }
}

/// One record listed under its session in Session Status (`ToolStatus.ChildRow`).
#[derive(Clone, Debug, PartialEq)]
pub struct ChildRow {
    /// The session the record belongs to; in a merged workgroup, maybe a member other than the
    /// one the row above stands for.
    pub session: u64,
    /// The record's id path, empty for the root record. Labels can repeat, so this tells rows
    /// apart.
    pub key: String,
    pub label: String,
    pub status: String,
    pub dot: Option<Rgb>,
    pub text: Option<Rgb>,
    pub progress: Option<u8>,
    pub detail: Option<String>,
    pub updated: Instant,
    pub snoozed: bool,
}

/// The status as a child row shows it, with the record's progress.
pub fn child_status_text(child: &ChildRow) -> String {
    let status = crate::status_tool::display_status(&child.status);
    match child.progress {
        Some(p) => format!("{status} \u{00B7} {p}%"),
        None => status,
    }
}

/// The label of a child row (`childRow`): the member's name before the record's own label in a
/// merged workgroup, "Overall" for a lone root record.
pub fn child_label(member: Option<&str>, record: &Display) -> String {
    let own = if record.is_root { None } else { record.label.as_deref() };
    match (member, own) {
        (Some(m), Some(o)) => format!("{m} \u{203A} {o}"),
        (Some(m), None) => m.to_string(),
        (None, Some(o)) => o.to_string(),
        (None, None) => record.label.clone().unwrap_or_else(|| "Overall".to_string()),
    }
}

/// Orders a session's children the way sessions are ordered (by the user's priorities, most
/// recent first among equals) and splits off what does not fit under the cap.
pub fn child_rows(mut candidates: Vec<ChildRow>, limit: usize, priority: &dyn Fn(&str) -> usize) -> (Vec<ChildRow>, Vec<ChildRow>) {
    candidates.sort_by(|a, b| {
        // A snoozed peer's children sink, like snoozed sessions.
        a.snoozed.cmp(&b.snoozed).then_with(|| priority(&a.status).cmp(&priority(&b.status))).then_with(|| b.updated.cmp(&a.updated)).then_with(|| a.label.cmp(&b.label))
    });
    let hidden = if candidates.len() > limit { candidates.split_off(limit) } else { Vec::new() };
    (candidates, hidden)
}

/// The "+N" row's tooltip: each hidden child and its status.
pub fn more_tooltip(hidden: &[ChildRow]) -> String {
    hidden.iter().map(|c| format!("{}: {}", c.label, child_status_text(c))).collect::<Vec<_>>().join("\n")
}

/// What one session holds of the protocol: its records, the reports read but not yet applied,
/// and its notification limiter.
#[derive(Debug, Default)]
pub struct Session {
    pub controller: Controller,
    pub batch: Batch,
    pub notifier: Notifier,
    /// Moves when the records change, so the tool redraws.
    pub generation: u64,
    /// The tab status generation the records last wrote, so a status they set does not also post
    /// the session-level pattern notification (each record announced itself).
    pub wrote_gen: u64,
}

// The screen's side: reading reports out of the stream and applying what the controller asks.
impl crate::screen::Screen {
    /// An OSC 7501 body. The query is answered at once; a valid report waits in the batch until
    /// the stream reaches something else that acts, so a flood costs one update.
    pub(crate) fn program_status_osc(&mut self, body: &str) {
        if is_query(body) {
            self.replies.extend_from_slice(QUERY_REPLY);
            return;
        }
        if let Some(report) = parse(body) {
            self.program_status.batch.add(report);
        }
    }

    /// Applies the reports waiting in the batch (before another sequence acts, and at the end of
    /// a read).
    pub(crate) fn flush_program_status(&mut self) -> bool {
        if self.program_status.batch.is_empty() {
            return false;
        }
        let reports = self.program_status.batch.take();
        let fx = self.program_status.controller.handle(&reports, self.progress, self.tab_status.turn_open);
        self.apply_program_status(fx)
    }

    /// The tab status as the records leave it, the bar, and the announcements. True when the
    /// tab status changed.
    pub(crate) fn apply_program_status(&mut self, fx: Effects) -> bool {
        if !fx.claude {
            self.agent_overlay.reset();
        }
        if fx.began_turn {
            self.agent_overlay.last_message = None;
            self.tab_status.turn_open = None;
        }
        let mut changed = false;
        match fx.status {
            StatusEffect::None => {}
            StatusEffect::Show(top) => {
                let report = crate::claude_code::AgentReport { state: top.state, is_root: top.is_root, message: top.detail };
                changed = self.agent_overlay.apply_report(report, top.claude, &mut self.tab_status, &mut self.tab_status_ctl);
            }
            StatusEffect::Clear => {
                self.agent_overlay.reset();
                changed = self.tab_status_ctl.apply(&mut self.tab_status, crate::tabstatus::Update { pairs: crate::tabstatus::Update::clear(), ..Default::default() });
            }
        }
        if changed {
            self.tab_status_ctl.clear_acknowledged();
            self.tab_status_changed();
            self.program_status.wrote_gen = self.tab_status_gen;
        }
        if let Some(p) = fx.progress {
            self.set_progress_from_records(p);
        }
        if fx.changed {
            self.program_status.generation += 1;
        }
        if !fx.announce.is_empty() {
            let shown = self.program_status_display();
            let told: Vec<(String, Option<String>, bool, String)> = fx.announce.iter().filter_map(|k| shown.iter().find(|d| d.key == *k)).map(|d| (d.key.clone(), d.label.clone(), d.is_root, d.status.clone())).collect();
            self.requests.push(crate::screen::Request::ProgramStatusAnnounce(told));
        }
        changed
    }

    /// The records as the tool shows them.
    pub fn program_status_display(&self) -> Vec<Display> {
        let facts = self.agent_overlay.reporting.then(|| HookFacts { turn_open: self.tab_status.turn_open, background_tasks: self.tab_status.background_tasks, last_message: self.agent_overlay.last_message.clone() });
        self.program_status.controller.display(facts.as_ref())
    }

    /// A record set the status showing now, and nothing has written it since: the tool leaves
    /// the session row's detail to the child that carries it.
    pub fn program_status_showing(&self) -> bool {
        self.program_status.controller.showing
    }

    /// A new prompt began or the program exited, after the status was cleared: transient records
    /// end, finished ones stay and show again.
    pub(crate) fn program_status_command_ended(&mut self) {
        self.flush_program_status();
        let through = self.program_status.controller.serial();
        let fx = self.program_status.controller.command_did_end(through, self.progress);
        self.apply_program_status_quietly(fx);
    }

    /// A reset or a restarted program: every record goes, and a status the records showed.
    pub(crate) fn program_status_removed(&mut self) {
        self.program_status.batch.take();
        let fx = self.program_status.controller.remove_all(self.progress);
        self.apply_program_status_quietly(fx);
    }

    /// The bar was reset behind the records' back.
    pub(crate) fn program_status_bar_reset(&mut self) {
        let fx = self.program_status.controller.progress_was_reset();
        self.apply_program_status_quietly(fx);
    }

    /// A restored status is the one the user already had, not news: nothing is announced.
    fn apply_program_status_quietly(&mut self, mut fx: Effects) -> bool {
        fx.announce.clear();
        self.apply_program_status(fx)
    }

    /// A key was pressed: finished records turn idle. True when that changed the tab status.
    pub(crate) fn program_status_key(&mut self) -> bool {
        let fx = self.program_status.controller.user_did_press_key(self.progress);
        self.apply_program_status_quietly(fx)
    }

    /// Sets the bar for the records: through the one setter, but not as an OSC 9;4 report, so
    /// it starts no 15 second timeout and ends nothing a status waits on.
    fn set_progress_from_records(&mut self, p: Progress) {
        self.set_progress_quietly(p);
    }

    /// The next time held notifications are due.
    pub fn program_status_deadline(&self) -> Option<Instant> {
        self.program_status.notifier.deadline()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(text: &str) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    fn rep(body: &str) -> Report {
        parse(body).unwrap_or_else(|| panic!("{body} should parse"))
    }

    fn state_of(body: &str) -> Option<ReportState> {
        parse(body).map(|r| r.state)
    }

    #[test]
    fn grammar_and_limits_follow_the_spec() {
        let r = rep(&format!("state=blocked:kind=permission:app=terraform:progress=40:id=a/b:title={}:msg={}", b64("Plan"), b64("Apply?")));
        assert_eq!((r.state, r.kind, r.app.as_deref(), r.progress), (ReportState::Blocked, Some(Reason::NeedsApproval), Some("terraform"), Some(40)));
        assert_eq!((r.id.clone(), r.title.as_deref(), r.msg.as_deref()), (vec!["a".to_string(), "b".to_string()], Some("Plan"), Some("Apply?")));
        assert_eq!(rep("state=blocked:kind=permission:app=terraform:msg=QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/").msg.as_deref(), Some("Apply 3 to add, 1 to change, 0 to destroy?"));
        let min = rep("state=working");
        assert!(min.id.is_empty() && min.msg.is_none());
        // Missing or unknown state, and the query itself, are no report.
        assert!(parse(&format!("msg={}", b64("hi"))).is_none() && parse("state=sleeping").is_none() && parse("").is_none() && parse("?").is_none());
        assert!(is_query("?") && is_query(" ? ") && !is_query("state=idle"));
        assert_eq!(state_of(" state = done "), Some(ReportState::Done));
        // Bad pairs are skipped: no =, empty key, uppercase key, a value byte outside the set.
        let r = rep("bogus:=x:STATE=idle:app=has space:state=working");
        assert_eq!((r.state, r.app), (ReportState::Working, None));
        assert_eq!(state_of("state=idle:future=1"), Some(ReportState::Idle));
        assert_eq!(state_of("state=idle:state=error"), Some(ReportState::Error));
        // Padding is optional.
        assert_eq!(rep("state=idle:msg=YWI").msg.as_deref(), Some("ab"));
        assert_eq!(rep("state=idle:msg=YWI=").msg.as_deref(), Some("ab"));
        // Bad base64, control characters and bad UTF-8 discard the report, even when unused.
        assert!(parse("state=idle:msg=Y").is_none() && parse("state=idle:msg=====").is_none() && parse("state=clear:msg=Y").is_none());
        for bad in ["a\nb", "a\u{1b}b", "a\u{85}b"] {
            assert!(parse(&format!("state=idle:msg={}", b64(bad))).is_none(), "{bad:?}");
        }
        assert!(parse("state=idle:title=/+4=").is_none());
        // Ids.
        assert!(parse("state=idle:id=a//b").is_none() && parse("state=idle:id=/a").is_none() && parse("state=idle:id=").is_none());
        assert!(parse(&format!("state=idle:id={}", "x".repeat(33))).is_none());
        let eight = vec!["a"; 8].join("/");
        assert_eq!(rep(&format!("state=idle:id={eight}")).id.len(), 8);
        assert!(parse(&format!("state=idle:id={eight}/a")).is_none());
        assert!(parse(&format!("state=idle:id={}", vec!["x".repeat(30); 5].join("/"))).is_none());
        // Kind only with blocked, progress only with working or blocked, whole numbers 0 to 100.
        assert!(rep("state=working:kind=permission").kind.is_none());
        assert_eq!(rep("state=blocked:kind=auth").kind, Some(Reason::NeedsLogin));
        assert_eq!(rep("state=blocked:kind=question").kind, Some(Reason::NeedsAnswer));
        assert_eq!(rep("state=blocked:kind=telepathy").kind, None);
        assert_eq!(rep("state=working:progress=0").progress, Some(0));
        assert_eq!(rep("state=blocked:progress=100").progress, Some(100));
        for none in ["state=done:progress=50", "state=working:progress=101", "state=working:progress=-1", "state=working:progress=5.5", "state=working:progress=+5"] {
            assert_eq!(rep(none).progress, None, "{none}");
        }
        assert_eq!(state_of("state=working:progress=+5"), Some(ReportState::Working));
        // App.
        assert_eq!(rep("state=idle:app=a/b").app, None);
        assert_eq!(rep("state=idle:app=claude-code").app.as_deref(), Some("claude-code"));
        assert!(parse(&format!("state=idle:app={}", "a".repeat(33))).is_none());
        // Limits discard the whole report: key, msg, title, an earlier pair, the sequence.
        assert!(parse(&format!("state=idle:{}=1", "k".repeat(17))).is_none() && parse(&format!("state=idle:{}=1", "k".repeat(16))).is_some());
        let max_msg = "a".repeat(2048);
        assert_eq!(rep(&format!("state=idle:msg={}", b64(&max_msg))).msg, Some(max_msg.clone()));
        assert!(parse(&format!("state=idle:msg={}", b64(&format!("{max_msg}a")))).is_none());
        let max_title = "a".repeat(192);
        assert_eq!(rep(&format!("state=idle:title={}", b64(&max_title))).title, Some(max_title.clone()));
        assert!(parse(&format!("state=idle:title={}", b64(&format!("{max_title}a")))).is_none());
        assert!(parse(&format!("state=idle:msg={}:msg={}", b64(&"a".repeat(2100)), b64("ok"))).is_none());
        assert!(parse(&format!("state=idle:pad={}", "x".repeat(4096))).is_none());
    }

    #[test]
    fn the_feature_query_is_answered() {
        let mut s = crate::screen::Screen::new(20, 4);
        assert_eq!(s.feed(b"\x1b]7501;?\x1b\\"), QUERY_REPLY);
        assert_eq!(s.feed(b"\x1b]7501;?\x07"), QUERY_REPLY);
        assert!(s.feed(b"\x1b]7501;state=working\x07").is_empty(), "a report is never answered");
        // A program in a tmux integration pane hears it too: tmux does not know the query.
        let mut p = crate::pane::Pane::tmux(5, 1, 3, 20, 4);
        p.tmux_io().unwrap().push_output(b"\x1b]7501;?\x1b\\");
        assert!(p.pump());
        assert_eq!(p.tmux_io().unwrap().take_input(), QUERY_REPLY);
        // And only that: a report in a tmux pane is read, never answered.
        p.tmux_io().unwrap().push_output(b"\x1b]7501;state=working\x07");
        assert!(p.pump());
        assert!(p.tmux_io().unwrap().take_input().is_empty());
        assert_eq!(p.own().tab_status.status.as_deref(), Some("working"));
    }

    fn feed(s: &mut crate::screen::Screen, body: &str) {
        s.feed(format!("\x1b]7501;{body}\x07").as_bytes());
    }

    #[test]
    fn the_most_urgent_record_is_the_tab_status() {
        let mut s = crate::screen::Screen::new(20, 4);
        feed(&mut s, "state=working");
        assert_eq!(s.tab_status.status.as_deref(), Some("working"));
        feed(&mut s, &format!("state=done:id=us:msg={}", b64("Shipped")));
        assert_eq!((s.tab_status.status.as_deref(), s.tab_status.detail.as_deref()), (Some("done"), Some("Shipped")));
        feed(&mut s, "state=blocked:id=eu:kind=question");
        assert_eq!((s.tab_status.status.as_deref(), s.tab_status.detail.as_deref()), (Some("waiting"), Some("Waiting for an answer")));
        feed(&mut s, "state=error:id=ap");
        assert_eq!(s.tab_status.status.as_deref(), Some("waiting"), "blocked outranks error");
        // Equally urgent: the most recent write wins.
        let mut t = crate::screen::Screen::new(20, 4);
        feed(&mut t, &format!("state=working:id=a:msg={}", b64("one")));
        feed(&mut t, &format!("state=working:id=b:msg={}", b64("two")));
        assert_eq!(t.tab_status.detail.as_deref(), Some("two"));
        feed(&mut t, &format!("state=working:id=a:msg={}", b64("three")));
        assert_eq!(t.tab_status.detail.as_deref(), Some("three"));
        // Clearing the last record clears the status the records put up.
        feed(&mut t, "state=clear");
        assert!(t.tab_status.status.is_none());
        // A child's title leads its detail; the root's does not.
        let mut c = crate::screen::Screen::new(20, 4);
        feed(&mut c, &format!("state=working:id=build:title={}:msg={}", b64("Build"), b64("Linking")));
        assert_eq!(c.tab_status.detail.as_deref(), Some("Build: Linking"));
        feed(&mut c, &format!("state=working:title={}:msg={}", b64("Root"), b64("Hi")));
        assert_eq!(c.tab_status.detail.as_deref(), Some("Hi"), "the root is the more recent write, and its title is not shown");
    }

    #[test]
    fn done_and_error_survive_the_prompt_and_exit() {
        let mut s = crate::screen::Screen::new(20, 4);
        feed(&mut s, "state=working:id=a");
        feed(&mut s, "state=error:id=b");
        feed(&mut s, "state=done:id=c");
        // A new prompt ends working records and leaves what finished, shown again.
        s.feed(b"\x1b]133;A\x07");
        let keys: Vec<String> = s.program_status_display().into_iter().map(|d| d.key).collect();
        assert_eq!(keys, ["b", "c"]);
        assert_eq!(s.tab_status.status.as_deref(), Some("error"));
        // The program exiting does the same.
        feed(&mut s, "state=working:id=d");
        s.program_ended();
        let keys: Vec<String> = s.program_status_display().into_iter().map(|d| d.key).collect();
        assert_eq!(keys, ["b", "c"]);
        assert_eq!(s.tab_status.status.as_deref(), Some("error"));
        // A key turns them idle, keeping the message.
        assert!(s.acknowledge_status_key());
        assert_eq!(s.tab_status.status.as_deref(), Some("idle"));
        assert!(s.program_status_display().iter().all(|d| d.status == "idle"));
        // A report written after the prompt survives the prompt's own cleanup.
        let mut t = crate::screen::Screen::new(20, 4);
        feed(&mut t, "state=working:id=a");
        t.feed(b"\x1b]133;A\x07");
        feed(&mut t, "state=working:id=late");
        assert_eq!(t.program_status_display().len(), 1);
        // A full reset removes every record and the status they showed.
        feed(&mut t, "state=done:id=x");
        t.feed(b"\x1bc");
        assert!(t.program_status_display().is_empty());
        assert!(t.tab_status.status.is_none());
    }

    #[test]
    fn another_writer_keeps_the_status_it_set() {
        let mut s = crate::screen::Screen::new(20, 4);
        feed(&mut s, "state=done:id=a");
        assert!(s.program_status_showing());
        s.feed(b"\x1b]21337;status=Custom\x07");
        assert!(!s.program_status_showing());
        assert!(!s.acknowledge_status_key());
        assert_eq!(s.tab_status.status.as_deref(), Some("Custom"), "a keypress never overwrites it");
        feed(&mut s, "state=working:id=a");
        assert_eq!(s.tab_status.status.as_deref(), Some("working"), "a new report does");
        assert!(s.program_status_showing());
    }

    fn bar(s: &crate::screen::Screen) -> Progress {
        s.progress
    }

    #[test]
    fn records_drive_the_bar_without_starting_9_4() {
        let mut s = crate::screen::Screen::new(20, 4);
        let generation = s.progress_gen;
        feed(&mut s, "state=working:progress=40");
        assert_eq!(bar(&s), Progress::Success(40));
        assert_eq!(s.progress_gen, generation, "no OSC 9;4 timeout starts for a record's bar");
        feed(&mut s, "state=blocked:progress=40");
        assert_eq!(bar(&s), Progress::Warning(40));
        feed(&mut s, "state=working");
        assert_eq!(bar(&s), Progress::Stopped, "no progress shows none");
        feed(&mut s, "state=working:progress=70");
        feed(&mut s, "state=done");
        assert_eq!(bar(&s), Progress::Stopped);
        // A bar from OSC 9;4 is left alone by records without progress, paused while blocked,
        // reddened by an error, and given back as it was.
        s.feed(b"\x1b]9;4;1;30\x07");
        feed(&mut s, "state=working");
        assert_eq!(bar(&s), Progress::Success(30));
        feed(&mut s, "state=blocked");
        assert_eq!(bar(&s), Progress::Warning(30));
        feed(&mut s, "state=working");
        assert_eq!(bar(&s), Progress::Success(30), "given back as it was");
        s.feed(b"\x1b]9;4;3\x07");
        feed(&mut s, "state=blocked");
        assert_eq!(bar(&s), Progress::PausedIndeterminate);
        feed(&mut s, "state=idle");
        assert_eq!(bar(&s), Progress::Indeterminate);
        // OSC 9;4 takes the bar over from the records.
        feed(&mut s, "state=working:progress=10");
        s.feed(b"\x1b]9;4;1;55\x07");
        feed(&mut s, "state=done");
        assert_eq!(bar(&s), Progress::Success(55), "the records no longer own it");
        // A status that waits for the bar to end is not started or ended by a record's bar.
        let mut t = crate::screen::Screen::new(20, 4);
        t.apply_tab_status_update(crate::tabstatus::Update { pairs: vec![("status".into(), "Busy".into())], ..Default::default() });
        feed(&mut t, "state=working:progress=5");
        feed(&mut t, "state=done");
        assert_eq!(t.tab_status.status.as_deref(), Some("done"), "only the record wrote the status");
    }

    #[test]
    fn a_status_flood_keeps_one_report_per_record() {
        let mut batch = Batch::default();
        for i in 0..1_000_000u32 {
            let (id, state) = if i % 2 == 0 { ("a", ReportState::Working) } else { ("b", ReportState::Blocked) };
            batch.add(Report { state, id: vec![id.to_string()], kind: None, progress: None, app: None, title: None, msg: Some(i.to_string()) });
            assert!(batch.storage_count() <= 6, "storage stays small ({})", batch.storage_count());
        }
        let reports = batch.take();
        assert_eq!(reports.len(), 2);
        assert_eq!((reports[0].msg.as_deref(), reports[1].msg.as_deref()), (Some("999998"), Some("999999")), "each at the place of its last write");
        // One update for the whole flood: the status is set once, announced once per record.
        let mut c = Controller::new(MAX_RECORDS);
        let fx = c.handle(&reports, Progress::Stopped, None);
        assert_eq!(c.records().len(), 2);
        assert!(matches!(fx.status, StatusEffect::Show(ref t) if t.state == ReportState::Blocked));
        assert_eq!(fx.announce, ["a", "b"]);
        // Through the parser: one status write for a burst in one read.
        let mut s = crate::screen::Screen::new(20, 4);
        let burst: String = (0..2000).map(|i| format!("\x1b]7501;state={}:id=r{}\x07", if i % 2 == 0 { "working" } else { "done" }, i % 3)).collect();
        s.feed(burst.as_bytes());
        assert_eq!(s.program_status.controller.records().len(), 3);
        assert_eq!(s.program_status.generation, 1, "one update for the whole read");
        // Clears are barriers: nothing moves across one, a root clear drops what is before it.
        let mut b = Batch::default();
        b.add(rep("state=working:id=a"));
        b.add(rep("state=clear:id=a"));
        b.add(rep("state=clear:id=a"));
        b.add(rep("state=working:id=a"));
        b.add(rep("state=working:id=a"));
        assert_eq!(b.take().len(), 3, "write, one clear, write");
        let mut b = Batch::default();
        b.add(rep("state=working:id=a"));
        b.add(rep("state=clear"));
        assert_eq!(b.take().len(), 1);
    }

    #[test]
    fn a_batch_matches_applying_every_report() {
        let reports: Vec<Report> = ["state=working:id=a", "state=blocked:id=b", "state=working:id=a:msg=eA", "state=clear:id=b", "state=done:id=b", "state=working:id=c", "state=done:id=a"].iter().map(|b| rep(b)).collect();
        let mut one_by_one = Records::default();
        for r in &reports {
            one_by_one.apply(std::slice::from_ref(r));
        }
        let mut batch = Batch::default();
        for r in &reports {
            batch.add(r.clone());
        }
        let mut coalesced = Records::default();
        coalesced.apply(&batch.take());
        let view = |r: &Records| {
            let mut v: Vec<(String, State)> = r.ordered().into_iter().map(|x| (x.id.clone(), x.state)).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        assert_eq!(view(&one_by_one), view(&coalesced));
    }

    #[test]
    fn records_follow_the_spec() {
        let mut r = Records::default();
        r.apply(&[rep("state=working"), rep("state=working:id=a"), rep("state=working:id=a/b"), rep("state=working:id=ab")]);
        r.apply(&[rep("state=clear:id=a")]);
        let mut keys: Vec<String> = r.keys().into_iter().collect();
        keys.sort();
        assert_eq!(keys, ["", "ab"], "a clear removes the subtree");
        r.apply(&[rep("state=clear")]);
        assert!(r.is_empty());
        // Each report replaces its record completely.
        r.apply(&[rep(&format!("state=working:app=brew:msg={}", b64("one"))), rep("state=done")]);
        let top = r.most_urgent().unwrap();
        assert_eq!((top.state, top.app.clone(), top.message.clone()), (State::Done, None, None));
        // The app comes from the nearest ancestor.
        let mut r = Records::default();
        r.apply(&[rep("state=working:app=deploy"), rep("state=working:id=build:app=cargo"), rep("state=blocked:id=build/test/unit")]);
        assert_eq!(r.effective_app(r.most_urgent().unwrap()).as_deref(), Some("cargo"));
        // Least recently written goes first at capacity; a rewrite evicts nothing.
        let mut r = Records::with_capacity(3);
        r.apply(&[rep("state=working:id=a"), rep("state=working:id=b"), rep("state=working:id=c"), rep("state=working:id=a"), rep("state=working:id=d")]);
        let mut keys: Vec<String> = r.keys().into_iter().collect();
        keys.sort();
        assert_eq!(keys, ["a", "c", "d"]);
        let mut r = Records::with_capacity(2);
        r.apply(&[rep("state=working:id=a"), rep("state=working:id=b"), rep("state=done:id=a")]);
        assert_eq!(r.len(), 2);
        let mut r = Records::default();
        for i in 0..(MAX_RECORDS + 50) {
            r.apply(&[rep(&format!("state=working:id=r{i}"))]);
        }
        assert_eq!(r.len(), MAX_RECORDS, "256 records per session");
    }

    #[test]
    fn a_batch_announces_what_changed_once() {
        let mut r = Records::default();
        let c = r.apply(&[rep("state=working:id=a"), rep("state=done:id=a"), rep("state=working:id=b")]);
        assert_eq!(c.announce, ["a", "b"], "a state passed through is not news");
        let c = r.apply(&[rep(&format!("state=working:id=b:msg={}", b64("x")))]);
        assert!(c.announce.is_empty() && c.changed, "a message change is a change, not a state change");
        let c = r.apply(&[rep("state=working:id=b")]);
        assert!(c.announce.is_empty());
        let c = r.apply(&[rep("state=clear:id=b"), rep("state=working:id=b")]);
        assert_eq!(c.announce, ["b"], "a record rewritten after a clear is new");
        let c = r.apply(&[rep("state=working:id=z"), rep("state=clear:id=z")]);
        assert!(c.announce.is_empty(), "a record removed within the batch is not news");
        assert_eq!(r.apply(&[]), Changes::default());
        let c = r.apply(&[rep("state=blocked:id=b:kind=auth")]);
        assert_eq!(c.announce, ["b"]);
        let c = r.apply(&[rep("state=blocked:id=b:kind=question")]);
        assert!(c.announce.is_empty(), "the same state with another reason is not news");
    }

    #[test]
    fn an_identical_rewrite_is_not_a_change() {
        let mut r = Records::default();
        assert!(r.apply(&[rep("state=working:id=a:progress=5")]).changed);
        assert!(!r.apply(&[rep("state=working:id=a:progress=5")]).changed, "the same report again");
        assert!(r.apply(&[rep("state=working:id=a:progress=6")]).changed);
        assert!(!r.apply(&[rep("state=clear:id=zzz")]).changed, "clearing nothing");
        assert!(r.apply(&[rep("state=clear:id=a")]).changed);
        let mut s = crate::screen::Screen::new(20, 4);
        feed(&mut s, "state=working:id=a");
        let generation = s.program_status.generation;
        assert!(generation > 0);
        feed(&mut s, "state=working:id=a");
        assert_eq!(s.program_status.generation, generation, "the tool is not told to redraw");
        feed(&mut s, "state=done:id=a");
        assert_eq!(s.program_status.generation, generation + 1);
    }

    #[test]
    fn blocked_records_say_why() {
        for (kind, text) in [("permission", "Waiting for approval"), ("question", "Waiting for an answer"), ("auth", "Waiting for login")] {
            let r = rep(&format!("state=blocked:kind={kind}"));
            let mut rec = Records::default();
            rec.apply(&[r]);
            assert_eq!(detail_for(rec.most_urgent().unwrap()).as_deref(), Some(text));
        }
        let mut rec = Records::default();
        rec.apply(&[rep(&format!("state=blocked:kind=auth:msg={}", b64("Token?")))]);
        assert_eq!(detail_for(rec.most_urgent().unwrap()).as_deref(), Some("Token?"), "a message wins");
    }

    #[test]
    fn invisible_formatting_is_removed_from_text() {
        assert_eq!(sanitized("a\u{202e}b\u{2028}c\u{200b}d"), "abcd");
        assert_eq!(sanitized("e\u{200d}f\u{200c}g"), "e\u{200d}f\u{200c}g");
        assert_eq!(sanitized("\u{1f3f4}\u{e0067}\u{e0062}"), "\u{1f3f4}\u{e0067}\u{e0062}");
    }

    #[test]
    fn four_child_rows_and_a_plus_n_row() {
        let t0 = Instant::now();
        let child = |label: &str, status: &str, age: u64| ChildRow {
            session: 1,
            key: label.into(),
            label: label.into(),
            status: status.into(),
            dot: None,
            text: None,
            progress: None,
            detail: None,
            updated: t0 + Duration::from_secs(age),
            snoozed: false,
        };
        let priority = |s: &str| ["wait", "done", "error", "work", "background", "idle"].iter().position(|p| s.contains(p)).unwrap_or(9);
        assert_eq!(MAX_CHILD_ROWS, 4);
        // By priority, then most recent first.
        let rows = vec![child("a", "working", 1), child("b", "waiting", 1), child("c", "working", 5), child("d", "done", 2)];
        let (shown, hidden) = child_rows(rows, MAX_CHILD_ROWS, &priority);
        assert_eq!(shown.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["b", "d", "c", "a"]);
        assert!(hidden.is_empty());
        let rows: Vec<ChildRow> = (0..6).map(|i| child(&format!("r{i}"), "working", i)).collect();
        let (shown, hidden) = child_rows(rows, MAX_CHILD_ROWS, &priority);
        assert_eq!(shown.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["r5", "r4", "r3", "r2"]);
        assert_eq!(hidden.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["r1", "r0"]);
        assert_eq!(more_tooltip(&hidden), "r1: Working\nr0: Working".replace("Working", "working"));
        // A snoozed peer's children sink whatever their priority.
        let mut snoozed = child("snoozed", "waiting", 9);
        snoozed.snoozed = true;
        let (shown, _) = child_rows(vec![snoozed, child("a", "idle", 1), child("b", "working", 1)], MAX_CHILD_ROWS, &priority);
        assert_eq!(shown.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["b", "a", "snoozed"]);
        // Progress follows the status.
        let mut c = child("a", "working", 0);
        c.progress = Some(40);
        assert_eq!(child_status_text(&c), "working \u{00B7} 40%");
        // The label: the member's name before the record's own, "Overall" for a lone root.
        let mut s = crate::screen::Screen::new(20, 4);
        feed(&mut s, "state=working:app=deploy");
        feed(&mut s, &format!("state=working:id=build:title={}", b64("Build")));
        feed(&mut s, "state=blocked:id=build/test");
        feed(&mut s, "state=done:id=lint");
        let shown = s.program_status_display();
        let mut labels: Vec<String> = shown.iter().map(|d| child_label(None, d)).collect();
        labels.sort();
        assert_eq!(labels, ["Build", "Build \u{203A} test", "deploy", "lint"]);
        assert_eq!(child_label(Some("peer"), &shown[1]), "peer \u{203A} Build");
        let mut lone = crate::screen::Screen::new(20, 4);
        feed(&mut lone, "state=working");
        assert_eq!(child_label(None, &lone.program_status_display()[0]), "Overall");
    }

    #[test]
    fn the_plus_n_row_hovers_with_its_hidden_records() {
        // The row carries `more_tooltip` and the toolbelt hands it to the hover text.
        assert!(include_str!("app/toolbelt_more_ui.rs").contains("more.tip = Some(ps::more_tooltip(&hidden));"));
        assert!(include_str!("app/toolbelt_tools_ui.rs").contains("self.belt_tips.push((Rect { y: top, h: bottom - top, ..*r }, tip.clone()));"));
    }

    #[test]
    fn notifications_are_rate_limited_per_session() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut n = Notifier::new(Duration::from_secs(3));
        assert_eq!(n.notify(at(0), "a", "first".into()).as_deref(), Some("first"), "the first goes out at once");
        assert_eq!(n.notify(at(1), "a", "old".into()), None);
        assert_eq!(n.notify(at(1), "a", "new".into()), None, "a newer state of the same record replaces the older");
        assert_eq!(n.notify(at(2), "b", "other".into()), None, "a different record is held too");
        assert_eq!(n.deadline(), Some(at(3)));
        assert_eq!(n.tick(at(2)), None, "not before the interval ends");
        assert_eq!(n.tick(at(3)).as_deref(), Some("new\nother"), "together, a line per record");
        assert_eq!(n.deadline(), None);
        // The held post restarts the interval.
        assert_eq!(n.notify(at(4), "a", "x".into()), None);
        assert_eq!(n.tick(at(6)).as_deref(), Some("x"));
        // After a quiet interval the next one goes out at once.
        assert_eq!(n.notify(at(20), "a", "y".into()).as_deref(), Some("y"));
        // A held notice for a record that left a notifying state is dropped.
        assert_eq!(n.notify(at(21), "a", "stale".into()), None);
        assert_eq!(n.notify(at(21), "b", "kept".into()), None);
        n.retain(&["b".to_string()].into_iter().collect());
        assert_eq!(n.tick(at(23)).as_deref(), Some("kept"));
        // Dropping what is held and holding again keeps one timer, so nothing posts twice.
        assert_eq!(n.notify(at(24), "a", "p".into()), None);
        n.retain(&HashSet::new());
        assert_eq!(n.notify(at(25), "a", "q".into()), None);
        assert_eq!(n.deadline(), Some(at(26)));
        assert_eq!(n.tick(at(26)).as_deref(), Some("q"));
        assert_eq!(n.tick(at(26)), None);
        // A flood of hold and drop respects the interval.
        let mut posts = 0;
        let mut m = Notifier::new(Duration::from_secs(3));
        for s in 0..30u64 {
            if m.notify(at(s), "k", format!("n{s}")).is_some() {
                posts += 1;
            }
            if m.tick(at(s)).is_some() {
                posts += 1;
            }
            if s % 2 == 1 {
                m.retain(&HashSet::new());
            }
        }
        assert!(posts <= 10, "at most one post per interval, got {posts}");
        // A session announces only records whose state the user's patterns notify for.
        assert_eq!(notice_text(None, true, "done"), "Status changed to \u{201c}done\u{201d}");
        assert_eq!(notice_text(Some("Build"), false, "waiting"), "Build changed to \u{201c}waiting\u{201d}");
        assert_eq!(notice_text(Some("deploy"), true, "waiting"), "Status changed to \u{201c}waiting\u{201d}");
    }

    #[test]
    fn claude_code_reports_merge_with_the_hook_through_the_records() {
        let mut s = crate::screen::Screen::new(20, 4);
        feed(&mut s, "state=working:app=claude-code");
        assert!(s.agent_overlay.reporting);
        // An agent record of Claude Code's does not combine with the hook; its root does.
        feed(&mut s, "state=clear");
        assert!(!s.agent_overlay.reporting, "Claude Code clearing its record ends it");
        feed(&mut s, "state=working:app=other");
        assert!(!s.agent_overlay.reporting);
        assert_eq!(s.tab_status.status.as_deref(), Some("working"));
    }
}
