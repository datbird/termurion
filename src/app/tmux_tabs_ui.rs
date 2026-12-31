//! tmux windows as Termurion tabs: what the controller's actions do to panes, tabs, and
//! windows (iTerm2's TmuxWindowOpener and PTYSession's tmux window handlers).

use super::*;
use crate::tab_groups::TabGroup;
use crate::tmux_controller::{Action, PaneOpen};
use crate::tmux_layout::{self, Node};
use crate::tmux_windows::{Place, Window};

pub(super) const PLANE_BAR: &str = "tmux-22-plane";
/// The tab close question: "tmux-close-tab:GW:WINDOW" (window questions: tmux_persist).
const CLOSE_TAB: &str = "tmux-close-tab:";
/// Pause bars: "tmux-paused:GW:PANE:1" (1: tmux paused it) and "tmux-pause-warn:GW:PANE".
const PAUSED: &str = "tmux-paused:";
const PAUSE_WARN: &str = "tmux-pause-warn:";
/// The paste buffer offer (iTerm2's NoSyncOfferToSyncTmuxClipboard) and the key that says
/// it was answered (iTerm2 checks whether TmuxSyncClipboard exists at all).
const PASTE_OFFER: &str = "NoSyncOfferToSyncTmuxClipboard";
const PASTE_ANSWERED: &str = "NoSyncTmuxSyncClipboardAnswered";
/// "Fix corrupted tab colors?" (iTerm2's permanently silenceable NoSyncResetRedTmuxTabs).
const RED_TABS: &str = "NoSyncResetRedTmuxTabs";
/// "tmux-double:GW:OTHER": this gateway attached to a session OTHER already shows.
const DOUBLE: &str = "tmux-double:";

impl App {
    /// Applies the controller's actions for the gateway `gw`. False when tmux mode ended.
    pub(super) fn tmux_actions(&mut self, gw: PaneId, actions: Vec<Action>, event_loop: &ActiveEventLoop) -> bool {
        // Output and status lines change no pane or tab: no relayout for them.
        let changes = actions.iter().any(|a| !matches!(a, Action::Output(..) | Action::StatusLine { .. } | Action::NewWindowReply { .. } | Action::NewFloatingPaneReply { .. } | Action::Abandoned(..) | Action::PanePid { .. } | Action::Refused(_) | Action::WorkgroupsDerived(_) | Action::WorkgroupMemberPaneCreated { .. } | Action::OpenParked { .. } | Action::RelayoutParked { .. } | Action::PaneExists { .. }));
        let has_relayout = actions.iter().any(|a| matches!(a, Action::Relayout { .. }));
        for a in actions {
            match a {
                Action::Open { window, node, floats, visible_floats, panes, place, background, initial } => {
                    self.tmux_open(gw, window, node, floats, visible_floats, panes, place, background, initial);
                }
                Action::NewWindowReply { tag, window } => self.api_tmux_new_window_reply(gw, tag, window),
                Action::NewFloatingPaneReply { tag, pane } => self.api_tmux_new_floating_pane_reply(gw, tag, pane),
                Action::PaneBorderChanged { pane, borderless, .. } => {
                    if let Some(id) = self.tmux.get(&gw).and_then(|t| t.panes.get(&pane)).map(|(id, _)| *id) {
                        self.with_tab_of(id, |t| {
                            if let Some(f) = t.floats.get_mut(id) {
                                f.title_bar = !borderless;
                            }
                        });
                        if let Some(g) = self.gpu.as_mut() {
                            g.scene.invalidate();
                        }
                    }
                }
                Action::WorkgroupsDerived(derivation) => {
                    self.adopt_tmux_workgroups(gw, derivation);
                }
                Action::OpenParked { window, panes } => {
                    for p in panes {
                        let (id, _) = self.tmux_open_or_adopt_pane(gw, window, &p);
                        if let Some(pane) = self.panes.get_mut(&id) {
                            pane.tmux_buried = true;
                        }
                    }
                }
                Action::RelayoutParked { window: _, pane_windows, sizes } => {
                    if let Some(t) = self.tmux.get_mut(&gw) {
                        for (tpane, w) in pane_windows {
                            if let Some(entry) = t.panes.get_mut(&tpane) {
                                entry.1 = w;
                            }
                        }
                    }
                    for (tpane, w, h) in sizes {
                        if let Some(id) = self.tmux.get(&gw).and_then(|t| t.panes.get(&tpane)).map(|(id, _)| *id)
                            && let Some(pane) = self.panes.get_mut(&id)
                        {
                            pane.set_tmux_size(w.clamp(1, u16::MAX as u32) as u16, h.clamp(1, u16::MAX as u32) as u16);
                        }
                    }
                }
                Action::PaneExists { pane, exists } => {
                    if !exists
                        && let Some(id) = self.tmux.get(&gw).and_then(|t| t.panes.get(&pane)).map(|(id, _)| *id)
                        && self.panes.get(&id).is_some_and(|p| p.tmux_buried)
                    {
                        self.tmux_forget(gw, &[id]);
                        self.close_pane(id, event_loop);
                    }
                }
                Action::WorkgroupMemberPaneCreated { instance_id, config_id, pane } => {
                    self.spawn_pending_tmux_children(gw, &instance_id, &config_id, pane);
                    if let Some(t) = self.tmux.get_mut(&gw) {
                        if !t.panes.contains_key(&pane) {
                            t.wg_pending_adopt_panes.insert(pane);
                        }
                        t.ctl.refresh_workgroups(&mut t.gw);
                    }
                    self.tmux_flush(gw);
                }
                // %paste-buffer-changed: mirrored with TmuxSyncClipboard, else offered once.
                Action::PasteBuffer(name) => {
                    if self.globals.bool("TmuxSyncClipboard") {
                        if let Some(t) = self.tmux.get_mut(&gw) {
                            t.ctl.fetch_buffer(&name, &mut t.gw);
                        }
                        self.tmux_flush(gw);
                    } else if crate::tmux_clients::offer_paste_sync(false, self.globals.bool(PASTE_ANSWERED), false) {
                        // In the current window's current session, tmux or not (iTerm2's).
                        if let Some(id) = self.focused_id() {
                            self.ask(id, PASTE_OFFER, "The tmux paste buffer was updated. Would you like to mirror it to the local clipboard from now on?", &["Always", "Never"], false);
                        }
                    }
                }
                Action::RedTabColors => {
                    if !self.globals.bool(RED_TABS) {
                        self.ask(gw, &format!("{RED_TABS}:{gw}"), "Fix corrupted tab colors? While attaching to tmux, some tabs were found whose color is pure red. This may be due to a bug in early versions of iTerm2 3.6.x. Would you like to reset those tabs' colors?", &["Reset", "Keep Red"], true);
                    }
                }
                Action::Clipboard(text) => {
                    if let Some(cb) = &mut self.clipboard
                        && let Err(e) = cb.set_text(text) {
                            self.banners.set("clipboard", format!("Copy failed: {e}"));
                        }
                }
                // A local server's pane process: the job watcher reads its tree.
                Action::PanePid { pane, pid } => {
                    let gw_local = self.tmux.get(&gw).is_some_and(|t| t.ctl.server_local);
                    let Some(id) = self.tmux.get(&gw).and_then(|t| t.panes.get(&pane)).map(|(id, _)| *id) else { continue };
                    if record_tmux_pane_pid(gw_local, self.panes.get(&id), id, pid, &mut self.tmux_pids, &self.jobs)
                        && self.focused_id() == Some(id)
                        && self.belt.visible
                        && self.tool_area(crate::toolbelt::ToolId::Jobs).is_some()
                    {
                        self.jobs_want(true);
                        self.tools_changed();
                        self.redraw();
                    }
                }
                Action::PaneInfo { pane, what, value } => {
                    let Some(id) = self.tmux.get(&gw).and_then(|t| t.panes.get(&pane)).map(|(id, _)| *id) else { continue };
                    if let Some(io) = self.panes.get(&id).and_then(|p| p.tmux_io()) {
                        let mut info = io.info.borrow_mut();
                        info.store(what, value);
                    }
                    self.redraw();
                }
                // tmux's set-titles string names the tab (iTerm2's tmuxWindowTitle override).
                Action::WindowTitle(window, value) => {
                    if let Some(t) = self.tmux.get_mut(&gw) {
                        t.window_titles.insert(window, value.clone());
                    }
                    let title = self.tmux_title(&value);
                    if let Some(first) = self.tmux_window_panes(gw, window).first().copied() {
                        self.with_tab_of(first, |t| t.title = Some(title));
                        super::tab::note_changed(first);
                    }
                }
                // AutoHideTmuxClientSession: once the attach's windows have opened (they may
                // still wait to become windows), the gateway is buried.
                Action::InitialWindowsOpened => {
                    if let Some(t) = self.tmux.get_mut(&gw) {
                        t.collapsed_armed = true;
                        t.bury_pending = self.globals.bool("AutoHideTmuxClientSession") && !t.auto_buried;
                    }
                    self.tmux_settle_restored_groups(gw);
                }
                Action::Relayout { window, node, floats, visible_floats, added, removed, kept, zoomed, zoom } => {
                    self.tmux_relayout(gw, window, node, floats, visible_floats, added, removed, kept, zoomed, zoom, event_loop);
                }
                // Closed while still opening: a waiting CreateWindow gets no tab ("0").
                Action::Abandoned(window) => self.api_tmux_window_opened(gw, window, None),
                Action::Close(window) => {
                    // Closed before it opened: a waiting CreateWindow gets no tab ("0").
                    self.api_tmux_window_opened(gw, window, None);
                    if let Some(t) = self.tmux.get_mut(&gw) {
                        t.window_titles.remove(&window);
                        t.window_names.remove(&window);
                        t.tab_overrides.remove(&window);
                    }
                    let ids = self.tmux_window_panes(gw, window);
                    // Its tab may still wait to become a window (opened in this same batch).
                    self.api_tmux_tabs_closed(gw, &ids);
                    self.tmux_forget(gw, &ids);
                    for id in ids {
                        self.close_pane(id, event_loop);
                    }
                }
                Action::Rename(window, name) => {
                    if let Some(t) = self.tmux.get_mut(&gw) {
                        t.window_names.insert(window, name.clone());
                    }
                    // A set-titles string names the tab instead.
                    if self.tmux.get(&gw).is_some_and(|t| t.window_titles.contains_key(&window)) {
                        continue;
                    }
                    let title = self.tmux_title(&name);
                    if let Some(first) = self.tmux_window_panes(gw, window).first().copied() {
                        self.with_tab_of(first, |t| t.title = Some(title));
                        super::tab::note_changed(first);
                    }
                }
                Action::CloseAll => {
                    let ids: Vec<PaneId> = self.tmux.get(&gw).map(|t| t.panes.values().map(|(id, _)| *id).collect()).unwrap_or_default();
                    self.tmux_forget(gw, &ids);
                    for id in ids {
                        self.close_pane(id, event_loop);
                    }
                }
                // A refusal is about one action: it shows for a moment and goes (a banner stayed).
                Action::Refused(text) => self.show_toast(&text),
                Action::Notify(title, text) => {
                    let _ = self.show_notification(title, text, self.globals.bool("SilentUserNotifications"));
                }
                Action::Abort(msg) => {
                    self.tmux_abort(gw, "tmux Reported a Problem", &msg);
                    return false;
                }
                Action::Output(pane, data) => {
                    let Some(id) = self.tmux.get(&gw).and_then(|t| t.panes.get(&pane)).map(|(id, _)| *id) else { continue };
                    let Some(p) = self.panes.get_mut(&id) else { continue };
                    let (title, vars) = {
                        let own = p.own();
                        (own.title().map(str::to_string), own.shell().vars.clone())
                    };
                    let osc4 = self.tmux.get(&gw).is_some_and(|t| t.ctl.answers_osc4());
                    let Some(p) = self.panes.get_mut(&id) else { continue };
                    let ssh = p.tmux_output(&data, osc4);
                    self.api_output(&[id]);
                    // `ssh_pump` ran before this pass pumped the pane; its conductor waits.
                    if ssh {
                        self.ssh_pump_pane(id);
                        self.ssh_jobs_changed(&[id]);
                    }
                    let Some(p) = self.panes.get_mut(&id) else { continue };
                    let (title_changed, now_vars) = {
                        let own = p.own();
                        (own.title().map(str::to_string) != title, (own.shell().vars != vars).then(|| own.shell().vars.iter().map(|(k, v)| (format!("user.{k}"), v.clone())).collect()))
                    };
                    let Some(t) = self.tmux.get_mut(&gw) else { continue };
                    // OSC 0, 1, or 2: the title and job are asked for again (before tmux 3.2).
                    if title_changed {
                        t.ctl.pane_event(pane, crate::tmux_controller::PaneEvent::Title, &mut t.gw);
                    }
                    // SetUserVar: the pane's variables go to @uservars.
                    if let Some(vars) = now_vars {
                        t.ctl.sync_user_vars(pane, &vars, &mut t.gw);
                    }
                    self.tmux_flush(gw);
                }
                Action::SelectPane(window, pane) => {
                    let Some(id) = self.tmux.get(&gw).and_then(|t| t.panes.get(&pane)).map(|(id, _)| *id) else { continue };
                    // tmux's own change: no select-pane goes back.
                    if let Some(t) = self.tmux.get_mut(&gw) {
                        t.selected = Some(pane);
                    }
                    let _ = window;
                    self.with_tab_of(id, |t| t.set_focused(id));
                }
                // iTerm2's didAttachWithHiddenWindows:tooManyWindows:.
                Action::Attached { too_many, hidden } => {
                    if too_many || (hidden && self.globals.bool("OpenTmuxDashboardIfHiddenWindows")) {
                        self.open_tmux_dashboard_on(event_loop, Some(gw));
                    }
                }
                Action::SessionGuid(guid) => {
                    let other = self.tmux.iter().find(|(g, t)| **g != gw && t.ctl.session_guid.as_deref() == Some(guid.as_str())).map(|(g, _)| *g);
                    if let Some(other) = other {
                        let (heading, text, buttons) = crate::tmux_persist::attach_warning(true);
                        self.ask(gw, &format!("{DOUBLE}{gw}:{other}"), &format!("{heading}: {text}"), &buttons, true);
                    }
                }
                Action::Paused { pane, by_tmux } => {
                    let Some(id) = self.tmux.get(&gw).and_then(|t| t.panes.get(&pane)).map(|(id, _)| *id) else { continue };
                    self.drop_bar(id, &format!("{PAUSE_WARN}{gw}:{pane}"));
                    self.ask(id, &format!("{PAUSED}{gw}:{pane}:{}", u8::from(by_tmux)), crate::tmux_pause::paused_text(by_tmux), &["Unpause", "Settings"], true);
                }
                Action::Unpaused(panes) => {
                    for p in panes {
                        let Some(id) = self.tmux.get(&gw).and_then(|t| t.panes.get(&p.pane)).map(|(id, _)| *id) else { continue };
                        self.drop_bar(id, &format!("{PAUSED}{gw}:{}:1", p.pane));
                        self.drop_bar(id, &format!("{PAUSED}{gw}:{}:0", p.pane));
                        // iTerm2's unpauseTmux dismisses the warning too (one announcement id).
                        self.drop_bar(id, &format!("{PAUSE_WARN}{gw}:{}", p.pane));
                        if let Some(pane) = self.panes.get_mut(&id) {
                            // iTerm2's resetForTmuxUnpause and clearScrollbackBuffer, then the captures.
                            pane.own_mut().feed_tmux_restore(b"\x1bc\x1b[3J");
                            let size = pane.tmux_size().unwrap_or((p.w as u16, p.h as u16));
                            pane.tmux_restore(&p);
                            // The screen filter starts over and converts the pending bytes too.
                            let pending = match pane.screen_filter.as_mut() {
                                Some(f) => {
                                    f.reset();
                                    f.feed(&p.pending)
                                }
                                None => p.pending.clone(),
                            };
                            pane.feed_output(&pending);
                            pane.tmux_fit(&p, (size.0.into(), size.1.into()));
                        }
                    }
                }
                Action::PauseWarning(pane, bar) => {
                    let Some(id) = self.tmux.get(&gw).and_then(|t| t.panes.get(&pane)).map(|(id, _)| *id) else { continue };
                    let bid = format!("{PAUSE_WARN}{gw}:{pane}");
                    match bar {
                        crate::tmux_pause::Bar::Show(text) => {
                            self.ask(id, &bid, &text, &["Pause Settings"], true);
                        }
                        crate::tmux_pause::Bar::Dismiss => self.drop_bar(id, &bid),
                    }
                }
                // The tmux status bar's text: the bar shows it (iTerm2's tmuxStatusLeft and
                // tmuxStatusRight session variables).
                Action::StatusLine { window, side, value } => {
                    let line = self.tmux_status.entry((gw, window)).or_default();
                    let slot = match side {
                        crate::tmux_controller::Side::Left => &mut line.0,
                        crate::tmux_controller::Side::Right => &mut line.1,
                    };
                    if *slot != value {
                        *slot = value;
                        self.redraw_all();
                    }
                }
                // Its window may still wait to open: shown once it has.
                Action::SelectTabQuietly(window) => {
                    if let Some(t) = self.tmux.get_mut(&gw) {
                        t.show_after_attach = Some(PendingShow::new(window));
                    }
                }
                // tmux has moved on since the attach: that is the window to show.
                Action::SelectWindow(window) => {
                    if let Some(t) = self.tmux.get_mut(&gw) {
                        t.show_after_attach = None;
                    }
                    self.tmux_show_window(gw, window, None);
                }
            }
        }
        self.tmux_forget_pids();
        if changes {
            self.tmux_settle_restored_groups(gw);
            self.relayout_from(has_relayout.then_some(gw));
            self.tmux_save_affinities(gw);
            self.tmux_watch_status(gw);
        }
        true
    }

    /// The person chose something: what an attach has still to show is not shown over it.
    pub(super) fn tmux_drop_pending_shows(&mut self) {
        for t in self.tmux.values_mut() {
            if let Some(s) = t.show_after_attach.as_mut() {
                s.choose();
            }
        }
    }

    /// Selects the tab of tmux's current window after an attach, or waits (`PendingShow`).
    /// `opened`: the focused panes of the windows that just opened with the keyboard.
    pub(super) fn tmux_show_after_attach(&mut self, opened: &[PaneId]) {
        let opened: Vec<(Option<PaneId>, PaneId)> = opened.iter().map(|id| (self.panes.get(id).and_then(|p| p.tmux_io()).map(|io| io.gateway), *id)).collect();
        let keyboard = self.keyboard_pane();
        let now = Instant::now();
        let mut show = Vec::new();
        for (gw, t) in self.tmux.iter_mut() {
            let Some(s) = t.show_after_attach.as_mut() else { continue };
            s.opened(*gw, &opened, now);
            match s.step(keyboard, now) {
                ShowStep::Wait => continue,
                ShowStep::Show { raise } => show.push((*gw, s.window, raise)),
                ShowStep::Drop => {}
            }
            t.show_after_attach = None;
        }
        for (gw, window, raise) in show {
            self.tmux_show_window(gw, window, keyboard.filter(|_| raise));
        }
    }

    /// Selects the tab of a window that is current in tmux, telling tmux nothing. `raise_from`:
    /// the pane with the keyboard, when the window may take it over (after an attach).
    fn tmux_show_window(&mut self, gw: PaneId, window: u32, raise_from: Option<PaneId>) {
        let Some(first) = self.tmux_window_panes(gw, window).first().copied() else { return };
        if !self.enter_pane_window(first) {
            return;
        }
        // The person may be working in another tmux session's tab here: keys would go to that
        // session, maybe on another host.
        let selected = self.tabs.get(self.active).and_then(|t| self.tmux_of(t.focused())).map(|(g, _, _)| g);
        if !crate::tmux_windows::select_follows_tmux(selected, gw) {
            return;
        }
        let Some(i) = self.tabs.iter().position(|t| t.has_pane(first)) else { return };
        // Asked before the tab changes: the pane with the keyboard may be in this window.
        let there = raise_from.is_some_and(|k| self.tabs.iter().any(|t| t.has_pane(k)));
        let keyboard = raise_from.and_then(|k| self.tmux_of(k)).map(|(g, _, _)| g);
        self.select_tab(i);
        if raises(keyboard, gw, self.globals.bool("FocusFollowsMouse"), there) && let Some(h) = self.view() {
            // Not winit's focus_window: on Windows it presses Alt, which opens the menu bar and
            // eats the next keys.
            crate::platform::window::set_foreground(h);
            // Until the keyboard has moved, the focus tick must not select the window it leaves.
            let left = raise_from.and_then(|id| self.panes.get(&id)).and_then(|p| p.tmux_io()).map(|io| io.pane);
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.selected = left;
                t.shown = left.and_then(|p| t.panes.get(&p)).map(|(_, w)| *w);
            }
        }
        // In the window with the keyboard the focus tick must not send this back. Another window
        // says it when it takes the keyboard, as iTerm2's does on becoming key.
        if self.focused {
            let pane = self.focused_id().and_then(|id| self.panes.get(&id)).and_then(|p| p.tmux_io()).map(|io| io.pane);
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.selected = pane;
                t.shown = Some(window);
            }
        }
    }

    /// The tmux status bar (`PTYSession.m:10077-10091`, `PTYSession.m:6272`): each tmux
    /// window with a pane whose profile has "Status bar enabled" has its status lines
    /// watched, and no other. A window that closed, a pane that moved to another window,
    /// or a profile turned off stops them; its text goes.
    pub(super) fn tmux_watch_status(&mut self, gw: PaneId) {
        let Some(t) = self.tmux.get(&gw) else { return };
        let want: std::collections::BTreeSet<u32> = t.panes.values().filter(|(id, _)| self.shows_status_bar(*id)).map(|(_, w)| *w).collect();
        let have = t.ctl.status_windows();
        let Some(t) = self.tmux.get_mut(&gw) else { return };
        for w in have.difference(&want) {
            t.ctl.watch_status(*w, false, &mut t.gw);
        }
        for w in want.difference(&have) {
            t.ctl.watch_status(*w, true, &mut t.gw);
        }
        let watched = t.ctl.status_windows();
        self.tmux_status.retain(|(g, w), _| *g != gw || watched.contains(w));
        self.tmux_flush(gw);
    }

    /// `tmux_watch_status` for every gateway; the text of a gateway that ended goes.
    pub(super) fn tmux_watch_status_all(&mut self) {
        let gws: Vec<PaneId> = self.tmux.keys().copied().collect();
        for gw in gws {
            self.tmux_watch_status(gw);
        }
        let tmux = &self.tmux;
        self.tmux_status.retain(|(g, _), _| tmux.contains_key(g));
    }

    /// Saves which tmux windows share each Termurion window (iTerm2's saveAffinities), and
    /// the windows' state: size, origin, tab titles, and buried tabs.
    pub(super) fn tmux_save_affinities(&mut self, gw: PaneId) {
        let mut groups = Vec::new();
        let mut states = Vec::new();
        let mut geometry = Vec::new();
        let overrides = self.tmux.get(&gw).map(|t| t.tab_overrides.clone()).unwrap_or_default();
        let mut add = |app: &App, key: u64, tabs: &[Tab], gpu: Option<&Gpu>| {
            let windows: Vec<u32> = tabs.iter().filter_map(|t| app.tmux_of(t.focused())).filter(|(g, _, _)| *g == gw).map(|(_, _, w)| w).collect();
            // A minimized window keeps the place and size it had before.
            let (origin, size) = gpu.and_then(|g| window_geometry(&g.window)).or_else(|| app.tmux_last_geometry.get(&key).copied()).unwrap_or(((0, 0), None));
            geometry.push((key, (origin, size)));
            let tab_titles = windows.iter().filter_map(|w| Some((*w, overrides.get(w)?.clone()))).collect();
            states.push(crate::tmux_controller::GroupState { terminal: format!("pty-{key}"), windows: windows.clone(), origin, size, tab_titles });
            groups.push(crate::tmux_persist::Group { windows, terminal: format!("pty-{key}"), full_screen: false });
        };
        if let Some(k) = self.windows.current() {
            add(self, k, &self.tabs, self.gpu.as_ref());
        }
        for (k, slot) in self.windows.parked() {
            add(self, *k, &slot.tabs, slot.gpu.as_ref());
        }
        self.tmux_last_geometry.extend(geometry);
        if let Some(t) = self.tmux.get_mut(&gw) {
            t.ctl.save_affinities(&groups, &mut t.gw);
            t.ctl.save_window_state(&states, &mut t.gw);
        }
        self.tmux_save_groups(gw);
    }

    /// The tab groups of `gw`'s tabs go to `@tab_groups` (iTerm2's saveTabGroups: also with every
    /// save of the windows' state). Only this session's tabs count: window ids repeat across sessions.
    pub(super) fn tmux_save_groups(&mut self, gw: PaneId) {
        let mut live = Vec::new();
        let mut add = |app: &App, tabs: &[Tab]| {
            for t in tabs {
                let Some((g, _, window)) = app.tmux_of(t.focused()) else { continue };
                if g == gw {
                    live.push(crate::tmux_controller::LiveTab {
                        window,
                        group: t.group.as_ref().filter(|g| !g.id.is_empty()).map(group_member),
                        parent: t.group.as_ref().filter(|g| !g.id.is_empty()).and_then(|g| g.parent.as_ref()).map(parent_member),
                    });
                }
            }
        };
        add(self, &self.tabs);
        for (_, slot) in self.windows.parked() {
            add(self, &slot.tabs);
        }
        if let Some(t) = self.tmux.get_mut(&gw) {
            t.ctl.save_tab_groups(&live, &mut t.gw);
        }
        self.tmux_flush(gw);
    }

    /// Whether a tab group (direct or parent) with this id already lives in another Termurion window.
    fn group_lives_elsewhere(&self, id: &str) -> bool {
        self.windows.parked().any(|(_, slot)| slot.tabs.iter().any(|t| t.group.as_ref().is_some_and(|g| g.is_in(id))))
    }

    /// A tab group changed (its members, name, color or collapsed state): each session's copy follows.
    pub(super) fn tmux_groups_changed(&mut self) {
        if self.tmux.is_empty() {
            return;
        }
        for gw in self.tmux_gateways() {
            self.tmux_save_groups(gw);
        }
    }

    /// Groups saved as collapsed stay collapsed once `gw`'s attach has put its tabs in: a group
    /// holding the selected tab collapses by moving the selection out (when it is not the whole
    /// window, which cannot collapse).
    pub(super) fn tmux_settle_restored_groups(&mut self, gw: PaneId) {
        let pending: Vec<String> = {
            let Some(t) = self.tmux.get(&gw).filter(|t| t.collapsed_armed) else {
                return;
            };
            t.collapsed.iter().filter(|id| !self.members(id).is_empty()).cloned().collect()
        };
        if let Some(t) = self.tmux.get_mut(&gw) {
            for id in &pending {
                t.collapsed.remove(id);
            }
        }
        for id in pending {
            if self.members(&id).first().and_then(|i| self.tabs[*i].group.as_ref()).is_some_and(|g| !g.is_collapsed(&id)) {
                self.collapse_group(&id);
            }
        }
    }

    /// Every gateway's window state (a window moved, resized, or went full screen).
    pub(super) fn tmux_save_all_windows(&mut self) {
        for gw in self.tmux_gateways() {
            self.tmux_save_affinities(gw);
        }
    }

    /// Each tmux pane's tab color (a program's or the saved one, else the profile's) goes
    /// to `@tab_colors` (iTerm2 writes it whenever a profile is applied).
    pub(super) fn tmux_save_tab_colors(&mut self) {
        let dark = self.dark();
        let mut by_gw: HashMap<PaneId, Vec<(u32, Option<(u8, u8, u8)>)>> = HashMap::new();
        for (id, p) in &self.panes {
            let Some(io) = p.tmux_io() else { continue };
            let c = self.tab_colors.get(id).copied().or_else(|| self.store.get(&p.profile).and_then(|pr| pr.tab_color(dark)));
            by_gw.entry(io.gateway).or_default().push((io.pane, c.map(|c| (c.r, c.g, c.b))));
        }
        for (gw, colors) in by_gw {
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.ctl.save_tab_colors(&colors, &mut t.gw);
            }
            self.tmux_flush(gw);
        }
    }

    /// Move Session to Window or to Tab on a tmux pane: tmux's break-pane moves it, and the
    /// new tmux window opens in a new Termurion window or beside its old one. True when it was
    /// a tmux pane (of a tab with other panes).
    /// A new window opens at `at` when given (a title bar drop, P20), else a little right of and
    /// below this one. `beside`: the tmux window of the destination Termurion window the tab goes
    /// next to (a drop on another window's tab bar, `PseudoTerminal.m:8651-8659`); None keeps
    /// the pane's own window.
    pub(super) fn tmux_break(&mut self, pane: PaneId, to_tab: bool, at: Option<(i32, i32)>, beside: Option<u32>) -> bool {
        let Some((gw, p, window)) = self.tmux_of(pane) else { return false };
        if self.tabs.iter().find(|t| t.has_pane(pane)).is_none_or(|t| t.pane_count() < 2) {
            return false;
        }
        // A new window opens a little right of and below this one (iTerm2's +10, -10).
        let point = (!to_tab).then(|| at.or_else(|| self.gpu.as_ref().and_then(|g| window_geometry(&g.window)).map(|g| g.0).map(|(x, y)| (x + 10, y + 10)))).flatten();
        if let Some(t) = self.tmux.get_mut(&gw) {
            t.ctl.break_pane(p, to_tab.then_some(beside.unwrap_or(window)), point, &mut t.gw);
        }
        self.tmux_flush(gw);
        true
    }

    /// A tmux window that opened in a new Termurion window takes its saved size and place.
    pub(super) fn tmux_apply_geometry(&mut self) {
        let Some(tab) = self.tabs.iter().map(|t| t.id).find(|id| self.tmux_geometry.contains_key(id)) else { return };
        let Some((origin, size)) = self.tmux_geometry.remove(&tab) else { return };
        let Some(g) = self.gpu.as_ref() else { return };
        let w = &g.window;
        if let Some(crate::tmux_persist::WinSize::Size(x, y)) = size {
            // The saved size is the outer frame; the window takes an inner size.
            let scale = w.scale_factor();
            let (outer, inner) = (w.outer_size(), w.inner_size());
            let (dw, dh) = (outer.width.saturating_sub(inner.width) as f64 / scale, outer.height.saturating_sub(inner.height) as f64 / scale);
            let _ = crate::platform::caption::request_inner_size(w, winit::dpi::LogicalSize::new((x as f64 - dw).max(100.0), (y as f64 - dh).max(100.0)));
        }
        // A hotkey window's place is its profile's, not where tmux last had a window.
        if let Some(p) = origin.filter(|_| crate::tmux_windows::should_apply_saved_origin(self.hotkey.is_some())) {
            let monitors: Vec<(i32, i32, i32, i32)> = w.available_monitors().map(|m| (m.position().x, m.position().y, m.size().width as i32, m.size().height as i32)).collect();
            let outer = w.outer_size();
            let (x, y) = crate::tmux_persist::visible_origin(p, (outer.width as i32, outer.height as i32), &monitors);
            w.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
        }
        if size == Some(crate::tmux_persist::WinSize::FullScreen) {
            if !crate::platform::window::is_full_screen(&w) {
                self.win_transparency.before_fullscreen_toggle(false, self.globals.bool(crate::transparency::DISABLE_FULLSCREEN_KEY));
            }
            crate::platform::window::set_full_screen(&w, true, self.full_screen_native(self.win_style), None);
            // A full screen window has no border.
            self.apply_border();
        }
    }

    /// Close Tab on a tmux tab: iTerm2's question (the window question when it is the
    /// session's only tab here; only the tab closes). True when the question took over.
    pub(super) fn tmux_close_tab(&mut self, index: usize) -> bool {
        let Some(focused) = self.tabs.get(index).map(|t| t.focused()) else { return false };
        let Some((gw, _, window)) = self.tmux_of(focused) else { return false };
        let same = self.tabs.iter().filter(|t| self.tmux_of(t.focused()).is_some_and(|(g, _, _)| g == gw)).count();
        if same > 1 {
            self.ask_tmux_close(tmux_close_tab_ask(focused, gw, window));
            return true;
        }
        self.tmux_close_window_question(focused, Some(gw), false)
    }

    /// iTerm2's four-way question for the tmux tabs of `gw` (every session when None) in
    /// this window; `whole`: the window closes after the answer.
    fn tmux_close_window_question(&mut self, anchor: PaneId, gw: Option<PaneId>, whole: bool) -> bool {
        let n: usize = self.tmux_scope(gw).iter().map(|(_, ws)| ws.len()).sum();
        let Some(ask) = tmux_close_window_ask(anchor, gw.unwrap_or(0), whole, n) else { return false };
        self.ask_tmux_close(ask);
        true
    }

    /// Asks a tmux close question once: iTerm2's is modal, so another click on the same tab's
    /// close button (or Close Tab again) while it waits does nothing.
    fn ask_tmux_close(&mut self, ask: super::scripts_alerts::Ask) {
        if !self.alert_waits(|then| *then == ask.then) {
            self.ask_scripts(ask);
        }
    }

    /// A tmux close question answered with button `index` (`Then::TmuxClose`), in the window of
    /// `anchor` (gone with it: nothing happens). Its tmux work finishes on the loop's next pass.
    pub(super) fn tmux_close_answered(&mut self, anchor: PaneId, id: &str, index: usize) {
        if !self.enter_pane_window(anchor) {
            return;
        }
        if let Some(rest) = id.strip_prefix(CLOSE_TAB) {
            let mut it = rest.split(':').map(|s| s.parse::<u64>().ok());
            if let (Some(Some(gw)), Some(Some(w))) = (it.next(), it.next()) {
                let (_, buttons) = crate::tmux_persist::close_tab_question();
                if let Some(b) = buttons.get(index) {
                    self.tmux_close_answer(&[(gw, vec![w as u32])], b, false);
                }
            }
        } else if let Some((gw, whole)) = crate::tmux_persist::parse_close_win(id) {
            let scope = self.tmux_scope((gw != 0).then_some(gw));
            let n: usize = scope.iter().map(|(_, ws)| ws.len()).sum();
            if let Some(b) = crate::tmux_persist::close_window_question(n.max(1)).and_then(|(_, buttons)| buttons.get(index).copied()) {
                self.tmux_close_answer(&scope, b, whole);
            }
        }
    }

    /// Close Window with tmux tabs, after Termurion's own confirmation: the question first.
    /// True when it took over the close.
    pub(super) fn tmux_close_window(&mut self) -> bool {
        let Some(anchor) = self.tabs.iter().find(|t| self.tmux_of(t.focused()).is_some()).map(|t| t.focused()) else { return false };
        self.tmux_close_window_question(anchor, None, true)
    }

    /// Whether a session Termurion runs itself may join the current tab as a split pane: not a tmux tab.
    pub(super) fn native_split_allowed(&self) -> bool {
        let tmux_tab = self.tabs.get(self.active).is_some_and(|t| t.any_pane(&|p| self.tmux_of(p).is_some()) || t.is_tmux_tab());
        crate::tmux_windows::native_split_allowed(tmux_tab)
    }

    /// The tmux windows in this Termurion window, by session (`gw`, or every session).
    fn tmux_scope(&self, gw: Option<PaneId>) -> Vec<(PaneId, Vec<u32>)> {
        scope_by_session(self.tabs.iter().filter_map(|t| self.tmux_of(t.focused())).map(|(g, _, w)| (g, w)), gw)
    }

    /// Hide, Kill, or Detach tmux Session for each session's windows; `whole` closes this
    /// window afterwards (iTerm2 closes the window without waiting for tmux).
    fn tmux_close_answer(&mut self, scope: &[(PaneId, Vec<u32>)], answer: &str, whole: bool) {
        if !matches!(answer, "Hide" | "Kill" | "Detach tmux Session") {
            return;
        }
        for (i, (gw, windows)) in scope.iter().enumerate() {
            let mut actions = Vec::new();
            for w in windows {
                let Some(t) = self.tmux.get_mut(gw) else { break };
                match answer {
                    "Hide" => {
                        let (gwid, win) = (*gw, *w);
                        self.tmux_note_burial(gwid, win);
                        let Some(t) = self.tmux.get_mut(gw) else { break };
                        actions.extend(t.ctl.hide(win, &mut t.gw));
                    }
                    "Kill" => t.ctl.kill_window(*w, &mut t.gw),
                    _ => {}
                }
            }
            if answer == "Detach tmux Session" {
                self.tmux_gateway_input(*gw, b"\x1b", true);
            }
            self.tmux_flush(*gw);
            self.tmux_pending_close.push((*gw, actions, whole && i + 1 == scope.len()));
        }
    }

    /// Runs the closes the answers left (they need the event loop).
    pub(super) fn tmux_finish_close(&mut self, event_loop: &ActiveEventLoop) {
        for (gw, actions, whole) in std::mem::take(&mut self.tmux_pending_close) {
            self.tmux_actions(gw, actions, event_loop);
            if whole {
                let panes: Vec<PaneId> = self.tabs.iter().flat_map(|t| t.all_panes()).collect();
                self.begin_undo(crate::undo_close::Kind::Window, &panes);
                for p in panes {
                    self.close_pane(p, event_loop);
                }
                self.end_undo();
            }
        }
    }

    /// A gateway ended: its "Cannot Attach" bars, here and on the other gateway, go.
    pub(super) fn tmux_drop_double_bars(&mut self, gw: PaneId) {
        let names = |id: &str| id.strip_prefix(DOUBLE).is_some_and(|r| r.split(':').any(|x| x == gw.to_string()));
        for bars in self.bars.values_mut() {
            bars.retain(|b| !names(&b.id));
        }
    }

    /// Shell > tmux > Detach (iTerm2's requestDetach): a second request asks to force it.
    pub(super) fn tmux_request_detach(&mut self) {
        let Some(gw) = self.focused_id().and_then(|id| if self.tmux.contains_key(&id) { Some(id) } else { self.tmux_of(id).map(|(g, _, _)| g) }) else { return };
        self.tmux_request_detach_of(gw);
    }

    pub(super) fn tmux_request_detach_of(&mut self, gw: PaneId) {
        let Some(t) = self.tmux.get_mut(&gw) else { return };
        if t.gw.request_detach() {
            return self.tmux_flush(gw);
        }
        if super::close_ui::confirm(self.hwnd(), "Force Detach?", "A previous detach request has not yet been honored. Force detach?") {
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.gw.force_disconnect();
            }
            self.tmux_disconnected(gw, true);
        }
    }

    /// Shell > tmux > Force Detach: the gateway's X.
    pub(super) fn tmux_force_detach(&mut self) {
        let Some(gw) = self.focused_id().and_then(|id| if self.tmux.contains_key(&id) { Some(id) } else { self.tmux_of(id).map(|(g, _, _)| g) }) else { return };
        self.tmux_gateway_input(gw, b"X", false);
    }

    pub(super) fn drop_bar(&mut self, pane: PaneId, id: &str) {
        if let Some(b) = self.bars.get_mut(&pane) {
            b.retain(|x| x.id != id);
        }
    }

    /// Once a second per session in pause mode: the monitor, automatic unpauses, and the
    /// settings it follows. Returns when to look again.
    pub(super) fn tmux_pause_tick(&mut self, event_loop: &ActiveEventLoop) -> Option<Instant> {
        let now = Instant::now();
        let clock = self.started.elapsed().as_secs_f64();
        let age = self.globals.int("TmuxPauseModeAgeLimit").max(1) as f64;
        let auto = self.globals.bool("TmuxUnpauseAutomatically");
        let warn = self.globals.bool("TmuxWarnBeforePausing") && !self.globals.bool("NoSyncDontWarnAboutTmuxPause");
        let mut next: Option<Instant> = None;
        let gws: Vec<PaneId> = self.tmux.keys().copied().collect();
        for gw in gws {
            let Some(t) = self.tmux.get_mut(&gw) else { continue };
            if !t.ctl.pause_mode() {
                continue;
            }
            t.ctl.prefs.unpause_automatically = auto;
            t.ctl.prefs.warn_before_pausing = warn;
            t.ctl.set_age_limit(age, &mut t.gw);
            let due = t.pause_tick.map_or(now, |p| p + std::time::Duration::from_secs(1));
            if now >= due {
                t.pause_tick = Some(now);
                let actions = t.ctl.tick(clock, &mut t.gw);
                self.tmux_flush(gw);
                self.tmux_actions(gw, actions, event_loop);
                next = [next, Some(now + std::time::Duration::from_secs(1))].into_iter().flatten().min();
            } else {
                next = [next, Some(due)].into_iter().flatten().min();
            }
            self.tmux_flush(gw);
        }
        next
    }

    /// Shell > tmux > Pause Pane: pauses the focused tmux pane, or unpauses it.
    pub(super) fn tmux_toggle_pause(&mut self) {
        let Some((gw, p, _)) = self.focused_id().and_then(|id| self.tmux_of(id)) else { return };
        let Some(t) = self.tmux.get_mut(&gw) else { return };
        if t.ctl.is_paused(p) {
            t.ctl.unpause(&[p], &mut t.gw);
        } else {
            t.ctl.pause_panes(&[p], &mut t.gw);
        }
        self.tmux_flush(gw);
    }

    /// Pause Pane's check: the focused tmux pane is paused.
    pub(super) fn tmux_pane_paused(&self) -> bool {
        self.focused_id().and_then(|id| self.tmux_of(id)).is_some_and(|(gw, p, _)| self.tmux.get(&gw).is_some_and(|t| t.ctl.is_paused(p)))
    }

    /// The pause bars' answers. True when the bar was one of these.
    pub(super) fn tmux_pause_bar(&mut self, id: &str, button: Option<&str>, event_loop: &ActiveEventLoop) -> bool {
        if let Some(rest) = id.strip_prefix(PAUSED) {
            let parts: Vec<&str> = rest.split(':').collect();
            let (Some(gw), Some(p)) = (parts.first().and_then(|s| s.parse::<u64>().ok()), parts.get(1).and_then(|s| s.parse::<u32>().ok())) else { return true };
            match button {
                Some("Unpause") => {
                    if let Some(t) = self.tmux.get_mut(&gw) {
                        t.ctl.unpause(&[p], &mut t.gw);
                    }
                    self.tmux_flush(gw);
                }
                Some("Settings") => {
                    self.open_settings_page(event_loop, crate::settings_ui::Page::General);
                    // iTerm2 shows the bar again: the pane is still paused.
                    if let Some(pane) = self.tmux.get(&gw).and_then(|t| t.panes.get(&p)).map(|(x, _)| *x) {
                        let by_tmux = parts.get(2) == Some(&"1");
                        self.ask(pane, id, crate::tmux_pause::paused_text(by_tmux), &["Unpause", "Settings"], true);
                    }
                }
                _ => {}
            }
            return true;
        }
        if let Some(gw) = id.strip_prefix(RED_TABS).and_then(|r| r.strip_prefix(':')).and_then(|g| g.parse::<PaneId>().ok()) {
            if button == Some("Reset") {
                if let Some(t) = self.tmux.get_mut(&gw) {
                    t.ctl.reset_red_tab_colors();
                }
                let red = crate::palette::rgb(255, 0, 0);
                let ids: Vec<PaneId> = self.tmux.get(&gw).map(|t| t.panes.values().map(|(id, _)| *id).collect()).unwrap_or_default();
                self.tab_colors.retain(|id, c| !(ids.contains(id) && *c == red));
                self.tmux_save_tab_colors();
            }
            if button.is_some() {
                self.globals.set(RED_TABS, toml::Value::Boolean(true));
                self.save_globals();
            }
            return true;
        }
        if id == PASTE_OFFER {
            // Always does not copy the buffer that asked (iTerm2's).
            if let Some(b) = button.filter(|b| *b == "Always" || *b == "Never") {
                self.globals.set("TmuxSyncClipboard", toml::Value::Boolean(b == "Always"));
                self.globals.set(PASTE_ANSWERED, toml::Value::Boolean(true));
                self.save_globals();
            }
            return true;
        }
        if id.starts_with(PAUSE_WARN) {
            if button == Some("Pause Settings") {
                self.open_settings_page(event_loop, crate::settings_ui::Page::General);
            }
            return true;
        }
        false
    }

    /// The "Cannot Attach" bars' answers. True when the bar was one of these.
    pub(super) fn tmux_close_bar(&mut self, id: &str, button: Option<&str>) -> bool {
        if let Some(rest) = id.strip_prefix(DOUBLE) {
            let mut it = rest.split(':').map(|s| s.parse::<u64>().ok());
            if let (Some(Some(gw)), Some(Some(other))) = (it.next(), it.next()) {
                // Either connection may have ended since the bar came up.
                if !self.tmux.contains_key(&gw) || !self.tmux.contains_key(&other) {
                    return true;
                }
                match button {
                    // The other connection goes; this one stays attached.
                    Some("Force Detach Other") => {
                        if let Some(t) = self.tmux.get_mut(&other) {
                            t.gw.force_disconnect();
                        }
                        self.tmux_disconnected(other, true);
                    }
                    answer => {
                        if answer == Some("Reveal")
                            && let Some(first) = self.tmux.get(&other).and_then(|t| t.panes.values().map(|(id, _)| *id).min()) {
                                self.reveal_pane(first);
                            }
                        // iTerm2 detaches this connection when the other one stays.
                        if let Some(t) = self.tmux.get_mut(&gw) {
                            t.ctl.withdraw_it2_client(&mut t.gw);
                            t.gw.detach();
                        }
                        self.tmux_flush(gw);
                        if let Some(t) = self.tmux.get_mut(&gw) {
                            t.gw.force_disconnect();
                        }
                        self.tmux_disconnected(gw, true);
                    }
                }
            }
            return true;
        }
        false
    }

    /// The Termurion panes of a tmux window, first to last.
    fn tmux_window_panes(&self, gw: PaneId, window: u32) -> Vec<PaneId> {
        let Some(t) = self.tmux.get(&gw) else { return Vec::new() };
        let mut v: Vec<(u32, PaneId)> = t.panes.iter().filter(|(_, (_, w))| *w == window).map(|(p, (id, _))| (*p, *id)).collect();
        v.sort();
        v.into_iter().map(|(_, id)| id).collect()
    }

    fn tmux_forget(&mut self, gw: PaneId, ids: &[PaneId]) {
        if let Some(t) = self.tmux.get_mut(&gw) {
            t.panes.retain(|_, (id, _)| !ids.contains(id));
        }
    }

    /// Runs `f` on the tab that holds `pane`, in whichever window has it (including tabs waiting
    /// in `pending_windows` for their new window to open).
    fn with_tab_of(&mut self, pane: PaneId, f: impl FnOnce(&mut Tab)) {
        for w in &mut self.pending_windows {
            let tabs = match w {
                windows_ui::NewWindow::Tab(t) | windows_ui::NewWindow::TornOff(t, _) => std::slice::from_mut(t),
                windows_ui::NewWindow::Tabs(ts) => ts.as_mut_slice(),
                _ => &mut [],
            };
            if let Some(t) = tabs.iter_mut().find(|t| t.has_pane(pane)) {
                f(t);
                return;
            }
        }
        if self.enter_pane_window(pane)
            && let Some(t) = self.tabs.iter_mut().find(|t| t.has_pane(pane)) {
                f(t);
            }
    }

    /// tmuxTitlePrefix before the window's name.
    fn tmux_title(&self, name: &str) -> String {
        format!("{}{name}", self.globals.string("TmuxTitlePrefix"))
    }

    /// A tmux pane of the gateway `gw`, rebuilt from its captures.
    fn tmux_pane(&mut self, gw: PaneId, window: u32, p: &PaneOpen) -> PaneId {
        let id = self.next_id;
        self.next_id += 1;
        let guid = self.tmux_profile_guid(gw);
        let mut pane = Pane::tmux(id, gw, p.pane, p.w.clamp(1, u16::MAX as u32) as u16, p.h.clamp(1, u16::MAX as u32) as u16);
        // Event triggers wait until the pane is whole: its restore and deferred output run first.
        pane.own_mut().hold_firing();
        pane.follow_gateway(self.panes.get(&gw).is_some_and(|g| g.session_is_remote()));
        pane.wheel = crate::wheel::PaneWheel::new(self.globals.number("HorizontalScrollingSensitivity").unwrap_or(0.1));
        let profile = self.profile(Some(&guid));
        pane.restyle(Palette::from_profile(&profile, self.dark()), Look::from_profile(&profile));
        pane.set_bidi_rules(crate::bidi::Rules::from_globals(&self.globals));
        pane.set_copy_options(crate::seltext::Options::from_globals(&self.globals));
        let (list, prefs) = triggers_ui::triggers_of(&profile);
        pane.screen().set_triggers(list, prefs);
        pane.screen().set_scrollback_with_status_bar(profile.bool("Scrollback With Status Bar"));
        pane.screen().set_alternate_scroll_allowed(profile.bool("Allow Alternate Mouse Scroll"));
        pane.screen().allow_title = profile.bool("Allow Title Setting");
        pane.profile = profile.guid();
        pane.dvr = crate::dvr::Dvr::new(crate::pane::capacity_for(self.globals.int("IRMemory")));
        // TERM is tmux's default-terminal, else "screen" (iTerm2's termType for tmux panes).
        let term = self.tmux.get(&gw).and_then(|t| t.hs.default_terminal.clone()).unwrap_or_else(|| "screen".into());
        if self.globals.bool("TranslateScreenToXterm") && crate::screenterm::screen_like(&term, self.globals.bool("ConvertItalicsToReverseVideoForTmuxBugwardsCompatible")) {
            pane.screen_filter = Some(crate::screenterm::Filter::new(self.globals.bool("ConvertItalicsToReverseVideoForTmux")));
        }
        // The rules go in before the restore is fed (the tab width is for a screen's first byte).
        pane.set_emu(self.emu_rules(), Some(&term));
        pane.tmux_restore(p);
        // What its shell set while it opened (user variables, host, directory) runs now that the
        // cursor is back.
        if !p.deferred.is_empty() {
            pane.feed_output(&p.deferred);
        }
        let pending = match pane.screen_filter.as_mut() {
            Some(f) => f.feed(&p.pending),
            None => p.pending.clone(),
        };
        pane.feed_output(&pending);
        pane.tmux_fit(p, (p.w, p.h));
        // `@uservars`: the pane's user.* variables (iTerm2's setTmuxController).
        for (k, v) in &p.user_vars {
            if let Some(name) = k.strip_prefix("user.") {
                pane.own_mut().shell_mut().vars.insert(name.to_string(), v.clone());
            }
        }
        self.scroll_ticks.insert(id, (self.globals.bool("ShowLocationsInScrollbar"), self.globals.bool("ShowMarksInScrollbar")));
        self.panes.insert(id, pane);
        self.apply_emu_rules(id);
        self.apply_new_pane_defaults(id);
        self.apply_session_start(id);
        if let Some(p) = self.panes.get_mut(&id) {
            p.own_mut().resume_firing();
        }
        self.note_tab_watchers();
        let sixteen = self.emu_rules().color_16;
        // The job is watched only when the profile shows an icon (iTerm2's PS:10098).
        let job = profile.int("Icon") != 0;
        let pal = Palette::from_profile(&profile, self.dark());
        if let Some(t) = self.tmux.get_mut(&gw) {
            t.panes.insert(p.pane, (id, window));
            t.ctl.watch_pane(p.pane, job, &mut t.gw);
            // tmux answers OSC 10 and 11 in the pane from these (3.4 and later).
            t.ctl.color_reports(p.pane, (pal.fg.r, pal.fg.g, pal.fg.b), (pal.bg.r, pal.bg.g, pal.bg.b), sixteen, &mut t.gw);
            if t.wg_pending_adopt_panes.remove(&p.pane) {
                t.ctl.refresh_workgroups(&mut t.gw);
            }
        }
        self.tmux_flush(gw);
        id
    }

    /// Reuses an existing buried/parked tmux pane when it enters a visible tab, else opens a new one.
    fn tmux_open_or_adopt_pane(&mut self, gw: PaneId, window: u32, p: &PaneOpen) -> (PaneId, bool) {
        let existing = self
            .tmux
            .get(&gw)
            .and_then(|t| t.panes.get(&p.pane))
            .map(|(id, _)| *id)
            .filter(|id| self.panes.contains_key(id));
        if let Some(id) = existing {
            if let Some(pane) = self.panes.get_mut(&id) {
                pane.tmux_buried = false;
                pane.set_tmux_size(p.w.clamp(1, u16::MAX as u32) as u16, p.h.clamp(1, u16::MAX as u32) as u16);
            }
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.panes.insert(p.pane, (id, window));
                if t.wg_pending_adopt_panes.remove(&p.pane) {
                    t.ctl.refresh_workgroups(&mut t.gw);
                }
            }
            self.tmux_flush(gw);
            return (id, true);
        }
        (self.tmux_pane(gw, window, p), false)
    }

    #[allow(clippy::too_many_arguments)]
    fn tmux_open(
        &mut self,
        gw: PaneId,
        window: Window,
        node: Node,
        floats: Vec<crate::tmux_layout::FloatingLeaf>,
        visible_floats: Option<Vec<crate::tmux_layout::FloatingLeaf>>,
        panes: Vec<PaneOpen>,
        place: Place,
        background: bool,
        initial: bool,
    ) {
        let window_id = window.id;
        let window_zoomed = window.zoomed();
        let mut ids = HashMap::new();
        for p in &panes {
            ids.insert(p.pane, self.tmux_open_or_adopt_pane(gw, window.id, p).0);
        }
        // The window opens on the pane tmux has active, else its first.
        let first = panes.iter().find(|p| p.active).or(panes.first()).map_or(0, |p| p.pane);
        let focused = ids.get(&first).copied().unwrap_or(0);
        let floats_only = tmux_layout::is_floats_only(&node);
        let layout = if floats_only {
            if floats.is_empty() {
                return self.api_tmux_window_opened(gw, window_id, None);
            }
            Layout::new(focused)
        } else {
            let Some(layout) = tmux_layout::to_layout(&node, &ids) else {
                // iTerm2's opener completes even so: a waiting CreateWindow gets no tab ("0").
                return self.api_tmux_window_opened(gw, window_id, None);
            };
            layout
        };
        let mut tab = Tab::new(self.next_tab_id, layout, focused);
        tab.title = Some(self.tmux_title(&window.name));
        tab.tmux_node = Some(node.clone());
        if window_zoomed {
            let shown = window.visible_layout.as_deref().and_then(tmux_layout::parse_full);
            let zoomed_id = shown.and_then(|v| tmux_layout::zoomed_leaf(&v.root, &v.floats)).and_then(|(p, ..)| ids.get(&p).copied());
            tab.zoomed = Some(zoomed_id.unwrap_or(focused));
        }
        let zoomed_pane = tab.zoomed;
        self.reconcile_tmux_floats(gw, &mut tab, &floats, visible_floats.as_deref(), zoomed_pane);
        let covered = zoomed_float_focus(tab.focused(), &tab.floats, tab.zoomed, visible_floats.as_deref(), &|p| ids.get(&p).copied());
        tab.set_focused(covered);
        if let Some(t) = self.tmux.get_mut(&gw) {
            t.window_names.insert(window.id, window.name.clone());
        }
        self.next_tab_id += 1;
        // What was saved about this window: the tab's title and colors, its place, and the
        // Termurion window's size and origin.
        let tmux_panes: Vec<u32> = panes.iter().map(|p| p.pane).collect();
        let restore = self.tmux.get_mut(&gw).map(|t| t.ctl.restore_of(window.id, &tmux_panes)).unwrap_or_default();
        let variable = self.tmux.get(&gw).is_some_and(|t| t.ctl.variable_sizes());
        if let Some(title) = restore.tab_title.clone()
            && let Some(t) = self.tmux.get_mut(&gw) {
                t.tab_overrides.insert(window.id, title);
            }
        for (p, c) in &restore.tab_colors {
            if let (Some((r, g, b)), Some(id)) = (c, ids.get(p)) {
                self.tab_colors.insert(*id, crate::palette::rgb(*r, *g, *b));
            }
        }
        // The server's `@hotkeys` is a program's say: stored with each pane, inert, and asked about.
        for (p, s) in restore.hotkeys.clone() {
            if let Some(id) = ids.get(&p) {
                self.tmux_pane_hotkey_arrived(gw, *id, s, &restore.session_name);
            }
        }
        let size = restore.settings.and_then(|s| s.size).filter(|_| self.globals.bool("RememberTmuxWindowSizes") && variable);
        let origin = restore.origin.filter(|_| !self.globals.bool("DisableTmuxWindowPositionRestoration"));
        let tab_index = restore.tab_index;
        // The tab's saved group and parent, unless either already lives in another window.
        if let Some(m) = restore.tab_group.as_ref().filter(|m| !self.group_lives_elsewhere(&m.id)) {
            if m.collapsed
                && initial
                && let Some(t) = self.tmux.get_mut(&gw)
            {
                t.collapsed.insert(m.id.clone());
                t.collapsed_armed = false;
            }
            let parent = restore.tab_group_parent.as_ref().filter(|p| !self.group_lives_elsewhere(&p.id)).map(|p| {
                if p.collapsed
                    && initial
                    && let Some(t) = self.tmux.get_mut(&gw)
                {
                    t.collapsed.insert(p.id.clone());
                    t.collapsed_armed = false;
                }
                crate::tab_groups::ParentGroup {
                    id: p.id.clone(),
                    name: p.name.clone().unwrap_or_default(),
                    color: p.color.map_or(crate::tab_groups::next_color(0), |(r, g, b)| crate::palette::rgb(r, g, b)),
                    collapsed: p.collapsed && !initial,
                }
            });
            tab.group = Some(TabGroup {
                id: m.id.clone(),
                name: m.name.clone().unwrap_or_default(),
                color: m.color.map_or(crate::tab_groups::next_color(0), |(r, g, b)| crate::palette::rgb(r, g, b)),
                collapsed: m.collapsed && !initial,
                parent,
            });
        }
        let tab_id = tab.id;
        // A window hidden from a Termurion window that is still open goes back there, even
        // when no tmux tab is left in it.
        let home = restore.terminal.as_deref().and_then(|t| t.strip_prefix("pty-")).and_then(|k| k.parse::<u64>().ok()).and_then(|k| {
            if self.windows.current() == Some(k) {
                self.tabs.first().map(|t| t.focused())
            } else {
                self.windows.parked().find(|(x, _)| **x == k).and_then(|(_, s)| s.tabs.first().map(|t| t.focused()))
            }
        });
        let others_here = |app: &App| app.tabs.iter().flat_map(|t| t.all_panes()).any(|id| app.panes.get(&id).and_then(|p| p.tmux_io()).is_some_and(|io| io.gateway != gw));
        let target = match place {
            Place::WithSibling(w) => self.tmux_window_panes(gw, w).into_iter().find(|id| !ids.values().any(|x| x == id)),
            Place::GatewayWindow => Some(gw),
            Place::Focused => (!others_here(self)).then(|| self.tabs.get(self.active).map(|t| t.focused())).flatten(),
            Place::Topmost => self.tmux.get(&gw).and_then(|t| t.panes.values().map(|(id, _)| *id).find(|id| !ids.values().any(|x| x == id))),
            Place::NewWindow => None,
        };
        let target = home.or(target);
        match target {
            Some(anchor) if self.enter_pane_window(anchor) => {
                // A window hidden from a tab goes back to its place.
                let at = tab_index.map_or(self.tabs.len(), |i| i.min(self.tabs.len()));
                // With TmuxWindowsOpenInBackground the new tab opens behind the selected one,
                // unless it is the window's only tab (`PT:13548-13552`).
                let selects = (crate::tmux_windows::open_active(self.globals.bool("TmuxWindowsOpenInBackground")) && !background) || self.tabs.is_empty();
                self.tabs.insert(at, tab);
                if selects {
                    self.active = at;
                } else if at <= self.active {
                    self.active += 1;
                }
                self.clear_multi_selection();
                // A tmux tab never pins: it goes after any pinned tabs.
                self.settle_tabs();
                self.relayout();
            }
            // The sibling's window is still waiting to open (every window of one attach
            // arrives in one read): the tab joins it there.
            Some(anchor) if self.pending_windows.iter().any(|w| matches!(w, windows_ui::NewWindow::Tabs(ts) if ts.iter().any(|t| t.has_pane(anchor)))) => {
                for w in self.pending_windows.iter_mut() {
                    if let windows_ui::NewWindow::Tabs(ts) = w
                        && ts.iter().any(|t| t.has_pane(anchor)) {
                            ts.push(tab);
                            break;
                        }
                }
            }
            _ => {
                if origin.is_some() || size.is_some() {
                    self.tmux_geometry.insert(tab_id, (origin, size));
                }
                // A new window opens without taking the keyboard focus when asked to (`PT:13567-13574`).
                if !crate::tmux_windows::open_active(self.globals.bool("TmuxWindowsOpenInBackground")) || background {
                    self.background_windows.insert(tab_id);
                }
                self.pending_windows.push(windows_ui::NewWindow::Tabs(vec![tab]));
            }
        }
        self.tmux_save_tab_colors();
        // A Python API CreateWindow waiting for this window answers with its tab (once the
        // tab's window exists, when it opens as a new window).
        self.api_tmux_window_opened(gw, window_id, Some(tab_id));
        self.sync_maximize_check();
    }

    fn reconcile_tmux_floats(
        &self,
        gw: PaneId,
        tab: &mut Tab,
        floats: &[crate::tmux_layout::FloatingLeaf],
        visible_floats: Option<&[crate::tmux_layout::FloatingLeaf]>,
        zoomed_pane: Option<PaneId>,
    ) {
        // tmux tabs have no per-pane status bars, so the titles follow the settings alone.
        let tiled_titles = !tab.tmux_floats_only()
            && crate::pane_title::shows_titles(self.globals.bool("ShowPaneTitles"), self.globals.bool("ShowPaneTitlesEvenIfOnlyOnePane"), tab.layout.pane_count(), false);
        let next = tmux_floats_of(
            &tab.floats,
            floats,
            visible_floats,
            zoomed_pane,
            tiled_titles,
            &|p| self.tmux.get(&gw).and_then(|t| t.panes.get(&p)).map(|(id, _)| *id),
            &|p| self.tmux.get(&gw).is_some_and(|t| t.ctl.pane_is_borderless(p)),
        );
        tab.tmux_floats = floats.to_vec();
        tab.floats.list = next;
    }

    #[allow(clippy::too_many_arguments)]
    fn tmux_relayout(
        &mut self,
        gw: PaneId,
        window: u32,
        node: Node,
        floats: Vec<crate::tmux_layout::FloatingLeaf>,
        visible_floats: Option<Vec<crate::tmux_layout::FloatingLeaf>>,
        added: Vec<PaneOpen>,
        removed: Vec<u32>,
        kept: Vec<u32>,
        zoomed: Option<bool>,
        zoom: Option<(u32, u32, u32)>,
        event_loop: &ActiveEventLoop,
    ) {
        let termurion = |app: &App, p: u32| app.tmux.get(&gw).and_then(|t| t.panes.get(&p)).map(|(id, _)| *id).filter(|id| app.panes.contains_key(id));
        let mut bury: Vec<(u32, PaneId)> = Vec::new();
        let mut gone: Vec<PaneId> = Vec::new();
        for &tpane in &removed {
            let Some(id) = termurion(self, tpane) else { continue };
            let killed = self.tmux.get_mut(&gw).is_some_and(|t| t.killing_panes.remove(&tpane));
            let is_peer_member = self.workgroup_of(id).is_some_and(|i| i.tmux_gateway == Some(gw) && i.config_of(id).is_some());
            if !killed && is_peer_member {
                bury.push((tpane, id));
                if let Some(p) = self.panes.get_mut(&id) {
                    p.tmux_buried = true;
                    if let Some(f) = self.finds.get_mut(&id).filter(|f| f.filter) {
                        if !f.query.is_empty() {
                            p.tmux_filter_to_restore = Some(f.query.clone());
                        }
                        f.close();
                    }
                    p.end_view();
                }
            } else {
                gone.push(id);
            }
        }
        // The tab is found through a pane it already shows, first in layout order.
        let kept_ids: Vec<PaneId> = kept.iter().filter_map(|p| termurion(self, *p)).collect();
        let mut new_ids: Vec<PaneId> = Vec::with_capacity(added.len());
        for p in &added {
            new_ids.push(self.tmux_open_or_adopt_pane(gw, window, p).0);
        }
        let ids: HashMap<u32, PaneId> = tmux_layout::all_panes_of(&node, &floats).into_iter().filter_map(|p| termurion(self, p).map(|id| (p, id))).collect();
        // The kept panes take tmux's new sizes. A zoomed pane keeps the window's size, not the
        // hidden split's, so its grid is not cut to the split and grown again.
        for (p, w, h) in tmux_layout::all_sizes_of(&node, &floats) {
            let (w, h) = zoom.filter(|(z, ..)| *z == p).map_or((w, h), |(_, zw, zh)| (zw, zh));
            if let Some(pane) = ids.get(&p).and_then(|id| self.panes.get_mut(id)) {
                pane.set_tmux_size(w.clamp(1, u16::MAX as u32) as u16, h.clamp(1, u16::MAX as u32) as u16);
            }
        }
        let floats_only = tmux_layout::is_floats_only(&node);
        let resolved_layout = if floats_only {
            floats.first().and_then(|f| ids.get(&f.pane).copied()).map(Layout::new)
        } else {
            tmux_layout::to_layout(&node, &ids)
        };
        if let Some(layout) = resolved_layout {
            let mut reconciled: Option<Tab> = None;
            let anchor = relayout_tab_anchor(&kept_ids, &bury, &gone);
            let mut updated = false;
            if let Some(anchor) = anchor {
                let mut tmp = Tab::new(0, layout.clone(), 0);
                tmp.tmux_node = Some(node.clone());
                let mut prev_focused = anchor;
                let mut next_zoomed = None;
                let mut had_floats = Vec::new();
                let mut floats_hidden = false;
                self.with_tab_of(anchor, |t| {
                    prev_focused = t.focused();
                    next_zoomed = match zoomed {
                        Some(true) => Some(zoom.and_then(|(zp, ..)| ids.get(&zp).copied()).unwrap_or(prev_focused)),
                        Some(false) => None,
                        None => t.zoomed,
                    };
                    had_floats = t.floats.list.clone();
                    floats_hidden = t.floats.hidden;
                });
                tmp.floats.list = had_floats;
                self.reconcile_tmux_floats(gw, &mut tmp, &floats, visible_floats.as_deref(), next_zoomed);
                let next_floats = tmp.floats.list;
                let next_tmux_floats = tmp.tmux_floats;
                let fallback = kept_ids.first().copied().unwrap_or_else(|| layout.panes()[0]);
                // A float that stays on screen keeps the focus too.
                let shown = on_screen(layout.panes(), &crate::floating::Floats { list: next_floats.clone(), hidden: floats_hidden });
                let slot_focus = crate::workgroup_peers::focus_after_peer_relayout(
                    prev_focused,
                    &shown,
                    &new_ids,
                    fallback,
                    &|a, b| self.same_peer_group(a, b),
                );
                self.with_tab_of(anchor, |t| {
                    updated = true;
                    relayout_replace_existing_tab(
                        t,
                        layout.clone(),
                        node.clone(),
                        next_tmux_floats.clone(),
                        next_floats.clone(),
                        next_zoomed,
                        prev_focused,
                        slot_focus,
                    );
                    let covered = zoomed_float_focus(t.focused(), &t.floats, t.zoomed, visible_floats.as_deref(), &|p| ids.get(&p).copied());
                    t.set_focused(covered);
                });
            }
            // Termurion shows none of this window's panes any more: it opens as a new tab.
            if !updated {
                let focused = layout.panes()[0];
                let mut tab = Tab::new(self.next_tab_id, layout, focused);
                tab.tmux_node = Some(node.clone());
                if zoomed == Some(true) {
                    tab.zoomed = Some(zoom.and_then(|(zp, ..)| ids.get(&zp).copied()).unwrap_or(focused));
                }
                let zoomed_pane = tab.zoomed;
                self.reconcile_tmux_floats(gw, &mut tab, &floats, visible_floats.as_deref(), zoomed_pane);
                let covered = zoomed_float_focus(tab.focused(), &tab.floats, tab.zoomed, visible_floats.as_deref(), &|p| ids.get(&p).copied());
                tab.set_focused(covered);
                reconciled = Some(tab);
            }
            if let Some(tab) = reconciled {
                self.next_tab_id += 1;
                self.pending_windows.push(windows_ui::NewWindow::Tabs(vec![tab]));
            }
        }
        for id in &new_ids {
            self.note_workgroup_pane_shown(*id);
            let is_current = is_active_tab_focused(&self.tabs, self.active, *id);
            let saved = self.panes.get_mut(id).and_then(|p| p.tmux_filter_to_restore.take());
            if let Some(query) = crate::workgroup_peers::filter_to_restore_on_adopt(saved, is_current) {
                self.restore_tmux_filter(*id, &query);
            }
        }
        if !bury.is_empty() {
            if let Some(t) = self.tmux.get_mut(&gw) {
                for (tpane, _) in &bury {
                    t.ctl.verify_pane_exists(*tpane, &mut t.gw);
                }
            }
            self.tmux_flush(gw);
        }
        self.api_tmux_complete_floating_panes(gw, &added);
        self.tmux_forget(gw, &gone);
        for id in gone {
            self.close_pane(id, event_loop);
        }
        // tmux zooms after the menu item was chosen.
        self.sync_maximize_check();
    }

    /// The area a tab's panes are laid out in. A tmux tab whose area is larger than tmux's window
    /// lays out at tmux's size at the top left (the rest is the filler); the size report still
    /// sends the whole area, so tmux resizes to it and the filler goes. Anything else, and an area
    /// that is smaller, is the whole area.
    pub(super) fn pane_area_for(&self, tab: &Tab) -> Rect {
        self.pane_area_in(tab, self.content_area_for(tab))
    }

    /// `pane_area_for` with the tab's content area already computed.
    fn pane_area_in(&self, tab: &Tab, area: Rect) -> Rect {
        let Some(node) = tab.tmux_node.as_ref().filter(|n| tab.zoomed.is_none() && !tmux_layout::is_floats_only(n)) else {
            return area;
        };
        // The inverse of the size report: tmux's cells plus what the report took off.
        let room = tmux_layout::Room {
            cell: self.pane_cell(tab.focused()),
            gap: self.gap(),
            margins: self.margins(),
            titles: self.tab_shows_titles(tab).then(|| self.title_height()),
            pane_room: &|id| self.pane_room(id),
        };
        tmux_layout::pane_area(area, node, &tab.layout, &room)
    }

    /// The strips of a tmux tab's area that its panes do not cover (the filler's): drawn every
    /// frame, so a tab that is not tmux returns at once and nothing is allocated.
    pub(super) fn tmux_filler(&self, tab: &Tab) -> [Option<Rect>; 2] {
        if tab.tmux_node.is_none() || tab.zoomed.is_some() || tab.tmux_floats_only() {
            return [None, None];
        }
        let area = self.content_area_for(tab);
        let drawn = self.pane_area_in(tab, area);
        tmux_layout::drawn_area(area, (drawn.w, drawn.h), (0.0, 0.0)).1
    }

    /// After a layout of the current window: each tmux tab's size in cells (its whole area,
    /// a divider counting as a cell as in tmux) goes to its session. `from_layout_gw` names
    /// the gateway whose `Action::Relayout` triggered this pass.
    pub(super) fn tmux_report_sizes(&mut self, from_layout_gw: Option<PaneId>) {
        if self.tmux.is_empty() {
            return;
        }
        // Each tab's own area: a tmux tab's shared status bar is already out of it.
        // Title bars take room from the stacked panes (`variableTmuxSize` adds each one's
        // height, `PTYTab.m:4696-4754`): one per pane of the tallest column; widths are
        // unchanged.
        // A tmux window's panes share one profile: its focused pane's cell sizes the report (P13).
        self.ensure_faces();
        let tabs: Vec<(PaneId, (u16, u16))> = self
            .tabs
            .iter()
            .map(|t| {
                let area = self.content_area_for(t);
                let stack = if !t.tmux_floats_only() && self.tab_shows_titles(t) { crate::layout::max_stack(&t.layout, Axis::Column) } else { 0 };
                let (cw, ch) = self.pane_cell(t.focused());
                // The panes of the widest row each give up their room (scrollbar, timestamp column).
                let row_room = if t.tmux_floats_only() { 0.0 } else { crate::layout::widest_row_room(&t.layout, &|id| self.pane_room(id)) };
                (t.focused(), (crate::margins::tmux_cols(area.w, cw, self.margins().0, row_room), tmux_rows(area.h, ch, self.margins().1, self.title_height(), stack)))
            })
            .collect();
        let mut changed: Vec<PaneId> = Vec::new();
        for (focused, (cols, rows)) in tabs {
            let Some(io) = self.panes.get(&focused).and_then(|p| p.tmux_io()) else { continue };
            let (gw, pane) = (io.gateway, io.pane);
            let Some(g) = self.tmux.get_mut(&gw) else { continue };
            let Some(window) = g.panes.get(&pane).map(|(_, w)| *w) else { continue };
            if g.tab_sizes.insert(window, (cols as u32, rows as u32)) != Some((cols as u32, rows as u32)) && !changed.contains(&gw) {
                changed.push(gw);
            }
        }
        for gw in changed {
            let Some(g) = self.tmux.get_mut(&gw) else { continue };
            let sizes: Vec<(u32, (u32, u32))> = g.tab_sizes.iter().filter(|(w, _)| g.ctl.windows.contains_key(w)).map(|(w, s)| (*w, *s)).collect();
            g.ctl.tabs_resized(&sizes, from_layout_gw == Some(gw), &mut g.gw);
            self.tmux_flush(gw);
        }
    }

    /// AutoHideTmuxClientSession: the gateway is buried once its windows open, with iTerm2's
    /// notification the first time ever (NoSyncAutoBurialReveal).
    pub(super) fn tmux_auto_bury(&mut self) {
        if !self.pending_windows.is_empty() {
            return;
        }
        let due: Vec<PaneId> = self.tmux.iter().filter(|(_, t)| t.bury_pending).map(|(g, _)| *g).collect();
        for gw in due {
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.bury_pending = false;
            }
            if !self.bury_pane(gw) {
                continue;
            }
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.auto_buried = true;
            }
            if self.globals.bool("NoSyncAutoBurialReveal") {
                continue;
            }
            let _ = self.show_notification("Session Buried", "It can be restored by detaching from tmux, or from the Sessions > Buried Sessions menu.", self.globals.bool("SilentUserNotifications"));
            self.globals.set("NoSyncAutoBurialReveal", toml::Value::Boolean(true));
            self.save_globals();
        }
    }

    /// A tmux window hidden by Termurion: which Termurion window and tab it came from.
    pub(super) fn tmux_note_burial(&mut self, gw: PaneId, window: u32) {
        let Some(index) = self.tabs.iter().position(|t| self.tmux_of(t.focused()).is_some_and(|(g, _, w)| g == gw && w == window)) else { return };
        let Some(key) = self.windows.current() else { return };
        if let Some(t) = self.tmux.get_mut(&gw) {
            t.ctl.bury_window(window, &format!("pty-{key}"), index);
        }
    }

    /// A tmux tab's label when it is the session title (iTerm2's updateTabTitleForCurrentSessionName):
    /// no set-titles string, and tmux gave the pane a title. None: the tab's own title.
    pub(super) fn tmux_tab_label(&self, focused: PaneId) -> Option<String> {
        let io = self.panes.get(&focused)?.tmux_io()?;
        let t = self.tmux.get(&io.gateway)?;
        let window = t.panes.get(&io.pane)?.1;
        let user = t.tab_overrides.get(&window);
        let pane_title = io.info.borrow().title.clone();
        if user.is_none() && (t.window_titles.contains_key(&window) || pane_title.is_empty()) {
            return None;
        }
        let prefix = self.globals.string("TmuxTitlePrefix");
        Some(crate::tmux_clients::tab_label(user.map(String::as_str), None, &pane_title, &self.session_title(focused), "", &prefix))
    }

    /// Every tmux pane's colors go to tmux again (a profile or the appearance changed).
    pub(super) fn tmux_resend_colors(&mut self) {
        let dark = self.dark();
        let sixteen = self.emu_rules().color_16;
        let panes: Vec<(PaneId, u32, (u8, u8, u8), (u8, u8, u8))> = self
            .panes
            .values()
            .filter_map(|p| {
                let io = p.tmux_io()?;
                let pr = self.store.get(&p.profile)?;
                let pal = Palette::from_profile(pr, dark);
                Some((io.gateway, io.pane, (pal.fg.r, pal.fg.g, pal.fg.b), (pal.bg.r, pal.bg.g, pal.bg.b)))
            })
            .collect();
        for (gw, pane, fg, bg) in panes {
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.ctl.color_reports(pane, fg, bg, sixteen, &mut t.gw);
            }
            self.tmux_flush(gw);
        }
    }

    /// The gateway of the focused session: itself, or the gateway of its tmux pane.
    fn focused_tmux_gateway(&self) -> Option<PaneId> {
        let id = self.focused_id()?;
        if self.tmux.contains_key(&id) {
            return Some(id);
        }
        self.tmux_of(id).map(|(g, _, _)| g)
    }

    /// tmux's prefix bindings for the focused tmux pane (empty elsewhere).
    pub(super) fn tmux_key_map(&self) -> toml::Table {
        let Some(id) = self.focused_id() else { return toml::Table::new() };
        let Some((gw, _, _)) = self.tmux_of(id) else { return toml::Table::new() };
        self.tmux.get(&gw).map(|t| crate::tmux_prefix::key_map(&t.hs.keys)).unwrap_or_default()
    }

    /// Key action 65, Send tmux Command (iTerm2's performTmuxCommand).
    pub(super) fn send_tmux_command(&mut self, command: &str) {
        let Some(gw) = self.focused_tmux_gateway() else { return };
        if let Some(t) = self.tmux.get_mut(&gw) {
            t.gw.send(command, None, Default::default());
        }
        self.tmux_flush(gw);
    }

    /// A tmux pane's gateway, tmux pane id, and tmux window.
    pub(super) fn tmux_of(&self, pane: PaneId) -> Option<(PaneId, u32, u32)> {
        let io = self.panes.get(&pane)?.tmux_io()?;
        let window = self.tmux.get(&io.gateway)?.panes.get(&io.pane)?.1;
        Some((io.gateway, io.pane, window))
    }

    /// The profile's Initial Directory for tmux (Home, Reuse, or Custom).
    /// The template is evaluated in the pane's session scope; values are format-escaped, so a
    /// remote variable can never begin a tmux format (`tmux_quote::custom_dir`).
    fn tmux_dir(&self, pane: PaneId) -> crate::tmux_edits::Dir {
        tmux_dir_of(self.profile_of(pane), &|e| self.evaluate_for(pane, e))
    }

    /// Split Pane in a tmux tab: tmux splits, and its layout change shows the new pane.
    pub(super) fn tmux_split(&mut self, pane: PaneId, side_by_side: bool) -> bool {
        let Some((gw, p, _)) = self.tmux_of(pane) else { return false };
        let dir = self.tmux_dir(pane);
        let Some(t) = self.tmux.get_mut(&gw) else { return false };
        let recycling = t.hs.at_least(1.9);
        t.gw.send(&crate::tmux_edits::split_window(p, side_by_side, &dir, recycling), None, Default::default());
        self.tmux_flush(gw);
        true
    }

    /// Maximize Active Pane in a tmux tab: tmux zooms.
    pub(super) fn tmux_zoom(&mut self, pane: PaneId) -> bool {
        if self.panes.get(&pane).and_then(live_tmux_io).is_none() {
            return false;
        }
        let Some((gw, p, _)) = self.tmux_of(pane) else { return false };
        let Some(t) = self.tmux.get_mut(&gw) else { return false };
        t.ctl.zoom(p, &mut t.gw);
        self.tmux_flush(gw);
        true
    }

    /// Maximize Active Pane on the focused pane `focused` of the current tmux tab.
    pub(super) fn tmux_toggle_maximize(&mut self, focused: PaneId) {
        let zoomed = self.tabs.get(self.active).and_then(|t| t.zoomed);
        self.tmux_zoom(zoom_target(zoomed, focused));
    }

    /// Moving to `to` in a maximized tmux tab moves tmux's zoom with it (iTerm2's
    /// setActiveSessionPreservingMaximization). False for any other tab, which is left alone.
    pub(super) fn tmux_move_zoom(&mut self, tab: usize, to: PaneId) -> bool {
        let Some(t) = self.tabs.get(tab) else { return false };
        let live = |id: PaneId| self.panes.get(&id).and_then(live_tmux_io).is_some();
        let Some(zoomed) = t.zoomed.filter(|z| live(*z) && live(to)) else { return false };
        let (after, toggles) = zoom_after_move(zoomed, to, t.floats.contains(to));
        if let Some((from, to)) = toggles {
            self.tmux_zoom(from);
            self.tmux_zoom(to);
        }
        self.tabs[tab].zoomed = after;
        true
    }

    /// A maximized tab stays maximized, on the session `pane`.
    pub(super) fn keep_maximized_on(&mut self, tab: usize, pane: PaneId) {
        if !self.tmux_move_zoom(tab, pane)
            && let Some(t) = self.tabs.get_mut(tab).filter(|t| t.zoomed.is_some())
        {
            t.zoomed = Some(pane);
        }
    }

    /// Clear Buffer and Clear Scrollback Buffer in a tmux pane clear tmux's history too, or the
    /// old lines come back on the next attach.
    pub(super) fn tmux_clear_history(&mut self, pane: PaneId) {
        let Some(p) = self.panes.get(&pane) else { return };
        let tmux = &mut self.tmux;
        if let Some(gw) = send_clear_history(p, |g| tmux.get_mut(&g).map(|t| (&mut t.ctl, &mut t.gw))) {
            self.tmux_flush(gw);
        }
    }

    pub(super) fn tmux_swap(&mut self, a: PaneId, b: PaneId) -> bool {
        let (Some((gw, pa, _)), Some((gb, pb, _))) = (self.tmux_of(a), self.tmux_of(b)) else { return false };
        if gw != gb {
            return true;
        }
        let Some(t) = self.tmux.get_mut(&gw) else { return false };
        t.ctl.swap(pa, pb, &mut t.gw);
        self.tmux_flush(gw);
        true
    }

    /// Move Session to Split Pane in a tmux tab: tmux moves the pane (`move-pane`, numeric ids
    /// only), and its layout change shows it (`TC:2129-2139`). A pane of another gateway is
    /// left alone, as `tmux_swap` does.
    pub(super) fn tmux_move_pane(&mut self, src: PaneId, dst: PaneId, plan: crate::pane_move::Drop) -> bool {
        let crate::pane_move::Drop::Split { axis, before } = plan else { return false };
        let (Some((gw, ps, _)), Some((gd, pd, _))) = (self.tmux_of(src), self.tmux_of(dst)) else { return false };
        if gw != gd {
            return true;
        }
        let Some(t) = self.tmux.get_mut(&gw) else { return false };
        t.ctl.move_pane(ps, pd, axis == Axis::Row, before, &mut t.gw);
        self.tmux_flush(gw);
        true
    }

    /// Edit Tab Title on a tmux tab renames the tmux window; %window-renamed brings it back.
    pub(super) fn tmux_rename(&mut self, pane: PaneId, name: &str) -> bool {
        let Some((gw, _, window)) = self.tmux_of(pane) else { return false };
        let Some(t) = self.tmux.get_mut(&gw) else { return false };
        // The tab shows the name the person gave it (iTerm2's tabTitleOverrideFormat).
        if name.is_empty() {
            t.tab_overrides.remove(&window);
        } else {
            t.tab_overrides.insert(window, name.to_string());
        }
        let version = t.hs.min;
        t.gw.send(&crate::tmux_edits::rename_window(window, None, name, version), None, Default::default());
        self.tmux_flush(gw);
        true
    }

    /// Close Session on a tmux pane: tmux kills it and its layout change removes it.
    pub(super) fn tmux_kill_pane(&mut self, pane: PaneId) -> bool {
        let own_tmux = self.panes.get(&pane).and_then(|p| p.tmux_io()).map(|io| (io.gateway, io.pane));
        let Some((gw, tpane)) = crate::close_prompt::tmux_pane_closed_by_closing(
            own_tmux,
            None,
            &|g| self.tmux.contains_key(&g),
        ) else {
            return false;
        };
        let Some(t) = self.tmux.get_mut(&gw) else { return false };
        t.killing_panes.insert(tpane);
        let flags = crate::tmux_gateway::Flags { tolerate: true, laggy: true, ..Default::default() };
        t.gw.send(&crate::tmux_edits::kill_pane(tpane), None, flags);
        self.tmux_flush(gw);
        true
    }

    /// Tabs moved in this window: each session's windows take the tabs' order.
    pub(super) fn tmux_reorder(&mut self) {
        let mut orders: HashMap<PaneId, Vec<u32>> = HashMap::new();
        for t in &self.tabs {
            if let Some((gw, _, window)) = self.tmux_of(t.focused()) {
                orders.entry(gw).or_default().push(window);
            }
        }
        for (gw, wanted) in orders {
            if wanted.len() < 2 {
                continue;
            }
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.ctl.reorder(wanted, &mut t.gw);
            }
            self.tmux_flush(gw);
            self.tmux_save_affinities(gw);
        }
    }

    /// New Tab or New Window while a tmux pane is current: None when it is not one; Some(())
    /// when tmux makes it or, with `ask`, the question is asked (its answer, or the remembered
    /// one, makes the tmux one, a tab or window with the default profile, or nothing:
    /// `tmux_new_answered`).
    pub(super) fn tmux_new(&mut self, window: bool, ask: bool) -> Option<()> {
        self.tmux_new_as(window, ask, LocalTab::End)
    }

    /// `tmux_new` for New Tab to the Right of the tab `beside` (its id): Use Default Profile
    /// opens the tab after it.
    pub(super) fn tmux_new_beside(&mut self, window: bool, ask: bool, beside: u64) -> Option<()> {
        self.tmux_new_as(window, ask, LocalTab::Beside(beside))
    }

    /// `tmux_new` with `local`: where Use Default Profile's tab goes.
    pub(super) fn tmux_new_as(&mut self, window: bool, ask: bool, local: LocalTab) -> Option<()> {
        let pane = self.focused_id()?;
        self.tmux_of(pane)?;
        if ask {
            let legacy = crate::warnings::is_silenced(&self.globals, crate::tmux_edits::new_kind_key(window, true), super::warnings_app::unix_now());
            self.ask_scripts(tmux_new_ask(pane, window, legacy, local));
            return Some(());
        }
        self.tmux_new_at(pane, window)
    }

    /// Quit, once the state is saved: every tmux gateway detaches, unless it stays attached for
    /// the next launch (`applicationWillTerminateLeavingSessionsRunning:`).
    pub(super) fn tmux_detach_for_quit(&mut self) {
        let keep = self.keep_jobs_on_quit();
        for gw in self.tmux_gateways() {
            let in_a_tab = self.tabs.iter().chain(self.windows.parked().flat_map(|(_, s)| s.tabs.iter())).any(|t| t.has_pane(gw));
            let Some(t) = self.tmux.get(&gw) else { continue };
            if t.gw.detach_sent() || stays_attached_on_quit(keep, t.ctl.session.is_some(), in_a_tab) {
                continue;
            }
            self.tmux_print(gw, "Detaching...");
            if let Some(t) = self.tmux.get_mut(&gw) {
                t.ctl.withdraw_it2_client(&mut t.gw);
                t.gw.detach();
            }
            self.tmux_flush(gw);
        }
    }

    /// The question answered for the tmux pane `anchor`: a new tmux window or tab (0), or a
    /// window or tab with the default profile (1), in the window it was asked from, the tab
    /// placed and grouped as the same command opens it without tmux (`local`; from the tab
    /// that holds `anchor`); Cancel does nothing.
    pub(super) fn tmux_new_answered(&mut self, anchor: PaneId, window: bool, local: LocalTab, index: usize) {
        if index > 1 || !self.enter_pane_window(anchor) {
            return;
        }
        match (index, window) {
            (0, _) => {
                let from = self.tabs.iter().position(|t| t.has_pane(anchor)).unwrap_or(self.active);
                let beside = if let LocalTab::Beside(id) = local { self.tabs.iter().position(|t| t.id == id) } else { None };
                let at = (!window).then(|| tmux_tab_index(local, from, beside)).flatten();
                self.tmux_new_in(anchor, window, at);
            }
            (_, true) => {
                self.pending_windows.push(super::windows_ui::NewWindow::Profile(None));
                self.redraw();
            }
            (_, false) => {
                let from = self.tabs.iter().position(|t| t.has_pane(anchor)).unwrap_or(self.active);
                match local {
                    LocalTab::End => self.new_tab_local(from),
                    LocalTab::After => self.new_tab_after(from),
                    // New Tab to the Right's tab, or a plain one when it has closed since.
                    LocalTab::Beside(id) => match self.tabs.iter().position(|t| t.id == id) {
                        Some(at) => self.tab_beside(at),
                        None => self.new_tab_local(from),
                    },
                }
            }
        }
    }

    /// A new tmux window (`window`) or tab next to the tmux window of `pane`. None when the
    /// pane is not a tmux pane.
    fn tmux_new_at(&mut self, pane: PaneId, window: bool) -> Option<()> {
        self.tmux_new_in(pane, window, None)
    }

    /// `tmux_new_at` whose new tab opens at `index` of its window.
    fn tmux_new_in(&mut self, pane: PaneId, window: bool, index: Option<usize>) -> Option<()> {
        let (gw, _, tmux_window) = self.tmux_of(pane)?;
        let dir = self.tmux_dir(pane);
        let size = self.profile_of(pane).map(|p| (p.int("Columns").max(1) as u32, p.int("Rows").max(1) as u32));
        let affinity = (!window).then_some(tmux_window);
        let t = self.tmux.get_mut(&gw)?;
        t.ctl.new_window_at(affinity, &dir, size, index, &mut t.gw);
        self.tmux_flush(gw);
        Some(())
    }

    /// A divider drag in a tmux tab starts: tmux's lines wait until it ends.
    pub(super) fn tmux_drag_start(&mut self, path: &[bool], axis: Axis) {
        self.tmux_drag_cancel();
        let Some(tab) = self.tabs.get(self.active) else { return };
        let tree = tab.layout.tree();
        let before = crate::layout::pane_before(&tree, path);
        let Some((gw, p, _)) = before.and_then(|id| self.tmux_of(id)) else { return };
        // Every pane before the divider: the layout sent after the drag names the cell by them.
        let before: Vec<u32> = crate::layout::panes_before(&tree, path).into_iter().filter_map(|id| self.tmux_of(id).map(|(_, p, _)| p)).collect();
        let Some(win) = self.windows.current() else { return };
        let pos = if axis == Axis::Row { self.cursor.0 } else { self.cursor.1 };
        if let Some(t) = self.tmux.get_mut(&gw) {
            t.gw.pause();
        }
        self.tmux_drag = Some((win, gw, p, axis == Axis::Row, pos, before));
    }

    /// The drag ended in its window: one layout (or resize-pane) for how far it moved, then tmux's
    /// held lines.
    pub(super) fn tmux_drag_end(&mut self, event_loop: &ActiveEventLoop) {
        let Some((win, gw, p, horizontal, start, before)) = self.tmux_drag.take() else { return };
        if self.windows.current() != Some(win) {
            self.tmux_drag = Some((win, gw, p, horizontal, start, before));
            return;
        }
        let (cw, ch) = self.focused_cell();
        let pos = if horizontal { self.cursor.0 } else { self.cursor.1 };
        let cells = ((pos - start) / if horizontal { cw } else { ch }).round() as i32;
        let Some(t) = self.tmux.get_mut(&gw) else { return };
        t.ctl.move_divider(p, &before, cells, horizontal, &mut t.gw);
        let events = t.gw.resume();
        self.tmux_flush(gw);
        self.tmux_events(gw, events, event_loop);
    }

    /// A drag that never got its release (focus lost, another press): tmux's lines go on
    /// and nothing is resized.
    pub(super) fn tmux_drag_cancel(&mut self) {
        let Some((_, gw, ..)) = self.tmux_drag.take() else { return };
        let Some(t) = self.tmux.get_mut(&gw) else { return };
        let events = t.gw.resume();
        self.tmux_held_events.push((gw, events));
    }

    /// A tmux pane closed in Termurion: the controller forgets it (tmux keeps it until 8c sends
    /// kill-pane), so the next layout that names it opens it again.
    pub(super) fn tmux_pane_closed(&mut self, id: PaneId) {
        let Some((gw, pane)) = self.panes.get(&id).and_then(|p| p.tmux_io()).map(|io| (io.gateway, io.pane)) else { return };
        if let Some(t) = self.tmux.get_mut(&gw) {
            t.panes.retain(|_, (x, _)| *x != id);
            t.ctl.forget_pane(pane);
            t.ctl.unwatch_pane(pane, &mut t.gw);
        }
        self.tmux_flush(gw);
        self.tmux_watch_status(gw);
    }

    /// The profile tmux panes use: the "tmux" profile with TmuxUsesDedicatedProfile (made
    /// the first time), else the gateway session's.
    pub(super) fn tmux_profile_guid(&mut self, gw: PaneId) -> String {
        if self.globals.bool("TmuxUsesDedicatedProfile") {
            let (guid, made) = self.store.tmux_profile();
            if made {
                self.tools_changed();
                if let Err(e) = self.save_store() {
                    self.banners.set("profiles", format!("Could not save profiles: {e}"));
                }
            }
            return guid;
        }
        self.panes.get(&gw).map(|p| p.profile.clone()).unwrap_or_default()
    }

    /// Typing waiting in tmux panes goes to tmux as send-keys, one command list per pane
    /// (errors tolerated, as iTerm2).
    pub(super) fn tmux_send_input(&mut self) {
        let ready: Vec<(PaneId, PaneId, u32, Vec<u8>)> = self
            .panes
            .iter()
            .filter_map(|(id, p)| {
                let io = p.tmux_io()?;
                let bytes = io.take_input();
                (!bytes.is_empty()).then_some((*id, io.gateway, io.pane, bytes))
            })
            .collect();
        for (id, gw, pane, bytes) in ready {
            let Some(t) = self.tmux.get_mut(&gw) else { continue };
            // A key press: the working directory may have changed (iTerm2's userDidPressKey).
            t.ctl.pane_event(pane, crate::tmux_controller::PaneEvent::Key, &mut t.gw);
            match crate::tmux_keys::encode(&bytes, pane, t.hs.min, t.hs.max) {
                Ok(cmds) => {
                    let tolerate = crate::tmux_gateway::Flags { tolerate: true, ..Default::default() };
                    if !cmds.is_empty() {
                        t.gw.send_list(cmds.into_iter().map(|c| (c, None, tolerate)).collect(), false);
                    }
                }
                Err(c) => {
                    self.ask(id, PLANE_BAR, &format!("Because of a bug in tmux 2.2, the character \u{201c}{c}\u{201d} cannot be sent."), &["Why?"], false);
                }
            }
            self.tmux_flush(gw);
        }
    }

    /// tmux 3.2 and later under modifyOtherKeys: a modified key goes by name, so tmux
    /// encodes it for the pane (iTerm2's tmuxControlModeKeyNameForEvent). True when sent.
    pub(super) fn tmux_key_by_name(&mut self, pane: PaneId, key: &crate::keys::Key) -> bool {
        use crate::keys::Key;
        let Some(io) = self.panes.get(&pane).and_then(|p| p.tmux_io()) else { return false };
        let (gw, tpane) = (io.gateway, io.pane);
        let Some(t) = self.tmux.get(&gw) else { return false };
        if !t.hs.at_least(3.2) {
            return false;
        }
        // A broadcast keystroke keeps the byte path, which broadcasts.
        if self.broadcast.targets(&self.broadcast_view(), pane).len() > 1 {
            return false;
        }
        let kb = self.panes.get(&pane).map(|p| p.own().keyboard()).unwrap_or_default();
        if kb.kitty != 0 || !matches!(kb.mode, crate::keyproto::KeyMode::Mok1 | crate::keyproto::KeyMode::Mok2) {
            return false;
        }
        let c = match key {
            Key::Text(s) => match s.chars().next() {
                Some(c) if s.chars().count() == 1 => c,
                _ => return false,
            },
            Key::Enter => '\r',
            Key::Tab => '\t',
            Key::Escape => '\u{1b}',
            Key::Backspace => '\u{7f}',
            _ => return false,
        };
        let meta = self.profile_of(pane).is_some_and(|p| p.int("Option Key Sends") != 0);
        let Some(name) = crate::tmux_keys::key_name(c, self.mods.ctrl, self.mods.alt, self.mods.shift, meta, false) else { return false };
        let Some(t) = self.tmux.get_mut(&gw) else { return false };
        let tolerate = crate::tmux_gateway::Flags { tolerate: true, ..Default::default() };
        t.gw.send_list(vec![(crate::tmux_keys::key_name_command(tpane, &name), None, tolerate)], false);
        self.tmux_flush(gw);
        if let Some(p) = self.panes.get_mut(&pane) {
            p.note_user_input();
        }
        true
    }

    /// The focused pane of the window with the keyboard (tmux's actions can leave another window
    /// current).
    fn keyboard_pane(&self) -> Option<PaneId> {
        if self.focused {
            return self.focused_id();
        }
        self.windows.parked().find(|(_, s)| s.focused).and_then(|(_, s)| s.tabs.get(s.active)).map(|t| t.focused())
    }

    /// A tmux pane that takes focus (the window focused, the pane current) tells tmux: the window
    /// with select-window when its tab is newly shown, the pane with select-pane. Losing window
    /// focus lets the next gain tell it again.
    pub(super) fn tmux_focus_tick(&mut self) {
        let now = self.keyboard_pane().and_then(|id| self.panes.get(&id)).and_then(|p| p.tmux_io()).map(|io| (io.gateway, io.pane));
        for (gw, t) in self.tmux.iter_mut() {
            let mine = now.filter(|(g, _)| g == gw).and_then(|(_, p)| Some((p, t.panes.get(&p)?.1)));
            let (window, pane) = focus_news(&mut t.shown, &mut t.selected, mine);
            if let Some(w) = window {
                t.ctl.select_window(w, &mut t.gw);
            }
            if let Some(p) = pane {
                t.ctl.select_pane(crate::tmux_windows::select_pane_command(p, t.hs.min), &mut t.gw);
            }
        }
        let gws: Vec<PaneId> = self.tmux.keys().copied().collect();
        for gw in gws {
            self.tmux_flush(gw);
        }
    }

    /// The gateway ended: its panes' sessions end (they follow "After a session ends").
    /// The job watcher lets go of the process of every local tmux pane that is gone (its pid may
    /// be a stranger's next).
    pub(super) fn tmux_forget_pids(&mut self) {
        if forget_gone_tmux_pids(&self.panes, &mut self.tmux_pids, &self.jobs)
            && self.belt.visible
            && self.tool_area(crate::toolbelt::ToolId::Jobs).is_some()
        {
            self.jobs_want(true);
            self.tools_changed();
        }
    }

    pub(super) fn tmux_end_panes(&mut self, gw: PaneId) {
        let ids: Vec<PaneId> = self.panes.iter().filter(|(_, p)| p.tmux_io().is_some_and(|io| io.gateway == gw)).map(|(id, _)| *id).collect();
        for id in ids {
            if let Some(io) = self.panes.get(&id).and_then(|p| p.tmux_io()) {
                io.end();
            }
        }
    }
}

/// Registers `pid` for a live local tmux pane (`id`) in `tmux_pids` and `jobs`, forgetting any
/// previous pid for `id` and refusing remote gateways or pid `0`.
pub(super) fn record_tmux_pane_pid(
    gw_local: bool,
    pane: Option<&Pane>,
    id: PaneId,
    pid: u32,
    tmux_pids: &mut HashMap<PaneId, u32>,
    jobs: &crate::jobwatch::JobWatch,
) -> bool {
    if pid == 0 || !gw_local {
        return false;
    }
    let Some(p) = pane.filter(|p| p.exited.is_none()) else {
        return false;
    };
    let Some(io) = p.tmux_io().filter(|io| !io.has_ended()) else {
        return false;
    };
    io.local_pid.set(Some(pid));
    if let Some(old) = tmux_pids.insert(id, pid).filter(|old| *old != pid) {
        jobs.forget(old);
    }
    jobs.watch(pid);
    true
}

/// Forgets every entry in `tmux_pids` whose pane has exited, detached, or changed pid.
pub(super) fn forget_gone_tmux_pids(
    panes: &HashMap<PaneId, Pane>,
    tmux_pids: &mut HashMap<PaneId, u32>,
    jobs: &crate::jobwatch::JobWatch,
) -> bool {
    let gone: Vec<(PaneId, u32)> = tmux_pids
        .iter()
        .filter(|(id, pid)| panes.get(id).and_then(|p| p.tmux_local_pid()) != Some(**pid))
        .map(|(id, pid)| (*id, *pid))
        .collect();
    let any = !gone.is_empty();
    for (id, pid) in gone {
        tmux_pids.remove(&id);
        jobs.forget(pid);
    }
    any
}

/// "Kill tmux window, terminating its jobs, or hide it?" for tmux window `window` of gateway
/// `gw`, shown as the tab of `anchor` closes (`killOrHideTmuxTab:`, `PT:2475-2485`: no heading,
/// permanently silenceable).
pub(super) fn tmux_close_tab_ask(anchor: PaneId, gw: PaneId, window: u32) -> super::scripts_alerts::Ask {
    let (text, buttons) = crate::tmux_persist::close_tab_question();
    let id = format!("{CLOSE_TAB}{gw}:{window}");
    super::scripts_alerts::ask("", text, &buttons, Some("ClosingTmuxTabKillsTmuxWindows"), crate::warnings::Kind::Permanent, super::scripts_alerts::Then::TmuxClose(anchor, id))
}

/// The four-way question for `n` tmux tabs of gateway `gw` (0: every session) in the window
/// of `anchor`; `whole`: the window closes after the answer (`killOrHideTmuxWindowForController:`,
/// `PT:4820-4824`). None for no tabs.
pub(super) fn tmux_close_window_ask(anchor: PaneId, gw: PaneId, whole: bool, n: usize) -> Option<super::scripts_alerts::Ask> {
    let (text, buttons) = crate::tmux_persist::close_window_question(n)?;
    let id = crate::tmux_persist::close_win_id(gw, whole);
    Some(super::scripts_alerts::ask("", text, &buttons, Some("ClosingTmuxWindowKillsTmuxWindows"), crate::warnings::Kind::Permanent, super::scripts_alerts::Then::TmuxClose(anchor, id)))
}

/// Where Use Default Profile's tab goes: as New Tab's (`End`), New Tab's alternate (`After`
/// the current tab), or New Tab to the Right of a tab (`Beside`, its id).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LocalTab {
    End,
    After,
    Beside(u64),
}

/// Where the answer's new tmux tab goes (`IC:376` passes the command's index on): New Tab's at
/// the end (nil), the alternate's after the tab at `from` (`AD:3018-3035`, at the end of the tab
/// bar by default), New Tab to the Right's after its tab at `beside` (`PT:15391`).
pub(super) fn tmux_tab_index(local: LocalTab, from: usize, beside: Option<usize>) -> Option<usize> {
    match local {
        LocalTab::End => None,
        LocalTab::After => Some(from + 1),
        LocalTab::Beside(_) => beside.map(|at| at + 1),
    }
}

/// "What kind of tab (or window) do you want to open?" from the tmux pane `anchor`, under the
/// legacy key while it is silenced (`legacy`), else the window's or the tab's key; permanently
/// silenceable (`possiblyTmuxValueForWindow:cancel:`, `AD:3788-3825`).
pub(super) fn tmux_new_ask(anchor: PaneId, window: bool, legacy: bool, local: LocalTab) -> super::scripts_alerts::Ask {
    let (heading, text, buttons) = crate::tmux_edits::new_kind_question(window);
    let id = crate::tmux_edits::new_kind_key(window, legacy);
    super::scripts_alerts::ask(heading, text, &buttons, Some(id), crate::warnings::Kind::Permanent, super::scripts_alerts::Then::TmuxNew { anchor, window, local })
}

/// A window's outer origin (screen pixels) and its size for `@per_window_settings`: the
/// outer size in logical pixels, or full screen.
/// None while the window is minimized (Windows parks it off screen at a caption's size).
fn window_geometry(w: &winit::window::Window) -> Option<((i32, i32), Option<crate::tmux_persist::WinSize>)> {
    if w.is_minimized() == Some(true) {
        return None;
    }
    let origin = w.outer_position().map(|p| (p.x, p.y)).unwrap_or((0, 0));
    if crate::platform::window::is_full_screen(w) {
        return Some((origin, Some(crate::tmux_persist::WinSize::FullScreen)));
    }
    let s = w.outer_size().to_logical::<f64>(w.scale_factor());
    Some((origin, Some(crate::tmux_persist::WinSize::Size(s.width.round() as i64, s.height.round() as i64))))
}

/// A profile's Initial Directory for tmux (Home, Reuse, or Custom); Home without a profile.
/// `eval` evaluates the custom template's expressions (no function calls) in a scope.
pub(super) fn tmux_dir_of(p: Option<&Profile>, eval: &dyn Fn(&str) -> Result<String, String>) -> crate::tmux_edits::Dir {
    let Some(p) = p else { return crate::tmux_edits::Dir::Home };
    crate::tmux_edits::profile_dir(&p.string("Custom Directory"), &p.string("Working Directory"), eval)
}

/// A tmux tab's rows: its area less the top and bottom margins (`pad` each) and `stack` title bars (0 with titles off),
/// in cells.
fn tmux_rows(area_h: f32, ch: f32, pad: f32, title_h: f32, stack: usize) -> u16 {
    ((area_h - stack as f32 * title_h - 2.0 * pad) / ch).floor().max(1.0) as u16
}

/// The tmux tabs being closed, grouped by session (`tabs`: each tab's gateway and window, in tab
/// order): `only` limits it to one session, None takes every session in the window. The close
/// question counts exactly these, and Detach detaches every session that has one (iTerm2 8647c2be2).
fn scope_by_session(tabs: impl Iterator<Item = (PaneId, u32)>, only: Option<PaneId>) -> Vec<(PaneId, Vec<u32>)> {
    let mut out: Vec<(PaneId, Vec<u32>)> = Vec::new();
    for (g, w) in tabs {
        if only.is_some_and(|x| x != g) {
            continue;
        }
        match out.iter_mut().find(|(x, _)| *x == g) {
            Some((_, ws)) => ws.push(w),
            None => out.push((g, vec![w])),
        }
    }
    out
}

/// The floats a tmux tab holds for tmux's layout, back to front. A zoomed float is shown at the
/// tab's size over the tiled panes, with a title bar only if they have one (`tiled_titles`), and
/// the floats tmux keeps in front of it stay there (iTerm2 92f5f0269).
fn tmux_floats_of(
    prev: &crate::floating::Floats,
    floats: &[crate::tmux_layout::FloatingLeaf],
    visible_floats: Option<&[crate::tmux_layout::FloatingLeaf]>,
    zoomed_pane: Option<PaneId>,
    tiled_titles: bool,
    id_of: &dyn Fn(u32) -> Option<PaneId>,
    borderless: &dyn Fn(u32) -> bool,
) -> Vec<crate::floating::Float> {
    let mut next = Vec::with_capacity(floats.len());
    for fl in floats {
        let Some(id) = id_of(fl.pane) else {
            continue;
        };
        let is_zoomed_float = zoomed_pane == Some(id);
        let in_front = visible_floats.and_then(|vis| vis.iter().position(|v| v.pane == fl.pane));
        let hidden_by_tmux = !is_zoomed_float && zoomed_pane.is_some() && visible_floats.is_some() && in_front.is_none();
        let mut f = prev.get(id).cloned().unwrap_or_else(|| {
            crate::floating::Float::new(
                id,
                crate::floating::CellRect {
                    x: 0.0,
                    y: 0.0,
                    cols: fl.w.clamp(1, u16::MAX as u32) as u16,
                    rows: fl.h.clamp(1, u16::MAX as u32) as u16,
                },
            )
        });
        f.tmux_owned = true;
        f.title_bar = if is_zoomed_float { tiled_titles } else { !borderless(fl.pane) };
        f.hidden_by_tmux = hidden_by_tmux;
        f.maximized = is_zoomed_float.then_some(f.frame);
        f.frame.cols = fl.w.clamp(1, u16::MAX as u32) as u16;
        f.frame.rows = fl.h.clamp(1, u16::MAX as u32) as u16;
        // While zoomed the visible layout has the order: the zoomed float, then what is over it.
        let order = zoomed_pane.map(|_| if is_zoomed_float { 1 } else { in_front.map_or(0, |i| i + 2) });
        next.push((order, f));
    }
    next.sort_by_key(|(order, _)| *order);
    next.into_iter().map(|(_, f)| f).collect()
}

/// The pane Maximize Active Pane toggles tmux's zoom on: the zoomed one, also from a float in
/// front of it.
fn zoom_target(zoomed: Option<PaneId>, focused: PaneId) -> PaneId {
    zoomed.unwrap_or(focused)
}

/// Moving to `to` in a tmux tab zoomed on `zoomed`: the tab's zoom afterwards, and the panes
/// tmux toggles (the one to unzoom, the one to zoom). A float shows over the zoomed pane, so
/// moving to one leaves the zoom alone.
fn zoom_after_move(zoomed: PaneId, to: PaneId, to_is_float: bool) -> (Option<PaneId>, Option<(PaneId, PaneId)>) {
    if to == zoomed || to_is_float {
        (Some(zoomed), None)
    } else {
        (Some(to), Some((zoomed, to)))
    }
}

/// The panes of a relaid-out tab that can keep the focus: the tiled ones and the floats on
/// screen.
fn on_screen(mut tiled: Vec<PaneId>, floats: &crate::floating::Floats) -> Vec<PaneId> {
    tiled.extend(floats.list.iter().map(|f| f.pane).filter(|p| floats.shows(*p)));
    tiled
}

/// The pane to focus in a tab whose zoomed float tmux shows: a covered pane would take typing
/// unseen, so the focus goes to the float tmux has active.
fn zoomed_float_focus(
    focused: PaneId,
    floats: &crate::floating::Floats,
    zoomed: Option<PaneId>,
    visible_floats: Option<&[crate::tmux_layout::FloatingLeaf]>,
    id_of: &dyn Fn(u32) -> Option<PaneId>,
) -> PaneId {
    let shown = |id: PaneId| floats.shows(id);
    let Some(float) = zoomed.filter(|z| shown(*z)) else { return focused };
    if shown(focused) {
        return focused;
    }
    let in_front = visible_floats.and_then(|v| v.iter().find(|f| f.active)).and_then(|f| id_of(f.pane));
    in_front.filter(|id| shown(*id)).unwrap_or(float)
}

/// Whether Maximize Active Pane is checked for this tab: a float over a maximized pane is not
/// maximized itself.
pub(super) fn maximize_checked(tab: &Tab) -> bool {
    tab.floats.get(tab.focused()).map_or(tab.zoomed.is_some(), |f| f.is_maximized())
}

/// The pane's tie to tmux, for a command that names its `%N`.
fn live_tmux_io(p: &crate::pane::Pane) -> Option<&crate::pane::TmuxIo> {
    // An ended pane keeps its gateway and `%N`, which a new session there gives to another pane.
    p.tmux_io().filter(|io| !io.has_ended())
}

/// Clears tmux's history of the pane `p` shows, through its gateway's session. The gateway,
/// whose writes want flushing; None for a pane that is not a tmux pane.
pub(super) fn send_clear_history<'a>(p: &crate::pane::Pane, session: impl FnOnce(PaneId) -> Option<(&'a mut crate::tmux_controller::Controller, &'a mut crate::tmux_gateway::Gateway)>) -> Option<PaneId> {
    let io = live_tmux_io(p)?;
    let (ctl, gw) = session(io.gateway)?;
    ctl.clear_history(io.pane, gw);
    Some(io.gateway)
}

/// A tab's group as tmux keeps it (`@tab_groups`).
fn group_member(g: &TabGroup) -> crate::tmux_persist::GroupMember {
    crate::tmux_persist::GroupMember { id: g.id.clone(), name: (!g.name.is_empty()).then(|| g.name.clone()), color: Some((g.color.r, g.color.g, g.color.b)), collapsed: g.collapsed }
}

fn parent_member(p: &crate::tab_groups::ParentGroup) -> crate::tmux_persist::GroupMember {
    crate::tmux_persist::GroupMember { id: p.id.clone(), name: (!p.name.is_empty()).then(|| p.name.clone()), color: Some((p.color.r, p.color.g, p.color.b)), collapsed: p.collapsed }
}

/// Picks an existing pane to locate the tab for `tmux_relayout`: a kept pane first, else a
/// buried peer or removed pane so single-pane tab replacements update the existing tab in place.
fn relayout_tab_anchor(kept: &[PaneId], buried: &[(u32, PaneId)], gone: &[PaneId]) -> Option<PaneId> {
    kept.first()
        .copied()
        .or_else(|| buried.first().map(|&(_, id)| id))
        .or_else(|| gone.first().copied())
}

#[allow(clippy::too_many_arguments)]
fn relayout_replace_existing_tab(
    t: &mut Tab,
    layout: Layout,
    node: Node,
    next_tmux_floats: Vec<crate::tmux_layout::FloatingLeaf>,
    next_floats: Vec<crate::floating::Float>,
    next_zoomed: Option<PaneId>,
    prev_focused: PaneId,
    slot_focus: PaneId,
) {
    t.layout = layout;
    t.tmux_node = Some(node);
    t.tmux_floats = next_tmux_floats;
    t.floats.list = next_floats;
    t.zoomed = if next_zoomed == Some(prev_focused) && slot_focus != prev_focused {
        Some(slot_focus)
    } else {
        next_zoomed
    };
    t.set_focused(slot_focus);
}

fn is_active_tab_focused(tabs: &[Tab], active: usize, id: PaneId) -> bool {
    tabs.get(active).is_some_and(|t| t.focused() == id)
}

/// Whether Quit leaves a gateway attached: its jobs stay for the next launch and it is saved as
/// a gateway there (tmux has named its session, and it is in a tab; a buried one is not saved).
/// A detached client would leave the restored gateway with nothing to talk to.
pub(super) fn stays_attached_on_quit(keep_jobs: bool, session_named: bool, in_a_tab: bool) -> bool {
    keep_jobs && session_named && in_a_tab
}

/// What the focus tick tells tmux, for the gateway's (pane, window) with the keyboard: the
/// window when it is newly shown, the pane when it changed. Losing the keyboard forgets both.
pub(super) fn focus_news(shown: &mut Option<u32>, selected: &mut Option<u32>, mine: Option<(u32, u32)>) -> (Option<u32>, Option<u32>) {
    let (pane, window) = (mine.map(|m| m.0), mine.map(|m| m.1));
    let news = (window.filter(|_| *shown != window), pane.filter(|_| *selected != pane));
    (*shown, *selected) = (window, pane);
    news
}

/// Whether the window shown for gateway `gw` takes the keyboard from another of ours: only from a
/// pane of the same gateway (`keyboard`: the gateway of the pane that has it), or typing could go
/// to another host, and never with focus follows mouse (`shouldMakeWindowKeyOnActiveWindowChange`).
pub(super) fn raises(keyboard: Option<PaneId>, gw: PaneId, focus_follows_mouse: bool, there: bool) -> bool {
    keyboard == Some(gw) && !focus_follows_mouse && !there
}

/// The tab an attach has still to show. Its window may still wait to open, and a new window
/// takes the keyboard a moment after it opens (and can only be raised once shown): the newest
/// window of this gateway to open is waited for, a second from the first at most. A choice by
/// the person meanwhile drops it, and tmux hears of that choice the usual way.
pub(super) struct PendingShow {
    pub(super) window: u32,
    /// The pane whose window is taking the keyboard, and until when it is waited for.
    waits: Option<(PaneId, Instant)>,
    chosen: bool,
}

/// What to do with a `PendingShow` now.
#[derive(Debug, PartialEq)]
pub(super) enum ShowStep {
    /// `raise`: its window may take the keyboard (`raises` still has its say). Not when the
    /// wait ran out: whatever has the keyboard then keeps it.
    Show { raise: bool },
    Wait,
    Drop,
}

impl PendingShow {
    pub(super) fn new(window: u32) -> PendingShow {
        PendingShow { window, waits: None, chosen: false }
    }

    /// `opened`: the windows just opened with the keyboard, oldest first, each as its focused
    /// pane and that pane's gateway.
    pub(super) fn opened(&mut self, gw: PaneId, opened: &[(Option<PaneId>, PaneId)], now: Instant) {
        if let Some((_, pane)) = opened.iter().rev().find(|(g, _)| *g == Some(gw)) {
            let until = self.waits.map_or(now + std::time::Duration::from_secs(1), |(_, until)| until);
            self.waits = Some((*pane, until));
        }
    }

    /// The person chose something.
    pub(super) fn choose(&mut self) {
        self.chosen = true;
    }

    pub(super) fn step(&self, keyboard: Option<PaneId>, now: Instant) -> ShowStep {
        match self.waits {
            _ if self.chosen => ShowStep::Drop,
            None => ShowStep::Show { raise: true },
            Some((pane, _)) if keyboard == Some(pane) => ShowStep::Show { raise: true },
            Some((_, until)) if now >= until => ShowStep::Show { raise: false },
            Some(_) => ShowStep::Wait,
        }
    }

    /// When the loop has to run for it, with or without an event.
    pub(super) fn due(&self, now: Instant) -> Instant {
        self.waits.map_or(now, |(_, until)| until)
    }
}

/// Whether an event is the person choosing: a key, typed text or a click.
pub(super) fn chooses(event: &winit::event::WindowEvent) -> bool {
    use winit::event::{ElementState, Ime, WindowEvent};
    match event {
        WindowEvent::KeyboardInput { event, is_synthetic, .. } => !is_synthetic && event.state == ElementState::Pressed,
        WindowEvent::MouseInput { state, .. } => *state == ElementState::Pressed,
        WindowEvent::Ime(Ime::Commit(_)) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use crate::floating::{CellRect, Float, Floats};
    use crate::tmux_layout::FloatingLeaf;

    fn leaf(pane: u32, w: u32, h: u32, z: u32, active: bool) -> FloatingLeaf {
        FloatingLeaf { w, h, x: 4, y: 2, pane, z, active }
    }

    /// Termurion pane ids are tmux's plus 100.
    fn floats_of(full: &[FloatingLeaf], visible: &[FloatingLeaf], zoomed: Option<PaneId>, titles: bool) -> Vec<Float> {
        tmux_floats_of(&Floats::default(), full, Some(visible), zoomed, titles, &|p| Some(u64::from(p) + 100), &|_| false)
    }

    fn shown(list: &[Float]) -> Vec<PaneId> {
        list.iter().filter(|f| !f.hidden_by_tmux).map(|f| f.pane).collect()
    }

    fn ready() -> (crate::tmux_controller::Controller, crate::tmux_gateway::Gateway) {
        let mut gw = crate::tmux_gateway::Gateway::new("\r");
        for l in ["%begin 1 1 0", "%end 1 1 0"] {
            gw.line(l.as_bytes());
        }
        gw.enable_writes();
        gw.take_writes();
        (crate::tmux_controller::Controller::new(100), gw)
    }

    #[test]
    fn clear_buffer_in_a_tmux_pane_sends_clear_history() {
        let (mut ctl, mut gw) = ready();
        let p = crate::pane::Pane::tmux(105, 1, 5, 80, 24);
        let flushed = send_clear_history(&p, |g| (g == 1).then_some((&mut ctl, &mut gw)));
        assert_eq!(flushed, Some(1));
        assert_eq!(String::from_utf8(gw.take_writes()).unwrap(), "clear-history -t \"%5\"\r");
        // Both menu items, each after our own copy is cleared (iTerm2 clearHistoryForWindowPane).
        for (src, start, first) in [(include_str!("broadcast_ui.rs"), "fn clear_or_reset_answered", "clear_then_jiggle"), (include_str!("menu.rs"), "\"clearScrollbackBuffer:\" =>", "clear(true)")] {
            let body = &src[src.find(start).expect(start)..];
            let body = &body[..body.find("tmux_clear_history").expect("tmux's history is cleared too") + 1];
            assert!(body.contains(first) && body.len() < 1500, "{start}");
        }
    }

    #[test]
    fn clear_buffer_in_a_pane_that_is_not_tmux_sends_nothing() {
        let (mut ctl, mut gw) = ready();
        let p = crate::pane::Pane::for_test(105, 80, 24);
        assert_eq!(send_clear_history(&p, |_| Some((&mut ctl, &mut gw))), None);
        assert!(gw.take_writes().is_empty());
    }

    /// tmux shows the zoomed float without a z-index: it is not among the visible floats. It is
    /// drawn at the tab's size over the tiled panes, which the app still draws behind it.
    #[test]
    fn zoomed_float_draws_over_the_tiled_panes() {
        let list = floats_of(&[leaf(2, 28, 8, 0, true), leaf(3, 20, 5, 1, false)], &[], Some(102), false);
        assert_eq!(shown(&list), vec![102], "the zoomed float shows, the other float is hidden");
        assert!(list.iter().find(|f| f.pane == 102).is_some_and(Float::is_maximized));
        let skip = concat!("zoomed.is_some_and(|z| tab.floats", ".contains(z))");
        for (name, src) in [("menu.rs", include_str!("menu.rs")), ("mod.rs", include_str!("mod.rs")), ("pane_title_ui.rs", include_str!("pane_title_ui.rs"))] {
            assert!(!src.contains(skip), "{name} still leaves the tiled panes out under a zoomed float");
        }
        // Their dividers reach past the float, so none are drawn under it.
        assert!(include_str!("mod.rs").contains("!skip_tiled && tab.zoomed.is_none()"));
        // Like a zoomed tiled pane it takes the whole area, with no filler left beside it.
        let code = include_str!("tmux_tabs_ui.rs").split("\nmod tests {").next().unwrap();
        assert!(code.contains("tab.zoomed.is_none() && !tmux_layout::is_floats_only(n)") && code.contains("tab.tmux_node.is_none() || tab.zoomed.is_some()"));
    }

    #[test]
    fn zoomed_float_has_a_title_bar_only_if_tiled_panes_do() {
        for titles in [false, true] {
            let list = floats_of(&[leaf(2, 28, 8, 0, true)], &[], Some(102), titles);
            assert_eq!(list[0].title_bar, titles);
        }
        let list = floats_of(&[leaf(2, 28, 8, 0, true)], &[leaf(2, 28, 8, 0, true)], None, false);
        assert!(list[0].title_bar, "unzoomed it has its own again");
    }

    /// tmux's full layout can put a `new-pane -A` float behind the float it zooms; the visible
    /// one has it in front.
    #[test]
    fn floats_kept_in_front_stay_in_front() {
        let full = [leaf(3, 18, 3, 1, true), leaf(2, 26, 6, 0, false)];
        let list = floats_of(&full, &[leaf(3, 18, 3, 0, true)], Some(102), false);
        assert_eq!(shown(&list), vec![102, 103], "back to front");
    }

    fn float(pane: PaneId, hidden_by_tmux: bool) -> Float {
        let mut f = Float::new(pane, CellRect { x: 0.0, y: 0.0, cols: 20, rows: 5 });
        f.hidden_by_tmux = hidden_by_tmux;
        f
    }

    #[test]
    fn clear_buffer_in_an_ended_tmux_pane_sends_nothing() {
        let (mut ctl, mut gw) = ready();
        let p = crate::pane::Pane::tmux(105, 1, 5, 80, 24);
        p.tmux_io().unwrap().end();
        assert_eq!(send_clear_history(&p, |_| Some((&mut ctl, &mut gw))), None);
        assert!(gw.take_writes().is_empty(), "%5 may be another pane in a new session");
        assert!(live_tmux_io(&p).is_none(), "nor does a zoom name it");
    }

    #[test]
    fn a_hidden_float_never_takes_the_focus_after_a_relayout() {
        let same_group = |_, _| false;
        let after = |prev, floats: &Floats| crate::workgroup_peers::focus_after_peer_relayout(prev, &on_screen(vec![100, 101], floats), &[], 100, &same_group);
        let mut floats = Floats { list: vec![float(102, true), float(103, false)], hidden: false };
        assert_eq!(after(103, &floats), 103, "a float on screen keeps it");
        assert_eq!(after(102, &floats), 100, "tmux hid it");
        floats.hidden = true;
        assert_eq!(after(103, &floats), 100, "the person hid the floats");
    }

    #[test]
    fn zoomed_float_hidden_by_the_person_does_not_take_the_focus() {
        let floats = Floats { list: vec![float(102, false)], hidden: true };
        assert_eq!(zoomed_float_focus(100, &floats, Some(102), None, &|_| None), 100);
    }

    #[test]
    fn maximize_with_a_float_in_front_unzooms_the_zoomed_pane() {
        assert_eq!(zoom_target(Some(100), 103), 100, "a zoomed tiled pane");
        assert_eq!(zoom_target(Some(102), 103), 102, "a zoomed float");
        assert_eq!(zoom_target(None, 103), 103, "nothing zoomed: this pane");
    }

    #[test]
    fn moving_to_another_tiled_pane_moves_the_zoom() {
        assert_eq!(zoom_after_move(100, 101, false), (Some(101), Some((100, 101))));
        assert_eq!(zoom_after_move(102, 101, false), (Some(101), Some((102, 101))), "from a zoomed float");
        assert_eq!(zoom_after_move(100, 102, true), (Some(100), None), "a float shows over the zoom");
    }

    #[test]
    fn moving_to_the_zoomed_pane_keeps_the_zoom() {
        assert_eq!(zoom_after_move(100, 100, false), (Some(100), None));
        assert_eq!(zoom_after_move(102, 102, true), (Some(102), None));
    }

    /// A zoomed float covers the active tiled pane (as right after attaching): the tab goes to
    /// the float tmux has active, a float in front of the zoomed one first.
    #[test]
    fn zoomed_float_takes_the_focus_from_a_covered_pane() {
        let id_of = |p: u32| Some(u64::from(p) + 100);
        let visible = [leaf(3, 18, 3, 0, true)];
        let list = floats_of(&[leaf(3, 18, 3, 1, true), leaf(2, 26, 6, 0, false)], &visible, Some(102), false);
        let floats = Floats { list, hidden: false };
        assert_eq!(zoomed_float_focus(100, &floats, Some(102), Some(&visible), &id_of), 103);
        assert_eq!(zoomed_float_focus(100, &floats, Some(102), Some(&[]), &id_of), 102);
        assert_eq!(zoomed_float_focus(103, &floats, Some(102), Some(&visible), &id_of), 103, "a float in front stays");
        assert_eq!(zoomed_float_focus(100, &floats, Some(101), Some(&visible), &id_of), 100, "a zoomed tiled pane is not this");
    }

    #[test]
    fn maximize_menu_item_refreshes_after_each_layout() {
        let mut tab = Tab::new(1, Layout::new(100), 100);
        assert!(!maximize_checked(&tab));
        tab.zoomed = Some(100);
        assert!(maximize_checked(&tab));
        let mut float = Float::new(102, CellRect { x: 0.0, y: 0.0, cols: 20, rows: 5 });
        tab.floats.list.push(float.clone());
        tab.set_focused(102);
        assert!(!maximize_checked(&tab), "a float over the zoomed pane is not maximized");
        float.maximized = Some(float.frame);
        (tab.floats.list, tab.zoomed) = (vec![float], Some(102));
        assert!(maximize_checked(&tab));
        assert!(crate::app::seltools_ui::CHECKED.contains(&"maximizePane:"));
        let src = include_str!("tmux_tabs_ui.rs").split("\nmod tests {").next().unwrap();
        for name in ["    fn tmux_open(", "    fn tmux_relayout("] {
            let body = src.split(name).nth(1).and_then(|r| r.split("\n    }\n").next()).expect(name);
            assert!(body.contains("self.sync_maximize_check()"), "{name} leaves the menu item stale");
        }
    }

    fn a_second(now: Instant) -> Instant {
        now + std::time::Duration::from_secs(1)
    }

    #[test]
    fn pending_show_has_a_due() {
        let now = Instant::now();
        let mut s = PendingShow::new(3);
        assert_eq!(s.due(now), now, "nothing to wait for: the next pass");
        s.opened(1, &[(Some(1), 5)], now);
        assert_eq!(s.due(now), a_second(now), "the loop wakes at the deadline");
    }

    #[test]
    fn pending_show_waits_only_for_its_own_gateway() {
        let now = Instant::now();
        let mut s = PendingShow::new(3);
        s.opened(1, &[(Some(2), 7), (None, 8)], now);
        assert_eq!(s.step(None, now), ShowStep::Show { raise: true }, "none of its own windows opened");
        s.opened(1, &[(Some(1), 5), (Some(2), 7)], now);
        assert_eq!(s.step(Some(7), now), ShowStep::Wait);
        let later = now + std::time::Duration::from_millis(400);
        s.opened(1, &[(Some(2), 9)], later);
        assert_eq!(s.due(later), a_second(now), "another window does not restart the second");
        s.opened(1, &[(Some(1), 6)], later);
        assert_eq!((s.step(Some(5), later), s.step(Some(6), later)), (ShowStep::Wait, ShowStep::Show { raise: true }), "its own last window");
        assert_eq!(s.due(later), a_second(now));
    }

    #[test]
    fn pending_show_is_dropped_when_the_person_selects() {
        use winit::event::{DeviceId, ElementState, Ime, MouseButton, WindowEvent};
        let click = |state| WindowEvent::MouseInput { device_id: DeviceId::dummy(), state, button: MouseButton::Left };
        assert!(chooses(&click(ElementState::Pressed)) && chooses(&WindowEvent::Ime(Ime::Commit("a".into()))));
        assert!(!chooses(&click(ElementState::Released)) && !chooses(&WindowEvent::Focused(true)) && !chooses(&WindowEvent::RedrawRequested));
        let now = Instant::now();
        let mut s = PendingShow::new(3);
        s.opened(1, &[(Some(1), 5)], now);
        s.choose();
        assert_eq!((s.step(Some(5), now), s.step(None, a_second(now))), (ShowStep::Drop, ShowStep::Drop));
    }

    #[test]
    fn pending_show_runs_at_the_deadline_without_the_keyboard() {
        let now = Instant::now();
        let mut s = PendingShow::new(3);
        s.opened(1, &[(Some(1), 5)], now);
        assert_eq!(s.step(Some(9), now), ShowStep::Wait);
        assert_eq!(s.step(Some(9), a_second(now)), ShowStep::Show { raise: false }, "shown, and the keyboard stays where it is");
        assert_eq!(s.step(Some(5), now), ShowStep::Show { raise: true });
    }

    /// winit's focus_window presses Alt on Windows: the menu bar took the next keys typed.
    #[test]
    fn an_attach_raises_without_a_synthetic_alt() {
        let src = include_str!("tmux_tabs_ui.rs").split("#[cfg(test)]").next().unwrap();
        let from = src.find("fn tmux_show_window(").unwrap();
        let show = &src[from..from + src[from..].find("\n    }\n").unwrap()];
        assert!(show.contains("let Some(h) = self.view()") && show.contains("crate::platform::window::set_foreground(h)") && !show.contains(".focus_window()"), "{show}");
    }

    #[test]
    fn selecting_a_tab_sends_select_window_from_the_app() {
        let (mut shown, mut selected) = (None, None);
        let mut tick = |mine| focus_news(&mut shown, &mut selected, mine);
        assert_eq!(tick(Some((1, 10))), (Some(10), Some(1)), "a tab newly shown: the window and the pane");
        assert_eq!(tick(Some((1, 10))), (None, None), "a redraw sends nothing");
        assert_eq!(tick(Some((2, 10))), (None, Some(2)), "another pane of the same tab: the pane only");
        assert_eq!(tick(None), (None, None), "the keyboard is elsewhere");
        assert_eq!(tick(Some((2, 10))), (Some(10), Some(2)), "it comes back: both again");
    }

    #[test]
    fn raise_only_from_a_pane_of_the_same_controller() {
        let (gw, other) = (1, 2);
        assert!(raises(Some(gw), gw, false, false));
        assert!(!raises(Some(other), gw, false, false), "another host's tmux");
        assert!(!raises(None, gw, false, false), "a local shell, a gateway, or another program");
        assert!(!raises(Some(gw), gw, false, true), "the window has the keyboard already");
    }

    #[test]
    fn no_raise_with_focus_follows_mouse() {
        assert!(!raises(Some(1), 1, true, false));
    }

    /// Use Default Profile opens the tab New Tab would have opened without tmux, where it
    /// would and in the group it would join (`AD newTabAtIndex:didMakeSession:` runs the
    /// same launch with the same index and group, `iTermController.m:366-390`).
    #[test]
    fn use_default_profile_opens_the_plain_new_tab() {
        let src = include_str!("tmux_tabs_ui.rs").split("#[cfg(test)]").next().unwrap();
        let from = src.find("pub(super) fn tmux_new_answered(").unwrap();
        let answered = &src[from..from + src[from..].find("\n    }\n").unwrap()];
        assert!(answered.contains("LocalTab::End => self.new_tab_local(from)"), "{answered}");
        assert!(answered.contains("LocalTab::After => self.new_tab_after(from)"), "{answered}");
        let menu = include_str!("menu.rs");
        assert!(menu.contains("if self.tmux_new(false, true).is_none() {\n                    self.new_tab_local(self.active);"));
        assert!(menu.contains("self.tmux_new_as(false, true, LocalTab::After).is_none() {\n                    self.new_tab_after(self.active);"));
    }

    use super::*;
    use crate::warnings::Kind;

    /// I5: the answer's tmux tab takes the command's index (`IC:376`): none for New Tab, the
    /// next one for the alternate (`AD:3018-3035`) and for New Tab to the Right (`PT:15391`).
    #[test]
    fn the_new_tmux_tab_goes_where_the_command_puts_it() {
        assert_eq!(tmux_tab_index(LocalTab::End, 1, None), None);
        assert_eq!(tmux_tab_index(LocalTab::After, 1, None), Some(2));
        assert_eq!(tmux_tab_index(LocalTab::Beside(9), 1, Some(3)), Some(4));
        assert_eq!(tmux_tab_index(LocalTab::Beside(9), 1, None), None, "its tab closed since: where New Tab's goes");
    }

    /// Title bars take their height from a tmux tab's report, one per stacked pane.
    #[test]
    fn tmux_rows_leave_room_for_title_bars() {
        let vert = crate::margins::px(crate::margins::DEFAULT_TOP_BOTTOM as i64, 1.0);
        assert_eq!(tmux_rows(608.0, 16.0, vert, 22.0, 2), 35, "(608 - 2 * 22 - 4) / 16; the old 4 point pad gave 34");
        assert_eq!(tmux_rows(600.0, 16.0, vert, 22.0, 0), 37, "titles off: (600 - 4) / 16");
        assert_eq!(tmux_rows(10.0, 16.0, vert, 22.0, 3), 1, "never below one row");
    }

    /// 13c's tab close buttons: another click on a tab whose close question waits (queued or
    /// showing) asks nothing more; another tab or the window question still asks.
    #[test]
    fn a_waiting_tmux_close_question_is_not_asked_again() {
        use super::super::scripts_alerts::{waits, Ask, Then};
        fn same(ask: &Ask) -> impl Fn(&Then) -> bool + '_ {
            move |t| *t == ask.then
        }
        let mut queued = std::collections::VecDeque::new();
        queued.push_back(tmux_close_tab_ask(5, 2, 3));
        assert!(waits(None, &queued, same(&tmux_close_tab_ask(5, 2, 3))));
        assert!(!waits(None, &queued, same(&tmux_close_tab_ask(6, 2, 4))), "another tab asks");
        let window = tmux_close_window_ask(5, 2, false, 1).unwrap();
        assert!(!waits(None, &queued, same(&window)));
        assert!(waits(Some(&window), &std::collections::VecDeque::new(), same(&tmux_close_window_ask(5, 2, false, 1).unwrap())), "a showing question counts");
    }

    /// `possiblyTmuxValueForWindow:cancel:` (`AD:3788-3825`): the legacy key while it is
    /// silenced, else the window's or the tab's; permanently silenceable, Cancel last.
    #[test]
    fn tmux_new_question_follows_iterm2() {
        let a = tmux_new_ask(5, false, false, LocalTab::End);
        let (heading, text, buttons) = crate::tmux_edits::new_kind_question(false);
        assert_eq!((a.spec.heading.as_str(), a.spec.text.as_str(), a.spec.labels.clone()), (heading, text, buttons.map(String::from).to_vec()));
        assert_eq!(a.spec.id.as_deref(), Some("NoSyncNewTabFromTmuxOpensTmux"));
        assert_eq!((a.spec.kind, a.spec.cancel), (Kind::Permanent, Some(2)));
        assert_eq!(a.then, super::super::scripts_alerts::Then::TmuxNew { anchor: 5, window: false, local: LocalTab::End });
        assert_eq!(tmux_new_ask(5, true, false, LocalTab::End).spec.id.as_deref(), Some("NoSyncNewWindowFromTmuxOpensTmux"));
        assert_eq!(tmux_new_ask(5, true, true, LocalTab::End).spec.id.as_deref(), Some("NoSyncNewWindowOrTabFromTmuxOpensTmux"));
        assert_eq!(tmux_new_ask(5, false, true, LocalTab::End).spec.id.as_deref(), Some("NoSyncNewWindowOrTabFromTmuxOpensTmux"));
        // New Tab to the Right asks the same question, carrying its tab for the answer.
        let right = tmux_new_ask(5, false, false, LocalTab::Beside(9));
        assert_eq!((right.spec.id, right.then), (a.spec.id, super::super::scripts_alerts::Then::TmuxNew { anchor: 5, window: false, local: LocalTab::Beside(9) }));
    }

    /// Closing a window that holds tabs of two tmux sessions counts and detaches both; closing one
    /// session's last tab counts and detaches only that one (iTerm2 8647c2be2).
    #[test]
    fn detach_closes_every_tmux_session_in_the_window() {
        use super::scope_by_session;
        // Tabs in order: gateway 10's @0, gateway 20's @0 (ids repeat across sessions), 10's @3.
        let tabs = [(10, 0), (20, 0), (10, 3)];
        let whole = scope_by_session(tabs.into_iter(), None);
        assert_eq!(whole, vec![(10, vec![0, 3]), (20, vec![0])], "every session with a tab being closed, each with its own windows");
        assert_eq!(whole.iter().map(|(_, ws)| ws.len()).sum::<usize>(), 3);
        let one = scope_by_session(tabs.into_iter(), Some(20));
        assert_eq!(one, vec![(20, vec![0])], "the prompt counts only the tabs being closed");
        assert!(scope_by_session(tabs.into_iter(), Some(30)).is_empty());
        // Detach goes to each of them, not to whichever session the selected tab belongs to.
        let ui = include_str!("tmux_tabs_ui.rs");
        let answer = &ui[ui.find("fn tmux_close_answer(").unwrap()..];
        let answer = &answer[..answer.find("pub(super) fn tmux_finish_close").unwrap()];
        assert!(answer.contains("for (i, (gw, windows)) in scope.iter().enumerate()") && answer.contains("self.tmux_gateway_input(*gw, b\"\\x1b\", true)"));
    }

    #[test]
    fn with_tab_of_reaches_pending_windows_and_collapsed_arm_is_per_gateway() {
        let src = include_str!("tmux_tabs_ui.rs").split("#[cfg(test)]").next().unwrap();
        let with_tab = &src[src.find("fn with_tab_of(").unwrap()..];
        let with_tab = &with_tab[..with_tab.find("\n    ///").unwrap()];
        assert!(with_tab.contains("self.pending_windows"), "zoom-refresh before window open reaches the pending tab");
        assert!(src.contains("t.collapsed_armed = true"), "arming is per gateway");
        assert!(src.contains("Action::Refused(text) => self.show_toast(&text)"));
        let actions = &src[src.find("fn tmux_actions(").unwrap()..];
        let actions = &actions[..actions.find("\n    ///").unwrap()];
        assert!(actions.contains("self.relayout_from(has_relayout.then_some(gw))"));
        assert!(!actions.contains("self.fit_bar_change()") && !actions.contains("self.tmux_report_sizes("));
    }

    #[test]
    fn single_pane_tab_peer_switch_and_teardown_update_tab_in_place() {
        // Peer switch in a single-pane tab: kept is empty, buried holds the swapped-out pane (10).
        let anchor = relayout_tab_anchor(&[], &[(0, 10)], &[]).expect("buried pane anchors tab");
        assert_eq!(anchor, 10);
        let mut tab = Tab::new(1, Layout::new(10), 10);
        let focus = crate::workgroup_peers::focus_after_peer_relayout(10, &[20], &[20], 20, &|a, b| (a == 10 && b == 20));
        assert_eq!(focus, 20);
        relayout_replace_existing_tab(&mut tab, Layout::new(20), Node::Leaf { w: 80, h: 24, x: 0, y: 0, pane: Some(20) }, Vec::new(), Vec::new(), None, 10, focus);
        assert_eq!(tab.layout.panes(), vec![20]);
        assert_eq!(tab.focused(), 20);
        assert!(!tab.has_pane(10), "buried peer leaves the old single-pane tab cleanly");

        // Teardown with a parked leader in a single-pane tab: gone holds the removed peer (20).
        let teardown_anchor = relayout_tab_anchor(&[], &[], &[20]).expect("removed pane anchors tab");
        assert_eq!(teardown_anchor, 20);
        let teardown_focus = crate::workgroup_peers::focus_after_peer_relayout(20, &[10], &[10], 10, &|_, _| false);
        assert_eq!(teardown_focus, 10);
        relayout_replace_existing_tab(&mut tab, Layout::new(10), Node::Leaf { w: 80, h: 24, x: 0, y: 0, pane: Some(10) }, Vec::new(), Vec::new(), None, 20, teardown_focus);
        assert_eq!(tab.layout.panes(), vec![10]);
        assert_eq!(tab.focused(), 10);
        assert!(!tab.has_pane(20), "removed pane leaves tab before close_pane so the tab stays open");

        let relayout_src = include_str!("tmux_tabs_ui.rs").split("fn tmux_relayout(").nth(1).unwrap();
        assert!(relayout_src.contains("relayout_tab_anchor(&kept_ids, &bury, &gone)"));
        assert!(relayout_src.contains("is_active_tab_focused(&self.tabs, self.active, *id)"));
    }

    #[test]
    fn returning_peer_restores_filter_only_in_active_pane_of_active_tab() {
        let t0 = Tab::new(1, Layout::new(10), 10);
        let t1 = Tab::new(2, Layout::new(20), 20);
        let tabs = vec![t0, t1];
        assert!(is_active_tab_focused(&tabs, 0, 10));
        assert!(!is_active_tab_focused(&tabs, 0, 20), "background tab's focused pane is not the active tab");
        assert_eq!(crate::workgroup_peers::filter_to_restore_on_adopt(Some("err".into()), is_active_tab_focused(&tabs, 0, 20)), None);
        assert_eq!(crate::workgroup_peers::filter_to_restore_on_adopt(Some("err".into()), is_active_tab_focused(&tabs, 0, 10)).as_deref(), Some("err"));
    }
}
