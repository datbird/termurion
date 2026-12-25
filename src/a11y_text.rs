//! What VoiceOver (macOS) and Orca (Linux, AT-SPI) read: each shown pane's visible text, its
//! cursor, its title and its lock, as an AccessKit tree, and what is spoken on top of the tree.
//! Pure, so it is tested on every OS. The text comes from `access` (the model UI Automation reads
//! on Windows); the adapters that hand the tree to the system are `platform::{macos,linux}::a11y`.
//!
//! The tree follows iTerm2's views: a text area labeled "shell" per pane
//! (`iTermTextViewAccessibilityHelper.m:321-339`), its title bar's text and the lock mark described
//! as "Pane is locked" (`SessionTitleView.m:89-91`), and the tab bar's tabs.

use std::collections::HashMap;

use accesskit::{Live, Node, NodeId, Rect, Role, TextPosition, TextSelection, Tree, TreeId, TreeUpdate};

use crate::access::{self, Event};
use crate::platform::a11y::{PaneSnapshot, WindowSnapshot};

/// A pane's text area label (`iTermTextViewAccessibilityHelper.m:338`).
pub const TEXT_LABEL: &str = "shell";

/// One pane as a screen reader reads it: the rows on screen (no newlines), the cursor as (row in
/// `lines`, character in that row), the title its title bar shows, and whether it is locked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneText {
    pub lines: Vec<String>,
    pub cursor: (usize, usize),
    pub title: String,
    pub locked: bool,
}

fn row_string(t: &access::Text, row: usize) -> String {
    let (start, end) = access::line_range(t, row);
    let mut s = String::from_utf16_lossy(&t.text[start..end]);
    if s.ends_with('\n') {
        s.pop();
    }
    s
}

/// The visible rows of a snapshot's text and the cursor among them: a cursor above the rows on
/// screen sits at the first one's start, one below at the last one's end.
pub fn pane_text(p: &PaneSnapshot) -> PaneText {
    let t = &p.text;
    let rows = t.breaks.len();
    let first = p.first_visible_row.min(rows);
    let end = first.saturating_add(p.visible_rows).min(rows);
    let lines: Vec<String> = (first..end).map(|r| row_string(t, r)).collect();
    let at = p.cursor.min(t.text.len());
    let row = access::line_of(t, at);
    let (start, _) = access::line_range(t, row);
    let col = String::from_utf16_lossy(&t.text[start.min(at)..at]).chars().filter(|c| *c != '\n').count();
    let cursor = if lines.is_empty() || row < first {
        (0, 0)
    } else if row >= end {
        (lines.len() - 1, lines[lines.len() - 1].chars().count())
    } else {
        (row - first, col)
    };
    PaneText { lines, cursor, title: p.title.clone(), locked: p.locked }
}

/// What a locked pane's lock mark says (`SessionTitleView.LockAccessibility`).
pub fn lock_label(locked: bool) -> Option<&'static str> {
    locked.then_some(crate::pane_title::LOCK_ACCESSIBILITY)
}

/// What is spoken when a pane's lock changes: the lock's description when a pane seen unlocked
/// becomes locked. A pane first seen locked says nothing (its lock mark carries it), nor does unlocking.
pub fn lock_announcement(was: Option<bool>, now: bool) -> Option<&'static str> {
    (was == Some(false)).then(|| lock_label(now)).flatten()
}

/// The cursor line, read once each time the cursor moves to another line.
#[derive(Clone, Debug, Default)]
pub struct CursorLine {
    last: Option<i64>,
}

impl CursorLine {
    /// `abs` is the cursor's absolute line. The line's text (spaces trimmed) when the cursor is on
    /// another line than at the last call; None the first time, on the same line, or on a blank one.
    pub fn moved(&mut self, abs: i64, t: &PaneText) -> Option<String> {
        let before = self.last.replace(abs);
        if before.is_none_or(|b| b == abs) {
            return None;
        }
        let line = access::trimmed(t.lines.get(t.cursor.0)?);
        (!line.is_empty()).then_some(line)
    }

    /// Something else already read this line (the output that brought the cursor here).
    pub fn note(&mut self, abs: i64) {
        self.last = Some(abs);
    }
}

/// The most characters one text run holds: AccessKit indexes a run's words with a byte, and a
/// row's newline takes one more.
const RUN: usize = 254;

const ROOT: NodeId = NodeId(1);
const TABS: NodeId = NodeId(2);
const PANEL: NodeId = NodeId(3);

fn tab_node(i: usize) -> NodeId {
    NodeId(1 << 62 | (i as u64 & 0xffff_ffff))
}

fn said_node(seq: u64) -> NodeId {
    NodeId(1 << 61 | (seq & 0xffff_ffff_ffff))
}

/// A pane's nodes: part 0 its text area, 1 its title, 2 its lock, 3 on its text runs.
fn pane_node(pane: u64, part: u64) -> NodeId {
    NodeId(((pane & 0xf_ffff_ffff) + 1) << 24 | (part & 0xff_ffff))
}

/// The text area node of `pane` (the tree's focus when the pane has it).
pub fn text_node(pane: u64) -> NodeId {
    pane_node(pane, 0)
}

fn rect(r: (i32, i32, i32, i32), origin: (i32, i32)) -> Rect {
    Rect::new(f64::from(r.0 - origin.0), f64::from(r.1 - origin.1), f64::from(r.2 - origin.0), f64::from(r.3 - origin.1))
}

/// A row cut into runs of at most `RUN` characters: (first character, text).
fn runs_of(line: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return vec![(0, String::new())];
    }
    chars.chunks(RUN).enumerate().map(|(i, c)| (i * RUN, c.iter().collect())).collect()
}

fn text_run(value: &str, first_in_row: bool) -> Node {
    let mut n = Node::new(Role::TextRun);
    let lengths: Vec<u8> = value.chars().map(|c| c.len_utf8() as u8).collect();
    let chars: Vec<char> = value.chars().collect();
    let words: Vec<u8> = (0..chars.len()).filter(|&i| !chars[i].is_whitespace() && if i == 0 { !first_in_row } else { chars[i - 1].is_whitespace() }).map(|i| i as u8).collect();
    n.set_value(value);
    n.set_character_lengths(lengths);
    n.set_word_starts(words);
    n
}

/// One pane's nodes, in title bar order (title, lock) then its text area.
fn pane_nodes(p: &PaneSnapshot, win: (i32, i32), nodes: &mut Vec<(NodeId, Node)>) -> Vec<NodeId> {
    if let Some(label) = &p.label {
        let mut g = Node::new(Role::Group);
        g.set_label(label.as_str());
        g.set_bounds(rect(p.rect, win));
        nodes.push((text_node(p.id), g));
        return vec![text_node(p.id)];
    }
    let t = pane_text(p);
    let mut parts = Vec::new();
    if !t.title.is_empty() {
        let mut n = Node::new(Role::Label);
        n.set_value(t.title.as_str());
        nodes.push((pane_node(p.id, 1), n));
        parts.push(pane_node(p.id, 1));
    }
    if let Some(l) = lock_label(t.locked) {
        let mut n = Node::new(Role::Image);
        n.set_label(l);
        nodes.push((pane_node(p.id, 2), n));
        parts.push(pane_node(p.id, 2));
    }
    let mut area = Node::new(Role::Terminal);
    area.set_label(TEXT_LABEL);
    area.set_bounds(rect(p.rect, win));
    let lines = if t.lines.is_empty() { vec![String::new()] } else { t.lines.clone() };
    let mut kids = Vec::new();
    let mut caret = None;
    let (cw, ch) = (f64::from(p.cell.0), f64::from(p.cell.1));
    let (ox, oy) = (f64::from(p.origin.0 - win.0), f64::from(p.origin.1 - win.1));
    for (r, line) in lines.iter().enumerate() {
        let runs = runs_of(line);
        let last_row = r + 1 == lines.len();
        for (k, (start, text)) in runs.iter().enumerate() {
            let id = pane_node(p.id, 3 + kids.len() as u64);
            let last_run = k + 1 == runs.len();
            let value = if last_run && !last_row { format!("{text}\n") } else { text.clone() };
            let mut run = text_run(&value, k == 0);
            let y = oy + r as f64 * ch;
            run.set_bounds(Rect::new(ox + *start as f64 * cw, y, ox + (start + text.chars().count()) as f64 * cw, y + ch));
            // The caret: a run holds it from its first character to its end; past a row's text it is
            // on the newline, which is the row's last run's last character.
            if r == t.cursor.0 && caret.is_none() && (t.cursor.1 < start + text.chars().count() || last_run) {
                caret = Some(TextPosition { node: id, character_index: t.cursor.1.saturating_sub(*start).min(value.chars().count()) });
            }
            nodes.push((id, run));
            kids.push(id);
        }
    }
    area.set_children(kids);
    if let Some(c) = caret {
        area.set_text_selection(TextSelection { anchor: c, focus: c });
    }
    nodes.push((text_node(p.id), area));
    parts.push(text_node(p.id));
    parts
}

/// The whole tree of a window: its tabs, the shown tab's panes and the last thing spoken.
pub fn tree(w: &WindowSnapshot, said: Option<(u64, &str)>) -> TreeUpdate {
    let win = (w.rect.0, w.rect.1);
    let mut nodes = Vec::new();
    let mut root = Node::new(Role::Window);
    root.set_label(w.title.as_str());
    root.set_bounds(rect(w.rect, win));
    let mut tabs = Node::new(Role::TabList);
    let mut tab_ids = Vec::new();
    for (i, title) in w.tabs.iter().enumerate() {
        let mut tab = Node::new(Role::Tab);
        tab.set_label(title.as_str());
        tab.set_selected(i == w.active_tab);
        nodes.push((tab_node(i), tab));
        tab_ids.push(tab_node(i));
    }
    tabs.set_children(tab_ids);
    let mut panel = Node::new(Role::TabPanel);
    if let Some(t) = w.tabs.get(w.active_tab) {
        panel.set_label(t.as_str());
    }
    let mut panes = Vec::new();
    for p in &w.panes {
        panes.extend(pane_nodes(p, win, &mut nodes));
    }
    panel.set_children(panes);
    let mut kids = vec![TABS, PANEL];
    if let Some((seq, text)) = said {
        // A new node for each thing said: VoiceOver speaks a live node's value when it appears,
        // AT-SPI its name, so it carries both.
        let mut n = Node::new(Role::Label);
        n.set_value(text);
        n.set_label(text);
        n.set_live(Live::Assertive);
        nodes.push((said_node(seq), n));
        kids.push(said_node(seq));
    }
    root.set_children(kids);
    nodes.push((TABS, tabs));
    nodes.push((PANEL, panel));
    nodes.push((ROOT, root));
    // A browser pane's web view answers for its own focus.
    let focus = w.panes.iter().find(|p| p.focused && p.label.is_none()).map_or(ROOT, |p| text_node(p.id));
    TreeUpdate { nodes, tree: Some(Tree::new(ROOT)), tree_id: TreeId::ROOT, focus }
}

/// A window's screen reader state between publishes: the last snapshot, what each pane's cursor and
/// lock were, and the last thing spoken (in the next tree only, so a reader that comes later or a
/// later update never speaks it again). Nothing is spoken while no reader reads the window.
#[derive(Default)]
pub struct Speech {
    snap: WindowSnapshot,
    cursor: HashMap<u64, CursorLine>,
    locked: HashMap<u64, bool>,
    said: Option<(u64, String)>,
    pending: bool,
    seq: u64,
    reading: bool,
}

fn cursor_abs(p: &PaneSnapshot) -> i64 {
    p.first_line + access::line_of(&p.text, p.cursor) as i64
}

impl Speech {
    /// What was spoken last (its sequence number and text).
    pub fn said(&self) -> Option<(u64, &str)> {
        self.said.as_ref().map(|(n, s)| (*n, s.as_str()))
    }

    /// Whether a screen reader reads the window now (the adapter is active).
    pub fn set_reading(&mut self, on: bool) {
        self.reading = on;
    }

    fn say(&mut self, text: &str) -> bool {
        let text = access::trimmed(text);
        if text.is_empty() || !self.reading {
            return false;
        }
        self.seq += 1;
        self.said = Some((self.seq, text));
        self.pending = true;
        true
    }

    /// Takes a new snapshot; a pane that became locked is spoken.
    pub fn publish(&mut self, snap: WindowSnapshot) {
        for p in snap.panes.iter().filter(|p| p.label.is_none()) {
            let was = self.locked.insert(p.id, p.locked);
            if let Some(s) = lock_announcement(was, p.locked) {
                self.say(s);
            }
        }
        let shown = |id: &u64| snap.panes.iter().any(|p| p.id == *id);
        self.locked.retain(|id, _| shown(id));
        self.cursor.retain(|id, _| shown(id));
        self.snap = snap;
    }

    /// An event the pane's tracker raised: output and deletions are spoken, and when the focused
    /// pane's cursor reached another line, that line. True when something new is to be spoken.
    pub fn raise(&mut self, pane: u64, e: &Event) -> bool {
        let Some(p) = self.snap.panes.iter().find(|p| p.id == pane && p.label.is_none()) else { return false };
        if p.secure {
            return false;
        }
        let abs = cursor_abs(p);
        match e {
            Event::Announce(s) => {
                self.cursor.entry(pane).or_default().note(abs);
                self.say(s)
            }
            Event::AnnounceDeleted(s) => self.say(s),
            Event::SelectionChanged if p.focused => {
                // A cursor scrolled out of view is followed, not read.
                let shown = (p.first_visible_row..p.first_visible_row.saturating_add(p.visible_rows)).contains(&access::line_of(&p.text, p.cursor));
                let line = self.cursor.entry(pane).or_default().moved(abs, &pane_text(p)).filter(|_| shown);
                line.is_some_and(|l| self.say(&l))
            }
            _ => false,
        }
    }

    /// The tree to hand the adapter now; what was just spoken is in it once.
    pub fn tree(&mut self) -> TreeUpdate {
        let said = if std::mem::take(&mut self.pending) { self.said() } else { None };
        tree(&self.snap, said)
    }

    /// Whether any shown pane has the keyboard (the window is focused).
    pub fn focused(&self) -> bool {
        self.snap.panes.iter().any(|p| p.focused)
    }

    /// The window's rectangle at the last publish.
    pub fn rect(&self) -> (i32, i32, i32, i32) {
        self.snap.rect
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pane over `rows` (each char a cell), the last `visible` of them on screen, the cursor at
    /// (row, column) of the text.
    fn snap(id: u64, rows: &[&str], visible: usize, cursor: (usize, usize)) -> PaneSnapshot {
        // "~" is the spacer cell after a wide character.
        let r = access::Rows { rows: rows.iter().map(|s| (s.chars().map(|c| if c == '~' { String::new() } else { c.to_string() }).collect(), false)).collect(), cursor, first_line: 100 };
        let text = access::build(&r);
        let at = access::offset_of(&text, cursor.0, cursor.1);
        let n = text.breaks.len();
        PaneSnapshot { id, text, cursor: at, rect: (10, 20, 410, 220), cell: (8.0, 16.0), origin: (12, 24), first_visible_row: n.saturating_sub(visible), visible_rows: visible.min(n), focused: true, first_line: 100, title: "bash".into(), ..Default::default() }
    }

    fn window(panes: Vec<PaneSnapshot>) -> WindowSnapshot {
        WindowSnapshot { title: "Termurion".into(), rect: (10, 20, 410, 220), panes, tabs: vec!["one".into(), "two".into()], active_tab: 1 }
    }

    #[test]
    fn pane_text_matches_the_visible_grid() {
        // Five rows of history and screen, the last three on screen; trailing blanks are not text.
        let p = snap(1, &["old 1", "old 2", "$ ls   ", "a  b", "$ "], 3, (4, 2));
        let t = pane_text(&p);
        assert_eq!(t.lines, vec!["$ ls", "a  b", "$"]);
        assert_eq!(t.cursor, (2, 1), "past the row's text the cursor is at the row's end");
        assert_eq!((t.title.as_str(), t.locked), ("bash", false));
        // Wide and combining characters are characters, not cells; private-use glyphs are nothing.
        let p = snap(2, &["\u{4e2d}~x", "e\u{301}\u{e0b0}z"], 2, (1, 3));
        let t = pane_text(&p);
        assert_eq!(t.lines, vec!["\u{4e2d}x", "e\u{301}z"]);
        assert_eq!(t.cursor, (1, 2), "the cell after the private-use glyph is the third character");
        // A cursor scrolled below the screen sits at the last row's end; above it, at the start.
        let mut p = snap(3, &["a", "bc", "d"], 2, (2, 1));
        p.first_visible_row = 0;
        assert_eq!(pane_text(&p).cursor, (1, 2));
        p.first_visible_row = 1;
        p.cursor = 0;
        assert_eq!(pane_text(&p).cursor, (0, 0));
        // Every visible row is a text run under the pane's text area, newlines between rows, and the
        // caret is on the cursor's run.
        let w = window(vec![snap(1, &["old", "$ ls", "a b", "$ "], 3, (3, 2))]);
        let u = tree(&w, None);
        let node = |id: NodeId| u.nodes.iter().find(|(i, _)| *i == id).map(|(_, n)| n).unwrap();
        let area = node(text_node(1));
        assert_eq!((area.role(), area.label()), (Role::Terminal, Some(TEXT_LABEL)));
        let values: Vec<&str> = area.children().iter().map(|c| node(*c).value().unwrap()).collect();
        assert_eq!(values, vec!["$ ls\n", "a b\n", "$"]);
        let sel = area.text_selection().unwrap();
        assert_eq!((sel.focus.node, sel.focus.character_index), (area.children()[2], 1));
        assert_eq!(u.focus, text_node(1));
        let run = node(area.children()[1]);
        assert_eq!(run.character_lengths(), &[1, 1, 1, 1]);
        assert_eq!(run.word_starts(), &[2]);
        // Positions are in the window's own pixels.
        assert_eq!(run.bounds(), Some(Rect::new(2.0, 20.0, 26.0, 36.0)));
        // A row longer than a run splits; the caret at its end is on the newline.
        let long = "x".repeat(300);
        let w = window(vec![snap(1, &[&long, "y"], 2, (0, 300))]);
        let u = tree(&w, None);
        let area = u.nodes.iter().find(|(i, _)| *i == text_node(1)).unwrap().1.clone();
        let runs: Vec<String> = area.children().iter().map(|c| u.nodes.iter().find(|(i, _)| i == c).unwrap().1.value().unwrap().to_string()).collect();
        assert_eq!((runs[0].chars().count(), runs[1].chars().count(), runs[2].as_str()), (RUN, 300 - RUN + 1, "y"));
        let sel = area.text_selection().unwrap();
        assert_eq!((sel.focus.node, sel.focus.character_index), (area.children()[1], 300 - RUN));
        // The tabs are named and the shown one is selected; the panel carries its title.
        let tabs = node(TABS);
        assert_eq!(tabs.children().len(), 2);
        let w = window(vec![]);
        let u = tree(&w, None);
        let tab = |i| u.nodes.iter().find(|(id, _)| *id == tab_node(i)).unwrap().1.clone();
        assert_eq!((tab(0).label(), tab(0).is_selected(), tab(1).label(), tab(1).is_selected()), (Some("one"), Some(false), Some("two"), Some(true)));
        assert_eq!(u.focus, ROOT, "no pane has the keyboard");
    }

    #[test]
    fn cursor_line_change_is_announced_once() {
        let mut s = Speech::default();
        s.set_reading(true);
        s.publish(window(vec![snap(1, &["$ ls", "$ "], 2, (1, 2))]));
        assert!(!s.raise(1, &Event::SelectionChanged), "the first sight of a cursor reads nothing");
        // Up arrow to the line above: read once, however often the same state publishes.
        s.publish(window(vec![snap(1, &["$ ls", "$ "], 2, (0, 4))]));
        assert!(s.raise(1, &Event::SelectionChanged));
        assert_eq!(s.said().map(|(_, t)| t), Some("$ ls"));
        let n = s.said().unwrap().0;
        // It is in the next tree, and only that one.
        let live = |u: &TreeUpdate| u.nodes.iter().any(|(_, n)| n.live() == Some(Live::Assertive));
        assert!(live(&s.tree()) && !live(&s.tree()));
        s.publish(window(vec![snap(1, &["$ ls", "$ "], 2, (0, 1))]));
        assert!(!s.raise(1, &Event::SelectionChanged), "the same line moves along it, nothing new");
        assert!(!s.raise(1, &Event::TextChanged));
        assert_eq!(s.said().unwrap().0, n);
        // Output that brought the cursor down is read as output; the cursor's line is not read again.
        s.publish(window(vec![snap(1, &["$ ls", "a b", "$ x"], 3, (2, 3))]));
        assert!(s.raise(1, &Event::Announce("a b".into())));
        assert!(!s.raise(1, &Event::SelectionChanged));
        assert_eq!(s.said().map(|(_, t)| t), Some("a b"));
        // Scrolled back so the cursor's row is off screen: its move is followed, not read.
        let mut up = snap(1, &["$ ls", "a b", "$ x", "$ "], 4, (3, 2));
        up.visible_rows = 2;
        up.first_visible_row = 0;
        s.publish(window(vec![up]));
        assert!(!s.raise(1, &Event::SelectionChanged));
        // A pane without the keyboard, a pane at a password prompt and a blank line read nothing.
        let mut other = snap(2, &["$ ls", "$ "], 2, (1, 1));
        other.focused = false;
        let mut sec = snap(3, &["Password:"], 1, (0, 9));
        sec.secure = true;
        s.publish(window(vec![other.clone(), sec.clone()]));
        s.raise(2, &Event::SelectionChanged);
        other.cursor = 0;
        sec.cursor = 0;
        s.publish(window(vec![other, sec]));
        assert!(!s.raise(2, &Event::SelectionChanged) && !s.raise(3, &Event::SelectionChanged) && !s.raise(3, &Event::Announce("x".into())));
        // Nothing is spoken while no reader reads the window, so a reader that comes later hears none of it.
        let mut q = Speech::default();
        q.publish(window(vec![snap(1, &["$ ls", "$ "], 2, (1, 2))]));
        assert!(!q.raise(1, &Event::Announce("old".into())));
        q.set_reading(true);
        assert!(q.said().is_none() && !live(&q.tree()));
        let mut c = CursorLine::default();
        let blank = PaneText { lines: vec!["  ".into(), "x".into()], cursor: (0, 0), ..Default::default() };
        assert_eq!((c.moved(1, &blank), c.moved(2, &blank)), (None, None));
        // What is spoken is a new live node each time, so the same words can be spoken twice.
        let w = window(vec![]);
        let a = tree(&w, Some((1, "hi")));
        let b = tree(&w, Some((2, "hi")));
        let live = |u: &TreeUpdate| u.nodes.iter().find(|(_, n)| n.live() == Some(Live::Assertive)).map(|(id, n)| (*id, n.value().map(str::to_string), n.label().map(str::to_string)));
        let (ia, va, la) = live(&a).unwrap();
        assert_eq!((va.as_deref(), la.as_deref()), (Some("hi"), Some("hi")));
        assert_ne!(ia, live(&b).unwrap().0);
        assert!(live(&tree(&w, None)).is_none());
    }

    #[test]
    fn locked_pane_label_matches_upstream() {
        assert_eq!(lock_label(true), Some("Pane is locked"));
        assert_eq!(lock_label(false), None);
        assert_eq!(lock_announcement(Some(false), true), Some("Pane is locked"));
        assert_eq!(lock_announcement(None, true), None, "a pane first seen locked shows its lock");
        assert_eq!(lock_announcement(Some(true), false), None);
        assert_eq!(lock_announcement(Some(true), true), None);
        // The title bar's text and the lock mark come before the text area, as in the title bar.
        let mut p = snap(4, &["$ "], 1, (0, 2));
        p.locked = true;
        let u = tree(&window(vec![p.clone()]), None);
        let node = |id: NodeId| u.nodes.iter().find(|(i, _)| *i == id).map(|(_, n)| n.clone()).unwrap();
        let panel = node(PANEL);
        assert_eq!(panel.children(), &[pane_node(4, 1), pane_node(4, 2), text_node(4)]);
        assert_eq!((node(pane_node(4, 1)).role(), node(pane_node(4, 1)).value()), (Role::Label, Some("bash")));
        assert_eq!((node(pane_node(4, 2)).role(), node(pane_node(4, 2)).label()), (Role::Image, Some("Pane is locked")));
        assert_eq!(panel.label(), Some("two"));
        // Locking a pane is spoken once; unlocking takes the mark away and says nothing.
        let mut s = Speech::default();
        s.set_reading(true);
        p.locked = false;
        s.publish(window(vec![p.clone()]));
        assert!(s.said().is_none());
        p.locked = true;
        s.publish(window(vec![p.clone()]));
        assert_eq!(s.said(), Some((1, "Pane is locked")));
        s.publish(window(vec![p.clone()]));
        assert_eq!(s.said().unwrap().0, 1);
        p.locked = false;
        s.publish(window(vec![p.clone()]));
        assert_eq!(s.said().unwrap().0, 1);
        assert!(!s.tree().nodes.iter().any(|(id, _)| *id == pane_node(4, 2)));
        // A browser pane is a named group with no text.
        let b = PaneSnapshot { id: 5, label: Some("Browser: T".into()), ..Default::default() };
        let u = tree(&window(vec![b]), None);
        let g = u.nodes.iter().find(|(i, _)| *i == text_node(5)).unwrap().1.clone();
        assert_eq!((g.role(), g.label(), g.children().len()), (Role::Group, Some("Browser: T"), 0));
    }
}
