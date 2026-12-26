//! iTerm2's session-local ("divorced") profiles: when a program changes a profile setting
//! for one session (SetProfileProperty, SetBackgroundImageFile), that session gets a private
//! copy of its profile with a fresh Guid. Later edits to the shared profile still reach
//! the copy, except for the keys the session changed.

use std::collections::BTreeSet;

use toml::Value;

use crate::profile::{GUID, Profile};

/// The key that names the shared profile a session copy came from.
pub const ORIGINAL_GUID: &str = "Original Guid";

#[derive(Clone, Debug)]
pub struct SessionProfile {
    pub profile: Profile,
    /// Keys whose value differs from the shared profile's because the session set them.
    pub overridden: BTreeSet<String>,
}

/// A private copy of `shared` for one session.
pub fn divorce(shared: &Profile, new_guid: String) -> SessionProfile {
    let mut profile = shared.clone();
    profile.set(ORIGINAL_GUID, Value::String(shared.guid()));
    profile.set(GUID, Value::String(new_guid));
    SessionProfile { profile, overridden: BTreeSet::new() }
}

/// If `guid` is a divorced session copy whose Name differs from its original profile's Name,
/// returns that custom session name.
pub fn has_name_of_its_own(store: &crate::store::Store, guid: &str) -> Option<String> {
    let s = store.sessions.iter().find(|s| s.profile.guid() == guid)?;
    if !s.overridden.contains(crate::profile::NAME) {
        return None;
    }
    let own = s.profile.name();
    let orig = store.get(&s.original_guid()).map(Profile::name);
    (orig.as_deref() != Some(own.as_str())).then_some(own)
}

/// The custom session name a profile change keeps (SetProfile): none when the new profile
/// already has that name, so the session is not made a copy again for nothing.
pub fn name_kept_on_profile_change(own: Option<String>, new_profile_name: &str) -> Option<String> {
    own.filter(|n| n != new_profile_name)
}

/// The key that makes a profile a terminal's or a browser's.
pub const TYPE_KEY: &str = "Custom Command";

fn browser_of(p: &Profile) -> bool {
    crate::browser::is_browser(&p.string(TYPE_KEY))
}

/// A write of `values` to a live session whose type is `browser`: a Custom Command that would make
/// it the other kind is dropped, so the session keeps the type it was created with (iTerm2
/// 0ab4c83f7; a terminal that claimed to be a browser lost its tab and window names).
pub fn without_type_change(browser: bool, values: &[(String, Option<Value>)]) -> Vec<(String, Option<Value>)> {
    values
        .iter()
        .filter(|(k, v)| {
            k != TYPE_KEY || v.as_ref().and_then(Value::as_str).is_some_and(crate::browser::is_browser) == browser
        })
        .cloned()
        .collect()
}

/// What a profile write needs the session to redo. Only a color needs just the colors; any other
/// key, and any key nobody classified, runs the full reload: a mistake there is slow, never wrong
/// (iTerm2 d2d73e836).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reload {
    Colors,
    Everything,
}

/// The reload the keys of a write call for: the colors alone when every key is a color of the
/// profile (a base key or its Light or Dark variant), and the whole reload for an empty write.
pub fn reload_for<'a>(keys: impl IntoIterator<Item = &'a str>) -> Reload {
    let mut any = false;
    for k in keys {
        any = true;
        if !crate::bindings::is_color_key(k) {
            return Reload::Everything;
        }
    }
    if any { Reload::Colors } else { Reload::Everything }
}

/// What a colors-only reload does beyond the pane's own palette and cursor, by the keys written:
/// tmux hears the foreground and background (and not a cursor color), its tab color hears the tab
/// color, and every window's border follows the border color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColorFollowUps {
    pub tmux_colors: bool,
    pub tmux_tab_color: bool,
    pub border: bool,
}

pub fn color_follow_ups<'a>(keys: impl IntoIterator<Item = &'a str>) -> ColorFollowUps {
    let mut out = ColorFollowUps::default();
    for k in keys {
        match k.strip_suffix(" (Dark)").or_else(|| k.strip_suffix(" (Light)")).unwrap_or(k) {
            "Foreground Color" | "Background Color" => out.tmux_colors = true,
            "Tab Color" => out.tmux_tab_color = true,
            "Active Pane Border Color" => out.border = true,
            _ => {}
        }
    }
    out
}

/// Keys that belong to the copy itself, never compared with the shared profile.
fn own(key: &str) -> bool {
    key == GUID || key == ORIGINAL_GUID
}

impl SessionProfile {
    pub fn original_guid(&self) -> String {
        self.profile.get(ORIGINAL_GUID).and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
    }

    /// Sets (Some) or removes (None) values, then works out which keys are overridden.
    pub fn set(&mut self, values: &[(String, Option<Value>)], shared: &Profile) {
        for (k, v) in values {
            if own(k) {
                continue;
            }
            match v {
                Some(v) => self.profile.set(k, v.clone()),
                None => {
                    self.profile.values.remove(k);
                }
            }
            if self.profile.values.get(k) != shared.values.get(k) {
                self.overridden.insert(k.clone());
            } else {
                self.overridden.remove(k);
            }
        }
    }

    /// The copy was edited in place: every key that differs from `shared` is overridden.
    pub fn recompute(&mut self, shared: &Profile) {
        self.overridden = self.profile.values.keys().chain(shared.values.keys()).filter(|k| !own(k) && self.profile.values.get(*k) != shared.values.get(*k)).cloned().collect();
    }

    /// The shared profile changed: keys the session did not override follow it.
    pub fn merge(&mut self, shared: &Profile) {
        // The shared profile changed type (Settings > General > Profile Type rewrites its Custom
        // Command): this session keeps its own and follows the rest (iTerm2 0ab4c83f7).
        if browser_of(shared) != browser_of(&self.profile) {
            self.overridden.insert(TYPE_KEY.to_string());
        }
        for (k, v) in &shared.values {
            if !own(k) && !self.overridden.contains(k) {
                self.profile.values.insert(k.clone(), v.clone());
            }
        }
        let gone: Vec<String> = self.profile.values.keys().filter(|k| !own(k) && !self.overridden.contains(*k) && !shared.values.contains_key(*k)).cloned().collect();
        for k in gone {
            self.profile.values.remove(&k);
        }
        let values = &self.profile.values;
        self.overridden.retain(|k| values.get(k) != shared.values.get(k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_custom_name_equal_to_the_new_profile_is_not_kept() {
        assert_eq!(name_kept_on_profile_change(Some("Work".into()), "Work"), None);
        assert_eq!(name_kept_on_profile_change(Some("Build box".into()), "Work"), Some("Build box".into()));
        assert_eq!(name_kept_on_profile_change(None, "Work"), None);
    }

    fn shared() -> Profile {
        let mut p = Profile::stock();
        p.set(GUID, Value::String("shared-guid".into()));
        p.set("Blend", Value::Float(0.5));
        p.set("Cursor Type", Value::Integer(2));
        p
    }

    #[test]
    fn divorce_copies_with_fresh_guid() {
        let s = divorce(&shared(), "new-guid".into());
        assert_eq!(s.profile.guid(), "new-guid");
        assert_eq!(s.original_guid(), "shared-guid");
        assert_eq!(s.profile.float("Blend"), 0.5);
        assert!(s.overridden.is_empty());
    }

    #[test]
    fn overrides_survive_shared_edits() {
        let mut base = shared();
        let mut s = divorce(&base, "g".into());
        s.set(&[("Blend".into(), Some(Value::Float(0.9)))], &base);
        assert!(s.overridden.contains("Blend"));
        base.set("Blend", Value::Float(0.2));
        base.set("Cursor Type", Value::Integer(1));
        s.merge(&base);
        assert_eq!(s.profile.float("Blend"), 0.9, "the session's value stays");
        assert_eq!(s.profile.int("Cursor Type"), 1, "the rest follows the shared edit");
        base.set("Blend", Value::Float(0.9));
        s.merge(&base);
        assert!(!s.overridden.contains("Blend"), "equal again: no longer an override");
        base.set("Blend", Value::Float(0.3));
        s.merge(&base);
        assert_eq!(s.profile.float("Blend"), 0.3);
        assert_eq!(s.profile.guid(), "g", "the Guids stay the session's");
        assert_eq!(s.original_guid(), "shared-guid");
        // A key the shared profile drops goes from the session too.
        base.values.remove("Cursor Type");
        s.merge(&base);
        assert!(!s.profile.values.contains_key("Cursor Type"));
    }

    fn typed(base: &Profile, command: &str) -> Profile {
        let mut p = base.clone();
        p.set(TYPE_KEY, Value::String(command.into()));
        p
    }

    /// A shared profile that turns into a browser (or back) leaves its open sessions what they
    /// are; they still follow every other edit. The names the person gave their tabs stay.
    #[test]
    fn changing_profile_type_keeps_names() {
        let mut base = typed(&shared(), "No");
        base.set("Name", Value::String("Work".into()));
        let mut terminal = divorce(&base, "t".into());
        // A browser session made from a terminal profile, as `open_in_browser_pane` makes it.
        let mut browser = divorce(&base, "b".into());
        browser.set(&[(TYPE_KEY.into(), Some(Value::String(crate::browser::BROWSER_VALUE.into())))], &base);
        let mut edited = typed(&base, crate::browser::BROWSER_VALUE);
        edited.set("Blend", Value::Float(0.1));
        terminal.merge(&edited);
        browser.merge(&edited);
        assert!(!browser_of(&terminal.profile), "the terminal session stays a terminal");
        assert!(terminal.overridden.contains(TYPE_KEY));
        assert_eq!(terminal.profile.float("Blend"), 0.1, "and follows the rest of the shared profile");
        assert!(browser_of(&browser.profile), "the browser session stays a browser");
        // The profile turns back into a terminal: the browser session keeps its type again.
        let back = typed(&edited, "Yes");
        terminal.merge(&back);
        browser.merge(&back);
        assert_eq!(terminal.profile.string(TYPE_KEY), "No", "the session's own command stays until it matches the shared one");
        assert!(terminal.overridden.contains(TYPE_KEY));
        assert!(browser_of(&browser.profile));
        assert!(browser.overridden.contains(TYPE_KEY));
        // A session-specific write cannot change the type either.
        let write = [(TYPE_KEY.to_string(), Some(Value::String(crate::browser::BROWSER_VALUE.into()))), ("Blend".to_string(), Some(Value::Float(0.4)))];
        let kept = without_type_change(false, &write);
        assert_eq!(kept, vec![("Blend".to_string(), Some(Value::Float(0.4)))]);
        assert_eq!(without_type_change(true, &write), write.to_vec(), "a browser asking to be a browser is no change");
        let to_terminal = [(TYPE_KEY.to_string(), Some(Value::String("No".into())))];
        assert!(without_type_change(true, &to_terminal).is_empty());
        assert!(without_type_change(true, &[(TYPE_KEY.to_string(), None)]).is_empty(), "removing the key is a change to a terminal");
        assert_eq!(without_type_change(false, &to_terminal), to_terminal.to_vec());
    }

    /// A program that sets colors with escape sequences (a cursor color on every tmux pane switch)
    /// rewrites colors only: those writes reload the colors, never the whole profile. A write that
    /// holds anything else, or a key nobody classified, reloads everything.
    #[test]
    fn an_escape_color_change_reloads_only_colors_and_keeps_copy_mode() {
        assert_eq!(reload_for(["Cursor Color"]), Reload::Colors);
        assert_eq!(reload_for(["Cursor Color (Dark)", "Background Color (Light)", "Ansi 3 Color"]), Reload::Colors);
        assert_eq!(reload_for(["Badge Color", "Tab Color"]), Reload::Colors);
        assert_eq!(reload_for(["Cursor Color", "Blend"]), Reload::Everything, "one other key is the full reload");
        assert_eq!(reload_for(["Use Separate Colors for Light and Dark Mode"]), Reload::Everything, "the switch changes how other keys resolve");
        assert_eq!(reload_for(["No Such Key"]), Reload::Everything, "an unclassified key is never trusted");
        assert_eq!(reload_for([]), Reload::Everything, "nothing changed is not a reason to skip the reload");
        // Every color the schema knows is a colors-scope key: a new color key is classified by its type.
        for s in crate::schema::profile().iter().filter(|s| s.kind == crate::schema::Kind::Color) {
            assert_eq!(reload_for([s.key.as_str()]), Reload::Colors, "{}", s.key);
        }
        // Copy mode lives in the app, keyed by pane, and the colors reload never touches it. The
        // writes go through `set_session_values`, which picks the reload from the keys.
        let ui = include_str!("app/session_ui.rs");
        let write = &ui[ui.find("fn set_session_values").unwrap()..];
        let write = &write[..write.find("\n    }\n").unwrap()];
        assert!(write.contains("reload_for(") && write.contains("refresh_pane_colors("), "{write}");
        let colors = &ui[ui.find("fn refresh_pane_colors").unwrap()..];
        let colors = &colors[..colors.find("\n    }\n").unwrap()];
        assert!(!colors.contains("copy_modes") && !colors.contains("refresh_panes(") && !colors.contains("ensure_faces"), "{colors}");
    }

    /// A cursor color written by a program (tmux sends one on every pane switch) reloads the pane's
    /// colors and tells nobody else; a background reaches tmux, a tab color its tab, a border color
    /// every window.
    #[test]
    fn a_colors_reload_follows_only_what_the_keys_name() {
        assert_eq!(color_follow_ups(["Cursor Color"]), ColorFollowUps::default());
        assert_eq!(color_follow_ups(["Cursor Color (Dark)", "Ansi 3 Color"]), ColorFollowUps::default());
        assert_eq!(color_follow_ups(["Background Color (Dark)"]), ColorFollowUps { tmux_colors: true, ..Default::default() });
        assert_eq!(color_follow_ups(["Foreground Color"]), ColorFollowUps { tmux_colors: true, ..Default::default() });
        assert_eq!(color_follow_ups(["Tab Color"]), ColorFollowUps { tmux_tab_color: true, ..Default::default() });
        assert_eq!(color_follow_ups(["Active Pane Border Color (Light)", "Badge Color"]), ColorFollowUps { border: true, ..Default::default() });
        // The reload runs these and nothing of the full reload: a Pane takes the palette and look
        // from the profile it uses, and the screen's colors change at once.
        let mut p = Profile::stock();
        p.set("Use Separate Colors for Light and Dark Mode", Value::Boolean(false));
        p.set("Cursor Color", crate::profile::color_value(crate::palette::rgb(1, 2, 3)));
        let mut pane = crate::pane::Pane::recording(1, 20, 4);
        pane.restyle(crate::palette::Palette::from_profile(&p, true), crate::screen::Look::from_profile(&p));
        assert_eq!(pane.screen().palette.cursor, crate::palette::rgb(1, 2, 3));
    }

    /// A key missing from both profiles is no override: a color a program set and then reset
    /// leaves the session following the profile again (iTerm2 61c2ca3c1).
    #[test]
    fn a_key_missing_from_both_is_not_overridden() {
        let base = shared();
        let mut s = divorce(&base, "g".into());
        s.set(&[("Tab Color".into(), Some(Value::String("x".into())))], &base);
        assert!(s.overridden.contains("Tab Color"), "set by the program: overridden");
        s.set(&[("Tab Color".into(), None)], &base);
        assert!(!s.overridden.contains("Tab Color"), "reset: gone from both, so equal");
        let mut with = base.clone();
        with.set("Tab Color", Value::String("y".into()));
        s.merge(&with);
        assert_eq!(s.profile.get("Tab Color"), Some(Value::String("y".into())), "a color added in Settings now reaches the session");
    }

    #[test]
    fn none_removes_a_key() {
        let base = shared();
        let mut s = divorce(&base, "g".into());
        s.set(&[("Cursor Type".into(), None)], &base);
        assert!(!s.profile.values.contains_key("Cursor Type"));
        assert!(s.overridden.contains("Cursor Type"), "differs from the shared 2 (default is used)");
    }
}
