//! Saves and loads profiles in one TOML file. Only values that differ from the
//! schema defaults are written, so the file stays small and readable.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use toml::Value;

use crate::profile::{GUID, NAME, Profile};
use crate::schema;

pub struct Store {
    pub profiles: Vec<Profile>,
    pub default_guid: String,
    path: PathBuf,
    /// Session-local profile copies (never saved).
    pub sessions: Vec<crate::session_profile::SessionProfile>,
    /// Guids of profiles that live in memory only (Bonjour hosts, 13t B1): never written to the
    /// file, the remote-prefs snapshot or Export All. Filled and emptied by `bonjour_ui` only.
    pub transient: std::collections::HashSet<String>,
}

/// The profile key that marks a Dynamic Profile (`dynamic_profiles::DYNAMIC_KEY`): its profile
/// lives in a JSON or plist file in the Dynamic Profiles folder, never in `profiles.toml`.
const DYNAMIC_KEY: &str = "Is Dynamic Profile";

#[derive(Serialize, Deserialize)]
struct FileFormat {
    default: String,
    profile: Vec<BTreeMap<String, Value>>,
}

/// Gives a new Guid to any profile with none, or with one an earlier profile already has.
/// Profiles are found by Guid, so a repeat would make two rows act as one.
pub fn ensure_unique_guids(profiles: &mut [Profile]) {
    let mut seen = std::collections::HashSet::new();
    for p in profiles.iter_mut() {
        if p.guid().is_empty() || !seen.insert(p.guid()) {
            p.renew_guid();
            seen.insert(p.guid());
        }
    }
}

pub fn default_path() -> PathBuf {
    crate::platform::paths::config_dir().join("profiles.toml")
}

impl Store {
    pub fn load(path: &Path) -> Result<Store, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Store::fresh(path)),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let file: FileFormat = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut profiles: Vec<Profile> = file
            .profile
            .into_iter()
            // profiles.toml never holds a dynamic profile: `from_values` drops the loader's marks.
            .map(Profile::from_values)
            .collect();
        ensure_unique_guids(&mut profiles);
        if profiles.is_empty() {
            return Err(format!("{}: no profiles", path.display()));
        }
        let default_guid = if profiles.iter().any(|p| p.guid() == file.default) { file.default } else { profiles[0].guid() };
        Ok(Store { profiles, default_guid, path: path.to_path_buf(), sessions: Vec::new(), transient: Default::default() })
    }

    /// One "Default" profile, saved at `path`.
    pub fn fresh(path: &Path) -> Store {
        let p = Profile::new("Default");
        Store { default_guid: p.guid(), profiles: vec![p], path: path.to_path_buf(), sessions: Vec::new(), transient: Default::default() }
    }

    /// The profiles as the file holds them: values that differ from the defaults, plus Guid and
    /// Name.
    pub fn file_profiles(&self) -> Vec<BTreeMap<String, Value>> {
        self.profiles
            .iter()
            .filter(|p| !self.unsaved_profile(p))
            .map(|p| {
                p.values
                    .iter()
                    .filter(|(k, v)| {
                        k.as_str() == GUID || k.as_str() == NAME || schema::find(k).and_then(|s| s.default.as_ref()) != Some(*v)
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .collect()
    }

    /// Whether a profile is kept out of the file: a Bonjour host (`transient`) or a Dynamic Profile
    /// (marked "Is Dynamic Profile"). The one "not in the file" test (13v2 B1).
    fn unsaved_profile(&self, p: &Profile) -> bool {
        self.transient.contains(&p.guid()) || p.values.get(DYNAMIC_KEY).and_then(|v| v.as_bool()) == Some(true)
    }

    /// Whether the profile `guid` is kept out of the file (see `unsaved_profile`). `transient`
    /// stays the Bonjour set; a dynamic Guid is never put in it.
    pub fn unsaved(&self, guid: &str) -> bool {
        self.transient.contains(guid) || self.profiles.iter().any(|p| p.guid() == guid && self.unsaved_profile(p))
    }

    /// The Guids of the Dynamic Profiles in the list, in list order.
    pub fn dynamic_guids(&self) -> Vec<String> {
        self.profiles.iter().filter(|p| p.values.get(DYNAMIC_KEY).and_then(|v| v.as_bool()) == Some(true)).map(|p| p.guid()).collect()
    }

    /// The default Guid as the file holds it: an unsaved default is written as the first saved
    /// profile's Guid.
    pub fn saved_default_guid(&self) -> String {
        if !self.unsaved(&self.default_guid) {
            return self.default_guid.clone();
        }
        self.profiles.iter().find(|p| !self.unsaved_profile(p)).map_or_else(|| self.default_guid.clone(), |p| p.guid())
    }

    /// Makes `guid` the default profile. A profile that is not in the file (a Bonjour host or a
    /// Dynamic Profile) cannot be it, and neither can an unknown Guid (13t B1, 13v2 B1).
    pub fn set_default(&mut self, guid: &str) -> bool {
        if self.unsaved(guid) || !self.profiles.iter().any(|p| p.guid() == guid) {
            return false;
        }
        self.default_guid = guid.to_string();
        true
    }

    pub fn save(&self) -> Result<(), String> {
        let profile = self.file_profiles();
        let text = toml::to_string(&FileFormat { default: self.saved_default_guid(), profile })
            .map_err(|e| format!("saving profiles: {e}"))?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        // Write a new file, then rename it over the old one, so a crash never leaves half a file.
        let tmp = self.path.with_extension("toml.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("{}: {e}", self.path.display()))
    }

    /// Moves every saved and session profile off another OS's shipped default font (see
    /// `profile::migrated_font`). True when any font changed; the caller saves.
    pub fn migrate_fonts(&mut self, os: &str, installed: &dyn Fn(&str) -> bool, default: &str) -> bool {
        let mut changed = false;
        for p in self.profiles.iter_mut().chain(self.sessions.iter_mut().map(|s| &mut s.profile)) {
            for key in crate::profile::FONT_KEYS {
                let new = p.values.get(key).and_then(|v| v.as_str()).and_then(|v| crate::profile::migrated_font(os, v, installed, default));
                if let Some(n) = new {
                    p.set(key, Value::String(n));
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn default_profile(&self) -> &Profile {
        self.get(&self.default_guid).unwrap_or(&self.profiles[0])
    }

    /// A saved profile or a session's private copy.
    pub fn get(&self, guid: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.guid() == guid).or_else(|| self.sessions.iter().map(|s| &s.profile).find(|p| p.guid() == guid))
    }

    pub fn get_mut(&mut self, guid: &str) -> Option<&mut Profile> {
        if let Some(i) = self.profiles.iter().position(|p| p.guid() == guid) {
            return Some(&mut self.profiles[i]);
        }
        // A session's own copy is edited in place (Edit Session); `refresh_overridden` follows.
        self.sessions.iter_mut().map(|s| &mut s.profile).find(|p| p.guid() == guid)
    }

    /// After the session copy `guid` was edited in place: which keys it overrides, again.
    pub fn refresh_overridden(&mut self, guid: &str) {
        let Some(i) = self.sessions.iter().position(|s| s.profile.guid() == guid) else { return };
        let original = self.sessions[i].original_guid();
        let shared = self.profiles.iter().find(|p| p.guid() == original).cloned().unwrap_or_else(|| self.default_profile().clone());
        self.sessions[i].recompute(&shared);
    }

    /// The saved profile a Guid stands for: itself, or a session copy's original.
    pub fn shared_guid(&self, guid: &str) -> String {
        self.sessions.iter().find(|s| s.profile.guid() == guid).map_or_else(|| guid.to_string(), |s| s.original_guid())
    }

    /// The Guid of the private copy of `guid`'s profile: `guid` itself when it already is one,
    /// else a new copy of the saved profile (the default profile when it is gone).
    pub fn divorce(&mut self, guid: &str) -> String {
        if self.sessions.iter().any(|s| s.profile.guid() == guid) {
            return guid.to_string();
        }
        let shared = self.get(guid).cloned().unwrap_or_else(|| self.default_profile().clone());
        let copy = crate::session_profile::divorce(&shared, uuid::Uuid::new_v4().to_string().to_uppercase());
        let new_guid = copy.profile.guid();
        self.sessions.push(copy);
        new_guid
    }

    /// A new private copy of the session copy `guid`: its values and overrides, a Guid of its own, the
    /// same saved profile behind it (iTerm2 `SameProfileLaunch`). None when `guid` is no session copy.
    pub fn copy_session(&mut self, guid: &str) -> Option<String> {
        let mut copy = self.sessions.iter().find(|s| s.profile.guid() == guid)?.clone();
        let new_guid = uuid::Uuid::new_v4().to_string().to_uppercase();
        copy.profile.set(GUID, Value::String(new_guid.clone()));
        self.sessions.push(copy);
        Some(new_guid)
    }

    /// A session on the saved profile `guid` whose command was `before` when it was made: when the
    /// profile's type (terminal or browser) is not that type now, the session gets a private copy
    /// that keeps `before` and follows the rest of the profile (iTerm2 0ab4c83f7). The copy's Guid;
    /// None when the type is the same, or `guid` is already a copy (`SessionProfile::merge` keeps those).
    pub fn keep_type(&mut self, guid: &str, before: &str) -> Option<String> {
        if self.is_session(guid) {
            return None;
        }
        let now = self.get(guid)?.string(crate::session_profile::TYPE_KEY);
        if crate::browser::is_browser(&now) == crate::browser::is_browser(before) {
            return None;
        }
        let copy = self.divorce(guid);
        self.set_session(&copy, &[(crate::session_profile::TYPE_KEY.to_string(), Some(Value::String(before.to_string())))]);
        Some(copy)
    }

    /// Whether `guid` is a session's private copy.
    pub fn is_session(&self, guid: &str) -> bool {
        self.sessions.iter().any(|s| s.profile.guid() == guid)
    }

    /// Sets or removes (None) values on the session copy `guid` and works out what it overrides.
    pub fn set_session(&mut self, guid: &str, values: &[(String, Option<Value>)]) {
        let Some(i) = self.sessions.iter().position(|s| s.profile.guid() == guid) else { return };
        let original = self.sessions[i].original_guid();
        let shared = self.profiles.iter().find(|p| p.guid() == original).cloned().unwrap_or_else(|| self.default_profile().clone());
        self.sessions[i].set(values, &shared);
    }

    /// After a saved profile changed: its session copies follow it where they did not
    /// override a key. Copies whose profile is gone keep their values.
    pub fn merge_sessions(&mut self) {
        for s in self.sessions.iter_mut() {
            if let Some(shared) = self.profiles.iter().find(|p| p.guid() == s.original_guid()) {
                s.merge(shared);
            }
        }
    }

    pub fn add(&mut self, profile: Profile) {
        self.profiles.push(profile);
    }

    /// The profile named "tmux", made from the default one the first time (iTerm2's
    /// ProfileModel tmuxProfile: no hotkey, 1000 lines of scrollback). Returns its Guid and
    /// whether it was made now.
    pub fn tmux_profile(&mut self) -> (String, bool) {
        if let Some(p) = self.profiles.iter().find(|p| p.name() == "tmux") {
            return (p.guid(), false);
        }
        let mut p = self.default_profile().clone();
        let guid = uuid::Uuid::new_v4().to_string().to_uppercase();
        p.set("Has Hotkey", Value::Boolean(false));
        p.set(NAME, Value::String("tmux".into()));
        p.set(GUID, Value::String(guid.clone()));
        p.set("Scrollback Lines", Value::Integer(1000));
        self.profiles.push(p);
        (guid, true)
    }

    /// Copies a profile under a new Guid and "Copy of <name>" (iTerm2's string). Returns the new Guid.
    pub fn duplicate(&mut self, guid: &str) -> Option<String> {
        let mut copy = self.get(guid)?.clone();
        // A copy of a transient profile is an ordinary saved profile (13t B1).
        copy.values.remove("Bonjour Service Address");
        if self.transient.contains(guid) {
            let tags: Vec<Value> = copy.get("Tags").and_then(|t| t.as_array().cloned()).map(|a| a.into_iter().filter(|t| t.as_str() != Some("bonjour")).collect()).unwrap_or_default();
            copy.set("Tags", Value::Array(tags));
        }
        // A copy of a dynamic profile is an ordinary saved profile (`duplicateProfile:` removes the
        // marks, `PPV:860-876`): without them it would not be written to the file.
        if copy.values.get(DYNAMIC_KEY).and_then(|v| v.as_bool()) == Some(true) {
            crate::dynamic_profiles::strip_internal(&mut copy.values);
            let tags: Vec<Value> = copy.get("Tags").and_then(|t| t.as_array().cloned()).map(|a| a.into_iter().filter(|t| t.as_str() != Some("Dynamic")).collect()).unwrap_or_default();
            copy.set("Tags", Value::Array(tags));
        }
        let new_guid = uuid::Uuid::new_v4().to_string().to_uppercase();
        copy.set(GUID, Value::String(new_guid.clone()));
        // iTerm2's `duplicateProfile:` (`ProfilePreferencesViewController.m`): "Copy of <name>", not the
        // default, no shortcut, no Automatic Profile Switching rules, and no hotkey window of its own.
        copy.set(NAME, Value::String(format!("Copy of {}", copy.name())));
        copy.set("Default Bookmark", Value::String("No".into()));
        copy.set("Shortcut", Value::String(String::new()));
        copy.set("Bound Hosts", Value::Array(Vec::new()));
        copy.set("Has Hotkey", Value::Boolean(false));
        self.profiles.push(copy);
        Some(new_guid)
    }

    /// Deletes a profile. The last profile cannot be deleted. Deleting the default
    /// makes the first remaining profile the default.
    pub fn delete(&mut self, guid: &str) -> bool {
        // The file needs one saved profile at least, so unsaved ones do not count.
        let saved = self.profiles.iter().filter(|p| !self.unsaved_profile(p)).count();
        if saved < 2 && !self.unsaved(guid) {
            return false;
        }
        // Remove exactly one profile. Guids are unique after load, but never delete more than one.
        let Some(i) = self.profiles.iter().position(|p| p.guid() == guid) else { return false };
        self.profiles.remove(i);
        self.transient.remove(guid);
        if self.default_guid == guid {
            self.default_guid = self.profiles.iter().find(|p| !self.unsaved_profile(p)).unwrap_or(&self.profiles[0]).guid();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    #[test]
    fn session_guid_maps_to_its_saved_profile() {
        let _td = TempDir::new("store-map");
        let path = _td.file("x.toml");
        let mut st = Store::fresh(&path);
        let shared = st.profiles[0].guid();
        st.sessions.push(crate::session_profile::divorce(&st.profiles[0].clone(), "copy".into()));
        assert_eq!(st.shared_guid("copy"), shared, "new panes use the saved profile");
        assert_eq!(st.shared_guid(&shared), shared);
        assert_eq!(st.shared_guid("unknown"), "unknown");
    }

    /// A saved profile that changes type under an open session: the session keeps the command it
    /// was made with, follows every other edit, and a session that did not change type is untouched.
    #[test]
    fn a_saved_profile_changing_type_leaves_its_open_sessions_alone() {
        let td = TempDir::new("store-type");
        let mut st = Store::fresh(&td.file("x.toml"));
        let guid = st.profiles[0].guid();
        st.profiles[0].set("Custom Command", Value::String("Yes".into()));
        // Nothing changed: no copy.
        assert_eq!(st.keep_type(&guid, "Yes"), None);
        assert_eq!(st.keep_type(&guid, "No"), None, "terminal to terminal is no change of type");
        // The profile turns into a browser while a session made as a terminal ("Yes") is open.
        st.profiles[0].set("Custom Command", Value::String("Browser".into()));
        let copy = st.keep_type(&guid, "Yes").expect("the open terminal gets its own copy");
        assert_ne!(copy, guid);
        assert_eq!(st.get(&copy).unwrap().string("Custom Command"), "Yes", "it keeps its command");
        assert_eq!(st.keep_type(&copy, "Yes"), None, "a copy is not copied again");
        // The rest of the shared profile still reaches the copy.
        st.profiles[0].set("Blend", Value::Float(0.3));
        st.merge_sessions();
        assert_eq!(st.get(&copy).unwrap().string("Custom Command"), "Yes");
        assert_eq!(st.get(&copy).unwrap().float("Blend"), 0.3);
        // A browser session made from a profile that is a terminal now keeps "Browser".
        st.profiles[0].set("Custom Command", Value::String("No".into()));
        let browser = st.keep_type(&guid, "Browser").expect("the open browser gets its own copy");
        assert_eq!(st.get(&browser).unwrap().string("Custom Command"), "Browser");
    }

    #[test]
    fn a_session_copy_is_edited_in_place_and_marked() {
        let _td = TempDir::new("store-edit");
        let mut st = Store::fresh(&_td.file("x.toml"));
        let saved = st.profiles[0].guid();
        let copy = st.divorce(&saved);
        st.get_mut(&copy).expect("the copy is reachable for editing").set("Columns", toml::Value::Integer(131));
        st.refresh_overridden(&copy);
        assert_eq!(st.get(&copy).unwrap().int("Columns"), 131);
        assert_ne!(st.get(&saved).unwrap().int("Columns"), 131, "the saved profile is unchanged");
        assert!(st.sessions[0].overridden.contains("Columns"));
        // Putting the value back clears the mark.
        let saved_value = st.get(&saved).unwrap().values.get("Columns").cloned();
        match saved_value { Some(v) => st.get_mut(&copy).unwrap().set("Columns", v), None => { st.get_mut(&copy).unwrap().values.remove("Columns"); } }
        st.refresh_overridden(&copy);
        assert!(st.sessions[0].overridden.is_empty(), "{:?}", st.sessions[0].overridden);
    }

    /// The owner's file: the first macOS beta saved the Windows font into two profiles.
    fn windows_font_file(tag: &str) -> (TempDir, PathBuf) {
        let td = TempDir::new(&format!("font-{tag}"));
        let path = td.file("x.toml");
        let text = r#"default = "A"
[[profile]]
Guid = "A"
Name = "One"
"Normal Font" = "Cascadia Mono 12"
"Non Ascii Font" = "Cascadia Mono 12"
[[profile]]
Guid = "B"
Name = "Two"
"Normal Font" = "Cascadia Mono 14"
"Non Ascii Font" = "Fira Code 12"
"#;
        std::fs::write(&path, text).unwrap();
        (td, path)
    }

    #[test]
    fn another_os_default_font_moves_to_this_os_and_the_file_is_rewritten() {
        let (_td, path) = windows_font_file("mac");
        let mut st = Store::load(&path).unwrap();
        assert!(st.migrate_fonts("macOS", &|_| false, "Monaco 12"));
        assert_eq!(st.profiles[0].font("Normal Font").family, "Monaco");
        assert_eq!(st.profiles[0].font("Non Ascii Font").family, "Monaco");
        assert_eq!(st.profiles[1].font("Normal Font").family, "Monaco");
        assert_eq!(st.profiles[1].font("Normal Font").size_pt, 14.0, "the saved size stays");
        assert_eq!(st.profiles[1].font("Non Ascii Font").family, "Fira Code", "a font the user chose stays");
        st.save().unwrap();
        let back = Store::load(&path).unwrap();
        assert_eq!(back.profiles[0].font("Normal Font").family, "Monaco");
        assert_eq!(back.profiles[1].font("Normal Font").family, "Monaco");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("Cascadia"));
    }

    #[test]
    fn a_second_migration_pass_changes_nothing_on_every_os() {
        for (os, default) in [("macOS", "Monaco 12"), ("macOS", "Menlo 12"), ("Linux", "DejaVu Sans Mono 12"), ("Linux", "Liberation Mono 12"), ("Windows", "Cascadia Mono 12")] {
            let (_td, path) = windows_font_file("twice");
            let mut st = Store::load(&path).unwrap();
            st.migrate_fonts(os, &|_| false, default);
            assert!(!st.migrate_fonts(os, &|_| false, default), "{os} {default}: the pass settles");
        }
    }

    /// Linux once shipped Cascadia Mono, which a stock Ubuntu does not have: a saved Cascadia, and a
    /// DejaVu Sans Mono on a box without it, move to the installed default; a user's font stays.
    #[test]
    fn linux_moves_a_missing_shipped_font_to_the_installed_default() {
        let (_td, path) = windows_font_file("linux");
        let mut st = Store::load(&path).unwrap();
        assert!(st.migrate_fonts("Linux", &|f| f == "DejaVu Sans Mono", "DejaVu Sans Mono 12"));
        assert_eq!(st.profiles[0].string("Normal Font"), "DejaVu Sans Mono 12");
        assert_eq!(st.profiles[1].font("Normal Font").size_pt, 14.0);
        assert_eq!(st.profiles[1].font("Non Ascii Font").family, "Fira Code");
        assert!(!st.migrate_fonts("Linux", &|f| f == "DejaVu Sans Mono", "DejaVu Sans Mono 12"), "settled");
        assert!(st.migrate_fonts("Linux", &|_| false, "Liberation Mono 12"), "no DejaVu: the installed monospace");
        assert_eq!(st.profiles[0].string("Normal Font"), "Liberation Mono 12");
    }

    #[test]
    fn menlo_stands_in_when_monaco_is_the_default_missing() {
        let (_td, path) = windows_font_file("menlo");
        let mut st = Store::load(&path).unwrap();
        assert!(st.migrate_fonts("macOS", &|_| false, "Menlo 12"));
        assert_eq!(st.profiles[0].string("Normal Font"), "Menlo 12");
    }

    #[test]
    fn windows_and_an_installed_cascadia_keep_their_font() {
        let (_td, path) = windows_font_file("win");
        let mut st = Store::load(&path).unwrap();
        assert!(!st.migrate_fonts("Windows", &|_| false, "Cascadia Mono 12"));
        assert!(!st.migrate_fonts("macOS", &|f| f == "Cascadia Mono", "Monaco 12"), "an installed font stays");
        assert_eq!(st.profiles[0].string("Normal Font"), "Cascadia Mono 12");
    }

    /// m8: on macOS a missing DejaVu Sans Mono is the person's own pick, never a font Termurion
    /// shipped there: it stays, and the banner names it. Only the shipped Cascadia moves.
    #[test]
    fn macos_keeps_a_missing_dejavu_for_its_banner() {
        let none = |_: &str| false;
        assert_eq!(crate::profile::migrated_font("macOS", "DejaVu Sans Mono 13", &none, "Monaco 12"), None);
        assert_eq!(crate::profile::migrated_font("macOS", "Cascadia Mono 13", &none, "Monaco 12").as_deref(), Some("Monaco 13"));
        assert_eq!(crate::profile::banner_fonts(vec!["DejaVu Sans Mono".into()], "Monaco 12", &none), vec!["DejaVu Sans Mono".to_string()]);
        // Linux keeps moving both.
        assert_eq!(crate::profile::migrated_font("Linux", "DejaVu Sans Mono 13", &none, "Liberation Mono 12").as_deref(), Some("Liberation Mono 13"));
        assert_eq!(crate::profile::migrated_font("Linux", "Cascadia Mono 13", &none, "Liberation Mono 12").as_deref(), Some("Liberation Mono 13"));
    }

    #[test]
    fn a_session_copy_of_the_state_file_moves_too() {
        let mut t = toml::Table::new();
        t.insert("Normal Font".into(), toml::Value::String("Cascadia Mono 13".into()));
        assert!(crate::profile::migrate_font_table(&mut t, "macOS", &|_| false, "Monaco 12"));
        assert_eq!(t["Normal Font"].as_str(), Some("Monaco 13"));
        let mut t = toml::Table::new();
        t.insert("Normal Font".into(), toml::Value::String("Cascadia Mono 13".into()));
        assert!(!crate::profile::migrate_font_table(&mut t, "Windows", &|_| false, "Cascadia Mono 12"));
    }

    #[test]
    fn the_banner_skips_the_shipped_default_but_names_a_missing_user_font() {
        let none = |_: &str| false;
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(crate::profile::banner_fonts(names(&["Monaco", "Monaco"]), "Monaco 12", &none).is_empty());
        assert!(crate::profile::banner_fonts(names(&["Menlo"]), "Menlo 12", &none).is_empty());
        assert_eq!(crate::profile::banner_fonts(names(&["Fira Code", "Monaco"]), "Monaco 12", &none), names(&["Fira Code"]));
        assert!(crate::profile::banner_fonts(names(&["Fira Code"]), "Monaco 12", &|f| f == "Fira Code").is_empty());
    }

    #[test]
    fn sessions_are_not_saved() {
        let _td = TempDir::new("store");
        let path = _td.file("x.toml");
        let mut st = Store::fresh(&path);
        let shared = st.profiles[0].clone();
        let copy = crate::session_profile::divorce(&shared, "session-guid".into());
        st.sessions.push(copy);
        assert_eq!(st.get("session-guid").map(|p| p.guid()), Some("session-guid".to_string()), "get finds session copies");
        st.save().unwrap();
        let back = Store::load(&path).unwrap();
        assert!(back.get("session-guid").is_none());
        assert_eq!(back.profiles.len(), 1);
    }

    use super::*;
    use toml::Value;

    fn scratch(name: &str) -> (TempDir, PathBuf) {
        let td = TempDir::new(&format!("store-{name}"));
        let file = td.file("profiles.toml");
        (td, file)
    }

    #[test]
    fn a_missing_file_gives_one_default_profile() {
        let (_td, _f) = scratch("missing");
        let s = Store::load(&_f).unwrap();
        assert_eq!(s.profiles.len(), 1);
        assert_eq!(s.default_profile().name(), "Default");
        assert_eq!(s.default_guid, s.profiles[0].guid());
    }

    #[test]
    fn save_and_load_round_trip() {
        let (_td, path) = scratch("roundtrip");
        let mut s = Store::load(&path).unwrap();
        let guid = s.default_guid.clone();
        s.get_mut(&guid).unwrap().set("Columns", Value::Integer(132));
        s.save().unwrap();
        let t = Store::load(&path).unwrap();
        assert_eq!(t.get(&guid).unwrap().int("Columns"), 132);
        assert_eq!(t.default_guid, guid);
    }

    #[test]
    fn tmux_profile_is_made_once() {
        let _td = TempDir::new("tmuxprof");
        let dir = _td.to_path_buf();
        let mut s = Store::fresh(&dir.join("profiles.toml"));
        let (guid, made) = s.tmux_profile();
        assert!(made);
        let p = s.get(&guid).unwrap().clone();
        assert_eq!(p.name(), "tmux");
        assert_eq!(p.int("Scrollback Lines"), 1000);
        assert!(!p.bool("Has Hotkey"));
        assert_ne!(guid, s.default_profile().guid(), "a new profile, not the default");
        assert_eq!(s.tmux_profile(), (guid, false), "made once");
        // A profile the person named tmux is the one used.
        let mut s = Store::fresh(&dir.join("profiles.toml"));
        let mine = s.duplicate(&s.default_profile().guid()).unwrap();
        s.get_mut(&mine).unwrap().set(NAME, Value::String("tmux".into()));
        assert_eq!(s.tmux_profile(), (mine, false));
    }

    #[test]
    fn saved_files_omit_defaults() {
        let (_td, path) = scratch("omit");
        let mut s = Store::load(&path).unwrap();
        let guid = s.default_guid.clone();
        s.get_mut(&guid).unwrap().set("Rows", Value::Integer(25));
        s.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("Rows"), "{text}");
        assert!(text.contains("Guid"), "{text}");
    }

    #[test]
    fn a_corrupt_file_is_an_error_not_a_reset() {
        let (_td, path) = scratch("corrupt");
        std::fs::write(&path, "this is [not toml").unwrap();
        let err = Store::load(&path).err().unwrap();
        assert!(err.contains("profiles.toml"), "{err}");
    }

    #[test]
    fn duplicate_and_missing_guids_are_made_unique_on_load() {
        // A hand-copied [[profile]] block repeats a Guid; a hand-written one may have none.
        let (_td, path) = scratch("dupes");
        std::fs::write(&path, "default = \"A\"\n[[profile]]\nGuid = \"A\"\nName = \"one\"\n[[profile]]\nGuid = \"A\"\nName = \"two\"\n[[profile]]\nName = \"three\"\n").unwrap();
        let mut s = Store::load(&path).unwrap();
        let ids: std::collections::HashSet<String> = s.profiles.iter().map(|p| p.guid()).collect();
        assert_eq!(ids.len(), 3);
        assert!(!ids.contains(""));
        assert_eq!(s.default_profile().name(), "one");
        let second = s.profiles[1].guid();
        assert!(s.delete(&second));
        assert_eq!(s.profiles.len(), 2);
    }

    #[test]
    fn a_duplicate_is_named_and_cleared_as_iterm2_does() {
        let (_td, _f) = scratch("duplicate");
        let mut s = Store::load(&_f).unwrap();
        let first = s.default_guid.clone();
        let name = s.get(&first).unwrap().name();
        s.get_mut(&first).unwrap().set("Shortcut", Value::String("A".into()));
        s.get_mut(&first).unwrap().set("Has Hotkey", Value::Boolean(true));
        s.get_mut(&first).unwrap().set("Bound Hosts", Value::Array(vec![Value::String("host".into())]));
        let made = s.duplicate(&first).unwrap();
        let copy = s.get(&made).unwrap().clone();
        assert_eq!(copy.name(), format!("Copy of {name}"));
        assert_eq!(copy.string("Shortcut"), "");
        assert!(!copy.bool("Has Hotkey"));
        assert_eq!(copy.get("Bound Hosts"), Some(Value::Array(Vec::new())));
        assert_eq!(copy.string("Default Bookmark"), "No");
    }

    #[test]
    fn the_last_profile_cannot_be_deleted() {
        let (_td, _f) = scratch("delete");
        let mut s = Store::load(&_f).unwrap();
        let first = s.default_guid.clone();
        assert!(!s.delete(&first));
        let second = s.duplicate(&first).unwrap();
        assert!(s.delete(&first));
        assert_eq!(s.default_guid, second);
        assert_eq!(s.profiles.len(), 1);
    }
    fn with_bonjour(name: &str) -> (TempDir, Store, String) {
        let (td, _f) = scratch(name);
        let mut s = Store::fresh(&_f);
        let mut p = Profile::new("host");
        p.set("Bonjour Service Address", Value::String("10.0.0.5".into()));
        p.set("Tags", Value::Array(vec![Value::String("bonjour".into())]));
        let guid = p.guid();
        s.add(p);
        s.transient.insert(guid.clone());
        (td, s, guid)
    }

    #[test]
    fn transient_profiles_never_reach_file_profiles() {
        let (_td, mut s, guid) = with_bonjour("transient");
        assert_eq!(s.file_profiles().len(), 1, "only the saved profile");
        s.default_guid = guid.clone();
        s.save().unwrap();
        let back = Store::load(&s.path).unwrap();
        assert_eq!(back.profiles.len(), 1);
        assert_eq!(back.default_guid, back.profiles[0].guid(), "a transient default is written as a saved guid");
        assert_ne!(s.saved_default_guid(), guid);
    }

    #[test]
    fn imported_bonjour_tagged_profile_is_saved() {
        let (_td, _f) = scratch("imported");
        let mut s = Store::fresh(&_f);
        let mut p = Profile::new("imported");
        p.set("Bonjour Service Address", Value::String("10.0.0.5".into()));
        p.set("Tags", Value::Array(vec![Value::String("bonjour".into())]));
        s.add(p);
        assert_eq!(s.file_profiles().len(), 2, "tag and key alone do not make a profile transient");
    }

    #[test]
    fn export_all_omits_transient_profiles() {
        let (_td, s, _) = with_bonjour("export");
        let snap = crate::remote_prefs::Snapshot::from_local(&Default::default(), &s.saved_default_guid(), &s.file_profiles());
        assert_eq!(snap.profiles.len(), 1);
        assert!(snap.profiles.iter().all(|p| !p.contains_key("Bonjour Service Address")));
    }

    #[test]
    fn set_as_default_refuses_a_transient_profile() {
        let (_td, mut s, guid) = with_bonjour("default");
        let before = s.default_guid.clone();
        assert!(!s.set_default(&guid));
        assert_eq!(s.default_guid, before);
        let saved = s.profiles[0].guid();
        assert!(s.set_default(&saved));
    }

    #[test]
    fn duplicate_of_a_transient_profile_is_saved_without_the_key() {
        let (_td, mut s, guid) = with_bonjour("dup");
        let copy = s.duplicate(&guid).unwrap();
        assert!(!s.transient.contains(&copy));
        let p = s.get(&copy).unwrap();
        assert!(p.get("Bonjour Service Address").is_none());
        assert!(p.get("Tags").is_none_or(|t| t.as_array().is_some_and(|a| a.is_empty())));
        assert_eq!(s.file_profiles().len(), 2);
    }

    #[test]
    fn deleting_counts_only_saved_profiles() {
        let (_td, mut s, guid) = with_bonjour("delete");
        let only = s.profiles[0].guid();
        assert!(!s.delete(&only), "the last saved profile stays although a transient one exists");
        assert!(s.delete(&guid));
        assert!(s.transient.is_empty());
    }

    /// A Dynamic Profile as `dynamic_profiles::merge` makes it: marked, in the list, not in the file.
    fn with_dynamic(name: &str) -> (TempDir, Store, String) {
        let (td, _f) = scratch(name);
        let mut s = Store::fresh(&_f);
        let mut p = Profile::new("dyn");
        p.set("Is Dynamic Profile", Value::Boolean(true));
        let guid = p.guid();
        s.add(p);
        (td, s, guid)
    }

    #[test]
    fn store_never_saves_dynamic_profiles() {
        let (_td, s, guid) = with_dynamic("dynsave");
        assert!(s.unsaved(&guid) && s.transient.is_empty(), "the mark, never the Bonjour set");
        assert_eq!(s.dynamic_guids(), vec![guid.clone()]);
        assert_eq!(s.file_profiles().len(), 1);
        s.save().unwrap();
        let back = Store::load(&s.path).unwrap();
        assert_eq!(back.profiles.len(), 1);
        assert!(back.get(&guid).is_none());
        assert!(!s.unsaved(&s.profiles[0].guid()));
    }

    #[test]
    fn dynamic_default_is_not_written() {
        let (_td, mut s, guid) = with_dynamic("dyndefault");
        let saved = s.profiles[0].guid();
        assert!(!s.set_default(&guid), "a dynamic profile can never be the default");
        // Even a default that got there another way is written as the first saved Guid.
        s.default_guid = guid;
        assert_eq!(s.saved_default_guid(), saved);
        s.save().unwrap();
        assert_eq!(Store::load(&s.path).unwrap().default_guid, saved);
    }

    #[test]
    fn deleting_the_last_saved_profile_with_dynamic_ones_is_refused() {
        let (_td, mut s, guid) = with_dynamic("dyndelete");
        let only = s.profiles[0].guid();
        assert!(!s.delete(&only), "the file would hold no profile");
        assert!(s.delete(&guid), "a dynamic profile itself can go");
        assert_eq!(s.profiles.len(), 1);
    }

    #[test]
    fn exports_leave_dynamic_profiles_out() {
        // The remote-prefs snapshot and Export All both read `file_profiles()`.
        let (_td, s, guid) = with_dynamic("dynexport");
        assert!(s.file_profiles().iter().all(|m| m.get("Guid").and_then(|g| g.as_str()) != Some(guid.as_str())));
    }

    #[test]
    fn duplicating_a_dynamic_profile_makes_a_saved_one() {
        let (_td, mut s, guid) = with_dynamic("dynduplicate");
        s.get_mut(&guid).unwrap().set("Dynamic Profile Parent Name", Value::String("Default".into()));
        let copy = s.duplicate(&guid).unwrap();
        assert!(!s.unsaved(&copy));
        assert!(!s.get(&copy).unwrap().values.contains_key("Dynamic Profile Parent Name"));
        assert_eq!(s.file_profiles().len(), 2);
    }

    /// profiles.toml never holds a dynamic profile, so a file that carries the marks (an older
    /// import, a hand edit, remote settings) loads them as ordinary saved profiles and writes
    /// them back whole.
    #[test]
    fn a_file_with_the_dynamic_marks_loads_as_saved_profiles() {
        let (_td, path) = scratch("marks");
        std::fs::write(
            &path,
            "default = \"A\"\n[[profile]]\nGuid = \"A\"\nName = \"one\"\n\"Is Dynamic Profile\" = true\nRewritable = true\n\"Dynamic Profile Filename\" = \"x.json\"\n[[profile]]\nGuid = \"B\"\nName = \"two\"\n",
        )
        .unwrap();
        let s = Store::load(&path).unwrap();
        assert!(s.dynamic_guids().is_empty());
        assert!(!s.unsaved("A"));
        assert!(s.profiles[0].values.keys().all(|k| !["Is Dynamic Profile", "Rewritable", "Dynamic Profile Filename"].contains(&k.as_str())));
        s.save().unwrap();
        let back = Store::load(&path).unwrap();
        assert_eq!(back.profiles.len(), 2, "both are written back");
    }
}
