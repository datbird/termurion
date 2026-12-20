//! iTerm2's tab groups and pinned tabs without the app (milestone 13d): the ordering rules
//! that keep pinned tabs in front and a group's members together, a dropped tab's
//! membership, the keyboard moves, group selection, the collapse rules, the group palette
//! and the per-tab group definition. Pure code; the app applies the orders.
//!
//! Citations: `ORD` = `sources/TabGroups/iTermTabGroupOrdering.swift`, `CON` =
//! `sources/TabGroups/iTermTabGroupContiguity.swift`, `PT` =
//! `sources/TerminalView/PseudoTerminal.m`, `TABH` = `sources/TerminalView/PTYTab.h` under
//! `~/gitrepos/iterm2-ref`.
//!
//! An order vector holds each tab's group id (`None` when ungrouped), in tab order.

use crate::palette::{rgb, Rgb};

/// A parent tab group's definition, carried on each tab in its sub-groups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentGroup {
    pub id: String,
    pub name: String,
    pub color: Rgb,
    pub collapsed: bool,
}

/// A tab group's definition. It rides every member tab (`TABH:99-115`); there is no
/// registry, so a window derives its groups from its tabs (`groups_in_window`). The id is a
/// UUID, not window-scoped, so a group keeps it when a tab moves to another window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabGroup {
    pub id: String,
    pub name: String,
    pub color: Rgb,
    pub collapsed: bool,
    pub parent: Option<ParentGroup>,
}

impl TabGroup {
    pub fn parent_id(&self) -> Option<&str> {
        if self.id.is_empty() {
            return None;
        }
        self.parent.as_ref().map(|p| p.id.as_str()).filter(|id| !id.is_empty())
    }

    pub fn top_level_id(&self) -> &str {
        self.parent_id().unwrap_or(self.id.as_str())
    }

    pub fn is_in(&self, group_id: &str) -> bool {
        !group_id.is_empty() && (self.id == group_id || self.parent_id() == Some(group_id))
    }

    pub fn hidden(&self) -> bool {
        !self.id.is_empty() && (self.collapsed || self.parent.as_ref().is_some_and(|p| !p.id.is_empty() && p.collapsed))
    }

    pub fn is_parent(&self, group_id: &str) -> bool {
        !group_id.is_empty() && self.parent_id() == Some(group_id)
    }

    pub fn name_of(&self, group_id: &str) -> Option<&str> {
        if self.is_parent(group_id) {
            self.parent.as_ref().map(|p| p.name.as_str())
        } else if !group_id.is_empty() && self.id == group_id {
            Some(self.name.as_str())
        } else {
            None
        }
    }

    pub fn color_of(&self, group_id: &str) -> Option<Rgb> {
        if self.is_parent(group_id) {
            self.parent.as_ref().map(|p| p.color)
        } else if !group_id.is_empty() && self.id == group_id {
            Some(self.color)
        } else {
            None
        }
    }

    pub fn is_collapsed(&self, group_id: &str) -> bool {
        if self.is_parent(group_id) {
            self.parent.as_ref().is_some_and(|p| p.collapsed)
        } else {
            !group_id.is_empty() && self.id == group_id && self.collapsed
        }
    }

    pub fn set_name(&mut self, group_id: &str, name: String) {
        if self.is_parent(group_id) {
            if let Some(p) = self.parent.as_mut() {
                p.name = name;
            }
        } else if !group_id.is_empty() && self.id == group_id {
            self.name = name;
        }
    }

    pub fn set_color(&mut self, group_id: &str, color: Rgb) {
        if self.is_parent(group_id) {
            if let Some(p) = self.parent.as_mut() {
                p.color = color;
            }
        } else if !group_id.is_empty() && self.id == group_id {
            self.color = color;
        }
    }

    pub fn set_collapsed(&mut self, group_id: &str, collapsed: bool) {
        if self.is_parent(group_id) {
            if let Some(p) = self.parent.as_mut() {
                p.collapsed = collapsed;
            }
        } else if !group_id.is_empty() && self.id == group_id {
            self.collapsed = collapsed;
        }
    }

    pub fn clear_parent(&mut self) {
        self.parent = None;
    }

    pub fn as_parent(&self) -> ParentGroup {
        ParentGroup { id: self.id.clone(), name: self.name.clone(), color: self.color, collapsed: self.collapsed }
    }

    pub fn parent_def(&self, group_id: &str) -> Option<ParentGroup> {
        if self.is_parent(group_id) {
            self.parent.clone()
        } else if !group_id.is_empty() && self.id == group_id {
            Some(self.as_parent())
        } else {
            None
        }
    }
}

/// A new group's id: an upper-case UUID, iTerm2's `[[NSUUID UUID] UUIDString]`.
pub fn fresh_id() -> String {
    uuid::Uuid::new_v4().hyphenated().to_string().to_uppercase()
}

/// `canonicalOrder` (`ORD`). The tab bar's two ordering invariants:
///   1. Pinned tabs form a prefix (pinned-left, unpinned-right).
///   2. A group's members are contiguous.
///
/// When both cannot hold (a group with pinned and unpinned members), the pinned invariant
/// wins: the repair never moves a tab across the pinned boundary, so such a group spans the
/// boundary as at most two runs.
///
/// Stable-partition into the pinned prefix and the unpinned suffix, then within each class
/// independently compact every group into one block anchored at its first member in that
/// class. The result is idempotent. `result[k]` is the input index of the tab that belongs
/// at position k.
pub fn canonical_order(groups: &[Option<&str>], pinned: &[bool]) -> Vec<usize> {
    debug_assert_eq!(groups.len(), pinned.len(), "parallel arrays required");
    let compacted = |indices: Vec<usize>| {
        let mut result = Vec::new();
        let mut placed: Vec<&str> = Vec::new();
        for &i in &indices {
            let Some(gid) = groups[i] else {
                result.push(i);
                continue;
            };
            if placed.contains(&gid) {
                // Already emitted with its group's block.
                continue;
            }
            placed.push(gid);
            result.extend(indices.iter().copied().filter(|&j| groups[j] == Some(gid)));
        }
        result
    };
    let is_pinned = |i: usize| pinned.get(i).copied().unwrap_or(false);
    let mut out = compacted((0..groups.len()).filter(|&i| is_pinned(i)).collect());
    out.extend(compacted((0..groups.len()).filter(|&i| !is_pinned(i)).collect()));
    out
}

/// Nested `canonicalOrder` (`ORD`): every top-level group (its direct tabs and sub-groups) is
/// compacted into one block, and within that block each sub-group is compacted into one run.
pub fn canonical_order_nested(groups: &[Option<&str>], parents: &[Option<&str>], pinned: &[bool]) -> Vec<usize> {
    debug_assert!(groups.len() == pinned.len() && groups.len() == parents.len(), "parallel arrays required");
    let top_level: Vec<Option<&str>> = (0..groups.len()).map(|i| groups[i].filter(|g| !g.is_empty()).map(|g| parents[i].filter(|p| !p.is_empty()).unwrap_or(g))).collect();
    let outer = canonical_order(&top_level, pinned);
    let inner_keys: Vec<Option<&str>> = outer.iter().map(|&i| if parents[i].is_some_and(|p| !p.is_empty()) { groups[i].filter(|g| !g.is_empty()) } else { None }).collect();
    let inner_pinned: Vec<bool> = outer.iter().map(|&i| pinned.get(i).copied().unwrap_or(false)).collect();
    let inner = canonical_order(&inner_keys, &inner_pinned);
    inner.into_iter().map(|k| outer[k]).collect()
}

/// `resolvedGroup(forTabAt:order:)` (`CON`): the group a just-dropped tab belongs to. A drop
/// moves exactly one tab without changing any membership, so just that tab is resolved from
/// where it landed:
///   - strictly between two members of the same group: join that group (how an ungrouped
///     tab is added, or a tab moves between groups);
///   - otherwise (at a group's edge, or not near a group): leave any group, so dragging a
///     member out removes it, including a one-tab group's sole member, whose group dissolves
///     when its last tab is dragged out.
///
/// Only the dragged tab's membership ever changes, so neighbors are never absorbed.
pub fn resolved_group(index: usize, order: &[Option<&str>]) -> Option<String> {
    if index >= order.len() {
        return None;
    }
    let left = if index > 0 { order[index - 1] } else { None };
    let right = order.get(index + 1).copied().flatten();
    // Strictly inside a run of a single group: join it.
    match left {
        Some(l) if Some(l) == right => Some(l.to_string()),
        // At a group's edge or away from any group: not a member.
        _ => None,
    }
}

/// Nested `resolvedGroup(forTabAt:order:parents:)` (`CON`): the deepest group shared by both
/// neighbors' `(parent, group)` paths.
pub fn resolved_group_nested(index: usize, order: &[Option<&str>], parents: &[Option<&str>]) -> Option<String> {
    if index >= order.len() || order.len() != parents.len() {
        return None;
    }
    let path = |i: Option<usize>| -> Vec<&str> {
        let Some(i) = i.filter(|&i| i < order.len()) else { return Vec::new() };
        let Some(gid) = order[i].filter(|g| !g.is_empty()) else { return Vec::new() };
        match parents[i].filter(|p| !p.is_empty()) {
            Some(p) => vec![p, gid],
            None => vec![gid],
        }
    };
    let left = path(index.checked_sub(1));
    let right = path(Some(index + 1));
    let mut shared = None;
    for (l, r) in left.iter().zip(&right) {
        if l != r {
            break;
        }
        shared = Some((*l).to_string());
    }
    shared
}

/// `indexOfNearestTabOutsideGroup` (`ORD`): the nearest VISIBLE tab OUTSIDE `group`, used
/// when collapsing a group that holds the active tab: selection must move out of the group
/// first, so the active tab is never in a collapsed group. A hidden member of some OTHER
/// collapsed group is not a valid landing spot (selecting it would expand that group and
/// yank focus into it), so `collapsed` (parallel to `order`; empty treats every tab as
/// visible) skips such tabs. None when the group is the whole window or every tab outside
/// it is hidden (the collapse is refused).
///
/// A group is usually contiguous, but `canonical_order` leaves a group straddling the pinned
/// boundary as up to two runs, so a valid landing spot can lie between the first and last
/// member. Every index is scanned for the visible non-member nearest any member (distance to
/// the closest member); among equal distances the later tab wins, matching the
/// contiguous-group behavior of landing just after the group's last member.
pub fn nearest_outside(order: &[Option<&str>], collapsed: &[bool], group: &str) -> Option<usize> {
    let members: Vec<usize> = (0..order.len()).filter(|&i| order[i] == Some(group)).collect();
    if members.is_empty() {
        // No such group.
        return None;
    }
    let visible_outside = |i: usize| order[i] != Some(group) && !collapsed.get(i).copied().unwrap_or(false);
    let mut best = None;
    let mut best_distance = usize::MAX;
    for i in (0..order.len()).filter(|&i| visible_outside(i)) {
        let distance = members.iter().map(|&m| m.abs_diff(i)).min().unwrap_or(usize::MAX);
        // Iterating ascending, a later tab with equal distance replaces the earlier one.
        if distance <= best_distance {
            best = Some(i);
            best_distance = distance;
        }
    }
    best
}

/// `tabGroupIsWholeWindow:` (`PT:9720-9723`): every tab of the window is in `group`, so it
/// cannot collapse.
pub fn whole_window(order: &[Option<&str>], group: &str) -> bool {
    !order.is_empty() && order.iter().all(|g| *g == Some(group))
}

/// Nested `nearest_outside`: counts both direct members and sub-group members as in `group`.
pub fn nearest_outside_nested(groups: &[Option<&str>], parents: &[Option<&str>], hidden: &[bool], group: &str) -> Option<usize> {
    let order: Vec<Option<&str>> = groups.iter().zip(parents).map(|(&g, &p)| if g == Some(group) || p == Some(group) { Some(group) } else { g }).collect();
    nearest_outside(&order, hidden, group)
}

/// Nested `whole_window`: true when every tab in the window is in `group` (directly or via a sub-group).
pub fn whole_window_nested(groups: &[Option<&str>], parents: &[Option<&str>], group: &str) -> bool {
    !groups.is_empty() && groups.iter().zip(parents).all(|(&g, &p)| g == Some(group) || p == Some(group))
}

/// One single-tab keyboard move (`SingleTabMove`, `ORD`): the new tab order (a permutation
/// of input indices) plus, when the selected tab's membership changes, its new group id
/// (None = ungrouped). When `changes_membership` is false the caller only reorders; `order`
/// is the identity for a pure membership change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SingleMove {
    pub order: Vec<usize>,
    pub new_group: Option<String>,
    pub changes_membership: bool,
}

/// `singleTabMove` (`ORD`, Move Tab Left/Right): one step of moving a single tab one
/// position in `offset`'s direction (+1 = right, -1 = left), with group membership changing
/// at boundaries so the tab enters or exits a group instead of the whole group moving as a
/// unit. `pinned` is parallel to `order` (empty: nothing is pinned) and only gates the join rule
/// below; reorders ignore it and `canonical_order` enforces the invariants afterward. Rules for
/// the tab at `selected` (group `g`), looking at the neighbor it would cross:
///   - g is set with other members, the neighbor is the same group: swap within the group.
///   - g is set with other members, the neighbor differs or the tab is at the group's edge
///     in the travel direction: leave the group (membership to None, no move).
///   - g is set and the tab is the group's ONLY member: it moves as a one-tab unit, keeping
///     its group. It jumps the adjacent unit (an ungrouped tab, a swap, or a whole group,
///     leaping the block to keep both groups contiguous) or wraps at the end.
///   - g is None, the neighbor is in a group: join that group (no move), unless the group is
///     across the pinned boundary: joining would copy the group's pinned state onto the tab,
///     so nothing happens (f18c79a8a).
///   - g is None, the neighbor is ungrouped: swap.
///   - g is None and there is no neighbor (the tab is at the end): wrap to the far end.
pub fn single_tab_move(order: &[Option<&str>], pinned: &[bool], selected: usize, offset: i32) -> SingleMove {
    let n = order.len();
    debug_assert!(pinned.is_empty() || pinned.len() == n, "parallel arrays required");
    let is_pinned = |i: usize| pinned.get(i).copied().unwrap_or(false);
    let identity: Vec<usize> = (0..n).collect();
    let moved = |order: Vec<usize>| SingleMove { order, new_group: None, changes_membership: false };
    if n < 2 || selected >= n || offset == 0 {
        return moved(identity);
    }
    let s = selected;
    let forward = offset > 0;
    let neighbor = if forward { s.checked_add(1).filter(|&x| x < n) } else { s.checked_sub(1) };
    let g = order[s].filter(|g| !g.is_empty());
    let sole_member = g.is_some() && order.iter().filter(|x| **x == g).count() == 1;

    // Wrap an end tab (any kind) to the opposite end, keeping its membership.
    let wrapped = || {
        let mut o = identity.clone();
        o.remove(s);
        o.insert(if forward { 0 } else { n - 1 }, s);
        moved(o)
    };

    if g.is_some() && !sole_member {
        if let Some(nb) = neighbor.filter(|&nb| order[nb] == g) {
            // Move within the group.
            let mut o = identity;
            o.swap(s, nb);
            return moved(o);
        }
        // At the group's edge in the travel direction: leave the group in place.
        return SingleMove { order: identity, new_group: None, changes_membership: true };
    }

    let Some(nb) = neighbor else {
        return wrapped();
    };
    let ng = order[nb].filter(|g| !g.is_empty());

    if sole_member {
        // A one-tab group moves as a unit, keeping its group. Span the adjacent unit (a
        // whole group's run, or a single ungrouped tab), then place the tab past it.
        let mut o = identity;
        o.remove(s);
        match ng {
            Some(ng) if forward => {
                let mut e = nb;
                while e < n && order[e] == Some(ng) {
                    e += 1;
                }
                // Just past the group's last member.
                o.insert(e - 1, s);
            }
            Some(ng) => {
                let mut b = nb as isize;
                while b >= 0 && order[b as usize] == Some(ng) {
                    b -= 1;
                }
                // Just before the group's first member.
                o.insert((b + 1) as usize, s);
            }
            // Swap with the lone neighbor.
            None => o.insert(nb, s),
        }
        return moved(o);
    }

    // An ungrouped tab.
    if let Some(ng) = ng {
        if is_pinned(s) != is_pinned(nb) {
            // The group is across the pinned boundary. Joining it would change this tab's pinned
            // state (a group's members share one), so it stays put, as a plain reorder across the
            // boundary is held in its own zone.
            return moved(identity);
        }
        // Crossing into a group: join it, in place.
        return SingleMove { order: identity, new_group: Some(ng.to_string()), changes_membership: true };
    }
    // Both ungrouped: a plain swap.
    let mut o = identity;
    o.swap(s, nb);
    moved(o)
}

/// Nested `singleTabMove` (`ORD`): one step inside a top-level group's run, where sub-groups
/// jump as units and a sub-group tab leaves for its parent at the sub-group's edge. Returns None
/// when top-level `single_tab_move` should handle the step.
pub fn nested_single_tab_move(groups: &[Option<&str>], parents: &[Option<&str>], selected: usize, offset: i32) -> Option<SingleMove> {
    let n = groups.len();
    if parents.len() != n || n < 2 || selected >= n || offset == 0 {
        return None;
    }
    let dir: isize = if offset > 0 { 1 } else { -1 };
    let neighbor = selected as isize + dir;
    let identity: Vec<usize> = (0..n).collect();
    let top_level = |i: usize| groups[i].filter(|g| !g.is_empty()).map(|g| parents[i].filter(|p| !p.is_empty()).unwrap_or(g));
    let subgroup = |i: usize| if parents[i].is_some_and(|p| !p.is_empty()) { groups[i].filter(|g| !g.is_empty()) } else { None };
    let top = top_level(selected)?;
    if neighbor < 0 || neighbor >= n as isize || top_level(neighbor as usize) != Some(top) {
        if subgroup(selected).is_some() {
            return Some(SingleMove { order: identity, new_group: Some(top.to_string()), changes_membership: true });
        }
        return None;
    }
    let nb = neighbor as usize;
    if let Some(mine) = subgroup(selected) {
        if subgroup(nb) == Some(mine) {
            let mut order = identity;
            order.swap(selected, nb);
            return Some(SingleMove { order, new_group: None, changes_membership: false });
        }
        return Some(SingleMove { order: identity, new_group: Some(top.to_string()), changes_membership: true });
    }
    let theirs = subgroup(nb)?;
    let mut end = neighbor;
    while end + dir >= 0 && end + dir < n as isize && subgroup((end + dir) as usize) == Some(theirs) {
        end += dir;
    }
    let mut order = identity;
    order.remove(selected);
    order.insert(end as usize, selected);
    Some(SingleMove { order, new_group: None, changes_membership: false })
}

/// `selectTabGroupByOffset:` (`PT:2926-2950`): the tab Select Next (offset > 0) or Previous
/// (offset < 0) Tab Group selects. When the selected tab is in a group, the step skips over
/// the other members of that group (they are contiguous, so stepping until leaving the group
/// lands on the first tab outside it); an ungrouped tab behaves like Next/Previous Tab.
/// Wraps. None with fewer than 2 tabs.
pub fn select_by_offset(order: &[Option<&str>], selected: usize, offset: i32) -> Option<usize> {
    let count = order.len() as i64;
    if count < 2 || selected >= order.len() {
        return None;
    }
    let sel = selected as i64;
    let step = |t: i64| (t + offset as i64).rem_euclid(count);
    let mut target = step(sel);
    if let Some(gid) = order[selected] {
        while target != sel && order[target as usize] == Some(gid) {
            target = step(target);
        }
    }
    Some(target as usize)
}

/// Nested `selectTabGroupByOffset:`: steps over the whole top-level group (sub-groups included).
pub fn select_by_offset_nested(groups: &[Option<&str>], parents: &[Option<&str>], selected: usize, offset: i32) -> Option<usize> {
    let top: Vec<Option<&str>> = groups.iter().zip(parents).map(|(&g, &p)| g.filter(|s| !s.is_empty()).map(|s| p.filter(|q| !q.is_empty()).unwrap_or(s))).collect();
    select_by_offset(&top, selected, offset)
}

/// `normalizeTabGroupCollapsedState` (`PT:9690-9713`): each group forced to one collapsed
/// state honoring "the active tab is never in a collapsed group" (`PT:9667-9672`). A group
/// is collapsed only when every member is collapsed and it does not hold the active tab;
/// otherwise it is fully expanded. An ungrouped tab keeps its flag.
pub fn normalized_collapsed(order: &[Option<&str>], collapsed: &[bool], active: usize) -> Vec<bool> {
    let is = |i: usize| collapsed.get(i).copied().unwrap_or(false);
    (0..order.len())
        .map(|i| match order[i] {
            Some(gid) if !gid.is_empty() => {
                let members = || (0..order.len()).filter(|&j| order[j] == Some(gid));
                members().all(is) && order.get(active).copied().flatten() != Some(gid)
            }
            _ => is(i),
        })
        .collect()
}

/// Normalizes every group (both own and parent groups) on `groups` so each group has one
/// collapsed state and never hides the `active` tab (`PT normalizeTabGroupCollapsedState`).
pub fn normalize_tab_groups(groups: &mut [Option<TabGroup>], active: usize) {
    let mut ids: Vec<String> = Vec::new();
    for g in groups.iter().flatten() {
        if let Some(p) = g.parent_id()
            && !ids.iter().any(|id| id == p) {
                ids.push(p.to_string());
            }
        if !g.id.is_empty() && !ids.iter().any(|id| id == &g.id) {
            ids.push(g.id.clone());
        }
    }
    for gid in ids {
        let mut all_collapsed = true;
        let mut active_in = false;
        for (i, g) in groups.iter().enumerate() {
            if let Some(g) = g.as_ref().filter(|g| g.is_in(&gid)) {
                if !g.is_collapsed(&gid) {
                    all_collapsed = false;
                }
                if i == active {
                    active_in = true;
                }
            }
        }
        let collapsed = all_collapsed && !active_in;
        for g in groups.iter_mut().flatten() {
            if g.is_in(&gid) {
                g.set_collapsed(&gid, collapsed);
            }
        }
    }
}

/// Why `group_id` cannot become a sub-group of `parent_id` (`iTermTabGroupNesting.Refusal`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NestingRefusal {
    NoSuchGroup,
    NoSuchParent,
    SameGroup,
    ParentIsSubgroup,
    GroupHasSubgroups,
}

impl NestingRefusal {
    pub fn reason(self) -> &'static str {
        match self {
            NestingRefusal::NoSuchGroup => "No such tab group in this window",
            NestingRefusal::NoSuchParent => "No such parent tab group in this window",
            NestingRefusal::SameGroup => "A tab group can't be nested in itself",
            NestingRefusal::ParentIsSubgroup => "The parent tab group is itself a sub-group; tab groups nest only one level deep",
            NestingRefusal::GroupHasSubgroups => "The tab group has sub-groups of its own; tab groups nest only one level deep",
        }
    }
}

/// `iTermTabGroupNesting.refusal`: why `group_id` cannot nest in `parent_id` (None: allowed).
pub fn nesting_refusal(group_id: &str, parent_id: Option<&str>, groups: &[Option<&str>], parents: &[Option<&str>]) -> Option<NestingRefusal> {
    debug_assert_eq!(groups.len(), parents.len(), "parallel arrays required");
    let present = |id: &str| (0..groups.len()).any(|i| groups[i] == Some(id) || parents[i] == Some(id));
    if !present(group_id) {
        return Some(NestingRefusal::NoSuchGroup);
    }
    let parent_id = parent_id.filter(|p| !p.is_empty())?;
    if parent_id == group_id {
        return Some(NestingRefusal::SameGroup);
    }
    if !present(parent_id) {
        return Some(NestingRefusal::NoSuchParent);
    }
    if (0..groups.len()).any(|i| groups[i] == Some(parent_id) && parents[i].is_some_and(|p| !p.is_empty())) {
        return Some(NestingRefusal::ParentIsSubgroup);
    }
    if (0..groups.len()).any(|i| groups[i].is_some_and(|g| !g.is_empty()) && parents[i] == Some(group_id)) {
        return Some(NestingRefusal::GroupHasSubgroups);
    }
    None
}

/// `iTermTabGroupNesting.order`: tab index permutation moving `group_id` under `parent_id`
/// (past the end of `parent_id`'s run) or top-level just after its old parent.
pub fn nesting_order(group_id: &str, parent_id: Option<&str>, groups: &[Option<&str>], parents: &[Option<&str>]) -> Vec<usize> {
    debug_assert_eq!(groups.len(), parents.len(), "parallel arrays required");
    let identity: Vec<usize> = (0..groups.len()).collect();
    let moving: Vec<usize> = identity.iter().copied().filter(|&i| groups[i] == Some(group_id)).collect();
    let Some(&first) = moving.first() else { return identity };
    let Some(run_id) = parent_id.filter(|p| !p.is_empty()).or(parents[first].filter(|p| !p.is_empty())) else { return identity };
    let rest: Vec<usize> = identity.into_iter().filter(|&i| groups[i] != Some(group_id)).collect();
    let Some(anchor) = rest.iter().rposition(|&i| groups[i] == Some(run_id) || parents[i] == Some(run_id)) else { return (0..groups.len()).collect() };
    let mut result = rest;
    result.splice(anchor + 1..anchor + 1, moving);
    result
}

/// One step of repairing nesting deeper than one level (`iTermTabGroupNestingRepair`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestingRepair {
    pub group_id: String,
    pub new_parent_id: Option<String>,
}

/// Groups that have a parent and are themselves a parent, or are nested in themselves, once each
/// in tab order (`iTermTabGroupNesting.groupsViolatingNestingDepth`).
pub fn groups_violating_nesting_depth(groups: &[Option<&str>], parents: &[Option<&str>]) -> Vec<String> {
    debug_assert_eq!(groups.len(), parents.len(), "parallel arrays required");
    let parent_set: std::collections::HashSet<&str> = parents.iter().flatten().copied().filter(|p| !p.is_empty()).collect();
    let mut result: Vec<String> = Vec::new();
    for (&gid, &pid) in groups.iter().zip(parents) {
        let (Some(gid), Some(pid)) = (gid.filter(|g| !g.is_empty()), pid.filter(|p| !p.is_empty())) else { continue };
        if result.iter().any(|x| x == gid) {
            continue;
        }
        if pid == gid || parent_set.contains(gid) {
            result.push(gid.to_string());
        }
    }
    result
}

/// Ordered repairs restoring 1-level nesting while keeping parents without direct tabs alive
/// (`iTermTabGroupNesting.nestingDepthRepairs`).
pub fn nesting_depth_repairs(groups: &[Option<&str>], parents: &[Option<&str>]) -> Vec<NestingRepair> {
    debug_assert_eq!(groups.len(), parents.len(), "parallel arrays required");
    let mut cur_parents: Vec<Option<String>> = parents.iter().map(|p| p.filter(|s| !s.is_empty()).map(str::to_string)).collect();
    let mut result = Vec::new();
    let mut push_move = |cur: &mut Vec<Option<String>>, group_id: String, new_parent: Option<String>| {
        for (i, g) in groups.iter().enumerate() {
            if *g == Some(group_id.as_str()) {
                cur[i] = new_parent.clone();
            }
        }
        result.push(NestingRepair { group_id, new_parent_id: new_parent });
    };
    for _ in 0..=(2 * groups.len()) {
        let p_refs: Vec<Option<&str>> = cur_parents.iter().map(|p| p.as_deref()).collect();
        let violators = groups_violating_nesting_depth(groups, &p_refs);
        let Some(violator) = violators.into_iter().next() else { break };
        let Some(i) = groups.iter().position(|&g| g == Some(violator.as_str())) else { break };
        let Some(parent_id) = cur_parents[i].clone() else { break };
        let parent_outlives = (0..groups.len()).any(|k| {
            groups[k] == Some(parent_id.as_str())
                || (cur_parents[k].as_deref() == Some(parent_id.as_str()) && groups[k] != Some(violator.as_str()))
        });
        if parent_id == violator || parent_outlives {
            push_move(&mut cur_parents, violator, None);
            continue;
        }
        let mut children: Vec<String> = Vec::new();
        for j in 0..groups.len() {
            if cur_parents[j].as_deref() == Some(violator.as_str())
                && let Some(child) = groups[j].filter(|c| !c.is_empty() && *c != violator.as_str())
                && !children.iter().any(|x| x == child)
            {
                children.push(child.to_string());
            }
        }
        for child in children {
            push_move(&mut cur_parents, child, Some(parent_id.clone()));
        }
    }
    result
}

/// The new group prompt's title (`PT:8958`).
pub const NEW_GROUP_TITLE: &str = "New Tab Group";
/// The new sub-group prompt's title (`PT`).
pub const NEW_SUBGROUP_TITLE: &str = "New Tab Sub-group";
/// The rename prompt's title (`PT:9747`).
pub const RENAME_GROUP_TITLE: &str = "Rename Tab Group";
/// Both prompts' text (`PT:8996`).
pub const GROUP_PROMPT: &str = "Enter a name for this tab group.";
/// A new group's name when the tab has no label (`PT:8957`).
pub const DEFAULT_GROUP_NAME: &str = "Group";
/// An empty group name in a menu of groups (`PT:8912`).
pub const UNTITLED: &str = "Untitled";

/// The name a new group's prompt starts with (`PT addTab:toNewGroupWithDefaultName:`,
/// `PT:8953-8967`, `PT:8993-9004`): the tab's label, "Group" when it is empty, trimmed of
/// white space and line breaks (a label ends in a line break).
pub fn default_name(label: &str) -> String {
    let name = if label.is_empty() { DEFAULT_GROUP_NAME } else { label };
    name.trim().to_string()
}

/// Which tabs a group menu's close command closes (`PT closeTabGroup:`,
/// `closeTabsOutsideGroup:`, `closeTabsRightOfGroup:`, `PT:9845-9888`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseTabs {
    /// Close Group: every member, pinned ones too.
    Group,
    /// Close Other Tabs: every tab outside the group but the pinned ones.
    Outside,
    /// Close Tabs to the Right (Below on a side bar): every tab after the group's last
    /// member but the pinned ones.
    Right,
    /// A tab's menu, Close Other Tabs: every other tab but the pinned ones
    /// (`PT closeOtherTabs:`).
    Others,
    /// A tab's menu, Close Tabs to the Right (Below on a side bar): every tab after it but the
    /// pinned ones (`PT closeTabsToTheRight:`).
    RightOfTab,
    /// A selected tab's menu, Close N Tabs (`PT closeSelectedTabs:`).
    Selected,
}

impl CloseTabs {
    /// Whether the question is asked even when no tab would ask closed alone: the group commands
    /// always ask, a tab's own commands only follow Prompt Before Closing (`alwaysConfirm:`).
    pub fn always_asks(self) -> bool {
        matches!(self, CloseTabs::Group | CloseTabs::Outside | CloseTabs::Right)
    }
}

/// The heading of the one question those commands ask (`PT:9906`).
pub const CLOSE_TABS_HEADING: &str = "Close Tabs";

/// That question's buttons (`PT:9902`) and identifier, a persistent warning, never remembered
/// (`PT:9904-9905`).
pub const CLOSE_TABS_BUTTONS: [&str; 2] = ["Close", "Cancel"];
pub const CLOSE_TABS_ID: &str = "NoSyncCloseTabGroup";

/// The question the group close commands ask once for `count` tabs (`PT closeTabs:`,
/// `PT:9890-9917`): "<question> (N tabs)".
pub fn close_question(what: CloseTabs, vertical: bool, count: usize) -> String {
    let question = match what {
        CloseTabs::Group => "Close this tab group?",
        CloseTabs::Outside => "Close all tabs outside this group?",
        CloseTabs::Right if vertical => "Close all tabs below this group?",
        CloseTabs::Right => "Close all tabs to the right of this group?",
        CloseTabs::Others => crate::close_rules::CLOSE_OTHERS_QUESTION,
        CloseTabs::RightOfTab => crate::close_rules::close_right_question(vertical),
        CloseTabs::Selected => "Close the selected tabs?",
    };
    format!("{question} ({count} tabs)")
}

/// A duplicated group's name (`PT duplicateTabGroup:`, `PT:9808-9809`): "<name> copy".
pub fn copy_name(name: &str) -> String {
    format!("{name} copy")
}

/// `nextTabGroupColor`'s palette (`PT:9149-9166`): system blue, green, orange, purple and
/// red, #50afbc, and system pink.
pub const PALETTE: [Rgb; 7] = [
    rgb(0, 122, 255),
    rgb(52, 199, 89),
    rgb(255, 149, 0),
    rgb(175, 82, 222),
    rgb(255, 59, 48),
    rgb(0x50, 0xaf, 0xbc),
    rgb(255, 45, 85),
];

/// `didChangePinnedState` (`PTS:400-416`): where the tab at `index` moves when its pin
/// changes, keeping pinned tabs in front: one past the last pinned tab other than itself. The
/// target is an index after the tab is taken out (`moveTabAtIndex:toIndex:`), so a tab left of
/// that boundary, as an unpinned one is mid-unpin, lands at the boundary itself: one past it
/// would be past the end (b754d09e6).
pub fn pin_target(pinned: &[bool], index: usize) -> usize {
    match pinned.iter().enumerate().filter(|&(i, p)| *p && i != index).map(|(i, _)| i).next_back() {
        None => 0,
        Some(last) if index < last => last,
        Some(last) => last + 1,
    }
}

/// `togglePinTab` (`PTS:355-397`) applied to an order: the tabs `members` (input indices, in
/// tab order) take the pin state `pin`. Each one whose state changes moves as
/// `didChangePinnedState` moves it (`PTS:400-416`): taken out and put back at `pin_target`
/// (`PT moveTabAtIndex:toIndex:`), and the order settles after each move (`PT tabsDidReorder`,
/// `canonical_order`). A group so moves member by member, as a lone tab does. `result[k]` is
/// the input index of the tab that belongs at position k.
pub fn apply_pin(groups: &[Option<&str>], pinned: &[bool], members: &[usize], pin: bool) -> Vec<usize> {
    let mut flags = pinned.to_vec();
    let mut order: Vec<usize> = (0..groups.len()).collect();
    // Each member moves to the boundary as it toggles: pinned left to right and unpinned right
    // to left lands every member next to the one before, so a group keeps its order.
    let walk: Vec<usize> = if pin { members.to_vec() } else { members.iter().rev().copied().collect() };
    for &m in &walk {
        if flags.get(m).is_none_or(|p| *p == pin) {
            continue;
        }
        flags[m] = pin;
        let Some(at) = order.iter().position(|&i| i == m) else { continue };
        let now: Vec<bool> = order.iter().map(|&i| flags[i]).collect();
        let to = pin_target(&now, at).min(order.len() - 1);
        order.remove(at);
        order.insert(to, m);
        let g: Vec<Option<&str>> = order.iter().map(|&i| groups[i]).collect();
        let p: Vec<bool> = order.iter().map(|&i| flags[i]).collect();
        order = canonical_order(&g, &p).into_iter().map(|k| order[k]).collect();
    }
    order
}

/// `nextTabGroupColor` (`PT:9149-9166`): a new group's color, cycling the palette by the
/// number of groups already in the window so consecutive groups look distinct.
pub fn next_color(groups_in_window: usize) -> Rgb {
    PALETTE[groups_in_window % PALETTE.len()]
}

/// `iTermTabGroupColorChooser` (`b3010f0d4`): picks the first palette color not in `in_use` and
/// not equal to `parent_color`; when every palette entry is taken, cycles by `group_count` and
/// skips `parent_color` if it collides.
pub fn choose_color(in_use: &[Rgb], parent_color: Option<Rgb>, group_count: usize) -> Rgb {
    let approx = |a: Rgb, b: Rgb| a.r.abs_diff(b.r) <= 2 && a.g.abs_diff(b.g) <= 2 && a.b.abs_diff(b.b) <= 2;
    let palette_idx = |c: Rgb| PALETTE.iter().position(|&p| approx(p, c));
    let used: std::collections::HashSet<usize> = in_use.iter().filter_map(|&c| palette_idx(c)).collect();
    let parent_idx = parent_color.and_then(palette_idx);
    if let Some(free) = (0..PALETTE.len()).find(|i| !used.contains(i) && Some(*i) != parent_idx) {
        return PALETTE[free];
    }
    let cycled = group_count % PALETTE.len();
    if Some(cycled) == parent_idx && PALETTE.len() > 1 {
        return PALETTE[(cycled + 1) % PALETTE.len()];
    }
    PALETTE[cycled]
}

/// `tabGroupsInWindow` (`PT:9024-9041`): the distinct groups of a window's tabs, in order of
/// first appearance, listing each parent group before its sub-groups (even when a parent has no
/// direct members). A tab with an empty id belongs to no group.
pub fn groups_in_window<'a>(tabs: impl Iterator<Item = Option<&'a TabGroup>>) -> Vec<TabGroup> {
    let mut out: Vec<TabGroup> = Vec::new();
    for g in tabs.flatten() {
        if g.id.is_empty() {
            continue;
        }
        if let Some(p) = g.parent.as_ref().filter(|p| !p.id.is_empty())
            && !out.iter().any(|o| o.id == p.id)
        {
            out.push(TabGroup { id: p.id.clone(), name: p.name.clone(), color: p.color, collapsed: p.collapsed, parent: None });
        }
        if !out.iter().any(|o| o.id == g.id) {
            out.push(g.clone());
        }
    }
    out
}

/// `reconcileTabGroupDefinitionForTab:` (`PT:9381-9409`): make `tab`'s carried group
/// definition match the group it now belongs to, copying from any other member (`others`:
/// the window's other tabs' groups and pinned flags, checking both own and parent groups). A
/// tab in no group keeps none. A tab that is the sole member of its id keeps what it has.
pub fn reconcile(tab: &mut Option<TabGroup>, pinned: &mut bool, others: &[(Option<&TabGroup>, bool)]) {
    let Some(g) = tab.as_mut() else {
        return;
    };
    if g.id.is_empty() {
        *tab = None;
        return;
    }
    if let Some((m, member_pinned)) = others.iter().find_map(|(o, p)| o.filter(|o| o.is_in(&g.id)).map(|o| (o, *p))) {
        if m.id == g.id {
            g.name = m.name.clone();
            g.color = m.color;
            g.collapsed = m.collapsed;
            g.parent = m.parent.clone();
        } else if let Some(par) = m.parent.as_ref().filter(|par| par.id == g.id) {
            g.name = par.name.clone();
            g.color = par.color;
            g.collapsed = par.collapsed;
            g.parent = None;
        }
        *pinned = member_pinned;
    } else if let Some(par) = g.parent.as_ref()
        && let Some(pdef) = others.iter().find_map(|(o, _)| o.and_then(|o| o.parent_def(&par.id)))
    {
        g.parent = Some(pdef);
    }
}

/// A tab carrying `current` joins the group `id` (None: leaves any group), with its pinned
/// state `pinned`, among the window's other tabs `others`: it starts from its own definition
/// when it already carries that id (or from its carried parent definition when promoted from a
/// lone sub-group to its parent), else from a blank one, then `reconcile`s.
pub fn join(current: Option<&TabGroup>, id: Option<String>, pinned: bool, others: &[(Option<&TabGroup>, bool)]) -> (Option<TabGroup>, bool) {
    let mut group = id.map(|id| match current.filter(|g| g.id == id) {
        Some(g) => g.clone(),
        None => match current.and_then(|g| g.parent_def(&id)) {
            Some(par) => TabGroup { id: par.id, name: par.name, color: par.color, collapsed: par.collapsed, parent: None },
            None => TabGroup { id, name: String::new(), color: PALETTE[0], collapsed: false, parent: None },
        },
    });
    let mut pinned = pinned;
    reconcile(&mut group, &mut pinned, others);
    (group, pinned)
}

/// `groupIDToInheritForNewTabAtIndex:` (`PT:14377-14390`): the group a new tab that landed at
/// `landed` joins: the selected tab's (at `selected`, in `group`) when it landed right after
/// it, so it extends that group's run; else none.
pub fn inherited_group(selected: usize, group: Option<&str>, landed: usize) -> Option<String> {
    group.filter(|g| !g.is_empty() && landed == selected + 1).map(str::to_string)
}

/// The range of tab ids from `anchor` through `target` inclusive in `bar_order` (only tabs
/// drawn in the bar: collapsed and overflowed tabs are excluded). Empty if either tab is absent.
pub fn multi_selection_range(bar_order: &[u64], anchor: u64, target: u64) -> Vec<u64> {
    let Some(a) = bar_order.iter().position(|&id| id == anchor) else { return Vec::new() };
    let Some(t) = bar_order.iter().position(|&id| id == target) else { return Vec::new() };
    let (first, last) = if a <= t { (a, t) } else { (t, a) };
    bar_order[first..=last].to_vec()
}

/// Shift-click selection update (`PSMTabBarControl extendTabMultiSelectionToCell:`): keeps
/// `current_anchor` when it is still drawn in `bar_order`, else anchors at `active`. When fewer
/// than two tabs fall in the range (e.g. Shift-clicking the active tab or anchor), returns an
/// empty selection and clears the anchor.
pub fn multi_selection_step(bar_order: &[u64], current_anchor: Option<u64>, active: Option<u64>, target: u64) -> (Vec<u64>, Option<u64>) {
    let anchor = current_anchor
        .filter(|a| bar_order.contains(a))
        .or_else(|| active.filter(|a| bar_order.contains(a)));
    let range = anchor.map(|a| multi_selection_range(bar_order, a, target)).unwrap_or_default();
    if range.len() < 2 {
        (Vec::new(), None)
    } else {
        (range, anchor)
    }
}

/// Filters `selected` to tabs currently drawn in `bar_order`, preserving bar order. Empty unless
/// at least two tabs remain (`PSMTabBarControl multiSelectedTabViewItems`).
pub fn multi_selected_in_bar(bar_order: &[u64], selected: &[u64]) -> Vec<u64> {
    if selected.len() < 2 {
        return Vec::new();
    }
    let visible: Vec<u64> = bar_order.iter().copied().filter(|id| selected.contains(id)).collect();
    if visible.len() < 2 { Vec::new() } else { visible }
}

/// Computes the tab order after `joining` (input indices in bar order) join `group_id`
/// (with optional `target_parent`) and pin state `group_pinned`. Pinning walks left-to-right and
/// unpinning walks right-to-left so tabs crossing the pinned boundary stay in their original
/// relative order before `canonical_order_nested` compacts groups.
pub fn multi_join_order(
    groups: &[Option<&str>],
    parents: &[Option<&str>],
    pinned: &[bool],
    joining: &[usize],
    group_id: &str,
    target_parent: Option<&str>,
    group_pinned: bool,
) -> Vec<usize> {
    let n = groups.len();
    debug_assert!(parents.len() == n && pinned.len() == n, "parallel arrays required");
    let mut flags = pinned.to_vec();
    let mut cur_groups = groups.to_vec();
    let mut cur_parents = parents.to_vec();
    let mut order: Vec<usize> = (0..n).collect();
    let walk: Vec<usize> = if group_pinned { joining.to_vec() } else { joining.iter().rev().copied().collect() };
    for m in walk {
        if m >= n || cur_groups[m] == Some(group_id) {
            continue;
        }
        cur_groups[m] = Some(group_id);
        cur_parents[m] = target_parent;
        if flags[m] != group_pinned {
            flags[m] = group_pinned;
            if let Some(at) = order.iter().position(|&i| i == m) {
                let now: Vec<bool> = order.iter().map(|&i| flags[i]).collect();
                let to = pin_target(&now, at).min(order.len().saturating_sub(1));
                order.remove(at);
                order.insert(to, m);
            }
        }
    }
    let g: Vec<Option<&str>> = order.iter().map(|&i| cur_groups[i]).collect();
    let p: Vec<Option<&str>> = order.iter().map(|&i| cur_parents[i]).collect();
    let f: Vec<bool> = order.iter().map(|&i| flags[i]).collect();
    canonical_order_nested(&g, &p, &f).into_iter().map(|k| order[k]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Option<&str> = Some("a");
    const B: Option<&str> = Some("b");
    const N: Option<&str> = None;

    fn apply<'a>(groups: &[Option<&'a str>], pinned: &[bool], order: &[usize]) -> (Vec<Option<&'a str>>, Vec<bool>) {
        (order.iter().map(|&i| groups[i]).collect(), order.iter().map(|&i| pinned[i]).collect())
    }

    fn identity(n: usize) -> Vec<usize> {
        (0..n).collect()
    }

    fn group(id: &str, name: &str) -> TabGroup {
        TabGroup { id: id.into(), name: name.into(), color: PALETTE[0], collapsed: false, parent: None }
    }

    #[test]
    fn canonical_order_follows_iterm2() {
        let cases: [(&[Option<&str>], &[bool], &[usize]); 3] = [
            (&[A, N, A, B, N, B], &[false; 6], &[0, 2, 1, 3, 5, 4]),
            (&[A, N, A, B, N, B], &[false, true, false, false, false, false], &[1, 0, 2, 3, 5, 4]),
            // A group straddling the pinned boundary keeps two runs.
            (&[A, A, N], &[true, false, false], &[0, 1, 2]),
        ];
        for (groups, pinned, want) in cases {
            let got = canonical_order(groups, pinned);
            assert_eq!(got, want, "{groups:?} {pinned:?}");
            let (g2, p2) = apply(groups, pinned, &got);
            assert_eq!(canonical_order(&g2, &p2), identity(groups.len()), "idempotent for {groups:?} {pinned:?}");
        }
        assert_eq!(canonical_order(&[], &[]), Vec::<usize>::new());
    }

    #[test]
    fn drop_membership_follows_iterm2() {
        assert_eq!(resolved_group(1, &[A, N, A]), Some("a".into()));
        assert_eq!(resolved_group(0, &[A, A]), None, "at the edge");
        assert_eq!(resolved_group(2, &[A, A, N]), None);
        assert_eq!(resolved_group(1, &[A, N, B]), None, "neighbors differ");
        assert_eq!(resolved_group(1, &[A, B, A]), Some("a".into()), "a tab dropped inside another group's run moves to it (`CON`)");
        assert_eq!(resolved_group(5, &[A, N, A]), None, "out of range");
        assert_eq!(resolved_group(0, &[A]), None, "a one-tab group's member dragged out dissolves it");
    }

    #[test]
    fn nearest_outside_follows_iterm2() {
        assert_eq!(nearest_outside(&[N, A, A, N], &[], "a"), Some(3), "a tie at distance 1: the later wins");
        assert_eq!(nearest_outside(&[N, A, A], &[], "a"), Some(0));
        assert_eq!(nearest_outside(&[A, A], &[], "a"), None);
        assert_eq!(nearest_outside(&[B, A, N], &[true, false, false], "a"), Some(2), "a hidden member of another collapsed group is skipped");
        assert_eq!(nearest_outside(&[B, A], &[true, false], "a"), None);
        assert_eq!(nearest_outside(&[N], &[], "z"), None);
        assert!(whole_window(&[A, A], "a"));
        assert!(!whole_window(&[A, N], "a"));
    }

    #[test]
    fn single_tab_move_follows_iterm2() {
        let o = [N, A, A, N];
        let mv = |order: Vec<usize>, new_group: Option<&str>, changes: bool| SingleMove { order, new_group: new_group.map(str::to_string), changes_membership: changes };
        assert_eq!(single_tab_move(&o, &[], 1, -1), mv(identity(4), None, true), "leaves at the edge");
        assert_eq!(single_tab_move(&o, &[], 1, 1), mv(vec![0, 2, 1, 3], None, false), "swaps within");
        assert_eq!(single_tab_move(&o, &[], 0, 1), mv(identity(4), Some("a"), true), "joins in place");
        assert_eq!(single_tab_move(&o, &[], 3, 1), mv(vec![3, 0, 1, 2], None, false), "wraps to the front");
        assert_eq!(single_tab_move(&[B, A, A], &[], 0, 1), mv(vec![1, 2, 0], None, false), "a sole member jumps the whole group");
        assert_eq!(single_tab_move(&[N, N], &[], 0, 1), mv(vec![1, 0], None, false));
        assert_eq!(single_tab_move(&[N], &[], 0, 1), mv(identity(1), None, false));
        assert_eq!(single_tab_move(&o, &[], 1, 0), mv(identity(4), None, false));
    }

    /// f18c79a8a: Move Tab Left or Right never makes a tab join a group across the pinned
    /// boundary (joining would copy the group's pinned state onto it); joins on the same side, and
    /// every other move, are as before.
    #[test]
    fn move_tab_left_keeps_a_pinned_tab_out_of_groups() {
        let stay = SingleMove { order: identity(3), new_group: None, changes_membership: false };
        let join = |g: &str| SingleMove { order: identity(3), new_group: Some(g.to_string()), changes_membership: true };
        // A pinned tab moving right next to an unpinned group stays where it is.
        assert_eq!(single_tab_move(&[N, A, A], &[true, false, false], 0, 1), stay);
        // An unpinned tab moving left next to a pinned group stays too (it was silently pinned).
        assert_eq!(single_tab_move(&[A, A, N], &[true, true, false], 2, -1), stay);
        // On the same side of the boundary the join happens: both pinned, both unpinned.
        assert_eq!(single_tab_move(&[N, A, A], &[true, true, true], 0, 1), join("a"));
        assert_eq!(single_tab_move(&[A, A, N], &[false, false, false], 2, -1), join("a"));
        assert_eq!(single_tab_move(&[A, A, N], &[true, true, true], 2, -1), join("a"));
        // No pinned flags: nothing is pinned, as before.
        assert_eq!(single_tab_move(&[N, A, A], &[], 0, 1), join("a"));
        // A plain swap and a member leaving its group ignore the boundary.
        assert_eq!(single_tab_move(&[N, N, N], &[true, false, false], 0, 1).order, vec![1, 0, 2]);
        assert_eq!(single_tab_move(&[A, A, N], &[false, false, false], 1, 1), SingleMove { order: identity(3), new_group: None, changes_membership: true });
        // The App passes each tab's pin.
        let ui = include_str!("app/tab_groups_ui.rs");
        let step = &ui[ui.find("fn move_active_tab(").unwrap()..];
        assert!(step[..step.find("\n    }\n").unwrap()].contains("single_tab_move(&order, &pinned, self.active, offset)"));
    }

    #[test]
    fn select_group_follows_iterm2() {
        assert_eq!(select_by_offset(&[A, A, N, B], 0, 1), Some(2));
        assert_eq!(select_by_offset(&[A, A, N, B], 1, -1), Some(3), "wraps, skipping the group");
        assert_eq!(select_by_offset(&[N, N], 0, -1), Some(1));
        assert_eq!(select_by_offset(&[A], 0, 1), None);
        assert_eq!(normalized_collapsed(&[A, A, B], &[true, false, true], 2), vec![false, false, false], "a mixed group expands; b holds the active tab");
        assert_eq!(normalized_collapsed(&[A, A, N], &[true, true, false], 2), vec![true, true, false]);
    }

    #[test]
    fn pin_moves_follow_iterm2() {
        assert_eq!(pin_target(&[true, false, false], 2), 1, "pinning moves the tab right after the pinned zone");
        assert_eq!(pin_target(&[true, true, false], 0), 1, "unpinning tab 0: its own pin is excluded, and it lands at the boundary, not past it");
        assert_eq!(pin_target(&[true, true, false], 1), 1, "the last pinned tab unpinning stays where it is");
        assert_eq!(pin_target(&[false, false], 1), 0);
        // Unpinning moves each member as a lone tab moves (`PTS:382-392`).
        assert_eq!(apply_pin(&[A, N, N], &[true, true, false], &[0], false), vec![1, 0, 2], "[G1 P, X P, U1] unpinning G1 gives [X, G1, U1]");
        assert_eq!(apply_pin(&[A, A, N, N], &[true, true, true, false], &[0, 1], false), vec![2, 0, 1, 3], "[G1 P, G2 P, X P, U1] gives [X, G1, G2, U1]: the group keeps its order");
        assert_eq!(apply_pin(&[N, N, N, N], &[true, true, false, false], &[0], false), vec![1, 0, 2, 3], "a lone tab lands right after the pinned zone");
        assert_eq!(apply_pin(&[N, A, A], &[false, false, false], &[1, 2], true), vec![1, 2, 0], "pinning a group keeps its order in front");
        assert_eq!(apply_pin(&[N, N], &[true, false], &[0], true), vec![0, 1], "no change, no move");
    }

    /// b754d09e6: unpinning a pinned tab that is not the rightmost pinned one, or a pinned group,
    /// leaves the bar whole: every move lands in range, the pinned tabs stay in front, and a
    /// group keeps its tabs in order.
    #[test]
    fn unpinning_a_middle_pinned_tab_keeps_the_bar_whole() {
        // [P0 P1 P2 U3 U4], unpin the middle one: it lands at the boundary.
        assert_eq!(apply_pin(&[N; 5], &[true, true, true, false, false], &[1], false), vec![0, 2, 1, 3, 4]);
        assert_eq!(pin_target(&[true, false, true, false, false], 1), 2, "taken out, the other pinned tabs fill 0 and 1; it goes to 2");
        // A pinned group in the middle of the pinned tabs, unpinned member by member right to left.
        assert_eq!(apply_pin(&[N, A, A, N], &[true, true, true, true], &[1, 2], false), vec![0, 3, 1, 2], "[P G G P] gives [P P G G]");
        // Every pin pattern of five tabs: the target is always in range, and unpinning any pinned
        // tab leaves a permutation with the pinned tabs first.
        for bits in 0u32..32 {
            let pinned: Vec<bool> = (0..5).map(|i| bits & (1 << i) != 0).collect();
            for index in 0..5 {
                let mut flags = pinned.clone();
                flags[index] = !flags[index];
                assert!(pin_target(&flags, index) < 5, "{pinned:?} {index}");
                let order = apply_pin(&[N; 5], &pinned, &[index], !pinned[index]);
                let mut sorted = order.clone();
                sorted.sort_unstable();
                assert_eq!(sorted, vec![0, 1, 2, 3, 4], "{pinned:?} {index}");
                let lead = order.iter().take_while(|&&i| flags[i]).count();
                assert_eq!(lead, flags.iter().filter(|p| **p).count(), "pinned tabs lead: {pinned:?} {index} gave {order:?}");
            }
        }
        // The drag's zone clamp counts the other pinned tabs too: a tab mid-unpin sits left of
        // the boundary and must still land inside the bar (`tab_drag::clamp_to_zone`).
        let ui = include_str!("tab_drag.rs");
        assert!(ui.contains("fn clamp_to_zone("));
    }

    #[test]
    fn group_commands_follow_iterm2() {
        assert_eq!(default_name("vim\n"), "vim", "trimmed");
        assert_eq!(default_name(""), "Group");
        assert_eq!(default_name("  "), "", "a label of spaces is not empty, so it seeds the field and trims to nothing (`PT:8958`, `:9004`)");
        assert_eq!(NEW_GROUP_TITLE, "New Tab Group");
        assert_eq!(RENAME_GROUP_TITLE, "Rename Tab Group");
        assert_eq!(GROUP_PROMPT, "Enter a name for this tab group.");
        assert_eq!(DEFAULT_GROUP_NAME, "Group");
        assert_eq!(UNTITLED, "Untitled");
        assert_eq!(close_question(CloseTabs::Group, false, 3), "Close this tab group? (3 tabs)");
        assert_eq!(close_question(CloseTabs::Outside, false, 1), "Close all tabs outside this group? (1 tabs)");
        assert_eq!(close_question(CloseTabs::Right, false, 2), "Close all tabs to the right of this group? (2 tabs)");
        assert_eq!(close_question(CloseTabs::Right, true, 2), "Close all tabs below this group? (2 tabs)");
        assert_eq!(close_question(CloseTabs::Others, false, 4), "Close all other tabs? (4 tabs)");
        assert_eq!(close_question(CloseTabs::RightOfTab, false, 2), "Close all tabs to the right of this one? (2 tabs)");
        assert_eq!(close_question(CloseTabs::RightOfTab, true, 1), "Close all tabs below this one? (1 tabs)");
        assert!(CloseTabs::Group.always_asks() && CloseTabs::Outside.always_asks() && CloseTabs::Right.always_asks());
        assert!(!CloseTabs::Others.always_asks() && !CloseTabs::RightOfTab.always_asks());
        assert_eq!(CLOSE_TABS_HEADING, "Close Tabs");
        assert_eq!((CLOSE_TABS_BUTTONS, CLOSE_TABS_ID), (["Close", "Cancel"], "NoSyncCloseTabGroup"));
        assert_eq!(copy_name("Build"), "Build copy");
    }

    #[test]
    fn palette_follows_iterm2() {
        assert_eq!(PALETTE, [rgb(0, 122, 255), rgb(52, 199, 89), rgb(255, 149, 0), rgb(175, 82, 222), rgb(255, 59, 48), rgb(0x50, 0xaf, 0xbc), rgb(255, 45, 85)]);
        assert_eq!(next_color(0), rgb(0, 122, 255));
        assert_eq!(next_color(7), rgb(0, 122, 255));
        assert_eq!(next_color(5), rgb(0x50, 0xaf, 0xbc));
        let (x, y, b) = (group("a", "x"), group("a", "y"), group("b", ""));
        let got = groups_in_window([Some(&x), None, Some(&y), Some(&b)].into_iter());
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].id.as_str(), got[0].name.as_str()), ("a", "x"));
        assert_eq!(got[1].id, "b");
    }

    #[test]
    fn reconcile_follows_iterm2() {
        let mut tab = Some(group("a", "old"));
        let mut pinned = false;
        let other = TabGroup { name: "new".into(), color: PALETTE[3], collapsed: true, ..group("a", "") };
        reconcile(&mut tab, &mut pinned, &[(Some(&other), true)]);
        let t = tab.unwrap();
        assert_eq!((t.name.as_str(), t.color, t.collapsed, pinned), ("new", PALETTE[3], true, true));

        let mut none = None;
        let mut pinned = true;
        reconcile(&mut none, &mut pinned, &[(Some(&other), false)]);
        assert_eq!((none, pinned), (None, true), "no group: nothing carried, the pin untouched");

        let mut sole = Some(TabGroup { collapsed: true, ..group("s", "mine") });
        let mut pinned = false;
        reconcile(&mut sole, &mut pinned, &[(Some(&other), true), (None, true)]);
        assert_eq!((sole, pinned), (Some(TabGroup { collapsed: true, ..group("s", "mine") }), false), "a sole member keeps its own definition");
    }

    #[test]
    fn joining_keeps_a_new_groups_definition() {
        // Add Tab to New Group: the tab already carries the new group's name and color, and
        // no other tab has the id, so the definition stays.
        let made = TabGroup { name: "Build".into(), color: PALETTE[2], ..group("n", "") };
        assert_eq!(join(Some(&made), Some("n".into()), false, &[(None, false)]), (Some(made.clone()), false));
        // Joining an existing group takes the members' definition and pin state.
        let member = TabGroup { name: "Web".into(), color: PALETTE[4], collapsed: true, ..group("w", "") };
        let (g, pinned) = join(Some(&made), Some("w".into()), false, &[(Some(&member), true)]);
        assert_eq!((g, pinned), (Some(member.clone()), true));
        // A tab in no group that joins an id nobody else has starts blank.
        assert_eq!(join(None, Some("z".into()), false, &[]).0.map(|g| (g.id, g.name, g.color)), Some(("z".into(), String::new(), PALETTE[0])));
        assert_eq!(join(Some(&made), None, true, &[]), (None, true), "leaving: no group");
    }

    #[test]
    fn new_tab_inherits_the_group_it_lands_after() {
        // `groupIDToInheritForNewTabAtIndex:` (`PT:14377-14390`): Win+T from a group's last
        // tab (New Tab appends) lands right after it and joins.
        assert_eq!(inherited_group(2, Some("g"), 3), Some("g".to_string()));
        assert_eq!(inherited_group(1, Some("g"), 3), None, "not right after the selected tab");
        assert_eq!(inherited_group(2, None, 3), None, "the selected tab is in no group");
        assert_eq!(inherited_group(2, Some(""), 3), None);
    }

    #[test]
    fn a_group_nests_one_level() {
        // Canonical order compacts top-level groups (direct + sub-group tabs), then sub-groups inside them.
        let p = Some("P");
        let s = Some("S");
        let t = Some("T");
        let x = Some("X");
        // [S(P), X, P, T(P), S(P)] -> [S(P), S(P), P, T(P), X]
        let g = [s, x, p, t, s];
        let par = [p, N, N, p, p];
        let got = canonical_order_nested(&g, &par, &[false; 5]);
        assert_eq!(got, vec![0, 4, 2, 3, 1]);
        // Deepest shared prefix on drop: between P and S(P) joins P; between S(P) and S(P) joins S.
        assert_eq!(resolved_group_nested(1, &[p, N, s], &[N, N, p]), Some("P".into()));
        assert_eq!(resolved_group_nested(1, &[s, N, s], &[p, N, p]), Some("S".into()));
        assert_eq!(resolved_group_nested(0, &[N, s], &[N, p]), None);
        // Move Tab Right from direct P across S(P) jumps the whole sub-group; from S(P) at its edge leaves for P.
        let mv = nested_single_tab_move(&[p, s, s], &[N, p, p], 0, 1).unwrap();
        assert!(!mv.changes_membership);
        assert_eq!(mv.order, vec![1, 2, 0]);
        let leave = nested_single_tab_move(&[p, s, s], &[N, p, p], 1, -1).unwrap();
        assert!(leave.changes_membership);
        assert_eq!(leave.new_group.as_deref(), Some("P"));
        // Nesting rules: only 1 level deep.
        assert_eq!(nesting_refusal("S", Some("P"), &[s, p], &[N, N]), None);
        assert_eq!(nesting_refusal("P", Some("S"), &[p, s], &[N, p]), Some(NestingRefusal::ParentIsSubgroup));
        assert_eq!(nesting_refusal("P", Some("X"), &[p, s, x], &[N, p, N]), Some(NestingRefusal::GroupHasSubgroups));
        assert_eq!(nesting_refusal("P", Some("P"), &[p], &[N]), Some(NestingRefusal::SameGroup));
        // Order moving S into P puts S at the end of P's run; moving S out puts S right after P.
        assert_eq!(nesting_order("S", Some("P"), &[p, x, s], &[N, N, N]), vec![0, 2, 1]);
        assert_eq!(nesting_order("S", None, &[p, s, x], &[N, p, N]), vec![0, 1, 2]);
        // groups_in_window emits parent before its sub-groups even when parent has no direct tabs.
        let sub = TabGroup { id: "S".into(), name: "Sub".into(), color: PALETTE[1], collapsed: false, parent: Some(ParentGroup { id: "P".into(), name: "Par".into(), color: PALETTE[0], collapsed: false }) };
        let list = groups_in_window([Some(&sub)].into_iter());
        assert_eq!(list.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), vec!["P", "S"]);
    }

    #[test]
    fn deeper_nesting_is_repaired_on_load() {
        let a = Some("A");
        let b = Some("B");
        let c = Some("C");
        // A -> B -> C (B has parent A and child C): B is promoted to top-level, keeping C under B.
        assert_eq!(groups_violating_nesting_depth(&[a, b, c], &[N, a, b]), vec!["B".to_string()]);
        let repairs = nesting_depth_repairs(&[a, b, c], &[N, a, b]);
        assert_eq!(repairs, vec![NestingRepair { group_id: "B".into(), new_parent_id: None }]);
        // Self-nested group is also repaired to top-level.
        assert_eq!(groups_violating_nesting_depth(&[a], &[a]), vec!["A".to_string()]);
        assert_eq!(nesting_depth_repairs(&[a], &[a]), vec![NestingRepair { group_id: "A".into(), new_parent_id: None }]);
    }

    #[test]
    fn the_parent_survives_repair() {
        let b = Some("B");
        let c = Some("C");
        // A has no direct tabs and B is A's only sub-group, while C is under B.
        // Promoting B would erase A, so B stays under A and C moves up under A beside B.
        let repairs = nesting_depth_repairs(&[b, c], &[Some("A"), b]);
        assert_eq!(repairs, vec![NestingRepair { group_id: "C".into(), new_parent_id: Some("A".into()) }]);
    }

    #[test]
    fn each_level_collapses_alone() {
        // Parent expanded, sub-group collapsed: only sub-group tabs are hidden.
        let par = ParentGroup { id: "P".into(), name: "P".into(), color: PALETTE[0], collapsed: false };
        let mut p_tab = TabGroup { id: "P".into(), name: "P".into(), color: PALETTE[0], collapsed: false, parent: None };
        let mut s_tab = TabGroup { id: "S".into(), name: "S".into(), color: PALETTE[1], collapsed: true, parent: Some(par) };
        assert!(!p_tab.hidden() && s_tab.hidden());
        // Collapsing parent hides both direct and sub-group tabs, but sub-group keeps its own collapsed flag.
        p_tab.set_collapsed("P", true);
        s_tab.set_collapsed("P", true);
        assert!(p_tab.hidden() && s_tab.hidden());
        assert!(!p_tab.is_collapsed("S") && s_tab.is_collapsed("S"));
        // Active tab in sub-group expands both parent and sub-group on normalization.
        let mut tabs = vec![Some(p_tab.clone()), Some(s_tab.clone()), None];
        normalize_tab_groups(&mut tabs, 1);
        assert!(!tabs[0].as_ref().unwrap().collapsed && !tabs[1].as_ref().unwrap().hidden());
        // Collapsing parent when active is in sub-group moves selection outside the whole parent run.
        let g = [Some("P"), Some("S"), None];
        let par_ids = [None, Some("P"), None];
        assert_eq!(nearest_outside_nested(&g, &par_ids, &[false, false, false], "P"), Some(2));
        // Collapsing sub-group inside expanded parent can land on parent's direct tab.
        assert_eq!(nearest_outside_nested(&[Some("P"), Some("S")], &[None, Some("P")], &[false, false], "S"), Some(0));
    }

    #[test]
    fn subgroup_color_never_matches_parent() {
        // When all palette colors are in use, cycling never picks the parent's color.
        for (i, &parent_color) in PALETTE.iter().enumerate() {
            let picked = choose_color(&PALETTE, Some(parent_color), i);
            assert_ne!(picked, parent_color, "cycled index {i} matched parent");
        }
        // When palette[0] is free but is the parent's color, skip to palette[1].
        assert_eq!(choose_color(&[], Some(PALETTE[0]), 0), PALETTE[1]);
        // Unused colors win over cycling.
        assert_eq!(choose_color(&[PALETTE[0], PALETTE[1]], Some(PALETTE[0]), 0), PALETTE[2]);
    }

    #[test]
    fn promoting_lone_subgroup_tab_to_parent_preserves_parent_metadata() {
        let par = ParentGroup { id: "P".into(), name: "Work".into(), color: PALETTE[3], collapsed: true };
        let sub = TabGroup { id: "S".into(), name: "Sub".into(), color: PALETTE[1], collapsed: false, parent: Some(par) };
        let (promoted, _) = join(Some(&sub), Some("P".into()), false, &[]);
        assert_eq!(promoted, Some(TabGroup { id: "P".into(), name: "Work".into(), color: PALETTE[3], collapsed: true, parent: None }));

        // Sole-member sub-group reconciles its carried parent definition from another carrier of P.
        let mut sole = Some(TabGroup {
            id: "S".into(),
            name: "Sub".into(),
            color: PALETTE[1],
            collapsed: false,
            parent: Some(ParentGroup { id: "P".into(), name: "Stale".into(), color: PALETTE[0], collapsed: false }),
        });
        let p_carrier = TabGroup { id: "P".into(), name: "Updated".into(), color: PALETTE[4], collapsed: false, parent: None };
        let mut pin = false;
        reconcile(&mut sole, &mut pin, &[(Some(&p_carrier), false)]);
        assert_eq!(sole.as_ref().and_then(|g| g.parent.as_ref()), Some(&ParentGroup { id: "P".into(), name: "Updated".into(), color: PALETTE[4], collapsed: false }));
    }

    #[test]
    fn shift_click_selects_range_in_bar_order() {
        let bar = [10, 20, 30, 40, 50];
        // Active=20, Shift-click 40 -> selects [20, 30, 40] in bar order, anchor=20.
        let (sel, anchor) = multi_selection_step(&bar, None, Some(20), 40);
        assert_eq!(sel, vec![20, 30, 40]);
        assert_eq!(anchor, Some(20));

        // Subsequent Shift-click to the left (10) keeps anchor 20 -> [10, 20] in bar order.
        let (sel, anchor) = multi_selection_step(&bar, anchor, Some(40), 10);
        assert_eq!(sel, vec![10, 20]);
        assert_eq!(anchor, Some(20));

        // Shift-clicking the anchor itself ends the selection.
        let (sel, anchor) = multi_selection_step(&bar, anchor, Some(10), 20);
        assert_eq!(sel, Vec::<u64>::new());
        assert_eq!(anchor, None);

        // Shift-clicking the active tab with no prior selection leaves selection empty.
        let (sel, anchor) = multi_selection_step(&bar, None, Some(30), 30);
        assert_eq!(sel, Vec::<u64>::new());
        assert_eq!(anchor, None);
    }

    #[test]
    fn overflow_and_collapsed_tabs_excluded_from_multi_selection() {
        // Tabs 20 and 30 are collapsed/overflowed so bar_order only has [10, 40, 50].
        let bar = [10, 40, 50];
        assert_eq!(multi_selection_range(&bar, 10, 40), vec![10, 40]);
        assert_eq!(multi_selection_range(&bar, 10, 20), Vec::<u64>::new());

        // Selection drops hidden/overflowed tabs; when <2 drawn tabs remain, returns empty.
        let selected = [10, 20, 40];
        assert_eq!(multi_selected_in_bar(&bar, &selected), vec![10, 40]);
        assert_eq!(multi_selected_in_bar(&[40, 50], &selected), Vec::<u64>::new());
    }

    #[test]
    fn multi_tab_add_to_group_preserves_order_and_pin_state() {
        // Joining a pinned group pins tabs left-to-right and keeps their relative order.
        let groups = [A, None, None, None];
        let parents = [None; 4];
        let pinned = [true, false, false, false];
        assert_eq!(multi_join_order(&groups, &parents, &pinned, &[1, 2], "a", None, true), vec![0, 1, 2, 3]);

        // Joining an unpinned group unpins tabs right-to-left and keeps their relative order.
        let groups2 = [None, None, B, A, None];
        let parents2 = [None; 5];
        let pinned2 = [true, true, true, false, false];
        assert_eq!(multi_join_order(&groups2, &parents2, &pinned2, &[0, 1], "a", None, false), vec![2, 0, 1, 3, 4]);

        // Taking a sub-range out of an existing group keeps the remaining members together.
        let groups3 = [B, B, B, B];
        assert_eq!(multi_join_order(&groups3, &[None; 4], &[false; 4], &[1, 2], "a", None, false), vec![0, 3, 1, 2]);
    }
}
