//! App wiring for vertical tab bar search, Status/Directory sort order, 2-second pointer-hold
//! snapshots, order button popup menu, display-order shortcuts (`Cmd+N`), and keyboard/IME routing
//! (`iTerm2 TabBarSearchController` / `TabBarOrderController`).

use super::*;
use crate::tab_bar_order::{
    self, OrderResult, OrderTab, SearchTab, TabBarOrder, adjacent_visible_in_manual,
    adjacent_visible_in_order, move_order_searching, move_order_sorted, replacement_index_in_manual,
    replacement_index_in_order, tabs_in_display_order,
};
use winit::keyboard::{Key, NamedKey};

const ORDER_MENU_PREFIX: &str = "tab-bar-order:";

impl App {
    /// True when the window currently has a vertical (left or right) tab bar available.
    pub(super) fn vertical_tab_bar_available(&self) -> bool {
        self.tab_bar_visible() && tab_position::vertical(self.tab_position())
    }

    /// True when the vertical tab bar is currently sorted by Status or Directory.
    pub(super) fn tab_bar_is_sorted(&self) -> bool {
        self.tab_bar_order.mode != TabBarOrder::Manual && self.vertical_tab_bar_available()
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
    pub(super) fn set_tab_bar_order(&mut self, mode: TabBarOrder) {
        if self.tab_bar_order.mode == mode {
            return;
        }
        self.tab_bar_order.set_mode(mode);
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

    /// Pops the order menu (`Ungrouped`, `By Status`, `By Directory`) at the pointer.
    pub(super) fn show_tab_bar_order_menu(&mut self) {
        let Some(hwnd) = self.popup_hwnd() else { return };
        let menu = muda::Menu::new();
        let mut results = Vec::new();
        for mode in [TabBarOrder::Manual, TabBarOrder::Status, TabBarOrder::Directory] {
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
            self.banners.set("menu", format!("Tab order menu: {e}"));
        }
        crate::platform::chrome::popup(&menu, hwnd, None);
        self.popup_menu = Some(menu);
    }

    /// Handles a pick from `show_tab_bar_order_menu`.
    pub(super) fn tab_bar_order_picked(&mut self, id: &str) -> bool {
        let Some(raw) = id.strip_prefix(ORDER_MENU_PREFIX) else {
            return false;
        };
        if let Ok(n) = raw.parse::<i64>() {
            self.set_tab_bar_order(TabBarOrder::from_int(n).unwrap_or(TabBarOrder::Manual));
        }
        true
    }

    /// Collects live ordering metadata and pattern names for the current window's tabs.
    pub(super) fn tab_order_inputs(&self, by_dir: bool) -> (Vec<OrderTab>, Vec<String>) {
        let patterns = if by_dir { Vec::new() } else { self.status_patterns() };
        let pattern_names: Vec<String> = patterns.iter().map(|p| p.pattern.clone()).collect();
        let tabs = self
            .tabs
            .iter()
            .map(|t| {
                let status_priority = if by_dir {
                    0
                } else {
                    let panes = t.layout.panes();
                    let st = self.resolved_tab_status_with(&panes, t.focused(), &patterns);
                    crate::status_tool::priority(st.as_ref().and_then(|s| s.status.as_deref()), &patterns)
                };
                let snoozed = !by_dir && self.is_tab_snoozed(t);
                let directory = if by_dir {
                    self.panes.get(&t.focused()).and_then(|p| p.own().shell().cwd.clone())
                } else {
                    None
                };
                let group = t.group.as_ref().filter(|g| !g.id.is_empty()).map(|g| g.top_level_id().to_string());
                OrderTab { key: t.id, pinned: t.pinned, status_priority, snoozed, directory, group }
            })
            .collect();
        (tabs, pattern_names)
    }

    /// Collects search metadata for each tab in the current window.
    pub(super) fn tab_search_inputs(&self, looks: &[scene::TabLook]) -> Vec<SearchTab> {
        let html = self.globals.bool("HTMLTabTitles");
        self.tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let (title, subtitle) = looks.get(i).map_or((String::new(), String::new()), |l| {
                    (tab_layout::plain_title(&l.title, html), l.subtitle.clone())
                });
                let mut texts = vec![title];
                if !subtitle.is_empty() {
                    texts.push(subtitle);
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
                SearchTab {
                    texts,
                    group_names,
                    group_id: t.group.as_ref().filter(|g| !g.id.is_empty()).map(|g| g.id.clone()),
                    parent_group_id: t.group.as_ref().and_then(|g| g.parent_id()).filter(|p| !p.is_empty()).map(str::to_string),
                    hidden: t.group.as_ref().is_some_and(|g| g.hidden()),
                    parent_collapsed: t.group.as_ref().and_then(|g| g.parent.as_ref()).is_some_and(|p| p.collapsed),
                }
            })
            .collect()
    }

    /// Updates `self.tab_bar_order` snapshots for the vertical tab bar (when `vertical && store`).
    pub(super) fn refresh_tab_bar_view(&mut self, looks: &[scene::TabLook], vertical: bool) {
        if !vertical {
            return;
        }
        let now = Instant::now();
        let search_tabs = if self.tab_bar_order.is_searching() {
            self.tab_search_inputs(looks)
        } else {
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
                .collect()
        };
        let by_dir = self.tab_bar_order.mode == TabBarOrder::Directory;
        let (order_tabs, pattern_names) = if self.tab_bar_order.mode == TabBarOrder::Manual {
            (
                self.tabs
                    .iter()
                    .map(|t| OrderTab {
                        key: t.id,
                        pinned: t.pinned,
                        status_priority: 0,
                        snoozed: false,
                        directory: None,
                        group: None,
                    })
                    .collect(),
                Vec::new(),
            )
        } else {
            self.tab_order_inputs(by_dir)
        };
        let html = self.globals.bool("HTMLTabTitles");
        let live_texts: Vec<(u64, String, String)> = if self.tab_bar_order.is_searching() {
            self.tabs
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let (title, subtitle) = looks.get(i).map_or((String::new(), String::new()), |l| {
                        (tab_layout::plain_title(&l.title, html), l.subtitle.clone())
                    });
                    (t.id, title, subtitle)
                })
                .collect()
        } else {
            Vec::new()
        };
        let pattern_refs: Vec<&str> = pattern_names.iter().map(String::as_str).collect();
        let home = crate::platform::paths::home_dir();
        let home_str = home.as_deref().and_then(|p| p.to_str());
        let _ = self.tab_bar_order.build_view(
            true,
            &order_tabs,
            &live_texts,
            &search_tabs,
            &pattern_refs,
            home_str,
            now,
            true,
        );
    }

    /// Builds `TabInput` items adjusted for active vertical search (auto-expanding matched groups
    /// and hiding non-matching tabs virtually without mutating `Tab.group`).
    pub(super) fn tab_inputs_with_search(&self, looks: &[scene::TabLook], base: Vec<tab_layout::TabInput>) -> Vec<tab_layout::TabInput> {
        if !self.is_searching_tab_bar() {
            return base;
        }
        let search_tabs = self.tab_search_inputs(looks);
        let search = tab_bar_order::apply_search(&self.tab_bar_order.search_query, &search_tabs);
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
                let hidden = search.hidden.get(i).copied().unwrap_or(false);
                input.hidden = hidden;
                if hidden {
                    input.group = None;
                    return input;
                }
                let Some(gid) = visible_ids.get(i).copied().flatten() else {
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
        tabs_in_display_order(&ids, self.tab_bar_order.applied_tab_ids())
    }

    /// 1-based tab number shown in `TabLook.number` for the tab at `index`.
    pub(super) fn tab_display_number(&self, index: usize) -> usize {
        if !self.tab_bar_is_sorted() {
            return index + 1;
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

    fn visible_flags_for_navigation(&self, searching: bool) -> Vec<bool> {
        if !searching {
            return vec![true; self.tabs.len()];
        }
        let looks: Vec<scene::TabLook> = self.tabs.iter().map(|t| self.tab_look(t)).collect();
        let search_tabs = self.tab_search_inputs(&looks);
        tab_bar_order::apply_search(&self.tab_bar_order.search_query, &search_tabs).matches
    }

    /// Computes replacement tab index before removing tab `closing` during search/sort modes.
    /// Returns `(replacement_post_remove_index, clear_search_needed)`.
    pub(super) fn close_replacement_display(&self, closing: usize) -> Option<(usize, bool)> {
        let searching = self.is_searching_tab_bar();
        let sorted = self.tab_bar_is_sorted();
        if (!searching && !sorted) || self.tabs.len() <= 1 || closing >= self.tabs.len() {
            return None;
        }
        let visible = self.visible_flags_for_navigation(searching);
        let move_left = self.globals.bool("MoveLeftAfterClosingTab");
        let rep = if sorted {
            let order = self.tab_indices_in_shortcut_order();
            replacement_index_in_order(&order, &visible, closing, move_left)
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
            let by_dir = self.tab_bar_order.mode == TabBarOrder::Directory;
            let (order_tabs, pattern_names) = self.tab_order_inputs(by_dir);
            let pattern_refs: Vec<&str> = pattern_names.iter().map(String::as_str).collect();
            let home = crate::platform::paths::home_dir();
            let home_str = home.as_deref().and_then(|p| p.to_str());
            let result: OrderResult = tab_bar_order::apply_order(self.tab_bar_order.mode, &order_tabs, &pattern_refs, home_str);
            move_order_sorted(&result, &visible, self.active, offset)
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
