//! Pinned and grouped tabs in a window (milestone 13d): Pin Tab and Unpin Tab
//! (`PTS togglePinTab`, `PTS:355-416`), a tab's group membership, Move Tab Left/Right
//! (`PT moveCurrentTabByOffset:`, `PT:12242-12295`), the tab group commands (`PT:8953-9910`),
//! Duplicate Tab (`PT:14414-14535`) and the tab and group context menus (`PT:8253-8500`,
//! `PT:9427-9478`). The rules are `crate::tab_groups`'s and `crate::tab_menu`'s.

use super::*;
use crate::close_rules;
use crate::prompt_ui::{PromptResult, PromptWindow};
use crate::tab_groups::{self, CloseTabs, TabGroup};
use crate::tab_menu::{self, TabCtx};
use crate::winmodel::LayoutOp;
use std::path::Path;

/// What the tab group name window names.
#[derive(Clone, Debug)]
pub(super) enum GroupPrompt {
    /// Add Tab to New Group for the tab (id) of the window.
    New { window: WindowId, tab: u64 },
    /// Add Tabs to New Group for the Shift-selected tabs (ids) and clicked tab (id) of the window.
    NewMulti { window: WindowId, tabs: Vec<u64>, clicked: u64 },
    /// Move Tab to New Sub-group for the tab (id) of the window.
    NewSubgroup { window: WindowId, tab: u64 },
    /// Rename Group for the group (id) of the window.
    Rename { window: WindowId, group: String },
}

impl App {
    /// Invalidates the retained tab-bar GPU scene so group/parent changes redraw cleanly.
    pub(super) fn invalidate_tab_bar_scene(&mut self) {
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.scene.invalidate();
        }
    }

    /// Ends any active multi-tab selection and invalidates the tab bar scene.
    pub(super) fn clear_multi_selection(&mut self) {
        if self.multi_selection.clear() {
            self.invalidate_tab_bar_scene();
        }
    }

    /// Updates multi-selection when tab `removed_id` closed or moved out of the window.
    pub(super) fn forget_multi_tab(&mut self, removed_id: u64, active_changed: bool) {
        if self.multi_selection.remove(removed_id, active_changed) {
            self.invalidate_tab_bar_scene();
        }
    }

    /// Deselects tabs whose group just collapsed so expanding later never reselects them.
    pub(super) fn deselect_collapsed_tabs(&mut self, collapsed_ids: &[u64]) {
        if self.multi_selection.deselect(collapsed_ids) {
            self.invalidate_tab_bar_scene();
        }
    }

    /// True if `tab` is part of an active multi-tab selection (>= 2 selected tabs).
    pub(super) fn is_tab_multi_selected(&self, tab: u64) -> bool {
        self.multi_selection.members.len() >= 2 && self.multi_selection.members.contains(&tab)
    }

    /// Restores the selection from before the last Shortcut-click toggle if it was on `tab`.
    pub(super) fn undo_multi_selection_toggle(&mut self, tab: u64) -> bool {
        if self.multi_selection.undo_toggle(tab) {
            self.invalidate_tab_bar_scene();
            true
        } else {
            false
        }
    }

    /// Ids of tabs currently drawn in the bar (excluding collapsed and overflow tabs), in bar order.
    fn bar_order_tab_ids(&self) -> Vec<u64> {
        let searching = self.is_searching_tab_bar();
        let sorted = self.tab_bar_hides_groups();
        self.tab_bar
            .cells
            .iter()
            .filter_map(|(i, _, _)| {
                self.tabs
                    .get(*i)
                    .filter(|t| searching || sorted || !t.group.as_ref().is_some_and(|g| g.hidden()))
                    .map(|t| t.id)
            })
            .collect()
    }

    /// Currently multi-selected tab ids drawn in the bar, in bar order (empty if < 2 remain).
    pub(super) fn multi_selected_tab_ids(&self) -> Vec<u64> {
        let bar_ids = self.bar_order_tab_ids();
        self.multi_selection.shown(&bar_ids)
    }

    /// Shortcut-click on tab `index`: toggles it in multi-selection without switching active tab.
    fn toggle_multi_selection_at(&mut self, index: usize) {
        let Some(target) = self.tabs.get(index).map(|t| t.id) else { return };
        let bar_ids = self.bar_order_tab_ids();
        let active_id = self.tabs.get(self.active).map(|t| t.id);
        if self.multi_selection.toggle(target, &bar_ids, active_id) {
            self.invalidate_tab_bar_scene();
        }
    }

    /// Shift-click on tab `index`: extends selection from active tab through `index` without
    /// changing active tab (unless fewer than two tabs would be selected).
    fn extend_multi_selection_to(&mut self, index: usize) {
        let Some(target) = self.tabs.get(index).map(|t| t.id) else { return };
        let bar_ids = self.bar_order_tab_ids();
        let active_id = self.tabs.get(self.active).map(|t| t.id);
        self.multi_selection.forget_toggle();
        if self.multi_selection.extend(target, &bar_ids, active_id) {
            self.invalidate_tab_bar_scene();
        } else {
            self.clear_multi_selection();
            self.select_tab(index);
        }
    }

    /// Left click on tab `index`: Shortcut toggles, Shift extends range, plain click clears and selects.
    pub(super) fn tab_click(&mut self, index: usize, toggles: bool, extend: bool) {
        if index >= self.tabs.len() {
            return;
        }
        if toggles {
            self.toggle_multi_selection_at(index);
        } else if extend {
            self.extend_multi_selection_to(index);
        } else {
            self.clear_multi_selection();
            self.select_tab(index);
        }
    }

    /// Shows the nearest staying tab if `self.active` is in `moving_indices`, preferring unhidden
    /// tabs (keeping collapsed groups closed) and using display order when sorted.
    /// Returns the staying active tab's id so callers can restore `self.active` after `take_tab`.
    pub(super) fn show_remaining_tab_instead_of(&mut self, moving_indices: &[usize]) -> Option<u64> {
        if self.tabs.is_empty() {
            return None;
        }
        if !moving_indices.contains(&self.active) {
            return self.tabs.get(self.active).map(|t| t.id);
        }
        let mut moving = vec![false; self.tabs.len()];
        for &i in moving_indices {
            if let Some(m) = moving.get_mut(i) {
                *m = true;
            }
        }
        let hidden: Vec<bool> = self.tabs.iter().map(|t| t.group.as_ref().is_some_and(|g| g.hidden())).collect();
        let sorted_order = self.tab_bar_hides_groups().then(|| {
            if self.tab_bar_order.cached_display_order.len() == self.tabs.len() {
                self.tab_bar_order.cached_display_order.clone()
            } else {
                self.tab_indices_in_shortcut_order()
            }
        });
        let prefer_left = self.globals.bool("MoveLeftAfterClosingTab");
        let next = crate::tab_drag::remaining_tab_on_move(&moving, &hidden, self.active, prefer_left, sorted_order.as_deref())?;
        let stay_id = self.tabs.get(next).map(|t| t.id);
        self.select_tab(next);
        stay_id
    }

    /// Returns surviving selected tab IDs eligible for Move Selected Tabs to New Window.
    pub(super) fn plan_moving_selected_tabs_to_new_window(&self) -> Vec<u64> {
        if !self.layout_allowed_quiet(LayoutOp::MoveTab) || self.tabs.len() < 2 {
            return Vec::new();
        }
        let selected_ids = self.multi_selected_tab_ids();
        if selected_ids.len() < 2 {
            return Vec::new();
        }
        let selected_indexes: Vec<usize> = self.tabs.iter().enumerate().filter(|(_, t)| selected_ids.contains(&t.id)).map(|(i, _)| i).collect();
        let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
        let groups = self.group_order();
        let parents = self.parent_order();
        let Some(plan) = tab_menu::plan_tabs_to_new_window(
            self.tabs.len(),
            &selected_indexes,
            Some(self.active),
            &pinned,
            &groups,
            &parents,
            self.win_locks.layout,
            self.is_searching_tab_bar(),
        ) else {
            return Vec::new();
        };
        if plan.indexes.iter().any(|&i| self.holds_recording(&self.tabs[i])) {
            return Vec::new();
        }
        plan.indexes.into_iter().map(|i| self.tabs[i].id).collect()
    }

    /// Moves `tab_ids` (in window order) into one new window, optionally positioned at `at_screen`.
    pub(super) fn move_tabs_to_new_window(&mut self, tab_ids: &[u64], at_screen: Option<(i32, i32)>, event_loop: &ActiveEventLoop) {
        if !self.layout_allowed(LayoutOp::MoveTab) || self.tabs.len() < 2 {
            return;
        }
        let open_ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let surviving = tab_menu::resolve_surviving_ids(tab_ids, &open_ids);
        if surviving.is_empty() || surviving.len() >= self.tabs.len() {
            return;
        }
        if surviving.len() == 1 {
            if let Some(at) = self.tabs.iter().position(|t| t.id == surviving[0])
                && at_screen.is_none()
            {
                self.move_tab_at_to_new_window(at);
            }
            return;
        }
        let selected_indexes: Vec<usize> = self.tabs.iter().enumerate().filter(|(_, t)| surviving.contains(&t.id)).map(|(i, _)| i).collect();
        let plan = {
            let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
            let groups = self.group_order();
            let parents = self.parent_order();
            tab_menu::plan_tabs_to_new_window(
                self.tabs.len(),
                &selected_indexes,
                Some(self.active),
                &pinned,
                &groups,
                &parents,
                self.win_locks.layout,
                at_screen.is_none() && self.is_searching_tab_bar(),
            )
        };
        let Some(plan) = plan else { return };
        if plan.indexes.iter().any(|&i| self.holds_recording(&self.tabs[i])) {
            return;
        }
        let Some(source) = self.current_window() else { return };
        let moving_ids: Vec<u64> = plan.indexes.iter().map(|&i| self.tabs[i].id).collect();
        let active_moved_id = moving_ids.get(plan.active_position).copied();
        self.clear_multi_selection();
        let stay_id = self.show_remaining_tab_instead_of(&plan.indexes);

        let first_action = plan.group_actions.first().copied();
        let mut moving: Vec<(Tab, tab_menu::GroupMoveAction)> = Vec::with_capacity(moving_ids.len());
        for (id, action) in moving_ids.into_iter().zip(plan.group_actions) {
            if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                let mut tab = self.take_tab(i);
                if action == tab_menu::GroupMoveAction::LeaveGroup {
                    tab.group = None;
                }
                moving.push((tab, action));
            }
        }
        if moving.is_empty() {
            return;
        }
        if !self.tabs.is_empty() {
            self.active = stay_id.and_then(|id| self.tabs.iter().position(|t| t.id == id)).unwrap_or(0);
        }
        let mut gateways: Vec<PaneId> = moving.iter().filter_map(|(t, _)| self.tmux_of(t.focused()).map(|(gw, _, _)| gw)).collect();
        gateways.sort_unstable();
        gateways.dedup();
        let all_panes: Vec<PaneId> = moving.iter().flat_map(|(t, _)| t.layout.panes()).collect();
        let mut iter = moving.into_iter();
        let Some((first_tab, _)) = iter.next() else { return };
        let rest: Vec<(Tab, tab_menu::GroupMoveAction)> = iter.collect();
        let pending = match at_screen {
            Some(pos) => windows_ui::NewWindow::TornOff(first_tab, pos),
            None => windows_ui::NewWindow::Tab(first_tab),
        };
        self.open_pending(event_loop, pending);
        let Some(new_win) = self.current_window().filter(|w| *w != source) else {
            for (tab, _) in rest {
                self.tabs.push(tab);
            }
            if self.settle_tabs() {
                self.tmux_reorder();
            }
            self.invalidate_tab_bar_scene();
            self.relayout();
            return;
        };
        for (mut tab, action) in rest {
            if action == tab_menu::GroupMoveAction::LeaveParentGroup
                && let Some(g) = tab.group.as_mut()
            {
                g.clear_parent();
            }
            self.tabs.push(tab);
        }
        if let Some(first_action) = first_action
            && first_action == tab_menu::GroupMoveAction::LeaveParentGroup
            && let Some(t) = self.tabs.first_mut()
            && let Some(g) = t.group.as_mut()
        {
            g.clear_parent();
        }
        if let Some(a) = active_moved_id.and_then(|aid| self.tabs.iter().position(|t| t.id == aid)) {
            self.active = a;
        }
        self.settle_tabs();
        self.tmux_groups_changed();
        self.invalidate_tab_bar_scene();
        self.relayout();
        self.redraw();
        if self.enter(source) {
            self.browser_views_follow(&all_panes, new_win);
            if self.tabs.is_empty() {
                self.drop_current_window();
            } else {
                self.settle_tabs();
                self.tmux_reorder();
                self.tmux_groups_changed();
                self.invalidate_tab_bar_scene();
                self.relayout();
                self.redraw();
            }
        }
        self.focus_terminal_window(new_win);
        for gw in gateways {
            self.tmux_save_affinities(gw);
        }
    }

    /// Duplicates `tab_ids` in window order (skipping closed tabs); Lock Layout refuses.
    pub(super) fn duplicate_selected_tabs(&mut self, tab_ids: &[u64]) {
        if !self.layout_allowed(LayoutOp::AddTab) {
            return;
        }
        let open_ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let surviving = tab_menu::resolve_surviving_ids(tab_ids, &open_ids);
        if surviving.is_empty() {
            return;
        }
        if surviving.len() == 1 {
            if let Some(at) = self.tabs.iter().position(|t| t.id == surviving[0]) {
                self.duplicate_tab(at);
            }
            return;
        }
        let selected_indexes: Vec<usize> = self.tabs.iter().enumerate().filter(|(_, t)| surviving.contains(&t.id)).map(|(i, _)| i).collect();
        let tmux_flags: Vec<bool> = self.tabs.iter().map(|t| self.tmux_of(t.focused()).is_some()).collect();
        let targets = {
            let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
            let groups = self.group_order();
            let parents = self.parent_order();
            tab_menu::selection_targets(&pinned, &tmux_flags, &groups, &parents, &selected_indexes, selected_indexes[0])
        };
        let Some(targets) = targets.filter(|t| t.can_duplicate) else { return };
        let guid = self.focused_guid();
        if self.new_tab_opens_window(guid.as_deref()) {
            // The copies open in windows of their own, and the selection stays, as in iTerm2
            // (`duplicateTabs(with:)` returns before `clearTabMultiSelection`).
            for id in surviving {
                if let Some(at) = self.tabs.iter().position(|t| t.id == id) {
                    self.duplicate_tab(at);
                }
            }
            return;
        }
        let snaps: Vec<(toml::Value, Option<String>, bool)> = targets
            .indexes
            .iter()
            .filter_map(|&i| {
                let value = self.snapshot_tab(i)?;
                let group = self.tabs[i].group.as_ref().map(|g| g.id.clone()).filter(|g| !g.is_empty());
                Some((value, group, self.tabs[i].pinned))
            })
            .collect();
        if snaps.is_empty() {
            return;
        }
        let mut insert_at = if self.globals.bool("DuplicatedTabsOpenAdjacentToOriginal") {
            targets.duplicate_insertion_index
        } else {
            self.tabs.len()
        };
        self.clear_multi_selection();
        let mut copies: Vec<(u64, Option<String>)> = Vec::new();
        for (value, group, _) in snaps {
            let mut tab = match self.build_tab(&value, None, false, false) {
                Ok(t) => t,
                Err(e) => {
                    self.banners.set("arrangement", format!("Could not duplicate the tab: {e}"));
                    continue;
                }
            };
            if group.is_none() {
                tab.pinned = targets.copies_are_pinned;
            }
            let copy_id = tab.id;
            let at = insert_at.min(self.tabs.len());
            if at <= self.active && !self.tabs.is_empty() {
                self.active += 1;
            }
            self.tabs.insert(at, tab);
            insert_at = at + 1;
            copies.push((copy_id, group));
        }
        for (copy_id, group) in copies {
            if let Some(gid) = group
                && let Some(at) = self.tabs.iter().position(|t| t.id == copy_id)
            {
                self.set_tab_group(at, Some(gid));
            }
        }
        self.group_changed();
        self.expand_selected_group();
    }

    /// Pins or unpins `tab_ids` (each with its whole top-level group), deciding polarity from `clicked`.
    pub(super) fn toggle_selected_tabs_pinned(&mut self, tab_ids: &[u64], clicked: u64) {
        if self.is_searching_tab_bar() || self.tab_bar_hides_groups() || !self.layout_allowed(LayoutOp::ReorderTab) {
            return;
        }
        let open_ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let surviving = tab_menu::resolve_surviving_ids(tab_ids, &open_ids);
        if surviving.is_empty() {
            return;
        }
        if surviving.len() == 1 {
            self.toggle_pin(surviving[0]);
            return;
        }
        let selected_indexes: Vec<usize> = self.tabs.iter().enumerate().filter(|(_, t)| surviving.contains(&t.id)).map(|(i, _)| i).collect();
        let anchor_id = if surviving.contains(&clicked) { clicked } else { surviving[0] };
        let Some(clicked_index) = self.tabs.iter().position(|t| t.id == anchor_id) else { return };
        let targets = {
            let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
            let tmux_flags: Vec<bool> = self.tabs.iter().map(|t| self.tmux_of(t.focused()).is_some()).collect();
            let groups = self.group_order();
            let parents = self.parent_order();
            tab_menu::selection_targets(&pinned, &tmux_flags, &groups, &parents, &selected_indexes, clicked_index)
        };
        let Some(targets) = targets.filter(|t| t.can_toggle_pinned) else { return };
        let pin_ids: Vec<u64> = targets.pin_order.iter().filter_map(|&i| self.tabs.get(i).map(|t| t.id)).collect();
        self.clear_multi_selection();
        for id in pin_ids {
            if let Some(at) = self.tabs.iter().position(|t| t.id == id)
                && self.tabs[at].pinned != targets.pins
            {
                self.toggle_pin(id);
            }
        }
    }

    /// Closes unpinned tabs outside `tab_ids`, showing the first surviving kept tab before any
    /// close runs when the active tab is among those closing.
    pub(super) fn close_tabs_outside_selection(&mut self, tab_ids: &[u64]) {
        if self.is_searching_tab_bar() || !self.layout_allowed_quiet(LayoutOp::CloseTab) {
            return;
        }
        let open_ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let kept = tab_menu::resolve_surviving_ids(tab_ids, &open_ids);
        if kept.is_empty() {
            return;
        }
        let closing_ids: Vec<u64> = self.tabs.iter().filter(|t| !kept.contains(&t.id) && !t.pinned).map(|t| t.id).collect();
        if closing_ids.is_empty() {
            return;
        }
        if let Some(window) = self.current_window()
            && self.tabs.get(self.active).is_some_and(|t| !t.pinned && closing_ids.contains(&t.id))
        {
            self.pending_close_kept.insert(window, kept);
        }
        self.close_tabs(closing_ids, CloseTabs::Others);
    }

    /// Pin Tab or Unpin Tab for the tab `tab` (its id). A tmux tab never pins. A grouped tab
    /// pins or unpins its whole top-level group (including sub-groups), refused whole when any
    /// member is a tmux tab, so the group never straddles the pinned boundary (`tab_groups::apply_pin`,
    /// `PTS:372-392`).
    pub(super) fn toggle_pin(&mut self, tab: u64) {
        if self.is_searching_tab_bar() || self.tab_bar_hides_groups() {
            return;
        }
        let Some(at) = self.tabs.iter().position(|t| t.id == tab) else { return };
        if self.tmux_of(self.tabs[at].focused()).is_some() || !self.layout_allowed(LayoutOp::ReorderTab) {
            return;
        }
        let pinned = !self.tabs[at].pinned;
        let members: Vec<usize> = match self.tabs[at].group.as_ref().filter(|g| !g.id.is_empty()).map(|g| g.top_level_id().to_string()) {
            Some(gid) => self.members(&gid),
            None => vec![at],
        };
        if members.iter().any(|&i| self.tmux_of(self.tabs[i].focused()).is_some()) {
            return;
        }
        let order = {
            let groups: Vec<Option<&str>> = self.tabs.iter().map(|t| t.group.as_ref().map(|g| g.top_level_id())).collect();
            let flags: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
            tab_groups::apply_pin(&groups, &flags, &members, pinned)
        };
        for &i in &members {
            self.tabs[i].pinned = pinned;
        }
        self.clear_multi_selection();
        self.apply_order(&order);
        self.settle_tabs();
        self.tmux_reorder();
        self.invalidate_tab_bar_scene();
        self.relayout();
        self.redraw();
    }

    /// A pinned tab's width in pixels: `PinnedTabWidth` points at the window's scale.
    #[allow(dead_code)] // 13h reads it.
    pub(super) fn pinned_width(&self) -> f32 {
        self.tab_settings().pinned_width * self.scale()
    }

    /// The tab at `at` joins the group `id` (None: no group) and takes its definition and pin
    /// state from the other members (`tab_groups::join`, `PT reconcileTabGroupDefinitionForTab:`);
    /// the sole carrier of an id keeps its own. The order is left to the caller to settle.
    pub(super) fn set_tab_group(&mut self, at: usize, id: Option<String>) {
        let Some(tab) = self.tabs.get(at) else { return };
        let others: Vec<(Option<&TabGroup>, bool)> = self.tabs.iter().enumerate().filter(|(i, _)| *i != at).map(|(_, t)| (t.group.as_ref(), t.pinned)).collect();
        let (group, pinned) = tab_groups::join(tab.group.as_ref(), id, tab.pinned, &others);
        let tab = &mut self.tabs[at];
        tab.group = group;
        tab.pinned = pinned;
    }

    /// Move Tab Left (`offset` -1) or Right (+1) for the selected tab, one step by
    /// `tab_groups::nested_single_tab_move` (or `single_tab_move` when unnested). Lock Layout refuses.
    pub(super) fn move_active_tab(&mut self, offset: i32) {
        if self.tabs.len() < 2 || !self.layout_allowed(LayoutOp::ReorderTab) {
            return;
        }
        if self.move_active_tab_ordered_or_searching(offset) {
            return;
        }
        self.clear_multi_selection();
        let step = {
            let groups: Vec<Option<&str>> = self.tabs.iter().map(|t| t.group.as_ref().map(|g| g.id.as_str())).collect();
            let parents: Vec<Option<&str>> = self.tabs.iter().map(|t| t.group.as_ref().and_then(|g| g.parent_id())).collect();
            let order: Vec<Option<&str>> = self.tabs.iter().map(|t| t.group.as_ref().map(|g| g.top_level_id())).collect();
            let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
            tab_groups::nested_single_tab_move(&groups, &parents, self.active, offset)
                .unwrap_or_else(|| tab_groups::single_tab_move(&order, &pinned, self.active, offset))
        };
        if step.changes_membership {
            self.set_tab_group(self.active, step.new_group);
        } else {
            self.apply_order(&step.order);
        }
        self.settle_tabs();
        self.tmux_reorder();
        self.invalidate_tab_bar_scene();
    }

    /// Repairs nesting deeper than 1 level in this window (`tab_groups::nesting_depth_repairs`),
    /// returning true if any tab changed.
    pub(super) fn repair_nesting_depth(&mut self) -> bool {
        apply_depth_repairs(&mut self.tabs)
    }

    /// The tabs take iTerm2's canonical order (`tab_groups::canonical_order_nested`: pinned tabs
    /// first, top-level groups together, sub-groups together inside parents), keeping the selected
    /// tab by id, repairing >1 level nesting first, then normalizing definitions and collapsed states.
    pub(super) fn settle_tabs(&mut self) -> bool {
        let repaired = self.repair_nesting_depth();
        let order = {
            let groups = self.group_order();
            let parents = self.parent_order();
            let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
            tab_groups::canonical_order_nested(&groups, &parents, &pinned)
        };
        let moved = order.iter().enumerate().any(|(k, i)| k != *i);
        if moved {
            self.apply_order(&order);
        }
        let mut groups: Vec<Option<TabGroup>> = self.tabs.iter().map(|t| t.group.clone()).collect();
        tab_groups::normalize_tab_groups(&mut groups, self.active);
        for (t, g) in self.tabs.iter_mut().zip(groups) {
            t.group = g;
        }
        moved || repaired
    }

    /// The tabs take `order` (indices of the tabs as they are, each once), the selected tab
    /// kept by id.
    pub(super) fn apply_order(&mut self, order: &[usize]) {
        if order.iter().enumerate().any(|(k, &i)| k != i) {
            self.clear_multi_selection();
        }
        let active = self.tabs.get(self.active).map(|t| t.id);
        let mut old: Vec<Option<Tab>> = std::mem::take(&mut self.tabs).into_iter().map(Some).collect();
        self.tabs = order.iter().filter_map(|&i| old.get_mut(i).and_then(Option::take)).collect();
        if let Some(a) = active.and_then(|a| self.tabs.iter().position(|t| t.id == a)) {
            self.active = a;
        }
    }

    /// Each tab's group id, in tab order (None when ungrouped).
    pub(super) fn group_order(&self) -> Vec<Option<&str>> {
        self.tabs.iter().map(|t| t.group.as_ref().map(|g| g.id.as_str()).filter(|g| !g.is_empty())).collect()
    }

    /// Each tab's parent group id, in tab order (None when top-level or ungrouped).
    pub(super) fn parent_order(&self) -> Vec<Option<&str>> {
        self.tabs.iter().map(|t| t.group.as_ref().and_then(|g| g.parent_id())).collect()
    }

    /// The indices of every tab in `group` (direct members and any sub-groups whose parent is `group`).
    pub(super) fn members(&self, group: &str) -> Vec<usize> {
        (0..self.tabs.len()).filter(|&i| self.tabs[i].group.as_ref().is_some_and(|g| g.is_in(group))).collect()
    }

    /// True if collapsing `group` would hide every tab in the window.
    fn is_whole_window_group(&self, group: &str) -> bool {
        let members = self.members(group);
        !members.is_empty() && members.len() == self.tabs.len()
    }

    /// The ids of the tabs at `indices`.
    pub(super) fn tab_ids(&self, indices: &[usize]) -> Vec<u64> {
        indices.iter().filter_map(|&i| self.tabs.get(i)).map(|t| t.id).collect()
    }

    /// After a membership change: the order settles, tmux hears a changed order, and the
    /// window lays out again (`PT finalizeTabGroupMembershipChangeForTab:`).
    pub(super) fn group_changed(&mut self) {
        if self.settle_tabs() {
            self.tmux_reorder();
        }
        // Every membership change passes through here, so tmux's copy of the groups stays current.
        self.tmux_groups_changed();
        self.invalidate_tab_bar_scene();
        self.relayout();
        self.redraw();
    }

    /// The selected tab's group (and any collapsed parent) expands so it never hides.
    pub(super) fn expand_selected_group(&mut self) {
        // Selecting during a search, or in a bar with sections, opens nothing; the end of either does.
        if self.is_searching_tab_bar() || self.tab_bar_hides_groups() {
            return;
        }
        if expand_selected(&mut self.tabs, self.active) {
            self.invalidate_tab_bar_scene();
            self.relayout();
            self.redraw();
        }
    }

    /// Add Tab to New Group... (`PT addTab:toNewGroupWithDefaultName:`, `PT:8953-8967`).
    pub(super) fn add_tab_to_new_group(&mut self, event_loop: &ActiveEventLoop, tab: u64) {
        let Some(t) = self.tabs.iter().find(|t| t.id == tab) else { return };
        let look = self.tab_look(t);
        let name = tab_groups::default_name(&requests_ui::tab_label(&look.title, &look.subtitle));
        let Some(window) = self.current_window() else { return };
        self.open_group_prompt(event_loop, tab_groups::NEW_GROUP_TITLE, &name, GroupPrompt::New { window, tab });
    }

    /// Add Tabs to Group > New Group... for the selected `tabs`, suggesting the clicked tab's label.
    pub(super) fn add_tabs_to_new_group(&mut self, event_loop: &ActiveEventLoop, tabs: &[u64], clicked: u64) {
        let open_ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let Some((founder, resolved)) = new_group_multi_plan(&open_ids, tabs, clicked) else { return };
        let Some(t) = self.tabs.iter().find(|t| t.id == founder) else { return };
        let look = self.tab_look(t);
        let name = tab_groups::default_name(&requests_ui::tab_label(&look.title, &look.subtitle));
        let Some(window) = self.current_window() else { return };
        self.open_group_prompt(event_loop, tab_groups::NEW_GROUP_TITLE, &name, GroupPrompt::NewMulti { window, tabs: resolved, clicked });
    }

    /// Move Tab to New Sub-group... for `tab` already in a top-level group.
    pub(super) fn add_tab_to_new_subgroup(&mut self, event_loop: &ActiveEventLoop, tab: u64) {
        let Some(t) = self.tabs.iter().find(|t| t.id == tab && t.group.as_ref().is_some_and(|g| g.parent.is_none())) else { return };
        let look = self.tab_look(t);
        let name = tab_groups::default_name(&requests_ui::tab_label(&look.title, &look.subtitle));
        let Some(window) = self.current_window() else { return };
        self.open_group_prompt(event_loop, tab_groups::NEW_SUBGROUP_TITLE, &name, GroupPrompt::NewSubgroup { window, tab });
    }

    /// Rename Group... (`PT renameTabGroupWithID:`, `PT:9742-9760`): works for direct or parent groups.
    pub(super) fn rename_group(&mut self, event_loop: &ActiveEventLoop, group: &str) {
        let Some(&first) = self.members(group).first() else { return };
        let name = self.tabs[first].group.as_ref().and_then(|g| g.name_of(group)).unwrap_or("").to_string();
        let Some(window) = self.current_window() else { return };
        self.open_group_prompt(event_loop, tab_groups::RENAME_GROUP_TITLE, &name, GroupPrompt::Rename { window, group: group.to_string() });
    }

    /// The tab group name window (`PT promptForTabGroupName:title:`, `PT:8993-9022`): OK and
    /// Cancel, the text trimmed; an empty name is allowed.
    fn open_group_prompt(&mut self, event_loop: &ActiveEventLoop, title: &str, text: &str, what: GroupPrompt) {
        if let Some((w, _)) = &self.group_prompt {
            return w.focus();
        }
        let Some(g) = self.gpu.as_ref() else { return };
        match PromptWindow::open(event_loop, &g.shared(), title, tab_groups::GROUP_PROMPT, text.trim()) {
            Ok(w) => self.group_prompt = Some((w, what)),
            Err(e) => self.banners.set("window", format!("Could not open the window: {e}")),
        }
    }

    /// Events for the tab group name window. False when `window` is not it.
    pub(super) fn group_prompt_event(&mut self, window: WindowId, event: &WindowEvent) -> bool {
        let Some((w, _)) = self.group_prompt.as_mut() else { return false };
        if w.id() != window {
            return false;
        }
        match event {
            WindowEvent::CloseRequested => self.group_prompt = None,
            WindowEvent::RedrawRequested => match w.redraw() {
                PromptResult::Open | PromptResult::Extra(_) => {}
                PromptResult::Cancel => self.group_prompt = None,
                PromptResult::Ok(text) => {
                    let Some((_, what)) = self.group_prompt.take() else { return true };
                    let name = text.trim().to_string();
                    match what {
                        GroupPrompt::New { window, tab } => {
                            if self.enter(window) {
                                self.make_group(tab, name);
                            }
                        }
                        GroupPrompt::NewMulti { window, tabs, clicked } => {
                            if self.enter(window) {
                                self.make_group_multi(&tabs, clicked, name);
                            }
                        }
                        GroupPrompt::NewSubgroup { window, tab } => {
                            if self.enter(window) {
                                self.make_subgroup(tab, name);
                            }
                        }
                        GroupPrompt::Rename { window, group } => {
                            if self.enter(window) {
                                for i in self.members(&group) {
                                    if let Some(g) = self.tabs[i].group.as_mut() {
                                        g.set_name(&group, name.clone());
                                    }
                                }
                                // Saved with the session, like every other group change.
                                self.mark_state_dirty();
                                self.tmux_groups_changed();
                                self.invalidate_tab_bar_scene();
                                self.redraw();
                            }
                        }
                    }
                }
            },
            other => {
                w.event(other);
            }
        }
        true
    }

    /// The tab `tab` becomes the sole member of a new group named `name`, colored to avoid its
    /// neighbors (`tab_groups::choose_color`).
    fn make_group(&mut self, tab: u64, name: String) {
        let Some(at) = self.tabs.iter().position(|t| t.id == tab) else { return };
        let groups = tab_groups::groups_in_window(self.tabs.iter().map(|t| t.group.as_ref()));
        let in_use: Vec<crate::palette::Rgb> = groups.iter().map(|g| g.color).collect();
        let color = tab_groups::choose_color(&in_use, None, groups.len());
        self.tabs[at].group = Some(TabGroup { id: tab_groups::fresh_id(), name, color, collapsed: false, parent: None });
        self.set_tab_group(at, self.tabs[at].group.as_ref().map(|g| g.id.clone()));
        self.group_changed();
    }

    /// Creates a new top-level group from `tabs`, starting with `clicked` (or the first open
    /// tab if `clicked` closed while the prompt was open) and adding the rest in order.
    fn make_group_multi(&mut self, tabs: &[u64], clicked: u64, name: String) {
        let open_ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let Some((founder_id, resolved)) = new_group_multi_plan(&open_ids, tabs, clicked) else { return };
        let Some(founder_at) = self.tabs.iter().position(|t| t.id == founder_id) else { return };
        let groups = tab_groups::groups_in_window(self.tabs.iter().map(|t| t.group.as_ref()));
        let in_use: Vec<crate::palette::Rgb> = groups.iter().map(|g| g.color).collect();
        let color = tab_groups::choose_color(&in_use, None, groups.len());
        let new_id = tab_groups::fresh_id();
        self.tabs[founder_at].group = Some(TabGroup { id: new_id.clone(), name, color, collapsed: false, parent: None });
        self.add_tabs_to_group(&resolved, &new_id);
    }

    /// The tab `tab` (currently in a top-level group) becomes the sole member of a new sub-group
    /// nested under its current group, colored to differ from its parent (`tab_groups::choose_color`).
    fn make_subgroup(&mut self, tab: u64, name: String) {
        let Some(at) = self.tabs.iter().position(|t| t.id == tab) else { return };
        let Some(current) = self.tabs[at].group.clone().filter(|g| g.parent.is_none()) else { return };
        let parent = tab_groups::ParentGroup { id: current.id, name: current.name, color: current.color, collapsed: false };
        let groups = tab_groups::groups_in_window(self.tabs.iter().map(|t| t.group.as_ref()));
        let in_use: Vec<crate::palette::Rgb> = groups.iter().map(|g| g.color).collect();
        let color = tab_groups::choose_color(&in_use, Some(parent.color), groups.len());
        self.tabs[at].group = Some(TabGroup { id: tab_groups::fresh_id(), name, color, collapsed: false, parent: Some(parent) });
        self.group_changed();
    }

    /// Reason moving `group` into `parent` is disallowed in this window, or None when allowed.
    pub(super) fn reason_group_cannot_move_to_parent(&self, group: &str, parent: &str) -> Option<String> {
        let groups = self.group_order();
        let parents = self.parent_order();
        tab_groups::nesting_refusal(group, Some(parent), &groups, &parents).map(|r| r.reason().to_string())
    }

    /// Moves `group` into `parent` (Some), or out to top-level (None), reordering via
    /// `tab_groups::nesting_order` so un-nested sub-groups sit after their former parent.
    pub(super) fn move_group_to_parent(&mut self, group: &str, parent: Option<&str>) {
        let new_parent = match parent {
            Some(pid) => {
                if self.reason_group_cannot_move_to_parent(group, pid).is_some() {
                    return;
                }
                let Some(p) = self.tabs.iter().find_map(|t| t.group.as_ref().and_then(|g| g.parent_def(pid))) else { return };
                Some(p)
            }
            None => None,
        };
        let old_parent = self.tabs.iter().find_map(|t| t.group.as_ref().filter(|g| g.id == group).and_then(|g| g.parent_id()).map(str::to_string));
        let mut changed = false;
        for t in &mut self.tabs {
            if let Some(g) = t.group.as_mut().filter(|g| g.id == group) {
                g.parent = new_parent.clone();
                changed = true;
            }
        }
        if changed {
            let order = {
                let groups = self.group_order();
                let parents = self.parent_order();
                tab_groups::nesting_order(group, parent.or(old_parent.as_deref()), &groups, &parents)
            };
            self.apply_order(&order);
            self.group_changed();
        }
    }

    /// Add Tab to Group > a group (`PT addTabToExistingGroup:`, `PT:8969-8984`): the tab
    /// joins it, taking its name, color, collapsed and pinned state, and moves into its run.
    pub(super) fn add_tab_to_group(&mut self, tab: u64, group: &str) {
        let Some(at) = self.tabs.iter().position(|t| t.id == tab) else { return };
        if self.members(group).is_empty() {
            return;
        }
        self.set_tab_group(at, Some(group.to_string()));
        self.group_changed();
    }

    /// Add Tabs to Group > an existing group (`PT addTabs:toTabGroupWithID:`): each tab takes on
    /// the group's name, color, collapsed state, and pinned state while preserving tab order.
    pub(super) fn add_tabs_to_group(&mut self, tab_ids: &[u64], group: &str) {
        let Some(&first) = self.members(group).first() else {
            self.clear_multi_selection();
            return;
        };
        let group_pinned = self.tabs[first].pinned;
        let target_parent = self.tabs[first]
            .group
            .as_ref()
            .filter(|g| g.id == group)
            .and_then(|g| g.parent_id())
            .map(str::to_string);
        let joining: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| tab_ids.contains(&t.id))
            .map(|(i, _)| i)
            .collect();
        let order = {
            let groups = self.group_order();
            let parents = self.parent_order();
            let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
            tab_groups::multi_join_order(&groups, &parents, &pinned, &joining, group, target_parent.as_deref(), group_pinned)
        };
        for &idx in &joining {
            if self.tabs[idx].group.as_ref().is_some_and(|g| g.id == group) {
                continue;
            }
            self.set_tab_group(idx, Some(group.to_string()));
        }
        self.apply_order(&order);
        self.clear_multi_selection();
        self.group_changed();
    }

    /// Remove Tabs from Group (`PT removeTabsFromTheirGroups:`): sub-group tabs move into their
    /// parent group; top-level group tabs ungroup.
    pub(super) fn remove_tabs_from_groups(&mut self, tab_ids: &[u64]) {
        if tab_ids.is_empty() {
            self.clear_multi_selection();
            return;
        }
        let mut changed = false;
        for &id in tab_ids {
            let Some(at) = self.tabs.iter().position(|t| t.id == id) else { continue };
            let Some(parent_id) = self.tabs[at].group.as_ref().map(|g| g.parent.as_ref().map(|p| p.id.clone())) else {
                continue;
            };
            self.set_tab_group(at, parent_id);
            changed = true;
        }
        self.clear_multi_selection();
        if changed {
            self.group_changed();
        }
    }

    /// Remove Tab from Group (`PT removeTabFromGroup:label:`, `PT:9048-9061`): a tab in a
    /// sub-group moves up into its parent group; a tab in a top-level group leaves groups.
    pub(super) fn remove_tab_from_group(&mut self, tab: u64) {
        let Some(at) = self.tabs.iter().position(|t| t.id == tab) else { return };
        let Some(parent_id) = self.tabs[at].group.as_ref().map(|g| g.parent.as_ref().map(|p| p.id.clone())) else {
            return;
        };
        self.set_tab_group(at, parent_id);
        self.group_changed();
    }

    /// Remove All Tabs from Group (`PT ungroupTabGroup:`, `PT:9762-9769`): a sub-group's tabs
    /// move up into its parent; a top-level group ungroups all direct and sub-group tabs.
    pub(super) fn ungroup(&mut self, group: &str) {
        let members = self.members(group);
        let Some(&first) = members.first() else { return };
        let parent_id = self.tabs[first].group.as_ref().filter(|g| g.id == group).and_then(|g| g.parent.as_ref().map(|p| p.id.clone()));
        for i in members {
            self.set_tab_group(i, parent_id.clone());
        }
        self.group_changed();
    }

    /// Group Color (`PT setTabGroupColor:forGroupID:`, `PT:9511-9523`): every member (or parent).
    pub(super) fn set_group_color(&mut self, group: &str, color: crate::palette::Rgb) {
        for i in self.members(group) {
            if let Some(g) = self.tabs[i].group.as_mut() {
                g.set_color(group, color);
            }
        }
        self.mark_state_dirty();
        self.tmux_groups_changed();
        self.invalidate_tab_bar_scene();
        self.redraw();
    }

    /// Collapse Group (`PT collapseTabGroup:animated:`, `PT:9538-9593`): selection first
    /// leaves the group, then every member (or nested child of a parent) hides in the bar.
    /// Refused silently for a group that is the whole window.
    pub(super) fn collapse_group(&mut self, group: &str) {
        // A bar with sections shows no groups: collapsing would not show, but would move the selection.
        if self.tab_bar_hides_groups() {
            return;
        }
        let members = self.members(group);
        if members.is_empty() || members.len() == self.tabs.len() {
            return;
        }
        if members.contains(&self.active) {
            let outside = (1..self.tabs.len())
                .flat_map(|d| [self.active + d, self.active.saturating_sub(d)])
                .find(|&i| i < self.tabs.len() && !members.contains(&i) && !self.tabs[i].group.as_ref().is_some_and(|g| g.hidden()));
            if let Some(i) = outside {
                self.select_tab(i);
            } else if let Some(i) = (1..self.tabs.len())
                .flat_map(|d| [self.active + d, self.active.saturating_sub(d)])
                .find(|&i| i < self.tabs.len() && !members.contains(&i))
            {
                self.select_tab(i);
                self.expand_selected_group();
            } else {
                return;
            }
        }
        let collapsed_ids: Vec<u64> = self.members(group).iter().filter_map(|&i| self.tabs.get(i).map(|t| t.id)).collect();
        for i in self.members(group) {
            if let Some(g) = self.tabs[i].group.as_mut() {
                g.set_collapsed(group, true);
            }
        }
        self.deselect_collapsed_tabs(&collapsed_ids);
        self.tmux_groups_changed();
        self.invalidate_tab_bar_scene();
        self.relayout();
        self.redraw();
    }

    /// Expand Group (`PT expandTabGroup:animated:`, `PT:9599-9619`); an expanded group stays.
    pub(super) fn expand_group(&mut self, group: &str) {
        let mut changed = false;
        for i in self.members(group) {
            if let Some(g) = self.tabs[i].group.as_mut()
                && g.is_collapsed(group)
            {
                g.set_collapsed(group, false);
                changed = true;
            }
        }
        if changed {
            self.tmux_groups_changed();
            self.invalidate_tab_bar_scene();
            self.relayout();
            self.redraw();
        }
    }

    /// A click on a group's chip (`PT toggleTabGroupCollapsed:`, `PT:9621-9637`): a collapsed
    /// group expands, an expanded one collapses unless it is the whole window.
    pub(super) fn toggle_group_collapsed(&mut self, group: &str) {
        if self.is_searching_tab_bar() || self.tab_bar_hides_groups() {
            return;
        }
        let Some(&first) = self.members(group).first() else { return };
        if self.tabs[first].group.as_ref().is_some_and(|g| g.is_collapsed(group)) {
            self.expand_group(group);
        } else if !self.is_whole_window_group(group) {
            self.collapse_group(group);
        }
    }

    /// Select Next Tab Group (`offset` 1) or Select Previous Tab Group (-1)
    /// (`PT selectTabGroupByOffset:`, `PT:2930-2950`).
    pub(super) fn select_tab_group(&mut self, offset: i32) {
        if self.tab_bar_hides_groups() {
            // A bar with sections shows no groups: step among the tabs shown.
            self.step_tab(offset > 0);
            return;
        }
        // A sorted bar steps in the order it shows (groups stay together, so a group is crossed
        // the same way); a search steps among the tabs shown, starting from the selected one.
        let order: Vec<usize> = if self.tab_bar_is_sorted() { self.tab_indices_in_shortcut_order() } else { (0..self.tabs.len()).collect() };
        let visible = self.visible_flags_for_navigation(self.is_searching_tab_bar());
        let order: Vec<usize> = order.into_iter().filter(|&i| visible.get(i).copied().unwrap_or(true) || i == self.active).collect();
        let Some(at) = order.iter().position(|&i| i == self.active) else { return };
        let (groups, parents) = (self.group_order(), self.parent_order());
        let g: Vec<Option<&str>> = order.iter().map(|&i| groups[i]).collect();
        let p: Vec<Option<&str>> = order.iter().map(|&i| parents[i]).collect();
        if let Some(pos) = tab_groups::select_by_offset_nested(&g, &p, at, offset) {
            self.select_tab(order[pos]);
        }
    }

    /// Close Group (`PT closeTabGroup:`, `PT:9845-9851`): every member, pinned ones too.
    pub(super) fn close_group(&mut self, group: &str) {
        let ids = self.tab_ids(&self.members(group));
        self.close_tabs(ids, CloseTabs::Group);
    }

    /// The group menu's Close Other Tabs (`PT closeTabsOutsideGroup:`, `PT:9853-9862`): every
    /// tab outside the group (including sub-groups when invoked on parent) except pinned ones.
    pub(super) fn close_tabs_outside_group(&mut self, group: &str) {
        let outside: Vec<usize> = (0..self.tabs.len()).filter(|&i| self.tabs[i].group.as_ref().is_none_or(|g| !g.is_in(group)) && !self.tabs[i].pinned).collect();
        let ids = self.tab_ids(&outside);
        self.close_tabs(ids, CloseTabs::Outside);
    }

    /// The group menu's Close Tabs to the Right, Close Tabs Below on a side bar
    /// (`PT closeTabsRightOfGroup:`, `PT:9864-9880`): every tab after the group's last member
    /// but the pinned ones.
    pub(super) fn close_tabs_right_of_group(&mut self, group: &str) {
        let Some(&last) = self.members(group).last() else { return };
        let right: Vec<usize> = (last + 1..self.tabs.len()).filter(|&i| !self.tabs[i].pinned).collect();
        let ids = self.tab_ids(&right);
        self.close_tabs(ids, CloseTabs::Right);
    }

    /// Closes the tabs `ids` after one question (`PT closeTabs:confirmWith:skippingPinned:
    /// alwaysConfirm:`, `PT:9890-9917`): iTerm2's persistent warning, in the alert queue, asked
    /// once while the same question waits; each tab then closes as `closeTab:` does, a tmux tab
    /// asking tmux. The group commands always ask; a tab's Close Other Tabs and Close Tabs to the
    /// Right ask only when a tab would ask closed alone (Prompt Before Closing, a lock) or
    /// "Confirm closing multiple sessions" applies, and list the running jobs
    /// (`close_rules::batch_prompt_with`). Lock Layout refuses.
    fn close_tabs(&mut self, ids: Vec<u64>, what: CloseTabs) {
        if ids.is_empty() || !self.layout_allowed(LayoutOp::CloseTab) {
            return;
        }
        let Some(window) = self.current_window() else { return };
        let vertical = tab_position::vertical(self.tab_position());
        let tabs = self.batch_tab_jobs(&ids);
        let panes: Vec<PaneId> = ids.iter().filter_map(|id| self.tabs.iter().find(|t| t.id == *id)).flat_map(|t| t.layout.panes()).collect();
        let rules = close_rules::BatchRules { always: what.always_asks(), confirm_multiple: self.globals.bool("OnlyWhenMoreTabs") };
        let notes: Vec<String> = self.workgroup_close_warning(&panes).into_iter().collect();
        let Some(prompt) = close_rules::batch_prompt_with(&tabs, rules, &notes) else {
            // Nothing to ask: they close on the loop's next pass, as an answered Close does.
            self.pending_tab_closes.push((window, ids));
            return;
        };
        let ask = close_tabs_ask_with(window, what, vertical, ids, &prompt);
        if !self.alert_waits(|then| *then == ask.then) {
            self.ask_scripts(ask);
        }
    }

    /// The Close Tabs question answered (`Then::CloseTabs`): Close (0) closes the tabs of
    /// `ids` still in `window` on the loop's next pass (a close needs the event loop); Cancel,
    /// or closing the alert, closes nothing.
    pub(super) fn close_tabs_answered(&mut self, window: WindowId, ids: Vec<u64>, index: usize) {
        if let Some(closes) = answered_closes(window, ids, index) {
            self.pending_tab_closes.push(closes);
        } else {
            self.pending_close_kept.remove(&window);
        }
    }

    /// Runs the closes Close Tabs answers left, each in the window it was asked from (gone
    /// with it: nothing); Lock Layout, turned on meanwhile, refuses.
    pub(super) fn finish_tab_closes(&mut self, event_loop: &ActiveEventLoop) {
        for (window, ids) in std::mem::take(&mut self.pending_tab_closes) {
            let kept = self.pending_close_kept.remove(&window);
            if self.enter(window) && self.layout_allowed(LayoutOp::CloseTab) {
                if let Some(kept_ids) = kept
                    && let Some(first_kept) = kept_ids.into_iter().find_map(|id| self.tabs.iter().position(|t| t.id == id))
                {
                    self.select_tab(first_kept);
                }
                self.close_each(ids, event_loop);
            }
        }
    }

    /// Closes the tabs `ids` as `closeTab:` does, asking nothing (a tmux tab asks tmux). A tab
    /// that closed on its own meanwhile, while the question was up or while an earlier one
    /// closed, is skipped (`PT closeTabs:`).
    fn close_each(&mut self, ids: Vec<u64>, event_loop: &ActiveEventLoop) {
        let Some(window) = self.current_window() else { return };
        for id in ids {
            // The window goes with its last tab.
            if !self.enter(window) {
                break;
            }
            let open: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
            if close_rules::still_open(&[id], &open).is_empty() {
                continue;
            }
            let Some(i) = self.tabs.iter().position(|t| t.id == id) else { continue };
            if !self.tmux_close_tab(i) {
                self.close_tab_now(i, event_loop);
            }
        }
    }

    /// Move Group to New Window (`PT moveTabGroupToNewWindow:`, `PT:9771-9780`): the members
    /// go to a new window keeping their group; nothing happens when the group is the whole
    /// window. A tab holding a loaded recording never moves, so neither does its group.
    pub(super) fn move_group_to_new_window(&mut self, group: &str) {
        let members = self.members(group);
        if members.is_empty() || members.len() == self.tabs.len() || members.iter().any(|&i| self.holds_recording(&self.tabs[i])) || !self.layout_allowed(LayoutOp::MoveTab) {
            return;
        }
        // Lock Layout beeps here; `take_group` keeps the selection, or moves it to the nearest
        // tab outside the group.
        let Some((mut moving, _)) = self.take_group(group) else { return };
        if moving.first().and_then(|t| t.group.as_ref()).is_some_and(|g| g.id == group && g.parent.is_some()) {
            for t in &mut moving {
                if let Some(g) = t.group.as_mut() {
                    g.clear_parent();
                }
            }
        }
        self.pending_windows.push(windows_ui::NewWindow::Tabs(moving));
        self.group_changed();
    }

    /// Save Group as Window Arrangement... (`PT saveTabGroupAsWindowArrangement:`,
    /// `PT:9782-9796`): the arrangement name window, saving only the members (stripping parent
    /// when saving a sub-group).
    pub(super) fn save_group_arrangement(&mut self, event_loop: &ActiveEventLoop, group: &str) {
        let members = self.members(group);
        let is_sub = members.first().and_then(|&i| self.tabs[i].group.as_ref()).is_some_and(|g| g.id == group && g.parent.is_some());
        let ids = self.tab_ids(&members);
        let Some(window) = self.current_window().filter(|_| !ids.is_empty()) else { return };
        self.open_save_arrangement_for(event_loop, arrange_ui::SaveWhat::Tabs(window, ids, is_sub));
    }

    /// New Tab in Group (`PT newTabInGroup:`, `PT:14346-14357`): a new tab of the default
    /// profile just after the group's last member, joining the group.
    pub(super) fn new_tab_in_group(&mut self, group: &str) {
        let Some(&last) = self.members(group).last() else { return };
        let before = self.tabs.len();
        self.new_tab(None);
        let Some(at) = move_new_tab(&mut self.tabs, before, last) else { return };
        self.active = at;
        self.set_tab_group(at, Some(group.to_string()));
        self.group_changed();
    }

    /// A New Tab just opened at `at` joins the group the selected tab `from` was in when it
    /// landed right after it (`tab_groups::inherited_group`), then the order settles (beside
    /// a pinned tab it goes after the pinned ones).
    pub(super) fn new_tab_joins_group(&mut self, at: usize, from: usize, group: Option<String>) {
        if let Some(g) = tab_groups::inherited_group(from, group.as_deref(), at) {
            self.set_tab_group(at, Some(g));
        }
        if self.settle_tabs() {
            self.tmux_reorder();
        }
    }

    /// Duplicate Tab (`PT duplicateTab:`, `PT createDuplicateOfTab:`, `PT:14414-14535`): a
    /// copy of the tab at `at` with every pane, split, profile and folder, new sessions in
    /// them. It opens where a new tab of the current profile would: in a new window it opens
    /// alone with no group; in this window it goes where `duplicate_placement` says, joins the
    /// original's group and is selected. Lock Layout refuses.
    pub(super) fn duplicate_tab(&mut self, at: usize) {
        if at >= self.tabs.len() || !self.layout_allowed(LayoutOp::AddTab) {
            return;
        }
        let guid = self.focused_guid();
        if self.new_tab_opens_window(guid.as_deref()) {
            let Some(value) = self.snapshot_tab(at) else { return };
            match self.build_tab(&value, None, false, false) {
                Ok(mut tab) => {
                    tab.group = None;
                    self.pending_windows.push(windows_ui::NewWindow::Tab(tab));
                }
                Err(e) => self.banners.set("arrangement", format!("Could not duplicate the tab: {e}")),
            }
            return self.redraw();
        }
        if let Some(i) = self.duplicate_here(at).and_then(|id| self.tabs.iter().position(|t| t.id == id)) {
            self.select_tab(i);
        }
        self.group_changed();
    }

    /// Duplicate Group (`PT duplicateTabGroup:`, `PT:9798-9843`): duplicates a group (and
    /// any nested sub-groups with fresh IDs) or a sub-group (staying inside its parent).
    pub(super) fn duplicate_group(&mut self, group: &str) {
        let members = self.members(group);
        let Some(first) = members.first().and_then(|&i| self.tabs[i].group.clone()) else { return };
        if !self.layout_allowed(LayoutOp::AddTab) {
            return;
        }
        let copy_id = tab_groups::fresh_id();
        let is_sub = first.id == group && first.parent.is_some();
        let top_name = first.name_of(group).unwrap_or("").to_string();
        let top_color = first.color_of(group).unwrap_or(first.color);
        let copy_name = tab_groups::copy_name(&top_name);
        let mut sub_ids: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut last = None;
        for id in self.tab_ids(&members) {
            let Some(at) = self.tabs.iter().position(|t| t.id == id) else { continue };
            let Some(orig) = self.tabs[at].group.clone() else { continue };
            let Some(made) = self.duplicate_here(at) else { continue };
            let new_group = if is_sub {
                TabGroup { id: copy_id.clone(), name: copy_name.clone(), color: top_color, collapsed: false, parent: orig.parent.clone() }
            } else if orig.id == group {
                TabGroup { id: copy_id.clone(), name: copy_name.clone(), color: top_color, collapsed: false, parent: None }
            } else {
                let sid = sub_ids.entry(orig.id.clone()).or_insert_with(tab_groups::fresh_id).clone();
                TabGroup {
                    id: sid,
                    name: orig.name,
                    color: orig.color,
                    collapsed: false,
                    parent: Some(tab_groups::ParentGroup { id: copy_id.clone(), name: copy_name.clone(), color: top_color, collapsed: false }),
                }
            };
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == made) {
                t.pinned = false;
                t.group = Some(new_group);
            }
            last = Some(made);
        }
        if let Some(i) = last.and_then(|id| self.tabs.iter().position(|t| t.id == id)) {
            self.select_tab(i);
        }
        self.group_changed();
    }

    /// A copy of the tab at `at` in this window (`snapshot_tab`, then `build_tab`), placed by
    /// `duplicate_placement` and joined to the original's group. Its id; None when it could
    /// not be made (a banner says why).
    fn duplicate_here(&mut self, at: usize) -> Option<u64> {
        let value = self.snapshot_tab(at)?;
        let tmux = self.tmux_of(self.tabs[at].focused()).is_some();
        let (place, group) = duplicate_placement(at, self.tabs.len(), self.globals.bool("DuplicatedTabsOpenAdjacentToOriginal"), tmux, true, self.tabs[at].group.as_ref());
        let tab = match self.build_tab(&value, None, false, false) {
            Ok(t) => t,
            Err(e) => {
                self.banners.set("arrangement", format!("Could not duplicate the tab: {e}"));
                return None;
            }
        };
        let id = tab.id;
        let i = place.unwrap_or(self.tabs.len()).min(self.tabs.len());
        if i <= self.active && !self.tabs.is_empty() {
            self.active += 1;
        }
        self.tabs.insert(i, tab);
        self.set_tab_group(i, group.map(|g| g.id));
        Some(id)
    }

    /// The tab context menu for the tab `tab` (its id) at the pointer
    /// (`PT tabView:menuForTabViewItem:`); the picks come back as `tab-menu:` ids.
    pub(super) fn show_tab_menu(&mut self, tab: u64) {
        let Some(index) = self.tabs.iter().position(|t| t.id == tab) else { return };
        let html = self.globals.bool("HTMLTabTitles");
        // Each tab's title as plain text (a menu item has one line).
        let labels = self.tabs.iter().map(|t| tab_layout::plain_title(&tab_layout::limit_title(&self.tab_look(t).title), html)).collect();
        let groups = tab_groups::groups_in_window(self.tabs.iter().map(|t| t.group.as_ref()))
            .into_iter()
            .map(|g| (g.id, g.name, g.parent.is_some()))
            .collect();
        let t = &self.tabs[index];
        let tab_groups = self.tabs.iter().map(|t| t.group.as_ref().map(|g| g.id.clone()).filter(|g| !g.is_empty())).collect();
        let tab_parents = self.tabs.iter().map(|t| t.group.as_ref().and_then(|g| g.parent_id()).map(str::to_string)).collect();
        let tab_tmux = self.tabs.iter().map(|t| self.tmux_of(t.focused()).is_some()).collect();
        let multi_selected = self.multi_selected_tab_ids();
        let snoozable = self.tab_snoozable_panes(t);
        let snooze = self.snooze_state_for(&snoozable);
        let ctx = TabCtx {
            tab,
            labels,
            ids: self.tabs.iter().map(|t| t.id).collect(),
            index,
            pinned: self.tabs.iter().map(|t| t.pinned).collect(),
            tmux: self.tmux_of(t.focused()).is_some(),
            vertical: tab_position::vertical(self.tab_position()),
            group: t.group.as_ref().map(|g| g.id.clone()).filter(|g| !g.is_empty()),
            in_subgroup: t.group.as_ref().is_some_and(|g| g.parent.is_some()),
            groups,
            tab_groups,
            tab_parents,
            tab_tmux,
            multi_selected,
            layout_locked: self.win_locks.layout,
            snooze,
            searching: self.is_searching_tab_bar(),
            sorted: self.tab_bar_is_sorted(),
            hides_groups: self.tab_bar_hides_groups(),
        };
        self.show_entries(&tab_menu::tab_menu(&ctx), "Tab menu");
    }

    /// A group chip's context menu (`PT tabView:menuForTabGroup:`); the picks come back as
    /// `tab-group-menu:` ids. Nothing for a group with no members.
    pub(super) fn show_group_menu(&mut self, group: &str) {
        let Some(&first) = self.members(group).first() else { return };
        let collapsed = self.tabs[first].group.as_ref().is_some_and(|g| g.is_collapsed(group));
        let whole = self.is_whole_window_group(group);
        let vertical = tab_position::vertical(self.tab_position());
        let has_parent = self.tabs[first].group.as_ref().is_some_and(|g| g.id == group && g.parent.is_some());
        let targets = move_into_targets(&self.tabs, group);
        self.show_entries(&tab_menu::group_menu_with_options(group, collapsed, whole, vertical, &targets, has_parent, self.is_searching_tab_bar()), "Tab group menu");
    }

    /// A pick from the tab or group context menu runs it (`PT:8253-8500`, `PT:9427-9478`).
    /// False when `id` is neither menu's.
    pub(super) fn tab_menu_picked(&mut self, id: &str, event_loop: &ActiveEventLoop) -> bool {
        let Some((action, target)) = tab_menu::parse(id) else { return false };
        if id.starts_with(tab_menu::GROUP_PREFIX) {
            self.group_menu_action(&action, &target, event_loop);
        } else if action == "join-multi" {
            if let Some((_, snapshotted, group)) = tab_menu::parse_multi_join(&target) {
                let open_ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
                let surviving = tab_menu::resolve_surviving_ids(&snapshotted, &open_ids);
                if !surviving.is_empty() {
                    self.add_tabs_to_group(&surviving, &group);
                }
            }
        } else if matches!(
            action.as_str(),
            "duplicate-multi"
                | "close-multi"
                | "close-others-multi"
                | "move-window-multi"
                | "pin-multi"
                | "save-multi"
                | "color-multi"
                | "new-group-multi"
                | "remove-group-multi"
        ) {
            if let Some((clicked, snapshotted)) = tab_menu::parse_multi(&target) {
                self.tab_menu_multi_action(&action, clicked, &snapshotted, event_loop);
            }
        } else {
            let (tab, group) = target.split_once(':').map_or((target.as_str(), None), |(t, g)| (t, Some(g)));
            if let Ok(tab) = tab.parse::<u64>() {
                self.tab_menu_action(&action, tab, group, event_loop);
            }
        }
        self.redraw();
        true
    }

    /// Runs a multi-tab context menu action (`action`) over `snapshotted` tabs still open in
    /// this window, skipping any tabs that closed while the menu was open.
    fn tab_menu_multi_action(&mut self, action: &str, clicked: u64, snapshotted: &[u64], event_loop: &ActiveEventLoop) {
        let open_ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let surviving = tab_menu::resolve_surviving_ids(snapshotted, &open_ids);
        if surviving.is_empty() {
            return;
        }
        match action {
            "duplicate-multi" => self.duplicate_selected_tabs(&surviving),
            "close-multi" => self.close_tabs(surviving, CloseTabs::Selected),
            "close-others-multi" => self.close_tabs_outside_selection(&surviving),
            "move-window-multi" => self.move_tabs_to_new_window(&surviving, None, event_loop),
            "pin-multi" => self.toggle_selected_tabs_pinned(&surviving, clicked),
            "new-group-multi" => self.add_tabs_to_new_group(event_loop, &surviving, clicked),
            "remove-group-multi" => self.remove_tabs_from_groups(&surviving),
            "save-multi" => {
                if let Some(window) = self.current_window() {
                    self.open_save_arrangement_for(event_loop, arrange_ui::SaveWhat::SelectedTabs(window, surviving));
                }
            }
            "color-multi" => {
                let swatches = tab_layout::tab_colors(&self.globals.string("TabColorMenuOptions"));
                self.open_color_picker(menu::ColorTarget::Tabs(surviving), swatches);
            }
            _ => {}
        }
    }

    /// Runs the tab menu's `action` for the tab `tab` (its id; nothing when it has closed
    /// since); `group` is the group a join picked.
    fn tab_menu_action(&mut self, action: &str, tab: u64, group: Option<&str>, event_loop: &ActiveEventLoop) {
        let Some(at) = self.tabs.iter().position(|t| t.id == tab) else { return };
        match action {
            "select" => self.select_tab(at),
            // `PT renameTabContextualMenuAction:`: the clicked tab (found by id above, so one that
            // closed while the menu was open never gets here) is selected, then its title window
            // opens; the window keeps the id and looks the tab up again when it is confirmed.
            "rename-tab" => {
                self.select_tab(at);
                self.open_title_prompt_for(event_loop, Some(tab));
            }
            // `PT editSession:`: the tab's focused session.
            "edit-session" => {
                let pane = self.tabs[at].focused();
                self.edit_session(Some(pane), event_loop);
            }
            "new-tab" => self.new_tab_beside(at),
            "duplicate" => self.duplicate_tab(at),
            "close" => self.close_tab_at(at, event_loop),
            // `PT closeOtherTabs:` and `closeTabsToTheRight:`: the unpinned tabs, each closed
            // as `closeTab:` does, asking nothing; Lock Layout refuses silently.
            "close-others" | "close-right" if self.layout_allowed_quiet(LayoutOp::CloseTab) => {
                let from = if action == "close-right" { at + 1 } else { 0 };
                let close: Vec<usize> = (from..self.tabs.len()).filter(|&i| i != at && !self.tabs[i].pinned).collect();
                let ids = self.tab_ids(&close);
                // One question for the batch (`PT closeTabs:confirmWith:`); a tab that closes
                // while it is up is skipped when the answer comes.
                self.close_tabs(ids, if action == "close-right" { CloseTabs::RightOfTab } else { CloseTabs::Others });
            }
            "move-window" if self.layout_allowed(LayoutOp::MoveTab) => self.move_tab_at_to_new_window(at),
            "pin" => self.toggle_pin(tab),
            "snooze-until-change" | "snooze-15m" | "snooze-30m" | "snooze-1h" | "snooze-2h" | "snooze-4h" => {
                if let Some(dur) = tab_menu::snooze_action_duration(action) {
                    let targets = self.tab_snoozable_panes(&self.tabs[at]);
                    self.snooze_panes(&targets, dur);
                }
            }
            "snooze-custom" => {
                let targets = self.tab_snoozable_panes(&self.tabs[at]);
                self.open_snooze_prompt(event_loop, targets);
            }
            "unsnooze" => {
                let targets = self.tab_snoozable_panes(&self.tabs[at]);
                self.unsnooze_panes(&targets);
            }
            "new-group" => self.add_tab_to_new_group(event_loop, tab),
            "new-subgroup" => self.add_tab_to_new_subgroup(event_loop, tab),
            "join" => {
                if let Some(g) = group {
                    self.add_tab_to_group(tab, g);
                }
            }
            "rename-group" => {
                if let Some(g) = self.tabs[at].group.as_ref().map(|g| g.id.clone()) {
                    self.rename_group(event_loop, &g);
                }
            }
            "remove-group" => self.remove_tab_from_group(tab),
            // `PT saveTabAsWindowArrangement:`: the arrangement name window, saving this tab.
            "save" => {
                if let Some(window) = self.current_window() {
                    self.open_save_arrangement_for(event_loop, arrange_ui::SaveWhat::Tabs(window, vec![tab], false));
                }
            }
            "color" => {
                let swatches = tab_layout::tab_colors(&self.globals.string("TabColorMenuOptions"));
                self.open_color_picker(menu::ColorTarget::Tab(tab), swatches);
            }
            _ => {}
        }
    }

    /// Runs the group menu's `action` for the group `group`.
    fn group_menu_action(&mut self, action: &str, group: &str, event_loop: &ActiveEventLoop) {
        match action {
            "new-tab" => self.new_tab_in_group(group),
            "collapse" => self.collapse_group(group),
            "expand" => self.expand_group(group),
            "rename" => self.rename_group(event_loop, group),
            "color" => self.open_color_picker(menu::ColorTarget::Group(group.to_string()), tab_groups::PALETTE.to_vec()),
            "duplicate" => self.duplicate_group(group),
            "move-window" => self.move_group_to_new_window(group),
            "move-into" => {
                if let Some((g, parent)) = group.split_once(':') {
                    self.move_group_to_parent(g, Some(parent));
                }
            }
            "move-out" => self.move_group_to_parent(group, None),
            "save" => self.save_group_arrangement(event_loop, group),
            "ungroup" => self.ungroup(group),
            "close" => self.close_group(group),
            "close-others" => self.close_tabs_outside_group(group),
            "close-right" => self.close_tabs_right_of_group(group),
            _ => {}
        }
    }

    /// New Tab to the Right (Below on a side bar) for the tab at `at`
    /// (`PT newTabToTheRight:`, `PT:14329-14343`): a tab of the default profile just after
    /// it, joining its group; the order then settles. In a tmux session it first asks what
    /// kind of tab (`AD newTabAtIndex:didMakeSession:`, `possiblyTmuxValueForWindow:`), in
    /// the alert queue: a new tmux tab opens where tmux places it, Use Default Profile opens
    /// this tab beside it (`tab_beside`), and Cancel opens nothing.
    fn new_tab_beside(&mut self, at: usize) {
        let Some(beside) = self.tabs.get(at).map(|t| t.id) else { return };
        if self.tmux_new_beside(false, true, beside).is_some() {
            return;
        }
        self.tab_beside(at);
    }

    /// New Tab's local tab (`AD newTabAtIndex:`): the default profile's tab at the end, joining
    /// the group of the tab at `from` when it lands right after it.
    pub(super) fn new_tab_local(&mut self, from: usize) {
        let before = self.tabs.len();
        let group = self.tabs.get(from).and_then(|t| t.group.as_ref()).map(|g| g.id.clone());
        self.new_tab(None);
        if self.tabs.len() > before {
            self.new_tab_joins_group(self.tabs.len() - 1, from, group);
        }
    }

    /// New Tab's alternate local tab: the default profile's tab just after the tab at `from`,
    /// selected, joining its group as New Tab would.
    pub(super) fn new_tab_after(&mut self, from: usize) {
        let before = self.tabs.len();
        let group = self.tabs.get(from).and_then(|t| t.group.as_ref()).map(|g| g.id.clone());
        self.new_tab(None);
        if let Some(at) = move_new_tab(&mut self.tabs, before, from) {
            self.active = at;
            self.new_tab_joins_group(at, from, group);
        }
    }

    /// New Tab to the Right's local tab: the default profile's tab just after the tab at
    /// `at`, joining its group, and selected; the order then settles.
    pub(super) fn tab_beside(&mut self, at: usize) {
        let group = self.tabs.get(at).and_then(|t| t.group.as_ref()).map(|g| g.id.clone()).filter(|g| !g.is_empty());
        let before = self.tabs.len();
        self.new_tab(None);
        let Some(new) = move_new_tab(&mut self.tabs, before, at) else { return };
        self.active = new;
        if group.is_some() {
            self.set_tab_group(new, group);
        }
        self.group_changed();
    }
}

pub(super) fn new_group_multi_plan(open_ids: &[u64], tabs: &[u64], clicked: u64) -> Option<(u64, Vec<u64>)> {
    let resolved: Vec<u64> = tabs.iter().copied().filter(|id| open_ids.contains(id)).collect();
    if resolved.is_empty() {
        return None;
    }
    let founder = if resolved.contains(&clicked) { clicked } else { resolved[0] };
    Some((founder, resolved))
}

/// The close commands' question for the tabs `ids` of `window` (`PT:9899-9907`): "<question>
/// (N tabs)" under "Close Tabs", Close or Cancel, the persistent `NoSyncCloseTabGroup`. Closing
/// the alert presses Cancel.
#[cfg(test)]
pub(super) fn close_tabs_ask(window: WindowId, what: CloseTabs, vertical: bool, ids: Vec<u64>) -> super::scripts_alerts::Ask {
    close_tabs_ask_with(window, what, vertical, ids, &close_rules::Prompt { body: String::new() })
}

/// `close_tabs_ask` with the jobs and notes of `prompt` after the question.
pub(super) fn close_tabs_ask_with(window: WindowId, what: CloseTabs, vertical: bool, ids: Vec<u64>, prompt: &close_rules::Prompt) -> super::scripts_alerts::Ask {
    let question = tab_groups::close_question(what, vertical, ids.len());
    // `close_question` ends with its count; the body follows as paragraphs.
    let text = if prompt.body.is_empty() { question } else { format!("{question}\n\n{}", prompt.body) };
    super::scripts_alerts::ask(tab_groups::CLOSE_TABS_HEADING, &text, &tab_groups::CLOSE_TABS_BUTTONS, Some(tab_groups::CLOSE_TABS_ID), crate::warnings::Kind::Persistent, super::scripts_alerts::Then::CloseTabs { window, ids })
}

/// What the Close Tabs answer `index` does (0 is Close): the tabs to close, in their window. Cancel,
/// or closing the alert, closes nothing.
pub(super) fn answered_closes(window: WindowId, ids: Vec<u64>, index: usize) -> Option<(WindowId, Vec<u64>)> {
    (index == 0).then_some((window, ids))
}

/// Collapse Group's plan (`PT collapseTabGroup:animated:`, `PT:9538-9580`) for `group` over
/// the window's group ids `order`, collapsed flags and selected tab `active`: the tab to
/// select first and a group to expand first, so the selected tab is never hidden. The
/// selected tab outside the group needs nothing; inside it, the nearest visible tab outside
/// is selected; when every tab outside is hidden in other collapsed groups, the nearest of
/// them is selected and its group expanded. None when refused: no such group, or the group
/// is the whole window.
pub(super) fn collapse_plan(order: &[Option<&str>], collapsed: &[bool], active: usize, group: &str) -> Option<(Option<usize>, Option<String>)> {
    if !order.contains(&Some(group)) {
        return None;
    }
    if order.get(active).copied().flatten() != Some(group) {
        return Some((None, None));
    }
    if let Some(outside) = tab_groups::nearest_outside(order, collapsed, group) {
        return Some((Some(outside), None));
    }
    if tab_groups::whole_window(order, group) {
        return None;
    }
    // Every tab outside is a hidden member of another collapsed group: land on the nearest
    // with no tab skipped, and expand its group.
    let hidden = tab_groups::nearest_outside(order, &[], group)?;
    Some((Some(hidden), order[hidden].map(str::to_string)))
}

/// `App::expand_selected_group`'s rule over a window's `tabs` with `active` selected: when
/// the selected tab is hidden in a collapsed group, every member of that group expands
/// (`PT expandTabGroupIfSelectedTabIsCollapsed`). True when a flag changed. Every path that
/// changes the selected tab without settling ends here, as a selection does in iTerm2
/// (`PT tabView:didSelectTabViewItem:`).
pub(super) fn expand_selected(tabs: &mut [Tab], active: usize) -> bool {
    let Some(g) = tabs.get(active).and_then(|t| t.group.as_ref()).filter(|g| g.hidden()).cloned() else { return false };
    let mut changed = false;
    if g.collapsed {
        for x in tabs.iter_mut().filter_map(|t| t.group.as_mut()).filter(|x| x.is_in(&g.id)) {
            x.set_collapsed(&g.id, false);
            changed = true;
        }
    }
    if let Some(p) = g.parent.as_ref().filter(|p| p.collapsed) {
        for x in tabs.iter_mut().filter_map(|t| t.group.as_mut()).filter(|x| x.is_in(&p.id)) {
            x.set_collapsed(&p.id, false);
            changed = true;
        }
    }
    changed
}

/// `App::settle_tabs`'s rule over a window's group ids, pinned and collapsed flags and
/// selected tab `active`: the canonical order (input indices; `tab_groups::canonical_order`),
/// each tab's collapsed flag in that order with every group one state and never the selected
/// tab's (`tab_groups::normalized_collapsed`), and the selected tab's index in that order.
pub(super) fn settle_plan(groups: &[Option<&str>], pinned: &[bool], collapsed: &[bool], active: usize) -> (Vec<usize>, Vec<bool>, usize) {
    let order = tab_groups::canonical_order(groups, pinned);
    let active = order.iter().position(|&i| i == active).unwrap_or(0);
    let groups: Vec<Option<&str>> = order.iter().map(|&i| groups[i]).collect();
    let flags: Vec<bool> = order.iter().map(|&i| collapsed.get(i).copied().unwrap_or(false)).collect();
    let flags = tab_groups::normalized_collapsed(&groups, &flags, active);
    (order, flags, active)
}

/// Where Duplicate Tab puts the copy of the tab at `source` among `tabs` tabs
/// (`PT createDuplicateOfTab:inTerminal:`, `PT:14436-14535`): just after the original
/// (Some(index)) in the same window when `DuplicatedTabsOpenAdjacentToOriginal` (`adjacent`)
/// is on and the tab is not a tmux tab, else at the end (None); and the group it keeps: the
/// original's in the same window, none in a new window.
pub(super) fn apply_depth_repairs(tabs: &mut [Tab]) -> bool {
    let repairs = {
        let groups: Vec<Option<&str>> = tabs.iter().map(|t| t.group.as_ref().map(|g| g.id.as_str()).filter(|g| !g.is_empty())).collect();
        let parents: Vec<Option<&str>> = tabs.iter().map(|t| t.group.as_ref().and_then(|g| g.parent_id())).collect();
        tab_groups::nesting_depth_repairs(&groups, &parents)
    };
    if repairs.is_empty() {
        return false;
    }
    for repair in repairs {
        let new_parent = repair
            .new_parent_id
            .as_deref()
            .and_then(|pid| tabs.iter().find_map(|t| t.group.as_ref().and_then(|g| g.parent_def(pid))));
        for t in tabs.iter_mut() {
            if let Some(g) = t.group.as_mut().filter(|g| g.id == repair.group_id) {
                g.parent = new_parent.clone();
            }
        }
    }
    true
}

pub(super) fn move_into_targets(tabs: &[Tab], group: &str) -> Vec<(String, String)> {
    let groups_vec: Vec<Option<&str>> = tabs.iter().map(|t| t.group.as_ref().map(|g| g.id.as_str()).filter(|g| !g.is_empty())).collect();
    let parents_vec: Vec<Option<&str>> = tabs.iter().map(|t| t.group.as_ref().and_then(|g| g.parent_id())).collect();
    let current_parent = tabs.iter().find_map(|t| t.group.as_ref().filter(|g| g.id == group).and_then(|g| g.parent_id()));
    tab_groups::groups_in_window(tabs.iter().map(|t| t.group.as_ref()))
        .into_iter()
        .filter(|g| g.parent.is_none() && Some(g.id.as_str()) != current_parent && tab_groups::nesting_refusal(group, Some(&g.id), &groups_vec, &parents_vec).is_none())
        .map(|g| (g.id, g.name))
        .collect()
}

pub(super) fn duplicate_placement(source: usize, tabs: usize, adjacent: bool, tmux: bool, same_window: bool, group: Option<&TabGroup>) -> (Option<usize>, Option<TabGroup>) {
    if !same_window {
        return (None, None);
    }
    let at = (adjacent && !tmux).then(|| (source + 1).min(tabs));
    (at, group.cloned())
}

/// What a pane's tab icon was worked out from (`PS tabGraphicForProfile:`): the profile's Icon
/// and Custom Icon Path, the job's lookup chain and fallback name, and
/// `DefaultIconsUsingLetters`. A change works the icon out again.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct IconKey {
    setting: i64,
    custom: String,
    chain: Vec<Vec<String>>,
    fallback: Option<String>,
    letters: bool,
}

/// A decoded icon picture: a bundled icon under its tint, a user PNG or a custom icon file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum ImageId {
    Tinted(String, [u8; 3]),
    File(PathBuf),
}

/// Pictures read from files are kept at most this many pixels square: 16 points at twice
/// the size (`iTermCacheableImage imageAtPath:ofSize:`, 16 by 16).
const ICON_FILE_PX: u32 = 32;

/// `%APPDATA%\Termurion`, where the user's icon maps and PNGs live (iTerm2's Application Support).
fn icon_dir() -> PathBuf {
    crate::platform::paths::config_dir()
}

/// A user file's bytes; None when it is absent, unreadable, not a regular file, larger than
/// `tab_icons::MAX_FILE_BYTES`, a device, or on the network or reached through a link to it
/// (never probed, `tab_icons::readable_path`). Only a regular file is opened, so a device or
/// pipe never blocks the window.
fn read_user_file(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    use crate::tab_icons::MAX_FILE_BYTES;
    let path = crate::localfs::LocalPath::judge(path)?;
    if !crate::localfs::stat(&path).ok()?.is_file {
        return None;
    }
    let file = crate::localfs::open(&path).ok()?;
    let meta = crate::localfs::file_stat(&file).ok()?;
    if !meta.is_file || meta.len > MAX_FILE_BYTES {
        return None;
    }
    // The file may grow after the size was read: never read past the cap.
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_FILE_BYTES).then_some(bytes)
}

/// The icon maps with the user's `graphic_icons.json` and `graphic_colors.json` merged over
/// the bundled ones (`GS reloadGraphicMaps`); `previous` is kept for a file that no longer
/// parses.
pub(super) fn user_tab_icon_maps(previous: Option<&crate::tab_icons::Maps>) -> crate::tab_icons::Maps {
    use crate::tab_icons::{COLORS_FILE, ICONS_FILE, load_maps};
    let dir = icon_dir();
    let icons = read_user_file(&dir.join(ICONS_FILE));
    let colors = read_user_file(&dir.join(COLORS_FILE));
    load_maps(icons.as_deref(), colors.as_deref(), previous)
}

/// A picture as the tab bar draws it, keyed for the texture cache apart from inline images
/// (small counters) and background images (top bit set).
fn picture(id: &ImageId, pixels: Vec<u8>, size: (u32, u32)) -> scene::TabImage {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut h);
    let key = (h.finish() >> 2) | (1 << 62);
    scene::TabImage::Picture { key, pixels: std::sync::Arc::new(pixels), size }
}

/// An image file decoded to RGBA within `tab_icons::decode_limited`'s bounds, shrunk to
/// `ICON_FILE_PX` square when larger; None when it cannot be read (`read_user_file`) or
/// decoded.
fn decode_icon_file(path: &Path) -> Option<(Vec<u8>, (u32, u32))> {
    let bytes = read_user_file(path)?;
    let mut img = crate::tab_icons::decode_limited(&bytes)?;
    if img.width() > ICON_FILE_PX || img.height() > ICON_FILE_PX {
        img = image::imageops::resize(&img, ICON_FILE_PX, ICON_FILE_PX, image::imageops::FilterType::Triangle);
    }
    let size = img.dimensions();
    Some((img.into_raw(), size))
}

impl App {
    /// Reads the user's icon maps again (`GS reloadGraphicMaps`; 13y2 Task 9a calls it after it
    /// pulls them): when the maps changed, every icon is worked out again and the bars redrawn.
    pub(super) fn reload_tab_icon_maps(&mut self) {
        let maps = user_tab_icon_maps(Some(&self.tab_icon_maps));
        if maps == self.tab_icon_maps {
            return;
        }
        self.tab_icon_maps = maps;
        self.tab_icon_cache.get_mut().clear();
        self.tab_icon_images.get_mut().clear();
        self.redraw();
    }

    /// The icon picture a pane's tab shows (`PS tabGraphicForProfile:`): none, the job's
    /// built-in icon or letter (`GS imageForProcessID:`; a tmux pane by tmux's job name,
    /// `updateImageForJobName:`), or the custom image. Kept per pane until what it came from
    /// changes; a pane whose program ended keeps its last icon.
    pub(super) fn tab_icon_for(&self, pane: PaneId) -> Option<scene::TabImage> {
        use crate::tab_icons::{ancestor_chain, candidates, fallback_name};
        let p = self.panes.get(&pane)?;
        let profile = self.store.get(&p.profile)?;
        // A browser pane's automatic icon is its favicon (final review I6, `PS:6665-6666`).
        if p.browser_io().is_some() {
            if profile.int("Icon") == crate::tab_icons::AUTOMATIC {
                return self.browser_tab_icon(pane);
            }
            if profile.int("Icon") != crate::tab_icons::CUSTOM {
                return None;
            }
        }
        let (chain, fallback) = match p.tmux_io() {
            Some(io) => {
                let job = io.info.borrow().job.clone();
                if job.is_empty() { (Vec::new(), None) } else { (vec![candidates(&job, None, None)], Some(fallback_name(&job, None, None))) }
            }
            None => {
                let own = p.own();
                let shell = own.shell();
                match &shell.job {
                    Some(j) => {
                        let mut chain = vec![candidates(&j.name, Some(&j.title), Some(&j.cmdline))];
                        // The ancestors start with the job itself.
                        chain.extend(ancestor_chain(shell.job_ancestors.get(1..).unwrap_or_default()));
                        (chain, Some(fallback_name(&j.name, Some(&j.title), Some(&j.cmdline))))
                    }
                    None => (Vec::new(), None),
                }
            }
        };
        let key = IconKey { setting: profile.int("Icon"), custom: profile.string("Custom Icon Path"), chain, fallback, letters: self.globals.bool("DefaultIconsUsingLetters") };
        if let Some((k, image)) = self.tab_icon_cache.borrow().get(&pane)
            && (*k == key || p.exited.is_some()) {
                return image.clone();
            }
        let icon = crate::tab_icons::resolve(&self.tab_icon_maps, key.setting, &key.custom, &key.chain, key.fallback.as_deref(), key.letters, &|l| self.has_icon_picture(l));
        let image = match icon {
            crate::tab_icons::Icon::None => None,
            crate::tab_icons::Icon::Picture(logical, tint) => self.icon_picture(&logical, tint),
            crate::tab_icons::Icon::Letter(letter, color) => Some(scene::TabImage::Letter { letter, color }),
            crate::tab_icons::Icon::Custom(path) => self.icon_file(&path),
        };
        let mut cache = self.tab_icon_cache.borrow_mut();
        cache.insert(pane, (key, image.clone()));
        if cache.len() > self.panes.len() + 16 {
            cache.retain(|id, _| self.panes.contains_key(id));
        }
        image
    }

    /// Whether a logical name has a picture (`GS:380-388`): the bundled PNG, else the user's
    /// `graphic_<name>.png`.
    fn has_icon_picture(&self, logical: &str) -> bool {
        crate::tab_icons::png(logical).is_some() || (crate::tab_icons::plain_logical(logical) && self.icon_file(&crate::tab_icons::user_png_path(&icon_dir(), logical)).is_some())
    }

    /// A logical name's picture painted `tint` (`GS:380-402`), made once per logical name and
    /// tint; None when it has none.
    fn icon_picture(&self, logical: &str, tint: crate::palette::Rgb) -> Option<scene::TabImage> {
        let id = ImageId::Tinted(logical.to_string(), [tint.r, tint.g, tint.b]);
        if let Some(found) = self.tab_icon_images.borrow().get(&id) {
            return found.clone();
        }
        let source = match crate::tab_icons::png(logical) {
            Some(bytes) => image::load_from_memory(bytes).ok().map(|i| i.to_rgba8()).map(|i| (i.dimensions(), i.into_raw())),
            None if crate::tab_icons::plain_logical(logical) => match self.icon_file(&crate::tab_icons::user_png_path(&icon_dir(), logical)) {
                Some(scene::TabImage::Picture { pixels, size, .. }) => Some((size, pixels.to_vec())),
                _ => None,
            },
            None => None,
        };
        let image = source.map(|(size, pixels)| picture(&id, crate::tab_icons::tinted(&pixels, tint), size));
        self.tab_icon_images.borrow_mut().insert(id, image.clone());
        image
    }

    /// An image file as a picture (a custom icon, a user PNG), read once; None when it is
    /// missing, unreadable or on the network (`iTermCacheableImage` gives nil).
    fn icon_file(&self, path: &Path) -> Option<scene::TabImage> {
        let id = ImageId::File(path.to_path_buf());
        if let Some(found) = self.tab_icon_images.borrow().get(&id) {
            return found.clone();
        }
        let image = decode_icon_file(path).map(|(pixels, size)| picture(&id, pixels, size));
        self.tab_icon_images.borrow_mut().insert(id, image.clone());
        image
    }
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;

    const A: Option<&str> = Some("a");
    const B: Option<&str> = Some("b");

    /// Close Tabs goes through the alert queue (13b): iTerm2's text and buttons, persistent;
    /// closing the alert presses Cancel; a second pick while it waits asks nothing more, and
    /// the question for other tabs still asks.
    #[test]
    fn close_tabs_question_is_an_alert() {
        use super::super::scripts_alerts::{on_close, waits, Answer, Then};
        let window = WindowId::from(4);
        let ask = close_tabs_ask(window, CloseTabs::Right, true, vec![7, 8]);
        assert_eq!((ask.spec.heading.as_str(), ask.spec.text.as_str()), ("Close Tabs", "Close all tabs below this group? (2 tabs)"));
        assert_eq!((ask.spec.labels.clone(), ask.spec.cancel), (vec!["Close".to_string(), "Cancel".to_string()], Some(1)));
        assert_eq!((ask.spec.id.as_deref(), ask.spec.kind), (Some("NoSyncCloseTabGroup"), crate::warnings::Kind::Persistent));
        let close = crate::prompt_ui::close_index(&["Close", "Cancel"]);
        assert_eq!(on_close(&ask.then, close), Answer::Button(1), "a close is Cancel, never Close");
        let mut queued = std::collections::VecDeque::new();
        queued.push_back(close_tabs_ask(window, CloseTabs::Right, true, vec![7, 8]));
        assert!(waits(None, &queued, |t| *t == ask.then));
        assert!(!waits(None, &queued, |t| *t == Then::CloseTabs { window, ids: vec![9] }));
    }

    /// 7ea65c742: Close Other Tabs asks once, with the jobs; closing goes on after the answer for the
    /// tabs still in the window, and a tab that closed on its own while the question was up is
    /// skipped, never replaced by whichever tab is current.
    #[test]
    fn close_others_skips_tabs_that_closed() {
        use super::super::scripts_alerts::Then;
        let window = WindowId::from(4);
        // Tab 1 was clicked; tabs 2, 3 and 4 are to close, and tab 3 runs vim under a profile that asks.
        let jobs = |number: usize, names: &[&str], ask: bool| close_rules::TabJobs { number, jobs: names.iter().map(|n| n.to_string()).collect(), live: 1, has_reason: ask, ..Default::default() };
        let tabs = [jobs(2, &[], false), jobs(3, &["vim"], true), jobs(4, &[], false)];
        let prompt = close_rules::batch_prompt(&tabs).expect("asks");
        let ask = close_tabs_ask_with(window, CloseTabs::Others, false, vec![12, 13, 14], &prompt);
        assert_eq!((ask.spec.heading.as_str(), ask.spec.text.as_str()), ("Close Tabs", "Close all other tabs? (3 tabs)\n\nTab #3 is running vim."));
        assert_eq!(ask.spec.labels, vec!["Close".to_string(), "Cancel".to_string()]);
        let Then::CloseTabs { window: asked_in, ids } = ask.then else { panic!("not a Close Tabs question") };
        assert_eq!((asked_in, ids.clone()), (window, vec![12, 13, 14]));
        // Cancel closes nothing; Close queues the tabs for the loop's next pass.
        assert_eq!(answered_closes(window, ids.clone(), 1), None);
        let (_, queued) = answered_closes(window, ids, 0).expect("Close");
        assert_eq!(queued, vec![12, 13, 14]);
        // Tab 13 closed on its own while the question was open: the pass closes 12 and 14 only,
        // each looked up by id as `close_each` does at its turn.
        let mut open = vec![11u64, 12, 14];
        let mut closed = Vec::new();
        for id in queued {
            if close_rules::still_open(&[id], &open).is_empty() {
                continue;
            }
            open.retain(|t| *t != id);
            closed.push(id);
        }
        assert_eq!((closed, open), (vec![12, 14], vec![11]), "tab 11, the one kept, is untouched");
        // The App's walk is this walk, and a menu pick goes through the one question.
        let src = include_str!("tab_groups_ui.rs").split("#[cfg(test)]").next().unwrap();
        let each = &src[src.find("fn close_each(").unwrap()..];
        assert!(each[..each.find("\n    }\n").unwrap()].contains("close_rules::still_open(&[id], &open)"));
        let answered = &src[src.find("fn close_tabs_answered(").unwrap()..];
        assert!(answered[..answered.find("\n    }\n").unwrap()].contains("answered_closes("));
        let action = &src[src.find("\"close-others\" | \"close-right\"").unwrap()..];
        let action = &action[..action.find("\"move-window\"").unwrap()];
        assert!(action.contains("self.close_tabs(ids,") && !action.contains("self.close_each("), "{action}");
    }

    #[test]
    fn collapse_follows_iterm2() {
        assert_eq!(collapse_plan(&[None, A, A], &[], 1, "a"), Some((Some(0), None)));
        assert_eq!(collapse_plan(&[A, A], &[], 0, "a"), None, "the whole window");
        assert_eq!(collapse_plan(&[B, A], &[true, false], 1, "a"), Some((Some(0), Some("b".into()))), "every tab outside is hidden in b: land on it, expanding b first");
        assert_eq!(collapse_plan(&[None, A], &[], 0, "a"), Some((None, None)), "the selected tab is outside");
        assert_eq!(collapse_plan(&[None, A], &[], 0, "z"), None, "no such group");
    }

    /// Each path that inserts or moves a tab ends with `settle_tabs`; here the orders those
    /// paths leave, settled.
    #[test]
    fn every_insertion_settles() {
        const N: Option<&str> = None;
        let settle = |g: &[Option<&str>], p: &[bool], active: usize| {
            let (order, _, active) = settle_plan(g, p, &[], active);
            (order, active)
        };
        // New Tab beside the first of two pinned tabs (`move_new_tab` puts it at 1): it goes
        // after the pinned ones, and stays selected.
        assert_eq!(settle(&[N, N, N, N], &[true, false, true, false], 1), (vec![0, 2, 1, 3], 2));
        // New Tab inside a group, beside a member that is not the last: it joined the group
        // (`groupIDToInheritForNewTabAtIndex:`), so nothing moves.
        assert_eq!(settle(&[A, A, A], &[false; 3], 1), (vec![0, 1, 2], 1));
        // The API moving an unpinned tab in front of a pinned one.
        assert_eq!(settle(&[N, N], &[false, true], 0), (vec![1, 0], 1));
        // Merge All Windows appending another window's pinned tab and a split group.
        assert_eq!(settle(&[N, B, N, B], &[false, false, true, false], 3), (vec![2, 0, 1, 3], 3));
        // A loaded recording's tab inserted at 0 in front of a pinned tab.
        assert_eq!(settle(&[N, N, N], &[false, true, false], 0), (vec![1, 0, 2], 1));
        // Undo Close putting a grouped tab back away from its group.
        assert_eq!(settle(&[A, N, A], &[false; 3], 2), (vec![0, 2, 1], 1));
        // A collapsed group holding the selected tab expands; another stays collapsed.
        let (_, flags, _) = settle_plan(&[A, A, B, B], &[false; 4], &[true, true, true, true], 0);
        assert_eq!(flags, vec![false, false, true, true]);
    }

    /// Paths that pick the selected tab without settling (Bury, a drag out or tear-off, the
    /// kept tabs of Merge All Windows, Unbury and Undo Close into a tab through `select_tab`)
    /// expand the group it is hidden in (`PT expandTabGroupIfSelectedTabIsCollapsed`).
    #[test]
    fn a_selected_tab_never_hides() {
        let tab = |id: u64, group: Option<(&str, bool)>| {
            let mut t = Tab::new(id, Layout::new(id), id);
            t.group = group.map(|(g, collapsed)| TabGroup { id: g.into(), name: "Build".into(), color: tab_groups::PALETTE[0], collapsed, parent: None });
            t
        };
        let collapsed = |tabs: &[Tab]| tabs.iter().map(|t| t.group.as_ref().is_some_and(|g| g.collapsed)).collect::<Vec<_>>();
        // [A, B | G1, G2 (collapsed)] with B selected; Bury takes B and its neighbor G1 is
        // selected: the group expands.
        let mut tabs = vec![tab(1, None), tab(2, None), tab(3, Some(("g", true))), tab(4, Some(("g", true))), tab(5, Some(("h", true))), tab(6, Some(("h", true)))];
        tabs.remove(1);
        let active = crate::close_rules::active_after_close(1, 1, tabs.len(), false);
        assert_eq!(active, 1);
        assert!(expand_selected(&mut tabs, active));
        assert_eq!(collapsed(&tabs), vec![false, false, false, true, true], "only the selected tab's group expands");
        // A selected tab already shown, or in no group, changes nothing.
        assert!(!expand_selected(&mut tabs, 1));
        assert!(!expand_selected(&mut tabs, 0));
        assert!(!expand_selected(&mut tabs, 9));
        assert_eq!(collapsed(&tabs), vec![false, false, false, true, true]);
    }

    #[test]
    fn tab_icon_files_follow_iterm2() {
        let _td = TempDir::new("tab-icons");
        let dir = _td.to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let save = |name: &str, side: u32| {
            let path = dir.join(name);
            image::RgbaImage::from_pixel(side, side, image::Rgba([1, 2, 3, 200])).save(&path).unwrap();
            path
        };
        // A large custom icon is shrunk to 16 points at twice the size; a small one is kept.
        let (pixels, size) = decode_icon_file(&save("big.png", 64)).expect("big");
        assert_eq!((size, pixels.len()), ((32, 32), 32 * 32 * 4));
        assert_eq!(decode_icon_file(&save("small.png", 8)).expect("small").1, (8, 8));
        // Missing, not a picture, or on the network: nothing (`iTermCacheableImage` gives nil).
        assert_eq!(decode_icon_file(&dir.join("missing.png")), None);
        std::fs::write(dir.join("text.png"), b"not a picture").unwrap();
        assert_eq!(decode_icon_file(&dir.join("text.png")), None);
        assert_eq!(decode_icon_file(Path::new(r"\\server\share\i.png")), None);
        assert_eq!(read_user_file(Path::new(r"\\?\UNC\server\share\graphic_icons.json")), None);
        assert_eq!(read_user_file(Path::new(r"\/server/share/graphic_icons.json")), None);
        // A device or a folder is never opened, only a regular file (m13d ruling).
        for p in ["NUL", "nul.png", "CON", "COM1", "LPT1.png", r"\\.\NUL", r"\\.\COM1"] {
            assert_eq!(read_user_file(Path::new(p)), None, "{p}");
        }
        assert_eq!(read_user_file(&dir.join("NUL.png")), None);
        assert_eq!(read_user_file(&dir), None, "a folder");
        // A file past the size cap is not read; one at the cap is.
        let at_cap = dir.join("cap.bin");
        std::fs::write(&at_cap, vec![0u8; crate::tab_icons::MAX_FILE_BYTES as usize]).unwrap();
        assert_eq!(read_user_file(&at_cap).map(|b| b.len() as u64), Some(crate::tab_icons::MAX_FILE_BYTES));
        std::fs::write(&at_cap, vec![0u8; crate::tab_icons::MAX_FILE_BYTES as usize + 1]).unwrap();
        assert_eq!(read_user_file(&at_cap), None);
        // A picture wider than the decode limit draws nothing.
        let wide = dir.join("wide.png");
        image::RgbaImage::new(crate::tab_icons::MAX_DECODE_SIDE + 1, 1).save(&wide).unwrap();
        assert_eq!(decode_icon_file(&wide), None);
        // Tinted and file pictures are keyed apart from inline and background images.
        let key = |id: &ImageId| match picture(id, vec![0; 4], (1, 1)) {
            scene::TabImage::Picture { key, .. } => key,
            _ => unreachable!(),
        };
        for id in [ImageId::Tinted("git".into(), [1, 2, 3]), ImageId::File(dir.join("big.png"))] {
            assert_eq!(key(&id) >> 62, 1, "{id:?}");
        }
        assert_ne!(key(&ImageId::Tinted("git".into(), [1, 2, 3])), key(&ImageId::Tinted("git".into(), [1, 2, 4])));
    }

    #[test]
    fn duplicate_tab_follows_iterm2() {
        let g = TabGroup { id: "g".into(), name: "Build".into(), color: tab_groups::PALETTE[2], collapsed: false, parent: None };
        assert_eq!(duplicate_placement(1, 4, true, false, true, Some(&g)), (Some(2), Some(g.clone())));
        assert_eq!(duplicate_placement(1, 4, false, false, true, None), (None, None));
        assert_eq!(duplicate_placement(1, 4, true, true, true, None), (None, None), "tmux tabs append");
        assert_eq!(duplicate_placement(1, 4, true, false, false, Some(&g)), (None, None), "a new window drops the group");
    }

    #[test]
    fn repair_nesting_depth_preserves_lone_parent() {
        let par_a = tab_groups::ParentGroup { id: "A".into(), name: "Alpha".into(), color: tab_groups::PALETTE[2], collapsed: false };
        let par_b = tab_groups::ParentGroup { id: "B".into(), name: "Beta".into(), color: tab_groups::PALETTE[1], collapsed: false };
        let mut t1 = Tab::new(1, Layout::new(1), 1);
        t1.group = Some(TabGroup { id: "B".into(), name: "Beta".into(), color: tab_groups::PALETTE[1], collapsed: false, parent: Some(par_a.clone()) });
        let mut t2 = Tab::new(2, Layout::new(2), 2);
        t2.group = Some(TabGroup { id: "C".into(), name: "Gamma".into(), color: tab_groups::PALETTE[3], collapsed: false, parent: Some(par_b) });
        let mut tabs = vec![t1, t2];
        assert!(apply_depth_repairs(&mut tabs));
        assert_eq!(tabs[0].group.as_ref().and_then(|g| g.parent.as_ref()), Some(&par_a), "B stays under lone parent A");
        assert_eq!(tabs[1].group.as_ref().and_then(|g| g.parent.as_ref()), Some(&par_a), "C moves up directly under A");
        // Move Group Into excludes current parent A for sub-group B, and allows unrelated top-level D.
        let mut t3 = Tab::new(3, Layout::new(3), 3);
        t3.group = Some(TabGroup { id: "D".into(), name: "Delta".into(), color: tab_groups::PALETTE[4], collapsed: false, parent: None });
        tabs.push(t3);
        assert_eq!(move_into_targets(&tabs, "B"), vec![("D".into(), "Delta".into())]);
    }

    #[test]
    fn plain_click_drag_and_collapse_clear_multi_selection() {
        // Collapsing a group deselects its tabs for good; when <2 remain, selection clears.
        let mut sel = crate::tab_layout::TabMultiSelection::default();
        sel.replace(vec![10, 20, 30, 40]);
        assert!(sel.deselect(&[20, 30]));
        assert_eq!(sel.members, vec![10, 40]);
        assert!(sel.deselect(&[10]));
        assert!(sel.members.is_empty());

        // Closing a non-active selected tab leaves the rest; closing active clears all.
        let mut sel = crate::tab_layout::TabMultiSelection::default();
        sel.replace(vec![10, 20, 30]);
        assert!(sel.remove(20, false));
        assert_eq!(sel.members, vec![10, 30]);
        assert!(sel.remove(30, true));
        assert!(sel.members.is_empty());

        // Verify Shortcut toggle/extend, select_tab, drag start, move, and collapse update multi-selection.
        let app_src = include_str!("mod.rs").split("#[cfg(test)]").next().unwrap();
        let drag_src = include_str!("tab_drag_ui.rs").split("#[cfg(test)]").next().unwrap();
        let groups_src = include_str!("tab_groups_ui.rs").split("#[cfg(test)]").next().unwrap();
        let bury_src = include_str!("bury_ui.rs").split("#[cfg(test)]").next().unwrap();
        let undo_src = include_str!("undo_ui.rs").split("#[cfg(test)]").next().unwrap();
        let win_src = include_str!("windows_ui.rs").split("#[cfg(test)]").next().unwrap();
        let tmux_src = include_str!("tmux_tabs_ui.rs").split("#[cfg(test)]").next().unwrap();
        assert!(app_src.contains("event_toggles_tab_selection("));
        assert!(app_src.contains("self.clear_multi_selection();"));
        assert!(drag_src.contains("self.clear_multi_selection();"));
        assert!(groups_src.contains("self.deselect_collapsed_tabs("));
        assert!(groups_src.matches("self.clear_multi_selection();").count() >= 5, "toggle_pin, move_active_tab, apply_order, add_tabs_to_group, remove_tabs_from_groups");
        assert!(bury_src.matches("self.clear_multi_selection();").count() >= 2, "disinter NewTab and disinter_here");
        assert!(undo_src.matches("self.clear_multi_selection();").count() >= 2, "undo_close Session and Tab");
        assert!(win_src.matches("self.clear_multi_selection();").count() >= 2, "move_session_to_tab and merge_all_windows");
        assert!(tmux_src.contains("self.clear_multi_selection();"), "tmux_open into current window");
        assert!(groups_src.contains("if tab_ids.is_empty() {\n            self.clear_multi_selection();\n            return;\n        }"), "empty remove_tabs_from_groups exits without group_changed");
    }

    #[test]
    fn multi_tab_new_group_skips_closed_tabs() {
        let win = WindowId::from(9);
        let prompt = GroupPrompt::NewMulti { window: win, tabs: vec![10, 20, 30], clicked: 20 };
        let GroupPrompt::NewMulti { tabs, clicked, .. } = prompt else { panic!() };
        // Tab 20 (the clicked founder) closed while the prompt was open -> skips 20, picks 10 as founder.
        assert_eq!(new_group_multi_plan(&[10, 30, 40], &tabs, clicked), Some((10, vec![10, 30])));
        // When clicked tab is still open, it stays founder.
        assert_eq!(new_group_multi_plan(&[10, 20, 30], &tabs, clicked), Some((20, vec![10, 20, 30])));
        // When all selected tabs closed, returns None.
        assert_eq!(new_group_multi_plan(&[40], &tabs, clicked), None);
    }
}
