//! Session-local profiles in the window: a pane divorces its profile when a program
//! changes one of its settings, and remarries when it switches profile.

use super::*;

impl App {
    /// The pane's private profile copy, made now if it has none. Its Guid, or None for a
    /// pane that is gone.
    pub(super) fn divorce(&mut self, pane: PaneId) -> Option<String> {
        let guid = self.panes.get(&pane)?.profile.clone();
        let new_guid = self.store.divorce(&guid);
        self.panes.get_mut(&pane)?.profile = new_guid.clone();
        Some(new_guid)
    }

    /// The profile a new session based on `pane` starts with (`ProfileModel
    /// profileForCreatingNewSessionBasedOn:`): the pane's saved profile, or, when the pane has
    /// a private copy, a new copy of it with a fresh Guid. Its Guid, or None for a pane that
    /// is gone.
    pub(super) fn profile_for_new_session(&mut self, pane: PaneId) -> Option<String> {
        let guid = self.panes.get(&pane)?.profile.clone();
        let Some(copy) = self.store.sessions.iter().find(|s| s.profile.guid() == guid) else { return Some(guid) };
        let mut copy = copy.clone();
        let fresh = uuid::Uuid::new_v4().to_string().to_uppercase();
        copy.profile.set(crate::profile::GUID, toml::Value::String(fresh.clone()));
        self.store.sessions.push(copy);
        Some(fresh)
    }

    /// Sets or removes (None) values on the pane's own copy of its profile, and redraws. It never
    /// drops a palette-owned binding (`PS:8384-8394`); the Settings color writers do
    /// (`bindings::drop_for_write`).
    pub(super) fn set_session_values(&mut self, pane: PaneId, values: &[(String, Option<toml::Value>)]) {
        // A session's type is fixed when it is created: no write turns a terminal into a browser or
        // back (iTerm2 0ab4c83f7).
        let values = crate::session_profile::without_type_change(self.is_browser_pane(pane), values);
        let values = &values[..];
        let Some(guid) = self.divorce(pane) else { return };
        self.store.set_session(&guid, values);
        // A hotkey works in every app: one a program wrote is stored but inert until the person
        // allows it (the person's own edit goes through `set_session_hotkey`).
        if let Some((_, v)) = values.iter().find(|(k, _)| k == "Session Hotkey") {
            let s = v.as_ref().and_then(crate::hotkey::Shortcut::from_value);
            self.session_hotkey_from_program(pane, s, crate::session_hotkeys::Origin::Program);
        }
        // A program that sets colors with escape sequences (tmux sends a cursor color on every pane
        // switch) rewrites colors only: the pane redoes its colors, not the whole profile.
        if crate::session_profile::reload_for(values.iter().map(|(k, _)| k.as_str())) == crate::session_profile::Reload::Colors {
            self.refresh_pane_colors(pane, values.iter().map(|(k, _)| k.as_str()).collect());
            return;
        }
        self.refresh_panes();
        // Show Status Bar on a pane that is not focused, or in another window, changes
        // that pane's room only.
        self.relayout_changed_windows();
    }

    /// The colors half of a profile reload for one pane (iTerm2's `reloadColorsFromProfile:`): its
    /// palette and cursor look from the profile it uses now, then only what a changed color feeds.
    /// No font, layout, status bar, trigger or binding work, and nothing of other panes.
    pub(super) fn refresh_pane_colors(&mut self, pane: PaneId, keys: Vec<&str>) {
        let dark = self.dark();
        let report = {
            let Some(p) = self.panes.get_mut(&pane) else { return };
            let Some(profile) = self.store.get(&p.profile) else { return };
            p.restyle_report(crate::palette::Palette::from_profile(profile, dark), crate::screen::Look::from_profile(profile))
        };
        if !report.is_empty() {
            self.write_dark_mode_report(pane, &report);
        }
        let named = |base: &str| keys.iter().any(|&k| k.strip_suffix(" (Dark)").or_else(|| k.strip_suffix(" (Light)")).unwrap_or(k) == base);
        // tmux learns the foreground and background; the cursor's color is not its business.
        if named("Foreground Color") || named("Background Color") {
            self.tmux_resend_colors();
        }
        if named("Tab Color") {
            self.tmux_save_tab_colors();
        }
        if named("Active Pane Border Color") {
            self.apply_border_everywhere();
        }
        self.redraw();
    }

    /// A session's type is fixed when it is created (iTerm2 0ab4c83f7). A saved profile that changed
    /// type under a session using it (Settings > General > Profile Type rewrites its Custom Command)
    /// would turn a terminal into a browser or the reverse while its view stays as it was, and open
    /// sessions lost their tab and window names. Such a session gets its own copy of the profile
    /// that keeps its command type and follows everything else. Copies already keep theirs
    /// (`SessionProfile::merge`). Runs before the copies are merged.
    pub(super) fn keep_session_types(&mut self) {
        let ids: Vec<PaneId> = self.panes.keys().copied().collect();
        for id in ids {
            let browser = self.is_browser_pane(id);
            let Some(guid) = self.panes.get(&id).map(|p| p.profile.clone()) else { continue };
            if self.store.is_session(&guid) {
                continue;
            }
            let Some(now) = self.store.get(&guid).map(|p| p.string(crate::session_profile::TYPE_KEY)) else { continue };
            if crate::browser::is_browser(&now) == browser {
                // What a terminal session's command was, for when its profile stops saying so.
                if !browser {
                    self.pane_commands.insert(id, now);
                }
                continue;
            }
            let own = if browser { crate::browser::BROWSER_VALUE.to_string() } else { self.pane_commands.get(&id).cloned().unwrap_or_else(|| "No".to_string()) };
            let Some(copy) = self.divorce(id) else { continue };
            self.store.set_session(&copy, &[(crate::session_profile::TYPE_KEY.to_string(), Some(toml::Value::String(own)))]);
        }
        self.pane_commands.retain(|id, _| self.panes.contains_key(id));
    }

    /// The pane takes a saved profile; any private copy (and what it overrode) goes.
    pub(super) fn remarry(&mut self, pane: PaneId, guid: &str) {
        if let Some(p) = self.panes.get_mut(&pane) {
            let old = std::mem::replace(&mut p.profile, guid.to_string());
            self.forget_session_profile(&old);
        }
        self.refresh_panes();
    }

    /// Puts `values` on a session copy, stores it under `guid` and returns the Guid. Pane-free (P8):
    /// the caller forgets it (`forget_session_profile`) when no pane takes it.
    pub(super) fn add_session_copy(&mut self, mut copy: crate::session_profile::SessionProfile, shared: &crate::profile::Profile, values: &[(String, Option<toml::Value>)], guid: String) -> String {
        copy.set(values, shared);
        self.store.sessions.push(copy);
        guid
    }

    /// Drops the private profile copy of a pane that closed.
    pub(super) fn forget_session_profile(&mut self, guid: &str) {
        if self.panes.values().any(|p| p.profile == guid) {
            return;
        }
        self.store.sessions.retain(|s| s.profile.guid() != guid);
    }
}
