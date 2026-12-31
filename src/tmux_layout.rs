//! tmux window layouts (iTerm2's TmuxLayoutParser and the checksum of
//! iTermTmuxLayoutBuilder): `csum,WxH,X,Y` followed by a pane id, `{...}` (side by side),
//! or `[...]` (stacked). Termurion's `Layout` is binary, so an n-ary split becomes nested
//! splits whose ratios come from tmux's cell counts.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::layout::{Axis, Layout, PaneId, Tree};

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Leaf { w: u32, h: u32, x: u32, y: u32, pane: Option<u32> },
    Split { axis: Axis, w: u32, h: u32, x: u32, y: u32, children: Vec<Node> },
}

/// A floating pane leaf parsed from a tmux JSON v2 layout (`z = 0` is frontmost).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FloatingLeaf {
    pub w: u32,
    pub h: u32,
    pub x: i32,
    pub y: i32,
    pub pane: u32,
    pub z: u32,
    /// tmux's active pane (`"a"`).
    pub active: bool,
}

/// A parsed tmux layout: the tiled tree and floating panes ordered back-to-front (`z` descending).
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    pub root: Node,
    pub floats: Vec<FloatingLeaf>,
}

/// Whether `layout` is in tmux's JSON v2 format (`refresh-client -f new-layouts`) rather than v1.
pub fn is_json_layout(layout: &str) -> bool {
    layout.starts_with('{')
}

/// Whether `node` holds no tiled panes (a floats-only tmux window).
pub fn is_floats_only(node: &Node) -> bool {
    matches!(node, Node::Split { children, .. } if children.is_empty())
}

impl Node {
    fn w(&self) -> u32 {
        match self {
            Node::Leaf { w, .. } | Node::Split { w, .. } => *w,
        }
    }

    fn h(&self) -> u32 {
        match self {
            Node::Leaf { h, .. } | Node::Split { h, .. } => *h,
        }
    }
}

/// `WxH,X,Y` at the start of `s`: the numbers and the length read.
fn header(s: &str) -> Option<([u32; 4], usize)> {
    let mut nums = [0u32; 4];
    let mut i = 0;
    let b = s.as_bytes();
    for (k, sep) in [b'x', b',', b',', 0].into_iter().enumerate() {
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        nums[k] = s[start..i].parse().ok()?;
        if sep != 0 {
            if b.get(i) != Some(&sep) {
                return None;
            }
            i += 1;
        }
    }
    Some((nums, i))
}

/// The layout (both tiled tree and floating panes), or None for a short or malformed one
/// (`TmuxLayoutParser parsedLayoutFromString:` + `TmuxJSONLayoutParser`).
pub fn parse_full(layout: &str) -> Option<Parsed> {
    if is_json_layout(layout) {
        return parse_json_v2(layout);
    }
    if layout.len() <= 5 || !layout.is_char_boundary(5) {
        return None;
    }
    let mut tree = parse_node(&layout[5..])?;
    if let Node::Leaf { w, h, x, y, .. } = tree {
        // The root is always a split: a do-nothing one around a lone pane.
        tree = Node::Split { axis: Axis::Row, w, h, x, y, children: vec![tree] };
    }
    Some(Parsed { root: coalesce(tree), floats: Vec::new() })
}

/// The tiled layout tree, or None for a short or malformed layout.
pub fn parse(layout: &str) -> Option<Node> {
    parse_full(layout).map(|p| p.root)
}

fn json_int(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    if v.is_boolean() {
        return None;
    }
    v.as_i64().or_else(|| {
        let f = v.as_f64()?;
        (f.is_finite() && f.fract() == 0.0 && f >= i64::MIN as f64 && f <= i64::MAX as f64).then_some(f as i64)
    })
}

fn json_dim(cell: &Map<String, Value>, key: &str) -> Option<u32> {
    let n = json_int(cell.get(key))?;
    u32::try_from(n).ok()
}

fn json_offset(cell: &Map<String, Value>, key: &str) -> Option<i32> {
    let n = json_int(cell.get(key))?;
    i32::try_from(n).ok()
}

fn json_pane_id(cell: &Map<String, Value>) -> Option<u32> {
    let id = cell.get("I")?.as_str()?;
    let rest = id.strip_prefix('%')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

fn json_node(cell: &Map<String, Value>, floats: &mut Vec<FloatingLeaf>) -> Result<Option<Node>, ()> {
    let kind = cell.get("t").and_then(Value::as_str).ok_or(())?;
    match kind {
        "p" => {
            let pane = json_pane_id(cell).ok_or(())?;
            let w = json_dim(cell, "w").ok_or(())?;
            let h = json_dim(cell, "h").ok_or(())?;
            let x = json_offset(cell, "x").ok_or(())?;
            let y = json_offset(cell, "y").ok_or(())?;
            if let Some(zv) = cell.get("z").filter(|v| !v.is_null()) {
                let z = json_int(Some(zv)).and_then(|n| u32::try_from(n).ok()).ok_or(())?;
                let active = cell.get("a").and_then(Value::as_bool).unwrap_or(false);
                floats.push(FloatingLeaf { w, h, x, y, pane, z, active });
                return Ok(None);
            }
            Ok(Some(Node::Leaf { w, h, x: x.max(0) as u32, y: y.max(0) as u32, pane: Some(pane) }))
        }
        "h" | "v" => {
            let cells = cell.get("c").and_then(Value::as_array).filter(|c| !c.is_empty()).ok_or(())?;
            let mut children = Vec::new();
            for c in cells {
                let obj = c.as_object().ok_or(())?;
                if let Some(child) = json_node(obj, floats)? {
                    children.push(child);
                }
            }
            match children.len() {
                0 => Ok(None),
                1 => Ok(Some(children.pop().expect("len 1"))),
                _ => {
                    let axis = if kind == "h" { Axis::Row } else { Axis::Column };
                    let gap = (children.len() as u32).saturating_sub(1);
                    let w = json_dim(cell, "w").unwrap_or_else(|| {
                        if axis == Axis::Row { children.iter().map(Node::w).sum::<u32>() + gap } else { children.iter().map(Node::w).max().unwrap_or(0) }
                    });
                    let h = json_dim(cell, "h").unwrap_or_else(|| {
                        if axis == Axis::Column { children.iter().map(Node::h).sum::<u32>() + gap } else { children.iter().map(Node::h).max().unwrap_or(0) }
                    });
                    let x = json_offset(cell, "x").map_or(0, |v| v.max(0) as u32);
                    let y = json_offset(cell, "y").map_or(0, |v| v.max(0) as u32);
                    Ok(Some(Node::Split { axis, w, h, x, y, children }))
                }
            }
        }
        _ => Err(()),
    }
}

/// Parses tmux's JSON v2 layout (`{"V":2,"L":{...}}`), extracting floating panes sorted
/// back-to-front (`z` descending).
fn parse_json_v2(layout: &str) -> Option<Parsed> {
    let top: Value = serde_json::from_str(layout).ok()?;
    let obj = top.as_object()?;
    if json_int(obj.get("V")) != Some(2) {
        return None;
    }
    let root_cell = obj.get("L")?.as_object()?;
    let mut floats = Vec::new();
    let tiled = json_node(root_cell, &mut floats).ok()?;
    let root_is_floating = root_cell.get("z").is_some_and(|v| !v.is_null());
    let (root_w, root_h) = if !root_is_floating {
        (json_dim(root_cell, "w")?, json_dim(root_cell, "h")?)
    } else {
        (0, 0)
    };
    let root = match tiled {
        Some(Node::Split { axis, x, y, children, .. }) => Node::Split { axis, w: root_w, h: root_h, x, y, children },
        other => Node::Split { axis: Axis::Row, w: root_w, h: root_h, x: 0, y: 0, children: other.into_iter().collect() },
    };
    // Back to front: highest z first, z = 0 (frontmost) last.
    floats.sort_by(|a, b| b.z.cmp(&a.z));
    Some(Parsed { root: coalesce(root), floats })
}

fn parse_node(s: &str) -> Option<Node> {
    // The node's kind is whichever bracket comes first (iTerm2's nodeTypeInLayout).
    let open = s.find(['[', '{']);
    let Some(open) = open else {
        // A leaf: the first `WxH,X,Y[,pane]` anywhere in it.
        let start = s.find(|c: char| c.is_ascii_digit())?;
        let ([w, h, x, y], n) = header(&s[start..])?;
        let rest = &s[start + n..];
        let pane = rest.strip_prefix(',').and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next()).and_then(|d| d.parse().ok());
        return Some(Node::Leaf { w, h, x, y, pane });
    };
    let axis = if s.as_bytes()[open] == b'{' { Axis::Row } else { Axis::Column };
    let ([w, h, x, y], _) = header(s).unwrap_or(([0; 4], 0));
    let inner = children_range(s, open)?;
    Some(Node::Split { axis, w, h, x, y, children: parse_array(inner)? })
}

/// The text between the bracket at `open` and its match, counting either kind.
fn children_range(s: &str, open: usize) -> Option<&str> {
    let mut depth = 0;
    for (i, c) in s.bytes().enumerate().skip(open) {
        match c {
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[open + 1..i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_array(mut s: &str) -> Option<Vec<Node>> {
    let mut out = Vec::new();
    // A malformed item ends the list, as iTerm2's parseLayoutArray loop does.
    while let Some((first, rest)) = split_first(s) {
        out.push(parse_node(first)?);
        s = rest;
    }
    Some(out)
}

/// iTerm2's splitOffFirstLayoutInLayoutArray.
fn split_first(s: &str) -> Option<(&str, &str)> {
    let s = s.strip_prefix(',').unwrap_or(s);
    if s.is_empty() {
        return None;
    }
    let (_, mut n) = header(s)?;
    // The optional pane id (greedy, as the regex `(?:,[0-9]+)?`).
    let b = s.as_bytes();
    if b.get(n) == Some(&b',') && b.get(n + 1).is_some_and(|c| c.is_ascii_digit()) {
        n += 1;
        while n < b.len() && b[n].is_ascii_digit() {
            n += 1;
        }
    }
    match b.get(n) {
        None => Some((s, "")),
        Some(b',') => Some((&s[..n], &s[n + 1..])),
        Some(b'[' | b'{') => {
            let inner = children_range(s, n)?;
            let end = n + inner.len() + 2;
            Some((&s[..end], &s[end..]))
        }
        Some(_) => None,
    }
}

/// A child split along its parent's axis gives its children to the parent.
fn coalesce(node: Node) -> Node {
    match node {
        Node::Split { axis, w, h, x, y, children } => {
            let mut out = Vec::new();
            for c in children {
                match coalesce(c) {
                    Node::Split { axis: a, children: grand, .. } if a == axis => out.extend(grand),
                    c => out.push(c),
                }
            }
            Node::Split { axis, w, h, x, y, children: out }
        }
        leaf => leaf,
    }
}

/// pane-border-status: the status row is not in the layout, so a pane at the top (top) or
/// at the bottom (bottom) loses a row; never below one.
pub fn border_status(node: Node, top: bool, bottom: bool, window_h: u32) -> Node {
    match node {
        Node::Leaf { w, h, x, y, pane } if h > 1 => {
            if top && y == 0 {
                Node::Leaf { w, h: h - 1, x, y: y + 1, pane }
            } else if bottom && y + h == window_h {
                Node::Leaf { w, h: h - 1, x, y, pane }
            } else {
                Node::Leaf { w, h, x, y, pane }
            }
        }
        Node::Split { axis, w, h, x, y, children } => Node::Split { axis, w, h, x, y, children: children.into_iter().map(|c| border_status(c, top, bottom, window_h)).collect() },
        leaf => leaf,
    }
}

/// What a window of this layout draws in pixels at `cell` (width, height): tmux's own cells, a
/// divider counting as one cell as tmux counts it (Termurion's gap sits inside that cell).
pub fn natural_size(node: &Node, cell: (f32, f32), _gap: f32) -> (f32, f32) {
    (node.w() as f32 * cell.0, node.h() as f32 * cell.1)
}

/// What the size report takes off a tmux tab's area, for `pane_area`.
pub struct Room<'a> {
    pub cell: (f32, f32),
    pub gap: f32,
    /// The side and top margins.
    pub margins: (f32, f32),
    /// The title bar height, when the tab shows title bars.
    pub titles: Option<f32>,
    /// A pane's room at its right edge (scrollbar, timestamp column).
    pub pane_room: &'a dyn Fn(PaneId) -> f32,
}

/// The area a tmux tab of window `node` and `layout` draws its panes in: tmux's cells plus what
/// the size report took off (the inverse of the report), at the top left of `area`. Runs every
/// frame and on every pointer move, so it walks the layout in place.
pub fn pane_area(area: crate::layout::Rect, node: &Node, layout: &Layout, room: &Room) -> crate::layout::Rect {
    let stack = room.titles.map_or(0.0, |h| crate::layout::max_stack(layout, Axis::Column) as f32 * h);
    let row_room = crate::layout::widest_row_room(layout, &|id| (room.pane_room)(id));
    let natural = natural_size(node, room.cell, room.gap);
    drawn_area(area, natural, (2.0 * room.margins.0 + row_room, 2.0 * room.margins.1 + stack)).0
}

/// Where a tmux tab's panes are laid out in `area`, and the strips left for the filler: the panes
/// take tmux's size (`natural`, plus the `extra` width and height the size report took off) at the
/// top left; a dimension that is not larger than the area keeps the whole area.
pub fn drawn_area(area: crate::layout::Rect, natural: (f32, f32), extra: (f32, f32)) -> (crate::layout::Rect, [Option<crate::layout::Rect>; 2]) {
    use crate::layout::Rect;
    let drawn = Rect { w: (natural.0 + extra.0).min(area.w), h: (natural.1 + extra.1).min(area.h), ..area };
    // A fixed pair, right and below: the filler is drawn every frame.
    let right = (drawn.w < area.w).then_some(Rect { x: drawn.x + drawn.w, w: area.w - drawn.w, ..area });
    let below = (drawn.h < area.h).then_some(Rect { y: drawn.y + drawn.h, w: drawn.w, h: area.h - drawn.h, ..area });
    (drawn, [right, below])
}

fn pane_set(n: &Node) -> std::collections::BTreeSet<u32> {
    panes(n).into_iter().collect()
}

/// A node's size along `axis` made `delta` cells larger. A split along the axis shares the change
/// among its children in proportion to their sizes (as the window previews it); a split across
/// it gives every child the change. None when a pane would drop below one cell.
fn resized(n: &Node, axis: Axis, delta: i32) -> Option<Node> {
    let along = |n: &Node| if axis == Axis::Row { n.w() } else { n.h() } as i64;
    let set = |n: &Node, size: i64| -> Node {
        let size = size as u32;
        match n.clone() {
            Node::Leaf { w, h, x, y, pane } => if axis == Axis::Row { Node::Leaf { w: size, h, x, y, pane } } else { Node::Leaf { w, h: size, x, y, pane } },
            Node::Split { axis: a, w, h, x, y, children } => if axis == Axis::Row { Node::Split { axis: a, w: size, h, x, y, children } } else { Node::Split { axis: a, w, h: size, x, y, children } },
        }
    };
    let delta = delta as i64;
    match n {
        Node::Leaf { .. } => (along(n) + delta >= 1).then(|| set(n, along(n) + delta)),
        Node::Split { axis: a, children, .. } if *a != axis => {
            let kids = children.iter().map(|c| resized(c, axis, delta as i32)).collect::<Option<Vec<_>>>()?;
            Some(set(&Node::Split { axis: *a, w: n.w(), h: n.h(), x: 0, y: 0, children: kids }, along(n) + delta))
        }
        Node::Split { axis: a, children, .. } => {
            let cells: i64 = children.iter().map(along).sum();
            let target = cells + delta;
            if target < children.len() as i64 {
                return None;
            }
            // Each child takes its share of the new total, the rounding left on the last.
            let mut sizes: Vec<i64> = children.iter().map(|c| ((along(c) * target) / cells).max(1)).collect();
            let rest = target - sizes.iter().sum::<i64>();
            *sizes.last_mut()? += rest;
            if sizes.iter().any(|s| *s < 1) {
                return None;
            }
            let kids = children.iter().zip(&sizes).map(|(c, size)| resized(c, axis, (*size - along(c)) as i32)).collect::<Option<Vec<_>>>()?;
            Some(set(&Node::Split { axis: *a, w: n.w(), h: n.h(), x: 0, y: 0, children: kids }, along(n) + delta))
        }
    }
}

/// `n` with every position computed from its sizes, from (`x`, `y`): tmux puts one cell between
/// neighbors.
fn placed(n: &Node, x: u32, y: u32) -> Node {
    match n {
        Node::Leaf { w, h, pane, .. } => Node::Leaf { w: *w, h: *h, x, y, pane: *pane },
        Node::Split { axis, w, h, children, .. } => {
            let (mut cx, mut cy) = (x, y);
            let kids = children
                .iter()
                .map(|c| {
                    let kid = placed(c, cx, cy);
                    if *axis == Axis::Row { cx += c.w() + 1 } else { cy += c.h() + 1 }
                    kid
                })
                .collect();
            Node::Split { axis: *axis, w: *w, h: *h, x, y, children: kids }
        }
    }
}

/// tmux's text for a layout (without the checksum).
fn layout_text(n: &Node) -> Option<String> {
    Some(match n {
        Node::Leaf { w, h, x, y, pane } => format!("{w}x{h},{x},{y},{}", (*pane)?),
        Node::Split { children, .. } if children.len() == 1 => return layout_text(&children[0]),
        Node::Split { axis, w, h, x, y, children } => {
            let (open, close) = if *axis == Axis::Row { ('{', '}') } else { ('[', ']') };
            let kids = children.iter().map(layout_text).collect::<Option<Vec<_>>>()?;
            format!("{w}x{h},{x},{y}{open}{}{close}", kids.join(","))
        }
    })
}

/// `csum,text` for `n`, with single-child splits unwrapped to their child.
pub(crate) fn layout_string(n: &Node) -> Option<String> {
    layout_text(n).map(|t| checksum(&t))
}

/// The layout for `select-layout` after a divider moved `cells` (plus is right or down): the
/// cell before it, whose panes are `before`, grows and the one after shrinks; nested splits
/// beside the divider share the change as the window previewed it. Everything else keeps
/// tmux's sizes. `root` is tmux's last layout, as it sent it. None when no divider has these
/// panes before it, or a pane would vanish.
pub fn move_divider(root: &Node, before: &[u32], cells: i32, axis: Axis) -> Option<String> {
    let want: std::collections::BTreeSet<u32> = before.iter().copied().collect();
    let moved = moved_in(root, &want, cells, axis)?;
    let Node::Split { x, y, .. } = &moved else { return None };
    layout_string(&placed(&moved, *x, *y))
}

fn moved_in(n: &Node, want: &std::collections::BTreeSet<u32>, cells: i32, axis: Axis) -> Option<Node> {
    let Node::Split { axis: a, w, h, x, y, children } = n else { return None };
    if *a == axis {
        for (i, pair) in children.windows(2).enumerate() {
            if pane_set(&pair[0]) == *want {
                let mut kids = children.clone();
                kids[i] = resized(&kids[i], axis, cells)?;
                kids[i + 1] = resized(&kids[i + 1], axis, -cells)?;
                return Some(Node::Split { axis: *a, w: *w, h: *h, x: *x, y: *y, children: kids });
            }
        }
    }
    for (i, c) in children.iter().enumerate() {
        if let Some(m) = moved_in(c, want, cells, axis) {
            let mut kids = children.clone();
            kids[i] = m;
            return Some(Node::Split { axis: *a, w: *w, h: *h, x: *x, y: *y, children: kids });
        }
    }
    None
}

/// A pane `resize-pane` can address to move the divider after the cell whose panes are
/// `before`: tmux moves the nearest enclosing split of the same direction, so only a pane
/// with no same-direction split between it and that divider will do.
pub fn resize_target(root: &Node, before: &[u32], axis: Axis) -> Option<u32> {
    let want: std::collections::BTreeSet<u32> = before.iter().copied().collect();
    fn go(n: &Node, want: &std::collections::BTreeSet<u32>, axis: Axis) -> Option<u32> {
        let Node::Split { axis: a, children, .. } = n else { return None };
        if *a == axis {
            for (i, pair) in children.windows(2).enumerate() {
                if pane_set(&pair[0]) == *want {
                    return match &children[i] {
                        Node::Leaf { pane, .. } => *pane,
                        Node::Split { children: inner, .. } => inner.iter().find_map(|c| if let Node::Leaf { pane, .. } = c { *pane } else { None }),
                    };
                }
            }
        }
        children.iter().find_map(|c| go(c, want, axis))
    }
    go(root, &want, axis)
}

/// `csum,text` with tmux's checksum (for layouts sent back to tmux).
pub fn checksum(text: &str) -> String {
    let mut csum: u16 = 0;
    for b in text.bytes() {
        csum = (csum >> 1).wrapping_add((csum & 1) << 15);
        csum = csum.wrapping_add(b as u16);
    }
    format!("{csum:04x},{text}")
}

/// The panes, first to last (iTerm2's windowPanesInParseTree; a leaf with no id is 0).
pub fn panes(node: &Node) -> Vec<u32> {
    sizes(node).into_iter().map(|(p, _, _)| p).collect()
}

/// Every pane in `node` and `floats` (tiled panes first, then floating panes back-to-front).
pub fn all_panes_of(node: &Node, floats: &[FloatingLeaf]) -> Vec<u32> {
    let mut out = panes(node);
    out.extend(floats.iter().map(|f| f.pane));
    out
}

/// Each tiled pane's size in cells.
pub fn sizes(node: &Node) -> Vec<(u32, u32, u32)> {
    match node {
        Node::Leaf { w, h, pane, .. } => vec![(pane.unwrap_or(0), *w, *h)],
        Node::Split { children, .. } => children.iter().flat_map(sizes).collect(),
    }
}

/// Each pane's size in cells across both tiled and floating panes.
pub fn all_sizes_of(node: &Node, floats: &[FloatingLeaf]) -> Vec<(u32, u32, u32)> {
    let mut out = sizes(node);
    out.extend(floats.iter().map(|f| (f.pane, f.w, f.h)));
    out
}

/// The pane a zoomed window's visible layout shows at the window's size, with that size: its one
/// tiled leaf (tmux shows a zoomed float so, with no z-index), though floats it keeps in front
/// may show too. Else its one float.
pub fn zoomed_leaf(node: &Node, floats: &[FloatingLeaf]) -> Option<(u32, u32, u32)> {
    match (sizes(node).as_slice(), floats) {
        ([one], _) => Some(*one),
        ([], [f]) => Some((f.pane, f.w, f.h)),
        _ => None,
    }
}

/// All tiled leaves with their `(pane, col, row, cols, rows)` in tmux's coordinates.
pub fn tiled_leaves(node: &Node) -> Vec<(u32, i32, i32, u32, u32)> {
    fn walk(n: &Node, out: &mut Vec<(u32, i32, i32, u32, u32)>) {
        match n {
            Node::Leaf { w, h, x, y, pane } => out.push((pane.unwrap_or(0), *x as i32, *y as i32, *w, *h)),
            Node::Split { children, .. } => children.iter().for_each(|c| walk(c, out)),
        }
    }
    let mut out = Vec::new();
    walk(node, &mut out);
    out
}

/// Termurion's layout: each n-ary split nests to the right, and each ratio is the first
/// child's cells over the cells both sides share (tmux's one-cell divider is the gap).
pub fn to_layout(node: &Node, ids: &HashMap<u32, PaneId>) -> Option<Layout> {
    fn go(n: &Node, ids: &HashMap<u32, PaneId>) -> Option<Tree<PaneId>> {
        match n {
            Node::Leaf { pane, .. } => ids.get(&pane.unwrap_or(0)).map(|id| Tree::Leaf(*id)),
            Node::Split { axis, children, .. } => {
                let size = |c: &Node| if *axis == Axis::Row { c.w() } else { c.h() } as f32;
                let mut kids: Vec<(Tree<PaneId>, f32)> = children.iter().map(|c| Some((go(c, ids)?, size(c)))).collect::<Option<_>>()?;
                let (mut tree, mut cells) = kids.pop()?;
                while let Some((t, s)) = kids.pop() {
                    let ratio = if s + cells > 0.0 { s / (s + cells) } else { 0.5 };
                    tree = Tree::Split { axis: *axis, ratio, a: Box::new(t), b: Box::new(tree) };
                    // The rest now spans both and the divider between them.
                    cells += s + 1.0;
                }
                Some(tree)
            }
        }
    }
    go(node, ids).map(Layout::from_tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_SPLITS: &str = "d67e,80x24,0,0{40x24,0,0,0,39x24,41,0[39x12,41,0,1,39x11,41,13,2]}";

    fn leaf(w: u32, h: u32, x: u32, y: u32, pane: u32) -> Node {
        Node::Leaf { w, h, x, y, pane: Some(pane) }
    }

    #[test]
    fn layouts_parse_like_iterm2() {
        assert_eq!(
            parse(TWO_SPLITS),
            Some(Node::Split {
                axis: Axis::Row,
                w: 80,
                h: 24,
                x: 0,
                y: 0,
                children: vec![leaf(40, 24, 0, 0, 0), Node::Split { axis: Axis::Column, w: 39, h: 24, x: 41, y: 0, children: vec![leaf(39, 12, 41, 0, 1), leaf(39, 11, 41, 13, 2)] }],
            })
        );
        // A lone pane gets a root split; a same-way child is hoisted.
        assert_eq!(parse("b25d,80x24,0,0,5"), Some(Node::Split { axis: Axis::Row, w: 80, h: 24, x: 0, y: 0, children: vec![leaf(80, 24, 0, 0, 5)] }));
        let hoisted = parse("abcd,80x24,0,0{20x24,0,0,1,59x24,21,0{29x24,21,0,2,29x24,51,0,3}}").unwrap();
        assert_eq!(panes(&hoisted), vec![1, 2, 3]);
        assert!(matches!(&hoisted, Node::Split { children, .. } if children.len() == 3));
        // Three deep, both kinds.
        let deep = parse("0000,80x24,0,0[80x12,0,0{40x12,0,0,1,39x12,41,0[39x6,41,0,2,39x5,41,7,3]},80x11,0,13,4]").unwrap();
        assert_eq!(panes(&deep), vec![1, 2, 3, 4]);
        // Every layout of the recorded sessions (tmux 3.4 in WSL, psmux 3.3.8), checksum included.
        for (name, window, count) in [("wsl-3.4-layout", "@0", 2), ("psmux-3.3.8-layout", "@1", 2)] {
            let bytes = std::fs::read(format!("tests/fixtures/tmux/{name}.bin")).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            let prefix = format!("%layout-change {window} ");
            let layouts: Vec<&str> = text.lines().filter_map(|l| l.trim_end_matches('\r').strip_prefix(prefix.as_str())).map(|l| l.split(' ').next().unwrap()).collect();
            assert_eq!(layouts.len(), count, "{name}");
            for l in layouts {
                assert!(parse(l).is_some(), "{name}: {l}");
                assert_eq!(checksum(&l[5..]), l, "{name}: the checksum is tmux's");
            }
            // The list-windows reply is the last layout.
            let listed = text.lines().map(|l| l.trim_end_matches('\r')).rfind(|l| l.len() > 5 && l.as_bytes()[4] == b',' && l.contains('x') && !l.starts_with('%') && !l.starts_with(' ')).unwrap_or_else(|| panic!("{name}: no list-windows reply"));
            assert!(parse(listed).is_some(), "{name}: {listed}");
        }
    }

    #[test]
    fn bad_layouts_are_none() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("d67e,"), None, "tmux 3.8 sends an empty layout when every pane floats");
        assert_eq!(parse("d67e,80x24,0,0{40x24,0,0,0"), None, "unbalanced");
        assert!(parse("d67e,80x24,0,0{40x24,0,0,0]").is_some(), "iTerm2 counts either bracket kind");
    }

    #[test]
    fn checksum_matches_tmux() {
        assert_eq!(checksum(&TWO_SPLITS[5..]), TWO_SPLITS);
        let one = "80x24,0,0{40x24,0,0,0,39x24,41,0,1}";
        assert_eq!(checksum(one), format!("8205,{one}"), "from the WSL transcript");
    }

    #[test]
    fn layouts_convert_cell_exact() {
        let node = parse(TWO_SPLITS).unwrap();
        assert_eq!(sizes(&node), vec![(0, 40, 24), (1, 39, 12), (2, 39, 11)]);
        let ids: HashMap<u32, PaneId> = [(0, 10), (1, 11), (2, 12)].into();
        let tree = to_layout(&node, &ids).unwrap().tree();
        let Tree::Split { axis: Axis::Row, ratio, a, b } = tree else { panic!("{tree:?}") };
        assert_eq!(*a, Tree::Leaf(10));
        assert!((ratio - 40.0 / 79.0).abs() < 1e-6, "{ratio}");
        let Tree::Split { axis: Axis::Column, ratio, a, b } = *b else { panic!() };
        assert_eq!((*a, *b), (Tree::Leaf(11), Tree::Leaf(12)));
        assert!((ratio - 12.0 / 23.0).abs() < 1e-6);
        // Three across: the first takes its cells of all three and both dividers' share.
        let three = parse("abcd,80x24,0,0{20x24,0,0,1,29x24,21,0,2,29x24,51,0,3}").unwrap();
        let ids: HashMap<u32, PaneId> = [(1, 1), (2, 2), (3, 3)].into();
        let Tree::Split { ratio, b, .. } = to_layout(&three, &ids).unwrap().tree() else { panic!() };
        assert!((ratio - 20.0 / 79.0).abs() < 1e-6, "{ratio}");
        assert!(matches!(*b, Tree::Split { ratio, .. } if (ratio - 0.5).abs() < 1e-6));
        // A pane Termurion has no id for: no layout.
        assert!(to_layout(&node, &HashMap::new()).is_none());
        // pane-border-status top: the top panes lose a row.
        let top = border_status(node.clone(), true, false, 24);
        assert_eq!(sizes(&top), vec![(0, 40, 23), (1, 39, 11), (2, 39, 11)]);
        let bottom = border_status(node, false, true, 24);
        assert_eq!(sizes(&bottom), vec![(0, 40, 23), (1, 39, 12), (2, 39, 10)]);
    }

    #[test]
    fn natural_size_counts_tmux_cells() {
        let one = parse("0000,80x24,0,0,0").unwrap();
        assert_eq!(natural_size(&one, (10.0, 20.0), 1.0), (800.0, 480.0));
        // Two 40-column panes side by side: the divider is one more cell.
        let two = parse("0000,81x24,0,0{40x24,0,0,0,40x24,41,0,1}").unwrap();
        assert_eq!(natural_size(&two, (10.0, 20.0), 1.0), (810.0, 480.0));
        assert_eq!(natural_size(&two, (10.0, 20.0), 10.0), (810.0, 480.0), "the gap is inside the divider cell");
        let stacked = parse("0000,80x25,0,0[80x12,0,0,0,80x12,0,13,1]").unwrap();
        assert_eq!(natural_size(&stacked, (10.0, 20.0), 1.0), (800.0, 500.0));
    }

    #[test]
    fn the_pane_area_builds_no_layout_tree() {
        use crate::layout::Rect;
        let node = parse("0000,81x24,0,0{40x24,0,0,0,40x24,41,0,1}").unwrap();
        let mut layout = Layout::new(1);
        layout.split(1, Axis::Row, 2);
        layout.split(2, Axis::Column, 3);
        let area = Rect { x: 0.0, y: 0.0, w: 2000.0, h: 1000.0 };
        let room = Room { cell: (10.0, 20.0), gap: 1.0, margins: (5.0, 2.0), titles: Some(18.0), pane_room: &|id| if id == 1 { 15.0 } else { 7.0 } };
        let before = crate::layout::tree_builds();
        let drawn = pane_area(area, &node, &layout, &room);
        assert_eq!(crate::layout::tree_builds(), before, "no tree is built per frame or pointer move");
        // 81 cells + margins + the widest row's room (15 + 7); 24 rows + margins + two stacked title bars.
        assert_eq!(drawn, Rect { x: 0.0, y: 0.0, w: 810.0 + 10.0 + 22.0, h: 480.0 + 4.0 + 36.0 });
        let none = Room { titles: None, ..room };
        assert_eq!(pane_area(area, &node, &layout, &none).h, 484.0);
    }

    #[test]
    fn the_filler_allocates_nothing_per_frame() {
        let src = include_str!("app/tmux_tabs_ui.rs");
        let body = src.split("fn tmux_filler(").nth(1).and_then(|r| r.split("\n    }\n").next()).expect("tmux_filler");
        assert!(!body.contains("Vec"), "the filler's strips are a fixed array, not a Vec per frame");
        assert!(body.find("tmux_node").is_some_and(|i| i < body.find("content_area_for").unwrap_or(usize::MAX)), "a tab that is not tmux returns before any work");
        assert_eq!(body.matches("content_area_for").count(), 1, "the content area is computed once");
    }

    #[test]
    fn a_smaller_window_leaves_filler_strips() {
        use crate::layout::Rect;
        let area = Rect { x: 10.0, y: 30.0, w: 1000.0, h: 600.0 };
        // Larger area: the panes at tmux's size at the top left, a strip right and one below.
        let (drawn, strips) = drawn_area(area, (800.0, 480.0), (10.0, 4.0));
        assert_eq!(drawn, Rect { x: 10.0, y: 30.0, w: 810.0, h: 484.0 });
        assert_eq!(strips, [Some(Rect { x: 820.0, y: 30.0, w: 190.0, h: 600.0 }), Some(Rect { x: 10.0, y: 514.0, w: 810.0, h: 116.0 })]);
        // A smaller area keeps the whole area, and no filler.
        let (drawn, strips) = drawn_area(area, (1200.0, 700.0), (0.0, 0.0));
        assert_eq!((drawn, strips), (area, [None, None]));
        // One dimension larger: only that strip.
        let (drawn, strips) = drawn_area(area, (1200.0, 400.0), (0.0, 0.0));
        assert_eq!((drawn.w, drawn.h, strips.iter().flatten().count()), (1000.0, 400.0, 1));
    }

    /// Three columns whose first holds a left/right pair over a pane.
    const NESTED: &str = "d67e,80x24,0,0{36x24,0,0[36x12,0,0{17x12,0,0,1,18x12,18,0,2},36x11,0,13,3],21x24,37,0,4,21x24,59,0,5}";

    fn moved_sizes(before: &[u32], cells: i32, axis: Axis) -> Option<(Vec<(u32, u32, u32)>, String)> {
        let layout = move_divider(&parse(NESTED).unwrap(), before, cells, axis)?;
        assert_eq!(checksum(&layout[5..]), layout, "tmux's checksum");
        Some((sizes(&parse(&layout).expect("it parses")), layout))
    }

    #[test]
    fn a_divider_drag_ends_where_it_showed() {
        // The first divider: the nested pair beside it shares the change in proportion, and every
        // other pane keeps tmux's size (resize-pane from pane 1 would move the inner divider).
        let (s, layout) = moved_sizes(&[1, 2, 3], 4, Axis::Row).unwrap();
        assert_eq!(s, vec![(1, 18, 12), (2, 21, 12), (3, 40, 11), (4, 17, 24), (5, 21, 24)]);
        let n = parse(&layout).unwrap();
        let Node::Split { children, .. } = &n else { panic!() };
        assert_eq!((children[1].w(), children[2].w()), (17, 21));
        assert!(layout.contains("17x24,41,0,4") && layout.contains("21x24,59,0,5"), "positions follow the sizes: {layout}");
        // The second divider, moved left.
        let (s, _) = moved_sizes(&[4], -3, Axis::Row).unwrap();
        assert_eq!(s, vec![(1, 17, 12), (2, 18, 12), (3, 36, 11), (4, 18, 24), (5, 24, 24)]);
        // A stack: the pair's divider is a row split, so the one between its rows moves.
        let (s, _) = moved_sizes(&[1], 2, Axis::Row).unwrap();
        assert_eq!(&s[..3], &[(1, 19, 12), (2, 16, 12), (3, 36, 11)]);
        // A stack's own divider moves down: the pair's row grows, the pane under it shrinks.
        let (s, _) = moved_sizes(&[1, 2], 3, Axis::Column).unwrap();
        assert_eq!(&s[..3], &[(1, 17, 15), (2, 18, 15), (3, 36, 8)]);
        // No cell has these panes before a divider, or a pane would vanish: no layout.
        assert!(moved_sizes(&[3], 1, Axis::Row).is_none() && moved_sizes(&[2], 1, Axis::Row).is_none());
        assert!(moved_sizes(&[4], 21, Axis::Row).is_none(), "the pane after would be gone");
        assert!(moved_sizes(&[1, 2, 3], -36, Axis::Row).is_none());
        // resize-pane can address a divider only from a pane with no same-direction split in between.
        let root = parse(NESTED).unwrap();
        assert_eq!(resize_target(&root, &[4], Axis::Row), Some(4));
        assert_eq!(resize_target(&root, &[1, 2, 3], Axis::Row), Some(3), "not pane 1: tmux would move the pair's divider");
        assert_eq!(resize_target(&root, &[1], Axis::Row), Some(1), "the pair's own divider");
        // A lone pane has no divider.
        assert!(move_divider(&parse("0000,80x24,0,0,5").unwrap(), &[5], 1, Axis::Row).is_none());
    }

    #[test]
    fn each_pane_uses_its_own_right_gutter() {
        use crate::layout::Rect;
        let node = parse("0000,81x24,0,0{40x24,0,0,0,40x24,41,0,1}").unwrap();
        let mut layout = Layout::new(1);
        layout.split(1, Axis::Row, 2);
        let area = Rect { x: 0.0, y: 0.0, w: 2000.0, h: 1000.0 };
        let wide = |id: PaneId| if id == 2 { 30.0 } else { 0.0 };
        // Only the right pane has a gutter (a panel, adjacent timestamps): its room alone is
        // added, not the first pane's profile default.
        let room = Room { cell: (10.0, 20.0), gap: 1.0, margins: (0.0, 0.0), titles: None, pane_room: &wide };
        assert_eq!(pane_area(area, &node, &layout, &room).w, 810.0 + 30.0);
        let zero = |_: PaneId| 0.0;
        let none = Room { pane_room: &zero, ..room };
        assert_eq!(pane_area(area, &node, &layout, &none).w, 810.0, "no gutter, none added");
        let each = |id: PaneId| if id == 1 { 12.0 } else { 30.0 };
        let both = Room { pane_room: &each, ..none };
        assert_eq!(pane_area(area, &node, &layout, &both).w, 810.0 + 42.0, "each pane gives up its own");
    }

    #[test]
    fn json_v2_layouts_parse_tiled_and_floating_panes() {
        let json = r#"{"V":2,"L":{"t":"h","w":120,"h":40,"x":0,"y":0,"c":[{"t":"p","w":60,"h":40,"x":0,"y":0,"i":0,"I":"%0"},{"t":"p","w":59,"h":40,"x":61,"y":0,"i":1,"I":"%1"},{"t":"p","w":40,"h":12,"x":10,"y":5,"a":true,"i":2,"z":0,"I":"%2"},{"t":"p","w":30,"h":10,"x":-2,"y":3,"i":3,"z":2,"I":"%3"}]}}"#;
        assert!(is_json_layout(json));
        assert!(!is_json_layout(TWO_SPLITS));
        let parsed = parse_full(json).expect("valid v2 layout");
        assert_eq!(panes(&parsed.root), vec![0, 1]);
        assert!(!is_floats_only(&parsed.root));
        assert_eq!(
            parsed.floats,
            vec![
                FloatingLeaf { w: 30, h: 10, x: -2, y: 3, pane: 3, z: 2, active: false },
                FloatingLeaf { w: 40, h: 12, x: 10, y: 5, pane: 2, z: 0, active: true },
            ],
            "sorted back-to-front (highest z first, z=0 last)"
        );
        assert_eq!(all_panes_of(&parsed.root, &parsed.floats), vec![0, 1, 3, 2]);
        assert_eq!(all_sizes_of(&parsed.root, &parsed.floats), vec![(0, 60, 40), (1, 59, 40), (3, 30, 10), (2, 40, 12)]);

        // A container with one tiled child + one float unwraps to a root split around that one pane.
        let one_tiled = r#"{"V":2,"L":{"t":"h","w":100,"h":30,"x":0,"y":0,"c":[{"t":"p","w":100,"h":30,"x":0,"y":0,"I":"%5"},{"t":"p","w":20,"h":8,"x":4,"y":2,"z":0,"I":"%6"}]}}"#;
        let parsed_one = parse_full(one_tiled).unwrap();
        assert_eq!(panes(&parsed_one.root), vec![5]);
        assert_eq!(parsed_one.floats.len(), 1);
        assert_eq!(parsed_one.floats[0].pane, 6);

        // Floats-only container gives a root split with empty children and keeps window size.
        let floats_only = r#"{"V":2,"L":{"t":"h","w":120,"h":40,"x":0,"y":0,"c":[{"t":"p","w":50,"h":15,"x":10,"y":5,"z":0,"I":"%4"}]}}"#;
        let parsed_fo = parse_full(floats_only).unwrap();
        assert!(is_floats_only(&parsed_fo.root));
        assert_eq!((parsed_fo.root.w(), parsed_fo.root.h()), (120, 40));
        assert_eq!(parsed_fo.floats, vec![FloatingLeaf { w: 50, h: 15, x: 10, y: 5, pane: 4, z: 0, active: false }]);

        // A floating root cell produces an empty tiled tree and 0x0 root dimensions.
        let floating_root = r#"{"V":2,"L":{"t":"p","w":40,"h":12,"x":3,"y":2,"z":0,"I":"%8"}}"#;
        let parsed_fr = parse_full(floating_root).unwrap();
        assert!(is_floats_only(&parsed_fr.root));
        assert_eq!((parsed_fr.root.w(), parsed_fr.root.h()), (0, 0));
        assert_eq!(parsed_fr.floats, vec![FloatingLeaf { w: 40, h: 12, x: 3, y: 2, pane: 8, z: 0, active: false }]);

        // 0x0 cell is accepted without aborting.
        let zero_cell = r#"{"V":2,"L":{"t":"p","w":0,"h":0,"x":0,"y":0,"I":"%0"}}"#;
        assert!(parse_full(zero_cell).is_some());

        // Malformed inputs return None.
        for bad in [
            r#"{"V":1,"L":{"t":"p","w":80,"h":24,"x":0,"y":0,"I":"%0"}}"#,
            r#"{"V":true,"L":{"t":"p","w":80,"h":24,"x":0,"y":0,"I":"%0"}}"#,
            r#"{"V":2,"L":{"t":"p","w":80,"h":24,"x":0,"y":0,"z":-1,"I":"%0"}}"#,
            r#"{"V":2,"L":{"t":"p","w":80,"h":24,"x":0,"y":0,"I":"0"}}"#,
            r#"{"V":2,"L":{"t":"h","w":80,"h":24,"x":0,"y":0,"c":[]}}"#,
            r#"{"V":2,"L":{"t":"x","w":80,"h":24,"x":0,"y":0}}"#,
            "{not json",
        ] {
            assert_eq!(parse_full(bad), None, "{bad}");
        }
    }
}
