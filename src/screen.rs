//! Runs app output through the terminal core and collects the replies the app expects.

use std::sync::mpsc::{self, Receiver, Sender};

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Row};
use alacritty_terminal::term::cell::Cell;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::{Config, TermDamage, TermMode, TmuxClear};
use alacritty_terminal::vte::ansi::{ClearMode, CursorShape, CursorStyle, Handler, Processor};

use crate::mouse::{Modes, Tracking};
use crate::palette::{Palette, Rgb};

#[derive(Clone)]
pub struct Listener(Sender<Event>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let _ = self.0.send(event);
    }
}

struct GridSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// The profile settings the terminal core needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub cursor_shape: CursorShape,
    pub cursor_blink: bool,
    /// The profile's Allow Change Cursor Blink: programs may change the blink.
    pub blink_change: bool,
    pub scrollback: usize,
    /// The profile's Allow modifyOtherKeys: programs may change how keys are reported.
    pub app_key_modes: bool,
    /// The profile's Use libtickit protocol: keys start in CSI u mode.
    pub csi_u: bool,
    /// The profile's Blink Allowed: text with the blink attribute hides in the off phase.
    pub blink_allowed: bool,
    /// The profile's Scrollback in Alternate Screen: lines that scroll off the alternate
    /// screen are kept as history.
    pub alt_scrollback: bool,
    /// The profile's Ambiguous Double Width: East Asian ambiguous characters take two cells.
    pub ambiguous_wide: bool,
    /// The profile's "Unicode Version" (8 or 9, `osc1337::profile_unicode`): which width table
    /// applies until an OSC 1337 UnicodeVersion sets one.
    pub unicode_version: u8,
    /// The profile's Allow Title Reporting: CSI 20 t and CSI 21 t answer with the title.
    pub allow_title_reporting: bool,
    /// The profile's Disable Smcup Rmcup: DECSET 47, 1047, 1048 and 1049 do nothing.
    pub disable_smcup: bool,
    /// The profile's Disable Printing: no escape-sequence print starts or is requested.
    pub disable_printing: bool,
    /// The profile's Unicode Normalization (`encoding::Form`).
    pub normalization: crate::encoding::Form,
}

/// How `Term::input` measures characters (milestone 13o): iTerm2's width tables for the
/// session's Unicode version (`version_override` is the one an OSC 1337 UnicodeVersion set,
/// 0 for the profile's), ambiguous width from the profile, and the Advanced switches in `rules`.
pub fn width_rule(look: &Look, rules: &crate::emu::Rules, version_override: u8) -> alacritty_terminal::term::WidthRule {
    alacritty_terminal::term::WidthRule {
        width: rule_width,
        ambiguous_wide: look.ambiguous_wide,
        unicode_version: if version_override == 0 { look.unicode_version } else { version_override },
        full_width_flags: rules.full_width_flags,
        zwsp_advances: rules.zwsp_advances,
        vs16: rules.vs16_all,
        vs16_primary: rules.vs16_primary,
        accepts_vs16: |c| crate::widths::accepts_vs16(c as u32),
        is_modifier: |c| crate::widths::is_skin_tone(c as u32),
        is_modifier_base: |c| crate::widths::is_emoji_modifier_base(c as u32),
        is_pictograph: |c| crate::widths::is_extended_pictographic(c as u32),
    }
}

/// iTerm2's default-ignorable set (`iTermIsIgnorableCharacter`, `CS:792-806`), U+200B aside.
fn is_ignorable(c: char) -> bool {
    matches!(c as u32,
        0xAD | 0x34F | 0x61C | 0x115F..=0x1160 | 0x17B4..=0x17B5 | 0x180B..=0x180F | 0x200C..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0x3164 | 0xFE00..=0xFE0F | 0xFEFF | 0xFFA0 | 0xFFF0..=0xFFF8 | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0000..=0xE0FFF)
}

/// iTerm2's `StringToScreenChars` width of one character: U+200B by its switch, no cell for an
/// ignorable base, zero for a mark or a selector (it rides on its base: iTerm2 measures only the
/// base of a cluster, `enumerateComposedCharacters`), two cells by the tables, else one.
fn rule_width(c: char, rule: &alacritty_terminal::term::WidthRule) -> Option<usize> {
    use unicode_width::UnicodeWidthChar;
    // Printable ASCII is one cell under every rule (no table is wide or zero below U+00A1).
    if (' '..='~').contains(&c) {
        return Some(1);
    }
    if c == '\u{200B}' {
        return Some(usize::from(rule.zwsp_advances));
    }
    // Marks and selectors are asked before the tables: the ambiguous and full-width tables hold
    // U+0300-036F, U+FE00-FE0F and U+3099-309A, which would otherwise take two cells of their own.
    if c.width() == Some(0) {
        return Some(0);
    }
    // An ignorable character that is not a zero-width mark (the Hangul fillers, the soft hyphen)
    // has no cell at all. (Ignorables of width 0 ride on the previous cell, as before.)
    if is_ignorable(c) {
        return None;
    }
    if crate::widths::is_double_width(c as u32, rule.ambiguous_wide, rule.unicode_version, rule.full_width_flags) {
        return Some(2);
    }
    c.width().map(|w| w.min(1))
}

impl Look {
    pub fn from_profile(p: &crate::profile::Profile) -> Look {
        let cursor_shape = match p.int("Cursor Type") {
            0 => CursorShape::Underline,
            1 => CursorShape::Beam,
            _ => CursorShape::Block,
        };
        // alacritty_terminal keeps at most 100,000 lines; that is Termurion's "unlimited".
        let scrollback = if p.bool("Unlimited Scrollback") { 100_000 } else { p.int("Scrollback Lines").clamp(0, 100_000) as usize };
        Look {
            cursor_shape,
            cursor_blink: p.bool("Blinking Cursor"),
            blink_change: p.bool("Allow Change Cursor Blink"),
            scrollback,
            app_key_modes: p.bool("Allow modifyOtherKeys"),
            csi_u: p.bool("Use libtickit protocol"),
            blink_allowed: p.bool("Blink Allowed"),
            alt_scrollback: p.bool("Scrollback in Alternate Screen"),
            ambiguous_wide: p.bool("Ambiguous Double Width"),
            unicode_version: crate::osc1337::profile_unicode(p.values.get("Unicode Version").and_then(|v| v.as_integer())),
            allow_title_reporting: p.bool("Allow Title Reporting"),
            disable_smcup: p.bool("Disable Smcup Rmcup"),
            disable_printing: p.bool("Disable Printing"),
            normalization: crate::encoding::Form::from_profile(p.int("Unicode Normalization")),
        }
    }
}

impl Default for Look {
    fn default() -> Self {
        Look::from_profile(&crate::profile::Profile::stock())
    }
}

/// Literal Controls: each C0 control byte and DEL as a caret glyph in reverse video. A
/// line feed also starts a new line, so the output stays readable.
fn literal(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        if b < 0x20 || b == 0x7f {
            out.extend_from_slice(b"\x1b[7m^");
            out.push(b ^ 0x40);
            out.extend_from_slice(b"\x1b[27m");
            if b == b'\n' {
                out.extend_from_slice(b"\r\n");
            }
        } else {
            out.push(b);
        }
    }
    out
}

fn config(look: Look) -> Config {
    Config {
        scrolling_history: look.scrollback,
        kitty_keyboard: look.app_key_modes,
        // Termurion applies iTerm2's clipboard policy to OSC 52 itself.
        osc52: alacritty_terminal::term::Osc52::Disabled,
        default_cursor_style: CursorStyle { shape: look.cursor_shape, blinking: look.cursor_blink },
        ..Config::default()
    }
}

/// Caps on what terminal output may make a screen keep.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Bytes of pixels all inline images together may hold.
    pub images: usize,
    /// Bytes a kitty chunked transfer or a MultipartFile may reach.
    pub transfer: usize,
    /// Bytes `CopyToClipboard` captures before it stops.
    pub copy: usize,
    /// Bytes of output held unread behind an inline file that waits for the person (a tmux
    /// pane cannot pause); past it the file is dropped, as a No.
    pub held: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { images: 768 << 20, transfer: 512 << 20, copy: 100 << 20, held: 16 << 20 }
    }
}

/// A cached row order with the row it was made for, compared on every hit.
struct BidiEntry {
    sig: (usize, bool, bool, crate::bidi::LineDir),
    texts: Vec<crate::bidi::CellText>,
    order: Option<std::sync::Arc<crate::bidi::Order>>,
}

/// The most bytes ENQ answers (a profile's Answerback String is cut to this).
pub const ANSWERBACK_MAX: usize = 256;

/// How long after a restore the screen still slides back when the window is fit to it. The fit
/// comes within a moment of the restore; a resize minutes later is the person's own.
pub(crate) const RESTORE_FIT_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// A restored session's screen as it was right after it was fed (iTerm2 9db0ed4b7, e33fa985a): a
/// restored session is made at the wrong size and fit to its window later, and every resize can
/// slide the content over the history or drop the program's scroll region.
#[derive(Clone, Debug)]
pub(crate) struct RestoreFit {
    /// The cursor's line counted from the oldest history row: a resize slide keeps it.
    pub abs_line: i64,
    /// The cursor's row on the screen, and the screen's height, as restored.
    pub line: i32,
    pub rows: usize,
    pub cols: usize,
    /// Whether the screen still slides back (until output moves the cursor's line).
    pub slide: bool,
    /// The running program's scroll region as saved (top, bottom), put back when the screen is the
    /// saved size again and nothing has set one since.
    pub region: Option<(usize, usize)>,
    /// `Term::scroll_region_sets` when the restore was fed: another count means a program set one.
    pub region_sets: u64,
    pub until: std::time::Instant,
}

pub struct Screen {
    pub(crate) term: Term<Listener>,
    /// What the live selection is beyond alacritty's own: its mode, column window and anchor.
    /// It travels with the screen (a Zoom or Filter view swaps both), so a view never reads
    /// another screen's window.
    pub sel: crate::seltext::State,
    parser: Processor,
    events: Receiver<Event>,
    pub palette: Palette,
    /// The profile's Blink Allowed (`Look.blink_allowed`).
    pub blink_allowed: bool,
    /// Right-to-left display rules (the globals `Bidi` and its Advanced siblings); the app sets them.
    pub bidi_rules: crate::bidi::Rules,
    /// BDSM explicit mode (`CSI 8 l` sets true, `CSI 8 h` sets false).
    pub bidi_explicit: bool,
    /// What a copy does with whitespace (the globals `TrimWhitespaceOnCopy`, `CopyLastNewline`); the app sets it.
    pub copy_options: crate::seltext::Options,
    /// Display orders by row content (`row_order`); `pane_with` holds `&Screen` and fills it.
    bidi_cache: std::cell::RefCell<std::collections::HashMap<u64, BidiEntry>>,
    /// When the program hid the cursor (DECTCEM), until it shows it again (Reduce Flicker).
    pub cursor_hidden_at: Option<std::time::Instant>,
    /// When DECRST 25 arrived during `EnteringCommand` on the main screen (`HoldScreenDuringPromptRepaint`).
    pub repaint_hold_at: Option<std::time::Instant>,
    /// Where a hidden cursor landed after the last keystroke, in grid lines and columns: with
    /// two tmux panes of Claude Code, the pane being typed in (`scene::painted_cursor`).
    pub echo_at: Option<(i32, usize)>,
    title: Option<String>,
    /// The profile's Allow Title Setting: whether programs may set the title (OSC 0, 1, 2).
    pub allow_title: bool,
    cell_px: (u16, u16),
    osc: crate::osc::Scanner,
    pub marks: crate::marks::Marks,
    /// Ignored folders and mapped drives for the prompt path sniff (Task 9); a plain value, no I/O.
    pub(crate) path_probe: crate::netpath::Probe,
    /// New prompt marks are line-style (Auto Composer on, or `AlwaysUseLineStyleMarks`); the
    /// app sets it (`S:18934`).
    pub line_style_marks: bool,
    /// What the shell reports about itself. Private: a write goes through `shell_mut`, which
    /// sets the vars-changed flag, so no writer can skip it.
    shell: crate::marks::Shell,
    /// The profile's Place Prompt at First Column.
    pub place_prompt_first_column: bool,
    /// Output comes through ConPTY, whose own screen must match this one, so the terminal
    /// never moves the cursor on its own (no fresh line for a prompt).
    pub pty_backed: bool,
    /// The row number (`row_number`) of the restored-session banner bar and its text, filled to
    /// the width the pane had when it was fed. A narrowing cuts that row's fill (`cut_bar_tail`)
    /// while the row still shows that text; once written over it is forgotten.
    pub(crate) restored_bar: Option<(i64, String)>,
    /// Where a restored session's screen stood right after it was fed, until the window has been
    /// fit (`RestoreFit`); None once it has, or when nothing was restored.
    pub(crate) restore_fit: Option<RestoreFit>,
    /// A fixed clock for row stamps (tests); None uses the time.
    clock: Option<u32>,
    /// Inline images, by id.
    pub images: crate::images::Store,
    /// Files the terminal was sent to save; the app asks before writing them.
    pub downloads: Vec<crate::inline_file::Download>,
    /// A download was dropped for exceeding its declared size; the app tells the person once
    /// (`PTYSession.m:17006`, `take_file_aborted`).
    pub file_aborted: bool,
    /// A MultipartFile in progress.
    pub multipart: Option<crate::inline_file::Multipart>,
    /// An inline file waiting for the person to allow its display; while it waits, the output
    /// after it is held unread in `held_output` (iTerm2 pauses its parser for the question).
    pub(crate) inline_hold: Option<crate::inline_file::InlineHold>,
    pub(crate) held_output: Vec<u8>,
    pub(crate) anim_meter: crate::anim_refresh::WorkMeter,
    /// Output read but not yet run, after animation commands used up a hold's work.
    pub(crate) anim_backlog: Vec<u8>,
    /// A deletion to go on with, before `anim_backlog`.
    pub(crate) anim_again: Option<crate::kitty::Command>,
    /// How many inline files have waited: each one's number, so a late answer to a dropped
    /// one never answers the next.
    pub(crate) inline_holds: u64,
    /// Kitty graphics images and transfers (primary screen).
    pub kitty: crate::kitty::Kitty,
    /// Kitty graphics images and placements for the alternate screen and alternate history.
    pub alt_kitty: crate::kitty::Kitty,
    /// The pane's program runs on another computer by how it is run (`Pane::runs_remotely`).
    pub(crate) runs_remotely: bool,
    /// A tmux pane's count of the lines tmux scrolled into history (`tmux_scrolled`).
    tmux_scrolled: Option<crate::tmux_scrolled::Tracker>,
    /// A tmux pane whose gateway's session was remote when the pane was made.
    pub(crate) remote_gateway: bool,
    /// Tokens for kitty placements held inside folded blocks, by fold id.
    pub(crate) fold_kitty: std::collections::HashMap<u32, (Option<u64>, Option<u64>)>,
    /// Tokens for kitty placements held inside collapsed portholes, by porthole id.
    pub(crate) porthole_kitty: std::collections::HashMap<u32, (Option<u64>, Option<u64>)>,
    /// Kitty state staged during session restore, applied after `feed_restored`.
    pub(crate) staged_kitty: Option<crate::kitty::SavedGraphics>,
    /// Held kitty tokens from the most recent `splice_rows_inner`.
    pub(crate) last_splice_kitty: Option<(Option<u64>, Option<u64>)>,
    /// Answers the terminal owes the program (kitty graphics), sent with `feed`'s reply.
    pub replies: Vec<u8>,
    /// Caps on what output may make Termurion keep.
    pub limits: Limits,
    /// Annotations, by id.
    pub notes: crate::annotations::Notes,
    /// Folded lines, by fold id.
    pub(crate) folds: std::collections::HashMap<u32, Vec<Row<Cell>>>,
    next_fold: u32,
    feeds: u32,
    /// Raised by `feed` when output moved something a menu shows (`menu_facts`).
    menu_epoch: u64,
    /// Whether any byte has been fed: iTerm2's tab width applies to a new session only.
    fed: bool,
    /// The Advanced emulation rules this screen follows (`set_rules`).
    pub(crate) rules: crate::emu::Rules,
    /// The profile's Terminal Type (`set_term_name`).
    term_name: String,
    /// Whether OSC 1337 CurrentDir or RemoteHost arrived: iTerm2's per-session
    /// `_sawProprietaryLocationCode`, which keeps the OSC 7 conflict warning quiet.
    pub(crate) saw_location_code: bool,
    /// Moves with every change to the main grid's rows, marks or notes; the scrollbar's tick cache keys on it.
    tick_gen: u64,
    /// The selected command's region by (tick digest, mark): one scan per grid change (13s P15).
    pub(crate) region_cache: Option<(u64, u32, Option<(usize, usize)>)>,
    /// `offscreen_facts`' answer for the tick digest it was made at.
    pub(crate) offscreen_cache: Option<(u64, Vec<crate::offscreen::PromptFacts>)>,
    /// Key reporting chosen in the menu (on top of the program's requests).
    pub keys: KeyState,
    /// False when the global disablePotentiallyInsecureEscapeSequences is on.
    pub trusted: bool,
    /// OSC 72 drops: what the program registered for and the drop it may read (13o Task 9).
    pub dnd: crate::kitty_dnd::Controller,
    /// What output asked the window to do, taken by the app.
    pub requests: Vec<Request>,
    /// The app asked to hear of the next shell prompt (one resume waits for it): said once, then off.
    pub(crate) prompt_wanted: bool,
    /// The escape-code preset and colors waiting for the window (fixed size; emitted by
    /// `take_requests`): a preset in the stream is pending until taken, and colors after it wait
    /// in their slots behind it.
    pub(crate) pending: PendingColors,
    /// OSC 1337 `Copy=` in progress, and `CopyToClipboard` capture.
    pub(crate) copy: crate::clipboard_osc::Copy,
    pub(crate) capture: Option<Vec<u8>>,
    /// The start of an escape sequence split across reads during a capture: dropped if it
    /// turns out to be one Termurion acts on, else added to the capture.
    capture_hold: Vec<u8>,
    /// An escape-sequence print job collecting text (`CSI 5 i` to `CSI 4 i`); bounded by
    /// `limits.copy` and by time, ended by RIS, a prompt mark and a command end (B8).
    pub(crate) print_capture: Option<crate::emu::PrintCapture>,
    /// Reports answered in the current `feed` (a batch): at most one answerback, and DECRQCRA
    /// replies up to `DECRQCRA_PER_BATCH`, so a hostile file cannot flood the input queue.
    answerback_sent: bool,
    /// A title report was sent in this batch (one reply per `feed`, like the answerback).
    title_sent: bool,
    decrqcra_sent: u16,
    /// OSC 72 messages that produced a reply in this batch (`DND_ANSWERS_PER_BATCH`).
    pub(crate) dnd_answered: u16,
    /// OSC 1337 Block: the blocks this screen knows.
    pub blocks: crate::blocks::Blocks,
    /// The parser's soft reset count (`Term::soft_resets`) this screen has acted on.
    pub(crate) soft_resets_seen: u64,
    /// OSC 1337 Button: the buttons written into the text.
    pub buttons: crate::blocks::Buttons,
    /// The profile's triggers and where checking has reached.
    pub triggers: crate::trigger_eval::TriggerState,
    /// Bells rung (iTerm2's bellCount).
    pub bell_count: u64,
    /// What OSC 9;4 last reported (`VT100ScreenProgress`).
    pub progress: crate::progress::Progress,
    /// Monotonic counter incremented on every OSC 9;4 report, reset, or restore (`progressGeneration`).
    pub progress_gen: u64,
    /// `Term::resets` as last looked at.
    resets_seen: u64,
    /// `Term::alt_epoch` as last looked at, to drop expired alternate-screen kitty placements.
    alt_epoch_seen: u64,
    /// `Term::kitty_whole_replaces` as last looked at.
    kitty_replaces_seen: u64,
    /// Tracks whether the shell owns the kitty key reporting mode (`1acab0d1d`).
    pub(crate) stuck_keys: crate::stuck_keys::ShellOwnsMode,
    /// True once `OfferKeyReportingReset` was queued, until cleared or dismissed.
    pub(crate) key_offer_pending: bool,
    /// Clears seen: ED 2, ED 3, RIS and leaving the alternate screen (FX detection forgets on a change).
    pub clears: u64,
    erases_seen: u64,
    /// `Term::history_clears` as last seen, so scrollback clears update marks and prompt ranges.
    history_clears_seen: u64,
    /// History splices taken so far (an alternate screen's rows joined the main history).
    splices_taken: u64,
    /// When output last arrived (Idle and Activity After Idle event triggers).
    pub last_output: Option<std::time::Instant>,
    /// Variables the window owns, for interpolated strings (`session.name`, `tab.title`).
    pub app_vars: std::collections::HashMap<String, String>,
    /// Portholes by id, and the last id given.
    pub portholes: std::collections::HashMap<u32, crate::porthole::store::Porthole>,
    pub(crate) next_porthole: u32,
    /// Text selected in a porthole: its id and the two ends.
    pub porthole_selection: Option<(u32, crate::porthole::render::Pos, crate::porthole::render::Pos)>,
    /// The global defaultWideMode: portholes start in Wide mode.
    pub porthole_wide_default: bool,
    /// OSC 21337: what the pane's program says it is doing.
    pub tab_status: crate::tabstatus::Status,
    /// Expiration and acknowledgment state for `tab_status`.
    pub(crate) tab_status_ctl: crate::tabstatus::Controller,
    /// Combines OSC 7501 agent status reports with Claude Code hook facts (`3e937a620`).
    pub agent_overlay: crate::claude_code::AgentOverlay,
    /// The pane's OSC 7501 records, the reports waiting to be applied, and the notification limiter.
    pub program_status: crate::program_status::Session,
    /// When `tab_status` last changed: a tick shared by every screen, so it also orders
    /// changes across panes (Session Status' "older first", its snooze, and the tool's
    /// refresh). 0 until the first change.
    pub tab_status_gen: u64,
    /// One of the session's own variables may have changed (a report, a user variable, the
    /// job, the size): the app checks its tab once per output batch (`take_own_vars_moved`).
    own_vars_moved: bool,
    /// The program's `Env=report=all` environment as `(name, value)` tuples in its order,
    /// kept for the SSH integration (iTerm2's `exfiltratedEnvironment`).
    pub env: Option<Vec<(String, String)>>,
    /// `it2ssh=`'s flags, until a `SendConductor=` takes them (iTerm2's `_sshIntegrationFlags`).
    pub(crate) ssh_flags: Option<Vec<String>>,
    /// The SSH hooks this screen's SendConductors asked for.
    pub ssh_hooks: crate::ssh_hook_expect::HookExpectations,
    /// ExecFailed: the command could not start.
    pub exec_failed: bool,
    /// OSC 22: the pointer shape the program asked for over this pane (None is the default).
    pub pointer: Option<crate::pointer_shape::Shape>,
    /// UnicodeVersion and the Touch Bar key labels.
    pub unicode: crate::osc1337::Unicode,
    /// The profile's "Unicode Version" (`osc1337::profile_unicode`), the session's version
    /// until a UnicodeVersion sequence sets one.
    pub profile_unicode: u8,
    /// The profile's Unicode Normalization Form: applied where text leaves the grid (drawing,
    /// copy, find, `line_text`, the API), never stored in it.
    pub normalization: crate::encoding::Form,
    /// The profile settings last handed to `set_look`; the width rule reads them.
    look: Look,
    /// The profile's Answerback String, what ENQ answers (at most `ANSWERBACK_MAX` bytes).
    answerback: String,
    /// The code page the answerback leaves in (0 is UTF-8).
    answerback_cp: u32,
    pub key_labels: crate::osc1337::KeyLabels,
    /// SetColors changes, reapplied over a new profile palette.
    pub(crate) color_sets: Vec<(String, crate::osc1337::Color)>,
    /// Whether programs may write the clipboard (for the Capabilities report).
    pub clipboard_allowed: bool,
    /// What a host change does with modes left on (the app's settings for this pane).
    pub host_policy: crate::marks::HostPolicy,
    /// Mode 2031 (color scheme reports) and the scheme last reported.
    color_reports: bool,
    last_dark: bool,
    /// The Auto Composer's prompt state machine (milestone 9l), fed by OSC 133, the grid's
    /// echo, and the alternate screen.
    pub prompt_state: crate::prompt_state::PromptState,
    /// What the machine asked of the app, taken by it.
    pub(crate) composer_events: Vec<crate::prompt_state::Event>,
    /// A Python API connection watches this screen's prompts or custom escape sequences:
    /// `api_events` fills only then (screens outside panes never drain it).
    pub api_watch: bool,
    /// A chat streams this session's finished commands: `Request::CommandEnded` is queued at
    /// each command's end only then (`chat_session_app`).
    pub chat_watch: bool,
    /// A Codecierge session runs in this pane: the same `Request::CommandEnded`, one event kind
    /// for both watchers (ruling P14).
    pub codecierge_watch: bool,
    /// Prompt, command and custom escape sequence events for the API, taken by the app.
    pub api_events: Vec<crate::api_notify::ApiEvent>,
    /// The cursor (absolute line, column) at the last accrue check; set at B.
    pub(crate) composer_from: Option<(i64, usize)>,
    /// Cells the accrue check has read (a test counter for its bound).
    pub(crate) composer_scanned: u64,
    /// The alternate screen was showing at the last check.
    composer_alt: bool,
    /// `Term::printed` when the running command's output started (`marks.rs`).
    pub(crate) printed_at_output: u64,
    /// Instant Replay: the rows and cursor of the last capture, so a line Termurion edited
    /// outside alacritty's damage (image tiles, trigger highlights, folds) is still dirty,
    /// and the cursor line alacritty always damages is dirty only when it changed.
    replay_rows: Vec<Row<Cell>>,
    replay_cursor: Option<(usize, usize)>,
    /// Alacritty's damage, kept for each reader until it takes it (alacritty keeps one copy,
    /// and reading it resets it).
    replay_dirty: DirtyRows,
    /// A write outside the parser (`term_mut`, `edit_grid`) since the last capture: alacritty's
    /// damage does not cover it, so the next capture compares every line, as 1.1.9 did.
    replay_unsure: bool,
    render_dirty: DirtyRows,
    /// The view and size the renderer last took damage at.
    render_seen: Option<(usize, usize, usize)>,
    /// Names this screen to the renderer's row table, so a swapped-in screen never inherits
    /// another screen's rows.
    render_id: u64,
}

static NEXT_RENDER_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Which viewport rows alacritty touched since a reader last took them.
#[derive(Default)]
struct DirtyRows {
    full: bool,
    rows: Vec<bool>,
}

/// The viewport rows the renderer must look at again.
#[derive(Clone, Debug, PartialEq)]
pub enum RowDamage {
    Full,
    Rows(Vec<bool>),
}

impl RowDamage {
    /// Damage seen by two takes in a row: everything either one saw.
    pub fn merge(self, other: RowDamage) -> RowDamage {
        match (self, other) {
            (RowDamage::Rows(mut a), RowDamage::Rows(b)) if a.len() == b.len() => {
                a.iter_mut().zip(b).for_each(|(x, y)| *x |= y);
                RowDamage::Rows(a)
            }
            _ => RowDamage::Full,
        }
    }
}

/// One Instant Replay frame from the screen: the visible rows of the active grid, which
/// of them are unchanged since the last capture, and the cursor (column, line).
#[derive(Clone, Debug)]
pub struct Capture {
    pub rows: Vec<Row<Cell>>,
    pub clean: Vec<bool>,
    pub cursor: (usize, usize),
}

/// DECRQCRA replies answered in one `feed` (the rest get none).
const DECRQCRA_PER_BATCH: u16 = 64;
/// OSC 72 messages answered in one `feed`.
pub const DND_ANSWERS_PER_BATCH: u16 = 64;

/// What an escape-sequence print prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrintJob {
    /// The text between `CSI 5 i` and `CSI 4 i`.
    Text(String),
    /// The screen (`CSI i`, `CSI 0 i` and any other value).
    Screen,
}

/// Something output asked for that the window must do.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// An escape-sequence print (`CSI 4 i` after `CSI 5 i`, or `CSI i`): the app asks the pane's
    /// print guard, then the person's print dialog.
    Print(PrintJob),
    /// Absolute row numbers below `below` moved down by `by` (rows spliced into the history
    /// when the alternate screen ended); the app moves the ones it holds.
    /// `api_from` is the API numbering's first on-screen line before the splice (lost plus kept
    /// history), where rows named by an absolute line moved down by `by`.
    HistoryRebased { below: i64, by: i64, api_from: i64 },
    /// CSI 3 J arrived while Prevent CSI 3 J is unset: ask once whether to allow it.
    AskClearHistory,
    /// DECRQCRA arrived while Disable DECRQCRA is unset: ask once whether to allow it.
    AskDecrqcra,
    /// The saved Always Allow (true) or Always Deny (false) answered a CSI 3 J: listed in Suppressed
    /// Alerts. One per batch of output.
    SavedClearHistory(bool),
    /// The saved Yes (true) or No (false) answered a DECRQCRA. One per batch of output.
    SavedDecrqcra(bool),
    /// The next shell prompt drew (asked for by `Screen::prompt_wanted`).
    PromptShown,
    /// OSC 7 with a machine id arrived while Accept OSC 7 is off.
    Osc7Disabled,
    /// Put text on the clipboard (if the user allows programs to).
    ClipboardWrite(String),
    /// Report the clipboard; the selection parameter to echo.
    ClipboardRead(String),
    /// HighlightCursorLine: the pane's cursor guide on or off.
    CursorGuide(bool),
    /// RequestAttention.
    Attention(crate::osc1337::Attention),
    /// StealFocus: bring this pane to the front (after asking).
    StealFocus,
    /// OSC 1337 Disinter: a buried session asks to be restored.
    Disinter,
    /// Answer with the cell size, the window frame, or the screens' work areas.
    ReportCellSize,
    ReportWindowFrame,
    ReportScreenFrames,
    /// SetWindowFrame, in AppKit points.
    SetWindowFrame(f64, f64, f64, f64),
    /// SetProfile, SetProfileProperty (key, base64 JSON), SetBackgroundImageFile (base64).
    SetProfile(String),
    SetProfileProperty(Vec<(String, String)>),
    SetBackgroundImageFile(String),
    /// OpenURL, ReportVariable (base64 name), RequestUpload (its parameters).
    OpenUrl(String),
    ReportVariable(String),
    RequestUpload(String),
    /// SetColors `tab`: the pane's tab color, or back to none.
    TabColor(Option<alacritty_terminal::vte::ansi::Rgb>),
    /// SetColors `badge`: the session's badge color.
    BadgeColor(alacritty_terminal::vte::ansi::Rgb),
    /// SetColors `preset=Name`: load the named color preset into this pane.
    ColorPreset(String),
    /// A SetColors named color that came after a pending preset: applied in order after it.
    NamedColor(String, crate::osc1337::Color),
    /// A trigger's action the window runs.
    Trigger(crate::trigger_eval::TriggerRequest),
    /// BEL: the bells of one feed, as one request (B6, P14).
    Bell { count: u32 },
    /// OSC 9 or OSC 1337 Notification: an escape-sequence alert.
    Notify { title: Option<String>, message: String },
    /// OSC 9;4: a progress bar appeared (true) or went away.
    Progress(bool),
    /// OSC 7501 records that changed state: `(key, label, is root, status text)` each, for the
    /// per-record notifications.
    ProgramStatusAnnounce(Vec<(String, Option<String>, bool, String)>),
    /// A program set (Some) or reset (None) the session's title: the window's other sessions
    /// take it when SeparateWindowTitlePerTab is off.
    WindowTitle(Option<String>),
    /// SetBadgeFormat: the session's badge text.
    SetBadge(String),
    /// SetBadgeFormat with a function call: refused.
    BadgeRefused,
    /// Shell integration reported another account (user or host, the first report included):
    /// a waiting outdated scripts notice goes, and at a host change (`marks::host_changed`)
    /// these modes, left on by the previous host, are offered for turning off (empty when
    /// nothing is offered).
    HostChanged(crate::marks::LeftOn),
    /// The reported host name changed from a known one (m14e Task 4): the host stack decides
    /// what to restore. Locality is as reported, decided when each host was. `mode` and `title`
    /// are the key mode and title in effect at the report (fix r1), never after the chunk.
    HostMoved { previous: crate::host_state::Remote, current: crate::host_state::Remote, mode: crate::keyproto::KeyMode, title: Option<String> },
    /// ShellIntegrationVersion: the version and the shell this report names (None when it
    /// names none), for the outdated scripts notice.
    ShellIntegrationReported { version: Option<u32>, shell: Option<String> },
    /// `it2ssh=` with its token: the pane starts connecting (`screenWillBeginSSHIntegration`).
    SshWillBegin(crate::ssh_hook_expect::Secret),
    /// Trusted `it2sshBind=`: it2ssh's binding, with its bind key and token.
    SshBind(crate::ssh_hook_expect::Secret),
    /// `it2sshBind=` while untrusted: SSH Integration stays off, and a genuine one is explained.
    SshRefusedLocalIt2ssh(crate::ssh_hook_expect::Secret),
    /// A version 3 `SendConductor=`: type the conductor bootstrap.
    SshSendConductor(crate::ssh_handshake::Handshake),
    /// Trusted `EndSSH=`: end the pane's hops through this it2ssh unique id.
    SshEnd(String),
    /// A command finished in a session a chat streams or Codecierge runs: its exit code and mark
    /// (`chat_watch`, `codecierge_watch`).
    CommandEnded { code: Option<i32>, mark: Option<u32> },
    /// The command being typed was aborted (Ctrl+C at the prompt, a line the shell rejected) in
    /// such a session: no exit status, no output (`screenCommandDidAbortWithOutput`).
    CommandAborted(Box<crate::ai_screen::Finished>),
    /// A command started (its text) or ended (None), while Secure Keyboard Entry is on: the
    /// detector of an `open` that could not activate its app.
    OpenWatch(Option<String>),
    /// A command left kitty key reporting flags enabled behind it (`1acab0d1d`).
    OfferKeyReportingReset,
    /// The shell enabled key reporting itself, so any pending reset offer is dismissed.
    DismissKeyReportingOffer,
    /// The terminal left the alternate screen: resets the alternate-screen scroll inferrer.
    LeftAltScreen,
}

/// Key reporting and emulation chosen in Session > Terminal State.
#[derive(Clone, Copy, Debug)]
pub struct KeyState {
    /// CSI u mode (the profile's Use libtickit protocol, or the menu).
    pub csi_u: bool,
    /// Raw key reporting (the menu).
    pub raw: bool,
    /// Kitty flags the menu turned on, and ones it turned off.
    pub kitty_on: u8,
    pub kitty_off: u8,
    /// Literal Controls: control bytes show as carets instead of acting.
    pub literal: bool,
    /// The profile's Use libtickit protocol.
    pub profile_csi_u: bool,
}

impl KeyState {
    pub fn new(csi_u: bool) -> Self {
        KeyState { csi_u, raw: false, kitty_on: 0, kitty_off: 0, literal: false, profile_csi_u: csi_u }
    }
}

/// The tick behind `Screen::tab_status_gen`.
static TAB_STATUS_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// What a program's end (and a restart's end message) writes to the parser before the cursor is
/// put back: SGR, charset, an open hyperlink, the scroll region, origin mode, wrap, insert mode,
/// and a synchronized update or color scheme reports the program left on (13q B9).
pub(crate) const END_RESET: &str = "\x1b[0m\x1b(B\x0f\x1b]8;;\x1b\\\x1b[r\x1b[?6l\x1b[?7h\x1b[4l\x1b[?2026l\x1b[?2031l";

#[cfg(test)]
thread_local! {
    /// Elements the pending escape-code preset and color bookkeeping looked at (a work counter for the tests).
    pub(crate) static PENDING_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn pending_work(n: usize) {
    PENDING_WORK.with(|w| w.set(w.get() + n));
}

/// The 25 colors `SetColors` names (`apply_color` accepts them), one pending slot each.
const COLOR_NAMES: [&str; 25] = [
    "fg", "bg", "bold", "link", "match", "selbg", "selfg", "curbg", "curfg", "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white", "br_black", "br_red", "br_green", "br_yellow",
    "br_blue", "br_magenta", "br_cyan", "br_white",
];

fn color_slot(name: &str) -> Option<usize> {
    COLOR_NAMES.iter().position(|n| *n == name)
}

/// What a program's escape codes asked of the colors since the window last took the requests:
/// one pending preset, one color per name behind it and the latest tab color on each side of it.
/// Fixed size, so a flood costs O(1) per color.
#[derive(Default)]
pub(crate) struct PendingColors {
    preset: Option<String>,
    colors: [Option<crate::osc1337::Color>; 25],
    tab_before: Option<Option<alacritty_terminal::vte::ansi::Rgb>>,
    tab_after: Option<Option<alacritty_terminal::vte::ansi::Rgb>>,
    /// The latest `badge=` on each side of the preset, as the tab color is kept.
    badge_before: Option<alacritty_terminal::vte::ansi::Rgb>,
    badge_after: Option<alacritty_terminal::vte::ansi::Rgb>,
}

impl PendingColors {
    /// A preset is waiting, so a color after it queues behind it.
    pub(crate) fn preset_pending(&self) -> bool {
        self.preset.is_some()
    }

    /// Anything waits for the app (a tab color, a badge color, a preset or a named color).
    fn any(&self) -> bool {
        self.preset.is_some() || self.tab_before.is_some() || self.tab_after.is_some() || self.badge_before.is_some() || self.badge_after.is_some() || self.colors.iter().any(Option::is_some)
    }
}

/// The summary line a fold is made with.
enum FoldLine {
    /// Built from the folded rows: the first line's styles kept.
    Own,
    /// Built by the caller (a block's).
    Row(Row<Cell>),
    /// A caption, drawn muted (Fold All's).
    Text(String),
}

impl Screen {
    /// Whether a file is arriving: a `File` string still open, or a `MultipartFile` before its end.
    pub fn receiving_file(&self) -> bool {
        self.osc.receiving_file() || self.multipart.is_some()
    }

    /// Stops the file that is arriving and drops the rest of it (`stopReceivingFile`).
    pub fn abort_file(&mut self) {
        // The terminal's own parser is inside the string too: a CAN ends it, as at the size cap.
        if self.osc.abort_file() {
            let _ = self.feed_raw(&[0x18]);
        }
        self.multipart = None;
    }

    /// Applies OSC 21337 or Set Tab Status fields (`tabstatus::Status::apply`); a change moves
    /// `tab_status_gen`. True when something changed.
    pub fn apply_tab_status(&mut self, pairs: &[(String, String)]) -> bool {
        self.apply_tab_status_update(crate::tabstatus::Update { pairs: pairs.to_vec(), ..Default::default() })
    }

    /// Applies an update with optional expiration and fallback; a change moves `tab_status_gen`.
    pub fn apply_tab_status_update(&mut self, update: crate::tabstatus::Update) -> bool {
        // Only an update that changes what the session shows replaces a status the records put
        // up; the hook's counts and turn flags say nothing about it.
        if update.asserts_status() && update.preconditions_hold(&self.tab_status) {
            self.program_status.controller.other_writer_did_set_status();
        }
        if update.asserts_status() {
            self.tab_status_ctl.clear_acknowledged();
        }
        let changed = self.tab_status_ctl.apply(&mut self.tab_status, update);
        if changed {
            self.tab_status_changed();
        }
        changed
    }

    /// Applies an OSC 7501 report from Claude Code (the root record, or one agent's) merged with
    /// any hook facts (`3e937a620`), as the stream would deliver it.
    pub fn apply_agent_report(&mut self, state: crate::claude_code::ReportState, is_root: bool, message: Option<String>) -> bool {
        let id = if is_root { Vec::new() } else { vec!["agent".to_string()] };
        self.program_status.batch.add(crate::program_status::Report { state, id, kind: None, progress: None, app: Some(crate::program_status::CLAUDE_CODE_APP.to_string()), title: None, msg: message });
        self.flush_program_status()
    }

    /// Parks a Claude Code hook update while OSC 7501 is reporting and refreshes the merged status.
    pub fn apply_claude_hook_update(&mut self, update: crate::tabstatus::Update) -> bool {
        let changed = self.agent_overlay.hook_did_write(&update, &mut self.tab_status, &mut self.tab_status_ctl);
        if changed {
            self.tab_status_changed();
        }
        changed
    }

    /// Dispatches `iterm2.set_status`: merges with active OSC 7501 reports when `agent == Some("claude")`
    /// and the agent is reporting, else applies directly.
    pub fn apply_tab_status_for_agent(&mut self, update: crate::tabstatus::Update, agent: Option<&str>) -> bool {
        if agent == Some("claude") && self.agent_overlay.reporting {
            self.apply_claude_hook_update(update)
        } else {
            self.apply_tab_status_update(update)
        }
    }

    /// Stores the status's background task count; a change moves `tab_status_gen`.
    pub fn set_tab_background_tasks(&mut self, n: i64) -> bool {
        self.set_tab_background_tasks_at(n, std::time::Instant::now())
    }

    /// Stores the status's background task count at `now`, releasing any held expiration if due.
    pub fn set_tab_background_tasks_at(&mut self, n: i64, now: std::time::Instant) -> bool {
        let changed = self.tab_status_ctl.set_background_tasks(&mut self.tab_status, n, now);
        if changed {
            self.tab_status_changed();
        }
        changed
    }

    /// Records an explicit OSC 9;4 or `set_status(progress:)` state for expiring statuses.
    pub fn tab_status_progress_reported(&mut self, p: crate::progress::Progress) {
        self.tab_status_ctl.progress_protocol_did_report(&self.tab_status, p, std::time::Instant::now());
    }

    /// Fires a pending status expiration if its head start has elapsed; returns true on change.
    pub fn tick_tab_status(&mut self, now: std::time::Instant) -> bool {
        let changed = self.tab_status_ctl.tick(&mut self.tab_status, now);
        if changed {
            self.tab_status_ctl.clear_acknowledged();
            self.tab_status_changed();
        }
        changed
    }

    /// Next pending status expiration deadline, if any.
    pub fn tab_status_deadline(&self) -> Option<std::time::Instant> {
        self.tab_status_ctl.deadline()
    }

    /// Keypress in a `done` or `error` session turns it `idle` as an acknowledgment (`49936d3a5`).
    pub fn acknowledge_status_key(&mut self) -> bool {
        // Records the program reported are seen first; the status they show follows.
        if self.program_status_key() {
            self.tab_status_ctl.mark_acknowledged(self.tab_status_gen);
            return true;
        }
        if self.tab_status_ctl.user_did_press_key(&mut self.tab_status) {
            self.tab_status_changed();
            self.tab_status_ctl.mark_acknowledged(self.tab_status_gen);
            true
        } else {
            false
        }
    }

    /// True if the current status generation came from a keypress acknowledgment (`84dc60625`).
    pub fn status_is_acknowledged(&self) -> bool {
        self.tab_status_ctl.is_acknowledged(self.tab_status_gen)
    }

    /// Adopts a status restored from a saved arrangement and bumps `tab_status_gen` (`87d83b8f2`).
    pub fn restore_tab_status(&mut self, restored: crate::tabstatus::Status) {
        self.tab_status = restored;
        self.tab_status_ctl.clear(&mut self.tab_status);
        self.tab_status_ctl.clear_acknowledged();
        self.tab_status_changed();
    }

    /// Clears an active status and its background count (a new prompt); an inactive status, a
    /// count alone included, stays (`PTYSession.m:25702-25705`), though any armed expiration is
    /// still cleared so it cannot resurrect later.
    pub(crate) fn clear_tab_status(&mut self) {
        if self.tab_status.is_active() {
            self.tab_status = crate::tabstatus::Status::default();
            self.tab_status_ctl.clear(&mut self.tab_status);
            self.tab_status_ctl.clear_acknowledged();
            self.tab_status_changed();
        } else if self.tab_status.expires_on.is_some() {
            self.tab_status_ctl.clear(&mut self.tab_status);
        }
    }

    /// A session variable outside the shell's reports moved (the tab status, the size, the
    /// screen mode): one flag write. The shell's own fields set it through `shell_mut`; the app
    /// reads it per output batch, only while a trigger watches a tab variable.
    pub(crate) fn note_own_vars(&mut self) {
        self.own_vars_moved = true;
    }

    /// The shell's reports, read-only.
    pub fn shell(&self) -> &crate::marks::Shell {
        &self.shell
    }

    /// A write to a field that is a session variable: the flag is set only when the value changes,
    /// so a report that repeats what is there (the same directory at every prompt) marks nothing.
    pub(crate) fn set_shell_var<T: PartialEq>(&mut self, field: impl FnOnce(&mut crate::marks::Shell) -> &mut T, value: T) {
        let slot = field(&mut self.shell);
        if *slot != value {
            *slot = value;
            self.own_vars_moved = true;
        }
    }

    /// The same-prompt window of a verified OSC 7 is state, not a session variable: no flag.
    pub(crate) fn set_osc7_window(&mut self, open: bool) {
        self.shell.osc7_window = open;
    }

    /// The shell's reports for a write that is not one field's value (a record, a map); the one
    /// flag write says a session variable may have moved, so look with `shell()` first.
    pub(crate) fn shell_mut(&mut self) -> &mut crate::marks::Shell {
        self.own_vars_moved = true;
        &mut self.shell
    }

    /// Whether a session variable may have changed since the last call.
    pub fn take_own_vars_moved(&mut self) -> bool {
        std::mem::take(&mut self.own_vars_moved)
    }

    pub(crate) fn tab_status_changed(&mut self) {
        self.note_own_vars();
        self.tab_status_gen = TAB_STATUS_TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    }

    pub fn new(cols: usize, rows: usize) -> Self {
        Screen::with_look(cols, rows, Palette::default(), Look::default())
    }

    pub fn with_look(cols: usize, rows: usize, palette: Palette, look: Look) -> Self {
        let (tx, events) = mpsc::channel();
        let mut term = Term::new(config(look), &GridSize { cols, rows }, Listener(tx));
        term.set_cursor_blink_change(look.blink_change);
        term.set_alt_scrollback(look.alt_scrollback);
        term.width_rule = Some(width_rule(&look, &crate::emu::Rules::default(), 0));
        term.is_rtl = Some(crate::bidi::is_rtl_letter);
        Self {
            term,
            sel: Default::default(),
            blink_allowed: look.blink_allowed,
            bidi_rules: crate::bidi::Rules::default(),
            bidi_explicit: false,
            copy_options: crate::seltext::Options { trim: true, last_newline: false },
            bidi_cache: Default::default(),
            parser: Processor::new(),
            events,
            palette,
            cursor_hidden_at: None,
            repaint_hold_at: None,
            echo_at: None,
            title: None,
            allow_title: true,
            cell_px: (0, 0),
            osc: crate::osc::Scanner::default(),
            marks: crate::marks::Marks::default(),
            path_probe: crate::netpath::Probe::default(),
            line_style_marks: false,
            shell: crate::marks::Shell::default(),
            place_prompt_first_column: true,
            pty_backed: false,
            restored_bar: None,
            restore_fit: None,
            clock: None,
            images: crate::images::Store::default(),
            downloads: Vec::new(),
            file_aborted: false,
            multipart: None,
            inline_hold: None,
            held_output: Vec::new(),
            anim_meter: Default::default(),
            anim_backlog: Vec::new(),
            anim_again: None,
            inline_holds: 0,
            kitty: crate::kitty::Kitty::default(),
            alt_kitty: crate::kitty::Kitty::default(),
            runs_remotely: false,
            tmux_scrolled: None,
            remote_gateway: false,
            fold_kitty: std::collections::HashMap::new(),
            porthole_kitty: std::collections::HashMap::new(),
            staged_kitty: None,
            last_splice_kitty: None,
            replies: Vec::new(),
            limits: Limits::default(),
            notes: crate::annotations::Notes::default(),
            folds: std::collections::HashMap::new(),
            next_fold: 0,
            feeds: 0,
            menu_epoch: 0,
            fed: false,
            rules: crate::emu::Rules::default(),
            term_name: "xterm-256color".to_string(),
            saw_location_code: false,
            tick_gen: 0,
            region_cache: None,
            offscreen_cache: None,
            keys: KeyState::new(look.csi_u),
            trusted: true,
            dnd: Default::default(),
            tab_status: crate::tabstatus::Status::default(),
            tab_status_ctl: crate::tabstatus::Controller::default(),
            agent_overlay: crate::claude_code::AgentOverlay::default(),
            program_status: Default::default(),
            tab_status_gen: 0,
            own_vars_moved: false,
            blocks: crate::blocks::Blocks::default(),
            soft_resets_seen: 0,
            buttons: crate::blocks::Buttons::default(),
            portholes: std::collections::HashMap::new(),
            triggers: crate::trigger_eval::TriggerState::default(),
            app_vars: std::collections::HashMap::new(),
            bell_count: 0,
            progress: crate::progress::Progress::Stopped,
            progress_gen: 0,
            resets_seen: 0,
            alt_epoch_seen: 0,
            kitty_replaces_seen: 0,
            stuck_keys: crate::stuck_keys::ShellOwnsMode::default(),
            key_offer_pending: false,
            clears: 0,
            erases_seen: 0,
            history_clears_seen: 0,
            splices_taken: 0,
            last_output: None,
            next_porthole: 0,
            porthole_wide_default: false,
            porthole_selection: None,
            env: None,
            ssh_flags: None,
            ssh_hooks: Default::default(),
            exec_failed: false,
            pointer: None,
            unicode: crate::osc1337::Unicode::default(),
            profile_unicode: look.unicode_version,
            normalization: look.normalization,
            look,
            answerback: String::new(),
            answerback_cp: 0,
            key_labels: crate::osc1337::KeyLabels::default(),
            color_sets: Vec::new(),
            clipboard_allowed: false,
            host_policy: Default::default(),
            requests: Vec::new(),
            prompt_wanted: false,
            pending: PendingColors::default(),
            copy: crate::clipboard_osc::Copy::default(),
            capture: None,
            capture_hold: Vec::new(),
            print_capture: None,
            answerback_sent: false,
            title_sent: false,
            dnd_answered: 0,
            decrqcra_sent: 0,
            color_reports: false,
            last_dark: true,
            prompt_state: Default::default(),
            composer_events: Vec::new(),
            api_watch: false,
            chat_watch: false,
            codecierge_watch: false,
            api_events: Vec::new(),
            composer_from: None,
            composer_scanned: 0,
            composer_alt: false,
            printed_at_output: 0,
            replay_rows: Vec::new(),
            replay_cursor: None,
            replay_dirty: DirtyRows::default(),
            replay_unsure: false,
            render_dirty: DirtyRows { full: true, rows: Vec::new() },
            render_seen: None,
            render_id: NEXT_RENDER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }

    /// A screen with `lines` of scrollback.
    pub fn with_scrollback(cols: usize, rows: usize, lines: usize) -> Self {
        Screen::with_look(cols, rows, Palette::default(), Look { scrollback: lines, ..Look::default() })
    }

    pub fn set_palette(&mut self, palette: Palette) {
        self.palette = palette;
        // What a program set with SetColors stays over the profile's colors.
        for (name, color) in self.color_sets.clone() {
            self.apply_color(&name, color);
        }
        let report = self.color_scheme_change();
        self.replies.extend(report);
        self.recolor_indexed_kitty();
    }

    /// The display order of grid line `line` (negative lines are history), or None when the row
    /// needs none: Bidi is off, the alternate screen with its setting, no right-to-left letter,
    /// or the row holds an inline image (its tiles sit at logical columns). The order is cached
    /// by row content, so a redrawn row never keeps an old one, and the cache is cleared past
    /// four screens of distinct rows. It covers the row's used cells and, with right
    /// justification, is padded to the row's width (`bidi::pad`).
    pub fn row_order(&self, line: i32) -> Option<std::sync::Arc<crate::bidi::Order>> {
        use alacritty_terminal::term::cell::Flags;
        use std::hash::{Hash, Hasher};
        let rules = self.bidi_rules;
        let alternate = self.term.mode().contains(TermMode::ALT_SCREEN);
        if !rules.enabled || (alternate && rules.off_in_alternate) {
            return None;
        }
        let grid = self.term.grid();
        if line < -(grid.history_size() as i32) || line >= grid.screen_lines() as i32 {
            return None;
        }
        let row = &grid[Line(line)];
        if !row.rtl() {
            return None;
        }
        let dir = crate::bidi::LineDir::from_raw(row.bidi_dir());
        let cols = grid.columns();
        let spacer = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
        // Quick scan: an ASCII row, the common case, costs one pass and no allocation.
        let mut rtl = false;
        let mut used = 0;
        for col in 0..cols {
            let c = &row[Column(col)];
            if c.image().is_some() {
                return None;
            }
            let blank = (c.c == ' ' || c.c == '\0') && c.zerowidth().is_none() && !c.flags.intersects(spacer);
            if !blank {
                used = col + 1;
            }
            rtl |= crate::bidi::is_rtl_letter(c.c);
        }
        if !rtl {
            return None;
        }
        let texts: Vec<crate::bidi::CellText> = (0..used)
            .map(|col| {
                let c = &row[Column(col)];
                let is_spacer = c.flags.intersects(spacer);
                let mut text = String::new();
                if !is_spacer {
                    text.push(c.c);
                    text.extend(c.zerowidth().into_iter().flatten());
                }
                crate::bidi::CellText { text, wide: c.flags.contains(Flags::WIDE_CHAR), spacer: is_spacer }
            })
            .collect();
        let sig = (cols, rules.detect_direction, rules.right_justify, dir);
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (sig, &texts).hash(&mut h);
        let key = h.finish();
        #[cfg(test)]
        let key = tests::FORCE_KEY.with(|f| f.get()).unwrap_or(key);
        // The 64-bit digest only picks a bucket: a hit must hold this very row, so a crafted
        // collision can never show one row in another row's order.
        if let Some(hit) = self.bidi_cache.borrow().get(&key)
            && hit.sig == sig && hit.texts == texts {
                return hit.order.clone();
            }
        let made = crate::bidi::order_with_dir(&texts, rules, alternate, dir).map(|o| std::sync::Arc::new(if rules.right_justify && used < cols { crate::bidi::pad(&o, cols) } else { o }));
        let mut cache = self.bidi_cache.borrow_mut();
        if cache.len() >= 4 * grid.screen_lines().max(1) {
            cache.clear();
        }
        cache.insert(key, BidiEntry { sig, texts, order: made.clone() });
        made
    }

    /// Updates `bidi_rules` and mirrors the escape-sequence switches into `Term`.
    pub fn set_bidi_rules(&mut self, rules: crate::bidi::Rules) {
        self.bidi_rules = rules;
        self.term.honor_bdsm = rules.honor_bdsm;
        self.term.bidi_enabled = rules.enabled;
    }

    /// The current SCP base direction hint (`CSI Ps SP k`).
    pub fn bidi_dir(&self) -> crate::bidi::LineDir {
        crate::bidi::LineDir::from_raw(self.term.bidi_dir)
    }

    /// Restores the saved BDSM explicit flag and SCP base direction hint.
    pub fn set_bidi_state(&mut self, explicit: bool, dir: crate::bidi::LineDir) {
        self.term.bidi_explicit = explicit;
        self.term.bidi_dir = dir as u8;
        self.bidi_explicit = explicit;
    }

    /// The `(col, row)` to send in a mouse report for live-screen visual cell `(col, row)`.
    pub fn mouse_report_coord(&self, col: u32, row: u32) -> (u32, u32) {
        let order = self.row_order(row as i32).filter(|o| o.lut.len() <= self.term.columns());
        crate::mouse::report_coord(order.as_deref(), col, row)
    }

    /// The display order of viewport row `row` (as drawn: the view's scroll offset applied),
    /// or None when it has none or does not cover this width. The pointer, the copy-mode
    /// cursor and the IME go through here, so they land where `scene::pane_with` drew.
    fn viewport_order(&self, row: usize) -> Option<std::sync::Arc<crate::bidi::Order>> {
        let grid = self.term.grid();
        self.row_order(row as i32 - grid.display_offset() as i32).filter(|o| o.lut.len() <= grid.columns())
    }

    /// The visual column at which logical column `col` of viewport row `row` is drawn.
    pub fn visual_col(&self, row: usize, col: usize) -> usize {
        crate::bidi::visual_for_logical(self.viewport_order(row).as_deref(), col)
    }

    /// The logical column drawn at visual column `col` of viewport row `row`, and whether that
    /// cell lies in a right-to-left run (a pointer on its left half is then at the character's
    /// end).
    pub fn logical_col(&self, row: usize, col: usize) -> (usize, bool) {
        let order = self.viewport_order(row);
        let logical = crate::bidi::logical_for_visual(order.as_deref(), col);
        (logical, order.is_some_and(|o| o.rtl.get(logical).copied().unwrap_or(false)))
    }

    /// The visual pieces the logical columns `cols` of viewport row `row` are drawn in.
    pub fn visual_runs(&self, row: usize, cols: std::ops::Range<usize>) -> Vec<std::ops::Range<usize>> {
        match self.viewport_order(row) {
            Some(o) => crate::bidi::visual_spans(&o, cols),
            None if cols.is_empty() => Vec::new(),
            None => vec![cols],
        }
    }

    /// A character drag on a row with a display order is VISUAL, as iTerm2's
    /// (`PTYMouseHandler.m:393-402`, `iTermSelection.m:409`): the selection is the cells the
    /// pointer swept on screen, copied in logical order. `a` and `b` are the press and the
    /// pointer as (grid line, visual column, right half of that visual cell). The selection
    /// takes the logical runs those cells show; false when no swept row has an order (the
    /// logical selection then does the same job) or there is no selection or nothing swept.
    pub fn drag_visual_selection(&mut self, a: (i32, usize, bool), b: (i32, usize, bool)) -> bool {
        use alacritty_terminal::index::Point;
        // A boundary on the visual axis: before a cell, or after it for its right half.
        let bound = |p: (i32, usize, bool)| (p.0, p.1 + p.2 as usize);
        let (mut lo, mut hi) = (bound(a), bound(b));
        if lo > hi {
            std::mem::swap(&mut lo, &mut hi);
        }
        let cols = self.term.columns();
        let orders: Vec<_> = (lo.0..=hi.0).map(|line| self.row_order(line).filter(|o| o.lut.len() <= cols)).collect();
        if orders.iter().all(|o| o.is_none()) {
            return false;
        }
        // `extendPastNulls` (`iTermSelection.m:887-904`): on left-to-right lines the trailing
        // blanks are on the right in both orders, so a drag into them goes to the width and one
        // from them starts at the text's end; a right-to-left endpoint line is left alone.
        let ltr = |o: &Option<std::sync::Arc<crate::bidi::Order>>| o.as_ref().is_none_or(|o| !o.paragraph_rtl);
        if lo != hi && ltr(&orders[0]) && ltr(&orders[orders.len() - 1]) {
            lo.1 = lo.1.min(self.blank_start(lo.0));
            if hi.1 > self.blank_start(hi.0) {
                hi.1 = cols;
            }
        }
        let mut runs = Vec::new();
        for (i, line) in (lo.0..=hi.0).enumerate() {
            let from = if line == lo.0 { lo.1 } else { 0 };
            let to = if line == hi.0 { hi.1 } else { cols };
            let mut logical: Vec<usize> = (from..to.min(cols)).map(|v| crate::bidi::logical_for_visual(orders[i].as_deref(), v)).collect();
            logical.sort_unstable();
            let mut k = 0;
            while k < logical.len() {
                let mut e = k;
                while e + 1 < logical.len() && logical[e + 1] == logical[e] + 1 {
                    e += 1;
                }
                runs.push((Point::new(Line(line), Column(logical[k])), Point::new(Line(line), Column(logical[e]))));
                k = e + 1;
            }
        }
        let Some(sel) = self.term.selection.as_mut().filter(|s| s.ty == alacritty_terminal::selection::SelectionType::Simple) else { return false };
        if runs.is_empty() {
            return false;
        }
        sel.set_visual(runs);
        true
    }

    /// Where the drag in progress began, as `drag_visual_selection` takes it; the selection
    /// carries it, so output scrolling the grid moves it with the content.
    pub fn visual_anchor(&self) -> Option<(i32, usize, bool)> {
        self.term.selection.as_ref().and_then(|s| s.visual_anchor())
    }

    /// Whether a visual (bidi) selection reads the whole lines `a.line..=b.line` from `a`:
    /// Replace Selection refuses runs that skip cells inside their lines, since it rewrites
    /// the lines. True when the selection is not visual.
    pub fn visual_selection_is_whole_lines(&self, a: alacritty_terminal::index::Point, b: alacritty_terminal::index::Point) -> bool {
        use alacritty_terminal::index::{Column, Point};
        if self.term.selection.as_ref().is_none_or(|s| s.runs.is_empty()) {
            return true;
        }
        let text = self.term.bounds_to_string(a, Point::new(b.line, Column(self.term.columns() - 1)));
        self.term.selection_to_string().as_deref().map(str::trim_end) == Some(text.trim_end())
    }

    /// `drag_visual_selection` from the stored anchor to the pointer at `b`.
    pub fn drag_visual_to(&mut self, b: (i32, usize, bool)) -> bool {
        match self.visual_anchor() {
            Some(a) => self.drag_visual_selection(a, b),
            None => false,
        }
    }

    pub fn set_look(&mut self, look: Look) {
        // A new profile default for CSI u applies unless the menu chose otherwise.
        if self.keys.csi_u == self.keys.profile_csi_u {
            self.keys.csi_u = look.csi_u;
        }
        self.keys.profile_csi_u = look.csi_u;
        self.term.set_alt_scrollback(look.alt_scrollback);
        self.term.set_options(config(look));
        self.term.set_cursor_blink_change(look.blink_change);
        self.blink_allowed = look.blink_allowed;
        self.profile_unicode = look.unicode_version;
        self.normalization = look.normalization;
        self.look = look;
        self.push_width_rule();
    }

    /// Hands the `Term` the width rule for the profile's settings, the Advanced rules and the
    /// session's Unicode version. Runs on every change of any of them; cells already written
    /// keep their widths, as in iTerm2.
    pub(crate) fn push_width_rule(&mut self) {
        self.term.width_rule = Some(width_rule(&self.look, &self.rules, self.unicode.version));
    }

    /// The profile's Unicode version, from a profile edit (`screen_follows_profile`).
    pub fn set_profile_unicode(&mut self, version: u8) {
        self.profile_unicode = version;
        self.look.unicode_version = version;
        self.push_width_rule();
    }

    /// The cells `text` takes under this screen's width rule (the profile's Ambiguous Double
    /// Width, Unicode version and the Advanced switches), as the grid draws it.
    pub(crate) fn text_width(&self, text: &str) -> usize {
        match &self.term.width_rule {
            Some(rule) => text.chars().map(|c| (rule.width)(c, rule).unwrap_or(0)).sum(),
            None => unicode_width::UnicodeWidthStr::width(text),
        }
    }

    /// Whether the profile makes ambiguous-width characters two cells.
    pub fn ambiguous_wide(&self) -> bool {
        self.look.ambiguous_wide
    }

    /// Starts tmux's count for a pane just restored, loaded at `tmux_size` if tmux said it.
    pub fn track_tmux_scrolled(&mut self, from: &crate::tmux_state::Scrolled, tmux_size: Option<(u32, u32)>) {
        if self.tmux_scrolled.is_none() {
            return;
        }
        let loaded = (self.term.columns() as u16, self.term.screen_lines() as u16);
        let at_tmux_size = tmux_size == Some((u32::from(loaded.0), u32::from(loaded.1)));
        let mut t = crate::tmux_scrolled::Tracker::from_attach(from.history_scrolled, at_tmux_size, from.alt, loaded);
        t.scroll_on_clear = from.scroll_on_clear.unwrap_or(true);
        t.start_at(self.term.primary_grid().scrolled_off());
        self.tmux_scrolled = Some(t);
        self.term.tmux_counts = Some(crate::tmux_scrolled::counter(from.version));
        // The restore's own clears are not the program's.
        self.term.tmux_clears.clear();
    }

    /// Takes the clears the terminal listed since the last call.
    fn take_tmux_clears(&mut self) {
        if self.term.tmux_clears.is_empty() {
            return;
        }
        let clears = std::mem::take(&mut self.term.tmux_clears);
        let Some(t) = &mut self.tmux_scrolled else { return };
        for clear in clears {
            match clear {
                TmuxClear::Screen { before, after, written } => {
                    t.catch_up(before);
                    t.on_clear(written);
                    t.start_at(after);
                }
                TmuxClear::History { top } => {
                    t.on_history_cleared();
                    t.start_at(top);
                }
            }
        }
    }

    /// The count as of now; None when unknown or not a tmux pane.
    #[cfg(test)]
    pub(crate) fn tmux_scrolled_count(&mut self) -> Option<u64> {
        self.take_tmux_clears();
        let top = self.term.primary_grid().scrolled_off();
        let t = self.tmux_scrolled.as_mut()?;
        if !self.term.mode().contains(TermMode::ALT_SCREEN) {
            t.catch_up(top);
        }
        t.known
    }

    /// Before the grid resizes: tmux's count goes through the resize, and the grid pulls only
    /// the rows tmux would.
    fn tmux_before_resize(&mut self, cols: usize, rows: usize) {
        use alacritty_terminal::term::cell::Flags;
        self.take_tmux_clears();
        let alt = self.term.mode().contains(TermMode::ALT_SCREEN);
        let (old_cols, old_rows) = (self.term.columns(), self.term.screen_lines());
        let Some(t) = &mut self.tmux_scrolled else { return };
        if (old_cols, old_rows) == (cols, rows) {
            return;
        }
        // tmux resizes its main screen when the alternate one is left (iTerm2 forgets too).
        if alt {
            t.forget();
            return;
        }
        let grid = self.term.grid();
        t.catch_up(grid.scrolled_off());
        let cap = t.cap_for_grow().filter(|_| rows > old_rows);
        let history = grid.history_size();
        let row = |i: usize| {
            let line = i as i64 - history as i64;
            (line < old_rows as i64).then(|| {
                let row = &grid[Line(line as i32)];
                let wrapped = row[Column(old_cols - 1)].flags.contains(Flags::WRAPLINE);
                let used = if wrapped { old_cols } else { (0..old_cols).rposition(|c| !row[Column(c)].is_unoccupied()).map_or(0, |c| c + 1) };
                crate::tmux_scrolled::Row { used, wrapped }
            })
        };
        let cursor_row = grid.cursor.point.line.0.max(0) as usize;
        t.on_resize((old_cols as u16, old_rows as u16), (cols as u16, rows as u16), crate::tmux_scrolled::Reflow { cursor_row, history, row: &row });
        self.term.set_pull_cap(cap.map(|c| c.min(rows as u64) as usize));
    }

    fn tmux_after_resize(&mut self) {
        let Some(t) = &mut self.tmux_scrolled else { return };
        if self.term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        self.term.set_pull_cap(None);
        let grid = self.term.grid();
        t.start_at(grid.scrolled_off());
        t.clamp(grid.history_size());
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.bump_ticks();
        let unanchored_prompt = self.unanchored_prompt_flow();
        // ConPTY adds rows below its cursor and pulls no scrollback down; the grid must do the
        // same or its prompt sits on another row than the one ConPTY addresses.
        self.term.set_grow_keeps_rows(self.pty_backed);
        self.cut_bar_tail(cols);
        let alt_before = self.alt_screen();
        let old_cols = self.term.columns();
        self.tmux_before_resize(cols, rows);
        self.term.resize(GridSize { cols, rows });
        self.tmux_after_resize();
        let reflow_delta = self.term.last_reflow_delta;
        self.kitty_resize(alt_before, old_cols != cols, reflow_delta);
        self.place_unanchored_prompt(unanchored_prompt);
        self.note_own_vars();
        self.restore_fit_after_resize(cols, rows);
        // The watched pane moved: any output counts again.
        self.term.print_watch = None;
        // A selection of blank cells only is nothing to copy (754761537).
        if self.selection_holds_only_nulls() {
            self.clear_selection();
        }
        self.sync_selection();
        // Reflow moved rows: triggers go on from the cursor.
        self.triggers_from_cursor();
        self.composer_rows_moved();
    }

    /// Arms the restore fit for a screen that was just fed restored contents (see `RestoreFit`).
    pub(crate) fn arm_restore_fit(&mut self) {
        let g = self.term.grid();
        let abs_line = g.history_size() as i64 + i64::from(g.cursor.point.line.0);
        self.restore_fit = Some(RestoreFit { abs_line, line: g.cursor.point.line.0, rows: g.screen_lines(), cols: g.columns(), slide: true, region: None, region_sets: self.term.scroll_region_sets, until: std::time::Instant::now() + RESTORE_FIT_WINDOW });
    }

    /// Asks for the saved scroll region to come back when the screen is `size` (columns, rows)
    /// again: the running program set it, and every resize since the restore reset it (iTerm2
    /// e33fa985a). A restored session that is not reattached to its program never calls this.
    pub fn restore_scroll_region(&mut self, region: (usize, usize), size: (usize, usize)) {
        let until = std::time::Instant::now() + RESTORE_FIT_WINDOW;
        let region_sets = self.term.scroll_region_sets;
        let fit = self.restore_fit.get_or_insert(RestoreFit { abs_line: 0, line: 0, rows: size.1, cols: size.0, slide: false, region: None, region_sets, until });
        fit.region = Some(region);
        let (cols, rows) = (self.term.columns(), self.term.screen_lines());
        self.restore_fit_after_resize(cols, rows);
    }

    /// After a resize while a restore waits for its fit: if only a resize slide moved the content
    /// (the cursor's line counted from the top of the history is where it was, and the screen is
    /// not taller than the saved one), the screen goes back up by the slide so the content is on
    /// the rows it had when it was saved (iTerm2 9db0ed4b7). Then the saved scroll region comes
    /// back if the screen is the saved size and no program set a region since (e33fa985a).
    fn restore_fit_after_resize(&mut self, cols: usize, rows: usize) {
        let Some(mut fit) = self.restore_fit.take() else { return };
        if std::time::Instant::now() >= fit.until {
            return;
        }
        let alternate = self.term.mode().contains(TermMode::ALT_SCREEN);
        let g = self.term.grid();
        let abs = g.history_size() as i64 + i64::from(g.cursor.point.line.0);
        if fit.slide {
            if alternate || abs != fit.abs_line {
                // Output arrived, or lines were rewrapped: not a slide, so leave it.
                fit.slide = false;
            } else if rows <= fit.rows && g.cursor.point.line.0 > fit.line {
                let by = (g.cursor.point.line.0 - fit.line) as usize;
                self.term.slide_screen_up(by);
            }
        }
        if let Some((top, bottom)) = fit.region
            && !alternate
        {
            if self.term.scroll_region_sets != fit.region_sets {
                // A program set one since the restore: its own stands.
                fit.region = None;
            } else if (cols, rows) == (fit.cols, fit.rows) {
                self.term.restore_scroll_region(top, bottom);
                fit.region = None;
            }
        }
        if fit.slide || fit.region.is_some() {
            self.restore_fit = Some(fit);
        }
    }

    /// Whether the live selection covers nothing but blank default cells (iTerm2's nulls: no
    /// character, no color, no image). Spaces a program typed on the default background count as
    /// nulls too, because the grid cannot tell them apart. A selection too big to read in one look counts as
    /// holding something, so a resize never scans a whole scrollback.
    fn selection_holds_only_nulls(&self) -> bool {
        use alacritty_terminal::term::cell::Flags;
        const LOOK: usize = 200_000;
        let Some(range) = self.term.selection.as_ref().and_then(|s| s.to_range(&self.term)) else { return false };
        let grid = self.term.grid();
        let cols = grid.columns();
        let (top, bottom) = (-(grid.history_size() as i32), grid.screen_lines() as i32 - 1);
        let (a, b) = (range.start.line.0.max(top), range.end.line.0.min(bottom));
        let (left, right) = (range.start.column.0.min(range.end.column.0), range.start.column.0.max(range.end.column.0));
        let mut seen = 0;
        for l in a..=b {
            let (from, to) = if range.is_block {
                (left, right)
            } else {
                (if l == range.start.line.0 { range.start.column.0 } else { 0 }, if l == range.end.line.0 { range.end.column.0 } else { cols - 1 })
            };
            seen += to.saturating_sub(from) + 1;
            if seen > LOOK {
                return false;
            }
            for c in from..=to.min(cols - 1) {
                let cell = &grid[Line(l)][Column(c)];
                let null = matches!(cell.c, ' ' | '\0')
                    && cell.zerowidth().is_none()
                    && cell.image().is_none()
                    && cell.bg == Cell::default().bg
                    && (cell.flags - Flags::WRAPLINE - Flags::OCCUPIED).is_empty();
                if !null {
                    return false;
                }
            }
        }
        true
    }

    /// Before the grid narrows to `cols`: the restored-session banner bar, made at the width the
    /// pane had then, loses its blank fill past the new width. Left in, reflow wraps the empty
    /// fill onto a row of its own, a gray block under the bar. Only that row: a program's own
    /// colored rows keep their tails.
    fn cut_bar_tail(&mut self, cols: usize) {
        use alacritty_terminal::vte::ansi::{Color, NamedColor};
        let old = self.term.columns();
        let Some((number, text)) = self.restored_bar.clone() else { return };
        if cols == 0 || cols >= old {
            return;
        }
        let grid = self.edit_grid();
        let line = number - grid.scrolled_off() as i64;
        if line < -(grid.history_size() as i64) || line >= grid.screen_lines() as i64 {
            return;
        }
        let row = &mut grid[Line(line as i32)];
        let bg = row[Column(old - 1)].bg;
        let shown: String = (0..old).map(|c| row[Column(c)].c).collect();
        // A program wrote over the bar: its row is the program's from now on, whatever it draws.
        if !shown.starts_with(text.as_str()) {
            self.restored_bar = None;
            return;
        }
        if bg == Color::Named(NamedColor::Background) || !(cols..old).all(|c| row[Column(c)].c == ' ' && row[Column(c)].bg == bg) {
            return;
        }
        for c in cols..old {
            row[Column(c)] = Cell::default();
        }
    }

    pub fn term(&self) -> &Term<Listener> {
        &self.term
    }

    pub fn term_mut(&mut self) -> &mut Term<Listener> {
        self.bump_ticks();
        // A write outside the parser is not in alacritty's damage.
        self.render_dirty.full = true;
        self.replay_unsure = true;
        &mut self.term
    }

    /// Replaces the live selection (None clears it) made in `mode`. The column window, the
    /// word or line a drag snaps around and the extra selections start over.
    pub fn set_selection(&mut self, sel: Option<alacritty_terminal::selection::Selection>, mode: crate::seltext::Mode) {
        self.sel = crate::seltext::State { live_mode: mode, epoch: self.epoch(), ..Default::default() };
        self.term_mut().selection = sel;
    }

    pub fn clear_selection(&mut self) {
        self.set_selection(None, crate::seltext::Mode::Character);
    }

    /// Reshapes the live selection a drag is extending, keeping its mode, window and anchor.
    pub fn reshape_selection(&mut self, sel: alacritty_terminal::selection::Selection) {
        self.sel.connected = false;
        self.sel.unselected.clear();
        self.term_mut().selection = Some(sel);
        self.extend_live_past_blanks();
    }

    /// `extendPastNulls` (`iTermSelection.m:887-904`): once the live selection covers a cell, an
    /// end in its line's trailing blanks moves to the width and a start in them back to the
    /// text's end (`absRangeByExtendingRangePastNulls:`, either way round). A box and a visual
    /// (bidi) selection are left alone; a right-to-left row counts as full (`text_length`).
    pub fn extend_live_past_blanks(&mut self) {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::SelectionType;
        if self.sel.live_mode == crate::seltext::Mode::Box || self.live_is_empty() {
            return;
        }
        let Some(sel) = self.term.selection.as_ref().filter(|s| s.ty == SelectionType::Simple && s.runs.is_empty()) else { return };
        let [a, b] = sel.anchors();
        let (history, width) = (self.term.grid().history_size() as i64, self.term.columns());
        // An anchor as iTerm2 counts it: the edge between two cells.
        let edge = |(p, side): (Point, Side)| (p.line.0, p.column.0 + usize::from(side == Side::Right));
        let (ea, eb) = (edge(a), edge(b));
        let flipped = eb < ea;
        let (first, last) = if flipped { (eb, ea) } else { (ea, eb) };
        let len = |line: i32| self.text_length(i64::from(line) + history).max(0) as usize;
        let first = (first.0, first.1.min(len(first.0)));
        let last = if last.1 > len(last.0) { (last.0, width) } else { last };
        let starts = |(line, x): (i32, usize)| if x < width { (Point::new(Line(line), Column(x)), Side::Left) } else { (Point::new(Line(line), Column(width - 1)), Side::Right) };
        let ends = |(line, x): (i32, usize)| if x > 0 { (Point::new(Line(line), Column(x - 1)), Side::Right) } else { (Point::new(Line(line), Column(0)), Side::Left) };
        let anchors = if flipped { [ends(last), starts(first)] } else { [starts(first), ends(last)] };
        if anchors != [a, b]
            && let Some(sel) = self.term_mut().selection.as_mut()
        {
            sel.set_anchors(anchors);
        }
    }

    /// Where screen line `line`'s trailing blanks begin, in logical columns, whatever its order
    /// (a trailing wide character keeps its second cell).
    fn blank_start(&self, line: i32) -> usize {
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::term::cell::{Flags, LineLength};
        let grid = self.term.grid();
        if line < -(grid.history_size() as i32) || line >= grid.screen_lines() as i32 {
            return grid.columns();
        }
        let cells = &grid[Line(line)];
        let mut len = cells.line_length().0;
        if len < grid.columns() && cells[Column(len)].flags.contains(Flags::WIDE_CHAR_SPACER) {
            len += 1;
        }
        len
    }

    /// The columns of buffer row `row` before its trailing blanks. A right-to-left row and one
    /// past the buffer count as full. A typed space and a never-written cell look alike here, so
    /// typed trailing spaces count as blanks too (iTerm2 keeps them).
    pub fn text_length(&self, row: i64) -> i32 {
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::term::cell::{Flags, LineLength};
        let grid = self.term.grid();
        let line = row - grid.history_size() as i64;
        if line >= grid.screen_lines() as i64 || self.row_order(line as i32).is_some() {
            return grid.columns() as i32;
        }
        let cells = &grid[Line(line as i32)];
        let mut len = cells.line_length().0;
        // A wide character's second cell holds a space but is part of the text.
        if len < grid.columns() && cells[Column(len)].flags.contains(Flags::WIDE_CHAR_SPACER) {
            len += 1;
        }
        len as i32
    }

    /// Moves the live selection's end; false with no live selection.
    pub fn update_selection(&mut self, point: alacritty_terminal::index::Point, side: alacritty_terminal::index::Side) -> bool {
        self.sel.connected = false;
        self.sel.unselected.clear();
        let live = self.term_mut().selection.as_mut().map(|sel| sel.update(point, side)).is_some();
        self.extend_live_past_blanks();
        live
    }

    /// What numbered extra selections depend on (B2).
    pub fn epoch(&self) -> crate::seltext::Epoch {
        use alacritty_terminal::grid::Dimensions;
        crate::seltext::Epoch { columns: self.term.columns(), lines: self.term.screen_lines(), resets: self.term.resets, history_clears: self.term.history_clears, splices: self.splices_taken, alt: self.alt_screen() }
    }

    /// Output may have taken the live selection away or moved the rows under the extras: with
    /// no live selection the extras and the window go; with a changed epoch (a resize, a reset,
    /// rows spliced into the history, the other screen) the extras go. A full history dropping
    /// its oldest line needs nothing: extras are numbered lines, read back against `dropped`.
    pub fn sync_selection(&mut self) {
        if self.term.selection.is_none() {
            if self.sel.extras.is_empty() && self.sel.window.is_none() && self.sel.unselected.is_empty() {
                return;
            }
            self.sel = crate::seltext::State { live_mode: self.sel.live_mode, epoch: self.epoch(), ..Default::default() };
        } else if self.sel.epoch != self.epoch() {
            self.sel.extras.clear();
            self.sel.unselected.clear();
            self.sel.epoch = self.epoch();
        }
    }

    /// Adds a selection beside the live one; `sub`'s rows are buffer rows now.
    pub fn push_extra(&mut self, mut sub: crate::seltext::Sub) {
        let dropped = self.term.grid().dropped() as usize;
        sub.start.row += dropped;
        sub.end.row += dropped;
        self.sel.epoch = self.epoch();
        self.sel.extras.push(sub);
    }

    /// The selections a Win-press keeps beside the one it starts (B11: they join at the press,
    /// never at the release): every selection now, as buffer rows; none for a plain press.
    ///
    /// `multi` is a second or third press of a multi-click: iTerm2 resumes there, removing the
    /// previous click's word or line selection before the new one (`iTermSelection.m:391-394`),
    /// so a Win+triple-click replaces the Win+double-click's word instead of cutting it out.
    pub fn carried_subs(&self, append: bool, multi: bool) -> Vec<crate::seltext::Sub> {
        use crate::seltext::Mode;
        if !append {
            return Vec::new();
        }
        let mut subs = self.subs();
        if multi && !self.live_is_empty() && matches!(self.sel.live_mode, Mode::Word | Mode::Line | Mode::WholeLine | Mode::Smart) {
            subs.pop();
        }
        subs
    }

    /// Puts `subs` (buffer rows now) beside the live selection a press just made.
    pub fn carry_subs(&mut self, subs: Vec<crate::seltext::Sub>) {
        for s in subs {
            self.push_extra(s);
        }
    }

    /// Whether the live selection covers no cell (a press with no drag).
    pub fn live_is_empty(&self) -> bool {
        self.term.selection.as_ref().is_none_or(|s| s.runs.is_empty() && s.to_range(&self.term).is_none())
    }

    /// The extras alone, as buffer rows (the live selection is alacritty's).
    pub fn extra_subs(&self) -> Vec<crate::seltext::Sub> {
        use crate::find::Pos;
        let dropped = self.term.grid().dropped() as usize;
        self.sel
            .extras
            .iter()
            .filter(|e| e.end.row >= dropped)
            .map(|e| {
                let mut e = e.clone();
                if e.start.row < dropped {
                    e.start = Pos { row: 0, col: 0 };
                } else {
                    e.start.row -= dropped;
                }
                e.end.row -= dropped;
                e
            })
            .collect()
    }

    /// Makes `subs` the selection: the last is alacritty's live one, the rest extras. True when
    /// more than `MAX_SUBS` were given and the rest dropped.
    pub fn set_subs(&mut self, mut subs: Vec<crate::seltext::Sub>) -> bool {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let capped = subs.len() > crate::seltext::MAX_SUBS;
        subs.truncate(crate::seltext::MAX_SUBS);
        // Rows and columns come from a client (the API): keep every sub inside the buffer, so a
        // copy or a draw never walks a range of 10^12 rows, and drop one that starts past it.
        let last_row = (self.term.grid().history_size() + self.term.grid().screen_lines()).saturating_sub(1);
        let last_col = self.term.columns().saturating_sub(1);
        subs.retain_mut(|sub| {
            if sub.start.row > last_row {
                return false;
            }
            sub.end.row = sub.end.row.min(last_row);
            sub.start.col = sub.start.col.min(last_col);
            sub.end.col = sub.end.col.min(last_col);
            if let Some((lo, hi)) = sub.window {
                sub.window = Some((lo.min(last_col), hi.min(last_col)));
            }
            true
        });
        let Some(last) = subs.pop() else {
            self.clear_selection();
            return false;
        };
        let history = self.term.grid().history_size() as i32;
        let point = |p: crate::find::Pos| Point::new(Line(p.row as i32 - history), Column(p.col));
        let ty = if last.mode == crate::seltext::Mode::Box { SelectionType::Block } else { SelectionType::Simple };
        let mut sel = Selection::new(ty, point(last.start), Side::Left);
        sel.update(point(last.end), Side::Right);
        self.set_selection(Some(sel), last.mode);
        self.sel.window = last.window;
        self.sel.connected = last.connected;
        self.carry_subs(subs);
        capped
    }

    /// Every selection as buffer rows: the extras (read back against the lines dropped since
    /// they were made; one that straddles the oldest kept line is clipped to it, one wholly
    /// above is gone), then the live one. A visual (bidi) live selection is one sub per run
    /// (`seltext::merge_runs`).
    pub fn subs(&self) -> Vec<crate::seltext::Sub> {
        use crate::find::Pos;
        let history = self.term.grid().history_size();
        let mut out = self.extra_subs();
        let Some(sel) = self.term.selection.as_ref() else { return out };
        if !sel.runs.is_empty() {
            let top = self.term.topmost_line().0;
            let runs: Vec<((i64, i32), (i64, i32))> =
                sel.runs.iter().filter(|(a, _)| a.line.0 >= top).map(|(a, b)| ((i64::from(a.line.0) + history as i64, a.column.0 as i32), (i64::from(b.line.0) + history as i64, b.column.0 as i32))).collect();
            for (a, b, connected) in crate::seltext::merge_runs(&runs, self.term.columns() as i32) {
                out.push(crate::seltext::Sub {
                    start: Pos { row: a.0 as usize, col: a.1 as usize },
                    end: Pos { row: b.0 as usize, col: b.1 as usize },
                    mode: crate::seltext::Mode::Character,
                    window: None,
                    connected,
                });
            }
        } else if let Some(r) = sel.to_range(&self.term) {
            let mut live = crate::seltext::from_range(&r, history, self.sel.live_mode, self.sel.window);
            live.connected = self.sel.connected;
            out.push(live);
        }
        out
    }

    /// Instant Replay's frame (`TV:2876-2917`, `S:683-699`): None when nothing changed since
    /// the last capture (`TV:2910-2917` saves only when something is dirty). Dirty lines are
    /// alacritty's damage, which only this reads and resets (reset either way). Full damage,
    /// or a view scrolled back, leaves no line clean (iTerm2's scrolled case), but gives no
    /// frame when the size, the cursor and every row are as last captured (alacritty reports
    /// full damage on every read in insert mode). The cursor's old and new lines are dirty
    /// when it moved.
    pub fn replay_capture(&mut self) -> Option<Capture> {
        let (lines, cols) = (self.term.screen_lines(), self.term.columns());
        let point = self.term.grid().cursor.point;
        let cursor = (point.column.0, (point.line.0.max(0) as usize).min(lines.saturating_sub(1)));
        let scrolled = self.term.grid().display_offset() > 0;
        self.drain_damage();
        let seen = std::mem::take(&mut self.replay_dirty);
        let unsure = std::mem::take(&mut self.replay_unsure);
        let damaged = (!seen.full && seen.rows.len() == lines).then_some(seen.rows);
        let same_size = self.replay_rows.len() == lines && self.replay_rows.first().is_some_and(|r| r.len() == cols);
        let moved = self.replay_cursor != Some(cursor);
        let grid = self.term.grid();
        let same = |y: usize| grid[Line(y as i32)] == self.replay_rows[y];
        let clean: Vec<bool> = match damaged {
            // After a write outside the parser (a selection change, a raw grid edit) every
            // undamaged line is compared, as 1.1.9 always did.
            Some(mut d) if !scrolled && same_size && unsure => {
                if !moved {
                    d[cursor.1] = false;
                    if !d.iter().any(|x| *x) && same(cursor.1) {
                        return None;
                    }
                }
                (0..lines).map(|y| !d[y] && same(y)).collect()
            }
            Some(mut d) if !scrolled && same_size => {
                // alacritty damages the cursor's cell on every read; iTerm2 marks the cursor
                // line only when the cursor moved, else when the line itself changed.
                // Only the parser wrote: a line alacritty did not damage is as captured, so
                // only the cursor's line is compared.
                if !moved {
                    d[cursor.1] = !same(cursor.1);
                    if !d.iter().any(|x| *x) {
                        return None;
                    }
                }
                d.iter().map(|x| !x).collect()
            }
            _ => {
                if same_size && !moved && (0..lines).all(same) {
                    return None;
                }
                vec![false; lines]
            }
        };
        let rows: Vec<Row<Cell>> = (0..lines).map(|y| grid[Line(y as i32)].clone()).collect();
        if same_size {
            // Clean lines already equal the copy.
            for y in (0..lines).filter(|y| !clean[*y]) {
                self.replay_rows[y].clone_from(&rows[y]);
            }
        } else {
            self.replay_rows.clone_from(&rows);
        }
        self.replay_cursor = Some(cursor);
        Some(Capture { rows, clean, cursor })
    }

    /// Instant Replay without room for a frame: the damage is read and dropped, nothing is
    /// copied or compared.
    pub fn replay_discard(&mut self) {
        self.drain_damage();
        self.replay_dirty = DirtyRows::default();
        self.replay_unsure = false;
    }

    /// Moves alacritty's damage into both readers' copies and resets alacritty's.
    fn drain_damage(&mut self) {
        let lines = self.term.screen_lines();
        for d in [&mut self.replay_dirty, &mut self.render_dirty] {
            if d.rows.len() != lines {
                d.rows = vec![false; lines];
            }
        }
        match self.term.damage() {
            TermDamage::Full => {
                self.replay_dirty.full = true;
                self.render_dirty.full = true;
            }
            TermDamage::Partial(it) => {
                for l in it {
                    for d in [&mut self.replay_dirty, &mut self.render_dirty] {
                        if let Some(x) = d.rows.get_mut(l.line) {
                            *x = true;
                        }
                    }
                }
            }
        }
        self.term.reset_damage();
    }

    /// The shown screen's grid, for a write outside the parser. alacritty's damage never sees
    /// it, so the renderer looks at every row again. Every Termurion grid write comes here or
    /// through `term_mut` (`raw_grid_writes_mark_the_rows`).
    pub(crate) fn edit_grid(&mut self) -> &mut alacritty_terminal::grid::Grid<Cell> {
        self.render_dirty.full = true;
        self.replay_unsure = true;
        self.term.grid_mut()
    }

    /// `edit_grid` for the main screen's grid, also while a full-screen app has the other one.
    pub(crate) fn edit_primary_grid(&mut self) -> &mut alacritty_terminal::grid::Grid<Cell> {
        self.render_dirty.full = true;
        self.replay_unsure = true;
        self.term.primary_grid_mut()
    }

    /// Which screen the renderer's kept rows belong to.
    pub fn render_id(&self) -> u64 {
        self.render_id
    }

    /// What the renderer must look at again since its last take. Full on the first take, after
    /// a resize or a scroll of the view, after a write outside the parser, and when alacritty
    /// says everything changed.
    pub fn take_render_damage(&mut self) -> RowDamage {
        self.drain_damage();
        let now = (self.term.screen_lines(), self.term.columns(), self.term.grid().display_offset());
        let moved = self.render_seen != Some(now);
        self.render_seen = Some(now);
        let seen = std::mem::take(&mut self.render_dirty);
        if seen.full || moved || seen.rows.len() != now.0 {
            return RowDamage::Full;
        }
        RowDamage::Rows(seen.rows)
    }

    pub fn set_cell_px(&mut self, w: u16, h: u16) {
        if self.cell_px != (w, h) {
            self.cell_px = (w, h);
            if w > 0 && h > 0 {
                self.kitty.recompute_cell_px((w, h));
                self.alt_kitty.recompute_cell_px((w, h));
                self.bump_ticks();
            }
        }
    }

    /// Set Title (a trigger), or a title another session of the window set: the session's
    /// title. It asks nothing of the window.
    pub fn set_title(&mut self, title: Option<String>) {
        self.title = title;
    }

    /// A drop may be reported to the program: it registered and the screen is trusted (B7).
    pub fn dnd_accepting(&self) -> bool {
        self.trusted && self.dnd.accepting()
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// After Enter, only characters printed in these visible rows and columns (top, bottom,
    /// first, last) count as the program's output (`watched_output`); None counts all of them.
    pub fn watch_output(&mut self, rows_cols: Option<(usize, usize, usize, usize)>) {
        let offset = self.term.grid().display_offset() as i32;
        self.term.print_watch = rows_cols.map(|(t, b, l, r)| (t as i32 - offset, b as i32 - offset, l, r));
        self.term.watch_hit = false;
    }

    /// Whether the output since the last call printed in the watched cells (always, unwatched).
    pub fn watched_output(&mut self) -> bool {
        std::mem::take(&mut self.term.watch_hit) || self.term.print_watch.is_none()
    }

    /// The user sent keys: the next printed character shows where they went (`echo_at`).
    pub fn note_typed(&mut self) {
        self.term.echo_armed = true;
        // Whatever this starts (ssh, say) can make the next OSC 7 come from another machine.
        self.set_osc7_window(false);
    }

    /// What the menu bar reads from this screen and output can change. Cheap on purpose: it
    /// runs twice per read, so lists are counted or hashed, never copied.
    pub fn menu_facts(&self) -> MenuFacts {
        use std::hash::{Hash, Hasher};
        let mode = self.term.mode();
        let mut modes = 0u8;
        for (i, (.., flag)) in crate::marks::TOGGLES.iter().enumerate() {
            if mode.intersects(*flag) {
                modes |= 1 << i;
            }
        }
        let mut place = std::collections::hash_map::DefaultHasher::new();
        self.title.hash(&mut place);
        self.shell().cwd.hash(&mut place);
        self.shell().host.hash(&mut place);
        self.shell().user.hash(&mut place);
        MenuFacts {
            modes,
            keyboard: self.keyboard(),
            level: self.level(),
            literal: self.keys.literal,
            place: place.finish(),
            marks: (self.marks.records.len(), self.marks.serial(), self.marks.last_command, self.marks.alert_next),
            notes: self.notes.by_id.len(),
            downloads: (self.downloads.len(), self.file_aborted),
            queued: (self.requests.len(), self.pending.any()),
        }
    }

    /// Moves when `feed` changed a `menu_facts` value, never otherwise.
    pub fn menu_epoch(&self) -> u64 {
        self.menu_epoch
    }

    /// `Scanner::open_report` of this screen's output.
    pub fn open_report(&self) -> Vec<u8> {
        self.osc.open_report()
    }

    /// Feeds app output. Returns the bytes the terminal must send back, such as
    /// answers to device, color, and size queries. An app that gets no answer may hang.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.anim_meter.start_hold();
        if self.work_held() {
            // Behind what waits. A feed that goes on without `resume_work` cannot grow it
            // past the limit for held output: it is all run first.
            if self.anim_backlog.len() + bytes.len() <= self.limits.held {
                self.anim_backlog.extend_from_slice(bytes);
                crate::anim_refresh::note_backlog();
                return Vec::new();
            }
            let mut reply = Vec::new();
            while self.work_held() {
                reply.extend(self.resume_work());
            }
            reply.extend(self.feed(bytes));
            return reply;
        }
        self.feed_held(bytes)
    }

    /// `feed` within the current hold.
    pub(crate) fn feed_held(&mut self, bytes: &[u8]) -> Vec<u8> {
        let before = self.menu_facts();
        let alternate = self.term.mode().contains(TermMode::ALT_SCREEN);
        let reply = self.feed_timed(bytes);
        if self.menu_facts() != before {
            self.menu_epoch = self.menu_epoch.wrapping_add(1);
        }
        if self.term.mode().contains(TermMode::ALT_SCREEN) != alternate {
            self.note_own_vars();
        }
        reply
    }

    fn feed_timed(&mut self, bytes: &[u8]) -> Vec<u8> {
        if !self.scans_lines() || self.triggers.busy {
            return self.feed_untimed(bytes);
        }
        // The time the output took against the time its triggers took (the slow-triggers offer).
        let started = std::time::Instant::now();
        let before = self.triggers.slow.trig_total;
        let reply = self.feed_untimed(bytes);
        let now = std::time::Instant::now();
        let in_triggers = self.triggers.slow.trig_total.saturating_sub(before);
        let enabled = self.term.mode().contains(alacritty_terminal::term::TermMode::ALT_SCREEN) && self.triggers.prefs.interactive;
        if self.triggers.slow.record(now, now.saturating_duration_since(started).saturating_sub(in_triggers), in_triggers, enabled) {
            self.requests.push(Request::Trigger(crate::trigger_eval::TriggerRequest::SlowOffer { stats: self.trigger_stats() }));
        }
        reply
    }

    fn feed_untimed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.answerback_sent = false;
        self.title_sent = false;
        self.decrqcra_sent = 0;
        self.dnd_answered = 0;
        self.bump_ticks();
        if !bytes.is_empty() && !self.triggers.list.is_empty() {
            self.events_on_output();
            // One time and request budget for the whole read, whatever pieces it goes in (B5); a
            // nested feed (Inject Data) is part of the read that fired it and never restarts it.
            if !self.triggers.busy {
                self.begin_budget();
            }
        }
        // With triggers, a read holding more lines than the buffer keeps goes in pieces, so
        // every line is checked before it scrolls away.
        let g = self.term.grid();
        let limit = ((g.max_scroll_limit() + g.screen_lines()) / 2).max(1);
        if !self.scans_lines() || bytes.len() < limit {
            return self.feed_chunk(bytes);
        }
        let mut reply = Vec::new();
        let (mut start, mut lines) = (0, 0);
        for (i, b) in bytes.iter().enumerate() {
            if *b == b'\n' {
                lines += 1;
                if lines == limit {
                    reply.extend(self.feed_chunk(&bytes[start..=i]));
                    start = i + 1;
                    lines = 0;
                }
            }
        }
        reply.extend(self.feed_chunk(&bytes[start..]));
        reply
    }

    fn feed_chunk(&mut self, bytes: &[u8]) -> Vec<u8> {
        // A later piece of a read whose animation commands wait.
        if self.work_held() {
            self.anim_backlog.extend_from_slice(bytes);
            return Vec::new();
        }
        // An inline file waits for the person: nothing after it is read until they answer.
        if self.inline_hold.is_some() {
            if self.held_output.len() + bytes.len() <= self.limits.held {
                self.held_output.extend_from_slice(bytes);
                return Vec::new();
            }
            // Too much waits on the person: the file is dropped, as a No, and all of it is read.
            self.inline_hold = None;
            let mut held = std::mem::take(&mut self.held_output);
            held.extend_from_slice(bytes);
            return self.feed(&held);
        }
        if self.keys.literal {
            let reply = self.feed_raw(&literal(bytes));
            self.run_triggers_after_feed();
            return reply;
        }
        // Shell-integration OSCs act where they appear in the stream, so the output is fed in
        // pieces that end at each one.
        // A CUP is held only while it could be a running command's first draw (13o Task 4).
        self.osc.cup_armed = self.rules.save_above_prompt
            && self.command_pending()
            && !self.term.mode().contains(TermMode::ALT_SCREEN)
            && (!self.command_running() || self.term.printed == self.printed_at_output);
        let events = self.osc.scan_spans(bytes);
        let mut pending = self.osc.pending;
        let mut reply = Vec::new();
        let mut at = 0;
        // Where this chunk's reading stops: its end, or just after an inline file that waits.
        let mut stop = bytes.len();
        let mut still_held = false;
        if self.capture.is_some() && !self.capture_hold.is_empty() {
            if events.first().is_some_and(|e| e.0 == 0) {
                // The held bytes began a sequence that ended here as an event: not text.
                self.capture_hold.clear();
            } else if events.is_empty() && pending == Some(0) {
                // Still inside the same sequence.
                let room = self.limits.copy.saturating_sub(self.capture_hold.len());
                self.capture_hold.extend_from_slice(&bytes[..bytes.len().min(room)]);
                still_held = true;
            } else {
                let held = std::mem::take(&mut self.capture_hold);
                self.capture_bytes(&held);
            }
        }
        // Where other sequences begin: a given-back ESC at one of them is part of that sequence.
        let starts: Vec<usize> = events.iter().filter(|e| e.2 != crate::osc::Osc::Held(crate::emu::Held::Esc)).map(|e| e.0).collect();
        let mut esc_before_pending = false;
        for (start, end, osc) in events {
            self.capture_bytes(&bytes[at..start.max(at)]);
            if let crate::osc::Osc::Held(held) = &osc {
                let from = start.max(at);
                // A sequence a setting may drop or rewrite: what came before it is fed, then
                // whatever `pass` lets through (never the original bytes).
                reply.extend(self.feed_raw(&bytes[at..start.max(at)]));
                at = end;
                if held.reads_state() {
                    if self.sync_deadline().is_some() {
                        reply.extend(self.flush_sync());
                    }
                    self.composer_accrue();
                }
                let fed = match held {
                    crate::emu::Held::Drop => Vec::new(),
                    crate::emu::Held::CancelString => vec![0x18],
                    crate::emu::Held::CancelApc => {
                        // The span is ESC, any C0 controls the escape state ran, and `_`: the
                        // controls are output, so they reach the emulator and the capture.
                        let span = &bytes[from..end];
                        let controls: Vec<u8> = span.iter().copied().filter(|b| *b < 0x20 && *b != 0x1b).collect();
                        self.capture_bytes(&controls);
                        let mut fed = span.to_vec();
                        fed.push(0x18);
                        fed
                    }
                    crate::emu::Held::Esc => {
                        // A held ESC given back is output: the copy capture takes it, unless it
                        // begins a sequence (an event here, or one still pending at the end). A
                        // sequence that starts here with its own ESC is not begun by this one.
                        let begins = bytes.get(start) != Some(&0x1b);
                        if begins && pending == Some(start) {
                            esc_before_pending = true;
                        } else if !begins || !starts.contains(&start) {
                            self.capture_bytes(&[0x1b]);
                        }
                        vec![0x1b]
                    }
                    _ => {
                        let keep = self.pass(held);
                        crate::emu::held_bytes(keep)
                    }
                };
                reply.extend(self.feed_raw(&fed));
                // A cursor move that may be a running command's first draw: iTerm2's rule looks
                // at where the cursor landed.
                if matches!(held, crate::emu::Held::Cup { .. }) {
                    self.cursor_moved_above_output();
                }
                reply.append(&mut self.replies);
                continue;
            }
            reply.extend(self.feed_raw(&bytes[at..end]));
            at = end;
            match osc {
                // The DCS form of synchronized output starts and ends it as mode 2026 does.
                crate::osc::Osc::Sync(on) => {
                    let bsu: &[u8] = if on { b"\x1b[?2026h" } else { b"\x1b[?2026l" };
                    reply.extend(self.feed_raw(bsu));
                }
                osc => {
                    // What Termurion does for an event acts on the screen as the bytes before it
                    // left it, so a synchronized update in progress is drawn first.
                    if self.sync_deadline().is_some() {
                        reply.extend(self.flush_sync());
                    }
                    // The echo before the event is accrued first, as iTerm2 sees it token by
                    // token.
                    self.composer_accrue();
                    self.apply(osc);
                }
            }
            reply.append(&mut self.replies);
            let waits = self.anim_pauses() && (at < bytes.len() || self.anim_again.is_some());
            if self.inline_hold.is_some() || waits {
                // The rest of the chunk is read again when the person answers, by a scanner
                // back where this sequence left it (between sequences).
                if self.inline_hold.is_some() {
                    self.held_output.extend_from_slice(&bytes[at..]);
                } else {
                    self.anim_backlog.extend_from_slice(&bytes[at..]);
                    crate::anim_refresh::note_backlog();
                }
                let (fast_sgr, c1) = (self.osc.fast_sgr, self.osc.c1_controls());
                self.osc = Default::default();
                self.osc.fast_sgr = fast_sgr;
                self.osc.set_c1_controls(c1);
                pending = None;
                stop = at;
                break;
            }
        }
        if !still_held {
            match pending.filter(|p| *p >= at) {
                Some(p) if self.capture.is_some() => {
                    self.capture_bytes(&bytes[at..p]);
                    self.capture_hold = bytes[p..].to_vec();
                    if esc_before_pending {
                        self.capture_hold.insert(0, 0x1b);
                    }
                }
                _ => self.capture_bytes(&bytes[at..stop]),
            }
        }
        reply.extend(self.feed_raw(&bytes[at..stop]));
        // Reports read in this chunk are applied together: a flood costs one update.
        self.flush_program_status();
        reply.extend(self.color_scheme_change());
        self.composer_accrue();
        self.run_triggers_after_feed();
        reply
    }

    /// REP after a character with combining marks repeats the whole cell, base and marks, as
    /// iTerm2 does (`lastCharacter` is a cell); vte alone would repeat the last mark. The text to
    /// feed instead, or None when the cell before the cursor has no marks (vte's repeat is then the
    /// same).
    fn rep_cell(&self, n: u16) -> Option<Vec<u8>> {
        use alacritty_terminal::term::cell::Flags;
        let g = self.term.grid();
        let cur = g.cursor.point;
        let mut col = cur.column.0;
        if !g.cursor.input_needs_wrap {
            col = col.saturating_sub(1);
        }
        if g[cur.line][Column(col)].flags.contains(Flags::WIDE_CHAR_SPACER) {
            col = col.saturating_sub(1);
        }
        let cell = &g[cur.line][Column(col)];
        let marks = cell.zerowidth().filter(|m| !m.is_empty())?;
        let mut one = String::new();
        one.push(cell.c);
        one.extend(marks);
        // The sequence's own bound (vte repeats at most 65535 times; 0 is once).
        Some(one.repeat(n.max(1) as usize).into_bytes())
    }

    /// Gives the bytes to a running print job. None: all taken. Some: the job ended (the bound,
    /// its age or RIS) with nothing printed, and these bytes are for the parser.
    fn divert_to_print(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        let cap = self.print_capture.as_mut()?;
        if cap.started.elapsed().as_secs() >= crate::emu::PRINT_CAPTURE_SECS {
            // The capture ends by age. Inside a sequence, its tail is dropped (the parser never saw
            // its start, so the tail would print as text).
            let rest = cap.after_sequence(bytes);
            self.print_capture = None;
            return rest.map(|(at, esc)| {
                let mut out = if esc { vec![0x1b] } else { Vec::new() };
                out.extend_from_slice(&bytes[at..]);
                out
            });
        }
        match cap.push(bytes, self.limits.copy) {
            None => None,
            Some((at, esc)) => {
                self.print_capture = None;
                let mut rest = if esc { vec![0x1b] } else { Vec::new() };
                rest.extend_from_slice(&bytes[at..]);
                Some(rest)
            }
        }
    }

    /// What reaches the parser for a held sequence: its canonical bytes, a rewrite, or nothing.
    /// Later tasks add arms; until then every sequence passes as it would without being held.
    pub(crate) fn pass(&mut self, held: &crate::emu::Held) -> Option<Vec<u8>> {
        use crate::emu::{rebuild, Held};
        use crate::prompted::Decision;
        // While a print job collects, a sequence is text to drop (Decision, P8); only the job's
        // own end acts.
        if self.print_capture.is_some() && !matches!(held, Held::Print(_)) {
            return None;
        }
        match held {
            Held::AltScreen { params, set } if self.look.disable_smcup => {
                crate::emu::strip_alt_screen(params).map(|params| rebuild(&Held::AltScreen { params, set: *set }))
            }
            Held::Print(n) => {
                match n {
                    5 if self.look.disable_printing || self.print_capture.is_some() => {}
                    5 => self.print_capture = Some(crate::emu::PrintCapture::default()),
                    4 => {
                        if let Some(job) = self.print_capture.take() {
                            let text = job.text();
                            if !text.is_empty() {
                                self.push_print(PrintJob::Text(text));
                            }
                        }
                    }
                    _ if self.look.disable_printing || self.print_capture.is_some() => {}
                    _ => self.push_print(PrintJob::Screen),
                }
                None
            }
            Held::Rep(_) if !self.rules.rep => None,
            Held::Rep(n) => Some(self.rep_cell(*n).unwrap_or_else(|| rebuild(held))),
            Held::ClearHistory => match {
                // tmux has cleared its history whatever is answered here.
                if self.term.tmux_counts.is_some() {
                    let top = self.term.primary_grid().scrolled_off();
                    self.term.tmux_clears.push(TmuxClear::History { top });
                }
                crate::emu::clear_history_decision(self.rules.clear_history)
            } {
                decision @ (Decision::Apply | Decision::Deny) => {
                    // The saved answer is listed once per batch (the app limits it to a second).
                    let allowed = decision == Decision::Apply;
                    if !self.requests.iter().any(|r| matches!(r, Request::SavedClearHistory(_))) {
                        self.requests.push(Request::SavedClearHistory(allowed));
                    }
                    if allowed { Some(rebuild(held)) } else { None }
                }
                Decision::Ask => {
                    // One question at a time: a flood of CSI 3 J queues one request.
                    if !self.requests.iter().any(|r| matches!(r, Request::AskClearHistory)) {
                        self.requests.push(Request::AskClearHistory);
                    }
                    None
                }
            },
            Held::Decrqcra(p) => {
                // iTerm2: only at VT400 and up, only when trusted, then the key (`T:2109-2124`).
                if self.level() >= 400 && self.trusted {
                    if let Some(off) = self.rules.decrqcra_off
                        && !self.requests.iter().any(|r| matches!(r, Request::SavedDecrqcra(_)))
                    {
                        self.requests.push(Request::SavedDecrqcra(!off));
                    }
                    match self.rules.decrqcra_off {
                        Some(false) if self.decrqcra_sent >= DECRQCRA_PER_BATCH => {}
                        Some(false) => {
                            self.decrqcra_sent += 1;
                            let params: Vec<i64> = p.iter().map(|v| i64::from(*v)).collect();
                            let sum = crate::emu::decrqcra_rect(&params, self.term.columns(), self.term.screen_lines()).map_or(0, |r| self.checksum_in(r));
                            self.replies.extend(crate::emu::checksum_reply(params.first().copied().unwrap_or(0), sum).into_bytes());
                        }
                        Some(true) => {}
                        None => {
                            if !self.requests.iter().any(|r| matches!(r, Request::AskDecrqcra)) {
                                self.requests.push(Request::AskDecrqcra);
                            }
                        }
                    }
                }
                None
            }
            Held::TitleReport(k) => {
                // Only with Allow Title Reporting and trust (`S:18316-18351`); a tmux pane's
                // replies are dropped by its pane. One title serves 20 and 21 (Decision).
                if self.look.allow_title_reporting && self.trusted && !std::mem::replace(&mut self.title_sent, true) {
                    self.replies.extend(crate::emu::title_report(*k, self.title().unwrap_or("")).into_bytes());
                }
                None
            }
            Held::WinPixelSize => {
                // Needs trust, as ReportWindowFrame does (iTerm2 cb639f98e).
                if self.trusted {
                    let (w, h) = self.cell_px;
                    let height = self.term.screen_lines() * usize::from(h);
                    let width = self.term.columns() * usize::from(w);
                    self.replies.extend(format!("\x1b[4;{height};{width}t").into_bytes());
                }
                None
            }
            // ENQs in one batch coalesce: one answerback (a flood would queue 256 bytes each).
            Held::Enq if std::mem::replace(&mut self.answerback_sent, true) => None,
            Held::Enq => {
                let bytes = crate::encoding::encode_whole(self.answerback_cp, &self.answerback, crate::encoding::system());
                self.replies.extend_from_slice(&bytes);
                None
            }
            h => Some(rebuild(h)),
        }
    }

    /// Queues a print, one at a time: while a request waits (a frame has not taken it) further
    /// ones are dropped, so a flood of CSI i is one question, not one alert each (P21).
    fn push_print(&mut self, job: PrintJob) {
        if !self.requests.iter().any(|r| matches!(r, Request::Print(_))) {
            self.requests.push(Request::Print(job));
        }
    }

    /// DECRQCRA's checksum over a rectangle (top, left, bottom, right): the UTF-16 units of every
    /// cell that holds text. Alacritty cannot tell a written space from an untouched cell, so
    /// a blank counts 0 (Decision); wide-character spacers and tab fillers hold no text.
    fn checksum_in(&self, (top, left, bottom, right): (usize, usize, usize, usize)) -> u32 {
        use alacritty_terminal::term::cell::Flags;
        let grid = self.term.grid();
        let cells = (top..=bottom).flat_map(|y| (left..=right).map(move |x| (y, x))).filter_map(|(y, x)| {
            let cell = &grid[Line(y as i32)][Column(x)];
            let spacer = cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
            let blank = matches!(cell.c, ' ' | '\0' | '\t') && cell.zerowidth().is_none_or(|z| z.is_empty());
            (!blank && !spacer).then_some(cell)
        });
        crate::emu::checksum(cells.flat_map(|c| std::iter::once(c.c).chain(c.zerowidth().into_iter().flatten().copied())))
    }

    /// What the prompt state machine asked of the app since the last call.
    pub fn take_composer_events(&mut self) -> Vec<crate::prompt_state::Event> {
        std::mem::take(&mut self.composer_events)
    }

    /// The kitty keyboard protocol flags programs currently enabled on this screen.
    pub fn app_kitty_flags(&self) -> u8 {
        use crate::keyproto as kp;
        if self.tmux_pane() {
            return 0;
        }
        let m = self.term.mode();
        let mut app = 0;
        for (bit, flag) in [
            (kp::DISAMBIGUATE, TermMode::DISAMBIGUATE_ESC_CODES),
            (kp::EVENT_TYPES, TermMode::REPORT_EVENT_TYPES),
            (kp::ALTERNATE_KEYS, TermMode::REPORT_ALTERNATE_KEYS),
            (kp::ALL_AS_ESCAPES, TermMode::REPORT_ALL_KEYS_AS_ESC),
            (kp::ASSOCIATED_TEXT, TermMode::REPORT_ASSOCIATED_TEXT),
        ] {
            if m.contains(flag) {
                app |= bit;
            }
        }
        app
    }

    /// How keys are reported now: the program's requests and the menu's choices.
    pub fn keyboard(&self) -> crate::keyproto::Keyboard {
        use crate::keyproto::KeyMode;
        use crate::keyproto::Keyboard;
        let app = self.app_kitty_flags();
        // Flags carried in by a restored arrangement count as off in a tmux pane too.
        let kitty = if self.tmux_pane() { 0 } else { (app | self.keys.kitty_on) & !self.keys.kitty_off };
        let mode = if self.keys.raw {
            KeyMode::Raw
        } else {
            match self.term.modify_other_keys {
                1 => KeyMode::Mok1,
                2 => KeyMode::Mok2,
                _ if self.keys.csi_u => KeyMode::CsiU,
                _ => KeyMode::Standard,
            }
        };
        Keyboard { mode, kitty }
    }

    /// Session > Terminal State's key reporting radio group.
    pub fn set_key_mode(&mut self, mode: crate::keyproto::KeyMode) {
        use crate::keyproto::KeyMode;
        self.keys.raw = mode == KeyMode::Raw;
        self.keys.csi_u = mode == KeyMode::CsiU;
        self.term.modify_other_keys = match mode {
            KeyMode::Mok1 => 1,
            KeyMode::Mok2 => 2,
            _ => 0,
        };
    }

    /// Current xterm `modifyOtherKeys` level (`0`, `1`, or `2`).
    pub fn modify_other_keys(&self) -> u8 {
        self.term.modify_other_keys
    }

    /// Sets `modifyOtherKeys` directly without altering `csi_u` or `raw`.
    pub fn set_modify_other_keys_level(&mut self, level: u8) {
        self.term.modify_other_keys = level;
    }

    /// When a synchronized update that has not ended must be drawn anyway.
    pub fn sync_deadline(&self) -> Option<std::time::Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    /// Ends a synchronized update now (its time ran out). Returns the replies it produced.
    pub fn flush_sync(&mut self) -> Vec<u8> {
        self.term.honor_bdsm = self.bidi_rules.honor_bdsm;
        self.term.bidi_enabled = self.bidi_rules.enabled;
        self.parser.stop_sync(&mut self.term);
        self.bidi_explicit = self.term.bidi_explicit;
        let mut reply = self.drain_events();
        reply.extend(self.color_scheme_change());
        reply
    }

    /// Whether the pane's background is dark, as iTerm2 judges it for `CSI ? 996 n`.
    pub fn is_dark(&self) -> bool {
        use alacritty_terminal::vte::ansi::NamedColor;
        let bg = self.term.colors()[NamedColor::Background as usize].unwrap_or(self.palette.bg);
        let brightness = 0.299 * bg.r as f32 + 0.587 * bg.g as f32 + 0.114 * bg.b as f32;
        brightness < 128.0
    }

    /// A tmux pane: the program's kitty keyboard requests are tmux's to answer, and tmux cannot
    /// restore them after a detach, so they are not acted on (keys encode the same before and
    /// after one). Its terminal keeps one saved cursor, as tmux does (`Term::tmux_mode`).
    pub fn tmux_pane(&self) -> bool {
        self.term.tmux_mode
    }

    /// Marks this screen as a tmux pane's (iTerm2's `terminal.tmuxMode`, set for a tmux client).
    pub fn set_tmux_pane(&mut self, on: bool) {
        self.term.tmux_mode = on;
        self.tmux_scrolled = on.then(Default::default);
        // The count is unknown until the restore says (`track_tmux_scrolled`).
        self.term.tmux_counts = on.then(|| crate::tmux_scrolled::counter(0.0));
        self.term.tmux_clears.clear();
    }

    /// Whether DEC mode 2031 (color scheme reports) is on.
    pub fn color_scheme_reports(&self) -> bool {
        self.color_reports
    }

    /// Mode 2031: turns color scheme reports on or off.
    pub(crate) fn set_color_scheme_reports(&mut self, on: bool) {
        self.color_reports = on;
        self.last_dark = self.is_dark();
    }

    /// Resets key reporting locally (user accepted the reset offer).
    pub fn reset_key_reporting_locally(&mut self) {
        self.key_offer_pending = false;
        let term = &mut self.term;
        let keys = &mut self.keys;
        self.stuck_keys.ignoring_our_own_writes(|_| {
            term.clear_keyboard_modes();
            keys.kitty_on = 0;
            keys.kitty_off = 0;
            keys.raw = false;
            keys.csi_u = keys.profile_csi_u;
        });
    }

    /// The color scheme report owed after the background crossed between dark and light.
    fn color_scheme_change(&mut self) -> Vec<u8> {
        let dark = self.is_dark();
        if !self.color_reports || dark == self.last_dark {
            return Vec::new();
        }
        self.last_dark = dark;
        crate::reports::color_scheme(dark)
    }

    /// A preset's named colors as program-set colors (kept over the profile's by `set_palette`,
    /// dropped by `program_ended`).
    pub(crate) fn set_named_colors(&mut self, colors: &[(&'static str, crate::osc1337::Color)]) {
        for (name, c) in colors {
            if self.apply_color(name, *c) {
                self.color_sets.retain(|(n, _)| n != name);
                self.color_sets.push((name.to_string(), *c));
            }
        }
        self.recolor_indexed_kitty();
    }

    /// One program-set named color after a preset (stream order); false for an unknown name.
    pub(crate) fn set_named_color(&mut self, name: &str, c: crate::osc1337::Color) -> bool {
        if !self.apply_color(name, c) {
            return false;
        }
        self.color_sets.retain(|(n, _)| n != name);
        self.color_sets.push((name.to_string(), c));
        self.recolor_indexed_kitty();
        true
    }

    /// An escape-code preset's named colors, program-set; the tab color it carries, if any.
    pub(crate) fn apply_escape_preset(&mut self, preset: &crate::color_presets::Preset) -> Option<alacritty_terminal::vte::ansi::Rgb> {
        let dark = self.is_dark();
        self.set_named_colors(&crate::color_presets::named_colors(preset, dark));
        crate::color_presets::tab_color(preset, dark)
    }

    /// SetColors: one named color on the pane's palette. False for an unknown name.
    pub(crate) fn apply_color(&mut self, name: &str, color: crate::osc1337::Color) -> bool {
        let rgb = match color {
            crate::osc1337::Color::Rgb(c) => c,
            crate::osc1337::Color::Index(i) => self.palette.indexed(i),
        };
        const ANSI: [&str; 8] = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"];
        let p = &mut self.palette;
        match name {
            "fg" => p.fg = rgb,
            "bg" => p.bg = rgb,
            "bold" => p.bold = rgb,
            "link" => p.link = rgb,
            "match" => p.match_bg = rgb,
            "selbg" => p.selection = rgb,
            "selfg" => p.selected_text = Some(rgb),
            "curbg" => p.cursor = rgb,
            "curfg" => p.cursor_text = rgb,
            n => {
                let bright = n.strip_prefix("br_");
                match ANSI.iter().position(|a| *a == bright.unwrap_or(n)) {
                    Some(i) => p.ansi[i + if bright.is_some() { 8 } else { 0 }] = rgb,
                    None => return false,
                }
            }
        }
        true
    }

    /// OSC 1337 Button: a button at the cursor, then 4 spaces (the button's room).
    pub fn add_button(&mut self, kind: crate::blocks::ButtonKind) {
        use alacritty_terminal::vte::ansi::Handler;
        let point = self.term.grid().cursor.point;
        let key = match self.term.grid()[point.line].button() {
            0 => {
                self.prune_buttons();
                let k = self.buttons.new_key();
                self.edit_grid()[point.line].set_button(k);
                k
            }
            k => k,
        };
        self.buttons.add(key, point.column.0, kind);
        for _ in 0..4 {
            self.term.input(' ');
        }
    }

    /// Drops the buttons of rows that are gone, once there are many keys.
    fn prune_buttons(&mut self) {
        if !self.buttons.prune_due() {
            return;
        }
        let mut live = std::collections::HashSet::new();
        for g in [self.term.primary_grid(), self.term.grid()] {
            let (top, bottom) = (-(g.history_size() as i32), g.screen_lines() as i32 - 1);
            live.extend((top..=bottom).map(|l| g[Line(l)].button()).filter(|k| *k != 0));
        }
        self.buttons.rows.retain(|k, _| live.contains(k));
        self.buttons.pruned();
    }

    /// The buttons on a line of the grid in use.
    pub fn buttons_on_line(&self, line: i32) -> Vec<crate::blocks::Button> {
        let key = self.term.grid()[Line(line)].button();
        if key == 0 {
            return Vec::new();
        }
        self.buttons.rows.get(&key).cloned().unwrap_or_default()
    }

    /// A block's text for Copy: plain, from the main screen, soft-wrapped rows joined, each
    /// line's trailing spaces trimmed, every line ending in a newline.
    pub fn block_text(&self, id: &str) -> Option<String> {
        use alacritty_terminal::term::cell::Flags;
        let (first, last) = self.block_rows(id)?;
        let g = self.term.primary_grid();
        let mut out = String::new();
        let mut line = String::new();
        let mut shown = std::collections::HashSet::new();
        for l in first..=last {
            let row = &g[Line(l)];
            // A rendered block copies the raw lines its porthole keeps.
            if let Some(p) = Some(row.porthole()).filter(|p| *p != 0).and_then(|p| self.portholes.get(&p)) {
                if shown.insert(p.id) {
                    for saved in &p.saved {
                        line.extend((0..saved.len()).map(|c| &saved[Column(c)]).filter(|c| !c.flags.contains(Flags::WIDE_CHAR_SPACER)).map(|c| c.c));
                        if !saved.last().is_some_and(|c| c.flags.contains(Flags::WRAPLINE)) {
                            out.push_str(line.trim_end());
                            out.push('\n');
                            line.clear();
                        }
                    }
                }
                continue;
            }
            line.extend((0..g.columns()).map(|c| &row[Column(c)]).filter(|c| !c.flags.contains(Flags::WIDE_CHAR_SPACER)).map(|c| c.c));
            let wrapped = l < last && row[Column(g.columns() - 1)].flags.contains(Flags::WRAPLINE);
            if !wrapped {
                out.push_str(line.trim_end());
                out.push('\n');
                line.clear();
            }
        }
        Some(out)
    }

    /// The grid lines of the newest block started with `id`, from its stamped rows.
    pub fn block_rows(&self, id: &str) -> Option<(i32, i32)> {
        let n = *self.blocks.by_id.get(id)?;
        let g = self.term.primary_grid();
        let (top, bottom) = (-(g.history_size() as i32), g.screen_lines() as i32 - 1);
        let rows: Vec<i32> = (top..=bottom).filter(|l| g[Line(*l)].block() == n).collect();
        Some((*rows.first()?, *rows.last()?))
    }

    /// UpdateBlock: folds a block into one summary line (iTerm2's text: first line, the
    /// count of the lines between, last line), tagged with the block so it still shows as one.
    pub fn fold_block(&mut self, id: &str) -> bool {
        let Some(&n) = self.blocks.by_id.get(id) else { return false };
        let Some((first, last)) = self.block_rows(id) else { return false };
        // A fold opened another way (a click on its summary line) is no longer the block's.
        if let Some(f) = self.blocks.folds.get(&n).copied() {
            if self.folds.contains_key(&f) {
                return false;
            }
            self.blocks.folds.remove(&n);
        }
        if last <= first {
            return false;
        }
        let caption = {
            let g = self.term.primary_grid();
            let last_text = (0..g.columns()).map(|c| g[Line(last)][Column(c)].c).collect::<String>();
            crate::fold::summary(&g[Line(first)], &last_text, (last - first + 1 - 2) as usize, g.columns())
        };
        let Some(fold) = self.fold_with(first, last, FoldLine::Row(caption)) else { return false };
        let g = self.term.primary_grid_mut();
        let (top, bottom) = (-(g.history_size() as i32), g.screen_lines() as i32 - 1);
        if let Some(l) = (top..=bottom).find(|l| g[Line(*l)].fold() == fold) {
            g[Line(l)].set_block(n);
        }
        self.blocks.folds.insert(n, fold);
        true
    }

    /// UpdateBlock: unfolds a folded block. False when it is not folded or its summary line
    /// left the buffer.
    pub fn unfold_block(&mut self, id: &str) -> bool {
        let Some(n) = self.blocks.by_id.get(id).copied() else { return false };
        let Some(&fold) = self.blocks.folds.get(&n) else { return false };
        // The fold stays the block's when it cannot open now (the alternate screen is up).
        if !self.unfold(fold) {
            return false;
        }
        self.blocks.folds.remove(&n);
        true
    }

    /// The block a view row belongs to: its number, and its first and last grid lines.
    pub fn block_at_line(&self, line: i32) -> Option<(u32, i32, i32)> {
        let g = self.term.grid();
        if line < -(g.history_size() as i32) || line >= g.screen_lines() as i32 {
            return None;
        }
        let n = g[Line(line)].block();
        if n == 0 {
            return None;
        }
        // Walk the block's own rows out from this one (a mouse move must not scan the
        // whole buffer).
        let (top, bottom) = (-(g.history_size() as i32), g.screen_lines() as i32 - 1);
        let (mut first, mut last) = (line, line);
        while first > top && g[Line(first - 1)].block() == n {
            first -= 1;
        }
        while last < bottom && g[Line(last + 1)].block() == n {
            last += 1;
        }
        Some((n, first, last))
    }

    /// The exfiltrated tuples whose name is in `names`, in stored order; all of them for
    /// None; none without an environment (iTerm2's `exfiltratedEnvironmentVariables:`).
    pub fn exfiltrated(&self, names: Option<&[&str]>) -> Vec<(String, String)> {
        let Some(env) = &self.env else { return Vec::new() };
        env.iter().filter(|(k, _)| names.is_none_or(|n| n.contains(&k.as_str()))).cloned().collect()
    }

    /// What output asked the window to do since the last call. The pending preset comes last:
    /// the tab color set before it, the preset, its colors, then the tab color set after it
    /// (stream order, as iTerm2 pauses the stream for a preset).
    pub fn take_requests(&mut self) -> Vec<Request> {
        let pending = std::mem::take(&mut self.pending);
        let mut out = std::mem::take(&mut self.requests);
        out.extend(pending.tab_before.map(Request::TabColor));
        out.extend(pending.badge_before.map(Request::BadgeColor));
        if let Some(name) = pending.preset {
            out.push(Request::ColorPreset(name));
            for (slot, c) in pending.colors.into_iter().enumerate() {
                if let Some(c) = c {
                    out.push(Request::NamedColor(COLOR_NAMES[slot].to_string(), c));
                }
            }
        }
        out.extend(pending.tab_after.map(Request::TabColor));
        out.extend(pending.badge_after.map(Request::BadgeColor));
        out
    }

    /// A SetColors color behind a pending preset overwrites its slot (O(1), no queue); an
    /// unknown name queues nothing.
    pub(crate) fn queue_color_after_preset(&mut self, name: &str, c: crate::osc1337::Color) {
        let Some(slot) = color_slot(name) else { return };
        #[cfg(test)]
        pending_work(1);
        self.pending.colors[slot] = Some(c);
    }

    /// A SetColors `tab=` (None is `default`): the latest one is kept, before or after a
    /// pending preset.
    pub(crate) fn queue_tab_color(&mut self, c: Option<alacritty_terminal::vte::ansi::Rgb>) {
        #[cfg(test)]
        pending_work(1);
        if self.pending.preset.is_some() {
            self.pending.tab_after = Some(c);
        } else {
            self.pending.tab_before = Some(c);
        }
    }

    /// A SetColors `badge=`: the latest one is kept, before or after a pending preset (the preset
    /// carries a badge color of its own, so stream order matters).
    pub(crate) fn queue_badge_color(&mut self, c: alacritty_terminal::vte::ansi::Rgb) {
        #[cfg(test)]
        pending_work(1);
        if self.pending.preset.is_some() {
            self.pending.badge_after = Some(c);
        } else {
            self.pending.badge_before = Some(c);
        }
    }

    /// Queues a preset load. An earlier pending load and the colors behind it come before this
    /// one in the stream, so they are dropped (this preset overwrites its colors); a tab color
    /// set after that load becomes one set before this one.
    pub(crate) fn queue_preset(&mut self, name: String) {
        #[cfg(test)]
        pending_work(1);
        let p = &mut self.pending;
        p.tab_before = p.tab_after.take().or(p.tab_before.take());
        p.badge_before = p.badge_after.take().or(p.badge_before.take());
        p.colors = [None; 25];
        p.preset = Some(name);
    }

    /// Whether DA1 claims clipboard support (`52`).
    pub fn set_clipboard_advertised(&mut self, on: bool) {
        self.term.da1_clipboard = on;
    }

    /// Whether lines leaving the top of a scroll region that starts at the top but stops above
    /// the bottom row (an app's status line, like tmux's) go to scrollback (iTerm2's "Save lines
    /// to scrollback when an app status bar is present").
    pub fn set_scrollback_with_status_bar(&mut self, on: bool) {
        self.term.set_scrollback_with_region(on);
    }

    /// The Advanced emulation rules (`emu::Rules`): the Term's own knobs follow them. The tab
    /// width is iTerm2's "for new sessions": it resets every stop, so it is taken only while
    /// the screen has fed no byte.
    pub fn set_rules(&mut self, rules: crate::emu::Rules) {
        if !self.fed {
            self.term.set_tab_width(rules.tab_width);
        }
        self.term.xterm_version = rules.xterm_version;
        self.term.color_report_16 = rules.color_16;
        self.term.focus_reporting_allowed = rules.focus_reporting;
        self.term.max_url_len = rules.max_url;
        self.term.save_screen_on_clear = rules.save_on_clear;
        self.term.tabs_wrap = rules.tabs_wrap;
        if !rules.hold_screen_during_prompt_repaint {
            self.repaint_hold_at = None;
        }
        self.rules = rules;
        self.push_width_rule();
    }

    /// Whether a prompt-repaint hold is active at `now` (`HoldScreenDuringPromptRepaint`).
    pub fn prompt_repaint_holding(&self, now: std::time::Instant) -> bool {
        self.rules.hold_screen_during_prompt_repaint && !self.alt_screen() && crate::flicker::holding(true, self.repaint_hold_at, now)
    }

    /// The profile's Answerback String (iTerm2 sends it, in the session's encoding, for ENQ).
    pub fn set_answerback(&mut self, mut text: String) {
        if text.len() > ANSWERBACK_MAX {
            let mut cut = ANSWERBACK_MAX;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
        }
        self.answerback = text;
    }

    /// The session's code page (0 is UTF-8); the pane sets it with its encoding. The
    /// answerback leaves in it, and it says whether 0x9C ends a DCS.
    pub fn set_answerback_encoding(&mut self, cp: u32) {
        self.answerback_cp = cp;
        let c1 = crate::encoding::c1_controls(cp);
        self.parser.set_c1_controls(c1);
        self.osc.set_c1_controls(c1);
    }

    /// DECSET 1036 (a program asks Alt to send Esc+) is set.
    pub fn meta_sends_escape(&self) -> bool {
        self.term.mode().contains(TermMode::META_SENDS_ESCAPE)
    }

    /// DEC mode 2048 (in-band resize reports) is set.
    pub fn resize_reports(&self) -> bool {
        self.term.resize_reports
    }

    /// Sets or clears DEC mode 2048 (a host change turns it off, the stuck-report offer too).
    pub fn set_resize_reports(&mut self, on: bool) {
        self.term.resize_reports = on;
    }

    pub fn rules(&self) -> crate::emu::Rules {
        self.rules
    }

    /// The profile's Terminal Type, what XTGETTCAP `TN` and `name` report.
    pub fn set_term_name(&mut self, name: &str) {
        self.term_name = name.to_string();
    }

    pub fn term_name(&self) -> &str {
        &self.term_name
    }

    /// Whether the profile lets a program turn DECSET 1007 on (iTerm2's Allow Alternate Mouse
    /// Scroll); turning it off again is always allowed.
    pub fn set_alternate_scroll_allowed(&mut self, on: bool) {
        self.term.alternate_scroll_allowed = on;
    }

    /// Turns DECSET 1007 off (an initial prompt mark, `VT100Terminal.m:4944`).
    pub fn clear_alternate_scroll(&mut self) {
        self.term.clear_alternate_scroll();
    }

    /// Whether DECSET 1007 (alternate scroll) is on.
    pub fn alternate_scroll_mode(&self) -> bool {
        self.term.mode().contains(alacritty_terminal::term::TermMode::ALTERNATE_SCROLL)
    }

    pub(crate) fn capture_hold_clear(&mut self) {
        self.capture_hold.clear();
    }

    /// `CopyToClipboard`: output bytes join the capture, up to the cap.
    fn capture_bytes(&mut self, bytes: &[u8]) {
        let cap = self.limits.copy;
        if let Some(c) = &mut self.capture {
            let room = cap.saturating_sub(c.len());
            c.extend_from_slice(&bytes[..bytes.len().min(room)]);
        }
    }

    /// Replies owed outside `feed` (a color scheme report after a profile change).
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies)
    }

    /// The emulation level (100 to 500), which device attributes report.
    pub fn level(&self) -> u16 {
        self.term.emulation_level
    }

    pub fn set_level(&mut self, level: u16) {
        let level = level.clamp(100, 500);
        self.term.emulation_level = level;
        self.term.max_emulation_level = level;
    }

    /// Flips one kitty flag from the menu.
    pub fn toggle_kitty_flag(&mut self, flag: u8) {
        if self.keyboard().kitty & flag != 0 {
            self.keys.kitty_on &= !flag;
            self.keys.kitty_off |= flag;
        } else {
            self.keys.kitty_off &= !flag;
            self.keys.kitty_on |= flag;
        }
    }

    /// The rows folds keep.
    /// Rows kept off the grid: folded lines, and the lines portholes stand in for.
    pub(crate) fn folded_rows(&self) -> impl Iterator<Item = &Row<Cell>> {
        self.folds.values().flatten().chain(self.portholes.values().flat_map(|p| &p.saved))
    }

    /// The cell size in pixels, as the app set it.
    pub fn cell_px(&self) -> (u16, u16) {
        self.cell_px
    }

    /// Turns the printable ASCII fast paths on or off (off is the char by char oracle).
    #[cfg(test)]
    pub(crate) fn set_fast_paths(&mut self, on: bool) {
        self.term.fast_ascii = on;
        self.osc.fast_sgr = on;
    }

    /// Fixes the clock that stamps written rows (seconds), for tests; None uses the time.
    pub fn set_clock(&mut self, secs: Option<u32>) {
        self.clock = secs;
    }

    /// When a row (grid line) was last written, in Unix seconds; 0 for never.
    pub fn row_time(&self, line: i32) -> u32 {
        let grid = self.term.grid();
        if line < -(grid.history_size() as i32) || line >= grid.screen_lines() as i32 {
            return 0;
        }
        grid[Line(line)].time()
    }

    /// Replaces the main screen's rows `first..=last` (grid lines) with `with`, returning
    /// the removed rows, top first. Rows above slide down when fewer come back.
    pub fn splice_rows(&mut self, first: i32, last: i32, with: Vec<Row<Cell>>) -> Vec<Row<Cell>> {
        self.splice_rows_inner(first, last, with, false).0
    }

    pub(crate) fn splice_rows_inner(&mut self, first: i32, last: i32, with: Vec<Row<Cell>>, hold: bool) -> (Vec<Row<Cell>>, i64) {
        // Edits go to the main screen, whose rows a full-screen app's screen hides.
        if self.alt_screen() {
            self.last_splice_kitty = None;
            return (Vec::new(), 0);
        }
        self.bump_ticks();
        self.clear_selection();
        let (abs_base_before, lines, history_before) = {
            let g = self.term.primary_grid();
            (g.dropped() as i64 + g.history_size() as i64, g.screen_lines() as i64, g.history_size() as i64)
        };
        let (removed, added) = self.edit_primary_grid().splice_counted(Line(first), Line(last), with);
        let taken = removed.len() as i64;
        let first_clamped = (first as i64).clamp(-history_before, lines - 1);
        let start_abs = abs_base_before + first_clamped;
        let end_abs = start_abs + taken;
        let pad = (lines - (history_before + lines - taken + added as i64)).max(0);
        let held = self.kitty_splice_rows(start_abs, end_abs, added as i64, pad, hold);
        self.last_splice_kitty = if hold && (held.0.is_some() || held.1.is_some()) { Some(held) } else { None };
        // Rows moved: triggers go on from the cursor.
        self.triggers_from_cursor();
        self.composer_rows_moved();
        (removed, start_abs + pad)
    }

    /// Rows holding `lines` as plain text; a line longer than the width wraps onto more rows.
    pub fn text_rows(&self, lines: &[String]) -> Vec<Row<Cell>> {
        use alacritty_terminal::term::cell::Flags;
        use unicode_width::UnicodeWidthChar;
        let cols = self.term.columns();
        let mut out = Vec::new();
        for l in lines {
            let mut row: Row<Cell> = Row::new(cols);
            let mut c = 0;
            for ch in l.chars() {
                let w = ch.width().unwrap_or(0);
                if w == 0 || w > cols {
                    continue;
                }
                if c + w > cols {
                    row[Column(cols - 1)].flags.insert(Flags::WRAPLINE);
                    out.push(std::mem::replace(&mut row, Row::new(cols)));
                    c = 0;
                }
                row[Column(c)].c = ch;
                if w == 2 {
                    row[Column(c)].flags.insert(Flags::WIDE_CHAR);
                    row[Column(c + 1)].flags.insert(Flags::WIDE_CHAR_SPACER);
                }
                c += w;
            }
            out.push(row);
        }
        out
    }

    /// Folds grid lines `first..=last` of the main screen into one summary line. None
    /// when the alternate screen is up or the range holds the cursor.
    pub fn fold(&mut self, first: i32, last: i32) -> Option<u32> {
        self.fold_as(first, last, None)
    }

    /// `fold` with a caption of its own for the summary line (Fold All's), shown muted.
    pub fn fold_as(&mut self, first: i32, last: i32, caption: Option<String>) -> Option<u32> {
        self.fold_with(first, last, caption.map_or(FoldLine::Own, FoldLine::Text))
    }

    fn fold_with(&mut self, first: i32, last: i32, line: FoldLine) -> Option<u32> {
        use alacritty_terminal::term::cell::Flags;
        let grid = self.term.primary_grid();
        let (top, bottom) = (-(grid.history_size() as i32), grid.screen_lines() as i32 - 1);
        let cursor = grid.cursor.point.line.0;
        if self.term.mode().contains(TermMode::ALT_SCREEN) || first > last || first < top || last > bottom || (first..=last).contains(&cursor) {
            return None;
        }
        let mut row = match line {
            FoldLine::Row(row) => row,
            FoldLine::Own => {
                let last_text = (0..grid.columns()).map(|c| grid[Line(last)][Column(c)].c).collect::<String>();
                crate::fold::summary(&grid[Line(first)], &last_text, (last - first + 1) as usize, grid.columns())
            }
            FoldLine::Text(text) => {
                let mut rows = self.text_rows(&[text]);
                rows.truncate(1);
                let mut row = rows.pop().unwrap_or_else(|| Row::new(self.term.columns()));
                for c in 0..row.len() {
                    row[Column(c)].flags.insert(Flags::DIM | Flags::ITALIC);
                }
                row
            }
        };
        self.next_fold += 1;
        let id = self.next_fold;
        row.set_fold(id);
        let (removed, _) = self.splice_rows_inner(first, last, vec![row], true);
        if let Some(held) = self.last_splice_kitty.take() {
            self.fold_kitty.insert(id, held);
        }
        self.folds.insert(id, removed);
        Some(id)
    }

    /// Puts a fold's lines back. False when no row stands for it.
    pub fn unfold(&mut self, id: u32) -> bool {
        use alacritty_terminal::term::cell::Flags;
        if self.alt_screen() {
            return false;
        }
        let grid = self.term.primary_grid();
        let (top, bottom) = (-(grid.history_size() as i32), grid.screen_lines() as i32 - 1);
        let Some(line) = (top..=bottom).find(|l| grid[Line(*l)].fold() == id) else { return false };
        // A narrower pane may have wrapped the summary line onto more rows.
        let mut last = line;
        while last < bottom && grid[Line(last)][Column(grid.columns() - 1)].flags.contains(Flags::WRAPLINE) {
            last += 1;
        }
        let Some(rows) = self.folds.remove(&id) else { return false };
        let (_, at_line) = self.splice_rows_inner(line, last, rows, false);
        if let Some(held) = self.fold_kitty.remove(&id) {
            self.kitty_restore_held(held, at_line);
        }
        true
    }

    /// How many folds keep lines.
    pub fn fold_count(&self) -> usize {
        self.folds.len()
    }

    /// Drops folds and notes whose rows left the buffer (cleared, or trimmed off the top of
    /// the scrollback), so their saved lines do not stay in memory.
    pub fn prune_tags(&mut self) {
        self.bump_ticks();
        let grid = self.term.primary_grid();
        let top = -(grid.history_size() as i32);
        let mut folds = std::collections::HashSet::new();
        let mut notes = std::collections::HashSet::new();
        for l in top..grid.screen_lines() as i32 {
            let row = &grid[Line(l)];
            folds.insert(row.fold());
            notes.insert(row.note());
        }
        // Rows a porthole keeps count too (a fold or note it covers comes back on close).
        for row in self.portholes.values().flat_map(|p| &p.saved) {
            folds.insert(row.fold());
            notes.insert(row.note());
        }
        self.folds.retain(|id, _| folds.contains(id));
        let gone_fold_kitty: Vec<u32> = self.fold_kitty.keys().copied().filter(|id| !folds.contains(id)).collect();
        for id in gone_fold_kitty {
            if let Some(held) = self.fold_kitty.remove(&id) {
                self.kitty_release_held(held);
            }
        }
        self.notes.by_id.retain(|_, n| notes.contains(&n.row_key));
        self.prune_portholes();
        self.prune_images();
    }

    /// Whether the cursor blinks now: the profile's blink, or a program's where it may change it.
    pub fn cursor_blinks(&self) -> bool {
        self.term.cursor_style().blinking
    }

    /// Whether any visible cell carries the blink attribute (iTerm2's
    /// `textViewWillNeedUpdateForBlink`): the blink clock runs while it does.
    pub fn has_blinking_text(&self) -> bool {
        let grid = self.term.grid();
        let offset = grid.display_offset() as i32;
        (0..grid.screen_lines() as i32).any(|l| {
            let row = &grid[Line(l - offset)];
            (0..grid.columns()).any(|c| row[Column(c)].flags.contains(alacritty_terminal::term::cell::Flags::BLINK))
        })
    }

    /// Each visible row's first and last cell background, None where it is the default
    /// (`iTermTextDrawingHelper.m:619-647`): the colors the margins of an alternate screen take.
    pub fn edge_backgrounds(&self) -> Vec<(Option<Rgb>, Option<Rgb>)> {
        use alacritty_terminal::index::Point;
        let grid = self.term.grid();
        let (cols, lines, offset) = (self.term.columns(), self.term.screen_lines(), grid.display_offset() as i32);
        let edge = |row: usize, col: usize| {
            let c = &grid[Point::new(Line(row as i32 - offset), Column(col))];
            let bg = self.palette.cell_of(c).1;
            (bg != self.palette.bg).then_some(bg)
        };
        (0..lines).map(|row| (edge(row, 0), edge(row, cols.saturating_sub(1)))).collect()
    }

    pub(crate) fn alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// The fold a row stands for.
    pub fn fold_at(&self, line: i32) -> Option<u32> {
        if self.alt_screen() {
            return None;
        }
        let grid = self.term.primary_grid();
        if line < -(grid.history_size() as i32) || line >= grid.screen_lines() as i32 {
            return None;
        }
        Some(grid[Line(line)].fold()).filter(|id| *id != 0)
    }

    pub(crate) fn feed_raw(&mut self, bytes: &[u8]) -> Vec<u8> {
        // A print job collects the text and drops the sequences; what follows its end is parsed.
        let rest;
        let bytes = if self.print_capture.is_some() {
            match self.divert_to_print(bytes) {
                Some(r) => {
                    rest = r;
                    &rest[..]
                }
                None => return Vec::new(),
            }
        } else {
            bytes
        };
        self.bump_ticks();
        self.term.stamp = self.clock.unwrap_or_else(|| {
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32)
        });
        self.term.honor_bdsm = self.bidi_rules.honor_bdsm;
        self.term.bidi_enabled = self.bidi_rules.enabled;
        self.parser.advance(&mut self.term, bytes);
        self.take_tmux_clears();
        self.apply_kitty_ops();
        self.recolor_indexed_kitty();
        if self.term.kitty_whole_replaces != self.kitty_replaces_seen {
            self.kitty_replaces_seen = self.term.kitty_whole_replaces;
            self.stuck_keys.key_reporting_changed(true);
        }
        if self.app_kitty_flags() == 0 && self.key_offer_pending {
            self.key_offer_pending = false;
            self.requests.push(Request::DismissKeyReportingOffer);
        }
        self.bidi_explicit = self.term.bidi_explicit;
        // RIS stops the progress bar (`terminalDidReset`).
        self.clears += self.term.erases.saturating_sub(self.erases_seen);
        self.erases_seen = self.term.erases;
        if self.term.history_clears != self.history_clears_seen {
            self.history_clears_seen = self.term.history_clears;
            self.on_scrollback_cleared();
        }
        if self.term.resets != self.resets_seen {
            self.clears += 1;
            self.resets_seen = self.term.resets;
            self.program_status_removed();
            self.set_progress(crate::progress::Progress::Stopped);
            self.pointer = None;
        }
        let splices = self.term.take_history_splices();
        self.splices_taken += splices.len() as u64;
        let mut after: usize = splices.iter().map(|(_, by)| *by).sum();
        for (below, by) in splices {
            // The API numbering's base before this splice: what is above the screen now less the
            // rows this and later splices added (main output between splices is not counted).
            let api_from = crate::api_buffer::above(self.term.primary_grid()) - after as i64;
            after -= by;
            self.rebase_history_rows(below, by, api_from);
        }
        // DECTCEM: the time the cursor went away (the first, while it stays away).
        let show_cursor = self.term.mode().contains(TermMode::SHOW_CURSOR);
        let alt = self.term.mode().contains(TermMode::ALT_SCREEN);
        let was_hidden = self.cursor_hidden_at.is_some();
        match (show_cursor, self.cursor_hidden_at) {
            (true, Some(_)) => self.cursor_hidden_at = None,
            (false, None) => self.cursor_hidden_at = Some(std::time::Instant::now()),
            _ => {}
        }
        if show_cursor || alt || !self.rules.hold_screen_during_prompt_repaint {
            if self.repaint_hold_at.is_some() {
                self.repaint_hold_at = None;
            }
        } else if !was_hidden && self.marks.entering_command() {
            self.repaint_hold_at = self.cursor_hidden_at;
        }
        // The first character printed after a keystroke is its echo, drawn in the pane being
        // typed in; a hidden cursor makes it the effects' anchor (`scene::painted_cursor`).
        if let Some(p) = self.term.echo_point.take() {
            self.echo_at = (!self.term.mode().contains(TermMode::SHOW_CURSOR)).then_some((p.line.0, p.column.0));
        }
        // The alternate screen turns the prompt state machine off (`MS:839-845`).
        let alt = self.term.mode().contains(TermMode::ALT_SCREEN);
        if alt != self.composer_alt {
            self.composer_alt = alt;
            let events = self.prompt_state.set_allowed(!alt);
            self.composer_events.extend(events);
            // Back on the main screen: rows may have moved meanwhile (a resize), and the
            // checkpoint goes to the main screen's cursor.
            if !alt {
                self.clears += 1;
                self.composer_rows_moved();
                self.requests.push(Request::LeftAltScreen);
            }
        }
        if self.term.alt_epoch != self.alt_epoch_seen {
            self.alt_epoch_seen = self.term.alt_epoch;
            self.kitty_forget_gone_placements();
        }
        // Now and then, forget folds and notes whose rows scrolled out of the buffer.
        self.feeds = self.feeds.wrapping_add(1);
        self.fed = true;
        if self.feeds.is_multiple_of(256)
            && (!self.folds.is_empty()
                || !self.notes.by_id.is_empty()
                || !self.images.by_id.is_empty()
                || !self.kitty.direct_placements.is_empty()
                || !self.alt_kitty.direct_placements.is_empty()
                || !self.portholes.is_empty())
        {
            self.prune_tags();
        }
        self.sync_selection();
        self.drain_events()
    }

    /// The replies the terminal's events ask for, and the title changes they carry.
    fn drain_events(&mut self) -> Vec<u8> {
        let mut reply = Vec::new();
        let mut bells = 0u32;
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::PtyWrite(text) => reply.extend_from_slice(text.as_bytes()),
                Event::ColorRequest(index, answer) => {
                    let color = self.term.colors()[index].unwrap_or_else(|| match index {
                        0..=255 => self.palette.indexed(index as u8),
                        257 => self.palette.bg,
                        258 => self.palette.cursor,
                        _ => self.palette.fg,
                    });
                    reply.extend_from_slice(answer(color).as_bytes());
                }
                // Allow Title Setting gates programs' titles (`PS:19364-19371`); an applied
                // one may go to the window's other sessions.
                Event::Title(title) if self.allow_title => {
                    self.title = Some(title.clone());
                    self.requests.push(Request::WindowTitle(Some(title)));
                }
                Event::ResetTitle if self.allow_title => {
                    self.title = None;
                    self.requests.push(Request::WindowTitle(None));
                }
                // Counted per BEL (iTerm2's bellCount); one request and one event per burst, so
                // 64 KB of BEL is not 65 000 redraws and 65 000 trigger events (B6, P14).
                Event::Bell => {
                    self.bell_count += 1;
                    bells = bells.saturating_add(1);
                }
                _ => {}
            }
        }
        if bells > 0 {
            self.requests.push(Request::Bell { count: bells });
            self.fire_event(crate::trigger_events::EventKind::BellReceived, &Default::default(), &[]);
        }
        reply
    }

    /// Puts a mark id on a row (grid line: 0 is the top of the screen, negative is history).
    pub fn set_row_mark(&mut self, line: i32, id: u32) {
        self.bump_ticks();
        let grid = self.term.primary_grid_mut();
        if line >= -(grid.history_size() as i32) && line < grid.screen_lines() as i32 {
            grid[Line(line)].set_mark(id);
        }
    }

    /// Puts a manual mark id on a row, beside any prompt mark there.
    pub fn set_row_manual(&mut self, line: i32, id: u32) {
        self.bump_ticks();
        let grid = self.term.primary_grid_mut();
        if line >= -(grid.history_size() as i32) && line < grid.screen_lines() as i32 {
            grid[Line(line)].set_manual(id);
        }
    }

    /// Every mark on a row, top first: (grid line, mark id). A row's prompt mark comes
    /// before its manual mark.
    pub fn row_marks(&self) -> Vec<(i32, u32)> {
        // Marks live on the main screen, also while a full-screen app has the alternate one.
        let grid = self.term.primary_grid();
        let top = -(grid.history_size() as i32);
        (top..grid.screen_lines() as i32)
            .flat_map(|l| {
                let row = &grid[Line(l)];
                [(l, row.mark()), (l, row.manual())]
            })
            .filter(|(_, id)| *id != 0)
            .collect()
    }

    /// What the scrollbar's mark and note ticks are keyed on: the grid generation (bumped by
    /// every output batch, reset, clear, resize, fold and mark or note edit, so a row erased
    /// or moved in place is seen too) and the screen in view.
    pub fn tick_digest(&self) -> u64 {
        self.tick_gen ^ (u64::from(self.term.mode().contains(TermMode::ALT_SCREEN)) << 63)
    }

    /// `text` in the profile's normalization form.
    pub fn normalized<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        crate::encoding::normalize(text, self.normalization)
    }

    /// The selected text as it leaves the grid (Copy, find, the API): every selection through
    /// `seltext::extract` with the copy options, normalized once.
    pub fn selection_text(&self) -> Option<String> {
        let subs = self.subs();
        if subs.is_empty() {
            return None;
        }
        let mut t = crate::seltext::extract(self, &subs, self.copy_options);
        crate::encoding::normalize_in_place(&mut t, self.normalization);
        Some(t)
    }

    /// `selection_text`, extraction stopping once `max` bytes are out.
    pub fn selection_text_capped(&self, max: usize) -> Option<String> {
        let subs = self.subs();
        if subs.is_empty() {
            return None;
        }
        let mut t = crate::seltext::extract_capped(self, &subs, self.copy_options, max);
        crate::encoding::normalize_in_place(&mut t, self.normalization);
        Some(t)
    }

    /// How many cells the selection spans.
    pub fn selected_cells(&self) -> usize {
        let width = self.term.columns() as i64;
        self.subs().iter().map(|s| ((s.end.row as i64 - s.start.row as i64) * width + s.end.col as i64 - s.start.col as i64 + 1).max(0) as usize).sum()
    }

    /// Notes that the main grid's rows, marks or notes may have changed.
    pub(crate) fn bump_ticks(&mut self) {
        self.tick_gen = (self.tick_gen.wrapping_add(1)) & !(1 << 63);
    }

    /// A row's base characters as text, each cell in the profile's form (never across cells).
    fn push_row_text(&self, out: &mut String, row: &Row<Cell>) {
        for c in 0..self.term.columns() {
            let ch = row[Column(c)].c;
            if self.normalization == crate::encoding::Form::None || ch.is_ascii() {
                out.push(ch);
            } else {
                let mut one = ch.to_string();
                crate::encoding::normalize_in_place(&mut one, self.normalization);
                out.push_str(&one);
            }
        }
    }

    /// One logical line's text starting at `line`: its row and the rows it wraps onto,
    /// trailing spaces trimmed.
    pub fn line_text(&self, line: i32) -> String {
        let grid = self.term.grid();
        let mut out = String::new();
        let mut l = line;
        while l < grid.screen_lines() as i32 {
            let row = &grid[Line(l)];
            self.push_row_text(&mut out, row);
            let wrapped = row[Column(grid.columns() - 1)].flags.contains(alacritty_terminal::term::cell::Flags::WRAPLINE);
            if !wrapped {
                break;
            }
            l += 1;
        }
        out.trim_end().to_string()
    }

    /// The rows a screen reader reads (13v2 Task 8): the last `max` rows (clamped to
    /// `access::MAX_LINES` and to `access::MAX_UNITS` of text, older rows first out) of history
    /// plus screen, each row's cells as text with its wrap flag, and the cursor in those rows.
    /// A wide character's spacer cell is an empty string, a blank cell a space, a combining
    /// sequence one cell. A row that does not wrap drops its trailing blank cells.
    pub fn access_rows(&self, max: usize) -> crate::access::Rows {
        use alacritty_terminal::term::cell::Flags;
        let grid = self.term.grid();
        let screen = grid.screen_lines();
        let cols = grid.columns();
        let n = (screen + grid.history_size()).min(crate::access::clamp_lines(max as i64));
        let top = screen as i32 - n as i32;
        let mut rows: Vec<(Vec<String>, bool)> = Vec::with_capacity(n);
        let mut units = 0usize;
        for l in (top..screen as i32).rev() {
            let row = &grid[Line(l)];
            let wraps = row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            let mut cells: Vec<String> = Vec::with_capacity(cols);
            for c in 0..cols {
                let cell = &row[Column(c)];
                cells.push(if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    String::new()
                } else if (cell.c == ' ' || cell.c == '\0') && cell.zerowidth().is_none() {
                    " ".to_string()
                } else {
                    let mut t = String::new();
                    t.push(cell.c);
                    t.extend(cell.zerowidth().into_iter().flatten());
                    t
                });
            }
            if !wraps {
                while cells.last().is_some_and(|c| c.is_empty() || c == " ") {
                    cells.pop();
                }
            }
            units += cells.iter().map(|c| c.encode_utf16().count()).sum::<usize>() + 1;
            if units > crate::access::MAX_UNITS && !rows.is_empty() {
                break;
            }
            rows.push((cells, wraps));
        }
        rows.reverse();
        let first = screen as i32 - rows.len() as i32;
        let cursor = grid.cursor.point;
        let cursor_row = (cursor.line.0 - first).clamp(0, rows.len() as i32 - 1).max(0) as usize;
        crate::access::Rows { rows, cursor: (cursor_row, cursor.column.0), first_line: self.abs_base() + first as i64 }
    }

    /// The absolute number of grid line 0 (iTerm2's `totalScrollbackOverflow` plus the history
    /// size): it grows by one for every line that scrolls in, even once the history is full, so
    /// the screen reader's cursor line never stands still while output scrolls.
    pub(crate) fn abs_base(&self) -> i64 {
        let grid = self.term.grid();
        grid.dropped() as i64 + grid.history_size() as i64
    }

    /// The cursor's absolute line, from the same base as `access_rows`' `first_line`.
    pub fn cursor_abs(&self) -> i64 {
        self.abs_base() + self.term.grid().cursor.point.line.0 as i64
    }

    /// The text of an absolute line (trailing blanks trimmed), for the announcement after a burst.
    pub fn abs_line_text(&self, abs: i64) -> Option<String> {
        let grid = self.term.grid();
        let line = abs - self.abs_base();
        if line < -(grid.history_size() as i64) || line >= grid.screen_lines() as i64 {
            return None;
        }
        let row = &grid[Line(line as i32)];
        let mut out = String::new();
        for c in 0..grid.columns() {
            let cell = &row[Column(c)];
            if cell.flags.intersects(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER | alacritty_terminal::term::cell::Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            out.push(if cell.c == '\0' { ' ' } else { cell.c });
            out.extend(cell.zerowidth().into_iter().flatten());
        }
        Some(out.trim_end().to_string())
    }

    /// The text an arrangement with contents saves: the main screen and its history, less the
    /// rows a full-screen program left in it (as session restoration saves). While a program
    /// has the alternate screen up, the main screen is saved, not the program's.
    pub fn restorable_text(&self) -> String {
        let grid = self.term.primary_grid();
        let mut out = String::new();
        for line in crate::styled_copy::restorable_lines(grid) {
            let mut text = String::new();
            self.push_row_text(&mut text, &grid[Line(line)]);
            out.push_str(text.trim_end());
            out.push('\n');
        }
        let trimmed = out.trim_end_matches('\n').len();
        out.truncate(trimmed);
        out.push('\n');
        out
    }

    /// The whole buffer as text, oldest line first, trailing spaces trimmed.
    pub fn all_text(&self) -> String {
        let grid = self.term.grid();
        let top = -(grid.history_size() as i32);
        let mut out = String::new();
        for line in top..grid.screen_lines() as i32 {
            let row = &grid[Line(line)];
            let mut text = String::new();
            self.push_row_text(&mut text, row);
            out.push_str(text.trim_end());
            out.push('\n');
        }
        let trimmed = out.trim_end_matches('\n').len();
        out.truncate(trimmed);
        out.push('\n');
        out
    }

    /// iTerm2's Clear Scrollback Buffer (`scrollback_only`) or Clear Buffer (everything but
    /// the cursor line, which moves to the top, as iTerm2 keeps the prompt).
    pub fn clear(&mut self, scrollback_only: bool) {
        self.bump_ticks();
        // Scrolling and clearing push lines into scrollback, so the screen goes first,
        // then the scrollback.
        if !scrollback_only {
            let cursor = self.term.grid().cursor.point;
            if cursor.line.0 > 0 {
                self.term.scroll_up(cursor.line.0 as usize);
            }
            if self.term.screen_lines() > 1 {
                self.term.goto(1, 0);
                self.term.clear_screen(ClearMode::Below);
            }
            self.term.goto(0, cursor.column.0);
        }
        self.term.clear_screen(ClearMode::Saved);
        self.take_tmux_clears();
        self.apply_kitty_ops();
        if !scrollback_only {
            let row1 = self.abs_base() + 1;
            self.active_kitty_mut().remove_placements_ending_at_or_below(row1);
            self.sync_kitty_term_flags();
        }
        self.history_clears_seen = self.term.history_clears;
        self.on_scrollback_cleared();
        self.sync_selection();
    }

    /// iTerm2's Reset (a soft reset, DECSTR): modes, attributes, margins, and charset go back
    /// to their defaults and the text stays. It feeds its own sequences rather than `CSI ! p`:
    /// the menu's Reset also turns off mouse reporting, bracketed paste and focus reports,
    /// which DECSTR keeps.
    pub fn soft_reset(&mut self) {
        // The person's Reset ends a print job that is collecting; it must reach the parser.
        self.print_capture = None;
        self.pointer = None;
        const DECSTR: &[u8] = b"\x1b[?25h\x1b[?1l\x1b>\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\
            \x1b[?2004l\x1b[?1004l\x1b[?1007l\x1b[4l\x1b[0m\x1b[r\x1b[?6l\x1b[?7h\x1b[?2048l\x1b[?1036l\x1b[?80l\x1b(B";
        // Straight to the parser: Literal Controls would print the sequence instead.
        // DECSTBM (the `r`) homes the cursor; a soft reset leaves it where it was.
        let c = self.term.grid().cursor.point;
        let reply = self.feed_raw(DECSTR);
        self.replies.extend(reply);
        let _ = self.feed_raw(format!("\x1b[{};{}H", c.line.0.max(0) + 1, c.column.0 + 1).as_bytes());
        // The ESC in it cancelled any sequence the program left open; the scanner follows (it
        // reads the program's bytes only, so it would still be inside that sequence).
        self.restart_scanner();
        self.repaint_hold_at = None;
        // Key reporting goes back to the profile's: no program flags, no menu choices.
        self.term.clear_keyboard_modes();
        self.term.reset_protected_mode();
        self.term.bidi_explicit = false;
        self.term.bidi_dir = 0;
        self.bidi_explicit = false;
        self.keys = KeyState { literal: self.keys.literal, ..KeyState::new(self.keys.profile_csi_u) };
        self.stuck_keys = Default::default();
        if std::mem::take(&mut self.key_offer_pending) {
            self.requests.push(Request::DismissKeyReportingOffer);
        }
    }

    /// The scanner leaves a string the program left open (an OSC or DCS cut short by its end).
    pub(crate) fn restart_scanner(&mut self) {
        if self.osc.pending.is_some() {
            self.osc.restart();
        }
    }

    /// The program on this screen has ended (an exit, before a restart): everything bound to it
    /// goes (held output, an inline file's question, captures, transfers in progress, drop
    /// registrations, status, host and user the shell reported, an open command mark) and the
    /// terminal leaves what it left on (13q B3, B9): the alternate screen, SGR, charset, an
    /// open hyperlink, the scroll region, origin mode, wrap, insert mode, key reporting, and a
    /// string the scanner was inside. The text, scrollback, marks and images stay.
    pub fn program_ended(&mut self) {
        self.held_output.clear();
        self.inline_hold = None;
        self.anim_backlog.clear();
        self.anim_again = None;
        self.multipart = None;
        self.capture = None;
        self.capture_hold.clear();
        self.print_capture = None;
        self.copy = Default::default();
        self.dnd = Default::default();
        self.kitty.pending = None;
        self.kitty.drop_frame_load();
        self.alt_kitty.pending = None;
        self.alt_kitty.drop_frame_load();
        let had_status = !self.tab_status.is_empty() || self.tab_status.expires_on.is_some();
        self.tab_status_ctl.program_did_exit(&mut self.tab_status);
        self.agent_overlay.reset();
        if had_status {
            self.tab_status_changed();
        }
        // A dead program's OSC 9;4 bar goes with it (13p seam S8, P21), through the one setter so
        // the window redraws.
        self.set_progress(crate::progress::Progress::Stopped);
        // Done and error records outlive the program, so the user can still find out how it
        // ended; the rest go with it.
        self.program_status_bar_reset();
        self.program_status_command_ended();
        self.unicode = Default::default();
        self.exec_failed = false;
        self.pointer = None;
        self.color_sets.clear();
        self.key_labels = Default::default();
        self.ssh_flags = None;
        self.ssh_hooks = Default::default();
        self.shell_mut().host = None;
        self.shell_mut().user = None;
        self.shell_mut().host_local = None;
        self.set_osc7_window(false);
        self.shell_mut().machine_id = None;
        self.marks.program_ended();
        self.restart_scanner();
        // The reset reaches the parser itself (the answers to it are not wanted). DECRST 1049
        // also restores the main screen's saved cursor, so it is sent only to leave the
        // alternate screen, as iTerm2 only shows the main screen here.
        if self.alt_screen() {
            let _ = self.feed_raw(b"\x1b[?1049l");
        }
        let (row, col) = {
            let c = self.term.grid().cursor.point;
            (c.line.0.max(0) + 1, c.column.0 + 1)
        };
        // DECSTBM homes the cursor, so it is put back: the text stays where it was.
        let _ = self.feed_raw(format!("{END_RESET}\x1b[{row};{col}H").as_bytes());
        self.repaint_hold_at = None;
        // The parser has no mode 2031; the scanner's own flag goes off here.
        self.set_color_scheme_reports(false);
        self.restart_scanner();
        self.term.clear_keyboard_modes();
        self.keys = KeyState { literal: self.keys.literal, ..KeyState::new(self.keys.profile_csi_u) };
        self.stuck_keys = Default::default();
        self.key_offer_pending = false;
    }

    /// Whether the program is known to run on another computer: the last host the shell reported
    /// was another one, or the pane runs there (SSH Integration, its pane channel, or tmux of a
    /// remote gateway; iTerm2 0ba18b4ac asks only the host). It only ever refuses; a host that
    /// reads as local grants nothing (14d-G1).
    pub fn session_is_remote(&self) -> bool {
        self.runs_remotely || self.remote_gateway || self.shell().host_local == Some(false)
    }

    /// What an SSH conductor restores when it unhooks (iTerm2's savedState, Decision: the
    /// remote host and the working directory).
    pub fn ssh_saved(&self) -> crate::conductor::SavedState {
        crate::conductor::SavedState { cwd: self.shell().cwd.clone(), host: self.shell().host.clone(), user: self.shell().user.clone(), host_local: self.shell().host_local }
    }

    /// restoreSavedState (`PS:20183-20185`) for what `ssh_saved` kept.
    pub fn restore_ssh_saved(&mut self, s: &crate::conductor::SavedState) {
        self.shell_mut().cwd = s.cwd.clone();
        self.shell_mut().host = s.host.clone();
        self.shell_mut().user = s.user.clone();
        self.shell_mut().host_local = s.host_local;
    }

    pub fn mouse_modes(&self) -> Modes {
        let mode = self.term.mode();
        let tracking = if mode.contains(TermMode::MOUSE_MOTION) {
            Tracking::Any
        } else if mode.contains(TermMode::MOUSE_DRAG) {
            Tracking::Drag
        } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
            Tracking::Click
        } else {
            Tracking::Off
        };
        Modes { tracking, sgr: mode.contains(TermMode::SGR_MOUSE) }
    }

    pub fn text(&self) -> String {
        let grid = self.term.grid();
        let mut out = String::new();
        for row in 0..grid.screen_lines() {
            for col in 0..grid.columns() {
                out.push(grid[Line(row as i32)][Column(col)].c);
            }
            out.push('\n');
        }
        out
    }
}

/// The displayed grid as the selection text model reads it (rows from the oldest line).
impl crate::seltext::Cells for Screen {
    fn width(&self) -> usize {
        self.term.columns()
    }

    fn rows(&self) -> usize {
        let grid = self.term.grid();
        grid.history_size() + grid.screen_lines()
    }

    fn wraps(&self, row: usize) -> bool {
        let grid = self.term.grid();
        let line = Line(row as i32 - grid.history_size() as i32);
        grid[line][Column(grid.columns() - 1)].flags.contains(alacritty_terminal::term::cell::Flags::WRAPLINE)
    }

    /// A cell's text as alacritty's `line_to_string` reads it: the character and its zero-width
    /// ones, nothing for a wide character's spacers, and nothing for the blanks a tab skipped.
    fn push_cell(&self, row: usize, col: usize, out: &mut String) -> bool {
        use alacritty_terminal::term::cell::Flags;
        let grid = self.term.grid();
        let line = Line(row as i32 - grid.history_size() as i32);
        let cells = &grid[line];
        let cell = &cells[Column(col)];
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            return false;
        }
        if cell.c == ' ' {
            // Blanks after a tab up to the next tab stop belong to the tab.
            let mut c = col;
            while c > 0 && cells[Column(c)].c == ' ' && !self.term.is_tab_stop(Column(c)) {
                c -= 1;
                if cells[Column(c)].c == '\t' {
                    return false;
                }
            }
        }
        out.push(cell.c);
        for z in cell.zerowidth().into_iter().flatten() {
            out.push(*z);
        }
        true
    }
}

/// The screen state the menu bar's check marks and enabled items follow (`Screen::menu_facts`).
#[derive(Clone, PartialEq, Debug, Default)]
pub struct MenuFacts {
    /// Terminal State's DEC modes, one bit per `marks::TOGGLES` row.
    modes: u8,
    keyboard: crate::keyproto::Keyboard,
    level: u16,
    literal: bool,
    /// Title, current directory, host and user, hashed together.
    place: u64,
    /// Marks kept, marks ever made, the last command mark, Alert on Next Mark. No names: output
    /// only makes marks (a new serial); a rename is a menu, API or context-menu action that syncs.
    marks: (usize, u32, Option<u32>, bool),
    notes: usize,
    downloads: (usize, bool),
    /// Window requests and queued colors (a tab color) the app has not taken yet.
    queued: (usize, bool),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The field is private to this module, so code here could still write it directly. None
    /// does: the only direct writes are the two setters that decide the flag themselves
    /// (`set_shell_var`, `set_osc7_window`) and `shell_mut`.
    #[test]
    fn no_code_here_writes_the_shell_around_its_setters() {
        let live = include_str!("screen.rs").split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let direct: Vec<&str> = live.lines().filter(|l| (l.contains("self.shell.") || l.contains("&mut self.shell")) && !l.trim_start().starts_with("//")).collect();
        assert_eq!(direct.len(), 3, "{direct:#?}");
    }

    /// `rule_width` before its ASCII shortcut: the tables alone.
    fn rule_width_tables(c: char, rule: &alacritty_terminal::term::WidthRule) -> Option<usize> {
        use unicode_width::UnicodeWidthChar;
        if c == '\u{200B}' {
            return Some(usize::from(rule.zwsp_advances));
        }
        if c.width() == Some(0) {
            return Some(0);
        }
        if is_ignorable(c) {
            return None;
        }
        if crate::widths::is_double_width(c as u32, rule.ambiguous_wide, rule.unicode_version, rule.full_width_flags) {
            return Some(2);
        }
        c.width().map(|w| w.min(1))
    }

    /// Printable ASCII is one cell, never a pictograph or a skin tone, whatever the rule says, so
    /// the shortcut in `rule_width` and the fast paths in `Term` change nothing.
    #[test]
    fn ascii_takes_one_cell_under_every_rule() {
        let versions = [crate::osc1337::profile_unicode(Some(8)), crate::osc1337::profile_unicode(Some(9)), crate::osc1337::profile_unicode(None)];
        for bits in 0..32u8 {
            for version in versions {
                let mut rule = width_rule(&Look::default(), &crate::emu::Rules::default(), 0);
                rule.ambiguous_wide = bits & 1 != 0;
                rule.full_width_flags = bits & 2 != 0;
                rule.zwsp_advances = bits & 4 != 0;
                rule.vs16 = bits & 8 != 0;
                rule.vs16_primary = bits & 16 != 0;
                rule.unicode_version = version;
                for c in ' '..='~' {
                    assert_eq!(rule_width(c, &rule), Some(1), "{c:?} {rule:?}");
                    assert_eq!(rule_width_tables(c, &rule), Some(1), "{c:?} {rule:?}");
                    assert!(!crate::widths::is_extended_pictographic(c as u32), "{c:?}");
                    assert!(!crate::widths::is_skin_tone(c as u32), "{c:?}");
                }
            }
        }
    }

    fn menu_screen() -> Screen {
        let mut s = Screen::new(80, 24);
        s.feed(b"plain text\r\n");
        s
    }

    /// Every fact a menu shows moves the epoch once when it arrives inside plain text.
    #[test]
    fn every_menu_fact_moves_the_epoch() {
        let seqs: &[&[u8]] = &[
            b"\x1b]0;title\x07",
            b"\x1b]7;file://h/tmp\x07",
            b"\x1b[?1h",
            b"\x1b[?2004h",
            b"\x1b[>1u",
            b"\x1b]1337;SetMark\x07",
            b"\x1b]133;A\x07\x1b]133;C\x07\x1b]133;D;0\x07",
            b"\x1b]1337;File=name=eA==;size=1:eA==\x07",
            b"\x1b]1337;SetColors=tab=ff0000\x07",
            b"\x1b]1337;AddAnnotation=note\x07",
            b"\x1b[?1049h",
            b"\x1b[?1004h",
            b"\x1b[?1000h",
            b"\x1b=",
            b"\x1b]1337;RemoteHost=me@host\x07",
            b"\x1b[62;1\"p",
        ];
        for seq in seqs {
            let mut s = menu_screen();
            let before = s.menu_epoch();
            let mut bytes = b"abc".to_vec();
            bytes.extend_from_slice(seq);
            bytes.extend_from_slice(b"def");
            s.feed(&bytes);
            assert_eq!(s.menu_epoch(), before + 1, "{:?}", String::from_utf8_lossy(seq));
        }
    }

    #[test]
    fn plain_output_keeps_the_epoch() {
        let mut s = menu_screen();
        let before = s.menu_epoch();
        for i in 0..1000 {
            s.feed(format!("\x1b[3{}mline {i}\x1b[0m\r\x1b[K\x1b[2;5Hx\x1b[A\x1b[B\x1b[3C\r\n", i % 8).as_bytes());
        }
        // No menu reads a user variable (the audit: workgroup rows follow the pane's workgroup).
        s.feed(b"\x1b]1337;SetUserVar=a=Yg==\x07");
        assert_eq!(s.menu_epoch(), before);
    }

    /// Grid writes that may skip the render marking, as (file under `src`, function, count, why).
    /// Anything else writes through `edit_grid`, `edit_primary_grid` or `term_mut`.
    const RAW_GRID: &[(&str, &str, usize, &str)] = &[
        ("screen.rs", "edit_grid", 1, "the marking helper itself"),
        ("screen.rs", "edit_primary_grid", 1, "the marking helper itself"),
        ("screen.rs", "fold_block", 1, "a row's block id only; no row draws it"),
        ("screen.rs", "set_row_mark", 1, "a row's mark id only; no row draws it"),
        ("screen.rs", "set_row_manual", 1, "a row's manual mark id only; no row draws it"),
        ("marks.rs", "remove_mark", 1, "a row's mark ids only; no row draws them"),
    ];

    /// Every raw grid write in one file's live code, by function: a `grid_mut()` or
    /// `primary_grid_mut()` not reached through `term_mut()`.
    fn raw_grid_writes(text: &str) -> std::collections::BTreeMap<String, Vec<String>> {
        use crate::localfs::tests::{blank_strings, fn_name, live_code};
        let mut found: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        let mut current = String::from("(outside any function)");
        for (i, line) in live_code(text).lines().enumerate() {
            if let Some(name) = fn_name(line) {
                current = name;
            }
            if line.trim_start().starts_with("//") {
                continue;
            }
            let code = blank_strings(line).replace(" ", "");
            let raw = code.matches("grid_mut()").count() - code.matches("term_mut().grid_mut()").count() - code.matches("term_mut().primary_grid_mut()").count();
            for _ in 0..raw {
                found.entry(current.clone()).or_default().push(format!("{}: {}", i + 1, line.trim()));
            }
        }
        found
    }

    fn raw_grid_wrong(file: &str, text: &str, known: &[(&str, &str, usize, &str)]) -> Vec<String> {
        let found = raw_grid_writes(text);
        let mut wrong = Vec::new();
        for (f, sites) in &found {
            match known.iter().find(|(kf, kn, _, _)| *kf == file && kn == f) {
                Some((_, _, n, _)) if *n == sites.len() => {}
                _ => wrong.push(format!("{file} {f}: write through Screen::edit_grid, edit_primary_grid or term_mut, or list it in RAW_GRID with the reason:\n  {}", sites.join("\n  "))),
            }
        }
        for (kf, kn, _, _) in known.iter().filter(|(kf, _, _, _)| *kf == file) {
            if !found.contains_key(*kn) {
                wrong.push(format!("{kf} {kn} is in RAW_GRID but has no raw grid write now: remove it"));
            }
        }
        wrong
    }

    /// A Termurion edit of the grid is not in alacritty's damage, so the row cache would keep
    /// last frame's rows (the final review's I1). Each one marks the rows for the renderer.
    #[test]
    fn raw_grid_writes_mark_the_rows() {
        let all = crate::localfs::tests::sources();
        assert!(all.len() > 400, "every source file is read ({} found)", all.len());
        let mut wrong: Vec<String> = all.iter().flat_map(|(f, t)| raw_grid_wrong(f, t, RAW_GRID)).collect();
        for (kf, _, _, why) in RAW_GRID {
            if !all.iter().any(|(f, _)| f == kf) {
                wrong.push(format!("RAW_GRID names {kf}, which does not exist"));
            }
            assert!(!why.trim().is_empty());
        }
        assert!(wrong.is_empty(), "{} raw grid writes:\n{}", wrong.len(), wrong.join("\n"));
    }

    #[test]
    fn the_grid_guard_catches_planted_writes() {
        let planted = [
            "fn f(&mut self) {\n    self.term.grid_mut().cut_from(Line(0));\n}\n",
            "fn f(&mut self) {\n    let g = self.term.primary_grid_mut();\n}\n",
            "fn f(s: &mut Screen) {\n    s.term.grid_mut()[Line(0)][Column(0)].c = 'x';\n}\n",
            "fn set_row_mark(&mut self) {\n    self.term.primary_grid_mut();\n    self.term.grid_mut();\n}\n",
        ];
        for text in planted {
            assert!(!raw_grid_wrong("screen.rs", text, RAW_GRID).is_empty(), "missed:\n{text}");
        }
        let clean = [
            "fn f(&mut self) {\n    self.term_mut().grid_mut()[Line(0)].set_note(1);\n    self.edit_grid().cut_from(Line(0));\n}\n",
            "fn f() {}\n#[cfg(test)]\nmod tests {\n    fn t(s: &mut Screen) {\n        s.term.grid_mut();\n    }\n}\n",
            "fn f() {\n    // self.term.grid_mut()\n    let _ = \"grid_mut()\";\n}\n",
        ];
        for text in clean {
            assert!(raw_grid_wrong("other.rs", text, &[]).is_empty(), "flagged:\n{text}");
        }
    }

    /// The margin colors of an alternate screen come from each row's edge cells.
    #[test]
    fn edge_backgrounds_are_the_rows_first_and_last_non_default_cells() {
        let mut s = Screen::new(10, 4);
        assert_eq!(s.edge_backgrounds(), vec![(None, None); 4], "a fresh screen is all default");
        let red = s.palette.color(alacritty_terminal::vte::ansi::Color::Indexed(1));
        let blue = s.palette.color(alacritty_terminal::vte::ansi::Color::Indexed(4));
        s.feed(b"\x1b[?1049h\x1b[44m\x1b[2J\x1b[2;1H\x1b[41mX\x1b[0m\x1b[3;1H\x1b[0mY");
        let e = s.edge_backgrounds();
        assert_eq!(e.len(), 4);
        assert_eq!(e[0], (Some(blue), Some(blue)));
        assert_eq!(e[1], (Some(red), Some(blue)));
        assert_eq!(e[2], (None, Some(blue)), "a default first cell is None");
    }

    #[test]
    fn blink_flag_follows_sgr() {
        let mut s = Screen::new(10, 3);
        s.feed(b"\x1b[5ma\x1b[25mb\x1b[6mc\x1b[0md");
        let blinks: Vec<bool> = (0..4).map(|c| s.term.grid()[Line(0)][Column(c)].flags.contains(alacritty_terminal::term::cell::Flags::BLINK)).collect();
        assert_eq!(blinks, [true, false, true, false]);
        // RIS clears the template: "b" after it is not flagged.
        let mut s = Screen::new(10, 3);
        s.feed(b"\x1b[5ma\x1bcb");
        let b = &s.term.grid()[Line(0)][Column(0)];
        assert_eq!(b.c, 'b');
        assert!(!b.flags.contains(alacritty_terminal::term::cell::Flags::BLINK));
    }

    #[test]
    fn has_blinking_text_sees_visible_cells_only() {
        let mut s = Screen::new(10, 2);
        assert!(!s.has_blinking_text());
        s.feed(b"\x1b[5mx");
        assert!(s.has_blinking_text());
        // Two more lines push the row off the screen into history: nothing visible blinks.
        s.feed(b"\x1b[0m\r\ny\r\nz");
        assert!(!s.has_blinking_text());
    }

    thread_local! {
        /// Test seam: every row's cache key becomes this one, as a found hash collision would.
        pub(super) static FORCE_KEY: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    }

    #[test]
    fn a_hash_collision_never_shows_another_rows_order() {
        let mut s = Screen::new(20, 4);
        s.feed("ab \u{5d0}\u{5d1}\r\n\u{5d0}\u{5d1}\u{5d2}  ".as_bytes());
        FORCE_KEY.with(|f| f.set(Some(7)));
        let a = s.row_order(0).unwrap();
        let b = s.row_order(1).unwrap();
        FORCE_KEY.with(|f| f.set(None));
        assert_eq!(&a.lut[..5], &[0, 1, 2, 4, 3]);
        assert_eq!(&b.lut[..3], &[2, 1, 0], "the second row gets its own order, not the first's");
    }

    #[test]
    fn row_orders_are_cached_by_content() {
        use std::sync::Arc;
        let mut s = Screen::new(20, 4);
        s.feed("ab \u{5d0}\u{5d1}\r\nplain".as_bytes());
        let a = s.row_order(0).expect("a Hebrew row has an order");
        assert_eq!(&a.lut[..5], &[0, 1, 2, 4, 3]);
        assert!(Arc::ptr_eq(&a, &s.row_order(0).unwrap()), "same content, same order");
        assert!(s.row_order(1).is_none(), "an English row has none");
        // Rewriting the row changes its order.
        s.feed("\x1b[1;1H\u{5d0}\u{5d1}\u{5d2}  ".as_bytes());
        let b = s.row_order(0).unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!(&b.lut[..3], &[2, 1, 0]);
        // The rules change the answer: off, and off in the alternate screen only.
        s.bidi_rules.enabled = false;
        assert!(s.row_order(0).is_none());
        s.bidi_rules = crate::bidi::Rules { off_in_alternate: true, ..crate::bidi::Rules::default() };
        assert!(s.row_order(0).is_some());
        s.feed(b"\x1b[?1049h");
        s.feed("\u{5d0}\u{5d1}".as_bytes());
        assert!(s.row_order(0).is_none(), "the alternate screen is left alone with the setting");
    }

    #[test]
    fn right_justify_pads_a_detected_rtl_row() {
        let mut s = Screen::new(10, 2);
        s.bidi_rules = crate::bidi::Rules { detect_direction: true, ..crate::bidi::Rules::default() };
        s.feed("\u{5d0}\u{5d1}".as_bytes());
        let o = s.row_order(0).unwrap();
        assert!(o.paragraph_rtl);
        assert_eq!(o.lut.len(), 10, "padded to the pane's width");
        assert_eq!(&o.lut[..2], &[9, 8], "the text sits at the right edge");
        s.bidi_rules.right_justify = false;
        let o = s.row_order(0).unwrap();
        assert_eq!(o.lut.len(), 2);
    }

    #[test]
    fn csi_8_l_writes_text_unreordered() {
        use alacritty_terminal::index::Line;
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b[8l");
        assert!(s.bidi_explicit);
        s.feed("\u{5e9}\u{5dc}\u{5d5}\u{5dd}".as_bytes());
        assert!(!s.term().grid()[Line(0)].rtl(), "explicit mode clears the line's RTL flag");
        assert!(s.row_order(0).is_none(), "explicit-mode row is unreordered");
        assert_eq!(s.logical_col(0, 0), (0, false), "per-cell RTL status is clear");
        // Returning to implicit mode leaves the earlier explicit line unreordered, while a new
        // line written in implicit mode is reordered.
        s.feed(b"\x1b[8h\r\n");
        assert!(!s.bidi_explicit);
        s.feed("\u{5e9}\u{5dc}\u{5d5}\u{5dd}".as_bytes());
        assert!(s.term().grid()[Line(1)].rtl());
        assert!(s.row_order(1).is_some());
        assert!(s.logical_col(1, 0).1);
        assert!(s.row_order(0).is_none());
        // Writing ASCII in explicit mode onto an earlier implicit-mode RTL line clears its sticky flag.
        s.feed(b"\x1b[8l\x1b[2;1Hx");
        assert!(!s.term().grid()[Line(1)].rtl());
        assert!(s.row_order(1).is_none());
    }

    #[test]
    fn scp_sets_the_base_direction() {
        use alacritty_terminal::index::Line;
        use crate::bidi::LineDir;
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b[2 k");
        s.feed("ab \u{5d0}\u{5d1}".as_bytes());
        assert_eq!(LineDir::from_raw(s.term().grid()[Line(0)].bidi_dir()), LineDir::Rtl);
        assert!(s.row_order(0).unwrap().paragraph_rtl);
        s.feed(b"\x1b[0 k\r\n");
        s.feed("ab \u{5d0}\u{5d1}".as_bytes());
        assert_eq!(LineDir::from_raw(s.term().grid()[Line(1)].bidi_dir()), LineDir::Default);
        assert!(!s.row_order(1).unwrap().paragraph_rtl);
        // CSI 1 SP k forces Ltr even when DetectParagraphDirection is on.
        s.bidi_rules.detect_direction = true;
        s.feed(b"\x1b[1 k\r\n");
        s.feed("\u{5d0}\u{5d1} ab".as_bytes());
        assert_eq!(LineDir::from_raw(s.term().grid()[Line(2)].bidi_dir()), LineDir::Ltr);
        assert!(!s.row_order(2).unwrap().paragraph_rtl);
    }

    #[test]
    fn decrqm_8_reports_the_mode() {
        let mut s = Screen::new(20, 4);
        assert_eq!(s.feed(b"\x1b[8$p"), b"\x1b[8;1$y");
        s.feed(b"\x1b[8l");
        assert_eq!(s.feed(b"\x1b[8$p"), b"\x1b[8;2$y");
        s.feed(b"\x1b[8h");
        assert_eq!(s.feed(b"\x1b[8$p"), b"\x1b[8;1$y");
        s.bidi_rules.enabled = false;
        assert_eq!(s.feed(b"\x1b[8$p"), b"\x1b[8;4$y");
    }

    #[test]
    fn the_setting_off_ignores_both() {
        use alacritty_terminal::index::Line;
        use crate::bidi::LineDir;
        let mut s = Screen::new(20, 4);
        s.bidi_rules.honor_bdsm = false;
        s.feed(b"\x1b[8l\x1b[2 k");
        assert!(!s.bidi_explicit);
        s.feed("\u{5d0}\u{5d1} ab".as_bytes());
        assert!(s.term().grid()[Line(0)].rtl());
        assert_eq!(LineDir::from_raw(s.term().grid()[Line(0)].bidi_dir()), LineDir::Default);
        assert!(s.row_order(0).is_some());
        assert_eq!(s.feed(b"\x1b[8$p"), b"\x1b[8;4$y");
    }

    #[test]
    fn reset_restores_implicit_and_default() {
        use crate::bidi::LineDir;
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b[8l\x1b[2 k");
        assert!(s.bidi_explicit);
        assert_eq!(s.bidi_dir(), LineDir::Rtl);
        s.feed(b"\x1bc");
        assert!(!s.bidi_explicit);
        assert_eq!(s.bidi_dir(), LineDir::Default);
        assert_eq!(s.feed(b"\x1b[8$p"), b"\x1b[8;1$y");

        s.feed(b"\x1b[8l\x1b[1 k");
        s.soft_reset();
        assert!(!s.bidi_explicit);
        assert_eq!(s.bidi_dir(), LineDir::Default);
        assert_eq!(s.feed(b"\x1b[8$p"), b"\x1b[8;1$y");
    }

    #[test]
    fn turning_reordering_off_drops_alternate_screen_tables() {
        let mut s = Screen::new(20, 4);
        s.feed("\u{5e9}\u{5dc}\u{5d5}\u{5dd}".as_bytes());
        s.feed(b"\x1b[?1049h");
        s.feed("\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd}".as_bytes());
        assert!(s.row_order(0).is_some(), "precondition: alternate screen is reordered");
        s.bidi_rules.off_in_alternate = true;
        assert!(s.row_order(0).is_none(), "turning off reordering drops alternate-screen table");
        assert_eq!(s.logical_col(0, 0), (0, false));
        s.feed(b"\x1b[?1049l");
        assert!(s.row_order(0).is_some(), "primary screen stays reordered");
    }

    #[test]
    fn synchronized_update_keeps_bidi_order() {
        let mut s = Screen::new(20, 4);
        let persian = "\u{633}\u{644}\u{627}\u{645} \u{62f}\u{646}\u{6cc}\u{627}";
        s.feed(format!("{persian}\r\n").as_bytes());
        let live = s.row_order(0).expect("RTL row is reordered");
        // Opening ?2026 keeps the live row's bidi order while updates are buffered.
        s.feed(format!("\x1b[?2026h\x1b[1;1H\x1b[2Khello world").as_bytes());
        assert_eq!(s.row_order(0), Some(live.clone()));
        s.feed(b"\x1b[?2026l");
        assert!(s.row_order(0).is_none(), "after ?2026l the rewritten LTR row has no bidi order");

        // Rewriting to different RTL + SCP inside ?2026 updates cleanly at ?2026l.
        s.feed(format!("\x1b[1;1H\x1b[2K{persian}\x1b[?2026h\x1b[1;1H\x1b[2K\x1b[2 k\u{5d0}\u{5d1} ab").as_bytes());
        assert_eq!(s.row_order(0), Some(live));
        s.feed(b"\x1b[?2026l");
        let after = s.row_order(0).expect("rewritten RTL row has order");
        assert!(after.paragraph_rtl);
    }

    #[test]
    fn grid_copy_preserves_bidi_line_metadata() {
        use alacritty_terminal::index::Line;
        use crate::bidi::LineDir;
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b[2 k");
        s.feed("ab \u{5d0}\u{5d1}\r\n".as_bytes());
        s.feed(b"\x1b[8l");
        s.feed("\u{5d0}\u{5d1}".as_bytes());
        let snap = crate::screenshot::snapshot(&s);
        assert!(snap.term().grid()[Line(0)].rtl());
        assert_eq!(LineDir::from_raw(snap.term().grid()[Line(0)].bidi_dir()), LineDir::Rtl);
        assert!(snap.row_order(0).unwrap().paragraph_rtl);
        assert!(!snap.term().grid()[Line(1)].rtl());
        assert!(snap.row_order(1).is_none());
    }

    #[test]
    fn mouse_report_maps_visual_to_logical_on_bidi_lines() {
        let persian = "\u{633}\u{644}\u{627}\u{645} \u{62f}\u{646}\u{6cc}\u{627}";
        let mut s = Screen::new(20, 3);
        s.bidi_rules.detect_direction = true;
        s.feed(persian.as_bytes());
        assert!(s.row_order(0).is_some());
        assert_eq!(s.mouse_report_coord(19, 0), (0, 0), "right edge is first letter");
        assert_eq!(s.mouse_report_coord(11, 0), (8, 0), "left end of text is last letter");
        assert!(s.mouse_report_coord(0, 0).0 >= 9, "empty left side is past the text");

        // LTR row is unchanged; live screen row ignores scrollback history.
        let mut s2 = Screen::new(20, 3);
        s2.bidi_rules.detect_direction = true;
        s2.feed(format!("one\r\ntwo\r\nthree\r\n{persian}").as_bytes());
        assert_eq!(s2.term().grid().history_size(), 1);
        assert_eq!(s2.mouse_report_coord(19, 2), (0, 2));
        assert_eq!(s2.mouse_report_coord(19, 1), (19, 1));
        s2.bidi_rules.enabled = false;
        assert_eq!(s2.mouse_report_coord(19, 2), (19, 2));

        // Explicit mode (CSI 8 l) keeps mouse report coordinates 1:1 on an RTL row.
        let mut s3 = Screen::new(20, 3);
        s3.bidi_rules.detect_direction = true;
        s3.feed(b"\x1b[8l");
        s3.feed(persian.as_bytes());
        assert!(s3.row_order(0).is_none());
        assert_eq!(s3.mouse_report_coord(19, 0), (19, 0));
        assert_eq!(s3.mouse_report_coord(0, 0), (0, 0));

        // A double-wide character on a reordered RTL row maps both visual cells to its logical
        // columns (wide base at logical 1, spacer at logical 2).
        let mut s4 = Screen::new(10, 2);
        s4.bidi_rules.detect_direction = true;
        s4.feed("\u{5d0}\u{4e2d}\u{5d1}".as_bytes());
        assert_eq!(s4.mouse_report_coord(9, 0), (0, 0));
        assert_eq!(s4.mouse_report_coord(7, 0), (1, 0));
        assert_eq!(s4.mouse_report_coord(8, 0), (2, 0));
        assert_eq!(s4.mouse_report_coord(6, 0), (3, 0));
    }

    #[test]
    fn set_bidi_state_before_restore_stamps_rows_and_survives_feed() {
        use alacritty_terminal::index::Line;
        use crate::bidi::LineDir;
        let mut explicit = Screen::new(20, 4);
        explicit.set_bidi_state(true, LineDir::Default);
        explicit.feed_restored_sized("ab \u{5d0}\u{5d1}", None, None, Some((12, 4)));
        assert!(explicit.bidi_explicit);
        assert!(!explicit.term().grid()[Line(0)].rtl());
        assert!(explicit.row_order(0).is_none());

        let mut dir_rtl = Screen::new(20, 4);
        dir_rtl.set_bidi_state(false, LineDir::Rtl);
        dir_rtl.feed_restored_sized("ab \u{5d0}\u{5d1}", None, None, Some((12, 4)));
        assert!(!dir_rtl.bidi_explicit);
        assert_eq!(dir_rtl.bidi_dir(), LineDir::Rtl);
        assert!(dir_rtl.term().grid()[Line(0)].rtl());
        assert_eq!(LineDir::from_raw(dir_rtl.term().grid()[Line(0)].bidi_dir()), LineDir::Rtl);
        assert!(dir_rtl.row_order(0).unwrap().paragraph_rtl);

        let mut inert = Screen::new(20, 4);
        inert.set_bidi_state(false, LineDir::Rtl);
        inert.feed_inert("ab \u{5d0}\u{5d1}");
        assert_eq!(inert.bidi_dir(), LineDir::Rtl);
        assert_eq!(LineDir::from_raw(inert.term().grid()[Line(0)].bidi_dir()), LineDir::Rtl);
        assert!(inert.row_order(0).unwrap().paragraph_rtl);
    }

    /// Review M3, `extendPastNulls` (`iTermSelection.m:887-904`): a visual drag on left-to-right
    /// lines extends past the trailing blanks too; on a right-to-left line, whose blanks are on
    /// the left, it does not.
    #[test]
    fn a_bidi_drag_on_ltr_lines_extends_past_trailing_blanks() {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let mut s = Screen::new(10, 3);
        s.feed("ab \u{5d0}\u{5d1}".as_bytes());
        let p = |col: usize| Point::new(Line(0), Column(col));
        s.term_mut().selection = Some(Selection::new(SelectionType::Simple, p(0), Side::Left));
        assert!(s.drag_visual_selection((0, 0, false), (0, 7, false)));
        assert_eq!(s.subs().last().map(|x| (x.end.row, x.end.col)), Some((0, 9)), "{:?}", s.subs());
        // Inside the text nothing moves.
        assert!(s.drag_visual_selection((0, 0, false), (0, 3, true)));
        assert_eq!(s.subs().last().map(|x| x.end.col), Some(4));
        // A right-to-left line keeps the cells swept.
        let mut r = Screen::new(10, 3);
        r.set_bidi_state(false, crate::bidi::LineDir::Rtl);
        r.feed("\u{5d0}\u{5d1} ab".as_bytes());
        assert!(r.row_order(0).unwrap().paragraph_rtl);
        r.term_mut().selection = Some(Selection::new(SelectionType::Simple, p(9), Side::Right));
        assert!(r.drag_visual_selection((0, 9, true), (0, 2, false)));
        let covered: usize = r.subs().iter().map(|x| x.end.col + 1 - x.start.col).sum();
        assert_eq!(covered, 8, "the eight cells swept, no more: {:?}", r.subs());
    }

    #[test]
    fn a_drag_selects_the_cells_the_pointer_covered() {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let mut s = Screen::new(10, 3);
        // Logical "ab " + aleph (3) + bet (4); drawn as visual a b _ bet aleph.
        s.feed("ab \u{5d0}\u{5d1}\r\nplain".as_bytes());
        let p = |col: usize| Point::new(Line(0), Column(col));
        s.term_mut().selection = Some(Selection::new(SelectionType::Simple, p(0), Side::Left));
        // From the left of visual 0 to the right half of visual 3 (the bet).
        assert!(s.drag_visual_selection((0, 0, false), (0, 3, true)));
        assert_eq!(s.term().selection_to_string().as_deref(), Some("ab \u{5d1}"), "the aleph, which the pointer never reached, is left out");
        let sel = s.term().selection.as_ref().unwrap();
        let covered: Vec<usize> = (0..6).filter(|c| sel.covers(p(*c))).collect();
        assert_eq!(covered, vec![0, 1, 2, 4], "the highlight is the same cells");
        // The same drag backwards (end before the anchor) covers the same cells.
        s.term_mut().selection = Some(Selection::new(SelectionType::Simple, p(4), Side::Right));
        assert!(s.drag_visual_selection((0, 3, true), (0, 0, false)));
        assert_eq!(s.term().selection_to_string().as_deref(), Some("ab \u{5d1}"));
        // Across two rows: the rest of the first row in reading order, then the second's start.
        s.term_mut().selection = Some(Selection::new(SelectionType::Simple, p(0), Side::Left));
        assert!(s.drag_visual_selection((0, 3, false), (1, 1, true)));
        assert_eq!(s.term().selection_to_string().as_deref(), Some("\u{5d0}\u{5d1}\npl"), "visual 3 to 9 of row 0, copied in logical order");
        // A drag over rows with no right-to-left text is left to the logical selection.
        let mut t = Screen::new(10, 3);
        t.feed(b"abc\r\ndef");
        assert!(!t.drag_visual_selection((0, 0, false), (1, 2, true)));
    }

    #[test]
    fn output_scrolling_during_a_drag_keeps_the_anchor_and_the_runs() {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let mut s = Screen::new(10, 3);
        s.feed("ab \u{5d0}\u{5d1}\r\nx\r\ny".as_bytes());
        s.term_mut().selection = Some(Selection::new(SelectionType::Simple, Point::new(Line(0), Column(0)), Side::Left));
        s.term_mut().selection.as_mut().unwrap().set_visual_anchor((0, 0, false));
        assert!(s.drag_visual_to((0, 3, true)));
        let want = Some("ab \u{5d1}");
        assert_eq!(s.term().selection_to_string().as_deref(), want);
        // Two lines of output scroll the row into history.
        s.feed(b"\r\nz\r\nw");
        assert_eq!(s.term().selection_to_string().as_deref(), want, "scrolling alone copies only the swept cells");
        let sel = s.term().selection.as_ref().unwrap();
        assert_eq!((0..5).filter(|c| sel.covers(Point::new(Line(-2), Column(*c)))).collect::<Vec<_>>(), vec![0, 1, 2, 4], "and highlights them");
        assert_eq!(s.visual_anchor(), Some((-2, 0, false)), "the anchor stays on the same text");
        // The next move sweeps from the same text, not from whatever now sits on grid line 0.
        assert!(s.drag_visual_to((-2, 4, true)));
        assert_eq!(s.term().selection_to_string().as_deref(), Some("ab \u{5d0}\u{5d1}"));
        assert!(!s.term().selection.as_ref().unwrap().covers(Point::new(Line(0), Column(0))));
    }

    #[test]
    fn visual_runs_leave_with_the_oldest_line() {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let drag = |s: &mut Screen, to: (i32, usize, bool)| {
            s.term_mut().selection = Some(Selection::new(SelectionType::Simple, Point::new(Line(0), Column(0)), Side::Left));
            s.term_mut().selection.as_mut().unwrap().set_visual_anchor((0, 0, false));
            assert!(s.drag_visual_to(to));
        };
        // The alternate screen without scrollback keeps no history: a row scrolled off its top is gone, and so
        // are the runs and the anchor on it. Nothing indexes a line that does not exist.
        let mut s = Screen::with_look(10, 3, Palette::default(), Look { alt_scrollback: false, ..Look::default() });
        s.feed(b"\x1b[?1049h");
        s.feed("ab \u{5d0}\u{5d1}".as_bytes());
        drag(&mut s, (0, 3, true));
        assert_eq!(s.term().selection_to_string().as_deref(), Some("ab \u{5d1}"));
        s.feed(b"\r\n\r\n\r\n\r\n");
        assert_eq!(s.term().selection_to_string(), None, "no row is copied that nobody selected");
        assert!(s.term().selection.is_none());
        assert_eq!(s.visual_anchor(), None);
        // A full scrollback drops its oldest line on every scroll: of two selected rows only
        // the one still in the buffer is copied and highlighted.
        let mut s = Screen::with_scrollback(10, 3, 1);
        s.feed("ab \u{5d0}\u{5d1}\r\nplain".as_bytes());
        drag(&mut s, (1, 2, true));
        s.feed(b"\r\n\r\n\r\n");
        let sel = s.term().selection.as_ref().expect("row 1 is still in the buffer");
        assert!(sel.runs.iter().all(|(a, _)| a.line.0 >= -1), "{:?}", sel.runs);
        assert!(!sel.covers(Point::new(Line(2), Column(0))), "the newest rows are not highlighted");
        let copy = s.term().selection_to_string().unwrap();
        assert!(copy.starts_with("pl") || copy.starts_with("pla"), "{copy:?}");
        assert!(!copy.contains('\u{5d0}'), "{copy:?}");
        let (line, _, _) = s.visual_anchor().unwrap_or((-1, 0, false));
        assert!(line >= -1, "the anchor never leaves the buffer: {line}");
    }

    /// 13o Task 4: with alternate scrollback the oldest-line rules of patch 19 hold on the
    /// alternate grid: a full history drops its oldest row, and the runs and the anchor on it.
    #[test]
    fn visual_runs_leave_with_the_oldest_alternate_line() {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let look = Look { scrollback: 1, alt_scrollback: true, ..Look::default() };
        let mut s = Screen::with_look(10, 3, Palette::default(), look);
        s.feed(b"\x1b[?1049h\x1b[H");
        s.feed("ab \u{5d0}\u{5d1}\r\nplain".as_bytes());
        s.term_mut().selection = Some(Selection::new(SelectionType::Simple, Point::new(Line(0), Column(0)), Side::Left));
        s.term_mut().selection.as_mut().unwrap().set_visual_anchor((0, 0, false));
        assert!(s.drag_visual_to((1, 2, true)));
        s.feed(b"\r\n\r\n\r\n");
        let sel = s.term().selection.as_ref().expect("row 1 is still in the buffer");
        assert!(sel.runs.iter().all(|(a, _)| a.line.0 >= -1), "{:?}", sel.runs);
        let (line, _, _) = s.visual_anchor().unwrap_or((-1, 0, false));
        assert!(line >= -1, "the anchor never leaves the buffer: {line}");
        // Two more scrolls push the oldest line out of the buffer: the selection goes.
        s.feed(b"\r\n\r\n\r\n\r\n");
        assert_eq!(s.term().selection_to_string(), None);
    }

    /// Lines 0..2 of a 3-row primary screen are a scroll region and Scrollback With Status Bar
    /// is off, so a scroll moves only the region's rows: history stays, row 0 is discarded.
    fn in_place_region() -> Screen {
        let mut s = Screen::with_scrollback(10, 3, 100);
        s.set_scrollback_with_status_bar(false);
        s.feed("h2 \u{5d0}\u{5d1}\r\nh1 \u{5d2}\r\nab \u{5d0}\u{5d1}\r\nmid\r\nst \u{5d3}".as_bytes());
        s.feed(b"\x1b[1;2r");
        s
    }

    fn visual_drag(s: &mut Screen, from: (i32, usize, bool), to: (i32, usize, bool)) {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let start = Point::new(Line(from.0), Column(from.1));
        s.term_mut().selection = Some(Selection::new(SelectionType::Simple, start, Side::Left));
        s.term_mut().selection.as_mut().unwrap().set_visual_anchor(from);
        assert!(s.drag_visual_to(to));
    }

    fn runs(s: &Screen) -> Vec<(i32, usize, usize)> {
        let sel = s.term().selection.as_ref().expect("a selection");
        sel.runs.iter().map(|(a, b)| (a.line.0, a.column.0, b.column.0)).collect()
    }

    /// A region that scrolls in place moves only its own rows: runs and the drag anchor inside
    /// it move with them, the ones on its discarded top row go, and history and the rows below
    /// it stay put. Copy, GetSelection's runs and the highlight never reach a line nobody
    /// selected.
    #[test]
    fn visual_runs_follow_an_in_place_region_scroll() {
        // Across the region's top: a history line and region row 0. The history run stays;
        // row 0's text is discarded, so its run goes.
        let mut s = in_place_region();
        visual_drag(&mut s, (-1, 0, false), (0, 9, true));
        assert_eq!(runs(&s), vec![(-1, 0, 9), (0, 0, 9)]);
        s.feed(b"\x1b[2;1H\n");
        assert_eq!(runs(&s), vec![(-1, 0, 9)], "history does not move");
        assert_eq!(s.term().selection_to_string().as_deref().map(str::trim_end), Some("h1 \u{5d2}"));
        assert_eq!(s.visual_anchor(), Some((-1, 0, false)));
        // Inside the region: row 1 moves up to row 0; row 0's run goes, and the anchor on it
        // stops at the region's top instead of jumping into history.
        let mut s = in_place_region();
        visual_drag(&mut s, (0, 0, false), (1, 2, true));
        s.feed(b"\x1b[2;1H\n");
        assert_eq!(runs(&s), vec![(0, 0, 2)]);
        assert_eq!(s.term().selection_to_string().as_deref(), Some("mid"));
        let (line, _, _) = s.visual_anchor().expect("the drag goes on");
        assert!(line >= 0, "the anchor never jumps into history: {line}");
        // A second scroll discards that row too: nothing selected is left.
        s.feed(b"\n");
        assert!(s.term().selection.is_none());
        assert_eq!(s.term().selection_to_string(), None);
        // Across the region's bottom: the status line below it stays put.
        let mut s = in_place_region();
        visual_drag(&mut s, (1, 0, false), (2, 9, true));
        s.feed(b"\x1b[2;1H\n");
        assert_eq!(runs(&s), vec![(0, 0, 9), (2, 0, 9)]);
        assert_eq!(s.term().selection_to_string().as_deref().map(|t| t.lines().map(str::trim_end).collect::<Vec<_>>()), Some(vec!["mid", "st \u{5d3}"]));
        // Below the region only: nothing moves.
        let mut s = in_place_region();
        visual_drag(&mut s, (2, 0, false), (2, 9, true));
        s.feed(b"\x1b[2;1H\n");
        assert_eq!(runs(&s), vec![(2, 0, 9)]);
        assert_eq!(s.visual_anchor(), Some((2, 0, false)));
    }

    /// A reverse index at the top of a region scrolls only the region down (history never
    /// moves when the screen scrolls down): a selection on a history line stays on it.
    #[test]
    fn selections_on_history_stay_when_a_region_scrolls_down() {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let mut s = in_place_region();
        visual_drag(&mut s, (-1, 0, false), (-1, 9, true));
        s.feed(b"\x1b[1;1H\x1bM");
        assert_eq!(runs(&s), vec![(-1, 0, 9)]);
        assert_eq!(s.visual_anchor(), Some((-1, 0, false)));
        assert_eq!(s.term().selection_to_string().as_deref().map(str::trim_end), Some("h1 \u{5d2}"));
        // A logical selection on history stays too, with the region over the whole screen.
        let mut s = Screen::with_scrollback(10, 3, 100);
        s.feed(b"old\r\na\r\nb\r\nc");
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(-1), Column(0)), Side::Left);
        sel.update(Point::new(Line(-1), Column(2)), Side::Right);
        s.term_mut().selection = Some(sel);
        s.feed(b"\x1b[1;1H\x1bM");
        assert_eq!(s.term().selection_to_string().as_deref(), Some("old"));
    }

    /// Replace Selection rewrites whole lines, so a visual selection must read them all: a drag
    /// that skips the aleph inside the line is refused, one over the whole line is allowed.
    #[test]
    fn visual_selection_is_whole_lines_only_when_the_runs_cover_them() {
        use alacritty_terminal::index::{Column, Line, Point};
        let mut s = Screen::new(10, 3);
        s.feed("ab \u{5d0}\u{5d1}\r\nplain".as_bytes());
        let (a, b) = (Point::new(Line(0), Column(0)), Point::new(Line(0), Column(4)));
        // Visual 0..4 shows logical 0, 1, 2 and the bet (4): the aleph (3) is skipped.
        visual_drag(&mut s, (0, 0, false), (0, 3, true));
        assert_eq!(runs(&s), vec![(0, 0, 2), (0, 4, 4)]);
        assert!(!s.visual_selection_is_whole_lines(a, b), "lines nobody selected are not rewritten");
        visual_drag(&mut s, (0, 0, false), (0, 9, true));
        assert!(s.visual_selection_is_whole_lines(a, b));
        // A logical selection is checked by the caller's whole-line rule alone.
        s.term_mut().selection.as_mut().unwrap().update(b, alacritty_terminal::index::Side::Right);
        assert!(s.visual_selection_is_whole_lines(a, b));
    }

    /// The copy, a line per row with the padding trimmed.
    fn copied(s: &Screen) -> Option<Vec<String>> {
        s.term().selection_to_string().map(|t| t.lines().map(|l| l.trim_end().to_string()).collect())
    }

    /// Every run and the drag anchor sit on a line the buffer holds, and the highlight
    /// (`selection_spans`) is the runs.
    fn in_buffer(s: &Screen) {
        let (top, bottom) = (s.term().topmost_line().0, s.term().bottommost_line().0);
        if let Some(sel) = s.term().selection.as_ref() {
            assert!(sel.runs.iter().all(|(a, _)| a.line.0 >= top && a.line.0 <= bottom), "{:?} outside {top}..={bottom}", sel.runs);
        }
        if let Some((line, _, _)) = s.visual_anchor() {
            assert!(line >= top && line <= bottom, "anchor {line} outside {top}..={bottom}");
        }
        let spans = crate::styled_copy::selection_spans(s).0;
        assert!(spans.iter().all(|(l, _, _)| *l >= top && *l <= bottom), "{spans:?}");
    }

    /// A height-only shrink with the cursor high cuts the rows below the new bottom: runs on
    /// them go (the selection with them when nothing is left), and a later grow never
    /// highlights, copies or reports the fresh rows put there.
    #[test]
    fn a_shrink_with_the_cursor_high_drops_the_cut_rows() {
        let five = || {
            let mut s = Screen::new(10, 5);
            s.feed("r0\r\nr1\r\nr2 \u{5d0}\u{5d1}\r\nr3 \u{5d2}\u{5d3}\r\nr4 \u{5d4}\x1b[H".as_bytes());
            s
        };
        // Only the cut rows selected: nothing is left.
        let mut s = five();
        visual_drag(&mut s, (3, 0, false), (4, 9, true));
        s.resize(10, 3);
        in_buffer(&s);
        assert!(s.term().selection.is_none());
        assert_eq!(s.term().selection_to_string(), None);
        assert_eq!(s.visual_anchor(), None);
        s.resize(10, 5);
        assert!(s.term().selection.is_none(), "the fresh rows are not selected");
        assert!(crate::styled_copy::selection_spans(&s).0.is_empty());
        // Across the new bottom: row 2 stays as it was, row 3's run goes.
        let mut s = five();
        visual_drag(&mut s, (2, 0, false), (3, 9, true));
        s.resize(10, 3);
        in_buffer(&s);
        assert_eq!(runs(&s), vec![(2, 0, 9)]);
        assert_eq!(copied(&s), Some(vec!["r2 \u{5d0}\u{5d1}".to_string()]));
        assert_eq!(s.visual_anchor(), Some((2, 0, false)));
        s.resize(10, 5);
        assert_eq!(runs(&s), vec![(2, 0, 9)], "the rows grown back are not selected");
        assert_eq!(copied(&s), Some(vec!["r2 \u{5d0}\u{5d1}".to_string()]));
    }

    /// ConPTY adds rows below its cursor when the window grows and pulls no scrollback down, so a
    /// pty-backed screen does the same: the prompt stays on the row ConPTY addresses.
    #[test]
    fn a_pty_screen_grows_below_its_cursor_without_pulling_history() {
        let fill = |pty: bool| {
            let mut s = Screen::new(10, 3);
            s.pty_backed = pty;
            s.feed(b"a\r\nb\r\nc\r\nd\r\ne\r\n$ ");
            s
        };
        let rows = |s: &Screen| (0..s.term().screen_lines() as i32).map(|l| s.line_text(l)).collect::<Vec<_>>();
        let mut s = fill(true);
        assert_eq!(rows(&s), ["d", "e", "$"]);
        let history = s.term().history_size();
        s.resize(10, 6);
        assert_eq!(rows(&s), ["d", "e", "$", "", "", ""]);
        assert_eq!(s.term().grid().cursor.point.line.0, 2, "the cursor stays on its row");
        assert_eq!(s.term().history_size(), history, "the scrollback is untouched");
        // Shrinking pushes the top out, as ConPTY's does with the cursor at the bottom.
        s.resize(10, 2);
        assert_eq!(rows(&s), ["e", "$"]);
        // Other screens keep the usual behavior: history comes back into view.
        let mut s = fill(false);
        s.resize(10, 6);
        assert_eq!(rows(&s), ["a", "b", "c", "d", "e", "$"]);
        assert_eq!(s.term().grid().cursor.point.line.0, 5);
    }

    /// Widening unwraps lines. ConPTY keeps the top of its screen where it is and the prompt moves
    /// up with its text, so a pty-backed screen pulls nothing down from history either.
    #[test]
    fn a_pty_screen_widens_without_pulling_history() {
        let fill = |pty: bool| {
            let mut s = Screen::new(5, 4);
            s.pty_backed = pty;
            s.feed(b"aaaaabbbbb\r\nccccceeeee\r\nfffff\r\n$ ");
            s
        };
        let rows = |s: &Screen| (0..s.term().screen_lines() as i32).map(|l| s.line_text(l)).collect::<Vec<_>>();
        let mut s = fill(true);
        assert_eq!(rows(&s), ["ccccceeeee", "eeeee", "fffff", "$"], "rows are joined with their wrapped rest");
        s.resize(10, 4);
        assert_eq!(rows(&s), ["ccccceeeee", "fffff", "$", ""]);
        assert_eq!(s.term().grid().cursor.point.line.0, 2, "the prompt moved up with its text");
        let mut s = fill(false);
        s.resize(10, 4);
        assert_eq!(rows(&s), ["aaaaabbbbb", "ccccceeeee", "fffff", "$"]);
        assert_eq!(s.term().grid().cursor.point.line.0, 3);
    }

    /// Narrowing wraps lines. ConPTY keeps the top of its screen where it is: the text moves down
    /// into the blank rows under the cursor first, and the cursor goes with it.
    #[test]
    fn a_pty_screen_narrows_into_the_rows_below_its_cursor() {
        let fill = |pty: bool| {
            let mut s = Screen::new(10, 6);
            s.pty_backed = pty;
            s.feed(b"aaaaabbbbb\r\n$ ");
            s
        };
        let rows = |s: &Screen| (0..s.term().screen_lines() as i32).map(|l| s.line_text(l)).collect::<Vec<_>>();
        let mut s = fill(true);
        s.resize(5, 6);
        assert_eq!(rows(&s), ["aaaaabbbbb", "bbbbb", "$", "", "", ""]);
        assert_eq!(s.term().grid().cursor.point.line.0, 2, "the prompt moved down with its text");
        // Filled to the bottom, the top rows go into history instead.
        let mut s = Screen::new(10, 3);
        s.pty_backed = true;
        s.feed(b"x\r\naaaaabbbbb\r\n$ ");
        s.resize(5, 3);
        assert_eq!(s.term().grid().cursor.point.line.0, 2);
        assert_eq!(s.line_text(2), "$");
    }

    /// The alternate screen without scrollback keeps no history: a shrink with the cursor at the bottom pushes
    /// its top rows out, and the runs and the anchor on them go.
    #[test]
    fn a_shrink_at_the_bottom_of_the_alternate_screen_drops_its_top_rows() {
        let five = || {
            let mut s = Screen::with_look(10, 5, Palette::default(), Look { alt_scrollback: false, ..Look::default() });
            s.feed(b"\x1b[?1049h");
            s.feed("a0 \u{5d0}\r\na1 \u{5d1}\r\na2 \u{5d2}\r\na3\r\na4".as_bytes());
            s
        };
        let mut s = five();
        visual_drag(&mut s, (0, 0, false), (1, 9, true));
        s.resize(10, 3);
        in_buffer(&s);
        assert!(s.term().selection.is_none());
        assert_eq!(s.term().selection_to_string(), None);
        // Across the top: row 2 moves up to row 0 and stays selected; the anchor's row is gone.
        let mut s = five();
        visual_drag(&mut s, (1, 0, false), (2, 9, true));
        s.resize(10, 3);
        in_buffer(&s);
        assert_eq!(runs(&s), vec![(0, 0, 9)]);
        assert_eq!(copied(&s), Some(vec!["a2 \u{5d2}".to_string()]));
        assert_eq!(s.visual_anchor(), None, "the press row is gone");
        assert!(!s.drag_visual_to((0, 4, true)), "no drag goes on from a row that is gone");
    }

    /// A full scrollback loses its oldest lines when a shrink at the bottom pushes rows into
    /// it: runs and the anchor on them go, the rest move up with their text.
    #[test]
    fn a_shrink_with_a_full_scrollback_drops_the_oldest_lines() {
        let filled = || {
            let mut s = Screen::with_scrollback(10, 5, 1);
            s.feed("h0\r\ns0 \u{5d0}\r\ns1 \u{5d1}\r\ns2\r\ns3\r\ns4".as_bytes());
            assert_eq!(s.term().topmost_line().0, -1);
            s
        };
        let mut s = filled();
        visual_drag(&mut s, (-1, 0, false), (0, 9, true));
        s.resize(10, 3);
        in_buffer(&s);
        assert!(s.term().selection.is_none());
        assert_eq!(s.term().selection_to_string(), None);
        let mut s = filled();
        visual_drag(&mut s, (0, 0, false), (1, 9, true));
        s.resize(10, 3);
        in_buffer(&s);
        assert_eq!(runs(&s), vec![(-1, 0, 9)]);
        assert_eq!(copied(&s), Some(vec!["s1 \u{5d1}".to_string()]));
        assert_eq!(s.visual_anchor(), None);
        // A grow pulls history back: the run moves down with its text.
        s.resize(10, 5);
        in_buffer(&s);
        assert_eq!(copied(&s), Some(vec!["s1 \u{5d1}".to_string()]));
    }

    /// A width change (with or without a height change, and the reflow it brings) clears a
    /// visual selection as alacritty clears any selection: nothing maps cell for cell.
    #[test]
    fn a_width_change_clears_a_visual_selection() {
        for (cols, rows) in [(12, 3), (4, 3), (12, 5), (4, 2)] {
            let mut s = Screen::new(10, 3);
            s.feed("ab \u{5d0}\u{5d1}\r\nplain".as_bytes());
            visual_drag(&mut s, (0, 0, false), (1, 3, true));
            s.resize(cols, rows);
            assert!(s.term().selection.is_none(), "{cols}x{rows}");
            assert_eq!(s.term().selection_to_string(), None);
            assert_eq!(s.visual_anchor(), None);
            assert!(crate::styled_copy::selection_spans(&s).0.is_empty());
        }
    }

    /// Clearing scrollback, the screen or the lines under a visual selection, a reset, a
    /// screen switch and Clear To Mark leave it exact or clear it: no run or anchor points at
    /// a row that moved or went.
    #[test]
    fn clears_resets_and_screen_switches_keep_a_visual_selection_exact_or_clear_it() {
        let fresh = || {
            let mut s = Screen::with_scrollback(10, 3, 100);
            s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
            s.feed("h \u{5d0}\r\nx\r\ny \u{5d1}\r\nz".as_bytes());
            assert_eq!(s.term().topmost_line().0, -1);
            s
        };
        // Clear scrollback: a selection on the screen stays on its text; one reaching into
        // history goes.
        let mut s = fresh();
        visual_drag(&mut s, (1, 0, false), (1, 9, true));
        s.feed(b"\x1b[3J");
        assert_eq!(runs(&s), vec![(1, 0, 9)]);
        assert_eq!(copied(&s), Some(vec!["y \u{5d1}".to_string()]));
        let mut s = fresh();
        visual_drag(&mut s, (-1, 0, false), (1, 9, true));
        s.feed(b"\x1b[3J");
        assert!(s.term().selection.is_none());
        // The rest clear it.
        for (what, bytes) in [
            ("clear screen", &b"\x1b[2J"[..]),
            ("erase above", b"\x1b[3;1H\x1b[1J"),
            ("erase below", b"\x1b[1;1H\x1b[0J"),
            ("erase line", b"\x1b[2;1H\x1b[2K"),
            ("reset", b"\x1bc"),
            ("alternate screen", b"\x1b[?1049h"),
        ] {
            let mut s = fresh();
            visual_drag(&mut s, (1, 0, false), (1, 9, true));
            s.feed(bytes);
            assert!(s.term().selection.is_none(), "{what}");
            assert_eq!(s.visual_anchor(), None, "{what}");
            in_buffer(&s);
        }
        // Clear To Mark cuts rows and moves the cursor row to the top.
        let mut s = fresh();
        visual_drag(&mut s, (1, 0, false), (1, 9, true));
        s.clear_from(0);
        assert!(s.term().selection.is_none(), "clear to mark");
        in_buffer(&s);
    }

    #[test]
    fn pointer_maps_through_the_order() {
        let mut s = Screen::new(10, 3);
        s.feed("ab \u{5d0}\u{5d1}\r\nplain".as_bytes());
        // Visual column 4 shows the aleph (logical 3); visual 3 shows the bet (logical 4).
        assert_eq!(s.logical_col(0, 4), (3, true));
        assert_eq!(s.logical_col(0, 3), (4, true));
        assert_eq!(s.logical_col(0, 1), (1, false));
        assert_eq!(s.visual_col(0, 3), 4);
        assert_eq!(s.visual_col(0, 9), 9, "past the text: itself");
        // A row with no right-to-left text maps to itself.
        assert_eq!(s.logical_col(1, 3), (3, false));
        assert_eq!(s.visual_col(1, 3), 3);
        // A drag from visual column 4 to 3 (the right half of 4 to the left half of 3, as the
        // pointer's sides turn over in a right-to-left cell) selects logical columns 3 and 4.
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let side = |right: bool, rtl: bool| if right != rtl { Side::Right } else { Side::Left };
        let (a, a_rtl) = s.logical_col(0, 4);
        let (b, b_rtl) = s.logical_col(0, 3);
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(a)), side(true, a_rtl));
        sel.update(Point::new(Line(0), Column(b)), side(false, b_rtl));
        s.term_mut().selection = Some(sel);
        assert_eq!(s.term().selection_to_string().as_deref(), Some("\u{5d0}\u{5d1}"), "the copy is logical, as the program wrote it");
        // The highlight pieces of that selection cover visual 3 and 4 as one.
        assert_eq!(s.visual_runs(0, 3..5), vec![3..5]);
        assert_eq!(s.visual_runs(0, 3..4), vec![4..5]);
    }

    /// A click or hover on a visual cell acts on the cell shown there: its OSC 8 link, never a
    /// neighbour's.
    #[test]
    fn links_under_the_pointer_are_the_ones_shown() {
        use alacritty_terminal::index::{Column, Line, Point};
        let mut s = Screen::new(10, 2);
        s.feed("ab \x1b]8;;https://one.test\x1b\\\u{5d0}\x1b]8;;\x1b\\\x1b]8;;https://two.test\x1b\\\u{5d1}\x1b]8;;\x1b\\".as_bytes());
        let link_at = |s: &Screen, visual: usize| {
            let (logical, _) = s.logical_col(0, visual);
            s.term().grid()[Point::new(Line(0), Column(logical))].hyperlink().map(|h| h.uri().to_string())
        };
        // The aleph (link one) is drawn at visual 4, the bet (link two) at visual 3.
        assert_eq!(link_at(&s, 4).as_deref(), Some("https://one.test"));
        assert_eq!(link_at(&s, 3).as_deref(), Some("https://two.test"));
        assert_eq!(s.logical_col(0, 4).0, 3, "a click on the cell shown acts on its logical character");
        assert_eq!(link_at(&s, 1), None);
    }

    #[test]
    fn right_justify_follows_iterm2() {
        let row = |detect: bool, justify: bool| {
            let mut s = Screen::new(6, 2);
            s.bidi_rules = crate::bidi::Rules { enabled: true, detect_direction: detect, right_justify: justify, off_in_alternate: false, honor_bdsm: true };
            s.feed("\u{5d0}\u{5d1}".as_bytes());
            s.row_order(0).unwrap().lut.clone()
        };
        // Both switches: the paragraph pads to the right edge, the fill reversed.
        assert_eq!(row(true, true), vec![5, 4, 3, 2, 1, 0]);
        // iTerm2 needs both: no padding with either off.
        assert_eq!(row(true, false), vec![1, 0]);
        // Detection off: the paragraph is left to right, so the fill follows in order and the text stays left.
        assert_eq!(row(false, true), vec![1, 0, 2, 3, 4, 5]);
    }

    #[test]
    fn the_order_cache_is_bounded() {
        let mut s = Screen::new(20, 3);
        for i in 0..400u32 {
            let c = char::from_u32(0x5d0 + i % 27).unwrap();
            s.feed(format!("\r\n{c}{c}{i}").as_bytes());
            for line in 0..3 {
                let _ = s.row_order(line);
            }
        }
        assert!(s.bidi_cache.borrow().len() <= 4 * 3 + 3, "{}", s.bidi_cache.borrow().len());
    }

    /// Security: only the grid's own draw and the pointer mapping ask for an order. Tab bars,
    /// title bars, status bars, find bars and popups never reorder Termurion's own text.
    #[test]
    fn chrome_is_never_reordered() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let mut files = Vec::new();
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        let allowed = ["bidi.rs", "screen.rs", "scene.rs"];
        for f in files {
            let name = f.file_name().unwrap().to_string_lossy().to_string();
            let text = std::fs::read_to_string(&f).unwrap();
            let calls = text.contains("bidi::order(") || text.contains(".row_order(");
            assert!(!calls || allowed.contains(&name.as_str()), "{} reorders text outside the grid", f.display());
        }
    }

    #[test]
    fn blink_allowed_follows_the_look() {
        assert!(!Look::default().blink_allowed, "the stock profile's Blink Allowed is off");
        let s = Screen::with_look(10, 2, Palette::default(), Look { blink_allowed: true, ..Look::default() });
        assert!(s.blink_allowed);
        let mut s = Screen::new(10, 2);
        assert!(!s.blink_allowed);
        s.set_look(Look { blink_allowed: true, ..Look::default() });
        assert!(s.blink_allowed);
    }

    #[test]
    fn program_blink_needs_permission() {
        let look = |allow| Look { cursor_blink: false, blink_change: allow, ..Look::default() };
        let mut s = Screen::with_look(80, 24, Palette::default(), look(false));
        s.feed(b"\x1b[1 q");
        assert_eq!(s.term().cursor_style().shape, CursorShape::Block);
        assert!(!s.cursor_blinks());
        s.feed(b"\x1b[?12h");
        assert!(!s.cursor_blinks());
        s.feed(b"\x1b[5 q");
        assert_eq!(s.term().cursor_style().shape, CursorShape::Beam);
        assert!(!s.cursor_blinks());
        let mut s = Screen::with_look(80, 24, Palette::default(), look(true));
        s.feed(b"\x1b[1 q");
        assert!(s.cursor_blinks());
        s.feed(b"\x1b[2 q");
        assert!(!s.cursor_blinks());
        s.feed(b"\x1b[?12h");
        assert!(s.cursor_blinks());
        s.feed(b"\x1b[?12l");
        assert!(!s.cursor_blinks());
        s.feed(b"\x1b[?12h\x1b[0 q");
        assert!(!s.cursor_blinks(), "DECSCUSR 0 is the profile's blink");
        // Turning the permission off keeps the program's shape.
        s.feed(b"\x1b[6 q");
        s.set_look(look(false));
        assert_eq!(s.term().cursor_style().shape, CursorShape::Beam);
        s.feed(b"\x1b[?12h");
        assert!(!s.cursor_blinks());
        // RIS restores the profile in every case.
        s.set_look(look(true));
        s.feed(b"\x1b[1 q\x1bc");
        assert!(!s.cursor_blinks());
        assert_eq!(s.term().cursor_style().shape, Look::default().cursor_shape);
    }

    /// 13l P15: a program's underline style and color are per cell, bounded and reset.
    #[test]
    fn underline_state_is_bounded_and_reset() {
        use alacritty_terminal::term::cell::Flags;
        let cell = |s: &Screen, col: usize| {
            let g = s.term().grid();
            g[alacritty_terminal::index::Point::new(alacritty_terminal::index::Line(0), alacritty_terminal::index::Column(col))].clone()
        };
        let mut s = Screen::new(80, 24);
        // Colon and semicolon forms of SGR 58 and the 4:x styles reach the cells.
        s.feed(b"\x1b[4:3;58:2::255:0:0mA\x1b[58;2;1;2;3mB\x1b[4:4mC\x1b[4:5mD\x1b[4:2mE\x1b[0mF");
        assert!(cell(&s, 0).flags.contains(Flags::UNDERCURL));
        assert_eq!(cell(&s, 0).underline_color(), Some(alacritty_terminal::vte::ansi::Color::Spec(alacritty_terminal::vte::ansi::Rgb { r: 255, g: 0, b: 0 })));
        assert_eq!(cell(&s, 1).underline_color(), Some(alacritty_terminal::vte::ansi::Color::Spec(alacritty_terminal::vte::ansi::Rgb { r: 1, g: 2, b: 3 })));
        assert!(cell(&s, 2).flags.contains(Flags::DOTTED_UNDERLINE));
        assert!(cell(&s, 3).flags.contains(Flags::DASHED_UNDERLINE));
        assert!(cell(&s, 4).flags.contains(Flags::DOUBLE_UNDERLINE));
        assert!(!cell(&s, 5).flags.intersects(Flags::ALL_UNDERLINES) && cell(&s, 5).underline_color().is_none(), "SGR 0 clears both");
        // SGR 59 and 24 clear each on its own.
        s.feed(b"\r\x1b[4;58;5;9mA\x1b[59mB\x1b[24mC\x1b[0m");
        assert!(cell(&s, 0).underline_color().is_some());
        assert!(cell(&s, 1).flags.contains(Flags::UNDERLINE) && cell(&s, 1).underline_color().is_none());
        assert!(!cell(&s, 2).flags.intersects(Flags::ALL_UNDERLINES));
        // RIS clears the pen; an erase draws no underline color.
        s.feed(b"\x1b[4;58;5;9m\x1bc\rX");
        assert!(!cell(&s, 0).flags.intersects(Flags::ALL_UNDERLINES) && cell(&s, 0).underline_color().is_none());
        s.feed(b"\x1b[4;58;5;9m\x1b[2J\x1b[H");
        assert!(cell(&s, 0).underline_color().is_none());
        // Out of range values and a pseudo-random SGR stream never panic.
        s.feed(b"\x1b[0m\x1b[58:5:300mA\x1b[58:2:::999mB\x1b[4:9mC\x1b[0m");
        // Out of range values set no wrong color: A and B carry none, and an unknown 4:n is ignored.
        assert!(cell(&s, 0).underline_color().is_none() && cell(&s, 1).underline_color().is_none());
        assert!(!cell(&s, 2).flags.intersects(Flags::ALL_UNDERLINES));
        let mut seed = 12345u32;
        let mut bytes = Vec::new();
        for _ in 0..5000 {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            let n = (seed >> 16) % 70;
            bytes.extend_from_slice(format!("\x1b[{n}m").as_bytes());
        }
        s.feed(&bytes);
        s.feed(b"\x1bc");
        assert_eq!(s.term().columns(), 80);
    }

    #[test]
    fn sgr_53_sets_and_55_clears_overline() {
        use alacritty_terminal::term::cell::Flags;
        let cell = |s: &Screen, col: usize| {
            let g = s.term().grid();
            g[alacritty_terminal::index::Point::new(alacritty_terminal::index::Line(0), alacritty_terminal::index::Column(col))].clone()
        };
        let mut s = Screen::new(80, 24);
        s.feed(b"a\x1b[53mbc\x1b[55md\x1b[53me\x1b[0mf");
        let got: Vec<bool> = (0..6).map(|c| cell(&s, c).flags.contains(Flags::OVERLINE)).collect();
        assert_eq!(got, vec![false, true, true, false, true, false]);
        // Coexists with underline color and clears on RIS.
        s.feed(b"\r\x1b[53;58:5:3mX\x1b[55mY");
        assert!(cell(&s, 0).flags.contains(Flags::OVERLINE) && cell(&s, 0).underline_color().is_some());
        assert!(!cell(&s, 1).flags.contains(Flags::OVERLINE) && cell(&s, 1).underline_color().is_some());
        s.feed(b"\x1b[53m\x1bc\rZ");
        assert!(!cell(&s, 0).flags.contains(Flags::OVERLINE));
    }

    #[test]
    fn overline_survives_dwl() {
        use alacritty_terminal::term::cell::Flags;
        let cell = |s: &Screen, col: usize| {
            let g = s.term().grid();
            g[alacritty_terminal::index::Point::new(alacritty_terminal::index::Line(0), alacritty_terminal::index::Column(col))].clone()
        };
        let mut s = Screen::new(20, 4);
        // Double-width CJK character + its WIDE_CHAR_SPACER both carry OVERLINE so the line is continuous.
        // DECDWL (ESC # 6) is not implemented in Termurion yet, and must not disturb the overline flag.
        s.feed("\x1b#6\x1b[53m\u{4e16}\x1b[55mA".as_bytes());
        assert!(cell(&s, 0).flags.contains(Flags::WIDE_CHAR | Flags::OVERLINE));
        assert!(cell(&s, 1).flags.contains(Flags::WIDE_CHAR_SPACER | Flags::OVERLINE));
        assert!(!cell(&s, 2).flags.contains(Flags::OVERLINE));
        s.feed(b"\r\n\x1b[53mab\x1b#6\x1b[55mc");
        let g = s.term().grid();
        assert!(g[alacritty_terminal::index::Point::new(alacritty_terminal::index::Line(1), alacritty_terminal::index::Column(0))].flags.contains(Flags::OVERLINE));
        assert!(g[alacritty_terminal::index::Point::new(alacritty_terminal::index::Line(1), alacritty_terminal::index::Column(1))].flags.contains(Flags::OVERLINE));
        assert!(!g[alacritty_terminal::index::Point::new(alacritty_terminal::index::Line(1), alacritty_terminal::index::Column(2))].flags.contains(Flags::OVERLINE));
    }

    #[test]
    fn exfiltrated_follows_iterm2() {
        let mut s = Screen::new(80, 24);
        let p = |k: &str, v: &str| (k.to_string(), v.to_string());
        assert_eq!(s.exfiltrated(None), vec![]);
        s.env = Some(vec![p("A", "1"), p("B", "2"), p("A", "3")]);
        assert_eq!(s.exfiltrated(Some(&["A"])), vec![p("A", "1"), p("A", "3")]);
        assert_eq!(s.exfiltrated(None), vec![p("A", "1"), p("B", "2"), p("A", "3")]);
        assert_eq!(s.exfiltrated(Some(&[])), vec![]);
    }

    #[test]
    fn answers_background_color_query() {
        let mut s = Screen::new(80, 24);
        let reply = String::from_utf8(s.feed(b"\x1b]11;?\x07")).unwrap();
        let bg = s.palette.bg;
        let want = format!("rgb:{0:02x}{0:02x}/{1:02x}{1:02x}/{2:02x}{2:02x}", bg.r, bg.g, bg.b);
        assert!(reply.contains(&want), "{reply:?} vs {want}");
    }

    #[test]
    fn answers_text_area_size_query() {
        let mut s = Screen::new(80, 24);
        s.set_cell_px(9, 18);
        let reply = String::from_utf8(s.feed(b"\x1b[14t")).unwrap();
        assert!(reply.contains("4;432;720t"), "{reply:?}");
    }

    #[test]
    fn tracks_title() {
        let mut s = Screen::new(80, 24);
        s.feed(b"\x1b]0;hello\x07");
        assert_eq!(s.title(), Some("hello"));
    }

    /// Allow Title Setting gates OSC 0 and 2 and the title stack's reset (`PS:19364-19371`);
    /// an applied title asks the window to share it (`PT:15578-15584`). OSC 1 (the icon name)
    /// is not reported by vte 0.15, so it sets nothing either way.
    #[test]
    fn title_setting_follows_iterm2() {
        for allow in [true, false] {
            let mut s = Screen::new(80, 24);
            s.allow_title = allow;
            s.feed(b"\x1b]1;hello\x07");
            assert_eq!(s.title(), None, "{allow}");
            assert_eq!(s.take_requests(), vec![], "{allow}");
        }
        for seq in [&b"\x1b]2;hello\x07"[..], b"\x1b]0;hello\x07"] {
            let mut s = Screen::new(80, 24);
            assert!(s.allow_title);
            s.feed(seq);
            assert_eq!(s.title(), Some("hello"), "{seq:?}");
            assert_eq!(s.take_requests(), vec![Request::WindowTitle(Some("hello".into()))], "{seq:?}");
            let mut s = Screen::new(80, 24);
            s.allow_title = false;
            s.feed(seq);
            assert_eq!(s.title(), None, "{seq:?}");
            assert_eq!(s.take_requests(), vec![], "{seq:?}");
        }
        // Push (no title yet), set, pop: the pop resets the title only when allowed.
        let mut s = Screen::new(80, 24);
        s.feed(b"\x1b[22;0t\x1b]2;hello\x07");
        s.take_requests();
        s.allow_title = false;
        s.feed(b"\x1b[23;0t");
        assert_eq!(s.title(), Some("hello"));
        assert_eq!(s.take_requests(), vec![]);
        let mut s = Screen::new(80, 24);
        s.feed(b"\x1b[22;0t\x1b]2;hello\x07");
        s.take_requests();
        s.feed(b"\x1b[23;0t");
        assert_eq!(s.title(), None);
        assert_eq!(s.take_requests(), vec![Request::WindowTitle(None)]);
        // A copied title does not ask again (no loop between two panes).
        s.set_title(Some("copied".into()));
        assert_eq!(s.title(), Some("copied"));
        assert_eq!(s.take_requests(), vec![]);
    }

    #[test]
    fn resize_changes_the_grid() {
        let mut s = Screen::new(80, 24);
        s.resize(100, 30);
        assert_eq!((s.term().columns(), s.term().screen_lines()), (100, 30));
    }

    #[test]
    fn look_follows_the_profile() {
        let mut p = crate::profile::Profile::default();
        p.set("Cursor Type", toml::Value::Integer(1));
        p.set("Blinking Cursor", toml::Value::Boolean(true));
        p.set("Scrollback Lines", toml::Value::Integer(5000));
        let look = Look::from_profile(&p);
        assert_eq!((look.cursor_shape, look.cursor_blink, look.scrollback), (CursorShape::Beam, true, 5000));
        p.set("Unlimited Scrollback", toml::Value::Boolean(true));
        assert_eq!(Look::from_profile(&p).scrollback, 100_000);
    }

    #[test]
    fn the_profile_cursor_shape_is_used() {
        let mut p = crate::profile::Profile::default();
        p.set("Cursor Type", toml::Value::Integer(0));
        let s = Screen::with_look(80, 24, Palette::default(), Look::from_profile(&p));
        assert_eq!(s.term().renderable_content().cursor.shape, CursorShape::Underline);
    }

    #[test]
    fn alternate_scroll_mode_follows_iterm2() {
        // iTerm2 starts with alternate scroll off and clears it on reset (VT100Terminal.m:399, :1697).
        let mut s = Screen::new(80, 24);
        assert!(!s.alternate_scroll_mode());
        s.feed(b"\x1b[?1007h");
        assert!(s.alternate_scroll_mode());
        s.feed(b"\x1b[?1007l");
        assert!(!s.alternate_scroll_mode());
        s.feed(b"\x1b[?1007h");
        s.feed(b"\x1bc");
        assert!(!s.alternate_scroll_mode());
        // The profile's gate is a Term field, so a RIS keeps it.
        s.set_alternate_scroll_allowed(false);
        s.feed(b"\x1bc");
        s.feed(b"\x1b[?1007h");
        assert!(!s.alternate_scroll_mode());
        s.set_alternate_scroll_allowed(true);
        // DECRQM answers from the mode.
        let ask = |s: &mut Screen| s.feed(b"\x1b[?1007$p");
        assert_eq!(ask(&mut s), b"\x1b[?1007;2$y");
        s.feed(b"\x1b[?1007h");
        assert_eq!(ask(&mut s), b"\x1b[?1007;1$y");
    }

    #[test]
    fn soft_reset_and_a_prompt_clear_alternate_scroll() {
        // DECSTR (soft_reset) clears 1007 (VT100Terminal.m:1697).
        let mut s = Screen::new(80, 24);
        s.feed(b"\x1b[?1007h");
        assert!(s.alternate_scroll_mode());
        s.soft_reset();
        assert!(!s.alternate_scroll_mode());
        // An initial prompt mark clears it, as ssh dying would need (VT100Terminal.m:4944).
        s.feed(b"\x1b[?1007h\x1b]133;A\x07");
        assert!(!s.alternate_scroll_mode());
        // Also from the alternate screen, where the prompt mark itself is ignored.
        s.feed(b"\x1b[?1049h\x1b[?1007h\x1b]133;A\x07");
        assert!(!s.alternate_scroll_mode());
        s.feed(b"\x1b[?1049l");
        // A secondary or continuation prompt does not disturb it.
        s.feed(b"\x1b[?1007h\x1b]133;A;k=s\x07\x1b]133;A;k=c\x07");
        assert!(s.alternate_scroll_mode());
    }

    #[test]
    fn alternate_scroll_is_gated_by_the_profile() {
        // VT100Terminal.m:877-881: a set needs the profile's Allow Alternate Mouse Scroll.
        let mut s = Screen::new(80, 24);
        s.set_alternate_scroll_allowed(false);
        s.feed(b"\x1b[?1007h");
        assert!(!s.alternate_scroll_mode());
        // A reset always applies, even when the profile now refuses.
        s.set_alternate_scroll_allowed(true);
        s.feed(b"\x1b[?1007h");
        assert!(s.alternate_scroll_mode());
        s.set_alternate_scroll_allowed(false);
        s.feed(b"\x1b[?1007l");
        assert!(!s.alternate_scroll_mode());
    }

    #[test]
    fn scroll_regions_follow_scrollback_with_status_bar() {
        use alacritty_terminal::grid::Dimensions;
        // Six lines through rows 1 to 4 of a 10 by 5 screen whose fifth row holds a status line.
        let run = |on: bool, region: &[u8]| {
            let mut s = Screen::new(10, 5);
            s.set_scrollback_with_status_bar(on);
            s.feed(b"\x1b[5;1Hstatus");
            s.feed(region);
            for i in 0..6 {
                s.feed(format!("line{i}\r\n").as_bytes());
            }
            (s.term().grid().history_size(), s.line_text(4))
        };
        let (on, off) = (run(true, b"\x1b[1;4r"), run(false, b"\x1b[1;4r"));
        assert!(on.0 > 0, "{on:?}");
        assert_eq!(on.1.trim_end(), "status");
        assert_eq!(off.0, 0, "{off:?}");
        assert_eq!(off.1.trim_end(), "status");
        // With no region, a full-screen scroll saves either way.
        for flag in [true, false] {
            let mut s = Screen::new(10, 5);
            s.set_scrollback_with_status_bar(flag);
            for i in 0..8 {
                s.feed(format!("line{i}\r\n").as_bytes());
            }
            assert!(s.term().grid().history_size() > 0, "flag {flag}");
        }
        // A region below the top never saves.
        assert_eq!(run(true, b"\x1b[2;4r").0, 0);
        assert_eq!(run(false, b"\x1b[2;4r").0, 0);
    }

    fn normal(form: crate::encoding::Form) -> Screen {
        Screen::with_look(20, 3, crate::palette::Palette::default(), Look { normalization: form, ..Look::default() })
    }

    /// Text leaves the grid in the profile's form; the grid keeps what the program wrote.
    #[test]
    fn text_leaves_the_grid_normalized() {
        use crate::encoding::Form;
        let mut s = normal(Form::Nfd);
        s.feed("\u{e9}x\r\nab".as_bytes());
        assert_eq!(s.line_text(0), "e\u{301}x");
        assert_eq!(s.all_text(), "e\u{301}x\nab\n");
        assert_eq!(s.term().grid()[Line(0)][Column(0)].c, '\u{e9}', "the grid is not changed");
        assert_eq!(s.normalized("\u{e9}"), "e\u{301}");
        let mut sel = alacritty_terminal::selection::Selection::new(alacritty_terminal::selection::SelectionType::Simple, alacritty_terminal::index::Point::new(Line(0), Column(0)), alacritty_terminal::index::Side::Left);
        sel.update(alacritty_terminal::index::Point::new(Line(0), Column(0)), alacritty_terminal::index::Side::Right);
        s.term_mut().selection = Some(sel);
        assert_eq!(s.selection_text().as_deref(), Some("e\u{301}"));
        let mut none = normal(Form::None);
        none.feed("\u{e9}".as_bytes());
        assert_eq!(none.line_text(0), "\u{e9}");
        assert_eq!(none.normalized("e\u{301}"), "e\u{301}");
    }

    /// A profile edit reaches the screen through `set_look`, and `Look::from_profile` reads the
    /// stored Unicode Normalization (HFS+ does nothing on Windows).
    #[test]
    fn look_carries_the_normalization_form() {
        use crate::encoding::Form;
        let mut p = crate::profile::Profile::stock();
        assert_eq!(Look::from_profile(&p).normalization, Form::None);
        for (v, want) in [(1, Form::Nfc), (2, Form::Nfd), (3, Form::None)] {
            p.set("Unicode Normalization", toml::Value::Integer(v));
            assert_eq!(Look::from_profile(&p).normalization, want);
        }
        let mut s = Screen::new(10, 2);
        assert_eq!(s.normalization, Form::None);
        s.set_look(Look { normalization: Form::Nfc, ..Look::default() });
        assert_eq!(s.normalization, Form::Nfc);
    }

    #[test]
    fn all_text_includes_scrollback() {
        let mut s = Screen::new(20, 3);
        for i in 0..6 {
            s.feed(format!("line{i}\r\n").as_bytes());
        }
        let t = s.all_text();
        assert!(t.starts_with("line0\nline1\n"), "{t:?}");
        assert!(t.contains("line5"));
    }

    /// iTerm2 keeps one scrollback for both screens, so CSI 3 J on the alternate screen clears the
    /// main screen's history too (`terminalClearScrollbackBuffer`).
    #[test]
    fn clear_scrollback_on_the_alternate_screen_clears_the_shared_history() {
        let mut s = Screen::with_scrollback(10, 3, 100);
        s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
        s.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
        assert_eq!(s.term().primary_grid().history_size(), 2);
        s.feed(b"\x1b[?1049h\x1b[3J");
        assert_eq!(s.term().primary_grid().history_size(), 0, "the main screen's history is gone");
        s.feed(b"\x1b[?1049l");
        assert_eq!(s.all_text().trim_end(), "three\nfour\nfive", "the main screen stays");
    }

    /// N2: each screen keeps its own DECSC cursor, which 47 and 1047 leave alone
    /// (`VT100Terminal.m` keeps `mainSavedCursor_` and `altSavedCursor_` apart).
    #[test]
    fn dec_47_keeps_the_main_screens_saved_cursor() {
        let at = |s: &Screen| (s.term().grid().cursor.point.line.0, s.term().grid().cursor.point.column.0);
        for mode in ["47", "1047"] {
            let mut s = Screen::new(20, 6);
            s.feed(format!("\x1b[3;5H\x1b7\x1b[1;1H\x1b[?{mode}h\x1b[5;9H\x1b[?{mode}l\x1b8").as_bytes());
            assert_eq!(at(&s), (2, 4), "{mode}: ESC 8 restores where ESC 7 saved");
            // The alternate screen's own saved cursor is its own.
            s.feed(format!("\x1b[?{mode}h\x1b[2;2H\x1b7\x1b[?{mode}l\x1b[?{mode}h\x1b[6;6H\x1b8").as_bytes());
            assert_eq!(at(&s), (1, 1), "{mode}: the alternate screen restores its own");
        }
    }

    /// N2: colors, SGR attributes and charsets belong to the terminal, not the screen, so what the
    /// alternate screen set under 47 or 1047 carries back (iTerm2's `graphicRendition_`, `_charset`).
    #[test]
    fn dec_47_carries_colors_and_charsets_back() {
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::term::cell::Flags;
        use alacritty_terminal::vte::ansi::{Color, NamedColor};
        for mode in ["47", "1047"] {
            let mut s = Screen::new(20, 6);
            s.feed(format!("\x1b[?{mode}h\x1b[31;1m\x1b(0\x1b[?{mode}l\x1b[1;1Hq").as_bytes());
            let cell = &s.term().grid()[Line(0)][Column(0)];
            assert_eq!(cell.c, '\u{2500}', "{mode}: the line drawing charset carries back");
            assert_eq!(cell.fg, Color::Named(NamedColor::Red), "{mode}: the color carries back");
            assert!(cell.flags.contains(Flags::BOLD), "{mode}: bold carries back");
            // And into the alternate screen.
            let mut s = Screen::new(20, 6);
            s.feed(format!("\x1b[32m\x1b[?{mode}h\x1b[1;1Hx").as_bytes());
            assert_eq!(s.term().grid()[Line(0)][Column(0)].fg, Color::Named(NamedColor::Green), "{mode}: the color carries in");
        }
    }

    /// N6: 1049 homes through the origin-aware goto, as `cursorToX:Y:` does (DECOM on: the top
    /// of the scroll region).
    #[test]
    fn dec_1049_homes_within_the_origin() {
        let at = |s: &Screen| (s.term().grid().cursor.point.line.0, s.term().grid().cursor.point.column.0);
        let mut s = Screen::new(20, 6);
        s.feed(b"\x1b[3;5r\x1b[?6h\x1b[2;2H\x1b[?1049h");
        assert_eq!(at(&s), (2, 0), "home is the region's top in origin mode");
    }

    /// DECSET and DECRST 1048 save and restore the cursor (`VT100Terminal.m` `case 1048`).
    #[test]
    fn dec_1048_saves_and_restores_the_cursor() {
        let at = |s: &Screen| (s.term().grid().cursor.point.line.0, s.term().grid().cursor.point.column.0);
        let mut s = Screen::new(20, 6);
        s.feed(b"\x1b[3;5H\x1b[?1048h\x1b[1;1H\x1b[?1048l");
        assert_eq!(at(&s), (2, 4));
    }

    /// 1049 on the screen already showing, as iTerm2 does it (`VT100Terminal.m` `case 1049` and
    /// the table above `case 47`): main to main restores the cursor; alternate to alternate saves
    /// the cursor, clears the screen and homes.
    #[test]
    fn dec_1049_on_the_screen_already_showing() {
        let at = |s: &Screen| (s.term().grid().cursor.point.line.0, s.term().grid().cursor.point.column.0);
        let alt = |s: &Screen| s.term().mode().contains(TermMode::ALT_SCREEN);
        let mut s = Screen::new(20, 6);
        s.feed(b"\x1b[3;5H\x1b7\x1b[1;1H\x1b[?1049l");
        assert!(!alt(&s));
        assert_eq!(at(&s), (2, 4), "main to main restores the cursor");
        s.feed(b"\x1b[?1049hxyz\x1b[2;3H\x1b[?1049h");
        assert!(alt(&s));
        assert_eq!(at(&s), (0, 0), "alternate to alternate homes");
        assert_eq!(s.all_text().trim_end(), "", "and clears the screen");
        s.feed(b"\x1b8");
        assert_eq!(at(&s), (1, 2), "and saved the alternate screen's cursor first");
    }

    /// DECSC and DECRC hold what iTerm2's saved cursor holds (`saveCursor`, `restoreCursor`):
    /// the GL charset choice, origin mode and wraparound with the position, rendition and charsets.
    /// A cursor never saved restores no wraparound.
    #[test]
    fn decsc_saves_the_charset_choice_origin_and_wraparound() {
        use alacritty_terminal::index::{Column, Line};
        let mode = |s: &Screen| *s.term().mode();
        let mut s = Screen::new(20, 6);
        s.feed(b"\x1b[?6h\x1b7\x1b[?6l\x1b8");
        assert!(mode(&s).contains(TermMode::ORIGIN), "origin mode comes back");
        s.feed(b"\x1b[?6l\x1b[?7l\x1b7\x1b[?7h\x1b8");
        assert!(!mode(&s).contains(TermMode::LINE_WRAP), "wraparound comes back");
        let mut s = Screen::new(20, 6);
        s.feed(b"\x1b)0\x0e\x1b7\x0f\x1b8\x1b[1;1Hq");
        assert_eq!(s.term().grid()[Line(0)][Column(0)].c, '\u{2500}', "the G1 choice comes back");
        let mut s = Screen::new(20, 6);
        s.feed(b"\x1b[?7l\x1b[?6h\x1b8");
        assert!(!mode(&s).contains(TermMode::LINE_WRAP), "an unsaved cursor leaves wraparound");
        assert!(!mode(&s).contains(TermMode::ORIGIN), "and restores no origin mode");
    }

    /// A tmux pane has one saved cursor, the main screen's, as tmux does (`savedCursor`,
    /// `_tmuxMode`): DECSC and DECRC on the alternate screen use it too, with its modes.
    #[test]
    fn a_tmux_pane_uses_only_the_main_screens_saved_cursor() {
        let at = |s: &Screen| (s.term().grid().cursor.point.line.0, s.term().grid().cursor.point.column.0);
        let mut s = Screen::new(20, 6);
        s.set_tmux_pane(true);
        s.feed(b"\x1b[?6h\x1b[3;5H\x1b7\x1b[?6l\x1b[?47h\x1b[1;1H\x1b8");
        assert_eq!(at(&s), (2, 4), "the alternate screen restores the main screen's saved cursor");
        assert!(s.term().mode().contains(TermMode::ORIGIN), "and its modes");
        s.feed(b"\x1b[?6l\x1b[2;2H\x1b7\x1b[?47l\x1b[6;6H\x1b8");
        assert_eq!(at(&s), (1, 1), "a cursor saved on the alternate screen is the main screen's");
        // 1049 saves on entry and restores on leave through the same one.
        s.feed(b"\x1b[4;4H\x1b[?1049h\x1b[2;7H\x1b7\x1b[?1049l");
        assert_eq!(at(&s), (1, 6), "the cursor saved on the alternate screen is the one restored");
        // A pane outside tmux keeps one per screen.
        let mut s = Screen::new(20, 6);
        s.feed(b"\x1b[3;5H\x1b7\x1b[?47h\x1b[1;1H\x1b8");
        assert_eq!(at(&s), (0, 0), "outside tmux the alternate screen has its own");
    }

    /// 1049 as iTerm2 handles it: DECSC, switch, clear, cursor home; leaving restores the cursor
    /// (`VT100Terminal.m` `case 1049`).
    #[test]
    fn dec_1049_saves_clears_and_homes() {
        let at = |s: &Screen| (s.term().grid().cursor.point.line.0, s.term().grid().cursor.point.column.0);
        let mut s = Screen::new(20, 6);
        s.feed(b"\x1b[3;5H\x1b[?1049h");
        assert_eq!(at(&s), (0, 0), "entering homes the cursor");
        s.feed(b"\x1b[5;9H\x1b[?1049l");
        assert_eq!(at(&s), (2, 4), "leaving restores it");
    }

    /// DEC 47 and 1047 as iTerm2 handles them (`VT100Terminal.m` `case 47`, `case 1047`): the
    /// alternate screen keeps what it showed last time and the cursor keeps its place across the
    /// switch, and 1047 clears the alternate screen as it leaves. DECRQM answers both.
    #[test]
    fn dec_47_and_1047_switch_screens_as_iterm2_does() {
        use alacritty_terminal::index::{Column, Line};
        let alt = |s: &Screen| s.term().mode().contains(TermMode::ALT_SCREEN);
        let at = |s: &Screen| (s.term().grid().cursor.point.line.0, s.term().grid().cursor.point.column.0);
        let mut s = Screen::new(20, 4);
        s.feed(b"main\x1b[2;5H");
        assert_eq!(s.feed(b"\x1b[?47$p"), b"\x1b[?47;2$y");
        s.feed(b"\x1b[?47h");
        assert!(alt(&s), "47 shows the alternate screen");
        assert_eq!(at(&s), (1, 4), "the cursor keeps its place");
        assert_eq!(s.feed(b"\x1b[?47$p"), b"\x1b[?47;1$y");
        assert_eq!(s.feed(b"\x1b[?1047$p"), b"\x1b[?1047;1$y");
        s.feed(b"alt\x1b[3;2H\x1b[?47l");
        assert!(!alt(&s));
        assert_eq!(at(&s), (2, 1), "the main screen's cursor takes the alternate screen's place");
        assert_eq!(s.all_text().trim_end(), "main", "the main screen is as it was");
        s.feed(b"\x1b[?47h");
        assert_eq!(s.all_text().trim_end(), "\n    alt", "47 shows what the alternate screen showed last time");
        s.feed(b"\x1b[?1047l");
        assert!(!alt(&s));
        s.feed(b"\x1b[1;1H\x1b[?1047h");
        assert!(alt(&s));
        assert_eq!(s.all_text().trim_end(), "", "1047 cleared the alternate screen as it left");
        assert_eq!(s.term().grid()[Line(0)][Column(0)].c, ' ');
        s.feed(b"\x1b[?1047l");
        assert_eq!(s.feed(b"\x1b[?1047$p"), b"\x1b[?1047;2$y");
    }

    #[test]
    fn clear_scrollback_keeps_the_screen() {
        let mut s = Screen::new(20, 3);
        for i in 0..6 {
            s.feed(format!("line{i}\r\n").as_bytes());
        }
        s.clear(true);
        let t = s.all_text();
        assert!(!t.contains("line0") && t.contains("line5"), "{t:?}");
        s.clear(false);
        assert!(!s.all_text().contains("line5"));
    }

    #[test]
    fn a_mark_moves_into_history_with_its_row() {
        let mut s = Screen::new(20, 3);
        s.feed(b"prompt> ");
        s.set_row_mark(0, 7);
        for i in 0..5 {
            s.feed(format!("\r\nout{i}").as_bytes());
        }
        let marks = s.row_marks();
        assert_eq!(marks.len(), 1);
        let (line, id) = marks[0];
        assert_eq!(id, 7);
        assert!(line < 0, "{line}");
        assert!(s.line_text(line).starts_with("prompt>"));
    }

    #[test]
    fn a_mark_survives_reflow() {
        let mut s = Screen::new(10, 5);
        s.feed(b"$ ");
        s.set_row_mark(0, 3);
        s.feed(b"abcdefghijklmnop\r\nnext");
        s.resize(6, 5);
        s.resize(30, 5);
        let (line, id) = s.row_marks()[0];
        assert_eq!(id, 3);
        assert!(s.line_text(line).starts_with("$ abcdefghijklmnop"), "{:?}", s.line_text(line));
    }

    #[test]
    fn a_cleared_row_loses_its_mark() {
        let mut s = Screen::new(20, 3);
        s.set_row_mark(1, 5);
        s.feed(b"\x1b[H\x1b[J");
        assert!(s.row_marks().is_empty());
    }

    #[test]
    fn clear_buffer_keeps_the_cursor_line_at_the_top() {
        let mut s = Screen::new(20, 5);
        s.feed(b"old1\r\nold2\r\nold3\r\nprompt> ");
        s.clear(false);
        assert_eq!(s.all_text(), "prompt>\n");
        let cursor = s.term().grid().cursor.point;
        assert_eq!((cursor.line.0, cursor.column.0), (0, 8));
    }

    #[test]
    fn ssh_saved_follows_iterm2() {
        let mut s = Screen::new(80, 24);
        s.shell_mut().cwd = Some("/home/me".into());
        s.shell_mut().host = Some("laptop".into());
        s.shell_mut().user = Some("me".into());
        let saved = s.ssh_saved();
        assert_eq!(saved, crate::conductor::SavedState { cwd: Some("/home/me".into()), host: Some("laptop".into()), user: Some("me".into()), ..Default::default() });
        s.shell_mut().cwd = Some("/srv".into());
        s.shell_mut().host = Some("far".into());
        s.shell_mut().user = None;
        s.restore_ssh_saved(&saved);
        assert_eq!((s.shell().cwd.as_deref(), s.shell().host.as_deref(), s.shell().user.as_deref()), (Some("/home/me"), Some("laptop"), Some("me")));
    }

    #[test]
    fn soft_reset_and_program_ended_leave_the_cursor() {
        // DECSTBM inside the reset homes the cursor; a restart must write under the old text.
        for ended in [false, true] {
            let mut s = Screen::new(20, 5);
            s.feed(b"one\r\ntwo\r\n");
            let before = s.term().grid().cursor.point;
            if ended {
                s.program_ended();
            } else {
                s.soft_reset();
            }
            assert_eq!(s.term().grid().cursor.point, before, "ended={ended}");
        }
    }

    #[test]
    fn soft_reset_keeps_the_text_and_drops_the_modes() {
        let mut s = Screen::new(20, 5);
        s.feed(b"keep me\r\n\x1b[?1002h\x1b[?1006h\x1b[?25l\x1b[?2004h\x1b[?1036h\x1b[1;31m");
        assert!(s.meta_sends_escape());
        s.soft_reset();
        assert!(!s.meta_sends_escape(), "DECSTR clears 1036 (VT100Terminal softReset)");
        assert!(s.all_text().contains("keep me"));
        assert_eq!(s.mouse_modes(), Modes { tracking: Tracking::Off, sgr: false });
        let mode = *s.term().mode();
        assert!(mode.contains(TermMode::SHOW_CURSOR) && !mode.contains(TermMode::BRACKETED_PASTE));
    }

    /// DECSTR from the program resets what iTerm2's `softReset` resets and keeps the rest: mouse
    /// reporting, bracketed paste, focus reports, BDSM and DECSACE stay; of the rendition, faint,
    /// italic, overline and the underline color stay; light/dark reports and a synchronized update
    /// end.
    #[test]
    fn decstr_resets_what_iterm2s_soft_reset_resets() {
        use alacritty_terminal::index::{Column, Line};
        use alacritty_terminal::term::cell::Flags;
        let mut s = Screen::new(20, 5);
        s.feed(b"\x1b[?1002h\x1b[?1006h\x1b[?2004h\x1b[?1004h\x1b[8l\x1b[2*x");
        s.feed(b"\x1b[1;2;3;4;5;7;8;9;53;31;42m\x1b[58;5;1m\x1b[?2031h");
        s.feed(b"\x1b[!p");
        assert_eq!(s.mouse_modes(), Modes { tracking: Tracking::Drag, sgr: true }, "mouse reporting stays");
        let mode = *s.term().mode();
        assert!(mode.contains(TermMode::BRACKETED_PASTE), "bracketed paste stays");
        assert!(mode.contains(TermMode::FOCUS_IN_OUT), "focus reports stay");
        assert!(s.term().bidi_explicit, "BDSM stays");
        assert!(!s.color_scheme_reports(), "light/dark reports end (sendUnsolicitedDarkModeDSR)");
        s.feed(b"\x1b[1;1Hx");
        let cell = &s.term().grid()[Line(0)][Column(0)];
        let kept = Flags::DIM | Flags::ITALIC | Flags::OVERLINE;
        assert_eq!(cell.flags & !Flags::OCCUPIED, kept, "faint, italic and overline stay");
        assert!(cell.underline_color().is_some(), "the underline color stays");
        assert_eq!(cell.fg, alacritty_terminal::vte::ansi::Color::Named(alacritty_terminal::vte::ansi::NamedColor::Foreground));
        assert_eq!(cell.bg, alacritty_terminal::vte::ansi::Color::Named(alacritty_terminal::vte::ansi::NamedColor::Background));
        // DECSACE 2 (rectangle) stays: DECCARA after the reset changes only the rectangle.
        s.feed(b"\x1b[1;1Habcdef\x1b[2;1Hghijkl\x1b[1;2;2;3;1$r");
        assert!(!s.term().grid()[Line(0)][Column(4)].flags.contains(Flags::BOLD), "the rectangle extent stays");
        // A synchronized update ends.
        let mut s = Screen::new(20, 5);
        s.feed(b"\x1b[?2026hheld\x1b[!p");
        assert!(s.sync_deadline().is_none(), "a synchronized update ends (synchronizedUpdates)");
        assert!(s.all_text().contains("held"));
    }

    #[test]
    fn tracks_drag_and_sgr() {
        let mut s = Screen::new(80, 24);
        s.feed(b"\x1b[?1002h\x1b[?1006h");
        assert_eq!(s.mouse_modes(), Modes { tracking: Tracking::Drag, sgr: true });
    }

    #[test]
    fn any_motion_wins() {
        let mut s = Screen::new(80, 24);
        s.feed(b"\x1b[?1000h\x1b[?1003h");
        assert_eq!(s.mouse_modes().tracking, Tracking::Any);
    }

    #[test]
    fn reset_turns_tracking_off() {
        let mut s = Screen::new(80, 24);
        s.feed(b"\x1b[?1002h\x1b[?1002l");
        assert_eq!(s.mouse_modes().tracking, Tracking::Off);
    }

    #[test]
    fn answers_device_attributes() {
        let mut s = Screen::new(80, 24);
        let reply = s.feed(b"\x1b[c");
        assert!(reply.starts_with(b"\x1b[?"), "{:?}", String::from_utf8_lossy(&reply));
    }

    #[test]
    fn text_shows_output() {
        let mut s = Screen::new(80, 24);
        s.feed(b"hello\r\nworld");
        let text = s.text();
        assert!(text.contains("hello") && text.contains("world"), "{text}");
    }

    #[test]
    fn output_stamps_the_rows_it_writes() {
        let mut s = Screen::new(20, 6);
        s.set_clock(Some(100));
        s.feed(b"a\r\nb");
        s.set_clock(Some(200));
        s.feed(b"\r\nc");
        assert_eq!((s.row_time(0), s.row_time(1), s.row_time(2), s.row_time(3)), (100, 100, 200, 0));
    }

    #[test]
    fn row_slots_survive_reflow() {
        let mut s = Screen::new(20, 6);
        s.set_clock(Some(100));
        s.feed(b"0123456789012345678901234\r\n");
        s.set_clock(Some(200));
        s.feed(b"x");
        // Every row by its text, oldest first.
        let rows = |s: &Screen| {
            let top = -(s.term().grid().history_size() as i32);
            (top..6)
                .map(|l| {
                    let g = s.term().grid();
                    let text: String = (0..g.columns()).map(|c| g[Line(l)][Column(c)].c).collect();
                    (text.trim_end().to_string(), s.row_time(l))
                })
                .filter(|(t, _)| !t.is_empty())
                .collect::<Vec<_>>()
        };
        s.resize(10, 6);
        let t = |xs: &[(&str, u32)]| xs.iter().map(|(a, b)| (a.to_string(), *b)).collect::<Vec<_>>();
        assert_eq!(rows(&s), t(&[("0123456789", 100), ("0123456789", 100), ("01234", 100), ("x", 200)]));
        s.resize(30, 6);
        assert_eq!(rows(&s), t(&[("0123456789012345678901234", 100), ("x", 200)]));
    }

    #[test]
    fn splice_replaces_rows_and_keeps_the_cursor_row() {
        let mut s = Screen::new(20, 6);
        s.feed(b"l0\r\nl1\r\nl2\r\nl3\r\nl4\r\nprompt");
        let cursor = s.term().grid().cursor.point.line.0;
        let placeholder = s.text_rows(&["folded".to_string()]);
        let removed = s.splice_rows(1, 3, placeholder);
        assert_eq!(removed.len(), 3);
        // Rows above slide down; with no history, blank rows fill in at the top.
        assert_eq!(s.all_text().trim_start_matches('\n'), "l0\nfolded\nl4\nprompt\n");
        assert_eq!(s.term().grid().cursor.point.line.0, cursor);
        assert_eq!(s.line_text(cursor), "prompt");
        let line = (0..6).find(|l| s.line_text(*l) == "folded").unwrap();
        s.splice_rows(line, line, removed);
        assert_eq!(s.all_text().trim_start_matches('\n'), "l0\nl1\nl2\nl3\nl4\nprompt\n");
        assert_eq!(s.line_text(s.term().grid().cursor.point.line.0), "prompt");
    }

    #[test]
    fn text_rows_wrap_long_lines() {
        let s = Screen::new(4, 3);
        let rows = s.text_rows(&["abcdefg".to_string(), "h".to_string()]);
        let text = |r: &Row<Cell>| (0..4).map(|c| r[Column(c)].c).collect::<String>();
        assert_eq!(rows.iter().map(text).collect::<Vec<_>>(), vec!["abcd", "efg ", "h   "]);
        use alacritty_terminal::term::cell::Flags;
        assert!(rows[0][Column(3)].flags.contains(Flags::WRAPLINE));
        assert!(!rows[1][Column(3)].flags.contains(Flags::WRAPLINE));
    }

    fn lines_text(s: &Screen) -> String {
        s.all_text().trim_start_matches('\n').to_string()
    }

    #[test]
    fn fold_then_unfold_is_lossless() {
        // 30 columns: the marker needs 10 more cells than it takes, as in iTerm2.
        let mut s = Screen::with_scrollback(30, 6, 100);
        s.feed(b"l0\r\nl1\r\nl2\r\nl3\r\n$ ");
        s.set_row_mark(1, 7);
        let id = s.fold(1, 3).unwrap();
        assert_eq!(lines_text(&s), "l0\nl1 \u{2026}3 lines\u{2026} l3\n$\n");
        let line = (0..6).find(|l| s.fold_at(*l) == Some(id)).unwrap();
        assert_eq!(s.line_text(line), "l1 \u{2026}3 lines\u{2026} l3");
        assert!(s.unfold(id));
        assert_eq!(lines_text(&s), "l0\nl1\nl2\nl3\n$\n");
        assert!(s.row_marks().iter().any(|(_, m)| *m == 7), "the mark came back with its row");
        assert!(!s.unfold(id));
    }

    #[test]
    fn unfold_restores_lines_after_scrolling() {
        let mut s = Screen::with_scrollback(20, 4, 100);
        s.feed(b"a\r\nb\r\nc\r\n$ ");
        let id = s.fold(0, 1).unwrap();
        for i in 0..10 {
            s.feed(format!("\r\nout{i}").as_bytes());
        }
        assert!(s.unfold(id));
        let text = lines_text(&s);
        assert!(text.starts_with("a\nb\nc\n$\nout0\n"), "{text}");
        assert!(text.ends_with("out9\n"), "{text}");
    }

    #[test]
    fn fold_refuses_the_cursor_row() {
        let mut s = Screen::with_scrollback(20, 4, 100);
        s.feed(b"a\r\nb\r\n$ ");
        assert_eq!(s.fold(1, 2), None);
        s.feed(b"\x1b[?1049h");
        assert_eq!(s.fold(0, 0), None, "not on the alternate screen");
    }

    #[test]
    fn unfold_after_widening_fits_the_rows() {
        let mut s = Screen::with_scrollback(20, 5, 100);
        s.feed(b"l0\r\nl1\r\nl2\r\n$ ");
        let id = s.fold(0, 1).unwrap();
        s.resize(30, 5);
        assert!(s.unfold(id));
        let text = lines_text(&s);
        assert!(text.starts_with("l0\nl1\nl2\n$"), "{text}");
        let mut f = crate::scene::Frame::default();
        crate::scene::pane(&mut f, &s, crate::layout::Rect { x: 0.0, y: 0.0, w: 300.0, h: 100.0 }, (10.0, 20.0), true, &crate::cursor_look::CursorLook::shown(true));
    }

    #[test]
    fn unfold_after_narrowing_leaves_no_summary() {
        let mut s = Screen::with_scrollback(30, 5, 100);
        s.feed(b"first line here\r\nmiddle\r\nlast line here\r\n$ ");
        let id = s.fold(0, 2).unwrap();
        s.resize(10, 5);
        assert!(s.unfold(id));
        let text = lines_text(&s);
        assert!(!text.contains('\u{2026}'), "{text}");
        assert!(text.contains("middle"), "{text}");
    }

    #[test]
    fn buffer_edits_refuse_the_alternate_screen() {
        let mut s = Screen::with_scrollback(20, 5, 100);
        s.feed(b"a\r\nb\r\nc\r\n$ ");
        let id = s.fold(0, 1).unwrap();
        s.feed(b"\x1b[?1049h");
        assert!(s.splice_rows(0, 0, Vec::new()).is_empty());
        assert!(!s.unfold(id), "the fold waits for the main screen");
        assert_eq!(s.add_note(0, 0, 0, 1, "x", false), 0);
        s.feed(b"\x1b[?1049l");
        assert!(s.unfold(id));
    }

    #[test]
    fn clearing_forgets_folds_and_notes() {
        let mut s = Screen::with_scrollback(20, 5, 100);
        s.feed(b"a\r\nb\r\nc\r\n$ ");
        s.fold(0, 1).unwrap();
        s.add_note(2, 0, 2, 0, "n", false);
        s.clear(false);
        assert_eq!(s.fold_count(), 0);
        assert!(s.notes.by_id.is_empty());
    }
    #[test]
    fn app_requests_follow_the_profile() {
        use crate::keyproto::{KeyMode, Keyboard};
        let mut s = Screen::new(80, 24);
        assert_eq!(s.keyboard(), Keyboard { mode: KeyMode::Standard, kitty: 0 });
        s.feed(b"\x1b[>4;2m\x1b[>1u");
        assert_eq!(s.keyboard(), Keyboard { mode: KeyMode::Mok2, kitty: 1 });
        assert_eq!(s.feed(b"\x1b[?4m\x1b[?u"), b"\x1b[>4;2m\x1b[?1u");
        s.feed(b"\x1b[>4;0m");
        assert_eq!(s.keyboard().mode, KeyMode::Standard);

        let mut locked = Screen::with_look(80, 24, Palette::default(), Look { app_key_modes: false, ..Look::default() });
        locked.feed(b"\x1b[>4;2m\x1b[>1u");
        assert_eq!(locked.keyboard(), Keyboard { mode: KeyMode::Standard, kitty: 0 });

        let tickit = Screen::with_look(80, 24, Palette::default(), Look { csi_u: true, ..Look::default() });
        assert_eq!(tickit.keyboard().mode, KeyMode::CsiU);
    }

    /// tmux cannot restore a program's kitty keyboard state after a detach, so a tmux pane would
    /// encode Shift+Enter one way before it and another after. Its flags stay off, however they
    /// arrive.
    #[test]
    fn key_encoding_is_stable_across_a_detach() {
        use crate::keyproto::KeyMode;
        let mut s = Screen::new(80, 24);
        s.set_tmux_pane(true);
        let before = s.keyboard();
        s.feed(b"\x1b[>4;2m\x1b[>31u");
        assert_eq!(s.app_kitty_flags(), 0, "the pane's kitty requests are not acted on");
        assert_eq!(s.keyboard().kitty, 0);
        assert_eq!(s.keyboard().mode, KeyMode::Mok2, "modifyOtherKeys is still tmux's to restore");
        // A restored arrangement carries flags in (or the menu set them): off all the same.
        s.keys.kitty_on = crate::keyproto::DISAMBIGUATE;
        assert_eq!(s.keyboard().kitty, 0);
        assert_eq!(before.kitty, 0);
        // A plain pane still honors them.
        let mut plain = Screen::new(80, 24);
        plain.feed(b"\x1b[>31u");
        assert_eq!(plain.keyboard().kitty, 31);
        assert!(crate::pane::Pane::tmux(5, 1, 3, 20, 4).screen().tmux_pane(), "every tmux pane is marked");
    }

    #[test]
    fn menu_flags_join_the_apps() {
        use crate::keyproto::{self, KeyMode};
        let mut s = Screen::new(80, 24);
        s.feed(b"\x1b[>1u");
        s.toggle_kitty_flag(keyproto::EVENT_TYPES);
        assert_eq!(s.keyboard().kitty, keyproto::DISAMBIGUATE | keyproto::EVENT_TYPES);
        s.toggle_kitty_flag(keyproto::DISAMBIGUATE);
        assert_eq!(s.keyboard().kitty, keyproto::EVENT_TYPES, "the menu can turn off an app's flag");
        s.set_key_mode(KeyMode::Mok1);
        assert_eq!(s.keyboard().mode, KeyMode::Mok1);
        assert_eq!(s.feed(b"\x1b[?4m"), b"\x1b[>4;1m");
        s.set_key_mode(KeyMode::CsiU);
        assert_eq!(s.keyboard().mode, KeyMode::CsiU);
        s.set_key_mode(KeyMode::Raw);
        assert_eq!(s.keyboard().mode, KeyMode::Raw);
        s.set_key_mode(KeyMode::Standard);
        assert_eq!(s.keyboard().mode, KeyMode::Standard);
    }

    #[test]
    fn reset_clears_keyboard_modes() {
        use crate::keyproto::{KeyMode, Keyboard};
        let mut s = Screen::new(80, 24);
        s.feed(b"\x1b[>4;2m\x1b[>11u");
        s.feed(b"\x1bc");
        assert_eq!(s.keyboard(), Keyboard { mode: KeyMode::Standard, kitty: 0 }, "RIS");
        s.feed(b"\x1b[>4;2m\x1b[>11u");
        s.toggle_kitty_flag(crate::keyproto::ASSOCIATED_TEXT);
        s.set_key_mode(KeyMode::Raw);
        s.soft_reset();
        assert_eq!(s.keyboard(), Keyboard { mode: KeyMode::Standard, kitty: 0 }, "Terminal State > Reset");
        // A program that pushes past the stack's depth does not crash the terminal.
        for _ in 0..5000 {
            s.feed(b"\x1b[>1u");
        }
        assert_eq!(s.keyboard().kitty, 1);
    }

    #[test]
    fn literal_controls_show_carets() {
        use alacritty_terminal::term::cell::Flags;
        let mut s = Screen::new(20, 4);
        s.keys.literal = true;
        s.feed(b"a\x1bb\r\nc");
        let row = |l: i32| (0..20).map(|c| s.term.grid()[Line(l)][Column(c)].c).collect::<String>().trim_end().to_string();
        assert_eq!(row(0), "a^[b^M^J");
        assert_eq!(row(1), "c");
        assert!(s.term.grid()[Line(0)][Column(1)].flags.contains(Flags::INVERSE));
        assert!(!s.term.grid()[Line(0)][Column(3)].flags.contains(Flags::INVERSE));
    }
    use alacritty_terminal::vte::ansi::Rgb;

    impl Screen {
        fn backdate_print_capture(&mut self) {
            if let Some(c) = &mut self.print_capture {
                c.started -= std::time::Duration::from_secs(crate::emu::PRINT_CAPTURE_SECS + 1);
            }
        }
    }

    fn row_text(s: &Screen, l: i32) -> String {
        (0..s.term.columns()).map(|c| s.term.grid()[Line(l)][Column(c)].c).collect::<String>().trim_end().to_string()
    }

    /// tmux 3.4 told the terminal has margins (`-T margins`): two side-by-side panes, the right
    /// one split and scrolled by 30 lines. The screen matches what tmux draws without margins.
    #[test]
    fn tmux_side_panes_drawn_with_margins() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tmux/");
        let mut s = Screen::new(60, 20);
        s.feed(&std::fs::read(format!("{dir}margins-3.4-side-scroll.bin")).unwrap());
        let want = std::fs::read_to_string(format!("{dir}margins-3.4-side-scroll.txt")).unwrap();
        for (l, line) in want.lines().enumerate() {
            assert_eq!(row_text(&s, l as i32), line.trim_end(), "row {l}");
        }
    }

    /// Screen rows 0..n as text.
    fn rows(s: &Screen, n: i32) -> Vec<String> {
        (0..n).map(|l| row_text(s, l)).collect()
    }

    #[test]
    fn margins_scroll_only_their_columns() {
        let mut s = Screen::new(10, 4);
        s.feed(b"aaaaaaaaaa\r\nbbbbbbbbbb\r\ncccccccccc\r\ndddddddddd");
        // Columns 3-6, rows 1-4: a line feed at the bottom row moves those columns up.
        s.feed(b"\x1b[?69h\x1b[3;6s\x1b[1;4r\x1b[4;3H\n");
        assert_eq!(rows(&s, 4), ["aabbbbaaaa", "bbccccbbbb", "ccddddcccc", "dd    dddd"]);
        // RI at the top row moves them down.
        s.feed(b"\x1b[1;3H\x1bM");
        assert_eq!(rows(&s, 4), ["aa    aaaa", "bbbbbbbbbb", "cccccccccc", "dddddddddd"]);
        // Outside the margins a line feed at the bottom row moves nothing.
        s.feed(b"\x1b[4;9H\n");
        assert_eq!(rows(&s, 4), ["aa    aaaa", "bbbbbbbbbb", "cccccccccc", "dddddddddd"]);
    }

    #[test]
    fn margins_bound_text_wrap_and_insert() {
        let mut s = Screen::new(10, 3);
        s.feed(b"\x1b[?69h\x1b[3;6s");
        // Text wraps at the right margin to the left margin; CR goes to the left margin.
        s.feed(b"\x1b[1;3Habcdef\rX");
        assert_eq!(rows(&s, 2), ["  abcd", "  Xf"]);
        // ICH stops at the right margin: the cell past it is not touched.
        s.feed(b"\x1b[3;7HZ\x1b[3;3Hpq\x1b[3;3H\x1b[2@");
        assert_eq!(rows(&s, 3)[2], "    pqZ");
        // Without DECLRMM, CSI s saves the cursor and CSI u restores it.
        let mut t = Screen::new(10, 3);
        t.feed(b"\x1b[2;4H\x1b[s\x1b[1;1H\x1b[uQ");
        assert_eq!(rows(&t, 2), ["", "   Q"]);
        // DCH stops at the right margin, and a big count clears only from the cursor on.
        let mut d = Screen::new(10, 1);
        d.feed(b"0123456789\x1b[?69h\x1b[3;6s\x1b[1;3H\x1b[P");
        assert_eq!(rows(&d, 1), ["01345 6789"]);
        d.feed(b"\x1b[1;4H\x1b[9P");
        assert_eq!(rows(&d, 1), ["013   6789"]);
        // A wrap at the right edge from outside the margins goes to the left margin (iTerm2 876219284).
        let mut w = Screen::new(10, 2);
        w.feed(b"\x1b[?69h\x1b[3;6s\x1b[1;10Hxy");
        assert_eq!(rows(&w, 2), ["         x", "  y"]);
        // DECLRMM off drops the margins.
        s.feed(b"\x1b[?69l\x1b[1;1H0123456789");
        assert_eq!(rows(&s, 1), ["0123456789"]);
    }

    #[test]
    fn cursor_hide_is_noticed() {
        let mut s = Screen::new(20, 4);
        assert_eq!(s.cursor_hidden_at, None);
        s.feed(b"\x1b[?25l");
        let first = s.cursor_hidden_at.expect("hidden");
        std::thread::sleep(std::time::Duration::from_millis(5));
        s.feed(b"\x1b[?25l");
        assert_eq!(s.cursor_hidden_at, Some(first), "hiding twice keeps the first time");
        s.feed(b"\x1b[?25h");
        assert_eq!(s.cursor_hidden_at, None);
    }

    #[test]
    fn an_unended_sync_flushes() {
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b[?2026hhello");
        assert_eq!(row_text(&s, 0), "", "held while the update runs");
        let due = s.sync_deadline().expect("a deadline");
        assert!(due > std::time::Instant::now());
        s.flush_sync();
        assert_eq!(row_text(&s, 0), "hello");
        assert_eq!(s.sync_deadline(), None);
        s.feed(b"\x1b[?2026hab\x1b[?2026l");
        assert_eq!(row_text(&s, 0), "helloab");
        assert_eq!(s.sync_deadline(), None);
    }

    #[test]
    fn dcs_sync_brackets_work() {
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1bP=1s\x1b\\abc");
        assert_eq!(row_text(&s, 0), "");
        assert!(s.sync_deadline().is_some());
        s.feed(b"\x1bP=2s\x1b\\");
        assert_eq!(row_text(&s, 0), "abc");
        assert_eq!(s.sync_deadline(), None);
        // A query inside an update sees the state before it.
        let reply = s.feed(b"\x1b[?2026h\x1b[1m\x1bP$qm\x1b\\");
        assert_eq!(String::from_utf8(reply).unwrap(), "\x1bP1$r0;1m\x1b\\");
    }

    #[test]
    fn dark_mode_query_follows_the_background() {
        let mut s = Screen::new(20, 4);
        s.palette.bg = Rgb { r: 0, g: 0, b: 0 };
        assert_eq!(s.feed(b"\x1b[?996n"), b"\x1b[?997;1n");
        s.feed(b"\x1b]11;rgb:ffff/ffff/ffff\x07");
        assert_eq!(s.feed(b"\x1b[?996n"), b"\x1b[?997;2n");
        let mut light = Screen::new(20, 4);
        light.palette.bg = Rgb { r: 250, g: 250, b: 240 };
        assert_eq!(light.feed(b"\x1b[?996n"), b"\x1b[?997;2n");
    }

    /// A program's color change is remembered against the profile it was made under only as long as
    /// that profile is the session's: a switch to another profile, or an edit of the profile's own
    /// color, and the reset (OSC 110, 111) gives the colors the session has now, never the old ones
    /// (iTerm2 3e8113c81, 289ba7d43). Termurion keeps no saved copy of the profile's color: the
    /// screen's palette is the baseline, and a reset only drops the program's override.
    #[test]
    fn a_color_reset_gives_the_profile_the_session_has_now() {
        let ask = |s: &mut Screen, code: u8| String::from_utf8(s.feed(format!("\x1b]{code};?\x07").as_bytes())).unwrap();
        let hex = |c: Rgb| format!("rgb:{0:02x}{0:02x}/{1:02x}{1:02x}/{2:02x}{2:02x}", c.r, c.g, c.b);
        let palette = |fg: Rgb, bg: Rgb| {
            let mut p = Palette::default();
            p.fg = fg;
            p.bg = bg;
            p
        };
        let (a_fg, a_bg) = (Rgb { r: 1, g: 2, b: 3 }, Rgb { r: 10, g: 0, b: 0 });
        let (b_fg, b_bg) = (Rgb { r: 4, g: 5, b: 6 }, Rgb { r: 0, g: 20, b: 0 });
        let mut s = Screen::new(20, 4);
        s.set_palette(palette(a_fg, a_bg));
        s.feed(b"\x1b]10;rgb:ffff/ffff/ffff\x07\x1b]11;rgb:eeee/eeee/eeee\x07");
        assert_ne!(ask(&mut s, 11), format!("\x1b]11;{}\x07", hex(a_bg)), "the program changed it");
        // The session switches to another profile; the program's colors are still in force.
        s.set_palette(palette(b_fg, b_bg));
        s.feed(b"\x1b]110\x07\x1b]111\x07");
        assert_eq!(ask(&mut s, 10), format!("\x1b]10;{}\x07", hex(b_fg)), "the new profile's foreground");
        assert_eq!(ask(&mut s, 11), format!("\x1b]11;{}\x07", hex(b_bg)), "the new profile's background, not the old one's");
        // The color is edited in the profile while the program's is in force: the reset gives the edit.
        s.feed(b"\x1b]11;rgb:dddd/dddd/dddd\x07");
        let edited = Rgb { r: 7, g: 8, b: 9 };
        s.set_palette(palette(b_fg, edited));
        s.feed(b"\x1b]111\x07");
        assert_eq!(ask(&mut s, 11), format!("\x1b]11;{}\x07", hex(edited)), "the edit is not undone by the reset");
        // Back to the first profile and reset again: its colors, not what was remembered meanwhile.
        s.set_palette(palette(a_fg, a_bg));
        s.feed(b"\x1b]111\x07");
        assert_eq!(ask(&mut s, 11), format!("\x1b]11;{}\x07", hex(a_bg)));
    }

    #[test]
    fn mode_2031_reports_changes() {
        let mut s = Screen::new(20, 4);
        s.palette.bg = Rgb { r: 0, g: 0, b: 0 };
        assert_eq!(s.feed(b"\x1b[?2031h"), b"");
        assert_eq!(s.feed(b"\x1b]11;rgb:ffff/ffff/ffff\x07"), b"\x1b[?997;2n");
        assert_eq!(s.feed(b"\x1b]11;rgb:eeee/eeee/eeee\x07"), b"", "still light");
        assert_eq!(s.feed(b"\x1b]111\x07"), b"\x1b[?997;1n", "back to the profile's dark color");
        let mut light = Palette::default();
        light.bg = Rgb { r: 250, g: 250, b: 250 };
        s.set_palette(light);
        assert_eq!(s.take_replies(), b"\x1b[?997;2n", "a profile change reports too");
        s.feed(b"\x1b[?2031l");
        assert_eq!(s.feed(b"\x1b]11;rgb:ffff/ffff/ffff\x07"), b"");
    }
    #[test]
    fn reset_works_under_literal_controls() {
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b[?1h");
        s.keys.literal = true;
        s.soft_reset();
        assert!(!s.term.mode().contains(TermMode::APP_CURSOR));
        assert_eq!(row_text(&s, 0), "", "no carets from the reset itself");
    }

    #[test]
    fn replay_still_sees_damage_after_the_renderer_took_it() {
        let mut s = Screen::new(10, 4);
        s.replay_capture();
        s.take_render_damage();
        s.feed(b"\x1b[3;1Hhi\x1b[1;1H");
        assert!(matches!(s.take_render_damage(), RowDamage::Rows(r) if r[2]));
        let c = s.replay_capture().expect("row 3 was written");
        assert!(!c.clean[2], "the renderer's take did not eat replay's damage");
        // And the other way: replay reading does not hide it from the renderer.
        s.feed(b"\x1b[2;1Hyo\x1b[1;1H");
        s.replay_capture();
        assert!(matches!(s.take_render_damage(), RowDamage::Rows(r) if r[1]));
    }

    /// `TV:2876-2917` with `S:683-699`: a frame when a line is dirty, the cursor's old and
    /// new lines dirty when it moved, no clean line after a scroll, the current grid's rows
    /// and cursor.
    #[test]
    fn capture_follows_iterm2() {
        let text = |r: &Row<Cell>| (0..r.len()).map(|c| r[Column(c)].c).collect::<String>().trim_end().to_string();
        let mut s = Screen::new(10, 4);
        let c = s.replay_capture().expect("a new screen is all dirty");
        assert_eq!((c.rows.len(), c.clean), (4, vec![false; 4]));
        assert_eq!(c.cursor, (0, 0));
        assert!(s.replay_capture().is_none(), "no output, no frame");
        s.feed(b"\x1b[3;1Hx");
        let c = s.replay_capture().expect("row 2 was written");
        assert_eq!(c.clean, vec![false, true, false, true], "row 2 and the cursor's old row");
        assert_eq!(text(&c.rows[2]), "x");
        assert_eq!(c.cursor, (1, 2));
        assert!(s.replay_capture().is_none(), "the cursor did not move");
        s.feed(b"y\x08");
        let c = s.replay_capture().expect("the cursor's row changed under a cursor that ended where it was");
        assert_eq!(c.clean, vec![true, true, false, true]);
        assert_eq!(text(&c.rows[2]), "xy");
        s.feed(b"\r\n\n\nz");
        let c = s.replay_capture().expect("output scrolled");
        assert_eq!(c.clean, vec![false; 4], "a scroll leaves no clean line");
        assert_eq!(text(&c.rows[3]), "z");
        s.feed(b"\x1b[?1049h\x1b[Halt");
        let c = s.replay_capture().expect("the alternate screen");
        assert_eq!(text(&c.rows[0]), "alt");
        assert_eq!(c.cursor, (3, 0), "the alternate grid's cursor");
        assert!(c.rows[1..].iter().all(|r| text(r).is_empty()));
        s.feed(b"\x1b[?1049l");
        let c = s.replay_capture().expect("back to the main screen");
        assert_eq!(text(&c.rows[3]), "z");
        assert_eq!(c.cursor, (1, 3), "the main grid's cursor");
    }

    /// `replay_capture` as 1.1.9 had it, line for line: every line alacritty did not damage is
    /// compared against the last capture. It reads only alacritty's damage (`replay_dirty`), never
    /// the outside-write flag, as 1.1.9 had none.
    fn compared_capture(s: &mut Screen) -> Option<Capture> {
        let (lines, cols) = (s.term.screen_lines(), s.term.columns());
        let point = s.term.grid().cursor.point;
        let cursor = (point.column.0, (point.line.0.max(0) as usize).min(lines.saturating_sub(1)));
        let scrolled = s.term.grid().display_offset() > 0;
        s.drain_damage();
        let seen = std::mem::take(&mut s.replay_dirty);
        let damaged = (!seen.full && seen.rows.len() == lines).then_some(seen.rows);
        let same_size = s.replay_rows.len() == lines && s.replay_rows.first().is_some_and(|r| r.len() == cols);
        let moved = s.replay_cursor != Some(cursor);
        let grid = s.term.grid();
        let same = |y: usize| grid[Line(y as i32)] == s.replay_rows[y];
        let clean: Vec<bool> = match damaged {
            Some(mut d) if !scrolled && same_size => {
                if !moved {
                    d[cursor.1] = false;
                    if !d.iter().any(|x| *x) && same(cursor.1) {
                        return None;
                    }
                }
                (0..lines).map(|y| !d[y] && same(y)).collect()
            }
            _ => {
                if same_size && !moved && (0..lines).all(same) {
                    return None;
                }
                vec![false; lines]
            }
        };
        let rows: Vec<Row<Cell>> = (0..lines).map(|y| grid[Line(y as i32)].clone()).collect();
        if same_size {
            for y in (0..lines).filter(|y| !clean[*y]) {
                s.replay_rows[y].clone_from(&rows[y]);
            }
        } else {
            s.replay_rows.clone_from(&rows);
        }
        s.replay_cursor = Some(cursor);
        Some(Capture { rows, clean, cursor })
    }

    /// A selection over row `y`, columns 2 to 9.
    fn select_row(s: &mut Screen, y: i32) {
        use alacritty_terminal::index::{Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(y), Column(2)), Side::Left);
        sel.update(Point::new(Line(y), Column(9)), Side::Right);
        s.set_selection(Some(sel), crate::seltext::Mode::Character);
    }

    /// A selection never changes a cell, so a selection made or dragged while output streams
    /// leaves the recorded frame as it would be without it: a diff with its clean lines, not a
    /// key frame (iTerm2 saves what changed on the screen, `TV:2876-2917`).
    #[test]
    fn a_selection_while_streaming_keeps_the_frame_a_diff() {
        let (mut sel, mut plain) = (Screen::new(40, 8), Screen::new(40, 8));
        for s in [&mut sel, &mut plain] {
            s.feed(b"one\r\ntwo\r\nthree\r\n> ");
            s.replay_capture();
        }
        for (i, bytes) in [&b"\x1b[2;1H\x1b[Kspinner *\x1b[4;3H"[..], b"\x1b[2;1H\x1b[Kspinner +\x1b[4;3H", b"x"].iter().enumerate() {
            sel.feed(bytes);
            plain.feed(bytes);
            select_row(&mut sel, i as i32);
            let (got, want) = (sel.replay_capture(), plain.replay_capture());
            let (got, want) = (got.expect("a line changed"), want.expect("a line changed"));
            assert_eq!(got.clean, want.clean, "step {i}: the selection changed the clean lines");
            assert!(got.clean.iter().any(|c| *c), "step {i}: a key frame");
        }
    }

    /// Frames with damaged rows record the same rows, clean lines and cursor as 1.1.9 did:
    /// Claude Code's redraws, scrolling, writes outside the parser, a selection dragged while
    /// output streams, the alternate screen, a resize.
    #[test]
    fn capture_from_damage_matches_the_compared_capture() {
        let (mut a, mut b) = (Screen::with_scrollback(40, 8, 100), Screen::with_scrollback(40, 8, 100));
        let bar = "\u{2500}".repeat(36);
        let mut steps: Vec<Vec<u8>> = vec![b"\r\n\r\n\r\n\r\n".to_vec()];
        for tick in 0..24 {
            let mut out = String::from("\r\x1b[2A\x1b[J");
            if tick % 2 == 0 {
                out.push_str(&format!("answer line {tick}\r\n"));
            }
            out.push_str(&format!("{} Thinking ({tick}s)\r\n\u{256d}{bar}\u{256e}\r\n\u{2502} > {}\u{2502}\r\n\u{2570}{bar}\u{256f}\x1b[1A\r\x1b[4C", ["*", "+", "x"][tick % 3], " ".repeat(33)));
            steps.push(out.into_bytes());
            if tick % 5 == 0 {
                steps.push(b"\x1b[3;5Hmid\x1b[8;5H".to_vec());
            }
        }
        steps.extend([b"y\x08".to_vec(), b"\x1b[?1049h\x1b[Halt".to_vec(), b"\x1b[?1049l".to_vec(), b"".to_vec(), b"\x1b[2;1H\x1b[K".to_vec()]);
        for (i, bytes) in steps.iter().enumerate() {
            for s in [&mut a, &mut b] {
                s.feed(bytes);
                if i == 7 {
                    // A write outside the parser.
                    let grid = s.edit_grid();
                    grid[Line(1)][Column(0)].c = 'Q';
                }
                if i == 12 {
                    s.resize(42, 9);
                }
                // A drag over streaming output.
                if (14..18).contains(&i) {
                    select_row(s, i as i32 - 13);
                }
            }
            let (got, want) = (a.replay_capture(), compared_capture(&mut b));
            match (got, want) {
                (None, None) => {}
                (Some(g), Some(w)) => {
                    assert_eq!(g.clean, w.clean, "step {i}: clean lines");
                    assert_eq!(g.cursor, w.cursor, "step {i}: cursor");
                    assert!(g.rows == w.rows, "step {i}: rows");
                }
                (g, w) => panic!("step {i}: a frame {} vs {}", g.is_some(), w.is_some()),
            }
        }
    }

    /// `TV:2910-2917`: a frame is saved only when something is dirty. alacritty reports full
    /// damage on every read in insert mode, and a view scrolled back reads as full damage;
    /// an idle screen still gives no frame. A resize gives one frame, then none.
    #[test]
    fn idle_full_damage_captures_nothing() {
        use alacritty_terminal::grid::Scroll;
        let mut s = Screen::with_scrollback(10, 4, 100);
        s.feed(b"1\r\n2\r\n3\r\n4\r\n5\r\n6");
        assert!(s.replay_capture().is_some());
        s.term_mut().scroll_display(Scroll::Delta(1));
        assert!(s.term().grid().display_offset() > 0);
        assert!(s.replay_capture().is_none(), "scrolling the view is not a change of the screen");
        assert!(s.replay_capture().is_none());
        s.feed(b"7");
        let c = s.replay_capture().expect("output while scrolled back");
        assert_eq!(c.clean, vec![false; 4]);
        assert!(s.replay_capture().is_none());
        s.term_mut().scroll_display(Scroll::Bottom);
        s.feed(b"\x1b[4h");
        let _ = s.replay_capture();
        assert!(s.replay_capture().is_none(), "insert mode, nothing written");
        s.feed(b"x");
        assert!(s.replay_capture().is_some(), "insert mode, a character written");
        assert!(s.replay_capture().is_none());
        s.feed(b"\x1b[4l");
        let _ = s.replay_capture();
        s.resize(12, 5);
        let c = s.replay_capture().expect("a resize");
        assert_eq!((c.rows.len(), c.rows[0].len(), c.clean), (5, 12, vec![false; 5]));
        assert!(s.replay_capture().is_none(), "nothing since the resize");
    }

    #[test]
    fn turning_app_key_modes_off_clears_them() {
        use crate::keyproto::KeyMode;
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b[>4;2m");
        s.set_look(Look { app_key_modes: false, ..Look::default() });
        assert_eq!(s.keyboard().mode, KeyMode::Standard);
    }

    #[test]
    fn the_tick_digest_follows_marks_notes_and_rows() {
        let mut s = Screen::new(20, 4);
        let base = s.tick_digest();
        assert_eq!(s.tick_digest(), base, "nothing changed");
        let mark = s.set_manual_mark(0, None);
        let with_mark = s.tick_digest();
        assert_ne!(with_mark, base, "a mark was added");
        assert!(s.remove_mark(mark));
        assert_ne!(s.tick_digest(), with_mark, "and removed");
        s.add_note(0, 0, 0, 3, "n", false);
        let with_note = s.tick_digest();
        assert_ne!(with_note, base, "a note was added");
        s.feed(b"1\r\n2\r\n3\r\n4\r\n5\r\n");
        assert_ne!(s.tick_digest(), with_note, "rows scrolled");
        let before = s.tick_digest();
        s.feed(b"x");
        assert_ne!(s.tick_digest(), before, "every output batch bumps the generation");
        let again = s.tick_digest();
        assert_eq!(s.tick_digest(), again, "and nothing else moves it");
        let before = again;
        s.feed(b"\x1b[?1049h");
        assert_ne!(s.tick_digest(), before, "the alternate screen shows");
        // An exit code arriving on an existing prompt mark changes the ticks' series.
        let mut p = Screen::new(20, 4);
        p.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07");
        let running = p.tick_digest();
        p.feed(b"\x1b]133;D;1\x07");
        assert_ne!(p.tick_digest(), running, "the command finished with a code");
    }

    /// m13v2 Task 8: the rows the screen reader reads: the last rows of history plus screen,
    /// each with its wrap flag, and the cursor in those rows.
    #[test]
    fn access_rows_follow_the_grid() {
        let mut s = Screen::new(10, 3);
        s.feed(b"abc\r\n0123456789xy");
        let r = s.access_rows(10);
        let text: Vec<(String, bool)> = r.rows.iter().map(|(c, w)| (c.concat(), *w)).collect();
        assert_eq!(text, vec![("abc".to_string(), false), ("0123456789".to_string(), true), ("xy".to_string(), false)]);
        assert_eq!(r.cursor, (2, 2));
        assert_eq!(r.first_line, 0);
        let r = s.access_rows(2);
        assert_eq!(r.rows.len(), 2);
        assert_eq!(r.rows[0].0.concat(), "0123456789");
        assert_eq!(r.cursor, (1, 2));
        assert_eq!(r.first_line, 1);
        // History comes first; a wide character keeps its spacer cell, a combining mark its cell.
        let mut h = Screen::new(10, 2);
        h.feed("one\r\ntwo\r\n\u{3042}e\u{301}".as_bytes());
        let r = h.access_rows(100);
        assert_eq!(r.rows.len(), 3);
        assert_eq!(r.rows[0].0.concat(), "one");
        assert_eq!(r.first_line, 0);
        assert_eq!(r.rows[2].0, vec!["\u{3042}".to_string(), String::new(), "e\u{301}".to_string()]);
        assert_eq!(r.cursor, (2, 3));
        // The alternate screen has no history.
        let mut a = Screen::new(10, 2);
        a.feed(b"x\r\ny\r\nz\x1b[?1049hq");
        assert_eq!(a.access_rows(100).rows.len(), 2);
        assert_eq!(a.access_rows(1).rows.len(), 1, "at least one row");
    }

    /// Absolute lines keep counting once the scrollback is full (iTerm2 adds
    /// `totalScrollbackOverflow`), so a new prompt is never the old line with new text.
    #[test]
    fn access_lines_stay_absolute_past_full_scrollback() {
        let mut s = Screen::with_scrollback(10, 3, 5);
        let mut last = None;
        for i in 0..30 {
            s.feed(format!("l{i}\r\n").as_bytes());
            let r = s.access_rows(100);
            let abs = r.first_line + r.cursor.0 as i64;
            assert_eq!(abs, s.cursor_abs(), "one source for the cursor's line");
            if let Some(prev) = last {
                assert_eq!(abs, prev + 1, "line {i}: the cursor line grows by one per new line");
            }
            last = Some(abs);
        }
        assert_eq!(s.abs_line_text(s.cursor_abs() - 1).as_deref(), Some("l29"));
        assert_eq!(s.abs_line_text(s.cursor_abs() - 2).as_deref(), Some("l28"));
        assert_eq!(s.abs_line_text(0), None, "a line that scrolled off is gone");
    }

    /// The tick cache's key moves with any grid change: erasers and movers that touch no record.
    #[test]
    fn the_tick_generation_follows_every_grid_change() {
        fn moves(stale: &mut Vec<String>, what: &str, setup: &[u8], act: &dyn Fn(&mut Screen)) {
            let mut s = Screen::new(20, 6);
            s.feed(setup);
            s.set_manual_mark(1, None);
            let before = s.tick_digest();
            act(&mut s);
            if s.tick_digest() == before {
                stale.push(what.to_string());
            }
        }
        let mut stale = Vec::new();
        let text = b"a\r\nb\r\nc\r\nd";
        moves(&mut stale, "ED 0", text, &|s| {
            s.feed(b"\x1b[2;1H\x1b[J");
        });
        moves(&mut stale, "ED 1", text, &|s| {
            s.feed(b"\x1b[3;1H\x1b[1J");
        });
        moves(&mut stale, "IL", text, &|s| {
            s.feed(b"\x1b[2;1H\x1b[L");
        });
        moves(&mut stale, "DL", text, &|s| {
            s.feed(b"\x1b[2;1H\x1b[M");
        });
        moves(&mut stale, "a region scroll", text, &|s| {
            s.feed(b"\x1b[1;3r\x1b[3;1H\n");
        });
        moves(&mut stale, "fold", text, &|s| {
            s.fold(0, 1);
        });
        moves(&mut stale, "RIS with no history", text, &|s| {
            s.feed(b"\x1bc");
        });
        moves(&mut stale, "clear scrollback", text, &|s| s.clear(true));
        moves(&mut stale, "resize", text, &|s| s.resize(10, 6));
        moves(&mut stale, "a mark removed", text, &|s| {
            let id = s.row_marks()[0].1;
            s.remove_mark(id);
        });
        assert!(stale.is_empty(), "the ticks would go stale after: {stale:?}");
    }

    /// A screenshot or preview draws rows as the pane does: Bidi off stays off, and Blink
    /// Allowed carries over.
    #[test]
    fn a_slice_keeps_the_bidi_and_blink_rules() {
        let mut s = crate::screen::Screen::new(10, 3);
        s.feed("\u{5d0}\u{5d1}".as_bytes());
        assert!(crate::screenshot::slice(&s, 0, 3).row_order(0).is_some(), "Bidi on reorders the slice");
        s.bidi_rules.enabled = false;
        s.blink_allowed = true;
        let cut = crate::screenshot::slice(&s, 0, 3);
        assert!(cut.row_order(0).is_none(), "Bidi off stays off in the slice");
        assert!(cut.blink_allowed);
    }

    /// 13o Task 1: the plumb rules reach the grid and the scanner as iTerm2's do.
    #[test]
    fn plumb_sites_follow_iterm2() {
        use crate::emu::Rules;
        let col_of = |s: &Screen, ch: char| (0..20).find(|c| s.term.grid()[Line(0)][Column(*c)].c == ch);
        let mut s = Screen::new(20, 3);
        s.set_rules(Rules { tab_width: 4, ..Default::default() });
        s.feed(b"\ta");
        assert_eq!(col_of(&s, 'a'), Some(4));
        let mut s = Screen::new(20, 3);
        s.feed(b"\ta");
        assert_eq!(col_of(&s, 'a'), Some(8));
        // Only a new session takes the width: a screen that has fed bytes keeps its stops.
        let mut s = Screen::new(20, 3);
        s.feed(b"x");
        s.set_rules(Rules { tab_width: 4, ..Default::default() });
        s.feed(b"\ta");
        assert_eq!(col_of(&s, 'a'), Some(8));
        assert_eq!(s.rules().tab_width, 4, "the rules are stored either way");

        let mut s = Screen::new(20, 3);
        s.set_rules(Rules { xterm_version: 95, ..Default::default() });
        assert_eq!(String::from_utf8(s.feed(b"\x1b[>c")).unwrap(), "\x1b[>64;95;0c");

        let mut s = Screen::new(20, 3);
        let bg = s.palette.bg;
        s.set_rules(Rules { color_16: false, ..Default::default() });
        let want = format!("\x1b]11;rgb:{:02x}/{:02x}/{:02x}\x07", bg.r, bg.g, bg.b);
        assert_eq!(String::from_utf8(s.feed(b"\x1b]11;?\x07")).unwrap(), want);
        let mut s = Screen::new(20, 3);
        let reply = String::from_utf8(s.feed(b"\x1b]11;?\x07")).unwrap();
        assert_eq!(reply, format!("\x1b]11;rgb:{0:02x}{0:02x}/{1:02x}{1:02x}/{2:02x}{2:02x}\x07", bg.r, bg.g, bg.b));

        let mut s = Screen::new(20, 3);
        s.set_rules(Rules { accept_osc7: false, ..Default::default() });
        s.feed(b"\x1b]7;file://h/tmp\x07");
        assert_eq!(s.shell().cwd, None);
        assert!(s.take_requests().is_empty(), "no machine id: no warning");
        s.feed(b"\x1b]7;file://h/tmp?machineID=ab\x07");
        assert_eq!(s.shell().cwd, None);
        let asked = |s: &mut Screen| s.take_requests().iter().filter(|r| matches!(r, Request::Osc7Disabled)).count();
        assert_eq!(asked(&mut s), 1);
        s.feed(b"\x1b]7;file://h/tmp?machineID=ab\x07");
        assert_eq!(asked(&mut s), 1, "the screen does not latch");
        s.feed(b"\x1b]1337;CurrentDir=/x\x07");
        s.take_requests();
        s.feed(b"\x1b]7;file://h/tmp?machineID=ab\x07");
        assert_eq!(asked(&mut s), 0, "a proprietary code was seen on this screen");
        let mut other = Screen::new(20, 3);
        other.set_rules(Rules { accept_osc7: false, ..Default::default() });
        other.feed(b"\x1b]7;file://h/tmp?machineID=ab\x07");
        assert_eq!(asked(&mut other), 1);
        // On, OSC 7 sets the folder and never warns.
        let mut on = Screen::new(20, 3);
        on.feed(b"\x1b]7;file://h/tmp?machineID=ab\x07");
        assert_eq!(on.shell().cwd.as_deref(), Some("/tmp"));
        assert_eq!(asked(&mut on), 0);
    }

    /// Preflight B5: the key gates the MODE, so a refused DECSET 1004 shows in DECRQM.
    #[test]
    fn focus_reporting_key_gates_the_mode() {
        use crate::emu::Rules;
        let mut s = Screen::new(20, 3);
        s.set_rules(Rules { focus_reporting: false, ..Default::default() });
        s.feed(b"\x1b[?1004h");
        assert!(!s.term().mode().contains(TermMode::FOCUS_IN_OUT));
        assert_eq!(String::from_utf8(s.feed(b"\x1b[?1004$p")).unwrap(), "\x1b[?1004;2$y");
        s.set_rules(Rules::default());
        s.feed(b"\x1b[?1004h");
        assert!(s.term().mode().contains(TermMode::FOCUS_IN_OUT));
        assert_eq!(String::from_utf8(s.feed(b"\x1b[?1004$p")).unwrap(), "\x1b[?1004;1$y");
        // A reset is never refused.
        s.set_rules(Rules { focus_reporting: false, ..Default::default() });
        s.feed(b"\x1b[?1004l");
        assert!(!s.term().mode().contains(TermMode::FOCUS_IN_OUT));
    }

    /// 13o Task 2 (Review Focus 2): a held sequence whose start was fed and whose end is dropped
    /// leaves the parser in the ground state.
    #[test]
    fn held_sequences_survive_split_reads() {
        use crate::emu::{held_bytes, Rules};
        let mut s = Screen::new(20, 3);
        s.set_rules(Rules { rep: false, ..Default::default() });
        s.feed(b"a\x1b[3");
        s.feed(b"bc");
        assert_eq!(row_text(&s, 0), "ac");
        s.feed(b"\x1b[1md");
        assert!(s.term.grid()[Line(0)][Column(2)].flags.contains(alacritty_terminal::term::cell::Flags::BOLD), "the parser is in the ground state");
        assert_eq!(row_text(&s, 0), "acd");
        // The same drop inside one read, and with the sequence split in two places.
        let mut s = Screen::new(20, 3);
        s.set_rules(Rules { rep: false, ..Default::default() });
        s.feed(b"a\x1b[");
        s.feed(b"0");
        s.feed(b"3b");
        s.feed(b"c");
        assert_eq!(row_text(&s, 0), "ac");
        // A CAN goes first whatever happens to the sequence, so the parser is in the ground state.
        assert_eq!(held_bytes(None), vec![0x18]);
        assert_eq!(held_bytes(Some(b"\x1b[5b".to_vec())), b"\x18\x1b[5b");
    }

    /// 13o Task 2: the REP switch, and REP read by number.
    #[test]
    fn rep_follows_iterm2() {
        use crate::emu::Rules;
        let mut s = Screen::new(20, 3);
        s.feed(b"a\x1b[3b");
        assert_eq!(row_text(&s, 0), "aaaa");
        let mut s = Screen::new(20, 3);
        s.set_rules(Rules { rep: false, ..Default::default() });
        s.feed(b"a\x1b[3b");
        assert_eq!(row_text(&s, 0), "a");
        assert_eq!(s.term.grid().cursor.point.column, Column(1));
        // Padding and the colon form still reach the switch, and a padded REP runs shortened.
        let mut s = Screen::new(20, 3);
        s.set_rules(Rules { rep: false, ..Default::default() });
        s.feed(b"a\x1b[0000003b\x1b[3:1b");
        assert_eq!(row_text(&s, 0), "a");
        let mut s = Screen::new(20, 3);
        s.feed(b"a\x1b[0000003b");
        assert_eq!(row_text(&s, 0), "aaaa");
        // A huge count is bounded by the parameter width (65535), however many digits.
        let mut s = Screen::new(10, 2);
        s.feed(b"a\x1b[99999999999999999999b");
        assert_eq!(s.term.grid().cursor.point.line, Line(1));
    }

    /// iTerm2 11462c19a: a saved answer to CSI 3 J or DECRQCRA is reported to the app once per batch of
    /// output, however many sequences it holds, so Suppressed Alerts can list it.
    #[test]
    fn saved_answers_to_clear_history_and_decrqcra_are_reported_once_per_batch() {
        use crate::emu::Rules;
        for (saved, expect) in [(false, Request::SavedClearHistory(true)), (true, Request::SavedClearHistory(false))] {
            let mut s = Screen::with_scrollback(10, 3, 100);
            s.set_rules(Rules { clear_history: Some(saved), ..Default::default() });
            s.feed(&b"\x1b[3J".repeat(1000));
            let got: Vec<Request> = s.take_requests().into_iter().filter(|r| matches!(r, Request::SavedClearHistory(_))).collect();
            assert_eq!(got, vec![expect]);
        }
        for (off, expect) in [(false, Request::SavedDecrqcra(true)), (true, Request::SavedDecrqcra(false))] {
            let mut s = Screen::new(20, 3);
            s.set_rules(Rules { decrqcra_off: Some(off), ..Default::default() });
            s.set_level(500);
            s.trusted = true;
            s.feed(&b"\x1b[1;1;1;1;1;2*y".repeat(1000));
            let got: Vec<Request> = s.take_requests().into_iter().filter(|r| matches!(r, Request::SavedDecrqcra(_))).collect();
            assert_eq!(got, vec![expect]);
        }
        let mut s = Screen::new(20, 3);
        s.feed(&b"\x1b[3J".repeat(3));
        assert!(!s.take_requests().iter().any(|r| matches!(r, Request::SavedClearHistory(_))), "unset: it asks, it is not a saved answer");
    }

    /// 13o Task 6 (Review Focus 5): DECRQCRA answers only when allowed, trusted and at VT400.
    #[test]
    fn decrqcra_is_gated() {
        use crate::emu::Rules;
        let sequence = b"\x1b[1;1;1;1;1;2*y";
        let make = |off: Option<bool>, level: u16, trusted: bool| {
            let mut s = Screen::new(20, 3);
            s.set_rules(Rules { decrqcra_off: off, ..Default::default() });
            s.set_level(level);
            s.trusted = trusted;
            s.feed(b"ab");
            s
        };
        let mut s = make(None, 500, true);
        assert_eq!(s.feed(sequence), b"", "unset: nothing answered");
        assert_eq!(s.take_requests(), vec![Request::AskDecrqcra]);
        s.feed(sequence);
        s.feed(sequence);
        assert_eq!(s.take_requests(), vec![Request::AskDecrqcra], "a flood asks once");
        let mut s = make(Some(true), 500, true);
        assert_eq!(s.feed(sequence), b"");
        assert_eq!(s.take_requests(), vec![Request::SavedDecrqcra(false)], "No is listed, nothing is asked");
        let mut s = make(Some(false), 500, true);
        assert_eq!(s.feed(sequence), b"\x1bP1!~00c3\x1b\\");
        assert_eq!(s.take_requests(), vec![Request::SavedDecrqcra(true)], "Yes is listed, nothing is asked");
        assert_eq!(s.feed(b"\x1b[7;1;1;1;1;1*y"), b"\x1bP7!~0061\x1b\\", "the id is echoed; one cell");
        assert_eq!(s.feed(b"\x1b[7;1;3;3;2;2*y"), b"\x1bP7!~0000\x1b\\", "a negative rectangle is checksum 0");
        let mut s = make(Some(false), 500, true);
        s.feed(b"\r\n\x1b[2;1H\xe2\x82\xac");
        assert_eq!(s.feed(b"\x1b[3;1;2;1;2;1*y"), b"\x1bP3!~20ac\x1b\\", "a euro sign is one UTF-16 unit");
        for (level, trusted) in [(300, true), (500, false), (300, false)] {
            let mut s = make(Some(false), level, trusted);
            assert_eq!(s.feed(sequence), b"", "level {level} trusted {trusted}");
            assert!(s.take_requests().is_empty(), "no saved answer applied at level {level} trusted {trusted}");
            let mut s = make(None, level, trusted);
            s.feed(sequence);
            assert!(s.take_requests().is_empty(), "never asks at level {level} trusted {trusted}");
        }
        // The sequence is dropped, never printed, and text after it prints.
        let mut s = make(Some(false), 500, true);
        s.feed(b"\x1b[1;1;1;1;1;2*yZ");
        assert_eq!(row_text(&s, 0), "abZ");
    }

    #[test]
    fn decrqcra_skips_wide_halves_and_tab_fillers() {
        use crate::emu::Rules;
        let mut s = Screen::new(20, 3);
        s.set_rules(Rules { decrqcra_off: Some(false), ..Default::default() });
        s.set_level(500);
        s.trusted = true;
        s.feed("\u{4e00}".as_bytes());
        assert_eq!(s.feed(b"\x1b[1;1;1;1;1;2*y"), b"\x1bP1!~4e00\x1b\\");
        s.feed(b"\r\n\tA");
        assert_eq!(s.feed(b"\x1b[2;1;2;1;2;9*y"), b"\x1bP2!~0041\x1b\\");
    }

    /// 13o Task 6 (Review Focus 5): CSI 21 t answers only with Allow Title Reporting.
    #[test]
    fn title_report_is_gated() {
        let allow = Look { allow_title_reporting: true, ..Look::default() };
        let mut s = Screen::new(20, 3);
        assert_eq!(s.feed(b"\x1b]2;x\x07\x1b[21t"), b"", "off by default");
        let mut s = Screen::with_look(20, 3, Palette::default(), allow);
        assert_eq!(s.feed(b"\x1b]2;x\x07\x1b[21t"), b"\x1b]lx\x1b\\");
        assert_eq!(s.feed(b"\x1b[20t"), b"\x1b]Lx\x1b\\");
        s.trusted = false;
        assert_eq!(s.feed(b"\x1b[21t"), b"", "untrusted");
        s.trusted = true;
        // A title with controls in it never reaches the shell as controls.
        s.feed(b"\x1b]2;a|b;c\x03d\x0fe\x07");
        assert_eq!(s.feed(b"\x1b[21t"), b"\x1b]la b cde\x1b\\", "vte drops C0 inside an OSC; the rest is spaced");
        let mut t = Screen::with_look(20, 3, Palette::default(), allow);
        t.feed(b"\x1b]2;\xc2\x9b31m\x07");
        let report = t.feed(b"\x1b[21t");
        assert!(!String::from_utf8_lossy(&report).contains('\u{9b}'), "{report:?}");
        // Rows still print around a held report.
        s.feed(b"\x1b[21tok");
        assert!(row_text(&s, 0).ends_with("ok"));
    }

    #[test]
    fn safe_title_report_strips_shell_metacharacters_on_screen() {
        let allow = Look { allow_title_reporting: true, ..Look::default() };
        let mut s = Screen::with_look(80, 3, Palette::default(), allow);
        s.feed(b"\x1b]2;x && rm file $(id) `uname`\x07");
        assert_eq!(s.feed(b"\x1b[21t"), b"\x1b]lx    rm file   id   uname \x1b\\");
        assert_eq!(s.feed(b"\x1b[20t"), b"\x1b]Lx    rm file   id   uname \x1b\\");
    }

    /// 13o Task 6: ENQ answers the profile's answerback.
    #[test]
    fn answerback_follows_iterm2() {
        let mut s = Screen::new(20, 3);
        assert_eq!(s.feed(b"\x05"), b"", "empty by default");
        s.set_answerback("hi".into());
        assert_eq!(s.feed(b"\x05"), b"hi");
        assert_eq!(s.feed(b"a\x05b"), b"hi");
        assert_eq!(row_text(&s, 0), "ab", "ENQ prints nothing");
        assert_eq!(s.feed(b"\x1b]2;a\x05b\x07"), b"", "ENQ inside an OSC is data");
        assert_eq!(s.title(), Some("ab"), "vte drops it from the title");
        s.set_answerback("x".repeat(1000));
        assert_eq!(s.feed(b"\x05").len(), 256, "bounded");
        s.set_answerback("\u{e9}".repeat(200));
        let r = s.feed(b"\x05");
        assert!(r.len() <= 256 && String::from_utf8(r).is_ok(), "cut on a character");
    }

    /// 13u Task 2 (Review Focus 2): DECSET 1036 follows xterm.
    #[test]
    fn meta_sends_escape_mode_follows_xterm() {
        let mut s = Screen::new(20, 3);
        assert!(!s.meta_sends_escape());
        assert_eq!(s.feed(b"\x1b[?1036$p"), b"\x1b[?1036;2$y");
        assert_eq!(s.feed(b"\x1b[?1036h"), b"", "no report on enabling");
        assert!(s.meta_sends_escape());
        assert_eq!(s.feed(b"\x1b[?1036$p"), b"\x1b[?1036;1$y");
        s.feed(b"\x1b[?1036l");
        assert!(!s.meta_sends_escape());
        assert_eq!(s.feed(b"\x1b[?1036$p"), b"\x1b[?1036;2$y");
        s.feed(b"\x1b[?1036h\x1bc");
        assert!(!s.meta_sends_escape(), "RIS");
        s.feed(b"\x1b[?1;1036h");
        assert!(s.meta_sends_escape(), "inside a parameter list");
        assert!(s.term().mode().contains(TermMode::APP_CURSOR), "other modes untouched");
    }

    /// 13o Task 6 (Review Focus 10, R8): DEC mode 2048.
    #[test]
    fn resize_reports_follow_iterm2() {
        let mut s = Screen::new(20, 3);
        assert!(!s.resize_reports());
        assert_eq!(s.feed(b"\x1b[?2048$p"), b"\x1b[?2048;2$y");
        assert_eq!(s.feed(b"\x1b[?1;2048h"), b"", "no report on enabling (iTerm2)");
        assert!(s.resize_reports());
        assert_eq!(s.feed(b"\x1b[?2048$p"), b"\x1b[?2048;1$y");
        s.feed(b"\x1b[?2048l");
        assert!(!s.resize_reports());
        s.feed(b"\x1b[?2048h\x1bc");
        assert!(!s.resize_reports(), "RIS");
        s.feed(b"\x1b[?2048h");
        s.soft_reset();
        assert!(!s.resize_reports(), "DECSTR");
        s.feed(b"\x1b[?2048h");
        s.set_resize_reports(false);
        assert!(!s.resize_reports());
        s.set_resize_reports(true);
        assert!(s.resize_reports());
    }

    /// 13o Task 6 fix: ENQs in one output batch coalesce and DECRQCRA replies are bounded.
    #[test]
    fn report_floods_are_bounded() {
        use crate::emu::Rules;
        let mut s = Screen::new(20, 3);
        s.set_answerback("hi".into());
        assert_eq!(s.feed(&b"\x05".repeat(1000)), b"hi", "one answerback per batch");
        assert_eq!(s.feed(b"\x05\x05"), b"hi", "the next batch answers again");
        let mut s = Screen::new(20, 3);
        s.set_rules(Rules { decrqcra_off: Some(false), ..Default::default() });
        s.set_level(500);
        s.trusted = true;
        let one = b"\x1b[1;1;1;1;1;1*y";
        let reply = s.feed(&one.repeat(1000));
        assert_eq!(reply.len(), 64 * b"\x1bP1!~0000\x1b\\".len(), "64 replies a batch");
    }

    /// 13o Task 7 (Review Focus 6): Disable Smcup Rmcup keeps the primary screen up and the other
    /// modes of the list apply.
    #[test]
    fn disable_smcup_follows_iterm2() {
        let mut s = Screen::new(20, 3);
        s.feed(b"\x1b[?1;1049h");
        assert!(s.alt_screen());
        let mut s = Screen::new(20, 3);
        s.set_look(Look { disable_smcup: true, ..Look::default() });
        s.feed(b"\x1b[?1;1049h");
        assert!(!s.alt_screen());
        assert!(s.term().mode().contains(TermMode::APP_CURSOR));
        // Padded spellings are the same sequence; the alone switch does nothing.
        s.feed(b"\x1b[?0001049h\x1b[?47h\x1b[?1047h");
        assert!(!s.alt_screen());
    }

    /// 13o Task 7 (B8): CSI 5 i collects text until CSI 4 i; the text never reaches the screen.
    #[test]
    fn print_capture_follows_iterm2() {
        let mut s = Screen::new(20, 4);
        s.feed(b"a\x1b[5ib\x1b[31mc\r\nd\x1b[4ie");
        assert_eq!(row_text(&s, 0), "ae");
        assert_eq!(s.take_requests(), vec![Request::Print(PrintJob::Text("bc\r\nd".into()))]);
        s.feed(b"\x1b[i");
        assert_eq!(s.take_requests(), vec![Request::Print(PrintJob::Screen)]);
        s.feed(b"\x1b[0i\x1b[2i");
        assert_eq!(s.take_requests(), vec![Request::Print(PrintJob::Screen)], "one pending print at a time");
        // Split reads.
        s.feed(b"\x1b[");
        s.feed(b"5ixy");
        s.feed(b"z\x1b[4");
        s.feed(b"i");
        assert_eq!(s.take_requests(), vec![Request::Print(PrintJob::Text("xyz".into()))]);
        // An empty job prints nothing.
        s.feed(b"\x1b[5i\x1b[4i");
        assert_eq!(s.take_requests(), vec![]);
        // Disable Printing: no capture starts, nothing is requested.
        let mut s = Screen::new(20, 4);
        s.set_look(Look { disable_printing: true, ..Look::default() });
        s.take_requests();
        s.feed(b"\x1b[5iabc\x1b[4i\x1b[i");
        assert_eq!(row_text(&s, 0), "abc");
        assert!(!s.take_requests().iter().any(|r| matches!(r, Request::Print(_))));
    }

    /// Task 7 fix (P21): a flood of CSI i queues one print request, not one alert each.
    #[test]
    fn print_floods_are_bounded() {
        let mut s = Screen::new(20, 4);
        s.feed(&b"\x1b[i".repeat(1000));
        assert_eq!(s.take_requests(), vec![Request::Print(PrintJob::Screen)]);
        s.feed(b"\x1b[i");
        assert_eq!(s.take_requests(), vec![Request::Print(PrintJob::Screen)], "the next batch asks again once it was taken");
    }

    /// Task 7 fix: a title report answers once a batch, as the answerback does.
    #[test]
    fn title_reports_are_one_per_batch() {
        let mut s = Screen::new(20, 4);
        s.set_look(Look { allow_title_reporting: true, ..Look::default() });
        s.trusted = true;
        s.feed(b"\x1b]2;hello\x07");
        let one = s.feed(b"\x1b[21t");
        assert_eq!(one, b"\x1b]lhello\x1b\\", "a title report answers");
        assert_eq!(s.feed(&b"\x1b[21t".repeat(1000)), one, "one reply per batch");
        assert_eq!(s.feed(&b"\x1b[20t\x1b[21t".repeat(10)), b"\x1b]Lhello\x1b\\", "20 and 21 share the one reply");
    }

    /// 13o Task 7 (B8): a capture with no end is bounded and never swallows all output.
    #[test]
    fn print_capture_is_bounded() {
        let mut s = Screen::new(20, 4);
        s.limits.copy = 64;
        s.feed(b"\x1b[5i");
        for _ in 0..40 {
            s.feed(b"0123456789");
        }
        s.feed(b"\x1b[2J\x1b[Hshown");
        assert_eq!(row_text(&s, 0), "shown");
        assert_eq!(s.take_requests(), vec![], "nothing is printed");
        assert!(s.print_capture.is_none());
        // Time: a capture older than the bound ends at the next output.
        s.feed(b"\x1b[5iold");
        s.backdate_print_capture();
        s.feed(b"\r\nnew");
        assert_eq!(row_text(&s, 1), "new");
        assert_eq!(s.take_requests(), vec![]);
    }

    /// 13o final review (Task 7 minor 3): a capture that ends by age in the middle of a sequence
    /// drops the rest of that sequence, so its tail never prints as text.
    #[test]
    fn a_print_capture_ending_by_age_mid_sequence_drops_the_tail() {
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b[5ihidden\x1b[1");
        s.backdate_print_capture();
        s.feed(b";31mshown");
        assert_eq!(row_text(&s, 0), "shown", "the tail of the sequence is not text");
        assert!(s.print_capture.is_none());
        assert_eq!(s.take_requests(), vec![]);
        // A string (OSC) cut the same way.
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b[5i\x1b]0;ti");
        s.backdate_print_capture();
        s.feed(b"tle\x07shown");
        assert_eq!(row_text(&s, 0), "shown");
    }

    /// 13o final review (new item 7): Reset cancels a sequence the program left open, in the
    /// scanner as in the screen's parser, so the tail of that sequence is not read as an event.
    #[test]
    fn reset_cancels_an_open_sequence_in_the_scanner() {
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b]52;c;QQ==");
        s.soft_reset();
        s.feed(b"\x07text");
        assert_eq!(row_text(&s, 0), "text");
        assert!(!s.take_requests().iter().any(|r| matches!(r, Request::ClipboardWrite(_))), "the cancelled OSC 52 wrote nothing");
    }

    /// 13o final review (Task 7 minor 1): the person's Reset works while a print job collects.
    #[test]
    fn reset_ends_a_print_capture() {
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b[?2004h\x1b[5ihidden");
        assert!(s.print_capture.is_some());
        s.soft_reset();
        assert!(s.print_capture.is_none(), "the capture ends");
        assert!(!s.term().mode().contains(TermMode::BRACKETED_PASTE), "and the reset reached the parser");
        s.feed(b"after");
        assert_eq!(row_text(&s, 0), "after");
    }

    /// 13o Task 7 (B8): RIS, a prompt mark and a command end each end the capture unprinted.
    #[test]
    fn print_capture_ends_at_a_prompt() {
        for end in [&b"\x1bc"[..], b"\x1b]133;A\x07", b"\x1b]133;D;0\x07"] {
            let mut s = Screen::new(20, 4);
            s.feed(b"\x1b[5ihidden");
            s.feed(end);
            s.feed(b"visible");
            assert_eq!(row_text(&s, 0), "visible", "{end:?}");
            assert_eq!(s.take_requests(), vec![], "{end:?}");
        }
    }

    /// 13o final review (Task 7 minor 2): with the switch on, a tab at the last column wraps even
    /// with auto-wrap off (`MS:2814-2817` does not read DECAWM).
    #[test]
    fn tabs_wrap_ignores_auto_wrap() {
        let cell = |s: &Screen, l: i32, c: usize| s.term.grid()[Line(l)][Column(c)].c;
        let mut s = Screen::new(10, 3);
        s.set_rules(crate::emu::Rules { tabs_wrap: true, ..Default::default() });
        s.feed(b"\x1b[?7l\x1b[1;10H\tx");
        assert_eq!(cell(&s, 1, 8), 'x', "wrapped to the next row, to the stop after column 0");
        assert_eq!(cell(&s, 0, 9), ' ');
    }

    /// 13o Task 7: tabs wrap only with the switch; the pending-wrap tab does nothing either way.
    #[test]
    fn tabs_wrap_follows_iterm2() {
        use alacritty_terminal::term::cell::Flags;
        let cell = |s: &Screen, l: i32, c: usize| s.term.grid()[Line(l)][Column(c)].c;
        let mut s = Screen::new(10, 3);
        s.feed(b"\x1b[1;10H\tx");
        assert_eq!(cell(&s, 0, 9), 'x');
        assert_eq!(cell(&s, 1, 8), ' ');
        let mut s = Screen::new(10, 3);
        s.set_rules(crate::emu::Rules { tabs_wrap: true, ..Default::default() });
        s.feed(b"\x1b[1;10H\tx");
        assert_eq!(cell(&s, 1, 8), 'x');
        assert!(s.term.grid()[Line(0)][Column(9)].flags.contains(Flags::WRAPLINE), "soft wrap");
        // Mid-line tabs are unchanged with the switch on.
        s.feed(b"\x1b[3;1H\ty");
        assert_eq!(cell(&s, 2, 8), 'y');
        // A pending wrap: the tab does nothing, and the next character wraps as usual.
        let mut s = Screen::new(10, 3);
        s.feed(b"0123456789\tz");
        assert_eq!(cell(&s, 0, 9), '9');
        assert_eq!(cell(&s, 1, 0), 'z');
    }

    /// 13o Task 3 (Review Focus 1): CSI 3 J asks while the key is unset and the history stays.
    #[test]
    fn csi_3j_is_held_and_asked() {
        use crate::emu::Rules;
        let hist = |s: &Screen| s.term().grid().history_size();
        let filled = |rules: Rules| {
            let mut s = Screen::new(20, 3);
            s.set_rules(rules);
            for i in 0..52 {
                s.feed(format!("line{i}\r\n").as_bytes());
            }
            s.take_requests();
            assert_eq!(hist(&s), 50);
            s
        };
        let mut s = filled(Rules::default());
        s.feed(b"\x1b[3J");
        assert_eq!(hist(&s), 50);
        assert_eq!(s.take_requests(), vec![Request::AskClearHistory]);
        // Output keeps flowing while the ask is pending, and a flood asks once.
        s.feed(b"\x1b[3J\x1b[3J\x1b[000003J\x1b[3:1Jtail");
        assert_eq!(hist(&s), 50);
        assert!(row_text(&s, 2).contains("tail") || row_text(&s, 1).contains("tail"));
        assert_eq!(s.take_requests(), vec![Request::AskClearHistory]);
        // A split read leaves the parser clean.
        s.feed(b"\x1b[");
        s.feed(b"3Jok");
        s.take_requests();
        assert!((0..3).any(|l| row_text(&s, l).contains("ok")));
        let mut s = filled(Rules { clear_history: Some(false), ..Default::default() });
        s.feed(b"\x1b[3J");
        assert_eq!(hist(&s), 0);
        assert_eq!(s.take_requests(), vec![Request::SavedClearHistory(true)], "the saved Always Allow is listed");
        let mut s = filled(Rules { clear_history: Some(true), ..Default::default() });
        s.feed(b"\x1b[3J\x1b[0003J");
        assert_eq!(hist(&s), 50);
        assert_eq!(s.take_requests(), vec![Request::SavedClearHistory(false)], "the saved Always Deny is listed once");
        // ED 2 is never held and never touches the history.
        let mut s = filled(Rules::default());
        s.feed(b"\x1b[2J");
        assert!(hist(&s) >= 50);
        assert!(s.take_requests().is_empty());
    }

    /// 13o Task 3: the user's clears and OSC 1337 ClearScrollback are never gated.
    #[test]
    fn user_clears_are_not_gated() {
        let hist = |s: &Screen| s.term().grid().history_size();
        let filled = || {
            let mut s = Screen::new(20, 3);
            for i in 0..52 {
                s.feed(format!("line{i}\r\n").as_bytes());
            }
            s
        };
        let mut s = filled();
        assert_eq!(hist(&s), 50);
        s.clear(true);
        assert_eq!(hist(&s), 0);
        let mut s = filled();
        s.feed(b"\x1b]1337;ClearScrollback\x07");
        assert_eq!(hist(&s), 0);
        assert!(s.take_requests().is_empty());
    }

    /// 13o Task 2: the OSC 8 length cap.
    #[test]
    fn url_length_follows_iterm2() {
        use crate::emu::Rules;
        let link = |s: &Screen| s.term.grid()[Line(0)][Column(0)].hyperlink().map(|h| h.uri().to_string());
        let feed = |max: usize, text: &[u8]| {
            let mut s = Screen::new(20, 3);
            s.set_rules(Rules { max_url: max, ..Default::default() });
            s.feed(text);
            s
        };
        let long = b"\x1b]8;;http://a.b/cdefgh\x1b\\x\x1b]8;;\x1b\\";
        assert_eq!(link(&feed(10, long)), None);
        assert_eq!(link(&feed(2_097_152, long)).as_deref(), Some("http://a.b/cdefgh"));
        assert_eq!(link(&feed(10, b"\x1b]8;;http://a\x1b\\y")).as_deref(), Some("http://a"));
        // A refused link neither starts nor ends one: the open link stays open.
        let s = feed(10, b"\x1b]8;;http://a\x1b\\x\x1b]8;;http://a.b/cdefgh\x1b\\y");
        assert_eq!(s.term.grid()[Line(0)][Column(1)].hyperlink().map(|h| h.uri().to_string()).as_deref(), Some("http://a"));
        // A later OSC 8 with no URL still ends the link.
        let s = feed(10, b"\x1b]8;;http://a\x1b\\x\x1b]8;;\x1b\\y");
        assert!(s.term.grid()[Line(0)][Column(1)].hyperlink().is_none());
    }

    /// 13o Task 2 (B2): a held event that reads state runs after a synchronized update is drawn.
    #[test]
    fn held_reads_flush_synchronized_output() {
        let mut s = Screen::new(20, 3);
        s.feed(b"\x1b[?2026hab\x1b[5i");
        assert_eq!(row_text(&s, 0), "ab", "the update was flushed before the held sequence");
    }

    /// 13o Task 2: a string over the cap is cut at the cap and its tail does not print.
    #[test]
    fn a_huge_osc_does_not_print_its_tail() {
        let mut s = Screen::new(20, 3);
        let mut big = b"\x1b]0;".to_vec();
        big.extend(std::iter::repeat_n(b'A', (1 << 20) + 10));
        big.extend(b"\x07z");
        s.feed(&big);
        assert_eq!(row_text(&s, 0), "z");
        // Like iTerm2, the string is cut at the cap (vte ends it on CAN).
        assert!(s.title().is_some_and(|t| t.len() <= 1 << 20), "the string is cut at the cap");
        s.feed(b"\x1b]0;ok\x07");
        assert_eq!(s.title(), Some("ok"));
    }

    /// Every spelling vte takes as CSI 3 J is gated, including a C0 byte, DEL or a byte of 0x80 or
    /// more between the ESC and the `[` (vte stays in Escape through them) and C0 bytes inside the
    /// sequence (13o Task 2 fix, B1).
    #[test]
    fn every_vte_spelling_of_csi_3j_is_gated() {
        use crate::emu::Rules;
        let forms: Vec<Vec<u8>> = vec![
            b"\x1b[3J".to_vec(),
            b"\x1b\x00[3J".to_vec(),
            b"\x1b\x07[3J".to_vec(),
            b"\x1b\r[3J".to_vec(),
            b"\x1b\x7f[3J".to_vec(),
            b"\x1b\xc3[3J".to_vec(),
            b"\x1b\x9b[3J".to_vec(),
            b"\x1b\x00\x7f\xff[3J".to_vec(),
            b"\x1b[\x003J".to_vec(),
            b"\x1b[3\rJ".to_vec(),
            b"\x1b[3\x7fJ".to_vec(),
            b"\x1b[0003J".to_vec(),
            b"\x1b[3:1J".to_vec(),
            b"\x1b\x1b[3J".to_vec(),
            b"\x1b[1\x1b[3J".to_vec(),
        ];
        for form in forms {
            let mut s = Screen::with_scrollback(20, 3, 100);
            for i in 0..52 {
                s.feed(format!("line{i}\r\n").as_bytes());
            }
            s.take_requests();
            let before = s.term().grid().history_size();
            s.feed(&form);
            s.feed(b"after");
            assert_eq!(s.term().grid().history_size(), before, "{form:?} cleared history");
            assert_eq!(s.take_requests(), vec![Request::AskClearHistory], "{form:?} did not ask");
            assert!((0..3).any(|l| row_text(&s, l).contains("after")), "{form:?} left the parser mid-sequence");
            // The same spelling split at every byte.
            for cut in 1..form.len() {
                let mut s = Screen::with_scrollback(20, 3, 100);
                for i in 0..52 {
                    s.feed(format!("line{i}\r\n").as_bytes());
                }
                s.take_requests();
                s.feed(&form[..cut]);
                s.feed(&form[cut..]);
                s.feed(b"after");
                assert_eq!(s.term().grid().history_size(), before, "{form:?} split at {cut} cleared history");
                assert!((0..3).any(|l| row_text(&s, l).contains("after")), "{form:?} split at {cut} swallowed text");
            }
            // With the key set to allow, the same spelling clears.
            let mut s = Screen::with_scrollback(20, 3, 100);
            s.set_rules(Rules { clear_history: Some(false), ..Default::default() });
            for i in 0..52 {
                s.feed(format!("line{i}\r\n").as_bytes());
            }
            s.feed(&form);
            assert_eq!(s.term().grid().history_size(), 0, "{form:?} should clear when allowed");
        }
    }

    /// The REP switch and the OSC cut see the same forms vte does.
    #[test]
    fn other_gates_see_vte_spellings() {
        use crate::emu::Rules;
        let mut s = Screen::new(20, 3);
        s.set_rules(Rules { rep: false, ..Default::default() });
        s.feed(b"a\x1b\x00[3b\x1b\x7f[3b\x1b[\x003b");
        assert_eq!(row_text(&s, 0), "a");
        let mut s = Screen::new(20, 3);
        let mut big = b"\x1b\x00]0;".to_vec();
        big.extend(std::iter::repeat_n(b'A', (1 << 20) + 10));
        big.extend(b"\x07z");
        s.feed(&big);
        assert_eq!(row_text(&s, 0), "z");
        assert!(s.title().is_some_and(|t| t.len() <= 1 << 20), "the string is cut at the cap");
    }

    /// Random streams of the bytes that matter never clear history while the key is unset: what
    /// the scanner holds is what vte (alacritty) would run, whatever the spelling or the splits.
    #[test]
    fn random_streams_never_clear_history_unasked() {
        const ALPHABET: &[u8] = b"\x1b\x1b\x1b\x1b[[[3333JJJ;:0\x00\x07\r\x7f\x18\x1a\xc3\x9b\\]P_X^?q";
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..3000 {
            let mut s = Screen::with_scrollback(20, 3, 100);
            for i in 0..52 {
                s.feed(format!("line{i}\r\n").as_bytes());
            }
            s.take_requests();
            let before = s.term().grid().history_size();
            let len = 4 + (next() % 20) as usize;
            let stream: Vec<u8> = (0..len).map(|_| ALPHABET[(next() % ALPHABET.len() as u64) as usize]).collect();
            let mut at = 0;
            while at < stream.len() {
                let n = 1 + (next() % 7) as usize;
                let end = (at + n).min(stream.len());
                s.feed(&stream[at..end]);
                at = end;
            }
            assert!(s.term().grid().history_size() >= before, "round {round}: {stream:?} cleared history");
        }
    }
    /// 13o Task 2 fix 4: REP after a character with combining marks repeats the whole cell, and a
    /// cell keeps a bounded number of marks.
    #[test]
    fn rep_repeats_the_whole_cell_and_marks_are_bounded() {
        let cell = |s: &Screen, c: usize| {
            let cell = &s.term.grid()[Line(0)][Column(c)];
            let mut t = cell.c.to_string();
            t.extend(cell.zerowidth().unwrap_or(&[]));
            t
        };
        let mut s = Screen::new(20, 3);
        s.feed("e\u{301}\x1b[2b".as_bytes());
        assert_eq!((cell(&s, 0), cell(&s, 1), cell(&s, 2), cell(&s, 3)), ("e\u{301}".to_string(), "e\u{301}".to_string(), "e\u{301}".to_string(), " ".to_string()));
        // A plain character repeats as before, and so does a wide one.
        let mut s = Screen::new(20, 3);
        s.feed("a\x1b[2b".as_bytes());
        assert_eq!((cell(&s, 0), cell(&s, 1), cell(&s, 2)), ("a".into(), "a".into(), "a".into()));
        let mut s = Screen::new(20, 3);
        s.feed("\u{4e2d}\u{301}\x1b[1b".as_bytes());
        assert_eq!((cell(&s, 0), cell(&s, 2)), ("\u{4e2d}\u{301}".to_string(), "\u{4e2d}\u{301}".to_string()));
        // The switch still drops it.
        let mut s = Screen::new(20, 3);
        s.set_rules(crate::emu::Rules { rep: false, ..Default::default() });
        s.feed("e\u{301}\x1b[2b".as_bytes());
        assert_eq!(cell(&s, 1), " ");
        // A flood adds no marks to the first cell, and no cell holds more than the cap.
        let mut s = Screen::new(20, 3);
        s.feed("e\u{301}\x1b[65535b\x1b[65535b".as_bytes());
        assert!(s.term.grid()[Line(0)][Column(0)].zerowidth().map(<[char]>::len).unwrap_or(0) <= 1);
        let mut s = Screen::new(20, 3);
        s.feed(format!("e{}", "\u{301}".repeat(100)).as_bytes());
        let marks = s.term.grid()[Line(0)][Column(0)].zerowidth().map(<[char]>::len).unwrap_or(0);
        assert_eq!(marks, alacritty_terminal::term::cell::MAX_ZEROWIDTH);
        s.feed("\x1b[65535b".as_bytes());
        let most = (0..3).flat_map(|l| (0..20).map(move |c| (l, c))).map(|(l, c)| s.term.grid()[Line(l)][Column(c)].zerowidth().map(<[char]>::len).unwrap_or(0)).max();
        assert_eq!(most, Some(alacritty_terminal::term::cell::MAX_ZEROWIDTH));
    }
    /// 13o Task 2 fix 3: the title stack stays small however long the titles and however many
    /// pushes (a 1 MiB title pushed 4096 times held 4 GiB).
    #[test]
    fn the_title_stack_is_bounded() {
        let mut s = Screen::new(20, 3);
        let mut title = b"\x1b]0;".to_vec();
        title.extend(std::iter::repeat_n(b'T', 600_000));
        title.push(7);
        s.feed(&title);
        for _ in 0..4096 {
            s.feed(b"\x1b[22t");
        }
        let stack = s.term.title_stack();
        assert!(stack.len() <= 10, "depth {}", stack.len());
        let bytes: usize = stack.iter().flatten().map(String::len).sum();
        assert!(bytes <= 10 * 4096, "{bytes} bytes held");
        // The newest title comes back (cut), and a short title is unchanged.
        s.feed(b"\x1b]0;short\x07\x1b[22t\x1b]0;other\x07\x1b[23t");
        assert_eq!(s.title(), Some("short"));
    }

    /// The text of grid row `l` of the grid shown (history above line 0 is negative).
    fn shown_row(s: &Screen, l: i32) -> String {
        row_text(s, l)
    }

    fn history_texts(g: &alacritty_terminal::grid::Grid<alacritty_terminal::term::cell::Cell>) -> Vec<String> {
        use alacritty_terminal::grid::Dimensions;
        (1..=g.history_size() as i32)
            .rev()
            .map(|n| (0..g.columns()).map(|c| g[Line(-n)][Column(c)].c).collect::<String>().trim_end().to_string())
            .collect()
    }

    /// 13o Task 4 (Review Focus 4, R3): lines that scroll off the alternate screen are kept, move
    /// into the main history when the program leaves, and are dropped with the switch off.
    #[test]
    fn alternate_screen_keeps_history() {
        let look = |on| Look { alt_scrollback: on, scrollback: 100, ..Look::default() };
        let mut s = Screen::with_look(10, 3, Palette::default(), look(true));
        s.feed(b"\x1b[?1049h");
        s.feed(b"1\r\n2\r\n3\r\n4\r\n5");
        assert_eq!(s.term().grid().history_size(), 2);
        assert_eq!(history_texts(s.term().grid()), ["1", "2"]);
        // The main screen's own history is separate while the alternate screen is up.
        assert_eq!(s.term().primary_grid().history_size(), 0);
        s.feed(b"\x1b[?1049l");
        assert_eq!(history_texts(s.term().grid()), ["1", "2"]);
        assert_eq!(s.term().grid().history_size(), 2);
        // Entering again starts the alternate history afresh.
        s.feed(b"\x1b[?1049h");
        assert_eq!(s.term().grid().history_size(), 0);
        s.feed(b"\x1b[?1049l");
        assert_eq!(s.term().grid().history_size(), 2);
        // Switch off: nothing kept, nothing added.
        let mut s = Screen::with_look(10, 3, Palette::default(), look(false));
        s.feed(b"\x1b[?1049h1\r\n2\r\n3\r\n4\r\n5");
        assert_eq!(s.term().grid().history_size(), 0);
        s.feed(b"\x1b[?1049l");
        assert_eq!(s.term().grid().history_size(), 0);
        assert!(Look::default().alt_scrollback);
        // A new profile value reaches a running screen, both ways.
        let mut s = Screen::with_look(10, 3, Palette::default(), look(false));
        s.set_look(look(true));
        s.feed(b"\x1b[?1049h1\r\n2\r\n3\r\n4");
        assert_eq!(s.term().grid().history_size(), 1);
        s.set_look(look(false));
        assert_eq!(s.term().grid().history_size(), 0);
    }

    /// 13o Task 4: leaving the alternate screen puts its history above the main history without
    /// renumbering the screen's rows (`scrolled_off`, which marks and triggers number rows by),
    /// and a full history drops its oldest rows into `dropped`.
    #[test]
    fn alternate_history_joins_the_main_history() {
        let mut s = Screen::with_scrollback(10, 3, 4);
        s.feed(b"m1\r\nm2\r\nm3\r\nm4");
        let (scrolled, dropped) = (s.term().grid().scrolled_off(), s.term().grid().dropped());
        assert_eq!(history_texts(s.term().grid()), ["m1"]);
        s.feed(b"\x1b[?1049h\x1b[Ha\r\nb\r\nc\r\nd\r\ne");
        s.feed(b"\x1b[?1049l");
        assert_eq!(history_texts(s.term().grid()), ["m1", "a", "b"]);
        assert_eq!(s.term().grid().scrolled_off(), scrolled);
        assert_eq!(s.term().grid().dropped(), dropped);
        // Past the limit (4) the oldest rows are lost and counted.
        s.feed(b"\x1b[?1049h\x1b[H1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\x1b[?1049l");
        assert_eq!(history_texts(s.term().grid()), ["1", "2", "3", "4"]);
        assert_eq!(s.term().grid().dropped(), dropped + 3);
        // RIS in the alternate screen leaves no history behind.
        s.feed(b"\x1b[?1049h1\r\n2\r\n3\r\n4\x1bc");
        assert_eq!(s.term().grid().history_size(), 0);
    }

    /// 13o Task 4 fix: ED 2 in the alternate screen saves the screen first, as iTerm2
    /// (`MS:1712-1720`), whatever Save Scroll Buffer When Clearing says.
    #[test]
    fn full_clear_saves_the_alternate_screen() {
        let look = |on| Look { alt_scrollback: on, scrollback: 100, ..Look::default() };
        let mut s = Screen::with_look(10, 4, Palette::default(), look(true));
        s.feed(b"\x1b[?1049ha\r\nb\x1b[2J");
        assert_eq!(history_texts(s.term().grid()), ["a", "b"]);
        assert_eq!(shown_row(&s, 0), "");
        let mut s = Screen::with_look(10, 4, Palette::default(), look(false));
        s.feed(b"\x1b[?1049ha\r\nb\x1b[2J");
        assert_eq!(s.term().grid().history_size(), 0);
        // The main screen's ED 2 is unchanged.
        let mut s = Screen::with_look(10, 4, Palette::default(), look(true));
        s.feed(b"a\r\nb\x1b[2J");
        assert_eq!(history_texts(s.term().grid()), ["a", "b"]);
    }

    /// 13o Task 4 (MS:1729-1742): ED 0 at home in the alternate screen saves the screen first.
    #[test]
    fn clear_at_home_saves_the_screen() {
        use crate::emu::Rules;
        let look = |on| Look { alt_scrollback: on, scrollback: 100, ..Look::default() };
        let run = |on: bool, rules: Rules, alt: bool| {
            let mut s = Screen::with_look(10, 4, Palette::default(), look(on));
            s.set_rules(rules);
            if alt {
                s.feed(b"\x1b[?1049h");
            }
            s.feed(b"a\r\nb\x1b[H\x1b[J");
            s
        };
        let s = run(true, Rules::default(), true);
        assert_eq!(history_texts(s.term().grid()), ["a", "b"]);
        assert_eq!(shown_row(&s, 0), "");
        assert_eq!(shown_row(&s, 1), "");
        let s = run(true, Rules { save_on_clear: false, ..Rules::default() }, true);
        assert_eq!(s.term().grid().history_size(), 0);
        // The main screen never saves (zsh, issue 8822).
        let s = run(true, Rules::default(), false);
        assert_eq!(s.term().grid().history_size(), 0);
        // Alternate scrollback off: iTerm2 hands a nil line buffer, nothing is saved.
        let s = run(false, Rules::default(), true);
        assert_eq!(s.term().grid().history_size(), 0);
        // Only from the home cell, and a plain ED 0 elsewhere clears below as before.
        let mut s = Screen::with_look(10, 4, Palette::default(), look(true));
        s.feed(b"\x1b[?1049ha\r\nb\x1b[2;1H\x1b[J");
        assert_eq!(s.term().grid().history_size(), 0);
        assert_eq!(shown_row(&s, 0), "a");
        // A blank screen saves nothing.
        let mut s = Screen::with_look(10, 4, Palette::default(), look(true));
        s.feed(b"\x1b[?1049h\x1b[H\x1b[J");
        assert_eq!(s.term().grid().history_size(), 0);
    }

    /// 13o Task 4 (`MS+TD:480-521`): a CUP above the running command's output saves the screen,
    /// before the command has printed anything.
    #[test]
    fn cursor_above_prompt_saves_the_screen() {
        use crate::emu::Rules;
        let look = Look { scrollback: 100, ..Look::default() };
        let start = |rules: Rules| {
            let mut s = Screen::with_look(10, 6, Palette::default(), look);
            s.set_rules(rules);
            s.feed(b"old1\r\nold2\r\n\x1b]133;A\x07\x1b]133;B\x07");
            s
        };
        let mut s = start(Rules::default());
        s.feed(b"\x1b]133;C\x07");
        s.feed(b"\x1b[H");
        assert_eq!(history_texts(s.term().grid()), ["old1", "old2"]);
        assert_eq!((0..6).map(|l| shown_row(&s, l)).collect::<String>(), "");
        // Painting then moving home saves nothing more.
        s.feed(b"x\x1b[3;1Hy\x1b[H");
        assert_eq!(s.term().grid().history_size(), 2);
        // Output first, in a read of its own or the same read, saves nothing.
        let mut s = start(Rules::default());
        s.feed(b"\x1b]133;C\x07");
        s.feed(b"x");
        s.feed(b"\x1b[H");
        assert_eq!(s.term().grid().history_size(), 0);
        let mut s = start(Rules::default());
        s.feed(b"\x1b]133;C\x07x\x1b[H");
        assert_eq!(s.term().grid().history_size(), 0);
        assert_eq!(shown_row(&s, 0), "old1");
        // The same read can also start the command and move home.
        let mut s = start(Rules::default());
        s.feed(b"\x1b]133;C\x07\x1b[H");
        assert_eq!(s.term().grid().history_size(), 2);
        // CUP with parameters and HVP both count.
        let mut s = start(Rules::default());
        s.feed(b"\x1b]133;C\x07\x1b[1;1f");
        assert_eq!(s.term().grid().history_size(), 2);
        // A CUP that stays at or below the output start saves nothing.
        let mut s = start(Rules::default());
        s.feed(b"\x1b]133;C\x07\x1b[3;1H");
        assert_eq!(s.term().grid().history_size(), 0);
        // No running command: nothing.
        let mut s = Screen::with_look(10, 6, Palette::default(), look);
        s.feed(b"old1\r\nold2\r\n\x1b[H");
        assert_eq!(s.term().grid().history_size(), 0);
        let mut s = start(Rules::default());
        s.feed(b"\x1b[H");
        assert_eq!(s.term().grid().history_size(), 0);
        // The command ended: nothing.
        let mut s = start(Rules::default());
        s.feed(b"\x1b]133;C\x07\x1b]133;D;0\x07\x1b[H");
        assert_eq!(s.term().grid().history_size(), 0);
        // The switch off: nothing.
        let mut s = start(Rules { save_above_prompt: false, ..Rules::default() });
        s.feed(b"\x1b]133;C\x07\x1b[H");
        assert_eq!(s.term().grid().history_size(), 0);
        // The alternate screen: nothing.
        let mut s = start(Rules::default());
        s.feed(b"\x1b]133;C\x07\x1b[?1049h\x1b[H\x1b[?1049l");
        assert_eq!(history_texts(s.term().grid()), Vec::<String>::new());
    }

    // ---- 13o Task 5: character widths ----

    fn width_cell(s: &Screen, line: i32, col: usize) -> Cell {
        s.term().grid()[alacritty_terminal::index::Point::new(Line(line), Column(col))].clone()
    }

    /// The column of the first cell holding `ch` on `line`.
    fn column_of(s: &Screen, line: i32, ch: char) -> Option<usize> {
        (0..s.term().columns()).find(|&c| width_cell(s, line, c).c == ch)
    }

    fn wide_look() -> Look {
        Look::default()
    }

    #[test]
    fn widths_follow_iterm2() {
        use alacritty_terminal::term::cell::Flags;
        // U+200B advances the cursor by default and takes a cell of its own (R3).
        let mut s = Screen::new(10, 3);
        s.feed("a\u{200B}b".as_bytes());
        assert_eq!(column_of(&s, 0, 'a'), Some(0));
        assert_eq!(width_cell(&s, 0, 1).c, '\u{200B}');
        assert_eq!(column_of(&s, 0, 'b'), Some(2));
        // With the switch off it rides on the previous cell.
        let mut s = Screen::new(10, 3);
        s.set_rules(crate::emu::Rules { zwsp_advances: false, ..crate::emu::Rules::default() });
        s.feed("a\u{200B}b".as_bytes());
        assert_eq!(column_of(&s, 0, 'b'), Some(1));
        assert_eq!(width_cell(&s, 0, 0).zerowidth(), Some(&['\u{200B}'][..]));
        // Ambiguous characters widen only with the profile switch.
        let mut s = Screen::new(10, 3);
        s.feed("\u{00A7}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(1));
        let mut s = Screen::with_look(10, 3, Palette::default(), Look { ambiguous_wide: true, ..wide_look() });
        s.feed("\u{00A7}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(2));
        assert!(width_cell(&s, 0, 0).flags.contains(Flags::WIDE_CHAR));
        assert!(width_cell(&s, 0, 1).flags.contains(Flags::WIDE_CHAR_SPACER));
        // Emoji are two cells from Unicode 9, one before.
        let mut s = Screen::with_look(10, 3, Palette::default(), Look { unicode_version: 8, ..wide_look() });
        s.feed("\u{1F600}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(1));
        let mut s = Screen::with_look(10, 3, Palette::default(), Look { unicode_version: 9, ..wide_look() });
        s.feed("\u{1F600}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(2));
        // A CJK character is two cells in both.
        let mut s = Screen::with_look(10, 3, Palette::default(), Look { unicode_version: 8, ..wide_look() });
        s.feed("\u{4E00}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(2));
        // OSC 1337 UnicodeVersion changes the table, and a pop restores the profile's.
        let mut s = Screen::new(10, 3);
        s.feed(b"\x1b]1337;UnicodeVersion=8\x07");
        s.feed("\u{1F600}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(1));
        s.feed(b"\r\n\x1b]1337;UnicodeVersion=0\x07");
        s.feed("\u{1F600}y".as_bytes());
        assert_eq!(column_of(&s, 1, 'y'), Some(2));
        // A later profile edit re-sends the rule.
        let mut s = Screen::new(10, 3);
        s.set_look(Look { ambiguous_wide: true, ..wide_look() });
        s.feed("\u{00A7}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(2));
        let mut s = Screen::new(10, 3);
        s.set_profile_unicode(8);
        s.feed("\u{1F600}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(1));
    }

    /// 13o final review I6: an unterminated OSC 52 of 3 MiB does not wedge the screen, and what
    /// follows its terminator prints normally.
    #[test]
    fn a_runaway_osc52_ends_cleanly() {
        let mut s = Screen::new(10, 3);
        s.feed(b"\x1b]52;c;");
        let chunk = vec![b'A'; 64 * 1024];
        for _ in 0..48 {
            s.feed(&chunk);
        }
        s.feed(b"\x07ok");
        assert_eq!(column_of(&s, 0, 'o'), Some(0));
        assert_eq!(column_of(&s, 0, 'k'), Some(1));
        assert_eq!(column_of(&s, 0, 'A'), None, "the string never printed");
    }

    /// 13o final review I5: a mark or a selector never has a width of its own, so it stays on its
    /// base with Ambiguous Double Width on or off (the tables are only asked about bases), and
    /// iTerm2's ignorable characters take no cell (`SC:520-522`).
    #[test]
    fn ambiguous_wide_keeps_marks_on_their_base() {
        let x_at = |adw: bool, text: &str| {
            let mut s = Screen::with_look(12, 3, Palette::default(), Look { ambiguous_wide: adw, ..wide_look() });
            s.feed(format!("{text}x").as_bytes());
            column_of(&s, 0, 'x')
        };
        for adw in [true, false] {
            assert_eq!(x_at(adw, "e\u{301}"), Some(1), "e + accent, ADW {adw}");
            assert_eq!(x_at(adw, "\u{2764}\u{FE0F}"), Some(2), "heart + VS16, ADW {adw}");
            assert_eq!(x_at(adw, "\u{304B}\u{3099}"), Some(2), "ka + voiced mark, ADW {adw}");
            assert_eq!(x_at(adw, "a\u{FE00}"), Some(1), "a + VS1, ADW {adw}");
            // Ignorable characters get no cell (the Hangul fillers are in the full-width tables).
            for filler in ["\u{115F}", "\u{3164}", "\u{FFA0}", "\u{AD}"] {
                assert_eq!(x_at(adw, &format!("a{filler}")), Some(1), "{filler:?}, ADW {adw}");
            }
        }
        assert_eq!(x_at(true, "\u{A7}"), Some(2), "a base still widens");
        assert_eq!(x_at(false, "\u{A7}"), Some(1));
    }

    /// Task 5 (iTerm2 ec087cf9b): a skin tone modifier after an Emoji_Modifier_Base joins its
    /// cell as one two-column cell; after anything else it keeps its own cell; a ZWJ sequence
    /// is one cell run as wide as its first emoji.
    #[test]
    fn skin_tones_keep_their_own_cells_and_zwj_joins() {
        let x_at = |text: &str, prefix: &str| {
            let mut s = Screen::new(12, 3);
            s.feed(format!("{prefix}{text}x").as_bytes());
            column_of(&s, 0, 'x')
        };
        assert_eq!(x_at("\u{270C}\u{1F3FD}", ""), Some(2));
        assert_eq!(x_at("\u{1F44D}\u{1F3FD}", ""), Some(2));
        assert_eq!(x_at("\u{1F44D}\u{1F3FB}", ""), Some(2));
        assert_eq!(x_at("\u{270C}\u{1F3FD}", "\x1b[?1049h"), Some(2));
        assert_eq!(x_at("a\u{1F3FD}", ""), Some(3));
        assert_eq!(x_at("\u{1F3FD}", ""), Some(2));
        // ZWJ sequences: a family is two cells; skin tones on Emoji_Modifier_Base stay in one cell.
        assert_eq!(x_at("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}", ""), Some(2));
        assert_eq!(x_at("\u{1F468}\u{1F3FD}\u{200D}\u{1F469}\u{1F3FD}", ""), Some(2));
        assert_eq!(x_at("a\u{200D}\u{1F469}", ""), Some(3));
        assert_eq!(x_at("\u{2764}\u{FE0F}\u{200D}\u{1F525}", ""), Some(2), "heart on fire");
        // Extended_Pictographic is the exact table: a check mark and a cross are not pictographs.
        assert_eq!(x_at("\u{2713}\u{200D}\u{2717}", ""), Some(2));
    }

    #[test]
    fn vs16_widens_in_place() {
        use alacritty_terminal::term::cell::Flags;
        let heart = "\u{2764}\u{FE0F}";
        // The primary screen widens by default (R3).
        let mut s = Screen::new(10, 3);
        s.feed(format!("{heart}x").as_bytes());
        assert!(width_cell(&s, 0, 0).flags.contains(Flags::WIDE_CHAR));
        assert!(width_cell(&s, 0, 1).flags.contains(Flags::WIDE_CHAR_SPACER));
        assert_eq!(column_of(&s, 0, 'x'), Some(2));
        assert_eq!(width_cell(&s, 0, 0).zerowidth(), Some(&['\u{FE0F}'][..]), "the mark stays");
        // The alternate screen leaves it narrow, unless vs16_all.
        let mut s = Screen::new(10, 3);
        s.feed(format!("\x1b[?1049h{heart}x").as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(1));
        let mut s = Screen::new(10, 3);
        s.set_rules(crate::emu::Rules { vs16_all: true, ..crate::emu::Rules::default() });
        s.feed(format!("\x1b[?1049h{heart}x").as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(2));
        // The primary switch off: narrow there too.
        let mut s = Screen::new(10, 3);
        s.set_rules(crate::emu::Rules { vs16_primary: false, ..crate::emu::Rules::default() });
        s.feed(format!("{heart}x").as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(1));
        // A base that does not take VS16 stays narrow.
        let mut s = Screen::new(10, 3);
        s.feed("A\u{FE0F}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(1));
        // In the last column the widening wraps the heart as a wide character written there would.
        let mut s = Screen::new(10, 3);
        s.feed(format!("123456789{heart}x").as_bytes());
        assert!(width_cell(&s, 0, 9).flags.contains(Flags::LEADING_WIDE_CHAR_SPACER));
        assert_eq!(width_cell(&s, 1, 0).c, '\u{2764}');
        assert!(width_cell(&s, 1, 0).flags.contains(Flags::WIDE_CHAR));
        assert!(width_cell(&s, 1, 1).flags.contains(Flags::WIDE_CHAR_SPACER));
        assert_eq!(column_of(&s, 1, 'x'), Some(2));
        assert_eq!(width_cell(&s, 1, 0).zerowidth(), Some(&['\u{FE0F}'][..]), "the mark moved with it");
        // With line wrap off it stays narrow.
        let mut s = Screen::new(10, 3);
        s.feed(format!("\x1b[?7l123456789{heart}").as_bytes());
        assert!(!width_cell(&s, 0, 9).flags.contains(Flags::WIDE_CHAR));
        assert_eq!(width_cell(&s, 0, 9).c, '\u{2764}');
        // A base that is already wide is left as it is.
        let mut s = Screen::new(10, 3);
        s.feed(format!("{heart}\u{FE0F}x").as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(2));
        // Insert mode shifts the text to the right of the widened cell.
        let mut s = Screen::new(10, 3);
        s.feed(format!("Q\x1b[1G\x1b[4h{heart}").as_bytes());
        assert!(width_cell(&s, 0, 0).flags.contains(Flags::WIDE_CHAR));
        assert!(width_cell(&s, 0, 1).flags.contains(Flags::WIDE_CHAR_SPACER));
        assert_eq!(width_cell(&s, 0, 2).c, 'Q');
        // The first half of a wide character to its right loses its spacer.
        let mut s = Screen::new(10, 3);
        s.feed("a\u{4E00}\x1b[1G".as_bytes());
        s.feed(heart.as_bytes());
        assert!(width_cell(&s, 0, 0).flags.contains(Flags::WIDE_CHAR));
        assert!(width_cell(&s, 0, 1).flags.contains(Flags::WIDE_CHAR_SPACER));
        assert!(!width_cell(&s, 0, 1).flags.contains(Flags::WIDE_CHAR));
        assert!(!width_cell(&s, 0, 2).flags.contains(Flags::WIDE_CHAR_SPACER), "no stray spacer");
        // At the left edge with nothing before it, nothing widens.
        let mut s = Screen::new(10, 3);
        s.feed("\u{FE0F}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(0));
    }

    #[test]
    fn flags_stay_two_cells() {
        use alacritty_terminal::term::cell::Flags;
        let us = "\u{1F1FA}\u{1F1F8}";
        let off = crate::emu::Rules { full_width_flags: false, ..crate::emu::Rules::default() };
        // A pair is two cells with the switch on and off, and one cluster.
        for rules in [crate::emu::Rules::default(), off] {
            let mut s = Screen::new(10, 3);
            s.set_rules(rules);
            s.feed(format!("{us}x").as_bytes());
            assert_eq!(column_of(&s, 0, 'x'), Some(2), "{rules:?}");
            assert!(width_cell(&s, 0, 0).flags.contains(Flags::WIDE_CHAR));
            assert!(width_cell(&s, 0, 1).flags.contains(Flags::WIDE_CHAR_SPACER));
            assert_eq!(width_cell(&s, 0, 0).zerowidth(), Some(&['\u{1F1F8}'][..]));
        }
        // A lone indicator is two cells with the switch on (R3), one with it off.
        let mut s = Screen::new(10, 3);
        s.feed("\u{1F1FA}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(2));
        let mut s = Screen::new(10, 3);
        s.set_rules(off);
        s.feed("\u{1F1FA}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(1));
        // With the switch off a pair starting in the last column wraps as a wide character.
        let mut s = Screen::new(10, 3);
        s.set_rules(off);
        s.feed(format!("123456789{us}x").as_bytes());
        assert!(width_cell(&s, 0, 9).flags.contains(Flags::LEADING_WIDE_CHAR_SPACER));
        assert_eq!(width_cell(&s, 1, 0).c, '\u{1F1FA}');
        assert!(width_cell(&s, 1, 0).flags.contains(Flags::WIDE_CHAR));
        assert_eq!(column_of(&s, 1, 'x'), Some(2));
        // With it on the first indicator wraps itself and the second joins.
        let mut s = Screen::new(10, 3);
        s.feed(format!("123456789{us}x").as_bytes());
        assert_eq!(width_cell(&s, 1, 0).c, '\u{1F1FA}');
        assert_eq!(column_of(&s, 1, 'x'), Some(2));
        // A third indicator starts a new cell.
        let mut s = Screen::new(10, 3);
        s.feed("\u{1F1FA}\u{1F1F8}\u{1F1E6}x".as_bytes());
        assert_eq!(width_cell(&s, 0, 2).c, '\u{1F1E6}');
        assert_eq!(column_of(&s, 0, 'x'), Some(4));
    }

    #[test]
    fn unicode_version_defaults_to_9() {
        assert_eq!(Look::default().unicode_version, 9);
        assert_eq!(Look::from_profile(&crate::profile::Profile::stock()).unicode_version, 9);
        let mut s = Screen::new(10, 3);
        s.feed("\u{1F600}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(2));
        let mut p = crate::profile::Profile::stock();
        p.values.insert("Unicode Version".into(), toml::Value::Integer(8));
        let look = Look::from_profile(&p);
        assert_eq!(look.unicode_version, 8);
        let mut s = Screen::with_look(10, 3, Palette::default(), look);
        s.feed("\u{1F600}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(1));
        let row = crate::schema::find("Unicode Version").unwrap();
        assert_eq!(row.default, Some(toml::Value::Integer(9)));
    }

    /// An ASCII or Latin-1 session keeps C1 ST, which reaches the parser decoded, as C2 9C; a
    /// Latin-1 letter whose UTF-8 ends in 9C stays in the payload (iTerm2 `c7f29ab63`).
    #[test]
    fn dcs_in_8bit_c1_mode_still_ends_at_0x9c() {
        let decoded = |bytes: &[u8]| crate::encoding::Decoder::new(28591).feed(bytes, crate::encoding::system());
        for chunk in [64, 1] {
            let mut s = Screen::new(20, 3);
            s.set_answerback_encoding(28591);
            let mut feed = |s: &mut Screen, bytes: &[u8]| decoded(bytes).chunks(chunk).flat_map(|c| s.feed(c)).collect::<Vec<u8>>();
            assert_eq!(feed(&mut s, b"\x1bP$qm\x9cok"), b"\x1bP1$r0m\x1b\\", "chunks of {chunk}");
            assert_eq!(s.text().trim_end(), "ok", "chunks of {chunk}");
            // 0xDC is U+00DC, C3 9C in UTF-8.
            assert_eq!(feed(&mut s, b"\x1bP$q\xdczz\x1b\\!"), b"\x1bP0$r\x1b\\", "chunks of {chunk}");
            assert_eq!(s.text().trim_end(), "ok!", "chunks of {chunk}");
            // A scanner started over keeps the mode.
            s.restart_scanner();
            assert_eq!(feed(&mut s, b"\x1bP$qm\x9c"), b"\x1bP1$r0m\x1b\\", "chunks of {chunk}");
        }
    }

    #[test]
    fn sgr_4_6_and_up_is_ignored() {
        use alacritty_terminal::term::cell::Flags;
        let flags = |s: &Screen, col: usize| s.term().grid()[Line(0)][Column(col)].flags;
        let mut s = Screen::new(10, 3);
        s.feed(b"\x1b[4:3ma\x1b[4:6mb\x1b[4:99mc\x1b[0m\x1b[4:6md\x1b[4me");
        assert!(flags(&s, 0).contains(Flags::UNDERCURL));
        assert!(flags(&s, 1).contains(Flags::UNDERCURL) && !flags(&s, 1).contains(Flags::UNDERLINE));
        assert!(flags(&s, 2).contains(Flags::UNDERCURL) && !flags(&s, 2).contains(Flags::UNDERLINE));
        assert!(!flags(&s, 3).intersects(Flags::ALL_UNDERLINES), "not turned on by itself");
        assert!(flags(&s, 4).contains(Flags::UNDERLINE));
    }

    #[test]
    fn capabilities_report_ambiguous_width() {
        let mut s = Screen::with_look(10, 3, Palette::default(), Look { ambiguous_wide: true, ..wide_look() });
        s.clipboard_allowed = true;
        let reply = String::from_utf8(s.feed(b"\x1b]1337;Capabilities\x07")).unwrap();
        assert!(reply.contains("Aw") && reply.contains("Uw9"), "{reply}");
        let mut s = Screen::new(10, 3);
        let reply = String::from_utf8(s.feed(b"\x1b]1337;Capabilities\x07")).unwrap();
        assert!(!reply.contains("Aw") && reply.contains("Uw9"), "{reply}");
    }

    /// 13o Task 9: OSC 72 registers a program for drops, and only a trusted screen answers.
    #[test]
    fn kitty_dnd_registers_on_the_screen() {
        let mut s = Screen::new(10, 3);
        assert!(!s.dnd.accepting());
        let reply = s.feed(b"\x1b]72;t=q:i=5\x1b\\\x1b]72;t=a;text/uri-list\x1b\\");
        assert_eq!(reply, b"\x1b]72;t=q:i=5\x1b\\");
        assert!(s.dnd.accepting());
        assert!(s.dnd_accepting());
        s.feed(b"\x1b]72;t=A\x07");
        assert!(!s.dnd.accepting(), "BEL ends it too");
        // A split read registers once.
        s.feed(b"\x1b]72;t=a;text/ur");
        assert!(!s.dnd.accepting());
        s.feed(b"i-list\x1b\\");
        assert!(s.dnd.accepting());
        // Untrusted: nothing answers and nothing registers (B7); a held registration is dropped.
        let mut s = Screen::new(10, 3);
        s.trusted = false;
        assert_eq!(s.feed(b"\x1b]72;t=q:i=5\x1b\\\x1b]72;t=a;text/uri-list\x1b\\"), b"");
        assert!(!s.dnd.accepting() && !s.dnd_accepting());
        s.trusted = true;
        s.feed(b"\x1b]72;t=a;text/uri-list\x1b\\");
        s.trusted = false;
        assert!(s.dnd.accepting() && !s.dnd_accepting(), "trust lost: no drop is reported");
        // Replies are bounded in a batch: a flood of queries answers 64.
        let mut s = Screen::new(10, 3);
        let flood = "\x1b]72;t=q\x1b\\".repeat(1000);
        assert_eq!(s.feed(flood.as_bytes()).len(), 64 * "\x1b]72;t=q\x1b\\".len());
        // Only replies are counted: a message of 100 chunks in one read still completes, and its
        // first and last parts are never joined with the middle skipped.
        let mut s = Screen::new(10, 3);
        let mut chunks = "\x1b]72;t=a:m=1;a\x1b\\".repeat(100);
        chunks.push_str("\x1b]72;t=a:m=0;text/uri-list\x1b\\");
        s.feed(chunks.as_bytes());
        assert!(s.dnd.accepting(), "the m=0 chunk was not skipped");
        // And the next batch starts clean: no leaked half message.
        s.feed(b"\x1b]72;t=A\x1b\\");
        assert!(!s.dnd.accepting());
    }

    /// 13p S8 x 13q P4: the dead program's OSC 9;4 bar goes when it ends (and so before a
    /// restart's relaunch), and the window is asked to redraw.
    #[test]
    fn program_ended_clears_the_progress_bar() {
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b]9;4;1;40\x07");
        assert!(s.progress.visible());
        let _ = s.take_requests();
        s.program_ended();
        assert!(!s.progress.visible());
        assert!(s.take_requests().iter().any(|r| matches!(r, Request::Progress(false))));
    }

    /// The dead shell's `it2ssh=` does not serve the next one's SendConductor, nor its nonce a hook.
    #[test]
    fn program_ended_forgets_the_it2ssh_handshake() {
        for ended in [false, true] {
            let mut s = Screen::new(80, 4);
            let hook = |nonce: &str| format!("{nonce} 1 YQ== - Yg== id");
            let nonce = s.ssh_hooks.make_nonce("1", "YQ==", "Yg==");
            s.feed(b"\x1b]1337;it2ssh=a b c d\x07");
            s.take_requests();
            if ended {
                s.program_ended();
            }
            s.feed(b"\x1b]1337;SendConductor=v=3\x07");
            assert_eq!(s.take_requests().iter().any(|r| matches!(r, Request::SshSendConductor(_))), !ended, "ended {ended}");
            assert_eq!(s.ssh_hooks.take(&hook(&nonce)), !ended, "ended {ended}");
        }
    }

    /// A program that ended mid synchronized update, or with color reports on, leaves neither
    /// behind, through either reset (one string, item 20).
    #[test]
    fn the_end_reset_clears_sync_and_color_reports() {
        for ended in [true, false] {
            let mut s = Screen::new(20, 4);
            s.feed(b"\x1b[?2031h\x1b[?2026hheld");
            assert!(s.sync_deadline().is_some() && s.color_reports, "set up");
            if ended {
                s.program_ended();
            } else {
                s.append_end_message("Session Ended", "-");
            }
            assert_eq!(s.sync_deadline(), None, "ended={ended}: the synchronized update is over");
            assert!(!s.color_reports, "ended={ended}: color reports are off");
        }
    }

    /// A soft reset leaves a string the program left open, as the scanner restart does.
    #[test]
    fn a_soft_reset_restarts_the_scanner() {
        let mut s = Screen::new(20, 4);
        s.feed(b"\x1b]0;half a title");
        s.soft_reset();
        s.feed(b"ok");
        assert!(s.all_text().contains("ok"), "{:?}", s.all_text());
    }

    fn hist_extra(s: &mut Screen, row: usize, from: usize, to: usize) {
        s.push_extra(crate::seltext::Sub { start: crate::find::Pos { row, col: from }, end: crate::find::Pos { row, col: to }, mode: crate::seltext::Mode::Character, window: None, connected: false });
    }

    fn live_over(s: &mut Screen, line: i32, from: usize, to: usize) {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(line), Column(from)), Side::Left);
        sel.update(Point::new(Line(line), Column(to)), Side::Right);
        s.set_selection(Some(sel), crate::seltext::Mode::Character);
    }

    /// `iTermSelection.m:249-255`: extending a selection the API made drops its connected flag.
    #[test]
    fn extending_drops_the_connected_flag() {
        use crate::seltext::Mode;
        use alacritty_terminal::index::{Column, Line, Point, Side};
        let mut s = Screen::new(10, 3);
        s.feed(b"one two");
        let made = crate::seltext::Sub { start: crate::find::Pos { row: 0, col: 0 }, end: crate::find::Pos { row: 0, col: 2 }, mode: Mode::Character, window: None, connected: true };
        s.set_subs(vec![made.clone()]);
        assert!(s.subs()[0].connected);
        assert!(s.update_selection(Point::new(Line(0), Column(5)), Side::Right));
        assert!(!s.subs()[0].connected);
        s.set_subs(vec![made]);
        let sel = s.term().selection.clone().unwrap();
        s.reshape_selection(sel);
        assert!(!s.subs()[0].connected);
    }

    /// R-D5a, `extendPastNulls` (`iTermSelection.m:887-904`): once a drag covers a cell, an end in
    /// a line's trailing blanks goes to the width and a start in them back to the text's end.
    #[test]
    fn a_drag_extends_past_trailing_blanks() {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let span = |s: &Screen| s.subs().iter().map(|x| ((x.start.row, x.start.col), (x.end.row, x.end.col))).collect::<Vec<_>>();
        let mut s = Screen::new(10, 3);
        s.feed(b"one\r\ntwo two");
        let p = |line, col| Point::new(Line(line), Column(col));
        // A press alone covers nothing and is not extended.
        s.set_selection(Some(Selection::new(SelectionType::Simple, p(0, 0), Side::Left)), crate::seltext::Mode::Character);
        assert!(s.live_is_empty());
        assert!(s.update_selection(p(0, 5), Side::Right));
        assert_eq!(span(&s), [((0, 0), (0, 9))]);
        // Inside the text nothing moves.
        assert!(s.update_selection(p(0, 1), Side::Right));
        assert_eq!(span(&s), [((0, 0), (0, 1))]);
        // A drag that starts in the blanks starts at the text's end, and stays there.
        s.set_selection(Some(Selection::new(SelectionType::Simple, p(0, 7), Side::Left)), crate::seltext::Mode::Character);
        assert!(s.update_selection(p(0, 8), Side::Right));
        assert_eq!(span(&s), [((0, 3), (0, 9))]);
        assert!(s.update_selection(p(1, 2), Side::Right));
        assert_eq!(span(&s), [((0, 3), (1, 2))]);
        // Backwards: the drag's end is the start now, the anchor in the blanks the end.
        s.set_selection(Some(Selection::new(SelectionType::Simple, p(0, 7), Side::Left)), crate::seltext::Mode::Character);
        assert!(s.update_selection(p(0, 5), Side::Left));
        assert_eq!(span(&s), [((0, 3), (0, 9))]);
        // A box is left as it is.
        s.set_selection(Some(Selection::new(SelectionType::Block, p(0, 0), Side::Left)), crate::seltext::Mode::Box);
        assert!(s.update_selection(p(0, 5), Side::Right));
        assert_eq!(span(&s), [((0, 0), (0, 5))]);
        // A word or line drag (reshaped) is extended too.
        let mut sel = Selection::new(SelectionType::Simple, p(1, 4), Side::Left);
        sel.update(p(1, 8), Side::Right);
        s.set_selection(None, crate::seltext::Mode::Word);
        s.reshape_selection(sel);
        assert_eq!(span(&s), [((1, 4), (1, 9))]);
    }

    /// D5 review minor: a selection change or a resize drops the empty ranges SetSelection kept.
    #[test]
    fn the_kept_empty_ranges_go_with_the_selection() {
        let mut s = Screen::new(10, 3);
        s.feed(b"one");
        let empty = crate::api_misc::Sel { ty: alacritty_terminal::selection::SelectionType::Simple, mode: crate::seltext::Mode::Character, start: (0, 2), end: (0, 2), window: None, connected: false };
        s.sel.unselected = vec![(0, empty)];
        s.resize(8, 3);
        s.sync_selection();
        assert!(s.sel.unselected.is_empty(), "a resize");
        use alacritty_terminal::index::{Column, Line, Point, Side};
        let at = |col| Point::new(Line(0), Column(col));
        s.set_selection(Some(alacritty_terminal::selection::Selection::new(alacritty_terminal::selection::SelectionType::Simple, at(0), Side::Left)), crate::seltext::Mode::Character);
        s.sel.unselected = vec![(0, empty)];
        assert!(s.update_selection(at(1), Side::Right));
        assert!(s.sel.unselected.is_empty(), "a drag");
        // Output that takes the selection away takes them too.
        s.sel.unselected = vec![(0, empty)];
        s.term_mut().selection = None;
        s.sync_selection();
        assert!(s.sel.unselected.is_empty(), "output");
    }

    /// Review I2: subs from a client are clamped to the buffer; a huge BOX cannot hang a copy.
    #[test]
    fn set_subs_clamps_to_the_buffer() {
        use crate::seltext::{Mode, Sub};
        let mut s = Screen::new(10, 3);
        s.feed(b"one\r\ntwo\r\nthree");
        let sub = |a: (usize, usize), b: (usize, usize), mode| Sub { start: crate::find::Pos { row: a.0, col: a.1 }, end: crate::find::Pos { row: b.0, col: b.1 }, mode, window: Some((0, 1 << 40)), connected: false };
        let huge = usize::MAX / 2;
        let capped = s.set_subs(vec![
            sub((0, 0), (huge, 1 << 40), Mode::Box),
            sub((huge, 0), (huge, 3), Mode::Character),
            sub((2, 0), (2, 4), Mode::Character),
        ]);
        assert!(!capped);
        let subs = s.subs();
        assert_eq!(subs.len(), 2, "the sub past the buffer is gone: {subs:?}");
        assert_eq!(subs[0].end.row, 2);
        assert!(subs[0].end.col <= 9 && subs[0].window.is_none_or(|(_, hi)| hi <= 9));
        assert!(s.selection_text().is_some());
        assert!(!crate::styled_copy::runs(&s).is_empty());
    }

    #[test]
    fn extras_copy_with_the_live_selection() {
        let mut s = Screen::new(10, 3);
        s.feed(b"one\r\ntwo\r\nthree");
        live_over(&mut s, 2, 0, 4);
        hist_extra(&mut s, 0, 0, 2);
        assert_eq!(s.selection_text().as_deref(), Some("one\nthree"));
    }

    /// B2: a full scrollback dropping its oldest lines moves nothing the extras name.
    #[test]
    fn extras_follow_a_full_history() {
        let mut s = Screen::with_scrollback(10, 3, 4);
        s.feed(b"l0\r\nl1\r\nl2\r\nl3\r\nl4\r\nl5\r\nl6\r\nl7");
        let history = s.term().grid().history_size();
        live_over(&mut s, 2, 0, 1);
        hist_extra(&mut s, history, 0, 1);
        assert_eq!(s.selection_text().as_deref(), Some("l5\nl7"));
        s.feed(b"\r\nl8\r\nl9");
        assert!(s.term().grid().dropped() >= 3);
        assert_eq!(s.selection_text().as_deref(), Some("l5\nl7"), "same text after more lines were dropped");
        // Five more lines push l5 out of the buffer: that extra is gone, the live one too.
        s.feed(b"\r\na\r\nb\r\nc\r\nd\r\ne");
        assert!(!s.selection_text().unwrap_or_default().contains("l5"), "a line that left the buffer is not copied");
        assert_ne!(s.selection_text().as_deref(), Some("l5\nl7"), "and nothing stands in for it");
    }

    #[test]
    fn extras_die_on_reflow_and_splice() {
        let mut s = Screen::new(10, 3);
        s.feed(b"one\r\ntwo\r\nthree");
        live_over(&mut s, 2, 0, 4);
        hist_extra(&mut s, 0, 0, 2);
        s.resize(8, 3);
        assert!(s.sel.extras.is_empty(), "a resize drops them");
        live_over(&mut s, 2, 0, 4);
        hist_extra(&mut s, 0, 0, 2);
        s.feed(b"\x1b[?1049h");
        assert!(s.sel.extras.is_empty(), "so does the other screen");
        live_over(&mut s, 0, 0, 1);
        hist_extra(&mut s, 1, 0, 1);
        s.feed(b"\x1bc");
        assert!(s.sel.extras.is_empty(), "and a reset");
    }

    /// Review I1 (B2): clearing the scrollback renumbers the rows without moving `dropped`, so
    /// extras made before it must go (CSI 3 J with consent, Clear Scrollback Buffer).
    #[test]
    fn extras_die_on_history_clear() {
        let fill = || {
            let mut s = Screen::new(10, 3);
            s.set_rules(crate::emu::Rules { clear_history: Some(false), ..Default::default() });
            s.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
            assert!(s.term().grid().history_size() >= 2);
            // A live selection on the screen (it survives a history clear) and an extra in the history.
            live_over(&mut s, 2, 0, 3);
            hist_extra(&mut s, 0, 0, 2);
            assert_eq!(s.selection_text().as_deref(), Some("one\nfive"));
            s
        };
        let mut s = fill();
        s.feed(b"\x1b[3J");
        assert_eq!(s.term().grid().history_size(), 0);
        assert!(s.sel.extras.is_empty(), "CSI 3 J drops the extras");
        assert_ne!(s.selection_text().as_deref(), Some("two\nfive"), "no wrong rows copied");
        let mut s = fill();
        s.clear(true);
        assert!(s.sel.extras.is_empty(), "Clear Scrollback Buffer drops the extras");
        assert_eq!(s.selection_text().as_deref(), Some("five"), "only the live selection is left");
    }

    #[test]
    fn internal_clears_drop_extras() {
        let mut s = Screen::new(10, 3);
        s.feed(b"one\r\ntwo\r\nthree");
        live_over(&mut s, 2, 0, 4);
        hist_extra(&mut s, 0, 0, 2);
        s.splice_rows(0, 0, Vec::new());
        assert!(s.sel.extras.is_empty() && s.term().selection.is_none(), "splice_rows");
        live_over(&mut s, 2, 0, 4);
        hist_extra(&mut s, 0, 0, 2);
        s.clear_from(0);
        assert!(s.sel.extras.is_empty() && s.term().selection.is_none(), "clear_from");
    }

    #[test]
    fn output_that_clears_the_live_selection_drops_extras() {
        let mut s = Screen::new(10, 3);
        s.feed(b"one\r\ntwo\r\nthree");
        live_over(&mut s, 2, 0, 4);
        hist_extra(&mut s, 0, 0, 2);
        s.term_mut().selection = None;
        s.sync_selection();
        assert!(s.sel.extras.is_empty());
        assert_eq!(s.selection_text(), None);
    }

    #[test]
    fn visual_runs_copy_through_subs() {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let mut s = Screen::new(10, 3);
        s.feed("ab \u{5d0}\u{5d1}\r\nplain".as_bytes());
        let p = |col: usize| Point::new(Line(0), Column(col));
        s.set_selection(Some(Selection::new(SelectionType::Simple, p(0), Side::Left)), crate::seltext::Mode::Character);
        assert!(s.drag_visual_selection((0, 0, false), (0, 3, true)));
        assert_eq!(s.subs().len(), 2, "one sub per run");
        assert_eq!(s.selection_text().as_deref(), Some("ab \u{5d1}"), "the aleph, never swept, stays out");
        s.set_selection(Some(Selection::new(SelectionType::Simple, p(0), Side::Left)), crate::seltext::Mode::Character);
        assert!(s.drag_visual_selection((0, 3, false), (1, 1, true)));
        assert_eq!(s.selection_text().as_deref(), Some("\u{5d0}\u{5d1}\npl"));
    }

    #[test]
    fn extras_with_a_visual_live_selection() {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let mut s = Screen::new(10, 3);
        s.feed("ab \u{5d0}\u{5d1}\r\nplain".as_bytes());
        let p = |col: usize| Point::new(Line(0), Column(col));
        s.set_selection(Some(Selection::new(SelectionType::Simple, p(0), Side::Left)), crate::seltext::Mode::Character);
        assert!(s.drag_visual_selection((0, 0, false), (0, 3, true)));
        hist_extra(&mut s, 1, 0, 4);
        assert_eq!(s.selection_text().as_deref(), Some("ab \u{5d1}\nplain"));
    }

    #[test]
    fn copy_options_reach_the_text() {
        let mut s = Screen::new(10, 3);
        s.feed(b"ab   \r\ncd");
        live_over(&mut s, 0, 0, 9);
        assert_eq!(s.selection_text().as_deref(), Some("ab"));
        s.copy_options.trim = false;
        assert_eq!(s.selection_text().as_deref(), Some("ab        "), "a line keeps its spaces up to the selection's end");
        s.copy_options = crate::seltext::Options { trim: true, last_newline: true };
        assert_eq!(s.selection_text().as_deref(), Some("ab\n"));
    }

    #[test]
    fn a_tab_copies_as_one_tab() {
        let mut s = Screen::new(20, 2);
        s.feed(b"a\tb");
        live_over(&mut s, 0, 0, 9);
        assert_eq!(s.selection_text().as_deref(), Some("a\tb"));
    }

    fn raw_row(s: &Screen, l: i32) -> String {
        (0..s.term.columns()).map(|c| s.term.grid()[Line(l)][Column(c)].c).collect()
    }

    fn filled_test_screen() -> Screen {
        let mut s = Screen::new(20, 15);
        for row in 0..15 {
            let mut line = String::new();
            for col in 0..20 {
                let ch = (b'a' + ((row * 2 + col) % 26) as u8) as char;
                line.push(ch);
            }
            s.feed(format!("\x1b[{};1H{line}", row + 1).as_bytes());
        }
        s
    }

    #[test]
    fn deccra_reads_destination_row_then_column() {
        let mut s = filled_test_screen();
        // Copy rows 1..2 cols 1..2 ("ab" on row 1, "cd" on row 2) to Ptd=5, Pld=10 (0-based row 4, col 9).
        s.feed(b"\x1b[1;1;2;2;1;5;10;1$v");
        assert_eq!(&raw_row(&s, 4)[9..11], "ab");
        assert_eq!(&raw_row(&s, 5)[9..11], "cd");
        // Source rows and other cells remain intact.
        assert_eq!(&raw_row(&s, 0)[..4], "abcd");
        assert_eq!(&raw_row(&s, 9)[..4], "stuv");

        // Overlapping copy (shift right and down by 1) uses a temporary copy.
        let mut o = Screen::new(6, 3);
        o.feed(b"abc\r\ndef");
        o.feed(b"\x1b[1;1;2;3;1;2;2;1$v");
        assert_eq!(raw_row(&o, 0), "abc   ");
        assert_eq!(raw_row(&o, 1), "dabc  ");
        assert_eq!(raw_row(&o, 2), " def  ");
    }

    #[test]
    fn deccra_destination_counts_from_margins_in_origin_mode() {
        let mut s = filled_test_screen();
        // DECOM on, DECSTBM 3..10, DECSLRM 5..20: Ptd=1, Pld=1 means 0-based row 2, col 4.
        s.feed(b"\x1b[?69h\x1b[3;10r\x1b[5;20s\x1b[?6h");
        // Source 1;1;2;2 inside margins is rows 2..3 cols 4..5 ("ij" and "kl").
        s.feed(b"\x1b[1;1;2;2;1;1;1;1$v");
        assert_eq!(&raw_row(&s, 2)[4..6], "ij");
        assert_eq!(&raw_row(&s, 3)[4..6], "kl");
        // Copy margins' top-left 1x2 ("ij") to margins' row 2, col 3 (0-based row 3, col 6).
        s.feed(b"\x1b[1;1;1;2;1;2;3;1$v");
        assert_eq!(&raw_row(&s, 3)[6..8], "ij");
        // Destination clipped to bottom/right margin in origin mode (cannot spill past row 10 / col 20).
        s.feed(b"\x1b[1;1;2;2;1;8;16;1$v");
        assert_eq!(&raw_row(&s, 9)[19..20], "i");
        // With DECOM off, destination is absolute.
        let mut abs = filled_test_screen();
        abs.feed(b"\x1b[1;1;1;2;1;2;3;1$v");
        assert_eq!(&raw_row(&abs, 1)[2..4], "ab");
        // Below VT400, rectangle ops are ignored.
        abs.set_level(300);
        let snap = raw_row(&abs, 0);
        abs.feed(b"\x1b[65;1;1;1;3$x\x1b[1;1;1;3$z\x1b[2;1;2;3;1;1;1;1$v");
        assert_eq!(raw_row(&abs, 0), snap);
    }

    #[test]
    fn decfra_rejects_out_of_range_characters() {
        let mut s = filled_test_screen();
        let before: Vec<String> = (0..15).map(|r| raw_row(&s, r)).collect();
        for bad in [31u32, 127, 159, 256, 65568, 65601] {
            s.feed(format!("\x1b[{bad};1;1;1;3$x").as_bytes());
            let after: Vec<String> = (0..15).map(|r| raw_row(&s, r)).collect();
            assert_eq!(after, before, "code {bad} must fill nothing");
        }
        s.feed(b"\x1b[65;1;1;1;3$x");
        assert_eq!(&raw_row(&s, 0)[..5], "AAAde");
        // Boundary valid codes 32, 126, 160, 255 fill.
        s.feed(b"\x1b[32;2;1;2;1$x\x1b[126;2;2;2;2$x\x1b[160;2;3;2;3$x\x1b[255;2;4;2;4$x");
        assert_eq!(raw_row(&s, 1).chars().take(4).collect::<String>(), " ~\u{a0}\u{ff}");
    }

    #[test]
    fn decera_erases_to_blank_keeping_nothing() {
        use alacritty_terminal::term::cell::Flags;
        use alacritty_terminal::vte::ansi::{Color, NamedColor};
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;31;44;7;4mabcdefghij\r\nklmnopqrst\x1b[0m");
        // Erase row 1 cols 2..4 (0-based row 0, cols 1..=3).
        s.feed(b"\x1b[1;2;1;4$z");
        assert_eq!(raw_row(&s, 0), "a   efghij");
        for col in 1..=3 {
            let cell = &s.term().grid()[Line(0)][Column(col)];
            assert_eq!(cell.c, ' ');
            assert_eq!(cell.fg, Color::Named(NamedColor::Foreground));
            assert_eq!(cell.bg, Color::Named(NamedColor::Background));
            assert_eq!(cell.flags, Flags::empty());
            assert!(cell.extra.is_none());
        }
        // Adjacent cells keep their styling.
        let kept = &s.term().grid()[Line(0)][Column(0)];
        assert!(kept.flags.contains(Flags::BOLD | Flags::INVERSE));
    }

    #[test]
    fn dch_at_the_right_margin_deletes_that_cell() {
        // Cursor moved to the last column with CUP: CSI P deletes that cell and next char lands there.
        let mut s = Screen::new(10, 3);
        s.feed(b"abcdefghij\x1b[1;10H\x1b[P");
        assert_eq!(raw_row(&s, 0), "abcdefghi ");
        assert_eq!(s.term().grid().cursor.point.column, Column(9));
        assert!(!s.term().grid().cursor.input_needs_wrap);
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 0), "abcdefghiZ");
        assert_eq!(raw_row(&s, 1), "          ");

        // Right after printing in the last column (pending wrap set): CSI P clears pending wrap and
        // deletes the last column (xterm & upstream 86296f248).
        let mut s = Screen::new(10, 3);
        s.feed(b"abcdefghij\x1b[P");
        assert_eq!(raw_row(&s, 0), "abcdefghi ");
        assert_eq!(s.term().grid().cursor.point.column, Column(9));
        assert!(!s.term().grid().cursor.input_needs_wrap);
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 0), "abcdefghiZ");
        assert_eq!(raw_row(&s, 1), "          ");

        // Large count with pending wrap deletes only the last column.
        let mut s = Screen::new(10, 3);
        s.feed(b"abcdefghij\x1b[3P");
        assert_eq!(raw_row(&s, 0), "abcdefghi ");
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 0), "abcdefghiZ");
        assert_eq!(raw_row(&s, 1), "          ");

        // With DECSLRM right margin on the last column: DCH acts on the last column.
        let mut s = Screen::new(10, 3);
        s.feed(b"\x1b[?69h\x1b[3;10s\x1b[1;1Habcdefghij\x1b[P");
        assert_eq!(raw_row(&s, 0), "abcdefghi ");
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 0), "abcdefghiZ");
        assert_eq!(raw_row(&s, 1), "          ");

        // With DECSLRM right margin left of the last column and wrap pending outside margins:
        // DCH does nothing and the wrap stays pending.
        let mut s = Screen::new(10, 3);
        s.feed(b"abcdef\x1b[?69h\x1b[1;5s\x1b[1;7Hghij\x1b[P");
        assert_eq!(raw_row(&s, 0), "abcdefghij");
        assert!(s.term().grid().cursor.input_needs_wrap);
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 0), "abcdefghij");
        assert_eq!(raw_row(&s, 1), "Z         ");
    }

    #[test]
    fn ich_and_ech_on_pending_wrap() {
        // ICH right after printing in the last column cancels pending wrap and inserts at last col.
        let mut s = Screen::new(10, 3);
        s.feed(b"abcdefghij\x1b[@");
        assert_eq!(raw_row(&s, 0), "abcdefghi ");
        assert_eq!(s.term().grid().cursor.point.column, Column(9));
        assert!(!s.term().grid().cursor.input_needs_wrap);
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 0), "abcdefghiZ");
        assert_eq!(raw_row(&s, 1), "          ");

        // ECH right after printing in the last column cancels pending wrap and erases last col.
        let mut s = Screen::new(10, 3);
        s.feed(b"abcdefghij\x1b[X");
        assert_eq!(raw_row(&s, 0), "abcdefghi ");
        assert!(!s.term().grid().cursor.input_needs_wrap);
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 0), "abcdefghiZ");
        assert_eq!(raw_row(&s, 1), "          ");

        // ECH with huge count and pending wrap erases only the last column.
        let mut s = Screen::new(10, 3);
        s.feed(b"abcdefghij\x1b[3X");
        assert_eq!(raw_row(&s, 0), "abcdefghi ");
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 0), "abcdefghiZ");
        assert_eq!(raw_row(&s, 1), "          ");

        // Outside left/right margins with pending wrap: ICH does nothing (wrap stays pending),
        // while ECH has no margin check and erases the last column.
        let mut s = Screen::new(10, 3);
        s.feed(b"abcdef\x1b[?69h\x1b[1;5s\x1b[1;7Hghij\x1b[@");
        assert_eq!(raw_row(&s, 0), "abcdefghij");
        assert!(s.term().grid().cursor.input_needs_wrap);
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 1), "Z         ");

        let mut s = Screen::new(10, 3);
        s.feed(b"abcdef\x1b[?69h\x1b[1;5s\x1b[1;7Hghij\x1b[X");
        assert_eq!(raw_row(&s, 0), "abcdefghi ");
        assert!(!s.term().grid().cursor.input_needs_wrap);
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 0), "abcdefghiZ");
        assert_eq!(raw_row(&s, 1), "          ");
    }

    #[test]
    fn huge_rect_params_clip_to_the_screen() {
        // Huge DECFRA fills on-screen cells cleanly.
        let mut s = filled_test_screen();
        s.feed(b"\x1b[88;1;1;2147483639;2147483639$x");
        for row in 0..15 {
            assert_eq!(raw_row(&s, row), "X".repeat(20));
        }

        // Huge corner in origin mode clips to margins.
        let mut s = filled_test_screen();
        s.feed(b"\x1b[?69h\x1b[11;15r\x1b[11;20s\x1b[?6h");
        s.feed(b"\x1b[88;1;1;2147483639;2147483639$x");
        assert_eq!(&raw_row(&s, 9)[..], "stuvwxyzabcdefghijkl");
        assert_eq!(&raw_row(&s, 10)[10..], "XXXXXXXXXX");
        assert_eq!(&raw_row(&s, 14)[10..], "XXXXXXXXXX");

        // Huge DECERA in origin mode clips to margins.
        s.feed(b"\x1b[1;1;2147483639;2147483639$z");
        assert_eq!(&raw_row(&s, 10)[10..], "          ");
        assert_eq!(&raw_row(&s, 10)[..10], "uvwxyzabcd");

        // Huge DECCRA source and destination do not panic or overflow; off-screen dest is a no-op.
        let mut s = filled_test_screen();
        let before: Vec<String> = (0..15).map(|r| raw_row(&s, r)).collect();
        s.feed(b"\x1b[2147483639;2147483639;2147483639;2147483639;2147483639;2147483639;2147483639;2147483639$v");
        let after: Vec<String> = (0..15).map(|r| raw_row(&s, r)).collect();
        assert_eq!(after, before);

        // Huge source bottom/right clips to screen and copies to (1,1).
        let mut s = filled_test_screen();
        s.feed(b"\x1b[2;3;2147483639;2147483639;1;1;1;1$v");
        assert_eq!(&raw_row(&s, 0)[..18], &before[1][2..20]);

        // Huge DCH/ICH/ECH counts clip to the line without overflowing.
        let mut s = Screen::new(10, 2);
        s.feed(b"abcdefghij\x1b[1;4H\x1b[2147483639P");
        assert_eq!(raw_row(&s, 0), "abc       ");
        let mut s = Screen::new(10, 2);
        s.feed(b"abcdefghij\x1b[1;4H\x1b[2147483639@");
        assert_eq!(raw_row(&s, 0), "abc       ");
        let mut s = Screen::new(10, 2);
        s.feed(b"abcdefghij\x1b[1;4H\x1b[2147483639X");
        assert_eq!(raw_row(&s, 0), "abc       ");
    }

    #[test]
    fn deccra_wide_char_splits_and_default_rect_params() {
        use alacritty_terminal::term::cell::Flags;

        // Omitted / 0 bottom and right parameters default to screen edges.
        let mut s = filled_test_screen();
        s.feed(b"\x1b[65;14;18;;$x");
        assert_eq!(&raw_row(&s, 13)[17..], "AAA");
        assert_eq!(&raw_row(&s, 14)[17..], "AAA");
        assert_eq!(&raw_row(&s, 12)[17..], "pqr");
        s.feed(b"\x1b[14;18;;$z");
        assert_eq!(&raw_row(&s, 13)[17..], "   ");
        assert_eq!(&raw_row(&s, 14)[17..], "   ");
        s.feed(b"\x1b[1;1;;;1;2;3;1$v");
        assert_eq!(&raw_row(&s, 1)[2..], "abcdefghijklmnopqr");
        s.feed(b"\x1b[;;;$z");
        for row in 0..15 {
            assert_eq!(raw_row(&s, row), "                    ");
        }

        // DECCRA cutting the left or right half of a wide character blanks the cut half.
        let mut w = Screen::new(6, 3);
        w.feed("a\u{4e00}b".as_bytes());
        // Row 0: [a, \u4e00(WIDE_CHAR), ' '(WIDE_CHAR_SPACER), b, ' ', ' '].
        // Copy cols 3..4 (1-based: starts on WIDE_CHAR_SPACER at col 2) to row 2 col 1.
        w.feed(b"\x1b[1;3;1;4;1;2;1;1$v");
        let dst0 = &w.term().grid()[Line(1)][Column(0)];
        assert_eq!(dst0.c, ' ');
        assert!(!dst0.flags.intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER));
        assert_eq!(w.term().grid()[Line(1)][Column(1)].c, 'b');

        // Copy cols 1..2 (1-based: ends on WIDE_CHAR at col 1) to row 3 col 1.
        w.feed(b"\x1b[1;1;1;2;1;3;1;1$v");
        assert_eq!(w.term().grid()[Line(2)][Column(0)].c, 'a');
        let dst1 = &w.term().grid()[Line(2)][Column(1)];
        assert_eq!(dst1.c, ' ');
        assert!(!dst1.flags.intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER));

        // Erasing only the right half of a wide char clears WIDE_CHAR on the left half; erasing
        // only the left half clears WIDE_CHAR_SPACER on the right half.
        let mut e = Screen::new(6, 2);
        e.feed("a\u{4e00}b".as_bytes());
        e.feed(b"\x1b[1;3;1;3$z");
        assert_eq!(e.term().grid()[Line(0)][Column(1)].c, ' ');
        assert!(!e.term().grid()[Line(0)][Column(1)].flags.contains(Flags::WIDE_CHAR));
        let mut e2 = Screen::new(6, 2);
        e2.feed("a\u{4e00}b".as_bytes());
        e2.feed(b"\x1b[1;2;1;2$z");
        assert!(!e2.term().grid()[Line(0)][Column(2)].flags.contains(Flags::WIDE_CHAR_SPACER));
    }

    #[test]
    fn decera_clears_leading_wide_char_spacer_at_col_2() {
        use alacritty_terminal::term::cell::Flags;

        // Wrap a wide character onto row 1 Column(0)..Column(1), placing LEADING_WIDE_CHAR_SPACER
        // at row 0 last_column().
        let make_wrapped = || {
            let mut s = Screen::new(5, 3);
            s.feed("abcd\u{4e00}z".as_bytes());
            assert!(s.term().grid()[Line(0)][Column(4)].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER));
            assert!(s.term().grid()[Line(1)][Column(0)].flags.contains(Flags::WIDE_CHAR));
            assert!(s.term().grid()[Line(1)][Column(1)].flags.contains(Flags::WIDE_CHAR_SPACER));
            s
        };

        // Split at left == 1 (1-based column 2) via DECERA, DECFRA, and DECCRA.
        let mut s = make_wrapped();
        s.feed(b"\x1b[2;2;2;2$z");
        assert!(!s.term().grid()[Line(0)][Column(4)].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER));
        assert!(!s.term().grid()[Line(1)][Column(0)].flags.contains(Flags::WIDE_CHAR));

        let mut s = make_wrapped();
        s.feed(b"\x1b[88;2;2;2;2$x");
        assert!(!s.term().grid()[Line(0)][Column(4)].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER));
        assert_eq!(s.term().grid()[Line(1)][Column(1)].c, 'X');

        let mut s = make_wrapped();
        s.feed(b"\x1b[1;1;1;1;1;2;2;1$v");
        assert!(!s.term().grid()[Line(0)][Column(4)].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER));
        assert_eq!(s.term().grid()[Line(1)][Column(1)].c, 'a');

        // Split at left == 0 (1-based column 1) also clears LEADING_WIDE_CHAR_SPACER.
        let mut s = make_wrapped();
        s.feed(b"\x1b[2;1;2;1$z");
        assert!(!s.term().grid()[Line(0)][Column(4)].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER));
        assert!(!s.term().grid()[Line(1)][Column(1)].flags.contains(Flags::WIDE_CHAR_SPACER));
    }

    #[test]
    fn a_skin_tone_after_a_modifier_base_joins_one_wide_cell() {
        use alacritty_terminal::term::cell::Flags;
        // Thumbs up + light skin tone: columns 0..2, one cell holding both code points.
        let mut s = Screen::new(10, 3);
        s.feed("\u{1F44D}\u{1F3FB}x".as_bytes());
        let c0 = width_cell(&s, 0, 0);
        assert_eq!(c0.c, '\u{1F44D}');
        assert_eq!(c0.zerowidth(), Some(&['\u{1F3FB}'][..]));
        assert!(c0.flags.contains(Flags::WIDE_CHAR));
        assert!(width_cell(&s, 0, 1).flags.contains(Flags::WIDE_CHAR_SPACER));
        assert_eq!(column_of(&s, 0, 'x'), Some(2));

        // Narrow Emoji_Modifier_Base (U+261D) + skin tone becomes one 2-column cell even in alt screen.
        for prefix in ["", "\x1b[?1049h"] {
            let mut s = Screen::new(10, 3);
            s.feed(format!("{prefix}\u{261D}\u{1F3FB}x").as_bytes());
            let c0 = width_cell(&s, 0, 0);
            assert_eq!(c0.c, '\u{261D}', "prefix={prefix:?}");
            assert_eq!(c0.zerowidth(), Some(&['\u{1F3FB}'][..]));
            assert!(c0.flags.contains(Flags::WIDE_CHAR));
            assert!(width_cell(&s, 0, 1).flags.contains(Flags::WIDE_CHAR_SPACER));
            assert_eq!(column_of(&s, 0, 'x'), Some(2));
        }

        // Optional VS16 between base and skin tone still joins one cell.
        let mut s = Screen::new(10, 3);
        s.feed("\u{261D}\u{FE0F}\u{1F3FB}x".as_bytes());
        assert_eq!(width_cell(&s, 0, 0).c, '\u{261D}');
        assert_eq!(width_cell(&s, 0, 0).zerowidth(), Some(&['\u{FE0F}', '\u{1F3FB}'][..]));
        assert_eq!(column_of(&s, 0, 'x'), Some(2));

        // ZWJ sequence with skin tones stays one two-column cell.
        let mut s = Screen::new(10, 3);
        s.feed("\u{1F468}\u{1F3FD}\u{200D}\u{1F469}\u{1F3FD}x".as_bytes());
        assert_eq!(column_of(&s, 0, 'x'), Some(2));
    }

    #[test]
    fn a_skin_tone_after_anything_else_keeps_its_own_cell() {
        use alacritty_terminal::term::cell::Flags;
        let mut s = Screen::new(10, 3);
        s.feed("a\u{1F3FB}x".as_bytes());
        assert_eq!(width_cell(&s, 0, 0).c, 'a');
        assert_eq!(width_cell(&s, 0, 0).zerowidth(), None);
        assert_eq!(width_cell(&s, 0, 1).c, '\u{1F3FB}');
        assert!(width_cell(&s, 0, 1).flags.contains(Flags::WIDE_CHAR));
        assert!(width_cell(&s, 0, 2).flags.contains(Flags::WIDE_CHAR_SPACER));
        assert_eq!(column_of(&s, 0, 'x'), Some(3));

        // Second modifier follows a modifier, not a base, so it gets its own cell.
        let mut s = Screen::new(10, 3);
        s.feed("\u{1F44D}\u{1F3FB}\u{1F3FF}x".as_bytes());
        assert_eq!(width_cell(&s, 0, 0).zerowidth(), Some(&['\u{1F3FB}'][..]));
        assert_eq!(width_cell(&s, 0, 2).c, '\u{1F3FF}');
        assert_eq!(column_of(&s, 0, 'x'), Some(4));
    }

    #[test]
    fn a_skin_tone_in_a_later_write_merges() {
        use alacritty_terminal::term::cell::Flags;
        let mut s = Screen::new(10, 3);
        s.feed("\u{1F44D}".as_bytes());
        s.feed("\u{1F3FB}".as_bytes());
        s.feed(b"x");
        let c0 = width_cell(&s, 0, 0);
        assert_eq!(c0.c, '\u{1F44D}');
        assert_eq!(c0.zerowidth(), Some(&['\u{1F3FB}'][..]));
        assert!(c0.flags.contains(Flags::WIDE_CHAR));
        assert!(width_cell(&s, 0, 1).flags.contains(Flags::WIDE_CHAR_SPACER));
        assert_eq!(column_of(&s, 0, 'x'), Some(2));

        // Narrow base across writes also widens to two columns.
        let mut s = Screen::new(10, 3);
        s.feed("\u{261D}".as_bytes());
        s.feed("\u{1F3FB}".as_bytes());
        s.feed(b"x");
        assert_eq!(width_cell(&s, 0, 0).zerowidth(), Some(&['\u{1F3FB}'][..]));
        assert_eq!(column_of(&s, 0, 'x'), Some(2));
    }

    #[test]
    fn spacing_combining_runs_do_not_panic() {
        // Spacing combining marks (U+0903, General_Category Mc) each take 1 cell (width 1).
        let spacing_run: String = std::iter::repeat('\u{0903}').take(1000).collect();
        let mut s = Screen::new(20, 4);
        s.feed(format!("a{spacing_run}").as_bytes());
        assert_eq!(s.term().history_size(), 47);
        assert_eq!(s.term().grid()[Line(-47)][Column(0)].c, 'a');
        assert_eq!(width_cell(&s, 3, 0).c, '\u{0903}');
        assert_eq!(s.term().grid().cursor.point.column, Column(1));

        let mut s0 = Screen::new(20, 4);
        s0.feed(spacing_run.as_bytes());
        assert_eq!(s0.term().history_size(), 46);
        assert_eq!(width_cell(&s0, 3, 19).c, '\u{0903}');
        assert!(s0.term().grid().cursor.input_needs_wrap);

        // Zero-width combining marks (U+0301, General_Category Mn) cap at MAX_ZEROWIDTH (16).
        let mark_run: String = std::iter::repeat('\u{0301}').take(1000).collect();
        let mut s_mn = Screen::new(20, 4);
        s_mn.feed(format!("a{mark_run}").as_bytes());
        let c0 = width_cell(&s_mn, 0, 0);
        assert_eq!(c0.c, 'a');
        assert_eq!(c0.zerowidth().map(|z| z.len()), Some(16));
        assert_eq!(s_mn.term().grid().cursor.point.column, Column(1));

        let mut s_mn0 = Screen::new(20, 4);
        s_mn0.feed(mark_run.as_bytes());
        assert_eq!(s_mn0.term().grid().cursor.point.column, Column(0));
    }

    #[test]
    fn writing_on_a_wide_right_half_lands_in_place() {
        use alacritty_terminal::term::cell::Flags;
        let mut s = Screen::new(6, 2);
        s.feed("\u{1F603}\x1b[1Dx".as_bytes());
        assert_eq!(width_cell(&s, 0, 0).c, ' ');
        assert!(!width_cell(&s, 0, 0).flags.contains(Flags::WIDE_CHAR));
        assert_eq!(width_cell(&s, 0, 1).c, 'x');
        assert!(!width_cell(&s, 0, 1).flags.contains(Flags::WIDE_CHAR_SPACER));

        // Multi-character ASCII run starting on the spacer exercises Term::input_ascii's any_wide path.
        let mut s = Screen::new(6, 2);
        s.feed("\u{1F603}\x1b[1Dxyz".as_bytes());
        assert_eq!(width_cell(&s, 0, 0).c, ' ');
        assert!(!width_cell(&s, 0, 0).flags.contains(Flags::WIDE_CHAR));
        assert_eq!(width_cell(&s, 0, 1).c, 'x');
        assert_eq!(width_cell(&s, 0, 2).c, 'y');
        assert_eq!(width_cell(&s, 0, 3).c, 'z');
        assert!(!width_cell(&s, 0, 1).flags.contains(Flags::WIDE_CHAR_SPACER));
        assert_eq!(s.term().grid().cursor.point.column, Column(4));

        // Issue 9852 sequence: wide char, move back onto DWC_RIGHT, write "|" and another wide char.
        let mut s = Screen::new(4, 1);
        s.feed("\u{1F603}\x1b[1D|\u{1F603}".as_bytes());
        assert_eq!(width_cell(&s, 0, 0).c, ' ');
        assert_eq!(width_cell(&s, 0, 1).c, '|');
        assert_eq!(width_cell(&s, 0, 2).c, '\u{1F603}');
        assert!(width_cell(&s, 0, 2).flags.contains(Flags::WIDE_CHAR));
        assert!(width_cell(&s, 0, 3).flags.contains(Flags::WIDE_CHAR_SPACER));
    }

    #[test]
    fn dual_mode_background_survives_erase_scroll_and_resize() {
        use alacritty_terminal::vte::ansi::{Color, Rgb};
        let set_dual = b"\x1b[48:12:200:0:0:0:200:0m";
        let light = Rgb { r: 200, g: 0, b: 0 };
        let dark = Rgb { r: 0, g: 200, b: 0 };
        let light_pal = Palette { bg: Rgb { r: 255, g: 255, b: 255 }, ..Palette::default() };
        let dark_pal = Palette { bg: Rgb { r: 0, g: 0, b: 0 }, ..Palette::default() };
        let assert_dual = |s: &Screen, row: usize, cols: std::ops::Range<usize>, label: &str| {
            let g = s.term().grid();
            for col in cols {
                let cell = &g[Line(row as i32)][Column(col)];
                assert_eq!(cell.bg, Color::Spec(light), "{label} cell ({col}, {row}) bg");
                assert_eq!(cell.dark_bg(), Some(Color::Spec(dark)), "{label} cell ({col}, {row}) dark_bg");
                assert_eq!(light_pal.cell_of(cell).1, light, "{label} light resolved bg");
                assert_eq!(dark_pal.cell_of(cell).1, dark, "{label} dark resolved bg");
                assert!(cell.hyperlink().is_none(), "{label} cell ({col}, {row}) leaked url");
                assert!(cell.underline_color().is_none(), "{label} cell ({col}, {row}) leaked underline");
            }
        };

        // EL (end, whole, start) and with open OSC 8 hyperlink (must not copy URL onto erased cells).
        let mut s = Screen::new(10, 4);
        s.feed(set_dual);
        s.feed(b"\x1b]8;;https://example.com\x1b\\ab\x1b[K");
        assert_dual(&s, 0, 2..10, "EL right");

        let mut s = Screen::new(10, 4);
        s.feed(b"abcdef");
        s.feed(set_dual);
        s.feed(b"\x1b[2K");
        assert_dual(&s, 0, 0..10, "EL all");

        let mut s = Screen::new(10, 4);
        s.feed(b"abcdef");
        s.feed(set_dual);
        s.feed(b"\x1b[1;4H\x1b[1K");
        assert_dual(&s, 0, 0..4, "EL left");

        // ED (below, above, all)
        let mut s = Screen::new(10, 4);
        s.feed(set_dual);
        s.feed(b"\x1b[2J");
        for r in 0..4 {
            assert_dual(&s, r, 0..10, "ED 2");
        }

        // ECH, ICH, DCH
        let mut s = Screen::new(10, 4);
        s.feed(b"abcdef");
        s.feed(set_dual);
        s.feed(b"\x1b[1;2H\x1b[3X");
        assert_dual(&s, 0, 1..4, "ECH");
        s.feed(b"\x1b[1;2H\x1b[2@");
        assert_dual(&s, 0, 1..3, "ICH");
        s.feed(b"\x1b[1;2H\x1b[2P");
        assert_dual(&s, 0, 8..10, "DCH");

        // Scroll-in: newline at bottom, scroll region, RI, IL, DL
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[4;1H");
        s.feed(set_dual);
        s.feed(b"\n");
        assert_dual(&s, 3, 0..10, "LF scroll");

        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;3r\x1b[3;1H");
        s.feed(set_dual);
        s.feed(b"\n");
        assert_dual(&s, 2, 0..10, "DECSTBM scroll");

        let mut s = Screen::new(10, 4);
        s.feed(b"abc\x1b[1;1H");
        s.feed(set_dual);
        s.feed(b"\x1bM");
        assert_dual(&s, 0, 0..10, "RI");

        let mut s = Screen::new(10, 4);
        s.feed(b"abc\r\ndef\x1b[1;1H");
        s.feed(set_dual);
        s.feed(b"\x1b[L");
        assert_dual(&s, 0, 0..10, "IL");

        let mut s = Screen::new(10, 4);
        s.feed(b"abc\r\ndef\x1b[1;1H");
        s.feed(set_dual);
        s.feed(b"\x1b[M");
        assert_dual(&s, 3, 0..10, "DL");

        // Resize: taller, wider, alt screen, restored line tail.
        let mut s = Screen::new(10, 4);
        s.feed(set_dual);
        s.feed(b"\x1b[2J");
        s.resize(10, 7);
        for r in 0..7 {
            assert_dual(&s, r, 0..10, "grow taller");
        }
        s.resize(15, 7);
        for r in 0..7 {
            assert_dual(&s, r, 0..15, "grow wider");
        }

        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[?1049h");
        s.feed(set_dual);
        s.feed(b"\x1b[2J");
        s.resize(12, 7);
        for r in 0..7 {
            assert_dual(&s, r, 0..12, "alt screen resize");
        }

        // Reset clears dual background so subsequent EL carries none.
        let mut s = Screen::new(10, 4);
        s.feed(set_dual);
        s.feed(b"ab\x1b[0m\x1b[K");
        assert!(s.term().grid()[Line(0)][Column(2)].extra.is_none());

        // Non-dual-mode SGR 41 creates no CellExtra on EL or resize.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[41mab\x1b[K");
        s.resize(14, 6);
        for r in 0..6 {
            for col in 0..14 {
                assert!(s.term().grid()[Line(r as i32)][Column(col)].extra.is_none());
            }
        }

        // Shrinking after clear carries dual background.
        let mut s = Screen::new(10, 4);
        s.feed(set_dual);
        s.feed(b"\x1b[2J");
        s.resize(7, 3);
        for r in 0..3 {
            assert_dual(&s, r, 0..7, "shrink");
        }

        // Left/right margin scroll (DECLRMM + DECSLRM) carries dual background.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[?69h\x1b[3;8s\x1b[4;3H");
        s.feed(set_dual);
        s.feed(b"\x1b[1S");
        assert_dual(&s, 3, 2..8, "scroll_lr");

        // Indexed dual-mode background (48:13:226:54) survives erase, scroll, and resize.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[48:13:226:54mab\x1b[K");
        s.resize(12, 5);
        let c = &s.term().grid()[Line(0)][Column(2)];
        assert_eq!(c.bg, Color::Indexed(226));
        assert_eq!(c.dark_bg(), Some(Color::Indexed(54)));
        assert_eq!(light_pal.cell_of(c).1, light_pal.indexed(226));
        assert_eq!(dark_pal.cell_of(c).1, dark_pal.indexed(54));
        assert!(crate::styled_copy::sgr_codes(c).contains(&"48:13:226:54".to_string()));
        let decrqss = String::from_utf8(s.feed(b"\x1bP$qm\x1b\\")).unwrap();
        assert!(decrqss.contains("48:13:226:54"), "decrqss={decrqss:?}");

        // Dual-mode FG (38:12), underline (58:12), chained fallback, and semicolon rejection.
        let mut s = Screen::new(10, 2);
        s.feed(b"\x1b[38;2;7;7;7;38:12:11:22:33:44:55:66;58:12:1:2:3:4:5:6ma");
        s.feed(b"\x1b[0m\x1b[38;12;1;2;3;4;5;6mb");
        let a = &s.term().grid()[Line(0)][Column(0)];
        assert_eq!(light_pal.cell_of(a).0, Rgb { r: 11, g: 22, b: 33 });
        assert_eq!(dark_pal.cell_of(a).0, Rgb { r: 44, g: 55, b: 66 });
        assert_eq!(light_pal.underline_of(a), Some(Rgb { r: 1, g: 2, b: 3 }));
        assert_eq!(dark_pal.underline_of(a), Some(Rgb { r: 4, g: 5, b: 6 }));
        let b = &s.term().grid()[Line(0)][Column(1)];
        assert_eq!(b.dark_fg(), None, "semicolon 38;12 must be rejected");

        // Widen an initially empty (occ == 0) row with 48:12 active, then ED 2: every column
        // 0..new_cols must be reset to dual-mode bg (Row::grow_with updates occ).
        let mut s = Screen::new(10, 4);
        s.feed(set_dual);
        s.resize(15, 4);
        s.feed(b"\x1b[2J");
        for r in 0..4 {
            assert_dual(&s, r, 0..15, "widen then ED 2");
        }

        // DECCRA splitting a wide char with dual-mode bg + open URL keeps dual bg without leaking URL.
        let mut s = Screen::new(10, 4);
        s.feed(set_dual);
        s.feed(b"\x1b[38:12:1:2:3:4:5:6m\x1b]8;;https://example.com\x1b\\");
        s.feed("a\u{4e00}b".as_bytes());
        s.feed(b"\x1b[0m\x1b]8;;\x1b\\");
        // Copy cols 3..4 (1-based: starts on WIDE_CHAR_SPACER at col 2) to row 2 col 1.
        s.feed(b"\x1b[1;3;1;4;1;2;1;1$v");
        assert_dual(&s, 1, 0..1, "DECCRA split wide left");
        // Copy cols 1..2 (1-based: ends on WIDE_CHAR at col 1) to row 3 col 1.
        s.feed(b"\x1b[1;1;1;2;1;3;1;1$v");
        assert_dual(&s, 2, 1..2, "DECCRA split wide right");
    }

    /// 754761537: a selection of blank cells only is dropped when the pane resizes, one with
    /// text on any line stays.
    #[test]
    fn a_selection_of_only_nulls_is_dropped_on_resize() {
        use alacritty_terminal::index::{Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let pick = |s: &mut Screen, a: i32, b: i32| {
            let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(a), Column(2)), Side::Left);
            sel.update(Point::new(Line(b), Column(5)), Side::Right);
            s.set_selection(Some(sel), crate::seltext::Mode::Character);
        };
        let mut s = Screen::with_scrollback(20, 6, 100);
        s.feed(b"top\r\n\r\n\r\nmiddle");
        pick(&mut s, 1, 2);
        assert!(s.term().selection.is_some());
        s.resize(20, 8);
        assert!(s.term().selection.is_none(), "nothing in it but nulls");
        pick(&mut s, 0, 1);
        s.resize(20, 9);
        assert!(s.term().selection.is_some(), "text on its first line");
    }

    #[test]
    fn il_and_dl_move_cursor_to_left_margin_and_cancel_pending_wrap() {
        let fill = |s: &mut Screen| {
            for (i, ch) in ['a', 'b', 'c', 'd'].iter().enumerate() {
                let row_str: String = std::iter::repeat(*ch).take(10).collect();
                s.feed(format!("\x1b[{};1H{row_str}", i + 1).as_bytes());
            }
        };

        // IL without L/R margins moves cursor to col 0 and cancels pending wrap.
        let mut s = Screen::new(10, 6);
        fill(&mut s);
        s.feed(b"\x1b[2;5H\x1b[L");
        assert_eq!(raw_row(&s, 0), "aaaaaaaaaa");
        assert_eq!(raw_row(&s, 1), "          ");
        assert_eq!(raw_row(&s, 2), "bbbbbbbbbb");
        assert_eq!(raw_row(&s, 3), "cccccccccc");
        assert_eq!(raw_row(&s, 4), "dddddddddd");
        assert_eq!(s.term().grid().cursor.point.column, Column(0));
        assert_eq!(s.term().grid().cursor.point.line, Line(1));
        assert!(!s.term().grid().cursor.input_needs_wrap);

        // IL 0 acts as IL 1 and moves cursor to col 0.
        let mut s = Screen::new(10, 6);
        fill(&mut s);
        s.feed(b"\x1b[2;5H\x1b[0L");
        assert_eq!(raw_row(&s, 1), "          ");
        assert_eq!(raw_row(&s, 2), "bbbbbbbbbb");
        assert_eq!(s.term().grid().cursor.point.column, Column(0));
        assert_eq!(s.term().grid().cursor.point.line, Line(1));

        // IL with pending wrap cancels wrap so next char goes in col 0 of the blank line.
        let mut s = Screen::new(10, 6);
        fill(&mut s);
        s.feed(b"\x1b[2;1Hbbbbbbbbbb");
        assert!(s.term().grid().cursor.input_needs_wrap);
        s.feed(b"\x1b[L");
        assert_eq!(s.term().grid().cursor.point.column, Column(0));
        assert!(!s.term().grid().cursor.input_needs_wrap);
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 1), "Z         ");
        assert_eq!(raw_row(&s, 2), "bbbbbbbbbb");

        // IL in origin mode moves cursor to col 0; IL below region does nothing.
        let mut s = Screen::new(10, 6);
        fill(&mut s);
        s.feed(b"\x1b[2;4r\x1b[?6h\x1b[1;5H\x1b[L");
        assert_eq!(raw_row(&s, 1), "          ");
        assert_eq!(raw_row(&s, 2), "bbbbbbbbbb");
        assert_eq!(s.term().grid().cursor.point.column, Column(0));
        assert_eq!(s.term().grid().cursor.point.line, Line(1));

        let mut s = Screen::new(10, 6);
        fill(&mut s);
        s.feed(b"\x1b[1;3r\x1b[5;5H\x1b[L");
        assert_eq!(raw_row(&s, 0), "aaaaaaaaaa");
        assert_eq!(raw_row(&s, 1), "bbbbbbbbbb");
        assert_eq!(s.term().grid().cursor.point.column, Column(4));
        assert_eq!(s.term().grid().cursor.point.line, Line(4));

        // IL with L/R margins moves cursor to left margin; right of right margin does nothing.
        let mut s = Screen::new(10, 6);
        fill(&mut s);
        s.feed(b"\x1b[?69h\x1b[3;8s\x1b[2;5H\x1b[L");
        assert_eq!(raw_row(&s, 1), "bb      bb");
        assert_eq!(raw_row(&s, 2), "ccbbbbbbcc");
        assert_eq!(s.term().grid().cursor.point.column, Column(2));
        assert_eq!(s.term().grid().cursor.point.line, Line(1));
        assert!(!s.term().grid().cursor.input_needs_wrap);

        // DL without L/R margins moves cursor to col 0 and cancels pending wrap.
        let mut s = Screen::new(10, 6);
        fill(&mut s);
        s.feed(b"\x1b[2;5H\x1b[M");
        assert_eq!(raw_row(&s, 0), "aaaaaaaaaa");
        assert_eq!(raw_row(&s, 1), "cccccccccc");
        assert_eq!(raw_row(&s, 2), "dddddddddd");
        assert_eq!(raw_row(&s, 3), "          ");
        assert_eq!(s.term().grid().cursor.point.column, Column(0));
        assert_eq!(s.term().grid().cursor.point.line, Line(1));
        assert!(!s.term().grid().cursor.input_needs_wrap);

        // DL 0 acts as DL 1 and moves cursor to col 0.
        let mut s = Screen::new(10, 6);
        fill(&mut s);
        s.feed(b"\x1b[2;5H\x1b[0M");
        assert_eq!(raw_row(&s, 1), "cccccccccc");
        assert_eq!(s.term().grid().cursor.point.column, Column(0));

        // DL with pending wrap cancels wrap so next char replaces col 0 of the moved-up line.
        let mut s = Screen::new(10, 6);
        fill(&mut s);
        s.feed(b"\x1b[2;1Hbbbbbbbbbb");
        assert!(s.term().grid().cursor.input_needs_wrap);
        s.feed(b"\x1b[M");
        assert_eq!(s.term().grid().cursor.point.column, Column(0));
        assert!(!s.term().grid().cursor.input_needs_wrap);
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 1), "Zccccccccc");
        assert_eq!(raw_row(&s, 2), "dddddddddd");

        // DL below region does nothing; DL with L/R margins moves to left margin.
        let mut s = Screen::new(10, 6);
        fill(&mut s);
        s.feed(b"\x1b[1;3r\x1b[5;5H\x1b[M");
        assert_eq!(raw_row(&s, 1), "bbbbbbbbbb");
        assert_eq!(s.term().grid().cursor.point.column, Column(4));
        assert_eq!(s.term().grid().cursor.point.line, Line(4));

        let mut s = Screen::new(10, 6);
        fill(&mut s);
        s.feed(b"\x1b[?69h\x1b[3;8s\x1b[2;5H\x1b[M");
        assert_eq!(raw_row(&s, 1), "bbccccccbb");
        assert_eq!(raw_row(&s, 2), "ccddddddcc");
        assert_eq!(s.term().grid().cursor.point.column, Column(2));
        assert_eq!(s.term().grid().cursor.point.line, Line(1));
        assert!(!s.term().grid().cursor.input_needs_wrap);
    }

    #[test]
    fn csi_0_s_and_csi_0_t_scroll_nothing() {
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Ha\x1b[2;1Hb\x1b[3;1Hc\x1b[1;1H");
        s.feed(b"\x1b[0S");
        assert_eq!(raw_row(&s, 0), "a         ");
        assert_eq!(raw_row(&s, 1), "b         ");
        assert_eq!(raw_row(&s, 2), "c         ");
        assert_eq!(raw_row(&s, 3), "          ");
        assert_eq!(s.term().grid().cursor.point.column, Column(0));
        assert_eq!(s.term().grid().cursor.point.line, Line(0));

        s.feed(b"\x1b[0T");
        assert_eq!(raw_row(&s, 0), "a         ");
        assert_eq!(raw_row(&s, 1), "b         ");
        assert_eq!(raw_row(&s, 2), "c         ");
        assert_eq!(raw_row(&s, 3), "          ");

        // Omitted CSI S and CSI T scroll 1 line.
        s.feed(b"\x1b[S");
        assert_eq!(raw_row(&s, 0), "b         ");
        assert_eq!(raw_row(&s, 1), "c         ");
        assert_eq!(raw_row(&s, 2), "          ");

        s.feed(b"\x1b[T");
        assert_eq!(raw_row(&s, 0), "          ");
        assert_eq!(raw_row(&s, 1), "b         ");
        assert_eq!(raw_row(&s, 2), "c         ");
    }

    #[test]
    fn ed_0_with_pending_wrap_erases_only_rows_below() {
        // Pending wrap on row 0: CSI J erases rows below, keeps last column, keeps pending wrap.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[3;1Hxyz\x1b[1;1Habcdefghij");
        assert!(s.term().grid().cursor.input_needs_wrap);
        s.feed(b"\x1b[J");
        assert_eq!(raw_row(&s, 0), "abcdefghij");
        assert_eq!(raw_row(&s, 2), "          ");
        assert!(s.term().grid().cursor.input_needs_wrap);
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 0), "abcdefghij");
        assert_eq!(raw_row(&s, 1), "Z         ");

        // Explicit CSI 0 J with pending wrap behaves the same.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[3;1Hxyz\x1b[1;1Habcdefghij\x1b[0J");
        assert_eq!(raw_row(&s, 0), "abcdefghij");
        assert_eq!(raw_row(&s, 2), "          ");
        assert!(s.term().grid().cursor.input_needs_wrap);

        // On the last row with pending wrap, ED 0 erases nothing and keeps pending wrap.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Hxyz\x1b[4;1Habcdefghij\x1b[J");
        assert_eq!(raw_row(&s, 0), "xyz       ");
        assert_eq!(raw_row(&s, 3), "abcdefghij");
        assert!(s.term().grid().cursor.input_needs_wrap);
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 2), "abcdefghij");
        assert_eq!(raw_row(&s, 3), "Z         ");

        // Without pending wrap, ED 0 from last column erases that cell and rows below.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[3;1Hxyz\x1b[1;1Habcdefghij\x1b[1;10H");
        assert!(!s.term().grid().cursor.input_needs_wrap);
        s.feed(b"\x1b[J");
        assert_eq!(raw_row(&s, 0), "abcdefghi ");
        assert_eq!(raw_row(&s, 2), "          ");
    }

    #[test]
    fn el_and_cup_clamp_match_window3() {
        // EL 0 preserves last column and pending wrap (GNU grep --color case).
        let mut s = Screen::new(10, 3);
        s.feed(b"       \x1b[01;31m\x1b[Kfoo\x1b[m\x1b[K");
        assert_eq!(raw_row(&s, 0), "       foo");
        assert!(s.term().grid().cursor.input_needs_wrap);
        s.feed(b"\r\nbar");
        assert_eq!(raw_row(&s, 0), "       foo");
        assert_eq!(raw_row(&s, 1), "bar       ");

        // EL 1 and EL 2 erase the whole row and keep pending wrap.
        for seq in [b"\x1b[1K".as_slice(), b"\x1b[2K".as_slice()] {
            let mut s = Screen::new(10, 3);
            s.feed(b"abcdefghij");
            s.feed(seq);
            assert_eq!(raw_row(&s, 0), "          ");
            assert!(s.term().grid().cursor.input_needs_wrap);
            s.feed(b"Z");
            assert_eq!(raw_row(&s, 1), "Z         ");
        }

        // CUP, HVP, CHA, HPA past the right edge clamp to last column and clear pending wrap.
        for pos in [
            b"\x1b[1;11H".as_slice(),
            b"\x1b[1;999H".as_slice(),
            b"\x1b[1;11f".as_slice(),
            b"\x1b[1;1H\x1b[11G".as_slice(),
            b"\x1b[1;1H\x1b[999G".as_slice(),
            b"\x1b[1;1H\x1b[11`".as_slice(),
        ] {
            let mut s = Screen::new(10, 3);
            s.feed(b"abcdefghij");
            assert!(s.term().grid().cursor.input_needs_wrap);
            s.feed(pos);
            assert_eq!(s.term().grid().cursor.point.column, Column(9));
            assert_eq!(s.term().grid().cursor.point.line, Line(0));
            assert!(!s.term().grid().cursor.input_needs_wrap);
            s.feed(b"ZY");
            assert_eq!(raw_row(&s, 0), "abcdefghiZ");
            assert_eq!(raw_row(&s, 1), "Y         ");
        }
    }

    #[test]
    fn a_prompt_repaint_does_not_blink() {
        let mut s = Screen::new(40, 4);
        // Enter a prompt and reach EnteringCommand (133;A ... 133;B).
        s.feed(b"\x1b]133;A\x07> \x1b]133;B\x07echo hi");
        assert!(s.marks.entering_command());
        assert!(!s.prompt_repaint_holding(std::time::Instant::now()));

        // Split read 1: DECRST 25 + erase + OSC 133;A (command erased, cursor hidden).
        s.feed(b"\x1b[?25l\x1b[2K\r\x1b]133;A\x07> ");
        let t0 = s.repaint_hold_at.expect("prompt repaint hold armed");
        assert!(s.prompt_repaint_holding(t0));
        assert!(s.prompt_repaint_holding(t0 + std::time::Duration::from_millis(150)));
        assert!(!s.prompt_repaint_holding(t0 + std::time::Duration::from_millis(200)), "200 ms deadline expires hold");

        // Split read 2: 133;B + command + DECSET 25 releases hold immediately.
        s.feed(b"\x1b]133;B\x07echo hi\x1b[?25h");
        assert_eq!(s.repaint_hold_at, None);
        assert!(!s.prompt_repaint_holding(std::time::Instant::now()));

        // 133;C (running command) releases hold, and DECRST 25 outside EnteringCommand does not arm it.
        s.feed(b"\x1b[?25l\x1b[2K\r\x1b]133;A\x07> ");
        assert!(s.repaint_hold_at.is_some());
        s.feed(b"\x1b]133;C\x07");
        assert_eq!(s.repaint_hold_at, None);
        assert!(!s.marks.entering_command());
        s.feed(b"\x1b[?25h\x1b[?25l");
        assert_eq!(s.repaint_hold_at, None, "outside EnteringCommand, DECRST 25 does not arm prompt-repaint hold");

        // 133;D and alt-screen entry release hold too.
        s.feed(b"\x1b[?25h\x1b]133;D;0\x07\x1b]133;A\x07> \x1b]133;B\x07");
        s.feed(b"\x1b[?25l");
        assert!(s.repaint_hold_at.is_some());
        s.feed(b"\x1b]133;D;0\x07");
        assert_eq!(s.repaint_hold_at, None);

        s.feed(b"\x1b[?25h\x1b]133;A\x07> \x1b]133;B\x07\x1b[?25l");
        assert!(s.repaint_hold_at.is_some());
        s.feed(b"\x1b[?1049h");
        assert_eq!(s.repaint_hold_at, None);
        assert!(!s.prompt_repaint_holding(std::time::Instant::now()));
    }

    #[test]
    fn the_hold_setting_off_draws_every_frame() {
        let mut s = Screen::new(40, 4);
        s.set_rules(crate::emu::Rules { hold_screen_during_prompt_repaint: false, ..Default::default() });
        s.feed(b"\x1b]133;A\x07> \x1b]133;B\x07echo hi");
        assert!(s.marks.entering_command());
        s.feed(b"\x1b[?25l\x1b[2K\r\x1b]133;A\x07> ");
        assert_eq!(s.repaint_hold_at, None);
        assert!(!s.prompt_repaint_holding(std::time::Instant::now()));
    }

    #[test]
    fn soft_reset_and_program_ended_clear_prompt_repaint_state() {
        let mut s = Screen::new(40, 4);
        s.feed(b"\x1b]133;A\x07> \x1b]133;B\x07echo\x1b[?25l\x1b]133;A\x07> ");
        assert!(s.marks.repainting);
        assert!(s.repaint_hold_at.is_some());
        s.soft_reset();
        assert_eq!(s.repaint_hold_at, None);

        s.feed(b"\x1b]133;A\x07> \x1b]133;B\x07echo\x1b[?25l\x1b]133;A\x07> ");
        assert!(s.marks.repainting);
        assert!(s.repaint_hold_at.is_some());
        s.program_ended();
        assert!(!s.marks.repainting);
        assert!(!s.marks.entering_command());
        assert_eq!(s.repaint_hold_at, None);
    }

    #[test]
    fn csi_16t_reports_device_pixels() {
        let mut s = Screen::new(80, 24);
        // Points 8x16 at scale 2 = 16x32 device pixels.
        s.set_cell_px(16, 32);
        let reply = s.feed(b"\x1b[16t");
        assert_eq!(reply, b"\x1b[6;32;16t");
    }

    #[test]
    fn color_preset_reset_keeps_light_dark_toggle() {
        let ask = |s: &mut Screen, code: u8| String::from_utf8(s.feed(format!("\x1b]{code};?\x07").as_bytes())).unwrap();
        let hex = |c: Rgb| format!("rgb:{0:02x}{0:02x}/{1:02x}{1:02x}/{2:02x}{2:02x}", c.r, c.g, c.b);
        let mut profile = crate::profile::Profile::new("t");
        profile.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(true));
        let light_bg = Rgb { r: 240, g: 240, b: 240 };
        let dark_bg = Rgb { r: 12, g: 14, b: 16 };
        let rgb_val = |c: Rgb| crate::profile::color_value(c);
        profile.set("Background Color (Light)", rgb_val(light_bg));
        profile.set("Background Color (Dark)", rgb_val(dark_bg));
        let mut s = Screen::new(20, 4);
        s.set_palette(crate::palette::Palette::from_profile(&profile, true));
        let (_, preset) = crate::color_presets::built_in().iter().find(|(n, _)| n == "Solarized Light").unwrap();
        s.apply_escape_preset(preset);
        s.program_ended();
        s.set_palette(crate::palette::Palette::from_profile(&profile, true));
        assert!(profile.bool("Use Separate Colors for Light and Dark Mode"));
        assert_eq!(ask(&mut s, 11), format!("\x1b]11;{}\x07", hex(dark_bg)));
        // Switching appearance to light reads the Light color without dropping the toggle.
        s.feed(b"\x1b]11;rgb:2222/3333/4444\x07");
        s.set_palette(crate::palette::Palette::from_profile(&profile, false));
        s.feed(b"\x1b]111\x07");
        assert!(profile.bool("Use Separate Colors for Light and Dark Mode"));
        assert_eq!(ask(&mut s, 11), format!("\x1b]11;{}\x07", hex(light_bg)));
        // Toggling Use Separate Colors off after a program change stays off on reset.
        s.feed(b"\x1b]11;rgb:1111/2222/3333\x07");
        profile.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(false));
        let single_bg = Rgb { r: 5, g: 6, b: 7 };
        profile.set("Background Color", rgb_val(single_bg));
        s.set_palette(crate::palette::Palette::from_profile(&profile, true));
        s.feed(b"\x1b]111\x07");
        assert!(!profile.bool("Use Separate Colors for Light and Dark Mode"));
        assert_eq!(ask(&mut s, 11), format!("\x1b]11;{}\x07", hex(single_bg)));
    }

    #[test]
    fn xtsave_then_xtrestore_brings_back_mode() {
        // Save ?7 while on (default), reset ?7, restore ?7: autowrap comes back on.
        let mut s = Screen::new(10, 4);
        assert!(s.term().mode().contains(TermMode::LINE_WRAP));
        s.feed(b"\x1b[?7s\x1b[?7l");
        assert!(!s.term().mode().contains(TermMode::LINE_WRAP));
        s.feed(b"\x1b[?7r");
        assert!(s.term().mode().contains(TermMode::LINE_WRAP));
        s.feed(b"\x1b[2J\x1b[HXXXXXXXXXX!");
        assert_eq!(row_text(&s, 0), "XXXXXXXXXX");
        assert_eq!(row_text(&s, 1), "!");

        // Save ?7 while off, set ?7, restore ?7: autowrap goes back off.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[?7l\x1b[?7s\x1b[?7h\x1b[?7r");
        assert!(!s.term().mode().contains(TermMode::LINE_WRAP));
        s.feed(b"\x1b[2J\x1b[HXXXXXXXXXX!");
        assert_eq!(row_text(&s, 0), "XXXXXXXXX!");
        assert_eq!(row_text(&s, 1), "");

        // A second XTSAVE overwrites the first, and multiple modes in one CSI ? Pm s/r work.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[?7h\x1b[?7;25s\x1b[?7l\x1b[?7s\x1b[?7h\x1b[?25l\x1b[?7;25r");
        assert!(!s.term().mode().contains(TermMode::LINE_WRAP));
        assert!(s.term().mode().contains(TermMode::SHOW_CURSOR));
    }

    #[test]
    fn xtrestore_without_save_changes_nothing() {
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[?7l\x1b[?7r");
        assert!(!s.term().mode().contains(TermMode::LINE_WRAP));
        // CSI ? Pm r is XTRESTORE, not DECSTBM, so the scroll region stays full height.
        assert_eq!(s.term().scroll_region(), &(Line(0)..Line(4)));

        // Unsupported modes are not saved and restoring them does nothing.
        s.feed(b"\x1b[?3;9999s\x1b[?3;9999r");
        assert_eq!(s.term().columns(), 10);
        assert_eq!(s.term().saved_private_modes_len(), 0, "nothing was saved");

        // RIS forgets what XTSAVE kept: a later XTRESTORE changes nothing.
        s.feed(b"\x1b[?7s");
        assert_eq!(s.term().saved_private_modes_len(), 1);
        s.feed(b"\x1bc");
        assert_eq!(s.term().saved_private_modes_len(), 0);
        s.feed(b"\x1b[?7r");
        assert!(s.term().mode().contains(TermMode::LINE_WRAP), "the off state saved before RIS is gone");
    }

    #[test]
    fn xtsave_stack_is_bounded() {
        let mut s = Screen::new(20, 4);
        let batch = b"\x1b[?7s".repeat(1000);
        for _ in 0..100 {
            s.feed(&batch);
        }
        assert_eq!(s.term().saved_private_modes_len(), 1);
        s.feed(b"\x1b[?7l\x1b[?7r");
        assert!(s.term().mode().contains(TermMode::LINE_WRAP));
    }

    #[test]
    fn decsca_protected_cells_survive_decsed() {
        let mut s = Screen::new(10, 4);
        // Protect "P" with DECSCA 1, unprotect "ABCDE" with DECSCA 0, then DECSED 2.
        s.feed(b"\x1b[1\"qP\x1b[0\"qABCDE\x1b[1;1H\x1b[?2J");
        assert_eq!(raw_row(&s, 0), "P         ");

        // DECSED 0 from col 2 erases after cursor, sparing protected chars on later rows.
        let mut s = Screen::new(10, 4);
        s.feed(b"AB\x1b[1\"qC\x1b[0\"qD\r\n\x1b[1\"qE\x1b[0\"qF\x1b[1;2H\x1b[?0J");
        assert_eq!(raw_row(&s, 0), "A C       ");
        assert_eq!(raw_row(&s, 1), "E         ");

        // DECSED 1 spares protected chars above/before cursor.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1\"qP\x1b[0\"qAB\r\nCD\x1b[2;2H\x1b[?1J");
        assert_eq!(raw_row(&s, 0), "P         ");
        assert_eq!(raw_row(&s, 1), "          ");

        // DECSEL 0/1/2 spares DECSCA-protected cells on the cursor row.
        let mut s = Screen::new(10, 4);
        s.feed(b"a\x1b[1\"qP\x1b[0\"qbc\x1b[1;1H\x1b[?2K");
        assert_eq!(raw_row(&s, 0), " P        ");

        // DECSERA keeps protected "P" and outside "Z", erases "ABCD" chars while keeping SGR color.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1\"qP\x1b[0\"q\x1b[31mABCD\x1b[0mZ\x1b[2;1H\x1b[1;1;1;5${");
        assert_eq!(raw_row(&s, 0), "P    Z    ");
        assert_eq!(s.term().grid()[Line(0)][Column(1)].fg, alacritty_terminal::vte::ansi::Color::Named(alacritty_terminal::vte::ansi::NamedColor::Red));

        // Cells erased while DECSCA is on must not become protected.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1\"q\x1b[2J\x1b[0\"q\x1b[1;3HX\x1b[?2J");
        assert_eq!(raw_row(&s, 0), "          ");
    }

    #[test]
    fn decsca_cells_are_erased_by_plain_ed() {
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1\"qP\x1b[0\"qABC\x1b[1;1H\x1b[2J");
        assert_eq!(raw_row(&s, 0), "          ");

        // Plain EL and ECH also erase DECSCA-protected cells.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1\"qP\x1b[0\"qABC\x1b[1;1H\x1b[K");
        assert_eq!(raw_row(&s, 0), "          ");

        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1\"qP\x1b[0\"qABC\x1b[1;1H\x1b[4X");
        assert_eq!(raw_row(&s, 0), "          ");
    }

    #[test]
    fn spa_epa_protects_until_epa() {
        let mut s = Screen::new(10, 4);
        // SPA (ESC V) protects "c"; EPA (ESC W) stops protecting "de", keeping ISO mode on screen.
        s.feed(b"\x1b[1;1Hab\x1bVc\x1bWde");
        // Plain EL spares "c" even after EPA.
        s.feed(b"\x1b[1;1H\x1b[K");
        assert_eq!(raw_row(&s, 0), "  c       ");

        // Plain ED and ECH also spare "c" in ISO mode after EPA.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Hab\x1bVc\x1bWde\x1b[1;1H\x1b[5X");
        assert_eq!(raw_row(&s, 0), "  c       ");

        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Hab\x1bVc\x1bWde\x1b[1;1H\x1b[2J");
        assert_eq!(raw_row(&s, 0), "  c       ");
    }

    #[test]
    fn reset_ends_iso_protection() {
        // DECSTR (CSI ! p) ends ISO mode so EL and ED erase formerly protected cells.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Hab\x1bVc\x1bW");
        s.feed(b"\x1b[!p\x1b[1;1H\x1b[K");
        assert_eq!(raw_row(&s, 0), "          ");

        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Hab\x1bVc\x1bW");
        s.feed(b"\x1b[!p\x1b[2J");
        assert_eq!(raw_row(&s, 0), "          ");

        // Screen::soft_reset() also ends ISO mode.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Hab\x1bVc\x1bW");
        s.soft_reset();
        s.feed(b"\x1b[1;1H\x1b[K");
        assert_eq!(raw_row(&s, 0), "          ");

        // RIS (ESC c) clears and ends ISO mode so later writes and erases work normally.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Hab\x1bVc\x1bW\x1bc\x1b[2;1Habcdefghij\x1b[2;5H\x1b[K");
        assert_eq!(raw_row(&s, 1), "abcd      ");
    }

    #[test]
    fn decsel_0_and_1_spare_decsca_cells() {
        // DECSEL 0: from the cursor to the end of the row.
        let mut s = Screen::new(10, 4);
        s.feed(b"ab\x1b[1\"qP\x1b[0\"qcd\x1b[1;2H\x1b[?0K");
        assert_eq!(raw_row(&s, 0), "a P       ");
        // DECSEL 1: from the start of the row to the cursor.
        let mut s = Screen::new(10, 4);
        s.feed(b"ab\x1b[1\"qP\x1b[0\"qcd\x1b[1;4H\x1b[?1K");
        assert_eq!(raw_row(&s, 0), "  P d     ");
    }

    #[test]
    fn decrc_brings_back_the_saved_protection() {
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1\"q\x1b7\x1b[0\"q\x1b8P\x1b[0\"qQ\x1b[1;1H\x1b[?2J");
        assert_eq!(raw_row(&s, 0), "P         ", "the cursor saved under DECSCA 1 protects again");
        // Each screen keeps its own: a save under DECSCA 1 on the alternate screen does not reach
        // the main screen's, which 1049 saved unprotected.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[?1049h\x1b[1\"q\x1b7\x1b[0\"q\x1b[?1049l\x1b8P\x1b[1;1H\x1b[?2J");
        assert_eq!(raw_row(&s, 0), "          ");
    }

    #[test]
    fn decsera_follows_dec_protection_only() {
        // iTerm2 selectiveEraseRectangle honors only DEC mode: SPA's ISO cells are erased.
        let mut s = Screen::new(10, 4);
        s.feed(b"ab\x1bVc\x1bWde\x1b[1;1;1;10${");
        assert_eq!(raw_row(&s, 0), "          ");
        // A cut through a wide character erases both halves, unless it is protected.
        let mut s = Screen::new(10, 4);
        s.feed("\u{4e2d}x\x1b[1;2;1;2${".as_bytes());
        assert_eq!(raw_row(&s, 0), "  x       ");
        let mut s = Screen::new(10, 4);
        s.feed("\x1b[1\"q\u{4e2d}\x1b[0\"qx\x1b[1;2;1;2${".as_bytes());
        assert_eq!(raw_row(&s, 0), "\u{4e2d} x       ");
    }

    #[test]
    fn decrqss_reports_decsca() {
        let mut s = Screen::new(10, 4);
        assert_eq!(s.feed(b"\x1bP$q\"q\x1b\\"), b"\x1bP1$r0\"q\x1b\\");
        s.feed(b"\x1b[1\"q");
        assert_eq!(s.feed(b"\x1bP$q\"q\x1b\\"), b"\x1bP1$r1\"q\x1b\\");
        s.feed(b"\x1b[0\"q");
        assert_eq!(s.feed(b"\x1bP$q\"q\x1b\\"), b"\x1bP1$r0\"q\x1b\\");
        s.feed(b"\x1b[1\"q\x1b[2\"q");
        assert_eq!(s.feed(b"\x1bP$q\"q\x1b\\"), b"\x1bP1$r0\"q\x1b\\");
        // SPA puts the screen in ISO mode, so DECRQSS for DECSCA reports 0.
        s.feed(b"\x1bV");
        assert_eq!(s.feed(b"\x1bP$q\"q\x1b\\"), b"\x1bP1$r0\"q\x1b\\");
        // Reset ends DECSCA.
        s.feed(b"\x1b[1\"q\x1b[!p");
        assert_eq!(s.feed(b"\x1bP$q\"q\x1b\\"), b"\x1bP1$r0\"q\x1b\\");
        // An unknown DECSCA value keeps SPA's protection but puts the screen in DEC mode, which
        // reports 1 (iTerm2 VT100Terminal.m DECSCA and decrqssDECSCA, after xterm 369).
        s.feed(b"\x1bV\x1b[3\"q");
        assert_eq!(s.feed(b"\x1bP$q\"q\x1b\\"), b"\x1bP1$r1\"q\x1b\\");
    }

    #[test]
    fn a_wide_characters_spacer_is_occupied() {
        use alacritty_terminal::term::cell::Flags;
        let mut s = Screen::new(10, 4);
        s.feed("\u{4e2d}".as_bytes());
        let spacer = &s.term().grid()[Line(0)][Column(1)];
        assert!(spacer.flags.contains(Flags::WIDE_CHAR_SPACER | Flags::OCCUPIED), "{:?}", spacer.flags);
        // So DECCARA reaches both halves, as it reaches any written cell.
        s.feed(b"\x1b[1;1;1;2;1$r");
        assert!(s.term().grid()[Line(0)][Column(1)].flags.contains(Flags::BOLD));
    }

    #[test]
    fn deccara_sets_bold_in_rect() {
        use alacritty_terminal::term::cell::Flags;
        let mut s = Screen::new(10, 4);
        s.feed(b"abcde\r\nfghij\r\nklmno");
        s.feed(b"\x1b[2*x\x1b[1;2;2;4;1$r");
        assert!(!s.term().grid()[Line(0)][Column(0)].flags.contains(Flags::BOLD));
        for row in 0..=1 {
            for col in 1..=3 {
                assert!(s.term().grid()[Line(row)][Column(col)].flags.contains(Flags::BOLD), "row {row} col {col}");
            }
            assert!(!s.term().grid()[Line(row)][Column(4)].flags.contains(Flags::BOLD), "row {row} col 4");
        }
        assert!(!s.term().grid()[Line(2)][Column(1)].flags.contains(Flags::BOLD));

        // SGR 22 clears bold in the rectangle.
        s.feed(b"\x1b[1;2;1;3;22$r");
        assert!(!s.term().grid()[Line(0)][Column(1)].flags.contains(Flags::BOLD));
        assert!(!s.term().grid()[Line(0)][Column(2)].flags.contains(Flags::BOLD));
        assert!(s.term().grid()[Line(0)][Column(3)].flags.contains(Flags::BOLD));

        // Below VT400, DECCARA is ignored.
        s.set_level(300);
        s.feed(b"\x1b[1;1;1;5;1$r");
        assert!(!s.term().grid()[Line(0)][Column(0)].flags.contains(Flags::BOLD));
    }

    #[test]
    fn deccara_stream_mode_follows_decsace() {
        use alacritty_terminal::term::cell::Flags;
        // Stream mode (default, DECSACE 0/1) leaves unoccupied cells alone.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Hab");
        s.feed(b"\x1b[1;1;2;5;4$r");
        assert!(s.term().grid()[Line(0)][Column(1)].flags.contains(Flags::UNDERLINE));
        assert!(!s.term().grid()[Line(0)][Column(3)].flags.contains(Flags::UNDERLINE));
        assert!(!s.term().grid()[Line(1)][Column(1)].flags.contains(Flags::UNDERLINE));

        // Written spaces ARE changed in stream mode.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Ha b");
        s.feed(b"\x1b[1;1;1;3;4$r");
        assert!(s.term().grid()[Line(0)][Column(1)].flags.contains(Flags::UNDERLINE));

        // Erased cells are left alone in stream mode.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Habcde\x1b[1;3H\x1b[K");
        s.feed(b"\x1b[1;1;1;5;4$r");
        assert!(s.term().grid()[Line(0)][Column(1)].flags.contains(Flags::UNDERLINE));
        assert!(!s.term().grid()[Line(0)][Column(3)].flags.contains(Flags::UNDERLINE));

        // Stream mode spans across intermediate rows from col 0..width.
        let mut s = Screen::new(6, 3);
        s.feed(b"abcdef\r\nghijkl");
        s.feed(b"\x1b[1;5;2;2;4$r");
        assert!(!s.term().grid()[Line(0)][Column(3)].flags.contains(Flags::UNDERLINE));
        assert!(s.term().grid()[Line(0)][Column(4)].flags.contains(Flags::UNDERLINE));
        assert!(s.term().grid()[Line(0)][Column(5)].flags.contains(Flags::UNDERLINE));
        assert!(s.term().grid()[Line(1)][Column(0)].flags.contains(Flags::UNDERLINE));
        assert!(s.term().grid()[Line(1)][Column(1)].flags.contains(Flags::UNDERLINE));
        assert!(!s.term().grid()[Line(1)][Column(2)].flags.contains(Flags::UNDERLINE));

        // DECSACE 2 enables rectangle mode (changes unoccupied cells), DECSACE 1 restores stream mode.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Hab");
        s.feed(b"\x1b[2*x\x1b[1;1;2;5;4$r\x1b[1*x");
        assert!(s.term().grid()[Line(0)][Column(1)].flags.contains(Flags::UNDERLINE));
        assert!(s.term().grid()[Line(0)][Column(3)].flags.contains(Flags::UNDERLINE));
        assert!(s.term().grid()[Line(1)][Column(1)].flags.contains(Flags::UNDERLINE));
        assert!(!s.term().grid()[Line(0)][Column(5)].flags.contains(Flags::UNDERLINE));

        // Back in stream mode after DECSACE 1, unoccupied cells are left alone again.
        s.feed(b"\x1b[2;1Hxy");
        s.feed(b"\x1b[2;1;3;5;1$r");
        assert!(s.term().grid()[Line(1)][Column(1)].flags.contains(Flags::BOLD));
        assert!(!s.term().grid()[Line(1)][Column(3)].flags.contains(Flags::BOLD));
    }

    #[test]
    fn decrara_0_reverses_all() {
        use alacritty_terminal::term::cell::Flags;
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1H\x1b[1;4ma\x1b[0m\x1b[5;7mb\x1b[0m");
        s.feed(b"\x1b[1;1;1;2;0$t");
        let a = &s.term().grid()[Line(0)][Column(0)];
        assert!(!a.flags.intersects(Flags::BOLD | Flags::UNDERLINE));
        assert!(a.flags.contains(Flags::BLINK | Flags::INVERSE));
        let b = &s.term().grid()[Line(0)][Column(1)];
        assert!(b.flags.contains(Flags::BOLD | Flags::UNDERLINE));
        assert!(!b.flags.intersects(Flags::BLINK | Flags::INVERSE));
        assert_eq!(s.feed(b"\x1b[1;1;1;1#|"), b"\x1b[0;5;7m");
        assert_eq!(s.feed(b"\x1b[1;2;1;2#|"), b"\x1b[0;1;4m");
    }

    #[test]
    fn deccara_and_decrara_omitted_ps_defaults_to_zero() {
        use alacritty_terminal::term::cell::Flags;
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1H\x1b[1;4;5;7ma\x1b[0mb");
        // Omitted Ps on DECCARA clears bold, underline, blink, and inverse.
        s.feed(b"\x1b[1;1;1;2$r");
        let a = &s.term().grid()[Line(0)][Column(0)];
        assert!(!a.flags.intersects(Flags::BOLD | Flags::UNDERLINE | Flags::BLINK | Flags::INVERSE));

        // Omitted Ps on DECRARA reverses all four VT attributes.
        s.feed(b"\x1b[1;1;1;2$t");
        let a = &s.term().grid()[Line(0)][Column(0)];
        assert!(a.flags.contains(Flags::BOLD | Flags::UNDERLINE | Flags::BLINK | Flags::INVERSE));
    }

    #[test]
    fn decscl_can_raise_level() {
        let mut s = Screen::new(10, 4);
        assert_eq!(s.level(), 500);
        s.feed(b"\x1b[61\"p");
        assert_eq!(s.level(), 100);
        assert_eq!(s.feed(b"\x1b[c"), b"\x1b[?1;2c");
        // Raise back to VT500 after lowering to VT100.
        s.feed(b"\x1b[65;1\"p");
        assert_eq!(s.level(), 500);
        assert_eq!(s.feed(b"\x1b[c"), b"\x1b[?64;1;2;4;6;17;18;21;22;52c");

        // A terminal configured as VT100 ignores DECSCL.
        let mut vt100 = Screen::new(10, 4);
        vt100.set_level(100);
        vt100.feed(b"\x1b[65;1\"p");
        assert_eq!(vt100.level(), 100);
    }

    #[test]
    fn decscl_clamps_to_max_emulation_level() {
        let mut s = Screen::new(10, 4);
        s.set_level(300);
        assert_eq!(s.level(), 300);

        // DECSCL requesting VT500 must clamp to max_emulation_level (300).
        s.feed(b"\x1b[65;1\"p");
        assert_eq!(s.level(), 300);

        // Lowering to VT100 and raising to VT200 works within max_emulation_level.
        s.feed(b"\x1b[61;1\"p");
        assert_eq!(s.level(), 100);
        s.feed(b"\x1b[62;1\"p");
        assert_eq!(s.level(), 200);
        s.feed(b"\x1b[64;1\"p");
        assert_eq!(s.level(), 300);
    }

    #[test]
    fn rects_clamp_in_origin_mode() {
        use alacritty_terminal::term::cell::Flags;
        let prep = |s: &mut Screen| {
            for row in 1..=5 {
                s.feed(format!("\x1b[{row};1Habcdefghij").as_bytes());
            }
            s.feed(b"\x1b[?69h\x1b[2;5s\x1b[2;5r\x1b[?6h");
        };
        let done = |s: &mut Screen| {
            s.feed(b"\x1b[?6l\x1b[r\x1b[?69l");
        };

        // DECFRA past margins clamps to row 5, col 5.
        let mut s = Screen::new(10, 5);
        prep(&mut s);
        s.feed(b"\x1b[37;5;5;8;8$x");
        done(&mut s);
        assert_eq!(raw_row(&s, 3), "abcdefghij");
        assert_eq!(raw_row(&s, 4), "abcd%fghij");

        // DECERA past margins clamps to margins.
        let mut s = Screen::new(10, 5);
        prep(&mut s);
        s.feed(b"\x1b[3;3;9;9$z");
        done(&mut s);
        assert_eq!(raw_row(&s, 0), "abcdefghij");
        assert_eq!(raw_row(&s, 3), "abc  fghij");
        assert_eq!(raw_row(&s, 4), "abc  fghij");

        // DECCARA past margins clamps to row 5, col 5.
        let mut s = Screen::new(10, 5);
        prep(&mut s);
        s.feed(b"\x1b[4;4;9;9;1$r");
        done(&mut s);
        assert!(s.term().grid()[Line(4)][Column(4)].flags.contains(Flags::BOLD));
        assert!(!s.term().grid()[Line(4)][Column(5)].flags.contains(Flags::BOLD));
        assert!(!s.term().grid()[Line(3)][Column(4)].flags.contains(Flags::BOLD));
    }

    #[test]
    fn decfra_omitted_char_is_space() {
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1H1\x1b[1;10H2\x1b[4;1H3\x1b[4;10H4");
        s.feed(b"\x1b[$x");
        for r in 0..4 {
            assert_eq!(raw_row(&s, r), "          ");
        }

        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1H1\x1b[1;10H2\x1b[4;1H3\x1b[4;10H4");
        s.feed(b"\x1b[0$x");
        for r in 0..4 {
            assert_eq!(raw_row(&s, r), "          ");
        }

        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Habcdefghij");
        s.feed(b"\x1b[;1;3;1;5$x");
        assert_eq!(raw_row(&s, 0), "ab   fghij");

        // A control character is still ignored.
        let mut s = Screen::new(10, 4);
        s.feed(b"\x1b[1;1Habcdefghij");
        s.feed(b"\x1b[10;1;3;1;5$x");
        assert_eq!(raw_row(&s, 0), "abcdefghij");
    }

    #[test]
    fn selective_erase_with_wrap_pending() {
        use alacritty_terminal::term::cell::Flags;
        let mut s = Screen::new(10, 4);
        s.feed(b"abcdefghij");
        assert!(s.term().grid().cursor.input_needs_wrap);
        assert!(!s.term().grid()[Line(0)][Column(9)].flags.contains(Flags::WRAPLINE));
        s.feed(b"\x1b[?1K");
        assert_eq!(raw_row(&s, 0), "          ");
        assert!(s.term().grid().cursor.input_needs_wrap);
        assert!(!s.term().grid()[Line(0)][Column(9)].flags.contains(Flags::WRAPLINE));
        s.feed(b"\r\n");
        assert!(!s.term().grid()[Line(0)][Column(9)].flags.contains(Flags::WRAPLINE));

        // Next character wraps when CRLF was not sent.
        let mut s = Screen::new(10, 4);
        s.feed(b"abcdefghij\x1b[?1KZ");
        assert_eq!(raw_row(&s, 0), "          ");
        assert_eq!(raw_row(&s, 1), "Z         ");
    }

    #[test]
    fn csi_s_off_alt_screen_when_saving_off() {
        let look = |alt_scrollback| Look { alt_scrollback, scrollback: 1000, ..Look::default() };
        let mut s = Screen::with_look(10, 4, Palette::default(), look(false));
        s.feed(b"main\x1b[?1049h\x1b[1;1HA\r\nB\r\nC\r\nD");
        assert_eq!(s.term().history_size(), 0);
        s.feed(b"\x1b[2S");
        assert_eq!(raw_row(&s, 0), "C         ");
        assert_eq!(raw_row(&s, 1), "D         ");
        assert_eq!(s.term().history_size(), 0, "alt screen with saving off discards CSI S lines");
        s.feed(b"\x1b[?1049l");
        assert_eq!(s.term().history_size(), 0, "scrolled alt lines do not reach main scrollback");

        let mut on = Screen::with_look(10, 4, Palette::default(), look(true));
        on.feed(b"main\x1b[?1049h\x1b[1;1HA\r\nB\r\nC\r\nD\x1b[2S");
        assert_eq!(on.term().history_size(), 2);
    }

    #[test]
    fn wrap_pending_at_right_margin() {
        use alacritty_terminal::term::cell::Flags;
        let prep = || {
            let mut s = Screen::new(10, 5);
            s.feed(b"\x1b[3;1H0123456789\x1b[?69h\x1b[3;6s\x1b[3;3Habcd");
            assert_eq!(raw_row(&s, 2), "01abcd6789");
            s
        };

        // Pending wrap at right margin wraps to left margin on next print.
        let mut s = prep();
        assert!(s.term().grid().cursor.input_needs_wrap);
        s.feed(b"Z");
        assert_eq!(raw_row(&s, 2), "01abcd6789");
        assert_eq!(raw_row(&s, 3), "  Z       ");

        // Moving to column right of right margin prints there instead of wrapping.
        let mut s = prep();
        s.feed(b"\x1b[3;7HZ");
        assert_eq!(raw_row(&s, 2), "01abcdZ789");
        assert_eq!(raw_row(&s, 3), "          ");

        // CPR reports the right margin column while wrap is pending there.
        let mut s = prep();
        assert_eq!(s.feed(b"\x1b[6n"), b"\x1b[3;6R");

        // EL 0 and DECSEL 0 keep the right margin cell and erase past it.
        let mut s = prep();
        s.feed(b"\x1b[K");
        assert_eq!(raw_row(&s, 2), "01abcd    ");
        let mut s = prep();
        s.feed(b"\x1b[?K");
        assert_eq!(raw_row(&s, 2), "01abcd    ");

        // BS and CUB 1 cancel pending wrap and stay on the right margin.
        let mut s = prep();
        s.feed(b"\x08Z");
        assert_eq!(raw_row(&s, 2), "01abcZ6789");
        let mut s = prep();
        s.feed(b"\x1b[DZ");
        assert_eq!(raw_row(&s, 2), "01abcZ6789");

        // LF, RI, and DECRC cancel pending wrap.
        let mut s = prep();
        s.feed(b"\nZ");
        assert_eq!(raw_row(&s, 3), "     Z    ");
        let mut s = prep();
        s.feed(b"\x1bMZ");
        assert_eq!(raw_row(&s, 1), "     Z    ");
        let mut s = prep();
        s.feed(b"\x1b7\x1b[1;1H\x1b8Z");
        assert_eq!(raw_row(&s, 2), "01abcZ6789");

        // CUF stays on the right margin.
        let mut s = prep();
        s.feed(b"\x1b[CZ");
        assert_eq!(raw_row(&s, 2), "01abcZ6789");

        // Text started left of the left margin wraps at the right margin.
        let mut s = Screen::new(10, 5);
        s.feed(b"\x1b[?69h\x1b[3;6s\x1b[1;1Habcdefgh");
        assert_eq!(raw_row(&s, 0), "abcdef    ");
        assert_eq!(raw_row(&s, 1), "  gh      ");

        // Text right of the right margin wraps at the edge to the left margin with hard line end.
        let mut s = prep();
        s.feed(b"\x1b[3;7HWXYZV");
        assert_eq!(raw_row(&s, 2), "01abcdWXYZ");
        assert_eq!(raw_row(&s, 3), "  V       ");
        assert!(!s.term().grid()[Line(2)][Column(9)].flags.contains(Flags::WRAPLINE));
    }

    #[test]
    fn deccara_full_screen_is_one_pass() {
        use alacritty_terminal::term::cell::Flags;
        let mut s = Screen::new(300, 100);
        let line = format!("{}\r\n", "x".repeat(300));
        for _ in 0..99 {
            s.feed(line.as_bytes());
        }
        s.feed("x".repeat(300).as_bytes());
        assert_eq!(s.term().rect_attr_walks, 0);
        s.feed(b"\x1b[1;1;100;300;1;4;5;7$r");
        assert_eq!(s.term().rect_attr_walks, 1, "DECCARA with multiple attributes takes one grid walk");
        for row in [0, 50, 99] {
            for col in [0, 150, 299] {
                let flags = s.term().grid()[Line(row)][Column(col)].flags;
                assert!(
                    flags.contains(Flags::BOLD | Flags::UNDERLINE | Flags::BLINK | Flags::INVERSE),
                    "row {row} col {col}: {flags:?}"
                );
            }
        }
    }

    #[test]
    fn decrqm_80_reports_state() {
        let mut s = Screen::new(20, 4);
        assert_eq!(s.feed(b"\x1b[?80$p"), b"\x1b[?80;2$y");
        assert_eq!(s.feed(b"\x1b[?80h"), b"");
        assert_eq!(s.feed(b"\x1b[?80$p"), b"\x1b[?80;1$y");
        s.feed(b"\x1b[?80l");
        assert_eq!(s.feed(b"\x1b[?80$p"), b"\x1b[?80;2$y");

        // Parameter list, RIS, DECSTR, XTSAVE/XTRESTORE, and VT level < 300.
        s.feed(b"\x1b[?1;80h");
        assert_eq!(s.feed(b"\x1b[?80$p"), b"\x1b[?80;1$y");
        s.feed(b"\x1bc");
        assert_eq!(s.feed(b"\x1b[?80$p"), b"\x1b[?80;2$y", "RIS clears DECSDM");

        s.feed(b"\x1b[?80h\x1b[!p");
        assert_eq!(s.feed(b"\x1b[?80$p"), b"\x1b[?80;2$y", "CSI ! p clears DECSDM");

        s.feed(b"\x1b[?80h");
        s.soft_reset();
        assert_eq!(s.feed(b"\x1b[?80$p"), b"\x1b[?80;2$y", "Screen::soft_reset clears DECSDM");

        s.feed(b"\x1b[?80h\x1b[?80s\x1b[?80l");
        assert_eq!(s.feed(b"\x1b[?80$p"), b"\x1b[?80;2$y");
        s.feed(b"\x1b[?80r");
        assert_eq!(s.feed(b"\x1b[?80$p"), b"\x1b[?80;1$y", "XTRESTORE brings DECSDM back");

        s.feed(b"\x1b[62;0\"p");
        assert_eq!(s.feed(b"\x1b[?80$p"), b"\x1b[?80;0$y", "VT200 does not report DECSDM");
        s.feed(b"\x1b[63;0\"p");
        assert_eq!(s.feed(b"\x1b[?80$p"), b"\x1b[?80;2$y", "VT300 reports DECSDM");
    }

    #[test]
    fn inline_file_counts_as_drawn_before_cursor_up_save() {
        use base64::Engine;
        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png_b64 = base64::engine::general_purpose::STANDARD.encode(png.into_inner());

        let look = Look { scrollback: 100, ..Look::default() };
        let start = || {
            let mut s = Screen::with_look(10, 6, Palette::default(), look);
            s.set_cell_px(4, 4);
            s.feed(b"old1\r\nold2\r\n\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07");
            s
        };

        // Control: moving the cursor above the command's start with nothing drawn saves the screen.
        let mut s = start();
        s.feed(b"\x1b[1;1H");
        assert_eq!(history_texts(s.term().grid()), ["old1", "old2"]);

        // OSC 1337 File=inline=1 counts as drawn, so a later CUP above it does not save.
        let mut s = start();
        let seq = format!("\x1b]1337;File=inline=1;width=2;height=2;preserveAspectRatio=0:{png_b64}\x07");
        s.feed(seq.as_bytes());
        s.inline_answered(true);
        assert!(s.term().grid()[Line(2)][Column(0)].image().is_some(), "precondition: inline image placed");
        s.feed(b"\x1b[1;1H");
        assert_eq!(s.term().grid().history_size(), 0, "inline image prevents scrollback save");
        assert_eq!(shown_row(&s, 0), "old1");
        assert!(s.term().grid()[Line(2)][Column(0)].image().is_some());

        // Same when the CUP arrives in the same feed right after File=inline=1.
        let mut s = start();
        let combined = format!("{seq}\x1b[1;1H");
        s.feed(combined.as_bytes());
        s.inline_answered(true);
        assert_eq!(s.term().grid().history_size(), 0, "held CUP after inline image must not save");
        assert!(s.term().grid()[Line(2)][Column(0)].image().is_some());

        // Denied inline image draws nothing, so the held CUP still saves the screen.
        let mut s = start();
        s.feed(combined.as_bytes());
        s.inline_answered(false);
        assert_eq!(history_texts(s.term().grid()), ["old1", "old2"]);

        // Sixel image as first output counts as drawn, both in the same feed and across feeds.
        let mut s = start();
        s.feed(b"\x1bPq#0;2;100;0;0#0~~~~~~-~~~~~~\x1b\\\x1b[1;1H");
        assert_eq!(s.term().grid().history_size(), 0, "sixel image prevents scrollback save");
        assert_eq!(shown_row(&s, 0), "old1");
        assert!(s.term().grid()[Line(2)][Column(0)].image().is_some());

        let mut s = start();
        s.feed(b"\x1bPq#0;2;100;0;0#0~~~~~~-~~~~~~\x1b\\");
        assert!(s.term().grid()[Line(2)][Column(0)].image().is_some(), "precondition: sixel placed");
        s.feed(b"\x1b[1;1H");
        assert_eq!(s.term().grid().history_size(), 0);
    }

    #[test]
    fn scroll_offer_inferrer_resets_on_leaving_alt_screen() {
        use crate::alt_infer::{Change, Inferrer, State};
        let left_alt = |s: &mut Screen| {
            s.take_requests()
                .into_iter()
                .filter(|r| matches!(r, Request::LeftAltScreen))
                .count()
        };

        let mut s = Screen::new(40, 10);
        let mut inf = Inferrer::default();

        // Main screen output does not emit LeftAltScreen.
        s.feed(b"hello\r\n");
        assert_eq!(left_alt(&mut s), 0);

        // Entering the alternate screen does not reset or emit LeftAltScreen;
        // scrolling records an in-progress scroll.
        s.feed(b"\x1b[?1049h");
        assert_eq!(left_alt(&mut s), 0);
        assert_eq!(inf.scroll(1.0, 0.0), Change::None);
        assert_eq!(inf.state(), State::ScrolledUp);

        // Leaving the alternate screen emits LeftAltScreen, resetting the inferrer
        // so a subsequent Up arrow on the main screen does not trigger the offer.
        s.feed(b"\x1b[?1049l");
        assert_eq!(left_alt(&mut s), 1);
        assert_eq!(inf.reset(), Change::None);
        assert_eq!(inf.state(), State::Initial);
        assert_eq!(inf.key(Some(true)), Change::None);

        // If the offer was already showing (Frustration), leaving alt screen dismisses it.
        s.feed(b"\x1b[?1049h");
        assert_eq!(left_alt(&mut s), 0);
        assert_eq!(inf.scroll(-1.0, 0.0), Change::None);
        assert_eq!(inf.key(Some(false)), Change::Infer(true));
        assert_eq!(inf.state(), State::Frustration);
        // RIS from the alternate screen also leaves it and emits LeftAltScreen.
        s.feed(b"\x1bc");
        assert_eq!(left_alt(&mut s), 1);
        assert_eq!(inf.reset(), Change::Infer(false));
        assert_eq!(inf.state(), State::Initial);

        // App wiring: Request::LeftAltScreen reaches alt_infer_left_alt and resets App::alt_infer.
        let req_ui = include_str!("app/requests_ui.rs");
        let mouse_ui = include_str!("app/mouse_ui.rs");
        assert!(req_ui.contains("Request::LeftAltScreen => self.alt_infer_left_alt(pane)"));
        assert!(mouse_ui.contains("pub(super) fn alt_infer_left_alt(&mut self, id: PaneId)"));
    }

    /// iTerm2 cb639f98e: with the position, the pixel size tells what ReportWindowFrame does.
    #[test]
    fn untrusted_csi_14t_answers_nothing() {
        let mut s = Screen::new(20, 3);
        s.set_cell_px(8, 16);
        assert!(!s.feed(b"\x1b[14t").is_empty(), "control");
        s.trusted = false;
        assert_eq!(s.feed(b"\x1b[14t"), b"");
        assert_eq!(s.feed(b"\x1b[14;2t"), b"");
    }

    #[test]
    fn trusted_csi_14t_answers_pixels() {
        let mut s = Screen::new(20, 3);
        s.set_cell_px(8, 16);
        assert_eq!(s.feed(b"\x1b[14t"), b"\x1b[4;48;160t");
        assert_eq!(s.feed(b"a\x1b[1"), b"");
        assert_eq!(s.feed(b"4tb"), b"\x1b[4;48;160t", "split across reads");
        assert_eq!(s.feed(b"\x1b[?2026h\x1b[6n\x1b[14t"), b"\x1b[1;3R\x1b[4;48;160t", "in order inside a synchronized update");
    }

    #[test]
    fn csi_16t_answers_whatever_the_trust() {
        let mut s = Screen::new(20, 3);
        s.set_cell_px(8, 16);
        for trusted in [true, false] {
            s.trusted = trusted;
            assert_eq!(s.feed(b"\x1b[16t"), b"\x1b[6;16;8t", "trusted {trusted}");
        }
    }

    /// Stricter than iTerm2: the window position is not reported at all.
    #[test]
    fn csi_13t_is_never_answered() {
        let mut s = Screen::new(20, 3);
        for trusted in [true, false] {
            s.trusted = trusted;
            assert_eq!(s.feed(b"\x1b[13t\x1b[13;2t"), b"", "trusted {trusted}");
        }
    }

    #[test]
    fn insecure_setting_help_names_every_refused_sequence() {
        assert_eq!(
            crate::schema::find_global("DisablePotentiallyInsecureEscapeSequences").unwrap().help,
            "Disable potentially insecure escape sequences.\nSome features of Termurion expand the surface area for security issues. Consider turning this on when viewing untrusted content. The following custom escape sequences will be disabled: RemoteHost, StealFocus, CurrentDir, SetProfile, CopyToClipboard, EndCopy, File, SetBackgroundImageFile, ReportWindowFrame, ReportScreenFrames, it2ssh, SendConductor, OSC 134, OSC 6\u{2019}s proxy icon-changing feature. The following DEC sequences are disabled: DECRQCRA. The following xterm extensions are disabled: Window Title Reporting, Icon Title Reporting, Window Position Reporting, Window Size Reporting. This will break displaying inline images, file download, some shell integration features, and other features. SSH integration (it2ssh) is also turned off."
        );
    }
}
