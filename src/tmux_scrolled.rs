//! tmux's count of the lines that scrolled from a pane's screen into its history since the
//! screen was last cleared (`hscrolled` in tmux's grid). A pane that grows gets at most that
//! many lines back and blank rows for the rest, so ours has to stop there too, or the screen
//! and cursor no longer match tmux's (iTerm2's TmuxScrolledLinesTracker, cc651f091).
//!
//! The count is approximate where the two histories differ (another limit, history kept when
//! tmux cleared its own). `scroll-on-clear` is read when the pane is set up.

use alacritty_terminal::term::cell::{Cell, Flags};

/// A count this large is more rows than any screen brings back, so a rewrap stops adjusting it
/// there, which keeps a resize from reading a long history.
const REFLOW_WALK_LIMIT: u64 = 1000;

/// A row as tmux stores it: the cells in use and whether it wraps onto the next.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Row {
    pub used: usize,
    pub wrapped: bool,
}

/// What a resize needs of the screen as it is before it.
pub struct Reflow<'a> {
    pub cursor_row: usize,
    pub history: usize,
    /// Rows from the oldest of the history down through the screen, at the old width.
    pub row: &'a dyn Fn(usize) -> Option<Row>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tracker {
    /// None when unknown: then nothing limits what a grow brings back.
    pub known: Option<u64>,
    pub scroll_on_clear: bool,
    /// The screen's count of rows scrolled off, as of the last update.
    top: u64,
}

impl Default for Tracker {
    fn default() -> Tracker {
        Tracker { known: None, scroll_on_clear: true, top: 0 }
    }
}

impl Tracker {
    /// From the pane's state at attach: `#{history_scrolled}` counts for tmux's main screen at
    /// the pane's size, so it holds only when the pane was loaded at that size. In the
    /// alternate screen (`alt`, tmux's `#{alternate_saved_width}` and height, 0 when the server
    /// does not say) the main screen has the saved size instead (eaaae16e5, eb8050926).
    pub fn from_attach(history_scrolled: Option<u64>, loaded_at_tmux_size: bool, alt: Option<(u16, u16)>, pane_size: (u16, u16)) -> Tracker {
        let applies = match alt {
            None => loaded_at_tmux_size,
            Some(saved) => saved == pane_size,
        };
        Tracker { known: history_scrolled.filter(|_| applies), ..Default::default() }
    }

    /// The screen's scroll counter as it is now: what `catch_up` measures from.
    pub fn start_at(&mut self, top: u64) {
        self.top = top;
    }

    /// Lines that scrolled into history.
    pub fn on_scroll(&mut self, n: u64) {
        if let Some(k) = &mut self.known {
            *k = k.saturating_add(n);
        }
    }

    pub fn catch_up(&mut self, top: u64) {
        self.on_scroll(top.saturating_sub(self.top));
        self.top = top;
    }

    /// ED 2, ED 0 from home or RIS cleared the screen: tmux starts over only when it had
    /// something on it, and only with `scroll-on-clear`.
    pub fn on_clear(&mut self, screen_has_written_cell: bool) {
        if self.scroll_on_clear && screen_has_written_cell {
            self.known = Some(0);
        }
    }

    /// ED 3 or clear-history: nothing is left to bring back.
    pub fn on_history_cleared(&mut self) {
        self.known = Some(0);
    }

    pub fn forget(&mut self) {
        self.known = None;
    }

    /// The most lines a grow may bring back from history.
    pub fn cap_for_grow(&self) -> Option<u64> {
        self.known
    }

    /// The count after a resize from `old` to `new` (columns, rows), as tmux's screen_resize_y
    /// and then grid_reflow leave it.
    pub fn on_resize(&mut self, old: (u16, u16), new: (u16, u16), reflow: Reflow) {
        let Some(mut count) = self.known else { return };
        let mut history = reflow.history as u64;
        count = count.min(history);
        let (old_rows, new_rows) = (u64::from(old.1), u64::from(new.1));
        if new_rows < old_rows {
            // Rows below the cursor go first; the rest scroll into history.
            let below = old_rows.saturating_sub(reflow.cursor_row as u64 + 1);
            let pushed = old_rows - new_rows - below.min(old_rows - new_rows);
            count += pushed;
            history += pushed;
        } else {
            let pulled = (new_rows - old_rows).min(count);
            count -= pulled;
            history -= pulled;
        }
        count = count.min(history);
        if new.0 != old.0 {
            count = count_after_reflow(count, usize::from(new.0), reflow.row);
        }
        self.known = Some(count);
    }

    /// tmux never counts more lines than its history holds.
    pub fn clamp(&mut self, history: usize) {
        self.known = self.known.map(|k| k.min(history as u64));
    }
}

/// Rewraps rows as tmux's grid_reflow does and returns the count it ends with. tmux compares
/// the count with row numbers from the oldest row, so only the first rows can change it.
fn count_after_reflow(initial: u64, width: usize, row: &dyn Fn(usize) -> Option<Row>) -> u64 {
    let mut count = initial as usize;
    // Rows whose cells changed when a join took some of them, and rows a join used up.
    let mut changed: std::collections::HashMap<usize, Row> = Default::default();
    let mut dead: std::collections::HashSet<usize> = Default::default();
    // Rows added to the new grid so far.
    let mut target = 0usize;
    let mut yy = 0usize;
    while count as u64 <= REFLOW_WALK_LIMIT {
        let Some(current) = changed.get(&yy).copied().or_else(|| row(yy)) else { break };
        // A split only changes the count at a row up to it, a join only past the row it joins.
        if yy > count && target >= count {
            break;
        }
        if dead.contains(&yy) {
            yy += 1;
            continue;
        }
        // The row a join starts from and the width it has, if this row takes one.
        let mut join: Option<(usize, usize)> = None;
        if current.used == width {
            target += 1;
        } else if current.used > width {
            let lines = 1 + (current.used - 1) / width;
            target += lines;
            if yy <= count {
                count += lines - 1;
            }
            let last = current.used - (lines - 1) * width;
            if last < width && current.wrapped {
                join = Some((target - 1, last));
            }
        } else if current.wrapped {
            join = Some((target, current.used));
            target += 1;
        } else {
            target += 1;
        }
        if let Some((to, mut have)) = join {
            let (mut lines, mut from, mut want, mut wrapped) = (0, None, 0, true);
            loop {
                let line = yy + 1 + lines;
                let Some(next) = changed.get(&line).copied().or_else(|| row(line)) else { break };
                wrapped &= next.wrapped;
                if next.used == 0 {
                    if !wrapped {
                        break;
                    }
                    from = Some((line, next));
                    want = 0;
                    lines += 1;
                    continue;
                }
                if have + 1 > width {
                    break;
                }
                want = next.used.min(width - have);
                have += want;
                from = Some((line, next));
                lines += 1;
                if !wrapped || want != next.used || have == width {
                    break;
                }
            }
            if let Some((line, from)) = from.filter(|_| lines > 0) {
                let left = from.used - want;
                if left != 0 {
                    changed.insert(line, Row { used: left, ..from });
                    lines -= 1;
                }
                dead.extend(yy + 1..yy + 1 + lines);
                if count > to + lines {
                    count -= lines;
                } else if count > to {
                    count = to;
                }
            }
        }
        yy += 1;
    }
    count as u64
}

/// Whether tmux would count this cell's row as having content: it does once a character, even
/// a space, is written there (dcc098dbd). Erased cells hold nothing. tmux keeps images apart
/// from its grid (kitty's Unicode placeholders are text, and count). Before 3.6 a tab over
/// blank cells only moved tmux's cursor. DECDWL spacers do not exist here.
pub fn cell_counts(cell: &Cell, tmux_version: f64) -> bool {
    if cell.image().is_some() {
        return false;
    }
    if cell.c == '\t' {
        return cell.flags.contains(Flags::OCCUPIED) || tmux_version >= 3.6;
    }
    !cell.is_unoccupied()
}

fn counts_before_3_6(cell: &Cell) -> bool {
    cell_counts(cell, 3.5)
}

fn counts_from_3_6(cell: &Cell) -> bool {
    cell_counts(cell, 3.6)
}

/// `cell_counts` for a server, as the terminal takes it.
pub fn counter(tmux_version: f64) -> fn(&Cell) -> bool {
    if tmux_version >= 3.6 { counts_from_3_6 } else { counts_before_3_6 }
}

#[cfg(test)]
mod tests {
    use crate::screen::Screen;

    /// An 80x10 tmux pane on a 3.4 server whose count is known to be 0 (attached empty).
    fn pane(version: f64) -> Screen {
        let mut s = Screen::new(80, 10);
        s.set_tmux_pane(true);
        s.track_tmux_scrolled(&attach(version, Some(0), None, Some(true)), Some((80, 10)));
        s
    }

    fn attach(version: f64, history_scrolled: Option<u64>, alt: Option<(u16, u16)>, scroll_on_clear: Option<bool>) -> crate::tmux_state::Scrolled {
        crate::tmux_state::Scrolled { version, history_scrolled, alt, scroll_on_clear }
    }

    fn lines(s: &mut Screen, from: u32, to: u32) {
        for n in from..=to {
            s.feed(format!("line{n}\r\n").as_bytes());
        }
    }

    fn count(s: &mut Screen) -> Option<u64> {
        s.tmux_scrolled_count()
    }

    fn rows(s: &Screen) -> Vec<String> {
        s.all_text().trim_end_matches('\n').split('\n').map(String::from).collect()
    }

    fn visible(s: &Screen) -> Vec<String> {
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line};
        let g = s.term().grid();
        (0..g.screen_lines() as i32).map(|l| (0..g.columns()).map(|c| g[Line(l)][Column(c)].c).collect::<String>().trim_end().to_string()).collect()
    }

    #[test]
    fn grow_restores_only_lines_tmux_restores() {
        let mut s = pane(3.4);
        lines(&mut s, 1, 30);
        assert_eq!(count(&mut s), Some(21));
        // Cleared: the screen goes into history and tmux starts over.
        s.feed(b"\x1b[H\x1b[2Jprompt$ ");
        assert_eq!(count(&mut s), Some(0));
        s.resize(80, 20);
        assert_eq!(visible(&s)[0], "prompt$");
        assert_eq!(s.term().grid().cursor.point.line.0, 0, "no line comes back");
        // Three lines scroll after the clear: a grow brings back those alone.
        let mut s = pane(3.4);
        lines(&mut s, 1, 30);
        s.feed(b"\x1b[H\x1b[2J");
        lines(&mut s, 31, 42);
        assert_eq!(count(&mut s), Some(3));
        s.resize(80, 20);
        assert_eq!(&visible(&s)[..4], ["line31", "line32", "line33", "line34"]);
        assert_eq!(s.term().grid().cursor.point.line.0, 12);
        assert_eq!(count(&mut s), Some(0));
        assert!(rows(&s).contains(&"line1".to_string()), "the older history stays");
        // A shrink scrolls rows into history again, counted.
        s.resize(80, 10);
        assert_eq!(count(&mut s), Some(3));
    }

    /// At a full history the rows a grow leaves in it are not lost.
    #[test]
    fn grow_restores_nothing_and_keeps_a_full_history() {
        let mut s = pane(3.4);
        s.set_look(crate::screen::Look { scrollback: 20, ..Default::default() });
        lines(&mut s, 1, 60);
        s.feed(b"\x1b[H\x1b[2Jp");
        let before = rows(&s);
        s.resize(80, 15);
        assert_eq!(rows(&s), before);
    }

    #[test]
    fn clear_with_written_cell_resets_the_count() {
        for clear in [&b"\x1b[2J"[..], b"\x1b[H\x1b[J", b"\x1b[3J", b"\x1bc"] {
            let mut s = pane(3.4);
            lines(&mut s, 1, 15);
            s.feed(b" ");
            assert_eq!(count(&mut s), Some(6));
            s.feed(clear);
            assert_eq!(count(&mut s), Some(0), "{clear:?}");
        }
        // Clear Buffer and Clear Scrollback Buffer.
        for scrollback_only in [false, true] {
            let mut s = pane(3.4);
            lines(&mut s, 1, 15);
            s.clear(scrollback_only);
            assert_eq!(count(&mut s), Some(0));
        }
        // ED 3 the person is asked about: tmux has cleared its history whatever the answer.
        let mut s = pane(3.4);
        s.set_rules(crate::emu::Rules { clear_history: None, ..Default::default() });
        lines(&mut s, 1, 15);
        s.feed(b"\x1b[3J");
        assert_eq!(count(&mut s), Some(0));
    }

    #[test]
    fn clear_of_a_blank_screen_keeps_the_count() {
        let mut s = pane(3.4);
        lines(&mut s, 1, 15);
        // Twelve line feeds more: nothing written is left on the screen, erased colors too.
        s.feed(&b"\n".repeat(12));
        s.feed(b"\x1b[41m\x1b[2K\x1b[0m");
        assert_eq!(count(&mut s), Some(18));
        s.feed(b"\x1b[2J");
        assert_eq!(count(&mut s), Some(18), "and the colored row the clear moved is not counted");
        // Without scroll-on-clear tmux moves nothing and keeps its count.
        let mut s = pane(3.4);
        s.track_tmux_scrolled(&attach(3.4, Some(4), None, Some(false)), Some((80, 10)));
        s.feed(b"text\x1b[2J");
        assert_eq!(count(&mut s), Some(4));
    }

    #[test]
    fn tab_cells_count_from_3_6() {
        for (version, expected) in [(3.4, Some(6)), (3.6, Some(0))] {
            let mut s = pane(version);
            lines(&mut s, 1, 15);
            s.feed(b"\x1b[2J\x1b[H");
            s.track_tmux_scrolled(&attach(version, Some(6), None, Some(true)), Some((80, 10)));
            s.feed(b"\t\x1b[2J");
            assert_eq!(count(&mut s), expected, "tmux {version}");
        }
        // A tab over a written space leaves a written cell on any server.
        let mut s = pane(3.4);
        s.track_tmux_scrolled(&attach(3.4, Some(6), None, Some(true)), Some((80, 10)));
        s.feed(b" \r\t\x1b[2J");
        assert_eq!(count(&mut s), Some(0));
    }

    /// A double-width line's spacers are not cells here: erased, the row holds nothing.
    #[test]
    fn dwl_spacers_do_not_count() {
        let mut s = pane(3.4);
        s.track_tmux_scrolled(&attach(3.4, Some(6), None, Some(true)), Some((80, 10)));
        s.feed(b"\x1b#6AB\r\x1b[2K\x1b[2J");
        assert_eq!(count(&mut s), Some(6));
    }

    #[test]
    fn alternate_screen_is_not_counted() {
        let mut s = pane(3.4);
        lines(&mut s, 1, 15);
        s.feed(b"\x1b[?1049h");
        lines(&mut s, 1, 40);
        s.feed(b"\x1b[2J\x1b[?1049l");
        assert_eq!(count(&mut s), Some(6), "neither its scrolls nor its clears");
        // A resize while it shows leaves the count unknown, as iTerm2 does.
        s.feed(b"\x1b[?1049h");
        s.resize(80, 20);
        s.feed(b"\x1b[?1049l");
        assert_eq!(count(&mut s), None);
    }

    /// The option is in place before the pending output, which may clear the screen.
    #[test]
    fn scroll_on_clear_option_is_read_before_pending_output() {
        let mut p = crate::pane::Pane::tmux(5, 1, 3, 80, 10);
        let open = crate::tmux_controller::PaneOpen {
            w: 80,
            h: 10,
            restore: b"text".to_vec(),
            scrolled: attach(3.4, Some(4), None, Some(false)),
            ..Default::default()
        };
        p.tmux_restore(&open);
        p.feed_output(b"\x1b[2J");
        assert_eq!(p.screen().tmux_scrolled_count(), Some(4));
    }

    #[test]
    fn history_scrolled_from_attach_is_used_at_the_loaded_size() {
        let mut s = pane(3.4);
        s.track_tmux_scrolled(&attach(3.4, Some(7), None, None), Some((80, 10)));
        assert_eq!(count(&mut s), Some(7));
        s.track_tmux_scrolled(&attach(3.4, Some(7), None, None), Some((80, 24)));
        assert_eq!(count(&mut s), None, "a count for another size");
    }

    #[test]
    fn history_scrolled_unknown_without_the_format() {
        let mut s = pane(3.4);
        s.track_tmux_scrolled(&attach(3.4, None, None, None), Some((80, 10)));
        lines(&mut s, 1, 30);
        assert_eq!(count(&mut s), None);
        s.resize(80, 20);
        assert_eq!(visible(&s)[0], "line12", "every line that fits comes back");
    }

    #[test]
    fn alternate_saved_size_equal_keeps_the_count() {
        for (saved, expected) in [((80, 10), Some(7)), ((80, 24), None), ((0, 0), None)] {
            let mut s = pane(3.4);
            s.track_tmux_scrolled(&attach(3.4, Some(7), Some(saved), None), Some((80, 10)));
            assert_eq!(count(&mut s), expected, "{saved:?}");
        }
    }

    /// tmux's rule when lines wrap or join: the count follows the rows before it.
    #[test]
    fn a_new_width_rewraps_the_count() {
        let mut s = pane(3.4);
        for n in 1..=15 {
            s.feed(format!("{n:02}{}\r\n", "x".repeat(58)).as_bytes());
        }
        assert_eq!(count(&mut s), Some(6));
        s.resize(40, 10);
        // tmux counts every split row up to its growing count, so here the whole new history.
        assert_eq!(count(&mut s), Some(21));
        s.resize(80, 10);
        assert_eq!(count(&mut s), Some(6));
    }
}
