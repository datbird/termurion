//! Window arrangements in the window: saving (Window > Arrangements), restoring, and the
//! Duplicate Window that rebuilds a window from its own snapshot.

use super::*;
use crate::arrangement::{self, ProfileChoice, Value, WindowFacts};
use crate::arrangements::{self, Store as Arrangements};
use crate::prompt_ui::{PromptResult, PromptWindow};

/// Lines of a session's contents kept in a file "with contents" (iTerm2's
/// maxHistoryLinesToRestore default).
/// A session's relative-timestamp baseline in its arrangement (`SESSION_ARRANGEMENT_TIMESTAMP_BASELINE`, `PS:333`).
pub(super) const TIMESTAMP_BASELINE_KEY: &str = "Timestamp Baseline";

/// The baseline a saved session carries: a finite time after zero, as a float or a whole number.
fn baseline_of(session: &Value) -> Option<f64> {
    let v = session.get(TIMESTAMP_BASELINE_KEY)?;
    let b = v.as_float().or_else(|| v.as_integer().map(|i| i as f64))?;
    (b.is_finite() && b > 0.0).then_some(b)
}

const CONTENT_LINES: usize = 20_000;

/// What a snapshot keeps of each session's text: nothing, plain text (a file saved "with
/// contents"), or styled text capped at N lines (session restoration).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Contents {
    None,
    Plain,
    Styled(usize),
    /// No text, but the host session (restoration with contents off).
    KeysOnly,
    /// A session archive (13q Task 8): every line of styled text up to `ARCHIVE_LINES`, no host
    /// session, cookie, conductor or chat reference (`PT:4636-4682`).
    Archive,
}

/// The most lines a session archive keeps: the restoration cap (13q P10), so a huge history
/// cannot freeze the UI at the close.
pub(super) const ARCHIVE_LINES: usize = 10_000_000;

/// The keys `session_value` writes for a pane's conductors, with the host key (`PS:7333-7337`,
/// `PS:7424-7425`): the innermost's JSON (its chain comes with it), its dcs id and the parser
/// tree of the chain.
pub(super) fn conductor_keys(c: &crate::conductor::Conductor) -> Vec<(String, Value)> {
    use crate::ssh_recovery::{CONDUCTOR_KEY, DCS_ID_KEY, TREE_KEY};
    let tree = serde_json::to_string(&c.tree()).unwrap_or_default();
    vec![(CONDUCTOR_KEY.into(), Value::String(c.json())), (DCS_ID_KEY.into(), Value::String(c.setup.dcs_id.clone())), (TREE_KEY.into(), Value::String(tree))]
}

/// What a saved session gives back of its conductors: the JSON, the dcs id and the parser tree,
/// only when the pane re-attaches to its hosted session (`attach`; a fresh restore has no ssh
/// process any more). The saved text is untrusted: a size past the caps, an id with controls,
/// a tree Termurion would not have saved or a conductor that does not read gives None.
pub(super) fn conductor_restore(attach: bool, v: &Value) -> Option<(String, String, crate::ssh_recovery::Tree)> {
    use crate::ssh_recovery::{CONDUCTOR_KEY, DCS_ID_KEY, TREE_KEY};
    if !attach {
        return None;
    }
    let json = v.get(CONDUCTOR_KEY)?.as_str()?;
    let dcs_id = v.get(DCS_ID_KEY)?.as_str()?;
    let tree = v.get(TREE_KEY)?.as_str()?;
    if json.len() > crate::conductor::JSON_MAX || dcs_id.len() > 256 || dcs_id.chars().any(char::is_control) || tree.len() > 64 * 1024 {
        return None;
    }
    let tree: crate::ssh_recovery::Tree = serde_json::from_str(tree).ok()?;
    if !tree.valid() || crate::conductor::Conductor::from_json(json).is_none() {
        return None;
    }
    Some((json.to_string(), dcs_id.to_string(), tree))
}

/// The conductors a session saved, for the session that re-attached to its host.
pub(super) fn saved_conductor(session: &Value) -> Option<(String, String, crate::ssh_recovery::Tree)> {
    conductor_restore(super::restore_ui::attach_key(session).is_some(), session)
}

/// Whether a session was saved as an ssh session (F27), which lets its reattached pane recover.
pub(super) fn saved_ssh_session(session: &Value) -> bool {
    session.get(crate::ssh_recovery::SESSION_KEY).and_then(|v| v.as_bool()) == Some(true)
}

/// The pane's chat reference and stable id go into a session table only when the snapshot is
/// session restoration; a saved arrangement, a file or a duplicate carries neither.
pub(super) fn carry_ids(t: &mut toml::Table, contents: Contents, reference: &str, stable_id: &str, fx_pick: Option<&str>) {
    if contents.restoring() {
        arrangement::save_reference(t, reference);
        arrangement::save_stable_id(t, stable_id);
        arrangement::save_fx_pick(t, fx_pick);
    }
}

impl Contents {
    /// Session restoration (not a saved arrangement, a file or a duplicate): the only snapshots
    /// that carry a pane's chat reference.
    pub(super) fn restoring(self) -> bool {
        matches!(self, Contents::Styled(_) | Contents::KeysOnly)
    }
}

/// What a Save Window Arrangement window saves.
#[derive(Clone, Debug)]
pub(super) enum SaveWhat {
    /// Every window.
    All,
    /// The window used last.
    Window,
    /// Only these tabs (ids) of a window: Save Group as Window Arrangement
    /// (`PT saveTabGroupAsWindowArrangement:`, `PT:9782-9796`); the bool strips parent keys
    /// when saving a sub-group.
    Tabs(WindowId, Vec<u64>, bool),
    /// Selected tabs (ids) of a window (`PT saveSelectedTabsAsWindowArrangement:`): keeps a
    /// group only when every member is saved, and promotes a whole sub-group without its parent.
    SelectedTabs(WindowId, Vec<u64>),
}

/// The working folder a saved arrangement keeps for a pane. A pane whose folder came from a
/// framing conductor (`App::remote_text`) holds a folder the remote wrote, and a restore forces
/// the saved folder as the LOCAL start folder, so it saves none (the restored pane uses its
/// profile's start folder); an ssh-profile pane keeps a POSIX one, as its session restores
/// remotely, but never a drive path (the restored ssh.exe would start in that LOCAL folder).
fn saved_cwd(remote_text: bool, ssh_profile: bool, cwd: Option<&str>) -> Option<String> {
    if remote_text && (!ssh_profile || cwd.is_some_and(|c| crate::platform::paths::windows_local_path(c).is_some())) {
        return None;
    }
    cwd.map(arrangement::saved_folder)
}

impl App {
    pub(super) fn arrangements(&self) -> Arrangements {
        Arrangements::from_values(self.globals.get(arrangements::ARRANGEMENTS_KEY).as_ref(), self.globals.get(arrangements::DEFAULT_KEY).as_ref())
    }

    pub(super) fn put_arrangements(&mut self, s: &Arrangements) {
        let (all, default) = s.to_values();
        self.globals.set(arrangements::ARRANGEMENTS_KEY, all.unwrap_or_else(|| Value::Table(Default::default())));
        self.globals.set(arrangements::DEFAULT_KEY, default.unwrap_or_else(|| Value::String(String::new())));
        self.save_globals();
        self.menus_dirty = true;
        self.jump_list_due = true;
        self.sync_checks();
    }

    /// One buried member's session table for a workgroup descriptor (Task 9): the session's own value,
    /// which never carries a descriptor of its own.
    pub(super) fn session_value_for_restore(&self, id: PaneId, contents: Contents) -> Value {
        self.session_value(id, contents)
    }

    /// One session's table.
    fn session_value(&self, id: PaneId, contents: Contents) -> Value {
        let Some(p) = self.panes.get(&id) else { return Value::Table(Default::default()) };
        let s = p.own();
        let grid = s.term().grid();
        let mut profile: toml::Table = self.store.get(&p.profile).map(|pr| pr.values.clone().into_iter().collect()).unwrap_or_default();
        // What the session's prompt was answered stays in its saved command and folder.
        if let Some(answers) = self.param_answers_of(id) {
            super::session_params_app::keep_answers(&mut profile, answers);
        }
        // OSC 7 reports "/C:/x"; the arrangement keeps a folder a shell can start in.
        let ssh_profile = self.store.get(&p.profile).is_some_and(crate::profile::is_ssh);
        let cwd = saved_cwd(self.remote_text(id), ssh_profile, s.shell().cwd.as_deref());
        let mut v = arrangement::session(grid.columns() as u16, grid.screen_lines() as u16, profile, &id.to_string(), cwd.as_deref());
        // The folder the shell first started in, which a restored pane's restart reuses (P9).
        if let (Some(start), Some(t)) = (arrangement::saved_start(p.start_dir.as_deref(), self.remote_text(id)), v.as_table_mut()) {
            t.insert(arrangement::START_KEY.into(), Value::String(start));
        }
        // Saved with contents (a file, restoration), not for a duplicate: that counts as new.
        if contents != Contents::None {
            arrangement::write_session_created(&mut v, p.original_creation());
        }
        let saved = match contents {
            Contents::None => None,
            Contents::Plain => Some((arrangement::CONTENTS_KEY, crate::restore_state::cap_lines(&s.restorable_text(), CONTENT_LINES).to_string())),
            Contents::Styled(_) | Contents::Archive => {
                let n = if let Contents::Styled(n) = contents { n } else { ARCHIVE_LINES };
                let (text, (row, col)) = crate::styled_copy::sgr_restorable(&s);
                let capped = crate::restore_state::cap_lines(&text, n);
                let (kept_abs, fallback_offset) = crate::styled_copy::restorable_abs_lines(&s, &text, capped);
                if let Some(t) = v.as_table_mut() {
                    let mut c = toml::Table::new();
                    c.insert("Row".into(), Value::Integer(row as i64));
                    c.insert("Column".into(), Value::Integer(col as i64));
                    t.insert(arrangement::CURSOR_KEY.into(), Value::Table(c));
                    // A running program's scroll region comes back with the program (main screen only).
                    let term = s.term();
                    let region = term.scroll_region();
                    if contents.restoring()
                        && !term.mode().contains(alacritty_terminal::term::TermMode::ALT_SCREEN)
                        && let Some(r) = arrangement::scroll_region_value((region.start.0.max(0) as usize, region.end.0.max(0) as usize), grid.screen_lines())
                    {
                        t.insert(arrangement::SCROLL_REGION_KEY.into(), r);
                    }
                    let keeps_unplaced = contents.restoring() && self.globals.bool("RunJobsInServers");
                    crate::restore_state::save_kitty_mapped(t, &s.kitty, &kept_abs, fallback_offset, keeps_unplaced);
                }
                Some((arrangement::STYLED_KEY, capped.to_string()))
            }
            Contents::KeysOnly => None,
        };
        if contents.restoring()
            && let Some(t) = v.as_table_mut()
        {
            crate::restore_state::save_bidi_state(t, s.bidi_explicit, s.bidi_dir());
            crate::restore_state::save_progress(t, s.progress);
            crate::restore_state::save_tab_status(t, &s.tab_status);
            let snooze = s.tab_status.is_active().then(|| self.snoozes.arrangement_value(id, s.tab_status_gen)).flatten();
            crate::restore_state::save_snooze(t, snooze);
            crate::restore_state::save_captured(t, &s.captured_state());
            crate::restore_state::save_dnd(t, s.dnd.registration());
            // Only with contents: a saved arrangement or a duplicate is a new session, which must not
            // offer to resume a conversation another session is still running.
            crate::restore_state::save_agent_conversation(t, self.agent_resume.conversation(id), &s.shell().job_ancestors);
        }
        drop(s);
        if let (Some((key, text)), Some(t)) = (saved, v.as_table_mut()) {
            t.insert(key.into(), Value::String(text));
        }
        // A gateway saved with its contents says so, with its tmux session (`PS:7912-7920`).
        if let Some(g) = self.tmux.get(&id).and_then(|t| saved_gateway(t.ctl.session.as_ref(), &t.dcs_id, contents)) {
            arrangement::mark_tmux_gateway(&mut v, &g);
        }
        // An archived pane comes back archived (13q final fix 4): the next launch never starts
        // the shell of the profile an archive file embeds; Restart does, under the trust rules.
        if p.archived {
            crate::archive::mark_archived(&mut v);
        }
        // A pane a restore built idle comes back idle from every later restore (13y2 final review I1).
        save_idle_mark(p, &mut v);
        // A browser pane keeps its URL, sanitized and bounded, and nothing of the page: no cookies,
        // no content. A Dev Null pane keeps none (it keeps no history).
        if let (Some(io), Some(t)) = (p.browser_io().filter(|io| !io.dev_null), v.as_table_mut()) {
            if let Some(url) = crate::browser::arrangement_url(&io.url) {
                t.insert(crate::browser::URL_KEY.into(), Value::String(url));
            }
            // The link target (`PS:7340`), bounded and clean; no cookies, form data or page color.
            if let Some(target) = io.target.as_deref().and_then(crate::browser_restore::target_text) {
                t.insert(crate::browser_restore::TARGET_KEY.into(), Value::String(target));
            }
        }
        if let Some(t) = v.as_table_mut() {
            // PS:1920: every session saves its lock.
            t.insert("Locked".into(), Value::Boolean(p.locked));
            // The relative timestamps' baseline (`PS:7339`, written when one is set).
            if let Some(b) = self.ts_baseline.get(&id).copied().filter(|b| *b != 0.0) {
                t.insert(TIMESTAMP_BASELINE_KEY.into(), Value::Float(b));
            }
            t.extend(self.clippings_table(id));
            // The session note, shown or not (`PS:8422`).
            if let Some(v) = crate::notes::arrangement_value(&p.session_note, self.session_notes.get(id)) {
                t.insert(crate::notes::ARRANGEMENT_KEY.into(), v);
            }
            // The workgroup toolbar toggles, written only when on (`PS:7445-7462`).
            if p.auto_send_clippings {
                t.insert(crate::workgroup::AUTO_SEND_KEY.into(), Value::Boolean(true));
            }
            if p.auto_request_review {
                t.insert(crate::workgroup::AUTO_REQUEST_KEY.into(), Value::Boolean(true));
            }
            t.extend(self.inline_table(id));
            // Session restoration keeps the pane's chat reference, so a chat's link survives a
            // relaunch; a saved arrangement, a file or a duplicate never carries it.
            carry_ids(t, contents, &p.session_guid, &p.stable_id, p.fx_pick.as_deref());
        }
        // A session that runs ssh saved without contents (an arrangement, Duplicate Tab): the
        // hops to reconnect through, each with its directory (`PS:7342-7347`), as Duplicate
        // Session takes them (`reconnect_hops`: vouched and validated, final review I1).
        // Restoration with contents keeps the conductor itself instead (F16).
        if let (Contents::None | Contents::Plain, Some(hops), Some(t)) = (contents, p.conductor.as_deref().and_then(|c| c.reconnect_hops()), v.as_table_mut())
            && self.store.get(&p.profile).is_some_and(crate::profile::is_ssh) {
                t.insert(crate::ssh_jumps::PENDING_JUMPS_KEY.into(), crate::ssh_jumps::jumps_value(&hops));
            }
        // Session restoration: the host session, so a later launch can take the shell back.
        if let (Contents::Styled(_) | Contents::KeysOnly, Some((host_id, offset)), Some(pid), Some(t)) = (contents, p.host_session().filter(|_| p.exited.is_none()), p.shell_pid(), v.as_table_mut()) {
            t.insert(crate::restore_state::HOST_KEY.into(), super::restore_ui::host_key_value(host_id, pid, offset));
            save_remote_mark(p, t);
            // The shell's cookie, so it still works when the shell is taken back (`PS:7395-7396`).
            // Decision (Task 6): saved only under this gate (session restoration of a hosted
            // pane, never a saved arrangement), the write-side twin of `attach_pane` re-adding a
            // cookie only for a shell it took back; a new shell in its place gets a fresh one.
            if let Some(c) = &p.cookie {
                t.insert(crate::session_env::REUSABLE_COOKIE_KEY.into(), Value::String(c.clone()));
            }
            // An ssh session keeps its conductors and the parser tree beside the host key, so
            // the reattached pane resumes framing (F16: the same gate as the host key).
            if let Some(c) = p.conductor.as_deref() {
                t.extend(conductor_keys(c));
            }
            if p.was_ssh_session() {
                t.insert(crate::ssh_recovery::SESSION_KEY.into(), Value::Boolean(true));
            }
        }
        v
    }

    /// The current window as an arrangement window table. A loaded Instant Replay
    /// recording's pane is left out (iTerm2 never restores one); a tab or window with
    /// nothing else is left out whole (None).
    pub(super) fn snapshot_window(&self, contents: Contents) -> Option<Value> {
        self.snapshot_tabs(contents, None, true, true, true)
    }

    /// The window as Duplicate Window copies it: no session carries a workgroup descriptor, so the
    /// copy never adopts the original's instance (P9).
    pub(super) fn snapshot_window_copy(&self) -> Option<Value> {
        self.snapshot_tabs(Contents::None, None, false, false, false)
    }

    /// A tmux tab: its panes are a tmux window's (`PTYTab isTmuxTab`).
    fn is_tmux_tab(&self, t: &Tab) -> bool {
        tab_is_tmux(&t.layout.tree().leaves(), &self.panes)
    }

    /// A tab's panes without a loaded recording's (None when nothing else is left).
    fn kept_tree(&self, t: &Tab) -> Option<crate::layout::Tree<PaneId>> {
        t.layout.tree().retain(&mut |id| !self.panes.get(id).is_some_and(|p| p.dvr.read_only))
    }

    /// One tab's table: its panes' sessions laid out in the content area.
    /// `workgroups`: the shown member of a workgroup's peer group saves its descriptor (a saved
    /// arrangement and session restoration); a duplicate and an archive carry none (P9).
    fn tab_value(&self, t: &Tab, tree: &crate::layout::Tree<PaneId>, contents: Contents, selected: bool, workgroups: bool) -> Value {
        let area = self.content_area();
        let active = tree.leaves().iter().position(|p| **p == t.focused());
        let session_for = |id: PaneId| {
            let mut v = self.session_value(id, contents);
            if let (true, Some(d), Some(tbl)) = (workgroups, self.workgroup_descriptor(id, contents), v.as_table_mut()) {
                tbl.insert(arrangement::WORKGROUP_KEY.into(), d);
            }
            v
        };
        let tree = tree.clone().map(&mut |id| session_for(id));
        // "Title Override" is the format, unevaluated (`PTYTab.m:3916`).
        let mut tab_val = arrangement::tab(arrangement::node_with_active(&tree, area.w as f64, area.h as f64, active), selected, t.title.as_deref(), t.pinned, t.group.as_ref());
        if !t.floats.is_empty() {
            let pane_area = self.pane_area_for(t);
            let mut float_records = Vec::new();
            for f in &t.floats.list {
                if self.panes.get(&f.pane).is_some_and(|p| p.dvr.read_only) {
                    continue;
                }
                let metrics = self.float_metrics(t, f);
                let frame = f.rect(pane_area, metrics);
                let saved_frame = f.maximized.map(|s| metrics.rect_in(pane_area, s, false));
                float_records.push(arrangement::float_record(&arrangement::FloatRecord {
                    frame,
                    container: (pane_area.w, pane_area.h),
                    desired_grid: f.desired_grid,
                    saved_frame,
                    session: session_for(f.pane),
                    active: f.pane == t.focused(),
                    title_bar: f.title_bar,
                }));
            }
            arrangement::write_tab_floats(&mut tab_val, float_records, t.floats.hidden);
        }
        tab_val
    }

    /// The tab at `at` as an arrangement tab table without its contents, as Duplicate Tab
    /// copies it (`PTYTab arrangementForDuplication`); None when it holds only a loaded
    /// recording.
    pub(super) fn snapshot_tab(&self, at: usize) -> Option<Value> {
        let t = self.tabs.get(at)?;
        let tree = self.kept_tree(t)?;
        Some(self.tab_value(t, &tree, Contents::None, false, false))
    }

    /// The current window as an arrangement window table holding only the tabs `only` names
    /// (ids; None: every tab). With `no_tmux` its tmux tabs stay out (`PT:4654-4664`): their
    /// state is on the tmux server, and a window of only tmux tabs gives None. `this_window` is
    /// false when the table describes tabs, not this window (Duplicate Window, a tab group): the
    /// window's Lock Location stays out of it.
    /// The tabs kept by `snapshot_tabs` (matching `only`, `no_tmux`, and `kept_tree`), in window order.
    fn kept_tabs(&self, only: Option<&[u64]>, no_tmux: bool) -> Vec<(usize, &Tab, crate::layout::Tree<PaneId>)> {
        self.tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| only.is_none_or(|ids| ids.contains(&t.id)))
            .filter(|(_, t)| tab_encoded(self.is_tmux_tab(t), no_tmux))
            .filter_map(|(i, t)| self.kept_tree(t).map(|tree| (i, t, tree)))
            .collect()
    }

    fn snapshot_tabs(&self, contents: Contents, only: Option<&[u64]>, workgroups: bool, no_tmux: bool, this_window: bool) -> Option<Value> {
        let kept = self.kept_tabs(only, no_tmux);
        if kept.is_empty() {
            return None;
        }
        // The selected tab, or the first kept one when it was a recording's.
        let selected = kept.iter().position(|(i, _, _)| *i == self.active).unwrap_or(0);
        let tabs: Vec<Value> = kept.iter().enumerate().map(|(n, (_, t, tree))| self.tab_value(t, tree, contents, n == selected, workgroups)).collect();
        let first = kept[0].2.leaves().first().map(|p| **p);
        Some(self.window_table(tabs, selected, first, this_window))
    }

    /// The current window's table around `tabs`: its frame, style, title, locks and the rest.
    /// `first` is the pane whose profile gives the window's size units.
    fn window_table(&self, tabs: Vec<Value>, selected: usize, first: Option<PaneId>, this_window: bool) -> Value {
        let (x, y, w, h) = self.gpu.as_ref().map_or((0.0, 0.0, 0.0, 0.0), |g| {
            let p = g.window.outer_position().unwrap_or_default();
            let s = g.window.outer_size();
            arrangement::saved_frame((p.x, p.y), (s.width, s.height), g.window.is_minimized().unwrap_or(false))
        });
        let profile = first.and_then(|id| self.panes.get(&id)).and_then(|p| self.store.get(&p.profile)).unwrap_or_else(|| self.store.default_profile());
        let facts = WindowFacts {
            x,
            y,
            w,
            h,
            style: self.win_style,
            selected_tab: selected,
            // The title format, unevaluated (`PT:4586`).
            title: self.win_title.clone(),
            size_locked: self.win_locks.size,
            layout_locked: self.win_locks.layout,
            // What the units popups store: -1 for cells, not the schema's default 100.
            percent: {
                let (w, h) = crate::frames::profile_percents(profile);
                crate::frames::saved_percents(w, h)
            },
            cells: (profile.int("Columns").clamp(1, 1000) as u16, profile.int("Rows").clamp(1, 1000) as u16),
            use_transparency: Some(self.win_transparency.on),
        };
        let mut w = arrangement::window(facts, tabs);
        if let Some(t) = w.as_table_mut() {
            crate::toolbelt::write_arrangement(t, &self.toolbelt_arranged());
            crate::lock_location::stamp(t, self.loc_lock.as_ref(), this_window);
            if this_window {
                arrangement::write_tab_bar_order(t, crate::tab_bar_order::SavedOrder { group: self.tab_bar_order.mode, sort: self.tab_bar_order.sort, reversed: self.tab_bar_order.reversed });
                arrangement::write_rich_tab_content(t, &self.tab_content_profile);
            }
        }
        if let (Some(h), Some(t)) = (&self.hotkey, w.as_table_mut()) {
            t.insert(arrangement::HOTKEY_WINDOW_KEY.into(), Value::Boolean(true));
            t.insert(arrangement::HOTKEY_GUID_KEY.into(), Value::String(h.guid.clone()));
        }
        w
    }

    /// One session as an archive's window table (`PT:4636-4682`, the arrangement of a single
    /// session): a window with one tab holding the pane alone, its whole history styled, no host
    /// session. None when the pane is gone or a loaded recording's.
    pub(super) fn snapshot_session(&self, id: PaneId) -> Option<Value> {
        let p = self.panes.get(&id).filter(|p| !p.dvr.read_only)?;
        let tab = Tab::new(0, Layout::new(id), id);
        let tree = crate::layout::Tree::Leaf(id);
        let tabs = vec![self.tab_value(&tab, &tree, Contents::Archive, true, false)];
        let (cols, rows) = p.own_size();
        let (cols, rows) = (cols as u16, rows as u16);
        let mut window = self.window_table(tabs, 0, Some(id), false);
        if let Some(t) = window.as_table_mut() {
            t.remove(arrangement::HOTKEY_GUID_KEY);
        }
        Some(crate::archive::archive_window(window, cols, rows))
    }

    /// Every window, by number. `state` is the saved state for restoration: each window table then
    /// carries its virtual desktop (arrangements never do).
    pub(super) fn snapshot_all(&mut self, contents: Contents, state: bool) -> Vec<Value> {
        let back = self.current_window();
        let ids: Vec<WindowId> = self.registry.order().into_iter().filter_map(|k| self.window_id_of_key(k)).collect();
        let mut out = Vec::new();
        for id in ids {
            if self.enter(id) {
                let desktop = if state && self.globals.bool(crate::desktops::RESTORE_KEY) {
                    self.desktop_handle().and_then(|h| {
                        self.desktops().filter(|m| m.supports_per_space_restore()).and_then(|m| m.window_desktop(h))
                    })
                } else {
                    None
                };
                if let Some(mut w) = self.snapshot_window(contents) {
                    crate::desktops::stamp(&mut w, desktop);
                    out.push(w);
                }
            }
        }
        if let Some(b) = back {
            self.enter(b);
        }
        out
    }

    /// Window > Arrangements > Save Window Arrangement (all windows) or Save Current Window
    /// as Arrangement.
    pub(super) fn open_save_arrangement(&mut self, event_loop: &ActiveEventLoop, all: bool) {
        self.open_save_arrangement_for(event_loop, if all { SaveWhat::All } else { SaveWhat::Window });
    }

    /// The arrangement name window, saving `what` on OK.
    pub(super) fn open_save_arrangement_for(&mut self, event_loop: &ActiveEventLoop, what: SaveWhat) {
        if let Some((w, _)) = &self.arrange_prompt {
            return w.focus();
        }
        let taken: Vec<String> = self.arrangements().names().iter().map(|s| s.to_string()).collect();
        let (date, time, secs) = arrangement::date_names(crate::prompt_ui::local_time());
        let name = arrangements::unique_name(&date, &time, &secs, &taken);
        let Some(g) = self.gpu.as_ref() else { return };
        match PromptWindow::open(event_loop, &g.shared(), "Save Window Arrangement", "Name for saved window arrangement:", &name) {
            Ok(w) => self.arrange_prompt = Some((w.with_extra("Save to File with Contents...").refuse_blank(), what)),
            Err(e) => self.banners.set("window", format!("Could not open the window: {e}")),
        }
    }

    /// Events for the save window. False when `window` is not it.
    pub(super) fn arrange_prompt_event(&mut self, window: WindowId, event: &WindowEvent) -> bool {
        let Some((w, what)) = self.arrange_prompt.as_mut() else { return false };
        if w.id() != window {
            return false;
        }
        let what = what.clone();
        match event {
            WindowEvent::CloseRequested => self.arrange_prompt = None,
            WindowEvent::RedrawRequested => match w.redraw() {
                PromptResult::Open => {}
                PromptResult::Cancel => self.arrange_prompt = None,
                PromptResult::Ok(name) => {
                    self.arrange_prompt = None;
                    self.save_arrangement(&arrangements::clean_name(&name), &what);
                }
                PromptResult::Extra(name) => {
                    self.arrange_prompt = None;
                    self.save_arrangement_file(&arrangements::clean_name(&name), &what);
                }
            },
            other => {
                w.event(other);
            }
        }
        true
    }

    fn save_arrangement(&mut self, name: &str, what: &SaveWhat) {
        if name.is_empty() {
            return;
        }
        if let Some(w) = self.last_window {
            self.enter(w);
        }
        if self.arrangements().get(name).is_some() && !yes_no(self.hwnd(), "Replace Existing Saved Window Arrangement?", "There is an existing saved window arrangement with this name. Would you like to replace it with the current arrangement?") {
            return;
        }
        self.store_what(name, what);
    }

    /// The window tables `what` names (`save_arrangement` has entered the window used last).
    fn snapshots(&mut self, what: &SaveWhat, contents: Contents) -> Vec<Value> {
        match what {
            SaveWhat::All => self.snapshot_all(contents, false),
            SaveWhat::Window => self.snapshot_window(contents).into_iter().collect(),
            SaveWhat::Tabs(window, ids, strip_parent) => {
                if self.enter(*window) {
                    let mut snap = self.snapshot_tabs(contents, Some(ids), true, false, false);
                    if *strip_parent
                        && let Some(Value::Table(wt)) = &mut snap
                        && let Some(Value::Array(tabs)) = wt.get_mut("Tabs")
                    {
                        for t in tabs.iter_mut() {
                            *t = arrangement::arrangement_removing_parent(t);
                        }
                    }
                    snap.into_iter().collect()
                } else {
                    Vec::new()
                }
            }
            SaveWhat::SelectedTabs(window, ids) => {
                if self.enter(*window) {
                    let surviving: Vec<u64> = self.tabs.iter().filter(|t| ids.contains(&t.id)).map(|t| t.id).collect();
                    if surviving.is_empty() {
                        return Vec::new();
                    }
                    let mut snap = self.snapshot_tabs(contents, Some(&surviving), true, false, false);
                    let indices: Vec<usize> = self.kept_tabs(Some(&surviving), false).into_iter().map(|(i, _, _)| i).collect();
                    let groups = self.group_order();
                    let parents = self.parent_order();
                    let actions = crate::tab_menu::group_move_actions(&indices, &groups, &parents);
                    if let Some(Value::Table(wt)) = &mut snap
                        && let Some(Value::Array(tabs)) = wt.get_mut("Tabs")
                    {
                        for (t, action) in tabs.iter_mut().zip(actions) {
                            match action {
                                crate::tab_menu::GroupMoveAction::NotGrouped | crate::tab_menu::GroupMoveAction::KeepGroup => {}
                                crate::tab_menu::GroupMoveAction::LeaveParentGroup => {
                                    *t = arrangement::arrangement_removing_parent(t);
                                }
                                crate::tab_menu::GroupMoveAction::LeaveGroup => {
                                    *t = arrangement::arrangement_removing_group(t);
                                }
                            }
                        }
                    }
                    snap.into_iter().collect()
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// Saves every window, or the current one, as arrangement `name`, replacing one of that
    /// name without asking (the Python API's path, `IC:493-523`).
    pub(super) fn store_arrangement(&mut self, name: &str, all: bool) {
        self.store_what(name, if all { &SaveWhat::All } else { &SaveWhat::Window });
    }

    /// Saves `what` as arrangement `name`, replacing one of that name.
    fn store_what(&mut self, name: &str, what: &SaveWhat) {
        let windows = self.snapshots(what, Contents::None);
        let mut store = self.arrangements();
        store.save(name, windows);
        self.put_arrangements(&store);
    }

    fn save_arrangement_file(&mut self, name: &str, what: &SaveWhat) {
        if let Some(w) = self.last_window {
            self.enter(w);
        }
        let windows = self.snapshots(what, Contents::Plain);
        let Some(path) = crate::localfs::save_file(rfd::FileDialog::new().set_title("Save Arrangement with Contents").set_file_name(format!("{name}.itermarrangement")).add_filter("Arrangement", &["itermarrangement", "iterm2arrangement"])) else { return };
        match arrangement::to_plist(&windows).and_then(|b| crate::localfs::write(&path, b).map_err(|e| e.to_string())) {
            Ok(()) => self.banners.clear("arrangement"),
            Err(e) => self.banners.set_clearing("arrangement", format!("Could not save {}: {e}", path.path().display())),
        }
        self.redraw();
    }
}

/// A Yes and No question; true for Yes.
pub(super) fn yes_no(owner: Option<isize>, title: &str, text: &str) -> bool {
    crate::platform::dialog::message(owner, title, text, crate::platform::dialog::Kind::AskYesNo) == crate::platform::dialog::Answer::Yes
}

/// The bad folder announcement's id: iTerm2 reuses the missing-profile identifier
/// (`iTermNaggingControllerArrangementProfileMissingIdentifier`, `NC:281`).
pub(super) const BAD_FOLDER_BAR: &str = "ThisProfileNoLongerExists";
pub(super) const DONT_WARN_AGAIN: &str = "Don\u{2019}t Warn Again";
pub(super) const REPAIR: &str = "Repair";
pub(super) const BAD_FOLDER_BUTTONS: [&str; 2] = [DONT_WARN_AGAIN, REPAIR];
/// Don't Warn Again's setting (`ASM:780-781`).
pub(super) const BAD_FOLDER_KEY: &str = "NoSyncSuppressBadPWDInArrangementWarning";
/// Keeps "iTerm2": the bug was iTerm2's, and such arrangements come from iTerm2.
pub(super) const BROKEN_PROFILE: &str = "This arrangement\u{2019}s profile is missing. This could be due to a bug in iTerm2 version 3.5.7, which caused profiles to be corrupted in saved arrangements.";
pub(super) const BROKEN_PROFILE_BAR: &str = "ArrangementMissingProfile";
pub(super) const ASSIGN_PROFILE: &str = "Assign Profile";
/// The broken profile announcement's buttons: Assign Profile only when there is a named
/// arrangement to write the choice back to (iTerm2's would write under a nil name).
pub(super) fn broken_profile_buttons(named: bool) -> &'static [&'static str] {
    if named { &[ASSIGN_PROFILE] } else { &[] }
}
/// Where a restored session came from when Assign Profile can save back to it: the arrangement's
/// name and the session's GUID, both (iTerm2 3d86c8d51: saving under a nil name crashed it).
pub(super) fn arrangement_source(name: Option<&str>, session: &Value) -> Option<(String, String)> {
    name.zip(arrangement::session_guid(session)).map(|(n, g)| (n.to_string(), g))
}

pub(super) const SELECT_PROFILE: &str = "Select a profile to use for this session. Your selection will be saved back to the arrangement.";

pub(super) fn bad_folder_text(arrangement: &str, folder: &str) -> String {
    format!("The saved arrangement \u{201c}{arrangement}\u{201d} has a bad initial directory of \u{201c}{folder}\u{201d} for this session.")
}

/// The banner line a local session whose folder is missing starts with (`PS:3612-3629`).
pub(super) fn unavailable_text(folder: &str) -> String {
    format!("The directory \u{201c}{folder}\u{201d} is unavailable. Started in home directory instead.")
}

/// How a restored session starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Launch {
    /// A new shell (not one taken back).
    pub launched: bool,
    /// From a saved arrangement with a name (there is one to repair).
    pub named: bool,
    /// The profile's command type is SSH: the folder is the remote host's.
    pub ssh: bool,
}

/// What a restored session's missing folder brings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FolderNotice {
    Nothing,
    /// Starts in home with `unavailable_text` (`iTermSessionFactory.m:340-358`).
    Unavailable,
    /// The bad folder bar with Repair (`PS:3561-3570`): only ssh skips the home fallback.
    Repair,
}

/// A restored session's folder: nothing for a shell taken back, an empty folder, a UNC
/// folder (never probed) or one that exists.
/// - A local launch checks the path the shell starts in, "~" expanded (`profile::local_folder`,
///   `iTermSessionFactory.m:340-358`); a path that is not a Windows path (WSL, MSYS, a remote
///   host's) is not one a Windows shell can start in, so it is not checked.
/// - An ssh launch keeps the folder unchecked (`iTermSessionFactory.m:342-345`, it names the
///   remote host's folder), and a session of a named arrangement then checks it on this machine
///   as it is (`PS:3560-3568`), so a folder that is not a Windows path is missing here.
pub(super) fn folder_notice(launch: Launch, folder: &str, is_dir: &dyn Fn(&std::path::Path) -> bool) -> FolderNotice {
    if !launch.launched || folder.trim().is_empty() || crate::remote_prefs::is_unc(folder) {
        return FolderNotice::Nothing;
    }
    if launch.ssh {
        if !launch.named {
            return FolderNotice::Nothing;
        }
        let missing = crate::platform::paths::windows_local_path(folder).is_none_or(|path| !is_dir(&path));
        return if missing { FolderNotice::Repair } else { FolderNotice::Nothing };
    }
    match crate::profile::local_folder(folder) {
        Some(path) if !is_dir(&path) => FolderNotice::Unavailable,
        _ => FolderNotice::Nothing,
    }
}

/// Menu ids of the Restore Window Arrangement submenus' entries.
pub(super) const RESTORE_ID: &str = "arrangement-restore:";
pub(super) const RESTORE_TABS_ID: &str = "arrangement-tabs:";

impl App {
    pub(super) fn profile_list(&self) -> Vec<(String, String)> {
        self.store.profiles.iter().map(|p| (p.guid(), p.name())).collect()
    }

    /// The profile of an arrangement window's first session (for the window's size and
    /// style): the saved one, or for the arrangement's own copy the saved profile it was
    /// copied from, else None (the default).
    pub(super) fn first_arrangement_guid(&self, w: &Value) -> Option<String> {
        let tab = w.get("Tabs")?.as_array()?.first()?;
        let tree = arrangement::tree_of(tab.get("Root")?).ok()?;
        let first = tree.leaves().first().map(|v| (*v).clone())?;
        let saved = self.profile_list();
        match arrangement::choose_profile(&first, &saved) {
            ProfileChoice::Saved(g) => Some(g),
            ProfileChoice::Embedded(t) => t.get(crate::session_profile::ORIGINAL_GUID).and_then(|v| v.as_str()).filter(|g| saved.iter().any(|(s, _)| s == g)).map(str::to_string),
            ProfileChoice::Broken | ProfileChoice::Default => None,
        }
    }

    /// A session copy holding an arrangement's own profile (iTerm2's `needDivorce`): the
    /// saved profile it was copied from, or the default, with the copy's values on top.
    /// Its Guid.
    fn arrangement_copy(&mut self, table: &toml::Table) -> String {
        let original = table.get(crate::session_profile::ORIGINAL_GUID).and_then(|v| v.as_str()).and_then(|g| self.store.profiles.iter().find(|p| p.guid() == g));
        let shared = original.unwrap_or_else(|| self.store.default_profile()).clone();
        let mut copy = crate::session_profile::divorce(&shared, uuid::Uuid::new_v4().to_string().to_uppercase());
        // A folder on a network host from a file is never started in: the connection would
        // authenticate this PC to that host at process start.
        let mut table = table.clone();
        arrangement::without_network_folders(&mut table);
        // A saved copy that names another OS's default font takes this OS's (the state file rewrites itself).
        if let Some(g) = self.gpu.as_ref() {
            crate::profile::migrate_font_table(&mut table, crate::platform::OS_NAME, &|f| g.win.renderer().has_family(f), crate::profile::default_font());
        }
        let values: Vec<(String, Option<Value>)> = table.iter().map(|(k, v)| (k.clone(), Some(v.clone()))).collect();
        copy.set(&values, &shared);
        let guid = copy.profile.guid();
        self.store.sessions.push(copy);
        guid
    }

    /// A restored session that starts nothing (a buried member of a foreign restore, a Code Review or
    /// Diff session with no program, a session saved held idle): an idle pane, held, so the session
    /// Termurion saves for it keeps it idle until the person starts it (13y2 final review I1).
    fn start_held_idle_pane(&mut self, rect: Rect, guid: Option<&str>) -> Option<PaneId> {
        let id = self.start_idle_pane(rect, guid)?;
        if let Some(p) = self.panes.get_mut(&id) {
            p.held_idle = true;
        }
        Some(id)
    }

    /// A restored archive's pane (`PS:3577-3580`): no shell starts; the pane is ended with the
    /// saved text, at the size its profile and the layout give.
    fn archived_pane(&mut self, rect: Rect, guid: Option<&str>) -> Option<PaneId> {
        let p = self.profile(guid);
        let cell = self.profile_cell(&p);
        let id = self.next_id;
        let (cols, rows) = self.grid_size_in(rect, cell, self.pane_room_for(id, &p));
        self.install_pane(id, Pane::archived(id, cols, rows), &p, false);
        self.next_id += 1;
        Some(id)
    }

    fn rollback_started_panes(&mut self, started: Vec<PaneId>) {
        for id in started {
            self.clips.remove(&id);
            self.inline_drop(id);
            self.focus_order.remove(&id);
            self.bars.remove(&id);
            self.forget_scrollbar(id);
            self.give_back_pane(id);
            if let Some(p) = self.panes.remove(&id) {
                if let Some(pid) = p.shell_pid().or(p.exit_pid()) {
                    self.jobs.forget(pid);
                }
                self.ssh_pane_dropped(&p);
                self.forget_cookie(&p);
                self.forget_session_profile(&p.profile);
                self.pane_gone(id);
            }
        }
    }

    /// Restores an archived float back into an existing tab at its saved placement & z-order (`f354788c5`).
    pub(super) fn restore_archived_float_into_tab(
        &mut self,
        tab_idx: usize,
        af: &crate::undo_close::ArchivedFloat,
        in_front: &[PaneId],
        session: &Value,
    ) -> Option<PaneId> {
        let synthetic_tab = arrangement::tab(arrangement::node(&crate::layout::Tree::Leaf(session.clone()), 800.0, 600.0), false, None, false, None);
        let tmp_tab = self.build_tab(&synthetic_tab, None, false, true).ok()?;
        let id = tmp_tab.focused();
        let grid = arrangement::saved_grid(session).map(|(c, r)| (c as u16, r as u16));
        let mut float = crate::floating::Float::new(
            id,
            crate::floating::CellRect::new(af.frame.x, af.frame.y, grid.map_or(crate::floating::MIN_COLS, |g| g.0), grid.map_or(crate::floating::MIN_ROWS, |g| g.1)),
        );
        float.title_bar = af.title_bar;
        float.desired_grid = af.desired_grid;
        float.pending_restore = Some(crate::floating::PendingRestore {
            frame: af.frame,
            container: af.container,
            saved_frame: af.saved_frame,
            grid,
        });
        if let Some(t) = self.tabs.get_mut(tab_idx) {
            t.floats.insert_preserving_order(float, in_front);
        }
        Some(id)
    }

    /// Builds one tab of an arrangement in the current window: a pane per session. `name`
    /// is the saved arrangement's (None for window restoration, a file, Duplicate Window or
    /// Duplicate Tab). `launch` is true only for the launch's own restoration of the saved
    /// state: only then may a pane adopt the chat reference its table holds. `archive` is a
    /// restored session archive (13q Task 8): its panes have no shell, they hold the saved text
    /// under the "Archive Restored" banner.
    pub(super) fn build_tab(&mut self, t: &Value, name: Option<&str>, launch: bool, archive: bool) -> Result<Tab, String> {
        macro_rules! restore_tab_session {
            ($session:expr, $area:expr, $profiles:expr, $name:expr, $launch:expr, $archive:expr, $started:expr) => {{
                let session = $session;
                let area = $area;
                let profiles = $profiles;
                let name = $name;
                let launch = $launch;
                let archive = $archive;
                let started = $started;
                (|| -> Result<PaneId, String> {
                    // A session saved from an archived pane is one too, whatever the window says.
                    let archive = archive || crate::archive::session_archived(&session);
                    let choice = arrangement::choose_profile(&session, profiles);
                    // A missing profile restores from the arrangement's own copy, even a broken one
                    // (`PS:2019-2025`); only the saved profile is shared.
                    let guid = match &choice {
                        ProfileChoice::Saved(g) => Some(g.clone()),
                        ProfileChoice::Embedded(copy) => Some(self.arrangement_copy(copy)),
                        ProfileChoice::Broken => arrangement::profile_of(&session).map(|(_, _, copy)| copy.clone()).map(|copy| self.arrangement_copy(&copy)),
                        ProfileChoice::Default => None,
                    };
                    let copied = guid.clone().filter(|_| !matches!(choice, ProfileChoice::Saved(_)));
                    // A local launch whose folder is missing starts in home (`iTermSessionFactory.m:340-358`).
                    let ssh = crate::profile::is_ssh(&self.profile(guid.as_deref()));
                    let folder = session.get("Working Directory").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                    // An archive starts no shell, so its folder is never checked.
                    let notice = if archive { FolderNotice::Nothing } else { folder_notice(Launch { launched: true, named: name.is_some(), ssh }, &folder, &|p| crate::localfs::is_local_dir(p)) };
                    self.start_dir_override = Some(match notice {
                        FolderNotice::Unavailable => arrangement::Folder::Forced(crate::profile::home().to_string_lossy().into_owned()),
                        _ => arrangement::folder_for(&session, ssh),
                    });
                    let mut launched = true;
                    let mut reattached = false;
                    // Where a new shell starts, for the command that resumes an agent conversation.
                    let launch_dir = match &self.start_dir_override {
                        Some(arrangement::Folder::Forced(d)) => Some(d.clone()),
                        _ => None,
                    };
                    self.restoring_session = true;
                    // Off Windows the shell starts at the grid it was saved at (ConPTY keeps its own rules).
                    // `saved_grid` holds it to 1250 columns and rows.
                    self.restore_grid = arrangement::saved_grid(&session).filter(|_| !crate::platform::IS_WINDOWS).map(|(c, r)| (c as u16, r as u16));
                    // A browser pane comes back at its saved URL, judged again (an arrangement file is another party's).
                    self.browser_url_override = super::browser_app::restored_url(&session);
                    // A workgroup's shown member saved its descriptor (Task 9). A restored Code Review or Diff
                    // member with no program to take back is an idle session, never a stray shell.
                    let attach = super::restore_ui::attach_key(&session);
                    let descriptor = if archive { None } else { self.restored_descriptor(&session, launch, name.is_some()) };
                    // A session saved held idle (13y2 final review I1) starts nothing at any restore.
                    let held = !archive && arrangement::held_idle(&session);
                    let inhibit = self.restore_inhibits(descriptor.as_ref()).held(held);
                    let inhibited = inhibit.with(attach.is_some()) && !archive;
                    // A gateway whose job came back is one again, after its text (`PS:2109-2115`).
                    let mut gateway_back = None;
                    let id = if archive {
                        launched = false;
                        self.archived_pane(area, guid.as_deref())
                    } else {
                        match attach {
                            Some((host_id, pid, since)) => match self.attach_pane(area, guid.as_deref(), host_id, pid, since, Some(&session)) {
                                Ok(id) => {
                                    launched = false;
                                    reattached = true;
                                    gateway_back = arrangement::tmux_gateway(&session);
                                    Some(id)
                                }
                                Err(e) => {
                                    // No program came back after all: a Code Review or Diff session is idle.
                                    if inhibit.with(false) {
                                        self.banners.set("reattach", format!("A running shell could not be taken back ({e})."));
                                        launched = false;
                                        self.start_held_idle_pane(area, guid.as_deref())
                                    } else {
                                        self.banners.set("reattach", format!("A running shell could not be taken back ({e}); a new shell started in its place."));
                                        self.start_pane(area, guid.as_deref())
                                    }
                                }
                            },
                            None if inhibited => {
                                launched = false;
                                self.start_held_idle_pane(area, guid.as_deref())
                            }
                            None => self.start_pane(area, guid.as_deref()),
                        }
                    };
                    self.restoring_session = false;
                    self.restore_grid = None;
                    self.start_dir_override = None;
                    self.browser_url_override = None;
                    let Some(id) = id else {
                        if let Some(g) = copied {
                            self.forget_session_profile(&g);
                        }
                        return Err(self.banners.text().unwrap_or_else(|| "a session could not start".to_string()));
                    };
                    self.browser_target_restored(id, &session);
                    // Launch-time restoration: the pane takes the reference it saved, unless a
                    // live pane already holds it (PTYSession.m:2403-2420).
                    let saved = arrangement::reference_for(&session, launch, &|g| self.panes.values().any(|p| p.session_guid == g));
                    if let (Some(guid), Some(p)) = (saved, self.panes.get_mut(&id)) {
                        p.keep_reference(&guid);
                    }
                    self.adopt_stable_id(id, &session, launch);
                    // A session restored from an Undo Close keeps the file it came from: closed again, that
                    // file is what Undo Close offers (iTerm2 4acdd013c).
                    if archive && let Some(path) = arrangement::archive_source(&session) {
                        self.archive_paths.insert(id, path);
                    }
                    if let (Some(name), Some(p)) = (arrangement::adoptable_fx_pick(&session, launch), self.panes.get_mut(&id)) {
                        p.fx_pick = Some(name);
                        p.state().fx_dirty = true;
                    }
                    // PS:7325: the saved lock overrides Default Pane Locked.
                    // A restored pane keeps the folder its shell first started in (P9), not the
                    // current folder it was saved in.
                    if let (Some(dir), Some(p)) = (arrangement::start_folder(&session), self.panes.get_mut(&id)) {
                        p.start_dir = Some(dir);
                    }
                    if let (Some(locked), Some(p)) = (session.get("Locked").and_then(|v| v.as_bool()), self.panes.get_mut(&id)) {
                        p.locked = locked;
                    }
                    // `PS:1852`: the baseline for relative timestamps comes back with the pane.
                    if let Some(b) = baseline_of(&session) {
                        self.ts_baseline.insert(id, b);
                    }
                    // The conversation the session ran, and with a new shell in place of a job that is
                    // gone (contents came back, so this is a restoration and not a new copy), the offer
                    // to resume it. An archive never launches a shell.
                    if !archive && let Some(conversation) = crate::restore_state::load_agent_conversation(&session) {
                        self.agent_resume.restore(id, conversation);
                        if launched && arrangement::styled_contents(&session).is_some() {
                            self.agent_session_relaunched(id, launch_dir.clone(), &session);
                        }
                    }
                    if archive {
                        // No shell, no conductor, nothing to take back.
                    } else if launched {
                        self.restore_ssh_session(id, &session);
                    } else {
                        self.restore_ssh_conductor(id, &session);
                    }
                    if let Some(p) = self.panes.get_mut(&id) {
                        if !archive {
                            let (explicit, dir) = crate::restore_state::load_bidi_state(&session);
                            p.screen().set_bidi_state(explicit, dir);
                            let restored_progress = crate::restore_state::load_progress(&session);
                            if restored_progress.visible() {
                                p.own_mut().restore_progress(restored_progress);
                                let generation = p.own().progress_gen;
                                p.progress_gen_seen = generation;
                                p.progress_timeout.report(Instant::now(), self.progress_timeout_secs);
                            }
                            // A program taken back registered for drops once, at startup: it keeps accepting them.
                            if reattached && let Some(r) = crate::restore_state::load_dnd(&session) {
                                p.own_mut().dnd.restore_registration(r);
                            }
                            if let Some(restored_status) = crate::restore_state::load_tab_status(&session) {
                                let text = restored_status.status.clone();
                                p.own_mut().restore_tab_status(restored_status);
                                let gen_after = p.own().tab_status_gen;
                                self.last_status.insert(id, text);
                                if let Some(snooze) = crate::restore_state::load_snooze(&session) {
                                    self.snoozes.restore_from_arrangement(id, gen_after, snooze, Instant::now(), std::time::SystemTime::now());
                                }
                            }
                        }
                        if archive {
                            // The saved text, then the banner, whatever the text holds (`MS:6580-6581`).
                            p.screen().stage_kitty(crate::restore_state::load_kitty(&session));
                            let grays = crate::restore_state::banner_grays(p.screen().palette.bg);
                            let text = crate::restore_state::cap_lines(arrangement::styled_contents(&session).unwrap_or(""), crate::archive::MAX_TEXT_LINES);
                            p.screen().feed_restored_sized(text, arrangement::saved_cursor(&session), Some((crate::archive::RESTORED_BANNER, grays)), arrangement::saved_grid(&session));
                        } else if let Some(text) = arrangement::styled_contents(&session) {
                            // Session restoration: styled text, then the banner when no job came back.
                            let banner = session.get(arrangement::BANNER_KEY).and_then(|b| b.as_str());
                            p.screen().stage_kitty(crate::restore_state::load_kitty(&session));
                            p.screen().stage_captured(crate::restore_state::load_captured(&session));
                            let grays = crate::restore_state::banner_grays(p.screen().palette.bg);
                            p.screen().feed_restored_sized(text, arrangement::saved_cursor(&session), banner.map(|b| (b, grays)), arrangement::saved_grid(&session));
                            // The program that set a scroll region is the one that came back; a new
                            // shell in its place starts with none.
                            if reattached && let (Some(region), Some(size)) = (arrangement::saved_scroll_region(&session), arrangement::saved_grid(&session)) {
                                p.screen().restore_scroll_region(region, arrangement::usable_saved_grid(size));
                            }
                        } else if let Some(text) = arrangement::contents(&session) {
                            // The saved text comes back as the session's history, as plain text.
                            p.screen().feed_inert(&format!("{text}\n"));
                        }
                    }
                    if let Some(g) = &gateway_back {
                        self.restore_tmux_gateway(id, g);
                    }
                    self.restore_clippings(id, &session);
                    self.restore_session_note(id, &session);
                    if let Some(p) = self.panes.get_mut(&id) {
                        // P9: only a member adopted into a restored instance takes the saved toggles.
                        let on = |k: &str| session.get(k).and_then(Value::as_bool).unwrap_or(false);
                        (p.auto_send_clippings, p.auto_request_review) = crate::workgroup::restored_toggles(on, p.workgroup.is_some());
                    }
                    // What the session saved is kept until its instance is adopted (P9).
                    self.note_saved_toggles(id, &session);
                    if let Some(d) = descriptor {
                        self.register_restored_anchor(id, d, name, launch);
                    }
                    self.restore_inline(id, &session);
                    let notice = if launched { notice } else { FolderNotice::Nothing };
                    self.arrangement_announcements(id, &session, &choice, name, notice, &folder);
                    if let (Some(at), Some(p)) = (arrangement::read_session_created(&session), self.panes.get_mut(&id)) {
                        p.restored_created = Some(at);
                    }
                    started.push(id);
                    Ok(id)
                })()
            }};
        }
        let root = t.get("Root").ok_or("a tab in the arrangement has no panes")?;
        let tree = arrangement::tree_of(root)?;
        let profiles = self.profile_list();
        let area = self.content_area();
        let mut started: Vec<PaneId> = Vec::new();
        let mut failed = None;
        let ids = tree.map(&mut |session| {
            if failed.is_some() {
                return 0;
            }
            match restore_tab_session!(session, area, &profiles, name, launch, archive, &mut started) {
                Ok(id) => id,
                Err(e) => {
                    failed = Some(e);
                    0
                }
            }
        });
        if let Some(e) = failed {
            self.rollback_started_panes(started);
            return Err(e);
        }
        let layout = Layout::from_tree(ids);
        let panes = layout.panes();
        let focused = arrangement::active_leaf(root).and_then(|i| panes.get(i).copied()).unwrap_or(panes[0]);
        let mut tab = Tab::new(self.next_tab_id, layout, focused);
        tab.title = t.get("Title Override").and_then(|v| v.as_str()).map(str::to_string);
        (tab.pinned, tab.group) = arrangement::tab_pin_group(t);
        let (float_records, floats_hidden) = arrangement::tab_floats(t);
        let mut active_float = None;
        for rec in float_records {
            let grid = arrangement::saved_grid(&rec.session).map(|(c, r)| (c as u16, r as u16));
            match restore_tab_session!(rec.session, area, &profiles, name, launch, archive, &mut started) {
                Ok(id) => {
                    let mut float = crate::floating::Float::new(
                        id,
                        crate::floating::CellRect::new(rec.frame.x, rec.frame.y, grid.map_or(crate::floating::MIN_COLS, |g| g.0), grid.map_or(crate::floating::MIN_ROWS, |g| g.1)),
                    );
                    float.title_bar = rec.title_bar;
                    float.desired_grid = rec.desired_grid;
                    float.pending_restore = Some(crate::floating::PendingRestore {
                        frame: rec.frame,
                        container: rec.container,
                        saved_frame: rec.saved_frame,
                        grid,
                    });
                    tab.floats.list.push(float);
                    if rec.active {
                        active_float = Some(id);
                    }
                }
                Err(e) => {
                    self.rollback_started_panes(started);
                    return Err(e);
                }
            }
        }
        tab.floats.hidden = floats_hidden;
        if !floats_hidden && let Some(id) = active_float {
            tab.set_focused(id);
        }
        self.next_tab_id += 1;
        Ok(tab)
    }

    /// A pane that took its hosted session back: the conductors it saved (`PS:2284-2298`) and,
    /// for the framing ones, the right to recover in band when it was an ssh session (F25:
    /// `attach_pane` is unchanged; its callers apply the saved keys after it returns).
    fn restore_ssh_conductor(&mut self, id: PaneId, session: &Value) {
        let saved = saved_conductor(session);
        let flow_control_available = self.globals.bool("SshFlowControl");
        let notify = self.notify.clone();
        let Some(p) = self.panes.get_mut(&id) else { return };
        p.ssh.flow_ledger.set_waker(Some(std::sync::Arc::new(move || notify())));
        let allow_in_band = if let Some((json, dcs_id, tree)) = saved {
            if p.has_live_ssh_client() {
                p.restore_conductor_with_flow(&json, &dcs_id, &tree, flow_control_available);
                true
            } else {
                // The job survived but its ssh exited while closed (`23090b7cd`): refuse
                // recovery and do not type reset2 into the surviving local shell.
                p.refuse_restored_conductor_whose_ssh_ended(&json);
                false
            }
        } else {
            true
        };
        // After the restore, which replaces the hook: only a pane a vouched hook made an ssh
        // session saved the flag (F27), and only when a saved conductor's ssh did not already end.
        if saved_ssh_session(session) && allow_in_band {
            p.note_ssh_session();
        }
        self.ssh_registry_drain(id);
    }

    /// A restored session that runs ssh: its saved hops become its pending jumps, and the
    /// folder the arrangement saved for it is the remote folder it starts in (iTerm2 sends the
    /// saved one, `iTermSessionFactory.m:323-345`); the first hop's own directory still wins
    /// when the hook runs (`hook_plan`). A saved folder counts only as a POSIX path of one line,
    /// since a Windows folder cannot name a remote one.
    fn restore_ssh_session(&mut self, id: PaneId, session: &Value) {
        let Some(p) = self.panes.get_mut(&id) else { return };
        p.pending_jumps = crate::ssh_jumps::restored_jumps(session.get(crate::ssh_jumps::PENDING_JUMPS_KEY), p.ssh.profile_ssh);
        if p.ssh.profile_ssh {
            let saved = session.get("Working Directory").and_then(|v| v.as_str()).and_then(crate::ssh_jumps::saved_remote_directory);
            if saved.is_some() {
                p.ssh.initial_directory = saved;
            }
        }
    }

    /// A restored pane's announcements: a broken profile offers Assign Profile when there is a
    /// named arrangement to save it to (`PS:1960-1969`); a named arrangement's session remembers
    /// where it came from; a missing folder shows the unavailable banner in the pane
    /// (`PS:3612-3629`) or, for an ssh session, offers Repair (`PS:3561-3570`).
    fn arrangement_announcements(&mut self, pane: PaneId, session: &Value, choice: &ProfileChoice, name: Option<&str>, notice: FolderNotice, folder: &str) {
        let from = arrangement_source(name, session);
        if let Some(p) = self.panes.get_mut(&pane) {
            p.arrangement = from.clone();
        }
        if *choice == ProfileChoice::Broken {
            self.ask(pane, BROKEN_PROFILE_BAR, BROKEN_PROFILE, broken_profile_buttons(from.is_some()), true);
        }
        match notice {
            FolderNotice::Unavailable => {
                if let Some(p) = self.panes.get_mut(&pane) {
                    let grays = crate::restore_state::banner_grays(p.screen().palette.bg);
                    p.screen().feed_restored("", None, Some((&unavailable_text(folder), grays)));
                }
            }
            FolderNotice::Repair => {
                if let Some((name, _)) = from.filter(|_| !self.globals.bool(BAD_FOLDER_KEY)) {
                    self.ask(pane, BAD_FOLDER_BAR, &bad_folder_text(&name, folder), &BAD_FOLDER_BUTTONS, false);
                }
            }
            FolderNotice::Nothing => {}
        }
    }

    /// The arrangement announcements' answers. False for other bars.
    pub(super) fn arrangement_bar(&mut self, pane: PaneId, id: &str, button: Option<&str>, event_loop: &ActiveEventLoop) -> bool {
        if id != BAD_FOLDER_BAR && id != BROKEN_PROFILE_BAR {
            return false;
        }
        let from = self.panes.get(&pane).and_then(|p| p.arrangement.clone());
        match (id, button, from) {
            (BAD_FOLDER_BAR, Some(DONT_WARN_AGAIN), _) => {
                self.globals.set(BAD_FOLDER_KEY, Value::Boolean(true));
                self.save_globals();
            }
            // A folder is picked and written back to that session in that arrangement
            // (`PS:24041-24057`).
            (BAD_FOLDER_BAR, Some(REPAIR), Some((name, session))) => {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    let dir = dir.to_string_lossy().into_owned();
                    self.repair_arrangement(&name, &|w| arrangement::replace_folder(w, &session, &dir));
                }
            }
            (BROKEN_PROFILE_BAR, Some(ASSIGN_PROFILE), Some((name, session))) => self.open_assign_profile(event_loop, pane, name, session),
            _ => {}
        }
        true
    }

    /// Assign Profile's list of the saved profiles (`PS:24071-24101`).
    fn open_assign_profile(&mut self, event_loop: &ActiveEventLoop, pane: PaneId, name: String, session: String) {
        let tags = |p: &crate::profile::Profile| p.values.get("Tags").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|t| t.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        let rows: Vec<(String, String)> = self.store.profiles.iter().map(|p| (p.name(), tags(p))).collect();
        let guids: Vec<String> = self.store.profiles.iter().map(|p| p.guid()).collect();
        self.open_list_popup_for(event_loop, pane, SELECT_PROFILE, ["Profile Name", "Tags"], rows, guids, super::shell_history_ui::PopupFor::AssignProfile { arrangement: name, session });
    }

    /// A pick from Assign Profile: the saved profile goes into that session of the
    /// arrangement; the running pane keeps its profile (`PS:24104-24114`).
    pub(super) fn assign_arrangement_profile(&mut self, name: &str, session: &str, guid: &str) {
        let Some(profile) = self.store.profiles.iter().find(|p| p.guid() == guid) else { return };
        let table: toml::Table = profile.values.clone().into_iter().collect();
        self.repair_arrangement(name, &|w| arrangement::replace_profile(w, session, &table));
    }

    /// Rewrites a saved arrangement and saves it; nothing when it is gone.
    fn repair_arrangement(&mut self, name: &str, repair: &dyn Fn(&[Value]) -> Vec<Value>) {
        let mut store = self.arrangements();
        let Some(windows) = store.get(name) else { return };
        let repaired = repair(windows);
        store.replace(name, repaired);
        self.put_arrangements(&store);
    }

    /// Fills the current (new) window from an arrangement window table: its tabs, selected
    /// tab, title, locks, style, and frame.
    pub(super) fn apply_arrangement_window(&mut self, w: &Value, name: Option<&str>, launch: bool) -> Result<(), String> {
        let tabs = w.get("Tabs").and_then(|t| t.as_array()).cloned().unwrap_or_default();
        // An archive's window marks its sessions as archives (`PT:4329-4335`).
        let archive = crate::archive::is_archive(w);
        for t in &tabs {
            let tab = self.build_tab(t, name, launch, archive)?;
            self.tabs.push(tab);
        }
        // The restored sessions' profiles may want alpha (a window made for them already has it).
        self.check_alpha_surfaces();
        let f = arrangement::window_facts(w);
        self.active = f.selected_tab.min(self.tabs.len().saturating_sub(1));
        // A file from elsewhere may break the order: pinned tabs first, groups together.
        self.settle_tabs();
        self.win_title = f.title;
        self.win_locks = crate::winmodel::Locks { size: f.size_locked, layout: f.layout_locked && !f.size_locked };
        // restoreWindowsWithinScreens: a normal window moves back onto the displays of today.
        let mut frame = crate::placement::Rect { x: f.x as f32, y: f.y as f32, w: f.w as f32, h: f.h as f32 };
        if f.style == crate::frames::NORMAL && self.globals.bool("RestoreWindowsWithinScreens") {
            let monitors: Vec<crate::placement::Rect> = super::requests_ui::work_areas().into_iter().map(|(x, y, w, h)| crate::placement::Rect { x: x as f32, y: y as f32, w: w as f32, h: h as f32 }).collect();
            frame = crate::placement::within_screens(frame, &crate::placement::primary_first(monitors));
        }
        let mut want = None;
        if let Some(g) = self.gpu.as_ref().filter(|_| frame.w > 0.0 && frame.h > 0.0) {
            g.window.set_outer_position(winit::dpi::PhysicalPosition::new(frame.x.round() as i32, frame.y.round() as i32));
            let (outer, inner) = (g.window.outer_size(), g.window.inner_size());
            let (dw, dh) = (outer.width.saturating_sub(inner.width), outer.height.saturating_sub(inner.height));
            let size = ((frame.w as u32).saturating_sub(dw).max(1), (frame.h as u32).saturating_sub(dh).max(1));
            let _ = crate::platform::caption::request_inner_size(&g.window, winit::dpi::PhysicalSize::new(size.0, size.1));
            want = Some(size);
        }
        if let Some(want) = want {
            self.adopt_requested_size(want);
        }
        self.apply_resizable();
        self.restore_location_lock(w);
        if launch {
            self.restore_desktop(w);
        }
        // The window's first profile seeds it, never a stale App default (`PT:864`).
        let first = self.first_arrangement_guid(w);
        let initial = crate::transparency::initial_use(first.as_deref().and_then(|g| self.store.get(g)), self.store.default_profile());
        if f.style != crate::frames::NORMAL {
            self.apply_window_style(f.style, false);
        }
        // The saved key wins when present; a full screen window starts from the setting (`PT:3640-3659`).
        self.win_transparency = if f.style == crate::frames::FULL_SCREEN {
            crate::transparency::WinTransparency::restored_fullscreen(f.use_transparency, self.globals.bool(crate::transparency::DISABLE_FULLSCREEN_KEY))
        } else {
            crate::transparency::WinTransparency::restored(f.use_transparency, initial)
        };
        // The state changed after `apply_window_style` ran the border rule.
        self.apply_border();
        self.restore_toolbelt(&crate::toolbelt::read_arrangement(w));
        let saved = arrangement::read_tab_bar_order(w);
        self.set_tab_bar_order(saved.group);
        self.set_tab_bar_sort(saved.sort, saved.reversed);
        if let Some(mut snap) = arrangement::read_rich_tab_content(w) {
            snap.reload_from_store(&self.store);
            self.tab_content_config = snap.to_config();
            self.tab_content_profile = snap;
        } else {
            self.adopt_tab_content_profile_from_first_session_if_needed();
        }
        self.tab_bar_cache = None;
        if let Some(g) = self.gpu.as_mut() {
            g.scene.invalidate();
        }
        self.relayout();
        Ok(())
    }

    /// Window > Arrangements > Restore Window Arrangement (each saved window a new window)
    /// or Restore Window Arrangement as Tabs (every saved tab in the current window; callers
    /// enter the window first).
    pub(super) fn restore_arrangement(&mut self, name: &str, as_tabs: bool) {
        let Some(windows) = self.arrangements().get(name).cloned() else { return };
        // A hotkey window belongs to its hotkey, not to a restored arrangement.
        let windows: Vec<Value> = windows.into_iter().filter(|w| arrangement::hotkey_guid(w).is_none()).collect();
        if as_tabs {
            // Nothing to restore never wakes a resident window (it would show, then hide again).
            let has_tabs = windows.iter().any(|w| w.get("Tabs").and_then(|t| t.as_array()).is_some_and(|t| !t.is_empty()));
            if !has_tabs {
                return self.redraw();
            }
            let woke = self.resident;
            self.wake_from_resident(super::resident_ui::Wake::InPlace);
            for w in &windows {
                for t in w.get("Tabs").and_then(|t| t.as_array()).cloned().unwrap_or_default() {
                    match self.build_tab(&t, Some(name), false, crate::archive::is_archive(w)) {
                        Ok(tab) => {
                            self.tabs.push(tab);
                            self.active = self.tabs.len() - 1;
                        }
                        Err(e) => self.banners.set_clearing("arrangement", format!("Could not restore a tab: {e}")),
                    }
                }
            }
            self.clear_multi_selection();
            self.settle_tabs();
            self.relayout();
            // Nothing restored (every tab failed): the window rests again.
            if woke && self.tabs.is_empty() {
                self.go_resident();
            }
        } else {
            for w in windows {
                self.pending_windows.push(super::windows_ui::NewWindow::Arrangement(w, Some(name.to_string())));
            }
        }
        self.redraw();
    }

    /// Makes the window used last current (where a menu pick restores as tabs).
    pub(super) fn enter_last_window(&mut self) {
        if let Some(w) = self.last_window {
            self.enter(w);
        }
    }

    /// The Restore submenus list every arrangement (the default marked).
    pub(super) fn refresh_arrangement_menus(&mut self) {
        // The store changes only through a save or a settings edit, both of which mark the
        // menus dirty; a window's bar is filled once when it is new.
        if self.menu_bar.as_ref().is_none_or(|b| b.arrangements_filled) && !self.menus_dirty {
            return;
        }
        let store = self.arrangements();
        let default = store.default_name().map(str::to_string);
        let items: Vec<(String, bool)> = store.names().iter().map(|n| (n.to_string(), Some(n.to_string()) == default)).collect();
        let Some(bar) = &mut self.menu_bar else { return };
        bar.arrangements_filled = true;
        if bar.arrangement_items == items {
            return;
        }
        for (sub, prefix) in [(&bar.restore, RESTORE_ID), (&bar.restore_tabs, RESTORE_TABS_ID)] {
            let Some(sub) = sub else { continue };
            while sub.remove_at(0).is_some() {}
            for (name, is_default) in &items {
                let label = if *is_default { format!("{name} (default)") } else { name.clone() };
                let _ = sub.append(&muda::MenuItem::with_id(format!("{prefix}{name}"), label.replace('&', "&&"), true, None));
            }
        }
        bar.arrangement_items = items;
    }

    /// A pick from the Restore submenus. False for other ids.
    pub(super) fn arrangement_picked(&mut self, id: &str) -> bool {
        if let Some(name) = id.strip_prefix(RESTORE_ID) {
            self.restore_arrangement(name, false);
            return true;
        }
        if let Some(name) = id.strip_prefix(RESTORE_TABS_ID) {
            self.enter_last_window();
            self.restore_arrangement(name, true);
            return true;
        }
        false
    }
}

impl App {
    /// Window > Arrangements > Load Arrangement from File...: each window in it opens; a
    /// downloaded file asks first.
    pub(super) fn load_arrangement_file(&mut self) {
        let Some(path) = crate::localfs::pick_file(rfd::FileDialog::new().set_title("Load Arrangement").add_filter("Arrangement", &["itermarrangement", "iterm2arrangement", "plist"])) else { return };
        // The person's own pick at this moment (judge rulings r3, item 1).
        let shown = path.path().to_path_buf();
        self.load_arrangement_from(Ok(path), &shown);
    }

    /// An arrangement file from outside (Explorer, the launch pipe, the command line): judged
    /// again here, at the read, never taken as the person's pick (judge round 5).
    pub(super) fn load_arrangement_path(&mut self, path: &std::path::Path) {
        self.load_arrangement_from(crate::localfs::judge_io(path), path);
    }

    /// The windows of the arrangement file `file` open (`AD:815-819`); a downloaded file asks
    /// first (`open_arrangement_windows`).
    fn load_arrangement_from(&mut self, file: std::io::Result<crate::localfs::LocalPath>, path: &std::path::Path) {
        let path = path.to_path_buf();
        let windows = match file.and_then(|p| crate::localfs::read(&p)).map_err(|e| e.to_string()).and_then(|b| arrangement::from_plist(&b)) {
            Ok(w) => w,
            Err(e) => {
                self.banners.set_clearing("arrangement", format!("Could not load {}: {e}", super::files_ui::shown_name(&path.display().to_string())));
                return self.redraw();
            }
        };
        self.open_arrangement_windows(&path, windows, "Open Arrangement?");
    }

    /// Opens each window of a file as a new window. A downloaded file (Mark of the Web) asks
    /// first, naming what its profiles would run (`arrangement::trust_text`); an arrangement and
    /// an archive share this one gate (13q B10). The profiles' network paths are dropped as each
    /// session is built (`arrangement_copy`). False when the person said no.
    pub(super) fn open_arrangement_windows(&mut self, path: &std::path::Path, windows: Vec<Value>, title: &str) -> bool {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let hwnd = self.hwnd();
        let text = arrangement::trust_text(&name, &windows);
        let text = if title.starts_with("Restore") { text.replacen("Open the arrangement", "Restore the archive", 1) } else { text };
        if !trusted(crate::archive::needs_question(arrangement::has_mark_of_the_web(path), windows.len(), title.starts_with("Restore")), || yes_no(hwnd, title, &text)) {
            return false;
        }
        for w in windows {
            self.pending_windows.push(super::windows_ui::NewWindow::Arrangement(w, None));
        }
        self.banners.clear("arrangement");
        self.redraw();
        true
    }
}

/// Whether a file may open: a file with no mark always, a downloaded one when `ask` says yes.
fn trusted(marked: bool, ask: impl FnOnce() -> bool) -> bool {
    !marked || ask()
}

/// Writes the idle mark into `v` for a pane still held idle: one a restore built idle that has no
/// program (a start gives the pane a fresh one, which is never held). The session's profile may be a
/// delivered arrangement's copy with a command, so no later restore may start it (13y2 final review I1).
pub(super) fn save_idle_mark(p: &Pane, v: &mut Value) {
    if p.still_held_idle() {
        arrangement::mark_idle(v);
    }
}

/// Writes the refusing verdict beside the host key (iTerm2 saves its host's `Locality`,
/// `VT100RemoteHost.m`). A verdict of "local" is never saved: it could only grant.
pub(super) fn save_remote_mark(p: &Pane, t: &mut toml::Table) {
    if p.own().shell().host_local == Some(false) {
        t.insert(crate::restore_state::REMOTE_KEY.into(), Value::Boolean(true));
    }
}

/// Puts it back on a shell taken back: the program that was running there still is. A session
/// saved without it stays unknown.
pub(super) fn restore_remote_mark(p: &mut Pane, session: &Value) {
    if session.get(crate::restore_state::REMOTE_KEY).and_then(Value::as_bool) == Some(true) {
        p.own_mut().shell_mut().host_local = Some(false);
    }
}

/// Whether a tab goes into a saved window: a tmux tab only when tmux tabs are kept
/// (`PT tabsToEncodeExcludingTmux:`).
fn tab_encoded(tmux_tab: bool, no_tmux: bool) -> bool {
    !(no_tmux && tmux_tab)
}

/// A tmux tab (`PTYTab isTmuxTab`): one of its panes is a tmux client's.
fn tab_is_tmux(leaves: &[&PaneId], panes: &HashMap<PaneId, Pane>) -> bool {
    leaves.iter().any(|id| panes.get(*id).is_some_and(|p| p.tmux_io().is_some()))
}

/// What a gateway saves (`PS:7912-7920`): only once tmux has named its session, and only when
/// the contents are saved.
fn saved_gateway(session: Option<&(u32, String)>, dcs_id: &str, contents: Contents) -> Option<arrangement::SavedGateway> {
    let (id, name) = session?;
    if !matches!(contents, Contents::Plain | Contents::Styled(_)) {
        return None;
    }
    Some(arrangement::SavedGateway { name: name.clone(), id: *id, dcs_id: (!dcs_id.is_empty()).then(|| dcs_id.to_string()) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arrangement::{self, Value};
    use crate::tab_groups::{self, TabGroup};

    /// Round 2 (k): a shell starts at the grid it ends up at, so it is not resized after its
    /// first prompt (zsh's reverse-video % mark). A restored session starts at its saved grid; a
    /// new window takes its requested size before its first pane starts; restored text goes in
    /// at the grid it was saved at.
    #[test]
    fn shells_start_at_their_real_size() {
        let own = include_str!("arrange_ui.rs").split("#[cfg(test)]").next().unwrap();
        let m = include_str!("mod.rs");
        let body = |src: &'static str, head: &str| -> &'static str {
            let from = src.find(head).unwrap_or_else(|| panic!("{head}"));
            let rest = &src[from..];
            &rest[..rest.find("\n    }\n").unwrap()]
        };
        let build = body(own, "pub(super) fn build_tab(");
        let set = build.find("self.restore_grid = arrangement::saved_grid(&session)").expect("the saved grid is handed to the start");
        assert!(set < build.find("self.start_pane(area").unwrap() && build.find("self.restore_grid = None").unwrap() > set);
        assert!(body(m, "    fn spawn_pane(").contains("self.restore_grid.take().unwrap_or_else("), "the start takes the saved grid");
        assert!(body(m, "    fn size_window(").contains("self.adopt_requested_size(want);"));
        assert!(body(own, "fn apply_arrangement_window(").contains("self.adopt_requested_size(want);"));
        let startup = &m[m.find("        self.size_window(None);").unwrap()..];
        assert!(startup.find("self.new_tab(None)").is_some(), "the first window is sized before its first tab");
        assert_eq!(own.matches("feed_restored_sized(").count(), 2, "both restore feeds use the saved grid");
        let mut v = arrangement::session(39, 22, Default::default(), "g", None);
        assert_eq!(arrangement::saved_grid(&v), Some((39, 22)));
        v.as_table_mut().unwrap().remove("Rows");
        assert_eq!(arrangement::saved_grid(&v), None);
    }

    /// Relaunch after quitting while attached with tmux -CC: tmux tabs are not restored, as
    /// their state is on the tmux server (`PT tabsToEncodeExcludingTmux:`). A tab is a tmux tab
    /// when any of its panes is a tmux client's, never for the gateway.
    #[test]
    fn tmux_tabs_stay_out_of_the_saved_windows() {
        let mut panes = HashMap::new();
        panes.insert(1, Pane::idle(1, 20, 4));
        panes.insert(2, Pane::tmux(2, 1, 0, 20, 4));
        panes.insert(3, Pane::idle(3, 20, 4));
        let mut tmux = crate::layout::Layout::new(3);
        tmux.split(3, Axis::Column, 2);
        let local = crate::layout::Layout::new(1);
        assert!(tab_is_tmux(&tmux.tree().leaves(), &panes), "a split with a tmux pane");
        assert!(!tab_is_tmux(&local.tree().leaves(), &panes), "the gateway's own tab");
        assert!(!tab_is_tmux(&crate::layout::Layout::new(9).tree().leaves(), &panes), "a pane that is gone");
        assert!(!tab_encoded(true, true) && tab_encoded(false, true) && tab_encoded(true, false));
    }

    /// I6: a gateway is saved as one only once tmux named its session (`PS:7912`), with the
    /// session's name and id and the DCS id, and only with its contents.
    #[test]
    fn a_gateway_is_saved_once_tmux_named_its_session() {
        let s = (3, "tdef".to_string());
        assert_eq!(saved_gateway(None, "D", Contents::Plain), None, "still in its handshake, or its attach failed");
        assert_eq!(saved_gateway(Some(&s), "D", Contents::Styled(10)), Some(arrangement::SavedGateway { name: "tdef".into(), id: 3, dcs_id: Some("D".into()) }));
        assert_eq!(saved_gateway(Some(&s), "D", Contents::Plain).map(|g| g.id), Some(3));
        assert_eq!(saved_gateway(Some(&s), "D", Contents::None), None, "no contents: a plain session");
        assert_eq!(saved_gateway(Some(&s), "D", Contents::KeysOnly), None);
        assert_eq!(saved_gateway(Some(&s), "", Contents::Plain).map(|g| g.dcs_id), Some(None));
    }

    #[test]
    fn restored_panes_keep_their_start_folder() {
        let src = include_str!("arrange_ui.rs").split("#[cfg(test)]").next().unwrap();
        assert!(src.contains("arrangement::saved_start(p.start_dir.as_deref(), self.remote_text(id))"), "a saved session records the folder its shell started in");
        assert!(src.contains("arrangement::start_folder(&session)"), "a restored pane reads it back, attached or archived or started");
        assert!(src.contains("p.start_dir = Some(dir)"));
    }

    #[test]
    fn a_downloaded_file_asks_before_it_opens() {
        let asked = std::cell::Cell::new(0);
        let ask = |yes| {
            asked.set(asked.get() + 1);
            yes
        };
        assert!(trusted(false, || ask(false)) && asked.get() == 0, "an unmarked file opens without a question");
        assert!(trusted(true, || ask(true)) && asked.get() == 1);
        assert!(!trusted(true, || ask(false)) && asked.get() == 2, "No opens nothing");
    }

    #[test]
    fn arrangement_keeps_pins_and_groups() {
        let g = TabGroup { id: "G-1".into(), name: "Build".into(), color: tab_groups::PALETTE[1], collapsed: false, parent: None };
        let root = || Value::Table(Default::default());
        // Saved in the order grouped, plain, pinned (an order Termurion never keeps, as a file
        // from elsewhere may hold).
        let saved = [arrangement::tab(root(), false, None, false, Some(&g)), arrangement::tab(root(), true, None, false, None), arrangement::tab(root(), false, None, true, None)];
        let back: Vec<(bool, Option<TabGroup>)> = saved.iter().map(arrangement::tab_pin_group).collect();
        assert_eq!(back, vec![(false, Some(g.clone())), (false, None), (true, None)]);
        let groups: Vec<Option<&str>> = back.iter().map(|(_, g)| g.as_ref().map(|g| g.id.as_str())).collect();
        let pinned: Vec<bool> = back.iter().map(|(p, _)| *p).collect();
        assert_eq!(tab_groups::canonical_order(&groups, &pinned), vec![2, 0, 1], "settled, the pinned tab comes first");
    }

    /// The Assign Profile offer saves into a named arrangement, finding the session there by its
    /// GUID: it shows only for a saved arrangement whose session has one (iTerm2 3d86c8d51 stopped
    /// offering a save under a nil name). Termurion ties it to `from`, built from both.
    #[test]
    fn assign_profile_is_offered_only_for_a_saved_arrangement() {
        assert_eq!(broken_profile_buttons(true), [ASSIGN_PROFILE]);
        assert!(broken_profile_buttons(false).is_empty(), "no arrangement name, nothing to save to");
        let mut with_guid = toml::Table::new();
        with_guid.insert("Session GUID".into(), Value::String("g".into()));
        let with = Value::Table(with_guid);
        let without = Value::Table(toml::Table::new());
        assert_eq!(arrangement_source(Some("Work"), &with), Some(("Work".to_string(), "g".to_string())));
        assert_eq!(arrangement_source(None, &with), None, "a session restored without an arrangement name");
        assert_eq!(arrangement_source(Some("Work"), &without), None, "a session with no GUID to find it by");
        // The announcement's buttons follow it.
        assert_eq!(broken_profile_buttons(arrangement_source(Some("Work"), &with).is_some()), [ASSIGN_PROFILE]);
        assert!(broken_profile_buttons(arrangement_source(None, &with).is_some()).is_empty());
    }

    /// The arrangement announcements' texts, buttons and ids (`NC:115-129`, `NC:266-298`,
    /// `PS:24071`) and when a folder is checked (`PS:3561-3570`).
    #[test]
    fn bad_folder_follows_iterm2() {
        assert_eq!(bad_folder_text("Work", r"D:\gone"), "The saved arrangement \u{201c}Work\u{201d} has a bad initial directory of \u{201c}D:\\gone\u{201d} for this session.");
        assert_eq!(BAD_FOLDER_BUTTONS, [DONT_WARN_AGAIN, REPAIR]);
        assert_eq!((DONT_WARN_AGAIN, REPAIR), ("Don\u{2019}t Warn Again", "Repair"));
        assert_eq!(BAD_FOLDER_BAR, "ThisProfileNoLongerExists", "iTerm2 reuses the missing-profile identifier");
        assert_eq!(BROKEN_PROFILE, "This arrangement\u{2019}s profile is missing. This could be due to a bug in iTerm2 version 3.5.7, which caused profiles to be corrupted in saved arrangements.");
        assert_eq!(BROKEN_PROFILE_BAR, "ArrangementMissingProfile");
        assert_eq!(broken_profile_buttons(true), [ASSIGN_PROFILE]);
        assert!(broken_profile_buttons(false).is_empty(), "no named arrangement to write back to");
        assert_eq!(ASSIGN_PROFILE, "Assign Profile");
        assert_eq!(SELECT_PROFILE, "Select a profile to use for this session. Your selection will be saved back to the arrangement.");
        assert_eq!(BAD_FOLDER_KEY, "NoSyncSuppressBadPWDInArrangementWarning");
    }

    /// A missing folder (`iTermSessionFactory.m:340-358`, `PS:3561-3570`, `PS:3612-3629`): a
    /// local launch starts in home with the unavailable banner; only an ssh session keeps the
    /// saved folder and, in a named arrangement, offers Repair; a shell taken back was never
    /// launched.
    #[test]
    fn missing_folder_follows_iterm2() {
        use FolderNotice::*;
        use crate::platform::IS_WINDOWS;
        assert_eq!(unavailable_text(r"D:\gone"), "The directory \u{201c}D:\\gone\u{201d} is unavailable. Started in home directory instead.");
        let none = |_: &std::path::Path| false;
        let probed = std::cell::Cell::new(false);
        let watch = |_: &std::path::Path| {
            probed.set(true);
            false
        };
        let local = |named| Launch { launched: true, named, ssh: false };
        let ssh = |named| Launch { launched: true, named, ssh: true };
        let gone = crate::platform::by_os(r"D:\gone", "/gone");
        assert_eq!(folder_notice(local(true), gone, &none), Unavailable, "a local launch: home and the banner, no Repair");
        assert_eq!(folder_notice(local(false), gone, &none), Unavailable, "window restoration too");
        assert_eq!(folder_notice(ssh(true), gone, &none), Repair, "an ssh session in a named arrangement");
        assert_eq!(folder_notice(ssh(false), gone, &none), Nothing, "window restoration has no arrangement to repair");
        assert_eq!(folder_notice(Launch { launched: false, named: true, ssh: false }, gone, &none), Nothing, "a shell taken back");
        let here = crate::platform::by_os(r"C:\here", "/here");
        assert_eq!(folder_notice(local(true), here, &|_: &std::path::Path| true), Nothing, "a folder that exists");
        assert_eq!(folder_notice(local(true), "", &none), Nothing, "no folder");
        if IS_WINDOWS {
            assert_eq!(folder_notice(local(true), r"\\host\share\x", &watch), Nothing);
            assert_eq!(folder_notice(ssh(true), "//host/share", &watch), Nothing);
            assert!(!probed.get(), "a UNC folder is never probed");
            // Not a Windows path (WSL, MSYS, a remote host's): a local launch cannot start there,
            // so it is not checked.
            assert_eq!(folder_notice(local(true), "/home/rob/src", &watch), Nothing, "a Unix path is not missing");
            assert!(!probed.get(), "a path that is not a Windows path is never probed");
        } else {
            // A local launch checks any absolute folder.
            assert_eq!(folder_notice(local(true), "/home/rob/src", &watch), Unavailable);
            assert!(probed.get());
            probed.set(false);
        }
        assert_eq!(folder_notice(local(true), "~rob/www", &watch), Nothing);
        assert!(!probed.get(), "a path that is not a local folder is never probed");
        // An ssh session of a named arrangement checks its folder on this machine as it is
        // (`PS:3560-3568`): a Unix or "~" path is missing here, with no probe.
        assert_eq!(folder_notice(ssh(true), "/home/rob/src", &watch), Repair);
        assert_eq!(folder_notice(ssh(true), "~/www", &watch), Repair);
        assert_eq!(folder_notice(ssh(false), "/home/rob/src", &watch), Nothing, "no arrangement to repair");
        assert!(!probed.get(), "nor probed for ssh");
        if IS_WINDOWS {
            assert_eq!(folder_notice(ssh(true), r"C:\here", &|_: &std::path::Path| true), Nothing, "an ssh folder that exists here");
        } else {
            // An ssh pane's folder is the remote's: never one of this machine's, so Repair, never a probe.
            assert_eq!(folder_notice(ssh(true), "/here", &|_: &std::path::Path| true), Repair);
        }
        // A local "~" path is checked in the home folder, as iTerm2 standardizes it first.
        let home = crate::profile::home();
        let only_home = |p: &std::path::Path| p == home;
        assert_eq!(folder_notice(local(true), "~/www", &only_home), Unavailable, "a missing folder under home");
        assert_eq!(folder_notice(local(true), "~", &only_home), Nothing, "home exists");
        let seen = std::cell::RefCell::new(None);
        let record = |p: &std::path::Path| {
            *seen.borrow_mut() = Some(p.to_path_buf());
            false
        };
        let reported = crate::platform::by_os("/D:/gone", "/gone");
        assert_eq!(folder_notice(local(true), reported, &record), Unavailable, "the OSC 7 form of a Windows path");
        assert_eq!(seen.borrow().as_deref(), Some(std::path::Path::new(gone)), "probed as a local path");
    }

    #[test]
    fn remote_reported_folder_is_not_saved() {
        assert_eq!(saved_cwd(true, false, Some("/etc/evil")), None, "a framed pane's folder is remote-reported");
        assert_eq!(saved_cwd(true, true, Some("/home/u")).as_deref(), Some("/home/u"), "an ssh-profile pane restores remotely");
        assert_eq!(saved_cwd(false, false, Some("/C:/Users/me")).as_deref(), Some(crate::platform::by_os(r"C:\Users\me", "/C:/Users/me")), "a local pane keeps its folder");
        assert_eq!(saved_cwd(false, false, Some("/home/me")).as_deref(), Some("/home/me"), "a local pane keeps its folder");
        assert_eq!(saved_cwd(false, false, None), None);
        if crate::platform::IS_WINDOWS {
            assert_eq!(saved_cwd(true, true, Some("/C:/Users/evil")), None, "a drive path the remote reported is never a local start folder");
            assert_eq!(saved_cwd(true, true, Some(r"D:\x")), None);
        }
    }

    /// A shell that reported another computer is still remote when a later launch takes it back
    /// (iTerm2 saves its host's `Locality`). Only the refusing answer is saved.
    #[test]
    fn the_remote_verdict_travels_with_a_hosted_session() {
        use crate::restore_state::REMOTE_KEY;
        let reported = |host: &str| {
            let mut p = Pane::idle(1, 80, 24);
            p.own_mut().host_policy.local_names = vec!["pc".to_string()].into();
            p.own_mut().feed(format!("\x1b]1337;RemoteHost=me@{host}\x07").as_bytes());
            p
        };
        let saved = |p: &Pane| {
            let mut t = toml::Table::new();
            save_remote_mark(p, &mut t);
            t
        };
        let far = saved(&reported("far"));
        assert_eq!(far.get(REMOTE_KEY), Some(&Value::Boolean(true)));
        let text = toml::to_string(&far).unwrap();
        let mut back = Pane::idle(2, 80, 24);
        restore_remote_mark(&mut back, &Value::Table(toml::from_str(&text).unwrap()));
        back.screen().feed_restored_sized("old text", None, None, None);
        assert!(back.session_is_remote() && back.own().session_is_remote());
        assert_eq!(saved(&back).get(REMOTE_KEY), Some(&Value::Boolean(true)), "and it survives the next launch too");
        // The shell's next report decides again.
        back.own_mut().host_policy.local_names = vec!["pc".to_string()].into();
        back.own_mut().feed(b"\x1b]1337;RemoteHost=me@pc\x07");
        assert!(!back.session_is_remote());
        // A local or unreported host saves nothing, and nothing else in the key grants or refuses:
        // a 1.1.22 save has no key at all.
        assert!(saved(&reported("pc")).is_empty() && saved(&Pane::idle(1, 80, 24)).is_empty());
        for value in [None, Some(Value::Boolean(false)), Some(Value::String("true".into()))] {
            let mut t = toml::Table::new();
            if let Some(v) = value.clone() {
                t.insert(REMOTE_KEY.into(), v);
            }
            let mut p = Pane::idle(3, 80, 24);
            restore_remote_mark(&mut p, &Value::Table(t));
            assert!(!p.session_is_remote() && p.own().shell().host_local.is_none(), "{value:?}");
        }
    }

    /// Saved beside the host key, and put back only on a shell taken back, before the pane is
    /// installed (so before any output is read and before tmux panes are made).
    #[test]
    fn the_remote_verdict_is_saved_and_put_back_where_the_shell_is() {
        let code = include_str!("arrange_ui.rs").split("#[cfg(test)]").next().unwrap();
        let gate = code.split("t.insert(crate::restore_state::HOST_KEY.into()").nth(1).unwrap().split("\n        v\n").next().unwrap();
        assert!(gate.contains("save_remote_mark(p, t)"), "{gate}");
        let restore = include_str!("restore_ui.rs");
        let attach = restore.split("    pub(super) fn attach_pane(").nth(1).unwrap().split("\n    }\n").next().unwrap();
        let at = |what: &str| attach.find(what).unwrap_or_else(|| panic!("{what}"));
        assert!(at("restore_remote_mark(") < at("self.install_pane("));
        assert_eq!(restore.matches("restore_remote_mark(").count() + code.matches("restore_remote_mark(&").count(), 1, "no fresh shell takes it");
    }

    fn hosted_chain() -> crate::conductor::Conductor {
        use crate::conductor::{Conductor, Setup};
        let mut outer = Conductor::new(Setup { sshargs: "h1".into(), dcs_id: "D0".into(), client_unique_id: "A".into(), ..Setup::default() }, None, "P");
        outer.framed_pid = Some(100);
        let mut inner = Conductor::new(Setup { sshargs: "h2".into(), dcs_id: "D1".into(), client_unique_id: "B".into(), ..Setup::default() }, Some(Box::new(outer)), "Q");
        inner.framed_pid = Some(200);
        inner
    }

    fn saved_table(c: &crate::conductor::Conductor) -> Value {
        let mut t = toml::Table::new();
        t.extend(conductor_keys(c));
        Value::Table(t)
    }

    #[test]
    fn fresh_restore_drops_the_conductor() {
        use crate::ssh_recovery::{CONDUCTOR_KEY, DCS_ID_KEY, TREE_KEY};
        let c = hosted_chain();
        let v = saved_table(&c);
        // What session_value writes: the conductor's JSON, the innermost's dcs id and the tree.
        assert_eq!(v.get(CONDUCTOR_KEY).and_then(|x| x.as_str()), Some(c.json().as_str()));
        assert_eq!(v.get(DCS_ID_KEY).and_then(|x| x.as_str()), Some("D1"));
        assert_eq!(v.get(TREE_KEY).and_then(|x| x.as_str()), Some(serde_json::to_string(&c.tree()).unwrap().as_str()));
        // The keys come back only when the pane re-attaches to its hosted session; a fresh
        // restore gives none (the ssh process is gone).
        let (json, dcs, tree) = conductor_restore(true, &v).expect("re-attached");
        assert_eq!((json.as_str(), dcs.as_str()), (c.json().as_str(), "D1"));
        assert_eq!(tree, c.tree());
        assert!(crate::conductor::Conductor::from_json(&json).is_some());
        assert_eq!(conductor_restore(false, &v), None);
        // A missing key, a tree that is not one Termurion saved, or text of no sane size is refused.
        for key in [CONDUCTOR_KEY, DCS_ID_KEY, TREE_KEY] {
            let mut t = v.as_table().unwrap().clone();
            t.remove(key);
            assert_eq!(conductor_restore(true, &Value::Table(t)), None, "{key}");
        }
        let with = |key: &str, text: String| {
            let mut t = v.as_table().unwrap().clone();
            t.insert(key.into(), Value::String(text));
            Value::Table(t)
        };
        assert_eq!(conductor_restore(true, &with(TREE_KEY, "not json".into())), None);
        assert_eq!(conductor_restore(true, &with(TREE_KEY, r#"{"-5":["D",{}]}"#.into())), None);
        assert_eq!(conductor_restore(true, &with(CONDUCTOR_KEY, "x".repeat(2 * 1024 * 1024))), None);
        assert_eq!(conductor_restore(true, &with(DCS_ID_KEY, "x".repeat(1000))), None);
        assert_eq!(conductor_restore(true, &with(DCS_ID_KEY, "a\u{7}b".into())), None);
        assert_eq!(conductor_restore(true, &with(CONDUCTOR_KEY, "{}".into())), None, "a conductor that does not read");
    }

    #[test]
    fn the_ssh_flag_is_saved_with_the_host_key() {
        // F27: only a session that is or was ssh saves the flag that lets a reattached pane
        // recover in band.
        let mut t = toml::Table::new();
        assert!(!saved_ssh_session(&Value::Table(t.clone())));
        t.insert(crate::ssh_recovery::SESSION_KEY.into(), Value::Boolean(true));
        assert!(saved_ssh_session(&Value::Table(t.clone())));
        t.insert(crate::ssh_recovery::SESSION_KEY.into(), Value::String("true".into()));
        assert!(!saved_ssh_session(&Value::Table(t)), "only a boolean counts");
    }

    #[test]
    fn only_session_restoration_saves_the_chat_reference() {
        assert!(Contents::Styled(100).restoring());
        assert!(Contents::KeysOnly.restoring());
        assert!(!Contents::None.restoring(), "a saved arrangement, a file or a duplicate mints fresh references");
        assert!(!Contents::Plain.restoring());
    }

    #[test]
    fn the_timestamp_baseline_travels_with_the_session() {
        let with = |v: Value| {
            let mut t = toml::Table::new();
            t.insert(TIMESTAMP_BASELINE_KEY.into(), v);
            Value::Table(t)
        };
        assert_eq!(baseline_of(&with(Value::Float(1_760_000_000.25))), Some(1_760_000_000.25));
        assert_eq!(baseline_of(&with(Value::Integer(1_760_000_000))), Some(1_760_000_000.0));
        // Zero is no baseline; so is junk.
        assert_eq!(baseline_of(&with(Value::Float(0.0))), None);
        assert_eq!(baseline_of(&with(Value::Float(-1.0))), None);
        assert_eq!(baseline_of(&with(Value::String("x".into()))), None);
        assert_eq!(baseline_of(&Value::Table(toml::Table::new())), None);
        assert_eq!(TIMESTAMP_BASELINE_KEY, "Timestamp Baseline");
        let code = include_str!("arrange_ui.rs");
        assert!(code.contains("self.ts_baseline.insert(id, b)") && code.contains("self.ts_baseline.get(&id)"), "saved and restored");
    }

    #[test]
    fn selected_tabs_save_shares_kept_tabs_filter() {
        let code = include_str!("arrange_ui.rs").split("#[cfg(test)]").next().unwrap();
        let selected_start = code.find("SaveWhat::SelectedTabs(").unwrap();
        let selected_branch = &code[selected_start..selected_start + code[selected_start..].find("\n        }").unwrap()];
        assert!(selected_branch.contains("self.snapshot_tabs(contents, Some(&surviving), true, false, false)"));
        assert!(selected_branch.contains("self.kept_tabs(Some(&surviving), false)"));
        assert!(!selected_branch.contains("!self.is_tmux_tab(t)"));
        // Verify group_move_actions alignment logic when a recording tab sits among kept tabs and groups.
        let groups = [Some("G"), Some("G"), None];
        let parents = [None, None, None];
        // Suppose tab 1 is skipped by kept_tree and surviving kept tabs are [0, 2]; tab 0 leaves partial group G.
        let actions = crate::tab_menu::group_move_actions(&[0, 2], &groups, &parents);
        assert_eq!(actions, vec![crate::tab_menu::GroupMoveAction::LeaveGroup, crate::tab_menu::GroupMoveAction::NotGrouped]);
    }
}
