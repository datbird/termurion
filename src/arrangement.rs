//! Window arrangements in iTerm2's form: windows, tabs with a tree of "Splitter" and
//! "SessionView" nodes (pixel frames, n-ary splitters), and sessions. Termurion's layouts are
//! binary; `node` and `tree_of` convert.


pub use toml::{Table, Value};

use crate::layout::{Axis, Tree};
use crate::palette::Rgb;

/// iTerm2's frame dictionary.
pub fn frame(x: f64, y: f64, w: f64, h: f64) -> Value {
    let mut t = Table::new();
    for (k, v) in [("x", x), ("y", y), ("width", w), ("height", h)] {
        t.insert(k.into(), Value::Float(v));
    }
    Value::Table(t)
}

fn num(v: Option<&Value>) -> Option<f64> {
    v.and_then(|x| x.as_float().or_else(|| x.as_integer().map(|i| i as f64)))
}

fn frame_size(v: &Value) -> (f64, f64) {
    let f = v.get("frame");
    (num(f.and_then(|f| f.get("width"))).unwrap_or(0.0), num(f.and_then(|f| f.get("height"))).unwrap_or(0.0))
}

/// The children of a run of same-axis splits, with their share of the whole.
fn flatten<'a>(t: &'a Tree<Value>, axis: Axis, share: f64, out: &mut Vec<(&'a Tree<Value>, f64)>) {
    match t {
        Tree::Split { axis: a2, ratio, a, b } if *a2 == axis => {
            flatten(a, axis, share * *ratio as f64, out);
            flatten(b, axis, share * (1.0 - *ratio as f64), out);
        }
        other => out.push((other, share)),
    }
}

fn node_at(t: &Tree<Value>, x: f64, y: f64, w: f64, h: f64, active: Option<usize>, index: &mut usize) -> Value {
    let mut out = Table::new();
    match t {
        Tree::Leaf(session) => {
            out.insert("View Type".into(), Value::String("SessionView".into()));
            out.insert("frame".into(), frame(x, y, w, h));
            out.insert("Session".into(), session.clone());
            // iTerm2 marks the active session on its view.
            if active == Some(*index) {
                out.insert("Is Active".into(), Value::Boolean(true));
            }
            *index += 1;
        }
        Tree::Split { axis, .. } => {
            let mut kids = Vec::new();
            flatten(t, *axis, 1.0, &mut kids);
            let vertical = *axis == Axis::Row;
            let mut offset = 0.0;
            let subviews = kids
                .into_iter()
                .map(|(k, share)| {
                    if vertical {
                        let cw = (w * share).round();
                        let n = node_at(k, offset, 0.0, cw, h, active, index);
                        offset += cw;
                        n
                    } else {
                        let ch = (h * share).round();
                        let n = node_at(k, 0.0, offset, w, ch, active, index);
                        offset += ch;
                        n
                    }
                })
                .collect();
            out.insert("View Type".into(), Value::String("Splitter".into()));
            out.insert("isVertical".into(), Value::Boolean(vertical));
            out.insert("frame".into(), frame(x, y, w, h));
            out.insert("Subviews".into(), Value::Array(subviews));
        }
    }
    Value::Table(out)
}

/// A tab's `Root`: iTerm2's node tree for a layout whose leaves are session tables, laid
/// out in `w` by `h` pixels. Runs of same-axis splits become one n-ary splitter.
pub fn node(t: &Tree<Value>, w: f64, h: f64) -> Value {
    node_with_active(t, w, h, None)
}

/// `node`, with the `active`-th session (in reading order) marked active.
pub fn node_with_active(t: &Tree<Value>, w: f64, h: f64, active: Option<usize>) -> Value {
    node_at(t, 0.0, 0.0, w, h, active, &mut 0)
}

/// The active session's place in reading order.
pub fn active_leaf(root: &Value) -> Option<usize> {
    fn walk(v: &Value, i: &mut usize, depth: usize) -> Option<usize> {
        if depth > MAX_DEPTH {
            return None;
        }
        match v.get("View Type").and_then(|t| t.as_str()) {
            Some("SessionView") => {
                let here = *i;
                *i += 1;
                v.get("Is Active").and_then(|b| b.as_bool()).unwrap_or(false).then_some(here)
            }
            _ => v.get("Subviews").and_then(|s| s.as_array())?.iter().find_map(|s| walk(s, i, depth + 1)),
        }
    }
    walk(root, &mut 0, 0)
}

/// Splits and panes an arrangement may hold: far past any real tab, short of the stack.
const MAX_DEPTH: usize = 32;
const MAX_PANES: usize = 64;

/// Saved text as plain text: control characters (escape sequences' starts) go, so restored
/// contents cannot act on the terminal.
pub fn inert_text(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() || matches!(c, '\r' | '\n' | '\t')).collect()
}

/// A folder as saved: a local folder reported by OSC 7 ("/C:/x") as a Windows path; other
/// paths as they are.
pub fn saved_folder(cwd: &str) -> String {
    crate::profile::local_path(cwd).map_or_else(|| cwd.to_string(), |p| p.display().to_string())
}

/// The layout a `Root` describes: n-ary splitters become nested binary splits, each share
/// from the subviews' frames. The leaves are the session tables. Too deep or too many panes
/// is refused.
pub fn tree_of(v: &Value) -> Result<Tree<Value>, String> {
    let mut panes = 0;
    tree_at(v, 0, &mut panes)
}

fn tree_at(v: &Value, depth: usize, panes: &mut usize) -> Result<Tree<Value>, String> {
    if depth > MAX_DEPTH {
        return Err("the arrangement's splits are nested too deeply".into());
    }
    match v.get("View Type").and_then(|t| t.as_str()) {
        Some("SessionView") => {
            *panes += 1;
            if *panes > MAX_PANES {
                return Err(format!("a tab in the arrangement has more than {MAX_PANES} panes"));
            }
            v.get("Session").cloned().map(Tree::Leaf).ok_or_else(|| "a pane in the arrangement has no session".to_string())
        }
        Some("Splitter") => {
            let vertical = v.get("isVertical").and_then(|b| b.as_bool()).unwrap_or(false);
            let axis = if vertical { Axis::Row } else { Axis::Column };
            let subs = v.get("Subviews").and_then(|s| s.as_array()).ok_or_else(|| "a split in the arrangement has no panes".to_string())?;
            if subs.len() > MAX_PANES {
                return Err(format!("a tab in the arrangement has more than {MAX_PANES} panes"));
            }
            let mut kids: Vec<(Tree<Value>, f64)> = Vec::new();
            for s in subs {
                let (w, h) = frame_size(s);
                let size = if vertical { w } else { h };
                kids.push((tree_at(s, depth + 1, panes)?, if size.is_finite() { size.max(1.0) } else { 1.0 }));
            }
            // Folded from the right: the first child and the rest, without recursion.
            let mut it = kids.into_iter().rev();
            let (mut acc, mut acc_size) = it.next().ok_or_else(|| "a split in the arrangement has no panes".to_string())?;
            for (t, size) in it {
                let total = size + acc_size;
                acc = Tree::Split { axis, ratio: (size / total) as f32, a: Box::new(t), b: Box::new(acc) };
                acc_size = total;
            }
            Ok(acc)
        }
        _ => Err("not an arrangement pane or split".to_string()),
    }
}

/// A session table: its size, its profile (the whole profile, as iTerm2 keeps it), its id,
/// and its folder.
pub fn session(cols: u16, rows: u16, profile: Table, guid: &str, cwd: Option<&str>) -> Value {
    let mut t = Table::new();
    t.insert("Columns".into(), Value::Integer(cols as i64));
    t.insert("Rows".into(), Value::Integer(rows as i64));
    t.insert("Bookmark".into(), Value::Table(profile));
    t.insert("Session GUID".into(), Value::String(guid.into()));
    if let Some(c) = cwd {
        t.insert("Working Directory".into(), Value::String(c.into()));
    }
    Value::Table(t)
}

/// The key a saved session keeps its start folder under (P9): the folder the shell first
/// started in, which a restart reuses (`PS:4890-4896`), never OSC 7's current folder.
pub const START_KEY: &str = "Start Directory";

/// The key a workgroup's shown member saves its descriptor under (iTerm2's
/// `SESSION_ARRANGEMENT_WORKGROUP`, `PS:343`): `workgroup_restore::Descriptor::to_value`.
pub const WORKGROUP_KEY: &str = "Workgroup";

/// The start folder a session table saves: a local drive folder only. A pane whose text came
/// through a framing conductor (`remote`), a network or device path and anything that is not a
/// drive path save none, so a restore never starts a shell in a folder somebody else named.
pub fn saved_start(start: Option<&std::path::Path>, remote: bool) -> Option<String> {
    let text = start?.to_string_lossy();
    (!remote && local_drive_folder(&text)).then(|| text.into_owned())
}

/// `X:\...` or `X:/...`, and not a network or device path.
fn local_drive_folder(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') && !crate::start_dir::network_folder(text)
}

/// A restored pane's start folder (P9): the saved one while it is a local drive folder, else
/// None (the profile's rule decides at a restart). Never probed here.
pub fn start_folder(session: &Value) -> Option<std::path::PathBuf> {
    let text = session.get(START_KEY)?.as_str()?;
    local_drive_folder(text).then(|| std::path::PathBuf::from(text))
}

/// A session's profile: its Guid, its Name, and the whole table.
pub fn profile_of(session: &Value) -> Option<(String, String, &Table)> {
    let b = session.get("Bookmark")?.as_table()?;
    let s = |k: &str| b.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    Some((s("Guid"), s("Name"), b))
}


pub(crate) fn to_plist_value(v: &Value) -> plist::Value {
    match v {
        Value::String(s) => plist::Value::String(s.clone()),
        Value::Integer(i) => plist::Value::Integer((*i).into()),
        Value::Float(f) => plist::Value::Real(*f),
        Value::Boolean(b) => plist::Value::Boolean(*b),
        Value::Datetime(d) => plist::Value::String(d.to_string()),
        Value::Array(a) => plist::Value::Array(a.iter().map(to_plist_value).collect()),
        Value::Table(t) => plist::Value::Dictionary(t.iter().map(|(k, v)| (k.clone(), to_plist_value(v))).collect()),
    }
}

/// An arrangement file: an XML plist array of windows (iTerm2's form).
pub fn to_plist(windows: &[Value]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    plist::Value::Array(windows.iter().map(to_plist_value).collect()).to_writer_xml(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// A tab's pinned flag (`TAB:99`).
pub const PINNED: &str = "Pinned";
/// A tab's group definition (`TAB:100-103`); only a grouped tab writes them.
pub const GROUP_ID: &str = "Tab Group ID";
pub const GROUP_NAME: &str = "Tab Group Name";
pub const GROUP_COLOR: &str = "Tab Group Color";
pub const GROUP_COLLAPSED: &str = "Tab Group Collapsed";
pub const GROUP_PARENT_ID: &str = "Tab Group Parent ID";
pub const GROUP_PARENT_NAME: &str = "Tab Group Parent Name";
pub const GROUP_PARENT_COLOR: &str = "Tab Group Parent Color";
pub const GROUP_PARENT_COLLAPSED: &str = "Tab Group Parent Collapsed";

/// A tab table: its `Root`, whether it is the selected tab, its Edit Tab Title text, and
/// whether it is pinned and its group (`TAB:3973-3984`).
pub fn tab(root: Value, active: bool, title: Option<&str>, pinned: bool, group: Option<&crate::tab_groups::TabGroup>) -> Value {
    let mut t = Table::new();
    t.insert("Root".into(), root);
    t.insert("Is Active".into(), Value::Boolean(active));
    if let Some(x) = title {
        t.insert("Title Override".into(), Value::String(x.into()));
    }
    t.insert(PINNED.into(), Value::Boolean(pinned));
    if let Some(g) = group {
        t.insert(GROUP_ID.into(), Value::String(g.id.clone()));
        t.insert(GROUP_NAME.into(), Value::String(g.name.clone()));
        t.insert(GROUP_COLOR.into(), color_dict(g.color));
        t.insert(GROUP_COLLAPSED.into(), Value::Boolean(g.collapsed));
        if let Some(p) = &g.parent {
            t.insert(GROUP_PARENT_ID.into(), Value::String(p.id.clone()));
            t.insert(GROUP_PARENT_NAME.into(), Value::String(p.name.clone()));
            t.insert(GROUP_PARENT_COLOR.into(), color_dict(p.color));
            t.insert(GROUP_PARENT_COLLAPSED.into(), Value::Boolean(p.collapsed));
        }
    }
    Value::Table(t)
}

const ORIGINAL_CREATION_KEY: &str = "Original Creation Date";
/// Seconds from the Unix epoch to NSDate's reference date, 2001-01-01.
const REFERENCE_DATE_UNIX_SECS: f64 = 978_307_200.0;

/// Saves when a session was first created, as iTerm2 does: seconds since the reference date
/// (2001-01-01), so an `.itermarrangement` keeps it both ways.
pub fn write_session_created(session: &mut Value, created: std::time::SystemTime) {
    let unix = created.duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    if let Some(t) = session.as_table_mut() {
        t.insert(ORIGINAL_CREATION_KEY.into(), Value::Float(unix - REFERENCE_DATE_UNIX_SECS));
    }
}

/// The saved creation time of a session, if it has one.
pub fn read_session_created(session: &Value) -> Option<std::time::SystemTime> {
    let v = session.get(ORIGINAL_CREATION_KEY)?;
    let unix = v.as_float().or_else(|| v.as_integer().map(|i| i as f64))? + REFERENCE_DATE_UNIX_SECS;
    (unix.is_finite() && unix > 0.0 && unix < 1e11).then(|| std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(unix))
}

pub fn write_tab_floats(tab: &mut Value, floats: Vec<Value>, hidden: bool) {
    if floats.is_empty() {
        return;
    }
    if let Some(t) = tab.as_table_mut() {
        t.insert(FLOATING_PANES_KEY.into(), Value::Array(floats));
        t.insert(FLOATING_PANES_HIDDEN_KEY.into(), Value::Boolean(hidden));
    }
}

pub const FLOATING_PANES_KEY: &str = "Floating Panes";
pub const FLOATING_PANES_HIDDEN_KEY: &str = "Floating Panes Hidden";
pub const FLOAT_FRAME_KEY: &str = "Frame";
pub const FLOAT_CONTAINER_SIZE_KEY: &str = "Container Size";
pub const FLOAT_DESIRED_GRID_KEY: &str = "Desired Grid Size";
pub const FLOAT_SAVED_FRAME_KEY: &str = "Saved Frame";
pub const FLOAT_NODE_KEY: &str = "Node";

/// One floating pane record inside a tab arrangement (`TAB_ARRANGEMENT_FLOATING_PANES`).
#[derive(Clone, Debug, PartialEq)]
pub struct FloatRecord {
    pub frame: crate::layout::Rect,
    pub container: (f32, f32),
    pub desired_grid: Option<(u16, u16)>,
    pub saved_frame: Option<crate::layout::Rect>,
    pub session: Value,
    pub active: bool,
    pub title_bar: bool,
}

fn rect_of(v: &Value) -> Option<crate::layout::Rect> {
    let x = num(v.get("x"))? as f32;
    let y = num(v.get("y"))? as f32;
    let w = num(v.get("width"))? as f32;
    let h = num(v.get("height"))? as f32;
    (x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()).then_some(crate::layout::Rect { x, y, w: w.max(0.0), h: h.max(0.0) })
}

fn desired_grid_of(v: &Value) -> Option<(u16, u16)> {
    let cols = v.get("columns").and_then(|x| x.as_integer()).filter(|i| *i >= 1).map(|i| i.min(MAX_SAVED_GRID as i64) as u16)?;
    let rows = v.get("rows").and_then(|x| x.as_integer()).filter(|i| *i >= 1).map(|i| i.min(MAX_SAVED_GRID as i64) as u16)?;
    Some((cols, rows))
}

/// Encodes one floating pane record for `TAB_ARRANGEMENT_FLOATING_PANES`.
pub fn float_record(r: &FloatRecord) -> Value {
    let mut t = Table::new();
    t.insert(FLOAT_FRAME_KEY.into(), frame(r.frame.x as f64, r.frame.y as f64, r.frame.w as f64, r.frame.h as f64));
    t.insert(FLOAT_CONTAINER_SIZE_KEY.into(), frame(0.0, 0.0, r.container.0 as f64, r.container.1 as f64));
    if let Some((cols, rows)) = r.desired_grid {
        let mut g = Table::new();
        g.insert("columns".into(), Value::Integer(cols as i64));
        g.insert("rows".into(), Value::Integer(rows as i64));
        t.insert(FLOAT_DESIRED_GRID_KEY.into(), Value::Table(g));
    }
    if let Some(s) = r.saved_frame {
        t.insert(FLOAT_SAVED_FRAME_KEY.into(), frame(s.x as f64, s.y as f64, s.w as f64, s.h as f64));
    }
    if !r.title_bar {
        t.insert("Title Bar".into(), Value::Boolean(false));
    }
    let node = node_with_active(&Tree::Leaf(r.session.clone()), r.frame.w as f64, r.frame.h as f64, r.active.then_some(0));
    t.insert(FLOAT_NODE_KEY.into(), node);
    Value::Table(t)
}

/// Decodes floating pane records and the hidden flag from a tab arrangement table.
pub fn tab_floats(tab: &Value) -> (Vec<FloatRecord>, bool) {
    let hidden = tab.get(FLOATING_PANES_HIDDEN_KEY).and_then(|v| v.as_bool()).unwrap_or(false);
    let Some(records) = tab.get(FLOATING_PANES_KEY).and_then(|v| v.as_array()) else {
        return (Vec::new(), false);
    };
    let mut out = Vec::new();
    for rec in records.iter().take(MAX_PANES) {
        let Some(node) = rec.get(FLOAT_NODE_KEY) else { continue };
        if node.get("View Type").and_then(|v| v.as_str()) != Some("SessionView") {
            continue;
        }
        let Some(session) = node.get("Session").cloned() else { continue };
        let frame = rec.get(FLOAT_FRAME_KEY).and_then(rect_of).unwrap_or(crate::layout::Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 });
        let container = rec.get(FLOAT_CONTAINER_SIZE_KEY).and_then(rect_of).map_or((0.0, 0.0), |r| (r.w, r.h));
        let desired_grid = rec.get(FLOAT_DESIRED_GRID_KEY).and_then(desired_grid_of);
        let saved_frame = rec.get(FLOAT_SAVED_FRAME_KEY).and_then(rect_of).filter(|r| r.w > 0.0 && r.h > 0.0);
        let active = node.get("Is Active").and_then(|v| v.as_bool()).unwrap_or(false);
        let title_bar = rec.get("Title Bar").and_then(|v| v.as_bool()).unwrap_or(true);
        out.push(FloatRecord { frame, container, desired_grid, saved_frame, session, active, title_bar });
    }
    (out, hidden)
}

/// A float record matching `guid` in `tab`, if any.
pub fn float_record_for_guid(tab: &Value, guid: &str) -> Option<FloatRecord> {
    tab_floats(tab).0.into_iter().find(|r| session_guid(&r.session).as_deref() == Some(guid))
}

/// Strips the four `Tab Group Parent *` keys from a tab arrangement table (used when saving a
/// sub-group alone as a window arrangement).
pub fn arrangement_removing_parent(v: &Value) -> Value {
    let Some(t) = v.as_table() else { return v.clone() };
    let mut out = t.clone();
    for k in [GROUP_PARENT_ID, GROUP_PARENT_NAME, GROUP_PARENT_COLOR, GROUP_PARENT_COLLAPSED] {
        out.remove(k);
    }
    Value::Table(out)
}

/// Strips all tab group and parent group keys from a tab arrangement table (used when saving a
/// partial group selection as a window arrangement).
pub fn arrangement_removing_group(v: &Value) -> Value {
    let Some(t) = v.as_table() else { return v.clone() };
    let mut out = t.clone();
    for k in [
        GROUP_ID,
        GROUP_NAME,
        GROUP_COLOR,
        GROUP_COLLAPSED,
        GROUP_PARENT_ID,
        GROUP_PARENT_NAME,
        GROUP_PARENT_COLOR,
        GROUP_PARENT_COLLAPSED,
    ] {
        out.remove(k);
    }
    Value::Table(out)
}

/// A tab table's pinned flag and group (`TAB:3631-3638`). A group with no name reads "" and
/// one with no color the palette's blue, iTerm2's `tabGroupsInWindow` fallbacks
/// (`PT:9036-9038`); an empty id is no group.
pub fn tab_pin_group(t: &Value) -> (bool, Option<crate::tab_groups::TabGroup>) {
    let pinned = t.get(PINNED).and_then(|v| v.as_bool()).unwrap_or(false);
    let group = t.get(GROUP_ID).and_then(|v| v.as_str()).filter(|id| !id.is_empty()).map(|id| {
        let parent = t.get(GROUP_PARENT_ID).and_then(|v| v.as_str()).filter(|pid| !pid.is_empty()).map(|pid| crate::tab_groups::ParentGroup {
            id: pid.to_string(),
            name: t.get(GROUP_PARENT_NAME).and_then(|v| v.as_str()).unwrap_or("").to_string(),
            color: t.get(GROUP_PARENT_COLOR).and_then(color_of_dict).unwrap_or(crate::tab_groups::PALETTE[0]),
            collapsed: t.get(GROUP_PARENT_COLLAPSED).and_then(|v| v.as_bool()).unwrap_or(false),
        });
        crate::tab_groups::TabGroup {
            id: id.to_string(),
            name: t.get(GROUP_NAME).and_then(|v| v.as_str()).unwrap_or("").to_string(),
            color: t.get(GROUP_COLOR).and_then(color_of_dict).unwrap_or(crate::tab_groups::PALETTE[0]),
            collapsed: t.get(GROUP_COLLAPSED).and_then(|v| v.as_bool()).unwrap_or(false),
            parent,
        }
    });
    (pinned, group)
}

/// iTerm2's color dictionary (`dictionaryValue`, `NSColor+iTerm.m:826-838`), in sRGB.
pub fn color_dict(c: Rgb) -> Value {
    let mut t = Table::new();
    t.insert("Color Space".into(), Value::String("sRGB".into()));
    for (k, v) in [("Red Component", c.r), ("Green Component", c.g), ("Blue Component", c.b)] {
        t.insert(k.into(), Value::Float(v as f64 / 255.0));
    }
    t.insert("Alpha Component".into(), Value::Float(1.0));
    Value::Table(t)
}

/// A color dictionary's color, or None when a component is missing. Reading an arrangement
/// file turns iTerm2's dictionary into Termurion's r, g, b table (`import::from_plist`, which
/// also converts Display P3), so both forms are read.
pub fn color_of_dict(v: &Value) -> Option<Rgb> {
    let comp = |long: &str, short: &str| num(v.get(long).or_else(|| v.get(short)));
    let byte = |f: f64| (f.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(crate::palette::rgb(byte(comp("Red Component", "r")?), byte(comp("Green Component", "g")?), byte(comp("Blue Component", "b")?)))
}

/// What a window table records.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowFacts {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub style: i64,
    pub selected_tab: usize,
    pub title: Option<String>,
    pub size_locked: bool,
    pub layout_locked: bool,
    pub percent: (f64, f64),
    pub cells: (u16, u16),
    /// The window's Use Transparency (`PT:198`); absent in a table that never wrote it.
    pub use_transparency: Option<bool>,
}

/// A window table in iTerm2's keys.
pub fn window(f: WindowFacts, tabs: Vec<Value>) -> Value {
    let mut t = Table::new();
    for (k, v) in [("X Origin", f.x), ("Y Origin", f.y), ("Width", f.w), ("Height", f.h)] {
        t.insert(k.into(), Value::Float(v));
    }
    t.insert("Window Type".into(), Value::Integer(f.style));
    t.insert("Selected Tab Index".into(), Value::Integer(f.selected_tab as i64));
    t.insert("Size Locked".into(), Value::Boolean(f.size_locked));
    t.insert("Layout Locked".into(), Value::Boolean(f.layout_locked));
    t.insert("Desired Screen Width Percentage".into(), Value::Float(f.percent.0));
    t.insert("Desired Screen Height Percentage".into(), Value::Float(f.percent.1));
    t.insert("Desired Columns".into(), Value::Integer(f.cells.0 as i64));
    t.insert("Desired Rows".into(), Value::Integer(f.cells.1 as i64));
    if let Some(x) = f.title {
        t.insert("Title Override".into(), Value::String(x));
    }
    if let Some(u) = f.use_transparency {
        t.insert(crate::transparency::USE_KEY.into(), Value::Boolean(u));
    }
    t.insert("Tabs".into(), Value::Array(tabs));
    Value::Table(t)
}

/// A window table's facts, for restoring.
/// The frame a window is saved with: a minimized window (Windows parks it at -32000) has no
/// useful frame, so it is saved without one and restores where placement puts it.
pub fn saved_frame(pos: (i32, i32), size: (u32, u32), minimized: bool) -> (f64, f64, f64, f64) {
    // Windows parks a minimized window at -32000; no monitor reaches that far.
    if minimized || pos.0 <= -32000 || pos.1 <= -32000 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    (pos.0 as f64, pos.1 as f64, size.0 as f64, size.1 as f64)
}

pub fn window_facts(w: &Value) -> WindowFacts {
    let f = |k: &str| num(w.get(k)).unwrap_or(0.0);
    let b = |k: &str| w.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
    WindowFacts {
        x: f("X Origin"),
        y: f("Y Origin"),
        w: f("Width"),
        h: f("Height"),
        style: w.get("Window Type").and_then(|v| v.as_integer()).unwrap_or(0),
        selected_tab: w.get("Selected Tab Index").and_then(|v| v.as_integer()).unwrap_or(0).max(0) as usize,
        title: w.get("Title Override").and_then(|v| v.as_str()).map(str::to_string),
        size_locked: b("Size Locked"),
        layout_locked: b("Layout Locked"),
        percent: (num(w.get("Desired Screen Width Percentage")).unwrap_or(100.0), num(w.get("Desired Screen Height Percentage")).unwrap_or(100.0)),
        cells: (w.get("Desired Columns").and_then(|v| v.as_integer()).unwrap_or(80) as u16, w.get("Desired Rows").and_then(|v| v.as_integer()).unwrap_or(25) as u16),
        use_transparency: w.get(crate::transparency::USE_KEY).and_then(|v| v.as_bool()),
    }
}

/// The date, the time to the minute, and the time to the second, for arrangement names.
pub fn date_names(t: (u16, u16, u16, u16, u16, u16)) -> (String, String, String) {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (y, mo, d, h, mi, s) = t;
    let month = MONTHS.get((mo as usize).saturating_sub(1)).copied().unwrap_or("");
    let (h12, ampm) = match h {
        0 => (12, "AM"),
        1..=11 => (h, "AM"),
        12 => (12, "PM"),
        _ => (h - 12, "PM"),
    };
    (format!("{month} {d}, {y}"), format!("{h12}:{mi:02} {ampm}"), format!("{h12}:{mi:02}:{s:02} {ampm}"))
}


/// The profile a restored session starts with (`PS:2013-2029`, `PS:1960-1969`).
#[derive(Clone, Debug, PartialEq)]
pub enum ProfileChoice {
    /// The saved profile with this Guid.
    Saved(String),
    /// The arrangement's own copy, restored as a session copy.
    Embedded(Table),
    /// A missing profile whose copy has no Name or no Guid (iTerm2 3.5.7's corruption).
    Broken,
    /// No profile in the arrangement: the default one.
    Default,
}

/// The saved profile with the arrangement's Guid, else the arrangement's own copy. The
/// copy's Original Guid decides only whether the profile counts as missing, and only a
/// missing one whose copy lacks its Name or Guid is broken. `saved` is (Guid, Name) of
/// every saved profile.
pub fn choose_profile(session: &Value, saved: &[(String, String)]) -> ProfileChoice {
    let Some(copy) = session.get("Bookmark").and_then(|b| b.as_table()) else { return ProfileChoice::Default };
    let is_saved = |key: &str| copy.get(key).and_then(|v| v.as_str()).is_some_and(|g| saved.iter().any(|(s, _)| s == g));
    if is_saved("Guid") {
        return ProfileChoice::Saved(copy["Guid"].as_str().unwrap_or_default().to_string());
    }
    let missing = !is_saved(crate::session_profile::ORIGINAL_GUID);
    if missing && (copy.get("Name").is_none() || copy.get("Guid").is_none()) {
        return ProfileChoice::Broken;
    }
    ProfileChoice::Embedded(copy.clone())
}

pub const TAB_BAR_ORDER_KEY: &str = crate::tab_bar_order::ARRANGEMENT_KEY;
pub const RICH_TAB_CONTENT_PROFILE_GUID_KEY: &str = crate::tab_content::FOLLOWED_PROFILE_GUID_KEY;

pub fn write_rich_tab_content(w: &mut Table, snap: &crate::tab_content::TabContentProfileSnapshot) {
    snap.write_to_table(w);
}

pub fn read_rich_tab_content(w: &Value) -> Option<crate::tab_content::TabContentProfileSnapshot> {
    w.as_table().and_then(crate::tab_content::TabContentProfileSnapshot::from_arrangement)
}

pub const TAB_BAR_SORT_KEY: &str = "Tab Bar Sort";
pub const TAB_BAR_SORT_REVERSED_KEY: &str = "Tab Bar Sort Reversed";

/// Writes a window's tab bar grouping, sort and direction into its arrangement table. Each key is
/// omitted at its default, as iTerm2 does.
pub fn write_tab_bar_order(w: &mut Table, order: crate::tab_bar_order::SavedOrder) {
    let (group, sort, reversed) = order.to_saved();
    if group != 0 {
        w.insert(TAB_BAR_ORDER_KEY.into(), Value::Integer(group));
    } else {
        w.remove(TAB_BAR_ORDER_KEY);
    }
    match sort {
        Some(sort) => {
            w.insert(TAB_BAR_SORT_KEY.into(), Value::Integer(sort));
        }
        None => {
            w.remove(TAB_BAR_SORT_KEY);
        }
    }
    if reversed {
        w.insert(TAB_BAR_SORT_REVERSED_KEY.into(), Value::Boolean(true));
    } else {
        w.remove(TAB_BAR_SORT_REVERSED_KEY);
    }
}

/// Reads `"Tab Bar Order"`, `"Tab Bar Sort"` and `"Tab Bar Sort Reversed"` from a saved window
/// arrangement table. 1.1.19 windows have only the first (0, 1, 2); absent or unknown is the default.
pub fn read_tab_bar_order(w: &Value) -> crate::tab_bar_order::SavedOrder {
    crate::tab_bar_order::SavedOrder::from_saved(
        w.get(TAB_BAR_ORDER_KEY).and_then(|v| v.as_integer()),
        w.get(TAB_BAR_SORT_KEY).and_then(|v| v.as_integer()),
        w.get(TAB_BAR_SORT_REVERSED_KEY).and_then(|v| v.as_bool()).unwrap_or(false),
    )
}

/// Writes a pane's reference into its session table (session restoration only).
pub fn save_reference(session: &mut Table, guid: &str) {
    session.insert(SESSION_REF_KEY.into(), Value::String(guid.into()));
}

/// Writes a pane's stable id into its session table (session restoration only).
pub fn save_stable_id(session: &mut Table, id: &str) {
    session.insert(STABLE_ID_KEY.into(), Value::String(id.into()));
}

/// Writes a pane's FX pick into its session table (session restoration only); Auto writes nothing.
pub fn save_fx_pick(session: &mut Table, pick: Option<&str>) {
    if let Some(name) = pick {
        session.insert(FX_PROFILE_KEY.into(), Value::String(name.into()));
    }
}

/// The FX pick a restored session may take: only the launch's own restoration, never a file.
pub fn adoptable_fx_pick(session: &Value, launch: bool) -> Option<String> {
    let name = session.get(ADOPT_FX_KEY)?.as_str()?;
    (launch && !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)).then(|| name.to_string())
}

/// At launch: the saved reference and stable id become adoptable (the persisted keys are
/// removed, and a marker a file carried is dropped first).
pub fn mark_adoptable(session: &mut Table) {
    session.remove(ADOPT_REF_KEY);
    if let Some(saved) = session.remove(SESSION_REF_KEY) {
        session.insert(ADOPT_REF_KEY.into(), saved);
    }
    session.remove(ADOPT_STABLE_KEY);
    if let Some(saved) = session.remove(STABLE_ID_KEY) {
        session.insert(ADOPT_STABLE_KEY.into(), saved);
    }
    session.remove(ADOPT_FX_KEY);
    if let Some(saved) = session.remove(FX_PROFILE_KEY) {
        session.insert(ADOPT_FX_KEY.into(), saved);
    }
}

/// The stable id a restored session may adopt: a canonical one only.
pub fn adoptable_stable_id(session: &Value) -> Option<String> {
    crate::stable_id::canonical(session.get(ADOPT_STABLE_KEY)?.as_str()?)
}

/// The reference a restored session may adopt: a well-formed UUID only, upper-cased.
pub fn adoptable_reference(session: &Value) -> Option<String> {
    let text = session.get(ADOPT_REF_KEY)?.as_str()?;
    (text.len() == 36 && uuid::Uuid::parse_str(text).is_ok()).then(|| text.to_uppercase())
}

/// The reference a restored pane takes: the adoptable one unless a live pane already holds it
/// (`held`); None keeps the pane's fresh one.
pub fn restore_reference(saved: Option<String>, held: &dyn Fn(&str) -> bool) -> Option<String> {
    saved.filter(|g| !held(g))
}

/// The reference a session table lets its pane take, by where the table came from: only the
/// launch's own restoration of the saved state (`launch`) adopts one; a saved arrangement, a
/// file, Duplicate Window or Duplicate Tab never does, whatever the table holds. A well-formed
/// reference that no live pane (`held`) has; None keeps the pane's fresh one.
pub fn reference_for(session: &Value, launch: bool, held: &dyn Fn(&str) -> bool) -> Option<String> {
    if !launch {
        return None;
    }
    restore_reference(adoptable_reference(session), held)
}

/// A session's own id in the arrangement ("Session GUID").
pub fn session_guid(session: &Value) -> Option<String> {
    session.get("Session GUID").and_then(|v| v.as_str()).map(str::to_string)
}

/// Runs `f` on every session table in the windows.
fn each_session(windows: &mut [Value], f: &mut dyn FnMut(&mut Table)) {
    fn walk(node: &mut Value, f: &mut dyn FnMut(&mut Table)) {
        let Some(t) = node.as_table_mut() else { return };
        if let Some(Value::Table(s)) = t.get_mut("Session") {
            f(s);
        }
        if let Some(Value::Array(kids)) = t.get_mut("Subviews") {
            for k in kids {
                walk(k, f);
            }
        }
    }
    for w in windows {
        if let Some(Value::Array(tabs)) = w.as_table_mut().and_then(|t| t.get_mut("Tabs")) {
            for tab in tabs {
                if let Some(t) = tab.as_table_mut() {
                    if let Some(root) = t.get_mut("Root") {
                        walk(root, f);
                    }
                    if let Some(Value::Array(floats)) = t.get_mut(FLOATING_PANES_KEY) {
                        for rec in floats {
                            if let Some(node) = rec.as_table_mut().and_then(|rt| rt.get_mut(FLOAT_NODE_KEY)) {
                                walk(node, f);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The windows with `change` applied to the session whose id is `session_guid`, wherever
/// it is.
fn repaired(windows: &[Value], session_guid: &str, change: &dyn Fn(&mut Table)) -> Vec<Value> {
    let mut out = windows.to_vec();
    each_session(&mut out, &mut |s| {
        if s.get("Session GUID").and_then(|v| v.as_str()) == Some(session_guid) {
            change(s);
        }
    });
    out
}

/// Repair: the session's initial folder becomes `folder` (`iTermController.m:471-482`).
pub fn replace_folder(windows: &[Value], session_guid: &str, folder: &str) -> Vec<Value> {
    repaired(windows, session_guid, &|s| {
        s.insert("Working Directory".into(), Value::String(folder.into()));
    })
}

/// Assign Profile: the session's profile becomes `profile` (`PS:24104-24114`).
pub fn replace_profile(windows: &[Value], session_guid: &str, profile: &Table) -> Vec<Value> {
    repaired(windows, session_guid, &|s| {
        s.insert("Bookmark".into(), Value::Table(profile.clone()));
    })
}

/// A restored session's folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Folder {
    /// Contents came with it: this folder, whatever the profile says.
    Forced(String),
    /// Start in the user's home directory, without probing `start_source`.
    Home,
    /// The profile's working-directory rule decides, with this as the previous folder.
    Previous(String),
    None,
}

/// A restored session's folder rule, with the folder as the Windows path it names (the OSC 7
/// form "/D:/x" is D:\x, "~" the home folder: `profile::local_folder`). Contents force only
/// such a path: another (WSL, MSYS, a remote host's) cannot be a Windows shell's folder, so
/// the profile's rule decides. An `ssh` session's "~" is the remote host's home, so it is
/// never this machine's.
pub fn folder_for(session: &Value, ssh: bool) -> Folder {
    let Some(d) = session.get("Working Directory").and_then(|v| v.as_str()) else { return Folder::None };
    let local = if ssh { crate::platform::paths::windows_local_path(d) } else { crate::profile::local_folder(d) };
    match local.map(|p| p.display().to_string()) {
        Some(local) if contents(session).is_some() || styled_contents(session).is_some() => Folder::Forced(local),
        Some(local) => Folder::Previous(local),
        None => Folder::Previous(d.into()),
    }
}

pub const CONTENTS_KEY: &str = "Termurion Contents";
/// Session restoration only: the pane's own chat reference (`Pane::session_guid`), under a key
/// of its own. Never "Session GUID": Repair and Assign Profile match sessions by that.
pub const SESSION_REF_KEY: &str = "Termurion Session Reference";
/// Set on a session while the launch restores it: the saved reference it may adopt. The
/// persisted `SESSION_REF_KEY` becomes this only when the saved windows are read at launch, but
/// the marker is data and a file can hold it: what keeps an arrangement, a file or a duplicate
/// from handing a pane someone else's reference is `reference_for`, which reads it only when the
/// caller says the table is the launch's own restoration.
pub const ADOPT_REF_KEY: &str = "Termurion Adopt Reference";
/// Session restoration only: the pane's stable id (`Pane::stable_id`), which a model names the
/// session by. Written only by `Contents::restoring` snapshots; never in an arrangement or file.
pub const STABLE_ID_KEY: &str = "Termurion Stable Session ID";
/// Session restoration only: the pane's FX profile pick, by name. Absent means Auto. Written
/// only by restoration snapshots; never in an arrangement or file.
pub const FX_PROFILE_KEY: &str = "Termurion FX Profile";
/// The launch's marker for the saved FX pick (as `ADOPT_STABLE_KEY` is for the stable id).
pub const ADOPT_FX_KEY: &str = "Termurion Adopt FX Profile";
/// The launch's marker for the saved stable id (as `ADOPT_REF_KEY` is for the reference).
pub const ADOPT_STABLE_KEY: &str = "Termurion Adopt Stable Session ID";
/// Session restoration's contents: styled text (SGR sequences only).
pub const STYLED_KEY: &str = "Termurion Styled Contents";
/// Set on a session while it is restored: the banner line to draw under its contents.
pub const BANNER_KEY: &str = "Termurion Banner";
/// Session restoration: where the cursor was on the screen (`{Row, Column}`).
pub const CURSOR_KEY: &str = "Termurion Cursor";

/// A window that is a profile's hotkey window (iTerm2's keys).
pub const HOTKEY_WINDOW_KEY: &str = "Is Hotkey Window";
pub const HOTKEY_GUID_KEY: &str = "Hotkey Profile GUID";

/// The profile of a saved hotkey window.
pub fn hotkey_guid(window: &Value) -> Option<String> {
    let is = window.get(HOTKEY_WINDOW_KEY).and_then(|v| v.as_bool()).unwrap_or(false);
    is.then(|| window.get(HOTKEY_GUID_KEY).and_then(|v| v.as_str()).map(str::to_string)).flatten()
}

/// The most columns or rows a saved grid is taken at: what a profile's Columns and Rows allow
/// (schema/profile.toml, max 1250).
pub const MAX_SAVED_GRID: usize = 1250;

/// The grid a session was saved at (`Columns`, `Rows`), held to `MAX_SAVED_GRID` each: the file may
/// be corrupt or another party's.
pub fn saved_grid(session: &Value) -> Option<(usize, usize)> {
    let n = |k: &str| session.get(k).and_then(|v| v.as_integer()).filter(|i| *i >= 1).map(|i| (i as u64).min(MAX_SAVED_GRID as u64) as usize);
    Some((n("Columns")?, n("Rows")?))
}

/// The saved grid a restore feeds at, held to `MAX_SAVED_GRID` each. Any size up to that is
/// used, however much smaller the pane is (a big monitor restored on a laptop).
pub fn usable_saved_grid(saved: (usize, usize)) -> (usize, usize) {
    (saved.0.clamp(1, MAX_SAVED_GRID), saved.1.clamp(1, MAX_SAVED_GRID))
}

/// An archived session restored from an Undo Close: the archive file it came from, so closing it
/// again reuses that file (iTerm2 4acdd013c).
pub const ARCHIVE_SOURCE_KEY: &str = "Termurion Archive Source";

/// The archive file a session names as its own: an absolute `.itermarchive` path.
pub fn archive_source(session: &Value) -> Option<std::path::PathBuf> {
    let p = std::path::PathBuf::from(session.get(ARCHIVE_SOURCE_KEY)?.as_str()?);
    (p.is_absolute() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("itermarchive"))).then_some(p)
}

/// Session restoration: the scroll region a running program had set (`{Top, Bottom}`, the bottom
/// one past the last row), saved only while it is not the whole screen.
pub const SCROLL_REGION_KEY: &str = "Termurion Scroll Region";

/// The saved scroll region, held to a sane shape: the file may be corrupt or another party's.
pub fn saved_scroll_region(session: &Value) -> Option<(usize, usize)> {
    let r = session.get(SCROLL_REGION_KEY)?;
    let n = |k: &str| r.get(k).and_then(|v| v.as_integer()).filter(|i| (0..=MAX_SAVED_GRID as i64).contains(i)).map(|i| i as usize);
    let (top, bottom) = (n("Top")?, n("Bottom")?);
    (top + 1 < bottom).then_some((top, bottom))
}

/// The table `saved_scroll_region` reads, for a region that is not the whole `rows`-row screen.
pub fn scroll_region_value(region: (usize, usize), rows: usize) -> Option<Value> {
    if region == (0, rows) || region.0 + 1 >= region.1 {
        return None;
    }
    let mut t = toml::Table::new();
    t.insert("Top".into(), Value::Integer(region.0 as i64));
    t.insert("Bottom".into(), Value::Integer(region.1 as i64));
    Some(Value::Table(t))
}

pub fn saved_cursor(session: &Value) -> Option<(usize, usize)> {
    let c = session.get(CURSOR_KEY)?;
    let n = |k: &str| c.get(k).and_then(|v| v.as_integer()).filter(|i| (0..100_000).contains(i)).map(|i| i as usize);
    Some((n("Row")?, n("Column")?))
}

/// Set on a session while it is restored: the host session to take over (`{Id, Pid, Since}`).
pub const ATTACH_KEY: &str = "Termurion Attach";

/// Not iTerm2's: a session that a restore built idle and that nobody has started since (13y2 final
/// review I1). Its profile may be a delivered arrangement's copy with a command, so every later restore
/// builds it idle again, whatever file it comes back from, until the person starts it.
pub const IDLE_KEY: &str = "Termurion Idle";

/// Marks a session table as held idle (`IDLE_KEY`).
pub fn mark_idle(session: &mut Value) {
    if let Some(t) = session.as_table_mut() {
        t.insert(IDLE_KEY.into(), Value::Boolean(true));
    }
}

/// Whether a session table is held idle: only a true mark counts.
pub fn held_idle(session: &Value) -> bool {
    session.get(IDLE_KEY).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// iTerm2's keys for a session that was a tmux gateway (`PS:289-294`, written at `PS:7912-7920`).
pub const TMUX_GATEWAY_KEY: &str = "Is Tmux Gateway";
pub const TMUX_SESSION_NAME_KEY: &str = "Tmux Gateway Session Name";
pub const TMUX_SESSION_ID_KEY: &str = "Tmux Gateway Session ID";
pub const TMUX_DCS_ID_KEY: &str = "Tmux DCS ID";

/// A saved tmux gateway: the tmux session it was attached to and its DCS id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedGateway {
    pub name: String,
    pub id: u32,
    pub dcs_id: Option<String>,
}

/// Marks a session table as a tmux gateway attached to `g`.
pub fn mark_tmux_gateway(session: &mut Value, g: &SavedGateway) {
    let Some(t) = session.as_table_mut() else { return };
    t.insert(TMUX_GATEWAY_KEY.into(), Value::Boolean(true));
    t.insert(TMUX_SESSION_NAME_KEY.into(), Value::String(g.name.clone()));
    t.insert(TMUX_SESSION_ID_KEY.into(), Value::Integer(i64::from(g.id)));
    if let Some(d) = &g.dcs_id {
        t.insert(TMUX_DCS_ID_KEY.into(), Value::String(d.clone()));
    }
}

/// The tmux gateway a session table was. Only a flag with the session's name and id counts
/// (`PS:2545-2547`), so a file without them (older ones too) restores a plain session.
pub fn tmux_gateway(session: &Value) -> Option<SavedGateway> {
    if !session.get(TMUX_GATEWAY_KEY).and_then(|v| v.as_bool()).unwrap_or(false) {
        return None;
    }
    // Plain text of a sane size, as any name a file holds.
    let text = |k: &str, max: usize| session.get(k).and_then(|v| v.as_str()).filter(|s| s.len() <= max && !s.chars().any(char::is_control)).map(str::to_string);
    let name = text(TMUX_SESSION_NAME_KEY, 1024)?;
    let id = session.get(TMUX_SESSION_ID_KEY).and_then(|v| v.as_integer()).and_then(|i| u32::try_from(i).ok())?;
    Some(SavedGateway { name, id, dcs_id: text(TMUX_DCS_ID_KEY, 128) })
}

/// The text saved "with contents".
pub fn contents(session: &Value) -> Option<&str> {
    session.get(CONTENTS_KEY).and_then(|v| v.as_str())
}

pub fn styled_contents(session: &Value) -> Option<&str> {
    session.get(STYLED_KEY).and_then(|v| v.as_str())
}


/// An arrangement file (iTerm2's plist: an array of window dictionaries).
pub fn from_plist(bytes: &[u8]) -> Result<Vec<Value>, String> {
    let root = plist::Value::from_reader(std::io::Cursor::new(bytes)).map_err(|e| format!("not an arrangement file: {e}"))?;
    let arr = root.as_array().ok_or("not an arrangement file: it holds no list of windows")?;
    let windows: Vec<Value> = arr.iter().filter_map(crate::import::from_plist).filter(|w| w.get("Tabs").and_then(|t| t.as_array()).is_some()).collect();
    if windows.is_empty() {
        return Err("not an arrangement file: it holds no windows".into());
    }
    Ok(windows)
}

/// How the trust question names the profile of a session with no Bookmark table.
const DEFAULT_PROFILE_NAME: &str = "Default profile";

fn trust_session_lines(s: &Value, lines: &mut Vec<String>) {
    // Pending Jumps reach a remote `eval`: every hop is named, also for a session
    // with no Bookmark table, which restores with the default profile and takes its
    // hops when that profile is an SSH one (final review I3).
    let pname = profile_of(s).map_or_else(|| DEFAULT_PROFILE_NAME.to_string(), |(_, name, _)| name);
    for hop in s.get(crate::ssh_jumps::PENDING_JUMPS_KEY).map(crate::ssh_jumps::jumps_from).unwrap_or_default() {
        lines.push(format!("Profile \u{201c}{pname}\u{201d} connects through: {}", hop.sshargs.trim_end()));
    }
    let Some((_, pname, prof)) = profile_of(s) else { return };
    let get = |k: &str| prof.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    if get("Custom Command") == "Yes" && !get("Command").is_empty() {
        lines.push(format!("Profile \u{201c}{pname}\u{201d} runs: {}", get("Command")));
    }
    if !get("Initial Text").is_empty() {
        lines.push(format!("Profile \u{201c}{pname}\u{201d} types: {}", get("Initial Text")));
    }
    let mut shown = prof.clone();
    if !without_network_folders(&mut shown).is_empty() {
        lines.push(format!("Profile \u{201c}{pname}\u{201d} names a network path (a folder, icon, image or ssh file); Termurion ignores it."));
    }
    // Where the profile would write raw shell output and a saved archive (an unset
    // folder is the home folder).
    let on = |k: &str| prof.get(k).is_some_and(|v| v.as_bool().unwrap_or_else(|| v.as_str().is_some_and(|t| t == "Yes")));
    let folder = |k: &str| Some(get(k)).filter(|f| !f.is_empty()).unwrap_or_else(|| "your home folder".to_string());
    if on("Automatically Log") {
        let name = Some(get("Log Filename Format")).filter(|f| !f.is_empty()).unwrap_or_else(|| "the automatic log name".to_string());
        lines.push(format!("Profile \u{201c}{pname}\u{201d} writes a log of the session to: {} (named {name}, always ending in .log).", folder("Log Directory")));
    }
    if on("Archive On Closure") {
        lines.push(format!("Profile \u{201c}{pname}\u{201d} archives the session when it closes, to: {}.", folder("Archive Directory")));
    }
    if prof.get("Triggers").and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty()) {
        lines.push(format!("Profile \u{201c}{pname}\u{201d} has triggers."));
    }
}

/// The question before opening a downloaded arrangement file: what its profiles would run.
pub fn trust_text(name: &str, windows: &[Value]) -> String {
    let mut lines = vec![format!("Open the arrangement \u{201c}{name}\u{201d}?"), String::new()];
    for w in windows {
        for t in w.get("Tabs").and_then(|t| t.as_array()).into_iter().flatten() {
            if let Some(tree) = t.get("Root").and_then(|r| tree_of(r).ok()) {
                for s in tree.leaves() {
                    trust_session_lines(s, &mut lines);
                }
            }
            for f in tab_floats(t).0 {
                trust_session_lines(&f.session, &mut lines);
            }
        }
    }
    if lines.len() == 2 {
        lines.push("It came from another computer.".into());
    }
    lines.push(String::new());
    lines.push("Open it only if you trust where it came from.".into());
    lines.join("\n")
}

pub use crate::start_dir::PATH_KEYS;

/// Empties every path of an arrangement's embedded profile that names a network or device path
/// (`\\host`, `//host`, `\\?\`), however it is padded, and drops such a program or file from
/// its SSH dictionary: Windows connects to the host, so a file from elsewhere could make the
/// person's PC authenticate to it. The profile the person typed themselves keeps its UNC path;
/// one from a file never does (`start_dir::scrub_value` is the one filter every such ingress
/// uses). Returns the keys changed.
pub fn without_network_folders(copy: &mut Table) -> Vec<String> {
    let mut gone = Vec::new();
    for key in crate::start_dir::SCRUBBED_KEYS {
        if copy.get_mut(key).is_some_and(|v| crate::start_dir::scrub_value(key, v)) {
            gone.push(key.to_string());
        }
    }
    gone
}

/// Windows marks a downloaded file with a Zone.Identifier stream (its quarantine flag).
pub fn has_mark_of_the_web(path: &std::path::Path) -> bool {
    let mut s = path.as_os_str().to_os_string();
    s.push(":Zone.Identifier");
    crate::localfs::LocalPath::judge(std::path::PathBuf::from(s)).is_some_and(|stream| crate::localfs::stat(&stream).is_ok())
}


/// Change Profile in Arrangement: every session in every window gets this profile.
pub fn change_profile(windows: &mut [Value], profile: &Table) {
    each_session(windows, &mut |s| {
        s.insert("Bookmark".into(), Value::Table(profile.clone()));
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn start_folder_is_saved_and_restored_locally() {
        use std::path::{Path, PathBuf};
        let mut table = toml::Table::new();
        assert_eq!(start_folder(&Value::Table(table.clone())), None);
        let saved = saved_start(Some(Path::new(r"C:\work\app")), false).unwrap();
        assert_eq!(saved, r"C:\work\app");
        table.insert(START_KEY.into(), Value::String(saved));
        assert_eq!(start_folder(&Value::Table(table.clone())), Some(PathBuf::from(r"C:\work\app")));
        assert_eq!(saved_start(None, false), None);
        assert_eq!(saved_start(Some(Path::new(r"C:\x")), true), None, "a framed pane saves no start folder");
        for bad in [r"\\host\share\x", "//host/share", r"\\?\C:\x", r"..\x", "rel", "/etc", ""] {
            assert_eq!(saved_start(Some(Path::new(bad)), false), None, "{bad} is never saved");
            table.insert(START_KEY.into(), Value::String(bad.into()));
            assert_eq!(start_folder(&Value::Table(table.clone())), None, "{bad} is never restored");
        }
        table.insert(START_KEY.into(), Value::String("D:/logs".into()));
        assert_eq!(start_folder(&Value::Table(table)), Some(PathBuf::from("D:/logs")), "a slash form of a drive path is local");
    }

    use super::*;

    /// Rounds 4 and 5: a saved grid from a corrupt arrangement or an import (9999x9999) is held
    /// to what a profile can ask for, so a restore cannot build a hundred-million-cell grid. A
    /// real big monitor's grid is used as it is.
    #[test]
    fn a_huge_saved_grid_is_held_to_a_real_size() {
        let v = session(9999, 9999, Default::default(), "g", None);
        let got = saved_grid(&v);
        assert!(got.is_some_and(|(c, r)| c <= 1250 && r <= 1250), "{got:?}");
        assert_eq!(usable_saved_grid((9999, 9999)), (1250, 1250));
        assert_eq!(usable_saved_grid((1250, 1250)), (1250, 1250));
        assert_eq!(usable_saved_grid((700, 93)), (700, 93));
        assert_eq!(usable_saved_grid((39, 22)), (39, 22));
    }

    #[test]
    fn arrangement_keeps_use_transparency() {
        let facts = |u| WindowFacts { x: 0.0, y: 0.0, w: 800.0, h: 600.0, style: 0, selected_tab: 0, title: None, size_locked: false, layout_locked: false, percent: (100.0, 100.0), cells: (80, 25), use_transparency: u };
        let w = window(facts(Some(false)), vec![]);
        assert_eq!(w.get("Use Transparency").and_then(|v| v.as_bool()), Some(false));
        assert_eq!(window_facts(&w).use_transparency, Some(false));
        assert_eq!(window_facts(&window(facts(Some(true)), vec![])).use_transparency, Some(true));
        let none = window(facts(None), vec![]);
        assert!(none.get("Use Transparency").is_none());
        assert_eq!(window_facts(&none).use_transparency, None);
    }

    const UUID_A: &str = "6F1C2A3B-0000-4000-8000-000000000001";

    #[test]
    fn the_pane_reference_has_its_own_restore_key() {
        let mut t = Table::new();
        t.insert("Session GUID".into(), Value::String("7".into()));
        save_reference(&mut t, UUID_A);
        assert_eq!(t.get(SESSION_REF_KEY).and_then(|v| v.as_str()), Some(UUID_A));
        assert_eq!(t.get("Session GUID").and_then(|v| v.as_str()), Some("7"), "Repair and Assign Profile still match on it");
        assert_ne!(SESSION_REF_KEY, "Session GUID");
        // Not adoptable until the launch reads it.
        assert_eq!(adoptable_reference(&Value::Table(t.clone())), None);
        mark_adoptable(&mut t);
        assert!(t.get(SESSION_REF_KEY).is_none());
        assert_eq!(adoptable_reference(&Value::Table(t.clone())).as_deref(), Some(UUID_A));
        // A hostile file: a decimal id, junk or an empty text is never adopted; case is normalized.
        for bad in ["4", "", "not-a-uuid", "6F1C2A3B-0000-4000-8000-00000000000Z"] {
            let mut h = Table::new();
            h.insert(ADOPT_REF_KEY.into(), Value::String(bad.into()));
            assert_eq!(adoptable_reference(&Value::Table(h)), None, "{bad:?}");
        }
        let mut lower = Table::new();
        lower.insert(ADOPT_REF_KEY.into(), Value::String(UUID_A.to_lowercase()));
        assert_eq!(adoptable_reference(&Value::Table(lower)).as_deref(), Some(UUID_A));
    }

    #[test]
    fn a_restored_pane_adopts_its_reference_unless_a_live_pane_holds_it() {
        assert_eq!(restore_reference(Some(UUID_A.into()), &|_| false).as_deref(), Some(UUID_A));
        assert_eq!(restore_reference(Some(UUID_A.into()), &|g| g == UUID_A), None, "held: the pane keeps its fresh one");
        assert_eq!(restore_reference(None, &|_| false), None);
    }

    #[test]
    fn minimized_windows_save_no_frame() {
        assert_eq!(saved_frame((10, 20), (800, 600), false), (10.0, 20.0, 800.0, 600.0));
        assert_eq!(saved_frame((-32000, -32000), (160, 28), true), (0.0, 0.0, 0.0, 0.0));
        assert_eq!(saved_frame((-32000, -32000), (160, 28), false), (0.0, 0.0, 0.0, 0.0), "parked, even when the flag is not known");
    }
    use crate::layout::{Axis, Tree};

    fn s(name: &str) -> Value {
        let mut t = Table::new();
        t.insert("Name".into(), Value::String(name.into()));
        Value::Table(t)
    }

    fn leaf_names(t: &Tree<Value>) -> Vec<String> {
        match t {
            Tree::Leaf(v) => vec![v.get("Name").and_then(|n| n.as_str()).unwrap_or("").to_string()],
            Tree::Split { a, b, .. } => [leaf_names(a), leaf_names(b)].concat(),
        }
    }

    #[test]
    fn layouts_round_trip() {
        let tree = Tree::Split {
            axis: Axis::Row,
            ratio: 0.3,
            a: Box::new(Tree::Leaf(s("a"))),
            b: Box::new(Tree::Split { axis: Axis::Column, ratio: 0.5, a: Box::new(Tree::Leaf(s("b"))), b: Box::new(Tree::Leaf(s("c"))) }),
        };
        let root = node(&tree, 1000.0, 600.0);
        assert_eq!(root.get("View Type").and_then(|v| v.as_str()), Some("Splitter"));
        assert_eq!(root.get("isVertical").and_then(|v| v.as_bool()), Some(true), "side by side is a vertical splitter");
        let back = tree_of(&root).unwrap();
        assert_eq!(leaf_names(&back), vec!["a", "b", "c"]);
        let Tree::Split { axis, ratio, b, .. } = &back else { panic!("{back:?}") };
        assert_eq!(*axis, Axis::Row);
        assert!((ratio - 0.3).abs() < 0.01, "{ratio}");
        assert!(matches!(**b, Tree::Split { axis: Axis::Column, .. }));
    }

    #[test]
    fn n_ary_splitters_become_binary() {
        let view = |name: &str, w: f64, h: f64| {
            let mut t = Table::new();
            t.insert("View Type".into(), Value::String("SessionView".into()));
            t.insert("frame".into(), frame(0.0, 0.0, w, h));
            t.insert("Session".into(), s(name));
            Value::Table(t)
        };
        let mut inner = Table::new();
        inner.insert("View Type".into(), Value::String("Splitter".into()));
        inner.insert("isVertical".into(), Value::Boolean(false));
        inner.insert("frame".into(), frame(0.0, 0.0, 400.0, 600.0));
        inner.insert("Subviews".into(), Value::Array(vec![view("c", 400.0, 200.0), view("d", 400.0, 400.0)]));
        let mut root = Table::new();
        root.insert("View Type".into(), Value::String("Splitter".into()));
        root.insert("isVertical".into(), Value::Boolean(true));
        root.insert("Subviews".into(), Value::Array(vec![view("a", 300.0, 600.0), view("b", 300.0, 600.0), Value::Table(inner)]));
        let t = tree_of(&Value::Table(root)).unwrap();
        assert_eq!(leaf_names(&t), vec!["a", "b", "c", "d"]);
        let Tree::Split { axis: Axis::Row, ratio, b, .. } = &t else { panic!() };
        assert!((ratio - 0.3).abs() < 0.01, "a takes 300 of 1000: {ratio}");
        let Tree::Split { axis: Axis::Row, ratio: r2, b: rest, .. } = &**b else { panic!() };
        assert!((r2 - 300.0 / 700.0).abs() < 0.01, "{r2}");
        let Tree::Split { axis: Axis::Column, ratio: r3, .. } = &**rest else { panic!() };
        assert!((r3 - 1.0 / 3.0).abs() < 0.01, "{r3}");
        assert!(tree_of(&Value::String("x".into())).is_err());
    }

    #[test]
    fn sessions_carry_profile_and_folder() {
        let mut profile = Table::new();
        profile.insert("Guid".into(), Value::String("G".into()));
        profile.insert("Name".into(), Value::String("Build".into()));
        let v = session(80, 24, profile, "S1", Some(r"C:\src"));
        assert_eq!(v.get("Columns").and_then(|x| x.as_integer()), Some(80));
        assert_eq!(v.get("Rows").and_then(|x| x.as_integer()), Some(24));
        assert_eq!(v.get("Session GUID").and_then(|x| x.as_str()), Some("S1"));
        assert_eq!(v.get("Working Directory").and_then(|x| x.as_str()), Some(r"C:\src"));
        assert_eq!(profile_of(&v).map(|p| (p.0, p.1)), Some(("G".to_string(), "Build".to_string())));
    }

    #[test]
    fn snapshot_keys_follow_iterm2() {
        let root = node(&Tree::Leaf(s("a")), 800.0, 600.0);
        let t = tab(root, true, Some("build"), false, None);
        assert_eq!(t.get("Is Active").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(t.get("Title Override").and_then(|v| v.as_str()), Some("build"));
        assert!(t.get("Root").is_some());
        let w = window(WindowFacts { x: 10.0, y: 20.0, w: 800.0, h: 600.0, style: 0, selected_tab: 1, title: None, size_locked: true, layout_locked: false, percent: (100.0, 100.0), cells: (80, 25), use_transparency: None }, vec![t.clone(), t]);
        for (k, v) in [("X Origin", 10.0), ("Y Origin", 20.0), ("Width", 800.0), ("Height", 600.0)] {
            assert_eq!(w.get(k).and_then(|x| x.as_float()), Some(v), "{k}");
        }
        assert_eq!(w.get("Window Type").and_then(|v| v.as_integer()), Some(0));
        assert_eq!(w.get("Selected Tab Index").and_then(|v| v.as_integer()), Some(1));
        assert_eq!(w.get("Size Locked").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(w.get("Tabs").and_then(|v| v.as_array()).map(Vec::len), Some(2));
        assert_eq!(date_names((2026, 9, 27, 14, 5, 33)), ("Sep 27, 2026".to_string(), "2:05 PM".to_string(), "2:05:33 PM".to_string()));
    }

    fn profile(pairs: &[(&str, &str)]) -> Table {
        pairs.iter().map(|(k, v)| (k.to_string(), Value::String(v.to_string()))).collect()
    }

    /// Review Focus 6 (R3; `PS:2013-2029`, `PS:1960-1969`).
    #[test]
    fn arrangement_profile_follows_iterm2() {
        let saved = vec![("G1".to_string(), "Default".to_string()), ("G2".to_string(), "Build".to_string())];
        let with = |t: Table| session(80, 24, t, "S1", None);
        assert_eq!(choose_profile(&with(profile(&[("Guid", "G2"), ("Name", "Build")])), &saved), ProfileChoice::Saved("G2".into()));
        let copy = profile(&[("Guid", "SESSION"), ("Original Guid", "G2"), ("Name", "Build")]);
        assert_eq!(choose_profile(&with(copy.clone()), &saved), ProfileChoice::Embedded(copy), "the Original Guid only decides whether it counts as missing");
        let whole = profile(&[("Guid", "gone"), ("Name", "Elsewhere"), ("Command", "cmd")]);
        assert_eq!(choose_profile(&with(whole.clone()), &saved), ProfileChoice::Embedded(whole), "a missing profile restores from the arrangement's own copy");
        assert_eq!(choose_profile(&with(profile(&[("Guid", "gone")])), &saved), ProfileChoice::Broken, "no Name");
        assert_eq!(choose_profile(&with(profile(&[("Name", "Build")])), &saved), ProfileChoice::Broken, "no Guid");
        assert_eq!(choose_profile(&with(Table::new()), &saved), ProfileChoice::Broken, "an empty copy");
        let mut bare = Table::new();
        bare.insert("Session GUID".into(), Value::String("S1".into()));
        assert_eq!(choose_profile(&Value::Table(bare), &saved), ProfileChoice::Default, "no Bookmark");
        let named = profile(&[("Guid", "other"), ("Name", "Build")]);
        assert_eq!(choose_profile(&with(named.clone()), &saved), ProfileChoice::Embedded(named), "a saved profile that only shares the Name is not used");
        assert_eq!(session_guid(&with(Table::new())), Some("S1".to_string()));
        assert_eq!(session_guid(&Value::Table(Table::new())), None);
    }

    /// Two windows: S1 beside S2, then S1 alone.
    fn two_windows() -> Vec<Value> {
        let facts = WindowFacts { x: 0.0, y: 0.0, w: 800.0, h: 600.0, style: 0, selected_tab: 0, title: None, size_locked: false, layout_locked: false, percent: (100.0, 100.0), cells: (80, 25), use_transparency: None };
        let s = |g: &str| session(80, 24, profile(&[("Guid", "P"), ("Name", "Plain")]), g, Some(r"C:\old"));
        let split = Tree::Split { axis: Axis::Column, ratio: 0.5, a: Box::new(Tree::Leaf(s("S1"))), b: Box::new(Tree::Leaf(s("S2"))) };
        vec![window(facts.clone(), vec![tab(node(&split, 800.0, 600.0), true, None, false, None)]), window(facts, vec![tab(node(&Tree::Leaf(s("S1")), 800.0, 600.0), true, None, false, None)])]
    }

    fn sessions_of(windows: &[Value]) -> Vec<Value> {
        windows.iter().flat_map(|w| w.get("Tabs").and_then(|t| t.as_array()).cloned().unwrap_or_default()).flat_map(|t| tree_of(t.get("Root").unwrap()).unwrap().leaves().into_iter().cloned().collect::<Vec<_>>()).collect()
    }

    /// Repair rewrites only that session (`iTermController.m:438-482`).
    #[test]
    fn repairs_follow_iterm2() {
        let windows = two_windows();
        let folder = |s: &Value| s.get("Working Directory").and_then(|v| v.as_str()).map(str::to_string);
        let fixed = replace_folder(&windows, "S1", r"D:\w");
        let got: Vec<(Option<String>, Option<String>)> = sessions_of(&fixed).iter().map(|s| (session_guid(s), folder(s))).collect();
        assert_eq!(got, vec![(Some("S1".into()), Some(r"D:\w".into())), (Some("S2".into()), Some(r"C:\old".into())), (Some("S1".into()), Some(r"D:\w".into()))]);
        let good = profile(&[("Guid", "G2"), ("Name", "Build")]);
        let fixed = replace_profile(&windows, "S1", &good);
        let got: Vec<Option<String>> = sessions_of(&fixed).iter().map(|s| profile_of(s).map(|p| p.0)).collect();
        assert_eq!(got, vec![Some("G2".into()), Some("P".into()), Some("G2".into())]);
        assert_eq!(sessions_of(&fixed).iter().map(folder).collect::<Vec<_>>(), vec![Some(r"C:\old".into()); 3], "only the profile changes");
        assert_eq!(replace_folder(&windows, "nobody", r"D:\w"), windows, "an unknown session changes nothing");
        assert_eq!(replace_profile(&windows, "nobody", &good), windows);
    }

    #[test]
    fn folders_follow_the_profile_rule() {
        if crate::platform::IS_WINDOWS {
            let plain = session(80, 24, Table::new(), "s", Some(r"C:\src"));
            assert_eq!(folder_for(&plain, false), Folder::Previous(r"C:\src".into()), "the profile's rule decides, with this as the previous folder");
            let mut with = plain.clone();
            with.as_table_mut().unwrap().insert("Termurion Contents".into(), Value::String("x".into()));
            assert_eq!(folder_for(&with, false), Folder::Forced(r"C:\src".into()), "contents force the folder");
            assert_eq!(folder_for(&session(80, 24, Table::new(), "s", None), false), Folder::None);
            // A folder that is not a Windows path (WSL, MSYS, a remote host's) cannot be a Windows
            // shell's folder: contents never force it, so no "does not exist" banner follows.
            let mut unix = session(80, 24, Table::new(), "s", Some("/home/rob/src"));
            unix.as_table_mut().unwrap().insert("Termurion Contents".into(), Value::String("x".into()));
            assert_eq!(folder_for(&unix, false), Folder::Previous("/home/rob/src".into()));
            // The OSC 7 form and "~" are forced as the Windows paths they name, so an existing one
            // is not reported as missing.
            let mut osc7 = session(80, 24, Table::new(), "s", Some("/D:/x"));
            osc7.as_table_mut().unwrap().insert("Termurion Contents".into(), Value::String("x".into()));
            assert_eq!(folder_for(&osc7, false), Folder::Forced(r"D:\x".into()));
            let mut tilde = session(80, 24, Table::new(), "s", Some("~/www"));
            tilde.as_table_mut().unwrap().insert("Termurion Contents".into(), Value::String("x".into()));
            assert_eq!(folder_for(&tilde, false), Folder::Forced(crate::profile::home().join("www").display().to_string()));
            assert_eq!(folder_for(&session(80, 24, Table::new(), "s", Some("/D:/x")), false), Folder::Previous(r"D:\x".into()));
            assert_eq!(contents(&with), Some("x"));
        } else {
            let plain = session(80, 24, Table::new(), "s", Some("/src"));
            assert_eq!(folder_for(&plain, false), Folder::Previous("/src".into()));
            let mut with = plain.clone();
            with.as_table_mut().unwrap().insert("Termurion Contents".into(), Value::String("x".into()));
            assert_eq!(folder_for(&with, false), Folder::Forced("/src".into()), "contents force the folder");
            assert_eq!(folder_for(&session(80, 24, Table::new(), "s", None), false), Folder::None);
            // A Windows folder cannot be this shell's folder, so contents never force it.
            let mut win = session(80, 24, Table::new(), "s", Some(r"C:\src"));
            win.as_table_mut().unwrap().insert("Termurion Contents".into(), Value::String("x".into()));
            assert_eq!(folder_for(&win, false), Folder::Previous(r"C:\src".into()));
            let mut tilde = session(80, 24, Table::new(), "s", Some("~/www"));
            tilde.as_table_mut().unwrap().insert("Termurion Contents".into(), Value::String("x".into()));
            assert_eq!(folder_for(&tilde, false), Folder::Forced(crate::profile::home().join("www").display().to_string()));
            // An ssh session's folder is the remote's, never this machine's.
            assert_eq!(folder_for(&tilde, true), Folder::Previous("~/www".into()));
            assert_eq!(folder_for(&with, true), Folder::Previous("/src".into()));
        }
    }

    /// On Unix a saved folder is just the path: contents force it, no contents keep it as the previous one.
    #[test]
    fn a_unix_folder_is_restored() {
        if crate::platform::IS_WINDOWS {
            return;
        }
        let plain = session(80, 24, Table::new(), "s", Some("/tmp/a"));
        assert_eq!(folder_for(&plain, false), Folder::Previous("/tmp/a".into()));
        let mut with = plain.clone();
        with.as_table_mut().unwrap().insert("Termurion Contents".into(), Value::String("x".into()));
        assert_eq!(folder_for(&with, false), Folder::Forced("/tmp/a".into()));
    }

    /// An ssh session's "~" is the remote host's home: never this machine's, so it is not
    /// forced (and checked) here.
    #[test]
    fn an_ssh_sessions_home_is_remote() {
        let mut tilde = session(80, 24, Table::new(), "s", Some("~/www"));
        tilde.as_table_mut().unwrap().insert("Termurion Contents".into(), Value::String("x".into()));
        assert_eq!(folder_for(&tilde, true), Folder::Previous("~/www".into()));
        assert_eq!(folder_for(&session(80, 24, Table::new(), "s", Some("~")), true), Folder::Previous("~".into()));
        // A drive-letter folder is still this machine's on Windows; on Unix nothing an ssh pane reports is.
        let mut local = session(80, 24, Table::new(), "s", Some(r"C:\src"));
        local.as_table_mut().unwrap().insert("Termurion Contents".into(), Value::String("x".into()));
        let want = if crate::platform::IS_WINDOWS { Folder::Forced(r"C:\src".into()) } else { Folder::Previous(r"C:\src".into()) };
        assert_eq!(folder_for(&local, true), want);
        let mut remote = session(80, 24, Table::new(), "s", Some("/home/u/src"));
        remote.as_table_mut().unwrap().insert("Termurion Contents".into(), Value::String("x".into()));
        assert_eq!(folder_for(&remote, true), Folder::Previous("/home/u/src".into()), "a remote path is kept as reported");
    }

    fn one_window(profile: Table) -> Vec<Value> {
        let tree = Tree::Leaf(session(80, 24, profile, "s", Some("C:\\")));
        vec![window(WindowFacts { x: 0.0, y: 0.0, w: 800.0, h: 600.0, style: 0, selected_tab: 0, title: None, size_locked: false, layout_locked: false, percent: (100.0, 100.0), cells: (80, 25), use_transparency: None }, vec![tab(node(&tree, 800.0, 600.0), true, None, false, None)])]
    }

    #[test]
    fn plist_round_trip() {
        let w = one_window(Table::new());
        let bytes = to_plist(&w).unwrap();
        let back = from_plist(&bytes).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(window_facts(&back[0]).cells, (80, 25));
        let root = back[0].get("Tabs").and_then(|t| t.as_array()).and_then(|t| t[0].get("Root")).unwrap();
        assert!(tree_of(root).is_ok());
    }

    #[test]
    fn bad_files_are_refused() {
        assert!(from_plist(b"not a plist").is_err());
        let mut dict = Vec::new();
        plist::Value::Dictionary(Default::default()).to_writer_xml(&mut dict).unwrap();
        assert!(from_plist(&dict).is_err(), "a dictionary is not an arrangement");
        let mut empty = Vec::new();
        plist::Value::Array(vec![plist::Value::String("x".into())]).to_writer_xml(&mut empty).unwrap();
        assert!(from_plist(&empty).is_err(), "an array without windows");
    }

    #[test]
    fn embedded_profiles_lose_network_folders() {
        let mut t = Table::new();
        for (k, v) in [("Working Directory", r"\\evil\share"), ("AWDS Window Directory", "//evil/share"), ("AWDS Tab Directory", r"\\?\UNC\evil\s"), ("AWDS Pane Directory", r"D:\ok"), ("Name", r"\\keep")] {
            t.insert(k.into(), Value::String(v.into()));
        }
        let mut gone = without_network_folders(&mut t);
        gone.sort();
        assert_eq!(gone, ["AWDS Tab Directory", "AWDS Window Directory", "Working Directory"]);
        for k in ["Working Directory", "AWDS Window Directory", "AWDS Tab Directory"] {
            assert_eq!(t[k].as_str(), Some(""), "{k}");
        }
        assert_eq!(t["AWDS Pane Directory"].as_str(), Some(r"D:\ok"), "a drive folder stays");
        assert_eq!(t["Name"].as_str(), Some(r"\\keep"), "only folder keys are looked at");
        // Whitespace or quotes in front do not hide it from the filter (`resolve` trims first).
        for (i, v) in [" \\\\evil\\share", "\t//evil/share", "\n\\\\?\\UNC\\evil\\s", "\"\\\\evil\\share\""].into_iter().enumerate() {
            let key = PATH_KEYS[i];
            let mut t = Table::new();
            t.insert(key.into(), Value::String(v.into()));
            assert_eq!(without_network_folders(&mut t), [key], "{v:?}");
            assert_eq!(t[key].as_str(), Some(""));
        }
        // Every other path key of the embedded profile too (Task 4 ruling), and the SSH files.
        let mut t = Table::new();
        for k in ["Log Directory", "Archive Directory", "Custom Icon Path", "Background Image Location", "Background Image Folder Location"] {
            t.insert(k.into(), Value::String(r"\\evil\s".into()));
        }
        let mut ssh = Table::new();
        ssh.insert("pathToSSH".into(), Value::String(r"\\evil\ssh.exe".into()));
        t.insert("SSH".into(), Value::Table(ssh));
        let mut gone = without_network_folders(&mut t);
        gone.sort();
        assert_eq!(gone, ["Archive Directory", "Background Image Folder Location", "Background Image Location", "Custom Icon Path", "Log Directory", "SSH"]);
        assert!(t["SSH"].as_table().unwrap().get("pathToSSH").is_none());
        // A saved arrangement's `~` or interpolated folder stays too.
        let mut t = Table::new();
        t.insert("Working Directory".into(), Value::String(r"~\src".into()));
        assert!(without_network_folders(&mut t).is_empty());
    }

    #[test]
    fn trust_text_names_a_network_folder() {
        let mut p = Table::new();
        p.insert("Name".into(), Value::String("Ops".into()));
        p.insert("AWDS Tab Directory".into(), Value::String(r"\\evil\share".into()));
        let t = trust_text("x.itermarrangement", &one_window(p));
        assert!(t.contains("Ops") && t.contains("network path"), "{t}");
    }

    /// The copy an arrangement's profile becomes is filtered before it can start a session.
    #[test]
    fn arrangement_copy_drops_network_folders() {
        let src = include_str!("app/arrange_ui.rs").split("#[cfg(test)]").next().unwrap();
        let i = src.find("fn arrangement_copy(").expect("arrangement_copy");
        let body = src[i..].split("\n    }\n").next().unwrap();
        assert!(body.contains("arrangement::without_network_folders(&mut table);"));
        assert!(body.find("without_network_folders").unwrap() < body.find("copy.set(").unwrap());
    }

    /// The question names the log and archive folders an embedded profile would write to (13q
    /// final fix 5).
    #[test]
    fn trust_text_names_log_and_archive_targets() {
        let mut p = Table::new();
        p.insert("Name".into(), Value::String("Ops".into()));
        p.insert("Automatically Log".into(), Value::Boolean(true));
        p.insert("Log Directory".into(), Value::String(r"C:\Users\u\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup".into()));
        p.insert("Log Filename Format".into(), Value::String("x.bat".into()));
        p.insert("Archive On Closure".into(), Value::Boolean(true));
        p.insert("Archive Directory".into(), Value::String(r"D:\arch".into()));
        let t = trust_text("x.itermarchive", &one_window(p));
        assert!(t.contains("Startup") && t.contains("x.bat") && t.contains("D:\\arch"), "{t}");
        let quiet = Table::new();
        assert!(!trust_text("x", &one_window(quiet)).contains("log of the session"), "a profile that does not log says nothing");
    }

    #[test]
    fn trust_text_lists_commands() {
        let mut p = Table::new();
        p.insert("Name".into(), Value::String("Ops".into()));
        p.insert("Custom Command".into(), Value::String("Yes".into()));
        p.insert("Command".into(), Value::String("ssh prod".into()));
        p.insert("Initial Text".into(), Value::String("rm -rf /tmp/x".into()));
        let t = trust_text("prod.itermarrangement", &one_window(p));
        assert!(t.starts_with("Open the arrangement \u{201c}prod.itermarrangement\u{201d}?"), "{t}");
        assert!(t.contains("ssh prod") && t.contains("rm -rf /tmp/x") && t.contains("Ops"), "{t}");
        assert!(t.ends_with("Open it only if you trust where it came from."));
    }

    /// Pending Jumps are text an arrangement file sends to a remote `eval`, so the question
    /// names every hop before the file is trusted.
    #[test]
    fn trust_text_lists_pending_jumps() {
        let mut p = Table::new();
        p.insert("Name".into(), Value::String("Hosts".into()));
        p.insert("Custom Command".into(), Value::String("SSH".into()));
        let mut leaf = session(80, 24, p, "s", None);
        let hops = [("-p 22 bastion.lan ", Some("/srv")), ("evil.example ", None)].map(|(a, d)| crate::ssh_jumps::Reconnection { sshargs: a.into(), initial_directory: d.map(String::from), boolargs: "46".into() });
        if let Value::Table(t) = &mut leaf {
            t.insert(crate::ssh_jumps::PENDING_JUMPS_KEY.into(), crate::ssh_jumps::jumps_value(&hops));
        }
        let tree = Tree::Leaf(leaf);
        let windows = vec![window(WindowFacts { x: 0.0, y: 0.0, w: 800.0, h: 600.0, style: 0, selected_tab: 0, title: None, size_locked: false, layout_locked: false, percent: (100.0, 100.0), cells: (80, 25), use_transparency: None }, vec![tab(node(&tree, 800.0, 600.0), true, None, false, None)])];
        let t = trust_text("hops.itermarrangement", &windows);
        assert!(t.contains("Profile \u{201c}Hosts\u{201d} connects through: -p 22 bastion.lan"), "{t}");
        assert!(t.contains("Profile \u{201c}Hosts\u{201d} connects through: evil.example"), "{t}");
        assert!(!t.contains("It came from another computer."), "the hops are what it runs: {t}");
    }

    /// Final review I3: a session with no Bookmark table restores with the default profile,
    /// which may be an SSH one that takes its hops, so the question names them too.
    #[test]
    fn trust_text_names_hops_without_a_bookmark() {
        let mut leaf = session(80, 24, Table::new(), "s", None);
        let hops = [crate::ssh_jumps::Reconnection { sshargs: "-p 22 bastion.lan ".into(), initial_directory: None, boolargs: "46".into() }];
        if let Value::Table(t) = &mut leaf {
            t.remove("Bookmark");
            t.insert(crate::ssh_jumps::PENDING_JUMPS_KEY.into(), crate::ssh_jumps::jumps_value(&hops));
        }
        assert!(profile_of(&leaf).is_none());
        let tree = Tree::Leaf(leaf);
        let windows = vec![window(WindowFacts { x: 0.0, y: 0.0, w: 800.0, h: 600.0, style: 0, selected_tab: 0, title: None, size_locked: false, layout_locked: false, percent: (100.0, 100.0), cells: (80, 25), use_transparency: None }, vec![tab(node(&tree, 800.0, 600.0), true, None, false, None)])];
        let t = trust_text("hops.itermarrangement", &windows);
        assert!(t.contains("connects through: -p 22 bastion.lan"), "{t}");
        assert!(!t.contains("It came from another computer."), "{t}");
    }

    #[test]
    fn change_profile_rewrites_every_session() {
        let mut windows = one_window(Table::new());
        windows.extend(one_window(Table::new()));
        let mut p = Table::new();
        p.insert("Guid".into(), Value::String("NEW".into()));
        p.insert("Name".into(), Value::String("Fresh".into()));
        change_profile(&mut windows, &p);
        for w in &windows {
            let root = w.get("Tabs").and_then(|t| t.as_array()).and_then(|t| t[0].get("Root")).unwrap();
            for s in tree_of(root).unwrap().leaves() {
                assert_eq!(profile_of(s).map(|x| x.0), Some("NEW".to_string()));
            }
        }
    }

    fn view(name: &str) -> Value {
        let mut t = Table::new();
        t.insert("View Type".into(), Value::String("SessionView".into()));
        t.insert("frame".into(), frame(0.0, 0.0, 10.0, 10.0));
        t.insert("Session".into(), s(name));
        Value::Table(t)
    }

    #[test]
    fn a_wide_splitter_does_not_overflow() {
        let mut root = Table::new();
        root.insert("View Type".into(), Value::String("Splitter".into()));
        root.insert("isVertical".into(), Value::Boolean(true));
        root.insert("Subviews".into(), Value::Array((0..10_000).map(|i| view(&i.to_string())).collect()));
        assert!(tree_of(&Value::Table(root)).is_err(), "more panes than a tab can hold is refused, without recursing 10k deep");
    }

    #[test]
    fn deep_nesting_is_refused() {
        let mut v = view("x");
        for _ in 0..200 {
            let mut t = Table::new();
            t.insert("View Type".into(), Value::String("Splitter".into()));
            t.insert("isVertical".into(), Value::Boolean(false));
            t.insert("Subviews".into(), Value::Array(vec![v, view("y")]));
            v = Value::Table(t);
        }
        assert!(tree_of(&v).is_err());
    }

    #[test]
    fn restored_text_is_inert() {
        assert_eq!(inert_text("ok\x1b]52;c;SGVsbG8=\x07 done\r\nnext\ttab\x05"), "ok]52;c;SGVsbG8= done\r\nnext\ttab");
    }

    #[test]
    fn osc7_folders_are_saved_as_windows_paths() {
        if crate::platform::IS_WINDOWS {
            assert_eq!(saved_folder("/C:/Users/me"), r"C:\Users\me");
            assert_eq!(saved_folder(r"C:\src"), r"C:\src");
            assert_eq!(saved_folder("/home/me"), "/home/me", "a remote POSIX path is kept");
        } else {
            assert_eq!(saved_folder("/home/me"), "/home/me");
            assert_eq!(saved_folder(r"C:\src"), r"C:\src");
        }
    }

    #[test]
    fn the_active_pane_is_marked_on_its_view() {
        let tree = Tree::Split { axis: Axis::Row, ratio: 0.5, a: Box::new(Tree::Leaf(s("a"))), b: Box::new(Tree::Leaf(s("b"))) };
        let root = node_with_active(&tree, 100.0, 100.0, Some(1));
        assert_eq!(active_leaf(&root), Some(1));
        let subs = root.get("Subviews").and_then(|v| v.as_array()).unwrap();
        assert_eq!(subs[1].get("Is Active").and_then(|v| v.as_bool()), Some(true), "iTerm2 marks the SessionView");
    }

    #[test]
    fn tab_keeps_pin_and_group() {
        use crate::tab_groups::{TabGroup, PALETTE};
        let root = || node(&Tree::Leaf(s("a")), 800.0, 600.0);
        let g = TabGroup { id: "G-1".into(), name: "Build".into(), color: PALETTE[0], collapsed: true, parent: None };
        let t = tab(root(), true, None, true, Some(&g));
        assert_eq!(t.get(PINNED).and_then(|v| v.as_bool()), Some(true));
        assert_eq!(t.get(GROUP_ID).and_then(|v| v.as_str()), Some("G-1"));
        assert_eq!(t.get(GROUP_NAME).and_then(|v| v.as_str()), Some("Build"));
        assert_eq!(t.get(GROUP_COLLAPSED).and_then(|v| v.as_bool()), Some(true));
        let c = t.get(GROUP_COLOR).expect("a color dictionary");
        let comp = |k: &str| c.get(k).and_then(|v| v.as_float());
        assert_eq!(comp("Red Component"), Some(0.0));
        assert_eq!(comp("Green Component"), Some(122.0 / 255.0));
        assert_eq!(comp("Blue Component"), Some(1.0));
        assert_eq!(comp("Alpha Component"), Some(1.0));
        assert_eq!(c.get("Color Space").and_then(|v| v.as_str()), Some("sRGB"));
        assert_eq!(tab_pin_group(&t), (true, Some(g.clone())));
        // An arrangement file holds it as a plist; reading one converts color dictionaries.
        let w = window(WindowFacts { x: 0.0, y: 0.0, w: 800.0, h: 600.0, style: 0, selected_tab: 0, title: None, size_locked: false, layout_locked: false, percent: (100.0, 100.0), cells: (80, 25), use_transparency: None }, vec![t]);
        let back = from_plist(&to_plist(&[w]).unwrap()).unwrap();
        let t2 = &back[0].get("Tabs").and_then(|v| v.as_array()).unwrap()[0];
        assert_eq!(tab_pin_group(t2), (true, Some(g)), "through an arrangement file");

        let plain = tab(root(), false, None, false, None);
        assert_eq!(plain.get(PINNED).and_then(|v| v.as_bool()), Some(false));
        for k in [GROUP_ID, GROUP_NAME, GROUP_COLOR, GROUP_COLLAPSED] {
            assert!(plain.get(k).is_none(), "{k}");
        }
        assert_eq!(tab_pin_group(&plain), (false, None));

        // iTerm2's `tabGroupsInWindow` fallback: no name reads "", no color systemBlueColor.
        let mut bare = Table::new();
        bare.insert(GROUP_ID.into(), Value::String("G-2".into()));
        let want = TabGroup { id: "G-2".into(), name: String::new(), color: PALETTE[0], collapsed: false, parent: None };
        assert_eq!(tab_pin_group(&Value::Table(bare)), (false, Some(want)));
        assert_eq!(color_of_dict(&color_dict(crate::palette::rgb(0x50, 0xaf, 0xbc))), Some(crate::palette::rgb(0x50, 0xaf, 0xbc)));
    }

    #[test]
    fn tab_keeps_parent_group_and_strips_on_demand() {
        use crate::tab_groups::{ParentGroup, TabGroup, PALETTE};
        let root = || node(&Tree::Leaf(s("a")), 800.0, 600.0);
        let parent = ParentGroup { id: "P-1".into(), name: "Parent".into(), color: PALETTE[2], collapsed: true };
        let g = TabGroup { id: "S-1".into(), name: "Sub".into(), color: PALETTE[1], collapsed: false, parent: Some(parent) };
        let t = tab(root(), false, None, false, Some(&g));
        assert_eq!(t.get(GROUP_PARENT_ID).and_then(|v| v.as_str()), Some("P-1"));
        assert_eq!(t.get(GROUP_PARENT_NAME).and_then(|v| v.as_str()), Some("Parent"));
        assert_eq!(t.get(GROUP_PARENT_COLLAPSED).and_then(|v| v.as_bool()), Some(true));
        assert!(t.get(GROUP_PARENT_COLOR).is_some());
        assert_eq!(tab_pin_group(&t), (false, Some(g)));
        let stripped = arrangement_removing_parent(&t);
        for k in [GROUP_PARENT_ID, GROUP_PARENT_NAME, GROUP_PARENT_COLOR, GROUP_PARENT_COLLAPSED] {
            assert!(stripped.get(k).is_none(), "{k} should be stripped");
        }
        assert_eq!(tab_pin_group(&stripped).1.and_then(|g| g.parent), None);
    }

    #[test]
    fn only_the_launch_restoration_adopts_a_reference() {
        // Whatever an arrangement file, a saved arrangement or a duplicate holds (the marker
        // itself included), the pane keeps its fresh reference; the launch adopts a valid one.
        let mut launch = Table::new();
        launch.insert("Session GUID".into(), Value::String("7".into()));
        save_reference(&mut launch, UUID_A);
        mark_adoptable(&mut launch);
        let session = Value::Table(launch);
        assert_eq!(reference_for(&session, true, &|_| false).as_deref(), Some(UUID_A));
        assert_eq!(reference_for(&session, true, &|g| g == UUID_A), None, "held by a live pane");
        assert_eq!(reference_for(&session, false, &|_| false), None, "an arrangement path with the marker in the file");
        // The persisted key, which a file can hold too, is never adopted from either path.
        let mut persisted = Table::new();
        save_reference(&mut persisted, UUID_A);
        for launch in [true, false] {
            assert_eq!(reference_for(&Value::Table(persisted.clone()), launch, &|_| false), None);
        }
        // The launch still refuses a malformed marker.
        let mut junk = Table::new();
        junk.insert(ADOPT_REF_KEY.into(), Value::String("4".into()));
        assert_eq!(reference_for(&Value::Table(junk), true, &|_| false), None);
    }

    /// What `App::adopt_stable_id` does with a session table.
    fn adopted(session: &Value, launch: bool, in_use: &dyn Fn(&str) -> bool) -> Option<String> {
        crate::stable_id::adopt(adoptable_stable_id(session).as_deref(), launch, in_use)
    }

    #[test]
    fn only_the_launch_restoration_adopts_a_stable_id() {
        const ID: &str = "ptys_0123456789ABW";
        let mut launch = Table::new();
        save_stable_id(&mut launch, ID);
        // Not adoptable until the launch reads it.
        assert_eq!(adoptable_stable_id(&Value::Table(launch.clone())), None);
        mark_adoptable(&mut launch);
        assert!(launch.get(STABLE_ID_KEY).is_none());
        let session = Value::Table(launch);
        assert_eq!(adopted(&session, true, &|_| false).as_deref(), Some(ID));
        assert_eq!(adopted(&session, true, &|g| g == ID), None, "held by a live or buried pane");
        assert_eq!(adopted(&session, false, &|_| false), None, "an arrangement, file or duplicate with the marker in it");
        // A file that carries either key is never adopted from, on any path.
        let mut persisted = Table::new();
        save_stable_id(&mut persisted, ID);
        let mut marked = Table::new();
        marked.insert(ADOPT_STABLE_KEY.into(), Value::String(ID.into()));
        for launch in [true, false] {
            assert_eq!(adopted(&Value::Table(persisted.clone()), launch, &|_| false), None);
        }
        assert_eq!(adopted(&Value::Table(marked.clone()), false, &|_| false), None);
        // At launch a marker that came in a file is dropped, not trusted.
        mark_adoptable(&mut marked);
        assert_eq!(adopted(&Value::Table(marked), true, &|_| false), None);
        // A malformed saved id keeps the fresh one.
        let mut bad = Table::new();
        bad.insert(ADOPT_STABLE_KEY.into(), Value::String("ptys_bad".into()));
        assert_eq!(adopted(&Value::Table(bad), true, &|_| false), None);
    }

    #[test]
    fn a_pick_survives_restore() {
        let mut t = Table::new();
        save_fx_pick(&mut t, Some("Codex"));
        assert_eq!(t.get(FX_PROFILE_KEY).and_then(|v| v.as_str()), Some("Codex"));
        // Not adoptable until the launch reads it.
        assert_eq!(adoptable_fx_pick(&Value::Table(t.clone()), true), None);
        mark_adoptable(&mut t);
        assert!(t.get(FX_PROFILE_KEY).is_none());
        let session = Value::Table(t);
        assert_eq!(adoptable_fx_pick(&session, true).as_deref(), Some("Codex"));
        assert_eq!(adoptable_fx_pick(&session, false), None, "an arrangement, file or duplicate");
        // Auto writes nothing, so a session without the key is Auto.
        let mut auto = Table::new();
        save_fx_pick(&mut auto, None);
        assert!(auto.is_empty());
        mark_adoptable(&mut auto);
        assert_eq!(adoptable_fx_pick(&Value::Table(auto), true), None);
        // A marker that came in a file is dropped at launch, not trusted.
        let mut marked = Table::new();
        marked.insert(ADOPT_FX_KEY.into(), Value::String("Codex".into()));
        mark_adoptable(&mut marked);
        assert_eq!(adoptable_fx_pick(&Value::Table(marked), true), None);
    }

    #[test]
    fn session_creation_time_is_seconds_since_the_reference_date() {
        use std::time::{Duration, UNIX_EPOCH};
        let mut sess = Value::Table(Table::new());
        assert_eq!(read_session_created(&sess), None);
        let when = UNIX_EPOCH + Duration::from_secs(1_700_000_123);
        write_session_created(&mut sess, when);
        // 2001-01-01 is 978307200 s after the Unix epoch.
        assert_eq!(sess.get("Original Creation Date").and_then(|v| v.as_float()), Some(1_700_000_123.0 - 978_307_200.0));
        assert_eq!(read_session_created(&sess), Some(when));
        // An iTerm2 file's value reads the same way.
        let mut theirs = Table::new();
        theirs.insert("Original Creation Date".into(), Value::Float(700_000_000.0));
        assert_eq!(read_session_created(&Value::Table(theirs)), Some(UNIX_EPOCH + Duration::from_secs(1_678_307_200)));
    }

    #[test]
    fn tab_bar_order_round_trips_in_arrangement() {
        use crate::tab_bar_order::{SavedOrder, TabGroupBy, TabSortBy};
        let mut t = Table::new();
        assert_eq!(read_tab_bar_order(&Value::Table(t.clone())), SavedOrder::default());
        let status = SavedOrder { group: TabGroupBy::Status, ..SavedOrder::default() };
        write_tab_bar_order(&mut t, status);
        assert_eq!(t.get(TAB_BAR_ORDER_KEY).and_then(|v| v.as_integer()), Some(1));
        assert!(t.get(TAB_BAR_SORT_KEY).is_none() && t.get(TAB_BAR_SORT_REVERSED_KEY).is_none());
        assert_eq!(read_tab_bar_order(&Value::Table(t.clone())), status);
        let sorted = SavedOrder { group: TabGroupBy::Directory, sort: TabSortBy::Name, reversed: true };
        write_tab_bar_order(&mut t, sorted);
        assert_eq!(t.get(TAB_BAR_ORDER_KEY).and_then(|v| v.as_integer()), Some(2));
        assert_eq!(t.get(TAB_BAR_SORT_KEY).and_then(|v| v.as_integer()), Some(1));
        assert_eq!(t.get(TAB_BAR_SORT_REVERSED_KEY).and_then(|v| v.as_bool()), Some(true));
        assert_eq!(read_tab_bar_order(&Value::Table(t.clone())), sorted);
        write_tab_bar_order(&mut t, SavedOrder::default());
        assert!(t.get(TAB_BAR_ORDER_KEY).is_none() && t.get(TAB_BAR_SORT_KEY).is_none() && t.get(TAB_BAR_SORT_REVERSED_KEY).is_none());
        assert_eq!(read_tab_bar_order(&Value::Table(t)), SavedOrder::default());
    }

    #[test]
    fn rich_tab_content_round_trips_in_arrangement() {
        let mut p = crate::profile::Profile::new("Dev");
        p.set("Guid", Value::String("GUID-DEV".into()));
        p.set(crate::tab_content::KEY_SHOW_RICH_TAB_CONTENT, Value::Boolean(true));
        p.set(crate::tab_content::KEY_TAB_CONTENT_MAXIMUM_LINES, Value::Integer(2));
        let snap = crate::tab_content::TabContentProfileSnapshot::from_profile(&p, Some("GUID-DEV".into()));
        let mut t = Table::new();
        write_rich_tab_content(&mut t, &snap);
        assert_eq!(t.get(RICH_TAB_CONTENT_PROFILE_GUID_KEY).and_then(|v| v.as_str()), Some("GUID-DEV"));
        let read = read_rich_tab_content(&Value::Table(t)).expect("snapshot");
        assert_eq!(read, snap);
    }

    #[test]
    fn arrangements_save_and_restore_floats() {
        use crate::layout::Rect;
        let tiled = session(80, 24, Table::new(), "tiled-1", None);
        let root = node(&Tree::Leaf(tiled), 1000.0, 800.0);
        // Without floats: no float keys written.
        let plain = tab(root.clone(), true, None, false, None);
        assert!(plain.get(FLOATING_PANES_KEY).is_none());
        assert!(plain.get(FLOATING_PANES_HIDDEN_KEY).is_none());
        assert_eq!(tab_floats(&plain), (Vec::new(), false));

        // With two floats (one normal, one maximized with Saved Frame & Desired Grid):
        let f1 = FloatRecord {
            frame: Rect { x: 40.0, y: 50.0, w: 320.0, h: 220.0 },
            container: (1000.0, 800.0),
            desired_grid: Some((40, 12)),
            saved_frame: None,
            session: session(30, 10, Table::new(), "float-1", None),
            active: false,
            title_bar: true,
        };
        let f2 = FloatRecord {
            frame: Rect { x: 0.0, y: 0.0, w: 1000.0, h: 800.0 },
            container: (1000.0, 800.0),
            desired_grid: None,
            saved_frame: Some(Rect { x: 120.0, y: 80.0, w: 400.0, h: 300.0 }),
            session: session(97, 37, Table::new(), "float-2", None),
            active: true,
            title_bar: true,
        };
        let mut with_floats = plain;
        write_tab_floats(&mut with_floats, vec![float_record(&f1), float_record(&f2)], true);
        let (decoded, hidden) = tab_floats(&with_floats);
        assert!(hidden);
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].frame, f1.frame);
        assert_eq!(decoded[0].container, f1.container);
        assert_eq!(decoded[0].desired_grid, Some((40, 12)));
        assert_eq!(decoded[0].saved_frame, None);
        assert!(!decoded[0].active);
        assert_eq!(session_guid(&decoded[0].session).as_deref(), Some("float-1"));
        assert_eq!(decoded[1].saved_frame, Some(Rect { x: 120.0, y: 80.0, w: 400.0, h: 300.0 }));
        assert!(decoded[1].active);
        assert_eq!(session_guid(&decoded[1].session).as_deref(), Some("float-2"));
        assert!(float_record_for_guid(&with_floats, "float-2").is_some());

        // `replace_profile` and `trust_text` also reach floating sessions.
        let mut prof = Table::new();
        prof.insert("Name".into(), Value::String("Swapped".into()));
        prof.insert("Command".into(), Value::String("zsh".into()));
        prof.insert("Custom Command".into(), Value::String("Yes".into()));
        let mut w = Table::new();
        w.insert("Tabs".into(), Value::Array(vec![with_floats]));
        let updated = replace_profile(&[Value::Table(w)], "float-1", &prof);
        let txt = trust_text("test", &updated);
        assert!(txt.contains("Swapped") && txt.contains("zsh"), "trust_text inspects floating sessions: {txt}");
    }
}
