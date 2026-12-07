//! Undo Close in the window: closed sessions, tabs, and windows keep their shells running,
//! not drawn, until Session Close Undo Timeout passes; Shell > Undo Close brings the
//! newest back.

use std::time::{Duration, Instant};

use super::*;
use crate::undo_close::{self, Kind, Where};

/// Float state saved when closing a single floating pane for Undo Close (`27a7ea1fb`, `6f2d987b3`).
pub(super) struct UndoneFloat {
    pub(super) float: crate::floating::Float,
    /// Panes that sat in front of this float at close time (back-to-front).
    pub(super) in_front: Vec<PaneId>,
    /// Real pixel frame, saved pre-maximize frame, and container area at close time.
    pub(super) spec: undo_close::FloatSpec,
}

/// A closed thing waiting in the undo stack.
#[allow(clippy::large_enum_variant)] // built once and moved rarely; boxing the variant adds an indirection for no gain
pub(super) enum Undone {
    Session { pane: Pane, tab: u64, window: Option<WindowId>, float: Option<UndoneFloat> },
    Tab { tab: Tab, panes: Vec<Pane>, index: usize, window: Option<WindowId>, float_specs: Vec<undo_close::FloatSpec> },
    Window { tabs: Vec<Tab>, panes: Vec<Pane>, float_specs: Vec<undo_close::FloatSpec> },
}

impl Undone {
    /// The panes it holds.
    pub(super) fn panes(&self) -> impl Iterator<Item = &Pane> {
        match self {
            Undone::Session { pane, .. } => std::slice::from_ref(pane).iter(),
            Undone::Tab { panes, .. } | Undone::Window { panes, .. } => panes.iter(),
        }
    }
}

/// A close in progress: the panes it takes, collected by `close_pane`.
pub(super) struct Capture {
    kind: Kind,
    tabs: Vec<(Tab, usize)>,
    tab_id: u64,
    window: Option<WindowId>,
    pub(super) panes: Vec<Pane>,
    floats: Vec<(PaneId, UndoneFloat)>,
    float_specs: Vec<undo_close::FloatSpec>,
    timeout: Duration,
}

impl App {
    fn float_spec(&self, t: &Tab, f: &crate::floating::Float) -> undo_close::FloatSpec {
        float_spec_with_metrics(f, self.pane_area_for(t), self.float_metrics(t, f))
    }

    /// Starts collecting what a person's close takes (nothing when the profile's timeout is 0).
    pub(super) fn begin_undo(&mut self, kind: Kind, panes: &[PaneId]) {
        let secs = panes.first().and_then(|id| self.panes.get(id)).and_then(|p| self.store.get(&p.profile)).map_or(5.0, |p| p.float("Session Close Undo Timeout"));
        // A git command's short-lived window has an undo timeout of 0 (`openSingleUseWindow`).
        let secs = if panes.first().is_some_and(|id| self.short_lived(*id)) { 0.0 } else { secs };
        let Some(timeout) = undo_close::timeout(secs) else {
            self.undo_capture = None;
            return;
        };
        let tabs: Vec<(Tab, usize)> = self.tabs.iter().enumerate().filter(|(_, t)| t.any_pane(&|p| panes.contains(&p))).map(|(i, t)| (t.clone(), i)).collect();
        let tab_id = tabs.first().map_or(0, |(t, _)| t.id);
        let mut floats = Vec::new();
        let mut float_specs = Vec::new();
        if kind == Kind::Session && panes.len() == 1 && let Some((t, _)) = tabs.first()
            && let Some(idx) = t.floats.list.iter().position(|f| f.pane == panes[0])
        {
            let in_front = t.floats.list[idx + 1..].iter().map(|f| f.pane).collect();
            let f = &t.floats.list[idx];
            floats.push((panes[0], UndoneFloat { float: f.clone(), in_front, spec: self.float_spec(t, f) }));
        } else {
            for (t, _) in &tabs {
                for f in &t.floats.list {
                    float_specs.push(self.float_spec(t, f));
                }
            }
        }
        self.undo_capture = Some(Capture { kind, tabs, tab_id, window: self.current_window(), panes: Vec::new(), floats, float_specs, timeout });
    }

    /// Ends the collection and puts the closed thing on the stack.
    pub(super) fn end_undo(&mut self) {
        let Some(c) = self.undo_capture.take() else { return };
        if c.panes.is_empty() {
            return;
        }
        let deadline = Instant::now() + c.timeout;
        let held: Vec<PaneId> = c.panes.iter().map(|p| p.id).collect();
        let floats = c.floats;
        let float_specs = c.float_specs;
        let c = Capture { tabs: keep_held(c.tabs, &held), floats: Vec::new(), float_specs: Vec::new(), ..c };
        let entry = match c.kind {
            Kind::Session => {
                let mut panes = c.panes.into_iter();
                let Some(pane) = panes.next() else { return };
                let float = floats.into_iter().find(|(p, _)| *p == pane.id).map(|(_, uf)| uf);
                // Nothing can follow the one pane; whatever did is dropped for good.
                self.end_undone(Undone::Window { tabs: Vec::new(), panes: panes.collect(), float_specs: Vec::new() });
                Undone::Session { pane, tab: c.tab_id, window: c.window, float }
            }
            Kind::Tab => {
                let Some((tab, index)) = c.tabs.into_iter().next() else {
                    // No tab to come back to: the panes are gone for good.
                    self.end_undone(Undone::Window { tabs: Vec::new(), panes: c.panes, float_specs: Vec::new() });
                    return;
                };
                let float_specs = float_specs.into_iter().filter(|s| tab.floats.contains(s.pane)).collect();
                Undone::Tab { tab, panes: c.panes, index, window: c.window, float_specs }
            }
            Kind::Window => {
                let tabs: Vec<Tab> = c.tabs.into_iter().map(|(t, _)| t).collect();
                let float_specs = float_specs.into_iter().filter(|s| tabs.iter().any(|t| t.floats.contains(s.pane))).collect();
                Undone::Window { tabs, panes: c.panes, float_specs }
            }
        };
        self.undo.push(entry, deadline);
    }

    /// The last window closed and Termurion stays resident: what the close in progress captured ends
    /// with it, logs first (the shells are killed next), so nothing dead or orphaned reaches the Undo
    /// Close stack and the tray's Undo Close never restores it.
    pub(super) fn end_capture(&mut self) {
        let Some(mut c) = self.undo_capture.take() else { return };
        for p in &mut c.panes {
            p.stop_log();
        }
        self.end_undone(Undone::Window { tabs: Vec::new(), panes: c.panes, float_specs: Vec::new() });
    }

    /// The shells of closes past their deadline end now.
    pub(super) fn expire_undo(&mut self) -> Option<Instant> {
        for gone in self.undo.expire(Instant::now()) {
            // A close whose sessions were all archived stays undoable from the archives.
            let ids: Vec<u64> = gone.panes().map(|p| p.id).collect();
            if let Some(close) = archived_close_of(&gone, |id| self.archive_paths.get(&id).cloned()) {
                self.undo_archived.push(close);
                // Saved with the windows, so it comes back at the next launch too.
                self.mark_state_dirty();
            }
            for id in ids {
                self.archive_paths.remove(&id);
            }
            self.end_undone(gone);
        }
        self.undo.next_deadline()
    }

    /// Quit, before the windows are saved: each close still waiting for Undo that has archives joins
    /// the ones that ran out of time, so Undo Close brings it back after the next launch.
    pub(super) fn keep_live_undo_for_quit(&mut self) {
        for close in live_archived(&self.undo, |id| self.archive_paths.get(&id).cloned()) {
            // Saved twice (the quit path may run twice) is kept once.
            if !self.undo_archived.contains(&close) {
                self.undo_archived.push(close);
            }
        }
    }

    /// Quit: every waiting shell ends.
    pub(super) fn clear_undo(&mut self) {
        for gone in self.undo.clear() {
            self.end_undone(gone);
        }
    }

    fn end_undone(&mut self, gone: Undone) {
        let panes = match gone {
            Undone::Session { pane, .. } => vec![pane],
            Undone::Tab { panes, .. } | Undone::Window { panes, .. } => panes,
        };
        for mut p in panes {
            let guid = p.profile.clone();
            self.ssh_pane_dropped(&p);
            self.forget_cookie(&p);
            self.pane_gone(p.id);
            // A paused reader would hold up the pty's shutdown: let it drain first.
            p.set_paused(false);
            drop(p);
            self.forget_session_profile(&guid);
        }
    }

    fn window_alive(&self, id: Option<WindowId>) -> bool {
        id.is_some_and(|w| self.registry.order().contains(&windows_ui::key(w)))
    }

    fn put_back(&mut self, mut pane: Pane) {
        if let Some(pid) = pane.shell_pid() {
            self.jobs.watch(pid);
            if let (Some(paused), Some(budget)) = (pane.console_pause_flag(), pane.console_budget()) {
                self.jobs.watch_console(pid, paused, budget);
            }
        }
        // Alive again: the archive written at its close is not what a later close offers (an archived
        // pane keeps its file, which is the one it reuses).
        if !pane.archived {
            self.archive_paths.remove(&pane.id);
        }
        // An inline file's question keeps it paused, asked again if it went meanwhile.
        let waits = pane.own().inline_serial().is_some_and(|s| self.inline_question_waits(pane.id, s));
        pane.undo_close_resume(waits);
        // Focus report holds dropped while it was stashed took nothing off its count.
        self.pwm_restored(&mut pane);
        self.panes.insert(pane.id, pane);
    }

    /// Brings the window an undone close went back into to the front.
    fn show_restored(&mut self) {
        self.bring_forward();
        if let Some(w) = self.current_window() {
            self.last_window = Some(w);
        }
    }

    /// Shell > Undo Close.
    pub(super) fn undo_close(&mut self) {
        let Some(entry) = self.undo.pop(Instant::now()) else {
            return self.undo_close_from_archives();
        };
        match entry {
            Undone::Session { pane, tab, window, float } => {
                let id = pane.id;
                let alive = self.window_alive(window);
                let tab_alive = alive && window.is_some_and(|w| self.enter(w)) && self.tabs.iter().any(|t| t.id == tab);
                self.put_back(pane);
                match undo_close::target(Kind::Session, alive, tab_alive) {
                    Where::SameTab => {
                        if let Some(i) = self.tabs.iter().position(|t| t.id == tab) {
                            let t = &mut self.tabs[i];
                            if let Some(uf) = float {
                                t.floats.insert_preserving_order(uf.float, &uf.in_front);
                                t.set_focused(id);
                                self.select_tab(i);
                            } else {
                                let at = t.focused();
                                t.join(at, Axis::Row, id);
                                t.set_focused(id);
                                t.zoomed = None;
                                // The tab may be hidden in a group collapsed since.
                                self.select_tab(i);
                            }
                        }
                        if let Some(g) = self.gpu.as_mut() {
                            g.scene.invalidate();
                        }
                    }
                    _ => {
                        if let Some(w) = self.last_window {
                            self.enter(w);
                        }
                        self.tabs.push(Tab::new(self.next_tab_id, Layout::new(id), id));
                        self.next_tab_id += 1;
                        self.active = self.tabs.len() - 1;
                        self.clear_multi_selection();
                    }
                }
            }
            Undone::Tab { tab, panes, index, window, .. } => {
                for p in panes {
                    self.put_back(p);
                }
                if self.window_alive(window) && window.is_some_and(|w| self.enter(w)) {
                    let at = index.min(self.tabs.len());
                    self.tabs.insert(at, tab);
                    self.active = at;
                    self.clear_multi_selection();
                    // Pinned tabs first and groups together, around a tab come back.
                    self.settle_tabs();
                } else {
                    self.pending_windows.push(windows_ui::NewWindow::Tabs(vec![tab]));
                }
            }
            Undone::Window { tabs, panes, .. } => {
                for p in panes {
                    self.put_back(p);
                }
                self.pending_windows.push(windows_ui::NewWindow::Tabs(tabs));
            }
        }
        // Profile or theme changes made while it waited reach it now.
        self.refresh_panes();
        self.show_restored();
        self.relayout();
        self.redraw();
    }
}

impl App {
    /// Shell > Undo Close when nothing alive waits: the newest close whose sessions were archived
    /// comes back from its archive files, as sessions with no shell, in one window with its tabs and
    /// their splits as they were. Closing a restored session again reuses its archive file.
    fn undo_close_from_archives(&mut self) {
        let Some(entry) = self.undo_archived.pop() else { return };
        // Saved with the windows again: this entry is no longer kept.
        self.mark_state_dirty();
        // An archived float whose original tab is still alive (in this or a parked window) comes
        // back into that tab as a float (`f354788c5`).
        if let Some(ft) = &entry.float_target {
            let parked_win = (!self.tabs.iter().any(|t| t.id == ft.tab_id))
                .then(|| {
                    self.windows
                        .parked()
                        .find(|(_, s)| s.tabs.iter().any(|t| t.id == ft.tab_id))
                        .and_then(|(_, s)| s.gpu.as_ref().map(|g| g.window.id()))
                })
                .flatten();
            let has_tab = self.tabs.iter().any(|t| t.id == ft.tab_id) || parked_win.is_some();
            if has_tab
                && let Ok(w) = super::archive_ui::read_archive_window(&ft.float.path)
                && let Some((_, mut session)) = undo_close::ArchivedClose::read_archived_session(&ft.float.path, &mut |_| Some(w.clone()))
            {
                if let Some(win_id) = parked_win {
                    self.enter(win_id);
                }
                if let Some(tab_idx) = self.tabs.iter().position(|t| t.id == ft.tab_id) {
                    crate::archive::mark_archived(&mut session);
                    if let Some(id) = self.restore_archived_float_into_tab(tab_idx, &ft.float, &ft.in_front, &session) {
                        self.tabs[tab_idx].set_focused(id);
                        self.select_tab(tab_idx);
                        if let Some(g) = self.gpu.as_mut() {
                            g.scene.invalidate();
                        }
                        self.refresh_panes();
                        self.show_restored();
                        self.relayout();
                        self.redraw();
                        return;
                    }
                }
            }
        }
        let mut failed = None;
        let window = entry.window(&mut |path| match super::archive_ui::read_archive_window(path) {
            Ok(w) => Some(w),
            Err(e) => {
                failed = Some(format!("Could not restore {}: {e}", path.display()));
                None
            }
        });
        let Some(window) = window else {
            self.banners.set("arrangement", failed.unwrap_or_else(|| "Could not restore the closed session".to_string()));
            return self.redraw();
        };
        // Through the same gate Restore Archive uses (a downloaded file asks first).
        let first = entry.paths().first().map(|p| (*p).clone()).unwrap_or_default();
        self.open_arrangement_windows(&first, vec![window], "Restore Archive?");
    }
}

/// The closes still waiting for Undo that are in archive files already (written when they closed),
/// oldest first: a close made just before Quit would otherwise be lost while older ones survive.
fn live_archived(stack: &undo_close::Stack<Undone>, lookup: impl Fn(PaneId) -> Option<PathBuf>) -> Vec<undo_close::ArchivedClose> {
    stack.iter().filter_map(|u| archived_close_of(u, &lookup)).collect()
}

fn float_spec_with_metrics(f: &crate::floating::Float, area: Rect, metrics: crate::floating::Metrics) -> undo_close::FloatSpec {
    if let Some(pr) = &f.pending_restore {
        return undo_close::FloatSpec {
            pane: f.pane,
            frame: pr.frame,
            container: pr.container,
            saved_frame: pr.saved_frame,
            desired_grid: f.desired_grid,
            title_bar: f.title_bar,
        };
    }
    let local = Rect { x: 0.0, y: 0.0, w: area.w, h: area.h };
    let frame = f.rect(local, metrics);
    let saved_frame = f.maximized.map(|s| metrics.rect_in(local, s, false));
    undo_close::FloatSpec {
        pane: f.pane,
        frame,
        container: (area.w, area.h),
        saved_frame,
        desired_grid: f.desired_grid,
        title_bar: f.title_bar,
    }
}

fn fallback_float_spec_of(f: &crate::floating::Float, area: (f32, f32)) -> undo_close::FloatSpec {
    let metrics = crate::floating::Metrics { cell: (8.0, 16.0), chrome: (0.0, 0.0) };
    float_spec_with_metrics(f, Rect { x: 0.0, y: 0.0, w: area.0, h: area.1 }, metrics)
}

/// The archives of a close that just ran out of time: its tabs as they were, each pane with the
/// archive file written when it closed, when every pane has one.
fn archived_close_of(gone: &Undone, lookup: impl Fn(PaneId) -> Option<PathBuf>) -> Option<undo_close::ArchivedClose> {
    match gone {
        Undone::Session { pane: _, tab, float: Some(uf), .. } => {
            undo_close::ArchivedClose::of_float(*tab, uf.in_front.clone(), uf.spec.clone(), lookup)
        }
        Undone::Session { pane, .. } => undo_close::ArchivedClose::of(vec![(crate::layout::Tree::Leaf(pane.id), true)], lookup),
        Undone::Tab { tab, float_specs, .. } => {
            let area = tab.last_float_area.unwrap_or((800.0, 600.0));
            let floats = tab
                .floats
                .list
                .iter()
                .map(|f| float_specs.iter().find(|s| s.pane == f.pane).cloned().unwrap_or_else(|| fallback_float_spec_of(f, area)))
                .collect();
            undo_close::ArchivedClose::of_tabs(vec![(tab.layout.tree(), true, floats, tab.floats.hidden)], lookup)
        }
        Undone::Window { tabs, float_specs, .. } => {
            let specs = tabs
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let area = t.last_float_area.unwrap_or((800.0, 600.0));
                    let floats = t
                        .floats
                        .list
                        .iter()
                        .map(|f| float_specs.iter().find(|s| s.pane == f.pane).cloned().unwrap_or_else(|| fallback_float_spec_of(f, area)))
                        .collect();
                    (t.layout.tree(), i == 0, floats, t.floats.hidden)
                })
                .collect();
            undo_close::ArchivedClose::of_tabs(specs, lookup)
        }
    }
}

/// The closed tabs with only the panes the close held (a pane that is not undoable, such as
/// a loaded recording's, leaves its tab); a tab left with none does not come back.
fn keep_held(tabs: Vec<(Tab, usize)>, held: &[PaneId]) -> Vec<(Tab, usize)> {
    tabs.into_iter()
        .filter_map(|(mut t, i)| {
            t.floats.list.retain(|f| held.contains(&f.pane));
            match t.layout.tree().retain(&mut |id| held.contains(id)) {
                Some(tree) => t.layout = Layout::from_tree(tree),
                None if !t.floats.list.is_empty() => {
                    let promoted = t.floats.list.pop().expect("non-empty floats");
                    t.layout = Layout::new(promoted.pane);
                }
                None => return None,
            }
            let panes = t.layout.panes();
            if !t.has_pane(t.focused()) {
                t.set_focused(panes[0]);
            }
            t.zoomed = t.zoomed.filter(|z| panes.contains(z));
            Some((t, i))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stashed pane is still found (Send Signal must see a pane closed for Undo Close).
    #[test]
    fn stashed_panes_are_found() {
        let session = Undone::Session { pane: Pane::recording(1, 10, 4), tab: 0, window: None, float: None };
        let tab = Tab::new(0, Layout::from_tree(crate::layout::Tree::Leaf(2)), 2);
        let tabbed = Undone::Tab { tab: tab.clone(), panes: vec![Pane::recording(2, 10, 4), Pane::recording(3, 10, 4)], index: 0, window: None, float_specs: Vec::new() };
        let window = Undone::Window { tabs: vec![tab], panes: vec![Pane::recording(4, 10, 4)], float_specs: Vec::new() };
        let ids = |u: &Undone| u.panes().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!((ids(&session), ids(&tabbed), ids(&window)), (vec![1], vec![2, 3], vec![4]));
    }

    /// When a close's time runs out: a session, a tab with splits and a window with two tabs all
    /// keep their layout and the archive of each pane, and one pane without an archive makes the
    /// whole close unrecoverable.
    #[test]
    fn an_expired_close_keeps_its_layout_and_archives() {
        let archives = |id: PaneId| (id != 9).then(|| PathBuf::from(format!("/a/{id}.itermarchive")));
        let session = Undone::Session { pane: Pane::recording(1, 10, 4), tab: 0, window: None, float: None };
        let c = archived_close_of(&session, archives).expect("archived");
        assert_eq!((c.tabs.len(), c.paths().len()), (1, 1));
        let mut layout = Layout::new(2);
        layout.split(2, Axis::Row, 3);
        layout.split(3, Axis::Column, 4);
        let tab = Tab::new(0, layout, 2);
        let tabbed = Undone::Tab { tab: tab.clone(), panes: vec![Pane::recording(2, 10, 4), Pane::recording(3, 10, 4), Pane::recording(4, 10, 4)], index: 0, window: None, float_specs: Vec::new() };
        let c = archived_close_of(&tabbed, archives).expect("archived");
        assert_eq!((c.tabs.len(), c.paths().len()), (1, 3), "one tab, three panes, the splits kept: {c:?}");
        assert!(matches!(c.tabs[0].tree, crate::layout::Tree::Split { .. }));
        let window = Undone::Window { tabs: vec![tab, Tab::new(1, Layout::new(5), 5)], panes: vec![], float_specs: Vec::new() };
        let c = archived_close_of(&window, archives).expect("archived");
        assert_eq!((c.tabs.len(), c.paths().len()), (2, 4));
        assert!(c.tabs[0].selected && !c.tabs[1].selected);
        // One pane with no archive: gone for good. A window with no tabs is no close.
        let missing = Undone::Session { pane: Pane::recording(9, 10, 4), tab: 0, window: None, float: None };
        assert!(archived_close_of(&missing, archives).is_none());
        assert!(archived_close_of(&Undone::Window { tabs: Vec::new(), panes: vec![], float_specs: Vec::new() }, archives).is_none());
        // Wired: the entry is kept and saved when it expires, and undone through one window.
        let ui = include_str!("undo_ui.rs");
        let expire = &ui[ui.find("pub(super) fn expire_undo(").unwrap()..];
        let expire = &expire[..expire.find("\n    }\n").unwrap()];
        assert!(expire.contains("archived_close_of(") && expire.contains("undo_archived.push(") && expire.contains("mark_state_dirty()"));
        let undo = &ui[ui.find("fn undo_close_from_archives(").unwrap()..];
        let undo = &undo[..undo.find("\n    }\n").unwrap()];
        assert!(undo.contains("entry.window(") && undo.contains("open_arrangement_windows(") && undo.contains("mark_state_dirty()"), "{undo}");
    }

    /// A close made just before Quit is restorable after the relaunch: the live entry becomes an
    /// archived one, is saved with the windows, read back from the state file bytes, and comes back
    /// as one window with its layout. Without the promotion the state holds nothing of it.
    #[test]
    fn an_undo_entry_alive_at_quit_is_restorable_after_relaunch() {
        use crate::restore_state::{decode, encode, State};
        let archives = |id: PaneId| Some(PathBuf::from(if crate::platform::IS_WINDOWS { format!("C:\\a\\{id}.itermarchive") } else { format!("/a/{id}.itermarchive") }));
        let mut layout = Layout::new(2);
        layout.split(2, Axis::Row, 3);
        let mut stack = undo_close::Stack::default();
        let deadline = Instant::now() + Duration::from_secs(60);
        stack.push(Undone::Tab { tab: Tab::new(0, layout, 2), panes: vec![Pane::recording(2, 10, 4), Pane::recording(3, 10, 4)], index: 0, window: None, float_specs: Vec::new() }, deadline);
        stack.push(Undone::Session { pane: Pane::recording(7, 10, 4), tab: 0, window: None, float: None }, deadline);
        let mut kept: undo_close::Archived<undo_close::ArchivedClose> = Default::default();
        for close in live_archived(&stack, archives) {
            kept.push(close);
        }
        let bytes = encode(&State { host: None, windows: vec![], undo_archives: kept.to_values() }).unwrap();
        let mut after = undo_close::Archived::from_values(&decode(&bytes).unwrap().undo_archives);
        assert_eq!(after.len(), 2);
        let newest = after.pop().unwrap();
        assert_eq!(newest.paths(), vec![&archives(7).unwrap()], "the newest close first");
        let tab = after.pop().unwrap();
        assert_eq!(tab.paths().len(), 2, "the tab's two panes");
        assert!(matches!(tab.tabs[0].tree, crate::layout::Tree::Split { .. }), "with its split");
        // Wired before the save, and the empty state of a resident app is not the quit save.
        let quit = &include_str!("restore_ui.rs")[include_str!("restore_ui.rs").find("pub(super) fn save_state_for_quit(").unwrap()..];
        let quit = &quit[..quit.find("\n    }\n").unwrap()];
        assert!(quit.find("keep_live_undo_for_quit()").unwrap() < quit.find("self.save_state(true)").unwrap(), "{quit}");
    }

    #[test]
    fn undo_keeps_only_the_panes_it_holds() {
        // A loaded recording's pane is never undoable (`PS:3931`): the tab comes back
        // without it, and a tab of recordings only does not come back.
        let mut layout = Layout::new(1);
        layout.split(1, Axis::Row, 2);
        let mut mixed = Tab::new(7, layout, 2);
        mixed.zoomed = Some(2);
        let only = Tab::new(8, Layout::new(3), 3);
        let kept = keep_held(vec![(mixed, 0), (only, 1)], &[1]);
        assert_eq!(kept.len(), 1);
        let (t, i) = &kept[0];
        assert_eq!((t.id, *i), (7, 0));
        assert_eq!(t.layout.panes(), vec![1]);
        assert_eq!((t.focused(), t.zoomed), (1, None));

        // When only a float survives, it is promoted to be the tab's tiled pane.
        let mut with_float = Tab::new(9, Layout::new(10), 10);
        with_float.floats.push(crate::floating::Float::new(11, crate::floating::CellRect::new(20.0, 20.0, 20, 8)));
        let kept_float = keep_held(vec![(with_float, 0)], &[11]);
        assert_eq!(kept_float.len(), 1);
        assert_eq!(kept_float[0].0.layout.panes(), vec![11]);
        assert!(kept_float[0].0.floats.is_empty());
    }

    #[test]
    fn archived_float_preserves_real_geometry_without_shrinking() {
        use crate::floating::{CellRect, Float, Floats, Metrics, PendingRestore};
        let m = Metrics { cell: (12.0, 24.0), chrome: (4.0, 32.0) };
        let area = Rect { x: 20.0, y: 28.0, w: 1280.0, h: 900.0 };
        let container = (area.w, area.h);
        let archives = |id: PaneId| Some(PathBuf::from(if crate::platform::IS_WINDOWS { format!("C:\\a\\{id}.itermarchive") } else { format!("/a/{id}.itermarchive") }));

        // 1) Normal float with non-8x16 cells and non-zero chrome preserves exact size and origin.
        let orig = CellRect::new(50.0, 40.0, 40, 15);
        let mut f = Float::new(11, orig);
        let spec = float_spec_with_metrics(&f, area, m);
        assert_eq!(spec.frame, Rect { x: 50.0, y: 40.0, w: 484.0, h: 392.0 });
        assert_eq!(spec.container, container);
        let undone = Undone::Session {
            pane: Pane::recording(11, 40, 15),
            tab: 42,
            window: None,
            float: Some(UndoneFloat { float: f.clone(), in_front: vec![12], spec }),
        };
        let closed = archived_close_of(&undone, archives).expect("archived float");
        let ft = closed.float_target.as_ref().expect("target");
        let mut restored = Floats::default();
        let mut rf = Float::new(11, CellRect::new(ft.float.frame.x, ft.float.frame.y, 40, 15));
        rf.pending_restore = Some(PendingRestore { frame: ft.float.frame, container: ft.float.container, saved_frame: ft.float.saved_frame, grid: Some((40, 15)) });
        restored.push(rf);
        restored.relayout(container, container, |_| m);
        assert_eq!(restored.get(11).unwrap().frame, orig);

        // 2) Maximized float keeps exact pre-maximize frame (including chrome) without shrinking on unmaximize.
        let mut floats = Floats::default();
        f.pane = 22;
        floats.push(f);
        assert_eq!(floats.maximize_toggle(22, container, m), Some(true));
        let max_f = floats.get(22).unwrap().clone();
        let max_spec = float_spec_with_metrics(&max_f, area, m);
        assert_eq!(max_spec.saved_frame, Some(Rect { x: 50.0, y: 40.0, w: 484.0, h: 392.0 }));
        let undone_max = Undone::Session {
            pane: Pane::recording(22, 100, 30),
            tab: 42,
            window: None,
            float: Some(UndoneFloat { float: max_f, in_front: vec![], spec: max_spec }),
        };
        let closed_max = archived_close_of(&undone_max, archives).expect("archived maximized float");
        let ft_max = closed_max.float_target.as_ref().expect("target");
        let mut restored_max = Floats::default();
        let mut rf_max = Float::new(22, CellRect::new(0.0, 0.0, 100, 30));
        rf_max.pending_restore = Some(PendingRestore { frame: ft_max.float.frame, container: ft_max.float.container, saved_frame: ft_max.float.saved_frame, grid: Some((100, 30)) });
        restored_max.push(rf_max);
        restored_max.relayout(container, container, |_| m);
        assert_eq!(restored_max.maximize_toggle(22, container, m), Some(false));
        assert_eq!(restored_max.get(22).unwrap().frame, orig, "unmaximized grid must not shrink");

        // 3) Parked window lookup is wired into `undo_close_from_archives`.
        let ui = include_str!("undo_ui.rs");
        let undo = &ui[ui.find("fn undo_close_from_archives(").unwrap()..];
        let undo = &undo[..undo.find("\n    }\n").unwrap()];
        assert!(undo.contains("self.windows") && undo.contains(".parked()") && undo.contains("self.enter(win_id)"));
    }
}
