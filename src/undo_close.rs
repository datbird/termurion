//! Undo Close: sessions, tabs, and windows closed by the person wait here, their shells
//! still running, until Session Close Undo Timeout passes.


use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Session,
    Tab,
    Window,
}

/// Where an undone close goes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Where {
    SameTab,
    NewTab,
    SameWindow,
    NewWindow,
}

/// A session goes back into its tab (or a new tab in the window used now); a tab into its
/// window (or a new window); a window is made again.
pub fn target(kind: Kind, window_alive: bool, tab_alive: bool) -> Where {
    match kind {
        Kind::Session if window_alive && tab_alive => Where::SameTab,
        Kind::Session => Where::NewTab,
        Kind::Tab if window_alive => Where::SameWindow,
        Kind::Tab | Kind::Window => Where::NewWindow,
    }
}

/// The profile's Session Close Undo Timeout; None (0, negative, not a number) means a close
/// cannot be undone.
pub fn timeout(secs: f64) -> Option<Duration> {
    (secs.is_finite() && secs > 0.0).then(|| Duration::from_secs_f64(secs.min(86400.0)))
}

/// The most closes kept after their shells ended, for an Undo Close from their archives (iTerm2
/// 4acdd013c keeps the 20 most recent).
pub const MAX_ARCHIVED: usize = 20;

/// One tab of a close that was archived: its layout with each pane's archive file.
#[derive(Clone, Debug, PartialEq)]
pub struct ArchivedTab {
    pub tree: crate::layout::Tree<PathBuf>,
    pub selected: bool,
}

/// A close whose sessions are all in archive files: the tabs it had, each laid out as it was
/// (iTerm2 4acdd013c substitutes each archived session into the saved layout).
#[derive(Clone, Debug, PartialEq)]
pub struct ArchivedClose {
    pub tabs: Vec<ArchivedTab>,
}

/// The splits and panes a saved layout may hold (as an arrangement's).
const MAX_DEPTH: usize = 32;
const MAX_PANES: usize = 64;

/// The archive file name's extension; a saved state names nothing else.
const ARCHIVE_EXT: &str = "itermarchive";

fn archive_path_ok(p: &Path) -> bool {
    p.is_absolute() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ARCHIVE_EXT))
}

fn tree_value(t: &crate::layout::Tree<PathBuf>) -> toml::Value {
    use crate::layout::{Axis, Tree};
    let mut m = toml::Table::new();
    match t {
        Tree::Leaf(p) => {
            m.insert("Path".into(), p.to_string_lossy().into_owned().into());
        }
        Tree::Split { axis, ratio, a, b } => {
            m.insert("Axis".into(), (if *axis == Axis::Row { "Row" } else { "Column" }).into());
            m.insert("Ratio".into(), f64::from(*ratio).into());
            m.insert("A".into(), tree_value(a));
            m.insert("B".into(), tree_value(b));
        }
    }
    toml::Value::Table(m)
}

fn tree_from(v: &toml::Value, depth: usize, panes: &mut usize) -> Option<crate::layout::Tree<PathBuf>> {
    use crate::layout::{Axis, Tree};
    if depth > MAX_DEPTH {
        return None;
    }
    if let Some(path) = v.get("Path").and_then(|p| p.as_str()) {
        *panes += 1;
        let path = PathBuf::from(path);
        return (*panes <= MAX_PANES && archive_path_ok(&path)).then_some(Tree::Leaf(path));
    }
    let axis = match v.get("Axis")?.as_str()? {
        "Row" => Axis::Row,
        "Column" => Axis::Column,
        _ => return None,
    };
    let ratio = v.get("Ratio")?.as_float()? as f32;
    if !(0.0..=1.0).contains(&ratio) {
        return None;
    }
    let a = tree_from(v.get("A")?, depth + 1, panes)?;
    let b = tree_from(v.get("B")?, depth + 1, panes)?;
    Some(Tree::Split { axis, ratio, a: Box::new(a), b: Box::new(b) })
}

impl ArchivedClose {
    /// The close made of these tabs' layouts (selected flag with each), when every pane has an
    /// archive: a close with any pane that was not archived (its profile does not archive, or
    /// the write was refused) cannot come back from archives and is gone for good.
    pub fn of(tabs: Vec<(crate::layout::Tree<u64>, bool)>, lookup: impl Fn(u64) -> Option<PathBuf>) -> Option<ArchivedClose> {
        let mut out = Vec::new();
        for (tree, selected) in tabs {
            let mut missing = false;
            let tree = tree.map(&mut |id| lookup(id).unwrap_or_else(|| {
                missing = true;
                PathBuf::new()
            }));
            if missing {
                return None;
            }
            out.push(ArchivedTab { tree, selected });
        }
        (!out.is_empty()).then_some(ArchivedClose { tabs: out })
    }

    /// Every archive the close holds, in layout order.
    pub fn paths(&self) -> Vec<&PathBuf> {
        self.tabs.iter().flat_map(|t| t.tree.leaves()).collect()
    }

    /// The form saved in the window state.
    pub fn to_value(&self) -> toml::Value {
        let tabs = self
            .tabs
            .iter()
            .map(|t| {
                let mut m = toml::Table::new();
                m.insert("Layout".into(), tree_value(&t.tree));
                m.insert("Selected".into(), t.selected.into());
                toml::Value::Table(m)
            })
            .collect();
        let mut m = toml::Table::new();
        m.insert("Tabs".into(), toml::Value::Array(tabs));
        toml::Value::Table(m)
    }

    /// A close read back from a saved state: refused unless every pane names an absolute archive
    /// file and the layout is a sane size (the state file may be damaged or another party's).
    pub fn from_value(v: &toml::Value) -> Option<ArchivedClose> {
        let tabs = v.get("Tabs")?.as_array()?;
        if tabs.is_empty() || tabs.len() > MAX_PANES {
            return None;
        }
        let tabs = tabs
            .iter()
            .map(|t| {
                let tree = tree_from(t.get("Layout")?, 0, &mut 0)?;
                Some(ArchivedTab { tree, selected: t.get("Selected").and_then(|b| b.as_bool()).unwrap_or(false) })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(ArchivedClose { tabs })
    }

    /// The arrangement window the close comes back as: one window of its tabs, each laid out as it
    /// was, each pane's session taken from its archive (`read` gives an archive file's window).
    /// A pane whose archive cannot be read is left out; None when nothing is left. Each session
    /// remembers its archive file, so a close of it again reuses the file.
    pub fn window(&self, read: &mut dyn FnMut(&Path) -> Option<toml::Value>) -> Option<toml::Value> {
        let mut template: Option<toml::Value> = None;
        let mut tabs = Vec::new();
        let mut selected = 0;
        for tab in &self.tabs {
            let tree = tab.tree.clone().map(&mut |path| {
                let window = read(&path)?;
                let root = window.get("Tabs")?.as_array()?.first()?.get("Root")?.clone();
                let mut session = crate::arrangement::tree_of(&root).ok()?.leaves().first().map(|s| (*s).clone())?;
                if let Some(t) = session.as_table_mut() {
                    t.insert(crate::arrangement::ARCHIVE_SOURCE_KEY.into(), path.to_string_lossy().into_owned().into());
                }
                template.get_or_insert(window);
                Some(session)
            });
            let Some(tree) = tree.retain(&mut |s| s.is_some()) else { continue };
            let tree = tree.map(&mut |s| s.unwrap_or_else(|| toml::Value::Table(Default::default())));
            if tab.selected {
                selected = tabs.len();
            }
            tabs.push(crate::arrangement::tab(crate::arrangement::node(&tree, 800.0, 600.0), tab.selected, None, false, None));
        }
        let mut window = template?;
        let t = window.as_table_mut()?;
        t.insert("Tabs".into(), toml::Value::Array(tabs));
        t.insert("Selected Tab Index".into(), toml::Value::Integer(selected as i64));
        Some(window)
    }
}

/// The most recent closes whose shells ended but whose sessions are in archive files, newest
/// last, at most `MAX_ARCHIVED`.
#[derive(Debug)]
pub struct Archived<T> {
    items: Vec<T>,
}

impl<T> Default for Archived<T> {
    fn default() -> Self {
        Archived { items: Vec::new() }
    }
}

impl<T> Archived<T> {
    pub fn push(&mut self, t: T) {
        self.items.push(t);
        let extra = self.items.len().saturating_sub(MAX_ARCHIVED);
        self.items.drain(..extra);
    }

    /// Undo Close with nothing alive to bring back: the newest archived close.
    pub fn pop(&mut self) -> Option<T> {
        self.items.pop()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn contains(&self, t: &T) -> bool
    where
        T: PartialEq,
    {
        self.items.contains(t)
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

impl Archived<ArchivedClose> {
    /// The entries as the window state saves them, oldest first.
    pub fn to_values(&self) -> Vec<toml::Value> {
        self.items.iter().map(ArchivedClose::to_value).collect()
    }

    /// The entries a saved state held; one that does not read is dropped.
    pub fn from_values(values: &[toml::Value]) -> Archived<ArchivedClose> {
        let mut out = Archived::default();
        for v in values {
            if let Some(c) = ArchivedClose::from_value(v) {
                out.push(c);
            }
        }
        out
    }
}

/// Closed things with their deadlines, newest last.
#[derive(Debug)]
pub struct Stack<T> {
    entries: Vec<(Instant, T)>,
}

impl<T> Default for Stack<T> {
    fn default() -> Self {
        Stack { entries: Vec::new() }
    }
}

impl<T> Stack<T> {
    pub fn push(&mut self, t: T, deadline: Instant) {
        self.entries.push((deadline, t));
    }

    /// Undo Close: the newest entry still before its deadline.
    pub fn pop(&mut self, now: Instant) -> Option<T> {
        let i = self.entries.iter().rposition(|(d, _)| *d > now)?;
        Some(self.entries.remove(i).1)
    }

    /// Entries whose deadline passed (their shells end).
    pub fn expire(&mut self, now: Instant) -> Vec<T> {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.entries).into_iter().partition(|(d, _)| *d <= now);
        self.entries = kept;
        gone.into_iter().map(|(_, t)| t).collect()
    }

    /// Quit: everything ends.
    pub fn clear(&mut self) -> Vec<T> {
        std::mem::take(&mut self.entries).into_iter().map(|(_, t)| t).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Every waiting entry, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|(_, t)| t)
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.entries.iter().map(|(d, _)| *d).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn path(id: u64) -> PathBuf {
        PathBuf::from(if crate::platform::IS_WINDOWS { format!("C:\\a\\{id}.itermarchive") } else { format!("/a/{id}.itermarchive") })
    }

    /// What an archive file holds: one window, one tab, one session named by its id.
    fn archive_file(id: u64) -> toml::Value {
        let session = crate::arrangement::session(80, 24, toml::Table::new(), &id.to_string(), None);
        let root = crate::arrangement::node(&crate::layout::Tree::Leaf(session), 800.0, 600.0);
        let mut w = toml::Table::new();
        w.insert("Tabs".into(), toml::Value::Array(vec![crate::arrangement::tab(root, true, None, false, None)]));
        crate::archive::archive_window(toml::Value::Table(w), 80, 24)
    }

    /// A tab of three panes: 1 beside a column of 2 over 3.
    fn three() -> crate::layout::Tree<u64> {
        use crate::layout::{Axis, Tree};
        let col = Tree::Split { axis: Axis::Column, ratio: 0.5, a: Box::new(Tree::Leaf(2)), b: Box::new(Tree::Leaf(3)) };
        Tree::Split { axis: Axis::Row, ratio: 0.4, a: Box::new(Tree::Leaf(1)), b: Box::new(col) }
    }

    fn guids(window: &toml::Value, tab: usize) -> Vec<String> {
        let root = window.get("Tabs").and_then(|t| t.as_array()).and_then(|t| t.get(tab)).and_then(|t| t.get("Root")).expect("a tab with a root");
        crate::arrangement::tree_of(root).unwrap().leaves().iter().map(|s| crate::arrangement::session_guid(s).unwrap()).collect()
    }

    /// A close whose undo time ran out keeps its archives, and Undo Close brings it back from them
    /// (iTerm2 4acdd013c): the layout of every tab as it was, in one window, each session read
    /// from its archive; saved with the windows; the 20 newest; the newest first.
    #[test]
    fn undo_close_restores_from_archives_after_the_timeout() {
        let lookup = |id: u64| if id < 10 { Some(path(id)) } else { None };
        // Every pane needs an archive, or the close is gone for good.
        assert!(ArchivedClose::of(vec![(three(), true)], lookup).is_some());
        assert_eq!(ArchivedClose::of(vec![(three(), true)], |id| (id != 3).then(|| path(id))), None);
        assert_eq!(ArchivedClose::of(vec![], lookup), None);
        let close = ArchivedClose::of(vec![(three(), true)], lookup).unwrap();
        assert_eq!(close.paths(), vec![&path(1), &path(2), &path(3)]);
        // A tab of three panes is ONE window with the same layout, not three windows.
        let window = close.window(&mut |p| Some(archive_file(p.file_stem().unwrap().to_str().unwrap().parse().unwrap()))).expect("a window");
        assert_eq!(window.get("Tabs").and_then(|t| t.as_array()).map(Vec::len), Some(1));
        assert_eq!(guids(&window, 0), ["1", "2", "3"]);
        let root = window.get("Tabs").unwrap().as_array().unwrap()[0].get("Root").unwrap();
        let shape = crate::arrangement::tree_of(root).unwrap();
        match shape {
            crate::layout::Tree::Split { axis, ratio, ref b, .. } => {
                assert_eq!(axis, crate::layout::Axis::Row);
                assert!((ratio - 0.4).abs() < 0.01, "the share kept: {ratio}");
                assert!(matches!(**b, crate::layout::Tree::Split { axis: crate::layout::Axis::Column, .. }));
            }
            other => panic!("the layout is gone: {other:?}"),
        }
        assert!(crate::archive::is_archive(&window), "its sessions start no shell");
        let first = crate::arrangement::tree_of(root).unwrap().leaves()[0].clone();
        assert_eq!(crate::arrangement::archive_source(&first), Some(path(1)), "closed again, the same file is offered");
        // An archive that cannot be read leaves its pane out and keeps the rest of the layout.
        let partial = close.window(&mut |p| (p != path(2).as_path()).then(|| archive_file(p.file_stem().unwrap().to_str().unwrap().parse().unwrap()))).unwrap();
        assert_eq!(guids(&partial, 0), ["1", "3"]);
        assert!(close.window(&mut |_| None).is_none(), "nothing readable, nothing to open");
        // A closed window of two tabs comes back as one window with two.
        let two = ArchivedClose::of(vec![(three(), true), (crate::layout::Tree::Leaf(5), false)], lookup).unwrap();
        let window = two.window(&mut |p| Some(archive_file(p.file_stem().unwrap().to_str().unwrap().parse().unwrap()))).unwrap();
        assert_eq!((window.get("Tabs").and_then(|t| t.as_array()).map(Vec::len), guids(&window, 1)), (Some(2), vec!["5".to_string()]));
        assert_eq!(window.get("Selected Tab Index").and_then(|v| v.as_integer()), Some(0));
        // Saved in the window state and read back, nothing else.
        assert_eq!(ArchivedClose::from_value(&close.to_value()), Some(close.clone()));
        let mut kept: Archived<ArchivedClose> = Archived::default();
        for n in 0..25 {
            kept.push(ArchivedClose::of(vec![(crate::layout::Tree::Leaf(n % 10), true)], lookup).unwrap());
        }
        assert_eq!(kept.len(), MAX_ARCHIVED, "the 20 most recent");
        let again = Archived::from_values(&kept.to_values());
        assert_eq!(again.len(), MAX_ARCHIVED);
        let mut again = again;
        assert_eq!(again.pop().unwrap().paths(), vec![&path(4)], "the newest first");
        // A saved state can be damaged or another party's: only absolute archive files and sane layouts.
        let bad = |p: &str| toml::from_str::<toml::Value>(&format!("[[Tabs]]\nSelected = true\n[Tabs.Layout]\nPath = {}", toml::Value::from(p))).unwrap();
        assert!(ArchivedClose::from_value(&bad(&path(1).to_string_lossy())).is_some());
        assert!(ArchivedClose::from_value(&bad("1.itermarchive")).is_none(), "relative");
        assert!(ArchivedClose::from_value(&bad(&path(1).with_extension("txt").to_string_lossy())).is_none(), "not an archive");
        assert!(ArchivedClose::from_value(&toml::Value::Table(Default::default())).is_none());
        let mut layout = toml::Value::Table({
            let mut m = toml::Table::new();
            m.insert("Path".into(), path(1).to_string_lossy().into_owned().into());
            m
        });
        for _ in 0..40 {
            let mut m = toml::Table::new();
            m.insert("Axis".into(), "Row".into());
            m.insert("Ratio".into(), 0.5.into());
            m.insert("A".into(), layout);
            m.insert("B".into(), toml::Value::Table([("Path".to_string(), toml::Value::from(path(2).to_string_lossy().into_owned()))].into_iter().collect()));
            layout = toml::Value::Table(m);
        }
        let mut tab = toml::Table::new();
        tab.insert("Layout".into(), layout);
        let mut m = toml::Table::new();
        m.insert("Tabs".into(), toml::Value::Array(vec![toml::Value::Table(tab)]));
        assert!(ArchivedClose::from_value(&toml::Value::Table(m)).is_none(), "too deep");
    }

    #[test]
    fn entries_expire() {
        let t0 = Instant::now();
        let mut s = Stack::default();
        s.push("a", t0 + Duration::from_secs(5));
        s.push("b", t0 + Duration::from_secs(1));
        assert_eq!(s.expire(t0 + Duration::from_secs(2)), vec!["b"]);
        assert_eq!(s.pop(t0 + Duration::from_secs(6)), None, "after its deadline nothing comes back");
        assert_eq!(s.expire(t0 + Duration::from_secs(6)), vec!["a"], "and it ends");
        assert!(s.is_empty());
    }

    #[test]
    fn undo_pops_the_newest() {
        let t0 = Instant::now();
        let mut s = Stack::default();
        s.push(1, t0 + Duration::from_secs(5));
        s.push(2, t0 + Duration::from_secs(5));
        assert_eq!(s.pop(t0), Some(2));
        assert_eq!(s.pop(t0), Some(1));
        assert_eq!(s.pop(t0), None);
        assert_eq!(s.next_deadline(), None);
    }

    #[test]
    fn undo_targets() {
        assert_eq!(target(Kind::Session, true, true), Where::SameTab);
        assert_eq!(target(Kind::Session, true, false), Where::NewTab, "its tab is gone: a new tab");
        assert_eq!(target(Kind::Session, false, false), Where::NewTab, "in the window used now");
        assert_eq!(target(Kind::Tab, true, false), Where::SameWindow);
        assert_eq!(target(Kind::Tab, false, false), Where::NewWindow, "its window is gone");
        assert_eq!(target(Kind::Window, true, true), Where::NewWindow);
        assert_eq!(timeout(5.0), Some(Duration::from_secs(5)));
        assert_eq!(timeout(0.0), None, "0 turns Undo Close off");
        assert_eq!(timeout(f64::NAN), None);
    }

    #[test]
    fn waiting_entries_can_be_looked_at() {
        let t0 = Instant::now();
        let mut s = Stack::default();
        s.push("a", t0 + Duration::from_secs(5));
        s.push("b", t0 + Duration::from_secs(1));
        assert_eq!(s.iter().copied().collect::<Vec<_>>(), vec!["a", "b"], "every waiting entry, oldest first");
        s.expire(t0 + Duration::from_secs(2));
        assert_eq!(s.iter().copied().collect::<Vec<_>>(), vec!["a"]);
    }

    #[test]
    fn quit_drops_the_stack() {
        let t0 = Instant::now();
        let mut s = Stack::default();
        s.push("x", t0 + Duration::from_secs(60));
        assert_eq!(s.clear(), vec!["x"], "quitting ends every waiting shell");
        assert!(s.is_empty());
    }
}
