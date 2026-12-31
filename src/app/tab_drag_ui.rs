//! Dragging tabs (milestone 13d): a left press on a tab becomes a drag once the pointer moves
//! `MinimumTabDragDistance` pixels (`PSM:3775`, `:3814`); the tab then follows the pointer
//! along its bar over a drop marker, and the release reorders it in its own bar, moves it
//! into another window's bar, or tears it off into a new window at the drop point
//! (`PT shouldDropTabViewItem:`, `PT:7653-7670`). A tab dropped on a collapsed group's chip
//! joins that group, which is framed in the accent color meanwhile
//! (`collapsedGroupJoinTargetIdentifier`). A press on a group chip drags the whole group
//! (`PSM:3763-3786`): to another place in its bar, another window, or a new window. A press
//! on the "+" button that moves as far drags the window instead (`AllowDragOnAddTabButton`,
//! `PT:10259-10261`). The rules are `crate::tab_drag`'s.

use super::*;
use crate::tab_drag::{Arm, Drop, Target};
use crate::tab_groups;
use crate::winmodel::LayoutOp;

impl App {
    /// A left press on the tab bar may start a drag (`tab_drag::press_arm`): on a tab unless
    /// Lock Layout forbids reordering (no beep: the press still selects, `PT:7610-7616`); on a
    /// group chip, whose drop Lock Layout refuses instead (`PT:7781`, `:7813`); on the "+" button
    /// with `AllowDragOnAddTabButton`. Anywhere else on the bar (a close button, the empty bar,
    /// a locked tab) only the window's drag is armed, which Alt, the edge strip or a solitary tab
    /// converts on the move (`PSM:3788-3794`, asked before any cell is looked up).
    pub(super) fn tab_drag_press(&mut self, hit: tab_layout::Hit) {
        let start = self.cursor;
        self.tab_drop_marker = None;
        if self.is_searching_tab_bar() && matches!(hit, tab_layout::Hit::Chip(_)) {
            return;
        }
        let reorder = matches!(hit, tab_layout::Hit::Tab(_)) && self.layout_allowed_quiet(LayoutOp::ReorderTab);
        let add_drags = self.globals.bool("AllowDragOnAddTabButton") && self.new_tab_button_rect().is_some_and(|r| r.contains(start.0, start.1));
        match (tab_drag::press_arm(hit, reorder, add_drags), hit) {
            (Arm::Tab, tab_layout::Hit::Tab(from)) => {
                // Called before the press selects the tab: this is the selection before it.
                let before = self.tabs.get(self.active).map(|t| t.id);
                let selected_ids = self.multi_selected_tab_ids();
                let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
                let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
                let moving = if let Some(pid) = ids.get(from).copied()
                    && tab_drag::can_drag_selection(&selected_ids, pid, &ids, &pinned, self.win_locks.layout, self.is_searching_tab_bar())
                {
                    ids.into_iter().filter(|id| selected_ids.contains(id)).collect()
                } else {
                    Vec::new()
                };
                self.drag = Drag::Tab { from, moving, start, began: false, before, exceeded: false };
            }
            (Arm::Chip, _) => {
                if let Some(group) = self.bar_chip_at(start.0, start.1) {
                    self.drag = Drag::Chip { group, start, began: false };
                }
            }
            (Arm::AddButton, _) => self.drag = Drag::AddButton { start },
            (Arm::Window, _) => self.drag = Drag::Window { start },
            _ => {}
        }
    }

    /// The size in pixels of the current window's edge strip that drags it (`caption::edge_strip`
    /// of the theme's key, times the scale); 0 outside Minimal and Compact and while the window
    /// is full screen or maximized, and in a window type that cannot be dragged (Centered).
    pub(super) fn edge_strip_px(&self) -> f32 {
        let number = |key: &str, default: f32| self.globals.number(key).map_or(default, |v| v as f32);
        // Centered and edge-docked windows are not draggable (`PT:2106-2135`, `:10127-10129`).
        let draggable = crate::caption::window_movable(self.win_style, self.full_screen()) && !self.gpu.as_ref().is_some_and(|g| g.window.is_maximized());
        let strip = crate::caption::edge_strip(self.tab_style(), number("MinimalEdgeDragSize", 12.0), number("CompactEdgeDragSize", 10.0), draggable);
        if self.compact_window() { strip.max(0.0) * self.scale() } else { 0.0 }
    }

    /// Whether the drag of a tab that just began (or of a press that only a window drag can
    /// take, `Drag::Window`), with the pointer now at the window point `at`, moves the window
    /// instead (`caption::drag_to_window`, judged on the move only, `PSM:3788-3794`): Alt held
    /// now, the window's theme, its No Title Bar type, its tabs (collapsed group members count;
    /// only the overflow menu stops the count, `numberOfVisibleTabs`) and whether the drag event
    /// is in the edge strip (`event.locationInWindow`, `PT:10232-10233`) decide it. A group
    /// chip's drag is never asked (`PSM:3766-3795`).
    pub(super) fn tab_drag_moves_window(&self, at: (f32, f32)) -> bool {
        use crate::frames;
        let no_title_bar = matches!(frames::unthemed(self.win_style), frames::NO_TITLE_BAR | frames::CENTERED_NO_TITLE_BAR);
        let visible = crate::caption::visible_tab_count(self.tabs.len(), self.tab_bar.hidden.iter().copied().min());
        let in_strip = self.tab_bar_rect().is_some_and(|b| crate::caption::in_edge_strip(b, self.tab_position(), self.edge_strip_px(), at.0, at.1));
        let convert = self.globals.bool("ConvertTabDragToWindowDragForSolitaryTabInCompactOrMinimalTheme");
        crate::caption::drag_to_window(self.mods.alt, self.compact_window(), no_title_bar, visible, in_strip, convert)
    }

    /// Hands the pointer to the OS to move the window; the press that led here is forgotten (it
    /// selects, closes or drops nothing after the OS loop returns), as `add_button_drag` does.
    /// A window that cannot be dragged (`caption::window_movable`: Centered, docked to an edge,
    /// full screen) moves nothing, and the press is forgotten all the same (`iTermWindowImpl.m:163-167`).
    pub(super) fn begin_window_drag(&mut self) {
        self.drag = Drag::None;
        self.tab_press = None;
        self.end_tab_drag();
        self.drag_window_if_movable();
        self.redraw();
    }

    /// The OS moves the window with the pointer, where the window may be dragged.
    fn drag_window_if_movable(&self) {
        if !crate::caption::window_movable(self.win_style, self.full_screen()) {
            return;
        }
        if let Some(g) = &self.gpu {
            let _ = g.window.drag_window();
        }
    }

    /// A tab drag, or a group drag by its chip, has begun (the pointer moved far enough from
    /// the press).
    pub(super) fn tab_drag_began(&self) -> bool {
        matches!(self.drag, Drag::Tab { began: true, .. } | Drag::Chip { began: true, .. })
    }

    /// The pointer moved during a press on a tab or a group chip: the drag begins at
    /// `MinimumTabDragDistance`, then the drop marker follows the slot under the pointer in
    /// the own bar and the tab (or the group) is drawn at the pointer. Over a collapsed
    /// group's chip, in this bar or another window's, a dragged tab would join the group,
    /// which is framed instead. A press that went (the tab moved away under it) ends it.
    pub(super) fn tab_drag_move(&mut self, x: f32, y: f32) {
        // A press that can only move the window: asked again at each move (Alt may come later).
        if let Drag::Window { start } = self.drag {
            if self.tab_press.is_none() {
                return self.end_tab_drag();
            }
            if tab_drag::began(start, (x, y), self.min_tab_drag) && self.tab_drag_moves_window((x, y)) {
                self.hide_tab_tip();
                self.begin_window_drag();
            }
            return;
        }
        let (Drag::Tab { start, began, .. } | Drag::Chip { start, began, .. }) = &mut self.drag else { return };
        let (start, was) = (*start, *began);
        if self.tab_press.is_none() || self.tab_press_moved() {
            self.end_tab_drag();
            return self.redraw();
        }
        if !was {
            if !tab_drag::began(start, (x, y), self.min_tab_drag) {
                return;
            }
            // Minimal and Compact windows (and No Title Bar ones) move instead of tearing off.
            if matches!(self.drag, Drag::Tab { .. }) && self.tab_drag_moves_window((x, y)) {
                self.hide_tab_tip();
                return self.begin_window_drag();
            }
            if let Drag::Tab { began, .. } | Drag::Chip { began, .. } = &mut self.drag {
                *began = true;
            }
            self.tab_bar_order.set_drag_hold(true);
            if !matches!(&self.drag, Drag::Tab { moving, .. } if moving.len() >= 2) {
                self.clear_multi_selection();
            }
            self.hide_tab_tip();
        }
        // Leaving the bar by far enough stays left for the rest of the drag.
        if let Drag::Tab { from, start, exceeded, .. } = self.drag {
            let now = self.drag_exceeded(from, start, exceeded, (x, y));
            if let Drag::Tab { exceeded, .. } = &mut self.drag {
                *exceeded = now;
            }
        }
        let join = match &self.drag {
            Drag::Chip { group, .. } => {
                let group = group.clone();
                self.tab_drop_marker = self.own_bar_group_slot(&group, x, y);
                None
            }
            Drag::Tab { from, moving, exceeded, .. } => {
                let drop = if moving.len() >= 2 {
                    let indices: Vec<usize> = self.tabs.iter().enumerate().filter(|(_, t)| moving.contains(&t.id)).map(|(i, _)| i).collect();
                    self.own_bar_drop_multi(x, y, *from, &indices, *exceeded)
                } else {
                    self.own_bar_drop(x, y, *from, *exceeded)
                };
                match drop {
                    Some(Drop::Slot(slot)) => {
                        self.tab_drop_marker = Some(slot);
                        None
                    }
                    Some(Drop::Join(group)) => {
                        self.tab_drop_marker = None;
                        self.current_window().map(|w| (w, group))
                    }
                    Some(Drop::Sorted(_)) => {
                        self.tab_drop_marker = None;
                        None
                    }
                    None => {
                        self.tab_drop_marker = None;
                        match cursor_screen().and_then(|p| self.window_bar_drop(p)) {
                            Some((k, Drop::Join(group))) => self.window_id_of_key(k).map(|w| (w, group)),
                            _ => None,
                        }
                    }
                }
            }
            _ => None,
        };
        self.set_tab_join(join);
        self.redraw();
    }

    /// The press that dragged a tab or a group came up: a tab drops where `tab_drag::target`
    /// says, a group where `tab_drag::group_target` says, with the pointer's screen point for
    /// another window's bar or a new window.
    pub(super) fn tab_drag_release(&mut self, event_loop: &ActiveEventLoop) {
        let drag = std::mem::replace(&mut self.drag, Drag::None);
        self.end_tab_drag();
        match drag {
            Drag::Tab { from, moving, start, began: true, before, exceeded } => {
                if moving.len() >= 2 {
                    self.drop_selection(from, moving, start, exceeded, before, event_loop);
                } else {
                    self.drop_tab(from, start, exceeded, before, event_loop);
                }
            }
            Drag::Chip { group, began: true, .. } => self.drop_group(&group, event_loop),
            _ => {}
        }
        self.redraw();
    }

    /// A dragged tab's release: in its own bar it moves, or joins the collapsed group whose
    /// chip is under it; in another window's bar it moves there (joining a collapsed group
    /// there the same way); outside every bar it tears off, unless it is pinned. `before` is
    /// this window's selected tab before the press.
    fn drop_tab(&mut self, from: usize, start: (f32, f32), exceeded: bool, before: Option<u64>, event_loop: &ActiveEventLoop) {
        if from >= self.tabs.len() {
            return;
        }
        let (x, y) = self.cursor;
        let exceeded = self.drag_exceeded(from, start, exceeded, (x, y));
        let own = self.own_bar_drop(x, y, from, exceeded);
        let screen = cursor_screen();
        let other = if own.is_none() { screen.and_then(|p| self.window_bar_drop(p)) } else { None };
        // A join has no slot of its own; the target rules only need where the pointer is.
        let slot_of = |d: &Drop| match d {
            Drop::Slot(slot) => *slot,
            Drop::Join(_) | Drop::Sorted(_) => from,
        };
        let refused = matches!(own, Some(Drop::Sorted(_)));
        let own_slot = own.as_ref().map(slot_of);
        let other_slot = other.as_ref().map(|(k, d)| (*k, slot_of(d)));
        match tab_drag::target(own_slot, other_slot, self.tabs.len(), self.tabs[from].pinned, self.globals.bool("AllowDragOfTabIntoNewWindow")) {
            Target::OwnBar(_) if refused => {}
            Target::OwnBar(slot) => match own {
                Some(Drop::Join(group)) => self.join_in_own_bar(from, group, before),
                _ => self.drop_in_own_bar(from, slot),
            },
            Target::OtherWindow(window, slot) => {
                let join = other.and_then(|(_, d)| d.joins());
                self.drop_in_window(from, window, slot, join, before);
            }
            Target::NewWindow => {
                if let Some(p) = screen {
                    self.tear_off(from, p, event_loop);
                }
            }
            Target::Nowhere => {}
        }
    }

    /// Drops a dragged multi-tab selection: in this bar (`selection_order_zoned`), in another
    /// window's bar, or torn off into a new window (or moving this window if all tabs were dragged).
    fn drop_selection(&mut self, from: usize, moving_ids: Vec<u64>, start: (f32, f32), exceeded: bool, before: Option<u64>, event_loop: &ActiveEventLoop) {
        let moving_indices: Vec<usize> = self.tabs.iter().enumerate().filter(|(_, t)| moving_ids.contains(&t.id)).map(|(i, _)| i).collect();
        if moving_indices.len() < 2 {
            let fallback = moving_indices.first().copied().unwrap_or(from);
            self.drop_tab(fallback, start, exceeded, before, event_loop);
            return;
        }
        let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
        let all_ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let surviving_ids: Vec<u64> = moving_indices.iter().map(|&i| self.tabs[i].id).collect();
        let from_live = moving_indices.contains(&from).then_some(from).unwrap_or(moving_indices[0]);
        let from_id = all_ids[from_live];
        if !tab_drag::can_drag_selection(&surviving_ids, from_id, &all_ids, &pinned, self.win_locks.layout, self.is_searching_tab_bar()) {
            return;
        }
        let (x, y) = self.cursor;
        let exceeded = self.drag_exceeded(from_live, start, exceeded, (x, y));
        let own = self.own_bar_drop_multi(x, y, from_live, &moving_indices, exceeded);
        let screen = cursor_screen();
        let other = if own.is_none() { screen.and_then(|p| self.window_bar_drop(p)) } else { None };
        let slot_of = |d: &Drop| match d {
            Drop::Slot(slot) => *slot,
            Drop::Join(_) | Drop::Sorted(_) => from_live,
        };
        let refused = matches!(own, Some(Drop::Sorted(_)));
        let own_slot = own.as_ref().map(slot_of);
        let other_slot = other.as_ref().map(|(k, d)| (*k, slot_of(d)));
        let allow_new_window = self.globals.bool("AllowDragOfTabIntoNewWindow");
        match tab_drag::target(own_slot, other_slot, self.tabs.len(), false, allow_new_window) {
            Target::OwnBar(_) if refused => {}
            Target::OwnBar(slot) => {
                if tab_drag::dragged_selection_is_whole_bar(moving_indices.len(), self.tabs.len()) {
                    return;
                }
                self.clear_multi_selection();
                match own {
                    Some(Drop::Join(group)) => {
                        for &i in &moving_indices {
                            self.set_tab_group(i, Some(group.clone()));
                        }
                        let hidden_at = |i: usize| self.tabs[i].group.as_ref().is_some_and(|g| g.hidden());
                        let index_of = |id: u64| self.tabs.iter().position(|t| t.id == id);
                        let dropped_hidden = surviving_ids.iter().any(|&id| index_of(id).is_some_and(hidden_at));
                        let shown = |id: u64| index_of(id).is_some_and(|i| !hidden_at(i));
                        if let Some(restore) = tab_drag::keep_collapsed_multi(&surviving_ids, dropped_hidden, before, before, &shown)
                            && let Some(r_idx) = index_of(restore)
                        {
                            self.select_tab(r_idx);
                        }
                        self.group_changed();
                    }
                    _ => {
                        self.drop_selection_in_own_bar(&moving_indices, &surviving_ids, slot);
                    }
                }
            }
            Target::OtherWindow(window, slot) => {
                let join = other.and_then(|(_, d)| d.joins());
                self.drop_selection_in_window(&moving_indices, &surviving_ids, window, slot, join, before);
            }
            Target::NewWindow => {
                if let Some(p) = screen {
                    if tab_drag::dragged_selection_is_whole_bar(moving_indices.len(), self.tabs.len()) {
                        if allow_new_window
                            && crate::caption::window_movable(self.win_style, self.full_screen())
                            && self.loc_lock.is_none()
                            && let Some(g) = &self.gpu
                        {
                            g.window.set_outer_position(winit::dpi::PhysicalPosition::new(p.0, p.1));
                        }
                    } else {
                        self.move_tabs_to_new_window(&surviving_ids, Some(p), event_loop);
                    }
                }
            }
            Target::Nowhere => {}
        }
    }

    /// Reorders `moving_indices` together into `slot` of this window's bar, keeping whole
    /// groups intact and joining any enclosing group strictly surrounding the drop slot.
    fn drop_selection_in_own_bar(&mut self, moving_indices: &[usize], surviving_ids: &[u64], slot: usize) {
        let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
        let order = tab_drag::selection_order_zoned(&pinned, moving_indices, slot);
        if order.iter().enumerate().all(|(k, &i)| k == i) {
            return;
        }
        let actions = {
            let groups = self.group_order();
            let parents = self.parent_order();
            crate::tab_menu::group_move_actions(moving_indices, &groups, &parents)
        };
        for (&idx, action) in moving_indices.iter().zip(actions) {
            match action {
                crate::tab_menu::GroupMoveAction::LeaveGroup => self.set_tab_group(idx, None),
                crate::tab_menu::GroupMoveAction::LeaveParentGroup => {
                    if let Some(g) = self.tabs[idx].group.as_mut() {
                        g.clear_parent();
                    }
                }
                _ => {}
            }
        }
        self.apply_order(&order);
        let enclosing = {
            let moved_positions: Vec<usize> = self.tabs.iter().enumerate().filter(|(_, t)| surviving_ids.contains(&t.id)).map(|(i, _)| i).collect();
            if let (Some(&first), Some(&last)) = (moved_positions.first(), moved_positions.last())
                && first > 0
                && last + 1 < self.tabs.len()
            {
                let before_g = self.tabs[first - 1].group.as_ref();
                let after_g = self.tabs[last + 1].group.as_ref();
                before_g.zip(after_g).and_then(|(b, a)| {
                    if b.id == a.id {
                        Some(b.id.clone())
                    } else if let (Some(bp), Some(ap)) = (b.parent_id(), a.parent_id())
                        && bp == ap
                    {
                        Some(bp.to_string())
                    } else if b.parent_id() == Some(a.id.as_str()) {
                        Some(a.id.clone())
                    } else if a.parent_id() == Some(b.id.as_str()) {
                        Some(b.id.clone())
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        };
        if let Some(gid) = enclosing {
            for id in surviving_ids {
                if let Some(i) = self.tabs.iter().position(|t| t.id == *id) {
                    self.set_tab_group(i, Some(gid.clone()));
                }
            }
        }
        self.group_changed();
    }

    /// Moves `moving_indices` to `window` side-by-side at `slot` (or joining `join`), keeping the
    /// active tab selected in the destination window unless `join` restores its collapsed state.
    fn drop_selection_in_window(&mut self, moving_indices: &[usize], surviving_ids: &[u64], window: u64, slot: usize, join: Option<String>, before: Option<u64>) {
        if moving_indices.iter().any(|&i| self.holds_recording(&self.tabs[i])) {
            return;
        }
        let Some(dest) = self.window_id_of_key(window) else { return };
        if self.windows.parked().any(|(k, s)| *k == window && (s.locks().forbids(LayoutOp::AddTab) || s.tab_bar_order.is_searching())) {
            return;
        }
        let active_id = self.tabs.get(self.active).map(|t| t.id);
        let shown_id = if active_id.is_some_and(|a| surviving_ids.contains(&a)) {
            active_id
        } else {
            surviving_ids.first().copied()
        };
        self.clear_multi_selection();
        let stay_id = self.show_remaining_tab_instead_of(moving_indices);

        let actions = if join.is_none() {
            let groups = self.group_order();
            let parents = self.parent_order();
            crate::tab_menu::group_move_actions(moving_indices, &groups, &parents)
        } else {
            vec![crate::tab_menu::GroupMoveAction::LeaveGroup; surviving_ids.len()]
        };
        let mut moving: Vec<Tab> = Vec::with_capacity(surviving_ids.len());
        let mut all_panes = Vec::new();
        let mut gateways: Vec<PaneId> = Vec::new();
        for (id, action) in surviving_ids.iter().zip(actions) {
            if let Some(i) = self.tabs.iter().position(|t| t.id == *id) {
                let mut tab = self.take_tab(i);
                match action {
                    crate::tab_menu::GroupMoveAction::LeaveGroup => tab.group = None,
                    crate::tab_menu::GroupMoveAction::LeaveParentGroup => {
                        if let Some(g) = tab.group.as_mut() {
                            g.clear_parent();
                        }
                    }
                    _ => {}
                }
                all_panes.extend(tab.layout.panes());
                if let Some((gw, _, _)) = self.tmux_of(tab.focused())
                    && !gateways.contains(&gw)
                {
                    gateways.push(gw);
                }
                moving.push(tab);
            }
        }
        if moving.is_empty() {
            return;
        }
        if !self.tabs.is_empty() {
            self.active = stay_id.and_then(|id| self.tabs.iter().position(|t| t.id == id)).unwrap_or(0);
        }
        self.browser_views_follow(&all_panes, dest);
        self.after_tabs_left();

        self.enter(dest);
        self.clear_tab_bar_search(false);
        let dest_selected = self.tabs.get(self.active).map(|t| t.id);
        let pinned_count = self.tabs.iter().filter(|t| t.pinned).count();
        let sorted = self.tab_bar_is_sorted();
        let join_at = join.as_ref().and_then(|g| self.members(g).first().map(|&at| (g.clone(), at)));
        let ins = if sorted {
            self.arrival_at(false, join_at.as_ref().map(|(g, _)| g.as_str()))
        } else {
            join_at.as_ref().map_or_else(|| slot.clamp(pinned_count, self.tabs.len()), |(_, at)| *at)
        };
        let enclosing = join_at.as_ref().map(|(g, _)| g.clone()).or_else(|| {
            if ins > 0 && ins < self.tabs.len() {
                let b = self.tabs[ins - 1].group.as_ref()?;
                let a = self.tabs[ins].group.as_ref()?;
                if b.id == a.id { Some(b.id.clone()) } else { None }
            } else {
                None
            }
        });
        let moved_ids: Vec<u64> = moving.iter().map(|t| t.id).collect();
        self.tabs.splice(ins..ins, moving);
        if let Some(gid) = enclosing {
            for id in &moved_ids {
                if let Some(i) = self.tabs.iter().position(|t| t.id == *id) {
                    self.set_tab_group(i, Some(gid.clone()));
                }
            }
        }
        let kept = if join_at.is_some() {
            let hidden_at = |i: usize| self.tabs[i].group.as_ref().is_some_and(|g| g.hidden());
            let index_of = |id: u64| self.tabs.iter().position(|t| t.id == id);
            let dropped_hidden = moved_ids.iter().any(|&id| index_of(id).is_some_and(hidden_at));
            let shown = |id: u64| index_of(id).is_some_and(|i| !hidden_at(i));
            tab_drag::keep_collapsed_multi(&moved_ids, dropped_hidden, before, dest_selected, &shown).and_then(index_of)
        } else {
            None
        };
        if let Some(i) = kept {
            self.active = i;
            self.settle_tabs();
        } else {
            self.settle_tabs();
            if let Some(i) = shown_id.and_then(|id| self.tabs.iter().position(|t| t.id == id)) {
                self.select_tab(i);
            }
        }
        self.tmux_reorder();
        self.tmux_groups_changed();
        self.invalidate_tab_bar_scene();
        self.relayout();
        self.focus_terminal_window(dest);
        self.redraw();
        for gw in gateways {
            self.tmux_save_affinities(gw);
        }
    }

    /// Another window's tab bar under the screen point `screen` (the topmost window there),
    /// and the slot a tab dropped there takes; None over no other window's bar.
    pub(super) fn window_bar_hit(&self, screen: (i32, i32)) -> Option<(u64, usize)> {
        let vertical = tab_position::vertical(self.tab_position());
        let (k, x, y) = self.window_bar_point(screen, false)?;
        let (_, rects, _) = self.parked_bar(k)?;
        Some((k, tab_drag::drop_index(rects, x, y, vertical)))
    }

    /// Another window's tab bar under the screen point `screen`, and where a dragged tab drops
    /// there: a slot, or the collapsed group whose chip is under it (`tab_drag::tab_drop`).
    fn window_bar_drop(&self, screen: (i32, i32)) -> Option<(u64, Drop)> {
        let vertical = tab_position::vertical(self.tab_position());
        let (k, x, y) = self.window_bar_point(screen, true)?;
        let (_, rects, pills) = self.parked_bar(k)?;
        let s = self.windows.parked().find(|(key, _)| **key == k).map(|(_, s)| s)?;
        let sorted = (s.tab_bar.vertical && s.tab_bar_order.reorders_tabs()).then(|| tab_drag::BarOrder { own: false, sections: s.tab_bar_order.hides_tab_groups() });
        let (tabs, _) = self.window_tabs(k)?;
        let groups: Vec<Option<&str>> = tabs.iter().map(|t| t.group.as_ref().map(|g| g.id.as_str())).collect();
        let parents: Vec<Option<&str>> = tabs.iter().map(|t| t.group.as_ref().and_then(|g| g.parent_id())).collect();
        // A sorted bar is a side bar, whatever this window's is.
        let vertical = vertical || sorted.is_some();
        let at = tab_drag::DropPoint { rects, groups: &groups, parents: &parents, x, y, vertical };
        Some((k, tab_drag::window_drop(sorted.as_ref(), pills, at)))
    }

    /// The parked window `k`'s tab bar as last drawn.
    fn parked_bar(&self, k: u64) -> Option<&(Rect, Vec<Rect>, Vec<tab_drag::Pill>)> {
        self.windows.parked().find(|(key, _)| **key == k).and_then(|(_, s)| s.tab_bar_drawn.as_ref())
    }

    /// Another window's tab bar under the screen point `screen` (the topmost window there):
    /// its registry key and the point in its client pixels; None over no other window's bar.
    /// A bar shown out of its window's order counts only with `sorted`: a tab or group may
    /// drop there, a pane may not.
    fn window_bar_point(&self, screen: (i32, i32), sorted: bool) -> Option<(u64, f32, f32)> {
        let under = crate::platform::window::root_at(screen.0, screen.1)?;
        self.windows.parked().find_map(|(k, s)| {
            if !sorted && s.tab_bar.vertical && s.tab_bar_order.reorders_tabs() {
                return None;
            }
            if matches!(self.drag, Drag::Chip { .. }) && s.tab_bar.vertical && s.tab_bar_order.is_searching() {
                return None;
            }
            let hwnd = s.gpu.as_ref().and_then(|g| super::menu::hwnd_of(&g.window)).filter(|h| *h == under)?;
            let (bar, _, _) = s.tab_bar_drawn.as_ref()?;
            let (x, y) = crate::platform::window::screen_to_client(hwnd, screen.0, screen.1)?;
            let (x, y) = (x as f32, y as f32);
            bar.contains(x, y).then_some((*k, x, y))
        })
    }

    /// Ends a press on a tab, a chip or the "+" (dropped, cancelled, or never dragged): no
    /// marker, and no group framed as a join target.
    pub(super) fn end_tab_drag(&mut self) {
        if matches!(self.drag, Drag::Tab { .. } | Drag::Chip { .. } | Drag::AddButton { .. } | Drag::Window { .. }) {
            self.drag = Drag::None;
        }
        self.tab_drop_marker = None;
        self.set_tab_join(None);
        self.release_drag_holds();
    }

    /// A tab or group is being dragged from some window.
    pub(super) fn any_tab_drag(&self) -> bool {
        self.tab_drag_began() || self.windows.parked().any(|(_, s)| matches!(s.drag, Drag::Tab { began: true, .. } | Drag::Chip { began: true, .. }))
    }

    /// The drag ended: every bar that held a change back through it re-sorts now.
    fn release_drag_holds(&mut self) {
        if self.tab_bar_order.set_drag_hold(false) {
            self.tab_bar_cache = None;
            self.invalidate_tab_bar_scene();
            self.redraw();
        }
        for (_, s) in self.windows.parked_mut() {
            if s.tab_bar_order.set_drag_hold(false) {
                s.tab_bar_cache = None;
                if let Some(g) = &mut s.gpu {
                    g.scene.invalidate();
                    g.redraw();
                }
            }
        }
    }

    /// The collapsed group a dragged tab would join changes: the windows showing the old and
    /// the new one redraw.
    fn set_tab_join(&mut self, join: Option<(WindowId, String)>) {
        if join == self.tab_join {
            return;
        }
        for (w, _) in [self.tab_join.take(), join.clone()].into_iter().flatten() {
            self.redraw_window(w);
        }
        self.tab_join = join;
    }

    /// Asks the window `id` (this one or a parked one) to draw again.
    fn redraw_window(&self, id: WindowId) {
        if self.current_window() == Some(id) {
            return self.redraw();
        }
        if let Some(g) = self.windows.parked().find_map(|(_, s)| s.gpu.as_ref().filter(|g| g.window.id() == id)) {
            g.redraw();
        }
    }

    /// The pointer moved during a press on the "+": once it passes `MinimumTabDragDistance`
    /// the window moves with it (where it may be dragged) and the press is forgotten, so no tab
    /// opens.
    pub(super) fn add_button_drag(&mut self, start: (f32, f32), x: f32, y: f32) {
        if !tab_drag::began(start, (x, y), self.min_tab_drag) {
            return;
        }
        self.drag = Drag::None;
        self.tab_press = None;
        self.drag_window_if_movable();
        self.redraw();
    }

    /// Where the tab at `from`, dropped at the window point (`x`, `y`), goes in this window's
    /// tab bar: a slot, or the collapsed group whose chip is under it (the dragged tab is a
    /// gap between pills); None off the bar. A drag that began at `start` stays locked to its
    /// bar until the pointer is well away from it (`tab_drag::locked_to_bar`): off the bar but
    /// held, the pointer's place along the bar still gives the slot, so a crooked reorder neither
    /// tears the tab off nor drops it in another window's bar.
    fn own_bar_drop(&self, x: f32, y: f32, from: usize, exceeded: bool) -> Option<Drop> {
        self.own_bar_drop_multi(x, y, from, &[from], exceeded)
    }

    /// Multi-tab variant of `own_bar_drop` treating every index in `moving` as a gap between pills.
    fn own_bar_drop_multi(&self, x: f32, y: f32, from: usize, moving: &[usize], exceeded: bool) -> Option<Drop> {
        let bar = self.tab_bar_rect()?;
        let vertical = tab_position::vertical(self.tab_position());
        let locked = self.tabs.get(from).is_some_and(|t| tab_drag::locked_to_bar(self.tabs.len() > 1, t.pinned, exceeded));
        let refuses = self.tab_bar_is_sorted() || self.is_searching_tab_bar();
        tab_drag::own_bar_drop(bar, &self.bar_tab_rects(), &self.bar_pills_multi(moving), (x, y), locked, refuses, vertical)
    }

    /// The drag's sticky "strayed far enough" flag after the pointer moved to `now`
    /// (`tab_drag::exceeded`).
    fn drag_exceeded(&self, from: usize, start: (f32, f32), was: bool, now: (f32, f32)) -> bool {
        let vertical = tab_position::vertical(self.tab_position());
        let window = self.gpu.as_ref().map_or(f32::MAX, |g| {
            let size = g.window.inner_size();
            (if vertical { size.height } else { size.width }) as f32
        });
        self.tabs.get(from).is_some_and(|t| tab_drag::exceeded(was, self.tabs.len() > 1, t.pinned, start, now, self.scale(), vertical, window))
    }

    /// The slot and optional parent group the group `group` dragged by its chip drops at under
    /// (`x`, `y`) in this window's tab bar (`tab_drag::group_drop_slot_nested`); None off the bar.
    fn own_bar_group_drop(&self, group: &str, x: f32, y: f32) -> Option<(usize, Option<String>)> {
        if self.tab_bar_is_sorted() || self.is_searching_tab_bar() {
            return None;
        }
        self.tab_bar_rect().filter(|b| b.contains(x, y))?;
        let (rects, vertical) = (self.bar_tab_rects(), tab_position::vertical(self.tab_position()));
        let slot = tab_drag::drop_index(&rects, x, y, vertical);
        let groups = self.group_order();
        let parents = self.parent_order();
        let collapsed: Vec<bool> = self.tabs.iter().map(|t| t.group.as_ref().is_some_and(|g| g.collapsed)).collect();
        let can_nest = !self.tabs.iter().any(|t| t.group.as_ref().and_then(|g| g.parent.as_ref()).is_some_and(|p| p.id == group));
        Some(tab_drag::group_drop_slot_nested(&groups, &parents, &collapsed, group, can_nest, &rects, slot, x, y, vertical))
    }

    /// The slot the group `group` dragged by its chip drops at under the window point
    /// (`x`, `y`) in this window's tab bar; None off the bar.
    fn own_bar_group_slot(&self, group: &str, x: f32, y: f32) -> Option<usize> {
        self.own_bar_group_drop(group, x, y).map(|(slot, _)| slot)
    }

    /// A tab dropped on a collapsed group's chip in its own bar joins that group where the tab
    /// is (the drop gap stays at the dragged tab's origin, `PSMTabDragAssistant:2045-2050`);
    /// the order then settles, which brings it next to the group's other tabs. A tab that
    /// was not selected before the press (`before`, the press itself selected it) gives the
    /// selection back to that tab, so the group stays collapsed; the tab that was selected
    /// stays selected and expands it (`tab_drag::keep_collapsed`).
    fn join_in_own_bar(&mut self, from: usize, group: String, before: Option<u64>) {
        let Some(dropped) = self.tabs.get(from).filter(|t| t.group.as_ref().is_none_or(|g| g.id != group)).map(|t| t.id) else { return };
        self.set_tab_group(from, Some(group));
        if let Some(i) = self.kept_collapsed(dropped, before, before) {
            self.select_tab(i);
        }
        self.group_changed();
    }

    /// `tab_drag::keep_collapsed` for the tab `dropped` just joined to a group in this
    /// window: the index of the tab to select instead of it, if any.
    fn kept_collapsed(&self, dropped: u64, before: Option<u64>, restore: Option<u64>) -> Option<usize> {
        let hidden_at = |i: usize| self.tabs[i].group.as_ref().is_some_and(|g| g.hidden());
        let index = |id: u64| self.tabs.iter().position(|t| t.id == id);
        let dropped_hidden = index(dropped).is_some_and(hidden_at);
        let shown = |id: u64| index(id).is_some_and(|i| !hidden_at(i));
        tab_drag::keep_collapsed(dropped, dropped_hidden, before, restore, &shown).and_then(index)
    }

    /// A drop in the tab's own bar at `slot`: it moves there (`slot` counts the tab itself),
    /// kept in its pinned or unpinned zone (`PT moveTabAtIndex:toIndex:`). A drop that leaves
    /// it where it was changes nothing.
    fn drop_in_own_bar(&mut self, from: usize, slot: usize) {
        let to = if slot > from { slot - 1 } else { slot };
        let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
        if tab_drag::clamp_to_zone(from, to.min(self.tabs.len() - 1), &pinned) == from {
            return;
        }
        self.place_dropped_tab(from, to);
        self.tmux_reorder();
        self.relayout();
    }

    /// Moves the tab at `from` to `to`, kept in its zone (`tab_drag::clamp_to_zone`), then
    /// its group follows where it landed (`PT resolveDroppedTabGroupMembership:`,
    /// `tab_groups::resolved_group`, then `reconcile`) and the order settles
    /// (`PT tabsDidReorder`). The selected tab stays selected. Returns the tab's id.
    fn place_dropped_tab(&mut self, from: usize, to: usize) -> u64 {
        self.clear_multi_selection();
        let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
        let to = tab_drag::clamp_to_zone(from, to.min(self.tabs.len() - 1), &pinned);
        let active = self.tabs.get(self.active).map(|t| t.id);
        let tab = self.tabs.remove(from);
        let id = tab.id;
        self.tabs.insert(to, tab);
        self.resolve_dropped_group(to);
        if let Some(a) = active.and_then(|a| self.tabs.iter().position(|t| t.id == a)) {
            self.active = a;
        }
        self.settle_tabs();
        id
    }

    /// Where a tab arriving in this window's sorted bar goes (`tab_drag::arrival_index`).
    fn arrival_at(&self, pinned: bool, joined: Option<&str>) -> usize {
        let flags: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
        tab_drag::arrival_index(&flags, &self.group_order(), &self.parent_order(), pinned, joined)
    }

    /// Puts a tab from another window into this window's sorted bar: last in the window's
    /// order, or in the group it `joined`, else in none (where it was dropped among tabs shown
    /// out of order means nothing here). The selected tab stays selected. Returns the tab's id.
    fn place_arriving_tab(&mut self, tab: Tab, joined: Option<&str>) -> u64 {
        self.clear_multi_selection();
        let active = self.tabs.get(self.active).map(|t| t.id);
        let at = self.arrival_at(tab.pinned, joined);
        let id = tab.id;
        self.tabs.insert(at, tab);
        self.set_tab_group(at, joined.map(str::to_string));
        if let Some(a) = active.and_then(|a| self.tabs.iter().position(|t| t.id == a)) {
            self.active = a;
        }
        self.settle_tabs();
        id
    }

    /// The group of the tab just dropped at `at` follows from its neighbors
    /// (`tab_groups::resolved_group_nested`): strictly inside a group's run it joins the deepest
    /// enclosing group (parent if between parent and sub-group, sub-group if inside a sub-group),
    /// else leaves any group. Only the dropped tab changes.
    fn resolve_dropped_group(&mut self, at: usize) {
        let resolved = {
            let order: Vec<Option<&str>> = self.tabs.iter().map(|t| t.group.as_ref().map(|g| g.id.as_str())).collect();
            let parents: Vec<Option<&str>> = self.tabs.iter().map(|t| t.group.as_ref().and_then(|g| g.parent_id())).collect();
            tab_groups::resolved_group_nested(at, &order, &parents)
        };
        let Some(tab) = self.tabs.get(at) else { return };
        if resolved.as_deref() == tab.group.as_ref().map(|g| g.id.as_str()) {
            return;
        }
        self.set_tab_group(at, resolved);
    }

    /// A drop in another window's bar (`window`, its registry key) at `slot`: the tab leaves
    /// this window (which closes when it was its last tab), goes into that one kept in its
    /// zone, takes its group there, and is selected in the window, which comes to the front
    /// (`PT didDonateTab:`). Dropped on a collapsed group's chip (`join`) it joins that group
    /// as its first tab; a tab that was not its window's selected tab before the press
    /// (`before`) then leaves the group collapsed and the window's selection as it was
    /// (`tab_drag::keep_collapsed`).
    /// A tab holding a loaded recording never moves, and a window under Lock Layout takes no
    /// tab. A tmux tab moves whole; its session hears which tmux windows share each Termurion
    /// window (`saveAffinities`), as the API's ReorderTabs does.
    fn drop_in_window(&mut self, from: usize, window: u64, slot: usize, join: Option<String>, before: Option<u64>) {
        if self.tabs.get(from).is_none_or(|t| self.holds_recording(t)) {
            return;
        }
        let Some(dest) = self.window_id_of_key(window) else { return };
        if self.windows.parked().any(|(k, s)| *k == window && s.locks().forbids(LayoutOp::AddTab)) {
            return;
        }
        let stay_id = self.show_remaining_tab_instead_of(&[from]);
        let moving = self.take_tab(from);
        let gateway = self.tmux_of(moving.focused()).map(|(gw, _, _)| gw);
        // Its browser views move to `dest` before this window can close (final review I4).
        self.browser_views_follow(&moving.layout.panes(), dest);
        if self.tabs.is_empty() {
            self.drop_current_window();
        } else {
            self.active = stay_id.and_then(|id| self.tabs.iter().position(|t| t.id == id)).unwrap_or(0);
            self.tmux_reorder();
            self.relayout();
            self.redraw();
        }
        // `dest` is a terminal window, so the tab always lands there.
        self.enter(dest);
        self.clear_tab_bar_search(false);
        let dest_selected = self.tabs.get(self.active).map(|t| t.id);
        let join = join.and_then(|g| self.members(&g).first().map(|&at| (g, at)));
        let slot = join.as_ref().map_or(slot, |(_, at)| *at);
        let id = if self.tab_bar_is_sorted() {
            self.place_arriving_tab(moving, join.as_ref().map(|(g, _)| g.as_str()))
        } else {
            self.tabs.push(moving);
            self.place_dropped_tab(self.tabs.len() - 1, slot)
        };
        let mut kept = None;
        if let Some((group, _)) = join {
            if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                self.set_tab_group(i, Some(group));
            }
            kept = self.kept_collapsed(id, before, dest_selected);
            if let Some(i) = kept {
                self.active = i;
            }
            self.settle_tabs();
        }
        if let (None, Some(i)) = (kept, self.tabs.iter().position(|t| t.id == id)) {
            self.select_tab(i);
        }
        self.tmux_reorder();
        self.relayout();
        self.focus_terminal_window(dest);
        self.redraw();
        if let Some(gw) = gateway {
            self.tmux_save_affinities(gw);
        }
    }

    /// A drop outside every tab bar: the tab leaves its group (`PT:8538-8551`) and opens in a
    /// new window whose top-left corner is the drop point `screen`, which comes to the front;
    /// a window whose last tab left closes. A tab holding a loaded recording never moves (Move
    /// Tab to New Window's rule). A tmux tab moves whole, as to another window.
    fn tear_off(&mut self, from: usize, screen: (i32, i32), event_loop: &ActiveEventLoop) {
        if self.tabs.get(from).is_none_or(|t| self.holds_recording(t)) {
            return;
        }
        let Some(source) = self.current_window() else { return };
        let stay_id = self.show_remaining_tab_instead_of(&[from]);
        let mut tab = self.take_tab(from);
        tab.group = None;
        let gateway = self.tmux_of(tab.focused()).map(|(gw, _, _)| gw);
        if !self.tabs.is_empty() {
            self.active = stay_id.and_then(|id| self.tabs.iter().position(|t| t.id == id)).unwrap_or(0);
        }
        // Opened now, not with the pending windows, so a window whose only tab left closes
        // after its tab has a window (a failed open puts the tab back here).
        self.open_pending(event_loop, windows_ui::NewWindow::TornOff(tab, screen));
        let Some(new) = self.current_window().filter(|w| *w != source) else { return };
        if self.enter(source) {
            if self.tabs.is_empty() {
                self.drop_current_window();
            } else {
                self.tmux_reorder();
                self.relayout();
                self.redraw();
            }
        }
        self.focus_terminal_window(new);
        if let Some(gw) = gateway {
            self.tmux_save_affinities(gw);
        }
    }

    /// A group dragged by its chip came up (`PSMTabDragAssistant performGroupDropOntoBar`,
    /// `draggedImageEndedAt:operation:`): in its own bar it moves as a block, in another
    /// window's bar it moves there, outside every bar it tears off into a new window.
    fn drop_group(&mut self, group: &str, event_loop: &ActiveEventLoop) {
        let members = self.members(group);
        let Some(&first) = members.first() else { return };
        let (x, y) = self.cursor;
        // Like a tab, a group snaps back to a bar it cannot be reordered in.
        if (self.tab_bar_is_sorted() || self.is_searching_tab_bar()) && self.tab_bar_rect().is_some_and(|b| b.contains(x, y)) {
            return;
        }
        let own_drop = self.own_bar_group_drop(group, x, y);
        let screen = cursor_screen();
        let other = if own_drop.is_none() { screen.and_then(|p| self.window_bar_point(p, true)) } else { None };
        let first_pinned = self.tabs[first].pinned;
        match tab_drag::group_target(own_drop.as_ref().map(|(s, _)| *s), other.map(|(k, _, _)| (k, 0)), self.tabs.len(), first_pinned, self.globals.bool("AllowDragOfTabIntoNewWindow")) {
            Target::OwnBar(slot) => {
                let new_parent = own_drop.and_then(|(_, p)| p);
                self.reorder_group(group, slot, new_parent);
            }
            Target::OtherWindow(window, _) => {
                if let Some((_, px, py)) = other {
                    self.move_group_to_window(group, window, (px, py));
                }
            }
            Target::NewWindow => {
                if let Some(p) = screen {
                    self.tear_off_group(group, p, event_loop);
                }
            }
            Target::Nowhere => {}
        }
    }

    /// The group's tabs move together to just before the first other tab at or after `slot`
    /// (`tab_drag::group_order_nested`), adopting `new_parent` (Some: nest inside parent; None:
    /// become top-level), then the order settles. Lock Layout refuses (`PT:7781`).
    fn reorder_group(&mut self, group: &str, slot: usize, new_parent: Option<String>) {
        if !self.layout_allowed_quiet(LayoutOp::ReorderTab) {
            return;
        }
        let order = tab_drag::group_order_nested(&self.group_order(), &self.parent_order(), group, slot);
        let parent_def = new_parent
            .as_deref()
            .and_then(|pid| self.tabs.iter().find_map(|t| t.group.as_ref().and_then(|g| g.parent_def(pid))));
        let parent_changed = self.tabs.iter().any(|t| t.group.as_ref().is_some_and(|g| g.id == group && g.parent_id() != new_parent.as_deref()));
        let order_changed = !order.iter().enumerate().all(|(k, i)| k == *i);
        if !order_changed && !parent_changed {
            return;
        }
        if order_changed {
            self.apply_order(&order);
        }
        if parent_changed {
            for t in &mut self.tabs {
                if let Some(g) = t.group.as_mut().filter(|g| g.id == group) {
                    g.parent = parent_def.clone();
                }
            }
        }
        self.group_changed();
    }

    /// Takes the group's tabs out of this window, in order, for a move elsewhere: the
    /// selection stays, or goes to the nearest tab outside the group. None when a tab holds a
    /// loaded recording or Lock Layout forbids it (`PT:7781`, `:7813`). Also answers each tmux
    /// session the tabs belong to.
    pub(super) fn take_group(&mut self, group: &str) -> Option<(Vec<Tab>, Vec<PaneId>)> {
        let members = self.members(group);
        if members.is_empty() || members.iter().any(|&i| self.holds_recording(&self.tabs[i])) || !self.layout_allowed_quiet(LayoutOp::MoveTab) {
            return None;
        }
        let stay = self.show_remaining_tab_instead_of(&members);
        let mut moving = Vec::new();
        for id in self.tab_ids(&members) {
            if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                moving.push(self.take_tab(i));
            }
        }
        self.active = stay.and_then(|a| self.tabs.iter().position(|t| t.id == a)).unwrap_or(0);
        let mut gateways: Vec<PaneId> = moving.iter().filter_map(|t| self.tmux_of(t.focused()).map(|(gw, _, _)| gw)).collect();
        gateways.sort_unstable();
        gateways.dedup();
        Some((moving, gateways))
    }

    /// This window after its tabs left: it closes when it has none, else it settles and lays
    /// out again.
    fn after_tabs_left(&mut self) {
        if self.tabs.is_empty() {
            self.drop_current_window();
        } else {
            self.settle_tabs();
            self.tmux_reorder();
            self.invalidate_tab_bar_scene();
            self.relayout();
            self.redraw();
        }
    }

    /// A group dropped in another window's bar (`window`, its registry key) at the client
    /// point `at` (`PT moveTabGroup:toTerminal:atIndex:`, `PT:7826-7880`): its tabs go there
    /// together, nesting into an expanded top-level group when dropped inside one (if this
    /// group has no sub-groups of its own) or becoming top-level otherwise.
    fn move_group_to_window(&mut self, group: &str, window: u64, at: (f32, f32)) {
        let Some(dest) = self.window_id_of_key(window) else { return };
        if self.windows.parked().any(|(k, s)| *k == window && s.locks().forbids(LayoutOp::AddTab)) {
            return;
        }
        let Some((mut moving, gateways)) = self.take_group(group) else { return };
        let collapsed = moving.first().and_then(|t| t.group.as_ref()).is_some_and(|g| g.is_collapsed(group));
        let is_subgroup = moving.first().and_then(|t| t.group.as_ref()).is_some_and(|g| g.id == group && g.parent.is_some());
        let can_nest = is_subgroup || !moving.iter().any(|t| t.group.as_ref().is_some_and(|g| g.parent.is_some()));
        let panes: Vec<PaneId> = moving.iter().flat_map(|t| t.layout.panes()).collect();
        self.browser_views_follow(&panes, dest);
        self.after_tabs_left();
        self.enter(dest);
        let vertical = tab_position::vertical(self.tab_position());
        let rects = self.tab_bar_drawn.as_ref().map(|(_, r, _)| r.clone()).unwrap_or_default();
        let (slot, new_parent) = if self.tab_bar_is_sorted() {
            // It goes last, or last in the group shown around the drop, nesting there.
            let target = tab_drag::BarOrder { own: false, sections: self.tab_bar_hides_groups() };
            let point = tab_drag::DropPoint { rects: &rects, groups: &self.group_order(), parents: &self.parent_order(), x: at.0, y: at.1, vertical };
            let parent = match tab_drag::sorted_drop(&target, point) {
                tab_drag::SortedDrop::IntoGroup(p) if can_nest => Some(p),
                _ => None,
            };
            // A nest goes into the top-level group.
            let parent = parent.map(|p| self.tabs.iter().find_map(|t| t.group.as_ref().filter(|g| g.id == p).and_then(|g| g.parent_id()).map(str::to_string)).unwrap_or(p));
            (self.arrival_at(moving.first().is_some_and(|t| t.pinned), parent.as_deref()), parent)
        } else {
            let slot = tab_drag::drop_index(&rects, at.0, at.1, vertical);
            let dest_collapsed: Vec<bool> = self.tabs.iter().map(|t| t.group.as_ref().is_some_and(|g| g.collapsed)).collect();
            tab_drag::group_drop_slot_nested(&self.group_order(), &self.parent_order(), &dest_collapsed, group, can_nest, &rects, slot, at.0, at.1, vertical)
        };
        let slot = slot.min(self.tabs.len());
        let parent_def = new_parent
            .as_deref()
            .and_then(|pid| self.tabs.iter().find_map(|t| t.group.as_ref().and_then(|g| g.parent_def(pid))));
        for t in &mut moving {
            if let Some(g) = t.group.as_mut().filter(|g| g.id == group) {
                g.parent = parent_def.clone();
            }
        }
        let kept = self.tabs.get(self.active).map(|t| t.id);
        let last = moving.last().map(|t| t.id);
        self.tabs.splice(slot..slot, moving);
        let selected = if collapsed { kept } else { last };
        self.active = selected.and_then(|a| self.tabs.iter().position(|t| t.id == a)).unwrap_or(0);
        self.settle_tabs();
        self.tmux_reorder();
        self.tmux_groups_changed();
        self.invalidate_tab_bar_scene();
        self.relayout();
        self.focus_terminal_window(dest);
        self.redraw();
        for gw in gateways {
            self.tmux_save_affinities(gw);
        }
    }

    /// A group dropped outside every tab bar (`PT tearOffTabGroup:atScreenPoint:`,
    /// `PT:7882-7926`): its tabs open together in a new window whose top-left corner is the
    /// drop point `screen`, with its last tab selected. A sub-group becomes top-level only
    /// after the new window opens, so a failed open keeps its parent intact.
    fn tear_off_group(&mut self, group: &str, screen: (i32, i32), event_loop: &ActiveEventLoop) {
        let Some(source) = self.current_window() else { return };
        let Some((mut moving, gateways)) = self.take_group(group) else { return };
        if moving.is_empty() {
            return;
        }
        let is_subgroup = moving.first().and_then(|t| t.group.as_ref()).is_some_and(|g| g.id == group && g.parent.is_some());
        let first = moving.remove(0);
        self.open_pending(event_loop, windows_ui::NewWindow::TornOff(first, screen));
        let Some(new) = self.current_window().filter(|w| *w != source) else {
            // The first tab came back; the rest follow it, and the order settles with parent intact.
            self.tabs.extend(moving);
            if self.settle_tabs() {
                self.tmux_reorder();
            }
            self.invalidate_tab_bar_scene();
            self.relayout();
            return;
        };
        let last = moving.last().map(|t| t.id);
        self.tabs.extend(moving);
        if is_subgroup {
            for t in &mut self.tabs {
                if let Some(g) = t.group.as_mut().filter(|g| g.id == group) {
                    g.clear_parent();
                }
            }
        }
        self.active = last.and_then(|id| self.tabs.iter().position(|t| t.id == id)).unwrap_or(0);
        self.settle_tabs();
        self.invalidate_tab_bar_scene();
        self.relayout();
        self.redraw();
        if self.enter(source) {
            self.after_tabs_left();
        }
        self.focus_terminal_window(new);
        for gw in gateways {
            self.tmux_save_affinities(gw);
        }
    }

    /// The bar `bar` (`area` in pixels) with a dragged tab, or a group dragged by its chip
    /// (the chip and its tabs), moved along it, or down a side bar, to follow the pointer and
    /// drawn last, over the others (their looks marked `dragged` so they have a background);
    /// None while no drag is under way. The move stays inside the tabs' area.
    pub(super) fn dragged_bar(&self, bar: &tab_layout::Bar, looks: &mut [scene::TabLook], area: Rect) -> Option<tab_layout::Bar> {
        let (moving, start, chip): (Vec<usize>, (f32, f32), Option<usize>) = match &self.drag {
            Drag::Tab { from, moving, start, began: true, .. } => {
                let indices = if moving.len() >= 2 {
                    let resolved: Vec<usize> = self.tabs.iter().enumerate().filter(|(_, t)| moving.contains(&t.id)).map(|(i, _)| i).collect();
                    if resolved.is_empty() { vec![*from] } else { resolved }
                } else {
                    vec![*from]
                };
                (indices, *start, None)
            }
            Drag::Chip { group, start, began: true } => {
                let k = bar.chips.iter().position(|(id, _)| id == group)?;
                (bar.chip_texts.get(k)?.run.clone().collect(), *start, Some(k))
            }
            _ => return None,
        };
        let ks: Vec<usize> = bar.cells.iter().enumerate().filter(|(_, (i, _, _))| moving.contains(i)).map(|(k, _)| k).collect();
        if ks.is_empty() && chip.is_none() {
            return None;
        }
        // The block moved: its extent along the bar (including child sub-group chips), clamped to the tabs' room.
        let dragged_gid = chip.and_then(|k| bar.chips.get(k).map(|(id, _)| id.as_str()));
        let rects: Vec<Rect> = ks
            .iter()
            .map(|&k| bar.cells[k].2)
            .chain(chip.map(|k| bar.chips[k].1))
            .chain(bar.chips.iter().zip(&bar.chip_texts).filter(|(_, ct)| ct.parent_id.is_some() && ct.parent_id.as_deref() == dragged_gid).map(|((_, r), _)| *r))
            .collect();
        let lo = rects.iter().map(|r| if bar.vertical { r.y } else { r.x }).fold(f32::MAX, f32::min);
        let hi = rects.iter().map(|r| if bar.vertical { r.y + r.h } else { r.x + r.w }).fold(f32::MIN, f32::max);
        let scale = self.scale();
        let room = if bar.vertical { area.h / scale } else { tab_layout::tab_area_width(bar, area.w / scale) };
        let pointer = if bar.vertical { self.cursor.1 - start.1 } else { self.cursor.0 - start.0 };
        let d = (pointer / scale).clamp(-lo, (room - hi).max(-lo));
        let mut out = bar.clone();
        let mut shifted = Vec::new();
        for &k in ks.iter().rev() {
            let (i, mut c, mut r) = out.cells.remove(k);
            if bar.vertical {
                // A row's inside is placed from its top, so only the row moves.
                r.y += d;
            } else {
                let shift = |o: &mut Option<Rect>| {
                    if let Some(q) = o.as_mut() {
                        q.x += d;
                    }
                };
                shift(&mut c.close);
                shift(&mut c.icon);
                shift(&mut c.indicator);
                shift(&mut c.counter);
                shift(&mut c.graphic);
                c.label.x += d;
                r.x += d;
            }
            // The per-cell texts go last with their cell.
            let texts = (
                (k < out.titles.len()).then(|| out.titles.remove(k)),
                (k < out.subtitles.len()).then(|| out.subtitles.remove(k)),
                (k < out.texts.len()).then(|| out.texts.remove(k)),
            );
            shifted.push(((i, c, r), texts));
        }
        for (cell, (title, subtitle, text)) in shifted.into_iter().rev() {
            out.cells.push(cell);
            out.titles.extend(title);
            out.subtitles.extend(subtitle);
            out.texts.extend(text);
        }
        if let Some(k) = chip {
            let mut shift_chips = vec![k];
            if let Some(gid) = out.chips.get(k).map(|(id, _)| id.clone()) {
                for (idx, ct) in out.chip_texts.iter().enumerate() {
                    if ct.parent_id.as_deref() == Some(gid.as_str()) && !shift_chips.contains(&idx) {
                        shift_chips.push(idx);
                    }
                }
            }
            for idx in shift_chips {
                let r = &mut out.chips[idx].1;
                if bar.vertical {
                    r.y += d;
                } else {
                    r.x += d;
                }
            }
        }
        for i in moving {
            if let Some(l) = looks.get_mut(i) {
                l.dragged = true;
            }
        }
        Some(out)
    }

    /// The drop marker: a 2-pixel line at the slot a dragged tab would drop at in this
    /// window's bar, as last drawn.
    pub(super) fn draw_drop_marker(&self, frame: &mut Frame) {
        let (Some(slot), true) = (self.tab_drop_marker, self.tab_drag_began()) else { return };
        let Some((bar, rects, _)) = &self.tab_bar_drawn else { return };
        if let Some(rect) = tab_drag::marker(rects, slot, *bar, tab_position::vertical(self.tab_position())) {
            frame.quads.push(scene::Quad { rect, color: rgba(scene::LIST_SELECTED, 1.0) });
        }
    }
}

/// The pointer's screen point (`GetCursorPos`).
pub(super) fn cursor_screen() -> Option<(i32, i32)> {
    crate::platform::window::cursor_pos()
}

#[cfg(test)]
mod tests {
    #[test]
    fn drop_tab_recomputes_exceeded_before_own_bar_drop() {
        let src = include_str!("tab_drag_ui.rs").split("#[cfg(test)]").next().unwrap();
        let drop = &src[src.find("fn drop_tab(").unwrap()..];
        let drop = &drop[..drop.find("\n    }\n").unwrap()];
        let recompute = drop.find("let exceeded = self.drag_exceeded(from, start, exceeded, (x, y));").unwrap();
        let own = drop.find("let own = self.own_bar_drop(x, y, from, exceeded);").unwrap();
        assert!(recompute < own);
    }
}
