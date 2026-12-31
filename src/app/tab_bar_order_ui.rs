//! App wiring for vertical tab bar search, Status/Directory sort order, 2-second pointer-hold
//! snapshots, order button popup menu, display-order shortcuts (`Cmd+N`), and keyboard/IME routing
//! (`iTerm2 TabBarSearchController` / `TabBarOrderController`).

use super::*;
use crate::tab_bar_order::{
    self, OrderResult, OrderTab, SearchTab, TabGroupBy, TabSortBy, adjacent_visible_in_manual,
    adjacent_visible_in_order, move_order_searching, move_order_sorted,
    replacement_index_in_manual, replacement_index_in_order, tabs_in_display_order,
};
use std::sync::OnceLock;
use winit::keyboard::{Key, NamedKey};

const ORDER_MENU_PREFIX: &str = "tab-bar-order:";
const SORT_MENU_PREFIX: &str = "tab-bar-sort:";
static CACHED_HOME_DIR: OnceLock<Option<String>> = OnceLock::new();

fn cached_home_dir() -> Option<&'static str> {
    CACHED_HOME_DIR
        .get_or_init(|| crate::platform::paths::home_dir().and_then(|p| p.to_str().map(str::to_string)))
        .as_deref()
}

impl App {
    /// True when the window currently has a vertical (left or right) tab bar available.
    pub(super) fn vertical_tab_bar_available(&self) -> bool {
        self.tab_bar_visible() && tab_position::vertical(self.tab_position())
    }

    /// True when the vertical tab bar's order can differ from the window's: it groups tabs by
    /// Status or Directory, or sorts them (`tabBarIsSorted`).
    pub(super) fn tab_bar_is_sorted(&self) -> bool {
        self.tab_bar_order.reorders_tabs() && self.vertical_tab_bar_available()
    }

    /// True when sections take the place of the window's tab groups (`tabBarHidesTabGroups`).
    pub(super) fn tab_bar_hides_groups(&self) -> bool {
        self.tab_bar_order.hides_tab_groups() && self.vertical_tab_bar_available()
    }

    /// True when the vertical tab bar has a non-empty active search query.
    pub(super) fn is_searching_tab_bar(&self) -> bool {
        self.tab_bar_order.is_searching() && self.vertical_tab_bar_available()
    }

    /// Clears vertical bar search/focus/applied snapshots when the vertical tab bar hides or
    /// moves to a horizontal edge (`PT tabBarSearchBecameUnavailable`).
    pub(super) fn sync_tab_bar_availability(&mut self) {
        if self.vertical_tab_bar_available() {
            return;
        }
        let had_search = !self.tab_bar_order.search_query.is_empty();
        let had_focus = self.tab_search_focused;
        let had_applied = !self.tab_bar_order.applied_tab_ids().is_empty()
            || !self.tab_bar_order.cached_section_inputs.is_empty();
        if had_search {
            self.tab_bar_order.clear_search();
        }
        self.tab_search_focused = false;
        self.tab_search_keys.clear();
        if had_applied {
            self.tab_bar_order.forget_applied();
        }
        if had_search || had_focus || had_applied {
            self.tab_bar_cache = None;
            self.invalidate_tab_bar_scene();
            self.redraw();
        }
    }

    /// Sets the window's vertical tab bar order mode and invalidates the tab bar scene.
    pub(super) fn set_tab_bar_order(&mut self, mode: TabGroupBy) {
        if self.tab_bar_order.mode == mode {
            return;
        }
        self.tab_bar_order.set_mode(mode);
        // The bar shows groups again: the selected tab is never in a collapsed one.
        self.expand_selected_group();
        self.tab_keep_selected = true;
        self.tab_bar_cache = None;
        self.invalidate_tab_bar_scene();
        self.redraw();
    }

    /// Sets how the vertical tab bar sorts tabs within each section, and which way.
    pub(super) fn set_tab_bar_sort(&mut self, sort: TabSortBy, reversed: bool) {
        if !self.tab_bar_order.set_sort(sort, reversed) {
            return;
        }
        self.tab_keep_selected = true;
        self.tab_bar_cache = None;
        self.invalidate_tab_bar_scene();
        self.redraw();
    }

    /// Clears the vertical search query, optionally returning keyboard focus to the terminal.
    pub(super) fn clear_tab_bar_search(&mut self, unfocus: bool) {
        let query_was = !self.tab_bar_order.search_query.is_empty();
        let focus_was = self.tab_search_focused;
        self.tab_bar_order.clear_search();
        if unfocus {
            self.tab_search_focused = false;
        }
        if query_was {
            self.expand_selected_group();
        }
        if query_was || (unfocus && focus_was) {
            self.tab_keep_selected = true;
            self.tab_bar_cache = None;
            self.invalidate_tab_bar_scene();
            self.redraw();
        }
    }

    /// Called whenever `self.tab_bar_order.search_query` changes from typing, IME, or paste.
    pub(super) fn on_tab_bar_search_changed(&mut self) {
        self.tab_bar_order.reset_search_snapshot();
        // A search that just ended opens the selected tab's group (`updateTabGroupsForSearch`).
        self.expand_selected_group();
        if !self.tab_bar_order.is_searching() && !self.tab_bar_order.reorders_tabs() {
            self.tab_bar_order.forget_applied();
        }
        self.tab_keep_selected = true;
        self.tab_bar_cache = None;
        self.invalidate_tab_bar_scene();
        self.redraw();
    }

    /// Gives keyboard focus to or removes it from the vertical `"Search Tabs"` field.
    pub(super) fn set_tab_search_focused(&mut self, focused: bool) {
        let focused = focused && self.vertical_tab_bar_available();
        if self.tab_search_focused == focused {
            return;
        }
        self.tab_search_focused = focused;
        if focused {
            self.belt.focus = None;
            self.ime_cancel();
        }
        self.tab_bar_cache = None;
        self.invalidate_tab_bar_scene();
        self.redraw();
    }

    /// Pops the Group By menu (`None`, `Status`, `Directory`) at the pointer.
    pub(super) fn show_tab_bar_order_menu(&mut self) {
        let Some(hwnd) = self.popup_hwnd() else { return };
        let menu = muda::Menu::new();
        let mut results = Vec::new();
        for mode in TabGroupBy::ALL {
            let item = muda::CheckMenuItem::with_id(
                format!("{ORDER_MENU_PREFIX}{}", mode.as_int()),
                mode.label(),
                true,
                mode == self.tab_bar_order.mode,
                None,
            );
            results.push(menu.append(&item));
        }
        if let Some(Err(e)) = results.into_iter().find(Result::is_err) {
            self.banners.set("menu", format!("Tab group menu: {e}"));
        }
        crate::platform::chrome::popup(&menu, hwnd, None);
        self.popup_menu = Some(menu);
    }

    /// Pops the Sort By menu (Unsorted; Name; Recently Used, Last Output, Creation Time; Unread
    /// First). The chosen sort shows which way it runs: an arrow down for its usual direction,
    /// up when reversed.
    pub(super) fn show_tab_bar_sort_menu(&mut self) {
        let Some(hwnd) = self.popup_hwnd() else { return };
        let menu = muda::Menu::new();
        let mut results = Vec::new();
        for sort in TabSortBy::MENU {
            if sort.separator_before() {
                results.push(menu.append(&muda::PredefinedMenuItem::separator()));
            }
            let chosen = sort == self.tab_bar_order.sort;
            let title = match (chosen && sort != TabSortBy::Manual, self.tab_bar_order.reversed) {
                (true, true) => format!("{}  \u{2191}", sort.label()),
                (true, false) => format!("{}  \u{2193}", sort.label()),
                _ => sort.label().to_string(),
            };
            let item = muda::CheckMenuItem::with_id(format!("{SORT_MENU_PREFIX}{}", sort.as_int()), title, true, chosen, None);
            results.push(menu.append(&item));
        }
        if let Some(Err(e)) = results.into_iter().find(Result::is_err) {
            self.banners.set("menu", format!("Tab sort menu: {e}"));
        }
        crate::platform::chrome::popup(&menu, hwnd, None);
        self.popup_menu = Some(menu);
    }

    /// Handles a pick from `show_tab_bar_order_menu` or `show_tab_bar_sort_menu`.
    pub(super) fn tab_bar_order_picked(&mut self, id: &str) -> bool {
        if let Some(raw) = id.strip_prefix(ORDER_MENU_PREFIX) {
            if let Ok(n) = raw.parse::<i64>() {
                self.set_tab_bar_order(TabGroupBy::from_int(n).unwrap_or_default());
            }
            return true;
        }
        let Some(raw) = id.strip_prefix(SORT_MENU_PREFIX) else {
            return false;
        };
        if let Some(picked) = raw.parse::<i64>().ok().and_then(TabSortBy::from_int) {
            let (sort, reversed) = tab_bar_order::pick_sort(self.tab_bar_order.sort, self.tab_bar_order.reversed, picked);
            self.set_tab_bar_sort(sort, reversed);
        }
        true
    }

    /// The window's current Group By, Sort By and direction applied to `tabs`.
    fn apply_current_order(&self, tabs: &[OrderTab], patterns: &[&str]) -> OrderResult {
        let o = &self.tab_bar_order;
        tab_bar_order::apply_order(o.mode, tabs, o.sort, o.reversed, patterns, cached_home_dir())
    }

    /// Collects live ordering metadata and pattern names for the current window's tabs.
    pub(super) fn tab_order_inputs(&self) -> (Vec<OrderTab>, Vec<String>) {
        let by_dir = self.tab_bar_order.mode == TabGroupBy::Directory;
        let by_status = self.tab_bar_order.mode == TabGroupBy::Status;
        let sort = self.tab_bar_order.sort;
        let html = self.globals.bool("HTMLTabTitles");
        let patterns = if by_status { self.status_patterns() } else { Vec::new() };
        let mru = self.mru.order();
        let micros = |t: Instant| t.saturating_duration_since(self.started).as_micros() as u64;
        let pattern_names: Vec<String> = patterns.iter().map(|p| p.pattern.clone()).collect();
        let tabs = self
            .tabs
            .iter()
            .map(|t| {
                let status_priority = if !by_status {
                    0
                } else {
                    let panes = t.layout.panes();
                    let st = self.resolved_tab_status_with(&panes, t.focused(), &patterns);
                    crate::status_tool::priority(st.as_ref().and_then(|s| s.status.as_deref()), &patterns)
                };
                let snoozed = by_status && self.is_tab_snoozed(t);
                let directory = if by_dir {
                    self.panes.get(&t.focused()).and_then(|p| p.own().shell().cwd.clone())
                } else {
                    None
                };
                // The tab's own group: a run of tabs that share it sorts together, and a move stays in it.
                let group = t.group.as_ref().filter(|g| !g.id.is_empty()).map(|g| format!("{}/{}", g.parent_id().unwrap_or(""), g.id));
                let panes = t.layout.panes();
                let title = if sort == TabSortBy::Name {
                    let raw = crate::tab_layout::tab_title(self.tmux_tab_label(t.focused()), self.tab_title_text(t), || self.session_title(t.focused()));
                    tab_layout::plain_title(&raw, html)
                } else {
                    String::new()
                };
                let last_used = mru.iter().position(|&id| id == t.id).map_or(0, |p| (mru.len() - p) as u64);
                let last_output = panes
                    .iter()
                    .filter_map(|id| self.activity.get(id).and_then(|a| a.last_output()))
                    .max()
                    .or_else(|| panes.iter().filter_map(|id| self.panes.get(id).map(|p| p.created_at)).min())
                    .map_or(0, micros);
                // The tab was created with its first session.
                let created = panes
                    .iter()
                    .filter_map(|id| self.panes.get(id).map(|p| p.original_creation()))
                    .min()
                    .and_then(|c| c.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_micros() as u64);
                // What colors a background tab's title until it is seen: output, idle, or a bell.
                let (new_output, idle) = self.activity_icons(&panes);
                let unread = new_output || idle || panes.iter().any(|id| self.bell_icons.contains(id));
                OrderTab { key: t.id, pinned: t.pinned, status_priority, snoozed, directory, group, title, created, last_output, last_used, unread }
            })
            .collect();
        (tabs, pattern_names)
    }

    /// Collects live plain `(tab_id, title, subtitle)` and `SearchTab` metadata once per frame
    /// when search is active, avoiding `TabLook` reconstruction.
    fn collect_live_search_inputs(&self) -> (Vec<(u64, String, String)>, Vec<SearchTab>) {
        let html = self.globals.bool("HTMLTabTitles");
        let show_on_tabs = self.globals.bool(crate::status_tool::SUBTITLE_KEY);
        let patterns = if show_on_tabs { self.status_patterns() } else { Vec::new() };
        let mut live_texts = Vec::with_capacity(self.tabs.len());
        let mut search_tabs = Vec::with_capacity(self.tabs.len());
        for (idx, t) in self.tabs.iter().enumerate() {
            let raw_title = crate::tab_layout::tab_title(
                self.tmux_tab_label(t.focused()),
                self.tab_title_text(t),
                || self.session_title(t.focused()),
            );
            let title = tab_layout::plain_title(&raw_title, html);
            let status = if show_on_tabs {
                let panes = t.layout.panes();
                self.resolved_tab_status_with(&panes, t.focused(), &patterns)
                    .and_then(|s| s.status.filter(|st| !st.is_empty()))
                    .map(|s| crate::status_tool::display_status(&s))
            } else {
                None
            };
            let subtitle = crate::tab_layout::subtitle_text(&self.subtitle_text(t.focused()), status.as_deref(), show_on_tabs);
            let mut texts = vec![title.clone()];
            if !subtitle.is_empty() {
                texts.push(subtitle.clone());
            }
            if self.tab_content_config.enabled
                && let Some(lines) = self.rich_tab_lines.get(idx)
            {
                for line in lines {
                    let text = line.visible_text();
                    if !text.trim().is_empty() {
                        texts.push(text);
                    }
                }
            }
            let mut group_names = Vec::new();
            if let Some(g) = t.group.as_ref().filter(|g| !g.id.is_empty()) {
                if !g.name.is_empty() {
                    group_names.push(g.name.clone());
                }
                if let Some(p) = g.parent.as_ref().filter(|p| !p.name.is_empty()) {
                    group_names.push(p.name.clone());
                }
            }
            live_texts.push((t.id, title, subtitle));
            search_tabs.push(SearchTab {
                texts,
                group_names,
                group_id: t.group.as_ref().filter(|g| !g.id.is_empty()).map(|g| g.id.clone()),
                parent_group_id: t.group.as_ref().and_then(|g| g.parent_id()).filter(|p| !p.is_empty()).map(str::to_string),
                hidden: t.group.as_ref().is_some_and(|g| g.hidden()),
                parent_collapsed: t.group.as_ref().and_then(|g| g.parent.as_ref()).is_some_and(|p| p.collapsed),
            });
        }
        (live_texts, search_tabs)
    }

    /// Updates `self.tab_bar_order` snapshots before building `TabLook`s so `TabLook.number` and
    /// `Bar` geometry stay in sync on the very first frame after `set_mode` or re-sorting.
    pub(super) fn refresh_tab_bar_view_for_frame(&mut self) {
        let now = Instant::now();
        let dragging = self.any_tab_drag();
        self.tab_bar_order.set_drag_hold(dragging);
        let searching = self.tab_bar_order.is_searching();
        let (live_texts, search_tabs) = if searching {
            self.collect_live_search_inputs()
        } else {
            (
                Vec::new(),
                self.tabs
                    .iter()
                    .map(|t| SearchTab {
                        texts: Vec::new(),
                        group_names: Vec::new(),
                        group_id: t.group.as_ref().filter(|g| !g.id.is_empty()).map(|g| g.id.clone()),
                        parent_group_id: t.group.as_ref().and_then(|g| g.parent_id()).filter(|p| !p.is_empty()).map(str::to_string),
                        hidden: t.group.as_ref().is_some_and(|g| g.hidden()),
                        parent_collapsed: t.group.as_ref().and_then(|g| g.parent.as_ref()).is_some_and(|p| p.collapsed),
                    })
                    .collect(),
            )
        };
        let (order_tabs, pattern_names) = if !self.tab_bar_order.reorders_tabs() {
            (
                self.tabs
                    .iter()
                    .map(|t| OrderTab {
                        key: t.id,
                        pinned: t.pinned,
                        status_priority: 0,
                        snoozed: false,
                        ..Default::default()
                    })
                    .collect(),
                Vec::new(),
            )
        } else {
            self.tab_order_inputs()
        };
        let pattern_refs: Vec<&str> = pattern_names.iter().map(String::as_str).collect();
        let _ = self.tab_bar_order.build_view(
            true,
            &order_tabs,
            &live_texts,
            &search_tabs,
            &pattern_refs,
            cached_home_dir(),
            now,
            true,
        );
    }

    /// Applies the precomputed `tab_bar_order.cached_search` (respecting the 2-second pointer-hold
    /// snapshot) to `TabInput` items without re-running `apply_search`.
    pub(super) fn tab_inputs_with_search(&self, base: Vec<tab_layout::TabInput>) -> Vec<tab_layout::TabInput> {
        let Some(search) = self.tab_bar_order.cached_search.as_ref() else {
            return base;
        };
        if !search.is_searching || search.hidden.len() != base.len() {
            return base;
        }
        let visible_ids: Vec<Option<&str>> = search
            .hidden
            .iter()
            .zip(&search.group_ids)
            .map(|(&h, g)| (!h).then_some(g.as_deref()).flatten())
            .collect();
        let visible_tops: Vec<Option<&str>> = search
            .hidden
            .iter()
            .enumerate()
            .map(|(i, &h)| {
                if h {
                    None
                } else {
                    search.parent_group_ids[i].as_deref().or(search.group_ids[i].as_deref())
                }
            })
            .collect();
        base.into_iter()
            .enumerate()
            .map(|(i, mut input)| {
                let hidden = search.hidden[i];
                input.hidden = hidden;
                if hidden {
                    input.group = None;
                    return input;
                }
                let Some(gid) = visible_ids[i] else {
                    input.group = None;
                    return input;
                };
                let t = &self.tabs[i];
                if let Some(g) = t.group.as_ref() {
                    let prev_same = (0..i).rev().find(|&j| !search.hidden[j]).is_some_and(|j| visible_ids[j] == Some(gid));
                    let count = visible_ids.iter().filter(|x| **x == Some(gid)).count();
                    let parent = if search.parent_group_ids[i].is_some() {
                        g.parent.as_ref().map(|p| {
                            let p_first = (0..i).rev().find(|&j| !search.hidden[j]).is_none_or(|j| visible_tops[j] != Some(p.id.as_str()));
                            let p_count = visible_tops.iter().filter(|x| **x == Some(p.id.as_str())).count();
                            tab_layout::ParentChipInput {
                                id: p.id.clone(),
                                name: p.name.clone(),
                                color: p.color,
                                collapsed: false,
                                count: p_count,
                                first: p_first,
                                attention: None,
                            }
                        })
                    } else {
                        None
                    };
                    let (name, color) = if g.id == gid {
                        (g.name.clone(), g.color)
                    } else if let Some(p) = g.parent.as_ref().filter(|p| p.id == gid) {
                        (p.name.clone(), p.color)
                    } else {
                        (g.name.clone(), g.color)
                    };
                    input.group = Some(tab_layout::ChipInput {
                        id: gid.to_string(),
                        name,
                        color,
                        collapsed: false,
                        count,
                        first: !prev_same,
                        parent,
                        attention: None,
                    });
                }
                input
            })
            .collect()
    }

    /// Returns tab indices in the order shortcuts (`Cmd+1..9`) and tab numbers follow
    /// (`PseudoTerminal+TabNumbers.swift`).
    pub(super) fn tab_indices_in_shortcut_order(&self) -> Vec<usize> {
        if !self.tab_bar_is_sorted() {
            return (0..self.tabs.len()).collect();
        }
        let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let display_ids = self.pre_removal_tab_order.as_deref().unwrap_or_else(|| self.tab_bar_order.applied_tab_ids());
        tabs_in_display_order(&ids, display_ids)
    }

    /// Captures the current display tab IDs before a tab closes so clearing its sessions' statuses
    /// cannot re-sort it away from its neighbors before `close_replacement_display` chooses the
    /// next active tab (iTerm2 `f63a8bd6d`).
    pub(super) fn capture_pre_removal_tab_order(&mut self) -> Option<Vec<u64>> {
        if !self.tab_bar_is_sorted() {
            return None;
        }
        let applied = self.tab_bar_order.applied_tab_ids();
        if !applied.is_empty() {
            return Some(applied.to_vec());
        }
        let (order_tabs, pattern_names) = self.tab_order_inputs();
        let pattern_refs: Vec<&str> = pattern_names.iter().map(String::as_str).collect();
        let result = self.apply_current_order(&order_tabs, &pattern_refs);
        Some(result.order.into_iter().filter_map(|i| self.tabs.get(i).map(|t| t.id)).collect())
    }

    /// 1-based tab number shown in `TabLook.number` for the tab at `index` (`O(1)` using
    /// `cached_display_numbers` from `refresh_tab_bar_view_for_frame`).
    pub(super) fn tab_display_number(&self, index: usize) -> usize {
        if !self.tab_bar_is_sorted() {
            return index + 1;
        }
        if self.tab_bar_order.cached_display_numbers.len() == self.tabs.len()
            && let Some(&num) = self.tab_bar_order.cached_display_numbers.get(index)
            && num > 0
        {
            return num;
        }
        self.tab_indices_in_shortcut_order()
            .iter()
            .position(|&i| i == index)
            .map_or(index + 1, |pos| pos + 1)
    }

    /// Next/Previous visible tab respecting display order when sorted and search filter visibility.
    pub(super) fn step_tab(&mut self, forward: bool) {
        let n = self.tabs.len();
        if n == 0 {
            return;
        }
        let searching = self.is_searching_tab_bar();
        let sorted = self.tab_bar_is_sorted();
        // Outside a search every tab counts (`TabBarSearchResult.navigable`), a collapsed group's
        // too: selecting one opens the group. A sorted bar goes in the order it shows.
        if !searching && !sorted {
            self.select_tab(if forward { (self.active + 1) % n } else { (self.active + n - 1) % n });
            return;
        }
        let visible = self.visible_flags_for_navigation(searching);
        let offset = if forward { 1 } else { -1 };
        let next = if sorted {
            let order = self.tab_indices_in_shortcut_order();
            adjacent_visible_in_order(&order, &visible, self.active, offset)
        } else {
            adjacent_visible_in_manual(&visible, self.active, offset)
        };
        if let Some(target) = next {
            self.select_tab(target);
        }
    }

    /// The tab a horizontal swipe reaches from the selected one: among the tabs shown, in the
    /// order a sorted bar shows them (`PT swipe`), the selected tab included even when a search hides it.
    pub(super) fn swipe_target(&self, step: crate::swipe_tabs::Step) -> Option<usize> {
        let searching = self.is_searching_tab_bar();
        let order: Vec<usize> = if self.tab_bar_is_sorted() { self.tab_indices_in_shortcut_order() } else { (0..self.tabs.len()).collect() };
        let visible = self.visible_flags_for_navigation(searching);
        let shown: Vec<usize> = order.into_iter().filter(|&i| visible.get(i).copied().unwrap_or(true) || i == self.active).collect();
        let at = shown.iter().position(|&i| i == self.active)?;
        crate::swipe_tabs::target(at, shown.len(), step).map(|p| shown[p])
    }

    pub(super) fn visible_flags_for_navigation(&self, searching: bool) -> Vec<bool> {
        resolve_nav_visible_flags(&self.tab_bar_order, self.tabs.len(), searching, || self.collect_live_search_inputs().1)
    }

    /// Computes replacement tab index before removing the active tab `closing` during search/sort
    /// modes. Returns `(replacement_post_remove_index, clear_search_needed)`.
    pub(super) fn close_replacement_display(&self, closing: usize) -> Option<(usize, bool)> {
        let searching = self.is_searching_tab_bar();
        let sorted = self.tab_bar_is_sorted();
        if (!searching && !sorted) || self.tabs.len() <= 1 || closing >= self.tabs.len() {
            return None;
        }
        let visible = self.visible_flags_for_navigation(searching);
        let move_left = self.globals.bool("MoveLeftAfterClosingTab");
        let rep = if sorted {
            let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
            let display_ids = self.pre_removal_tab_order.as_deref().unwrap_or_else(|| self.tab_bar_order.applied_tab_ids());
            if !display_ids.is_empty() {
                crate::tab_bar_order::replacement_index_from_display_ids(&ids, display_ids, &visible, closing, move_left)
            } else {
                let order = self.tab_indices_in_shortcut_order();
                replacement_index_in_order(&order, &visible, closing, move_left)
            }
        } else {
            replacement_index_in_manual(&visible, closing, move_left)
        };
        match rep {
            Some(idx) if idx != closing => {
                let adjusted = if idx > closing { idx - 1 } else { idx };
                Some((adjusted, false))
            }
            _ => {
                let fallback = crate::close_rules::active_after_close(self.active, closing, self.tabs.len() - 1, move_left);
                Some((fallback, searching))
            }
        }
    }

    /// The window's order after moving the active tab one step in a sorted bar, or `None` when no
    /// shown tab can trade places with it (`sortedTabBarMoveOrderForTab`).
    fn sorted_move_order(&self, offset: i32) -> Option<Vec<usize>> {
        let searching = self.is_searching_tab_bar();
        let mut visible = self.visible_flags_for_navigation(searching);
        if !visible.get(self.active).copied().unwrap_or(true) {
            // Move Tab ends a search that hides the current tab before it moves.
            visible = vec![true; visible.len()];
        }
        let (order_tabs, pattern_names) = self.tab_order_inputs();
        let pattern_refs: Vec<&str> = pattern_names.iter().map(String::as_str).collect();
        let result: OrderResult = self.apply_current_order(&order_tabs, &pattern_refs);
        move_order_sorted(&result, &visible, self.active, offset)
    }

    /// Whether Move Tab Left or Right would move the current tab (`canMoveCurrentTabByOffset:`).
    /// In a sorted bar it cannot when no shown tab shares its place in the sort.
    pub(super) fn can_move_current_tab(&self, offset: i32) -> bool {
        if self.tabs.len() < 2 {
            return false;
        }
        !self.tab_bar_is_sorted() || self.sorted_move_order(offset).is_some()
    }

    /// Reorders the active tab during sorted or search mode (`PT moveTab:inSortedTabBarByOffset:` /
    /// `PT moveTabDuringSearchByOffset:`). Returns `true` if handled.
    pub(super) fn move_active_tab_ordered_or_searching(&mut self, offset: i32) -> bool {
        let sorted = self.tab_bar_is_sorted();
        let searching = self.is_searching_tab_bar();
        if !sorted && !searching {
            return false;
        }
        self.clear_multi_selection();
        let visible = self.visible_flags_for_navigation(searching);
        let new_order = if sorted {
            self.sorted_move_order(offset)
        } else {
            let group_keys: Vec<String> = self
                .tabs
                .iter()
                .map(|t| {
                    t.group
                        .as_ref()
                        .filter(|g| !g.id.is_empty())
                        .map_or_else(String::new, |g| g.id.clone())
                })
                .collect();
            move_order_searching(&group_keys, &visible, self.active, offset)
        };
        if let Some(order) = new_order {
            self.apply_order(&order);
            self.settle_tabs();
            self.tmux_reorder();
            self.tab_bar_cache = None;
            self.invalidate_tab_bar_scene();
            self.redraw();
        }
        true
    }

    /// Clears active search if `index` is currently hidden by the search filter (e.g. `Cmd+N`,
    /// tab picker, or foreground new tab).
    pub(super) fn clear_search_if_tab_hidden(&mut self, index: usize) {
        if !self.is_searching_tab_bar() || index >= self.tabs.len() {
            return;
        }
        let visible = self.visible_flags_for_navigation(true);
        if !visible.get(index).copied().unwrap_or(true) {
            self.clear_tab_bar_search(false);
        }
    }

    /// Ticks the 2-second pointer-hold snapshot timer. Returns `None` unless a frozen change is
    /// actively waiting for pointer inactivity to unfreeze (zero idle wakeups).
    pub(super) fn tick_tab_bar_hold(&mut self) -> Option<Instant> {
        if self.tab_bar_order.tick_hold(Instant::now()) {
            self.tab_bar_cache = None;
            self.invalidate_tab_bar_scene();
            self.redraw();
        }
        if self.tab_bar_is_sorted() || self.is_searching_tab_bar() {
            self.tab_bar_order.hold_deadline()
        } else {
            None
        }
    }

    /// Pastes clipboard text into the vertical `"Search Tabs"` field when focused.
    pub(super) fn tab_search_paste(&mut self) -> bool {
        if !self.tab_search_focused || !self.vertical_tab_bar_available() {
            return false;
        }
        let text = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()).unwrap_or_default();
        self.tab_search_type_text(&text)
    }

    /// Appends committed/pasted text (collapsed to one line) into the vertical `"Search Tabs"` field.
    pub(super) fn tab_search_type_text(&mut self, text: &str) -> bool {
        if !self.tab_search_focused || !self.vertical_tab_bar_available() {
            return false;
        }
        let cleaned: String = text
            .chars()
            .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
            .filter(|c| !c.is_control())
            .collect();
        if !cleaned.is_empty() {
            self.tab_bar_order.search_query.push_str(&cleaned);
            self.on_tab_bar_search_changed();
        }
        true
    }

    /// Handles keyboard input while the vertical `"Search Tabs"` field has focus.
    pub(super) fn tab_bar_search_key(&mut self, ev: &KeyEvent) -> bool {
        if ev.state != ElementState::Pressed {
            return self.tab_search_keys.release(&ev.physical_key);
        }
        if !self.tab_search_focused {
            self.tab_search_keys.press(ev.physical_key, false);
            return false;
        }
        if !self.vertical_tab_bar_available() {
            self.sync_tab_bar_availability();
            self.tab_search_keys.press(ev.physical_key, false);
            return false;
        }
        if labels_ui::is_modifier_key(&ev.logical_key) {
            self.tab_search_keys.press(ev.physical_key, true);
            return true;
        }
        let mods = self.mods;
        if mods.cmd {
            let handled = match &ev.logical_key {
                Key::Named(NamedKey::Backspace) => {
                    self.clear_tab_bar_search(false);
                    true
                }
                Key::Named(NamedKey::Escape) => {
                    self.clear_tab_bar_search(true);
                    true
                }
                Key::Character(c) if c.eq_ignore_ascii_case("v") => {
                    self.tab_search_paste();
                    true
                }
                Key::Character(c) if c.eq_ignore_ascii_case("c") => {
                    if !self.tab_bar_order.search_query.is_empty()
                        && let Some(cb) = self.clipboard.as_mut()
                    {
                        let _ = cb.set_text(self.tab_bar_order.search_query.clone());
                    }
                    true
                }
                Key::Character(c) if c.eq_ignore_ascii_case("x") => {
                    if !self.tab_bar_order.search_query.is_empty()
                        && let Some(cb) = self.clipboard.as_mut()
                    {
                        let _ = cb.set_text(self.tab_bar_order.search_query.clone());
                    }
                    self.clear_tab_bar_search(false);
                    true
                }
                _ => false,
            };
            self.tab_search_keys.press(ev.physical_key, handled);
            return handled;
        }

        let has_printable = ev.text.as_deref().is_some_and(|t| t.chars().any(|c| !c.is_control()));
        let shortcut_mod = (mods.ctrl || mods.alt) && !(mods.ctrl && mods.alt && has_printable);
        if shortcut_mod {
            self.tab_search_keys.press(ev.physical_key, false);
            return false;
        }

        self.tab_search_keys.press(ev.physical_key, true);
        match &ev.logical_key {
            Key::Named(NamedKey::Escape) => {
                if !self.tab_bar_order.search_query.is_empty() {
                    self.clear_tab_bar_search(true);
                } else {
                    self.set_tab_search_focused(false);
                }
            }
            Key::Named(NamedKey::Enter) => {
                self.set_tab_search_focused(false);
            }
            Key::Named(NamedKey::Backspace) => {
                if self.tab_bar_order.search_query.pop().is_some() {
                    self.on_tab_bar_search_changed();
                }
            }
            Key::Named(
                NamedKey::ArrowLeft
                | NamedKey::ArrowRight
                | NamedKey::ArrowUp
                | NamedKey::ArrowDown
                | NamedKey::Home
                | NamedKey::End
                | NamedKey::Delete
                | NamedKey::Tab,
            ) => {}
            _ => {
                if let Some(txt) = ev.text.as_deref() {
                    let _ = self.tab_search_type_text(txt);
                }
            }
        }
        true
    }
}

fn resolve_nav_visible_flags(
    state: &crate::tab_bar_order::BarOrderState,
    tab_count: usize,
    searching: bool,
    collect: impl FnOnce() -> Vec<SearchTab>,
) -> Vec<bool> {
    if !searching {
        return vec![true; tab_count];
    }
    if let Some(cached) = state.cached_search.as_ref().filter(|s| s.matches.len() == tab_count) {
        return cached.matches.clone();
    }
    let search_tabs = collect();
    tab_bar_order::apply_search(&state.search_query, &search_tabs).matches
}

#[cfg(test)]
mod tests {
    #[test]
    fn closing_background_tab_preserves_active_tab_wiring() {
        let mod_rs = include_str!("mod.rs");
        let close_fn = &mod_rs[mod_rs.find("let was_active = t == self.active;").unwrap()..];
        let close_fn = &close_fn[..close_fn.find("self.forget_multi_tab").unwrap()];
        assert!(
            close_fn.contains("let replacement = if was_active { self.close_replacement_display(t) } else { None };"),
            "close_replacement_display must only run when the active tab closes"
        );
    }

    #[test]
    fn frame_refreshes_view_before_tab_numbers_and_pointer_release_invalidates() {
        let mod_rs = include_str!("mod.rs");
        let build = &mod_rs[mod_rs.find("if let Some(area) = self.tab_bar_rect() {").unwrap()..];
        let refresh = build.find("self.refresh_tab_bar_view_for_frame();").unwrap();
        let looks = build.find("self.tab_look(t)").unwrap();
        assert!(refresh < looks, "frame must refresh view before building TabLooks so numbers are current");

        assert!(mod_rs.contains("if self.tab_bar_order.is_pointer_down() && self.tab_bar_order.set_pointer_down(false, Instant::now())"));
        assert!(mod_rs.contains("if self.tab_bar_order.on_pointer_activity(in_side_bar, Instant::now())"));
        assert!(mod_rs.contains("if self.tab_bar_order.on_pointer_left()"));
    }

    #[test]
    fn tab_inputs_with_search_reuses_held_cached_search() {
        let src = include_str!("tab_bar_order_ui.rs");
        let fn_body = &src[src.find("pub(super) fn tab_inputs_with_search(").unwrap()..];
        let fn_body = &fn_body[..fn_body.find("\n    }\n").unwrap()];
        assert!(fn_body.contains("self.tab_bar_order.cached_search.as_ref()"));
        assert!(!fn_body.contains("apply_search("), "must reuse cached_search instead of recomputing apply_search");
    }

    #[test]
    fn visible_flags_reflect_edited_or_cleared_query_before_next_frame() {
        use super::resolve_nav_visible_flags;
        use crate::tab_bar_order::{BarOrderState, OrderTab, SearchTab, TabGroupBy};
        use std::time::{Duration, Instant};

        let mut state = BarOrderState::default();
        state.search_query = "alpha".into();
        let t0 = Instant::now();
        let order_tabs = vec![
            OrderTab { key: 1, pinned: false, status_priority: 0, snoozed: false, directory: None, group: None, ..Default::default() },
            OrderTab { key: 2, pinned: false, status_priority: 0, snoozed: false, directory: None, group: None, ..Default::default() },
        ];
        let search_tabs = vec![
            SearchTab { texts: vec!["alpha".into()], group_names: vec![], group_id: None, parent_group_id: None, hidden: false, parent_collapsed: false },
            SearchTab { texts: vec!["beta".into()], group_names: vec![], group_id: None, parent_group_id: None, hidden: false, parent_collapsed: false },
        ];
        let live1 = vec![(1, "alpha".to_string(), String::new()), (2, "beta".to_string(), String::new())];
        let _ = state.build_view(true, &order_tabs, &live1, &search_tabs, &[], None, t0, true);
        assert_eq!(resolve_nav_visible_flags(&state, 2, state.is_searching(), || search_tabs.clone()), vec![true, false]);

        // Pointer holds; then user edits search query before the next build_view frame runs.
        assert!(!state.on_pointer_activity(true, t0));
        let _ = state.build_view(
            true,
            &order_tabs,
            &[(1, "gamma".to_string(), String::new()), (2, "beta".to_string(), String::new())],
            &search_tabs,
            &[],
            None,
            t0 + Duration::from_millis(200),
            true,
        );
        assert!(state.is_holding_back());

        // Typing "beta" invalidates cached_search immediately so Next Tab sees tab 2 before frame refresh.
        state.search_query = "beta".into();
        state.reset_search_snapshot();
        assert!(state.cached_search.is_none());
        assert_eq!(resolve_nav_visible_flags(&state, 2, state.is_searching(), || search_tabs.clone()), vec![false, true]);

        // Backspacing query to empty in Manual mode clears cached_search and held_back cleanly.
        state.search_query.clear();
        state.reset_search_snapshot();
        assert!(!state.is_searching());
        assert!(!state.is_holding_back());
        assert!(state.cached_search.is_none());
        assert_eq!(resolve_nav_visible_flags(&state, 2, state.is_searching(), || panic!("must not collect when not searching")), vec![true, true]);

        // set_mode also clears any stale cached_search before the next build_view.
        state.search_query = "alpha".into();
        let _ = state.build_view(true, &order_tabs, &live1, &search_tabs, &[], None, t0, true);
        assert!(state.cached_search.is_some());
        assert!(state.set_mode(TabGroupBy::Status));
        assert!(state.cached_search.is_none());
    }
}
