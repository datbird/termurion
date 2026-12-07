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

/// One floating pane in an archived close: its archive file and saved geometry/state.
#[derive(Clone, Debug, PartialEq)]
pub struct ArchivedFloat {
    pub path: PathBuf,
    pub frame: crate::layout::Rect,
    pub container: (f32, f32),
    pub saved_frame: Option<crate::layout::Rect>,
    pub desired_grid: Option<(u16, u16)>,
    pub title_bar: bool,
}

/// One tab of a close that was archived: its tiled layout with each pane's archive file, plus
/// any floating panes it held.
#[derive(Clone, Debug, PartialEq)]
pub struct ArchivedTab {
    pub tree: crate::layout::Tree<PathBuf>,
    pub selected: bool,
    pub floats: Vec<ArchivedFloat>,
    pub floats_hidden: bool,
}

/// Metadata for a lone closed float that expired so it can return to its tab if still open.
#[derive(Clone, Debug, PartialEq)]
pub struct ArchivedFloatTarget {
    pub tab_id: u64,
    pub in_front: Vec<u64>,
    pub float: ArchivedFloat,
}

/// A close whose sessions are all in archive files: the tabs it had, each laid out as it was
/// (iTerm2 4acdd013c substitutes each archived session into the saved layout).
#[derive(Clone, Debug, PartialEq)]
pub struct ArchivedClose {
    pub tabs: Vec<ArchivedTab>,
    pub float_target: Option<ArchivedFloatTarget>,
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

fn rect_value(r: crate::layout::Rect) -> toml::Value {
    let mut m = toml::Table::new();
    m.insert("X".into(), f64::from(r.x).into());
    m.insert("Y".into(), f64::from(r.y).into());
    m.insert("W".into(), f64::from(r.w).into());
    m.insert("H".into(), f64::from(r.h).into());
    toml::Value::Table(m)
}

fn rect_from(v: &toml::Value) -> Option<crate::layout::Rect> {
    let x = v.get("X")?.as_float()? as f32;
    let y = v.get("Y")?.as_float()? as f32;
    let w = v.get("W")?.as_float()? as f32;
    let h = v.get("H")?.as_float()? as f32;
    (x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w >= 0.0 && h >= 0.0)
        .then_some(crate::layout::Rect { x, y, w, h })
}

fn float_value(f: &ArchivedFloat) -> toml::Value {
    let mut m = toml::Table::new();
    m.insert("Path".into(), f.path.to_string_lossy().into_owned().into());
    m.insert("Frame".into(), rect_value(f.frame));
    m.insert("ContainerW".into(), f64::from(f.container.0).into());
    m.insert("ContainerH".into(), f64::from(f.container.1).into());
    if let Some(s) = f.saved_frame {
        m.insert("SavedFrame".into(), rect_value(s));
    }
    if let Some((c, r)) = f.desired_grid {
        m.insert("DesiredCols".into(), i64::from(c).into());
        m.insert("DesiredRows".into(), i64::from(r).into());
    }
    if !f.title_bar {
        m.insert("TitleBar".into(), false.into());
    }
    toml::Value::Table(m)
}

fn float_from(v: &toml::Value, panes: &mut usize) -> Option<ArchivedFloat> {
    *panes += 1;
    if *panes > MAX_PANES {
        return None;
    }
    let path = PathBuf::from(v.get("Path")?.as_str()?);
    if !archive_path_ok(&path) {
        return None;
    }
    let frame = rect_from(v.get("Frame")?)?;
    let cw = v.get("ContainerW").and_then(|x| x.as_float()).unwrap_or(0.0) as f32;
    let ch = v.get("ContainerH").and_then(|x| x.as_float()).unwrap_or(0.0) as f32;
    let saved_frame = v.get("SavedFrame").and_then(rect_from);
    let desired_grid = match (v.get("DesiredCols").and_then(|x| x.as_integer()), v.get("DesiredRows").and_then(|x| x.as_integer())) {
        (Some(c), Some(r)) if c >= 1 && r >= 1 => Some((c.min(1250) as u16, r.min(1250) as u16)),
        _ => None,
    };
    let title_bar = v.get("TitleBar").and_then(|x| x.as_bool()).unwrap_or(true);
    Some(ArchivedFloat { path, frame, container: (cw, ch), saved_frame, desired_grid, title_bar })
}

/// Input specification for one floating pane in `ArchivedClose::of_tabs`.
#[derive(Clone, Debug)]
pub struct FloatSpec {
    pub pane: u64,
    pub frame: crate::layout::Rect,
    pub container: (f32, f32),
    pub saved_frame: Option<crate::layout::Rect>,
    pub desired_grid: Option<(u16, u16)>,
    pub title_bar: bool,
}

impl ArchivedClose {
    /// The close made of these tabs' layouts (selected flag with each), when every pane has an
    /// archive: a close with any pane that was not archived (its profile does not archive, or
    /// the write was refused) cannot come back from archives and is gone for good.
    pub fn of(tabs: Vec<(crate::layout::Tree<u64>, bool)>, lookup: impl Fn(u64) -> Option<PathBuf>) -> Option<ArchivedClose> {
        let specs = tabs.into_iter().map(|(tree, selected)| (tree, selected, Vec::new(), false)).collect();
        Self::of_tabs(specs, lookup)
    }

    /// Like `of`, also capturing each tab's floating panes (`(tree, selected, floats, floats_hidden)`).
    pub fn of_tabs(
        tabs: Vec<(crate::layout::Tree<u64>, bool, Vec<FloatSpec>, bool)>,
        lookup: impl Fn(u64) -> Option<PathBuf>,
    ) -> Option<ArchivedClose> {
        let mut out = Vec::new();
        for (tree, selected, float_specs, floats_hidden) in tabs {
            let mut missing = false;
            let tree = tree.map(&mut |id| lookup(id).unwrap_or_else(|| {
                missing = true;
                PathBuf::new()
            }));
            if missing {
                return None;
            }
            let mut floats = Vec::with_capacity(float_specs.len());
            for fs in float_specs {
                let Some(path) = lookup(fs.pane) else { return None };
                floats.push(ArchivedFloat {
                    path,
                    frame: fs.frame,
                    container: fs.container,
                    saved_frame: fs.saved_frame,
                    desired_grid: fs.desired_grid,
                    title_bar: fs.title_bar,
                });
            }
            out.push(ArchivedTab { tree, selected, floats, floats_hidden });
        }
        (!out.is_empty()).then_some(ArchivedClose { tabs: out, float_target: None })
    }

    /// Creates an archived close for a lone closed float that still remembers its target tab & z-order.
    pub fn of_float(tab_id: u64, in_front: Vec<u64>, fs: FloatSpec, lookup: impl Fn(u64) -> Option<PathBuf>) -> Option<ArchivedClose> {
        let path = lookup(fs.pane)?;
        let af = ArchivedFloat {
            path: path.clone(),
            frame: fs.frame,
            container: fs.container,
            saved_frame: fs.saved_frame,
            desired_grid: fs.desired_grid,
            title_bar: fs.title_bar,
        };
        Some(ArchivedClose {
            tabs: vec![ArchivedTab {
                tree: crate::layout::Tree::Leaf(path),
                selected: true,
                floats: Vec::new(),
                floats_hidden: false,
            }],
            float_target: Some(ArchivedFloatTarget { tab_id, in_front, float: af }),
        })
    }

    /// Every archive the close holds, in layout order.
    pub fn paths(&self) -> Vec<&PathBuf> {
        self.tabs
            .iter()
            .flat_map(|t| t.tree.leaves().into_iter().chain(t.floats.iter().map(|f| &f.path)))
            .collect()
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
                if !t.floats.is_empty() {
                    m.insert("Floats".into(), toml::Value::Array(t.floats.iter().map(float_value).collect()));
                }
                if t.floats_hidden {
                    m.insert("FloatsHidden".into(), true.into());
                }
                toml::Value::Table(m)
            })
            .collect();
        let mut m = toml::Table::new();
        m.insert("Tabs".into(), toml::Value::Array(tabs));
        if let Some(ft) = &self.float_target {
            let mut fm = toml::Table::new();
            fm.insert("TabId".into(), (ft.tab_id as i64).into());
            fm.insert("InFront".into(), toml::Value::Array(ft.in_front.iter().map(|id| (*id as i64).into()).collect()));
            fm.insert("Float".into(), float_value(&ft.float));
            m.insert("FloatTarget".into(), toml::Value::Table(fm));
        }
        toml::Value::Table(m)
    }

    /// A close read back from a saved state: refused unless every pane names an absolute archive
    /// file and the layout is a sane size (the state file may be damaged or another party's).
    pub fn from_value(v: &toml::Value) -> Option<ArchivedClose> {
        let tabs = v.get("Tabs")?.as_array()?;
        if tabs.is_empty() || tabs.len() > MAX_PANES {
            return None;
        }
        let mut panes = 0usize;
        let tabs = tabs
            .iter()
            .map(|t| {
                let tree = tree_from(t.get("Layout")?, 0, &mut panes)?;
                let mut floats = Vec::new();
                if let Some(arr) = t.get("Floats").and_then(|x| x.as_array()) {
                    for fv in arr {
                        floats.push(float_from(fv, &mut panes)?);
                    }
                }
                let floats_hidden = t.get("FloatsHidden").and_then(|b| b.as_bool()).unwrap_or(false);
                Some(ArchivedTab { tree, selected: t.get("Selected").and_then(|b| b.as_bool()).unwrap_or(false), floats, floats_hidden })
            })
            .collect::<Option<Vec<_>>>()?;
        let float_target = if let Some(ft) = v.get("FloatTarget") {
            let tab_id = ft.get("TabId")?.as_integer()? as u64;
            let in_front = ft
                .get("InFront")
                .and_then(|a| a.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_integer().map(|i| i as u64)).collect())
                .unwrap_or_default();
            let mut ft_panes = 0usize;
            let float = float_from(ft.get("Float")?, &mut ft_panes)?;
            Some(ArchivedFloatTarget { tab_id, in_front, float })
        } else {
            None
        };
        Some(ArchivedClose { tabs, float_target })
    }

    /// Reads one archived session table from an archive window, stamping `ARCHIVE_SOURCE_KEY`.
    pub fn read_archived_session(path: &Path, read: &mut dyn FnMut(&Path) -> Option<toml::Value>) -> Option<(toml::Value, toml::Value)> {
        let window = read(path)?;
        let root = window.get("Tabs")?.as_array()?.first()?.get("Root")?.clone();
        let mut session = crate::arrangement::tree_of(&root).ok()?.leaves().first().map(|s| (*s).clone())?;
        if let Some(t) = session.as_table_mut() {
            t.insert(crate::arrangement::ARCHIVE_SOURCE_KEY.into(), path.to_string_lossy().into_owned().into());
        }
        Some((window, session))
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
                let (window, session) = Self::read_archived_session(&path, read)?;
                template.get_or_insert(window);
                Some(session)
            });
            let Some(tree) = tree.retain(&mut |s| s.is_some()) else { continue };
            let tree = tree.map(&mut |s| s.unwrap_or_else(|| toml::Value::Table(Default::default())));
            let mut float_records = Vec::new();
            for af in &tab.floats {
                if let Some((window, session)) = Self::read_archived_session(&af.path, read) {
                    template.get_or_insert(window);
                    float_records.push(crate::arrangement::float_record(&crate::arrangement::FloatRecord {
                        frame: af.frame,
                        container: af.container,
                        desired_grid: af.desired_grid,
                        saved_frame: af.saved_frame,
                        session,
                        active: false,
                        title_bar: af.title_bar,
                    }));
                }
            }
            if tab.selected {
                selected = tabs.len();
            }
            let mut tab_val = crate::arrangement::tab(crate::arrangement::node(&tree, 800.0, 600.0), tab.selected, None, false, None);
            crate::arrangement::write_tab_floats(&mut tab_val, float_records, tab.floats_hidden);
            tabs.push(tab_val);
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

    #[test]
    fn undo_close_restores_place_and_maximize() {
        use crate::floating::{CellRect, Float, Floats, Metrics};
        use crate::layout::Rect;
        let m = Metrics { cell: (10.0, 20.0), chrome: (22.0, 42.0) };
        let container = (1000.0, 800.0);

        // 1) Live stack: closing a middle or maximized float restores its place in z-order and saved pre-maximize frame.
        let mut floats = Floats::default();
        floats.push(Float::new(10, CellRect::new(20.0, 20.0, 20, 8)));
        floats.push(Float::new(20, CellRect::new(60.0, 60.0, 30, 12)));
        floats.push(Float::new(30, CellRect::new(120.0, 120.0, 25, 10)));
        assert_eq!(floats.maximize_toggle(20, container, m), Some(true));
        // Maximizing sent 20 to the back: [20, 10, 30].
        assert_eq!(floats.panes().collect::<Vec<_>>(), vec![20, 10, 30]);
        let idx = floats.list.iter().position(|f| f.pane == 20).unwrap();
        let in_front: Vec<u64> = floats.list[idx + 1..].iter().map(|f| f.pane).collect();
        let closed = floats.remove(20).unwrap();
        assert_eq!(floats.panes().collect::<Vec<_>>(), vec![10, 30]);

        // Restoring with insert_preserving_order puts 20 back behind 10 and 30, still maximized with saved frame.
        floats.insert_preserving_order(closed, &in_front);
        assert_eq!(floats.panes().collect::<Vec<_>>(), vec![20, 10, 30]);
        assert!(floats.get(20).unwrap().is_maximized());
        assert_eq!(floats.maximize_toggle(20, container, m), Some(false));
        assert_eq!(floats.get(20).unwrap().frame, CellRect::new(60.0, 60.0, 30, 12));

        // 2) Archived close: round-trips float frame, saved_frame, desired_grid, and target tab/z-order.
        let lookup = |id: u64| Some(path(id));
        let fs = FloatSpec {
            pane: 20,
            frame: Rect { x: 0.0, y: 0.0, w: 1000.0, h: 800.0 },
            container,
            saved_frame: Some(Rect { x: 60.0, y: 60.0, w: 322.0, h: 282.0 }),
            desired_grid: Some((40, 15)),
            title_bar: true,
        };
        let close = ArchivedClose::of_float(7, vec![10, 30], fs.clone(), lookup).expect("archived float");
        assert_eq!(ArchivedClose::from_value(&close.to_value()), Some(close.clone()));
        let ft = close.float_target.as_ref().unwrap();
        assert_eq!((ft.tab_id, &ft.in_front), (7, &vec![10, 30]));
        assert_eq!(ft.float.saved_frame, fs.saved_frame);
        assert_eq!(ft.float.desired_grid, Some((40, 15)));

        // Also test full tab archived close with floating panes restores them into the arrangement window.
        let tab_close = ArchivedClose::of_tabs(vec![(crate::layout::Tree::Leaf(1), true, vec![fs], false)], lookup).unwrap();
        let win = tab_close.window(&mut |p| Some(archive_file(p.file_stem().unwrap().to_str().unwrap().parse().unwrap()))).unwrap();
        let tab_val = &win.get("Tabs").unwrap().as_array().unwrap()[0];
        let (restored_floats, hidden) = crate::arrangement::tab_floats(tab_val);
        assert!(!hidden);
        assert_eq!(restored_floats.len(), 1);
        assert_eq!(restored_floats[0].saved_frame, Some(Rect { x: 60.0, y: 60.0, w: 322.0, h: 282.0 }));
        assert_eq!(restored_floats[0].desired_grid, Some((40, 15)));
    }
}
