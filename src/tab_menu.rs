//! The tab and tab group context menus as data (milestone 13d): a right press on a tab gives
//! `tab_menu` (`PT tabView:menuForTabViewItem:`, `PT:8253-8500`), one on a group's chip gives
//! `group_menu` (`PT tabView:menuForTabGroup:`, `PT:9427-9478`). Pure code; `app::tab_groups_ui`
//! shows them and runs the picks.
//!
//! Ids are `tab-menu:<action>:<tab id>` and `tab-group-menu:<action>:<group id>`; `parse`
//! splits them. A pick of a group from Add Tab to Group is `tab-menu:join:<tab id>:<group id>`.
//!
//! Citations: `PT` = `sources/TerminalView/PseudoTerminal.m` under `~/gitrepos/iterm2-ref`.

/// A menu item's check state (`NSControlStateValue`: Off, On, or Mixed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    Off,
    On,
    Mixed,
}

/// One entry of a context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A command: its menu id, its label, whether it can be picked, and its check state (None
    /// for an item that has none).
    Item { id: String, label: String, enabled: bool, checked: Option<Check> },
    Submenu { label: String, entries: Vec<Entry> },
    Separator,
}

/// What the tab menu is built from.
#[derive(Clone, Debug)]
pub struct TabCtx {
    /// The tab the menu is for (its id).
    pub tab: u64,
    /// Every tab's label, in tab order.
    pub labels: Vec<String>,
    /// Every tab's id, in tab order ("Select" picks by id).
    pub ids: Vec<u64>,
    /// The tab's index.
    pub index: usize,
    /// Every tab's pinned flag, in tab order.
    pub pinned: Vec<bool>,
    /// The tab is a tmux tab.
    pub tmux: bool,
    /// The tab bar is on a side ("Below" for "to the Right", `PT:8245-8249`).
    pub vertical: bool,
    /// The tab's group id.
    pub group: Option<String>,
    /// True when `group` itself has a parent (already one level deep).
    pub in_subgroup: bool,
    /// The window's groups in order, as (id, name, is_subgroup).
    pub groups: Vec<(String, String, bool)>,
    /// Each tab's group id, in tab order (parallel to `ids`).
    pub tab_groups: Vec<Option<String>>,
    /// Each tab's parent group id, in tab order (parallel to `ids`).
    pub tab_parents: Vec<Option<String>>,
    /// Each tab's tmux flag, in tab order (parallel to `ids`; empty falls back to `tmux` at `index`).
    pub tab_tmux: Vec<bool>,
    /// Currently selected tab ids in bar order (empty unless >= 2 tabs are selected).
    pub multi_selected: Vec<u64>,
    /// Lock Layout is on for the window.
    pub layout_locked: bool,
    /// Snooze state for the tab (`Some` when at least one session in the tab has an active status).
    pub snooze: Option<SnoozeState>,
    /// Vertical tab bar search filter is active (`PT isSearchingTabBar`).
    pub searching: bool,
    /// Vertical tab bar is ordered by Status or Directory (`PT tabBarIsSorted`).
    pub sorted: bool,
    /// Sections replace the window's tab groups (Group By Status or Directory).
    pub hides_groups: bool,
}

/// Snooze menu state for a tab or Session Status row (`SnoozeMenu.swift`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnoozeState {
    pub snoozed: bool,
    /// Formatted wall-clock deadline (`"3:45 PM"` or `"12/8/26, 3:45 PM"`) when timed.
    pub until: Option<String>,
}

/// The fixed timed snooze presets (`SnoozeMenu.durations`).
pub const SNOOZE_PRESETS: &[(&str, &str, u64)] = &[
    ("snooze-15m", "For 15 Minutes", 15 * 60),
    ("snooze-30m", "For 30 Minutes", 30 * 60),
    ("snooze-1h", "For 1 Hour", 60 * 60),
    ("snooze-2h", "For 2 Hours", 2 * 60 * 60),
    ("snooze-4h", "For 4 Hours", 4 * 60 * 60),
];

/// Builds the `"Snooze"` submenu shared by the tab context menu and Session Status tool.
pub fn snooze_submenu(prefix: &str, target: &str, snoozed: bool, until: Option<&str>) -> Entry {
    let mk = |action: &str, label: String, enabled: bool, checked: Option<Check>| Entry::Item {
        id: format!("{prefix}{action}:{target}"),
        label,
        enabled,
        checked,
    };
    let mut entries = Vec::with_capacity(11);
    entries.push(mk(
        "snooze-until-change",
        "Until Status Changes".into(),
        true,
        Some(if snoozed && until.is_none() { Check::On } else { Check::Off }),
    ));
    for &(action, label, _) in SNOOZE_PRESETS {
        entries.push(mk(action, label.into(), true, None));
    }
    entries.push(mk("snooze-custom", "Custom\u{2026}".into(), true, None));
    if snoozed {
        entries.push(Entry::Separator);
        if let Some(u) = until {
            entries.push(mk("snooze-info", format!("Snoozed until {u}"), false, None));
        }
        entries.push(mk("unsnooze", "Un-snooze".into(), true, None));
    }
    Entry::Submenu { label: "Snooze".into(), entries }
}

/// Maps a snooze submenu action (`snooze-until-change`, `snooze-15m`, etc.) to `Some(None)` for
/// indefinite or `Some(Some(duration))` for a preset duration; `None` for other actions.
pub fn snooze_action_duration(action: &str) -> Option<Option<std::time::Duration>> {
    if action == "snooze-until-change" {
        return Some(None);
    }
    SNOOZE_PRESETS
        .iter()
        .find(|(a, _, _)| *a == action)
        .map(|(_, _, secs)| Some(std::time::Duration::from_secs(*secs)))
}

/// What happens to a moving or saved tab's group (`iTermTabGroupMoveAction`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupMoveAction {
    NotGrouped,
    KeepGroup,
    LeaveParentGroup,
    LeaveGroup,
}

/// Computes `GroupMoveAction` for each index in `ordered_indexes` (in window order) when those
/// tabs move to another window or are saved as an arrangement.
pub fn group_move_actions(
    ordered_indexes: &[usize],
    groups: &[Option<&str>],
    parents: &[Option<&str>],
) -> Vec<GroupMoveAction> {
    let is_in = |i: usize, gid: &str| groups.get(i).copied().flatten() == Some(gid) || parents.get(i).copied().flatten() == Some(gid);
    let goes_whole = |gid: &str| (0..groups.len()).all(|i| !is_in(i, gid) || ordered_indexes.contains(&i));
    ordered_indexes
        .iter()
        .map(|&i| {
            let Some(gid) = groups.get(i).copied().flatten().filter(|g| !g.is_empty()) else {
                return GroupMoveAction::NotGrouped;
            };
            if !goes_whole(gid) {
                return GroupMoveAction::LeaveGroup;
            }
            if let Some(pid) = parents.get(i).copied().flatten().filter(|p| !p.is_empty())
                && !goes_whole(pid)
            {
                return GroupMoveAction::LeaveParentGroup;
            }
            GroupMoveAction::KeepGroup
        })
        .collect()
}

/// Plan for moving several selected tabs to a new window (`TabsToNewWindowPlan.swift`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabsToNewWindowPlan {
    pub indexes: Vec<usize>,
    pub active_position: usize,
    pub group_actions: Vec<GroupMoveAction>,
}

#[allow(clippy::too_many_arguments)]
pub fn plan_tabs_to_new_window(
    tab_count: usize,
    selected_indexes: &[usize],
    active_index: Option<usize>,
    pinned: &[bool],
    groups: &[Option<&str>],
    parents: &[Option<&str>],
    layout_locked: bool,
    searching: bool,
) -> Option<TabsToNewWindowPlan> {
    if layout_locked || searching {
        return None;
    }
    let mut ordered: Vec<usize> = selected_indexes.iter().copied().filter(|&i| i < tab_count).collect();
    ordered.sort_unstable();
    ordered.dedup();
    if ordered.len() < 2 || ordered.len() >= tab_count || ordered.iter().any(|&i| pinned.get(i).copied().unwrap_or(false)) {
        return None;
    }
    let active_position = active_index.and_then(|a| ordered.iter().position(|&i| i == a)).unwrap_or(0);
    let group_actions = group_move_actions(&ordered, groups, parents);
    Some(TabsToNewWindowPlan { indexes: ordered, active_position, group_actions })
}

/// Targets for a context menu opened on one of several selected tabs (`TabSelectionTargets.swift`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabSelectionTargets {
    pub indexes: Vec<usize>,
    pub other_indexes: Vec<usize>,
    pub can_duplicate: bool,
    pub duplicate_insertion_index: usize,
    pub copies_are_pinned: bool,
    pub can_toggle_pinned: bool,
    pub pins: bool,
    pub pin_order: Vec<usize>,
    pub pin_change_count: usize,
    pub group_actions: Vec<GroupMoveAction>,
}

pub fn selection_targets(
    pinned: &[bool],
    tmux: &[bool],
    groups: &[Option<&str>],
    parents: &[Option<&str>],
    selected_indexes: &[usize],
    clicked_index: usize,
) -> Option<TabSelectionTargets> {
    let n = pinned.len();
    let mut ordered: Vec<usize> = selected_indexes.iter().copied().filter(|&i| i < n).collect();
    ordered.sort_unstable();
    ordered.dedup();
    if ordered.len() < 2 || !ordered.contains(&clicked_index) {
        return None;
    }
    let last = *ordered.last()?;
    let other_indexes: Vec<usize> = (0..n).filter(|i| !ordered.contains(i) && !pinned[*i]).collect();
    let is_tmux = |i: usize| tmux.get(i).copied().unwrap_or(false);
    let any_tmux = ordered.iter().any(|&i| is_tmux(i));
    let can_duplicate = !any_tmux;

    let top_group = |i: usize| {
        parents
            .get(i)
            .copied()
            .flatten()
            .filter(|g| !g.is_empty())
            .or_else(|| groups.get(i).copied().flatten().filter(|g| !g.is_empty()))
    };
    let is_in = |i: usize, gid: &str| groups.get(i).copied().flatten() == Some(gid) || parents.get(i).copied().flatten() == Some(gid);

    let mut insertion = last + 1;
    if let Some(gid) = top_group(last) {
        while insertion < n && is_in(insertion, gid) {
            insertion += 1;
        }
    }
    let copies_are_pinned = pinned[last];

    let pinning = !pinned[clicked_index];
    let changing: Vec<usize> = ordered.iter().copied().filter(|&i| pinned[i] != pinning).collect();
    let pin_order = if pinning { changing.clone() } else { changing.iter().copied().rev().collect() };
    let mut changed: Vec<usize> = Vec::new();
    for &i in &changing {
        if let Some(gid) = top_group(i) {
            let members: Vec<usize> = (0..n).filter(|&m| is_in(m, gid)).collect();
            if members.iter().any(|&m| is_tmux(m)) {
                continue;
            }
            for m in members {
                if pinned[m] != pinning && !changed.contains(&m) {
                    changed.push(m);
                }
            }
        } else if !changed.contains(&i) {
            changed.push(i);
        }
    }
    let pin_change_count = changed.len();
    let can_toggle_pinned = !any_tmux && pin_change_count > 0;
    let group_actions = group_move_actions(&ordered, groups, parents);
    Some(TabSelectionTargets {
        indexes: ordered,
        other_indexes,
        can_duplicate,
        duplicate_insertion_index: insertion,
        copies_are_pinned,
        can_toggle_pinned,
        pins: pinning,
        pin_order,
        pin_change_count,
        group_actions,
    })
}

/// Resolves snapshotted menu tab ids to those still present in `open_ids`, preserving window order.
pub fn resolve_surviving_ids(snapshotted: &[u64], open_ids: &[u64]) -> Vec<u64> {
    open_ids.iter().copied().filter(|id| snapshotted.contains(id)).collect()
}

/// Parses `"<clicked>:<id1>,<id2>,..."` from a multi-tab context menu action target.
pub fn parse_multi(target: &str) -> Option<(u64, Vec<u64>)> {
    let (clicked_s, list_s) = target.split_once(':')?;
    let clicked = clicked_s.parse::<u64>().ok()?;
    let ids: Vec<u64> = list_s.split(',').filter_map(|s| s.parse::<u64>().ok()).collect();
    if ids.is_empty() {
        return None;
    }
    Some((clicked, ids))
}

/// Parses `"<clicked>:<id1>,<id2>,...:<group>"` from `join-multi` action targets.
pub fn parse_multi_join(target: &str) -> Option<(u64, Vec<u64>, String)> {
    let (clicked_s, rest) = target.split_once(':')?;
    let (list_s, group) = rest.split_once(':')?;
    let clicked = clicked_s.parse::<u64>().ok()?;
    let ids: Vec<u64> = list_s.split(',').filter_map(|s| s.parse::<u64>().ok()).collect();
    if ids.is_empty() || group.is_empty() {
        return None;
    }
    Some((clicked, ids, group.to_string()))
}

pub const TAB_PREFIX: &str = "tab-menu:";
pub const GROUP_PREFIX: &str = "tab-group-menu:";

/// The label of a group with no name (`PT:8906`).
pub const UNTITLED: &str = "Untitled";

/// Appends a separator unless the menu is empty or already ends with one (`addSeparator`,
/// `PT:8302-8308`).
fn separate(menu: &mut Vec<Entry>) {
    if !matches!(menu.last(), None | Some(Entry::Separator)) {
        menu.push(Entry::Separator);
    }
}

fn item(id: String, label: &str, enabled: bool) -> Entry {
    Entry::Item { id, label: label.to_string(), enabled, checked: None }
}

/// The tab's context menu (`PT:8253-8500`) in iTerm2's sections: Select (more than one tab),
/// Rename Tab\u{2026} and Edit Session\u{2026}; New Tab to the Right (Below on a side bar) and Duplicate Tab (not
/// tmux); Close Tab, Close Other Tabs and Close Tabs to the Right when unpinned tabs qualify;
/// Move to New Window (more than one tab, not pinned) and Pin or Unpin Tab (not tmux); Add Tab
/// to Group with Rename Group\u{2026} and Remove Tab from Group for a grouped tab
/// (`PT:8894-8946`); Save Tab as Window Arrangement; Tab Color. Under Lock Layout the items
/// that change the tabs are disabled (`PT validateMenuItem:`, `PT:13831-13852`).
pub fn tab_menu(c: &TabCtx) -> Vec<Entry> {
    let id = |action: &str| format!("{TAB_PREFIX}{action}:{}", c.tab);
    let free = !c.layout_locked;
    let multi = c.multi_selected.len() >= 2 && c.multi_selected.contains(&c.tab);
    let selected_indexes: Vec<usize> = if multi {
        c.ids.iter().enumerate().filter(|(_, tid)| c.multi_selected.contains(tid)).map(|(i, _)| i).collect()
    } else {
        Vec::new()
    };
    let multi_active = selected_indexes.len() >= 2 && selected_indexes.contains(&c.index);
    let selected_csv: String = selected_indexes.iter().map(|&i| c.ids[i].to_string()).collect::<Vec<_>>().join(",");
    let multi_id = |action: &str| format!("{TAB_PREFIX}{action}:{}:{selected_csv}", c.tab);
    let tmux_flags: Vec<bool> = (0..c.ids.len())
        .map(|i| c.tab_tmux.get(i).copied().unwrap_or(i == c.index && c.tmux))
        .collect();
    let group_strs: Vec<Option<&str>> = (0..c.ids.len())
        .map(|i| c.tab_groups.get(i).and_then(|g| g.as_deref()).filter(|g| !g.is_empty()))
        .collect();
    let parent_strs: Vec<Option<&str>> = (0..c.ids.len())
        .map(|i| c.tab_parents.get(i).and_then(|g| g.as_deref()).filter(|g| !g.is_empty()))
        .collect();
    let targets = if multi_active {
        selection_targets(&c.pinned, &tmux_flags, &group_strs, &parent_strs, &selected_indexes, c.index)
    } else {
        None
    };

    let mut menu = Vec::new();
    if c.labels.len() > 1 {
        let entries = c
            .labels
            .iter()
            .zip(&c.ids)
            .enumerate()
            .map(|(n, (label, tab))| item(format!("{TAB_PREFIX}select:{tab}"), &format!("{label} #{}", n + 1), true))
            .collect();
        menu.push(Entry::Submenu { label: "Select".into(), entries });
        menu.push(Entry::Separator);
    }
    separate(&mut menu);
    // Rename Tab\u{2026} sits right before Edit Session\u{2026} (`addRenameTab`, `addEditSession`).
    menu.push(item(id("rename-tab"), "Rename Tab\u{2026}", true));
    menu.push(item(id("edit-session"), "Edit Session\u{2026}", true));
    separate(&mut menu);
    menu.push(item(id("new-tab"), if c.vertical { "New Tab Below" } else { "New Tab to the Right" }, free));
    if let Some(t) = &targets {
        if t.can_duplicate {
            menu.push(item(multi_id("duplicate-multi"), &format!("Duplicate {} Tabs", t.indexes.len()), free));
        }
    } else if !c.tmux {
        menu.push(item(id("duplicate"), "Duplicate Tab", free));
    }
    separate(&mut menu);
    if let Some(t) = &targets {
        menu.push(item(multi_id("close-multi"), &format!("Close {} Tabs", t.indexes.len()), free));
        if !t.other_indexes.is_empty() {
            menu.push(item(multi_id("close-others-multi"), "Close Other Tabs", free && !c.searching));
        }
    } else {
        menu.push(item(id("close"), "Close Tab", free));
        let unpinned_other = (0..c.pinned.len()).any(|i| i != c.index && !c.pinned[i]);
        if unpinned_other {
            menu.push(item(id("close-others"), "Close Other Tabs", free && !c.searching));
        }
    }
    let unpinned_after = (c.index + 1..c.pinned.len()).any(|i| !c.pinned[i]);
    if unpinned_after {
        menu.push(item(id("close-right"), if c.vertical { "Close Tabs Below" } else { "Close Tabs to the Right" }, free && !c.searching && !c.sorted));
    }
    separate(&mut menu);
    let pinned = c.pinned.get(c.index).copied().unwrap_or(false);
    if let Some(t) = &targets {
        let plan = plan_tabs_to_new_window(c.ids.len(), &selected_indexes, Some(c.index), &c.pinned, &group_strs, &parent_strs, c.layout_locked, c.searching);
        let count = plan.as_ref().map_or(t.indexes.len(), |p| p.indexes.len());
        menu.push(item(multi_id("move-window-multi"), &format!("Move {count} Tabs to New Window"), plan.is_some()));
        if t.can_toggle_pinned {
            let k = t.pin_change_count;
            let label = match (t.pins, k) {
                (true, 1) => "Pin 1 Tab".to_string(),
                (true, _) => format!("Pin {k} Tabs"),
                (false, 1) => "Unpin 1 Tab".to_string(),
                (false, _) => format!("Unpin {k} Tabs"),
            };
            menu.push(item(multi_id("pin-multi"), &label, !c.searching && !c.hides_groups));
        }
    } else {
        if c.labels.len() > 1 && !pinned {
            menu.push(item(id("move-window"), "Move to New Window", free));
        }
        if !c.tmux {
            menu.push(item(id("pin"), if pinned { "Unpin Tab" } else { "Pin Tab" }, !c.searching && !c.hides_groups));
        }
    }
    if let Some(s) = &c.snooze {
        menu.push(snooze_submenu(TAB_PREFIX, &c.tab.to_string(), s.snoozed, s.until.as_deref()));
    }
    separate(&mut menu);
    let _ = multi;
    if multi_active {
        let selected_groups: Vec<Option<&str>> = selected_indexes.iter().map(|&pos| group_strs[pos]).collect();
        let mut entries = vec![item(multi_id("new-group-multi"), "New Group\u{2026}", true)];
        if !c.groups.is_empty() {
            entries.push(Entry::Separator);
            for (gid, name, is_subgroup) in &c.groups {
                let base = if name.is_empty() { UNTITLED } else { name.as_str() };
                let label = if *is_subgroup { format!("  {base}") } else { base.to_string() };
                let members = selected_groups.iter().filter(|g| **g == Some(gid.as_str())).count();
                let checked = Some(if !selected_groups.is_empty() && members == selected_groups.len() {
                    Check::On
                } else if members > 0 {
                    Check::Mixed
                } else {
                    Check::Off
                });
                entries.push(Entry::Item {
                    id: format!("{TAB_PREFIX}join-multi:{}:{selected_csv}:{gid}", c.tab),
                    label,
                    enabled: true,
                    checked,
                });
            }
        }
        menu.push(Entry::Submenu { label: "Add Tabs to Group".into(), entries });
        if c.group.is_some() {
            menu.push(item(id("rename-group"), "Rename Group\u{2026}", true));
        }
        if selected_groups.iter().any(|g| g.is_some()) {
            menu.push(item(multi_id("remove-group-multi"), "Remove Tabs from Group", true));
        }
    } else {
        let mut entries = vec![item(id("new-group"), "New Group\u{2026}", true)];
        if !c.groups.is_empty() {
            entries.push(Entry::Separator);
            for (gid, name, is_subgroup) in &c.groups {
                let base = if name.is_empty() { UNTITLED } else { name.as_str() };
                let label = if *is_subgroup { format!("  {base}") } else { base.to_string() };
                let checked = Some(if c.group.as_deref() == Some(gid.as_str()) { Check::On } else { Check::Off });
                entries.push(Entry::Item { id: format!("{TAB_PREFIX}join:{}:{gid}", c.tab), label, enabled: true, checked });
            }
        }
        menu.push(Entry::Submenu { label: "Add Tab to Group".into(), entries });
        if c.group.is_some() && !c.in_subgroup {
            menu.push(item(id("new-subgroup"), "Move Tab to New Sub-group\u{2026}", true));
        }
        if c.group.is_some() {
            menu.push(item(id("rename-group"), "Rename Group\u{2026}", true));
            menu.push(item(id("remove-group"), "Remove Tab from Group", true));
        }
    }
    separate(&mut menu);
    if let Some(t) = &targets {
        menu.push(item(multi_id("save-multi"), &format!("Save {} Tabs as Window Arrangement\u{2026}", t.indexes.len()), true));
        separate(&mut menu);
        menu.push(item(multi_id("color-multi"), "Tab Color", true));
    } else {
        menu.push(item(id("save"), "Save Tab as Window Arrangement", true));
        separate(&mut menu);
        menu.push(item(id("color"), "Tab Color", true));
    }
    menu
}

/// A group chip's context menu (`PT:9427-9478`), without nesting items.
pub fn group_menu(group: &str, collapsed: bool, whole_window: bool, vertical: bool) -> Vec<Entry> {
    group_menu_with_nesting(group, collapsed, whole_window, vertical, &[], false)
}

/// A group chip's context menu with optional "Move Group Into" targets and "Move Group Out of
/// Parent Group" (`PT:9427-9478`).
pub fn group_menu_with_nesting(group: &str, collapsed: bool, whole_window: bool, vertical: bool, move_into_targets: &[(String, String)], has_parent: bool) -> Vec<Entry> {
    group_menu_with_options(group, collapsed, whole_window, vertical, move_into_targets, has_parent, false)
}

/// Group chip context menu with search-mode disabling (`PT tabActionsDisabledDuringSearch`).
pub fn group_menu_with_options(
    group: &str,
    collapsed: bool,
    whole_window: bool,
    vertical: bool,
    move_into_targets: &[(String, String)],
    has_parent: bool,
    searching: bool,
) -> Vec<Entry> {
    let id = |action: &str| format!("{GROUP_PREFIX}{action}:{group}");
    let on = |action: &str, label: &str| item(id(action), label, true);
    let act = |action: &str, label: &str| item(id(action), label, !searching);
    let mut menu = vec![
        on("new-tab", "New Tab in Group"),
        Entry::Separator,
        if collapsed { act("expand", "Expand Group") } else { item(id("collapse"), "Collapse Group", !whole_window && !searching) },
        Entry::Separator,
        on("rename", "Rename Group\u{2026}"),
        on("color", "Group Color"),
        Entry::Separator,
        act("duplicate", "Duplicate Group"),
        act("move-window", "Move Group to New Window"),
    ];
    if !move_into_targets.is_empty() {
        let entries = move_into_targets
            .iter()
            .map(|(pid, name)| {
                let label = if name.is_empty() { "Unnamed Group".to_string() } else { name.clone() };
                Entry::Item { id: format!("{GROUP_PREFIX}move-into:{group}:{pid}"), label, enabled: !searching, checked: None }
            })
            .collect();
        menu.push(Entry::Submenu { label: "Move Group Into".into(), entries });
    }
    if has_parent {
        menu.push(act("move-out", "Move Group Out of Parent Group"));
    }
    menu.extend([
        act("save", "Save Group as Window Arrangement\u{2026}"),
        Entry::Separator,
        act("ungroup", "Remove All Tabs from Group"),
        Entry::Separator,
        act("close", "Close Group"),
        act("close-others", "Close Other Tabs"),
        act("close-right", if vertical { "Close Tabs Below" } else { "Close Tabs to the Right" }),
    ]);
    menu
}

/// A tab or group menu id as (action, target): the target is everything after the action (a
/// tab id, a group id, or `<tab id>:<group id>` for a join). None for any other id.
pub fn parse(id: &str) -> Option<(String, String)> {
    let rest = id.strip_prefix(GROUP_PREFIX).or_else(|| id.strip_prefix(TAB_PREFIX))?;
    let (action, target) = rest.split_once(':')?;
    Some((action.to_string(), target.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(menu: &[Entry]) -> Vec<String> {
        menu.iter()
            .map(|e| match e {
                Entry::Item { label, .. } | Entry::Submenu { label, .. } => label.clone(),
                Entry::Separator => "-".into(),
            })
            .collect()
    }

    fn find<'a>(menu: &'a [Entry], label: &str) -> &'a Entry {
        menu.iter().find(|e| matches!(e, Entry::Item { label: l, .. } | Entry::Submenu { label: l, .. } if l == label)).unwrap_or_else(|| panic!("no {label}"))
    }

    fn ctx() -> TabCtx {
        TabCtx {
            tab: 1,
            labels: vec!["a".into(), "b".into(), "c".into()],
            ids: vec![1, 2, 3],
            index: 0,
            pinned: vec![false; 3],
            tmux: false,
            vertical: false,
            group: None,
            in_subgroup: false,
            groups: Vec::new(),
            tab_groups: vec![None; 3],
            tab_parents: Vec::new(),
            tab_tmux: Vec::new(),
            multi_selected: Vec::new(),
            layout_locked: false,
            snooze: None,
            searching: false,
            sorted: false,
            hides_groups: false,
        }
    }

    fn no_doubled_separators(menu: &[Entry]) {
        assert!(!matches!(menu.first(), Some(Entry::Separator)), "no leading separator");
        assert!(!matches!(menu.last(), Some(Entry::Separator)), "no trailing separator");
        assert!(!menu.windows(2).any(|w| w[0] == Entry::Separator && w[1] == Entry::Separator), "no doubled separator");
    }

    #[test]
    fn tab_menu_follows_iterm2() {
        let menu = tab_menu(&ctx());
        assert_eq!(
            labels(&menu),
            [
                "Select", "-", "Rename Tab\u{2026}", "Edit Session\u{2026}", "-", "New Tab to the Right", "Duplicate Tab", "-", "Close Tab", "Close Other Tabs",
                "Close Tabs to the Right", "-", "Move to New Window", "Pin Tab", "-", "Add Tab to Group", "-", "Save Tab as Window Arrangement", "-",
                "Tab Color",
            ]
        );
        no_doubled_separators(&menu);
        let Entry::Submenu { entries, .. } = find(&menu, "Select") else { panic!() };
        assert_eq!(labels(entries), ["a #1", "b #2", "c #3"]);
        assert!(matches!(&entries[2], Entry::Item { id, .. } if id == "tab-menu:select:3"), "selects by tab id");
        let Entry::Submenu { entries, .. } = find(&menu, "Add Tab to Group") else { panic!() };
        assert_eq!(labels(entries), ["New Group\u{2026}"]);
        assert_eq!(find(&menu, "Tab Color"), &Entry::Item { id: "tab-menu:color:1".into(), label: "Tab Color".into(), enabled: true, checked: None });

        // One tab: no Select, no Move to New Window, no Close Other Tabs.
        let one = TabCtx { labels: vec!["a".into()], ids: vec![1], pinned: vec![false], ..ctx() };
        let menu = tab_menu(&one);
        let l = labels(&menu);
        for gone in ["Select", "Move to New Window", "Close Other Tabs", "Close Tabs to the Right"] {
            assert!(!l.contains(&gone.to_string()), "{gone}");
        }
        assert_eq!(l[..2], ["Rename Tab\u{2026}", "Edit Session\u{2026}"]);
        no_doubled_separators(&menu);

        // A side bar says Below.
        let l = labels(&tab_menu(&TabCtx { vertical: true, ..ctx() }));
        assert!(l.contains(&"New Tab Below".to_string()) && l.contains(&"Close Tabs Below".to_string()));
        assert!(!l.contains(&"New Tab to the Right".to_string()));

        // Pinned: Unpin Tab, no Move to New Window.
        let l = labels(&tab_menu(&TabCtx { pinned: vec![true, false, false], ..ctx() }));
        assert!(l.contains(&"Unpin Tab".to_string()) && !l.contains(&"Move to New Window".to_string()));
        // Close Other Tabs and Close Tabs to the Right only when unpinned tabs qualify.
        let l = labels(&tab_menu(&TabCtx { pinned: vec![false, true, true], ..ctx() }));
        assert!(!l.contains(&"Close Other Tabs".to_string()) && !l.contains(&"Close Tabs to the Right".to_string()));
        let l = labels(&tab_menu(&TabCtx { index: 2, tab: 3, ..ctx() }));
        assert!(l.contains(&"Close Other Tabs".to_string()) && !l.contains(&"Close Tabs to the Right".to_string()), "the last tab");

        // tmux: no Duplicate Tab and no pin item.
        let menu = tab_menu(&TabCtx { tmux: true, ..ctx() });
        let l = labels(&menu);
        assert!(!l.contains(&"Duplicate Tab".to_string()) && !l.contains(&"Pin Tab".to_string()));
        no_doubled_separators(&menu);

        // Grouped: the groups after New Group, checked for its own, "Untitled" for no name;
        // then Rename Group and Remove Tab from Group.
        let grouped = TabCtx { group: Some("G1".into()), groups: vec![("G1".into(), "Build".into(), false), ("G2".into(), String::new(), false)], ..ctx() };
        let menu = tab_menu(&grouped);
        let Entry::Submenu { entries, .. } = find(&menu, "Add Tab to Group") else { panic!() };
        assert_eq!(labels(entries), ["New Group\u{2026}", "-", "Build", "Untitled"]);
        assert!(matches!(&entries[2], Entry::Item { checked: Some(Check::On), id, .. } if id == "tab-menu:join:1:G1"));
        assert!(matches!(&entries[3], Entry::Item { checked: Some(Check::Off), .. }));
        let l = labels(&menu);
        let at = l.iter().position(|x| x == "Add Tab to Group").unwrap();
        assert_eq!(&l[at + 1..at + 4], ["Move Tab to New Sub-group\u{2026}", "Rename Group\u{2026}", "Remove Tab from Group"]);

        // Lock Layout disables what changes the tabs (Close Tab too, `PT:13836`).
        let menu = tab_menu(&TabCtx { layout_locked: true, ..ctx() });
        for label in ["New Tab to the Right", "Duplicate Tab", "Close Tab", "Close Other Tabs", "Close Tabs to the Right", "Move to New Window"] {
            assert!(matches!(find(&menu, label), Entry::Item { enabled: false, .. }), "{label}");
        }
        for label in ["Rename Tab\u{2026}", "Edit Session\u{2026}", "Pin Tab", "Save Tab as Window Arrangement", "Tab Color"] {
            assert!(matches!(find(&menu, label), Entry::Item { enabled: true, .. }), "{label}");
        }
        assert_eq!(parse("tab-menu:join:1:G1"), Some(("join".into(), "1:G1".into())));
        assert_eq!(parse("tab-menu:close:7"), Some(("close".into(), "7".into())));
    }

    /// f74abc16e: right-clicking a tab offers Rename Tab\u{2026}, which names the clicked tab (by id, so
    /// a tab that closes while the menu is open is never swapped for the current one), in every
    /// state of the window: Lock Layout, pinned, tmux, one tab.
    #[test]
    fn the_tab_menu_has_rename_tab() {
        let at = |c: &TabCtx| {
            let menu = tab_menu(c);
            let l = labels(&menu);
            let i = l.iter().position(|x| x == "Rename Tab\u{2026}").expect("Rename Tab");
            assert_eq!(l[i + 1], "Edit Session\u{2026}", "right before Edit Session");
            assert!(i == 0 || l[i - 1] == "-", "after a separator, or first");
            menu
        };
        let menu = at(&ctx());
        assert_eq!(find(&menu, "Rename Tab\u{2026}"), &Entry::Item { id: "tab-menu:rename-tab:1".into(), label: "Rename Tab\u{2026}".into(), enabled: true, checked: None });
        assert_eq!(parse("tab-menu:rename-tab:1"), Some(("rename-tab".into(), "1".into())));
        let second = TabCtx { tab: 2, index: 1, ..ctx() };
        assert!(matches!(find(&at(&second), "Rename Tab\u{2026}"), Entry::Item { id, .. } if id == "tab-menu:rename-tab:2"));
        for c in [
            TabCtx { layout_locked: true, ..ctx() },
            TabCtx { pinned: vec![true, false, false], ..ctx() },
            TabCtx { tmux: true, ..ctx() },
            TabCtx { labels: vec!["a".into()], ids: vec![1], pinned: vec![false], ..ctx() },
        ] {
            assert!(matches!(find(&at(&c), "Rename Tab\u{2026}"), Entry::Item { enabled: true, .. }));
        }
    }

    #[test]
    fn group_menu_follows_iterm2() {
        let menu = group_menu("g", false, false, false);
        assert_eq!(
            labels(&menu),
            [
                "New Tab in Group", "-", "Collapse Group", "-", "Rename Group\u{2026}", "Group Color", "-", "Duplicate Group", "Move Group to New Window",
                "Save Group as Window Arrangement\u{2026}", "-", "Remove All Tabs from Group", "-", "Close Group", "Close Other Tabs", "Close Tabs to the Right",
            ]
        );
        assert!(matches!(find(&menu, "Collapse Group"), Entry::Item { enabled: true, id, .. } if id == "tab-group-menu:collapse:g"));
        assert!(matches!(find(&menu, "Group Color"), Entry::Item { id, .. } if id == "tab-group-menu:color:g"));
        assert!(labels(&group_menu("g", true, false, false)).contains(&"Expand Group".to_string()));
        assert!(matches!(find(&group_menu("g", false, true, false), "Collapse Group"), Entry::Item { enabled: false, .. }), "a whole-window group");
        assert_eq!(labels(&group_menu("g", false, false, true)).last().unwrap(), "Close Tabs Below");
        assert_eq!(parse("tab-group-menu:collapse:g"), Some(("collapse".into(), "g".into())));
        assert_eq!(parse("tab-overflow:3"), None);
    }

    #[test]
    fn the_menu_has_move_tab_to_new_subgroup() {
        let top = TabCtx {
            group: Some("P".into()),
            in_subgroup: false,
            groups: vec![("P".into(), "Work".into(), false), ("S".into(), "Sub".into(), true)],
            ..ctx()
        };
        let l = labels(&tab_menu(&top));
        let at = l.iter().position(|x| x == "Add Tab to Group").unwrap();
        assert_eq!(l[at + 1], "Move Tab to New Sub-group\u{2026}");
        let top_menu = tab_menu(&top);
        let Entry::Submenu { entries, .. } = find(&top_menu, "Add Tab to Group") else { panic!() };
        assert_eq!(labels(entries), ["New Group\u{2026}", "-", "Work", "  Sub"]);

        // Already in a sub-group or ungrouped: no Move Tab to New Sub-group.
        let sub = TabCtx { group: Some("S".into()), in_subgroup: true, ..top.clone() };
        assert!(!labels(&tab_menu(&sub)).contains(&"Move Tab to New Sub-group\u{2026}".to_string()));
        assert!(!labels(&tab_menu(&ctx())).contains(&"Move Tab to New Sub-group\u{2026}".to_string()));
    }

    #[test]
    fn group_menu_moves_in_and_out() {
        let targets = vec![("P".into(), "Work".into()), ("Q".into(), String::new())];
        let menu = group_menu_with_nesting("S", false, false, false, &targets, true);
        let l = labels(&menu);
        let after = l.iter().position(|x| x == "Move Group to New Window").unwrap();
        assert_eq!(l[after + 1], "Move Group Into");
        assert_eq!(l[after + 2], "Move Group Out of Parent Group");
        let Entry::Submenu { entries, .. } = find(&menu, "Move Group Into") else { panic!() };
        assert_eq!(labels(entries), ["Work", "Unnamed Group"]);
        assert_eq!(parse("tab-group-menu:move-into:S:P"), Some(("move-into".into(), "S:P".into())));
        assert_eq!(parse("tab-group-menu:move-out:S"), Some(("move-out".into(), "S".into())));

        // Top-level group with no targets: neither item appears.
        let plain = group_menu_with_nesting("P", false, false, false, &[], false);
        assert!(!labels(&plain).contains(&"Move Group Into".to_string()));
        assert!(!labels(&plain).contains(&"Move Group Out of Parent Group".to_string()));
    }

    #[test]
    fn multi_tab_context_menu_offers_add_and_remove_with_mixed_state() {
        // Tabs: 1 (in P), 2 (in S, sub-group of P), 3 (ungrouped), 4 (in Q).
        // Selected: [1, 2, 3]; right-clicked on 2 (in S).
        let c = TabCtx {
            tab: 2,
            labels: vec!["a".into(), "b".into(), "c".into(), "d".into()],
            ids: vec![1, 2, 3, 4],
            index: 1,
            pinned: vec![false; 4],
            group: Some("S".into()),
            in_subgroup: true,
            groups: vec![("P".into(), "Parent".into(), false), ("S".into(), "Sub".into(), true), ("Q".into(), "AllIn".into(), false)],
            multi_selected: vec![1, 2, 3],
            tab_groups: vec![Some("P".into()), Some("S".into()), None, Some("Q".into())],
            ..ctx()
        };
        let menu = tab_menu(&c);
        let l = labels(&menu);
        assert!(l.contains(&"Add Tabs to Group".to_string()));
        assert!(!l.contains(&"Add Tab to Group".to_string()));
        assert!(!l.contains(&"Move Tab to New Sub-group\u{2026}".to_string()));
        assert!(l.contains(&"Rename Group\u{2026}".to_string()));
        assert!(l.contains(&"Remove Tabs from Group".to_string()));

        let Entry::Submenu { entries, .. } = find(&menu, "Add Tabs to Group") else { panic!() };
        assert_eq!(labels(entries), ["New Group\u{2026}", "-", "Parent", "  Sub", "AllIn"]);
        assert!(matches!(&entries[0], Entry::Item { id, .. } if id == "tab-menu:new-group-multi:2:1,2,3"));
        // P has 1 of 3 selected -> Mixed; S has 1 of 3 -> Mixed; Q has 0 of 3 -> Off.
        assert!(matches!(&entries[2], Entry::Item { checked: Some(Check::Mixed), id, .. } if id == "tab-menu:join-multi:2:1,2,3:P"));
        assert!(matches!(&entries[3], Entry::Item { checked: Some(Check::Mixed), label, .. } if label == "  Sub"));
        assert!(matches!(&entries[4], Entry::Item { checked: Some(Check::Off), .. }));

        // When every selected tab is in the same group, that group's item is On.
        let all_in_p = TabCtx {
            multi_selected: vec![1, 2],
            tab_groups: vec![Some("P".into()), Some("P".into()), None, Some("Q".into())],
            ..c.clone()
        };
        let m_on = tab_menu(&all_in_p);
        let Entry::Submenu { entries, .. } = find(&m_on, "Add Tabs to Group") else { panic!() };
        assert!(matches!(&entries[2], Entry::Item { checked: Some(Check::On), .. }));

        // When no selected tab is grouped, Remove Tabs from Group does not appear.
        let none_grouped = TabCtx {
            tab: 1,
            index: 0,
            group: None,
            in_subgroup: false,
            multi_selected: vec![1, 2],
            tab_groups: vec![None, None, None, None],
            ..c.clone()
        };
        assert!(!labels(&tab_menu(&none_grouped)).contains(&"Remove Tabs from Group".to_string()));

        // Right-clicking outside the selection shows the single-tab menu.
        let outside = TabCtx { tab: 4, index: 3, group: Some("Q".into()), in_subgroup: false, ..c };
        let l_out = labels(&tab_menu(&outside));
        assert!(l_out.contains(&"Add Tab to Group".to_string()));
        assert!(!l_out.contains(&"Add Tabs to Group".to_string()));
    }

    #[test]
    fn snooze_submenu_items_match_iterm2() {
        // Without an active status, Snooze is omitted.
        assert!(!labels(&tab_menu(&ctx())).contains(&"Snooze".to_string()));

        // Awake tab with active status: 7 items, Until Status Changes unchecked.
        let awake = TabCtx { snooze: Some(SnoozeState { snoozed: false, until: None }), ..ctx() };
        let menu = tab_menu(&awake);
        let l = labels(&menu);
        let pin_idx = l.iter().position(|x| x == "Pin Tab").unwrap();
        assert_eq!(l[pin_idx + 1], "Snooze", "Snooze sits right after Pin Tab");
        let Entry::Submenu { entries, .. } = find(&menu, "Snooze") else { panic!() };
        assert_eq!(
            labels(entries),
            ["Until Status Changes", "For 15 Minutes", "For 30 Minutes", "For 1 Hour", "For 2 Hours", "For 4 Hours", "Custom\u{2026}"]
        );
        assert!(matches!(&entries[0], Entry::Item { checked: Some(Check::Off), .. }));

        // Indefinitely snoozed: Until Status Changes checked, separator, Un-snooze.
        let indef = TabCtx { snooze: Some(SnoozeState { snoozed: true, until: None }), ..ctx() };
        let menu = tab_menu(&indef);
        let Entry::Submenu { entries, .. } = find(&menu, "Snooze") else { panic!() };
        assert_eq!(
            labels(entries),
            ["Until Status Changes", "For 15 Minutes", "For 30 Minutes", "For 1 Hour", "For 2 Hours", "For 4 Hours", "Custom\u{2026}", "-", "Un-snooze"]
        );
        assert!(matches!(&entries[0], Entry::Item { checked: Some(Check::On), .. }));

        // Timed snooze: Until Status Changes unchecked, separator, disabled Snoozed until <time>, Un-snooze.
        let timed = TabCtx { snooze: Some(SnoozeState { snoozed: true, until: Some("3:45 PM".into()) }), ..ctx() };
        let menu = tab_menu(&timed);
        let Entry::Submenu { entries, .. } = find(&menu, "Snooze") else { panic!() };
        assert_eq!(
            labels(entries),
            ["Until Status Changes", "For 15 Minutes", "For 30 Minutes", "For 1 Hour", "For 2 Hours", "For 4 Hours", "Custom\u{2026}", "-", "Snoozed until 3:45 PM", "Un-snooze"]
        );
        assert!(matches!(&entries[0], Entry::Item { checked: Some(Check::Off), .. }));
        assert!(matches!(&entries[8], Entry::Item { enabled: false, .. }));
        assert!(matches!(&entries[9], Entry::Item { id, enabled: true, .. } if id == "tab-menu:unsnooze:1"));

        // Action duration mapping and ID parsing.
        assert_eq!(snooze_action_duration("snooze-until-change"), Some(None));
        assert_eq!(snooze_action_duration("snooze-15m"), Some(Some(std::time::Duration::from_secs(900))));
        assert_eq!(snooze_action_duration("snooze-30m"), Some(Some(std::time::Duration::from_secs(1800))));
        assert_eq!(snooze_action_duration("snooze-1h"), Some(Some(std::time::Duration::from_secs(3600))));
        assert_eq!(snooze_action_duration("snooze-2h"), Some(Some(std::time::Duration::from_secs(7200))));
        assert_eq!(snooze_action_duration("snooze-4h"), Some(Some(std::time::Duration::from_secs(14400))));
        assert_eq!(snooze_action_duration("snooze-custom"), None);
        assert_eq!(parse("tab-menu:snooze-15m:7"), Some(("snooze-15m".into(), "7".into())));
        assert_eq!(parse("tab-menu:unsnooze:7"), Some(("unsnooze".into(), "7".into())));
    }

    #[test]
    fn search_and_sort_disable_mutating_menu_items() {
        // A sort alone shows the window's groups: pinning works, Close Tabs Below does not.
        let sorted = tab_menu(&TabCtx { sorted: true, vertical: true, ..ctx() });
        assert!(matches!(find(&sorted, "Pin Tab"), Entry::Item { enabled: true, .. }));
        assert!(matches!(find(&sorted, "Close Tabs Below"), Entry::Item { enabled: false, .. }));
        assert!(matches!(find(&sorted, "Close Other Tabs"), Entry::Item { enabled: true, .. }));
        // Sections replace the groups: no pinning.
        let sectioned = tab_menu(&TabCtx { sorted: true, hides_groups: true, vertical: true, ..ctx() });
        assert!(matches!(find(&sectioned, "Pin Tab"), Entry::Item { enabled: false, .. }));
        assert!(matches!(find(&sectioned, "Close Tabs Below"), Entry::Item { enabled: false, .. }));

        let searching = tab_menu(&TabCtx { searching: true, vertical: true, ..ctx() });
        assert!(matches!(find(&searching, "Pin Tab"), Entry::Item { enabled: false, .. }));
        assert!(matches!(find(&searching, "Close Other Tabs"), Entry::Item { enabled: false, .. }));
        assert!(matches!(find(&searching, "Close Tabs Below"), Entry::Item { enabled: false, .. }));
        assert!(matches!(find(&searching, "Close Tab"), Entry::Item { enabled: true, .. }));

        let gmenu = group_menu_with_options("g1", false, false, true, &[("p1".into(), "Parent".into())], true, true);
        for disabled_label in ["Collapse Group", "Duplicate Group", "Move Group to New Window", "Close Group", "Close Other Tabs", "Close Tabs Below", "Remove All Tabs from Group", "Move Group Out of Parent Group"] {
            assert!(matches!(find(&gmenu, disabled_label), Entry::Item { enabled: false, .. }), "{disabled_label}");
        }
        assert!(matches!(find(&gmenu, "New Tab in Group"), Entry::Item { enabled: true, .. }));
        assert!(matches!(find(&gmenu, "Rename Group\u{2026}"), Entry::Item { enabled: true, .. }));
    }

    #[test]
    fn menu_acts_on_all_selected_tabs() {
        // Tabs [1, 2, 3, 4], with [1, 3] selected and right-click on 3 (active is 0/1).
        let c = TabCtx {
            tab: 3,
            labels: vec!["a".into(), "b".into(), "c".into(), "d".into()],
            ids: vec![1, 2, 3, 4],
            index: 2,
            pinned: vec![false; 4],
            multi_selected: vec![1, 3],
            tab_groups: vec![None; 4],
            ..ctx()
        };
        let menu = tab_menu(&c);
        let l = labels(&menu);
        assert!(l.contains(&"Close 2 Tabs".to_string()));
        assert!(l.contains(&"Duplicate 2 Tabs".to_string()));
        assert!(l.contains(&"Close Other Tabs".to_string()));
        assert!(l.contains(&"Move 2 Tabs to New Window".to_string()));
        assert!(l.contains(&"Pin 2 Tabs".to_string()));
        assert!(l.contains(&"Save 2 Tabs as Window Arrangement\u{2026}".to_string()));
        assert!(l.contains(&"Tab Color".to_string()));
        // Single-tab items still act on the right-clicked tab.
        assert!(matches!(find(&menu, "Rename Tab\u{2026}"), Entry::Item { id, .. } if id == "tab-menu:rename-tab:3"));
        assert!(matches!(find(&menu, "Close Tabs to the Right"), Entry::Item { id, .. } if id == "tab-menu:close-right:3"));
        // Color carries the selected tab ids.
        assert!(matches!(find(&menu, "Tab Color"), Entry::Item { id, .. } if id == "tab-menu:color-multi:3:1,3"));
        // A selection containing a pinned tab disables Move N Tabs to New Window (does not fall back to single tab).
        let with_pinned = TabCtx {
            tab: 3,
            index: 2,
            pinned: vec![true, false, false, false],
            multi_selected: vec![1, 3],
            ..c.clone()
        };
        let pm = tab_menu(&with_pinned);
        assert!(matches!(find(&pm, "Move 2 Tabs to New Window"), Entry::Item { enabled: false, .. }));
        assert!(matches!(find(&pm, "Pin 1 Tab"), Entry::Item { id, enabled: true, .. } if id.starts_with("tab-menu:pin-multi:")));
        let pm_pinned = TabCtx { tab: 1, index: 0, ..with_pinned };
        assert!(matches!(find(&tab_menu(&pm_pinned), "Unpin 1 Tab"), Entry::Item { id, enabled: true, .. } if id.starts_with("tab-menu:pin-multi:")));
    }

    #[test]
    fn menu_on_selection_skips_closed_tabs() {
        // Menu snapshotted [10, 20, 30]; tab 20 closed before the user picked an item.
        let open = vec![10u64, 30, 40];
        let surviving = resolve_surviving_ids(&[10, 20, 30], &open);
        assert_eq!(surviving, vec![10, 30]);
        assert_eq!(parse_multi("30:10,20,30"), Some((30, vec![10, 20, 30])));
        assert_eq!(parse_multi_join("30:10,20,30:grp-1"), Some((30, vec![10, 20, 30], "grp-1".into())));
        // If all snapshotted tabs closed, nothing survives.
        assert_eq!(resolve_surviving_ids(&[10, 20], &[40]), Vec::<u64>::new());
    }

    #[test]
    fn group_multi_menu_actions_snapshot_selected_ids() {
        let c = TabCtx {
            tab: 20,
            labels: vec!["a".into(), "b".into(), "c".into()],
            ids: vec![10, 20, 30],
            index: 1,
            pinned: vec![false; 3],
            group: Some("G1".into()),
            groups: vec![("G1".into(), "One".into(), false), ("G2".into(), "Two".into(), false)],
            tab_groups: vec![Some("G1".into()), Some("G1".into()), None],
            multi_selected: vec![10, 20],
            ..ctx()
        };
        let menu = tab_menu(&c);
        let Entry::Submenu { entries, .. } = find(&menu, "Add Tabs to Group") else { panic!() };
        assert_eq!(entries[0], Entry::Item {
            id: "tab-menu:new-group-multi:20:10,20".into(),
            label: "New Group\u{2026}".into(),
            enabled: true,
            checked: None,
        });
        assert_eq!(entries[3], Entry::Item {
            id: "tab-menu:join-multi:20:10,20:G2".into(),
            label: "Two".into(),
            enabled: true,
            checked: Some(Check::Off),
        });
        assert_eq!(find(&menu, "Remove Tabs from Group"), &Entry::Item {
            id: "tab-menu:remove-group-multi:20:10,20".into(),
            label: "Remove Tabs from Group".into(),
            enabled: true,
            checked: None,
        });
        let Entry::Item { id: new_id, .. } = &entries[0] else { panic!() };
        let (act, tgt) = parse(new_id).unwrap();
        assert_eq!(act, "new-group-multi");
        assert_eq!(parse_multi(&tgt), Some((20, vec![10, 20])));
        let Entry::Item { id: join_id, .. } = &entries[3] else { panic!() };
        let (jact, jtgt) = parse(join_id).unwrap();
        assert_eq!(jact, "join-multi");
        assert_eq!(parse_multi_join(&jtgt), Some((20, vec![10, 20], "G2".into())));

        // When multi_selected contains stale IDs so only one member exists in c.ids, fall back to single-tab Add Tab to Group.
        let stale = TabCtx { multi_selected: vec![20, 999], ..c };
        let sm = tab_menu(&stale);
        let sl = labels(&sm);
        assert!(sl.contains(&"Add Tab to Group".to_string()));
        assert!(!sl.contains(&"Add Tabs to Group".to_string()));
    }
}
