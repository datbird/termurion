//! iTerm2's announcement bar: a strip across the top of a pane that tells the user
//! something or asks, with buttons on the right and a close box. Each pane keeps a queue;
//! the front bar shows.

use crate::layout::Rect;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bar {
    /// Which question this is; a second bar with the same id does not queue.
    pub id: String,
    pub text: String,
    pub buttons: Vec<String>,
    /// An important bar stays until answered; any other is dismissed by a key press.
    pub important: bool,
}

impl Bar {
    /// A button's title as shown: `_X` marks Alt+X and shows as X.
    pub fn label(&self, i: usize) -> String {
        self.buttons.get(i).map(|b| b.replacen('_', "", 1)).unwrap_or_default()
    }

    /// The button Alt+`letter` presses.
    pub fn shortcut(&self, letter: char) -> Option<usize> {
        let want = letter.to_ascii_uppercase();
        self.buttons.iter().position(|b| b.split_once('_').and_then(|(_, rest)| rest.chars().next()).is_some_and(|c| c.to_ascii_uppercase() == want))
    }

    /// The text as shown: a bar a key dismisses says so.
    pub fn shown_text(&self) -> String {
        if self.important { self.text.clone() } else { format!("{} Press any key to dismiss this message.", self.text) }
    }
}

#[derive(Default)]
pub struct Bars {
    queue: std::collections::VecDeque<Bar>,
}

impl Bars {
    /// Queues a bar. A waiting bar with the same id is replaced (its request is dropped)
    /// and returned.
    pub fn push(&mut self, bar: Bar) -> Option<Bar> {
        if let Some(old) = self.queue.iter_mut().find(|b| b.id == bar.id) {
            return Some(std::mem::replace(old, bar));
        }
        self.queue.push_back(bar);
        None
    }

    pub fn front(&self) -> Option<&Bar> {
        self.queue.front()
    }

    /// Queues a bar unless `cap` others already wait (a new id past the cap is refused, so
    /// output cannot pile up questions). The replaced bar, as `push`.
    pub fn push_capped(&mut self, bar: Bar, cap: usize) -> Result<Option<Bar>, Bar> {
        if self.queue.len() >= cap && !self.queue.iter().any(|b| b.id == bar.id) {
            return Err(bar);
        }
        Ok(self.push(bar))
    }

    pub fn pop(&mut self) -> Option<Bar> {
        self.queue.pop_front()
    }

    /// Whether a bar with this identifier waits.
    pub fn has(&self, id: &str) -> bool {
        self.queue.iter().any(|b| b.id == id)
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Keeps only the bars `keep` accepts (a question whose subject ended leaves).
    pub fn retain(&mut self, keep: impl FnMut(&Bar) -> bool) {
        self.queue.retain(keep);
    }

    pub fn remove_by_id(&mut self, id: &str) -> bool {
        let before = self.queue.len();
        self.queue.retain(|b| b.id != id);
        self.queue.len() != before
    }
}

/// Whether held modifiers make a letter a bar shortcut: Alt alone. (AltGr arrives as
/// Ctrl+Alt and types a character.)
pub fn shortcut_mods(alt: bool, ctrl: bool, shift: bool, win: bool) -> bool {
    alt && !ctrl && !shift && !win
}

/// Where the bar goes in a pane: its strip, and a rectangle per button (in button order,
/// right-aligned before the close box), and the close box.
pub struct Layout {
    pub bar: Rect,
    pub buttons: Vec<Rect>,
    pub close: Rect,
    /// Where the text may draw: the strip's left up to the first button (or the close box); the
    /// whole first row when the buttons are on a row of their own.
    pub text: Rect,
    /// The buttons sit on a second row below the text.
    pub stacked: bool,
    /// The text as drawn, one line per entry, wrapped to `text` (at most `MAX_TEXT_LINES`).
    pub lines: Vec<String>,
}

/// The most lines a bar's text takes (iTerm2's announcement view grows to three, "x\nx\nx").
pub const MAX_TEXT_LINES: usize = 3;

/// `text` wrapped at spaces to lines of at most `width` cells (a wide character takes two), a
/// longer word cut where a line ends. At most `max` lines: the last one keeps the rest, cut where it is drawn.
pub fn wrap(text: &str, width: usize, max: usize) -> Vec<String> {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let (width, max) = (width.max(1), max.max(1));
    let mut words: Vec<&str> = text.split(' ').filter(|w| !w.is_empty()).collect();
    let (mut lines, mut line, mut i) = (Vec::new(), String::new(), 0);
    while i < words.len() {
        if lines.len() + 1 == max {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(&words[i..].join(" "));
            break;
        }
        let (have, need) = (line.width(), words[i].width());
        if have == 0 && need > width {
            // As many whole characters as fit in the line's cells (at least one).
            let mut cells = 0;
            let at = words[i].char_indices().find(|(_, c)| {
                cells += c.width().unwrap_or(0);
                cells > width
            }).map_or(words[i].len(), |(b, _)| b.max(words[i].chars().next().map_or(1, char::len_utf8)));
            lines.push(words[i][..at].to_string());
            words[i] = &words[i][at..];
        } else if have == 0 {
            line.push_str(words[i]);
            i += 1;
        } else if have + 1 + need <= width {
            line.push(' ');
            line.push_str(words[i]);
            i += 1;
        } else {
            lines.push(std::mem::take(&mut line));
        }
    }
    lines.push(line);
    lines
}

/// The least room, in cells, the text keeps beside the buttons; narrower, the buttons go on a
/// row beneath it (iTerm2's 160 points, `kMinimumTextWidthBesideButtons`).
pub const MIN_TEXT_CELLS: f32 = 20.0;

/// Whether the buttons wait for a row of their own at this width: the text would have less than
/// `MIN_TEXT_CELLS` beside them.
pub fn stacked(bar: &Bar, area_w: f32, cell_w: f32) -> bool {
    if bar.buttons.is_empty() {
        return false;
    }
    // What `layout` leaves: the text starts a cell in, the close box takes two cells, a cell
    // sits before the buttons, and a cell between each.
    let n = bar.buttons.len() as f32;
    let widths: f32 = (0..bar.buttons.len()).map(|i| (bar.label(i).chars().count() as f32 + 2.0) * cell_w).sum();
    area_w - widths - (n + 3.0) * cell_w < MIN_TEXT_CELLS * cell_w
}

pub fn layout(bar: &Bar, area: Rect, cell: (f32, f32)) -> Layout {
    let stacked = stacked(bar, area.w, cell.0);
    let row = cell.1 + 8.0;
    let inner = Rect { x: 0.0, y: area.y + 2.0, w: 0.0, h: row - 4.0 };
    let close = Rect { x: area.x + area.w - 2.0 * cell.0, w: 2.0 * cell.0, ..inner };
    // Where the text may run: to the first button, or to the close box when the buttons are below.
    let n = bar.buttons.len() as f32;
    let widths: f32 = (0..bar.buttons.len()).map(|i| (bar.label(i).chars().count() as f32 + 2.0) * cell.0).sum();
    let text_end = if stacked || bar.buttons.is_empty() { close.x } else { close.x - cell.0 - widths - (n - 1.0) * cell.0 };
    // The text starts a cell in.
    let room = (((text_end - area.x) / cell.0).floor() as usize).saturating_sub(1);
    let lines = wrap(&bar.shown_text(), room, MAX_TEXT_LINES);
    let text_h = row + cell.1 * (lines.len() - 1) as f32;
    let h = if stacked { text_h + row } else { text_h };
    let strip = Rect { x: area.x, y: area.y, w: area.w, h };
    // Stacked, the buttons run along the row below the text from the right edge; beside the text
    // they sit in its middle, as iTerm2 centers them.
    let (inner, mut right) = if stacked { (Rect { y: area.y + text_h + 2.0, ..inner }, area.x + area.w - cell.0) } else { (Rect { y: area.y + ((text_h - row) / 2.0).floor() + 2.0, ..inner }, close.x - cell.0) };
    let mut buttons: Vec<Rect> = bar
        .buttons
        .iter()
        .enumerate()
        .rev()
        .map(|(i, _)| {
            let w = (bar.label(i).chars().count() as f32 + 2.0) * cell.0;
            right -= w;
            let r = Rect { x: right, w, ..inner };
            right -= cell.0;
            r
        })
        .collect();
    buttons.reverse();
    let text_end = if stacked { close.x } else { buttons.first().map_or(close.x, |b| b.x) };
    let text = Rect { w: (text_end - area.x).max(0.0), ..Rect { x: area.x, y: area.y, w: 0.0, h: text_h } };
    Layout { bar: strip, buttons, close, text, stacked, lines }
}

/// What a key press does to the pane's front bar: it goes to the pane (`Pass`), presses a button
/// (`Press`), or dismisses a bar that is not important (`Dismiss`, the key is spent). Only the
/// key that dismissed a bar is spent: the bar leaves the queue at once, so the keys typed after
/// it, while it slides away or later, reach the session (iTerm2 1314b06b3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyOutcome {
    Pass,
    Press(usize),
    Dismiss,
}

pub fn key_outcome(front: Option<&Bar>, shortcut: Option<usize>) -> KeyOutcome {
    match (front, shortcut) {
        (None, _) => KeyOutcome::Pass,
        (Some(_), Some(i)) => KeyOutcome::Press(i),
        (Some(bar), None) if bar.important => KeyOutcome::Pass,
        (Some(_), None) => KeyOutcome::Dismiss,
    }
}

/// What a click at (x, y) does: `Some(Some(i))` presses button i, `Some(None)` closes
/// the bar, `None` is not on a button.
pub fn hit(bar: &Bar, area: Rect, cell: (f32, f32), x: f32, y: f32) -> Option<Option<usize>> {
    let l = layout(bar, area, cell);
    if l.close.contains(x, y) {
        return Some(None);
    }
    l.buttons.iter().position(|r| r.contains(x, y)).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(id: &str, buttons: &[&str]) -> Bar {
        Bar { id: id.into(), text: "Share clipboard contents with app in terminal?".into(), buttons: buttons.iter().map(|b| b.to_string()).collect(), important: true }
    }

    const AREA: Rect = Rect { x: 100.0, y: 50.0, w: 800.0, h: 400.0 };
    const CELL: (f32, f32) = (8.0, 16.0);

    #[test]
    fn ended_questions_leave() {
        let mut bars = Bars::default();
        bars.push(bar("tmux-slow", &["OK"]));
        bars.push(bar("paste", &["Just Once"]));
        bars.push(bar("tmux-hung", &["Detach"]));
        bars.retain(|b| !b.id.starts_with("tmux-"));
        assert_eq!(bars.front().map(|b| b.id.as_str()), Some("paste"));
        bars.pop();
        assert!(bars.is_empty());
    }

    #[test]
    fn same_id_replaces_the_bar() {
        let mut bars = Bars::default();
        assert_eq!(bars.push(bar("paste", &["Just Once"])), None);
        assert_eq!(bars.push(bar("denied", &["OK"])), None);
        let replaced = bars.push(Bar { text: "newer".into(), ..bar("paste", &["Again"]) });
        assert_eq!(replaced.map(|b| b.buttons), Some(vec!["Just Once".to_string()]), "the older request is dropped");
        assert_eq!(bars.front().map(|b| b.text.as_str()), Some("newer"), "in the old one's place");
        bars.pop();
        assert_eq!(bars.front().map(|b| b.id.as_str()), Some("denied"));
        bars.pop();
        assert!(bars.is_empty());
    }

    #[test]
    fn alt_letter_presses_a_button() {
        let b = Bar { important: false, ..bar("p", &["Always _Allow", "Always _Deny", "Never"]) };
        assert_eq!(b.label(0), "Always Allow");
        assert_eq!(b.shortcut('d'), Some(1));
        assert_eq!(b.shortcut('A'), Some(0));
        assert_eq!(b.shortcut('n'), None, "no underscore, no shortcut");
        assert_eq!(b.shown_text(), "Share clipboard contents with app in terminal? Press any key to dismiss this message.");
        assert_eq!(bar("p", &[]).shown_text(), "Share clipboard contents with app in terminal?", "important bars stay until answered");
        let l = layout(&b, AREA, CELL);
        assert_eq!(l.buttons[0].w, (12.0 + 2.0) * 8.0, "the shown title's width");
    }

    #[test]
    fn buttons_lay_out_right_to_left() {
        let b = bar("paste", &["Just Once", "Always", "Never"]);
        let l = layout(&b, AREA, CELL);
        assert_eq!(l.bar, Rect { x: 100.0, y: 50.0, w: 800.0, h: 24.0 });
        assert_eq!(l.close.x + l.close.w, 900.0, "close box at the right edge");
        assert_eq!(l.buttons.len(), 3);
        assert!(l.buttons[0].x < l.buttons[1].x && l.buttons[1].x < l.buttons[2].x, "in order");
        assert!(l.buttons[2].x + l.buttons[2].w <= l.close.x, "before the close box");
        assert_eq!(l.buttons[0].w, (9.0 + 2.0) * 8.0, "label width plus a cell each side");
    }

    #[test]
    fn clicks_hit_buttons_and_close() {
        let b = bar("paste", &["Just Once", "Always"]);
        let l = layout(&b, AREA, CELL);
        let mid = |r: Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let (x, y) = mid(l.buttons[1]);
        assert_eq!(hit(&b, AREA, CELL, x, y), Some(Some(1)));
        let (x, y) = mid(l.close);
        assert_eq!(hit(&b, AREA, CELL, x, y), Some(None));
        assert_eq!(hit(&b, AREA, CELL, 110.0, 60.0), None, "on the text");
        assert_eq!(hit(&b, AREA, CELL, 110.0, 200.0), None, "below the bar");
    }

    /// iTerm2 3.7.7beta2: a bar too narrow to keep 160 points of text beside its buttons puts them on
    /// a row beneath the text, and a hit on them still presses the right one.
    #[test]
    fn narrow_announcements_put_buttons_below() {
        let b = bar("resize", &["_Allow Once", "_Open Settings"]);
        let wide = layout(&b, AREA, CELL);
        assert!(!wide.stacked && wide.bar.h == 24.0, "room for the text beside the buttons");
        assert_eq!(wide.text.w, wide.buttons[0].x - AREA.x, "the text runs to the first button");
        let narrow_area = Rect { w: 300.0, ..AREA };
        let l = layout(&b, narrow_area, CELL);
        assert!(l.stacked, "300 wide leaves the text under 20 cells");
        // The text wraps to the row's width (HC-L6), and the buttons take a row beneath it.
        let text_h = 24.0 + CELL.1 * (l.lines.len() - 1) as f32;
        assert_eq!(l.bar.h, text_h + 24.0, "the text's rows and the buttons' row");
        assert!(l.buttons.iter().all(|r| r.y >= narrow_area.y + text_h && r.y + r.h <= narrow_area.y + l.bar.h), "all on the row below the text");
        assert!(l.buttons.iter().all(|r| r.x >= narrow_area.x && r.x + r.w <= narrow_area.x + narrow_area.w), "inside the bar");
        assert!(l.buttons[0].x < l.buttons[1].x, "in order");
        assert!(l.close.y + l.close.h <= narrow_area.y + 24.0, "the close box stays on the first row");
        assert_eq!(l.text.w, l.close.x - narrow_area.x, "the text has the whole first row");
        let mid = |r: Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let (x, y) = mid(l.buttons[1]);
        assert_eq!(hit(&b, narrow_area, CELL, x, y), Some(Some(1)));
        // No buttons, nothing to stack; the break is exactly 20 cells of text.
        assert!(!layout(&bar("x", &[]), Rect { w: 100.0, ..AREA }, CELL).stacked);
        let one = bar("one", &["OK"]);
        let edge = |w: f32| stacked(&one, w, 8.0);
        // OK is four cells wide: its cells, four of margins, and 20 cells of text.
        let room = 8.0 * 4.0 + 8.0 * 4.0 + 8.0 * 20.0;
        assert!(edge(room - 1.0) && !edge(room), "20 cells of text beside the buttons decide");
    }

    /// HC-L6: text that does not fit beside the buttons wraps onto more lines (up to three, as
    /// iTerm2's announcement view grows to "x\nx\nx"), and the bar grows with it, so no button
    /// covers the text.
    #[test]
    fn long_text_wraps_instead_of_running_under_the_buttons() {
        let b = Bar { text: "A control sequence attempted to change the current profile. Allow this in the future?".into(), ..bar("profile", &["Always _Allow", "Always _Deny"]) };
        let one = layout(&b, Rect { w: 1600.0, ..AREA }, CELL);
        assert_eq!((one.lines.len(), one.bar.h), (1, 24.0), "room for it all: one line, as before");
        let area = Rect { w: 600.0, ..AREA };
        let l = layout(&b, area, CELL);
        assert!(!l.stacked, "600 wide keeps 20 cells beside the buttons");
        assert!(l.lines.len() > 1, "{:?}", l.lines);
        let room = ((l.text.w - CELL.0) / CELL.0).floor() as usize;
        for line in &l.lines {
            assert!(line.chars().count() <= room, "{line:?} is wider than its {room} cells");
        }
        assert_eq!(l.lines.join(" "), b.shown_text(), "nothing is lost when it fits in three lines");
        assert_eq!(l.bar.h, 24.0 + CELL.1 * (l.lines.len() - 1) as f32, "a cell of height per extra line");
        assert!(l.text.h >= CELL.1 * l.lines.len() as f32);
        assert!(l.buttons.iter().all(|r| r.y >= l.bar.y && r.y + r.h <= l.bar.y + l.bar.h), "the buttons stay inside the bar");
        // Stacked, the buttons go below the wrapped text.
        let narrow = Rect { w: 300.0, ..AREA };
        let s = layout(&b, narrow, CELL);
        assert!(s.stacked && s.lines.len() == 3, "{:?}", s.lines);
        assert!(s.buttons.iter().all(|r| r.y >= s.text.y + s.text.h), "below the text");
        assert_eq!(s.bar.h, 24.0 + 2.0 * CELL.1 + 24.0);
        let mid = |r: Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let (x, y) = mid(s.buttons[1]);
        assert_eq!(hit(&b, narrow, CELL, x, y), Some(Some(1)));
        // A word longer than a line is cut where the line ends.
        assert_eq!(wrap("abcdefghij kl", 4, 3), vec!["abcd", "efgh", "ij kl"]);
        assert_eq!(wrap("one two three four", 3, 2), vec!["one", "two three four"], "the last line keeps the rest (cut when drawn)");
        assert_eq!(wrap("", 10, 3), vec![""]);
        // R1 M6: the room is cells, so a wide character takes two (as the grid draws it).
        assert_eq!(wrap("\u{4e2d}\u{6587}\u{5b57} ab", 5, 3), vec!["\u{4e2d}\u{6587}", "\u{5b57} ab"]);
        assert_eq!(wrap("\u{4e2d}\u{6587}\u{5b57}\u{4e2d}", 5, 3), vec!["\u{4e2d}\u{6587}", "\u{5b57}\u{4e2d}"], "a long word is cut by cells, never inside a character");
    }

    /// iTerm2 1314b06b3: a bar a key dismisses is spent by that one key; the keys typed next, while
    /// the bar would have slid away, reach the session.
    #[test]
    fn keys_typed_while_an_announcement_slides_away_are_kept() {
        let mut bars = Bars::default();
        bars.push(Bar { important: false, ..bar("clear", &[]) });
        let mut sent = Vec::new();
        for key in "echo LOSTTEST4".chars() {
            match key_outcome(bars.front(), None) {
                KeyOutcome::Dismiss => {
                    bars.pop();
                }
                KeyOutcome::Pass => sent.push(key),
                KeyOutcome::Press(_) => unreachable!("no shortcut was typed"),
            }
        }
        assert_eq!(sent.iter().collect::<String>(), "cho LOSTTEST4", "only the key that dismissed it is spent");
        // An important bar keeps the keyboard out of its way, and a shortcut presses its button.
        let important = bar("asked", &["_Yes"]);
        assert_eq!(key_outcome(Some(&important), None), KeyOutcome::Pass);
        assert_eq!(key_outcome(Some(&important), important.shortcut('y')), KeyOutcome::Press(0));
        assert_eq!(key_outcome(None, None), KeyOutcome::Pass);
    }

    #[test]
    fn bars_cap_new_questions() {
        let mut bars = Bars::default();
        for i in 0..4 {
            assert!(bars.push_capped(bar(&format!("q{i}"), &[]), 4).is_ok());
        }
        assert!(bars.push_capped(bar("q9", &[]), 4).is_err(), "a fifth question is refused");
        assert!(bars.push_capped(bar("q1", &["new"]), 4).is_ok(), "the same question may still replace its bar");
    }

    #[test]
    fn bar_shortcuts_need_alt_alone() {
        assert!(shortcut_mods(true, false, false, false));
        assert!(!shortcut_mods(true, true, false, false), "AltGr is Ctrl+Alt");
        assert!(!shortcut_mods(true, false, true, false));
        assert!(!shortcut_mods(true, false, false, true));
        assert!(!shortcut_mods(false, false, false, false));
    }
}
