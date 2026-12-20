//! Dragging a tab without the app (milestone 13d): when a drag begins, where in a bar a tab
//! drops, the pinned zone a reorder stays in, and where a drop lands (its own bar, another
//! window's bar, a new window or nowhere). Pure code; `app::tab_drag_ui` applies it.
//!
//! Citations: `PT` = `sources/TerminalView/PseudoTerminal.m`, `PSM` =
//! `ThirdParty/PSMTabBarControl/source/PSMTabBarControl.m`, `AS` =
//! `sources/Settings/iTermAdvancedSettingsModel.m` under `~/gitrepos/iterm2-ref`.

use crate::layout::Rect;
use crate::tab_layout::Release;

/// A press moved far enough to start a drag: the Euclidean distance from `start` to `now`
/// is at least `min_distance` (`MinimumTabDragDistance`, `AS:316`; `PSM:3775`, `:3814`).
pub fn began(start: (f32, f32), now: (f32, f32), min_distance: f32) -> bool {
    let (dx, dy) = (now.0 - start.0, now.1 - start.1);
    (dx * dx + dy * dy).sqrt() >= min_distance
}

/// The slot a tab dropped at (`x`, `y`) takes in a bar whose tabs are `rects` (in tab order;
/// a tab not shown is zero-size and never counts): the slot before the first tab whose
/// center is past the pointer on the bar's axis (x, or y on a `vertical` bar), else the end.
/// A slot counts the dragged tab too (0 to `rects.len()`).
pub fn drop_index(rects: &[Rect], x: f32, y: f32, vertical: bool) -> usize {
    let pointer = if vertical { y } else { x };
    let center = |r: &Rect| if vertical { r.y + r.h / 2.0 } else { r.x + r.w / 2.0 };
    rects.iter().position(|r| r.w > 0.0 && r.h > 0.0 && center(r) > pointer).unwrap_or(rects.len())
}

/// The drop marker for `slot` in a bar `bar` whose tabs are `rects` (pixels): a line 2 pixels
/// thick across the bar at the slot's edge, the start of the tab at `slot` or the end of the
/// last tab shown. None when no tab shows.
pub fn marker(rects: &[Rect], slot: usize, bar: Rect, vertical: bool) -> Option<Rect> {
    let shown = |r: &&Rect| r.w > 0.0 && r.h > 0.0;
    let edge = match rects.get(slot).filter(shown) {
        Some(r) => if vertical { r.y } else { r.x },
        None => {
            let last = rects.iter().rfind(shown)?;
            if vertical { last.y + last.h } else { last.x + last.w }
        }
    };
    Some(if vertical { Rect { x: bar.x, y: edge - 1.0, w: bar.w, h: 2.0 } } else { Rect { x: edge - 1.0, y: bar.y, w: 2.0, h: bar.h } })
}

/// `moveTabAtIndex:toIndex:` (`PT:12296-12332`): the index a tab moving from `from` to `to`
/// ends at, kept in its zone. `pinned` is each tab's pinned flag before the move; `to` is an
/// index after the tab is taken out, where the other pinned tabs fill the first slots. A pinned
/// tab stops after them; an unpinned tab stops at the first slot past them. The other pinned
/// tabs are counted, not the last pinned index read, so a tab left of the boundary (one
/// mid-unpin) still ends inside the bar (b754d09e6).
pub fn clamp_to_zone(from: usize, to: usize, pinned: &[bool]) -> usize {
    let others = pinned.iter().enumerate().filter(|&(i, p)| *p && i != from).count();
    let to = if pinned.get(from).copied().unwrap_or(false) { to.min(others) } else { to.max(others) };
    to.min(pinned.len().saturating_sub(1))
}

/// Where a tab that is not in the bar yet (a dropped pane's new tab) may go: not inside the
/// pinned zone, and at most the end. `clamp_to_zone` is for a tab already in the bar, so it
/// stops one short of the end.
pub fn clamp_new_to_zone(to: usize, pinned: &[bool]) -> usize {
    to.max(pinned.iter().filter(|p| **p).count()).min(pinned.len())
}

/// How far, in points, the pointer must move across a bar (up or down on a top bar, sideways on
/// a side one) before a tab drag leaves it (`PSMTabDragAssistant dragThreshold`): a bar with
/// another tab to reorder with gives a generous 40, so a sloppy reorder does not tear the tab
/// off; a lone tab's drag 20 on a top bar.
pub fn lock_distance(vertical: bool, can_lock: bool) -> f32 {
    if vertical || can_lock { 40.0 } else { 20.0 }
}

/// Whether a drag has strayed far enough across its bar to leave it, once and for all
/// (`updateDragThresholdForMouseLocation`: `_dragThresholdExceeded` stays set, so coming back
/// does not lock it again). `was` is the drag's flag so far. A bar with one tab has nothing to
/// reorder with and a pinned tab never leaves, so neither exceeds. Positions are in pixels,
/// `scale` pixels a point.
pub fn exceeded(was: bool, can_lock: bool, pinned: bool, start: (f32, f32), now: (f32, f32), scale: f32, vertical: bool) -> bool {
    if was {
        return true;
    }
    if !can_lock || pinned {
        return false;
    }
    let across = if vertical { now.0 - start.0 } else { now.1 - start.1 };
    across.abs() / scale.max(f32::EPSILON) > lock_distance(vertical, can_lock)
}

/// Whether a tab drag is locked to its own bar (`dragIsLockedToSourceTabBar`): while it is, the
/// drag can only reorder. `can_lock` is a bar with more than one tab; `exceeded` is the drag's
/// sticky flag from `exceeded`; a pinned tab never unlocks.
pub fn locked_to_bar(can_lock: bool, pinned: bool, exceeded: bool) -> bool {
    can_lock && (pinned || !exceeded)
}

/// Where a locked drag drops while the pointer is off its bar: the pointer's place along the bar,
/// with the cross-axis coordinate pulled onto the bar, so the slot it was tracking keeps following
/// it and a release anywhere lands in the bar.
pub fn tracked_point(bar: Rect, x: f32, y: f32) -> (f32, f32) {
    (x.clamp(bar.x, bar.x + (bar.w - 1.0).max(0.0)), y.clamp(bar.y, bar.y + (bar.h - 1.0).max(0.0)))
}

/// Where a dragged tab drops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Its own bar, at this slot.
    OwnBar(usize),
    /// Another window's bar (its registry key), at this slot.
    OtherWindow(u64, usize),
    /// Outside every bar: a new window at the drop point.
    NewWindow,
    /// The drop does nothing.
    Nowhere,
}

/// `shouldDropTabViewItem:inTabBar:` (`PT:7653-7670`): `own_bar_hit` is the slot when the
/// pointer is on the tab's own bar, `other` another window's bar and slot there. The only tab
/// of a window never drops into its own bar (its window would disappear); another window's
/// bar always accepts; outside every bar a new window opens only with
/// `AllowDragOfTabIntoNewWindow` (`allow_new_window`) and never for a pinned tab
/// (`PSMTabDragAssistant shouldCreateNewWindowOnDrop:`, `:1153-1156`). A solitary tab torn
/// off opens a new window too (13e moves the window instead under Minimal and Compact).
pub fn target(own_bar_hit: Option<usize>, other: Option<(u64, usize)>, tabs_in_window: usize, pinned: bool, allow_new_window: bool) -> Target {
    match (own_bar_hit, other) {
        (Some(_), _) if tabs_in_window < 2 => Target::Nowhere,
        (Some(slot), _) => Target::OwnBar(slot),
        (None, Some((window, slot))) => Target::OtherWindow(window, slot),
        (None, None) if allow_new_window && !pinned => Target::NewWindow,
        (None, None) => Target::Nowhere,
    }
}

/// What a left press on the bar arms for the pointer's drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arm {
    /// The tab's drag (which may move the window instead when it begins).
    Tab,
    /// The group's drag by its chip (never the window).
    Chip,
    /// The "+" button's drag, which moves the window (`AllowDragOnAddTabButton`).
    AddButton,
    /// Only the window's drag: the press itself still clicks.
    Window,
    None,
}

/// What a left press at `hit` arms (`PSM mouseDragged:`, `PSM:3766-3796`): a chip its group's
/// drag; any other point of the bar asks the window drag conversion before a cell is looked up,
/// so the empty bar, a close button and a tab Lock Layout keeps in place (`reorder`: the tab may
/// move, `PT:7610-7616`) arm the window's drag, and a movable tab its own. The "+" and the
/// overflow button are buttons of their own: the "+" drags the window with `add_drags`.
pub fn press_arm(hit: crate::tab_layout::Hit, reorder: bool, add_drags: bool) -> Arm {
    use crate::tab_layout::Hit;
    match hit {
        Hit::Tab(_) if reorder => Arm::Tab,
        Hit::Tab(_) | Hit::Close(_) | Hit::Bar => Arm::Window,
        Hit::Chip(_) => Arm::Chip,
        Hit::Add if add_drags => Arm::AddButton,
        Hit::Add | Hit::Overflow | Hit::SearchField | Hit::SearchClear | Hit::OrderButton | Hit::SortButton => Arm::None,
    }
}

/// The release that ends a press on a tab: nothing once the drag began (no select, close or
/// title edit follows a drag), else 13c's release `r`.
pub fn after_drag(began: bool, r: Release) -> Release {
    if began {
        Release::Nothing
    } else {
        r
    }
}

/// A collapsed group's chip as drawn in a bar (a "pill"), for a tab dropped on it: its rect,
/// its group, the run of its hidden tabs, and whether another pill is right beside it on
/// each side (`PSMTabDragAssistant collapsedGroupChipAtIndex:adjacentPillChipIndexInCells:`).
#[derive(Clone, Debug, PartialEq)]
pub struct Pill {
    pub rect: Rect,
    pub group: String,
    pub run: std::ops::Range<usize>,
    pub left_pill: bool,
    pub right_pill: bool,
}

/// The pills among a bar's drawn chips (`chips`: rect, group, run of tabs, collapsed). The
/// neighbor on a side is a pill when the tab just outside the run there is hidden in a
/// collapsed group (`hidden`, each tab's flag). The tab being dragged (`dragged`) is a gap,
/// not a neighbor: the look goes past it (`collapsedGroupChipAtIndex:adjacentPillChipIndexInCells:`
/// skips placeholder cells, `PSMTabDragAssistant:2872-2876`).
pub fn pills(chips: &[(Rect, String, std::ops::Range<usize>, bool)], hidden: &[bool], dragged: Option<usize>) -> Vec<Pill> {
    let is_hidden = |i: usize| hidden.get(i).copied().unwrap_or(false);
    let before = |start: usize| start.checked_sub(1).and_then(|i| if Some(i) == dragged { i.checked_sub(1) } else { Some(i) });
    let after = |end: usize| if Some(end) == dragged { end + 1 } else { end };
    chips
        .iter()
        .filter(|c| c.3)
        .map(|(rect, group, run, _)| Pill {
            rect: *rect,
            group: group.clone(),
            run: run.clone(),
            left_pill: before(run.start).is_some_and(is_hidden),
            right_pill: is_hidden(after(run.end)),
        })
        .collect()
}

/// `PSM keepCollapsedAfterInBarDropOf:` (`PSMTabBarControl.m:1177-1210`): after a tab
/// (`dropped`) lands in a group, the tab to select instead of it so a collapsed group stays
/// collapsed, or None to select the dropped tab. Only a tab that lands hidden
/// (`dropped_hidden`) and was not its window's selected tab before the press (`before_press`,
/// recorded at the press before the press selects, `PSMTabBarControl.m:3683-3703`) keeps it
/// collapsed; `restore` is the tab to select then (in its own window the one selected before
/// the press, in another window that window's own selection), and it must still be there and
/// shown (`shown`).
pub fn keep_collapsed(dropped: u64, dropped_hidden: bool, before_press: Option<u64>, restore: Option<u64>, shown: &dyn Fn(u64) -> bool) -> Option<u64> {
    if !dropped_hidden || before_press.is_none_or(|b| b == dropped) {
        return None;
    }
    restore.filter(|&r| r != dropped && shown(r))
}

/// Where a tab dropped on a pill goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnPill {
    /// Into the group (`collapsedGroupJoinTargetIdentifier`).
    Join,
    /// Between this pill and the one before it: at the start of this run.
    Before,
    /// Between this pill and the one after it: at the end of this run.
    After,
}

/// The pill's thirds (`PSMTabDragAssistant` chip hover, `:2036-2080`): the middle third joins;
/// an edge third drops between when another pill is on that side, and otherwise joins too.
pub fn on_pill(p: &Pill, x: f32, y: f32, vertical: bool) -> OnPill {
    let (lo, len, along) = if vertical { (p.rect.y, p.rect.h, y) } else { (p.rect.x, p.rect.w, x) };
    if along < lo + len / 3.0 && p.left_pill {
        OnPill::Before
    } else if along >= lo + 2.0 * len / 3.0 && p.right_pill {
        OnPill::After
    } else {
        OnPill::Join
    }
}

/// Where a dragged tab drops in a bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Drop {
    /// At this slot (`drop_index`'s count).
    Slot(usize),
    /// Into this collapsed group.
    Join(String),
}

/// A dragged tab over a bar whose tabs are `rects` and whose pills are `pills`: over a pill
/// it joins that group or drops at the run's edge (`on_pill`); elsewhere it drops at
/// `drop_index`'s slot.
pub fn tab_drop(rects: &[Rect], pills: &[Pill], x: f32, y: f32, vertical: bool) -> Drop {
    match pills.iter().find(|p| p.rect.contains(x, y)) {
        Some(p) => match on_pill(p, x, y, vertical) {
            OnPill::Join => Drop::Join(p.group.clone()),
            OnPill::Before => Drop::Slot(p.run.start),
            OnPill::After => Drop::Slot(p.run.end),
        },
        None => Drop::Slot(drop_index(rects, x, y, vertical)),
    }
}

/// `PSMTabDragAssistant groupDropTargetAvoidingOtherGroups:` (`:2951-2990`): a whole group
/// dragged by its chip never drops inside another group's run. `slot` (`drop_index`'s, over
/// every tab) strictly inside another group's run moves to that run's start when the pointer
/// is before the middle of its tabs shown, else past its end. `groups` is each tab's group id,
/// `dragged` the dragged group, whose own tabs are skipped.
pub fn group_drop_slot(groups: &[Option<&str>], dragged: &str, rects: &[Rect], slot: usize, x: f32, y: f32, vertical: bool) -> usize {
    let other = |i: usize| groups.get(i).copied().flatten().filter(|g| *g != dragged);
    let before = (0..slot.min(groups.len())).rev().find(|&i| groups[i] != Some(dragged));
    let after = (slot..groups.len()).find(|&i| groups[i] != Some(dragged));
    let (Some(b), Some(a)) = (before, after) else { return slot };
    let Some(h) = other(b).filter(|h| other(a) == Some(*h)) else { return slot };
    let start = (0..=b).rev().take_while(|&i| groups[i] == Some(h) || groups[i] == Some(dragged)).last().unwrap_or(b);
    let start = (start..=b).find(|&i| groups[i] == Some(h)).unwrap_or(b);
    let end = (a..groups.len()).take_while(|&i| groups[i] == Some(h) || groups[i] == Some(dragged)).last().unwrap_or(a);
    let end = (a..=end).rev().find(|&i| groups[i] == Some(h)).unwrap_or(a) + 1;
    let shown: Vec<&Rect> = (start..end).filter(|&i| groups[i] == Some(h)).filter_map(|i| rects.get(i)).filter(|r| r.w > 0.0 && r.h > 0.0).collect();
    let (Some(first), Some(last)) = (shown.first(), shown.last()) else { return slot };
    let (mid, along) = if vertical { ((first.y + last.y + last.h) / 2.0, y) } else { ((first.x + last.x + last.w) / 2.0, x) };
    if along < mid { start } else { end }
}

/// Nested group drop resolution: a group dragged by its chip may drop inside an expanded
/// top-level group (`can_nest`), never inside a sub-group or a collapsed group, and a parent
/// group (`!can_nest`) snaps out of all other groups. Answers `(slot, new_parent)`.
#[allow(clippy::too_many_arguments)]
pub fn group_drop_slot_nested(
    groups: &[Option<&str>],
    parents: &[Option<&str>],
    collapsed: &[bool],
    dragged: &str,
    can_nest: bool,
    rects: &[Rect],
    slot: usize,
    x: f32,
    y: f32,
    vertical: bool,
) -> (usize, Option<String>) {
    let is_dragged = |i: usize| groups[i] == Some(dragged) || parents[i] == Some(dragged);
    let top_of = |i: usize| parents.get(i).copied().flatten().or_else(|| groups.get(i).copied().flatten());
    let snap_span = |s: usize, pred: &dyn Fn(usize) -> bool| -> usize {
        let before = (0..s.min(groups.len())).rev().find(|&i| !is_dragged(i));
        let after = (s..groups.len()).find(|&i| !is_dragged(i));
        let (Some(b), Some(a)) = (before, after) else { return s };
        let start = (0..=b).rev().take_while(|&i| pred(i) || is_dragged(i)).last().unwrap_or(b);
        let start = (start..=b).find(|&i| pred(i)).unwrap_or(b);
        let end = (a..groups.len()).take_while(|&i| pred(i) || is_dragged(i)).last().unwrap_or(a);
        let end = (a..=end).rev().find(|&i| pred(i)).unwrap_or(a) + 1;
        let shown: Vec<&Rect> = (start..end).filter(|&i| pred(i)).filter_map(|i| rects.get(i)).filter(|r| r.w > 0.0 && r.h > 0.0).collect();
        let (Some(first), Some(last)) = (shown.first(), shown.last()) else { return s };
        let (mid, along) = if vertical { ((first.y + last.y + last.h) / 2.0, y) } else { ((first.x + last.x + last.w) / 2.0, x) };
        if along < mid { start } else { end }
    };

    let mut cur = slot;
    let before = (0..cur.min(groups.len())).rev().find(|&i| !is_dragged(i));
    let after = (cur..groups.len()).find(|&i| !is_dragged(i));
    if let (Some(b), Some(a)) = (before, after)
        && let (Some(gb), Some(ga)) = (groups[b], groups[a])
        && gb == ga
        && parents[b].is_some()
        && gb != dragged
    {
        cur = snap_span(cur, &|i| groups[i] == Some(gb));
    }

    let before = (0..cur.min(groups.len())).rev().find(|&i| !is_dragged(i));
    let after = (cur..groups.len()).find(|&i| !is_dragged(i));
    let Some((b, a)) = before.zip(after) else { return (cur, None) };
    let Some(top) = top_of(b).filter(|t| *t != dragged && top_of(a) == Some(*t)) else {
        return (cur, None);
    };
    let top_collapsed = (0..groups.len()).any(|i| groups[i] == Some(top) && collapsed.get(i).copied().unwrap_or(false));
    if can_nest && !top_collapsed {
        return (cur, Some(top.to_string()));
    }
    let snapped = snap_span(cur, &|i| top_of(i) == Some(top));
    (snapped, None)
}

/// `PT reorderGroupTabs:beforeTabViewItem:` (`PT:7725-7760`): the order (old indices) with
/// the group's tabs taken out and put back together, in their order, just before the first
/// other tab at or after `slot`, or at the end.
pub fn group_order(groups: &[Option<&str>], dragged: &str, slot: usize) -> Vec<usize> {
    let parents = vec![None; groups.len()];
    group_order_nested(groups, &parents, dragged, slot)
}

/// Nested variant of `group_order`: moves both direct members of `dragged` and any sub-group
/// tabs whose parent is `dragged`.
pub fn group_order_nested(groups: &[Option<&str>], parents: &[Option<&str>], dragged: &str, slot: usize) -> Vec<usize> {
    let is_dragged = |i: usize| groups[i] == Some(dragged) || parents[i] == Some(dragged);
    let members: Vec<usize> = (0..groups.len()).filter(|&i| is_dragged(i)).collect();
    let anchor = (slot..groups.len()).find(|&i| !is_dragged(i));
    let mut order = Vec::with_capacity(groups.len());
    for i in (0..groups.len()).filter(|&i| !is_dragged(i)) {
        if Some(i) == anchor {
            order.extend(&members);
        }
        order.push(i);
    }
    if anchor.is_none() {
        order.extend(&members);
    }
    order
}

/// Where a group dragged by its chip drops (`PSMTabDragAssistant performGroupDropOntoBar`,
/// `draggedImageEndedAt:operation:`): in its own bar or another window's at the slot;
/// outside every bar a new window opens only with `allow_new_window`
/// (`shouldCreateNewWindowOnDrop:`), never for a pinned first member, and only when the
/// window has another tab (`it_moveTabToNewWindow:` refuses a window's last tab).
pub fn group_target(own_bar_hit: Option<usize>, other: Option<(u64, usize)>, tabs_in_window: usize, first_pinned: bool, allow_new_window: bool) -> Target {
    match (own_bar_hit, other) {
        (Some(slot), _) => Target::OwnBar(slot),
        (None, Some((window, slot))) => Target::OtherWindow(window, slot),
        (None, None) if allow_new_window && !first_pinned && tabs_in_window >= 2 => Target::NewWindow,
        (None, None) => Target::Nowhere,
    }
}

/// Whether dragging `clicked` (a tab id) should carry the whole multi-tab `selected` block
/// (`PSM selectedCellsToDragWithCell:`, `PT tabView:shouldDragTabViewItems:fromTabBar:`).
pub fn can_drag_selection(
    selected: &[u64],
    clicked: u64,
    ids: &[u64],
    pinned: &[bool],
    layout_locked: bool,
    searching: bool,
    sorted: bool,
) -> bool {
    if layout_locked || searching || sorted || !selected.contains(&clicked) {
        return false;
    }
    let mut count = 0usize;
    for (i, &id) in ids.iter().enumerate() {
        if selected.contains(&id) {
            if pinned.get(i).copied().unwrap_or(false) {
                return false;
            }
            count += 1;
        }
    }
    count >= 2
}

/// Reorders a window of `len` tabs so `moving` (window indices) sit side-by-side in window order
/// just before the first non-moving tab at or after `slot` (or at the end).
pub fn selection_order(len: usize, moving: &[usize], slot: usize) -> Vec<usize> {
    let mut moved: Vec<usize> = moving.iter().copied().filter(|&i| i < len).collect();
    moved.sort_unstable();
    moved.dedup();
    let anchor = (slot..len).find(|i| !moved.contains(i));
    let mut order = Vec::with_capacity(len);
    for i in (0..len).filter(|i| !moved.contains(i)) {
        if Some(i) == anchor {
            order.extend(&moved);
        }
        order.push(i);
    }
    if anchor.is_none() {
        order.extend(&moved);
    }
    order
}

/// Same as `selection_order`, clamping `slot` past any leading pinned tabs (`pinned`).
pub fn selection_order_zoned(pinned: &[bool], moving: &[usize], slot: usize) -> Vec<usize> {
    let pinned_count = pinned.iter().filter(|p| **p).count();
    selection_order(pinned.len(), moving, slot.max(pinned_count))
}

/// True when the dragged selection holds every tab in the source bar (`draggedSelectionIsWholeSourceBar`).
pub fn dragged_selection_is_whole_bar(moving_count: usize, total_tabs: usize) -> bool {
    total_tabs > 0 && moving_count >= total_tabs
}

/// Multi-tab variant of `pills`, treating every index in `dragged` as a gap.
pub fn pills_multi(chips: &[(Rect, String, std::ops::Range<usize>, bool)], hidden: &[bool], dragged: &[usize]) -> Vec<Pill> {
    let is_hidden = |i: usize| hidden.get(i).copied().unwrap_or(false);
    let before = |start: usize| {
        let mut i = start;
        while i > 0 {
            i -= 1;
            if !dragged.contains(&i) {
                return Some(i);
            }
        }
        None
    };
    let after = |end: usize| {
        let mut i = end;
        while i < hidden.len() && dragged.contains(&i) {
            i += 1;
        }
        i
    };
    chips
        .iter()
        .filter(|c| c.3)
        .map(|(rect, group, run, _)| Pill {
            rect: *rect,
            group: group.clone(),
            run: run.clone(),
            left_pill: before(run.start).is_some_and(is_hidden),
            right_pill: is_hidden(after(run.end)),
        })
        .collect()
}

/// Multi-tab variant of `keep_collapsed` when a dragged selection joins a collapsed group.
pub fn keep_collapsed_multi(
    dropped: &[u64],
    dropped_hidden: bool,
    before_press: Option<u64>,
    restore: Option<u64>,
    shown: &dyn Fn(u64) -> bool,
) -> Option<u64> {
    if !dropped_hidden || before_press.is_none_or(|b| dropped.contains(&b)) {
        return None;
    }
    restore.filter(|r| !dropped.contains(r) && shown(*r))
}

/// Before moving `moving` tabs out of a window (with `active` currently shown), chooses the
/// nearest staying tab to show so collapsed groups left behind stay closed (`showRemainingTab`,
/// iTerm2 `942683520` and `6a79cb906`). Returns `None` if `active` stays.
pub fn remaining_tab_on_move(
    moving: &[bool],
    hidden_in_collapsed: &[bool],
    active: usize,
    prefer_left: bool,
    sorted_order: Option<&[usize]>,
) -> Option<usize> {
    if !moving.get(active).copied().unwrap_or(false) {
        return None;
    }
    let stays: Vec<bool> = moving.iter().map(|&m| !m).collect();
    if let Some(order) = sorted_order {
        return crate::tab_bar_order::replacement_index_in_order(order, &stays, active, prefer_left);
    }
    let shown: Vec<bool> = stays
        .iter()
        .enumerate()
        .map(|(i, &s)| s && !hidden_in_collapsed.get(i).copied().unwrap_or(false))
        .collect();
    crate::tab_bar_order::replacement_index_in_manual(&shown, active, prefer_left)
        .or_else(|| crate::tab_bar_order::replacement_index_in_manual(&stays, active, prefer_left))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a left press on the bar arms (`PSM mouseDragged:`, `PSM:3788-3796`): the window
    /// drag conversion is asked before any cell is looked up, so a press on the empty bar, on a
    /// close button, or on a tab that Lock Layout keeps in place still moves the window on a
    /// drag (Alt, the edge strip, a solitary tab); only a group chip never does.
    #[test]
    fn bar_press_arms_the_window_drag_anywhere() {
        use crate::tab_layout::Hit;
        assert_eq!(press_arm(Hit::Tab(0), true, false), Arm::Tab);
        assert_eq!(press_arm(Hit::Tab(0), false, false), Arm::Window, "a layout lock keeps the tab in place");
        assert_eq!(press_arm(Hit::Close(0), true, false), Arm::Window);
        assert_eq!(press_arm(Hit::Bar, true, false), Arm::Window);
        assert_eq!(press_arm(Hit::Chip(0), true, false), Arm::Chip);
        assert_eq!(press_arm(Hit::Chip(0), false, false), Arm::Chip, "Lock Layout refuses a chip's drop instead");
        assert_eq!(press_arm(Hit::Add, true, true), Arm::AddButton);
        assert_eq!(press_arm(Hit::Add, true, false), Arm::None);
        assert_eq!(press_arm(Hit::Overflow, true, true), Arm::None);
    }

    fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn drag_threshold_follows_iterm2() {
        assert!(began((0.0, 0.0), (6.0, 8.0), 10.0), "distance 10");
        assert!(!began((0.0, 0.0), (6.0, 7.0), 10.0));
        assert!(began((5.0, 5.0), (5.0, 5.0), 0.0));
    }

    #[test]
    fn drop_target_follows_iterm2() {
        assert_eq!(target(Some(2), None, 3, false, true), Target::OwnBar(2));
        // The only tab never drops into its own bar (`PT:7665-7668`).
        assert_eq!(target(Some(0), None, 1, false, true), Target::Nowhere);
        assert_eq!(target(None, Some((7, 1)), 3, false, true), Target::OtherWindow(7, 1));
        assert_eq!(target(None, None, 3, false, true), Target::NewWindow);
        assert_eq!(target(None, None, 3, false, false), Target::Nowhere);
        // A solitary tab torn off moves to a new window.
        assert_eq!(target(None, None, 1, false, true), Target::NewWindow);
        // A pinned tab never tears off (`shouldCreateNewWindowOnDrop:`), but moves between bars.
        assert_eq!(target(None, None, 3, true, true), Target::Nowhere);
        assert_eq!(target(None, Some((7, 0)), 3, true, true), Target::OtherWindow(7, 0));
        assert_eq!(target(Some(1), None, 3, true, true), Target::OwnBar(1));
    }

    #[test]
    fn drag_consumes_release() {
        assert_eq!(after_drag(true, Release::Select(1)), Release::Nothing);
        assert_eq!(after_drag(true, Release::Close(1)), Release::Nothing);
        assert_eq!(after_drag(false, Release::Select(1)), Release::Select(1));
        assert_eq!(after_drag(false, Release::EditTitle(0)), Release::EditTitle(0));
    }

    #[test]
    fn drop_index_follows_iterm2() {
        let row = [r(0.0, 0.0, 100.0, 26.0), r(100.0, 0.0, 100.0, 26.0), r(200.0, 0.0, 100.0, 26.0)];
        assert_eq!(drop_index(&row, 10.0, 5.0, false), 0);
        assert_eq!(drop_index(&row, 60.0, 5.0, false), 1);
        assert_eq!(drop_index(&row, 160.0, 5.0, false), 2);
        assert_eq!(drop_index(&row, 290.0, 5.0, false), 3);
        let column = [r(0.0, 0.0, 150.0, 24.0), r(0.0, 24.0, 150.0, 24.0), r(0.0, 48.0, 150.0, 24.0)];
        assert_eq!(drop_index(&column, 10.0, 30.0, true), 1);
        // A tab not shown (zero-size) never counts as past the pointer.
        let hidden = [r(0.0, 0.0, 100.0, 26.0), r(0.0, 0.0, 0.0, 0.0), r(100.0, 0.0, 100.0, 26.0)];
        assert_eq!(drop_index(&hidden, 60.0, 5.0, false), 2);
        // Unpinned cannot enter the pinned zone.
        assert_eq!(clamp_to_zone(3, 0, &[true, false, false, false]), 1);
        // A pinned tab stops at the last pinned slot.
        assert_eq!(clamp_to_zone(0, 3, &[true, true, false, false]), 1);
        assert_eq!(clamp_to_zone(2, 3, &[false; 4]), 3);
    }

    /// db940e958: a tab drag stays on its bar until the pointer is well away (40 points across a
    /// bar that has another tab), and a release before that drops the tab into the slot it was
    /// tracking, wherever the pointer is. A pinned tab never leaves; a lone tab's drag is not held.
    #[test]
    fn a_tab_drag_stays_on_the_bar_until_well_away() {
        let bar = r(0.0, 0.0, 400.0, 26.0);
        let start = (150.0, 13.0);
        // Horizontal bar, one pixel a point: sloppy up to 40 points above or below the press.
        let ex = |was, can, pinned, now, scale, vertical| exceeded(was, can, pinned, start, now, scale, vertical);
        assert!(!ex(false, true, false, (150.0, 13.0), 1.0, false));
        assert!(!ex(false, true, false, (390.0, 53.0), 1.0, false), "40 points below, any distance along");
        assert!(ex(false, true, false, (150.0, 53.5), 1.0, false));
        assert!(ex(false, true, false, (150.0, -28.0), 1.0, false), "above");
        // A scale of 2: 40 points is 80 pixels.
        assert!(!ex(false, true, false, (150.0, 93.0), 2.0, false));
        assert!(ex(false, true, false, (150.0, 94.0), 2.0, false));
        // A side bar measures sideways, 40 points too.
        assert!(!exceeded(false, true, false, (10.0, 100.0), (50.0, 400.0), 1.0, true));
        assert!(exceeded(false, true, false, (10.0, 100.0), (51.0, 100.0), 1.0, true));
        // Once exceeded it stays: coming back to the bar does not lock the drag again.
        let far = ex(false, true, false, (150.0, 80.0), 1.0, false);
        assert!(far && !locked_to_bar(true, false, far));
        let back = ex(far, true, false, (150.0, 13.0), 1.0, false);
        assert!(back && !locked_to_bar(true, false, back), "back on the bar, still exceeded");
        assert!(locked_to_bar(true, false, false));
        // Nothing to reorder with: never held; the distance for a lone tab's bar is 20.
        assert!(!locked_to_bar(false, false, false));
        assert!(!ex(false, false, false, (150.0, 500.0), 1.0, false));
        assert_eq!((lock_distance(false, true), lock_distance(false, false), lock_distance(true, false)), (40.0, 20.0, 40.0));
        // A pinned tab never tears off or leaves: always held.
        assert!(!ex(false, true, true, (150.0, 2000.0), 1.0, false));
        assert!(locked_to_bar(true, true, false));
        // Off the bar but held: the drop point is the pointer's place along the bar.
        assert_eq!(tracked_point(bar, 120.0, 40.0), (120.0, 25.0));
        assert_eq!(tracked_point(bar, 120.0, -30.0), (120.0, 0.0));
        assert_eq!(tracked_point(bar, 500.0, 10.0), (399.0, 10.0));
        let side = r(0.0, 0.0, 150.0, 300.0);
        assert_eq!(tracked_point(side, 190.0, 120.0), (149.0, 120.0));
        // The slot it was tracking: a release 30 points below the bar at x 160 drops in slot 1.
        let row = [r(0.0, 0.0, 100.0, 26.0), r(100.0, 0.0, 100.0, 26.0), r(200.0, 0.0, 100.0, 26.0)];
        let (x, y) = tracked_point(bar, 160.0, 56.0);
        assert_eq!(drop_index(&row, x, y, false), 2, "past the second tab's center");
        let (x, y) = tracked_point(bar, 60.0, -20.0);
        assert_eq!(drop_index(&row, x, y, false), 1);
        // The zone clamp counts the other pinned tabs: a tab mid-unpin left of the boundary still
        // lands in the bar (the old read of the last pinned index put it one past the end).
        assert_eq!(clamp_to_zone(1, 5, &[true, false, true, false, false]), 5.min(4));
        assert_eq!(clamp_to_zone(1, 0, &[true, false, true, false, false]), 2, "unpinned stays out of the pinned zone");
        assert_eq!(clamp_to_zone(0, 3, &[true, true, true, false]), 2, "pinned stops after the other pinned tabs");
        assert_eq!(clamp_to_zone(0, 0, &[true, false]), 0);
        // A new tab can take the end slot, which a tab already in the bar cannot.
        assert_eq!(clamp_new_to_zone(9, &[false; 3]), 3);
        assert_eq!(clamp_new_to_zone(0, &[true, false, false]), 1, "out of the pinned zone");
        assert_eq!(clamp_new_to_zone(0, &[]), 0);
        assert_eq!(clamp_to_zone(0, 0, &[]), 0);
    }

    #[test]
    fn drop_marker_sits_at_the_slot() {
        let bar = r(0.0, 0.0, 400.0, 26.0);
        let row = [r(0.0, 0.0, 100.0, 26.0), r(100.0, 0.0, 100.0, 26.0), r(0.0, 0.0, 0.0, 0.0)];
        assert_eq!(marker(&row, 1, bar, false), Some(r(99.0, 0.0, 2.0, 26.0)));
        // Past the last tab shown: at its end.
        assert_eq!(marker(&row, 3, bar, false), Some(r(199.0, 0.0, 2.0, 26.0)));
        let side = r(0.0, 0.0, 150.0, 300.0);
        let column = [r(0.0, 0.0, 150.0, 24.0), r(0.0, 24.0, 150.0, 24.0)];
        assert_eq!(marker(&column, 1, side, true), Some(r(0.0, 23.0, 150.0, 2.0)));
        assert_eq!(marker(&[], 0, bar, false), None);
    }

    #[test]
    fn collapsed_drop_joins_like_iterm2() {
        const N: bool = false;
        const H: bool = true;
        // Tabs: a | g1 g2 (collapsed g) | h1 (collapsed h) | b. Chips drawn: g at 100..190,
        // h at 190..280.
        let hidden = [N, H, H, H, N];
        let chips = vec![(r(100.0, 0.0, 90.0, 24.0), "g".to_string(), 1..3, true), (r(190.0, 0.0, 90.0, 24.0), "h".to_string(), 3..4, true), (r(0.0, 0.0, 10.0, 24.0), "x".to_string(), 0..0, false)];
        let p = pills(&chips, &hidden, None);
        assert_eq!(p.len(), 2, "an expanded chip is no pill");
        assert_eq!((p[0].left_pill, p[0].right_pill), (false, true));
        assert_eq!((p[1].left_pill, p[1].right_pill), (true, false));
        // g: its left third joins (a tab is on that side), its right third drops between g
        // and h, at the end of g's run.
        assert_eq!(on_pill(&p[0], 105.0, 5.0, false), OnPill::Join);
        assert_eq!(on_pill(&p[0], 145.0, 5.0, false), OnPill::Join);
        assert_eq!(on_pill(&p[0], 185.0, 5.0, false), OnPill::After);
        // h: its left third is between g and h, at the start of h's run.
        assert_eq!(on_pill(&p[1], 195.0, 5.0, false), OnPill::Before);
        assert_eq!(on_pill(&p[1], 275.0, 5.0, false), OnPill::Join);
        let rects = [r(0.0, 0.0, 100.0, 24.0), r(0.0, 0.0, 0.0, 0.0), r(0.0, 0.0, 0.0, 0.0), r(0.0, 0.0, 0.0, 0.0), r(280.0, 0.0, 100.0, 24.0)];
        assert_eq!(tab_drop(&rects, &p, 145.0, 5.0, false), Drop::Join("g".into()));
        assert_eq!(tab_drop(&rects, &p, 185.0, 5.0, false), Drop::Slot(3));
        assert_eq!(tab_drop(&rects, &p, 195.0, 5.0, false), Drop::Slot(3));
        assert_eq!(tab_drop(&rects, &p, 300.0, 5.0, false), Drop::Slot(4), "off the pills, drop_index");
        // A side bar splits the pill's height.
        let side = Pill { rect: r(0.0, 24.0, 150.0, 24.0), group: "g".into(), run: 0..2, left_pill: true, right_pill: true };
        assert_eq!(on_pill(&side, 5.0, 26.0, true), OnPill::Before);
        assert_eq!(on_pill(&side, 5.0, 36.0, true), OnPill::Join);
        assert_eq!(on_pill(&side, 5.0, 47.0, true), OnPill::After);
        // The dragged tab between two pills is a gap: g's right and h's left neighbor are
        // still pills (a | g1 g2 | dragged | h1 | b).
        let hidden = [N, H, H, N, H, N];
        let chips = vec![(r(100.0, 0.0, 90.0, 24.0), "g".to_string(), 1..3, true), (r(290.0, 0.0, 90.0, 24.0), "h".to_string(), 4..5, true)];
        let p = pills(&chips, &hidden, Some(3));
        assert_eq!((p[0].right_pill, p[1].left_pill), (true, true));
        let p = pills(&chips, &hidden, None);
        assert_eq!((p[0].right_pill, p[1].left_pill), (false, false), "a tab shown between");
        // The dragged tab first in the bar leaves nothing before a pill after it.
        let p = pills(&[(r(0.0, 0.0, 90.0, 24.0), "g".to_string(), 1..2, true)], &[N, H], Some(0));
        assert!(!p[0].left_pill);
    }

    #[test]
    fn background_drop_keeps_group_collapsed() {
        // The press path: the selected tab is recorded, then the press selects the dragged
        // tab (with SelectsTabsOnMouseDown on, the default), then the drop asks.
        let (selected, dragged) = (10u64, 20u64);
        let before_press = Some(selected);
        let selected_now = if crate::tab_layout::press_selects(true, false, 1, false, false, false) { dragged } else { selected };
        assert_eq!(selected_now, dragged, "the press selected the dragged tab");
        let shown = |id: u64| id != 30;
        // A background tab that lands hidden: the tab selected before the press comes back,
        // so the group stays collapsed.
        assert_eq!(keep_collapsed(dragged, true, before_press, before_press, &shown), Some(selected));
        // The dragged tab was the selected one: select it (the group expands).
        assert_eq!(keep_collapsed(dragged, true, Some(dragged), Some(dragged), &shown), None);
        // It did not land hidden (an expanded group): select it.
        assert_eq!(keep_collapsed(dragged, false, before_press, before_press, &shown), None);
        // Nothing valid to restore: select the dropped tab.
        assert_eq!(keep_collapsed(dragged, true, before_press, Some(30), &shown), None, "hidden");
        assert_eq!(keep_collapsed(dragged, true, before_press, None, &shown), None, "gone");
        assert_eq!(keep_collapsed(dragged, true, None, Some(selected), &shown), None, "no press recorded");
        // Another window: its own selection before the drop is restored.
        assert_eq!(keep_collapsed(dragged, true, before_press, Some(40), &shown), Some(40));
    }

    #[test]
    fn collapsed_group_stays_closed_on_move() {
        // Tabs: [0, 1, 2, 3 (in collapsed group G)], active = 2, moving = [1, 2].
        // Next neighbor in direction (right, prefer_left = false) is 3, hidden in collapsed G.
        // Preferring a visible staying tab picks 0, keeping G closed.
        let moving = [false, true, true, false];
        let hidden = [false, false, false, true];
        assert_eq!(remaining_tab_on_move(&moving, &hidden, 2, false, None), Some(0));
        // When only hidden tabs remain (moving = [0, 1, 2]), falls back to 3 so G expands.
        let moving_all_visible = [true, true, true, false];
        assert_eq!(remaining_tab_on_move(&moving_all_visible, &hidden, 2, false, None), Some(3));
        // In a sorted bar (display order [3, 2, 1, 0]), moving [1, 2] with active 2 picks 0 (bar neighbor),
        // skipping collapsed preference since sorted bars show no groups.
        let sorted_order = [3, 2, 1, 0];
        assert_eq!(remaining_tab_on_move(&moving, &hidden, 2, false, Some(&sorted_order)), Some(0));
    }

    #[test]
    fn dragging_a_selected_tab_moves_the_selection() {
        let ids = [10u64, 20, 30, 40, 50];
        let pinned = [false; 5];
        assert!(can_drag_selection(&[20, 40], 40, &ids, &pinned, false, false, false));
        assert!(!can_drag_selection(&[20, 40], 30, &ids, &pinned, false, false, false), "unselected tab drags alone");
        assert!(!can_drag_selection(&[10, 40], 40, &ids, &[true, false, false, false, false], false, false, false), "pinned in selection");
        assert!(!can_drag_selection(&[20, 40], 40, &ids, &pinned, false, true, false), "searching");
        assert!(!can_drag_selection(&[20, 40], 40, &ids, &pinned, false, false, true), "sorted");
        assert!(!can_drag_selection(&[20, 40], 40, &ids, &pinned, true, false, false), "layout locked");

        // Dragging [1, 3] before slot 5 (the end) places them side by side at the end: [0, 2, 4, 1, 3].
        assert_eq!(selection_order(5, &[1, 3], 5), vec![0, 2, 4, 1, 3]);
        // Dragging [1, 3] before slot 0 places them at the front: [1, 3, 0, 2, 4].
        assert_eq!(selection_order(5, &[1, 3], 0), vec![1, 3, 0, 2, 4]);
        // Whole-window selection torn off moves the window instead.
        assert!(dragged_selection_is_whole_bar(5, 5));
        assert!(!dragged_selection_is_whole_bar(2, 5));
    }

    #[test]
    fn group_drag_reorders_like_iterm2() {
        let (g, h) = (Some("g"), Some("h"));
        // a g g b: dragged to the end, to the front, or back where it was.
        let groups = [None, g, g, None];
        assert_eq!(group_order(&groups, "g", 4), vec![0, 3, 1, 2]);
        assert_eq!(group_order(&groups, "g", 0), vec![1, 2, 0, 3]);
        assert_eq!(group_order(&groups, "g", 1), vec![0, 1, 2, 3], "a slot inside its own run");
        assert_eq!(group_order(&groups, "g", 3), vec![0, 1, 2, 3]);
        // Never inside another group: a slot inside h's run goes to the near edge by the
        // middle of h's tabs (100..300, middle 200).
        let groups = [g, h, h, None];
        let rects = [r(0.0, 0.0, 100.0, 24.0), r(100.0, 0.0, 100.0, 24.0), r(200.0, 0.0, 100.0, 24.0), r(300.0, 0.0, 100.0, 24.0)];
        assert_eq!(group_drop_slot(&groups, "g", &rects, 2, 190.0, 5.0, false), 1);
        assert_eq!(group_drop_slot(&groups, "g", &rects, 2, 210.0, 5.0, false), 3);
        assert_eq!(group_drop_slot(&groups, "g", &rects, 3, 310.0, 5.0, false), 3, "after h's run is outside it");
        assert_eq!(group_drop_slot(&groups, "g", &rects, 1, 90.0, 5.0, false), 1, "before h's run is outside it");
        assert_eq!(group_order(&groups, "g", 3), vec![1, 2, 0, 3]);
        // A collapsed run shows no tabs: nothing to split, the slot stays.
        let none = [r(0.0, 0.0, 100.0, 24.0), r(0.0, 0.0, 0.0, 0.0), r(0.0, 0.0, 0.0, 0.0), r(100.0, 0.0, 100.0, 24.0)];
        assert_eq!(group_drop_slot(&groups, "g", &none, 2, 90.0, 5.0, false), 2);
        // Targets: its own bar always, a new window only when allowed, for an unpinned first
        // member of a window with another tab.
        assert_eq!(group_target(Some(2), None, 2, false, true), Target::OwnBar(2));
        assert_eq!(group_target(None, Some((7, 1)), 2, false, true), Target::OtherWindow(7, 1));
        assert_eq!(group_target(None, None, 3, false, true), Target::NewWindow);
        assert_eq!(group_target(None, None, 3, true, true), Target::Nowhere, "a pinned group");
        assert_eq!(group_target(None, None, 3, false, false), Target::Nowhere);
        assert_eq!(group_target(None, None, 1, false, true), Target::Nowhere, "a window's last tab");
    }

    #[test]
    fn dragging_a_group_into_a_group_nests_it() {
        let p = Some("P");
        let g = Some("G");
        // [P, P, G]: dragging G between the two P tabs nests G inside P.
        let groups = [p, p, g];
        let parents = [None, None, None];
        let collapsed = [false; 3];
        let rects = [r(0.0, 0.0, 100.0, 24.0), r(100.0, 0.0, 100.0, 24.0), r(200.0, 0.0, 100.0, 24.0)];
        let (slot, new_parent) = group_drop_slot_nested(&groups, &parents, &collapsed, "G", true, &rects, 1, 90.0, 5.0, false);
        assert_eq!((slot, new_parent), (1, Some("P".into())));
        // Dragging G out past P's run makes it top-level (new_parent = None).
        let (slot, new_parent) = group_drop_slot_nested(&[p, g, p], &[None, p, None], &collapsed, "G", true, &rects, 3, 290.0, 5.0, false);
        assert_eq!((slot, new_parent), (3, None));
    }

    #[test]
    fn a_nested_group_cannot_take_a_group() {
        let p = Some("P");
        let s = Some("S");
        let g = Some("G");
        // [P, S(P), S(P), G]: dragging G into S's interior snaps out of S, landing inside P (before S or after S), never inside S.
        let groups = [p, s, s, g];
        let parents = [None, p, p, None];
        let collapsed = [false; 4];
        let rects = [r(0.0, 0.0, 100.0, 24.0), r(100.0, 0.0, 100.0, 24.0), r(200.0, 0.0, 100.0, 24.0), r(300.0, 0.0, 100.0, 24.0)];
        let (slot, new_parent) = group_drop_slot_nested(&groups, &parents, &collapsed, "G", true, &rects, 2, 180.0, 5.0, false);
        assert_eq!((slot, new_parent), (1, Some("P".into())), "snapped before S, still inside P");
        // A group that itself has sub-groups (can_nest = false) cannot enter any other group.
        let (slot, new_parent) = group_drop_slot_nested(&[p, p, g, s], &[None, None, None, g], &collapsed, "G", false, &rects, 1, 90.0, 5.0, false);
        assert_eq!((slot, new_parent), (0, None));
    }

    #[test]
    fn single_tab_and_group_moves_keep_collapsed_neighbor_closed() {
        // Single active tab at 0 moves out; collapsed neighbor at 1 stays closed by picking tab 2.
        assert_eq!(remaining_tab_on_move(&[true, false, false], &[false, true, false], 0, false, None), Some(2));
        // Whole group [0, 1] with active 1 moves out; collapsed group at 2 stays closed by picking 3.
        assert_eq!(remaining_tab_on_move(&[true, true, false, false], &[false, false, true, false], 1, false, None), Some(3));
        // When only collapsed tabs stay, fallback selects the nearest collapsed tab.
        assert_eq!(remaining_tab_on_move(&[true, false, false], &[false, true, true], 0, false, None), Some(1));
    }
}
