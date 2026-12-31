//! Exports the `Term` type which is a high-level API for the Grid.

use std::collections::HashMap;
use std::ops::{Index, IndexMut, Range};
use std::sync::Arc;
use std::{cmp, mem, ptr, slice, str};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as Base64;
use bitflags::bitflags;
use log::{debug, trace};
use unicode_width::UnicodeWidthChar;

use crate::event::{Event, EventListener};
use crate::grid::{Dimensions, Grid, GridCell, GridIterator, Scroll};
use crate::index::{self, Boundary, Column, Direction, Line, Point, Side};
use crate::selection::{Selection, SelectionRange, SelectionType};
use crate::term::cell::{Cell, Flags, LineLength};
use crate::term::color::Colors;
use crate::vi_mode::{ViModeCursor, ViMotion};
use crate::vte::ansi::{
    self, Attr, CharsetIndex, Color, CursorShape, CursorStyle, Handler, Hyperlink, KeyboardModes, ModifyOtherKeys,
    KeyboardModesApplyBehavior, NamedColor, NamedMode, NamedPrivateMode, PrivateMode, Rect1, Rgb,
    StandardCharset,
};

pub mod cell;
pub mod color;
pub mod search;

/// Minimum number of columns.
///
/// A minimum of 2 is necessary to hold fullwidth unicode characters.
pub const MIN_COLUMNS: usize = 2;

/// Minimum number of visible lines.
pub const MIN_SCREEN_LINES: usize = 1;

/// Max size of the window title stack.
// Termurion patch: xterm's depth (10), not 4096, and each entry is cut (`TITLE_STACK_MAX_BYTES`), so
// a program cannot hold gigabytes with `CSI 22 t` (13o, patch 22).
const TITLE_STACK_MAX_DEPTH: usize = 10;

/// Termurion patch: the longest title kept on the stack, in bytes (cut at a character boundary).
const TITLE_STACK_MAX_BYTES: usize = 4096;

/// Default semantic escape characters.
pub const SEMANTIC_ESCAPE_CHARS: &str = ",│`|:\"' ()[]{}<>\t";

/// Max size of the keyboard modes.
const KEYBOARD_MODE_STACK_MAX_DEPTH: usize = 4096;

/// Default tab interval, corresponding to terminfo `it` value.
const INITIAL_TABSTOPS: usize = 8;

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct TermMode: u32 {
        const NONE                    = 0;
        const SHOW_CURSOR             = 1;
        const APP_CURSOR              = 1 << 1;
        const APP_KEYPAD              = 1 << 2;
        const MOUSE_REPORT_CLICK      = 1 << 3;
        const BRACKETED_PASTE         = 1 << 4;
        const SGR_MOUSE               = 1 << 5;
        const MOUSE_MOTION            = 1 << 6;
        const LINE_WRAP               = 1 << 7;
        const LINE_FEED_NEW_LINE      = 1 << 8;
        const ORIGIN                  = 1 << 9;
        const INSERT                  = 1 << 10;
        const FOCUS_IN_OUT            = 1 << 11;
        const ALT_SCREEN              = 1 << 12;
        const MOUSE_DRAG              = 1 << 13;
        const UTF8_MOUSE              = 1 << 14;
        const ALTERNATE_SCROLL        = 1 << 15;
        const VI                      = 1 << 16;
        const URGENCY_HINTS           = 1 << 17;
        const DISAMBIGUATE_ESC_CODES  = 1 << 18;
        const REPORT_EVENT_TYPES      = 1 << 19;
        const REPORT_ALTERNATE_KEYS   = 1 << 20;
        const REPORT_ALL_KEYS_AS_ESC  = 1 << 21;
        const REPORT_ASSOCIATED_TEXT  = 1 << 22;
        // Termurion patch: DECSET 1036 (a program asks Alt to send Esc+).
        const META_SENDS_ESCAPE       = 1 << 23;
        // Termurion patch: DEC mode 80 (DECSDM, sixel display mode).
        const SIXEL_DISPLAY_MODE      = 1 << 24;
        const MOUSE_MODE              = Self::MOUSE_REPORT_CLICK.bits() | Self::MOUSE_MOTION.bits() | Self::MOUSE_DRAG.bits();
        const KITTY_KEYBOARD_PROTOCOL = Self::DISAMBIGUATE_ESC_CODES.bits()
                                      | Self::REPORT_EVENT_TYPES.bits()
                                      | Self::REPORT_ALTERNATE_KEYS.bits()
                                      | Self::REPORT_ALL_KEYS_AS_ESC.bits()
                                      | Self::REPORT_ASSOCIATED_TEXT.bits();
         const ANY                    = u32::MAX;
    }
}

impl From<KeyboardModes> for TermMode {
    fn from(value: KeyboardModes) -> Self {
        let mut mode = Self::empty();

        let disambiguate_esc_codes = value.contains(KeyboardModes::DISAMBIGUATE_ESC_CODES);
        mode.set(TermMode::DISAMBIGUATE_ESC_CODES, disambiguate_esc_codes);

        let report_event_types = value.contains(KeyboardModes::REPORT_EVENT_TYPES);
        mode.set(TermMode::REPORT_EVENT_TYPES, report_event_types);

        let report_alternate_keys = value.contains(KeyboardModes::REPORT_ALTERNATE_KEYS);
        mode.set(TermMode::REPORT_ALTERNATE_KEYS, report_alternate_keys);

        let report_all_keys_as_esc = value.contains(KeyboardModes::REPORT_ALL_KEYS_AS_ESC);
        mode.set(TermMode::REPORT_ALL_KEYS_AS_ESC, report_all_keys_as_esc);

        let report_associated_text = value.contains(KeyboardModes::REPORT_ASSOCIATED_TEXT);
        mode.set(TermMode::REPORT_ASSOCIATED_TEXT, report_associated_text);

        mode
    }
}

impl Default for TermMode {
    // Termurion patch: DECSET 1007 starts off, as iTerm2 (`VT100Terminal.m:399`); upstream had it on.
    fn default() -> TermMode {
        TermMode::SHOW_CURSOR
            | TermMode::LINE_WRAP
            | TermMode::URGENCY_HINTS
    }
}

/// Convert a terminal point to a viewport relative point.
#[inline]
pub fn point_to_viewport(display_offset: usize, point: Point) -> Option<Point<usize>> {
    let viewport_line = point.line.0 + display_offset as i32;
    usize::try_from(viewport_line).ok().map(|line| Point::new(line, point.column))
}

/// Convert a viewport relative point to a terminal point.
#[inline]
pub fn viewport_to_point(display_offset: usize, point: Point<usize>) -> Point {
    let line = Line(point.line as i32) - display_offset;
    Point::new(line, point.column)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineDamageBounds {
    /// Damaged line number.
    pub line: usize,

    /// Leftmost damaged column.
    pub left: usize,

    /// Rightmost damaged column.
    pub right: usize,
}

impl LineDamageBounds {
    #[inline]
    pub fn new(line: usize, left: usize, right: usize) -> Self {
        Self { line, left, right }
    }

    #[inline]
    pub fn undamaged(line: usize, num_cols: usize) -> Self {
        Self { line, left: num_cols, right: 0 }
    }

    #[inline]
    pub fn reset(&mut self, num_cols: usize) {
        *self = Self::undamaged(self.line, num_cols);
    }

    #[inline]
    pub fn expand(&mut self, left: usize, right: usize) {
        self.left = cmp::min(self.left, left);
        self.right = cmp::max(self.right, right);
    }

    #[inline]
    pub fn is_damaged(&self) -> bool {
        self.left <= self.right
    }
}

/// Terminal damage information collected since the last [`Term::reset_damage`] call.
#[derive(Debug)]
pub enum TermDamage<'a> {
    /// The entire terminal is damaged.
    Full,

    /// Iterator over damaged lines in the terminal.
    Partial(TermDamageIterator<'a>),
}

/// Iterator over the terminal's viewport damaged lines.
#[derive(Clone, Debug)]
pub struct TermDamageIterator<'a> {
    line_damage: slice::Iter<'a, LineDamageBounds>,
    display_offset: usize,
}

impl<'a> TermDamageIterator<'a> {
    pub fn new(line_damage: &'a [LineDamageBounds], display_offset: usize) -> Self {
        let num_lines = line_damage.len();
        // Filter out invisible damage.
        let line_damage = &line_damage[..num_lines.saturating_sub(display_offset)];
        Self { display_offset, line_damage: line_damage.iter() }
    }
}

impl Iterator for TermDamageIterator<'_> {
    type Item = LineDamageBounds;

    fn next(&mut self) -> Option<Self::Item> {
        self.line_damage.find_map(|line| {
            line.is_damaged().then_some(LineDamageBounds::new(
                line.line + self.display_offset,
                line.left,
                line.right,
            ))
        })
    }
}

/// State of the terminal damage.
struct TermDamageState {
    /// Hint whether terminal should be damaged entirely regardless of the actual damage changes.
    full: bool,

    /// Information about damage on terminal lines.
    lines: Vec<LineDamageBounds>,

    /// Old terminal cursor point.
    last_cursor: Point,
}

impl TermDamageState {
    fn new(num_cols: usize, num_lines: usize) -> Self {
        let lines =
            (0..num_lines).map(|line| LineDamageBounds::undamaged(line, num_cols)).collect();

        Self { full: true, lines, last_cursor: Default::default() }
    }

    #[inline]
    fn resize(&mut self, num_cols: usize, num_lines: usize) {
        // Reset point, so old cursor won't end up outside of the viewport.
        self.last_cursor = Default::default();
        self.full = true;

        self.lines.clear();
        self.lines.reserve(num_lines);
        for line in 0..num_lines {
            self.lines.push(LineDamageBounds::undamaged(line, num_cols));
        }
    }

    /// Damage point inside of the viewport.
    #[inline]
    fn damage_point(&mut self, point: Point<usize>) {
        self.damage_line(point.line, point.column.0, point.column.0);
    }

    /// Expand `line`'s damage to span at least `left` to `right` column.
    #[inline]
    fn damage_line(&mut self, line: usize, left: usize, right: usize) {
        self.lines[line].expand(left, right);
    }

    /// Reset information about terminal damage.
    fn reset(&mut self, num_cols: usize) {
        self.full = false;
        self.lines.iter_mut().for_each(|line| line.reset(num_cols));
    }
}

/// Termurion patch: how `Term::input` measures a character (iTerm2's width rules). `width` gives
/// the cells a character takes (None writes nothing, 0 rides on the previous cell); the rest
/// are the switches `input` itself needs for U+200B, VS16 and regional indicator pairs.
#[derive(Clone, Copy, Debug)]
pub struct WidthRule {
    pub width: fn(char, &WidthRule) -> Option<usize>,
    pub ambiguous_wide: bool,
    pub unicode_version: u8,
    pub full_width_flags: bool,
    pub zwsp_advances: bool,
    pub vs16: bool,
    pub vs16_primary: bool,
    pub accepts_vs16: fn(char) -> bool,
    /// An emoji skin tone modifier: joins a preceding `is_modifier_base` cell, else keeps its own cell.
    pub is_modifier: fn(char) -> bool,
    /// Emoji_Modifier_Base: a code point that an emoji skin tone modifier attaches to.
    pub is_modifier_base: fn(char) -> bool,
    /// Extended_Pictographic: it joins the cell before it when a ZWJ and a pictograph precede.
    pub is_pictograph: fn(char) -> bool,
}

/// A regional indicator symbol (U+1F1E6 to U+1F1FF).
fn is_regional_indicator(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

/// Termurion patch: what `DECSC` saves beyond the grid's cursor (iTerm2's `VT100SavedCursor`
/// `charset`, `origin`, `wraparound`, `invalid`).
#[derive(Clone, Copy, Debug, Default)]
struct SavedModes {
    charset: CharsetIndex,
    origin: bool,
    wraparound: bool,
    valid: bool,
}

/// Termurion patch 58: screen-level events recorded in stream order for kitty graphics stores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KittyScreenOp {
    EnteredAlt {
        alt_abs_base: i64,
    },
    ExitedAlt {
        primary_reflow_delta: i64,
        primary_abs_base_after_resize: i64,
        primary_dropped_after: u64,
        alt_dropped_before: u64,
        alt_abs_base_before: i64,
        spliced_rows: usize,
        primary_width_changed: bool,
    },
    EraseDisplayAll {
        alt_screen: bool,
        abs_base_before: i64,
        abs_base_after: i64,
    },
    EraseDisplayHomeOnAlt {
        abs_base_before: i64,
        abs_base_after: i64,
    },
    ClearSaved {
        alt_screen: bool,
        abs_base_before: i64,
        history_before: i64,
    },
    Reset,
    ScrollRegion {
        alt_screen: bool,
        region_top: i64,
        region_bottom: i64,
        by: i64,
        clips: bool,
    },
    ShiftEndingAtOrBelow {
        alt_screen: bool,
        threshold_abs: i64,
        delta: i64,
    },
}

/// Termurion patch 66: a clear tmux's count of scrolled lines follows, with the main screen's
/// `scrolled_off` at the time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TmuxClear {
    Screen { before: u64, after: u64, written: bool },
    History { top: u64 },
}

pub struct Term<T> {
    /// Terminal focus controlling the cursor shape.
    pub is_focused: bool,

    /// Termurion patch: the time written rows are stamped with (Unix seconds).
    pub stamp: u32,

    /// Termurion patch: the OSC 1337 block written text stamps its row with; 0 for none. A soft
    /// reset clears it (iTerm2's terminal `currentBlockIDList`).
    pub block: u32,

    /// Termurion patch: the OSC 1337 block a line feed stamps the row it leaves with; 0 for none
    /// (iTerm2's screen `_currentBlockIDList`, which a soft reset keeps).
    pub line_block: u32,

    /// Termurion patch: how many soft resets (DECSTR, DECSCL) the parser has done.
    pub soft_resets: u64,

    /// Termurion patch: a tmux pane. DECSC and DECRC use only the main screen's saved cursor
    /// then, as tmux does (iTerm2's `savedCursor` in `_tmuxMode`).
    pub tmux_mode: bool,

    /// Termurion patch 66: set for a tmux pane, whether tmux counts a cell as written. With it,
    /// the clears tmux's count of scrolled lines follows are listed in `tmux_clears`.
    pub tmux_counts: Option<fn(&Cell) -> bool>,

    /// Termurion patch 66: those clears, oldest first, until the holder takes them.
    pub tmux_clears: Vec<TmuxClear>,

    /// Cursor for keyboard selection.
    pub vi_mode_cursor: ViModeCursor,

    pub selection: Option<Selection>,

    /// Currently active grid.
    ///
    /// Tracks the screen buffer currently in use. While the alternate screen buffer is active,
    /// this will be the alternate grid. Otherwise it is the primary screen buffer.
    grid: Grid<Cell>,

    /// Currently inactive grid.
    ///
    /// Opposite of the active grid. While the alternate screen buffer is active, this will be the
    /// primary grid. Otherwise it is the alternate screen buffer.
    inactive_grid: Grid<Cell>,

    /// Index into `charsets`, pointing to what ASCII is currently being mapped to.
    active_charset: CharsetIndex,

    /// Tabstops.
    tabs: TabStops,

    /// Mode flags.
    mode: TermMode,

    /// Termurion patch 51: DEC private mode values saved by XTSAVE (`CSI ? Pm s`) for XTRESTORE
    /// (`CSI ? Pm r`), one slot per mode number.
    saved_private_modes: HashMap<u16, bool>,

    /// Termurion patch: character-side protection mode (`DECSCA` / `SPA` / `EPA`), deciding whether
    /// newly written cells carry `Flags::PROTECTED`.
    char_protected_mode: ProtectedMode,

    /// Termurion patch: screen-side protection mode (`DECSCA` sets `Dec`, `SPA` sets `Iso`, `EPA`
    /// keeps `Iso`, `RIS`/`DECSTR` clear to `None`).
    screen_protected_mode: ProtectedMode,

    /// Termurion patch: saved `char_protected_mode` for `DECSC`/`DECRC` (main and alt screens).
    saved_protected_mode: [ProtectedMode; 2],

    /// Termurion patch: the rest of what `DECSC` saves per screen, as iTerm2's
    /// `VT100SavedCursor` holds it: the GL charset choice, origin mode and wraparound.
    saved_modes: [SavedModes; 2],

    /// Scroll region.
    ///
    /// Range going from top to bottom of the terminal, indexed from the top of the viewport.
    scroll_region: Range<Line>,

    /// Termurion patch 38: DECLRMM (DEC mode 69) and the left and right margins DECSLRM set,
    /// first and last column. Full width while the mode is off.
    lr_mode: bool,
    lr_margin: (usize, usize),

    /// Modified terminal colors.
    colors: Colors,

    /// Current style of the cursor.
    cursor_style: Option<CursorStyle>,

    /// Proxy for sending events to the event loop.
    event_proxy: T,

    /// Current title of the window.
    title: Option<String>,

    /// Stack of saved window titles. When a title is popped from this stack, the `title` for the
    /// term is set.
    title_stack: Vec<Option<String>>,

    /// The stack for the keyboard modes.
    keyboard_mode_stack: Vec<KeyboardModes>,

    /// Termurion: xterm's modifyOtherKeys level (0, 1, or 2), set when `kitty_keyboard` allows.
    pub modify_other_keys: u8,

    /// Termurion patch: counts whole-value kitty keyboard mode writes (`CSI = flags ; 1 u`).
    pub kitty_whole_replaces: u64,

    /// Termurion patch 49: counts scroll regions a program set (DECSTBM that took effect), so a
    /// restored session can tell its saved region from one set since.
    pub scroll_region_sets: u64,

    /// Termurion: the emulation level (100 to 500) device attributes report.
    pub emulation_level: u16,

    /// Termurion: highest emulation level allowed by the configured terminal type (DECSCL
    /// changes `emulation_level` without changing this, iTerm2 29a67ae8f).
    pub max_emulation_level: u16,

    /// Termurion: whether DECSACE is in stream mode (true, default) or rectangle mode (false).
    attr_stream_mode: bool,

    /// Termurion: count of grid walks performed by DECCARA/DECRARA (tests check single-pass).
    pub rect_attr_walks: u64,

    /// Termurion: whether DA1 claims clipboard access (`52`), as iTerm2's policy decides.
    pub da1_clipboard: bool,

    /// Termurion patch: whether DECSET 1007 may be set (the profile's Allow Alternate Mouse Scroll,
    /// `VT100Terminal.m:877-881`). A reset is always honored. Not a mode bit, so a reset keeps it.
    pub alternate_scroll_allowed: bool,

    /// Termurion patch: the tab stop spacing (iTerm2's Default tab stop width), used by every new
    /// stop list: a session's start, a reset and a wider grid.
    pub tab_width: usize,

    /// Termurion patch: the version DA2 reports (iTerm2's xtermVersion).
    pub xterm_version: u32,

    /// Termurion patch: whether color reports (OSC 4, 10 to 19) give 16 bits a channel; off gives 8
    /// (iTerm2's oscColorReport16Bits).
    pub color_report_16: bool,

    /// Termurion patch: whether DECSET 1004 may be set (iTerm2's Focus Reporting key). A set is
    /// refused while false, and DECRQM then answers reset. A reset is always honored.
    pub focus_reporting_allowed: bool,

    /// Termurion patch: DEC mode 2048 (in-band resize reports) is set. Termurion writes the report
    /// after a resize; a reset (RIS, DECRST) clears it.
    pub resize_reports: bool,

    /// Termurion patch: how many times RIS has run, for a holder that must react to a reset.
    pub resets: u64,

    /// Termurion patch: how many times the scrollback was cleared (`ClearMode::Saved`), for a
    /// holder of row numbers that a clear shifts.
    pub history_clears: u64,

    /// Termurion patch: how many times ED 2 or ED 3 ran, for detection that forgets on a clear.
    pub erases: u64,

    /// Termurion patch: monotonic epoch incremented on alternate-screen switches, clears, and RIS.
    pub alt_epoch: u64,

    /// Termurion patch: a tab at the last column wraps to the next line (iTerm2's tabsWrapAround).
    pub tabs_wrap: bool,

    /// Termurion patch: the longest OSC 8 URI `set_hyperlink` accepts (iTerm2's maxURLLength).
    pub max_url_len: usize,

    /// Termurion patch: whether the alternate screen keeps scrollback (iTerm2's Scrollback in
    /// Alternate Screen). Lines scrolled off its top are history, which moves into the main
    /// history when the program leaves. Change it with `set_alt_scrollback`.
    pub alt_scrollback: bool,

    /// Termurion patch: whether ED 0 from the home cell in the alternate screen first scrolls the
    /// screen into history (iTerm2's saveScrollBufferWhenClearing).
    pub save_screen_on_clear: bool,

    /// Termurion patch: `(scrolled_off, rows)` for each time leaving the alternate screen spliced
    /// rows into the main history. Take them with `take_history_splices`.
    history_splices: Vec<(u64, usize)>,

    /// Termurion patch: the width rule `input` follows (None keeps upstream's `c.width()`).
    pub width_rule: Option<WidthRule>,

    /// Termurion patch: characters written to the screen, ever. Termurion compares it between two
    /// points in the output ("has the program drawn anything since").
    pub printed: u64,

    /// Termurion: armed by a keystroke; the next printed character records its cell in
    /// `echo_point` (where the echo landed, before anything else in the same read moves on).
    pub echo_armed: bool,
    pub echo_point: Option<Point>,

    /// Termurion patch: a block of cells (top line, bottom line, first column, last column);
    /// `watch_hit` turns true when a character is printed inside it.
    pub print_watch: Option<(i32, i32, usize, usize)>,
    pub watch_hit: bool,

    /// Termurion patch 42: printable ASCII skips the width rule and runs of it are written in one
    /// pass. Off sends every character through `input` (the tests' oracle).
    pub fast_ascii: bool,
    /// Termurion patch 42: cells `input_ascii` wrote in bulk, ever (tests check the bulk path ran).
    pub ascii_bulk: u64,

    /// Termurion: whether a scroll region that starts at the top but stops above the bottom row
    /// saves the lines leaving it to scrollback (iTerm2's Scrollback With Status Bar).
    scrollback_with_region: bool,

    /// Termurion patch: whether programs may change the cursor's blink (patch 17).
    cursor_blink_change: bool,

    /// Termurion patch: BDSM explicit mode (CSI 8 l sets true, CSI 8 h sets false).
    pub bidi_explicit: bool,

    /// Termurion patch: SCP base direction hint (0 Default, 1 LTR, 2 RTL).
    pub bidi_dir: u8,

    /// Termurion patch: HonorBidiSupportModeEscapeSequence (allows CSI 8 h/l and CSI Ps SP k).
    pub honor_bdsm: bool,

    /// Termurion patch: global Bidi preference (for DECRQM 8 reporting 4 when off).
    pub bidi_enabled: bool,

    /// Termurion patch: predicate for strong RTL letters (`crate::bidi::is_rtl_letter`).
    pub is_rtl: Option<fn(char) -> bool>,

    /// Termurion patch 58: screen-level events recorded in stream order for kitty graphics.
    kitty_ops: Vec<KittyScreenOp>,
    /// Termurion patch 58: true while either kitty store holds direct placements.
    pub kitty_watching: bool,
    /// Termurion patch 58: deepest on-screen primary direct placement abs line (-1 when none).
    pub kitty_primary_bottom_abs: i64,
    /// Termurion patch 58: `abs_base` delta caused by column reflow in the last `Term::resize`.
    pub last_reflow_delta: i64,
    /// Termurion patch 58: internal guard so IL/DL/screen-saves skip ScrollRegion emissions.
    suppress_kitty_scroll: bool,

    /// Currently inactive keyboard mode stack.
    inactive_keyboard_mode_stack: Vec<KeyboardModes>,

    /// Information about damaged cells.
    damage: TermDamageState,

    /// Config directly for the terminal.
    config: Config,
}

/// Termurion patch: character/screen protection mode (`DECSCA` vs `SPA`/`EPA`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ProtectedMode {
    #[default]
    None,
    Iso,
    Dec,
}

/// Configuration options for the [`Term`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The maximum amount of scrolling history.
    pub scrolling_history: usize,

    /// Default cursor style to reset the cursor to.
    pub default_cursor_style: CursorStyle,

    /// Cursor style for Vi mode.
    pub vi_mode_cursor_style: Option<CursorStyle>,

    /// The characters which terminate semantic selection.
    ///
    /// The default value is [`SEMANTIC_ESCAPE_CHARS`].
    pub semantic_escape_chars: String,

    /// Whether to enable kitty keyboard protocol.
    pub kitty_keyboard: bool,

    /// OSC52 support mode.
    pub osc52: Osc52,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            scrolling_history: 10000,
            semantic_escape_chars: SEMANTIC_ESCAPE_CHARS.to_owned(),
            default_cursor_style: Default::default(),
            vi_mode_cursor_style: Default::default(),
            kitty_keyboard: Default::default(),
            osc52: Default::default(),
        }
    }
}

/// OSC 52 behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize), serde(rename_all = "lowercase"))]
pub enum Osc52 {
    /// The handling of the escape sequence is disabled.
    Disabled,
    /// Only copy sequence is accepted.
    ///
    /// This option is the default as a compromise between entirely
    /// disabling it (the most secure) and allowing `paste` (the less secure).
    #[default]
    OnlyCopy,
    /// Only paste sequence is accepted.
    OnlyPaste,
    /// Both are accepted.
    CopyPaste,
}

impl<T> Term<T> {
    /// Termurion patch: the saved titles (`CSI 22 t`), oldest first.
    pub fn title_stack(&self) -> &[Option<String>] {
        &self.title_stack
    }

    /// Termurion patch 51: number of DEC private modes currently held by XTSAVE.
    pub fn saved_private_modes_len(&self) -> usize {
        self.saved_private_modes.len()
    }

    /// Termurion patch: whether DECSCA protection is active (reported by DECRQSS `" q`).
    pub fn decsca_active(&self) -> bool {
        self.char_protected_mode != ProtectedMode::None
            && self.screen_protected_mode == ProtectedMode::Dec
    }

    /// Termurion patch: end both character and screen protection (RIS, DECSTR).
    pub fn reset_protected_mode(&mut self) {
        self.char_protected_mode = ProtectedMode::None;
        self.screen_protected_mode = ProtectedMode::None;
        self.grid.cursor.template.flags.remove(Flags::PROTECTED);
    }

    #[inline]
    pub fn scroll_display(&mut self, scroll: Scroll)
    where
        T: EventListener,
    {
        let old_display_offset = self.grid.display_offset();
        self.grid.scroll_display(scroll);
        self.event_proxy.send_event(Event::MouseCursorDirty);

        // Clamp vi mode cursor to the viewport.
        let viewport_start = -(self.grid.display_offset() as i32);
        let viewport_end = viewport_start + self.bottommost_line().0;
        let vi_cursor_line = &mut self.vi_mode_cursor.point.line.0;
        *vi_cursor_line = cmp::min(viewport_end, cmp::max(viewport_start, *vi_cursor_line));
        self.vi_mode_recompute_selection();

        // Damage everything if display offset changed.
        if old_display_offset != self.grid().display_offset() {
            self.mark_fully_damaged();
        }
    }

    pub fn new<D: Dimensions>(config: Config, dimensions: &D, event_proxy: T) -> Term<T> {
        let num_cols = dimensions.columns();
        let num_lines = dimensions.screen_lines();

        let history_size = config.scrolling_history;
        let grid = Grid::new(num_lines, num_cols, history_size);
        // Termurion patch: the alternate screen keeps history as the main screen does.
        let inactive_grid = Grid::new(num_lines, num_cols, history_size);

        // Termurion patch: the stop spacing is a parameter (`Term.tab_width`).
        let tabs = TabStops::new(grid.columns(), INITIAL_TABSTOPS);

        let scroll_region = Line(0)..Line(grid.screen_lines() as i32);

        // Initialize terminal damage, covering the entire terminal upon launch.
        let damage = TermDamageState::new(num_cols, num_lines);

        Term {
            stamp: 0,
            block: 0,
            line_block: 0,
            soft_resets: 0,
            tmux_mode: false,
            tmux_counts: None,
            tmux_clears: Vec::new(),
            inactive_grid,
            scroll_region,
            lr_mode: false,
            lr_margin: (0, num_cols.saturating_sub(1)),
            event_proxy,
            damage,
            config,
            grid,
            tabs,
            inactive_keyboard_mode_stack: Default::default(),
            keyboard_mode_stack: Default::default(),
            modify_other_keys: 0,
            kitty_whole_replaces: 0,
            scroll_region_sets: 0,
            emulation_level: 500,
            max_emulation_level: 500,
            attr_stream_mode: true,
            rect_attr_walks: 0,
            da1_clipboard: true,
            alternate_scroll_allowed: true,
            tab_width: INITIAL_TABSTOPS,
            xterm_version: 2500,
            color_report_16: true,
            focus_reporting_allowed: true,
            resize_reports: false,
            resets: 0,
            history_clears: 0,
            erases: 0,
            alt_epoch: 0,
            tabs_wrap: false,
            max_url_len: 2_097_152,
            alt_scrollback: true,
            save_screen_on_clear: true,
            history_splices: Vec::new(),
            width_rule: None,
            printed: 0,
            echo_armed: false,
            echo_point: None,
            print_watch: None,
            watch_hit: false,
            fast_ascii: true,
            ascii_bulk: 0,
            scrollback_with_region: true,
            cursor_blink_change: true,
            bidi_explicit: false,
            bidi_dir: 0,
            honor_bdsm: true,
            bidi_enabled: true,
            is_rtl: None,
            kitty_ops: Vec::new(),
            kitty_watching: false,
            kitty_primary_bottom_abs: -1,
            last_reflow_delta: 0,
            suppress_kitty_scroll: false,
            active_charset: Default::default(),
            vi_mode_cursor: Default::default(),
            cursor_style: Default::default(),
            colors: color::Colors::default(),
            title_stack: Default::default(),
            is_focused: Default::default(),
            selection: Default::default(),
            title: Default::default(),
            mode: Default::default(),
            saved_private_modes: HashMap::new(),
            char_protected_mode: ProtectedMode::None,
            screen_protected_mode: ProtectedMode::None,
            saved_protected_mode: [ProtectedMode::None; 2],
            saved_modes: [SavedModes::default(); 2],
        }
    }

    /// Collect the information about the changes in the lines, which
    /// could be used to minimize the amount of drawing operations.
    ///
    /// The user controlled elements, like `Vi` mode cursor and `Selection` are **not** part of the
    /// collected damage state. Those could easily be tracked by comparing their old and new
    /// value between adjacent frames.
    ///
    /// After reading damage [`reset_damage`] should be called.
    ///
    /// [`reset_damage`]: Self::reset_damage
    #[must_use]
    pub fn damage(&mut self) -> TermDamage<'_> {
        // Ensure the entire terminal is damaged after entering insert mode.
        // Leaving is handled in the ansi handler.
        if self.mode.contains(TermMode::INSERT) {
            self.mark_fully_damaged();
        }

        let previous_cursor = mem::replace(&mut self.damage.last_cursor, self.grid.cursor.point);

        if self.damage.full {
            return TermDamage::Full;
        }

        // Add information about old cursor position and new one if they are not the same, so we
        // cover everything that was produced by `Term::input`.
        if self.damage.last_cursor != previous_cursor {
            // Cursor coordinates are always inside viewport even if you have `display_offset`.
            let point = Point::new(previous_cursor.line.0 as usize, previous_cursor.column);
            self.damage.damage_point(point);
        }

        // Always damage current cursor.
        self.damage_cursor();

        // NOTE: damage which changes all the content when the display offset is non-zero (e.g.
        // scrolling) is handled via full damage.
        let display_offset = self.grid().display_offset();
        TermDamage::Partial(TermDamageIterator::new(&self.damage.lines, display_offset))
    }

    /// Resets the terminal damage information.
    pub fn reset_damage(&mut self) {
        self.damage.reset(self.columns());
    }

    #[inline]
    fn mark_fully_damaged(&mut self) {
        self.damage.full = true;
    }

    /// Set new options for the [`Term`].
    pub fn set_options(&mut self, options: Config)
    where
        T: EventListener,
    {
        let old_config = mem::replace(&mut self.config, options);

        let title_event = match &self.title {
            Some(title) => Event::Title(title.clone()),
            None => Event::ResetTitle,
        };

        self.event_proxy.send_event(title_event);

        // Termurion patch: both screens' limits (the alternate one's is 0 without alt scrollback).
        self.update_history_limits();

        if self.config.kitty_keyboard != old_config.kitty_keyboard {
            self.keyboard_mode_stack = Vec::new();
            self.inactive_keyboard_mode_stack = Vec::new();
            self.mode.remove(TermMode::KITTY_KEYBOARD_PROTOCOL);
            // Termurion: programs lose modifyOtherKeys with the setting, too.
            self.modify_other_keys = 0;
        }

        // Damage everything on config updates.
        self.mark_fully_damaged();
    }

    /// Termurion patch: whether a tab stop is set at `column`.
    pub fn is_tab_stop(&self, column: Column) -> bool {
        self.tabs[column]
    }

    /// Convert the active selection to a String.
    pub fn selection_to_string(&self) -> Option<String> {
        let selection_range = self.selection.as_ref().and_then(|s| s.to_range(self))?;
        let SelectionRange { start, end, .. } = selection_range;

        // Termurion patch: a visual selection copies its runs, each line's in logical order.
        if let Some(sel) = self.selection.as_ref().filter(|s| !s.runs.is_empty()) {
            let mut res = String::new();
            let mut prev: Option<Line> = None;
            // Termurion patch: never index a line above the buffer.
            for (a, b) in sel.runs.iter().filter(|(a, _)| a.line >= self.topmost_line()) {
                if let Some(p) = prev.filter(|p| *p != a.line) {
                    let last = self.last_column();
                    let wrapped = self.grid[p][last].flags.contains(Flags::WRAPLINE);
                    if !res.ends_with('\n') && !wrapped {
                        res.push('\n');
                    }
                }
                res += &self.line_to_string(a.line, a.column..b.column, true);
                prev = Some(a.line);
            }
            return Some(res.strip_suffix('\n').map(str::to_owned).unwrap_or(res));
        }

        let mut res = String::new();

        match self.selection.as_ref() {
            Some(Selection { ty: SelectionType::Block, .. }) => {
                for line in (start.line.0..end.line.0).map(Line::from) {
                    res += self
                        .line_to_string(line, start.column..end.column, start.column.0 != 0)
                        .trim_end();
                    res += "\n";
                }

                res += self.line_to_string(end.line, start.column..end.column, true).trim_end();
            },
            Some(Selection { ty: SelectionType::Lines, .. }) => {
                res = self.bounds_to_string(start, end) + "\n";
            },
            _ => {
                res = self.bounds_to_string(start, end);
            },
        }

        Some(res)
    }

    /// Convert range between two points to a String.
    pub fn bounds_to_string(&self, start: Point, end: Point) -> String {
        let mut res = String::new();

        for line in (start.line.0..=end.line.0).map(Line::from) {
            let start_col = if line == start.line { start.column } else { Column(0) };
            let end_col = if line == end.line { end.column } else { self.last_column() };

            res += &self.line_to_string(line, start_col..end_col, line == end.line);
        }

        res.strip_suffix('\n').map(str::to_owned).unwrap_or(res)
    }

    /// Convert a single line in the grid to a String.
    fn line_to_string(
        &self,
        line: Line,
        mut cols: Range<Column>,
        include_wrapped_wide: bool,
    ) -> String {
        let mut text = String::new();

        let grid_line = &self.grid[line];
        let line_length = cmp::min(grid_line.line_length(), cols.end + 1);

        // Include wide char when trailing spacer is selected.
        if grid_line[cols.start].flags.contains(Flags::WIDE_CHAR_SPACER) {
            cols.start -= 1;
        }

        let mut tab_mode = false;
        for column in (cols.start.0..line_length.0).map(Column::from) {
            let cell = &grid_line[column];

            // Skip over cells until next tab-stop once a tab was found.
            if tab_mode {
                if self.tabs[column] || cell.c != ' ' {
                    tab_mode = false;
                } else {
                    continue;
                }
            }

            if cell.c == '\t' {
                tab_mode = true;
            }

            if !cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                // Push cells primary character.
                text.push(cell.c);

                // Push zero-width characters.
                for c in cell.zerowidth().into_iter().flatten() {
                    text.push(*c);
                }
            }
        }

        if cols.end >= self.columns() - 1
            && (line_length.0 == 0
                || !self.grid[line][line_length - 1].flags.contains(Flags::WRAPLINE))
        {
            text.push('\n');
        }

        // If wide char is not part of the selection, but leading spacer is, include it.
        if line_length == self.columns()
            && line_length.0 >= 2
            && grid_line[line_length - 1].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            && include_wrapped_wide
        {
            text.push(self.grid[line - 1i32][Column(0)].c);
        }

        text
    }

    /// Terminal content required for rendering.
    #[inline]
    pub fn renderable_content(&self) -> RenderableContent<'_>
    where
        T: EventListener,
    {
        RenderableContent::new(self)
    }

    /// Access to the raw grid data structure.
    /// Termurion: the scrolling region (top line, and the line past the bottom).
    pub fn scroll_region(&self) -> &Range<Line> {
        &self.scroll_region
    }

    /// Termurion patch: while off, programs change the cursor's shape but not its blink.
    pub fn set_cursor_blink_change(&mut self, on: bool) {
        self.cursor_blink_change = on;
    }

    /// Termurion patch: sets the tab stop spacing and resets every stop to it, as a new session
    /// does (iTerm2's Default tab stop width, at least 1). Later resets and wider grids use it.
    pub fn set_tab_width(&mut self, width: usize) {
        self.tab_width = width.max(1);
        self.tabs = TabStops::new(self.columns(), self.tab_width);
    }

    /// Termurion: sets whether a top scroll region above the bottom row saves to scrollback.
    pub fn set_scrollback_with_region(&mut self, on: bool) {
        self.scrollback_with_region = on;
    }

    /// Termurion: turns DECSET 1007 off (an initial prompt mark, as iTerm2).
    pub fn clear_alternate_scroll(&mut self) {
        self.mode.remove(TermMode::ALTERNATE_SCROLL);
    }

    /// Termurion: drops every program key reporting request (kitty flags on both screens,
    /// modifyOtherKeys).
    pub fn clear_keyboard_modes(&mut self) {
        self.keyboard_mode_stack.clear();
        self.inactive_keyboard_mode_stack.clear();
        self.modify_other_keys = 0;
        self.mode &= !TermMode::KITTY_KEYBOARD_PROTOCOL;
    }

    /// Termurion patch: the history limit of each screen from the config and `alt_scrollback`.
    fn update_history_limits(&mut self) {
        let primary = self.config.scrolling_history;
        let alt = if self.alt_scrollback { primary } else { 0 };
        if self.mode.contains(TermMode::ALT_SCREEN) {
            self.inactive_grid.update_history(primary);
            self.grid.update_history(alt);
        } else {
            self.grid.update_history(primary);
            self.inactive_grid.update_history(alt);
        }
    }

    /// Termurion patch: turns scrollback in the alternate screen on or off. Off drops the
    /// alternate history kept so far.
    pub fn set_alt_scrollback(&mut self, on: bool) {
        self.alt_scrollback = on;
        self.update_history_limits();
        self.mark_fully_damaged();
    }

    /// Termurion patch: iTerm2's `scrollScreenIntoHistory`. The rows through the last non-empty
    /// one scroll up off the screen into the history of the grid shown, whatever the scroll
    /// region; the cursor stays where it is.
    pub fn scroll_screen_into_history(&mut self) {
        self.scroll_screen_into_history_with_min(0);
    }

    /// Termurion patch 58: `scroll_screen_into_history` scrolling at least `min_rows` (up to
    /// `screen_lines`) so direct kitty placements move whole into history.
    pub fn scroll_screen_into_history_with_min(&mut self, min_rows: usize) {
        let lines = self.screen_lines();
        let rows = (0..lines)
            .rev()
            .find(|&l| (0..self.columns()).any(|c| !self.grid[Line(l as i32)][Column(c)].is_empty()))
            .map_or(0, |l| l + 1)
            .max(min_rows.min(lines));
        if rows == 0 {
            return;
        }
        let region = mem::replace(&mut self.scroll_region, Line(0)..Line(lines as i32));
        self.suppress_kitty_scroll = true;
        self.scroll_up_relative(Line(0), rows);
        self.suppress_kitty_scroll = false;
        self.scroll_region = region;
    }

    /// Termurion patch: iTerm2's `moveScreenContentToBottom`. Inserts blank rows at the top of the
    /// main screen so the cursor and everything above it move toward the bottom row. Only empty
    /// rows below the content (and the cursor's row) are given up, the history is untouched, and
    /// a row's marks move with it. Does nothing in the alternate screen. Returns the rows moved.
    pub fn move_screen_content_to_bottom(&mut self) -> usize {
        if self.mode.contains(TermMode::ALT_SCREEN) {
            return 0;
        }
        let lines = self.screen_lines();
        let last = (0..lines)
            .rev()
            .find(|&l| (0..self.columns()).any(|c| !self.grid[Line(l as i32)][Column(c)].is_empty()))
            .map_or(0, |l| l + 1);
        let used = last.max(self.grid.cursor.point.line.0.max(0) as usize + 1);
        let delta = lines.saturating_sub(used);
        if delta == 0 {
            return 0;
        }
        let region = mem::replace(&mut self.scroll_region, Line(0)..Line(lines as i32));
        self.scroll_down_relative(Line(0), delta);
        self.scroll_region = region;
        self.grid.cursor.point.line += delta;
        delta
    }

    /// Termurion patch: scrolls the whole main screen up `lines` rows into the history, whatever
    /// the scroll region, and moves the cursor up with its text (a restored session's screen
    /// slides back to the rows it was saved on). Returns the rows moved.
    pub fn slide_screen_up(&mut self, lines: usize) -> usize {
        let rows = self.screen_lines();
        let lines = lines.min(rows.saturating_sub(1));
        if lines == 0 || self.mode.contains(TermMode::ALT_SCREEN) {
            return 0;
        }
        let region = mem::replace(&mut self.scroll_region, Line(0)..Line(rows as i32));
        self.suppress_kitty_scroll = true;
        self.scroll_up_relative(Line(0), lines);
        self.suppress_kitty_scroll = false;
        self.scroll_region = region;
        self.grid.cursor.point.line = Line((self.grid.cursor.point.line.0 - lines as i32).max(0));
        lines
    }

    /// Termurion patch: puts a scroll region back (a restored program's), with the cursor where it
    /// is. The bottom is held to the screen and the region to at least two rows, as DECSTBM does.
    pub fn restore_scroll_region(&mut self, top: usize, bottom: usize) {
        let rows = self.screen_lines();
        let bottom = bottom.min(rows);
        if top + 1 >= bottom {
            return;
        }
        self.scroll_region = Line(top as i32)..Line(bottom as i32);
    }

    /// Termurion patch: the history splices since the last call, oldest first. Absolute row
    /// numbers (`scrolled_off` plus a line) below `.0` move down by `.1`.
    pub fn take_history_splices(&mut self) -> Vec<(u64, usize)> {
        mem::take(&mut self.history_splices)
    }

    /// Termurion patch 58: screen-level kitty graphics operations recorded since the last call.
    pub fn take_kitty_ops(&mut self) -> Vec<KittyScreenOp> {
        mem::take(&mut self.kitty_ops)
    }

    /// Termurion patch: the main screen's grid, also while the alternate screen is up.
    pub fn primary_grid(&self) -> &Grid<Cell> {
        if self.mode.contains(TermMode::ALT_SCREEN) { &self.inactive_grid } else { &self.grid }
    }

    /// Termurion patch: the main screen's grid, mutable.
    pub fn primary_grid_mut(&mut self) -> &mut Grid<Cell> {
        if self.mode.contains(TermMode::ALT_SCREEN) { &mut self.inactive_grid } else { &mut self.grid }
    }

    pub fn grid(&self) -> &Grid<Cell> {
        &self.grid
    }

    /// Mutable access to the raw grid data structure.
    pub fn grid_mut(&mut self) -> &mut Grid<Cell> {
        &mut self.grid
    }

    /// Termurion patch 66: the shown grid's `pull_cap`, for the next resize.
    pub fn set_pull_cap(&mut self, cap: Option<usize>) {
        self.grid.pull_cap = cap;
    }

    /// Termurion patch 34: whether growing the screen keeps the cursor row (see `Grid`).
    pub fn set_grow_keeps_rows(&mut self, on: bool) {
        self.grid.grow_keeps_rows = on;
        self.inactive_grid.grow_keeps_rows = on;
    }

    /// Resize terminal to new dimensions.
    pub fn resize<S: Dimensions>(&mut self, size: S) {
        let old_cols = self.columns();
        let old_lines = self.screen_lines();

        let num_cols = size.columns();
        let num_lines = size.screen_lines();

        if old_cols == num_cols && old_lines == num_lines {
            debug!("Term::resize dimensions unchanged");
            self.last_reflow_delta = 0;
            return;
        }

        debug!("New num_cols is {num_cols} and num_lines is {num_lines}");

        // Move vi mode cursor with the content.
        let history_size = self.history_size();
        let mut delta = num_lines as i32 - old_lines as i32;
        let min_delta = cmp::min(0, num_lines as i32 - self.grid.cursor.point.line.0 - 1);
        delta = cmp::min(cmp::max(delta, min_delta), history_size as i32);
        // Termurion patch 66: no more rows move than a grow may pull.
        if let Some(cap) = self.grid.pull_cap.filter(|_| num_lines > old_lines) {
            delta = cmp::min(delta, cap as i32);
        }
        // Termurion patch 34: no row is pulled from history, so nothing moves.
        if self.grid.grow_keeps_rows && num_lines > old_lines {
            delta = 0;
        }
        self.vi_mode_cursor.point.line += delta;

        let is_alt = self.mode.contains(TermMode::ALT_SCREEN);
        self.last_reflow_delta = self.grid.resize_with_reflow_delta(!is_alt, num_lines, num_cols);
        // Termurion patch 35: while the alternate screen is up, the main screen is left as it
        // is, as conhost does (`SCREEN_INFORMATION::_handleDeferredResize`): it is resized once,
        // to the size in force, when the alternate screen ends. Resizing it step by step (a
        // shrink pushes rows into history, the next growth does not pull them back) leaves the
        // grid's main screen, and the prompt on it, on other rows than ConPTY's.
        if !is_alt {
            self.inactive_grid.resize(false, num_lines, num_cols);
        }

        // Invalidate selection and tabs only when necessary.
        if old_cols != num_cols {
            self.selection = None;

            // Recreate tabs list.
            // Termurion patch: with the configured spacing.
            self.tabs.resize(num_cols, self.tab_width);
        } else if let Some(selection) = self.selection.take() {
            // Termurion patch: every line moved by `delta`, and the ones now outside the buffer
            // are gone; upstream's `rotate` clamped the hull onto other rows and kept runs and
            // the visual anchor on lines the grid no longer holds.
            let (topmost, bottommost) = (self.topmost_line(), self.bottommost_line());
            self.selection = selection.shift_lines(delta, topmost, bottommost);
        }

        // Clamp vi cursor to viewport.
        let vi_point = self.vi_mode_cursor.point;
        let viewport_top = Line(-(self.grid.display_offset() as i32));
        let viewport_bottom = viewport_top + self.bottommost_line();
        self.vi_mode_cursor.point.line =
            cmp::max(cmp::min(vi_point.line, viewport_bottom), viewport_top);
        self.vi_mode_cursor.point.column = cmp::min(vi_point.column, self.last_column());

        // Reset scrolling region.
        self.scroll_region = Line(0)..Line(self.screen_lines() as i32);
        // Termurion patch 38: and the left and right margins.
        self.lr_margin = (0, num_cols.saturating_sub(1));

        // Resize damage information.
        self.damage.resize(num_cols, num_lines);
    }

    /// Active terminal modes.
    #[inline]
    pub fn mode(&self) -> &TermMode {
        &self.mode
    }

    /// Swap primary and alternate screen buffer.
    /// Termurion patch 35: brings the main screen, held while the alternate screen is up, to the
    /// current size (one reflow, from the size it had when the alternate screen began).
    fn resize_main_to_current(&mut self) -> i64 {
        let (cols, lines) = (self.grid.columns(), self.grid.screen_lines());
        if self.inactive_grid.columns() != cols || self.inactive_grid.screen_lines() != lines {
            self.inactive_grid.resize_with_reflow_delta(true, lines, cols)
        } else {
            0
        }
    }

    pub fn swap_alt(&mut self) {
        self.swap_alt_resetting(true, true);
    }

    /// Termurion patch: DEC 47 and 1047 as iTerm2 handles them (`VT100Terminal.m`): the alternate
    /// screen keeps what it showed last time, and the cursor keeps its place across the switch,
    /// with its colors, attributes and charsets, which belong to the terminal, not the screen.
    /// Each screen keeps its own DECSC cursor (`mainSavedCursor_`, `altSavedCursor_`). 1047
    /// (`clear_on_leave`) clears the alternate screen as it leaves.
    fn swap_alt_keeping_cursor(&mut self, enter: bool, clear_on_leave: bool) {
        if enter == self.mode.contains(TermMode::ALT_SCREEN) {
            return;
        }
        if !enter && clear_on_leave {
            self.erase_alt_screen();
        }
        let cursor = self.grid.cursor.clone();
        self.swap_alt_resetting(false, false);
        let protected = self.grid.cursor.template.flags.contains(Flags::PROTECTED);
        self.grid.cursor = cursor;
        self.grid.cursor.template.flags.set(Flags::PROTECTED, protected);
        self.grid.cursor.point = Point::new(
            self.grid.cursor.point.line.min(Line(self.screen_lines() as i32 - 1)),
            self.grid.cursor.point.column.min(Column(self.columns().saturating_sub(1))),
        );
        self.grid.cursor.input_needs_wrap = false;
    }

    /// Termurion patch: iTerm2's `terminalClearScreen` on the alternate screen
    /// (`eraseScreenAndRemoveSelection`): nothing goes to history.
    fn erase_alt_screen(&mut self) {
        let abs_base_before = self.grid.dropped() as i64 + self.grid.history_size() as i64;
        self.grid.reset_region(..);
        self.alt_epoch += 1;
        self.kitty_ops.push(KittyScreenOp::EraseDisplayAll {
            alt_screen: true,
            abs_base_before,
            abs_base_after: abs_base_before,
        });
        self.selection = None;
        self.mark_fully_damaged();
    }

    /// Termurion patch: the `saved_modes` and `saved_protected_mode` slot DECSC and DECRC use:
    /// the shown screen's, or the main screen's in tmux mode (iTerm2's `savedCursor`).
    fn saved_slot(&self) -> usize {
        usize::from(!self.tmux_mode && self.mode.contains(TermMode::ALT_SCREEN))
    }

    /// Termurion patch: the saved cursor DECSC and DECRC use, kept by its screen's grid: the
    /// shown screen's, or the main screen's in tmux mode.
    fn saved_cursor_mut(&mut self) -> &mut crate::grid::Cursor<Cell> {
        if self.tmux_mode && self.mode.contains(TermMode::ALT_SCREEN) {
            &mut self.inactive_grid.saved_cursor
        } else {
            &mut self.grid.saved_cursor
        }
    }

    /// Termurion patch: the modes `DECSC` saves, as they are now.
    fn modes_to_save(&self) -> SavedModes {
        SavedModes {
            charset: self.active_charset,
            origin: self.mode.contains(TermMode::ORIGIN),
            wraparound: self.mode.contains(TermMode::LINE_WRAP),
            valid: true,
        }
    }

    fn swap_alt_resetting(&mut self, reset_alt: bool, save_primary_cursor: bool) {
        if !self.mode.contains(TermMode::ALT_SCREEN) {
            let alt_abs_base = self.inactive_grid.dropped() as i64 + self.inactive_grid.history_size() as i64;
            self.kitty_ops.push(KittyScreenOp::EnteredAlt { alt_abs_base });

            // Set alt screen cursor to the current primary screen cursor.
            self.inactive_grid.cursor = self.grid.cursor.clone();

            // Drop information about the primary screens saved cursor (Termurion patch: not for
            // DEC 47 and 1047, which leave each screen's saved cursor alone).
            if save_primary_cursor {
                self.grid.saved_cursor = self.grid.cursor.clone();
            }

            // Reset alternate screen contents (Termurion patch: not for DEC 47 and 1047).
            if reset_alt {
                self.inactive_grid.reset_region(..);
            }
            // Termurion patch: and its history, from the last time.
            self.inactive_grid.clear_history();
        } else {
            let old_primary_cols = self.inactive_grid.columns();
            // Termurion patch 35: the main screen takes the size that came while it was away.
            let primary_reflow_delta = self.resize_main_to_current();
            let primary_abs_base_after_resize = self.inactive_grid.dropped() as i64 + self.inactive_grid.history_size() as i64;
            let primary_width_changed = self.inactive_grid.columns() != old_primary_cols;
            let alt_dropped_before = self.grid.dropped();
            let alt_abs_base_before = alt_dropped_before as i64 + self.grid.history_size() as i64;
            // Termurion patch: the alternate screen's history goes above the main history.
            let mut rows = self.grid.take_history();
            // Termurion patch 36: each row says it came from the alternate screen.
            for row in &mut rows {
                row.set_alt(true);
            }
            // The newest row's continuation stayed on the alternate screen: it ends there.
            if let Some(cell) = rows.last_mut().and_then(|r| r.last_mut()) {
                cell.flags.remove(Flags::WRAPLINE);
            }
            let by = rows.len();
            if by > 0 {
                // Termurion patch: every absolute row number below the main grid's `scrolled_off`
                // named a history row, and `by` rows now sit after them.
                let below = self.inactive_grid.scrolled_off();
                match self.history_splices.last_mut() {
                    Some((b, n)) if *b == below => *n += by,
                    _ => {
                        if self.history_splices.len() >= 256 {
                            self.history_splices.remove(0);
                        }
                        self.history_splices.push((below, by));
                    },
                }
            }
            self.inactive_grid.append_history(rows);
            let primary_dropped_after = self.inactive_grid.dropped();
            self.kitty_ops.push(KittyScreenOp::ExitedAlt {
                primary_reflow_delta,
                primary_abs_base_after_resize,
                primary_dropped_after,
                alt_dropped_before,
                alt_abs_base_before,
                spliced_rows: by,
                primary_width_changed,
            });
        }

        mem::swap(&mut self.keyboard_mode_stack, &mut self.inactive_keyboard_mode_stack);
        let keyboard_mode =
            self.keyboard_mode_stack.last().copied().unwrap_or(KeyboardModes::NO_MODE).into();
        self.set_keyboard_mode(keyboard_mode, KeyboardModesApplyBehavior::Replace);

        mem::swap(&mut self.grid, &mut self.inactive_grid);
        self.mode ^= TermMode::ALT_SCREEN;
        self.alt_epoch += 1;
        self.grid
            .cursor
            .template
            .flags
            .set(Flags::PROTECTED, self.char_protected_mode != ProtectedMode::None);
        self.selection = None;
        self.mark_fully_damaged();
    }

    /// Scroll screen down.
    ///
    /// Text moves down; clear at bottom
    /// Expects origin to be in scroll range.
    #[inline]
    fn scroll_down_relative(&mut self, origin: Line, mut lines: usize) {
        trace!("Scrolling down relative: origin={origin}, lines={lines}");

        lines = cmp::min(lines, (self.scroll_region.end - self.scroll_region.start).0 as usize);
        lines = cmp::min(lines, (self.scroll_region.end - origin).0 as usize);

        let region = origin..self.scroll_region.end;

        // Scroll selection.
        // Termurion patch: a scroll down never moves history (`Grid::scroll_down` swaps only the
        // region's rows when there is any), so the selection on it stays put.
        self.selection =
            self.selection.take().and_then(|s| s.rotate_in_place(self, &region, -(lines as i32)));

        // Scroll vi mode cursor.
        let line = &mut self.vi_mode_cursor.point.line;
        if region.start <= *line && region.end > *line {
            *line = cmp::min(*line + lines, region.end - 1);
        }

        // Scroll between origin and bottom
        self.grid.scroll_down(&region, lines);
        if !self.suppress_kitty_scroll && self.kitty_watching && !self.lr_active() && lines > 0 {
            let alt_screen = self.mode.contains(TermMode::ALT_SCREEN);
            let abs_base = self.grid.dropped() as i64 + self.grid.history_size() as i64;
            let screen_lines = self.grid.screen_lines() as i32;
            let has_row_region = region.start.0 > 0 || region.end.0 < screen_lines;
            let (region_top, region_bottom) =
                (abs_base + region.start.0 as i64, abs_base + region.end.0 as i64 - 1);
            // Termurion patch: a later ED 2 in this batch reads the bottom before the app applies
            // the op, so it moves down with the region (never past its bottom).
            if !alt_screen && (region_top..=region_bottom).contains(&self.kitty_primary_bottom_abs) {
                self.kitty_primary_bottom_abs =
                    (self.kitty_primary_bottom_abs + lines as i64).min(region_bottom);
            }
            self.kitty_ops.push(KittyScreenOp::ScrollRegion {
                alt_screen,
                region_top,
                region_bottom,
                by: lines as i64,
                clips: has_row_region,
            });
        }
        self.mark_fully_damaged();
    }

    /// Scroll screen up
    ///
    /// Text moves up; clear at top
    /// Expects origin to be in scroll range.
    #[inline]
    fn scroll_up_relative(&mut self, origin: Line, mut lines: usize) {
        trace!("Scrolling up relative: origin={origin}, lines={lines}");

        lines = cmp::min(lines, (self.scroll_region.end - self.scroll_region.start).0 as usize);
        lines = cmp::min(lines, (self.scroll_region.end - origin).0 as usize);

        let region = origin..self.scroll_region.end;

        // Termurion patch: with Scrollback With Status Bar off, a region that starts at the top
        // but stops above the bottom row (an app's status line) scrolls like one below the top.
        let keep = !self.scrollback_with_region
            && region.start == 0
            && region.end < self.grid.screen_lines() as i32;

        // Scroll selection.
        // Termurion patch: `keep` scrolls in place, so the selection does too.
        self.selection = self.selection.take().and_then(|s| {
            if keep {
                s.rotate_in_place(self, &region, lines as i32)
            } else {
                s.rotate(self, &region, lines as i32)
            }
        });
        let alt_screen = self.mode.contains(TermMode::ALT_SCREEN);
        let abs_base_before = self.grid.dropped() as i64 + self.grid.history_size() as i64;
        let screen_lines = self.grid.screen_lines() as i32;
        if keep {
            self.grid.scroll_up_in_place(&region, lines);
        } else {
            self.grid.scroll_up(&region, lines);
        }
        let abs_base_after = self.grid.dropped() as i64 + self.grid.history_size() as i64;
        if !self.suppress_kitty_scroll && self.kitty_watching && !self.lr_active() && lines > 0 {
            if abs_base_after > abs_base_before {
                let delta = abs_base_after - abs_base_before;
                if region.end.0 < screen_lines {
                    self.kitty_ops.push(KittyScreenOp::ShiftEndingAtOrBelow {
                        alt_screen,
                        threshold_abs: abs_base_before + region.end.0 as i64,
                        delta,
                    });
                }
            } else {
                let has_row_region = region.start.0 > 0 || region.end.0 < screen_lines;
                self.kitty_ops.push(KittyScreenOp::ScrollRegion {
                    alt_screen,
                    region_top: abs_base_before + region.start.0 as i64,
                    region_bottom: abs_base_before + region.end.0 as i64 - 1,
                    by: -(lines as i64),
                    clips: has_row_region,
                });
            }
        }

        // Termurion patch: the scroll may have pushed the oldest history line out (a full
        // scrollback), or the alternate screen has none: visual runs and the drag anchor above
        // the buffer are dropped.
        let topmost = self.topmost_line();
        if let Some(sel) = self.selection.as_mut() {
            if !sel.drop_above(topmost) {
                self.selection = None;
            }
        }

        // Scroll vi mode cursor.
        let viewport_top = Line(-(self.grid.display_offset() as i32));
        let top = if region.start == 0 && !keep { viewport_top } else { region.start };
        let line = &mut self.vi_mode_cursor.point.line;
        if (top <= *line) && region.end > *line {
            *line = cmp::max(*line - lines, top);
        }
        self.mark_fully_damaged();
    }

    fn deccolm(&mut self)
    where
        T: EventListener,
    {
        // Setting 132 column font makes no sense, but run the other side effects.
        // Clear scrolling region.
        self.set_scrolling_region(1, None);

        // Clear grid.
        self.grid.reset_region(..);
        self.mark_fully_damaged();
    }

    #[inline]
    pub fn exit(&mut self)
    where
        T: EventListener,
    {
        self.event_proxy.send_event(Event::Exit);
    }

    /// Toggle the vi mode.
    #[inline]
    pub fn toggle_vi_mode(&mut self)
    where
        T: EventListener,
    {
        self.mode ^= TermMode::VI;

        if self.mode.contains(TermMode::VI) {
            let display_offset = self.grid.display_offset() as i32;
            if self.grid.cursor.point.line > self.bottommost_line() - display_offset {
                // Move cursor to top-left if terminal cursor is not visible.
                let point = Point::new(Line(-display_offset), Column(0));
                self.vi_mode_cursor = ViModeCursor::new(point);
            } else {
                // Reset vi mode cursor position to match primary cursor.
                self.vi_mode_cursor = ViModeCursor::new(self.grid.cursor.point);
            }
        }

        // Update UI about cursor blinking state changes.
        self.event_proxy.send_event(Event::CursorBlinkingChange);
    }

    /// Move vi mode cursor.
    #[inline]
    pub fn vi_motion(&mut self, motion: ViMotion)
    where
        T: EventListener,
    {
        // Require vi mode to be active.
        if !self.mode.contains(TermMode::VI) {
            return;
        }

        // Move cursor.
        self.vi_mode_cursor = self.vi_mode_cursor.motion(self, motion);
        self.vi_mode_recompute_selection();
    }

    /// Move vi cursor to a point in the grid.
    #[inline]
    pub fn vi_goto_point(&mut self, point: Point)
    where
        T: EventListener,
    {
        // Move viewport to make point visible.
        self.scroll_to_point(point);

        // Move vi cursor to the point.
        self.vi_mode_cursor.point = point;

        self.vi_mode_recompute_selection();
    }

    /// Update the active selection to match the vi mode cursor position.
    #[inline]
    fn vi_mode_recompute_selection(&mut self) {
        // Require vi mode to be active.
        if !self.mode.contains(TermMode::VI) {
            return;
        }

        // Update only if non-empty selection is present.
        if let Some(selection) = self.selection.as_mut().filter(|s| !s.is_empty()) {
            selection.update(self.vi_mode_cursor.point, Side::Left);
            selection.include_all();
        }
    }

    /// Scroll display to point if it is outside of viewport.
    pub fn scroll_to_point(&mut self, point: Point)
    where
        T: EventListener,
    {
        let display_offset = self.grid.display_offset() as i32;
        let screen_lines = self.grid.screen_lines() as i32;

        if point.line < -display_offset {
            let lines = point.line + display_offset;
            self.scroll_display(Scroll::Delta(-lines.0));
        } else if point.line >= (screen_lines - display_offset) {
            let lines = point.line + display_offset - screen_lines + 1i32;
            self.scroll_display(Scroll::Delta(-lines.0));
        }
    }

    /// Jump to the end of a wide cell.
    pub fn expand_wide(&self, mut point: Point, direction: Direction) -> Point {
        let flags = self.grid[point.line][point.column].flags;

        match direction {
            Direction::Right if flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) => {
                point.column = Column(1);
                point.line += 1;
            },
            Direction::Right if flags.contains(Flags::WIDE_CHAR) => {
                point.column = cmp::min(point.column + 1, self.last_column());
            },
            Direction::Left if flags.intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER) => {
                if flags.contains(Flags::WIDE_CHAR_SPACER) {
                    point.column -= 1;
                }

                let prev = point.sub(self, Boundary::Grid, 1);
                if self.grid[prev].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                    point = prev;
                }
            },
            _ => (),
        }

        point
    }

    #[inline]
    pub fn semantic_escape_chars(&self) -> &str {
        &self.config.semantic_escape_chars
    }

    #[cfg(test)]
    pub(crate) fn set_semantic_escape_chars(&mut self, semantic_escape_chars: &str) {
        self.config.semantic_escape_chars = semantic_escape_chars.into();
    }

    /// Active terminal cursor style.
    ///
    /// While vi mode is active, this will automatically return the vi mode cursor style.
    #[inline]
    pub fn cursor_style(&self) -> CursorStyle {
        let cursor_style = self.cursor_style.unwrap_or(self.config.default_cursor_style);

        if self.mode.contains(TermMode::VI) {
            self.config.vi_mode_cursor_style.unwrap_or(cursor_style)
        } else {
            cursor_style
        }
    }

    pub fn colors(&self) -> &Colors {
        &self.colors
    }

    /// Termurion patch 51: DECRQM state for a DEC private mode (shared with XTSAVE).
    fn private_mode_state(&self, mode: PrivateMode) -> ModeState {
        match mode {
            PrivateMode::Named(mode) => match mode {
                NamedPrivateMode::CursorKeys => self.mode.contains(TermMode::APP_CURSOR).into(),
                NamedPrivateMode::Origin => self.mode.contains(TermMode::ORIGIN).into(),
                NamedPrivateMode::LineWrap => self.mode.contains(TermMode::LINE_WRAP).into(),
                NamedPrivateMode::BlinkingCursor => {
                    self.cursor_style.unwrap_or(self.config.default_cursor_style).blinking.into()
                },
                NamedPrivateMode::ShowCursor => self.mode.contains(TermMode::SHOW_CURSOR).into(),
                NamedPrivateMode::ReportMouseClicks => {
                    self.mode.contains(TermMode::MOUSE_REPORT_CLICK).into()
                },
                NamedPrivateMode::ReportCellMouseMotion => {
                    self.mode.contains(TermMode::MOUSE_DRAG).into()
                },
                NamedPrivateMode::ReportAllMouseMotion => {
                    self.mode.contains(TermMode::MOUSE_MOTION).into()
                },
                // Termurion patch: a refused mode reads as reset.
                NamedPrivateMode::ReportFocusInOut => {
                    (self.focus_reporting_allowed && self.mode.contains(TermMode::FOCUS_IN_OUT))
                        .into()
                },
                NamedPrivateMode::Utf8Mouse => self.mode.contains(TermMode::UTF8_MOUSE).into(),
                NamedPrivateMode::SgrMouse => self.mode.contains(TermMode::SGR_MOUSE).into(),
                NamedPrivateMode::AlternateScroll => {
                    self.mode.contains(TermMode::ALTERNATE_SCROLL).into()
                },
                NamedPrivateMode::UrgencyHints => {
                    self.mode.contains(TermMode::URGENCY_HINTS).into()
                },
                NamedPrivateMode::SwapScreenAndSetRestoreCursor => {
                    self.mode.contains(TermMode::ALT_SCREEN).into()
                },
                NamedPrivateMode::BracketedPaste => {
                    self.mode.contains(TermMode::BRACKETED_PASTE).into()
                },
                NamedPrivateMode::SyncUpdate => ModeState::Reset,
                NamedPrivateMode::ColumnMode => ModeState::NotSupported,
            },
            // Termurion patch: DEC mode 2048 answers set or reset.
            PrivateMode::Unknown(2048) => self.resize_reports.into(),
            // Termurion patch: DEC 47 and 1047 answer whether the alternate screen shows.
            PrivateMode::Unknown(47 | 1047) => self.mode.contains(TermMode::ALT_SCREEN).into(),
            // Termurion patch: DECSET 1036 answers set or reset.
            PrivateMode::Unknown(1036) => self.mode.contains(TermMode::META_SENDS_ESCAPE).into(),
            PrivateMode::Unknown(69) => self.lr_mode.into(),
            // Termurion patch: DECSDM (DEC mode 80), reported for VT300+ as in iTerm2.
            PrivateMode::Unknown(80) => {
                if self.emulation_level >= 300 {
                    self.mode.contains(TermMode::SIXEL_DISPLAY_MODE).into()
                } else {
                    ModeState::NotSupported
                }
            },
            PrivateMode::Unknown(_) => ModeState::NotSupported,
        }
    }

    /// Termurion patch 38: left and right margins narrower than the screen are in force.
    pub fn lr_active(&self) -> bool {
        self.lr_mode && (self.lr_margin.0 > 0 || self.lr_margin.1 + 1 < self.columns())
    }

    /// Termurion patch 38: the cursor's column is between the left and right margins.
    fn cursor_in_lr(&self) -> bool {
        let col = self.grid.cursor.point.column.0;
        col >= self.lr_margin.0 && col <= self.lr_margin.1
    }

    /// Termurion patch 38: scrolls rows `origin` to the region's bottom by `lines` between the
    /// left and right margins only (up when `up`), blanking what comes in. Never touches history.
    fn scroll_lr(&mut self, origin: Line, lines: usize, up: bool) {
        let end = self.scroll_region.end;
        let rows = (end - origin).0.max(0) as usize;
        let lines = cmp::min(lines, rows);
        if lines == 0 {
            return;
        }
        let (left, right) = self.lr_margin;
        let right = cmp::min(right, self.last_column().0);
        let blank_cell = Cell::blank_from(&self.grid.cursor.template);
        let copy = |term: &mut Self, from: Line, to: Line| {
            for c in left..=right {
                let cell = term.grid[from][Column(c)].clone();
                term.grid[to][Column(c)] = cell;
            }
        };
        if up {
            for i in 0..rows - lines {
                copy(self, origin + (i + lines), origin + i);
            }
        } else {
            for i in (lines..rows).rev() {
                copy(self, origin + (i - lines), origin + i);
            }
        }
        let blank = if up { rows - lines..rows } else { 0..lines };
        for i in blank {
            for c in left..=right {
                self.grid[origin + i][Column(c)] = blank_cell.clone();
            }
        }
        self.mark_fully_damaged();
    }

    /// Termurion patch 45: 0-based inclusive bounds for rectangular operations (`DECOM` clips to
    /// the active margins; otherwise the screen).
    fn rect_bounds(&self) -> (i64, i64, i64, i64) {
        let lines = self.screen_lines() as i64;
        let cols = self.columns() as i64;
        if self.mode.contains(TermMode::ORIGIN) {
            let min_row = self.scroll_region.start.0.max(0) as i64;
            let max_row = (self.scroll_region.end.0 as i64 - 1).min(lines - 1);
            let (min_col, max_col) = if self.lr_mode {
                (self.lr_margin.0 as i64, (self.lr_margin.1 as i64).min(cols - 1))
            } else {
                (0, cols - 1)
            };
            (min_row, max_row, min_col, max_col)
        } else {
            (0, lines - 1, 0, cols - 1)
        }
    }

    /// Termurion patch 45: resolve 1-based rectangle parameters to 0-based inclusive bounds.
    pub fn resolve_rect_bounds(&self, r: Rect1) -> Option<(usize, usize, usize, usize)> {
        self.resolve_rect(r)
    }

    /// Termurion patch 45: resolve 1-based rectangle parameters to 0-based inclusive bounds.
    fn resolve_rect(&self, r: Rect1) -> Option<(usize, usize, usize, usize)> {
        self.resolve_rect_with_mode(r, false)
    }

    fn resolve_rect_with_mode(
        &self,
        r: Rect1,
        stream: bool,
    ) -> Option<(usize, usize, usize, usize)> {
        let (min_row, max_row, min_col, max_col) = self.rect_bounds();
        if min_row > max_row || min_col > max_col {
            return None;
        }
        let top1 = if r.top <= 0 { 1 } else { r.top };
        let left1 = if r.left <= 0 { 1 } else { r.left };
        let bottom1 = if r.bottom <= 0 { max_row - min_row + 1 } else { r.bottom };
        let right1 = if r.right <= 0 { max_col - min_col + 1 } else { r.right };
        if bottom1 < top1 || ((!stream || bottom1 == top1) && right1 < left1) {
            return None;
        }
        let top = min_row.saturating_add(top1 - 1);
        let left = min_col.saturating_add(left1 - 1);
        let bottom = min_row.saturating_add(bottom1 - 1);
        let right = min_col.saturating_add(right1 - 1);
        // In origin mode, clamp each corner to the margins as xterm does (iTerm2 9bb64a674).
        let (top, left, bottom, right) = if self.mode.contains(TermMode::ORIGIN) {
            (
                top.clamp(min_row, max_row),
                left.clamp(min_col, max_col),
                bottom.clamp(min_row, max_row),
                right.clamp(min_col, max_col),
            )
        } else {
            if top > max_row || bottom < min_row {
                return None;
            }
            if !stream && (left > max_col || right < min_col) {
                return None;
            }
            if stream && top == bottom && (left > max_col || right < min_col) {
                return None;
            }
            (top.max(min_row), left.max(min_col), bottom.min(max_row), right.min(max_col))
        };
        let (top, left, bottom, right) =
            (top as usize, left as usize, bottom as usize, right as usize);
        if top > bottom || ((!stream || top == bottom) && left > right) {
            return None;
        }
        Some((top, left, bottom, right))
    }

    /// Clear wide-character halves split across `[left..=right]` on `line`.
    fn clear_split_wide_edges(&mut self, line: Line, left: usize, right: usize) {
        // Check Column(0) before `clear_wide()` below removes its WIDE_CHAR flag when `left == 1`.
        if left <= 1 && self.grid[line][Column(0)].flags.contains(Flags::WIDE_CHAR) && line > self.topmost_line() {
            let last = self.last_column();
            self.grid[line - 1i32][last].flags.remove(Flags::LEADING_WIDE_CHAR_SPACER);
        }
        if self.grid[line][Column(left)].flags.contains(Flags::WIDE_CHAR_SPACER) && left > 0 {
            self.grid[line][Column(left - 1)].clear_wide();
        }
        if self.grid[line][Column(right)].flags.contains(Flags::WIDE_CHAR) && right + 1 < self.columns() {
            self.grid[line][Column(right + 1)].flags.remove(Flags::WIDE_CHAR_SPACER);
        }
    }

    /// Termurion patch: selectively erase cells in `[start..=end]` across lines, skipping
    /// `Flags::PROTECTED` cells when `honor_protected` is true. Returns whether any protected
    /// cell was encountered.
    fn selective_erase_range(
        &mut self,
        start_line: Line,
        start_col: Column,
        end_line: Line,
        end_col_incl: Column,
        honor_protected: bool,
    ) -> bool {
        let blank = Cell::blank_from(&self.grid.cursor.template);
        let cols = self.columns();
        let mut found_protected = false;
        for line_idx in start_line.0..=end_line.0 {
            let line = Line(line_idx);
            let from = if line == start_line { start_col.0 } else { 0 };
            let to = if line == end_line {
                end_col_incl.0.min(cols.saturating_sub(1))
            } else {
                cols.saturating_sub(1)
            };
            if from > to {
                continue;
            }
            self.damage.damage_line(line_idx as usize, from, to);
            let mut any_protected = false;
            for col in from..=to {
                if honor_protected && self.grid[line][Column(col)].flags.contains(Flags::PROTECTED)
                {
                    found_protected = true;
                    any_protected = true;
                    continue;
                }
                if col == from
                    && self.grid[line][Column(col)].flags.contains(Flags::WIDE_CHAR_SPACER)
                    && col > 0
                    && !(honor_protected
                        && self.grid[line][Column(col - 1)].flags.contains(Flags::PROTECTED))
                {
                    self.grid[line][Column(col - 1)].clear_wide();
                }
                if col == to
                    && self.grid[line][Column(col)].flags.contains(Flags::WIDE_CHAR)
                    && col + 1 < cols
                    && !(honor_protected
                        && self.grid[line][Column(col + 1)].flags.contains(Flags::PROTECTED))
                {
                    self.grid[line][Column(col + 1)].flags.remove(Flags::WIDE_CHAR_SPACER);
                }
                self.grid[line][Column(col)] = blank.clone();
            }
            if from == 0 && to + 1 == cols && !any_protected {
                self.grid[line].alt = false;
            }
        }
        found_protected
    }

    /// Termurion patch: shared ED / DECSED implementation.
    fn erase_in_display(&mut self, mode: ansi::ClearMode, dec: bool) {
        trace!("Clearing screen (dec={dec}): {mode:?}");
        // Termurion patch 66: ED 2, and ED 0 from home, clear the whole screen.
        let home = self.grid.cursor.point == Point::new(Line(0), Column(0)) && !self.grid.cursor.input_needs_wrap;
        let whole = !dec && (matches!(mode, ansi::ClearMode::All) || (matches!(mode, ansi::ClearMode::Below) && home));
        let tmux_screen = if whole { self.tmux_screen() } else { None };
        let blank = Cell::blank_from(&self.grid.cursor.template);
        let should_honor_protected = match self.screen_protected_mode {
            ProtectedMode::None => false,
            ProtectedMode::Iso => true,
            ProtectedMode::Dec => dec,
        };

        let screen_lines = self.screen_lines();

        match mode {
            ansi::ClearMode::Above => {
                let cursor = self.grid.cursor.point;
                let end = cmp::min(cursor.column + 1, Column(self.columns()));
                if should_honor_protected {
                    let found = self.selective_erase_range(
                        Line(0),
                        Column(0),
                        cursor.line,
                        Column(end.0.saturating_sub(1)),
                        true,
                    );
                    if !found
                        && cursor.line.0 as usize + 1 == screen_lines
                        && end.0 == self.columns()
                        && self.char_protected_mode == ProtectedMode::None
                    {
                        self.screen_protected_mode = ProtectedMode::None;
                    }
                } else {
                    // Termurion patch: every line above, the first one too when the cursor is on
                    // the second (upstream skipped it).
                    if cursor.line > 0 {
                        self.grid.reset_region(..cursor.line);
                    }

                    // Clear up to the current column in the current line.
                    for cell in &mut self.grid[cursor.line][..end] {
                        *cell = blank.clone();
                    }
                    // Termurion patch 36: a row erased whole is this screen's blank row.
                    if end.0 == self.columns() {
                        self.grid[cursor.line].alt = false;
                    }
                }

                let range = Line(0)..=cursor.line;
                self.selection = self.selection.take().filter(|s| !s.intersects_range(range));
            },
            ansi::ClearMode::Below => {
                let cursor = self.grid.cursor.point;
                // Termurion patch 50: while a wrap is pending, ED 0 leaves the cursor's row
                // alone (preserving its last column) and erases only the rows below (iTerm2 d7bb3e289).
                if self.grid.cursor.input_needs_wrap {
                    if (cursor.line.0 as usize) + 1 < screen_lines {
                        if should_honor_protected {
                            let last_line = Line(screen_lines as i32 - 1);
                            let last_col = Column(self.columns().saturating_sub(1));
                            self.selective_erase_range(
                                cursor.line + 1,
                                Column(0),
                                last_line,
                                last_col,
                                true,
                            );
                        } else {
                            self.grid.reset_region((cursor.line + 1)..);
                        }
                        let range = (cursor.line + 1)..Line(screen_lines as i32);
                        self.selection =
                            self.selection.take().filter(|s| !s.intersects_range(range));
                    }
                } else if should_honor_protected {
                    let last_line = Line(screen_lines as i32 - 1);
                    let last_col = Column(self.columns().saturating_sub(1));
                    let found = self.selective_erase_range(
                        cursor.line,
                        cursor.column,
                        last_line,
                        last_col,
                        true,
                    );
                    if !found
                        && cursor.line == Line(0)
                        && cursor.column == Column(0)
                        && self.char_protected_mode == ProtectedMode::None
                    {
                        self.screen_protected_mode = ProtectedMode::None;
                    }
                    let range = cursor.line..Line(screen_lines as i32);
                    self.selection = self.selection.take().filter(|s| !s.intersects_range(range));
                } else {
                    // Termurion patch: from the home cell of the alternate screen the screen is saved
                    // first (screen clears with CSI H CSI J; `VT100ScreenMutableState.m:1729`).
                    if cursor.line == 0
                        && cursor.column == 0
                        && self.save_screen_on_clear
                        && self.alt_scrollback
                        && self.mode.contains(TermMode::ALT_SCREEN)
                    {
                        let abs_base_before = self.grid.dropped() as i64 + self.grid.history_size() as i64;
                        self.scroll_screen_into_history();
                        let abs_base_after = self.grid.dropped() as i64 + self.grid.history_size() as i64;
                        if abs_base_after > abs_base_before {
                            self.kitty_ops.push(KittyScreenOp::EraseDisplayHomeOnAlt {
                                abs_base_before,
                                abs_base_after,
                            });
                        }
                    }
                    for cell in &mut self.grid[cursor.line][cursor.column..] {
                        *cell = blank.clone();
                    }
                    // Termurion patch 36: a row erased whole is this screen's blank row.
                    if cursor.column.0 == 0 {
                        self.grid[cursor.line].alt = false;
                    }

                    if (cursor.line.0 as usize) < screen_lines - 1 {
                        self.grid.reset_region((cursor.line + 1)..);
                    }

                    let range = cursor.line..Line(screen_lines as i32);
                    self.selection = self.selection.take().filter(|s| !s.intersects_range(range));
                }
            },
            ansi::ClearMode::All => {
                if !dec {
                    self.erases += 1;
                }
                let alt_screen = self.mode.contains(TermMode::ALT_SCREEN);
                let abs_base_before = self.grid.dropped() as i64 + self.grid.history_size() as i64;
                if should_honor_protected {
                    let last_line = Line(screen_lines as i32 - 1);
                    let last_col = Column(self.columns().saturating_sub(1));
                    let found = self.selective_erase_range(
                        Line(0),
                        Column(0),
                        last_line,
                        last_col,
                        true,
                    );
                    if !found && self.char_protected_mode == ProtectedMode::None {
                        self.screen_protected_mode = ProtectedMode::None;
                    }
                    self.kitty_ops.push(KittyScreenOp::EraseDisplayAll {
                        alt_screen,
                        abs_base_before,
                        abs_base_after: abs_base_before,
                    });
                } else if alt_screen {
                    // Termurion patch: iTerm2 always scrolls the alternate screen into its history
                    // before a full clear (`VT100ScreenMutableState.m:1712-1720`).
                    if self.alt_scrollback {
                        self.scroll_screen_into_history();
                    }
                    self.grid.reset_region(..);
                    self.alt_epoch += 1;
                    self.kitty_ops.push(KittyScreenOp::EraseDisplayAll {
                        alt_screen: true,
                        abs_base_before,
                        abs_base_after: abs_base_before,
                    });
                } else {
                    let old_offset = self.grid.display_offset();
                    let min_rows = if self.kitty_primary_bottom_abs >= abs_base_before {
                        (self.kitty_primary_bottom_abs - abs_base_before + 1).clamp(0, screen_lines as i64) as usize
                    } else {
                        0
                    };

                    self.grid.clear_viewport_min_rows(min_rows);
                    let abs_base_after = self.grid.dropped() as i64 + self.grid.history_size() as i64;
                    self.kitty_ops.push(KittyScreenOp::EraseDisplayAll {
                        alt_screen: false,
                        abs_base_before,
                        abs_base_after,
                    });

                    // Compute number of lines scrolled by clearing the viewport.
                    let lines = self.grid.display_offset().saturating_sub(old_offset);

                    self.vi_mode_cursor.point.line =
                        (self.vi_mode_cursor.point.line - lines).grid_clamp(self, Boundary::Grid);
                }

                self.selection = None;
            },
            // Termurion patch: on the alternate screen the main screen's history is cleared too,
            // as iTerm2 keeps one scrollback for both (`terminalClearScrollbackBuffer`).
            ansi::ClearMode::Saved
                if !dec
                    && (self.history_size() > 0
                        || (self.mode.contains(TermMode::ALT_SCREEN)
                            && self.inactive_grid.history_size() > 0)) =>
            {
                self.erases += 1;
                let alt_screen = self.mode.contains(TermMode::ALT_SCREEN);
                let history_before = self.grid.history_size() as i64;
                if history_before > 0 {
                    let abs_base_before = self.grid.dropped() as i64 + history_before;
                    self.grid.clear_history();
                    self.kitty_ops.push(KittyScreenOp::ClearSaved {
                        alt_screen,
                        abs_base_before,
                        history_before,
                    });
                }
                let main_before = self.inactive_grid.history_size() as i64;
                if alt_screen && main_before > 0 {
                    let abs_base_before = self.inactive_grid.dropped() as i64 + main_before;
                    self.inactive_grid.clear_history();
                    self.kitty_ops.push(KittyScreenOp::ClearSaved {
                        alt_screen: false,
                        abs_base_before,
                        history_before: main_before,
                    });
                }
                self.history_clears += 1;

                self.vi_mode_cursor.point.line =
                    self.vi_mode_cursor.point.line.grid_clamp(self, Boundary::Cursor);

                self.selection = self.selection.take().filter(|s| !s.intersects_range(..Line(0)));
            },
            // We have no history to clear.
            ansi::ClearMode::Saved if !dec => self.erases += 1,
            ansi::ClearMode::Saved => {},
        }
        self.note_tmux_clear(tmux_screen);
        if self.tmux_counts.is_some() && !dec && matches!(mode, ansi::ClearMode::Saved) {
            self.tmux_clears.push(TmuxClear::History { top: self.primary_grid().scrolled_off() });
        }

        self.mark_fully_damaged();
    }

    /// Termurion patch 66: for a tmux pane about to clear its main screen, the rows scrolled
    /// off so far and whether tmux counts anything on it.
    fn tmux_screen(&self) -> Option<(u64, bool)> {
        let counts = self.tmux_counts?;
        if self.mode.contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let written = (0..self.screen_lines()).any(|l| (0..self.columns()).any(|c| counts(&self.grid[Line(l as i32)][Column(c)])));
        Some((self.grid.scrolled_off(), written))
    }

    fn note_tmux_clear(&mut self, before: Option<(u64, bool)>) {
        if let Some((before, written)) = before {
            self.tmux_clears.push(TmuxClear::Screen { before, after: self.grid.scrolled_off(), written });
        }
    }

    /// Termurion patch: shared EL / DECSEL implementation.
    fn erase_in_line(&mut self, mode: ansi::LineClearMode, dec: bool) {
        trace!("Clearing line (dec={dec}): {mode:?}");

        let should_honor_protected = match self.screen_protected_mode {
            ProtectedMode::None => false,
            ProtectedMode::Iso => true,
            ProtectedMode::Dec => dec,
        };
        let blank = Cell::blank_from(&self.grid.cursor.template);
        let cursor = &self.grid.cursor;
        let point = cursor.point;

        let (left, right) = match mode {
            ansi::LineClearMode::Right if cursor.input_needs_wrap => {
                // While a wrap is pending at a right margin left of the screen edge, EL 0 /
                // DECSEL 0 keeps the margin column and erases past it (iTerm2 876219284).
                let next = point.column + 1;
                if next.0 >= self.columns() {
                    return;
                }
                (next, Column(self.columns()))
            },
            ansi::LineClearMode::Right => (point.column, Column(self.columns())),
            ansi::LineClearMode::Left => (Column(0), point.column + 1),
            ansi::LineClearMode::All => (Column(0), Column(self.columns())),
        };

        if should_honor_protected {
            if left < right {
                self.selective_erase_range(point.line, left, point.line, Column(right.0 - 1), true);
            }
        } else {
            self.damage.damage_line(point.line.0 as usize, left.0, right.0 - 1);

            let whole = left.0 == 0 && right.0 == self.columns();
            let row = &mut self.grid[point.line];
            for cell in &mut row[left..right] {
                *cell = blank.clone();
            }
            // Termurion patch 36: a row erased whole is this screen's blank row.
            if whole {
                row.alt = false;
            }
        }

        let range = self.grid.cursor.point.line..=self.grid.cursor.point.line;
        self.selection = self.selection.take().filter(|s| !s.intersects_range(range));
    }

    #[inline]
    fn finish_rect_mutation(&mut self, top: usize, left: usize, bottom: usize, right: usize) {
        for row in top..=bottom {
            self.damage.damage_line(row, left, right);
        }
        let range = Line(top as i32)..=Line(bottom as i32);
        self.selection = self.selection.take().filter(|s| !s.intersects_range(range));
    }

    /// Walk the resolved DECCARA/DECRARA range in a single pass, respecting DECSACE stream vs
    /// rectangle mode and leaving unoccupied cells alone in stream mode (iTerm2 f7b26c134).
    fn walk_rect_attrs(&mut self, r: Rect1, mut apply: impl FnMut(&mut Cell)) {
        let stream = self.attr_stream_mode;
        let Some((top, left, bottom, right)) = self.resolve_rect_with_mode(r, stream) else {
            return;
        };
        let (_, _, min_col, max_col) = self.rect_bounds();
        let min_col = min_col as usize;
        let max_col = max_col as usize;
        self.rect_attr_walks = self.rect_attr_walks.wrapping_add(1);
        for row_idx in top..=bottom {
            let (row_left, row_right) = if stream {
                (
                    if row_idx == top { left } else { min_col },
                    if row_idx == bottom { right } else { max_col },
                )
            } else {
                (left, right)
            };
            if row_left > row_right {
                continue;
            }
            let line = Line(row_idx as i32);
            self.damage.damage_line(row_idx, row_left, row_right);
            for cell in &mut self.grid[line][Column(row_left)..Column(row_right + 1)] {
                if stream && cell.is_unoccupied() {
                    continue;
                }
                apply(cell);
            }
        }
    }

    /// Insert a linebreak at the current cursor position.
    #[inline]
    fn wrapline(&mut self)
    where
        T: EventListener,
    {
        if !self.mode.contains(TermMode::LINE_WRAP) {
            return;
        }

        self.wrapline_always();
    }

    /// Termurion patch: the wrap itself, whatever DECAWM says (a tab with `tabs_wrap` wraps even
    /// with auto-wrap off, iTerm2 `MS:2814-2817`).
    fn wrapline_always(&mut self)
    where
        T: EventListener,
    {
        trace!("Wrapping input");

        if !self.lr_active() {
            self.grid.cursor_cell().flags.insert(Flags::WRAPLINE);
        }
        // Termurion patch 38 & iTerm2 876219284: with left/right margins, any wrap goes to the left margin.
        let left = if self.lr_active() { self.lr_margin.0 } else { 0 };

        if self.grid.cursor.point.line + 1 >= self.scroll_region.end {
            self.linefeed();
        } else {
            self.damage_cursor();
            self.grid.cursor.point.line += 1;
        }

        self.grid.cursor.point.column = Column(left);
        self.grid.cursor.input_needs_wrap = false;
        self.damage_cursor();
    }

    /// Termurion patch: update per-row bidi metadata when a character or combining mark is written.
    #[inline(always)]
    fn apply_bidi_write(&mut self, line: Line, c: char) {
        if self.bidi_explicit {
            self.grid[line].rtl = false;
            self.grid[line].bidi_dir = 0;
        } else if self.is_rtl.is_some_and(|f| f(c)) {
            self.grid[line].rtl = true;
            self.grid[line].bidi_dir = self.bidi_dir;
        }
    }

    /// Write `c` to the cell at the cursor position.
    #[inline(always)]
    fn write_at_cursor(&mut self, c: char) {
        let c = self.grid.cursor.charsets[self.active_charset].map(c);
        let fg = self.grid.cursor.template.fg;
        let bg = self.grid.cursor.template.bg;
        let flags = self.grid.cursor.template.flags;
        let extra = self.grid.cursor.template.extra.clone();

        // Termurion patch: the row remembers when it was last written.
        let line = self.grid.cursor.point.line;
        self.grid[line].time = self.stamp;
        // Termurion patch 36: a row written now is this screen's, whatever it held before.
        self.grid[line].alt = false;
        self.apply_bidi_write(line, c);
        if self.block != 0 {
            self.grid[line].block = self.block;
        }

        // Clear all related cells when overwriting a fullwidth cell.
        if self.grid.cursor_cell().flags.intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER) {
            self.clear_wide_for_write();
        }

        let cursor_cell = self.grid.cursor_cell();
        cursor_cell.c = c;
        cursor_cell.fg = fg;
        cursor_cell.bg = bg;
        cursor_cell.flags = flags | Flags::OCCUPIED;
        cursor_cell.extra = extra;
    }

    /// Removes the wide character the cell at the cursor is half of, before it is written over.
    /// Termurion patch 42: out of `write_at_cursor`, so `input_ascii` uses it too.
    fn clear_wide_for_write(&mut self) {
        // Remove wide char and spacer.
        let wide = self.grid.cursor_cell().flags.contains(Flags::WIDE_CHAR);
        let point = self.grid.cursor.point;
        if wide && point.column < self.last_column() {
            self.grid[point.line][point.column + 1].flags.remove(Flags::WIDE_CHAR_SPACER);
        } else if point.column > 0 {
            self.grid[point.line][point.column - 1].clear_wide();
        }

        // Remove leading spacers.
        if point.column <= 1 && point.line != self.topmost_line() {
            let column = self.last_column();
            self.grid[point.line - 1i32][column].flags.remove(Flags::LEADING_WIDE_CHAR_SPACER);
        }
    }

    /// Termurion patch: the column of the cell just before the cursor (the first half when that is
    /// a wide character), None when the cursor sits at the left edge with nothing pending.
    fn previous_cell_column(&self) -> Option<Column> {
        let point = self.grid.cursor.point;
        let mut column = point.column.0;
        if !self.grid.cursor.input_needs_wrap {
            column = column.checked_sub(1)?;
        }
        if self.grid[point.line][Column(column)].flags.contains(Flags::WIDE_CHAR_SPACER) {
            column = column.checked_sub(1)?;
        }
        Some(Column(column))
    }

    /// Termurion patch: with insert mode on, shifts the cells from the cursor right by `width`.
    fn insert_shift(&mut self, width: usize) {
        let columns = self.columns();
        if self.mode.contains(TermMode::INSERT) && self.grid.cursor.point.column + width < columns {
            let line = self.grid.cursor.point.line;
            let col = self.grid.cursor.point.column;
            let row = &mut self.grid[line][..];
            for col in (col.0..(columns - width)).rev() {
                row.swap(col + width, col);
            }
        }
    }

    /// Termurion patch: makes the narrow cell before the cursor two cells wide, as writing a wide
    /// character there would: its spacer is written and the cursor moves one more column. A
    /// cell in the last column moves to the next row first when line wrap is on, and stays
    /// narrow when it is off.
    fn widen_previous(&mut self)
    where
        T: EventListener,
    {
        let columns = if self.lr_active() && self.grid.cursor.point.column.0 <= self.lr_margin.1 {
            self.lr_margin.1 + 1
        } else {
            self.columns()
        };
        if columns < 2 {
            return;
        }
        let Some(base) = self.previous_cell_column() else { return };
        let line = self.grid.cursor.point.line;
        let flags = self.grid[line][base].flags;
        if flags.intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            return;
        }

        let in_place = !self.grid.cursor.input_needs_wrap;
        if !in_place {
            // The base sits in the last column: it goes to the next row as a wide character.
            if !self.mode.contains(TermMode::LINE_WRAP) {
                return;
            }
            let old = self.grid[line][base].clone();
            self.grid.cursor.input_needs_wrap = false;
            self.grid.cursor.template.flags.insert(Flags::LEADING_WIDE_CHAR_SPACER);
            self.write_at_cursor(' ');
            self.grid.cursor.template.flags.remove(Flags::LEADING_WIDE_CHAR_SPACER);
            self.wrapline();
            self.insert_shift(2);
            self.grid.cursor.template.flags.insert(Flags::WIDE_CHAR);
            self.write_at_cursor(old.c);
            self.grid.cursor.template.flags.remove(Flags::WIDE_CHAR);
            let cell = self.grid.cursor_cell();
            cell.fg = old.fg;
            cell.bg = old.bg;
            cell.flags = (old.flags - Flags::WRAPLINE) | Flags::WIDE_CHAR;
            cell.extra = old.extra.clone();
        } else {
            self.insert_shift(1);
        }

        if !in_place {
            self.grid.cursor.point.column += 1;
        }
        self.grid.cursor.template.flags.insert(Flags::WIDE_CHAR_SPACER);
        self.write_at_cursor(' ');
        self.grid.cursor.template.flags.remove(Flags::WIDE_CHAR_SPACER);
        if in_place {
            // After the spacer: writing it clears whatever wide character it landed on.
            self.grid[line][base].flags.insert(Flags::WIDE_CHAR);
        }
        if self.grid.cursor.point.column + 1 < columns {
            self.grid.cursor.point.column += 1;
        } else {
            self.grid.cursor.input_needs_wrap = true;
        }
    }

    #[inline]
    fn damage_cursor(&mut self) {
        // The normal cursor coordinates are always in viewport.
        let point =
            Point::new(self.grid.cursor.point.line.0 as usize, self.grid.cursor.point.column);
        self.damage.damage_point(point);
    }

    #[inline]
    fn set_keyboard_mode(&mut self, mode: TermMode, apply: KeyboardModesApplyBehavior) {
        let active_mode = self.mode & TermMode::KITTY_KEYBOARD_PROTOCOL;
        self.mode &= !TermMode::KITTY_KEYBOARD_PROTOCOL;
        let new_mode = match apply {
            KeyboardModesApplyBehavior::Replace => mode,
            KeyboardModesApplyBehavior::Union => active_mode.union(mode),
            KeyboardModesApplyBehavior::Difference => active_mode.difference(mode),
        };
        trace!("Setting keyboard mode to {new_mode:?}");
        self.mode |= new_mode;
    }
}

impl<T> Dimensions for Term<T> {
    #[inline]
    fn columns(&self) -> usize {
        self.grid.columns()
    }

    #[inline]
    fn screen_lines(&self) -> usize {
        self.grid.screen_lines()
    }

    #[inline]
    fn total_lines(&self) -> usize {
        self.grid.total_lines()
    }
}

impl<T: EventListener> Handler for Term<T> {
    /// A character to be displayed.
    #[inline(never)]
    fn input(&mut self, c: char) {
        // Number of cells the char will occupy.
        // Termurion patch: a width rule measures it (iTerm2's tables, U+200B, ambiguous width).
        let rule = self.width_rule;
        // Termurion patch 42: printable ASCII is one cell under every rule, and never a regional
        // indicator or a pictograph.
        let ascii = self.fast_ascii && (' '..='~').contains(&c);
        let width = match rule {
            _ if ascii => Some(1),
            Some(rule) => (rule.width)(c, &rule),
            None => c.width(),
        };
        let width = match width {
            Some(width) => width,
            None => return,
        };
        // Termurion patch: one more character written.
        self.printed = self.printed.wrapping_add(1);

        // Termurion patch: the second regional indicator of a flag joins the first one's cell,
        // and the pair is always two cells (iTerm2 `StringToScreenChars`).
        if !ascii && rule.is_some() && is_regional_indicator(c) {
            if let Some(column) = self.previous_cell_column() {
                let line = self.grid.cursor.point.line;
                let cell = &self.grid[line][column];
                if is_regional_indicator(cell.c) && cell.zerowidth().is_none_or(|z| z.is_empty()) {
                    let wide = cell.flags.contains(Flags::WIDE_CHAR);
                    self.grid[line][column].push_zerowidth(c);
                    self.apply_bidi_write(line, c);
                    if !wide {
                        self.widen_previous();
                    }
                    return;
                }
            }
        }

        // Termurion patch: an emoji skin tone modifier (U+1F3FB..U+1F3FF) after an
        // Emoji_Modifier_Base (optionally separated by a single U+FE0F) joins that cell as one
        // two-column glyph (iTerm2 ec087cf9b, issue 13079). After anything else it keeps its own
        // cell. A pictograph after a ZWJ joins the cell before it (grapheme clusters).
        if let Some(rule) = rule.filter(|_| !ascii) {
            if (rule.is_modifier)(c) {
                if let Some(column) = self.previous_cell_column() {
                    let line = self.grid.cursor.point.line;
                    let cell = &self.grid[line][column];
                    let z = cell.zerowidth().unwrap_or(&[]);
                    let preceding = match z {
                        [] => Some(cell.c),
                        ['\u{FE0F}'] => Some(cell.c),
                        [.., prev, '\u{FE0F}'] => Some(*prev),
                        [.., last] => Some(*last),
                    };
                    if preceding.is_some_and(rule.is_modifier_base) {
                        let wide = cell.flags.contains(Flags::WIDE_CHAR);
                        self.grid[line][column].push_zerowidth(c);
                        self.apply_bidi_write(line, c);
                        if !wide {
                            self.widen_previous();
                        }
                        return;
                    }
                }
            }
            if (rule.is_pictograph)(c) {
                if let Some(column) = self.previous_cell_column() {
                    let line = self.grid.cursor.point.line;
                    let cell = &self.grid[line][column];
                    let joins = cell.zerowidth().is_some_and(|z| z.last() == Some(&'\u{200D}'));
                    if joins && ((rule.is_pictograph)(cell.c) || (rule.is_modifier)(cell.c)) {
                        self.grid[line][column].push_zerowidth(c);
                        self.apply_bidi_write(line, c);
                        return;
                    }
                }
            }
        }

        // Handle zero-width characters.
        if width == 0 {
            // Get previous column.
            let mut column = self.grid.cursor.point.column;
            if !self.grid.cursor.input_needs_wrap {
                column.0 = column.saturating_sub(1);
            }

            // Put zerowidth characters over first fullwidth character cell.
            let line = self.grid.cursor.point.line;
            if self.grid[line][column].flags.contains(Flags::WIDE_CHAR_SPACER) {
                column.0 = column.saturating_sub(1);
            }

            self.grid[line][column].push_zerowidth(c);
            self.apply_bidi_write(line, c);

            // Termurion patch: VS16 after a narrow emoji base widens it (iTerm2's Vs16Supported and
            // Vs16SupportedInPrimaryScreen; the primary-screen rule reads the screen itself).
            if c == '\u{FE0F}' {
                if let Some(rule) = rule {
                    let alt = self.mode.contains(TermMode::ALT_SCREEN);
                    if rule.vs16 || (rule.vs16_primary && !alt) {
                        if let Some(column) = self.previous_cell_column() {
                            let cell = &self.grid[line][column];
                            if !cell.flags.contains(Flags::WIDE_CHAR) && (rule.accepts_vs16)(cell.c) {
                                self.widen_previous();
                            }
                        }
                    }
                }
            }
            return;
        }

        // Move cursor to next line.
        if self.grid.cursor.input_needs_wrap {
            self.wrapline();
        }

        // If in insert mode, first shift cells to the right.
        // Termurion patch 38 & iTerm2 876219284: left of or inside L/R margins wraps at right margin.
        let columns = if self.lr_active() && self.grid.cursor.point.column.0 <= self.lr_margin.1 {
            self.lr_margin.1 + 1
        } else {
            self.columns()
        };
        if self.mode.contains(TermMode::INSERT) && self.grid.cursor.point.column + width < columns {
            let line = self.grid.cursor.point.line;
            let col = self.grid.cursor.point.column;
            let row = &mut self.grid[line][..];

            for col in (col.0..(columns - width)).rev() {
                row.swap(col + width, col);
            }
        }

        // Termurion: the first character after a keystroke marks where its echo landed.
        if self.echo_armed {
            self.echo_armed = false;
            self.echo_point = Some(self.grid.cursor.point);
        }
        if let Some((top, bottom, left, right)) = self.print_watch {
            let p = self.grid.cursor.point;
            if (top..=bottom).contains(&p.line.0) && (left..=right).contains(&p.column.0) {
                self.watch_hit = true;
            }
        }

        if width == 1 {
            self.write_at_cursor(c);
        } else {
            if self.grid.cursor.point.column + 1 >= columns {
                if self.mode.contains(TermMode::LINE_WRAP) {
                    // Insert placeholder before wide char if glyph does not fit in this row.
                    self.grid.cursor.template.flags.insert(Flags::LEADING_WIDE_CHAR_SPACER);
                    self.write_at_cursor(' ');
                    self.grid.cursor.template.flags.remove(Flags::LEADING_WIDE_CHAR_SPACER);
                    self.wrapline();
                } else {
                    // Prevent out of bounds crash when linewrapping is disabled.
                    self.grid.cursor.input_needs_wrap = true;
                    return;
                }
            }

            // Write full width glyph to current cursor cell.
            self.grid.cursor.template.flags.insert(Flags::WIDE_CHAR);
            self.write_at_cursor(c);
            self.grid.cursor.template.flags.remove(Flags::WIDE_CHAR);

            // Write spacer to cell following the wide glyph.
            self.grid.cursor.point.column += 1;
            self.grid.cursor.template.flags.insert(Flags::WIDE_CHAR_SPACER);
            self.write_at_cursor(' ');
            self.grid.cursor.template.flags.remove(Flags::WIDE_CHAR_SPACER);
        }

        if self.grid.cursor.point.column + 1 < columns {
            self.grid.cursor.point.column += 1;
        } else {
            self.grid.cursor.input_needs_wrap = true;
        }
    }

    /// Termurion patch 42: a run of printable ASCII, written a row segment at a time. Exactly what
    /// `input` for each character does; the cases it does not cover go through `input`.
    #[inline(never)]
    fn input_ascii(&mut self, run: &str) {
        let columns = self.columns();
        if !self.fast_ascii
            || self.mode.contains(TermMode::INSERT)
            || !self.mode.contains(TermMode::LINE_WRAP)
            || self.lr_active()
            || self.grid.cursor.point.column.0 >= columns
        {
            for c in run.chars() {
                self.input(c);
            }
            return;
        }

        let charset = self.grid.cursor.charsets[self.active_charset];
        let mut rest = run.as_bytes();
        while !rest.is_empty() {
            if self.grid.cursor.input_needs_wrap {
                self.wrapline_always();
            }
            let line = self.grid.cursor.point.line;
            let col = self.grid.cursor.point.column.0;
            let n = rest.len().min(columns - col);
            let (segment, after) = rest.split_at(n);
            rest = after;

            // Termurion patch 39, as `input` does per character: the echo lands on the first
            // cell, and the watch is hit when any of the segment's cells is inside it.
            if self.echo_armed {
                self.echo_armed = false;
                self.echo_point = Some(self.grid.cursor.point);
            }
            if let Some((top, bottom, left, right)) = self.print_watch {
                if (top..=bottom).contains(&line.0) && left <= right && col <= right && col + n > left {
                    self.watch_hit = true;
                }
            }
            self.ascii_bulk = self.ascii_bulk.wrapping_add(n as u64);

            // Termurion patch: the row remembers when it was last written (as `write_at_cursor`).
            let row = &mut self.grid[line];
            row.time = self.stamp;
            row.alt = false;
            if self.bidi_explicit {
                row.rtl = false;
                row.bidi_dir = 0;
            }
            if self.block != 0 {
                row.block = self.block;
            }

            let template = &self.grid.cursor.template;
            let (fg, bg, flags, extra) =
                (template.fg, template.bg, template.flags | Flags::OCCUPIED, template.extra.clone());
            let wide = Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER;
            let any_wide = self.grid[line][Column(col)..Column(col + n)].iter().any(|cell| cell.flags.intersects(wide));
            if any_wide {
                // Rare: a wide character is written over, its other half is cleared cell by cell.
                for (k, b) in segment.iter().enumerate() {
                    let column = Column(col + k);
                    if self.grid[line][column].flags.intersects(wide) {
                        self.grid.cursor.point.column = column;
                        self.clear_wide_for_write();
                    }
                    let cell = &mut self.grid[line][column];
                    cell.c = charset.map(*b as char);
                    cell.fg = fg;
                    cell.bg = bg;
                    cell.flags = flags;
                    cell.extra = extra.clone();
                }
            } else {
                let cells = &mut self.grid[line][Column(col)..Column(col + n)];
                for (cell, b) in cells.iter_mut().zip(segment) {
                    cell.c = charset.map(*b as char);
                    cell.fg = fg;
                    cell.bg = bg;
                    cell.flags = flags;
                    cell.extra = extra.clone();
                }
            }

            self.printed = self.printed.wrapping_add(n as u64);
            if col + n < columns {
                self.grid.cursor.point.column = Column(col + n);
            } else {
                self.grid.cursor.point.column = Column(columns - 1);
                self.grid.cursor.input_needs_wrap = true;
            }
        }
    }

    #[inline]
    fn decaln(&mut self) {
        trace!("Decalnning");

        for line in (0..self.screen_lines()).map(Line::from) {
            for column in 0..self.columns() {
                let cell = &mut self.grid[line][Column(column)];
                *cell = Cell::default();
                cell.c = 'E';
                cell.flags = Flags::OCCUPIED;
            }
        }

        self.mark_fully_damaged();
    }

    #[inline]
    fn goto(&mut self, line: i32, col: usize) {
        let line = Line(line);
        let col = Column(col);

        trace!("Going to: line={line}, col={col}");
        let (y_offset, max_y) = if self.mode.contains(TermMode::ORIGIN) {
            (self.scroll_region.start, self.scroll_region.end - 1)
        } else {
            (Line(0), self.bottommost_line())
        };

        // Termurion patch 38: origin mode counts columns from the left margin, up to the right one.
        let (x_offset, max_x) = if self.mode.contains(TermMode::ORIGIN) && self.lr_mode {
            (self.lr_margin.0, Column(self.lr_margin.1))
        } else {
            (0, self.last_column())
        };

        self.damage_cursor();
        self.grid.cursor.point.line = cmp::max(cmp::min(line + y_offset, max_y), Line(0));
        self.grid.cursor.point.column = cmp::min(col + x_offset, max_x);
        self.damage_cursor();
        self.grid.cursor.input_needs_wrap = false;
    }

    #[inline]
    fn goto_line(&mut self, line: i32) {
        trace!("Going to line: {line}");
        // Termurion patch 38: the column stays where it is, whatever origin mode adds.
        let col = self.grid.cursor.point.column;
        self.goto(line, 0);
        self.grid.cursor.point.column = col;
    }

    #[inline]
    fn goto_col(&mut self, col: usize) {
        trace!("Going to column: {col}");
        self.goto(self.grid.cursor.point.line.0, col)
    }

    #[inline]
    fn insert_blank(&mut self, count: usize) {
        // Termurion patch 38: outside the left and right margins ICH does nothing.
        if self.lr_active() && !self.cursor_in_lr() {
            return;
        }
        // Termurion patch 45: ICH right after printing in the last column cancels pending wrap
        // and acts on the last column, matching xterm (iTerm2 86296f248).
        self.grid.cursor.input_needs_wrap = false;

        let blank = Cell::blank_from(&self.grid.cursor.template);

        // Termurion patch 38: inside the left and right margins the line ends at the right margin.
        let columns = if self.lr_active() && self.cursor_in_lr() { self.lr_margin.1 + 1 } else { self.columns() };
        let cursor = &self.grid.cursor;

        // Ensure inserting within terminal bounds
        let count = cmp::min(count, columns - cursor.point.column.0);

        let source = cursor.point.column;
        let destination = cursor.point.column.0 + count;
        let num_cells = columns - destination;

        let line = cursor.point.line;
        self.damage.damage_line(line.0 as usize, 0, self.columns() - 1);

        let row = &mut self.grid[line][..];

        for offset in (0..num_cells).rev() {
            row.swap(destination + offset, source.0 + offset);
        }

        // Cells were just moved out toward the end of the line;
        // fill in between source and dest with blanks.
        for cell in &mut row[source.0..destination] {
            *cell = blank.clone();
        }
    }

    #[inline]
    fn move_up(&mut self, lines: usize) {
        trace!("Moving up: {lines}");

        let line = self.grid.cursor.point.line - lines;
        let column = self.grid.cursor.point.column;
        self.goto(line.0, column.0)
    }

    #[inline]
    fn move_down(&mut self, lines: usize) {
        trace!("Moving down: {lines}");

        let line = self.grid.cursor.point.line + lines;
        let column = self.grid.cursor.point.column;
        self.goto(line.0, column.0)
    }

    #[inline]
    fn move_forward(&mut self, cols: usize) {
        trace!("Moving forward: {cols}");
        self.grid.cursor.input_needs_wrap = false;
        let max_col = if self.lr_active() && self.grid.cursor.point.column.0 <= self.lr_margin.1 {
            Column(self.lr_margin.1)
        } else {
            self.last_column()
        };
        let last_column = cmp::min(self.grid.cursor.point.column + cols, max_col);

        let cursor_line = self.grid.cursor.point.line.0 as usize;
        self.damage.damage_line(cursor_line, self.grid.cursor.point.column.0, last_column.0);

        self.grid.cursor.point.column = last_column;
    }

    #[inline]
    fn move_backward(&mut self, cols: usize) {
        trace!("Moving backward: {cols}");
        let start_col = self.grid.cursor.point.column.0;
        // One step back cancels a pending wrap and stays on that column (iTerm2 876219284).
        let steps = if self.grid.cursor.input_needs_wrap {
            cols.saturating_sub(1)
        } else {
            cols
        };
        let min_col = if self.lr_active() && start_col >= self.lr_margin.0 {
            self.lr_margin.0
        } else {
            0
        };
        let column = start_col.saturating_sub(steps).max(min_col);

        let cursor_line = self.grid.cursor.point.line.0 as usize;
        self.damage.damage_line(cursor_line, column, start_col);

        self.grid.cursor.point.column = Column(column);
        self.grid.cursor.input_needs_wrap = false;
    }

    #[inline]
    fn identify_terminal(&mut self, intermediate: Option<char>) {
        // Termurion patch: iTerm2's answers for each emulation level (VT100 to VT500).
        let level = self.emulation_level;
        let text = match intermediate {
            None => String::from(match level {
                ..=100 => "\x1b[?1;2c",
                101..=300 => "\x1b[?62;1;2;4;6;22;28c",
                _ if self.da1_clipboard => "\x1b[?64;1;2;4;6;17;18;21;22;52c",
                _ => "\x1b[?64;1;2;4;6;17;18;21;22c",
            }),
            Some('>') => {
                let vt = match level {
                    ..=100 => 0,
                    101..=200 => 1,
                    201..=300 => 32,
                    301..=400 => 41,
                    _ => 64,
                };
                // Termurion patch: the version is iTerm2's xtermVersion.
                format!("\x1b[>{vt};{};0c", self.xterm_version)
            },
            Some('=') if level >= 400 => String::from("\x1bP!|6954726D\x1b\\"),
            _ => return,
        };
        self.event_proxy.send_event(Event::PtyWrite(text));
    }

    #[inline]
    fn report_keyboard_mode(&mut self) {
        if !self.config.kitty_keyboard {
            return;
        }

        trace!("Reporting active keyboard mode");
        let current_mode =
            self.keyboard_mode_stack.last().unwrap_or(&KeyboardModes::NO_MODE).bits();
        let text = format!("\x1b[?{current_mode}u");
        self.event_proxy.send_event(Event::PtyWrite(text));
    }

    #[inline]
    fn push_keyboard_mode(&mut self, mode: KeyboardModes) {
        if !self.config.kitty_keyboard {
            return;
        }

        trace!("Pushing `{mode:?}` keyboard mode into the stack");

        if self.keyboard_mode_stack.len() >= KEYBOARD_MODE_STACK_MAX_DEPTH {
            // Termurion: upstream removed from the title stack here (a panic when it is empty).
            let removed = self.keyboard_mode_stack.remove(0);
            trace!(
                "Removing '{removed:?}' from bottom of keyboard mode stack that exceeds its \
                 maximum depth"
            );
        }

        self.keyboard_mode_stack.push(mode);
        self.set_keyboard_mode(mode.into(), KeyboardModesApplyBehavior::Replace);
    }

    #[inline]
    fn pop_keyboard_modes(&mut self, to_pop: u16) {
        if !self.config.kitty_keyboard {
            return;
        }

        trace!("Attempting to pop {to_pop} keyboard modes from the stack");
        let new_len = self.keyboard_mode_stack.len().saturating_sub(to_pop as usize);
        self.keyboard_mode_stack.truncate(new_len);

        // Reload active mode.
        let mode = self.keyboard_mode_stack.last().copied().unwrap_or(KeyboardModes::NO_MODE);
        self.set_keyboard_mode(mode.into(), KeyboardModesApplyBehavior::Replace);
    }

    #[inline]
    fn set_keyboard_mode(&mut self, mode: KeyboardModes, apply: KeyboardModesApplyBehavior) {
        if matches!(apply, KeyboardModesApplyBehavior::Replace) {
            self.kitty_whole_replaces = self.kitty_whole_replaces.wrapping_add(1);
        }
        if !self.config.kitty_keyboard {
            return;
        }

        self.set_keyboard_mode(mode.into(), apply);
    }

    #[inline]
    fn set_modify_other_keys(&mut self, mode: ModifyOtherKeys) {
        if !self.config.kitty_keyboard {
            return;
        }
        self.modify_other_keys = match mode {
            ModifyOtherKeys::Reset => 0,
            ModifyOtherKeys::EnableExceptWellDefined => 1,
            ModifyOtherKeys::EnableAll => 2,
        };
    }

    #[inline]
    fn report_modify_other_keys(&mut self) {
        let text = format!("\x1b[>4;{}m", self.modify_other_keys);
        self.event_proxy.send_event(Event::PtyWrite(text));
    }

    #[inline]
    fn device_status(&mut self, arg: usize) {
        trace!("Reporting device status: {arg}");
        match arg {
            5 => {
                let text = String::from("\x1b[0n");
                self.event_proxy.send_event(Event::PtyWrite(text));
            },
            6 => {
                let pos = self.grid.cursor.point;
                let text = format!("\x1b[{};{}R", pos.line + 1, pos.column + 1);
                self.event_proxy.send_event(Event::PtyWrite(text));
            },
            _ => debug!("unknown device status query: {arg}"),
        };
    }

    #[inline]
    fn move_down_and_cr(&mut self, lines: usize) {
        trace!("Moving down and cr: {lines}");

        let line = self.grid.cursor.point.line + lines;
        self.goto(line.0, 0)
    }

    #[inline]
    fn move_up_and_cr(&mut self, lines: usize) {
        trace!("Moving up and cr: {lines}");

        let line = self.grid.cursor.point.line - lines;
        self.goto(line.0, 0)
    }

    /// Insert tab at cursor position.
    #[inline]
    fn put_tab(&mut self, mut count: u16) {
        // Termurion patch: a tab in the pending-wrap state does nothing (iTerm2: the next stop is
        // not past the cursor, and `tabsWrapAround` is off by default).
        if self.grid.cursor.input_needs_wrap && !self.tabs_wrap {
            return;
        }

        while self.grid.cursor.point.column < self.columns() && count != 0 {
            count -= 1;

            // Termurion patch: with `tabs_wrap`, a tab where the cursor cannot advance wraps the
            // line (soft, with auto-wrap on or off) and goes to the first stop after column 0 (iTerm2 `appendTabAtCursor`).
            if self.tabs_wrap
                && (self.grid.cursor.input_needs_wrap
                    || (self.grid.cursor.point.column + 1) == self.columns())
            {
                self.wrapline_always();
            } else if self.grid.cursor.input_needs_wrap {
                return;
            }

            let c = self.grid.cursor.charsets[self.active_charset].map('\t');
            let cell = self.grid.cursor_cell();
            if cell.c == ' ' {
                cell.c = c;
            }

            loop {
                if (self.grid.cursor.point.column + 1) == self.columns() {
                    break;
                }

                self.grid.cursor.point.column += 1;

                if self.tabs[self.grid.cursor.point.column] {
                    break;
                }
            }
        }
    }

    /// Backspace.
    #[inline]
    fn backspace(&mut self) {
        trace!("Backspace");

        if self.grid.cursor.input_needs_wrap {
            self.grid.cursor.input_needs_wrap = false;
            self.damage_cursor();
            return;
        }
        if self.grid.cursor.point.column > Column(0) {
            let line = self.grid.cursor.point.line.0 as usize;
            let column = self.grid.cursor.point.column.0;
            self.grid.cursor.point.column -= 1;
            self.damage.damage_line(line, column - 1, column);
        }
    }

    /// Carriage return.
    #[inline]
    fn carriage_return(&mut self) {
        trace!("Carriage return");
        // Termurion patch 38: from inside or right of the left margin, CR goes to the left margin.
        let left = self.lr_margin.0;
        // In origin mode it always does.
        let origin = self.mode.contains(TermMode::ORIGIN);
        let new_col = if self.lr_active() && (origin || self.grid.cursor.point.column.0 >= left) { left } else { 0 };
        let line = self.grid.cursor.point.line.0 as usize;
        self.damage.damage_line(line, new_col, self.grid.cursor.point.column.0);
        self.grid.cursor.point.column = Column(new_col);
        self.grid.cursor.input_needs_wrap = false;
    }

    /// Linefeed.
    #[inline]
    fn linefeed(&mut self) {
        trace!("Linefeed");
        self.grid.cursor.input_needs_wrap = false;
        // Termurion patch: a line feed inside a block keeps the row it leaves (blank lines too),
        // with the screen's block, which a soft reset leaves (`appendLineFeed`).
        if self.line_block != 0 {
            let line = self.grid.cursor.point.line;
            self.grid[line].block = self.line_block;
        }
        let next = self.grid.cursor.point.line + 1;
        if next == self.scroll_region.end {
            // Termurion patch 38: outside the left and right margins the bottom row stays put.
            if !self.lr_active() || self.cursor_in_lr() {
                self.scroll_up(1);
            }
        } else if next < self.screen_lines() {
            self.damage_cursor();
            self.grid.cursor.point.line += 1;
            self.damage_cursor();
        }
    }

    /// Set current position as a tabstop.
    #[inline]
    fn bell(&mut self) {
        trace!("Bell");
        self.event_proxy.send_event(Event::Bell);
    }

    #[inline]
    fn substitute(&mut self) {
        trace!("[unimplemented] Substitute");
    }

    /// Run LF/NL.
    ///
    /// LF/NL mode has some interesting history. According to ECMA-48 4th
    /// edition, in LINE FEED mode,
    ///
    /// > The execution of the formatter functions LINE FEED (LF), FORM FEED
    /// > (FF), LINE TABULATION (VT) cause only movement of the active position in
    /// > the direction of the line progression.
    ///
    /// In NEW LINE mode,
    ///
    /// > The execution of the formatter functions LINE FEED (LF), FORM FEED
    /// > (FF), LINE TABULATION (VT) cause movement to the line home position on
    /// > the following line, the following form, etc. In the case of LF this is
    /// > referred to as the New Line (NL) option.
    ///
    /// Additionally, ECMA-48 4th edition says that this option is deprecated.
    /// ECMA-48 5th edition only mentions this option (without explanation)
    /// saying that it's been removed.
    ///
    /// As an emulator, we need to support it since applications may still rely
    /// on it.
    #[inline]
    fn newline(&mut self) {
        self.linefeed();

        if self.mode.contains(TermMode::LINE_FEED_NEW_LINE) {
            self.carriage_return();
        }
    }

    #[inline]
    fn set_horizontal_tabstop(&mut self) {
        trace!("Setting horizontal tabstop");
        self.tabs[self.grid.cursor.point.column] = true;
    }

    #[inline]
    fn scroll_up(&mut self, lines: usize) {
        if lines == 0 {
            return;
        }
        let origin = self.scroll_region.start;
        // Termurion patch 38: inside the left and right margins only.
        if self.lr_active() {
            return self.scroll_lr(origin, lines, true);
        }
        self.scroll_up_relative(origin, lines);
    }

    #[inline]
    fn scroll_down(&mut self, lines: usize) {
        if lines == 0 {
            return;
        }
        let origin = self.scroll_region.start;
        // Termurion patch 38: inside the left and right margins only.
        if self.lr_active() {
            return self.scroll_lr(origin, lines, false);
        }
        self.scroll_down_relative(origin, lines);
    }

    #[inline]
    fn insert_blank_lines(&mut self, lines: usize) {
        trace!("Inserting blank {lines} lines");

        let origin = self.grid.cursor.point.line;
        // Termurion patch 38: with margins, only inside them, and only between them.
        if self.lr_active() {
            if lines > 0 && self.cursor_in_lr() && self.scroll_region.contains(&origin) {
                self.scroll_lr(origin, lines, false);
                self.grid.cursor.point.column = Column(self.lr_margin.0);
                self.grid.cursor.input_needs_wrap = false;
            }
            return;
        }
        // Termurion patch 50: IL moves cursor to column 0 and cancels pending wrap (iTerm2 d7bb3e289).
        if lines > 0 && self.scroll_region.contains(&origin) {
            self.suppress_kitty_scroll = true;
            self.scroll_down_relative(origin, lines);
            self.suppress_kitty_scroll = false;
            self.grid.cursor.point.column = Column(0);
            self.grid.cursor.input_needs_wrap = false;
        }
    }

    #[inline]
    fn delete_lines(&mut self, lines: usize) {
        let origin = self.grid.cursor.point.line;
        let lines = cmp::min(self.screen_lines() - origin.0 as usize, lines);

        trace!("Deleting {lines} lines");

        // Termurion patch 38: with margins, only inside them, and only between them.
        if self.lr_active() {
            if lines > 0 && self.cursor_in_lr() && self.scroll_region.contains(&origin) {
                self.scroll_lr(origin, lines, true);
                self.grid.cursor.point.column = Column(self.lr_margin.0);
                self.grid.cursor.input_needs_wrap = false;
            }
            return;
        }
        // Termurion patch 50: DL moves cursor to column 0 and cancels pending wrap (iTerm2 d7bb3e289).
        if lines > 0 && self.scroll_region.contains(&origin) {
            let alt_screen = self.mode.contains(TermMode::ALT_SCREEN);
            let abs_base_before = self.grid.dropped() as i64 + self.grid.history_size() as i64;
            self.suppress_kitty_scroll = true;
            self.scroll_up_relative(origin, lines);
            self.suppress_kitty_scroll = false;
            let abs_base_after = self.grid.dropped() as i64 + self.grid.history_size() as i64;
            if self.kitty_watching && abs_base_after > abs_base_before {
                self.kitty_ops.push(KittyScreenOp::ShiftEndingAtOrBelow {
                    alt_screen,
                    threshold_abs: abs_base_before,
                    delta: abs_base_after - abs_base_before,
                });
            }
            self.grid.cursor.point.column = Column(0);
            self.grid.cursor.input_needs_wrap = false;
        }
    }

    #[inline]
    fn erase_chars(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        // Termurion patch 45: ECH has no margin check and cancels pending wrap, acting on the
        // last column, matching xterm (iTerm2 86296f248).
        self.grid.cursor.input_needs_wrap = false;
        let cursor = &self.grid.cursor;

        trace!("Erasing chars: count={}, col={}", count, cursor.point.column);

        let start = cursor.point.column;
        let count = cmp::min(count, self.columns().saturating_sub(start.0));
        let end = start + count;

        if self.screen_protected_mode == ProtectedMode::Iso {
            if end > start {
                self.selective_erase_range(
                    cursor.point.line,
                    start,
                    cursor.point.line,
                    Column(end.0 - 1),
                    true,
                );
            }
            return;
        }

        // Cleared cells have current background color set.
        let blank = Cell::blank_from(&self.grid.cursor.template);
        let line = cursor.point.line;
        self.damage.damage_line(line.0 as usize, start.0, end.0);
        let row = &mut self.grid[line];
        for cell in &mut row[start..end] {
            *cell = blank.clone();
        }
    }

    #[inline]
    fn delete_chars(&mut self, count: usize) {
        // Termurion patch 38: inside the left and right margins the line ends at the right margin.
        let columns = if self.lr_active() && self.cursor_in_lr() { self.lr_margin.1 + 1 } else { self.columns() };
        // Termurion patch 38: outside the left and right margins DCH does nothing.
        if self.lr_active() && !self.cursor_in_lr() {
            return;
        }
        // Termurion patch 45: DCH right after printing in the last column cancels pending wrap
        // and acts on the last column, matching xterm (iTerm2 86296f248).
        self.grid.cursor.input_needs_wrap = false;
        let blank = Cell::blank_from(&self.grid.cursor.template);
        let cursor = &self.grid.cursor;

        // Ensure deleting within terminal bounds.
        // Termurion patch 38: never more than the cells from the cursor to the line's end, so the
        // clear below stays right of the cursor.
        let start = cursor.point.column.0;
        let count = cmp::min(count, columns - start);
        let end = cmp::min(start + count, columns - 1);
        let num_cells = columns - end;

        let line = cursor.point.line;
        self.damage.damage_line(line.0 as usize, 0, self.columns() - 1);
        let row = &mut self.grid[line][..];

        for offset in 0..num_cells {
            row.swap(start + offset, end + offset);
        }

        // Clear last `count` cells in the row. If deleting 1 char, need to delete
        // 1 cell.
        let end = columns - count;
        for cell in &mut row[end..columns] {
            *cell = blank.clone();
        }
    }

    #[inline]
    fn move_backward_tabs(&mut self, count: u16) {
        trace!("Moving backward {count} tabs");

        self.grid.cursor.input_needs_wrap = false;
        let old_col = self.grid.cursor.point.column.0;
        for _ in 0..count {
            let mut col = self.grid.cursor.point.column;

            if col == 0 {
                break;
            }

            for i in (0..(col.0)).rev() {
                if self.tabs[index::Column(i)] {
                    col = index::Column(i);
                    break;
                }
            }
            self.grid.cursor.point.column = col;
        }

        let line = self.grid.cursor.point.line.0 as usize;
        self.damage.damage_line(line, self.grid.cursor.point.column.0, old_col);
    }

    #[inline]
    fn move_forward_tabs(&mut self, count: u16) {
        trace!("Moving forward {count} tabs");

        let num_cols = self.columns();
        let old_col = self.grid.cursor.point.column.0;
        for _ in 0..count {
            let mut col = self.grid.cursor.point.column;

            if col == num_cols - 1 {
                break;
            }

            for i in col.0 + 1..num_cols {
                col = index::Column(i);
                if self.tabs[col] {
                    break;
                }
            }

            self.grid.cursor.point.column = col;
        }

        let line = self.grid.cursor.point.line.0 as usize;
        self.damage.damage_line(line, old_col, self.grid.cursor.point.column.0);
    }

    #[inline]
    fn save_cursor_position(&mut self) {
        trace!("Saving cursor position");

        *self.saved_cursor_mut() = self.grid.cursor.clone();
        let slot = self.saved_slot();
        self.saved_protected_mode[slot] = self.char_protected_mode;
        self.saved_modes[slot] = self.modes_to_save();
    }

    #[inline]
    fn restore_cursor_position(&mut self) {
        trace!("Restoring cursor position");

        self.damage_cursor();
        self.grid.cursor = self.saved_cursor_mut().clone();
        self.grid.cursor.input_needs_wrap = false;
        // Kept inside the screen, for every pane: the main screen is not resized while away
        // (patch 35), so in tmux mode its saved cursor may come from a size the alternate screen
        // no longer has. iTerm2 clamps both saved cursors on a resize instead
        // (`clampSavedCursorToScreenSize`); a cursor already inside is unchanged.
        let (lines, cols) = (self.screen_lines() as i32, self.columns());
        let point = &mut self.grid.cursor.point;
        point.line = point.line.min(Line(lines - 1));
        point.column = point.column.min(Column(cols.saturating_sub(1)));
        let slot = self.saved_slot();
        // Termurion patch: the GL choice and origin mode come back; wraparound only from a
        // cursor that was saved (iTerm2's `restoreCursor`, `invalid`).
        let modes = self.saved_modes[slot];
        self.active_charset = modes.charset;
        self.mode.set(TermMode::ORIGIN, modes.origin);
        if modes.valid {
            self.mode.set(TermMode::LINE_WRAP, modes.wraparound);
        }
        let saved = self.saved_protected_mode[slot];
        if saved != self.char_protected_mode {
            self.char_protected_mode = saved;
            self.screen_protected_mode = saved;
        }
        self.grid
            .cursor
            .template
            .flags
            .set(Flags::PROTECTED, self.char_protected_mode != ProtectedMode::None);
        self.damage_cursor();
    }

    #[inline]
    fn clear_line(&mut self, mode: ansi::LineClearMode) {
        self.erase_in_line(mode, false);
    }

    #[inline]
    fn selective_clear_line(&mut self, mode: ansi::LineClearMode) {
        self.erase_in_line(mode, true);
    }

    /// Set the indexed color value.
    #[inline]
    fn set_color(&mut self, index: usize, color: Rgb) {
        trace!("Setting color[{index}] = {color:?}");

        // Damage terminal if the color changed and it's not the cursor.
        if index != NamedColor::Cursor as usize && self.colors[index] != Some(color) {
            self.mark_fully_damaged();
        }

        self.colors[index] = Some(color);
    }

    /// Respond to a color query escape sequence.
    #[inline]
    fn dynamic_color_sequence(&mut self, prefix: String, index: usize, terminator: &str) {
        trace!("Requested write of escape sequence for color code {prefix}: color[{index}]");

        let terminator = terminator.to_owned();
        // Termurion patch: 8-bit channels when the 16-bit reports are off (oscColorReport16Bits).
        let wide = self.color_report_16;
        self.event_proxy.send_event(Event::ColorRequest(
            index,
            Arc::new(move |color| {
                if wide {
                    format!(
                        "\x1b]{};rgb:{1:02x}{1:02x}/{2:02x}{2:02x}/{3:02x}{3:02x}{4}",
                        prefix, color.r, color.g, color.b, terminator
                    )
                } else {
                    format!(
                        "\x1b]{};rgb:{1:02x}/{2:02x}/{3:02x}{4}",
                        prefix, color.r, color.g, color.b, terminator
                    )
                }
            }),
        ));
    }

    /// Reset the indexed color to original value.
    #[inline]
    fn reset_color(&mut self, index: usize) {
        trace!("Resetting color[{index}]");

        // Damage terminal if the color changed and it's not the cursor.
        if index != NamedColor::Cursor as usize && self.colors[index].is_some() {
            self.mark_fully_damaged();
        }

        self.colors[index] = None;
    }

    /// Store data into clipboard.
    #[inline]
    fn clipboard_store(&mut self, clipboard: u8, base64: &[u8]) {
        if !matches!(self.config.osc52, Osc52::OnlyCopy | Osc52::CopyPaste) {
            debug!("Denied osc52 store");
            return;
        }

        let clipboard_type = match clipboard {
            b'c' => ClipboardType::Clipboard,
            b'p' | b's' => ClipboardType::Selection,
            _ => return,
        };

        if let Ok(bytes) = Base64.decode(base64) {
            if let Ok(text) = String::from_utf8(bytes) {
                self.event_proxy.send_event(Event::ClipboardStore(clipboard_type, text));
            }
        }
    }

    /// Load data from clipboard.
    #[inline]
    fn clipboard_load(&mut self, clipboard: u8, terminator: &str) {
        if !matches!(self.config.osc52, Osc52::OnlyPaste | Osc52::CopyPaste) {
            debug!("Denied osc52 load");
            return;
        }

        let clipboard_type = match clipboard {
            b'c' => ClipboardType::Clipboard,
            b'p' | b's' => ClipboardType::Selection,
            _ => return,
        };

        let terminator = terminator.to_owned();

        self.event_proxy.send_event(Event::ClipboardLoad(
            clipboard_type,
            Arc::new(move |text| {
                let base64 = Base64.encode(text);
                format!("\x1b]52;{};{}{}", clipboard as char, base64, terminator)
            }),
        ));
    }

    #[inline]
    fn clear_screen(&mut self, mode: ansi::ClearMode) {
        self.erase_in_display(mode, false);
    }

    #[inline]
    fn selective_clear_screen(&mut self, mode: ansi::ClearMode) {
        self.erase_in_display(mode, true);
    }

    #[inline]
    fn clear_tabs(&mut self, mode: ansi::TabulationClearMode) {
        trace!("Clearing tabs: {mode:?}");
        match mode {
            ansi::TabulationClearMode::Current => {
                self.tabs[self.grid.cursor.point.column] = false;
            },
            ansi::TabulationClearMode::All => {
                self.tabs.clear_all();
            },
        }
    }

    /// Reset all important fields in the term struct.
    #[inline]
    fn reset_state(&mut self) {
        if self.mode.contains(TermMode::ALT_SCREEN) {
            self.resize_main_to_current();
            mem::swap(&mut self.grid, &mut self.inactive_grid);
            self.alt_epoch += 1;
        }
        // Termurion patch 66: tmux clears its screen for RIS as for ED 2.
        let tmux_screen = self.tmux_screen();
        self.note_tmux_clear(tmux_screen);
        self.active_charset = Default::default();
        self.cursor_style = None;
        self.grid.reset();
        self.inactive_grid.reset();
        self.scroll_region = Line(0)..Line(self.screen_lines() as i32);
        // Termurion patch 38: RIS turns DECLRMM off and the margins go back to full width.
        self.lr_mode = false;
        self.lr_margin = (0, self.columns().saturating_sub(1));
        // Termurion patch: a reset restores the configured spacing.
        self.tabs = TabStops::new(self.columns(), self.tab_width);
        self.title_stack = Vec::new();
        self.title = None;
        // Termurion patch: RIS turns DEC mode 2048 off and restores implicit BDSM / default SCP.
        self.resize_reports = false;
        self.bidi_explicit = false;
        self.bidi_dir = 0;
        self.resets += 1;
        self.kitty_ops.push(KittyScreenOp::Reset);
        self.selection = None;
        self.vi_mode_cursor = Default::default();
        self.keyboard_mode_stack = Default::default();
        self.inactive_keyboard_mode_stack = Default::default();
        self.modify_other_keys = 0;

        // Preserve vi mode across resets.
        self.mode &= TermMode::VI;
        self.mode.insert(TermMode::default());
        self.saved_private_modes.clear();
        self.reset_protected_mode();
        self.saved_protected_mode = [ProtectedMode::None; 2];
        self.saved_modes = [SavedModes::default(); 2];
        self.attr_stream_mode = true;
        self.emulation_level = self.max_emulation_level;

        self.event_proxy.send_event(Event::CursorBlinkingChange);
        self.mark_fully_damaged();
    }

    /// Termurion patch: DECSTR as iTerm2's `softReset` does it. Mouse reporting, focus reports,
    /// bracketed paste, BDSM and DECSACE are not touched there, so they stay; of the rendition,
    /// faint, italic, overline and the underline and dark-mode colors stay.
    #[inline]
    fn soft_reset(&mut self) {
        self.soft_resets += 1;
        self.mode.insert(TermMode::SHOW_CURSOR | TermMode::LINE_WRAP);
        self.mode.remove(
            TermMode::APP_CURSOR
                | TermMode::APP_KEYPAD
                | TermMode::ORIGIN
                | TermMode::INSERT
                | TermMode::LINE_FEED_NEW_LINE
                | TermMode::META_SENDS_ESCAPE
                | TermMode::ALTERNATE_SCROLL
                | TermMode::SIXEL_DISPLAY_MODE,
        );
        self.cursor_style = None;
        self.scroll_region = Line(0)..Line(self.screen_lines() as i32);
        self.lr_mode = false;
        self.lr_margin = (0, self.columns().saturating_sub(1));
        self.resize_reports = false;
        self.active_charset = CharsetIndex::G0;
        self.grid.cursor.charsets = Default::default();
        let template = &mut self.grid.cursor.template;
        template.fg = Color::Named(NamedColor::Foreground);
        template.bg = Color::Named(NamedColor::Background);
        template.flags.remove(
            Flags::INVERSE
                | Flags::BOLD
                | Flags::BLINK
                | Flags::HIDDEN
                | Flags::ALL_UNDERLINES
                | Flags::STRIKEOUT,
        );
        template.set_hyperlink(None);
        // The terminal's block list goes (`currentBlockIDList = nil`); the screen's stays.
        self.block = 0;
        self.reset_protected_mode();
        let mut saved = self.grid.cursor.clone();
        saved.point = Point::default();
        saved.input_needs_wrap = false;
        *self.saved_cursor_mut() = saved;
        let slot = self.saved_slot();
        self.saved_protected_mode[slot] = ProtectedMode::None;
        // Termurion patch: iTerm2's `softReset` saves the cursor after its resets.
        self.saved_modes[slot] = self.modes_to_save();
        self.event_proxy.send_event(Event::CursorBlinkingChange);
        self.mark_fully_damaged();
    }

    #[inline]
    fn start_protected_area(&mut self) {
        self.char_protected_mode = ProtectedMode::Iso;
        self.screen_protected_mode = ProtectedMode::Iso;
        self.grid.cursor.template.flags.insert(Flags::PROTECTED);
    }

    #[inline]
    fn end_protected_area(&mut self) {
        // EPA stops protecting newly written characters without leaving ISO mode on screen.
        self.char_protected_mode = ProtectedMode::None;
        self.grid.cursor.template.flags.remove(Flags::PROTECTED);
    }

    #[inline]
    fn set_character_protection(&mut self, mode: u16) {
        match mode {
            0 | 2 => {
                self.char_protected_mode = ProtectedMode::None;
                self.grid.cursor.template.flags.remove(Flags::PROTECTED);
            },
            1 => {
                self.char_protected_mode = ProtectedMode::Dec;
                self.grid.cursor.template.flags.insert(Flags::PROTECTED);
            },
            _ => {},
        }
        // DECSCA puts the screen in DEC protection mode regardless of parameter (xterm 369).
        self.screen_protected_mode = ProtectedMode::Dec;
    }

    #[inline]
    fn reverse_index(&mut self) {
        trace!("Reversing index");
        self.grid.cursor.input_needs_wrap = false;
        // If cursor is at the top.
        if self.grid.cursor.point.line == self.scroll_region.start {
            // Termurion patch 38: outside the left and right margins the top row stays put.
            if !self.lr_active() || self.cursor_in_lr() {
                self.scroll_down(1);
            }
        } else {
            self.damage_cursor();
            self.grid.cursor.point.line = cmp::max(self.grid.cursor.point.line - 1, Line(0));
            self.damage_cursor();
        }
    }

    #[inline]
    fn set_hyperlink(&mut self, hyperlink: Option<Hyperlink>) {
        trace!("Setting hyperlink: {hyperlink:?}");
        // Termurion patch: a URI over the cap is refused before the template is touched, so it
        // neither starts nor ends a link (iTerm2's executeLink).
        if hyperlink.as_ref().is_some_and(|h| h.uri.len() > self.max_url_len) {
            return;
        }
        self.grid.cursor.template.set_hyperlink(hyperlink.map(|e| e.into()));
    }

    /// Set a terminal attribute.
    #[inline]
    fn terminal_attribute(&mut self, attr: Attr) {
        trace!("Setting attribute: {attr:?}");
        let cursor = &mut self.grid.cursor;
        match attr {
            Attr::Foreground(color) => {
                cursor.template.fg = color;
                cursor.template.set_dark_fg(None);
            },
            Attr::Background(color) => {
                cursor.template.bg = color;
                cursor.template.set_dark_bg(None);
            },
            Attr::UnderlineColor(color) => {
                cursor.template.set_underline_color(color);
                cursor.template.set_dark_underline_color(None);
            },
            Attr::DualForeground { light, dark } => {
                cursor.template.fg = light;
                cursor.template.set_dark_fg(Some(dark));
            },
            Attr::DualBackground { light, dark } => {
                cursor.template.bg = light;
                cursor.template.set_dark_bg(Some(dark));
            },
            Attr::DualUnderlineColor { light, dark } => {
                cursor.template.set_underline_color(Some(light));
                cursor.template.set_dark_underline_color(Some(dark));
            },
            Attr::Reset => {
                cursor.template.fg = Color::Named(NamedColor::Foreground);
                cursor.template.bg = Color::Named(NamedColor::Background);
                cursor.template.flags &= Flags::PROTECTED;
                cursor.template.set_underline_color(None);
                cursor.template.set_dark_fg(None);
                cursor.template.set_dark_bg(None);
                cursor.template.set_dark_underline_color(None);
            },
            Attr::Reverse => cursor.template.flags.insert(Flags::INVERSE),
            Attr::CancelReverse => cursor.template.flags.remove(Flags::INVERSE),
            Attr::Bold => cursor.template.flags.insert(Flags::BOLD),
            Attr::CancelBold => cursor.template.flags.remove(Flags::BOLD),
            Attr::Dim => cursor.template.flags.insert(Flags::DIM),
            Attr::CancelBoldDim => cursor.template.flags.remove(Flags::BOLD | Flags::DIM),
            Attr::Italic => cursor.template.flags.insert(Flags::ITALIC),
            Attr::CancelItalic => cursor.template.flags.remove(Flags::ITALIC),
            Attr::Underline => {
                cursor.template.flags.remove(Flags::ALL_UNDERLINES);
                cursor.template.flags.insert(Flags::UNDERLINE);
            },
            Attr::DoubleUnderline => {
                cursor.template.flags.remove(Flags::ALL_UNDERLINES);
                cursor.template.flags.insert(Flags::DOUBLE_UNDERLINE);
            },
            Attr::Undercurl => {
                cursor.template.flags.remove(Flags::ALL_UNDERLINES);
                cursor.template.flags.insert(Flags::UNDERCURL);
            },
            Attr::DottedUnderline => {
                cursor.template.flags.remove(Flags::ALL_UNDERLINES);
                cursor.template.flags.insert(Flags::DOTTED_UNDERLINE);
            },
            Attr::DashedUnderline => {
                cursor.template.flags.remove(Flags::ALL_UNDERLINES);
                cursor.template.flags.insert(Flags::DASHED_UNDERLINE);
            },
            Attr::CancelUnderline => cursor.template.flags.remove(Flags::ALL_UNDERLINES),
            Attr::Hidden => cursor.template.flags.insert(Flags::HIDDEN),
            Attr::CancelHidden => cursor.template.flags.remove(Flags::HIDDEN),
            Attr::Strike => cursor.template.flags.insert(Flags::STRIKEOUT),
            Attr::CancelStrike => cursor.template.flags.remove(Flags::STRIKEOUT),
            // Termurion patch: SGR 53 overline, SGR 55 cancels (`Attr::Reset` clears it with the rest).
            Attr::Overline => cursor.template.flags.insert(Flags::OVERLINE),
            Attr::CancelOverline => cursor.template.flags.remove(Flags::OVERLINE),
            // Termurion patch: SGR 5 and 6 blink, SGR 25 stops (`Attr::Reset` clears it with the rest).
            Attr::BlinkSlow | Attr::BlinkFast => cursor.template.flags.insert(Flags::BLINK),
            Attr::CancelBlink => cursor.template.flags.remove(Flags::BLINK),
        }
    }

    #[inline]
    fn set_private_mode(&mut self, mode: PrivateMode) {
        let mode = match mode {
            PrivateMode::Named(mode) => mode,
            PrivateMode::Unknown(2048) => {
                // Termurion patch: DEC mode 2048, in-band resize reports.
                self.resize_reports = true;
                return;
            },
            PrivateMode::Unknown(47 | 1047) => {
                // Termurion patch: the alternate screen as iTerm2 shows it for DEC 47 and 1047.
                self.swap_alt_keeping_cursor(true, false);
                return;
            },
            PrivateMode::Unknown(1048) => {
                // Termurion patch: DECSET 1048 saves the cursor (`VT100Terminal.m` `case 1048`).
                self.save_cursor_position();
                return;
            },
            PrivateMode::Unknown(1036) => {
                // Termurion patch: DECSET 1036, metaSendsEscape.
                self.mode.insert(TermMode::META_SENDS_ESCAPE);
                return;
            },
            PrivateMode::Unknown(69) => {
                // Termurion patch 38: DECLRMM, left and right margin mode.
                self.lr_mode = true;
                return;
            },
            PrivateMode::Unknown(80) => {
                // Termurion patch: DECSDM, sixel display mode.
                self.mode.insert(TermMode::SIXEL_DISPLAY_MODE);
                return;
            },
            PrivateMode::Unknown(mode) => {
                debug!("Ignoring unknown mode {mode} in set_private_mode");
                return;
            },
        };

        trace!("Setting private mode: {mode:?}");
        match mode {
            NamedPrivateMode::UrgencyHints => self.mode.insert(TermMode::URGENCY_HINTS),
            // Termurion patch: as iTerm2's `case 1049`: save the cursor (the screen shown's),
            // show the alternate screen, clear it, and home through the origin-aware goto
            // (`cursorToX:Y:`), whichever screen was showing.
            NamedPrivateMode::SwapScreenAndSetRestoreCursor => {
                self.save_cursor_position();
                if self.mode.contains(TermMode::ALT_SCREEN) {
                    self.erase_alt_screen();
                } else {
                    self.swap_alt();
                }
                self.goto(0, 0);
            },
            NamedPrivateMode::ShowCursor => self.mode.insert(TermMode::SHOW_CURSOR),
            NamedPrivateMode::CursorKeys => self.mode.insert(TermMode::APP_CURSOR),
            // Mouse protocols are mutually exclusive.
            NamedPrivateMode::ReportMouseClicks => {
                self.mode.remove(TermMode::MOUSE_MODE);
                self.mode.insert(TermMode::MOUSE_REPORT_CLICK);
                self.event_proxy.send_event(Event::MouseCursorDirty);
            },
            NamedPrivateMode::ReportCellMouseMotion => {
                self.mode.remove(TermMode::MOUSE_MODE);
                self.mode.insert(TermMode::MOUSE_DRAG);
                self.event_proxy.send_event(Event::MouseCursorDirty);
            },
            NamedPrivateMode::ReportAllMouseMotion => {
                self.mode.remove(TermMode::MOUSE_MODE);
                self.mode.insert(TermMode::MOUSE_MOTION);
                self.event_proxy.send_event(Event::MouseCursorDirty);
            },
            // Termurion patch: refused when Focus Reporting is not allowed.
            NamedPrivateMode::ReportFocusInOut => {
                if self.focus_reporting_allowed {
                    self.mode.insert(TermMode::FOCUS_IN_OUT)
                }
            },
            NamedPrivateMode::BracketedPaste => self.mode.insert(TermMode::BRACKETED_PASTE),
            // Mouse encodings are mutually exclusive.
            NamedPrivateMode::SgrMouse => {
                self.mode.remove(TermMode::UTF8_MOUSE);
                self.mode.insert(TermMode::SGR_MOUSE);
            },
            NamedPrivateMode::Utf8Mouse => {
                self.mode.remove(TermMode::SGR_MOUSE);
                self.mode.insert(TermMode::UTF8_MOUSE);
            },
            // Termurion patch: refused when the profile does not allow alternate mouse scroll.
            NamedPrivateMode::AlternateScroll => {
                if self.alternate_scroll_allowed {
                    self.mode.insert(TermMode::ALTERNATE_SCROLL)
                }
            },
            NamedPrivateMode::LineWrap => self.mode.insert(TermMode::LINE_WRAP),
            NamedPrivateMode::Origin => {
                self.mode.insert(TermMode::ORIGIN);
                self.goto(0, 0);
            },
            NamedPrivateMode::ColumnMode => self.deccolm(),
            // Termurion patch: ignored unless programs may change the blink.
            NamedPrivateMode::BlinkingCursor if !self.cursor_blink_change => (),
            NamedPrivateMode::BlinkingCursor => {
                let style = self.cursor_style.get_or_insert(self.config.default_cursor_style);
                style.blinking = true;
                self.event_proxy.send_event(Event::CursorBlinkingChange);
            },
            NamedPrivateMode::SyncUpdate => (),
        }
    }

    #[inline]
    fn unset_private_mode(&mut self, mode: PrivateMode) {
        let mode = match mode {
            PrivateMode::Named(mode) => mode,
            PrivateMode::Unknown(2048) => {
                // Termurion patch: DEC mode 2048, in-band resize reports.
                self.resize_reports = false;
                return;
            },
            PrivateMode::Unknown(mode @ (47 | 1047)) => {
                // Termurion patch: back to the main screen; 1047 clears the alternate one first.
                self.swap_alt_keeping_cursor(false, mode == 1047);
                return;
            },
            PrivateMode::Unknown(1048) => {
                // Termurion patch: DECRST 1048 restores the cursor.
                self.restore_cursor_position();
                return;
            },
            PrivateMode::Unknown(1036) => {
                // Termurion patch: DECSET 1036, metaSendsEscape.
                self.mode.remove(TermMode::META_SENDS_ESCAPE);
                return;
            },
            PrivateMode::Unknown(69) => {
                // Termurion patch 38: DECLRMM off also drops the margins.
                self.lr_mode = false;
                self.lr_margin = (0, self.columns().saturating_sub(1));
                return;
            },
            PrivateMode::Unknown(80) => {
                // Termurion patch: DECSDM, sixel display mode.
                self.mode.remove(TermMode::SIXEL_DISPLAY_MODE);
                return;
            },
            PrivateMode::Unknown(mode) => {
                debug!("Ignoring unknown mode {mode} in unset_private_mode");
                return;
            },
        };

        trace!("Unsetting private mode: {mode:?}");
        match mode {
            NamedPrivateMode::UrgencyHints => self.mode.remove(TermMode::URGENCY_HINTS),
            // Termurion patch: as iTerm2's `case 1049`: show the main screen, then restore its
            // saved cursor, whichever screen was showing.
            NamedPrivateMode::SwapScreenAndSetRestoreCursor => {
                if self.mode.contains(TermMode::ALT_SCREEN) {
                    self.swap_alt();
                }
                self.restore_cursor_position();
            },
            NamedPrivateMode::ShowCursor => self.mode.remove(TermMode::SHOW_CURSOR),
            NamedPrivateMode::CursorKeys => self.mode.remove(TermMode::APP_CURSOR),
            NamedPrivateMode::ReportMouseClicks => {
                self.mode.remove(TermMode::MOUSE_REPORT_CLICK);
                self.event_proxy.send_event(Event::MouseCursorDirty);
            },
            NamedPrivateMode::ReportCellMouseMotion => {
                self.mode.remove(TermMode::MOUSE_DRAG);
                self.event_proxy.send_event(Event::MouseCursorDirty);
            },
            NamedPrivateMode::ReportAllMouseMotion => {
                self.mode.remove(TermMode::MOUSE_MOTION);
                self.event_proxy.send_event(Event::MouseCursorDirty);
            },
            NamedPrivateMode::ReportFocusInOut => self.mode.remove(TermMode::FOCUS_IN_OUT),
            NamedPrivateMode::BracketedPaste => self.mode.remove(TermMode::BRACKETED_PASTE),
            NamedPrivateMode::SgrMouse => self.mode.remove(TermMode::SGR_MOUSE),
            NamedPrivateMode::Utf8Mouse => self.mode.remove(TermMode::UTF8_MOUSE),
            NamedPrivateMode::AlternateScroll => self.mode.remove(TermMode::ALTERNATE_SCROLL),
            NamedPrivateMode::LineWrap => self.mode.remove(TermMode::LINE_WRAP),
            NamedPrivateMode::Origin => self.mode.remove(TermMode::ORIGIN),
            NamedPrivateMode::ColumnMode => self.deccolm(),
            // Termurion patch: ignored unless programs may change the blink.
            NamedPrivateMode::BlinkingCursor if !self.cursor_blink_change => (),
            NamedPrivateMode::BlinkingCursor => {
                let style = self.cursor_style.get_or_insert(self.config.default_cursor_style);
                style.blinking = false;
                self.event_proxy.send_event(Event::CursorBlinkingChange);
            },
            NamedPrivateMode::SyncUpdate => (),
        }
    }

    #[inline]
    fn report_private_mode(&mut self, mode: PrivateMode) {
        trace!("Reporting private mode {mode:?}");
        let state = self.private_mode_state(mode);

        self.event_proxy.send_event(Event::PtyWrite(format!(
            "\x1b[?{};{}$y",
            mode.raw(),
            state as u8,
        )));
    }

    #[inline]
    fn save_private_modes(&mut self, modes: &[u16]) {
        for &mode in modes {
            if mode == 0 {
                continue;
            }
            match self.private_mode_state(PrivateMode::new(mode)) {
                ModeState::Set => {
                    self.saved_private_modes.insert(mode, true);
                },
                ModeState::Reset => {
                    self.saved_private_modes.insert(mode, false);
                },
                ModeState::NotSupported | ModeState::PermanentlyReset => {},
            }
        }
    }

    #[inline]
    fn restore_private_modes(&mut self, modes: &[u16]) {
        for &mode in modes {
            let Some(&saved) = self.saved_private_modes.get(&mode) else {
                continue;
            };
            let private_mode = PrivateMode::new(mode);
            if saved {
                self.set_private_mode(private_mode);
            } else {
                self.unset_private_mode(private_mode);
            }
        }
    }

    #[inline]
    fn set_mode(&mut self, mode: ansi::Mode) {
        let mode = match mode {
            ansi::Mode::Named(mode) => mode,
            ansi::Mode::Unknown(mode) => {
                debug!("Ignoring unknown mode {mode} in set_mode");
                return;
            },
        };

        trace!("Setting public mode: {mode:?}");
        match mode {
            NamedMode::Insert => self.mode.insert(TermMode::INSERT),
            NamedMode::BidiSupport => {
                if self.honor_bdsm {
                    self.bidi_explicit = false;
                }
            },
            NamedMode::LineFeedNewLine => self.mode.insert(TermMode::LINE_FEED_NEW_LINE),
        }
    }

    #[inline]
    fn unset_mode(&mut self, mode: ansi::Mode) {
        let mode = match mode {
            ansi::Mode::Named(mode) => mode,
            ansi::Mode::Unknown(mode) => {
                debug!("Ignoring unknown mode {mode} in unset_mode");
                return;
            },
        };

        trace!("Setting public mode: {mode:?}");
        match mode {
            NamedMode::Insert => {
                self.mode.remove(TermMode::INSERT);
                self.mark_fully_damaged();
            },
            NamedMode::BidiSupport => {
                if self.honor_bdsm {
                    self.bidi_explicit = true;
                }
            },
            NamedMode::LineFeedNewLine => self.mode.remove(TermMode::LINE_FEED_NEW_LINE),
        }
    }

    #[inline]
    fn report_mode(&mut self, mode: ansi::Mode) {
        trace!("Reporting mode {mode:?}");
        let state = match mode {
            ansi::Mode::Named(mode) => match mode {
                NamedMode::Insert => self.mode.contains(TermMode::INSERT).into(),
                NamedMode::BidiSupport => {
                    if self.bidi_enabled && self.honor_bdsm {
                        (!self.bidi_explicit).into()
                    } else {
                        ModeState::PermanentlyReset
                    }
                },
                NamedMode::LineFeedNewLine => {
                    self.mode.contains(TermMode::LINE_FEED_NEW_LINE).into()
                },
            },
            ansi::Mode::Unknown(_) => ModeState::NotSupported,
        };

        self.event_proxy.send_event(Event::PtyWrite(format!(
            "\x1b[{};{}$y",
            mode.raw(),
            state as u8,
        )));
    }

    #[inline]
    fn set_scp(&mut self, char_path: ansi::ScpCharPath, _update_mode: ansi::ScpUpdateMode) {
        if !self.honor_bdsm {
            return;
        }
        self.bidi_dir = match char_path {
            ansi::ScpCharPath::Default => 0,
            ansi::ScpCharPath::LTR => 1,
            ansi::ScpCharPath::RTL => 2,
        };
    }

    #[inline]
    fn set_scrolling_region(&mut self, top: usize, bottom: Option<usize>) {
        // Fallback to the last line as default.
        let bottom = bottom.unwrap_or_else(|| self.screen_lines());

        if top >= bottom {
            debug!("Invalid scrolling region: ({top};{bottom})");
            return;
        }

        // Bottom should be included in the range, but range end is not
        // usually included. One option would be to use an inclusive
        // range, but instead we just let the open range end be 1
        // higher.
        let start = Line(top as i32 - 1);
        let end = Line(bottom as i32);

        trace!("Setting scrolling region: ({start};{end})");

        let screen_lines = Line(self.screen_lines() as i32);
        self.scroll_region.start = cmp::min(start, screen_lines);
        self.scroll_region.end = cmp::min(end, screen_lines);
        self.scroll_region_sets = self.scroll_region_sets.wrapping_add(1);
        self.goto(0, 0);
    }

    /// Termurion patch 38: `CSI Pl ; Pr s` is DECSLRM while DECLRMM is on; otherwise a bare
    /// `CSI s` saves the cursor (SCOSC) and one with parameters does nothing, as in xterm.
    #[inline]
    fn set_left_right_margins(&mut self, left: Option<usize>, right: Option<usize>) {
        if !self.lr_mode {
            if left.is_none() && right.is_none() {
                self.save_cursor_position();
            }
            return;
        }
        let columns = self.columns();
        let left = left.filter(|&l| l > 0).unwrap_or(1);
        let right = cmp::min(right.filter(|&r| r > 0).unwrap_or(columns), columns);
        if left >= right {
            debug!("Invalid left and right margins: ({left};{right})");
            return;
        }
        self.lr_margin = (left - 1, right - 1);
        self.goto(0, 0);
    }

    #[inline]
    fn set_keypad_application_mode(&mut self) {
        trace!("Setting keypad application mode");
        self.mode.insert(TermMode::APP_KEYPAD);
    }

    #[inline]
    fn unset_keypad_application_mode(&mut self) {
        trace!("Unsetting keypad application mode");
        self.mode.remove(TermMode::APP_KEYPAD);
    }

    #[inline]
    fn configure_charset(&mut self, index: CharsetIndex, charset: StandardCharset) {
        trace!("Configuring charset {index:?} as {charset:?}");
        self.grid.cursor.charsets[index] = charset;
    }

    #[inline]
    fn set_active_charset(&mut self, index: CharsetIndex) {
        trace!("Setting active charset {index:?}");
        self.active_charset = index;
    }

    #[inline]
    fn set_cursor_style(&mut self, style: Option<CursorStyle>) {
        trace!("Setting cursor style {style:?}");
        // Termurion patch: without permission a program's style keeps the current blink; DECSCUSR 0
        // (None) still restores the configured style.
        self.cursor_style = match style {
            Some(mut s) if !self.cursor_blink_change => {
                s.blinking = self.cursor_style.unwrap_or(self.config.default_cursor_style).blinking;
                Some(s)
            },
            other => other,
        };

        // Notify UI about blinking changes.
        self.event_proxy.send_event(Event::CursorBlinkingChange);
    }

    #[inline]
    fn set_cursor_shape(&mut self, shape: CursorShape) {
        trace!("Setting cursor shape {shape:?}");

        let style = self.cursor_style.get_or_insert(self.config.default_cursor_style);
        style.shape = shape;
    }

    #[inline]
    fn set_title(&mut self, title: Option<String>) {
        trace!("Setting title to '{title:?}'");

        self.title.clone_from(&title);

        let title_event = match title {
            Some(title) => Event::Title(title),
            None => Event::ResetTitle,
        };

        self.event_proxy.send_event(title_event);
    }

    #[inline]
    fn push_title(&mut self) {
        trace!("Pushing '{:?}' onto title stack", self.title);

        if self.title_stack.len() >= TITLE_STACK_MAX_DEPTH {
            let removed = self.title_stack.remove(0);
            trace!(
                "Removing '{removed:?}' from bottom of title stack that exceeds its maximum depth"
            );
        }

        // Termurion patch: an entry is cut at `TITLE_STACK_MAX_BYTES`.
        let mut title = self.title.clone();
        if let Some(t) = &mut title {
            if t.len() > TITLE_STACK_MAX_BYTES {
                let mut end = TITLE_STACK_MAX_BYTES;
                while !t.is_char_boundary(end) {
                    end -= 1;
                }
                t.truncate(end);
            }
        }
        self.title_stack.push(title);
    }

    #[inline]
    fn pop_title(&mut self) {
        trace!("Attempting to pop title from stack...");

        if let Some(popped) = self.title_stack.pop() {
            trace!("Title '{popped:?}' popped from stack");
            self.set_title(popped);
        }
    }

    #[inline]
    fn text_area_size_pixels(&mut self) {
        self.event_proxy.send_event(Event::TextAreaSizeRequest(Arc::new(move |window_size| {
            let height = window_size.num_lines * window_size.cell_height;
            let width = window_size.num_cols * window_size.cell_width;
            format!("\x1b[4;{height};{width}t")
        })));
    }

    #[inline]
    fn text_area_size_chars(&mut self) {
        let text = format!("\x1b[8;{};{}t", self.screen_lines(), self.columns());
        self.event_proxy.send_event(Event::PtyWrite(text));
    }

    #[inline]
    fn copy_rect(&mut self, src: Rect1, dst_top: i64, dst_left: i64) {
        if self.emulation_level < 400 {
            return;
        }
        let Some((src_top, src_left, src_bottom, src_right)) = self.resolve_rect(src) else {
            return;
        };
        let (min_row, max_row, min_col, max_col) = self.rect_bounds();
        let dst_top1 = if dst_top <= 0 { 1 } else { dst_top };
        let dst_left1 = if dst_left <= 0 { 1 } else { dst_left };
        let dst_y = min_row.saturating_add(dst_top1 - 1);
        let dst_x = min_col.saturating_add(dst_left1 - 1);
        if dst_y > max_row || dst_x > max_col {
            return;
        }
        let dst_y = dst_y as usize;
        let dst_x = dst_x as usize;
        let copy_rows = (src_bottom - src_top + 1).min(max_row as usize - dst_y + 1);
        let copy_cols = (src_right - src_left + 1).min(max_col as usize - dst_x + 1);
        if copy_rows == 0 || copy_cols == 0 {
            return;
        }

        // Snapshot through a temporary buffer so overlapping source and destination copy cleanly.
        let mut buf = Vec::with_capacity(copy_rows * copy_cols);
        let mut row_bidi = Vec::with_capacity(copy_rows);
        for r in 0..copy_rows {
            let line = Line((src_top + r) as i32);
            let mut row_rtl = false;
            for c in 0..copy_cols {
                let mut cell = self.grid[line][Column(src_left + c)].clone();
                cell.flags.remove(Flags::WRAPLINE | Flags::LEADING_WIDE_CHAR_SPACER);
                let cut_left = c == 0 && cell.flags.contains(Flags::WIDE_CHAR_SPACER);
                let cut_right = c + 1 == copy_cols && cell.flags.contains(Flags::WIDE_CHAR);
                if cut_left || cut_right {
                    cell = Cell::blank_from(&cell);
                }
                if self.is_rtl.is_some_and(|f| f(cell.c)) {
                    row_rtl = true;
                }
                buf.push(cell);
            }
            let src_row = &self.grid[line];
            row_bidi.push((src_row.rtl && row_rtl, src_row.bidi_dir));
        }

        let dst_right = dst_x + copy_cols - 1;
        let whole_width = dst_x == 0 && copy_cols == self.columns();
        let mut iter = buf.into_iter();
        for (r, (src_rtl, src_dir)) in row_bidi.into_iter().enumerate() {
            let line = Line((dst_y + r) as i32);
            self.clear_split_wide_edges(line, dst_x, dst_right);
            self.grid[line].time = self.stamp;
            self.grid[line].alt = false;
            if self.bidi_explicit {
                self.grid[line].rtl = false;
                self.grid[line].bidi_dir = 0;
            } else if whole_width {
                self.grid[line].rtl = src_rtl;
                self.grid[line].bidi_dir = if src_rtl { src_dir } else { 0 };
            } else if src_rtl {
                self.grid[line].rtl = true;
                self.grid[line].bidi_dir = src_dir;
            }
            for c in dst_x..=dst_right {
                if let Some(cell) = iter.next() {
                    self.grid[line][Column(c)] = cell;
                }
            }
        }
        self.finish_rect_mutation(dst_y, dst_x, dst_y + copy_rows - 1, dst_right);
    }

    #[inline]
    fn fill_rect(&mut self, ch: u32, r: Rect1) {
        if self.emulation_level < 400 {
            return;
        }
        // Omitted or 0 fills with space, as in xterm (iTerm2 2b2223314).
        let ch = if ch == 0 { b' ' as u32 } else { ch };
        // Only printable GL (32..=126) and GR (160..=255) codes fill, checked before narrowing.
        if ch < 32 || (ch > 126 && ch < 160) || ch > 255 {
            return;
        }
        let Some(ch) = char::from_u32(ch) else {
            return;
        };
        let Some((top, left, bottom, right)) = self.resolve_rect(r) else {
            return;
        };
        let mapped = self.grid.cursor.charsets[self.active_charset].map(ch);
        let template = &self.grid.cursor.template;
        let fill = Cell {
            c: mapped,
            fg: template.fg,
            bg: template.bg,
            flags: template.flags | Flags::OCCUPIED,
            extra: template.extra.clone(),
        };
        for row_idx in top..=bottom {
            let line = Line(row_idx as i32);
            self.clear_split_wide_edges(line, left, right);
            self.grid[line].time = self.stamp;
            self.grid[line].alt = false;
            if self.bidi_explicit {
                self.grid[line].rtl = false;
                self.grid[line].bidi_dir = 0;
            }
            for cell in &mut self.grid[line][Column(left)..Column(right + 1)] {
                *cell = fill.clone();
            }
        }
        self.finish_rect_mutation(top, left, bottom, right);
    }

    #[inline]
    fn erase_rect(&mut self, r: Rect1) {
        if self.emulation_level < 400 {
            return;
        }
        let Some((top, left, bottom, right)) = self.resolve_rect(r) else {
            return;
        };
        let blank = Cell::blank_from(&self.grid.cursor.template);
        let whole_cols = left == 0 && right + 1 == self.columns();
        for row_idx in top..=bottom {
            let line = Line(row_idx as i32);
            self.clear_split_wide_edges(line, left, right);
            if whole_cols {
                self.grid[line].alt = false;
            }
            for cell in &mut self.grid[line][Column(left)..Column(right + 1)] {
                *cell = blank.clone();
            }
        }
        self.finish_rect_mutation(top, left, bottom, right);
    }

    #[inline]
    fn selective_erase_rect(&mut self, r: Rect1) {
        if self.emulation_level < 400 {
            return;
        }
        let Some((top, left, bottom, right)) = self.resolve_rect(r) else {
            return;
        };
        let honor = self.screen_protected_mode == ProtectedMode::Dec;
        let cols = self.columns();
        for row_idx in top..=bottom {
            let line = Line(row_idx as i32);
            for col in left..=right {
                if honor && self.grid[line][Column(col)].flags.contains(Flags::PROTECTED) {
                    continue;
                }
                if col <= 1
                    && (col == 0
                        || !(honor
                            && self.grid[line][Column(0)].flags.contains(Flags::PROTECTED)))
                    && self.grid[line][Column(0)].flags.contains(Flags::WIDE_CHAR)
                    && line > self.topmost_line()
                {
                    let last = self.last_column();
                    self.grid[line - 1i32][last].flags.remove(Flags::LEADING_WIDE_CHAR_SPACER);
                }
                if col == left
                    && self.grid[line][Column(col)].flags.contains(Flags::WIDE_CHAR_SPACER)
                    && col > 0
                    && !(honor && self.grid[line][Column(col - 1)].flags.contains(Flags::PROTECTED))
                {
                    self.grid[line][Column(col - 1)].clear_wide();
                }
                if col == right
                    && self.grid[line][Column(col)].flags.contains(Flags::WIDE_CHAR)
                    && col + 1 < cols
                    && !(honor && self.grid[line][Column(col + 1)].flags.contains(Flags::PROTECTED))
                {
                    self.grid[line][Column(col + 1)].flags.remove(Flags::WIDE_CHAR_SPACER);
                }
                self.grid[line][Column(col)].clear_content_keep_attrs();
            }
        }
        self.finish_rect_mutation(top, left, bottom, right);
    }

    #[inline]
    fn set_conformance_level(&mut self, level: u16) {
        if self.max_emulation_level < 200 || !(61..=65).contains(&level) {
            return;
        }
        self.soft_reset();
        self.emulation_level = (100 * (level - 60)).min(self.max_emulation_level);
    }

    #[inline]
    fn set_attr_change_extent(&mut self, stream: bool) {
        if self.emulation_level < 400 {
            return;
        }
        self.attr_stream_mode = stream;
    }

    #[inline]
    fn change_rect_attrs(&mut self, r: Rect1, attrs: &[u16]) {
        if self.emulation_level < 400 {
            return;
        }
        let mut clear = Flags::empty();
        let mut set = Flags::empty();
        for &attr in attrs {
            match attr {
                0 => {
                    clear |= Flags::BOLD | Flags::ALL_UNDERLINES | Flags::BLINK | Flags::INVERSE;
                    set.remove(Flags::BOLD | Flags::ALL_UNDERLINES | Flags::BLINK | Flags::INVERSE);
                },
                1 => {
                    clear.remove(Flags::BOLD);
                    set.insert(Flags::BOLD);
                },
                4 => {
                    clear.remove(Flags::UNDERLINE);
                    clear |= Flags::ALL_UNDERLINES - Flags::UNDERLINE;
                    set.remove(Flags::ALL_UNDERLINES);
                    set.insert(Flags::UNDERLINE);
                },
                5 => {
                    clear.remove(Flags::BLINK);
                    set.insert(Flags::BLINK);
                },
                7 => {
                    clear.remove(Flags::INVERSE);
                    set.insert(Flags::INVERSE);
                },
                22 => {
                    set.remove(Flags::BOLD);
                    clear.insert(Flags::BOLD);
                },
                24 => {
                    set.remove(Flags::ALL_UNDERLINES);
                    clear.insert(Flags::ALL_UNDERLINES);
                },
                25 => {
                    set.remove(Flags::BLINK);
                    clear.insert(Flags::BLINK);
                },
                27 => {
                    set.remove(Flags::INVERSE);
                    clear.insert(Flags::INVERSE);
                },
                _ => {},
            }
        }
        if clear.is_empty() && set.is_empty() {
            return;
        }
        self.walk_rect_attrs(r, |cell| {
            cell.flags = (cell.flags & !clear) | set;
        });
    }

    #[inline]
    fn reverse_rect_attrs(&mut self, r: Rect1, attrs: &[u16]) {
        if self.emulation_level < 400 {
            return;
        }
        let mut toggle = Flags::empty();
        for &attr in attrs {
            match attr {
                0 => toggle ^= Flags::BOLD | Flags::UNDERLINE | Flags::BLINK | Flags::INVERSE,
                1 => toggle ^= Flags::BOLD,
                4 => toggle ^= Flags::UNDERLINE,
                5 => toggle ^= Flags::BLINK,
                7 => toggle ^= Flags::INVERSE,
                _ => {},
            }
        }
        if toggle.is_empty() {
            return;
        }
        let simple = toggle - Flags::UNDERLINE;
        let toggle_underline = toggle.contains(Flags::UNDERLINE);
        self.walk_rect_attrs(r, |cell| {
            cell.flags.toggle(simple);
            if toggle_underline {
                if cell.flags.intersects(Flags::ALL_UNDERLINES) {
                    cell.flags.remove(Flags::ALL_UNDERLINES);
                } else {
                    cell.flags.insert(Flags::UNDERLINE);
                }
            }
        });
    }
}

/// The state of the [`Mode`] and [`PrivateMode`].
#[repr(u8)]
#[derive(Debug, Clone, Copy)]
enum ModeState {
    /// The mode is not supported.
    NotSupported = 0,
    /// The mode is currently set.
    Set = 1,
    /// The mode is currently not set.
    Reset = 2,
    /// The mode is permanently reset.
    PermanentlyReset = 4,
}

impl From<bool> for ModeState {
    fn from(value: bool) -> Self {
        if value { Self::Set } else { Self::Reset }
    }
}

/// Terminal version for escape sequence reports.
///
/// This returns the current terminal version as a unique number based on alacritty_terminal's
/// semver version. The different versions are padded to ensure that a higher semver version will
/// always report a higher version number.
#[cfg(test)]
fn version_number(mut version: &str) -> usize {
    if let Some(separator) = version.rfind('-') {
        version = &version[..separator];
    }

    let mut version_number = 0;

    let semver_versions = version.split('.');
    for (i, semver_version) in semver_versions.rev().enumerate() {
        let semver_number = semver_version.parse::<usize>().unwrap_or(0);
        version_number += usize::pow(100, i as u32) * semver_number;
    }

    version_number
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardType {
    Clipboard,
    Selection,
}

struct TabStops {
    tabs: Vec<bool>,
}

impl TabStops {
    /// Termurion patch: a stop every `width` columns (at least 1).
    #[inline]
    fn new(columns: usize, width: usize) -> TabStops {
        let width = width.max(1);
        TabStops { tabs: (0..columns).map(|i| i % width == 0).collect() }
    }

    /// Remove all tabstops.
    #[inline]
    fn clear_all(&mut self) {
        unsafe {
            ptr::write_bytes(self.tabs.as_mut_ptr(), 0, self.tabs.len());
        }
    }

    /// Increase tabstop capacity.
    // Termurion patch: `width` is the stop spacing (at least 1).
    #[inline]
    fn resize(&mut self, columns: usize, width: usize) {
        let width = width.max(1);
        let mut index = self.tabs.len();
        self.tabs.resize_with(columns, || {
            let is_tabstop = index % width == 0;
            index += 1;
            is_tabstop
        });
    }
}

impl Index<Column> for TabStops {
    type Output = bool;

    fn index(&self, index: Column) -> &bool {
        &self.tabs[index.0]
    }
}

impl IndexMut<Column> for TabStops {
    fn index_mut(&mut self, index: Column) -> &mut bool {
        self.tabs.index_mut(index.0)
    }
}

/// Terminal cursor rendering information.
#[derive(Copy, Clone, PartialEq, Eq)]
pub struct RenderableCursor {
    pub shape: CursorShape,
    pub point: Point,
}

impl RenderableCursor {
    fn new<T>(term: &Term<T>) -> Self {
        // Cursor position.
        let vi_mode = term.mode().contains(TermMode::VI);
        let mut point = if vi_mode { term.vi_mode_cursor.point } else { term.grid.cursor.point };
        if term.grid[point].flags.contains(Flags::WIDE_CHAR_SPACER) {
            point.column -= 1;
        }

        // Cursor shape.
        let shape = if !vi_mode && !term.mode().contains(TermMode::SHOW_CURSOR) {
            CursorShape::Hidden
        } else {
            term.cursor_style().shape
        };

        Self { shape, point }
    }
}

/// Visible terminal content.
///
/// This contains all content required to render the current terminal view.
pub struct RenderableContent<'a> {
    pub display_iter: GridIterator<'a, Cell>,
    pub selection: Option<SelectionRange>,
    pub cursor: RenderableCursor,
    pub display_offset: usize,
    pub colors: &'a color::Colors,
    pub mode: TermMode,
}

impl<'a> RenderableContent<'a> {
    fn new<T>(term: &'a Term<T>) -> Self {
        Self {
            display_iter: term.grid().display_iter(),
            display_offset: term.grid().display_offset(),
            cursor: RenderableCursor::new(term),
            selection: term.selection.as_ref().and_then(|s| s.to_range(term)),
            colors: &term.colors,
            mode: *term.mode(),
        }
    }
}

/// Terminal test helpers.
pub mod test {
    use super::*;

    #[cfg(feature = "serde")]
    use serde::{Deserialize, Serialize};

    use crate::event::VoidListener;

    #[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
    pub struct TermSize {
        pub columns: usize,
        pub screen_lines: usize,
    }

    impl TermSize {
        pub fn new(columns: usize, screen_lines: usize) -> Self {
            Self { columns, screen_lines }
        }
    }

    impl Dimensions for TermSize {
        fn total_lines(&self) -> usize {
            self.screen_lines()
        }

        fn screen_lines(&self) -> usize {
            self.screen_lines
        }

        fn columns(&self) -> usize {
            self.columns
        }
    }

    /// Construct a terminal from its content as string.
    ///
    /// A `\n` will break line and `\r\n` will break line without wrapping.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use alacritty_terminal::term::test::mock_term;
    ///
    /// // Create a terminal with the following cells:
    /// //
    /// // [h][e][l][l][o] <- WRAPLINE flag set
    /// // [:][)][ ][ ][ ]
    /// // [t][e][s][t][ ]
    /// mock_term(
    ///     "\
    ///     hello\n:)\r\ntest",
    /// );
    /// ```
    pub fn mock_term(content: &str) -> Term<VoidListener> {
        let lines: Vec<&str> = content.split('\n').collect();
        let num_cols = lines
            .iter()
            .map(|line| line.chars().filter(|c| *c != '\r').map(|c| c.width().unwrap()).sum())
            .max()
            .unwrap_or(0);

        // Create terminal with the appropriate dimensions.
        let size = TermSize::new(num_cols, lines.len());
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Fill terminal with content.
        for (line, text) in lines.iter().enumerate() {
            let line = Line(line as i32);
            if !text.ends_with('\r') && line + 1 != lines.len() {
                term.grid[line][Column(num_cols - 1)].flags.insert(Flags::WRAPLINE);
            }

            let mut index = 0;
            for c in text.chars().take_while(|c| *c != '\r') {
                term.grid[line][Column(index)].c = c;

                // Handle fullwidth characters.
                let width = c.width().unwrap();
                if width == 2 {
                    term.grid[line][Column(index)].flags.insert(Flags::WIDE_CHAR);
                    term.grid[line][Column(index + 1)].flags.insert(Flags::WIDE_CHAR_SPACER);
                }

                index += width;
            }
        }

        term
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::mem;

    use crate::event::VoidListener;
    use crate::grid::{Grid, Scroll};
    use crate::index::{Column, Point, Side};
    use crate::selection::{Selection, SelectionType};
    use crate::term::cell::{Cell, Flags};
    use crate::term::test::TermSize;
    use crate::vte::ansi::{self, CharsetIndex, Handler, StandardCharset};

    #[test]
    fn scroll_display_page_up() {
        let size = TermSize::new(5, 10);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Create 11 lines of scrollback.
        for _ in 0..20 {
            term.newline();
        }

        // Scrollable amount to top is 11.
        term.scroll_display(Scroll::PageUp);
        assert_eq!(term.vi_mode_cursor.point, Point::new(Line(-1), Column(0)));
        assert_eq!(term.grid.display_offset(), 10);

        // Scrollable amount to top is 1.
        term.scroll_display(Scroll::PageUp);
        assert_eq!(term.vi_mode_cursor.point, Point::new(Line(-2), Column(0)));
        assert_eq!(term.grid.display_offset(), 11);

        // Scrollable amount to top is 0.
        term.scroll_display(Scroll::PageUp);
        assert_eq!(term.vi_mode_cursor.point, Point::new(Line(-2), Column(0)));
        assert_eq!(term.grid.display_offset(), 11);
    }

    #[test]
    fn scroll_display_page_down() {
        let size = TermSize::new(5, 10);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Create 11 lines of scrollback.
        for _ in 0..20 {
            term.newline();
        }

        // Change display_offset to topmost.
        term.grid_mut().scroll_display(Scroll::Top);
        term.vi_mode_cursor = ViModeCursor::new(Point::new(Line(-11), Column(0)));

        // Scrollable amount to bottom is 11.
        term.scroll_display(Scroll::PageDown);
        assert_eq!(term.vi_mode_cursor.point, Point::new(Line(-1), Column(0)));
        assert_eq!(term.grid.display_offset(), 1);

        // Scrollable amount to bottom is 1.
        term.scroll_display(Scroll::PageDown);
        assert_eq!(term.vi_mode_cursor.point, Point::new(Line(0), Column(0)));
        assert_eq!(term.grid.display_offset(), 0);

        // Scrollable amount to bottom is 0.
        term.scroll_display(Scroll::PageDown);
        assert_eq!(term.vi_mode_cursor.point, Point::new(Line(0), Column(0)));
        assert_eq!(term.grid.display_offset(), 0);
    }

    #[test]
    fn simple_selection_works() {
        let size = TermSize::new(5, 5);
        let mut term = Term::new(Config::default(), &size, VoidListener);
        let grid = term.grid_mut();
        for i in 0..4 {
            if i == 1 {
                continue;
            }

            grid[Line(i)][Column(0)].c = '"';

            for j in 1..4 {
                grid[Line(i)][Column(j)].c = 'a';
            }

            grid[Line(i)][Column(4)].c = '"';
        }
        grid[Line(2)][Column(0)].c = ' ';
        grid[Line(2)][Column(4)].c = ' ';
        grid[Line(2)][Column(4)].flags.insert(Flags::WRAPLINE);
        grid[Line(3)][Column(0)].c = ' ';

        // Multiple lines contain an empty line.
        term.selection = Some(Selection::new(
            SelectionType::Simple,
            Point { line: Line(0), column: Column(0) },
            Side::Left,
        ));
        if let Some(s) = term.selection.as_mut() {
            s.update(Point { line: Line(2), column: Column(4) }, Side::Right);
        }
        assert_eq!(term.selection_to_string(), Some(String::from("\"aaa\"\n\n aaa ")));

        // A wrapline.
        term.selection = Some(Selection::new(
            SelectionType::Simple,
            Point { line: Line(2), column: Column(0) },
            Side::Left,
        ));
        if let Some(s) = term.selection.as_mut() {
            s.update(Point { line: Line(3), column: Column(4) }, Side::Right);
        }
        assert_eq!(term.selection_to_string(), Some(String::from(" aaa  aaa\"")));
    }

    #[test]
    fn semantic_selection_works() {
        let size = TermSize::new(5, 3);
        let mut term = Term::new(Config::default(), &size, VoidListener);
        let mut grid: Grid<Cell> = Grid::new(3, 5, 0);
        for i in 0..5 {
            for j in 0..2 {
                grid[Line(j)][Column(i)].c = 'a';
            }
        }
        grid[Line(0)][Column(0)].c = '"';
        grid[Line(0)][Column(3)].c = '"';
        grid[Line(1)][Column(2)].c = '"';
        grid[Line(0)][Column(4)].flags.insert(Flags::WRAPLINE);

        let mut escape_chars = String::from("\"");

        mem::swap(&mut term.grid, &mut grid);
        mem::swap(&mut term.config.semantic_escape_chars, &mut escape_chars);

        {
            term.selection = Some(Selection::new(
                SelectionType::Semantic,
                Point { line: Line(0), column: Column(1) },
                Side::Left,
            ));
            assert_eq!(term.selection_to_string(), Some(String::from("aa")));
        }

        {
            term.selection = Some(Selection::new(
                SelectionType::Semantic,
                Point { line: Line(0), column: Column(4) },
                Side::Left,
            ));
            assert_eq!(term.selection_to_string(), Some(String::from("aaa")));
        }

        {
            term.selection = Some(Selection::new(
                SelectionType::Semantic,
                Point { line: Line(1), column: Column(1) },
                Side::Left,
            ));
            assert_eq!(term.selection_to_string(), Some(String::from("aaa")));
        }
    }

    #[test]
    fn line_selection_works() {
        let size = TermSize::new(5, 1);
        let mut term = Term::new(Config::default(), &size, VoidListener);
        let mut grid: Grid<Cell> = Grid::new(1, 5, 0);
        for i in 0..5 {
            grid[Line(0)][Column(i)].c = 'a';
        }
        grid[Line(0)][Column(0)].c = '"';
        grid[Line(0)][Column(3)].c = '"';

        mem::swap(&mut term.grid, &mut grid);

        term.selection = Some(Selection::new(
            SelectionType::Lines,
            Point { line: Line(0), column: Column(3) },
            Side::Left,
        ));
        assert_eq!(term.selection_to_string(), Some(String::from("\"aa\"a\n")));
    }

    #[test]
    fn block_selection_works() {
        let size = TermSize::new(5, 5);
        let mut term = Term::new(Config::default(), &size, VoidListener);
        let grid = term.grid_mut();
        for i in 1..4 {
            grid[Line(i)][Column(0)].c = '"';

            for j in 1..4 {
                grid[Line(i)][Column(j)].c = 'a';
            }

            grid[Line(i)][Column(4)].c = '"';
        }
        grid[Line(2)][Column(2)].c = ' ';
        grid[Line(2)][Column(4)].flags.insert(Flags::WRAPLINE);
        grid[Line(3)][Column(4)].c = ' ';

        term.selection = Some(Selection::new(
            SelectionType::Block,
            Point { line: Line(0), column: Column(3) },
            Side::Left,
        ));

        // The same column.
        if let Some(s) = term.selection.as_mut() {
            s.update(Point { line: Line(3), column: Column(3) }, Side::Right);
        }
        assert_eq!(term.selection_to_string(), Some(String::from("\na\na\na")));

        // The first column.
        if let Some(s) = term.selection.as_mut() {
            s.update(Point { line: Line(3), column: Column(0) }, Side::Left);
        }
        assert_eq!(term.selection_to_string(), Some(String::from("\n\"aa\n\"a\n\"aa")));

        // The last column.
        if let Some(s) = term.selection.as_mut() {
            s.update(Point { line: Line(3), column: Column(4) }, Side::Right);
        }
        assert_eq!(term.selection_to_string(), Some(String::from("\na\"\na\"\na")));
    }

    /// Check that the grid can be serialized back and forth losslessly.
    ///
    /// This test is in the term module as opposed to the grid since we want to
    /// test this property with a T=Cell.
    #[test]
    #[cfg(feature = "serde")]
    fn grid_serde() {
        let grid: Grid<Cell> = Grid::new(24, 80, 0);
        let serialized = serde_json::to_string(&grid).expect("ser");
        let deserialized = serde_json::from_str::<Grid<Cell>>(&serialized).expect("de");

        assert_eq!(deserialized, grid);
    }

    #[test]
    fn input_line_drawing_character() {
        let size = TermSize::new(7, 17);
        let mut term = Term::new(Config::default(), &size, VoidListener);
        let cursor = Point::new(Line(0), Column(0));
        term.configure_charset(CharsetIndex::G0, StandardCharset::SpecialCharacterAndLineDrawing);
        term.input('a');

        assert_eq!(term.grid()[cursor].c, '▒');
    }

    #[test]
    fn clearing_viewport_keeps_history_position() {
        let size = TermSize::new(10, 20);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Create 10 lines of scrollback.
        for _ in 0..29 {
            term.newline();
        }

        // Change the display area.
        term.scroll_display(Scroll::Top);

        assert_eq!(term.grid.display_offset(), 10);

        // Clear the viewport.
        term.clear_screen(ansi::ClearMode::All);

        assert_eq!(term.grid.display_offset(), 10);
    }

    #[test]
    fn clearing_viewport_with_vi_mode_keeps_history_position() {
        let size = TermSize::new(10, 20);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Create 10 lines of scrollback.
        for _ in 0..29 {
            term.newline();
        }

        // Enable vi mode.
        term.toggle_vi_mode();

        // Change the display area and the vi cursor position.
        term.scroll_display(Scroll::Top);
        term.vi_mode_cursor.point = Point::new(Line(-5), Column(3));

        assert_eq!(term.grid.display_offset(), 10);

        // Clear the viewport.
        term.clear_screen(ansi::ClearMode::All);

        assert_eq!(term.grid.display_offset(), 10);
        assert_eq!(term.vi_mode_cursor.point, Point::new(Line(-5), Column(3)));
    }

    #[test]
    fn clearing_scrollback_resets_display_offset() {
        let size = TermSize::new(10, 20);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Create 10 lines of scrollback.
        for _ in 0..29 {
            term.newline();
        }

        // Change the display area.
        term.scroll_display(Scroll::Top);

        assert_eq!(term.grid.display_offset(), 10);

        // Clear the scrollback buffer.
        term.clear_screen(ansi::ClearMode::Saved);

        assert_eq!(term.grid.display_offset(), 0);
    }

    #[test]
    fn clearing_scrollback_sets_vi_cursor_into_viewport() {
        let size = TermSize::new(10, 20);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Create 10 lines of scrollback.
        for _ in 0..29 {
            term.newline();
        }

        // Enable vi mode.
        term.toggle_vi_mode();

        // Change the display area and the vi cursor position.
        term.scroll_display(Scroll::Top);
        term.vi_mode_cursor.point = Point::new(Line(-5), Column(3));

        assert_eq!(term.grid.display_offset(), 10);

        // Clear the scrollback buffer.
        term.clear_screen(ansi::ClearMode::Saved);

        assert_eq!(term.grid.display_offset(), 0);
        assert_eq!(term.vi_mode_cursor.point, Point::new(Line(0), Column(3)));
    }

    #[test]
    fn clear_saved_lines() {
        let size = TermSize::new(7, 17);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Add one line of scrollback.
        term.grid.scroll_up(&(Line(0)..Line(1)), 1);

        // Clear the history.
        term.clear_screen(ansi::ClearMode::Saved);

        // Make sure that scrolling does not change the grid.
        let mut scrolled_grid = term.grid.clone();
        scrolled_grid.scroll_display(Scroll::Top);

        // Truncate grids for comparison.
        scrolled_grid.truncate();
        term.grid.truncate();

        assert_eq!(term.grid, scrolled_grid);
    }

    #[test]
    fn vi_cursor_keep_pos_on_scrollback_buffer() {
        let size = TermSize::new(5, 10);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Create 11 lines of scrollback.
        for _ in 0..20 {
            term.newline();
        }

        // Enable vi mode.
        term.toggle_vi_mode();

        term.scroll_display(Scroll::Top);
        term.vi_mode_cursor.point.line = Line(-11);

        term.linefeed();
        assert_eq!(term.vi_mode_cursor.point.line, Line(-12));
    }

    #[test]
    fn grow_lines_updates_active_cursor_pos() {
        let mut size = TermSize::new(100, 10);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Create 10 lines of scrollback.
        for _ in 0..19 {
            term.newline();
        }
        assert_eq!(term.history_size(), 10);
        assert_eq!(term.grid.cursor.point, Point::new(Line(9), Column(0)));

        // Increase visible lines.
        size.screen_lines = 30;
        term.resize(size);

        assert_eq!(term.history_size(), 0);
        assert_eq!(term.grid.cursor.point, Point::new(Line(19), Column(0)));
    }

    #[test]
    fn grow_lines_updates_inactive_cursor_pos() {
        let mut size = TermSize::new(100, 10);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Create 10 lines of scrollback.
        for _ in 0..19 {
            term.newline();
        }
        assert_eq!(term.history_size(), 10);
        assert_eq!(term.grid.cursor.point, Point::new(Line(9), Column(0)));

        // Enter alt screen.
        term.set_private_mode(NamedPrivateMode::SwapScreenAndSetRestoreCursor.into());

        // Increase visible lines.
        size.screen_lines = 30;
        term.resize(size);

        // Leave alt screen.
        term.unset_private_mode(NamedPrivateMode::SwapScreenAndSetRestoreCursor.into());

        assert_eq!(term.history_size(), 0);
        assert_eq!(term.grid.cursor.point, Point::new(Line(19), Column(0)));
    }

    #[test]
    fn shrink_lines_updates_active_cursor_pos() {
        let mut size = TermSize::new(100, 10);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Create 10 lines of scrollback.
        for _ in 0..19 {
            term.newline();
        }
        assert_eq!(term.history_size(), 10);
        assert_eq!(term.grid.cursor.point, Point::new(Line(9), Column(0)));

        // Increase visible lines.
        size.screen_lines = 5;
        term.resize(size);

        assert_eq!(term.history_size(), 15);
        assert_eq!(term.grid.cursor.point, Point::new(Line(4), Column(0)));
    }

    #[test]
    fn shrink_lines_updates_inactive_cursor_pos() {
        // Per Termurion patch 24 the alternate screen keeps scrollback by default, so the 5 rows the
        // shrink pushes off the alternate screen join the main history on leaving (15 + 5).
        // Without it (upstream), only the main screen's own 5 rows are added.
        for (alt_scrollback, history) in [(true, 20), (false, 15)] {
            let mut size = TermSize::new(100, 10);
            let mut term = Term::new(Config::default(), &size, VoidListener);
            term.set_alt_scrollback(alt_scrollback);

            // Create 10 lines of scrollback.
            for _ in 0..19 {
                term.newline();
            }
            assert_eq!(term.history_size(), 10);
            assert_eq!(term.grid.cursor.point, Point::new(Line(9), Column(0)));

            // Enter alt screen.
            term.set_private_mode(NamedPrivateMode::SwapScreenAndSetRestoreCursor.into());

            // Increase visible lines.
            size.screen_lines = 5;
            term.resize(size);

            // Leave alt screen.
            term.unset_private_mode(NamedPrivateMode::SwapScreenAndSetRestoreCursor.into());

            assert_eq!(term.history_size(), history, "alt scrollback {alt_scrollback}");
            assert_eq!(term.grid.cursor.point, Point::new(Line(4), Column(0)));
        }
    }

    #[test]
    fn damage_public_usage() {
        let size = TermSize::new(10, 10);
        let mut term = Term::new(Config::default(), &size, VoidListener);
        // Reset terminal for partial damage tests since it's initialized as fully damaged.
        term.reset_damage();

        // Test that we damage input form [`Term::input`].

        let left = term.grid.cursor.point.column.0;
        term.input('d');
        term.input('a');
        term.input('m');
        term.input('a');
        term.input('g');
        term.input('e');
        let right = term.grid.cursor.point.column.0;

        let mut damaged_lines = match term.damage() {
            TermDamage::Full => panic!("Expected partial damage, however got Full"),
            TermDamage::Partial(damaged_lines) => damaged_lines,
        };
        assert_eq!(damaged_lines.next(), Some(LineDamageBounds { line: 0, left, right }));
        assert_eq!(damaged_lines.next(), None);
        term.reset_damage();

        // Create scrollback.
        for _ in 0..20 {
            term.newline();
        }

        match term.damage() {
            TermDamage::Full => (),
            TermDamage::Partial(_) => panic!("Expected Full damage, however got Partial "),
        };
        term.reset_damage();

        term.scroll_display(Scroll::Delta(10));
        term.reset_damage();

        // No damage when scrolled into viewport.
        for idx in 0..term.columns() {
            term.goto(idx as i32, idx);
        }
        let mut damaged_lines = match term.damage() {
            TermDamage::Full => panic!("Expected partial damage, however got Full"),
            TermDamage::Partial(damaged_lines) => damaged_lines,
        };
        assert_eq!(damaged_lines.next(), None);

        // Scroll back into the viewport, so we have 2 visible lines which terminal can write
        // to.
        term.scroll_display(Scroll::Delta(-2));
        term.reset_damage();

        term.goto(0, 0);
        term.goto(1, 0);
        term.goto(2, 0);
        let display_offset = term.grid().display_offset();
        let mut damaged_lines = match term.damage() {
            TermDamage::Full => panic!("Expected partial damage, however got Full"),
            TermDamage::Partial(damaged_lines) => damaged_lines,
        };
        assert_eq!(
            damaged_lines.next(),
            Some(LineDamageBounds { line: display_offset, left: 0, right: 0 })
        );
        assert_eq!(
            damaged_lines.next(),
            Some(LineDamageBounds { line: display_offset + 1, left: 0, right: 0 })
        );
        assert_eq!(damaged_lines.next(), None);
    }

    #[test]
    fn damage_cursor_movements() {
        let size = TermSize::new(10, 10);
        let mut term = Term::new(Config::default(), &size, VoidListener);
        let num_cols = term.columns();
        // Reset terminal for partial damage tests since it's initialized as fully damaged.
        term.reset_damage();

        term.goto(1, 1);

        // NOTE While we can use `[Term::damage]` to access terminal damage information, in the
        // following tests we will be accessing `term.damage.lines` directly to avoid adding extra
        // damage information (like cursor and Vi cursor), which we're not testing.

        assert_eq!(term.damage.lines[0], LineDamageBounds { line: 0, left: 0, right: 0 });
        assert_eq!(term.damage.lines[1], LineDamageBounds { line: 1, left: 1, right: 1 });
        term.damage.reset(num_cols);

        term.move_forward(3);
        assert_eq!(term.damage.lines[1], LineDamageBounds { line: 1, left: 1, right: 4 });
        term.damage.reset(num_cols);

        term.move_backward(8);
        assert_eq!(term.damage.lines[1], LineDamageBounds { line: 1, left: 0, right: 4 });
        term.goto(5, 5);
        term.damage.reset(num_cols);

        term.backspace();
        term.backspace();
        assert_eq!(term.damage.lines[5], LineDamageBounds { line: 5, left: 3, right: 5 });
        term.damage.reset(num_cols);

        term.move_up(1);
        assert_eq!(term.damage.lines[5], LineDamageBounds { line: 5, left: 3, right: 3 });
        assert_eq!(term.damage.lines[4], LineDamageBounds { line: 4, left: 3, right: 3 });
        term.damage.reset(num_cols);

        term.move_down(1);
        term.move_down(1);
        assert_eq!(term.damage.lines[4], LineDamageBounds { line: 4, left: 3, right: 3 });
        assert_eq!(term.damage.lines[5], LineDamageBounds { line: 5, left: 3, right: 3 });
        assert_eq!(term.damage.lines[6], LineDamageBounds { line: 6, left: 3, right: 3 });
        term.damage.reset(num_cols);

        term.wrapline();
        assert_eq!(term.damage.lines[6], LineDamageBounds { line: 6, left: 3, right: 3 });
        assert_eq!(term.damage.lines[7], LineDamageBounds { line: 7, left: 0, right: 0 });
        term.move_forward(3);
        term.move_up(1);
        term.damage.reset(num_cols);

        term.linefeed();
        assert_eq!(term.damage.lines[6], LineDamageBounds { line: 6, left: 3, right: 3 });
        assert_eq!(term.damage.lines[7], LineDamageBounds { line: 7, left: 3, right: 3 });
        term.damage.reset(num_cols);

        term.carriage_return();
        assert_eq!(term.damage.lines[7], LineDamageBounds { line: 7, left: 0, right: 3 });
        term.damage.reset(num_cols);

        term.erase_chars(5);
        assert_eq!(term.damage.lines[7], LineDamageBounds { line: 7, left: 0, right: 5 });
        term.damage.reset(num_cols);

        term.delete_chars(3);
        let right = term.columns() - 1;
        assert_eq!(term.damage.lines[7], LineDamageBounds { line: 7, left: 0, right });
        term.move_forward(term.columns());
        term.damage.reset(num_cols);

        term.move_backward_tabs(1);
        assert_eq!(term.damage.lines[7], LineDamageBounds { line: 7, left: 8, right });
        term.save_cursor_position();
        term.goto(1, 1);
        term.damage.reset(num_cols);

        term.restore_cursor_position();
        assert_eq!(term.damage.lines[1], LineDamageBounds { line: 1, left: 1, right: 1 });
        assert_eq!(term.damage.lines[7], LineDamageBounds { line: 7, left: 8, right: 8 });
        term.damage.reset(num_cols);

        term.clear_line(ansi::LineClearMode::All);
        assert_eq!(term.damage.lines[7], LineDamageBounds { line: 7, left: 0, right });
        term.damage.reset(num_cols);

        term.clear_line(ansi::LineClearMode::Left);
        assert_eq!(term.damage.lines[7], LineDamageBounds { line: 7, left: 0, right: 8 });
        term.damage.reset(num_cols);

        term.clear_line(ansi::LineClearMode::Right);
        assert_eq!(term.damage.lines[7], LineDamageBounds { line: 7, left: 8, right });
        term.damage.reset(num_cols);

        term.reverse_index();
        assert_eq!(term.damage.lines[7], LineDamageBounds { line: 7, left: 8, right: 8 });
        assert_eq!(term.damage.lines[6], LineDamageBounds { line: 6, left: 8, right: 8 });
    }

    #[test]
    fn full_damage() {
        let size = TermSize::new(100, 10);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        assert!(term.damage.full);
        for _ in 0..20 {
            term.newline();
        }
        term.reset_damage();

        term.clear_screen(ansi::ClearMode::Above);
        assert!(term.damage.full);
        term.reset_damage();

        term.scroll_display(Scroll::Top);
        assert!(term.damage.full);
        term.reset_damage();

        // Sequential call to scroll display without doing anything shouldn't damage.
        term.scroll_display(Scroll::Top);
        assert!(!term.damage.full);
        term.reset_damage();

        term.set_options(Config::default());
        assert!(term.damage.full);
        term.reset_damage();

        term.scroll_down_relative(Line(5), 2);
        assert!(term.damage.full);
        term.reset_damage();

        term.scroll_up_relative(Line(3), 2);
        assert!(term.damage.full);
        term.reset_damage();

        term.deccolm();
        assert!(term.damage.full);
        term.reset_damage();

        term.decaln();
        assert!(term.damage.full);
        term.reset_damage();

        term.set_mode(NamedMode::Insert.into());
        // Just setting `Insert` mode shouldn't mark terminal as damaged.
        assert!(!term.damage.full);
        term.reset_damage();

        let color_index = 257;
        term.set_color(color_index, Rgb::default());
        assert!(term.damage.full);
        term.reset_damage();

        // Setting the same color once again shouldn't trigger full damage.
        term.set_color(color_index, Rgb::default());
        assert!(!term.damage.full);

        term.reset_color(color_index);
        assert!(term.damage.full);
        term.reset_damage();

        // We shouldn't trigger fully damage when cursor gets update.
        term.set_color(NamedColor::Cursor as usize, Rgb::default());
        assert!(!term.damage.full);

        // However requesting terminal damage should mark terminal as fully damaged in `Insert`
        // mode.
        let _ = term.damage();
        assert!(term.damage.full);
        term.reset_damage();

        term.unset_mode(NamedMode::Insert.into());
        assert!(term.damage.full);
        term.reset_damage();

        // Keep this as a last check, so we don't have to deal with restoring from alt-screen.
        term.swap_alt();
        assert!(term.damage.full);
        term.reset_damage();

        let size = TermSize::new(10, 10);
        term.resize(size);
        assert!(term.damage.full);
    }

    #[test]
    fn window_title() {
        let size = TermSize::new(7, 17);
        let mut term = Term::new(Config::default(), &size, VoidListener);

        // Title None by default.
        assert_eq!(term.title, None);

        // Title can be set.
        term.set_title(Some("Test".into()));
        assert_eq!(term.title, Some("Test".into()));

        // Title can be pushed onto stack.
        term.push_title();
        term.set_title(Some("Next".into()));
        assert_eq!(term.title, Some("Next".into()));
        assert_eq!(term.title_stack.first().unwrap(), &Some("Test".into()));

        // Title can be popped from stack and set as the window title.
        term.pop_title();
        assert_eq!(term.title, Some("Test".into()));
        assert!(term.title_stack.is_empty());

        // Title stack doesn't grow infinitely.
        for _ in 0..4097 {
            term.push_title();
        }
        assert_eq!(term.title_stack.len(), TITLE_STACK_MAX_DEPTH);

        // Termurion patch: nor does it hold big titles (13o, patch 22).
        term.set_title(Some("\u{e9}".repeat(1 << 19)));
        for _ in 0..4096 {
            term.push_title();
        }
        assert_eq!(term.title_stack.len(), TITLE_STACK_MAX_DEPTH);
        let bytes: usize = term.title_stack.iter().flatten().map(String::len).sum();
        assert!(bytes <= TITLE_STACK_MAX_DEPTH * TITLE_STACK_MAX_BYTES, "{bytes} bytes held");
        assert!(term.title_stack.last().unwrap().as_ref().is_some_and(|t| t.len() == TITLE_STACK_MAX_BYTES && t.starts_with('\u{e9}')));
        term.set_title(None);

        // Title and title stack reset when terminal state is reset.
        term.push_title();
        term.reset_state();
        assert_eq!(term.title, None);
        assert!(term.title_stack.is_empty());

        // Title stack pops back to default.
        term.title = None;
        term.push_title();
        term.set_title(Some("Test".into()));
        term.pop_title();
        assert_eq!(term.title, None);

        // Title can be reset to default.
        term.title = Some("Test".into());
        term.set_title(None);
        assert_eq!(term.title, None);
    }

    #[test]
    fn parse_cargo_version() {
        assert!(version_number(env!("CARGO_PKG_VERSION")) >= 10_01);
        assert_eq!(version_number("0.0.1-dev"), 1);
        assert_eq!(version_number("0.1.2-dev"), 1_02);
        assert_eq!(version_number("1.2.3-dev"), 1_02_03);
        assert_eq!(version_number("999.99.99"), 9_99_99_99);
    }
}
