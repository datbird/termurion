//! Runs a screen's triggers over its output: each logical line when it ends, and the line
//! being written for Instant triggers; applies grid actions and asks the window for others.

use std::time::{Duration, Instant};

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};

use crate::screen::{Request, Screen};
use crate::triggers::{self, Trigger};

/// The profile's trigger switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TriggerPrefs {
    /// "Enable triggers in interactive apps".
    pub interactive: bool,
    /// "Use interpolated strings for parameters".
    pub interpolated: bool,
    /// `TriggerRadius`: the screen rows a logical line is searched back over (iTerm2: 3).
    pub radius: i32,
    /// `AllowIdempotentTriggers`: re-check the screen for idempotent actions in interactive apps.
    pub idempotent_mode: bool,
    /// `IdempotentTriggerModeRateLimit`.
    pub idempotent_every: Duration,
}

impl Default for TriggerPrefs {
    fn default() -> Self {
        TriggerPrefs { interactive: false, interpolated: false, radius: 3, idempotent_mode: false, idempotent_every: Duration::from_millis(250) }
    }
}

/// Whether the idempotent triggers should run now (`PTYTriggerEvaluator.m:293-329`): only when
/// triggers are not otherwise in use, the setting allows it, the screen changed since the last
/// check, and the rate limit has passed.
pub fn idempotent_due(active: bool, allow: bool, dirty: bool, last: Option<Instant>, now: Instant, every: Duration) -> bool {
    !active && allow && dirty && last.is_none_or(|t| now.saturating_duration_since(t) >= every)
}

/// Most triggers a screen compiles, the longest pattern, the time one feed may spend on
/// triggers, the matches taken from a line and the requests one feed may queue (B5).
pub const MAX_TRIGGERS: usize = crate::triggers::MAX_TRIGGERS;
pub const MAX_PATTERN: usize = crate::triggers::MAX_PATTERN;
pub const TRIGGER_BUDGET: Duration = Duration::from_millis(20);
/// The budget a screen uses when none is set. A test build uses an hour: a loaded test machine
/// must check every line the same way, so only the tests of the budget set `TRIGGER_BUDGET`.
#[cfg(not(test))]
const UNSET_BUDGET: Duration = TRIGGER_BUDGET;
#[cfg(test)]
const UNSET_BUDGET: Duration = Duration::from_secs(3600);
const MAX_MATCHES: usize = 256;
const MAX_REQUESTS: usize = 1024;
/// Steps a backtracking pattern may take per match attempt, and the size of what it delegates.
const BACKTRACK_LIMIT: usize = 100_000;
const REGEX_SIZE: usize = 1 << 20;

/// A trigger action the window runs.
#[derive(Clone, Debug, PartialEq)]
pub enum TriggerRequest {
    Alert { trigger: usize, text: String },
    Notify { trigger: usize, text: String },
    Bell,
    Bounce { until_active: bool },
    SendText(String),
    RunCommand(String),
    SetTitle(String),
    TabStatus { status: String, dot: String, text: String },
    BufferInput(bool),
    ProfileSetting { key: String, on: bool },
    Coprocess { cmd: String, silent: bool },
    /// A Capture Output trigger fired; the tool should refresh (or warn: no shell integration
    /// means no command mark to store it on).
    Captured { needs_shell_integration: bool },
    /// OSC 1337 ClearCapturedOutput: the Captured Output tool refreshes, with no warning.
    CapturedCleared,
    /// Open Password Manager: the parameter after backreferences and interpolation (the
    /// placeholder or an empty one opens without an account, `pwm_prompt::trigger_param`).
    OpenPasswordManager(String),
    Unavailable { trigger: usize, title: String, milestone: u8 },
    /// Enter Workgroup: the stored parameter as is (empty: the first workgroup by name; the app
    /// resolves it). The app enters after the trigger pass, never inside it.
    EnterWorkgroup { param: String },
    /// Exit Workgroup, from any session of the workgroup or, leader-only, from its leader.
    ExitWorkgroup { leader_only: bool },
    /// Invoke Script Function: the raw parameter, the match's groups (a group that did not
    /// match ""), their UTF-16 ranges in the line, the line's text and its row.
    Invoke { invocation: String, captures: Vec<String>, ranges: Vec<(usize, usize)>, input: String, line: i64 },
    /// An interpolated parameter that cannot be evaluated (shown once).
    ParameterError { trigger: usize, text: String },
    /// Trigger checks of some output were skipped for cost (said once per pane).
    TooSlow,
    /// The session's triggers are costly in an interactive app: offer to turn them off there. The
    /// text is the per-trigger statistics "View Stats" shows (`PTYTriggerEvaluator.stats`).
    SlowOffer { stats: String },
    /// A backtracking pattern passed its step or time budget and is off for this session.
    PatternTooSlow { trigger: usize },
}

/// A compiled pattern. One that needs neither lookaround nor backreferences runs on the
/// linear-time `regex` engine (no input makes it slow); the rest backtrack, under a step limit.
#[derive(Clone, Debug)]
enum Matcher {
    Linear(regex::Regex),
    Backtracking(fancy_regex::Regex),
}

/// The byte spans of a match's groups.
type Spans = Vec<Option<(usize, usize)>>;

impl Matcher {
    fn compile(pattern: &str) -> Result<Matcher, String> {
        if pattern.chars().count() > MAX_PATTERN {
            return Err(format!("The pattern is longer than {MAX_PATTERN} characters."));
        }
        if let Ok(re) = regex::RegexBuilder::new(pattern).size_limit(REGEX_SIZE).dfa_size_limit(REGEX_SIZE).build() {
            return Ok(Matcher::Linear(re));
        }
        fancy_regex::RegexBuilder::new(pattern)
            .backtrack_limit(BACKTRACK_LIMIT)
            .delegate_size_limit(REGEX_SIZE)
            .delegate_dfa_size_limit(REGEX_SIZE)
            .build()
            .map(Matcher::Backtracking)
            .map_err(|e| e.to_string())
    }

    /// Up to `MAX_MATCHES` matches' group spans, stopping between searches once `own` (this
    /// pattern's own budget) or `feed` (the read's deadline) has passed; Err when a backtracking
    /// pattern passed its step limit. One search is bounded by the step limit, so a call costs
    /// about one search past a deadline, never `MAX_MATCHES` of them.
    fn matches(&self, text: &str, own: Instant, feed: Option<Instant>) -> Result<(Vec<Spans>, Stop), ()> {
        let mut out = Vec::new();
        let mut stop = Stop::Done;
        let mut due = |out: &Vec<Spans>| -> bool {
            let now = Instant::now();
            if now >= own {
                stop = Stop::Pattern;
            } else if feed.is_some_and(|d| now >= d) {
                stop = Stop::Feed;
            }
            !out.is_empty() && !matches!(stop, Stop::Done)
        };
        match self {
            Matcher::Linear(re) => {
                for caps in re.captures_iter(text).take(MAX_MATCHES) {
                    out.push((0..caps.len()).map(|g| caps.get(g).map(|m| (m.start(), m.end()))).collect());
                    if due(&out) {
                        break;
                    }
                }
            }
            Matcher::Backtracking(re) => {
                for caps in re.captures_iter(text).take(MAX_MATCHES) {
                    let caps = caps.map_err(|_| ())?;
                    out.push((0..caps.len()).map(|g| caps.get(g).map(|m| (m.start(), m.end()))).collect());
                    if due(&out) {
                        break;
                    }
                }
            }
        }
        // A call that ran past its own budget (even in its last search) is slow whatever it found.
        if matches!(stop, Stop::Done) && Instant::now() >= own {
            stop = Stop::Pattern;
        }
        Ok((out, stop))
    }
}

/// Why a pattern's matching stopped.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stop {
    /// Every match was found.
    Done,
    /// The read's deadline passed between searches; the rest of the feed is skipped.
    Feed,
    /// This pattern alone used more than a whole budget: it is off for the session.
    Pattern,
}

/// A group that did not match starts here (NSNotFound on 64-bit Windows and macOS).
pub const NOT_FOUND: usize = i64::MAX as usize;

/// UTF-16 `(location, length)` of byte spans in `line`, as NSRange counts them; a group that
/// did not match is `(NOT_FOUND, 0)`.
pub fn utf16_ranges(line: &str, spans: &[Option<(usize, usize)>]) -> Vec<(usize, usize)> {
    let units = |s: &str| s.encode_utf16().count();
    spans.iter().map(|s| s.map_or((NOT_FOUND, 0), |(a, b)| (units(&line[..a]), units(&line[a..b])))).collect()
}

/// A match's captured strings (event triggers pass their own; a regex match its
/// `captures_iter` groups) and their byte spans in the line, the latter only for the action
/// that reads them (Invoke Script Function, as UTF-16 ranges) and empty otherwise.
pub(crate) struct Captures<'a> {
    pub groups: &'a [Option<&'a str>],
    pub spans: &'a [Option<(usize, usize)>],
}

/// An action whose parameter is used as written: Invoke Script Function's is the invocation
/// (`iTermRPCTrigger.m:62`, no backreferences or interpolation).
pub(crate) fn raw_parameter(action: &str) -> bool {
    // The workgroup actions name a stored id: no capture, escape or expression of the matched
    // output ever becomes part of it (iTerm2 reads `param` as stored, `EWT:performAction`).
    matches!(action, "iTermRPCTrigger" | "iTermEnterWorkgroupTrigger" | "iTermExitWorkgroupTrigger")
}

/// A trigger with its compiled pattern (or the pattern's error).
#[derive(Clone, Debug)]
pub struct Compiled {
    pub trigger: Trigger,
    re: Option<Matcher>,
    pub error: Option<String>,
    /// The line an Instant trigger last fired on.
    last_line: Option<i64>,
    /// Show Alert's Disable This Alert: off for this session, not in the profile.
    pub off_here: bool,
    /// An event trigger's timer state.
    pub events: crate::trigger_events::EventState,
    /// How long each check of the regex took, in microseconds (`Trigger.performanceHistogram`).
    pub cpu: crate::perf_stats::Histogram,
    /// The parameter as pieces when it reads only the match (`matches[N]`, `line`): parsed once
    /// here so a match never parses it again (iTerm2 3a97d1ca0).
    pub(crate) local: Option<Vec<crate::interp::LocalPart>>,
    /// An Invoke Script Function trigger whose stored parameter was not text: never runs.
    pub(crate) inert: bool,
}

/// Whether event triggers may run. A session that is still being set up holds them and a
/// session that ended stops them (iTerm2 1e66fea95).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Firing {
    #[default]
    Live,
    Held,
    Stopped,
}

/// Fires queued while firing is held, at most (a flood of events cannot grow the queue).
pub(crate) const MAX_HELD_FIRES: usize = 100;

#[derive(Clone, Debug, Default)]
pub struct TriggerState {
    pub list: Vec<Compiled>,
    /// Places in `list` of the triggers the line scan visits: the ones that match text. Event
    /// triggers stay out, so output with only event triggers pays nothing per line
    /// (iTerm2 e5b20cc63).
    scan: Vec<usize>,
    pub(crate) firing: Firing,
    /// A Variable Changed trigger watches a `tab.` variable (set with the list).
    pub(crate) tab_watch: bool,
    /// Fires that came while firing was held, in order.
    pub(crate) held: Vec<(usize, Vec<String>)>,
    /// Test only: how many parameters a pre-parsed template filled in.
    #[cfg(test)]
    pub(crate) local_fills: u64,
    pub prefs: TriggerPrefs,
    /// The next row number to check (rows before it were checked or skipped).
    next: i64,
    /// The alternate screen was up at the last check.
    alt: bool,
    last_instant: Option<Instant>,
    /// Inside an action (Inject Data): output does not run triggers again.
    pub(crate) busy: bool,
    /// Events nested inside an action's own event (see `fire_event`).
    pub(crate) event_depth: u8,
    pub lines_checked: u64,
    /// Rows a banner wrote (`append_banner`), which triggers never check: iTerm2 writes its
    /// banners with triggers off (`SM:6721`).
    skip: Vec<std::ops::Range<i64>>,
    /// When this feed's trigger checks must stop (B5), and the request count it began at.
    deadline: Option<Instant>,
    /// The time one feed may spend (None: `UNSET_BUDGET`); a test of the budget sets it.
    budget: Option<Duration>,
    /// The time one pattern may spend in one line (None: `UNSET_BUDGET`); a test of the budget sets it.
    pattern_budget: Option<Duration>,
    req_base: usize,
    /// The banner for skipped checks was said.
    told_slow: bool,
    /// Idempotent mode: when it last ran, the screen's `tick_digest` then, and a pass that
    /// runs only idempotent actions is under way.
    idem_last: Option<Instant>,
    idem_digest: u64,
    idem_pass: bool,
    /// Time in triggers against time in the terminal's own work, for the slow-triggers offer.
    pub(crate) slow: SlowDetector,
}

/// iTerm2's triggers slowness detector (`PTYTriggerEvaluator.m:221-241`, `iTermSlownessDetector`): over
/// windows longer than a second, in an interactive app, are triggers at least half as costly as
/// the work of reading the output, and together at least a tenth of the time?
#[derive(Clone, Debug, Default)]
pub struct SlowDetector {
    since: Option<Instant>,
    exec: Duration,
    trig: Duration,
    /// Every trigger check's time so far (the feed that measures it takes the difference).
    pub(crate) trig_total: Duration,
}

/// The rule: the shares of the window the triggers and the work took.
pub fn slow_verdict(window: Duration, exec: Duration, trig: Duration) -> bool {
    let total = window.as_secs_f64();
    if total <= 1.0 {
        return false;
    }
    let (exec, trig) = (exec.as_secs_f64() / total, trig.as_secs_f64() / total);
    trig > exec * 0.5 && (exec + trig) > 0.1
}

impl SlowDetector {
    /// Adds one feed's times. True when the window is over and the verdict is slow; the window starts again.
    pub fn record(&mut self, now: Instant, exec: Duration, trig: Duration, enabled: bool) -> bool {
        if !enabled {
            self.since = None;
            (self.exec, self.trig) = (Duration::ZERO, Duration::ZERO);
            return false;
        }
        let since = *self.since.get_or_insert(now - exec - trig);
        self.exec += exec;
        self.trig += trig;
        let window = now.saturating_duration_since(since);
        if window.as_secs_f64() <= 1.0 {
            return false;
        }
        let slow = slow_verdict(window, self.exec, self.trig);
        self.since = Some(now);
        (self.exec, self.trig) = (Duration::ZERO, Duration::ZERO);
        slow
    }
}

/// A logical line's text and, for each character, its byte offset and cell.
struct LineText {
    text: String,
    cells: Vec<(usize, i32, usize)>,
}

/// How the matches of one trigger go on after an action.
enum Flow {
    More,
    Done,
    StopAll,
}

const fn c(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
}

/// AppKit's named colors in iTerm2's preset order: black, dark gray, light gray, white,
/// gray, red, green, blue, cyan, yellow, magenta, orange, purple, brown.
const NAMED: [Rgb; 14] = [
    c(0, 0, 0), c(85, 85, 85), c(170, 170, 170), c(255, 255, 255), c(128, 128, 128), c(255, 0, 0), c(0, 255, 0),
    c(0, 0, 255), c(0, 255, 255), c(255, 255, 0), c(255, 0, 255), c(255, 128, 0), c(128, 0, 128), c(153, 102, 51),
];

fn hex(v: &str) -> Option<Rgb> {
    let h = v.trim().strip_prefix('#').filter(|h| h.len() == 6 && h.is_ascii())?;
    let n = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some(c(n(0)?, n(2)?, n(4)?))
}

/// A Highlight trigger's colors: `{#fg,#bg}` (either side may be empty), an old numeric
/// preset, or white on red when empty.
pub fn highlight_colors(param: &str) -> (Option<Rgb>, Option<Rgb>) {
    let p = param.trim();
    if let Some(body) = p.strip_prefix('{').and_then(|b| b.strip_suffix('}')) {
        let (f, b) = body.split_once(',').unwrap_or((body, ""));
        return (hex(f), hex(b));
    }
    let named = |i: i64| NAMED.get(i as usize).copied();
    match p.parse::<i64>() {
        Ok(n @ 0..=7) => {
            let (f, b) = [(9, 0), (0, 9), (3, 5), (5, 3), (0, 11), (11, 0), (0, 12), (12, 0)][n as usize];
            (named(f), named(b))
        }
        Ok(n @ 1000..=1013) => (named(n - 1000), None),
        Ok(n @ 2000..=2013) => (None, named(n - 2000)),
        _ => (Some(NAMED[3]), Some(NAMED[5])),
    }
}

/// Change Style's SGR parameters applied to a cell (`;` between parameters, `:` inside one).
fn apply_sgr(cell: &mut Cell, param: &str) {
    let params: Vec<Vec<u16>> = param.split(';').map(|p| p.split(':').map(|n| n.trim().parse().unwrap_or(0)).collect()).collect();
    let mut i = 0;
    let color = |sub: &[u16], rest: &[Vec<u16>], used: &mut usize| -> Option<Color> {
        // 38:5:n, 38:2:[cs:]r:g:b, or the ; forms 38;5;n and 38;2;r;g;b.
        let flat: Vec<u16> = if sub.len() > 1 { sub[1..].to_vec() } else { rest.iter().take(4).map(|p| p[0]).collect() };
        match flat.first() {
            Some(5) => {
                *used = if sub.len() > 1 { 0 } else { 2 };
                flat.get(1).map(|n| Color::Indexed(*n as u8))
            }
            Some(2) => {
                let rgb = if sub.len() > 1 && flat.len() >= 5 { &flat[2..5] } else if flat.len() >= 4 { &flat[1..4] } else { return None };
                *used = if sub.len() > 1 { 0 } else { 4 };
                Some(Color::Spec(c(rgb[0] as u8, rgb[1] as u8, rgb[2] as u8)))
            }
            _ => None,
        }
    };
    while i < params.len() {
        let p = &params[i];
        let mut used = 0;
        match p[0] {
            0 => {
                cell.flags.remove(Flags::BOLD | Flags::DIM | Flags::ITALIC | Flags::UNDERLINE | Flags::BLINK | Flags::INVERSE | Flags::HIDDEN | Flags::STRIKEOUT | Flags::OVERLINE);
                cell.fg = Color::Named(NamedColor::Foreground);
                cell.bg = Color::Named(NamedColor::Background);
            }
            1 => cell.flags.insert(Flags::BOLD),
            2 => cell.flags.insert(Flags::DIM),
            3 => cell.flags.insert(Flags::ITALIC),
            4 => cell.flags.insert(Flags::UNDERLINE),
            5 => cell.flags.insert(Flags::BLINK),
            7 => cell.flags.insert(Flags::INVERSE),
            8 => cell.flags.insert(Flags::HIDDEN),
            9 => cell.flags.insert(Flags::STRIKEOUT),
            22 => cell.flags.remove(Flags::BOLD | Flags::DIM),
            23 => cell.flags.remove(Flags::ITALIC),
            24 => cell.flags.remove(Flags::UNDERLINE),
            25 => cell.flags.remove(Flags::BLINK),
            27 => cell.flags.remove(Flags::INVERSE),
            28 => cell.flags.remove(Flags::HIDDEN),
            29 => cell.flags.remove(Flags::STRIKEOUT),
            53 => cell.flags.insert(Flags::OVERLINE),
            55 => cell.flags.remove(Flags::OVERLINE),
            n @ 30..=37 => cell.fg = Color::Indexed((n - 30) as u8),
            n @ 90..=97 => cell.fg = Color::Indexed((n - 90 + 8) as u8),
            n @ 40..=47 => cell.bg = Color::Indexed((n - 40) as u8),
            n @ 100..=107 => cell.bg = Color::Indexed((n - 100 + 8) as u8),
            39 => cell.fg = Color::Named(NamedColor::Foreground),
            49 => cell.bg = Color::Named(NamedColor::Background),
            38 => {
                if let Some(col) = color(p, &params[i + 1..], &mut used) {
                    cell.fg = col;
                }
            }
            48 => {
                if let Some(col) = color(p, &params[i + 1..], &mut used) {
                    cell.bg = col;
                }
            }
            _ => {}
        }
        i += 1 + used;
    }
}

/// A URL with a scheme (Make Hyperlink ignores anything else).
fn url_ok(v: &str) -> bool {
    v.split_once(':').is_some_and(|(scheme, rest)| {
        scheme.len() > 1 && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) && !rest.is_empty()
    })
}

const INSTANT_EVERY: Duration = Duration::from_millis(500);

impl Screen {
    /// The profile's triggers. A trigger that is unchanged keeps its state (the line an
    /// Instant trigger fired on, Disable This Alert), so a settings refresh fires nothing.
    ///
    /// `prefs` replaces ALL of the switches, including the three Advanced ones (`radius`,
    /// `idempotent_mode`, `idempotent_every`), which callers build from the defaults: the app must
    /// run `set_trigger_limits` (through `apply_emu_rules`) AFTER every `set_triggers`.
    pub fn set_triggers(&mut self, list: Vec<Trigger>, prefs: TriggerPrefs) {
        let old = std::mem::take(&mut self.triggers.list);
        self.triggers.list = list
            .into_iter()
            .take(MAX_TRIGGERS)
            .enumerate()
            .map(|(i, trigger)| {
                if let Some(prev) = old.get(i).filter(|p| p.trigger == trigger) {
                    return prev.clone();
                }
                let (re, error) = match Matcher::compile(&trigger.regex) {
                    Ok(re) => (Some(re), None),
                    Err(e) => (None, Some(e)),
                };
                let local = crate::interp::local_parts(&trigger.parameter);
                let inert = trigger.extra.contains_key(triggers::NOT_TEXT_KEY);
                Compiled { trigger, re, error, last_line: None, off_here: false, events: Default::default(), cpu: Default::default(), local, inert }
            })
            .collect();
        // What the line scan visits: text triggers that can fire. A disabled one or one with no
        // pattern never does, so it costs nothing per line.
        self.triggers.scan = self.triggers.list.iter().enumerate().filter(|(_, c)| c.re.is_some() && c.trigger.match_type == 0 && c.trigger.enabled && !c.trigger.regex.is_empty() && !c.inert).map(|(i, _)| i).collect();
        self.triggers.tab_watch = self.triggers.list.iter().any(|c| {
            c.trigger.enabled
                && c.trigger.match_type == crate::trigger_events::EventKind::VariableChanged.match_type()
                && c.trigger.extra.get("eventParams").and_then(|v| v.as_table()).and_then(|t| t.get("variableName")).and_then(|v| v.as_str()).is_some_and(|n| n.starts_with("tab."))
        });
        // A held fire stays only when its place in the list still holds the trigger it came from.
        let list = &self.triggers.list;
        self.triggers.held.retain(|(i, _)| list.get(*i).zip(old.get(*i)).is_some_and(|(n, o)| n.trigger == o.trigger));
        self.triggers.prefs = prefs;
    }

    /// The Advanced limits (`TriggerRadius`, `AllowIdempotentTriggers`,
    /// `IdempotentTriggerModeRateLimit`), which are not the profile's: the list stays.
    pub fn set_trigger_limits(&mut self, radius: i32, idempotent_mode: bool, idempotent_every: Duration) {
        let p = &mut self.triggers.prefs;
        (p.radius, p.idempotent_mode, p.idempotent_every) = (radius.clamp(1, 64), idempotent_mode, idempotent_every);
    }

    /// Disable This Alert: trigger `i` stays off for this session.
    pub fn disable_trigger_here(&mut self, i: usize) {
        if let Some(c) = self.triggers.list.get_mut(i) {
            c.off_here = true;
        }
    }

    /// Patterns that do not compile: (index, error).
    pub fn trigger_errors(&self) -> Vec<(usize, String)> {
        self.triggers.list.iter().enumerate().filter_map(|(i, c)| c.error.clone().map(|e| (i, e))).collect()
    }

    fn row_number(&self, line: i32) -> i64 {
        self.term.grid().scrolled_off() as i64 + line as i64
    }

    fn cursor_row(&self) -> i64 {
        self.row_number(self.term.grid().cursor.point.line.0)
    }

    /// Leaving the alternate screen spliced `by` rows into the main history after every row
    /// numbered below `below` (`Term::take_history_splices`): the numbers of those rows move
    /// down so they still name the same text (iTerm2 rebases its marks the same way). Row
    /// numbers on the screen stay as they are. Tells the app, which holds the Captured
    /// Output tool's Clear line.
    pub(crate) fn rebase_history_rows(&mut self, below: u64, by: usize, api_from: i64) {
        let (below, by) = (below as i64, by as i64);
        let shift = |n: &mut i64| {
            if *n < below {
                *n -= by;
            }
        };
        shift(&mut self.triggers.next);
        for r in &mut self.triggers.skip {
            if r.end <= below {
                r.start -= by;
                r.end -= by;
            }
        }
        for m in self.marks.records.values_mut() {
            for c in &mut m.captured {
                shift(&mut c.abs_line);
            }
        }
        self.requests.push(Request::HistoryRebased { below, by, api_from });
    }

    /// Rows moved (a resize, a fold, a porthole): checking goes on from the cursor.
    pub(crate) fn triggers_from_cursor(&mut self) {
        self.triggers.next = self.cursor_row();
        // Row numbers moved, so banner rows are no longer where they were.
        self.triggers.skip.clear();
    }

    /// Whether the timer must come back for idempotent mode: only where it can run (triggers in the
    /// list, and not otherwise in use), so a pane on its primary screen never wakes the loop for it.
    pub fn idempotent_wake(&self) -> bool {
        self.triggers.prefs.idempotent_mode && self.scans_lines() && !self.triggers_active()
    }

    /// Whether any trigger matches text. Event triggers do not, so a profile with only those
    /// never builds a line's text or times a feed.
    pub(crate) fn scans_lines(&self) -> bool {
        !self.triggers.list.is_empty() && !self.triggers.scan.is_empty()
    }

    fn triggers_active(&self) -> bool {
        self.scans_lines() && !self.triggers.busy && (!self.term.mode().contains(TermMode::ALT_SCREEN) || self.triggers.prefs.interactive)
    }

    /// After output: each logical line that ended since the last check, once.
    /// Saved text (an arrangement's contents) as plain history: control characters go, so no
    /// escape sequence acts; triggers are off while it goes in and never check its lines.
    pub fn feed_inert(&mut self, text: &str) {
        let text = crate::arrangement::inert_text(text).replace("\r\n", "\n").replace('\n', "\r\n");
        self.feed_quiet(text.as_bytes());
    }

    /// A tmux pane's history and screen from tmux's captures: triggers do not see them
    /// (they are not new output) and no reply goes back.
    pub fn feed_tmux_restore(&mut self, bytes: &[u8]) {
        // Termurion's own bytes (iTerm2's clearScrollbackBuffer): never asked about.
        let rules = self.rules;
        self.rules.clear_history = Some(false);
        self.feed_quiet(bytes);
        self.rules.clear_history = rules.clear_history;
    }

    /// A tmux gateway message (iTerm2's printTmuxMessage): the text as is, in the default
    /// colors, then a new line. No escape sequence in it acts.
    pub fn print_message(&mut self, text: &str) {
        self.feed_quiet(b"\x1b[39;49m");
        let text = crate::arrangement::inert_text(text).replace(['\r', '\n'], " ");
        self.feed_quiet(format!("{text}\r\n").as_bytes());
    }

    /// The end message of a session (iTerm2's `appendBrokenPipeMessage:`, `PS:4514-4596`): a
    /// divider line with `text` centered in it, in iTerm2's blue, on a new line. What the dead
    /// program left behind goes first (the alternate screen, colors and attributes, a drawing
    /// charset, an open hyperlink, a scroll region, origin mode, a half-read sequence), so the
    /// line is plain text in the main grid. An empty session (cursor home, no history) gets
    /// one screen of line feeds first, so the message sits below where output would have gone.
    /// Triggers and requests never see it.
    pub fn append_end_message(&mut self, text: &str, divider: &str) {
        // The scanner may sit inside a string the program left open; it would swallow the bytes.
        self.restart_scanner();
        // DECRST 1049 also restores the main screen's saved cursor: only to leave the
        // alternate screen.
        if self.alt_screen() {
            self.feed_message(b"\x1b[?1049l");
        }
        let (row, col) = {
            let c = self.term.grid().cursor.point;
            (c.line.0.max(0) + 1, c.column.0 + 1)
        };
        // DECSTBM homes the cursor, so it is put back.
        self.feed_message(format!("{}\x1b[{row};{col}H", crate::screen::END_RESET).as_bytes());
        self.set_color_scheme_reports(false);
        let grid = self.term.grid();
        if grid.cursor.point.line.0 == 0 && grid.cursor.point.column.0 == 0 && grid.history_size() == 0 {
            let rows = grid.screen_lines();
            self.feed_message("\n".repeat(rows).as_bytes());
        }
        if self.term.grid().cursor.point.column.0 != 0 {
            self.feed_message(b"\r\n");
        }
        let (r, g, b) = crate::session_end::DIVIDER_RGB;
        let text = crate::arrangement::inert_text(text).replace(['\r', '\n'], " ");
        let divider = crate::arrangement::inert_text(divider);
        let line = crate::session_end::end_line_with(self.term.columns(), &text, &divider, |t| self.text_width(t));
        self.feed_message(format!("\x1b[38;2;{r};{g};{b}m\x1b[49m{line}\x1b[39;49m\r\n").as_bytes());
    }

    /// Stages restored kitty graphics so `feed_restored` installs them before the banner.
    pub fn stage_kitty(&mut self, saved: Option<crate::kitty::SavedGraphics>) {
        self.staged_kitty = saved;
    }

    fn restore_staged_kitty(&mut self) {
        let Some(saved) = self.staged_kitty.take() else { return };
        let cell_px = self.cell_px();
        let pal = self.kitty_indexed_palette();
        let primary_budget = self.kitty.budget;
        let alt_budget = self.alt_kitty.budget;
        if let Some(p) = saved.primary {
            self.kitty = crate::kitty::Kitty::restore_store(p, 0, cell_px, &pal, primary_budget);
        }
        if let Some(a) = saved.alternate {
            self.alt_kitty = crate::kitty::Kitty::restore_store(a, 0, cell_px, &pal, alt_budget);
        }
        self.kitty_forget_gone_placements();
        self.sync_kitty_term_flags();
        self.bump_ticks();
    }

    /// Session restoration's contents (SGR-safe styled text) and the optional banner
    /// (text, (background gray, text gray)): real cells, a full-width bar on its own line.
    /// `feed_restored` for text saved at `saved` (columns, rows): the grid takes that size while
    /// the text goes in, so the rows wrap as they did and the saved cursor row names the same row,
    /// then it goes back to its own size (reflow keeps every line). Fed at another size, the
    /// cursor lands rows above the end and the banner writes over the last lines.
    pub fn feed_restored_sized(&mut self, text: &str, cursor: Option<(usize, usize)>, banner: Option<(&str, (u8, u8))>, saved: Option<(usize, usize)>) {
        let own = (self.term.columns(), self.term.screen_lines());
        // Held to a profile's 1250 columns and rows (a corrupt file), however small the pane is.
        let saved = saved.map(crate::arrangement::usable_saved_grid).filter(|&(c, _)| c >= 2).filter(|g| *g != own);
        if let Some((c, r)) = saved {
            self.resize(c, r);
        }
        self.feed_restored(text, cursor, banner);
        // The window is fit to this screen later; a slide of its rows is undone then.
        self.arm_restore_fit();
        if saved.is_some() {
            self.resize(own.0, own.1);
        }
    }

    /// iTerm2's `moveScreenContentToBottom`: the finished program's output and the end message go
    /// down so the restart offer, which covers the top rows, does not hide them. Only empty rows
    /// below the content are given up; the history is untouched.
    pub fn move_content_to_bottom(&mut self) -> usize {
        let moved = self.term.move_screen_content_to_bottom();
        if moved > 0 {
            // Rows moved: checking goes on from the cursor, and banner rows are not where they were.
            self.triggers_from_cursor();
            let off = self.term.grid().scrolled_off() as i64;
            if let Some((n, _)) = self.restored_bar.as_mut().filter(|(n, _)| *n >= off) {
                *n += moved as i64;
            }
        }
        moved
    }

    pub fn feed_restored(&mut self, text: &str, cursor: Option<(usize, usize)>, banner: Option<(&str, (u8, u8))>) {
        let mut bytes = crate::restore_state::sgr_safe(text).replace("\r\n", "\n").replace('\n', "\r\n");
        bytes.push_str("\x1b[0m");
        // The cursor goes back where the shell left it, so the shell's own view of the
        // screen and this one agree when a reattached shell writes on.
        if let Some((row, col)) = cursor {
            bytes += &format!("\x1b[{};{}H", row + 1, col + 1);
        }
        self.feed_quiet(bytes.as_bytes());
        self.restore_captured();
        self.restore_staged_kitty();
        if let Some((line, (bg, fg))) = banner {
            let mut b = String::new();
            if self.term.grid().cursor.point.column.0 != 0 {
                b.push_str("\r\n");
            }
            // Erasing with the bar's background paints the whole line (iTerm2 does the same).
            let text = crate::arrangement::inert_text(line);
            self.restored_bar = Some((self.row_number(self.term.grid().cursor.point.line.0) + i64::from(!b.is_empty()), text.chars().take_while(|c| c.is_ascii_graphic() || *c == ' ').take(self.term.columns().min(24)).collect()));
            b += &format!("\x1b[48;2;{bg};{bg};{bg}m\x1b[38;2;{fg};{fg};{fg}m\x1b[2K{}\x1b[0m\r\n", text);
            self.feed_quiet(b.as_bytes());
        }
    }

    /// A system message on its own full-width line in the banner grays (iTerm2's
    /// `appendBannerMessage:`, `SM:6720-6757`), ending with SGR reset (m8a precedent) where
    /// iTerm2 restores the saved rendition. It may run inside OSC dispatch, where `feed` has
    /// already scanned the read, so it goes through `feed_raw`: the text is inert and no
    /// sequence in it needs the scan. Triggers never check the banner's rows (iTerm2's
    /// `performBlockWithoutTriggers`, `SM:6721`); the rows before it are checked as usual.
    pub fn append_banner(&mut self, text: &str) {
        if self.term.grid().cursor.point.column.0 != 0 {
            let _ = self.feed_raw(b"\r\n");
        }
        let first = self.cursor_row();
        let (bg, fg) = crate::restore_state::banner_grays(self.palette.bg);
        let b = format!("\x1b[48;2;{bg};{bg};{bg}m\x1b[38;2;{fg};{fg};{fg}m\x1b[2K{}\x1b[0m\r\n", crate::arrangement::inert_text(text).replace(['\r', '\n'], " "));
        let _ = self.feed_raw(b.as_bytes());
        let next = self.triggers.next;
        self.triggers.skip.retain(|r| r.end > next);
        self.triggers.skip.push(first..self.cursor_row());
    }

    /// `feed_quiet` straight to the parser, as `soft_reset` does: Literal Controls would print
    /// the message's own escapes as carets (iTerm2 writes the cells directly).
    fn feed_message(&mut self, bytes: &[u8]) {
        let list = std::mem::take(&mut self.triggers.list);
        let queued = self.requests.len();
        let _ = self.feed_raw(bytes);
        self.requests.truncate(queued);
        self.triggers.list = list;
        self.triggers.next = self.triggers.next.max(self.cursor_row());
    }

    /// Output that is not the program's: no triggers see it, no request it makes is kept,
    /// and triggers never check its lines later.
    fn feed_quiet(&mut self, bytes: &[u8]) {
        let list = std::mem::take(&mut self.triggers.list);
        let queued = self.requests.len();
        let _ = self.feed(bytes);
        self.requests.truncate(queued);
        self.triggers.list = list;
        self.triggers.next = self.triggers.next.max(self.cursor_row());
    }

    pub(crate) fn run_triggers_after_feed(&mut self) {
        let cursor = self.cursor_row();
        let alt = self.term.mode().contains(TermMode::ALT_SCREEN);
        if alt != self.triggers.alt {
            // Another grid, other row numbers: the banner rows were the other grid's.
            self.triggers.alt = alt;
            self.triggers.next = cursor;
            self.triggers.skip.clear();
            return;
        }
        if !self.triggers_active() {
            if !self.triggers.busy {
                self.triggers.next = self.triggers.next.max(cursor);
            }
            return;
        }
        let g = self.term.grid();
        let (history, cols) = (g.history_size() as i64, g.columns());
        let first = self.triggers.next.max(g.scrolled_off() as i64 - history);
        // A high-water mark: a cursor moving up does not bring lines back to check.
        self.triggers.next = self.triggers.next.max(cursor);
        for row in first..cursor {
            // An action (Inject Data) may have switched screens: that grid's rows are not these.
            if self.term.mode().contains(TermMode::ALT_SCREEN) != alt {
                break;
            }
            let g = self.term.grid();
            let line = (row - g.scrolled_off() as i64) as i32;
            if line >= g.screen_lines() as i32 {
                break;
            }
            if line < -(g.history_size() as i32) {
                continue;
            }
            let wraps = self.term.grid()[Line(line)][Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            if !wraps && !self.triggers.skip.iter().any(|r| r.contains(&row)) {
                if self.over_budget() {
                    break;
                }
                self.evaluate_line(line, false);
            }
        }
    }

    /// A feed's trigger checks (all its pieces) start a clock and a request count (B5).
    pub(crate) fn begin_budget(&mut self) {
        self.triggers.deadline = Some(Instant::now() + self.triggers.budget.unwrap_or(UNSET_BUDGET));
        self.triggers.req_base = self.requests.len();
    }

    /// True when this feed has spent its time or its requests; the pane is told once.
    fn over_budget(&mut self) -> bool {
        let over = self.triggers.deadline.is_some_and(|d| Instant::now() >= d) || self.requests.len().saturating_sub(self.triggers.req_base) >= MAX_REQUESTS;
        if over && !self.triggers.told_slow {
            self.triggers.told_slow = true;
            self.requests.push(Request::Trigger(TriggerRequest::TooSlow));
        }
        over
    }

    /// Idempotent mode (`PTYTriggerEvaluator.m:293-334`): with triggers not otherwise in use
    /// (an interactive app with "Enable triggers in interactive apps" off) and the setting on,
    /// after the screen changed (`tick_digest`, the same change signal the scrollbar ticks use),
    /// every logical line on the screen is checked again for the actions that are safe to
    /// repeat, at most once per `IdempotentTriggerModeRateLimit`.
    pub fn check_idempotent_triggers(&mut self, now: Instant) {
        let usable = self.scans_lines() && !self.triggers.busy;
        let digest = self.tick_digest();
        let prefs = self.triggers.prefs;
        if !usable || !idempotent_due(self.triggers_active(), prefs.idempotent_mode, digest != self.triggers.idem_digest, self.triggers.idem_last, now, prefs.idempotent_every) {
            return;
        }
        self.triggers.idem_last = Some(now);
        self.triggers.idem_digest = digest;
        self.begin_budget();
        self.triggers.idem_pass = true;
        let (rows, cols) = (self.term.grid().screen_lines() as i32, self.term.grid().columns());
        for line in 0..rows {
            let wraps = self.term.grid()[Line(line)][Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            if wraps && line + 1 < rows {
                continue;
            }
            if self.over_budget() {
                break;
            }
            self.evaluate_line(line, false);
        }
        self.triggers.idem_pass = false;
    }

    /// Instant triggers on the line being written, at most every 0.5 s.
    pub fn check_instant_triggers(&mut self, now: Instant) {
        if !self.triggers_active() || !self.triggers.scan.iter().any(|&i| self.triggers.list.get(i).is_some_and(|c| c.trigger.instant && c.trigger.enabled)) {
            return;
        }
        if self.triggers.last_instant.is_some_and(|t| now.saturating_duration_since(t) < INSTANT_EVERY) {
            return;
        }
        self.triggers.last_instant = Some(now);
        self.begin_budget();
        let line = self.term.grid().cursor.point.line.0;
        self.evaluate_line(line, true);
    }

    /// The logical line ending on row `end`: up to RADIUS rows it wraps from.
    fn logical_line(&self, end: i32) -> LineText {
        let g = self.term.grid();
        let (top, cols) = (-(g.history_size() as i32), g.columns());
        let mut start = end;
        while start > top && end - start < self.triggers.prefs.radius.max(1) && g[Line(start - 1)][Column(cols - 1)].flags.contains(Flags::WRAPLINE) {
            start -= 1;
        }
        let mut text = String::new();
        let mut cells = Vec::new();
        for l in start..=end {
            let row = &g[Line(l)];
            // A row that does not wrap ends at its last written cell.
            let wraps = row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            let written = (0..cols).rev().find(|c| row[Column(*c)].c != ' ' || row[Column(*c)].flags.contains(Flags::WIDE_CHAR)).map_or(0, |c| c + 1);
            // On the cursor's row the text runs to the cursor (a prompt's trailing space).
            let cursor = g.cursor.point;
            let written = if cursor.line.0 == l { written.max(cursor.column.0.min(cols)) } else { written };
            let used = if wraps || l < end { cols } else { written };
            for c in 0..used {
                let cell = &row[Column(c)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                cells.push((text.len(), l, c));
                text.push(if cell.c == '\0' { ' ' } else { cell.c });
            }
        }
        LineText { text, cells }
    }

    /// A variable for interpolated parameters.
    pub(crate) fn trigger_var(&self, name: &str, row: i64) -> Option<String> {
        match name {
            "session.hostname" => self.shell().host.clone(),
            "session.username" => self.shell().user.clone(),
            "session.path" => self.shell().cwd.clone(),
            "session.jobName" => self.shell().job.as_ref().map(|j| j.name.clone()),
            "session.processTitle" => self.shell().job.as_ref().map(|j| j.title.clone()),
            "session.commandLine" => self.shell().job.as_ref().map(|j| j.cmdline.clone()),
            "session.jobPid" => self.shell().job.as_ref().map(|j| j.pid.to_string()),
            "session.foregroundJobAncestors" => Some(self.shell().job_ancestors.join("\n")),
            "line" => Some(row.to_string()),
            n => n.strip_prefix("user.").and_then(|u| self.shell().vars.get(u).cloned()).or_else(|| self.app_vars.get(n).cloned()),
        }
    }

    fn evaluate_line(&mut self, end: i32, instant: bool) {
        let started = Instant::now();
        self.evaluate_line_untimed(end, instant);
        self.triggers.slow.trig_total += started.elapsed();
    }

    /// `PTYTriggerEvaluator.stats`: for each trigger its name and regex and how long checking it took.
    pub fn trigger_stats(&self) -> String {
        let mut table = crate::perf_stats::Tabular::time();
        for c in self.triggers.list.iter().filter(|c| triggers::evaluates(&c.trigger)) {
            let label = format!("Trigger \u{201c}{}\u{201d} with regex \u{201c}{}\u{201d}", c.trigger.name, c.trigger.regex);
            table.add_histogram(&c.cpu, 2, "\u{b5}s", &label);
        }
        table.text()
    }

    /// Each line trigger's kept check times in microseconds, in list order (the editor's
    /// histogram); event triggers have none.
    pub fn trigger_cpu(&self) -> Vec<Vec<f64>> {
        self.triggers.list.iter().filter(|c| triggers::evaluates(&c.trigger)).map(|c| c.cpu.samples().to_vec()).collect()
    }

    /// The action title and parameter of trigger `i`, for the message about its parameter.
    pub fn trigger_title_and_parameter(&self, i: usize) -> Option<(&'static str, String)> {
        let t = &self.triggers.list.get(i)?.trigger;
        Some((triggers::action_info(&t.action).map_or("", |a| a.title), t.parameter.clone()))
    }

    fn evaluate_line_untimed(&mut self, end: i32, instant: bool) {
        let line = self.logical_line(end);
        let row = self.row_number(end);
        if !instant && !self.triggers.idem_pass {
            self.triggers.lines_checked += 1;
        }
        for k in 0..self.triggers.scan.len() {
            if self.over_budget() {
                break;
            }
            let i = self.triggers.scan[k];
            let Some(c) = self.triggers.list.get(i) else { break };
            let t = &c.trigger;
            if self.triggers.idem_pass && !triggers::action_info(&t.action).is_some_and(|a| a.idempotent) {
                continue;
            }
            if !t.enabled || c.off_here || c.re.is_none() || t.match_type != 0 || !crate::trigger_events::job_gate(&t.job, &self.shell().job_ancestors) {
                continue;
            }
            let multi = triggers::action_info(&t.action).is_some_and(|a| a.multi_fire);
            if instant && (!t.instant || (c.last_line == Some(row) && !multi)) {
                continue;
            }
            if !instant && t.instant && c.last_line == Some(row) {
                continue;
            }
            let re = c.re.clone().expect("checked above");
            let param = t.parameter.clone();
            let raw = raw_parameter(&t.action);
            let mut fired = false;
            let mut stop = false;
            let own = Instant::now() + self.triggers.pattern_budget.unwrap_or(UNSET_BUDGET);
            let matching = Instant::now();
            let found = re.matches(&line.text, own, self.triggers.deadline);
            self.triggers.list[i].cpu.add(matching.elapsed().as_secs_f64() * 1e6);
            // A pattern of either engine that passed its step limit or used a whole budget by
            // itself is off for this session and the person is told (B5).
            if matches!(found, Err(_) | Ok((_, Stop::Pattern))) {
                self.triggers.list[i].off_here = true;
                self.triggers.list[i].error = Some("The pattern took too long to match and was turned off for this session.".into());
                self.requests.push(Request::Trigger(TriggerRequest::PatternTooSlow { trigger: i }));
            }
            let Ok((found, _)) = found else { continue };
            for gs in found {
                if self.over_budget() {
                    break;
                }
                let Some((m_start, m_end)) = gs[0].filter(|(a, b)| a < b) else { continue };
                let groups: Vec<Option<&str>> = gs.iter().map(|g| g.map(|(a, b)| &line.text[a..b])).collect();
                // Only Invoke Script Function reads the groups' places.
                let spans: Vec<Option<(usize, usize)>> = if raw { gs.clone() } else { Vec::new() };
                // iTerm2 interpolates only a parameter holding an expression; Invoke Script
                // Function takes its parameter as written.
                let value = if raw {
                    param.clone()
                } else if self.triggers.prefs.interpolated && param.contains("\\(") {
                    // A command line through the one builder: its values refused or quoted (B3).
                    let var = |n: &str| self.trigger_var(n, row);
                    let runs = triggers::runs_command(&self.triggers.list[i].trigger.action);
                    // A parameter that reads only its own match needs no parse and no lookup.
                    let local = if runs { None } else { self.triggers.list[i].local.as_deref().and_then(|p| crate::interp::fill_local(p, &groups, row)) };
                    #[cfg(test)]
                    let used_local = local.is_some();
                    let evaluated = if let Some(v) = local {
                        Ok(v)
                    } else if runs {
                        crate::interp::evaluate_cmd(&param, &var, &groups, true)
                    } else {
                        crate::interp::evaluate(&param, &var, &groups)
                    };
                    #[cfg(test)]
                    if used_local {
                        self.triggers.local_fills += 1;
                    }
                    match evaluated {
                        Ok(v) => v,
                        Err(e) => {
                            if self.triggers.list[i].error.as_ref() != Some(&e) {
                                self.requests.push(Request::Trigger(TriggerRequest::ParameterError { trigger: i, text: e.clone() }));
                                self.triggers.list[i].error = Some(e);
                            }
                            break;
                        }
                    }
                } else if triggers::runs_command(&self.triggers.list[i].trigger.action) {
                    match triggers::substitute_cmd(&param, &groups) {
                        Some(v) => v,
                        None => {
                            self.refuse_command(i);
                            break;
                        }
                    }
                } else {
                    triggers::substitute(&param, &groups)
                };
                fired = true;
                match self.trigger_action(i, &value, (m_start, m_end), &line, row, &Captures { groups: &groups, spans: &spans }) {
                    Flow::More => {}
                    Flow::Done => break,
                    Flow::StopAll => {
                        stop = true;
                        break;
                    }
                }
            }
            if fired && instant {
                self.triggers.list[i].last_line = Some(row);
            }
            if stop {
                break;
            }
        }
    }

    /// A command trigger whose capture the one cmd.exe builder refuses does not run; said once
    /// per trigger, as a parameter error is (B3).
    pub(crate) fn refuse_command(&mut self, i: usize) {
        let text = crate::semantic::CMD_REFUSED.to_string();
        if self.triggers.list[i].error.as_ref() != Some(&text) {
            self.requests.push(Request::Trigger(TriggerRequest::ParameterError { trigger: i, text: text.clone() }));
            self.triggers.list[i].error = Some(text);
        }
    }

    /// An event trigger's action, on the cursor's line; its captured strings are all at
    /// `(0, 0)` (`VT100Screen.m:2168-2182`). True to stop the rest.
    pub(crate) fn run_event_action(&mut self, i: usize, value: &str, groups: &[Option<&str>]) -> bool {
        let line = self.logical_line(self.term.grid().cursor.point.line.0);
        let row = self.cursor_row();
        let spans = if raw_parameter(&self.triggers.list[i].trigger.action) { vec![Some((0, 0)); groups.len()] } else { Vec::new() };
        matches!(self.trigger_action(i, value, (0, 0), &line, row, &Captures { groups, spans: &spans }), Flow::StopAll)
    }

    /// The cells of a match: (line, column), from byte offsets in the logical line.
    fn match_cells(line: &LineText, span: (usize, usize)) -> Vec<(i32, usize)> {
        line.cells.iter().filter(|(b, _, _)| *b >= span.0 && *b < span.1).map(|(_, l, c)| (*l, *c)).collect()
    }

    fn each_cell(&mut self, cells: &[(i32, usize)], f: &mut dyn FnMut(&mut Cell)) {
        // Not in alacritty's damage: the renderer looks at every row again.
        let g = self.edit_grid();
        let (top, lines, cols) = (-(g.history_size() as i32), g.screen_lines() as i32, g.columns());
        for &(l, col) in cells {
            if l >= top && l < lines && col < cols {
                f(&mut g[Line(l)][Column(col)]);
            }
        }
    }

    /// Runs trigger `i`'s action on a match (byte range in the line). `row` is the line's
    /// absolute row number and `caps` its captures.
    fn trigger_action(&mut self, i: usize, value: &str, span: (usize, usize), line: &LineText, row: i64, caps: &Captures) -> Flow {
        let groups = caps.groups;
        let raw = self.triggers.list[i].trigger.action.clone();
        let Some(info) = triggers::action_info(&raw) else {
            self.requests.push(Request::Trigger(TriggerRequest::Unavailable { trigger: i, title: raw, milestone: 0 }));
            return Flow::Done;
        };
        if let Some(m) = info.later {
            self.requests.push(Request::Trigger(TriggerRequest::Unavailable { trigger: i, title: info.title.to_string(), milestone: m }));
            return Flow::Done;
        }
        let cells = Self::match_cells(line, span);
        let first = cells.first().copied();
        let end_line = line.cells.last().map_or(0, |(_, l, _)| *l);
        let ask = |s: &mut Screen, r: TriggerRequest| {
            s.requests.push(Request::Trigger(r));
            Flow::Done
        };
        // The trigger's index and action class, never what it matched or carries.
        crate::dlog!("trigger {} fired: {}", i, info.class);
        match info.class {
            "HighlightTrigger" => {
                let (fg, bg) = highlight_colors(value);
                self.each_cell(&cells, &mut |c| {
                    if let Some(f) = fg {
                        c.fg = Color::Spec(f);
                    }
                    if let Some(b) = bg {
                        c.bg = Color::Spec(b);
                    }
                });
                Flow::More
            }
            "iTermHighlightLineTrigger" => {
                let (fg, bg) = highlight_colors(value);
                let cols = self.term.grid().columns();
                let rows: Vec<i32> = {
                    let mut r: Vec<i32> = line.cells.iter().map(|(_, l, _)| *l).collect();
                    r.dedup();
                    if r.is_empty() {
                        r.push(end_line);
                    }
                    r.truncate(10);
                    r
                };
                let all: Vec<(i32, usize)> = rows.iter().flat_map(|l| (0..cols).map(move |c| (*l, c))).collect();
                self.each_cell(&all, &mut |c| {
                    if let Some(f) = fg {
                        c.fg = Color::Spec(f);
                    }
                    if let Some(b) = bg {
                        c.bg = Color::Spec(b);
                    }
                });
                Flow::Done
            }
            "iTermSGRTrigger" => {
                let v = value.to_string();
                self.each_cell(&cells, &mut |c| apply_sgr(c, &v));
                Flow::More
            }
            "iTermHyperlinkTrigger" => {
                if url_ok(value) {
                    let link = Hyperlink::new(None::<String>, value.to_string());
                    self.each_cell(&cells, &mut |c| c.set_hyperlink(Some(link.clone())));
                }
                Flow::More
            }
            "AnnotateTrigger" => {
                if let (Some((l0, c0)), Some((l1, c1))) = (first, cells.last().copied())
                    && !self.term.mode().contains(TermMode::ALT_SCREEN) && !value.is_empty() {
                        self.add_note(l0, c0, l1, c1 + 1, value, false);
                    }
                Flow::Done
            }
            "MarkTrigger" => {
                let l = first.map_or(end_line, |f| f.0);
                self.set_manual_mark(l, None);
                if value.trim() == "1" {
                    // Stop Scrolling: the marked line is the last one in view.
                    let g = self.term.grid();
                    let want = (g.screen_lines() as i32 - 1 - l).clamp(0, g.history_size() as i32);
                    let delta = want - g.display_offset() as i32;
                    self.term.scroll_display(alacritty_terminal::grid::Scroll::Delta(delta));
                }
                Flow::Done
            }
            "iTermSetNamedMarkTrigger" => {
                self.set_manual_mark(first.map_or(end_line, |f| f.0), Some(value.to_string()));
                Flow::Done
            }
            "iTermFoldTrigger" => {
                let here = first.map_or(end_line, |f| f.0);
                let from = self.marks_in_order().into_iter().rev().find(|(l, m)| *l < here && m.name.as_deref() == Some(value)).map(|(l, _)| l);
                if let Some(from) = from {
                    self.fold(from, end_line);
                }
                Flow::Done
            }
            "iTermShellPromptTrigger" => {
                let l = first.map_or(end_line, |f| f.0);
                if self.term.grid()[Line(l)].mark() == 0 {
                    if l == self.term.grid().cursor.point.line.0 {
                        self.apply(crate::osc::Osc::Prompt { kind: crate::osc::PromptKind::Initial, aid: None, fresh_line: false });
                        self.apply(crate::osc::Osc::CommandStart);
                    } else {
                        self.new_mark(l, crate::marks::Kind::Prompt);
                    }
                }
                Flow::Done
            }
            "SetDirectoryTrigger" => {
                if !value.is_empty() {
                    self.apply(crate::osc::Osc::Kv("CurrentDir".into(), value.to_string()));
                }
                Flow::Done
            }
            "SetHostnameTrigger" => {
                if !value.is_empty() {
                    self.apply(crate::osc::Osc::Kv("RemoteHost".into(), value.to_string()));
                }
                Flow::Done
            }
            "iTermInjectTrigger" => {
                // The text goes through the parser once, as output; it runs no triggers.
                self.triggers.busy = true;
                self.feed(value.as_bytes());
                self.triggers.busy = false;
                self.triggers_from_cursor();
                // The line's cells may have moved: later triggers wait for the next line.
                Flow::StopAll
            }
            "iTermSetUserVariableTrigger" => {
                if let Some((name, v)) = value.split_once('\u{1}') {
                    let name = name.strip_prefix("user.").unwrap_or(name);
                    if !name.is_empty() && !name.contains('.') {
                        self.set_user_var(name, v.to_string());
                    }
                }
                Flow::Done
            }
            "StopTrigger" => Flow::StopAll,
            // The two workgroup actions need a live session: a stored Session Ended match (an
            // import can carry one) does nothing. The parameter is the stored id, bounded.
            "iTermEnterWorkgroupTrigger" | "iTermExitWorkgroupTrigger" if !triggers::allows_match_type(info.class, self.triggers.list[i].trigger.match_type) => Flow::Done,
            "iTermEnterWorkgroupTrigger" => {
                let param = self.triggers.list[i].trigger.parameter.clone();
                if param.chars().count() > triggers::MAX_WORKGROUP_ID {
                    return Flow::Done;
                }
                ask(self, TriggerRequest::EnterWorkgroup { param })
            }
            "iTermExitWorkgroupTrigger" => {
                let leader_only = self.triggers.list[i].trigger.extra.get("eventParams").and_then(|v| v.as_table()).and_then(|t| t.get(triggers::LEADER_ONLY_KEY)).is_some_and(|v| v.as_bool().or_else(|| v.as_integer().map(|n| n != 0)).unwrap_or(false));
                ask(self, TriggerRequest::ExitWorkgroup { leader_only })
            }
            "AlertTrigger" => ask(self, TriggerRequest::Alert { trigger: i, text: value.to_string() }),
            "iTermUserNotificationTrigger" => ask(self, TriggerRequest::Notify { trigger: i, text: value.to_string() }),
            "BellTrigger" => {
                self.bell_count += 1;
                ask(self, TriggerRequest::Bell)
            }
            "BounceTrigger" => ask(self, TriggerRequest::Bounce { until_active: value.trim() != "1" }),
            "SendTextTrigger" => ask(self, TriggerRequest::SendText(value.to_string())),
            "ScriptTrigger" => ask(self, TriggerRequest::RunCommand(value.to_string())),
            "iTermSetTitleTrigger" => ask(self, TriggerRequest::SetTitle(value.to_string())),
            "PasswordTrigger" => ask(self, TriggerRequest::OpenPasswordManager(value.to_string())),
            // Every match on the line invokes (`iTermRPCTrigger.m:78` returns YES).
            "iTermRPCTrigger" => {
                let captures = groups.iter().map(|g| g.unwrap_or("").to_string()).collect();
                let ranges = utf16_ranges(&line.text, caps.spans);
                self.requests.push(Request::Trigger(TriggerRequest::Invoke { invocation: value.to_string(), captures, ranges, input: line.text.clone(), line: row }));
                Flow::More
            }
            "iTermSetTabStatusTrigger" if !triggers::allows_match_type(info.class, self.triggers.list[i].trigger.match_type) => Flow::Done,
            "iTermSetTabStatusTrigger" => {
                let mut parts = value.splitn(3, '\u{1}');
                let (dot, text, status) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                ask(self, TriggerRequest::TabStatus { status: status.into(), dot: dot.into(), text: text.into() })
            }
            "iTermBufferInputTrigger" => ask(self, TriggerRequest::BufferInput(value.trim() != "1")),
            "iTermSetProfileBooleanTrigger" => match value.split_once('\u{1}') {
                // Only a profile check box (never the trigger list or another value).
                Some((key, on)) if crate::schema::find(key).is_some_and(|s| s.kind == crate::schema::Kind::Bool) => ask(self, TriggerRequest::ProfileSetting { key: key.into(), on: on.trim() == "1" }),
                _ => Flow::Done,
            },
            "CoprocessTrigger" | "MuteCoprocessTrigger" => ask(self, TriggerRequest::Coprocess { cmd: value.to_string(), silent: info.class == "MuteCoprocessTrigger" }),
            "CaptureTrigger" => {
                let needs_shell_integration = self.marks.last_command.is_none();
                if let Some(id) = self.marks.last_command {
                    let command = (!value.is_empty()).then(|| value.to_string());
                    let values: Vec<String> = groups.iter().map(|g| (*g).unwrap_or("").to_string()).collect();
                    let entry = crate::captured::Captured { line: line.text.clone(), values, command, state: false, abs_line: row, mark: id };
                    if let Some(m) = self.marks.records.get_mut(&id) {
                        crate::captured::add(&mut m.captured, entry);
                    }
                }
                self.requests.push(Request::Trigger(TriggerRequest::Captured { needs_shell_integration }));
                // One fire per line (CaptureTrigger.m:65 returns NO; Trigger.m:367-372 stops
                // enumerating that trigger's matches, not the whole trigger list).
                Flow::Done
            }
            _ => Flow::Done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::{Request, Screen};
    use crate::triggers::Trigger;

    fn trig(regex: &str, action: &str, parameter: &str, instant: bool) -> Trigger {
        Trigger { regex: regex.into(), action: action.into(), parameter: parameter.into(), instant, enabled: true, name: String::new(), job: String::new(), match_type: 0, extra: toml::Table::new() }
    }

    fn alerts(s: &mut Screen) -> usize {
        s.take_requests().into_iter().filter(|r| matches!(r, Request::Trigger(TriggerRequest::Alert { .. }))).count()
    }

    /// This thread's CPU time: what a check costs, which a loaded machine's wall clock does not show.
    fn cpu() -> Duration {
        crate::platform::clock::thread_cpu_time()
    }

    fn too_slow(s: &mut Screen) -> (usize, usize) {
        let r = s.take_requests();
        (r.iter().filter(|r| matches!(r, Request::Trigger(TriggerRequest::TooSlow))).count(), r.iter().filter(|r| matches!(r, Request::Trigger(TriggerRequest::PatternTooSlow { .. }))).count())
    }

    /// B5: a backtracking pattern on a long line costs a bounded time and cannot hang a feed.
    #[test]
    fn catastrophic_patterns_are_bounded() {
        let mut s = Screen::new(80, 24);
        s.set_triggers((0..10).map(|_| trig("(?=a)(a+)+$", "AlertTrigger", "x", false)).collect(), TriggerPrefs::default());
        (s.triggers.budget, s.triggers.pattern_budget) = (Some(TRIGGER_BUDGET), Some(TRIGGER_BUDGET));
        let line = format!("{}b\r\n", "a".repeat(40));
        let t0 = cpu();
        for _ in 0..30 {
            s.feed(line.as_bytes());
        }
        assert!(cpu() - t0 < Duration::from_secs(2), "took {:?}", cpu() - t0);
        let (_, slow) = too_slow(&mut s);
        assert_eq!(slow, 10, "each pattern is turned off once, with a notice");
        assert!(s.trigger_errors().len() == 10);
    }

    /// The ruling: no lookaround or backreference means the linear engine, so `(a+)+$` is cheap
    /// on any line; the rest backtrack under a limit; a pattern past the cap is an error.
    #[test]
    fn matcher_choice_follows_the_ruling() {
        let mut s = Screen::new(80, 24);
        s.set_triggers(vec![trig("(a+)+$", "AlertTrigger", "x", false), trig("(?=a)b", "AlertTrigger", "x", false), trig(r"(a)\1", "AlertTrigger", "x", false), trig("(", "AlertTrigger", "x", false), trig(&"a".repeat(MAX_PATTERN + 1), "AlertTrigger", "x", false)], TriggerPrefs::default());
        let l = &s.triggers.list;
        assert!(matches!(l[0].re, Some(Matcher::Linear(_))));
        assert!(matches!(l[1].re, Some(Matcher::Backtracking(_))));
        assert!(matches!(l[2].re, Some(Matcher::Backtracking(_))));
        assert!(l[3].re.is_none() && l[3].error.is_some());
        assert!(l[4].re.is_none() && l[4].error.as_deref().is_some_and(|e| e.contains("longer")));
        // The linear engine on the classic bad line: instant, and it still matches.
        let mut s = Screen::new(80, 24);
        s.set_triggers(vec![trig("(a+)+$", "AlertTrigger", "x", false)], TriggerPrefs::default());
        let t0 = cpu();
        s.feed(format!("{}\r\n", "a".repeat(70)).as_bytes());
        s.feed(format!("{}b\r\n", "a".repeat(70)).as_bytes());
        assert!(cpu() - t0 < Duration::from_millis(500));
        assert_eq!(alerts(&mut s), 1, "the line ending in a, not the one ending in b");
    }

    /// B5: 256 triggers at most, and a feed that spends its time budget skips the rest with ONE notice.
    #[test]
    fn trigger_budget_skips_the_rest() {
        let mut s = Screen::new(80, 24);
        s.set_triggers((0..300).map(|_| trig("(?=a)(a+)+$", "AlertTrigger", "x", false)).collect(), TriggerPrefs::default());
        assert_eq!(s.triggers.list.len(), MAX_TRIGGERS);
        (s.triggers.budget, s.triggers.pattern_budget) = (Some(TRIGGER_BUDGET), Some(TRIGGER_BUDGET));
        let mut text = String::new();
        for _ in 0..1000 {
            text.push_str(&"a".repeat(40));
            text.push_str("b\r\n");
        }
        let t0 = cpu();
        s.feed(text.as_bytes());
        assert!(cpu() - t0 < Duration::from_secs(1), "took {:?}", cpu() - t0);
        assert_eq!(too_slow(&mut s).0, 1);
        s.feed(text.as_bytes());
        assert_eq!(too_slow(&mut s).0, 0, "said once per pane");
    }

    /// Review 1: matching stops between searches once a deadline passes, so one call never runs
    /// all `MAX_MATCHES` searches past it (either engine).
    #[test]
    fn matching_stops_between_searches() {
        let text = "a ".repeat(500);
        for pattern in ["a", "(?=a)a"] {
            let m = Matcher::compile(pattern).unwrap();
            let (all, stop) = m.matches(&text, Instant::now() + Duration::from_secs(60), None).unwrap();
            assert_eq!((all.len(), stop), (MAX_MATCHES, Stop::Done), "{pattern}: no deadline runs to the cap");
            let (late, stop) = m.matches(&text, Instant::now(), None).unwrap();
            assert_eq!((late.len(), stop), (1, Stop::Pattern), "{pattern}: its own budget spent");
            let (feed, stop) = m.matches(&text, Instant::now() + Duration::from_secs(60), Some(Instant::now())).unwrap();
            assert_eq!((feed.len(), stop), (1, Stop::Feed), "{pattern}: the read's deadline passed");
        }
    }

    /// Review 1: one search at the backtrack limit fits the budget in a test (debug) build, so
    /// "stop between searches" bounds a call to about one budget.
    #[test]
    fn one_search_fits_the_budget() {
        let m = Matcher::compile("(?=a)(a+)+$").unwrap();
        let text = format!("{}b", "a".repeat(40));
        let t0 = cpu();
        let r = m.matches(&text, Instant::now() + Duration::from_secs(60), None);
        let took = cpu() - t0;
        eprintln!("one limit-bound search took {took:?}");
        assert!(r.is_err() || r.is_ok_and(|(v, _)| v.is_empty()), "the limit ends the search");
        assert!(took < Duration::from_millis(100), "{took:?}");
    }

    /// Review 1: a pattern of EITHER engine that uses more than its budget is off for the session
    /// with one banner; a quick one is left alone.
    #[test]
    fn a_slow_pattern_of_either_engine_is_turned_off() {
        let mut s = Screen::new(80, 24);
        s.set_triggers(vec![trig("a+", "AlertTrigger", "x", false), trig("(?=a)a+", "AlertTrigger", "y", false)], TriggerPrefs::default());
        s.triggers.pattern_budget = Some(Duration::ZERO);
        s.feed(b"aaa\r\n");
        assert_eq!(too_slow(&mut s).1, 2, "both engines");
        assert!(s.triggers.list.iter().all(|c| c.off_here), "linear and backtracking are off");
        s.feed(b"aaa\r\n");
        assert_eq!(alerts(&mut s), 0, "off patterns fire nothing");
        let mut s = Screen::new(80, 24);
        s.set_triggers(vec![trig("a+", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed(b"aaa\r\n");
        assert_eq!((alerts(&mut s), s.triggers.list[0].off_here), (1, false), "a quick pattern stays on");
    }

    /// Review 2: a nested feed (Inject Data) never restarts the read's budget or its request cap.
    #[test]
    fn inject_does_not_restart_the_budget() {
        let mut s = Screen::new(80, 24);
        s.set_triggers(vec![trig("x", "AlertTrigger", "x", false), trig("x", "iTermInjectTrigger", "i", false)], TriggerPrefs::default());
        s.triggers.budget = Some(Duration::from_secs(60));
        s.feed("x\r\n".repeat(3000).as_bytes());
        let n = s.take_requests().into_iter().filter(|r| matches!(r, Request::Trigger(TriggerRequest::Alert { .. }))).count();
        assert_eq!(n, MAX_REQUESTS, "the request cap holds for the whole read");
    }

    /// B5: one feed queues at most `MAX_REQUESTS` trigger requests.
    #[test]
    fn requests_per_feed_are_capped() {
        let mut s = Screen::new(80, 24);
        s.set_triggers(vec![trig("x", "AlertTrigger", "x", false)], TriggerPrefs::default());
        // The time budget is lengthened so only the request cap can stop the feed.
        s.triggers.budget = Some(Duration::from_secs(60));
        s.feed("x\r\n".repeat(5000).as_bytes());
        let n = s.take_requests().into_iter().filter(|r| matches!(r, Request::Trigger(TriggerRequest::Alert { .. }))).count();
        assert_eq!(n, MAX_REQUESTS, "the cap, not the clock, ended the feed");
    }

    /// T7 minor 7: the 500 ms wake for idempotent mode is wanted only where it can do something:
    /// triggers in the list and not otherwise in use (a full-screen app without "interactive").
    #[test]
    fn idempotent_mode_wakes_the_loop_only_when_it_can_run() {
        let mut s = Screen::new(80, 24);
        s.set_triggers(vec![trig("x", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.set_trigger_limits(3, true, Duration::from_millis(250));
        assert!(!s.idempotent_wake(), "on the primary screen the live triggers run instead: no wake");
        s.feed(b"\x1b[?1049h");
        assert!(s.idempotent_wake(), "a full-screen app without interactive triggers: idempotent mode runs");
        s.set_trigger_limits(3, false, Duration::from_millis(250));
        assert!(!s.idempotent_wake(), "the setting is off");
    }

    #[test]
    fn radius_follows_the_setting() {
        let line = format!("AAAAAAAAAA{}\r\n", "x".repeat(40));
        for (radius, hits) in [(3, 0), (5, 1)] {
            let mut s = Screen::new(10, 10);
            s.set_triggers(vec![trig("^AAAAAAAAAA", "AlertTrigger", "x", false)], TriggerPrefs { radius, ..TriggerPrefs::default() });
            s.feed(line.as_bytes());
            assert_eq!(alerts(&mut s), hits, "radius {radius}");
        }
        assert_eq!(TriggerPrefs::default().radius, 3, "iTerm2's default");
    }

    #[test]
    fn idempotent_mode_follows_iterm2() {
        use alacritty_terminal::index::{Column, Line};
        let now = Instant::now();
        let ms = Duration::from_millis;
        assert!(idempotent_due(false, true, true, None, now, ms(250)));
        assert!(!idempotent_due(true, true, true, None, now, ms(250)), "triggers active: the normal path runs");
        assert!(!idempotent_due(false, false, true, None, now, ms(250)));
        assert!(!idempotent_due(false, true, false, None, now, ms(250)), "nothing changed");
        assert!(!idempotent_due(false, true, true, Some(now - ms(100)), now, ms(250)));
        assert!(idempotent_due(false, true, true, Some(now - ms(300)), now, ms(250)));
        for allowed in [true, false] {
            let mut s = Screen::new(40, 5);
            s.feed(b"\x1b[?1049h");
            s.set_triggers(vec![trig("foo", "HighlightTrigger", "{#ffffff,#ff0000}", false), trig("foo", "AlertTrigger", "x", false)], TriggerPrefs { idempotent_mode: allowed, idempotent_every: Duration::ZERO, ..TriggerPrefs::default() });
            s.feed(b"foo");
            s.check_idempotent_triggers(now);
            let red = s.term().grid()[Line(0)][Column(0)].bg == Color::Spec(c(255, 0, 0));
            assert_eq!(red, allowed, "highlighted only with the key on");
            assert_eq!(alerts(&mut s), 0, "an Alert is not idempotent");
        }
    }

    /// B5: the change signal is `tick_digest`, not a flag of our own.
    #[test]
    fn idempotent_uses_the_tick_digest() {
        let now = Instant::now();
        let mut s = Screen::new(40, 5);
        s.feed(b"\x1b[?1049h");
        s.set_triggers(vec![trig("foo", "BounceTrigger", "1", false)], TriggerPrefs { idempotent_mode: true, idempotent_every: Duration::ZERO, ..TriggerPrefs::default() });
        let bounces = |s: &mut Screen| s.take_requests().iter().filter(|r| matches!(r, Request::Trigger(TriggerRequest::Bounce { .. }))).count();
        s.feed(b"foo");
        s.check_idempotent_triggers(now);
        assert_eq!(bounces(&mut s), 1);
        s.check_idempotent_triggers(now + Duration::from_secs(1));
        assert_eq!(bounces(&mut s), 0, "the screen did not change");
        s.feed(b" bar");
        s.check_idempotent_triggers(now + Duration::from_secs(2));
        assert_eq!(bounces(&mut s), 1, "it changed");
    }

    #[test]
    fn banner_follows_iterm2() {
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
        let row = |s: &Screen, l: i32| -> String { (0..40).map(|c| s.term().grid()[Line(l)][Column(c)].c).collect::<String>().trim_end().to_string() };
        let cursor = |s: &Screen| (s.term().grid().cursor.point.line.0, s.term().grid().cursor.point.column.0);
        let mut s = Screen::new(40, 5);
        s.feed(b"abc");
        s.append_banner("ssh exited.");
        assert_eq!((row(&s, 0), row(&s, 1)), ("abc".to_string(), "ssh exited.".to_string()));
        assert_eq!(cursor(&s), (2, 0));
        let (g, _) = crate::restore_state::banner_grays(s.palette.bg);
        assert_eq!(s.term().grid()[Line(1)][Column(39)].bg, Color::Spec(Rgb { r: g, g, b: g }), "the bar spans the line");
        assert_eq!(s.term().grid()[Line(2)][Column(0)].bg, Color::Named(NamedColor::Background), "the colors end with the line");
        // At column 0: no blank line first.
        s.append_banner("again");
        assert_eq!((row(&s, 2), cursor(&s)), ("again".to_string(), (3, 0)));
        // Escape sequences in the text do not act.
        let mut s = Screen::new(40, 5);
        s.append_banner("a\x1b[31mb");
        assert_eq!(row(&s, 0), "a[31mb");
        assert_ne!(s.term().grid()[Line(0)][Column(4)].fg, Color::Named(NamedColor::Red));
        assert!(s.take_requests().is_empty());
    }

    #[test]
    fn banner_lines_skip_triggers() {
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig("exited", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed(b"done\r\n");
        s.append_banner("ssh exited.");
        s.feed(b"next\r\n");
        assert_eq!(alerts(&mut s), 0, "the banner is not the program's output");
        // A banner inside dispatch: the read's lines before it are still checked.
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig("gone", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed(b"it is gone\r\n\x1b]1337;it2ssh=a b c d\x07\x1b]1337;SendConductor=v=2\x07");
        assert_eq!(alerts(&mut s), 1);
        // it2ssh's remote prints a space before its OSCs (`IS:154`): mid-line, in dispatch,
        // the banner (which names it2ssh) is still not checked.
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig("it2ssh", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed(b" \x1b]1337;it2ssh=a b c d\x07\x1b]1337;SendConductor=v=2\x07");
        s.feed(b"next\r\n");
        assert_eq!(alerts(&mut s), 0, "the in-dispatch banner is not checked");
        // A mid-line banner: the program's partial line before it is checked, the banner not.
        let mut s = Screen::new(80, 5);
        s.set_triggers(vec![trig("exited", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed(b"it exited");
        s.append_banner("ssh exited \u{2014} now at A.");
        s.feed(b"$ \r\n");
        assert_eq!(alerts(&mut s), 1, "only the program's line matched");
        // Rows keep their numbers as the screen scrolls; a later line that matches is checked.
        s.feed(b"1\r\n2\r\n3\r\n4\r\n5\r\nexited\r\n");
        assert_eq!(alerts(&mut s), 1);
    }

    #[test]
    fn banner_rows_stay_on_their_grid() {
        // Each grid numbers its rows apart: a primary banner's row number does not keep the
        // alternate screen's row of the same number from being checked.
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig("exited", "AlertTrigger", "x", false)], TriggerPrefs { interactive: true, ..Default::default() });
        s.feed(b"a\r\nb\r\n");
        s.append_banner("ssh exited.");
        s.feed(b"\x1b[?1049h\x1b[H");
        s.feed(b"one\r\ntwo\r\nexited\r\n");
        assert_eq!(alerts(&mut s), 1, "the alternate screen's third row is checked");
    }

    /// Round 2 (l): a pane saved at its own size (a split, not 80x25) and restored the way the
    /// app does it (made at the default size, laid out at another size, fed, then sized again as
    /// the window settles) keeps every line, the last one too, through two restores.
    #[test]
    fn a_restored_pane_keeps_every_line_through_two_restores() {
        use alacritty_terminal::index::{Column, Line};
        let lines = |s: &Screen| -> Vec<String> {
            let g = s.term().grid();
            let top = -(g.history_size() as i32);
            (top..g.screen_lines() as i32).map(|l| (0..g.columns()).map(|c| g[Line(l)][Column(c)].c).collect::<String>().trim_end().to_string()).filter(|t| !t.is_empty()).collect()
        };
        let mut s = Screen::with_scrollback(39, 22, 1000);
        for i in 1..=60 {
            s.feed(format!("line {i}\r\n").as_bytes());
        }
        s.feed(b"MARK-RIGHT\r\n$ ");
        let saved = |s: &Screen| (crate::styled_copy::sgr_restorable(s), (s.term().columns(), s.term().screen_lines()));
        let restore = |((text, at), size): ((String, (usize, usize)), (usize, usize))| {
            let mut r = Screen::with_scrollback(80, 25, 1000);
            r.resize(50, 27);
            r.feed_restored_sized(&text, Some(at), Some(("Session Contents Restored", (38, 102))), Some(size));
            for (c, rows) in [(39, 24), (39, 22), (39, 24)] {
                r.resize(c, rows);
            }
            r
        };
        let first = restore(saved(&s));
        let want: Vec<String> = (1..=60).map(|i| format!("line {i}")).chain(["MARK-RIGHT".to_string()]).collect();
        let got = lines(&first);
        let at = got.iter().position(|l| l == "line 1").unwrap_or_else(|| panic!("line 1 is gone: {got:?}"));
        assert_eq!(got.get(at..at + want.len()), Some(&want[..]), "first restore: {got:?}");
        let second = restore(saved(&first));
        let got = lines(&second);
        let at = got.iter().position(|l| l == "line 1").unwrap_or_else(|| panic!("line 1 is gone: {got:?}"));
        assert_eq!(got.get(at..at + want.len()), Some(&want[..]), "second restore: {got:?}");
        assert!(got.iter().filter(|l| l.starts_with("Session Contents Restored")).count() == 2, "{got:?}");
    }

    /// Rounds 4 and 5: a 9999x9999 saved size is held to 1250x1250, fed at that, and the pane
    /// goes back to its own grid quickly with the text kept.
    #[test]
    fn a_huge_saved_size_is_held_to_the_clamp() {
        use alacritty_terminal::index::{Column, Line};
        let mut r = Screen::with_scrollback(39, 22, 1000);
        let started = cpu();
        r.feed_restored_sized("one\ntwo\n", Some((2, 0)), None, Some((9999, 9999)));
        let took = cpu() - started;
        assert_eq!((r.term().columns(), r.term().screen_lines()), (39, 22));
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
        let g = r.term().grid();
        let top = -(g.history_size() as i32);
        let text: Vec<String> = (top..g.screen_lines() as i32).map(|l| (0..g.columns()).map(|c| g[Line(l)][Column(c)].c).collect::<String>().trim_end().to_string()).filter(|t| !t.is_empty()).collect();
        assert_eq!(text, ["one", "two"]);
    }

    /// Round 5 (I2): a window saved on a big monitor (700x93) and restored into a laptop's
    /// much smaller pane (200x58) is fed at its saved size. Fed at the pane's size, its long
    /// lines wrap, the saved cursor row no longer names the prompt's row and the banner and the
    /// shell's new prompt land away from it.
    #[test]
    fn a_big_saved_window_restores_into_a_small_pane() {
        use alacritty_terminal::index::{Column, Line};
        let long = "x".repeat(500);
        let mut s = Screen::with_scrollback(700, 93, 1000);
        for i in 1..=20 {
            s.feed(format!("line {i} {long}\r\n").as_bytes());
        }
        s.feed(b"MARK-LAST\r\n$ ");
        let (text, at) = crate::styled_copy::sgr_restorable(&s);
        let mut r = Screen::with_scrollback(200, 58, 1000);
        r.feed_restored_sized(&text, Some(at), Some(("Session Contents Restored", (38, 102))), Some((700, 93)));
        assert_eq!((r.term().columns(), r.term().screen_lines()), (200, 58));
        let g = r.term().grid();
        let top = -(g.history_size() as i32);
        // Grid rows, blank ones kept, so a gap between the prompt and the banner shows.
        let got: Vec<String> = (top..g.screen_lines() as i32).map(|l| (0..g.columns()).map(|c| g[Line(l)][Column(c)].c).collect::<String>().trim_end().to_string()).collect();
        let find = |p: &str| got.iter().position(|l| l.starts_with(p)).unwrap_or_else(|| panic!("{p} is gone: {got:?}"));
        let mut last = 0;
        for i in 1..=20 {
            let n = find(&format!("line {i} "));
            assert!(n >= last, "line {i} is out of order: {got:?}");
            last = n;
        }
        let (mark, prompt, banner) = (find("MARK-LAST"), find("$"), find("Session Contents Restored"));
        assert!(last < mark && mark + 1 == prompt, "{got:?}");
        assert_eq!(banner, prompt + 1, "the banner is right under the prompt: {:?}", &got[prompt..banner.min(got.len()).max(prompt)]);
    }

    /// Round 6 (p): a pane that ran plain tmux until its server was killed. The prompt and
    /// "tmux" fill the row exactly, so zsh wraps onto a blank row, and tmux's last screen joins
    /// the history when it leaves (iTerm2's alternate scrollback). The saved text keeps the blank
    /// row and none of tmux's screen, so the restored rows are the ones the pane showed.
    #[test]
    fn a_pane_that_ran_tmux_restores_its_own_rows() {
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line};
        let rows = |s: &Screen| -> Vec<String> {
            let g = s.term().grid();
            let top = -(g.history_size() as i32);
            (top..g.screen_lines() as i32).map(|l| (0..g.columns()).map(|c| g[Line(l)][Column(c)].c).collect::<String>().trim_end().to_string()).collect()
        };
        let prompt = "admin@Manageds-Virtual-Machine ~ % ";
        let mut s = Screen::with_scrollback(39, 24, 1000);
        // zsh at the right margin: " \r" wraps onto the next row, then Enter is "\r\r\n".
        s.feed(format!("{prompt}tmux \r\x1b[K\r\r\n").as_bytes());
        s.feed(b"\x1b[?1049h\x1b[H\x1b[2Jinner %\x1b[24;1H\x1b[30;42m[0] STATUS\x1b[m\x1b[1;9H");
        s.feed(b"\x1b[H\x1b[2J\x1b[?1049l[server exited]\r\n");
        s.feed(format!("{prompt}").as_bytes());
        let live = rows(&s);
        assert!(live.iter().any(|l| l.contains("STATUS")), "tmux's screen is in the live history: {live:?}");
        let shown: Vec<String> = live[live.len() - 24..live.len() - 20].to_vec();
        assert_eq!(shown, [format!("{prompt}tmux"), String::new(), "[server exited]".into(), prompt.trim_end().to_string()]);
        let (text, at) = crate::styled_copy::sgr_restorable(&s);
        assert!(!text.contains("STATUS") && !text.contains("inner"), "{text:?}");
        let mut r = Screen::with_scrollback(39, 24, 1000);
        r.feed_restored_sized(&text, Some(at), None, Some((39, 24)));
        let got = rows(&r);
        assert!(!got.iter().any(|l| l.contains("STATUS")), "{got:?}");
        let at_prompt = got.iter().position(|l| l.ends_with("tmux")).unwrap_or_else(|| panic!("{got:?}"));
        assert_eq!(&got[at_prompt..at_prompt + 4], &shown[..], "{got:?}");
        // Saved again, the rows stay as they are.
        let (again, _) = crate::styled_copy::sgr_restorable(&r);
        assert_eq!(again, text);
        // Plain contents (an arrangement file) leave tmux's screen out too.
        assert!(!s.restorable_text().contains("STATUS"));
        assert!(s.restorable_text().contains("[server exited]"));
    }

    /// Round 6c: tmux's last screen in the history, then the pane gets taller and the grid pulls
    /// those rows onto the screen. The save leaves them out there too, the cursor still names
    /// the prompt's row, and a row the terminal writes over is the shell's again.
    #[test]
    fn a_taller_pane_saves_no_alternate_rows() {
        use alacritty_terminal::index::{Column, Line};
        let mut s = Screen::with_scrollback(10, 3, 100);
        s.feed(b"m1\r\nm2\r\n$ ");
        s.feed(b"\x1b[?1049h\x1b[2;1HTMUXTEXT\r\nSTATUS\x1b[H\x1b[2J\x1b[?1049l");
        s.resize(10, 8);
        let (text, at) = crate::styled_copy::sgr_restorable(&s);
        assert!(!text.contains("TMUXTEXT") && !text.contains("STATUS"), "{text:?}");
        assert!(text.contains("m1") && text.contains("m2"), "{text:?}");
        assert!(!s.restorable_text().contains("TMUXTEXT"));
        let mut r = Screen::with_scrollback(10, 8, 100);
        r.feed_restored(&text, Some(at), None);
        let c = r.term().grid().cursor.point;
        let row: String = (0..2).map(|x| r.term().grid()[Line(c.line.0)][Column(x)].c).collect();
        assert_eq!((row.as_str(), c.column.0), ("$ ", 2), "{text:?} {at:?}");
        // Output written over a pulled-down row belongs to the shell. The cursor goes back
        // below it, so only the cleared mark can keep it (Round 6d Important 3).
        s.feed(b"\x1b[1;1HKEEP\x1b[8;1H");
        let (text, _) = crate::styled_copy::sgr_restorable(&s);
        assert!(text.contains("KEEP"), "{text:?}");
    }

    /// Round 6d: every way the terminal writes a row over a pulled-down tmux row makes it the
    /// shell's (its mark goes), and rows that only move keep theirs. Rows 0..3 are tmux's
    /// (blank, TMUXTEXT, STATUS), then m1, m2 and the prompt.
    #[test]
    fn each_write_over_an_alternate_row_clears_its_mark() {
        use alacritty_terminal::index::{Column, Line};
        let taller = || {
            let mut s = Screen::with_scrollback(10, 3, 100);
            s.feed(b"m1\r\nm2\r\n$ ");
            s.feed(b"\x1b[?1049h\x1b[2;1HTMUXTEXT\r\nSTATUS\x1b[H\x1b[2J\x1b[?1049l");
            s.resize(10, 8);
            s
        };
        let marks = |s: &Screen| -> Vec<bool> { (0..8).map(|l| s.term().grid()[Line(l)].alt()).collect() };
        let text = |s: &Screen| crate::styled_copy::sgr_restorable(s).0;
        let (t, f) = (true, false);
        assert_eq!(marks(&taller()), [t, t, t, f, f, f, f, f]);
        // Each case: what is fed (the cursor then goes to the last row), the marks after it,
        // and the text the save keeps (never tmux's).
        let cases: [(&str, &[u8], [bool; 8], &[&str]); 12] = [
            ("print", b"\x1b[2;1HKEEP", [t, f, t, f, f, f, f, f], &["KEEP", "m1", "m2"]),
            ("erase the whole line", b"\x1b[2;1H\x1b[2K", [t, f, t, f, f, f, f, f], &["m1", "m2"]),
            ("erase from the first column", b"\x1b[2;1H\x1b[K", [t, f, t, f, f, f, f, f], &["m1", "m2"]),
            ("erase the left of a line", b"\x1b[2;10H\x1b[1K", [t, f, t, f, f, f, f, f], &["m1", "m2"]),
            ("erase part of a line", b"\x1b[2;4H\x1b[K", [t, t, t, f, f, f, f, f], &["m1", "m2"]),
            ("erase below", b"\x1b[2;1H\x1b[J", [t, f, f, f, f, f, f, f], &[]),
            ("erase above from row 2", b"\x1b[2;10H\x1b[1J", [f, f, t, f, f, f, f, f], &["m1", "m2"]),
            ("erase the screen", b"\x1b[2J", [f; 8], &["m1", "m2"]),
            ("insert line", b"\x1b[1;1H\x1b[L", [f, t, t, t, f, f, f, f], &["m1", "m2"]),
            ("delete line", b"\x1b[1;1H\x1b[M", [t, t, f, f, f, f, f, f], &["m1", "m2"]),
            ("scroll a region up", b"\x1b[1;3r\x1b[3;1H\n\x1b[r", [t, t, f, f, f, f, f, f], &["m1", "m2"]),
            ("scroll a region down", b"\x1b[1;3r\x1b[1;1H\x1bM\x1b[r", [f, t, t, f, f, f, f, f], &["m1", "m2"]),
        ];
        for (what, feed, want, kept) in cases {
            let mut s = taller();
            s.feed(feed);
            s.feed(b"\x1b[8;1H");
            assert_eq!(marks(&s), want, "{what}");
            let saved = text(&s);
            assert!(!saved.contains("TMUXTEXT") && !saved.contains("STATUS"), "{what}: {saved:?}");
            for k in kept {
                assert!(saved.contains(k), "{what}: {saved:?}");
            }
        }
        // Erase above from the second row clears the first row too.
        let mut s = Screen::with_scrollback(10, 3, 100);
        s.feed(b"ab\r\ncd\x1b[1J");
        let g = s.term().grid();
        assert_eq!(g[Line(0)][Column(0)].c, ' ', "the row above is erased");
    }

    /// Round 6b (Minor 1): the space that keeps a wrapped blank row is plain, whatever color the
    /// row above ends in.
    #[test]
    fn a_kept_blank_row_is_not_colored() {
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::vte::ansi::{Color, NamedColor};
        let mut s = Screen::with_scrollback(5, 4, 100);
        s.feed(b"abc\x1b[41mde \r\x1b[0m\x1b[K\r\r\nx");
        let (text, at) = crate::styled_copy::sgr_restorable(&s);
        let mut r = Screen::with_scrollback(5, 4, 100);
        r.feed_restored(&text, Some(at), None);
        assert_eq!(r.term().grid()[Line(2)][Column(0)].c, 'x', "{text:?}");
        assert_eq!(r.term().grid()[Line(1)][Column(0)].bg, Color::Named(NamedColor::Background), "{text:?}");
    }

    /// Round 6b: a resize never mixes a full-screen program's history rows with the shell's.
    /// A command line wraps across the screen top (its first part in history), tmux's last
    /// screen joins the history between the parts, then the window gets wider or narrower.
    #[test]
    fn a_resize_keeps_alternate_rows_apart_from_the_shell_line() {
        for cols in [20, 8] {
            let mut s = Screen::with_scrollback(10, 3, 100);
            s.feed(b"AAAAAAAAAAAAA\r\nb\r\nc");
            // The alternate screen scrolls first, so its history starts with a text row (T1) right
            // after the A row.
            s.feed(b"\x1b[?1049hT1\r\nT2\r\nT3\r\nT4\r\nTMUXTEXT\x1b[2J\x1b[?1049l");
            s.resize(cols, 3);
            let (text, _) = crate::styled_copy::sgr_restorable(&s);
            let plain: String = crate::restore_state::sgr_safe(&text).split('\x1b').map(|p| p.split_once('m').map_or(p, |(_, t)| t)).collect();
            assert!(!plain.contains('T') && !plain.contains("XT"), "{cols} columns: {plain:?}");
            // Kept and still one line (Round 6b Minor 1).
            assert!(plain.contains(&"A".repeat(13)), "{cols} columns: {plain:?}");
        }
    }

    /// Round 6b: a wrapped row the alternate screen scrolled into its history does not pull
    /// the shell's next row into itself when the window gets wider (that row would be dropped
    /// from the saved session with it).
    #[test]
    fn a_resize_keeps_shell_rows_out_of_alternate_rows() {
        let mut s = Screen::with_scrollback(10, 3, 100);
        s.feed(b"m1\r\nm2\r\nm3");
        s.feed(b"\x1b[?1049h\x1b[3;1HBBBBBBBBBBBBBBB\r\n\r\n\x1b[?1049l");
        s.resize(20, 3);
        // Shell output after the program left scrolls into history after its rows, and is kept.
        s.feed(b"\r\nn1\r\nn2\r\nn3\r\nn4");
        s.resize(10, 3);
        let (text, _) = crate::styled_copy::sgr_restorable(&s);
        assert!(!text.contains('B'), "{text:?}");
        for m in ["m1", "m2", "m3", "n1", "n2", "n3", "n4"] {
            assert!(text.contains(m), "{m} is gone: {text:?}");
        }
    }

    #[test]
    fn restore_matches_the_saved_viewport() {
        use alacritty_terminal::index::{Column, Line};
        let row = |s: &Screen, l: i32| -> String { (0..20).map(|c| s.term().grid()[Line(l)][Column(c)].c).collect::<String>().trim_end().to_string() };
        let cursor = |s: &Screen| (s.term().grid().cursor.point.line.0, s.term().grid().cursor.point.column.0);
        // History above, the prompt on the last row with the cursor after "$ ".
        let mut s = Screen::with_scrollback(20, 4, 100);
        s.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n$ ");
        let (text, at) = crate::styled_copy::sgr_restorable(&s);
        let mut r = Screen::with_scrollback(20, 4, 100);
        r.feed_restored(&text, Some(at), None);
        for l in -2..4 {
            assert_eq!(row(&r, l), row(&s, l), "line {l}");
        }
        assert_eq!(cursor(&r), (3, 2), "the cursor sits where the shell left it");
        // The cursor high on the screen, blank rows below it: they are not pushed away.
        let mut s = Screen::with_scrollback(20, 4, 100);
        s.feed(b"a\r\n");
        let (text, at) = crate::styled_copy::sgr_restorable(&s);
        let mut r = Screen::with_scrollback(20, 4, 100);
        r.feed_restored(&text, Some(at), None);
        assert_eq!((row(&r, 0), cursor(&r)), ("a".to_string(), (1, 0)));
        // A full-screen program is up: the shell's screen and history are what is saved.
        let mut s = Screen::with_scrollback(20, 4, 100);
        s.feed(b"shell\r\n\x1b[?1049hVIM");
        let (text, at) = crate::styled_copy::sgr_restorable(&s);
        assert!(text.contains("shell") && !text.contains("VIM"), "{text:?}");
        assert_eq!(at, (1, 0));
    }

    #[test]
    fn restored_contents_keep_colors_and_fire_nothing() {
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::vte::ansi::{Color, NamedColor};
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig("Reply", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed_restored("\x1b[0;31mReply\x1b[0m\n\x1b]0;evil\x07ok\n", None, None);
        assert_eq!(alerts(&mut s), 0);
        assert!(s.take_requests().is_empty());
        assert_ne!(s.title(), Some("evil"));
        assert_eq!(s.term().grid()[Line(0)][Column(0)].fg, Color::Named(NamedColor::Red));
        assert_eq!(s.term().grid()[Line(1)][Column(0)].c, 'o');
        s.feed(b"Reply\r\n");
        assert_eq!(alerts(&mut s), 1, "new output still fires");
    }

    #[test]
    fn banner_is_one_full_line() {
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::vte::ansi::{Color, Rgb};
        let mut s = Screen::new(20, 5);
        s.set_triggers(vec![trig("Restored", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed_restored("abc", None, Some(("Session Contents Restored on X", (38, 102))));
        let g = s.term().grid();
        let row: String = (0..20).map(|c| g[Line(1)][Column(c)].c).collect();
        assert_eq!(row.trim_end(), "Session Contents Res", "the banner starts its own line");
        assert_eq!(g[Line(0)][Column(0)].c, 'a');
        assert_eq!(g[Line(1)][Column(0)].bg, Color::Spec(Rgb { r: 38, g: 38, b: 38 }));
        assert_eq!(g[Line(1)][Column(0)].fg, Color::Spec(Rgb { r: 102, g: 102, b: 102 }));
        let mut w = Screen::new(40, 5);
        w.feed_restored("", None, Some(("B", (38, 102))));
        let g = w.term().grid();
        assert_eq!(g[Line(0)][Column(39)].bg, Color::Spec(Rgb { r: 38, g: 38, b: 38 }), "the bar spans the width");
        assert_eq!((g.cursor.point.line.0, g.cursor.point.column.0), (1, 0), "the shell starts below it");
        assert_eq!(g[Line(1)][Column(0)].bg, Color::Named(alacritty_terminal::vte::ansi::NamedColor::Background));
        assert_eq!(alerts(&mut s), 0, "triggers do not see the banner");
    }

    /// Item (f): the banner bar is filled to the width the pane had when it was fed (a restored
    /// window is made wider than it ends up). Narrowing must cut the bar, not wrap its tail onto a
    /// gray block of its own.
    /// A program that later draws its own full-width bar on the banner's row keeps that bar's
    /// tail: the banner was written over, so it is forgotten.
    #[test]
    fn a_bar_drawn_over_the_banner_row_is_the_programs() {
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::vte::ansi::{Color, NamedColor};
        let mut s = Screen::new(40, 6);
        s.feed_restored("abc", None, Some(("Session Contents Restored on X", (38, 102))));
        s.feed(b"\x1b[2;1H\x1b[44m\x1b[2Kprompt\x1b[0m\r\n");
        s.resize(30, 6);
        let g = s.term().grid();
        let top = -(g.history_size() as i32);
        let blue = (top..g.screen_lines() as i32).flat_map(|l| (0..30).map(move |c| (l, c))).filter(|&(l, c)| g[Line(l)][Column(c)].bg == Color::Named(NamedColor::Blue)).count();
        assert_eq!(blue, 40, "the program's bar keeps all 40 cells");
        assert!(s.restored_bar.is_none(), "the banner row is forgotten");
    }

    #[test]
    fn a_narrowed_banner_bar_leaves_no_gray_block() {
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
        let mut s = Screen::new(40, 6);
        s.feed_restored("abc", None, Some(("Session Contents Restored on X", (38, 102))));
        s.resize(30, 6);
        let g = s.term().grid();
        let bar = Color::Spec(Rgb { r: 38, g: 38, b: 38 });
        assert_eq!(g[Line(1)][Column(29)].bg, bar, "the bar still spans the new width");
        for line in 2..6 {
            for c in 0..30 {
                assert_eq!(g[Line(line)][Column(c)].bg, Color::Named(NamedColor::Background), "gray at line {line} column {c}");
            }
        }
        // A wrapped line's colored tail is part of its text and stays.
        let mut w = Screen::new(20, 4);
        w.feed(b"\x1b[41m");
        w.feed("x".repeat(30).as_bytes());
        w.feed(b"\x1b[0m");
        w.resize(10, 4);
        let g = w.term().grid();
        assert_eq!(g[Line(1)][Column(9)].bg, Color::Named(NamedColor::Red));
        // A program's own full-width colored row (not the banner) keeps its tail: reflow wraps it
        // as it would any text.
        let mut p = Screen::new(40, 6);
        p.feed(b"\x1b[44m\x1b[2Kprompt\x1b[0m\r\n");
        p.resize(30, 6);
        let g = p.term().grid();
        let top = -(g.history_size() as i32);
        let blue = (top..g.screen_lines() as i32).flat_map(|l| (0..30).map(move |c| (l, c))).filter(|&(l, c)| g[Line(l)][Column(c)].bg == Color::Named(NamedColor::Blue)).count();
        assert_eq!(blue, 40, "all 40 blue cells stay, the tail wrapped onto the next row");
    }

    #[test]
    fn gateway_messages_print_literally() {
        let mut s = Screen::new(40, 5);
        s.feed(b"\x1b[31;44m");
        s.print_message("tmux \x1b]0;evil\x07on");
        assert_ne!(s.title(), Some("evil"), "no escape sequence acts");
        let g = s.term().grid();
        assert_eq!(g[Line(0)][Column(0)].c, 't');
        assert_eq!(g[Line(0)][Column(0)].fg, Color::Named(alacritty_terminal::vte::ansi::NamedColor::Foreground), "default colors");
        assert_eq!(g[Line(0)][Column(0)].bg, Color::Named(alacritty_terminal::vte::ansi::NamedColor::Background));
        assert_eq!((g.cursor.point.line.0, g.cursor.point.column.0), (1, 0), "then a new line");
    }

    #[test]
    fn restored_text_fires_nothing() {
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig("Reply", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed_inert("Reply one\nReply two\x1b]0;evil\x07\n");
        assert_eq!(alerts(&mut s), 0, "saved text is not new output");
        assert!(s.take_requests().is_empty(), "no escape sequence acts");
        assert_ne!(s.title(), Some("evil"));
        s.feed(b"\r\n");
        assert_eq!(alerts(&mut s), 0, "the restored lines are not checked later either");
        s.feed(b"Reply three\r\n");
        assert_eq!(alerts(&mut s), 1, "new output still fires");
    }

    #[test]
    fn each_line_is_checked_once() {
        let mut s = Screen::with_scrollback(40, 5, 10000);
        s.set_triggers(vec![trig(r"^line (\d+)$", "iTermSetUserVariableTrigger", "last\u{1}\\1", false)], TriggerPrefs::default());
        // This counts lines, not time: a loaded machine must not spend the read's budget, nor
        // the pattern's own (a pattern that used it is off for the session).
        s.triggers.budget = Some(Duration::from_secs(60));
        s.triggers.pattern_budget = Some(Duration::from_secs(60));
        // In reads of a hundred lines: one read has a time budget (B5).
        for chunk in 0..30 {
            let text: String = (chunk * 100..chunk * 100 + 100).map(|i| format!("line {i}\r\n")).collect();
            s.feed(text.as_bytes());
        }
        assert_eq!(s.shell().vars.get("last").map(String::as_str), Some("2999"));
        assert_eq!(s.triggers.lines_checked, 3000);
        s.feed(b"line x\r\nline y\r\n");
        assert_eq!(s.triggers.lines_checked, 3002, "no line twice");
    }

    #[test]
    fn wrapped_lines_are_one_logical_line() {
        let mut s = Screen::new(10, 5);
        s.set_triggers(vec![trig("jK", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed(b"abcdefghijKLM\r\n");
        assert_eq!(alerts(&mut s), 1);
        assert_eq!(s.triggers.lines_checked, 1, "two rows, one line");
    }

    #[test]
    fn instant_triggers_fire_once_per_line() {
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig("foo", "AlertTrigger", "x", true)], TriggerPrefs::default());
        let t0 = std::time::Instant::now();
        s.feed(b"foo");
        assert_eq!(alerts(&mut s), 0, "not yet: no line ended");
        s.check_instant_triggers(t0);
        assert_eq!(alerts(&mut s), 1);
        s.check_instant_triggers(t0 + std::time::Duration::from_secs(1));
        assert_eq!(alerts(&mut s), 0, "once per line");
        s.feed(b" more\r\n");
        assert_eq!(alerts(&mut s), 0, "the line's end does not fire it again");
        s.feed(b"foo");
        s.check_instant_triggers(t0 + std::time::Duration::from_secs(2));
        assert_eq!(alerts(&mut s), 1, "a new line");
        s.check_instant_triggers(t0 + std::time::Duration::from_millis(2100));
        assert_eq!(alerts(&mut s), 0);
    }

    #[test]
    fn empty_matches_do_nothing() {
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig("x*", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed(b"abc\r\n");
        assert_eq!(alerts(&mut s), 0);
        s.set_triggers(vec![trig(".", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed(b"abc\r\n");
        assert_eq!(alerts(&mut s), 1, "one alert per line, not per match");
    }

    /// A highlight on a wrapped line writes the rows above the one that just changed, rows
    /// alacritty did not damage this feed; the renderer must still be told, or they keep their
    /// old picture.
    #[test]
    fn a_wrapped_highlight_marks_its_rows_for_the_renderer() {
        use crate::screen::RowDamage;
        let mut s = Screen::new(10, 6);
        s.set_triggers(vec![trig("a+", "HighlightTrigger", "{#ff0000,}", false)], TriggerPrefs::default());
        s.feed(b"aaaaaaaaaaaaaaaaaaaaaaaaa");
        s.take_render_damage();
        s.take_render_damage();
        s.feed(b"aaaaa\r\n");
        assert_eq!(cell(&s, 0, 0).fg, spec(255, 0, 0), "the first row was highlighted");
        let seen = s.take_render_damage();
        assert!(matches!(&seen, RowDamage::Full) || matches!(&seen, RowDamage::Rows(r) if r[0] && r[1]), "rows 0 and 1 reported: {seen:?}");
    }

    #[test]
    fn lines_gone_before_the_check() {
        let mut s = Screen::with_scrollback(40, 3, 2);
        s.set_triggers(vec![trig("line", "HighlightTrigger", "{#ff0000,}", false)], TriggerPrefs::default());
        s.triggers.budget = Some(Duration::from_secs(60));
        s.triggers.pattern_budget = Some(Duration::from_secs(60));
        let text: String = (0..50).map(|i| format!("line {i}\r\n")).collect();
        s.feed(text.as_bytes());
        // The read goes in pieces, so every line is checked before it scrolls away, and no
        // cell action touches a row that is gone.
        assert_eq!(s.triggers.lines_checked, 50);
    }

    #[test]
    fn alt_screen_needs_the_profile_switch() {
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig("foo", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed(b"\x1b[?1049hfoo\r\n");
        assert_eq!(alerts(&mut s), 0);
        s.set_triggers(vec![trig("foo", "AlertTrigger", "x", false)], TriggerPrefs { interactive: true, ..Default::default() });
        s.feed(b"foo\r\n");
        assert_eq!(alerts(&mut s), 1);
    }

    #[test]
    fn job_field_gates_triggers() {
        let mut s = Screen::new(40, 5);
        let mut t = trig("foo", "AlertTrigger", "x", false);
        t.job = "Vim.exe".into();
        s.set_triggers(vec![t], TriggerPrefs::default());
        s.feed(b"foo\r\n");
        assert_eq!(alerts(&mut s), 0, "vim is not running");
        s.set_job(None, vec!["vim".into(), "cmd".into()]);
        s.feed(b"foo\r\n");
        assert_eq!(alerts(&mut s), 1, "vim is in the ancestors");
    }

    #[test]
    fn interpolated_parameters() {
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig("id=(\\w+)", "AlertTrigger", "got \\(matches[1]) on \\(session.name)", false)], TriggerPrefs { interpolated: true, ..TriggerPrefs::default() });
        s.app_vars.insert("session.name".into(), "Main".into());
        s.feed(b"id=abc\r\n");
        let texts: Vec<String> = s.take_requests().into_iter().filter_map(|r| match r {
            Request::Trigger(TriggerRequest::Alert { text, .. }) => Some(text),
            _ => None,
        }).collect();
        assert_eq!(texts, vec!["got abc on Main"]);
    }

    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::term::cell::Flags;
    use alacritty_terminal::vte::ansi::{Color, Rgb};

    fn one(regex: &str, action: &str, parameter: &str, text: &[u8]) -> Screen {
        let mut s = Screen::with_scrollback(40, 6, 100);
        s.set_triggers(vec![trig(regex, action, parameter, false)], TriggerPrefs::default());
        s.feed(text);
        s
    }

    fn cell(s: &Screen, line: i32, col: usize) -> alacritty_terminal::term::cell::Cell {
        s.term().grid()[Line(line)][Column(col)].clone()
    }

    fn spec(r: u8, g: u8, b: u8) -> Color {
        Color::Spec(Rgb { r, g, b })
    }

    #[test]
    fn highlight_text_colors_the_match() {
        let s = one("err", "HighlightTrigger", "{#ff0000,#0000ff}", b"an err here\r\n");
        assert_eq!((cell(&s, 0, 3).fg, cell(&s, 0, 3).bg), (spec(255, 0, 0), spec(0, 0, 255)));
        assert_eq!(cell(&s, 0, 5).fg, spec(255, 0, 0));
        assert_ne!(cell(&s, 0, 2).fg, spec(255, 0, 0), "only the match");
        assert_ne!(cell(&s, 0, 6).fg, spec(255, 0, 0));
        let s = one("err", "HighlightTrigger", "{,#00ff00}", b"err\r\n");
        assert_eq!(cell(&s, 0, 0).bg, spec(0, 255, 0));
        assert_ne!(cell(&s, 0, 0).fg, spec(0, 255, 0), "an empty side stays");
        let s = one("err", "HighlightTrigger", "2", b"err err\r\n");
        assert_eq!((cell(&s, 0, 0).fg, cell(&s, 0, 0).bg), (spec(255, 255, 255), spec(255, 0, 0)), "legacy preset: White on Red");
        assert_eq!(cell(&s, 0, 4).bg, spec(255, 0, 0), "every match");
        let s = one("err", "HighlightTrigger", "", b"err\r\n");
        assert_eq!(cell(&s, 0, 0).bg, spec(255, 0, 0), "default white on red");
        assert_eq!(highlight_colors("1009"), (Some(Rgb { r: 255, g: 255, b: 0 }), None), "Yellow Foreground");
        assert_eq!(highlight_colors("2005"), (None, Some(Rgb { r: 255, g: 0, b: 0 })), "Red Background");
    }

    #[test]
    fn highlight_line_colors_the_line() {
        let s = one("warn", "iTermHighlightLineTrigger", "{,#ff0000}", b"a warn\r\nnext\r\n");
        assert_eq!(cell(&s, 0, 0).bg, spec(255, 0, 0));
        assert_eq!(cell(&s, 0, 39).bg, spec(255, 0, 0), "the whole width");
        assert_ne!(cell(&s, 1, 0).bg, spec(255, 0, 0));
    }

    #[test]
    fn change_style_applies_sgr() {
        let s = one("hot", "iTermSGRTrigger", "1;31", b"so hot\r\n");
        let c = cell(&s, 0, 3);
        assert!(c.flags.contains(Flags::BOLD));
        assert_eq!(c.fg, Color::Indexed(1));
        let s = one("hot", "iTermSGRTrigger", "38:2:1:10:20:30;4", b"hot\r\n");
        assert_eq!(cell(&s, 0, 0).fg, spec(10, 20, 30));
        assert!(cell(&s, 0, 0).flags.contains(Flags::UNDERLINE));
        let s = one("hot", "iTermSGRTrigger", "48;5;200", b"hot\r\n");
        assert_eq!(cell(&s, 0, 0).bg, Color::Indexed(200));
    }

    #[test]
    fn change_style_sets_and_clears_overline() {
        let s = one("hot", "iTermSGRTrigger", "53", b"hot\r\n");
        assert!(cell(&s, 0, 0).flags.contains(Flags::OVERLINE));
        // 0 resets it with the other attributes, 55 removes it alone.
        let s = one("hot", "iTermSGRTrigger", "53;1;0", b"hot\r\n");
        assert!(!cell(&s, 0, 0).flags.contains(Flags::OVERLINE));
        let s = one("hot", "iTermSGRTrigger", "53;1;55", b"hot\r\n");
        assert!(!cell(&s, 0, 0).flags.contains(Flags::OVERLINE));
        assert!(cell(&s, 0, 0).flags.contains(Flags::BOLD));
    }

    #[test]
    fn change_style_sets_and_clears_blink() {
        let s = one("hot", "iTermSGRTrigger", "5", b"hot\r\n");
        assert!(cell(&s, 0, 0).flags.contains(Flags::BLINK));
        // 0 resets it with the other attributes, 25 removes it alone.
        let s = one("hot", "iTermSGRTrigger", "5;1;0", b"hot\r\n");
        assert!(!cell(&s, 0, 0).flags.contains(Flags::BLINK));
        let s = one("hot", "iTermSGRTrigger", "5;1;25", b"hot\r\n");
        assert!(!cell(&s, 0, 0).flags.contains(Flags::BLINK));
        assert!(cell(&s, 0, 0).flags.contains(Flags::BOLD));
    }

    #[test]
    fn hyperlink_trigger_links_cells() {
        let s = one(r"id(\d+)", "iTermHyperlinkTrigger", "https://example.com/\\1", b"see id42 now\r\n");
        assert_eq!(cell(&s, 0, 4).hyperlink().map(|h| h.uri().to_string()), Some("https://example.com/42".into()));
        assert_eq!(cell(&s, 0, 3).hyperlink(), None);
        let s = one(r"id(\d+)", "iTermHyperlinkTrigger", "not a url", b"id42\r\n");
        assert_eq!(cell(&s, 0, 0).hyperlink(), None);
    }

    #[test]
    fn annotate_and_marks() {
        let mut s = one("todo", "AnnotateTrigger", "look here", b"a todo item\r\n");
        assert_eq!(s.notes_in_order().len(), 1);
        let mut s2 = one("mark me", "MarkTrigger", "0", b"x\r\nmark me\r\n");
        assert!(s2.marks_in_order().iter().any(|(l, _)| *l == 1));
        let mut s3 = one("build", "iTermSetNamedMarkTrigger", "Build \\0", b"build\r\n");
        assert!(s3.marks_in_order().iter().any(|(_, m)| m.name.as_deref() == Some("Build build")));
        let _ = &mut s;
    }

    #[test]
    fn fold_to_named_mark() {
        let mut s = Screen::with_scrollback(40, 8, 100);
        s.set_triggers(vec![trig("^start$", "iTermSetNamedMarkTrigger", "top", false), trig("^end$", "iTermFoldTrigger", "top", false)], TriggerPrefs::default());
        s.feed(b"start\r\na\r\nb\r\nend\r\n$ ");
        assert_eq!(s.fold_count(), 1);
        let mut t = Screen::new(40, 5);
        t.set_triggers(vec![trig("^end$", "iTermFoldTrigger", "nope", false)], TriggerPrefs::default());
        t.feed(b"end\r\n");
        assert_eq!(t.fold_count(), 0, "no mark with that name");
    }

    #[test]
    fn prompt_detected_marks_once() {
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig(r"^\$ ", "iTermShellPromptTrigger", "", true)], TriggerPrefs::default());
        s.feed(b"out\r\n$ ");
        let t0 = std::time::Instant::now();
        s.check_instant_triggers(t0);
        s.check_instant_triggers(t0 + std::time::Duration::from_secs(1));
        let prompts = s.marks_in_order().into_iter().filter(|(_, m)| m.kind == crate::marks::Kind::Prompt).count();
        assert_eq!(prompts, 1);
    }

    #[test]
    fn report_directory_and_host() {
        let s = one(r"cd (\S+)", "SetDirectoryTrigger", "/tmp/\\1", b"cd x\r\n");
        assert_eq!(s.shell().cwd.as_deref(), Some("/tmp/x"));
        let s = one("login", "SetHostnameTrigger", "bob@box", b"login\r\n");
        assert_eq!((s.shell().user.as_deref(), s.shell().host.as_deref()), (Some("bob"), Some("box")));
    }

    #[test]
    fn injected_text_does_not_refire_forever() {
        let mut s = Screen::with_scrollback(40, 6, 100);
        s.set_triggers(vec![trig("ping", "iTermInjectTrigger", "ping\\r\\n", false)], TriggerPrefs::default());
        s.feed(b"ping\r\n");
        let rows: Vec<String> = (0..6).map(|l| s.line_text(l).trim_end().to_string()).collect();
        assert_eq!(rows.iter().filter(|r| *r == "ping").count(), 2, "{rows:?}");
        assert_eq!(s.triggers.lines_checked, 1);
    }

    fn requests(s: &mut Screen) -> Vec<TriggerRequest> {
        s.take_requests().into_iter().filter_map(|r| match r {
            Request::Trigger(t) => Some(t),
            _ => None,
        }).collect()
    }

    /// The workgroup triggers carry only what was stored: output never reaches the id, a Session
    /// Ended match does nothing, and the leader-only flag is read from the event params.
    #[test]
    fn workgroup_trigger_requests_carry_only_stored_text() {
        let mut s = one(r"go (\S+)", "iTermEnterWorkgroupTrigger", "builtin.claudeCode", b"go \x1b[31mevil\r\n");
        assert_eq!(requests(&mut s), vec![TriggerRequest::EnterWorkgroup { param: "builtin.claudeCode".into() }]);
        let mut s = one(r"go (\S+)", "iTermEnterWorkgroupTrigger", "\\1", b"go evil\r\n");
        assert_eq!(requests(&mut s), vec![TriggerRequest::EnterWorkgroup { param: "\\1".into() }], "a capture in the parameter is never substituted");
        let mut s = one("go", "iTermEnterWorkgroupTrigger", "", b"go\r\n");
        assert_eq!(requests(&mut s), vec![TriggerRequest::EnterWorkgroup { param: String::new() }]);
        let mut s = one("go", "iTermEnterWorkgroupTrigger", &"x".repeat(200), b"go\r\n");
        assert!(requests(&mut s).is_empty(), "an id longer than any real one is dropped");
        let mut s = one("go", "iTermExitWorkgroupTrigger", "", b"go\r\n");
        assert_eq!(requests(&mut s), vec![TriggerRequest::ExitWorkgroup { leader_only: false }]);
        let mut t = trig("go", "iTermExitWorkgroupTrigger", "", false);
        t.extra.insert("eventParams".into(), toml::Value::Table(toml::Table::from_iter([("leaderOnly".to_string(), toml::Value::Boolean(true))])));
        let mut s = Screen::with_scrollback(40, 6, 100);
        s.set_triggers(vec![t], TriggerPrefs::default());
        s.feed(b"go\r\n");
        assert_eq!(requests(&mut s), vec![TriggerRequest::ExitWorkgroup { leader_only: true }]);
        // A stored Session Ended match has no live session to act on.
        let mut t = trig("", "iTermEnterWorkgroupTrigger", "a", false);
        t.match_type = crate::trigger_events::EventKind::SessionEnded.match_type();
        let mut s = Screen::with_scrollback(40, 6, 100);
        s.set_triggers(vec![t], TriggerPrefs::default());
        s.fire_event(crate::trigger_events::EventKind::SessionEnded, &Default::default(), &[]);
        assert!(requests(&mut s).is_empty());
    }

    #[test]
    fn captures_never_add_a_command_to_a_cmd_line() {
        let _cmd = crate::semantic::cmd_shell_in_test();
        for (action, silent) in [("ScriptTrigger", None), ("CoprocessTrigger", Some(false)), ("MuteCoprocessTrigger", Some(true))] {
            let want = |c: &str| match silent {
                None => TriggerRequest::RunCommand(c.into()),
                Some(silent) => TriggerRequest::Coprocess { cmd: c.into(), silent },
            };
            // A capture is quoted (the line runs under /s).
            let mut s = one(r"x(\S+)", action, "run \\1", b"xfoo\r\n");
            assert_eq!(requests(&mut s), vec![want("run \"foo\"")], "{action}");
            // A capture that cmd.exe would expand or unquote is refused, not run.
            for text in [&b"x%COMSPEC%\r\n"[..], b"xa\"&calc\r\n", b"xfoo&calc\r\n"] {
                let mut s = one(r"x(\S+)", action, "run \\1", text);
                let got = requests(&mut s);
                assert!(matches!(&got[..], [TriggerRequest::ParameterError { text, .. }] if text == crate::semantic::CMD_REFUSED), "{action}: {got:?}");
            }
            // A capture the parameter does not use does not matter.
            let mut s = one(r"x(\S+)", action, "run", b"xa%b\r\n");
            assert_eq!(requests(&mut s), vec![want("run")], "{action}");
        }
        // Other actions keep the capture as it is.
        let mut s = one(r"x(\S+)", "SendTextTrigger", "\\1", b"xa%b\r\n");
        assert_eq!(requests(&mut s), vec![TriggerRequest::SendText("a%b".into())]);
    }

    #[test]
    fn interpolated_captures_are_quoted_for_a_cmd_line() {
        let _cmd = crate::semantic::cmd_shell_in_test();
        let run = |text: &[u8]| {
            let mut s = Screen::with_scrollback(40, 6, 100);
            s.set_triggers(vec![trig(r"x(\S+)", "ScriptTrigger", "run \\(matches[1])", false)], TriggerPrefs { interpolated: true, ..TriggerPrefs::default() });
            s.feed(text);
            requests(&mut s)
        };
        assert_eq!(run(b"xfoo\r\n"), vec![TriggerRequest::RunCommand("run \"foo\"".into())]);
        assert!(matches!(&run(b"xfoo&calc\r\n")[..], [TriggerRequest::ParameterError { .. }]));
        assert!(matches!(&run(b"x%COMSPEC%\r\n")[..], [TriggerRequest::ParameterError { .. }]));
    }

    /// An interpolated value inside the parameter's own quotes goes in bare (one argument), and
    /// one outside them gets quotes: captures and variables alike.
    #[test]
    fn interpolated_values_in_the_templates_quotes_stay_one_argument() {
        let _cmd = crate::semantic::cmd_shell_in_test();
        let mut s = Screen::with_scrollback(40, 6, 100);
        s.set_triggers(vec![trig(r"x (.+)", "ScriptTrigger", "git log \"\\(matches[1])\" \\(session.path) \"\\(session.path)\"", false)], TriggerPrefs { interpolated: true, ..TriggerPrefs::default() });
        s.shell_mut().cwd = Some("C:\\a b".into());
        s.feed(b"x a --flag\r\n");
        let got = requests(&mut s);
        assert_eq!(got, vec![TriggerRequest::RunCommand("git log \"a --flag\" \"C:\\a b\" \"C:\\a b\"".into())]);
    }

    #[test]
    fn interpolated_variables_never_add_a_command_to_a_cmd_line() {
        let _cmd = crate::semantic::cmd_shell_in_test();
        for action in ["ScriptTrigger", "CoprocessTrigger", "MuteCoprocessTrigger"] {
            for (param, name, value) in [("run \\(session.path)", "cwd", "C:\\a&calc"), ("run \"\\(session.path)\"", "cwd", "C:\\a&calc"), ("run \\(user.x)", "x", "a|b"), ("run \\(session.path)", "cwd", "C:\\dir\\")] {
                let mut s = Screen::with_scrollback(40, 6, 100);
                s.set_triggers(vec![trig("go", action, param, false)], TriggerPrefs { interpolated: true, ..TriggerPrefs::default() });
                if name == "cwd" {
                    s.shell_mut().cwd = Some(value.into());
                } else {
                    s.shell_mut().vars.insert(name.into(), value.into());
                }
                s.feed(b"go\r\n");
                let got = requests(&mut s);
                assert!(matches!(&got[..], [TriggerRequest::ParameterError { text, .. }] if text == crate::semantic::CMD_REFUSED), "{action} {param} {value}: {got:?}");
            }
        }
    }

    #[test]
    fn user_variable_names() {
        let s = one("x", "iTermSetUserVariableTrigger", "user.a\u{1}v", b"x\r\n");
        assert_eq!(s.shell().vars.get("a").map(String::as_str), Some("v"));
        let s = one("x", "iTermSetUserVariableTrigger", "a.b\u{1}v", b"x\r\n");
        assert!(s.shell().vars.is_empty(), "a dotted name is refused");
    }

    /// iTerm2 c9f1ca0f0: text the trigger matched is put in the title as it is. A call in it is
    /// not run, and not evaluated.
    #[test]
    fn set_title_trigger_value_cannot_call() {
        for (param, want, interpolated) in [("\\1", "\\(f())", false), ("x \\1", "x \\(f())", false), ("\\(matches[1])", "\\(f())", true), ("t \\(matches[1])!", "t \\(f())!", true)] {
            let mut s = Screen::with_scrollback(40, 6, 100);
            s.set_triggers(vec![trig("go (.*)", "iTermSetTitleTrigger", param, false)], TriggerPrefs { interpolated, ..TriggerPrefs::default() });
            s.feed(b"go \\(f())\r\n");
            let got: Vec<TriggerRequest> = s.take_requests().into_iter().filter_map(|r| match r {
                Request::Trigger(t) => Some(t),
                _ => None,
            }).collect();
            assert_eq!(got, vec![TriggerRequest::SetTitle(want.into())], "{param} interpolated={interpolated}");
        }
    }

    #[test]
    fn window_requests() {
        let cases: Vec<(&str, &str, TriggerRequest)> = vec![
            ("BellTrigger", "", TriggerRequest::Bell),
            ("BounceTrigger", "1", TriggerRequest::Bounce { until_active: false }),
            ("BounceTrigger", "0", TriggerRequest::Bounce { until_active: true }),
            ("SendTextTrigger", "yes\\r", TriggerRequest::SendText("yes\r".into())),
            ("ScriptTrigger", "echo hi", TriggerRequest::RunCommand("echo hi".into())),
            ("iTermSetTitleTrigger", "T", TriggerRequest::SetTitle("T".into())),
            ("iTermSetTabStatusTrigger", "#00ff00\u{1}#ffffff\u{1}work", TriggerRequest::TabStatus { dot: "#00ff00".into(), text: "#ffffff".into(), status: "work".into() }),
            ("iTermBufferInputTrigger", "0", TriggerRequest::BufferInput(true)),
            ("iTermBufferInputTrigger", "1", TriggerRequest::BufferInput(false)),
            ("iTermSetProfileBooleanTrigger", "Silence Bell\u{1}1", TriggerRequest::ProfileSetting { key: "Silence Bell".into(), on: true }),
            ("MuteCoprocessTrigger", "cat", TriggerRequest::Coprocess { cmd: "cat".into(), silent: true }),
            ("iTermUserNotificationTrigger", "done", TriggerRequest::Notify { trigger: 0, text: "done".into() }),
            ("GrowlTrigger", "done", TriggerRequest::Notify { trigger: 0, text: "done".into() }),
            ("CaptureTrigger", "", TriggerRequest::Captured { needs_shell_integration: true }),
            ("PasswordTrigger", "github", TriggerRequest::OpenPasswordManager("github".into())),
            ("PasswordTrigger", "Open Password Manager to Unlock", TriggerRequest::OpenPasswordManager("Open Password Manager to Unlock".into())),
        ];
        for (action, param, want) in cases {
            let mut s = one("go", action, param, b"go\r\n");
            let got: Vec<TriggerRequest> = s.take_requests().into_iter().filter_map(|r| match r {
                Request::Trigger(t) => Some(t),
                _ => None,
            }).collect();
            assert_eq!(got, vec![want], "{action}");
        }
    }

    #[test]
    fn moving_the_cursor_up_does_not_recheck() {
        let mut s = Screen::new(40, 8);
        s.set_triggers(vec![trig("done", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed(b"a done\r\nb\r\nc\r\n");
        assert_eq!(alerts(&mut s), 1);
        // A progress display: up three rows, redraw, back down.
        s.feed(b"\x1b[3A\rA done");
        s.feed(b"\x1b[3B\r");
        s.feed(b"d\r\n");
        assert_eq!(alerts(&mut s), 0, "no line checked twice");
    }

    #[test]
    fn a_read_bigger_than_the_scrollback_checks_every_line() {
        let mut s = Screen::with_scrollback(40, 5, 100);
        s.triggers.budget = Some(Duration::from_secs(60));
        s.triggers.pattern_budget = Some(Duration::from_secs(60));
        s.set_triggers(vec![trig(r"^line (\d+)$", "iTermSetUserVariableTrigger", "last\u{1}\\1", false)], TriggerPrefs::default());
        let text: String = (0..3000).map(|i| format!("line {i}\r\n")).collect();
        s.feed(text.as_bytes());
        assert_eq!(s.triggers.lines_checked, 3000);
        assert_eq!(s.shell().vars.get("last").map(String::as_str), Some("2999"));
    }

    #[test]
    fn clear_and_alternate_visits_keep_row_numbers() {
        let mut s = Screen::with_scrollback(40, 5, 100);
        s.set_triggers(vec![trig("x", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed(b"a\r\nb\r\n\x1b[H\x1b[2Jx1\r\nx2\r\n");
        assert_eq!(s.triggers.lines_checked, 4, "lines after a clear in the same read are checked");
        assert_eq!(alerts(&mut s), 2);
        let alt: String = (0..20).map(|i| format!("alt {i}\r\n")).collect();
        s.feed(format!("\x1b[?1049h{alt}\x1b[?1049lx3\r\n").as_bytes());
        assert_eq!(s.triggers.lines_checked, 5, "the alternate screen's scrolling does not renumber the main screen");
        assert_eq!(alerts(&mut s), 1);
    }

    #[test]
    fn password_trigger_takes_backreferences() {
        let mut s = one(r"password for (\w+):", "PasswordTrigger", "\\1", b"password for github:\r\n");
        let got: Vec<TriggerRequest> = s.take_requests().into_iter().filter_map(|r| match r {
            Request::Trigger(t) => Some(t),
            _ => None,
        }).collect();
        assert_eq!(got, vec![TriggerRequest::OpenPasswordManager("github".into())]);
    }

    #[test]
    fn interpolation_only_with_an_expression() {
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig(r"id=(\w+)", "SendTextTrigger", "\\1\\r", false)], TriggerPrefs { interpolated: true, ..TriggerPrefs::default() });
        s.feed(b"id=abc\r\n");
        let got: Vec<TriggerRequest> = s.take_requests().into_iter().filter_map(|r| match r {
            Request::Trigger(t) => Some(t),
            _ => None,
        }).collect();
        assert_eq!(got, vec![TriggerRequest::SendText("abc\r".into())], "no \\( in the parameter: plain backreferences");
    }

    #[test]
    fn parameter_errors_are_reported_once() {
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![trig("x", "AlertTrigger", "\\(f(1))", false)], TriggerPrefs { interpolated: true, ..TriggerPrefs::default() });
        s.feed(b"x\r\nx\r\n");
        let errors: Vec<TriggerRequest> = s.take_requests().into_iter().filter_map(|r| match r {
            Request::Trigger(t @ TriggerRequest::ParameterError { .. }) => Some(t),
            _ => None,
        }).collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn refreshing_settings_keeps_trigger_state() {
        let mut s = Screen::new(40, 5);
        let list = vec![trig("Password:", "AlertTrigger", "x", true)];
        s.set_triggers(list.clone(), TriggerPrefs::default());
        s.feed(b"Password:");
        let t0 = std::time::Instant::now();
        s.check_instant_triggers(t0);
        assert_eq!(alerts(&mut s), 1);
        s.set_triggers(list.clone(), TriggerPrefs::default());
        s.check_instant_triggers(t0 + std::time::Duration::from_secs(1));
        assert_eq!(alerts(&mut s), 0, "a settings refresh does not fire it again");
        s.disable_trigger_here(0);
        s.set_triggers(list, TriggerPrefs::default());
        assert!(s.triggers.list[0].off_here, "Disable This Alert lasts the session");
    }

    #[test]
    fn inject_that_switches_screens_stops_the_line() {
        let mut s = Screen::with_scrollback(40, 5, 100);
        s.set_triggers(vec![trig("go", "iTermInjectTrigger", "\\e[?1049h", false), trig(".", "HighlightTrigger", "", false)], TriggerPrefs::default());
        let text: String = std::iter::once("go\r\n".to_string()).chain((0..20).map(|i| format!("l{i}\r\n"))).collect();
        s.feed(text.as_bytes());
        assert!(s.term().mode().contains(alacritty_terminal::term::TermMode::ALT_SCREEN));
    }

    #[test]
    fn profile_setting_needs_a_check_box_key() {
        let mut s = one("go", "iTermSetProfileBooleanTrigger", "Triggers\u{1}1", b"go\r\n");
        assert!(s.take_requests().is_empty(), "not a check box setting");
    }

    fn trigger_requests(s: &mut Screen) -> Vec<TriggerRequest> {
        s.take_requests().into_iter().filter_map(|r| match r {
            Request::Trigger(t) => Some(t),
            _ => None,
        }).collect()
    }

    #[test]
    fn invoke_trigger_asks_the_window() {
        let want = |input: &str| TriggerRequest::Invoke { invocation: "f(x: matches[1])".into(), captures: vec!["ab".into(), "b".into()], ranges: vec![(1, 2), (2, 1)], input: input.into(), line: 0 };
        let mut s = one("a(b)", "iTermRPCTrigger", "f(x: matches[1])", b"xab\r\n");
        assert_eq!(trigger_requests(&mut s), vec![want("xab")]);
        // Each match on the line invokes.
        let mut s = one("a(b)", "iTermRPCTrigger", "f(x: matches[1])", b"\r\n\r\nabab\r\n");
        let got = trigger_requests(&mut s);
        let ranges: Vec<_> = got.iter().filter_map(|r| match r {
            TriggerRequest::Invoke { ranges, line, input, .. } if input == "abab" && *line == 2 => Some(ranges.clone()),
            _ => None,
        }).collect();
        assert_eq!(ranges, vec![vec![(0, 2), (1, 1)], vec![(2, 2), (3, 1)]], "{got:?}");
        // The raw parameter, never interpolated nor substituted (`iTermRPCTrigger.m:62`).
        for param in ["f(x: \"\\(bogus)\")", "f(x: \"\\1\")"] {
            let mut s = Screen::new(40, 5);
            s.set_triggers(vec![trig("a(b)", "iTermRPCTrigger", param, false)], TriggerPrefs { interpolated: true, ..TriggerPrefs::default() });
            s.feed(b"xab\r\n");
            let got = trigger_requests(&mut s);
            assert!(matches!(got.as_slice(), [TriggerRequest::Invoke { invocation, .. }] if invocation == param), "{got:?}");
        }
        // A group that did not match is "" at NSNotFound.
        let mut s = one("a(b)?(c)", "iTermRPCTrigger", "f()", b"ac\r\n");
        let got = trigger_requests(&mut s);
        assert!(
            matches!(got.as_slice(), [TriggerRequest::Invoke { captures, ranges, .. }] if captures == &["ac", "", "c"] && ranges == &[(0, 2), (NOT_FOUND, 0), (1, 1)]),
            "{got:?}"
        );
        // An event trigger: its captured strings at (0, 0), the cursor's line.
        let mut s = Screen::new(40, 5);
        let mut t = trig("", "iTermRPCTrigger", "g()", false);
        t.match_type = crate::trigger_events::EventKind::VariableChanged.match_type();
        t.extra.insert("eventParams".into(), toml::Value::Table(toml::Table::from_iter([("variableName".to_string(), toml::Value::String("user.n".into()))])));
        s.set_triggers(vec![t], TriggerPrefs::default());
        s.feed(b"$ ");
        s.set_user_var("n", "1".into());
        assert_eq!(trigger_requests(&mut s), vec![TriggerRequest::Invoke { invocation: "g()".into(), captures: vec!["1".into(), "user.n".into()], ranges: vec![(0, 0), (0, 0)], input: "$ ".into(), line: 0 }]);
        // UTF-16 units: a character outside the Basic Multilingual Plane is two.
        let line = "\u{1F600}ab\u{e9}c";
        let b = line.find('b').unwrap();
        assert_eq!(utf16_ranges(line, &[Some((0, line.len())), Some((b, b + 1)), None]), vec![(0, 6), (3, 1), (NOT_FOUND, 0)]);
    }

    /// 13o Task 4 fix: an alternate session splices its history between the main history and
    /// the screen; a Captured Output entry for a history row still names the same text.
    #[test]
    fn captured_rows_survive_an_alternate_session() {
        use alacritty_terminal::index::{Column, Line};
        let text = |s: &Screen, abs: i64| -> String {
            let line = (abs - s.term().grid().scrolled_off() as i64) as i32;
            (0..40).map(|c| s.term().grid()[Line(line)][Column(c)].c).collect::<String>().trim_end().to_string()
        };
        let mut s = Screen::with_scrollback(40, 4, 100);
        s.set_triggers(vec![trig(r"error: (\w+)", "CaptureTrigger", "run \\1", false)], TriggerPrefs::default());
        s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07");
        s.feed(b"see error: x here\r\n");
        let abs = s.last_command_mark().unwrap().captured[0].abs_line;
        s.feed(b"l1\r\nl2\r\nl3\r\nl4\r\nl5\r\n");
        assert_eq!(text(&s, abs), "see error: x here", "in history before");
        s.feed(b"\x1b[?1049h\x1b[Ha\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng");
        s.feed(b"\x1b[?1049l");
        let abs = s.last_command_mark().unwrap().captured[0].abs_line;
        assert_eq!(text(&s, abs), "see error: x here", "and after the alternate session");
        // Triggers go on from where they were: a new match is numbered right.
        s.feed(b"error: y\r\n");
        let list = s.last_command_mark().unwrap().captured.clone();
        assert_eq!(text(&s, list[1].abs_line), "error: y");
    }

    /// A Capture Output trigger's parameter is the coprocess a double-click in Captured Output
    /// runs through cmd.exe: its captures and `\(...)` values pass the one refusal before it is
    /// stored, plain and interpolated.
    #[test]
    fn capture_output_commands_pass_the_cmd_refusal() {
        let _cmd = crate::semantic::cmd_shell_in_test();
        let stored = |param: &str, interpolated: bool, cwd: Option<&str>, out: &[u8]| {
            let mut s = Screen::new(40, 10);
            s.set_triggers(vec![trig(r"error: (.*)", "CaptureTrigger", param, false)], TriggerPrefs { interpolated, ..TriggerPrefs::default() });
            s.shell_mut().cwd = cwd.map(str::to_string);
            s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07");
            s.feed(out);
            let commands: Vec<Option<String>> = s.last_command_mark().map(|m| m.captured.iter().map(|c| c.command.clone()).collect()).unwrap_or_default();
            (commands, trigger_requests(&mut s))
        };
        let refused = |r: &[TriggerRequest]| matches!(r, [TriggerRequest::ParameterError { text, .. }] if text == crate::semantic::CMD_REFUSED);
        let (cmds, _) = stored("notepad \\1", false, None, b"error: x\r\n");
        assert_eq!(cmds, vec![Some("notepad \"x\"".to_string())], "a clean capture is quoted");
        let (cmds, r) = stored("notepad \\1", false, None, b"error: x&calc\r\n");
        assert!(cmds.iter().all(|c| c.as_deref().is_none_or(|c| !c.contains('&'))) && refused(&r), "{cmds:?} {r:?}");
        let (cmds, r) = stored("notepad \\(matches[1])", true, None, b"error: x&calc\r\n");
        assert!(cmds.iter().all(|c| c.as_deref().is_none_or(|c| !c.contains('&'))) && refused(&r), "{cmds:?} {r:?}");
        let (cmds, r) = stored("notepad \\(session.path)\\\\x", true, Some("C:\\a&calc"), b"error: y\r\n");
        assert!(cmds.iter().all(|c| c.as_deref().is_none_or(|c| !c.contains('&'))) && refused(&r), "{cmds:?} {r:?}");
    }

    #[test]
    fn capture_follows_iterm2() {
        let _cmd = crate::semantic::cmd_shell_in_test();
        let mut s = Screen::new(40, 10);
        s.set_triggers(vec![trig(r"error: (\w+)", "CaptureTrigger", "run \\1", false)], TriggerPrefs::default());
        // No command mark: nothing is stored, and the request says shell integration is needed.
        s.feed(b"error: x\r\n");
        assert_eq!(trigger_requests(&mut s), vec![TriggerRequest::Captured { needs_shell_integration: true }]);
        assert!(s.last_command_mark().is_none());

        // A prompt and a command: output starts, so there is a command mark to store on. The
        // match is only part of the line, so `values[0]` (the whole match) differs from `line`
        // (the whole line).
        s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07");
        s.feed(b"see error: x here\r\n");
        let mark_id = s.last_command_mark().unwrap().id;
        let captured = s.last_command_mark().unwrap().captured.clone();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].line, "see error: x here");
        assert_eq!(captured[0].values, vec!["error: x".to_string(), "x".to_string()], "group 0 (the match), then the numbered groups");
        assert_eq!(captured[0].command.as_deref(), Some("run \"x\""), "quoted by the one cmd builder");
        assert_eq!(captured[0].mark, mark_id);
        assert!(!captured[0].state);
        assert_eq!(trigger_requests(&mut s), vec![TriggerRequest::Captured { needs_shell_integration: false }]);

        // A different line appends (the merge rule itself is `captured::add`'s job, tested there).
        s.feed(b"error: q\r\n");
        let captured = s.last_command_mark().unwrap().captured.clone();
        assert_eq!(captured.len(), 2, "a different line appends");
        assert_eq!(captured[1].line, "error: q");
        assert_eq!(captured[1].values, vec!["error: q".to_string(), "q".to_string()]);

        // Two matches on one line: only one fire (CaptureTrigger.m:65 returns NO, stopping that
        // trigger's own match enumeration, not the trigger list).
        s.feed(b"error: a error: b\r\n");
        let captured = s.last_command_mark().unwrap().captured.clone();
        assert_eq!(captured.len(), 3, "one entry, not two, for the two matches on this line");
        assert_eq!(captured[2].line, "error: a error: b");
        assert_eq!(captured[2].values, vec!["error: a".to_string(), "a".to_string()], "the first match only");
    }
    #[test]
    fn end_message_is_drawn_as_iterm2() {
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
        let row = |s: &Screen, l: i32| -> String { (0..20).map(|c| s.term().grid()[Line(l)][Column(c)].c).collect::<String>().trim_end().to_string() };
        let cursor = |s: &Screen| (s.term().grid().cursor.point.line.0, s.term().grid().cursor.point.column.0);
        let mut s = Screen::new(20, 4);
        s.feed(b"ab");
        s.append_end_message("Session Ended", "=");
        assert_eq!((row(&s, 0), row(&s, 1)), ("ab".to_string(), "== Session Ended ===".to_string()));
        assert_eq!(cursor(&s), (2, 0));
        for c in 0..20 {
            let cell = &s.term().grid()[Line(1)][Column(c)];
            assert_eq!(cell.fg, Color::Spec(Rgb { r: 70, g: 83, b: 246 }), "column {c}");
            assert_eq!(cell.bg, Color::Named(NamedColor::Background), "column {c}");
        }
        // An empty session: one screen of line feeds first.
        let mut s = Screen::new(20, 4);
        s.append_end_message("Session Ended", "=");
        assert_eq!(s.term().grid().history_size(), 2);
        assert_eq!((row(&s, 2), cursor(&s)), ("== Session Ended ===".to_string(), (3, 0)));
        // Triggers never see the message line.
        let mut s = Screen::new(20, 4);
        s.set_triggers(vec![trig("Session", "AlertTrigger", "x", false)], TriggerPrefs::default());
        s.feed(b"ab\r\n");
        s.append_end_message("Session Ended", "=");
        s.feed(b"cd\r\n");
        assert_eq!(alerts(&mut s), 0);
        assert!(s.take_requests().is_empty());
    }

    #[test]
    fn end_message_after_dirty_state() {
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::term::cell::Flags;
        let mut s = Screen::new(20, 4);
        // Bold, reverse, strike, the drawing charset, an open hyperlink, the alternate screen,
        // and half an OSC string the scanner is still inside.
        s.feed(b"main\r\n\x1b[1;7;9m\x1b(0\x1b]8;;http://x\x1b\\\x1b[?1049h\x1b[2Jtui\x1b]0;half");
        s.append_end_message("Session Ended", "=");
        let g = s.term().grid();
        let mut found = None;
        for l in 0..4 {
            let t: String = (0..20).map(|c| g[Line(l)][Column(c)].c).collect();
            if t.contains("Session Ended") {
                found = Some(l);
            }
        }
        let l = found.expect("the message is in the main grid");
        let text: String = (0..20).map(|c| g[Line(l)][Column(c)].c).collect();
        assert_eq!(text.trim_end(), "== Session Ended ===");
        for c in 0..20 {
            let cell = &g[Line(l)][Column(c)];
            assert!(!cell.flags.intersects(Flags::BOLD | Flags::INVERSE | Flags::STRIKEOUT | Flags::UNDERLINE), "column {c}");
            assert!(cell.hyperlink().is_none(), "column {c}");
        }
        assert!(!s.term().mode().contains(alacritty_terminal::term::TermMode::ALT_SCREEN));
        assert!((0..4).any(|l| (0..20).map(|c| g[Line(l)][Column(c)].c).collect::<String>().starts_with("main")), "the main grid is kept");
    }

    #[test]
    fn program_ended_leaves_the_message_readable() {
        // Task 2 carry: an open print job (CSI 5 i) or a half-read string never swallows the
        // end message once the program is ended; the text of the screen stays.
        let mut s = Screen::new(20, 4);
        s.feed(b"keep\r\n\x1b[5iprinting\x1b]0;half");
        s.program_ended();
        s.append_end_message("Session Ended", "=");
        let all = s.all_text();
        assert!(all.contains("== Session Ended ==="), "{all:?}");
        assert!(all.contains("keep"), "{all:?}");
        assert!(!all.contains("printing"), "the print job is closed, not shown: {all:?}");
    }

    #[test]
    fn end_message_under_literal_controls() {
        // Review fix 1: Literal Controls prints the program's escapes as carets, never the end
        // message's own reset and colors.
        let mut s = Screen::new(20, 4);
        s.feed(b"ab");
        s.keys.literal = true;
        s.append_end_message("Session Ended", "=");
        let all = s.all_text();
        assert!(all.contains("== Session Ended ==="), "{all:?}");
        assert!(!all.contains('^') && !all.contains("[0m") && !all.contains("38;2"), "{all:?}");
    }

    #[test]
    fn end_message_fits_one_line_with_ambiguous_wide() {
        // Review fix 2: the default divider U+2500 is East Asian Ambiguous; the line is measured
        // with the grid's own rule, so it is one line with the setting on or off.
        for adw in [false, true] {
            let look = crate::screen::Look { ambiguous_wide: adw, ..Default::default() };
            let mut s = Screen::with_look(20, 4, crate::palette::Palette::default(), look);
            s.append_end_message("Session Ended", "");
            let lines: Vec<String> = s.all_text().lines().map(str::to_string).collect();
            let with: Vec<&String> = lines.iter().filter(|l| l.contains('\u{2500}')).collect();
            assert_eq!(with.len(), 1, "adw={adw}: {lines:?}");
            assert!(with[0].contains(" Session Ended "), "adw={adw}: {lines:?}");
        }
    }

    fn hand_written(text: &str) -> Trigger {
        Trigger::from_table(&toml::from_str(text).unwrap())
    }

    /// iTerm2 bf8b833e5: a trigger written by hand leaves out keys that a saved one carries.
    /// Both sides are read the same way, so a reload finds it unchanged and keeps its state.
    #[test]
    fn hand_written_triggers_keep_state_across_reload() {
        let text = "action = \"AlertTrigger\"\nregex = \"go\"\nparameter = \"x\"\npartial = true";
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![hand_written(text)], TriggerPrefs::default());
        s.disable_trigger_here(0);
        s.triggers.list[0].last_line = Some(3);
        s.set_triggers(vec![hand_written(text)], TriggerPrefs::default());
        assert!(s.triggers.list[0].off_here, "the reload kept Disable This Alert");
        assert_eq!(s.triggers.list[0].last_line, Some(3), "and the line it fired on");
        // The same trigger as the editor saves it.
        let saved = Trigger::from_table(&hand_written(text).to_table());
        s.set_triggers(vec![saved], TriggerPrefs::default());
        assert!(s.triggers.list[0].off_here);
        s.set_triggers(vec![hand_written("action = \"AlertTrigger\"\nregex = \"go\"\nparameter = \"y\"\npartial = true")], TriggerPrefs::default());
        assert!(!s.triggers.list[0].off_here, "a changed trigger starts over");
    }

    /// iTerm2 3a97d1ca0: a parameter that reads only its own match is parsed when the trigger
    /// loads and filled in with no lookup, so output never waits on the session. Anything else
    /// is evaluated as before, and both give the same text.
    #[test]
    fn a_match_interpolation_does_not_stall_output() {
        let local = |p: &str| crate::interp::local_parts(p).is_some();
        assert!(local("https://\\(matches[1])") && local("\\(line) \\( matches [ 0 ] )") && local("a\\(matches[2])b\\(matches[0])"));
        assert!(!local("plain") && !local("\\(session.path)") && !local("\\(matches[1] + 1)") && !local("\\(matches[-1])") && !local("\\(matches[1]") && !local("\\(user.x ?? matches[1])"));
        let mut s = Screen::with_scrollback(60, 5, 2000);
        let prefs = TriggerPrefs { interpolated: true, ..Default::default() };
        s.set_triggers(vec![trig(r"id=(\w+)", "AlertTrigger", "open \\(matches[1]) at \\(line) from \\(matches[0])", false), trig(r"id=(\w+)", "AlertTrigger", "path \\(session.path) \\(matches[1])", false)], prefs);
        assert!(s.triggers.list[0].local.is_some() && s.triggers.list[1].local.is_none());
        s.shell_mut().cwd = Some("/w".into());
        s.triggers.budget = Some(Duration::from_secs(60));
        let mut want = Vec::new();
        for n in 0..60 {
            s.feed(format!("id=n{n}\r\n").as_bytes());
            want.push((format!("open n{n} at {n} from id=n{n}"), format!("path /w n{n}")));
        }
        let texts: Vec<String> = s.take_requests().into_iter().filter_map(|r| match r {
            Request::Trigger(TriggerRequest::Alert { text, .. }) => Some(text),
            _ => None,
        }).collect();
        let got: Vec<(String, String)> = texts.chunks(2).map(|c| (c[0].clone(), c[1].clone())).collect();
        assert_eq!(got, want, "the template and the general path agree");
        // The first trigger filled its parameter from the pre-parsed template every time; the
        // second reads the session and never does.
        assert_eq!(s.triggers.local_fills, 60, "the template path was taken");
        // A match number past the groups goes the general way, which says what it always said.
        s.set_triggers(vec![trig("go", "AlertTrigger", "\\(matches[4])", false)], prefs);
        s.feed(b"go\r\n");
        assert_eq!(alerts(&mut s), 1);
        assert_eq!(s.triggers.local_fills, 60, "and the general path answered this one");
    }

    /// iTerm2 c788da7f3: Invoke Script Function runs only a parameter that is text. A stored
    /// number loads, marked at load, and never invokes; an empty text still goes to the script
    /// runner, which reports the parse error.
    #[test]
    fn invoke_script_function_trigger_needs_a_text_parameter() {
        let load = |param: &str| hand_written(&format!("action = \"iTermRPCTrigger\"\nregex = \"go\"\nparameter = {param}"));
        let number = load("7");
        assert!(number.extra.contains_key(triggers::NOT_TEXT_KEY) && !number.to_table().contains_key(triggers::NOT_TEXT_KEY), "marked on load, never written back");
        assert!(!load("\"\"").extra.contains_key(triggers::NOT_TEXT_KEY));
        let run = |t: Trigger| {
            let mut s = Screen::new(40, 4);
            s.set_triggers(vec![t], TriggerPrefs::default());
            s.feed(b"go\r\n");
            requests(&mut s)
        };
        assert!(run(number.clone()).is_empty(), "a number is not a function call");
        assert!(run(load("[1]")).is_empty());
        assert!(matches!(run(load("\"\"")).as_slice(), [TriggerRequest::Invoke { invocation, .. }] if invocation.is_empty()), "empty text goes on to be reported");
        assert!(matches!(run(load("\"f()\"")).as_slice(), [TriggerRequest::Invoke { .. }]));
        // As an event trigger too.
        let mut ev = number;
        ev.regex.clear();
        ev.match_type = crate::trigger_events::EventKind::BellReceived.match_type();
        let mut s = Screen::new(40, 4);
        s.set_triggers(vec![ev], TriggerPrefs::default());
        s.feed(b"\x07");
        assert!(requests(&mut s).is_empty());
    }

    /// iTerm2 e5b20cc63: event triggers are not part of the line scan, so output with only
    /// those builds no line text, times nothing and counts no line.
    #[test]
    fn event_triggers_stay_out_of_the_line_scan() {
        let mut ev = trig("", "AlertTrigger", "e", false);
        ev.match_type = crate::trigger_events::EventKind::JobStarted.match_type();
        let mut s = Screen::with_scrollback(40, 5, 100);
        s.set_triggers(vec![ev.clone(), ev.clone()], TriggerPrefs::default());
        assert!(!s.scans_lines());
        s.feed("a line\r\n".repeat(50).as_bytes());
        assert_eq!(s.triggers.lines_checked, 0);
        assert_eq!(s.triggers.slow.trig_total, Duration::ZERO);
        assert!(s.trigger_cpu().is_empty() && s.trigger_stats().lines().count() <= 2, "events have no stats");
        // With a text trigger among them only that one is visited and timed.
        s.set_triggers(vec![ev.clone(), trig("line", "AlertTrigger", "t", false), ev], TriggerPrefs::default());
        assert!(s.scans_lines());
        s.feed(b"a line\r\n");
        assert_eq!(s.triggers.lines_checked, 1);
        assert_eq!(alerts(&mut s), 1);
        assert_eq!(s.trigger_cpu().len(), 1);
        assert_eq!(s.triggers.list[0].cpu.samples().len() + s.triggers.list[2].cpu.samples().len(), 0, "event triggers are never timed");
        assert_eq!(s.triggers.list[1].cpu.samples().len(), 1);
        // A disabled trigger and one with no pattern never fire, so the scan leaves them out.
        let mut off = trig("x", "AlertTrigger", "d", false);
        off.enabled = false;
        s.set_triggers(vec![off, trig("", "AlertTrigger", "e", false), trig("x", "AlertTrigger", "ok", false)], TriggerPrefs::default());
        assert_eq!(s.triggers.scan, vec![2]);
        // A burst of lines with only event triggers is not offered a slow-triggers turn-off.
        let mut s = Screen::with_scrollback(40, 5, 100);
        let mut ev = trig("", "AlertTrigger", "e", false);
        ev.match_type = crate::trigger_events::EventKind::JobEnded.match_type();
        s.set_triggers(vec![ev], TriggerPrefs { interactive: true, ..Default::default() });
        s.feed(b"\x1b[?1049h");
        for _ in 0..200 {
            s.feed(b"\x1b[H\x1b[2Jfull screen redraw\r\n");
        }
        assert!(!s.take_requests().iter().any(|r| matches!(r, Request::Trigger(TriggerRequest::SlowOffer { .. }))));
    }

    /// iTerm2 d6e2da153: Set Profile Setting asks the window for the change, from a line and from
    /// an event alike, and never changes anything itself.
    #[test]
    fn set_profile_setting_trigger_fires() {
        let mut s = one("go", "iTermSetProfileBooleanTrigger", "Silence Bell\u{1}1", b"go\r\n");
        assert_eq!(requests(&mut s), vec![TriggerRequest::ProfileSetting { key: "Silence Bell".into(), on: true }]);
        let mut t = trig("", "iTermSetProfileBooleanTrigger", "Silence Bell\u{1}0", false);
        t.match_type = crate::trigger_events::EventKind::BellReceived.match_type();
        let mut s = Screen::new(40, 5);
        s.set_triggers(vec![t], TriggerPrefs::default());
        s.feed(b"\x07");
        assert_eq!(requests(&mut s), vec![TriggerRequest::ProfileSetting { key: "Silence Bell".into(), on: false }]);
    }
}

/// Session restoration and the end of a session (iTerm2 9db0ed4b7, e33fa985a, 2e23316c3, 289681483,
/// d6b55e7a6).
#[cfg(test)]
mod lifecycle_tests {
    use crate::screen::Screen;
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line};

    /// The screen's rows (not the history), trailing blanks cut.
    fn screen_rows(s: &Screen) -> Vec<String> {
        let g = s.term().grid();
        (0..g.screen_lines() as i32).map(|l| (0..g.columns()).map(|c| g[Line(l)][Column(c)].c).collect::<String>().trim_end().to_string()).collect()
    }

    /// A screen cleared with ED 2 and written on lower down, saved with its history.
    fn cleared_and_saved() -> (String, (usize, usize)) {
        let mut s = Screen::with_scrollback(30, 10, 1000);
        for i in 1..=30 {
            s.feed(format!("old {i}\r\n").as_bytes());
        }
        s.feed(b"\x1b[2J\x1b[4;1Hnew one\r\nnew two\r\n$ ");
        crate::styled_copy::sgr_restorable(&s)
    }

    /// A restored session is made at the wrong size and fit to its window. The trip must not trim
    /// the blank rows under a cleared screen and pull the old lines from the history onto it.
    #[test]
    fn a_cleared_screen_is_not_brought_back_on_restore() {
        let (text, at) = cleared_and_saved();
        for made in [5usize, 10, 25] {
            for fit in [10usize, 8] {
                let mut r = Screen::with_scrollback(30, made, 1000);
                r.feed_restored_sized(&text, Some(at), Some(("Session Contents Restored", (38, 102))), Some((30, 10)));
                r.resize(30, fit);
                let rows = screen_rows(&r);
                assert!(!rows.iter().any(|l| l.starts_with("old")), "made at {made}, fit to {fit}: the old lines came back: {rows:?}");
                let (one, two) = (rows.iter().position(|l| l == "new one"), rows.iter().position(|l| l == "new two"));
                assert!(one.is_some() && two == one.map(|n| n + 1), "made at {made}, fit to {fit}: {rows:?}");
            }
        }
        // A window taller than the saved grid fills its extra rows from the history like any grow.
        let mut taller = Screen::with_scrollback(30, 5, 1000);
        taller.feed_restored_sized(&text, Some(at), None, Some((30, 10)));
        taller.resize(30, 14);
        assert!(screen_rows(&taller).iter().any(|l| l.starts_with("old")), "a taller window shows history");
        // Output after the restore moves the cursor's line: a later resize is the person's own.
        let mut r = Screen::with_scrollback(30, 5, 1000);
        r.feed_restored_sized(&text, Some(at), None, Some((30, 10)));
        r.feed(b"\r\nmore output\r\n");
        r.resize(30, 10);
        assert!(r.restore_fit.as_ref().is_none_or(|f| !f.slide), "output ends the slide");
    }

    /// A program that set a scroll region keeps it through the restore's resizes, back at the saved
    /// size; a region set since, or none saved, stays as it is.
    #[test]
    fn a_running_programs_scroll_region_is_restored() {
        let mut s = Screen::with_scrollback(30, 10, 100);
        s.feed(b"\x1b[3;8r");
        let region = (s.term().scroll_region().start.0 as usize, s.term().scroll_region().end.0 as usize);
        assert_eq!(region, (2, 8));
        // Saved with the session, and read back held to a sane shape.
        let value = crate::arrangement::scroll_region_value(region, 10).expect("a partial region is saved");
        let mut table = toml::Table::new();
        table.insert(crate::arrangement::SCROLL_REGION_KEY.into(), value);
        let session = toml::Value::Table(table);
        assert_eq!(crate::arrangement::saved_scroll_region(&session), Some((2, 8)));
        assert_eq!(crate::arrangement::scroll_region_value((0, 10), 10), None, "the whole screen is no region");
        let bad = |top: i64, bottom: i64| {
            let mut r = toml::Table::new();
            r.insert("Top".into(), toml::Value::Integer(top));
            r.insert("Bottom".into(), toml::Value::Integer(bottom));
            let mut t = toml::Table::new();
            t.insert(crate::arrangement::SCROLL_REGION_KEY.into(), toml::Value::Table(r));
            crate::arrangement::saved_scroll_region(&toml::Value::Table(t))
        };
        assert_eq!((bad(5, 5), bad(7, 3), bad(-1, 4), bad(0, 99_999)), (None, None, None, None));
        let (text, at) = crate::styled_copy::sgr_restorable(&s);
        let full = |r: &Screen| (r.term().scroll_region().start.0, r.term().scroll_region().end.0);
        // Made at another size, fed, the region asked for, fit back to the saved size.
        let mut r = Screen::with_scrollback(30, 6, 100);
        r.feed_restored_sized(&text, Some(at), None, Some((30, 10)));
        r.restore_scroll_region((2, 8), (30, 10));
        assert_eq!(full(&r), (0, 6), "not at the saved size yet");
        r.resize(30, 10);
        assert_eq!(full(&r), (2, 8), "back at the saved size");
        // A different size on the way keeps waiting; a program's own region wins.
        let mut r = Screen::with_scrollback(30, 6, 100);
        r.feed_restored_sized(&text, Some(at), None, Some((30, 10)));
        r.restore_scroll_region((2, 8), (30, 10));
        r.resize(30, 12);
        assert_eq!(full(&r), (0, 12));
        r.feed(b"\x1b[2;4r");
        r.resize(30, 10);
        assert_eq!(full(&r), (0, 10), "a region set since is the program's: the resize reset it, the saved one is not forced");
        // A session that is not reattached never asks: nothing comes back.
        let mut fresh = Screen::with_scrollback(30, 6, 100);
        fresh.feed_restored_sized(&text, Some(at), None, Some((30, 10)));
        fresh.resize(30, 10);
        assert_eq!(full(&fresh), (0, 10));
    }

    /// The restored banner leaves the cursor at the start of the row under it: the shell's first
    /// output follows the banner at once, with no blank row, whatever the cursor did before.
    #[test]
    fn output_starts_right_after_the_restored_banner() {
        let banner = "Session Contents Restored on Mon";
        let rows_after = |text: &str, at: Option<(usize, usize)>, cols: usize| {
            let mut r = Screen::with_scrollback(cols, 12, 100);
            r.feed_restored_sized(text, at, Some((banner, (38, 102))), Some((cols, 12)));
            r.feed(b"shell output");
            screen_rows(&r)
        };
        let found = |rows: &[String], what: &str| rows.iter().position(|l| l.starts_with(what)).unwrap_or_else(|| panic!("{what:?} missing: {rows:?}"));
        // The cursor was mid-line (a prompt): the banner goes under it.
        let rows = rows_after("one\ntwo\n$ ", Some((2, 2)), 60);
        assert_eq!(found(&rows, "Session Contents") , found(&rows, "$") + 1, "{rows:?}");
        assert_eq!(found(&rows, "shell output"), found(&rows, "Session Contents") + 1, "no blank row: {rows:?}");
        // The cursor was at the start of a row: the banner sits on that row.
        let rows = rows_after("one\ntwo\n", Some((2, 0)), 60);
        assert_eq!(found(&rows, "shell output"), found(&rows, "Session Contents") + 1, "{rows:?}");
        // A banner wider than the pane wraps: the output still follows its last row.
        let rows = rows_after("one\n$ ", Some((1, 2)), 20);
        let first = found(&rows, "Session Contents");
        let last = rows.iter().rposition(|l| !l.is_empty() && !l.starts_with("shell output") && l != "$").unwrap();
        assert!(last > first, "the banner wrapped onto a second row: {rows:?}");
        assert_eq!(found(&rows, "shell output"), last + 1, "{rows:?}");
    }

    /// The restart offer covers the top rows of the pane, so a short program's output and the end
    /// message go down below it. Only empty rows below the content are given up, the history stays
    /// as it was and a mark moves with its row; a full screen and the alternate screen do nothing.
    #[test]
    fn short_output_is_not_hidden_by_the_restart_offer() {
        let mut s = Screen::with_scrollback(30, 10, 100);
        s.feed(b"\x1b]1337;SetMark\x07first\r\nsecond\r\n");
        let before_history = s.term().grid().history_size();
        let moved = s.move_content_to_bottom();
        assert_eq!(moved, 7, "ten rows, three used (two lines and the cursor's row)");
        let rows = screen_rows(&s);
        assert_eq!(rows[7], "first");
        assert_eq!(rows[8], "second");
        assert!(rows[..7].iter().all(String::is_empty), "{rows:?}");
        assert_eq!(s.term().grid().cursor.point.line.0, 9, "the cursor went down with its text");
        assert_eq!(s.term().grid().history_size(), before_history, "no history was touched");
        assert!(s.term().grid()[Line(7)].manual() != 0, "the mark stayed on its line");
        assert_eq!(s.move_content_to_bottom(), 0, "already at the bottom");
        // Text that fills the screen has nothing to give up.
        let mut full = Screen::with_scrollback(30, 4, 100);
        full.feed(b"a\r\nb\r\nc\r\nd");
        assert_eq!(full.move_content_to_bottom(), 0);
        assert_eq!(screen_rows(&full), ["a", "b", "c", "d"]);
        // The alternate screen is left alone.
        let mut alt = Screen::with_scrollback(30, 6, 100);
        alt.feed(b"\x1b[?1049hhi");
        assert_eq!(alt.move_content_to_bottom(), 0);
        // Where it is called: only when the offer is shown, never for a suppressed one.
        let ui = include_str!("app/session_end_ui.rs");
        let offer = &ui[ui.find("fn offer_restart_at_end(").unwrap()..];
        let offer = &offer[..offer.find("\n    }\n").unwrap()];
        assert!(offer.contains("move_content_to_bottom()") && offer.contains("self.offer_restart(id)"), "{offer}");
        assert_eq!(ui.matches("self.offer_restart_at_end(id)").count(), 2, "the Keep and the running-programs arms");
        assert!(crate::session_end::after_exit(crate::session_end::Exit { action: crate::session_end::EndAction::NoAction, restartable: true, short_lived_single_use: false }, true).1 == crate::session_end::Outcome::Keep { offer_restart: false }, "a suppressed offer is never shown");
    }
}
