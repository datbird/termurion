//! Session restoration in the window: the state saved at focus loss, on a debounce, and at
//! quit, and the windows rebuilt from it at launch.

use super::*;
use super::arrange_ui::Contents;
use crate::arrangement::Value;
use crate::restore_state::{self, State};

impl App {
    fn state_path() -> PathBuf {
        crate::globals::default_path().with_file_name("state")
    }

    /// A change a restored window would show: the next save comes after the quiet time.
    pub(super) fn mark_state_dirty(&mut self) {
        self.state_debounce.mark(Instant::now());
    }

    /// Saves every window with its contents when the debounce says so, or now with `force`.
    pub(super) fn save_state(&mut self, force: bool) {
        let now = Instant::now();
        if self.state_frozen || !(force || self.state_debounce.due(now)) {
            return;
        }
        let kept = self.state_kept();
        // A state still being restored is not erased under it (`completeInitialization`).
        if !kept && !force && self.restoring_windows {
            return;
        }
        let undo_archives = self.undo_archived.to_values();
        let state = saved_state(kept, undo_archives, || {
            let back = self.current_window();
            let windows = self.snapshot_all(self.restore_contents(), true);
            if let Some(b) = back {
                self.enter(b);
            }
            (self.host_welcome.as_ref().filter(|_| self.host.is_some()).map(|w| w.instance.clone()), windows)
        });
        self.write_state(&state);
        self.state_debounce.written(now);
    }

    /// Whether windows are written for the next launch (`stateRestorationEnabled`).
    fn state_kept(&self) -> bool {
        crate::startup::state_kept(crate::platform::window::system_keeps_windows(), crate::platform::window::restores_on_next_launch())
    }

    /// The last window closed: nothing comes back at the next launch (iTerm2 saves a state
    /// with no windows). Later saves are off.
    pub(super) fn save_empty_state(&mut self) {
        if !self.state_frozen {
            self.write_empty_state();
            self.state_frozen = true;
        }
    }

    /// The same empty state without freezing later saves: Termurion stays resident and the next
    /// window saves as usual (m13v1 Task 7, B7).
    pub(super) fn write_empty_state(&mut self) {
        if !self.state_frozen {
            let undo_archives = self.undo_archived.to_values();
            self.write_state(&State { host: None, windows: Vec::new(), undo_archives });
        }
    }

    /// Quit: the state as it is now, before any window closes; later saves are off.
    pub(super) fn save_state_for_quit(&mut self) {
        self.hand_back_direct_reads();
        // A close made just before Quit is still waiting for Undo: it survives the relaunch too.
        self.keep_live_undo_for_quit();
        self.save_state(true);
        self.state_frozen = true;
        // Then tmux lets go, as iTerm2's quit does.
        self.tmux_detach_for_quit();
    }

    /// Quit: every pane that reads its pty itself parses what it read and gives the pty back to
    /// the host first, so the saved screen and offset hold all of it and the host reads on.
    pub(super) fn hand_back_direct_reads(&mut self) {
        // The parse thread lets go first: the last reads are the main thread's.
        self.give_back_all();
        // First: a handover still in flight is refused, its typing goes through the host.
        if let Some(h) = &self.host {
            h.end_handovers();
        }
        let started = Instant::now();
        let n = Pane::hand_back_direct_reads(self.panes.values_mut());
        if n > 0 {
            crate::rlog!("quit: {} direct reads handed back in {} ms", n, started.elapsed().as_millis());
        }
    }

    /// Whether this Quit leaves the shells running in the host for the next launch.
    pub(super) fn keep_jobs_on_quit(&self) -> bool {
        let g = &self.globals;
        let system_policy = !g.bool("OpenArrangementAtStartup") && !g.bool("OpenNoWindowsAtStartup") && self.state_kept();
        self.host.is_some() && crate::close_rules::keep_jobs(true, g.bool("RestoreWindowContents"), system_policy, g.bool("KillJobsInServersOnQuit"))
    }

    /// Termurion is ending: with `keep`, every hosted shell stays in the host; otherwise the host
    /// ends them all. Either way the frames reach the host before Termurion exits.
    pub(super) fn leave_host(&mut self, keep: bool) {
        let Some(host) = self.host.take() else { return };
        if keep {
            for p in self.panes.values_mut() {
                p.detach();
            }
        } else {
            host.kill_all();
        }
        self.give_back_all();
        self.panes.clear();
        self.focus_order.clear();
        host.close();
    }

    fn restore_contents(&self) -> Contents {
        if self.globals.bool("RestoreWindowContents") {
            Contents::Styled(self.globals.int("MaxHistoryLinesToRestore").clamp(0, 10_000_000) as usize)
        } else {
            // No text, but the shells still come back to their panes after a crash.
            Contents::KeysOnly
        }
    }

    fn write_state(&mut self, s: &State) {
        let result = restore_state::encode(s).and_then(|bytes| {
            let path = Self::state_path();
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
            }
            restore_state::write_atomic(&path, &bytes)
        });
        if result.is_ok() {
            // Termurion's own state replaces an imported one.
            let _ = std::fs::remove_file(Self::state_path().with_file_name(crate::settings_export::STATE_IMPORTED));
        }
        crate::rlog!("saving the windows for the next launch: {}", if result.is_ok() { "saved" } else { "failed" });
        match result {
            Ok(()) => self.banners.clear("state"),
            Err(e) => self.banners.set_clearing("state", format!("Could not save the windows for the next launch: {e}")),
        }
    }

    /// The windows saved at the last run, ready to rebuild: each restored session carries the
    /// banner line. None when nothing was saved; a bad file is kept as `state.bad` and a
    /// banner says why.
    pub(super) fn saved_windows(&mut self) -> Option<(Vec<Value>, Option<String>)> {
        let path = Self::state_path();
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => {
                self.banners.set_clearing("state", format!("Could not read the saved windows: {e}"));
                return None;
            }
        };
        let mut state = match restore_state::decode(&bytes) {
            Ok(s) => s,
            Err(e) => {
                let bad = path.with_file_name("state.bad");
                let kept = std::fs::rename(&path, &bad).map_or_else(|r| format!(" (it could not be moved aside: {r})"), |_| format!(" The file is kept as {}.", bad.display()));
                // Its own slot: a later successful save clears "state", not this.
                self.banners.set_standing("state-bad", format!("The saved windows could not be restored: {e}.{kept}"), "the saved windows are not read again in this run");
                return None;
            }
        };
        // Closes that can still come back from their archives, whatever the windows were.
        self.undo_archived = crate::undo_close::Archived::from_values(&state.undo_archives);
        if state.windows.is_empty() {
            return None;
        }
        // Windows that did not finish coming back last time ask first (`restoreWithIndex:`).
        if !self.restore_after_trouble(&path) {
            return None;
        }
        self.state_imported = path.with_file_name(crate::settings_export::STATE_IMPORTED).is_file();
        crate::rlog!("restoring saved windows: {}", state.windows.len());
        if self.globals.bool("LogRestorableStateSize") {
            self.write_state_sizes(&state);
        }
        // Only this launch-time read makes a saved chat reference adoptable.
        mark_adoptable(&mut state.windows);
        if self.globals.bool("ShowSessionRestoredBanner") {
            let line = restore_state::banner_text(&restore_date());
            for w in &mut state.windows {
                mark_banner(w, &line);
            }
        }
        Some((state.windows, state.host))
    }

    /// `NoSyncRestoreWindowsCount` (`iTermRestorableStateDriver.m:16`): launches that began restoring
    /// and have not finished. After one that did not, the next launch asks whether to try again;
    /// OK discards the saved windows. False when they are discarded.
    fn restore_after_trouble(&mut self, path: &std::path::Path) -> bool {
        let count = self.globals.int(crate::restore_state::COUNT_KEY);
        if count > 1 {
            let ok = crate::platform::dialog::message(None, crate::restore_state::TROUBLE_HEADING, crate::restore_state::TROUBLE_TEXT, crate::platform::dialog::Kind::AskOkCancel) == crate::platform::dialog::Answer::Ok;
            if ok {
                let _ = std::fs::remove_file(path);
                self.globals.set(crate::restore_state::COUNT_KEY, toml::Value::Integer(0));
                self.save_globals();
                return false;
            }
        }
        self.globals.set(crate::restore_state::COUNT_KEY, toml::Value::Integer(count + 1));
        self.save_globals();
        true
    }

    /// The restoration finished (`didRestoreFromIndex:`).
    pub(super) fn restore_count_reset(&mut self) {
        if self.globals.int(crate::restore_state::COUNT_KEY) != 0 {
            self.globals.set(crate::restore_state::COUNT_KEY, toml::Value::Integer(0));
            self.save_globals();
        }
    }

    /// LogRestorableStateSize (`AD:1271-1279`, `PT:15147-15150`): the sizes of the saved state as
    /// iTerm2's `sizeInfo` lists them, whole and per window, in owner-only files (sizes, never content).
    fn write_state_sizes(&mut self, state: &State) {
        let pid = std::process::id();
        let mut root = toml::Table::new();
        if let Some(h) = &state.host {
            root.insert("Host Instance".into(), Value::String(h.clone()));
        }
        root.insert("Windows".into(), Value::Array(state.windows.clone()));
        let mut files = vec![(format!("statesize.app-{pid}.txt"), crate::state_size::size_info(&Value::Table(root)))];
        for (i, w) in state.windows.iter().enumerate() {
            files.push((format!("statesize.window-{pid}-{}.txt", i + 1), crate::state_size::size_info(w)));
        }
        for (name, text) in files {
            if let Err(e) = crate::dlog::save_private(&name, text.as_bytes()) {
                self.banners.set_clearing("state-size", format!("Could not write {name}: {e}"));
                return;
            }
        }
        self.banners.clear("state-size");
    }

    /// Matches the saved sessions against the host's running ones: a match is marked to take
    /// its shell back (no banner); ended sessions nobody claims are forgotten. Returns the
    /// running sessions nobody claims, as (id, pid).
    pub(super) fn plan_reattach(&mut self, windows: &mut [Value], saved_instance: Option<&str>) -> Vec<(u64, u32)> {
        let (Some(host), Some(welcome)) = (self.host.clone(), self.host_welcome.clone()) else { return Vec::new() };
        let mut sessions = Vec::new();
        for w in windows.iter_mut() {
            sessions_mut(w, &mut sessions);
        }
        let mut keys: Vec<Option<crate::reattach::HostKey>> = sessions.iter().map(|s| s.get(restore_state::HOST_KEY).and_then(parse_host_key)).collect();
        // A workgroup's buried members are embedded in its shown member's session: their hosted shells
        // are claimed too, or each would come back as an orphan tab of its own.
        let parents = sessions.len();
        let mut owners: Vec<(usize, usize)> = Vec::new();
        for (i, s) in sessions.iter().enumerate() {
            for (k, m) in crate::workgroup_restore::embedded(s).into_iter().enumerate() {
                owners.push((i, k));
                keys.push(m.get(restore_state::HOST_KEY).and_then(parse_host_key));
            }
        }
        let plan = crate::reattach::plan(&keys, saved_instance, &welcome.instance, &welcome.sessions);
        for (i, id, since) in &plan.attach {
            let pid = keys[*i].as_ref().map_or(0, |k| k.pid);
            let mut t = toml::Table::new();
            t.insert("Id".into(), Value::Integer(*id as i64));
            t.insert("Pid".into(), Value::Integer(pid as i64));
            t.insert("Since".into(), Value::Integer(*since as i64));
            let target = match i.checked_sub(parents) {
                None => Some(&mut *sessions[*i]),
                Some(n) => owners.get(n).and_then(|(p, k)| crate::workgroup_restore::embedded_mut(&mut *sessions[*p]).into_iter().nth(*k)),
            };
            if let Some(target) = target {
                target.insert(crate::arrangement::ATTACH_KEY.into(), Value::Table(t));
                // The job came back: no "Session Contents Restored" banner (iTerm2).
                target.remove(crate::arrangement::BANNER_KEY);
            }
        }
        for id in &plan.forget {
            host.forget(*id);
        }
        plan.orphans.iter().filter_map(|id| welcome.sessions.iter().find(|l| l.id == *id).map(|l| (l.id, l.pid))).collect()
    }

    /// Takes over a shell the host still runs, as a new pane. Its output from `since` follows
    /// the restored contents; when the host dropped part of it, the pane is repainted. The
    /// shell's saved cookie goes back in the jar as a Session cookie, so `ITERM2_COOKIE` in
    /// its environment still works (`PS:2243-2245`), and its remote verdict goes back before
    /// the pane is installed. `session` is what was saved of it; None for a shell nothing was.
    pub(super) fn attach_pane(&mut self, rect: Rect, guid: Option<&str>, host_id: u64, pid: u32, since: u64, session: Option<&Value>) -> Result<PaneId, String> {
        let host = self.host.clone().ok_or("no session host is running")?;
        let p = self.profile(guid);
        let cell = self.profile_cell(&p);
        // The grid is less the pane's room (scrollbar strip, timestamps), as every new pane's is.
        let id = self.next_id;
        let (cols, rows) = self.grid_size_in(rect, cell, self.pane_room_for(id, &p));
        host.set_direct(self.globals.bool("ReadSessionOutputInApp"));
        let (pty, _from, dropped) = host.attach(host_id, pid, since, self.pane_notify(id))?;
        self.next_id += 1;
        let mut pane = Pane::attached(id, pty, cols, rows);
        let cookie = session.and_then(saved_cookie);
        if let Some(c) = &cookie {
            self.api_jar.lock().unwrap().add(c, crate::api_auth::CookieUse::Session);
        }
        pane.cookie = cookie;
        if let Some(s) = session {
            super::arrange_ui::restore_remote_mark(&mut pane, s);
        }
        self.install_pane(id, pane, &p, false);
        if dropped
            && let Some(pane) = self.panes.get_mut(&id) {
                // A visible mark where output is missing, then a repaint.
                let grays = restore_state::banner_grays(pane.screen().palette.bg);
                pane.screen().feed_restored("", None, Some(("Output was cut short while Termurion was closed.", grays)));
                pane.jiggle();
            }
        Ok(id)
    }

    /// Host sessions nobody claimed: a tab each in this (new) window, the default profile,
    /// the whole output the host kept, a repaint, and iTerm2's notice.
    pub(super) fn adopt_orphans(&mut self, sessions: &[(u64, u32)]) {
        let area = self.content_area();
        for (host_id, pid) in sessions {
            match self.attach_pane(area, None, *host_id, *pid, 0, None) {
                Ok(id) => {
                    if let Some(p) = self.panes.get_mut(&id) {
                        p.jiggle();
                    }
                    self.tabs.push(Tab::new(self.next_tab_id, Layout::new(id), id));
                    self.next_tab_id += 1;
                }
                Err(e) => self.banners.set("reattach", format!("A running shell could not be taken back: {e}")),
            }
        }
        self.active = 0;
        if !self.tabs.is_empty() {
            self.banners.set_standing("orphan", "This already-running session was restored but its contents were not saved.", "the session restored without its contents stays so");
        }
        self.relayout();
    }
}

/// The state to write: with `kept` off, no windows, so nothing comes back (iTerm2 erases its
/// state). The closes Undo can still bring back from archives stay either way.
fn saved_state(kept: bool, undo_archives: Vec<Value>, full: impl FnOnce() -> (Option<String>, Vec<Value>)) -> State {
    let (host, windows) = if kept { full() } else { (None, Vec::new()) };
    State { host, windows, undo_archives }
}

/// The saved windows as (hotkey windows, the others).
pub(super) fn split_saved(windows: Vec<Value>) -> (Vec<Value>, Vec<Value>) {
    windows.into_iter().partition(|w| crate::arrangement::hotkey_guid(w).is_some())
}

/// Every saved session's chat reference becomes adoptable (launch-time restoration only).
fn mark_adoptable(windows: &mut [Value]) {
    let mut sessions = Vec::new();
    for w in windows.iter_mut() {
        sessions_mut(w, &mut sessions);
    }
    for s in sessions {
        crate::arrangement::mark_adoptable(s);
        for m in crate::workgroup_restore::embedded_mut(s) {
            crate::arrangement::mark_adoptable(m);
        }
    }
}

/// The session tables of a window table, in reading order.
fn sessions_mut<'a>(v: &'a mut Value, out: &mut Vec<&'a mut toml::Table>) {
    match v {
        Value::Table(t) => {
            if t.get("View Type").and_then(|x| x.as_str()) == Some("SessionView") {
                if let Some(Value::Table(s)) = t.get_mut("Session") {
                    out.push(s);
                }
                return;
            }
            for (_, x) in t.iter_mut() {
                sessions_mut(x, out);
            }
        }
        Value::Array(a) => {
            for x in a.iter_mut() {
                sessions_mut(x, out);
            }
        }
        _ => {}
    }
}

pub(super) fn host_key_value(id: u64, pid: u32, offset: u64) -> Value {
    let mut t = toml::Table::new();
    t.insert("Id".into(), Value::Integer(id as i64));
    t.insert("Pid".into(), Value::Integer(pid as i64));
    t.insert("Offset".into(), Value::Integer(offset as i64));
    Value::Table(t)
}

fn parse_host_key(v: &Value) -> Option<crate::reattach::HostKey> {
    let n = |k: &str| v.get(k).and_then(|x| x.as_integer()).filter(|i| *i >= 0);
    Some(crate::reattach::HostKey { id: n("Id")? as u64, pid: u32::try_from(n("Pid")?).ok()?, offset: n("Offset")? as u64 })
}

/// A session's saved cookie ("Reusable Cookie", beside `HOST_KEY`), when it is one Termurion could
/// have minted.
pub(super) fn saved_cookie(session: &Value) -> Option<String> {
    session.get(crate::session_env::REUSABLE_COOKIE_KEY).and_then(|v| v.as_str()).filter(|c| crate::session_env::is_cookie(c)).map(str::to_string)
}

/// The stable id a session saved for the launch's restoration, canonical, when it is one Termurion
/// could have minted (the marker `arrangement::mark_adoptable` sets at launch).
pub(super) fn stable_id_in(session: &Value) -> Option<String> {
    crate::arrangement::adoptable_stable_id(session)
}

/// A session marked to take its shell back: (host session id, pid, output offset).
pub(super) fn attach_key(session: &Value) -> Option<(u64, u32, u64)> {
    let t = session.get(crate::arrangement::ATTACH_KEY)?;
    let n = |k: &str| t.get(k).and_then(|x| x.as_integer()).filter(|i| *i >= 0);
    Some((n("Id")? as u64, u32::try_from(n("Pid")?).ok()?, n("Since")? as u64))
}

/// Every session with restored contents gets the banner line.
fn mark_banner(v: &mut Value, line: &str) {
    match v {
        Value::Table(t) => {
            if t.get("View Type").and_then(|x| x.as_str()) == Some("SessionView") {
                if let Some(Value::Table(s)) = t.get_mut("Session") {
                    if s.contains_key(crate::arrangement::STYLED_KEY) {
                        s.insert(crate::arrangement::BANNER_KEY.into(), Value::String(line.into()));
                    }
                    for m in crate::workgroup_restore::embedded_mut(s) {
                        if m.contains_key(crate::arrangement::STYLED_KEY) {
                            m.insert(crate::arrangement::BANNER_KEY.into(), Value::String(line.into()));
                        }
                    }
                }
                return;
            }
            for (_, x) in t.iter_mut() {
                mark_banner(x, line);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| mark_banner(x, line)),
        _ => {}
    }
}

/// Now, in the person's locale: the short date and the time without seconds.
fn restore_date() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let now = crate::stamps::local(secs);
    format!("{} at {}", crate::stamps::short_date(&now), crate::stamps::short_time(&now))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state file as 1.1.20 wrote it: two windows, one of them the hotkey window.
    const OLD_STATE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Version</key><integer>1</integer>
<key>Host Instance</key><string>abc</string>
<key>Windows</key><array>
<dict><key>Terminal Guid</key><string>one</string></dict>
<dict><key>Terminal Guid</key><string>two</string></dict>
</array>
</dict></plist>"#;

    #[test]
    fn a_1_1_20_state_comes_back_under_policy_0() {
        let state = restore_state::decode(OLD_STATE.as_bytes()).expect("1.1.20's format");
        let (hotkey, regular) = split_saved(state.windows);
        assert_eq!((hotkey.len(), regular.len()), (0, 2));
        let prefs = crate::startup::StartupPrefs { open_profiles_window: false, policy: crate::startup::SYSTEM, always_open: false, open_new_window: true };
        assert!(crate::startup::plan_with(prefs, false, false, !regular.is_empty()).restore);
        // iTerm2 restores whatever exists: the system setting is asked when saving, never here.
        let m = include_str!("mod.rs");
        let launch = &m[m.find("let mut saved = if (system_policy || hotkey_only)").unwrap()..m.find("let early = crate::startup::plan_with(").unwrap()];
        assert!(!launch.contains("system_keeps") && !launch.contains("state_kept") && !launch.contains("system_restores") && !launch.contains("retain"), "{launch}");
    }

    #[test]
    fn restoration_off_writes_no_windows() {
        let full = || (Some("abc".to_string()), vec![Value::Boolean(true)]);
        let kept = saved_state(true, vec![Value::Integer(1)], full);
        assert_eq!((kept.host.as_deref(), kept.windows.len(), kept.undo_archives.len()), (Some("abc"), 1, 1));
        let off = saved_state(false, vec![Value::Integer(1)], || panic!("no snapshot is taken"));
        assert_eq!((off.host, off.windows.len(), off.undo_archives.len()), (None, 0, 1), "archived closes stay");
        let src = include_str!("restore_ui.rs");
        let save = &src[src.find("pub(super) fn save_state(&mut self").unwrap()..src.find("pub(super) fn save_empty_state(").unwrap()];
        assert!(save.contains("self.state_kept()") && save.contains("saved_state("), "{save}");
    }
    use crate::arrangement::{ADOPT_REF_KEY, SESSION_REF_KEY};

    fn detach_for_quit() -> &'static str {
        let ui = include_str!("tmux_tabs_ui.rs");
        let from = ui.find("pub(super) fn tmux_detach_for_quit(").expect("tmux_detach_for_quit");
        &ui[from..from + ui[from..].find("\n    }\n").unwrap()]
    }

    /// Quit detaches tmux once the state is saved, unless the jobs stay for the next launch
    /// (`applicationWillTerminateLeavingSessionsRunning:`).
    #[test]
    fn quit_without_keeping_jobs_detaches_tmux() {
        use super::super::tmux_tabs_ui::stays_attached_on_quit;
        assert!(!stays_attached_on_quit(false, true, true));
        let src = include_str!("restore_ui.rs").split("#[cfg(test)]").next().unwrap();
        let from = src.find("pub(super) fn save_state_for_quit(").unwrap();
        let quit = &src[from..from + src[from..].find("\n    }\n").unwrap()];
        assert!(quit.find("self.state_frozen = true;").unwrap() < quit.find("self.tmux_detach_for_quit();").expect("quit detaches tmux"));
        let detach = detach_for_quit();
        assert!(detach.contains("self.tmux_print(gw, \"Detaching...\")") && detach.contains("t.gw.detach();") && detach.contains("self.tmux_flush(gw);"), "{detach}");
    }

    #[test]
    fn quit_keeping_jobs_leaves_tmux_attached() {
        use super::super::tmux_tabs_ui::stays_attached_on_quit;
        assert!(stays_attached_on_quit(true, true, true), "a gateway saved as a gateway");
        assert!(!stays_attached_on_quit(true, true, false), "a buried gateway is not saved");
        let detach = detach_for_quit();
        let ask = detach.find("stays_attached_on_quit(keep, t.ctl.session.is_some(), in_a_tab)").expect("quit asks");
        assert!(detach.contains("self.keep_jobs_on_quit()") && ask < detach.find("t.gw.detach();").unwrap(), "{detach}");
    }

    #[test]
    fn quit_detaches_an_attaching_gateway() {
        use super::super::tmux_tabs_ui::stays_attached_on_quit;
        // tmux has not named its session: it is restored as a plain session.
        assert!(!stays_attached_on_quit(true, false, true));
    }

    #[test]
    fn a_launch_read_makes_saved_references_adoptable() {
        let session = |guid: &str| {
            let mut s = toml::Table::new();
            s.insert(SESSION_REF_KEY.into(), Value::String(guid.into()));
            let mut v = toml::Table::new();
            v.insert("View Type".into(), Value::String("SessionView".into()));
            v.insert("Session".into(), Value::Table(s));
            Value::Table(v)
        };
        let mut window = toml::Table::new();
        window.insert("Tabs".into(), Value::Array(vec![session("6F1C2A3B-0000-4000-8000-000000000001"), session("6F1C2A3B-0000-4000-8000-000000000002")]));
        let mut windows = [Value::Table(window)];
        mark_adoptable(&mut windows);
        let mut sessions = Vec::new();
        sessions_mut(&mut windows[0], &mut sessions);
        assert_eq!(sessions.len(), 2);
        for s in sessions {
            assert!(s.get(SESSION_REF_KEY).is_none() && s.get(ADOPT_REF_KEY).is_some());
        }
    }

    #[test]
    fn stable_id_survives_a_restoration_only() {
        use super::super::arrange_ui::{carry_ids, Contents};
        const ID: &str = "ptys_0123456789ABW";
        // Session restoration saves the id and the launch read makes it adoptable.
        let mut t = toml::Table::new();
        carry_ids(&mut t, Contents::Styled(100), "6F1C2A3B-0000-4000-8000-000000000001", ID, None);
        assert_eq!(t.get(crate::arrangement::STABLE_ID_KEY).and_then(|v| v.as_str()), Some(ID));
        let mut window = toml::Table::new();
        let mut view = toml::Table::new();
        view.insert("View Type".into(), Value::String("SessionView".into()));
        view.insert("Session".into(), Value::Table(t));
        window.insert("Tabs".into(), Value::Array(vec![Value::Table(view)]));
        let mut windows = [Value::Table(window)];
        mark_adoptable(&mut windows);
        let mut sessions = Vec::new();
        sessions_mut(&mut windows[0], &mut sessions);
        let back = Value::Table(sessions[0].clone());
        assert_eq!(stable_id_in(&back).as_deref(), Some(ID));
        // An arrangement, a file or a duplicate holds no id at all, with or without contents.
        for c in [Contents::None, Contents::Plain] {
            let mut t = toml::Table::new();
            carry_ids(&mut t, c, "6F1C2A3B-0000-4000-8000-000000000001", ID, Some("Codex"));
            assert!(t.is_empty(), "{c:?}");
        }
        // A saved value that is not a stable id gives None, so a fresh id is minted.
        let mut bad = toml::Table::new();
        bad.insert(crate::arrangement::ADOPT_STABLE_KEY.into(), Value::String("ptys_bad".into()));
        assert_eq!(stable_id_in(&Value::Table(bad)), None);
    }

    #[test]
    fn an_arrangement_never_carries_the_pick() {
        use super::super::arrange_ui::{carry_ids, Contents};
        let guid = "6F1C2A3B-0000-4000-8000-000000000001";
        for c in [Contents::None, Contents::Plain] {
            let mut t = toml::Table::new();
            carry_ids(&mut t, c, guid, "ptys_0123456789ABW", Some("Codex"));
            assert!(t.get(crate::arrangement::FX_PROFILE_KEY).is_none(), "{c:?}");
        }
        let mut t = toml::Table::new();
        carry_ids(&mut t, Contents::Styled(100), guid, "ptys_0123456789ABW", Some("Codex"));
        assert_eq!(t.get(crate::arrangement::FX_PROFILE_KEY).and_then(|v| v.as_str()), Some("Codex"));
    }
}
