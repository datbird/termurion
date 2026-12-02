//! iTerm2's folds: a run of lines collapses into one summary line in the buffer.

use alacritty_terminal::grid::Row;
use alacritty_terminal::index::Column;
use alacritty_terminal::term::cell::{Cell, Flags};
use unicode_width::UnicodeWidthChar;

/// The summary line for a fold as text: the start of the first line, " …N lines… ", and the
/// start of the last, fitted to `cols` characters (just "…" when even the middle does not fit).
pub fn summary_text(first: &str, last: &str, n: usize, cols: usize) -> String {
    let mid = marker(n, cols);
    let m = mid.chars().count();
    if cols == 0 {
        return String::new();
    }
    let avail = cols.saturating_sub(m);
    let (f, l) = (first.trim_end(), last.trim());
    let (fl, ll) = (f.chars().count(), l.chars().count());
    let (take_f, take_l) = if fl + ll <= avail { (fl, ll) } else {
        let half = avail / 2;
        let take_l = ll.min(half);
        ((avail - take_l).min(fl), take_l)
    };
    let head: String = f.chars().take(take_f).collect();
    let tail: String = l.chars().take(take_l).collect();
    format!("{head}{mid}{tail}").trim_end().to_string()
}

/// The count marker; a bare ellipsis when it and 10 more cells do not fit in `cols`.
fn marker(n: usize, cols: usize) -> String {
    let mid = format!(" \u{2026}{n} lines\u{2026} ");
    if mid.chars().count() + 10 > cols { "\u{2026}".into() } else { mid }
}

/// A cell of the muted part of a summary (the count marker and the last line).
fn muted(c: char) -> Cell {
    let mut cell = Cell::default();
    cell.c = c;
    cell.flags.insert(Flags::DIM | Flags::ITALIC);
    cell
}

/// The summary row for a fold (b4e21eb62): the first line keeps its own colors and styles, only
/// the count marker and the last line are muted. It is one row of `cols` cells and always draws
/// single width: a wrap flag on the first line is dropped, and a wide character keeps its spacer
/// but no line attribute carries over.
pub fn summary(first: &Row<Cell>, last: &str, n: usize, cols: usize) -> Row<Cell> {
    let mut out: Row<Cell> = Row::new(cols);
    let mid = marker(n, cols);
    let m = mid.chars().count();
    if cols == 0 {
        return out;
    }
    let avail = cols.saturating_sub(m);
    // The first line's characters, each with the cells it takes, trailing blanks off.
    let mut units: Vec<Vec<Cell>> = Vec::new();
    let mut c = 0;
    while c < first.len() {
        let cell = &first[Column(c)];
        let wide = cell.flags.contains(Flags::WIDE_CHAR) && c + 1 < first.len();
        let mut unit = vec![if cell.image().is_some() { Cell::default() } else { cell.clone() }];
        if wide {
            unit.push(first[Column(c + 1)].clone());
        }
        c += unit.len();
        if !cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            units.push(unit);
        }
    }
    while units.last().is_some_and(|u| u.len() == 1 && matches!(u[0].c, ' ' | '\0') && u[0].zerowidth().is_none() && u[0].bg == Cell::default().bg) {
        units.pop();
    }
    let tail: Vec<(char, usize)> = last.trim().chars().filter_map(|ch| ch.width().filter(|w| *w > 0).map(|w| (ch, w))).collect();
    let (fl, ll) = (units.iter().map(Vec::len).sum::<usize>(), tail.iter().map(|t| t.1).sum::<usize>());
    let (take_f, take_l) = if fl + ll <= avail { (fl, ll) } else {
        let half = avail / 2;
        let take_l = ll.min(half);
        ((avail - take_l).min(fl), take_l)
    };
    let mut at = 0;
    for unit in units {
        if at + unit.len() > take_f {
            break;
        }
        for cell in unit {
            out[Column(at)] = cell;
            out[Column(at)].flags.remove(Flags::WRAPLINE);
            at += 1;
        }
    }
    for ch in mid.chars() {
        out[Column(at)] = muted(ch);
        at += 1;
    }
    let mut used = 0;
    for (ch, w) in tail {
        if used + w > take_l || at + w > cols {
            break;
        }
        out[Column(at)] = muted(ch);
        if w == 2 {
            out[Column(at)].flags.insert(Flags::WIDE_CHAR);
            out[Column(at + 1)] = muted(' ');
            out[Column(at + 1)].flags.insert(Flags::WIDE_CHAR_SPACER);
        }
        at += w;
        used += w;
    }
    out
}

/// Fold All's caption: when the first command ran, the first and last commands (20
/// characters each), and the line count.
pub fn fold_all_caption(time: &str, first_cmd: &str, last_cmd: &str, n: usize, cols: usize) -> String {
    let cut = |s: &str| s.chars().take(20).collect::<String>();
    let head = format!("{time} {}", cut(first_cmd));
    let tail = if last_cmd == first_cmd { String::new() } else { cut(last_cmd) };
    summary_text(&head, &tail, n, cols)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_fits_the_width() {
        assert_eq!(summary_text("cargo build", "Finished", 12, 80), "cargo build …12 lines… Finished");
        let s = summary_text(&"a".repeat(100), &"b".repeat(100), 3, 40);
        assert_eq!(s.chars().count(), 40);
        assert!(s.starts_with("aaaa") && s.contains(" …3 lines… ") && s.ends_with("bbb"), "{s}");
        assert_eq!(summary_text("x", "y", 1000, 8), "x…y", "a narrow pane keeps a bare ellipsis");
        assert_eq!(summary_text("a", "  b", 3, 80), "a …3 lines… b", "leading blanks of the last line go");
        assert_eq!(fold_all_caption("10:04:05", "cargo build --release --all", "ls", 90, 80), "10:04:05 cargo build --releas …90 lines… ls");
        assert_eq!(fold_all_caption("10:04:05", "ls", "ls", 9, 80), "10:04:05 ls …9 lines…");
    }

    fn row(text: &str, cols: usize) -> Row<Cell> {
        let mut r: Row<Cell> = Row::new(cols);
        for (i, ch) in text.chars().enumerate() {
            r[Column(i)].c = ch;
        }
        r
    }

    fn text(r: &Row<Cell>) -> String {
        (0..r.len()).map(|c| r[Column(c)].c).collect::<String>().trim_end().to_string()
    }

    /// b4e21eb62: the first line keeps its colors, the marker and last line are muted, and
    /// the text is what the plain summary says.
    #[test]
    fn a_fold_keeps_the_first_lines_colors() {
        use alacritty_terminal::vte::ansi::{Color, NamedColor};
        let mut first = row("$ cargo build", 40);
        for c in 0..13 {
            first[Column(c)].fg = Color::Named(NamedColor::Red);
            first[Column(c)].bg = Color::Named(NamedColor::Blue);
        }
        first[Column(39)].flags.insert(Flags::WRAPLINE);
        let out = summary(&first, "Finished", 12, 40);
        assert_eq!(out.len(), 40);
        assert_eq!(text(&out), summary_text("$ cargo build", "Finished", 12, 40));
        assert_eq!(out[Column(0)].fg, Color::Named(NamedColor::Red));
        assert_eq!(out[Column(0)].bg, Color::Named(NamedColor::Blue));
        assert!(!out[Column(0)].flags.contains(Flags::DIM));
        let mark = 13;
        assert_eq!(out[Column(mark)].c, ' ');
        assert!(out[Column(mark + 1)].flags.contains(Flags::DIM | Flags::ITALIC));
        assert_eq!(out[Column(mark + 1)].fg, Cell::default().fg);
        let last = (0..out.len()).rfind(|c| out[Column(*c)].c != ' ').unwrap();
        assert!(out[Column(last)].flags.contains(Flags::DIM | Flags::ITALIC));
        assert!((0..out.len()).all(|c| !out[Column(c)].flags.contains(Flags::WRAPLINE)), "one single row");
    }

    #[test]
    fn a_wide_first_line_keeps_its_spacers_and_the_summary_fits() {
        let mut first = row("", 20);
        first[Column(0)].c = '\u{4e2d}';
        first[Column(0)].flags.insert(Flags::WIDE_CHAR);
        first[Column(1)].flags.insert(Flags::WIDE_CHAR_SPACER);
        first[Column(2)].c = 'x';
        let out = summary(&first, "end", 3, 20);
        assert_eq!(out.len(), 20);
        assert!(out[Column(0)].flags.contains(Flags::WIDE_CHAR) && out[Column(1)].flags.contains(Flags::WIDE_CHAR_SPACER));
        assert_eq!(out[Column(2)].c, 'x');
        // Too narrow for the marker and 10 more cells: a bare ellipsis between the two lines.
        assert_eq!(text(&summary(&first, "end", 3000, 6)), "\u{4e2d} x\u{2026}en");
        assert_eq!(text(&summary(&row("ab", 20), "  cd", 3, 20)), "ab\u{2026}cd");
        assert_eq!(text(&summary(&row("ab", 40), "  cd", 3, 40)), "ab \u{2026}3 lines\u{2026} cd", "leading blanks of the last line go");
    }
}
