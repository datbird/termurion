//! "Load settings from a custom folder or URL" (iTerm2's `iTermRemotePreferences`, `RP`): where the
//! settings file is, which keys travel through it, the file itself, when the quit question runs, and
//! the curl arguments for a URL. The app side is `src/app/prefs_ui.rs`.
//!
//! The file is `termurion-settings.toml`: `default` (the default profile's Guid), `[[profile]]` tables in
//! `profiles.toml`'s form and a `[settings]` table in `settings.toml`'s form, holding syncable keys
//! only. iTerm2 keeps both in one plist; Termurion keeps them in two files and joins them here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use toml::Value;

/// iTerm2's `<bundle id>.plist` (`RP:134-142`).
pub const PREFS_FILE: &str = "termurion-settings.toml";
/// iTerm2's own file, read and written when the folder holds no `termurion-settings.toml`, so a
/// folder the Mac's iTerm2 syncs through (iCloud Drive, Dropbox) works as it does on the Mac.
pub const ITERM2_FILE: &str = "com.googlecode.iterm2.plist";
/// The plist's profiles and default profile (`kBookmarkArrayKey`, `KEY_DEFAULT_GUID`).
const BOOKMARKS: &str = "New Bookmarks";
const DEFAULT_GUID: &str = "Default Bookmark Guid";
/// iTerm2's hotkey migration flag (`HKM:34-73`).
const MIGRATED_KEY: &str = "HotkeyMigratedFromSingleToMulti";
/// `kPreferenceKeyLoadPrefsFromCustomFolder` (`PREF:52`).
pub const LOAD_KEY: &str = "LoadPrefsFromCustomFolder";
/// `kPreferenceKeyCustomFolder` (`PREF:67`).
pub const FOLDER_KEY: &str = "PrefsCustomFolder";
/// The quit question's silence flag and the Save changes popup's "have selection" (`PREF:62`).
pub const HAVE_SELECTION_KEY: &str = "NoSyncNeverRemindPrefsChangesLostForFile";
/// The Save changes popup's tag, and the silenced quit question's answer (`PREF:59`).
pub const SELECTION_KEY: &str = "NoSyncNeverRemindPrefsChangesLostForFile_selection";
/// The URL whose next load asks first (`RP:25`).
pub const PROMPT_URL_KEY: &str = "NoSyncPromptBeforeLoadingPrefsFromURL";
/// `noSyncDownloadPrefsTimeout` (`ASM:550`).
pub const TIMEOUT_KEY: &str = "NoSyncDownloadPrefsTimeout";

/// curl's exit code for "Operation timeout", NSURLErrorTimedOut's place (`RP:222`).
pub const CURL_TIMED_OUT: i32 = 28;

pub const FAILED_URL: &str = "Failed to load settings from URL. Falling back to local copy.";
pub const UNKNOWN_ERROR: &str = "unknown error";
pub const REVEAL_IN_SETTINGS: &str = "Reveal in Settings";
pub const TRY_AGAIN: &str = "Try Again Without Timeout";
pub const URL_PROMPT: &str = "Load settings from URL? Some changes were made to the local copy that will be lost.";
pub const KEEP_LOCAL: &str = "Keep Local Changes";
pub const DISABLE_URL: &str = "Disable Loading from URL";
pub const DISCARD_LOCAL: &str = "Discard Local Changes";
pub const ERROR_LOADING: &str = "Error Loading Settings";
pub const LOCATION_NOT_SET: &str =
    "You have enabled \u{201c}Load settings from a custom folder or URL\u{201d} in settings but the location is not set.";
pub const DONT_LOAD: &str = "Don\u{2019}t Load Remote Settings";
pub const FAILED_FOLDER: &str = "Failed to load settings from custom directory. Falling back to local copy.";
pub const OVERWRITE: &str = "Overwrite";
pub const CANNOT_COPY_URL: &str = "Settings cannot be copied to a URL.";
/// Termurion's: iTerm2 names its plist's path here.
pub const CANNOT_COPY_URL_DETAIL: &str =
    "To make it available, save the settings to a folder with Save Now and then manually copy termurion-settings.toml to your hosting provider.";
pub const FAILED_COPY: &str = "Failed to copy settings to custom directory.";
pub const COPY: &str = "Copy";
pub const LOSE_CHANGES: &str = "Lose Changes";
pub const COPY_NOW: &str = "Copy local settings to custom folder now?";
pub const DONT_COPY: &str = "Don\u{2019}t Copy";

// General > Settings rows (`XIB:8360-8478`).
pub const FOLDER_HINT: &str = "Enter path to folder with settings";
pub const BROWSE: &str = "Browse";
pub const SAVE_CHANGES: &str = "Save changes:";
pub const AUTOMATICALLY: &str = "Automatically";
pub const MANUALLY: &str = "Manually";
pub const WHEN_QUITTING: &str = "When Quitting";
pub const SAVE_NOW: &str = "Save Now";
/// iTerm2's xib has two spaces after "External".
pub const EXTERNAL_SETTINGS: &str = "External settings:";
pub const BACKUP_RESTORE: &str = "Backup & restore:";
pub const RESET: &str = "Reset:";
pub const EXPORT_ALL: &str = "Export All Settings and Data\u{2026}";
pub const IMPORT_ALL: &str = "Import All Settings and Data\u{2026}";
pub const ERASE_ALL: &str = "Erase All Settings and Data\u{2026}";

/// "HTTP request failed: %@" (`RP:209-232`), "unknown error" when curl said nothing.
pub fn http_failed(error: &str) -> String {
    format!("HTTP request failed: {}", if error.is_empty() { UNKNOWN_ERROR } else { error })
}

pub fn missing_file(file: &str) -> String {
    format!("Missing or malformed file at \u{201c}{file}\u{201d}")
}

pub fn remote_changed(file: &str) -> String {
    format!("Settings at {file} changed since Termurion started. Overwrite it?")
}

pub fn tried_to_copy(from: &str, to: &str) -> String {
    format!("Tried to copy {from} to {to}")
}

pub fn settings_changed(folder: &str) -> String {
    format!("Settings have changed. Copy them to {folder}?")
}

/// `stringIsUrlLike` (`NSStringITerm.m:1194-1196`).
pub fn is_url(text: &str) -> bool {
    text.starts_with("http://") || text.starts_with("https://")
}

/// A network or device path, never probed as a file (`scripts::is_network_path`).
pub fn is_unc(text: &str) -> bool {
    crate::scripts::is_network_path(text)
}

/// `expandedCustomFolderOrURL` (`RP:113-120`): a URL as is, else tilde-expanded.
pub fn expanded(text: &str, home: &Path) -> String {
    if is_url(text) {
        return text.to_string();
    }
    crate::scripts::expand_tilde(text, home).to_string_lossy().into_owned()
}

/// `prefsFilenameWithBaseDir:` (`RP:134-142`): the base itself when it names an existing `.toml`
/// or `.plist` file, else `termurion-settings.toml` inside it, else iTerm2's own plist inside it
/// when only that one is there. Termurion's file wins when the folder holds both.
pub fn prefs_file(base: &Path, exists: &dyn Fn(&Path) -> bool) -> PathBuf {
    let named = base.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml") || e.eq_ignore_ascii_case("plist"));
    if named && exists(base) {
        return base.to_path_buf();
    }
    let (own, iterm2) = (base.join(PREFS_FILE), base.join(ITERM2_FILE));
    if !exists(&own) && exists(&iterm2) { iterm2 } else { own }
}

/// Whether the settings file is a plist (iTerm2's form) rather than Termurion's TOML.
pub fn is_plist(file: &Path) -> bool {
    file.extension().is_some_and(|e| e.eq_ignore_ascii_case("plist"))
}

/// Shown where `location_valid` refuses the Mac's own iTerm2 settings folder.
pub const LIVE_FOLDER: &str = "This is the folder macOS keeps iTerm2's own settings in. Termurion does not write there; choose the folder iTerm2 loads its settings from instead.";

/// `path` with its links followed (a few hops), for comparing two folders.
fn resolved(path: &Path, read_link: &dyn Fn(&Path) -> Option<PathBuf>) -> PathBuf {
    let mut p = path.to_path_buf();
    for _ in 0..16 {
        match read_link(&p) {
            Some(t) => p = if t.is_absolute() { t } else { p.parent().map_or(t.clone(), |d| d.join(&t)) },
            None => break,
        }
    }
    p
}

/// Whether the location text names `live_dir`, the folder macOS keeps iTerm2's own settings in.
pub fn is_live_folder(text: &str, home: &Path, read_link: &dyn Fn(&Path) -> Option<PathBuf>, live_dir: Option<&Path>) -> bool {
    let Some(live) = live_dir else { return false };
    if is_url(text) || text.trim().is_empty() {
        return false;
    }
    let folder = expanded(text, home);
    let trim = |p: PathBuf| p.components().collect::<PathBuf>();
    trim(resolved(Path::new(&folder), read_link)) == trim(resolved(live, read_link))
}

/// `remoteLocationIsValid` (`RP:315-328`): a URL with a host, or a writable folder. A network path,
/// or a folder reached through a link to one (`local_folder`), is never valid and never probed.
/// `live_dir` (the Mac's iTerm2 settings folder) is never valid: Termurion does not write there.
pub fn location_valid(text: &str, home: &Path, read_link: &dyn Fn(&Path) -> Option<PathBuf>, writable: &dyn Fn(&Path) -> bool, live_dir: Option<&Path>) -> bool {
    if is_url(text) {
        return url_has_host(text);
    }
    if text.trim().is_empty() || is_unc(text) {
        return false;
    }
    let folder = expanded(text, home);
    !is_live_folder(text, home, read_link, live_dir) && local_folder(Path::new(&folder), read_link) && writable(Path::new(&folder))
}

/// Whether the settings folder (or its file) may be read, probed or written: not a network path,
/// and neither it nor any folder above it a link or junction whose chain reaches one
/// (`scripts::ancestors_stay_local`, as the Scripts folder and the export are checked). A mapped
/// drive letter stays allowed; a link is refused, since its text does not show that it leaves the
/// machine. Reads only the links.
pub fn local_folder(location: &Path, read_link: &dyn Fn(&Path) -> Option<PathBuf>) -> bool {
    !is_unc(&location.to_string_lossy()) && crate::scripts::ancestors_stay_local(location, read_link)
}

/// The authority between `//` and the path, less any user and port, is not empty.
fn url_has_host(url: &str) -> bool {
    let rest = url.split_once("://").map_or("", |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if host.starts_with('[') { host } else { host.split(':').next().unwrap_or("") };
    !host.trim().is_empty()
}

/// `directoryIsWritable:` (`NSFileManager+iTerm.m:401-418`): writes `.testwritable.<pid>` and
/// removes it. Never called for a URL; a network path answers false without touching it.
pub fn writable(dir: &Path) -> bool {
    let text = dir.to_string_lossy();
    if text.trim().is_empty() || is_unc(&text) {
        return false;
    }
    let Some(probe) = crate::localfs::LocalPath::judge(dir.join(format!(".testwritable.{}", std::process::id()))) else { return false };
    if crate::localfs::write(&probe, "test").is_err() {
        return false;
    }
    let _ = crate::localfs::remove_file(&probe);
    true
}

/// `iTermRemotePreferencesKeyIsSyncable` (`RP:144-175`): whether a key travels through the file.
/// Termurion also keeps the AI consent switches (`ai_settings::guards_consent`) local, so a custom
/// folder, a URL or Import All never enables AI or answers its consent questions (ruling I5).
pub fn syncable(key: &str) -> bool {
    const EXEMPT: [&str; 12] = [
        LOAD_KEY,
        FOLDER_KEY,
        "Secure Input",
        "moveToApplicationsFolderAlertSuppress",
        "iTerm Version",
        "CGFontRenderingFontSmoothingDisabled",
        "PreventEscapeSequenceFromChangingProfile",
        "PreventEscapeSequenceFromClearingHistory",
        "Coprocess MRU",
        "MetalCaptureEnabled",
        "MetalCaptureEnabledDate",
        "Snippets",
    ];
    !EXEMPT.contains(&key) && !["NS", "SU", "NoSync", "UK"].iter().any(|p| key.starts_with(p)) && !crate::ai_settings::guards_consent(key)
}

/// The settings a custom folder or URL holds: iTerm2's remote plist.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub settings: BTreeMap<String, Value>,
    pub default: String,
    pub profiles: Vec<BTreeMap<String, Value>>,
}

#[derive(Serialize, Deserialize)]
struct FileFormat {
    #[serde(default)]
    default: String,
    #[serde(default)]
    settings: BTreeMap<String, Value>,
    #[serde(default)]
    profile: Vec<BTreeMap<String, Value>>,
}

impl Snapshot {
    /// The local settings as the file holds them: syncable keys only.
    pub fn from_local(settings: &BTreeMap<String, Value>, default: &str, profiles: &[BTreeMap<String, Value>]) -> Snapshot {
        Snapshot {
            settings: settings.iter().filter(|(k, _)| syncable(k)).map(|(k, v)| (k.clone(), v.clone())).collect(),
            default: default.to_string(),
            profiles: profiles.to_vec(),
        }
    }

    pub fn to_toml(&self) -> String {
        let file = FileFormat { default: self.default.clone(), settings: self.settings.clone(), profile: self.profiles.clone() };
        toml::to_string(&file).unwrap_or_default()
    }

    /// The file's snapshot; None when it is malformed or holds nothing (iTerm2's nil or empty
    /// dictionary, `RP:1528`).
    pub fn parse(text: &str) -> Option<Snapshot> {
        let file: FileFormat = toml::from_str(text).ok()?;
        let snap = Snapshot { settings: file.settings, default: file.default, profiles: file.profile };
        (!snap.is_empty()).then_some(snap)
    }

    /// No settings and no profiles. A default Guid alone names nothing.
    pub fn is_empty(&self) -> bool {
        self.settings.is_empty() && self.profiles.is_empty()
    }

    /// A com.googlecode.iterm2.plist's snapshot, as Import from iTerm2 reads it (legacy keys
    /// migrated), holding only what `plist_view` keeps. None when it is malformed or holds nothing.
    pub fn parse_plist(bytes: &[u8]) -> Option<Snapshot> {
        let root = plist::Value::from_reader(std::io::Cursor::new(bytes)).ok()?;
        let dict = root.as_dictionary()?;
        let mut values = crate::import::globals_from_dict(dict);
        let mut profiles: Vec<crate::profile::Profile> = dict
            .get(BOOKMARKS)
            .and_then(plist::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|b| match crate::import::from_plist(b) {
                Some(Value::Table(t)) => Some(crate::profile::Profile::from_values(t.into_iter().collect())),
                _ => None,
            })
            .collect();
        crate::import::migrate_legacy(&mut values, &crate::import::legacy_from_dict(dict), &mut profiles);
        let snap = Snapshot {
            settings: values.into_iter().collect(),
            default: dict.get(DEFAULT_GUID).and_then(plist::Value::as_string).unwrap_or_default().to_string(),
            profiles: profiles.into_iter().map(|p| p.values).collect(),
        }
        .plist_view();
        (!snap.is_empty()).then_some(snap)
    }

    /// What a plist holds of this snapshot once written and read back: the global keys a plist
    /// may carry (`import::readable_globals`) that sync, each value as the plist turns it, and
    /// neither globals nor profile values at their defaults (as `Store::file_profiles` leaves
    /// profile defaults out). The loaded and the local snapshot compare in this form.
    pub fn plist_view(&self) -> Snapshot {
        let round = |v: &Value| crate::import::from_plist(&to_iterm2(v));
        let readable: std::collections::HashSet<&str> = crate::import::readable_globals().collect();
        let mut settings: BTreeMap<String, Value> = self
            .settings
            .iter()
            .filter(|(k, _)| readable.contains(k.as_str()) && syncable(k))
            .filter_map(|(k, v)| Some((k.clone(), round(v)?)))
            .filter(|(k, v)| crate::schema::find_global(k).and_then(|s| s.default.as_ref()) != Some(v))
            .collect();
        // Termurion's settings are past iTerm2's hotkey migration, and a plist read without the
        // flag gains it (`import::migrate_legacy`), so the plist form always holds it.
        settings.insert(MIGRATED_KEY.into(), Value::Boolean(true));
        let profiles = self
            .profiles
            .iter()
            .map(|p| {
                p.iter()
                    .filter_map(|(k, v)| Some((k.clone(), round(v)?)))
                    .filter(|(k, v)| k == crate::profile::GUID || k == crate::profile::NAME || crate::schema::find(k).and_then(|s| s.default.as_ref()) != Some(v))
                    .collect()
            })
            .collect();
        Snapshot { settings, default: self.default.clone(), profiles }
    }

    /// The plist this snapshot writes over `existing` (the file as it is now, if any). Every key
    /// Termurion does not read stays as it was: the Mac's own settings, background image data and
    /// keys of a newer iTerm2. A key Termurion reads but no longer holds (it went back to its
    /// default) is removed, so iTerm2 reads its default too; one already at the default stays.
    pub fn to_plist(&self, existing: Option<&[u8]>) -> Result<Vec<u8>, String> {
        let view = self.plist_view();
        let mut root = existing
            .and_then(|b| plist::Value::from_reader(std::io::Cursor::new(b)).ok())
            .and_then(plist::Value::into_dictionary)
            .unwrap_or_default();
        let at_default = |old: &plist::Value, default: Option<&Value>| crate::import::from_plist(old).is_none_or(|v| Some(&v) == default);
        for key in crate::import::readable_globals().filter(|k| syncable(k)) {
            let spellings = crate::import::spellings(key);
            let held = spellings.iter().find(|n| root.contains_key(n.as_str())).cloned();
            match (view.settings.get(key), held) {
                (Some(v), held) => {
                    root.insert(held.unwrap_or_else(|| key.to_string()), to_iterm2(v));
                }
                (None, Some(held)) => {
                    let default = crate::schema::find_global(key).and_then(|s| s.default.as_ref());
                    if !root.get(&held).is_some_and(|old| at_default(old, default)) {
                        root.remove(&held);
                    }
                }
                (None, None) => {}
            }
        }
        let old: Vec<plist::Dictionary> = root
            .get(BOOKMARKS)
            .and_then(plist::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|b| b.as_dictionary().cloned())
            .collect();
        let bookmarks = view
            .profiles
            .iter()
            .map(|p| {
                let guid = p.get(crate::profile::GUID).and_then(Value::as_str);
                let mut b = old.iter().find(|d| d.get(crate::profile::GUID).and_then(plist::Value::as_string) == guid).cloned().unwrap_or_default();
                let stale: Vec<String> = b
                    .iter()
                    .filter(|(k, old)| !p.contains_key(k.as_str()) && crate::schema::find(k).is_some_and(|s| !at_default(old, s.default.as_ref())))
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in stale {
                    b.remove(&k);
                }
                for (k, v) in p {
                    b.insert(k.clone(), to_iterm2(v));
                }
                plist::Value::Dictionary(b)
            })
            .collect();
        root.insert(BOOKMARKS.into(), plist::Value::Array(bookmarks));
        if !view.default.is_empty() {
            root.insert(DEFAULT_GUID.into(), plist::Value::String(view.default.clone()));
        }
        let mut out = Vec::new();
        plist::Value::Dictionary(root).to_writer_xml(&mut out).map_err(|e| e.to_string())?;
        Ok(out)
    }
}

/// A value in iTerm2's plist form: a color table (`r`, `g`, `b`, `a`) becomes iTerm2's sRGB color
/// dictionary, the inverse of `import::from_plist`.
fn to_iterm2(v: &Value) -> plist::Value {
    match v {
        Value::Table(t) if ["r", "g", "b"].iter().all(|k| t.contains_key(*k)) && t.keys().all(|k| ["r", "g", "b", "a"].contains(&k.as_str())) => {
            let num = |k: &str| t.get(k).and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)));
            let mut d = plist::Dictionary::new();
            d.insert("Color Space".into(), plist::Value::String("sRGB".into()));
            for (name, k) in [("Red Component", "r"), ("Green Component", "g"), ("Blue Component", "b"), ("Alpha Component", "a")] {
                d.insert(name.into(), plist::Value::Real(num(k).unwrap_or(1.0)));
            }
            plist::Value::Dictionary(d)
        }
        Value::Table(t) => plist::Value::Dictionary(t.iter().map(|(k, v)| (k.clone(), to_iterm2(v))).collect()),
        Value::Array(a) => plist::Value::Array(a.iter().map(to_iterm2).collect()),
        other => crate::arrangement::to_plist_value(other),
    }
}

/// `RP:1531-1551`: every local syncable key goes, then the remote's syncable keys come.
pub fn apply(remote: &Snapshot, settings: &mut BTreeMap<String, Value>) {
    settings.retain(|k, _| !syncable(k));
    for (k, v) in &remote.settings {
        if syncable(k) {
            settings.insert(k.clone(), v.clone());
        }
    }
}

/// `localPrefsDifferFromSavedRemotePrefs` (`RP:1564-1592`): a syncable key, the default profile or a
/// profile differs. An empty saved snapshot differs from nothing, as in iTerm2.
pub fn differs(saved: &Snapshot, local: &Snapshot) -> bool {
    if saved.is_empty() {
        return false;
    }
    let synced = |s: &Snapshot| s.settings.iter().filter(|(k, _)| syncable(k)).map(|(k, v)| (k.clone(), v.clone())).collect::<BTreeMap<_, _>>();
    synced(saved) != synced(local) || saved.default != local.default || saved.profiles != local.profiles
}

/// The unsaved settings notice's switch (`UserDefaultsUnsavedController.swift:78`): once set, the
/// red mark no longer shows.
pub const HIDE_UNSAVED_KEY: &str = "NoSyncHideUnsavedSettingsNotification";

/// What a click on the unsaved settings notice offers (`UserDefaultsUnsavedController.swift:134-147`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnsavedAction {
    DisableLoadFromUrl,
    SaveSettings,
    SaveAutomatically,
    HideNotification,
}

/// The click menu: only the way out of a URL when settings load from one, else the three ways to
/// deal with unsaved changes.
pub fn unsaved_menu(url: bool) -> Vec<(&'static str, UnsavedAction)> {
    if url {
        vec![("Disable Loading Settings from URL", UnsavedAction::DisableLoadFromUrl)]
    } else {
        vec![
            ("Save Settings", UnsavedAction::SaveSettings),
            ("Save Settings Automatically", UnsavedAction::SaveAutomatically),
            ("Hide Unsaved Changes Notification", UnsavedAction::HideNotification),
        ]
    }
}

/// Whether the notice shows (`PreferencePanel.m:647`, `check()`): not hidden, not editing one session,
/// settings load from a custom folder or URL, and they differ from what was saved there
/// (`localPrefsDifferFromSavedRemotePrefsRespectingDefaults`, `RP:1568-1594`). With "Automatically"
/// and a folder iTerm2 stops checking (`userDefaultsDidChange`), so nothing is unsaved.
pub fn unsaved_shown(hidden: bool, editing_session: bool, enabled: bool, url: bool, mode: SaveMode, differs: bool) -> bool {
    !hidden && !editing_session && enabled && !(mode == SaveMode::Always && !url) && differs
}

/// `iTermPreferenceSavePrefsMode` (`iTermPreferences.h:74-78`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveMode {
    OnQuit,
    Never,
    Always,
}

impl SaveMode {
    pub fn tag(self) -> i64 {
        match self {
            SaveMode::OnQuit => 0,
            SaveMode::Never => 1,
            SaveMode::Always => 2,
        }
    }

    /// An unknown tag is Never, the default.
    pub fn from_tag(tag: i64) -> SaveMode {
        match tag {
            0 => SaveMode::OnQuit,
            2 => SaveMode::Always,
            _ => SaveMode::Never,
        }
    }
}

/// The popup's choice (`GP:2184-2192`): Never until a person picks one.
pub fn save_mode(have_selection: bool, selection: i64) -> SaveMode {
    if have_selection { SaveMode::from_tag(selection) } else { SaveMode::Never }
}

/// What quitting does with the custom folder (`RP:1646-1744`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitStep {
    Nothing,
    /// The location goes in `NoSyncPromptBeforeLoadingPrefsFromURL` for the next launch's question.
    RememberUrl,
    SaveSilently,
    /// "Settings have changed. Copy them to ...?"; silenced, it answers with the popup's tag.
    Ask,
    ClearUrlPrompt,
}

/// `applicationWillTerminate`: `differs` is local against the snapshot saved at launch; `loaded`
/// is whether one was saved.
pub fn quit_step(enabled: bool, url: bool, differs: bool, mode: SaveMode, loaded: bool) -> QuitStep {
    if !enabled {
        QuitStep::Nothing
    } else if differs {
        if url {
            QuitStep::RememberUrl
        } else if mode == SaveMode::Always {
            QuitStep::SaveSilently
        } else {
            QuitStep::Ask
        }
    } else if loaded {
        QuitStep::ClearUrlPrompt
    } else {
        QuitStep::Nothing
    }
}

/// `RP:241-244`: the URL about to load is the one remembered at the last quit.
pub fn should_prompt_url(remembered: &str, location: &str) -> bool {
    !location.is_empty() && remembered == location
}

/// curl.exe's arguments for a URL load: fail on HTTP errors, follow redirects, http and https
/// only, and the timeout when one applies ("Try Again Without Timeout" passes None).
pub fn curl_args(url: &str, timeout: Option<f64>) -> Vec<String> {
    let mut args: Vec<String> = ["--fail", "--location", "--silent", "--show-error", "--proto", "=http,https"].map(String::from).to_vec();
    if let Some(t) = timeout {
        args.push("--max-time".into());
        args.push(format!("{t}"));
    }
    args.push(url.into());
    args
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    /// `UserDefaultsUnsavedController.swift:134-147`, `PreferencePanel.m:647`.
    #[test]
    fn the_unsaved_notice_follows_iterm2() {
        let labels = |url| unsaved_menu(url).iter().map(|(l, _)| *l).collect::<Vec<_>>();
        assert_eq!(labels(true), ["Disable Loading Settings from URL"]);
        assert_eq!(labels(false), ["Save Settings", "Save Settings Automatically", "Hide Unsaved Changes Notification"]);
        assert!(unsaved_shown(false, false, true, false, SaveMode::Never, true));
        assert!(unsaved_shown(false, false, true, true, SaveMode::Always, true), "a URL cannot be saved to automatically");
        assert!(!unsaved_shown(true, false, true, false, SaveMode::Never, true), "hidden");
        assert!(!unsaved_shown(false, true, true, false, SaveMode::Never, true), "editing one session");
        assert!(!unsaved_shown(false, false, false, false, SaveMode::Never, true), "no custom location");
        assert!(!unsaved_shown(false, false, true, false, SaveMode::Always, true), "saved automatically");
        assert!(!unsaved_shown(false, false, true, false, SaveMode::Never, false), "nothing differs");
    }

    use super::*;

    #[test]
    fn out_of_gamut_colors_export_as_extended_srgb() {
        // Deliberate: iTerm2's sRGB color dictionaries accept components outside 0..=1.
        let ext = crate::import::color_table(|k| Some(if k == "Red Component" { 1.0 } else { 0.0 }), Some("P3")).unwrap();
        let d = to_iterm2(&ext);
        let red = d.as_dictionary().unwrap().get("Red Component").and_then(plist::Value::as_real).unwrap();
        assert!(red > 1.0);
    }
    use std::cell::Cell;

    fn map(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    #[test]
    fn locations_follow_iterm2() {
        let by = crate::platform::by_os;
        assert!(is_url("https://x/y"));
        assert!(is_url("http://x"));
        assert!(!is_url("ftp://x"));
        assert!(!is_url(by("C:\\s", "/c/s")));
        assert!(is_unc(r"\\host\s"));
        assert!(is_unc("//host/s"));
        assert!(!is_unc(by(r"D:\s", "/d/s")));
        let home = Path::new(by(r"C:\Users\u", "/home/u"));
        assert_eq!(expanded(by("~\\s", "~/s"), home), by(r"C:\Users\u\s", "/home/u/s"));
        assert_eq!(expanded("https://h/~p", home), "https://h/~p");
        let none = |_: &Path| false;
        assert_eq!(prefs_file(Path::new(by(r"D:\s", "/d/s")), &none), Path::new(by(r"D:\s\termurion-settings.toml", "/d/s/termurion-settings.toml")));
        let mine = |p: &Path| p == Path::new(by(r"D:\s\mine.toml", "/d/s/mine.toml"));
        assert_eq!(prefs_file(Path::new(by(r"D:\s\mine.toml", "/d/s/mine.toml")), &mine), Path::new(by(r"D:\s\mine.toml", "/d/s/mine.toml")));
        assert_eq!(prefs_file(Path::new(by(r"D:\s\mine.toml", "/d/s/mine.toml")), &none), Path::new(by(r"D:\s\mine.toml\termurion-settings.toml", "/d/s/mine.toml/termurion-settings.toml")));
        // Only a named .toml file counts (iTerm2's .plist).
        let txt = |p: &Path| p == Path::new(by(r"D:\s\mine.txt", "/d/s/mine.txt"));
        assert_eq!(prefs_file(Path::new(by(r"D:\s\mine.txt", "/d/s/mine.txt")), &txt), Path::new(by(r"D:\s\mine.txt\termurion-settings.toml", "/d/s/mine.txt/termurion-settings.toml")));
        let always = |_: &Path| true;
        let no_link = |_: &Path| None;
        assert!(location_valid("https://h/p", home, &no_link, &none, None));
        assert!(!location_valid("https://", home, &no_link, &always, None));
        assert!(!location_valid("  ", home, &no_link, &always, None));
        let probed = Cell::new(false);
        let spy = |_: &Path| {
            probed.set(true);
            true
        };
        assert!(!location_valid(r"\\h\s", home, &no_link, &spy, None));
        assert!(!location_valid("//h/s", home, &no_link, &spy, None));
        assert!(!probed.get(), "a network path is never probed");
        assert!(location_valid("https://h/p", home, &no_link, &spy, None));
        assert!(!probed.get(), "a URL is never probed");
        let d = |p: &Path| p == Path::new(by(r"D:\s", "/d/s"));
        assert!(location_valid(by("D:\\s", "/d/s"), home, &no_link, &d, None));
        assert!(!location_valid(by("D:\\t", "/d/t"), home, &no_link, &d, None));
        let h = |p: &Path| p == Path::new(by(r"C:\Users\u\s", "/home/u/s"));
        assert!(location_valid(by("~\\s", "~/s"), home, &no_link, &h, None));
    }

    #[test]
    fn the_live_folder_is_refused() {
        // Slash paths off Windows, drive paths on it (the judge refuses a path without a drive there).
        let by = crate::platform::by_os;
        let home = Path::new(by(r"C:\u", "/u"));
        let live_text = by(r"C:\u\Library\Preferences", "/u/Library/Preferences");
        let live = Path::new(live_text);
        let always = |_: &Path| true;
        let no_link = |_: &Path| None;
        assert!(!location_valid(live_text, home, &no_link, &always, Some(live)));
        assert!(!location_valid(by("~\\Library\\Preferences\\", "~/Library/Preferences/"), home, &no_link, &always, Some(live)));
        assert!(location_valid(by(r"C:\u\iCloud", "/u/iCloud"), home, &no_link, &always, Some(live)));
        assert!(location_valid(live_text, home, &no_link, &always, None), "off the Mac nothing is live");
        // A link that leads to it is refused too.
        let prefs = by(r"C:\u\prefs", "/u/prefs");
        let via = |p: &Path| (p == Path::new(prefs)).then(|| PathBuf::from(live_text));
        assert!(!location_valid(prefs, home, &via, &always, Some(live)));
    }

    #[test]
    fn a_folder_linked_to_a_network_path_is_never_probed() {
        // The final review's Important 2 (invariant 5): D:\s is a link to \\h\s, or sits under
        // one, so it is neither probed, read nor written. Off Windows the same shapes in slash
        // paths, and the share is a double-slash path, which the judge reads as a share by its text.
        let by = crate::platform::by_os;
        let home = Path::new(by(r"C:\Users\u", "/u"));
        let (link, sub, mine) = (by(r"D:\s", "/d/s"), by(r"D:\s\sub", "/d/s/sub"), by(r"D:\s\mine.toml", "/d/s/mine.toml"));
        let (plain, share, local_target) = (by(r"D:\t", "/d/t"), by(r"\\h\s", "//h/s"), by(r"E:\t", "/e/t"));
        let settings = by(r"D:\s\termurion-settings.toml", "/d/s/termurion-settings.toml");
        let to_share = |p: &Path| (p == Path::new(link)).then(|| PathBuf::from(share));
        let never = |_: &Path| -> bool { panic!("a folder reached through a link to a network path is never probed") };
        assert!(!location_valid(link, home, &to_share, &never, None));
        assert!(!location_valid(sub, home, &to_share, &never, None), "a folder under the link");
        assert!(!location_valid(mine, home, &to_share, &never, None));
        assert!(!local_folder(Path::new(link), &to_share));
        assert!(!local_folder(Path::new(settings), &to_share));
        assert!(!local_folder(Path::new(share), &|_| None));
        // A link to a local folder, and a plain folder, stay usable.
        let to_local = |p: &Path| (p == Path::new(link)).then(|| PathBuf::from(local_target));
        assert!(local_folder(Path::new(link), &to_local));
        assert!(local_folder(Path::new(plain), &to_share));
        assert!(location_valid(link, home, &to_local, &|p| p == Path::new(link), None));
    }

    #[test]
    fn writable_probes_and_cleans_up() {
        let _td = TempDir::new("remote-prefs");
        let dir = _td.to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        assert!(writable(&dir));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "the probe file is removed");
        assert!(!writable(&dir.join("missing")));
        assert!(!writable(Path::new(" ")));
        assert!(!writable(Path::new(r"\\host\share")));
    }

    #[test]
    fn syncable_follows_iterm2() {
        for key in [
            "LoadPrefsFromCustomFolder",
            "PrefsCustomFolder",
            "Secure Input",
            "moveToApplicationsFolderAlertSuppress",
            "iTerm Version",
            "CGFontRenderingFontSmoothingDisabled",
            "PreventEscapeSequenceFromChangingProfile",
            "PreventEscapeSequenceFromClearingHistory",
            "Coprocess MRU",
            "MetalCaptureEnabled",
            "MetalCaptureEnabledDate",
            "Snippets",
            "NSWindow Frame",
            "SUEnableAutomaticChecks",
            "NoSyncX",
            "UKCrashReporterLastCrashReportDate",
        ] {
            assert!(!syncable(key), "{key}");
        }
        for key in ["FocusFollowsMouse", "TmuxTitlePrefix", "GlobalKeyMap"] {
            assert!(syncable(key), "{key}");
        }
    }

    #[test]
    fn snapshot_follows_iterm2() {
        let local = map(&[("FocusFollowsMouse", Value::Boolean(true)), ("NoSyncX", Value::Boolean(true)), (LOAD_KEY, Value::Boolean(true))]);
        let profiles = vec![map(&[("Guid", Value::String("g1".into())), ("Name", Value::String("Remote".into())), ("Columns", Value::Integer(100))])];
        let snap = Snapshot::from_local(&local, "g1", &profiles);
        assert_eq!(snap.settings, map(&[("FocusFollowsMouse", Value::Boolean(true))]));
        assert_eq!((snap.default.as_str(), &snap.profiles), ("g1", &profiles));
        assert_eq!(Snapshot::parse(&snap.to_toml()), Some(snap.clone()));
        assert_eq!(Snapshot::parse(""), None);
        assert_eq!(Snapshot::parse("not = [toml"), None);
        assert_eq!(Snapshot::parse("default = \"g1\"\n[settings]\n"), None);
        assert!(Snapshot::default().is_empty());
        assert!(!snap.is_empty());

        let remote = Snapshot { settings: map(&[("A", Value::Integer(1))]), ..Default::default() };
        let mut settings = map(&[("A", Value::Integer(2)), ("B", Value::Integer(3)), ("NoSyncX", Value::Boolean(true))]);
        apply(&remote, &mut settings);
        assert_eq!(settings, map(&[("A", Value::Integer(1)), ("NoSyncX", Value::Boolean(true))]));

        let base = Snapshot { settings: map(&[("A", Value::Integer(1))]), default: "g1".into(), profiles: profiles.clone() };
        let mut nosync = base.clone();
        nosync.settings.insert("NoSyncX".into(), Value::Boolean(true));
        assert!(!differs(&base, &nosync));
        assert!(!differs(&base, &base.clone()));
        let mut added = base.clone();
        added.settings.insert("B".into(), Value::Integer(2));
        assert!(differs(&base, &added));
        let mut removed = base.clone();
        removed.settings.clear();
        assert!(differs(&base, &removed));
        let mut changed = base.clone();
        changed.settings.insert("A".into(), Value::Integer(9));
        assert!(differs(&base, &changed));
        let mut profile = base.clone();
        profile.profiles[0].insert("Columns".into(), Value::Integer(80));
        assert!(differs(&base, &profile));
        let mut default = base.clone();
        default.default = "g2".into();
        assert!(differs(&base, &default));
        // Nothing was saved at launch: iTerm2 reports no difference (`RP:1573`).
        assert!(!differs(&Snapshot::default(), &added));
    }

    #[test]
    fn quit_step_follows_iterm2() {
        assert_eq!(save_mode(false, 2), SaveMode::Never);
        assert_eq!(save_mode(true, 0), SaveMode::OnQuit);
        assert_eq!(save_mode(true, 1), SaveMode::Never);
        assert_eq!(save_mode(true, 2), SaveMode::Always);
        for m in [SaveMode::OnQuit, SaveMode::Never, SaveMode::Always] {
            assert_eq!(SaveMode::from_tag(m.tag()), m);
        }
        assert_eq!((SaveMode::OnQuit.tag(), SaveMode::Never.tag(), SaveMode::Always.tag()), (0, 1, 2));
        for mode in [SaveMode::OnQuit, SaveMode::Never, SaveMode::Always] {
            for loaded in [false, true] {
                for url in [false, true] {
                    for d in [false, true] {
                        assert_eq!(quit_step(false, url, d, mode, loaded), QuitStep::Nothing);
                    }
                }
                assert_eq!(quit_step(true, true, true, mode, loaded), QuitStep::RememberUrl);
            }
            assert_eq!(quit_step(true, false, false, mode, true), QuitStep::ClearUrlPrompt);
            assert_eq!(quit_step(true, false, false, mode, false), QuitStep::Nothing);
        }
        assert_eq!(quit_step(true, false, true, SaveMode::Always, true), QuitStep::SaveSilently);
        assert_eq!(quit_step(true, false, true, SaveMode::Never, true), QuitStep::Ask);
        // The silenced question answers Copy by itself.
        assert_eq!(quit_step(true, false, true, SaveMode::OnQuit, true), QuitStep::Ask);
        assert!(should_prompt_url("https://h/p", "https://h/p"));
        assert!(!should_prompt_url("", "https://h/p"));
        assert!(!should_prompt_url("https://h/q", "https://h/p"));
    }

    #[test]
    fn curl_follows_the_rule() {
        assert_eq!(
            curl_args("https://h/p", Some(5.0)),
            ["--fail", "--location", "--silent", "--show-error", "--proto", "=http,https", "--max-time", "5", "https://h/p"]
        );
        assert_eq!(curl_args("https://h/p", None), ["--fail", "--location", "--silent", "--show-error", "--proto", "=http,https", "https://h/p"]);
        assert_eq!(curl_args("https://h/p", Some(0.5))[7], "0.5");
        assert_eq!(CURL_TIMED_OUT, 28);
    }

    #[test]
    fn texts_follow_iterm2() {
        assert_eq!(http_failed("boom"), "HTTP request failed: boom");
        assert_eq!(http_failed(""), "HTTP request failed: unknown error");
        assert_eq!(missing_file(r"D:\s\termurion-settings.toml"), "Missing or malformed file at \u{201c}D:\\s\\termurion-settings.toml\u{201d}");
        assert_eq!(remote_changed(r"D:\s"), "Settings at D:\\s changed since Termurion started. Overwrite it?");
        assert_eq!(tried_to_copy("a", "b"), "Tried to copy a to b");
        assert_eq!(settings_changed(r"D:\s"), "Settings have changed. Copy them to D:\\s?");
        assert_eq!(
            [
                FAILED_URL,
                UNKNOWN_ERROR,
                REVEAL_IN_SETTINGS,
                TRY_AGAIN,
                URL_PROMPT,
                KEEP_LOCAL,
                DISABLE_URL,
                DISCARD_LOCAL,
                ERROR_LOADING,
                LOCATION_NOT_SET,
                DONT_LOAD,
                FAILED_FOLDER,
                OVERWRITE,
                CANNOT_COPY_URL,
                CANNOT_COPY_URL_DETAIL,
                FAILED_COPY,
                COPY,
                LOSE_CHANGES,
                COPY_NOW,
                DONT_COPY,
                FOLDER_HINT,
                BROWSE,
                SAVE_CHANGES,
                AUTOMATICALLY,
                MANUALLY,
                WHEN_QUITTING,
                SAVE_NOW,
                EXTERNAL_SETTINGS,
                BACKUP_RESTORE,
                RESET,
                EXPORT_ALL,
                IMPORT_ALL,
                ERASE_ALL,
            ],
            [
                "Failed to load settings from URL. Falling back to local copy.",
                "unknown error",
                "Reveal in Settings",
                "Try Again Without Timeout",
                "Load settings from URL? Some changes were made to the local copy that will be lost.",
                "Keep Local Changes",
                "Disable Loading from URL",
                "Discard Local Changes",
                "Error Loading Settings",
                "You have enabled \u{201c}Load settings from a custom folder or URL\u{201d} in settings but the location is not set.",
                "Don\u{2019}t Load Remote Settings",
                "Failed to load settings from custom directory. Falling back to local copy.",
                "Overwrite",
                "Settings cannot be copied to a URL.",
                "To make it available, save the settings to a folder with Save Now and then manually copy termurion-settings.toml to your hosting provider.",
                "Failed to copy settings to custom directory.",
                "Copy",
                "Lose Changes",
                "Copy local settings to custom folder now?",
                "Don\u{2019}t Copy",
                "Enter path to folder with settings",
                "Browse",
                "Save changes:",
                "Automatically",
                "Manually",
                "When Quitting",
                "Save Now",
                "External settings:",
                "Backup & restore:",
                "Reset:",
                "Export All Settings and Data\u{2026}",
                "Import All Settings and Data\u{2026}",
                "Erase All Settings and Data\u{2026}",
            ]
        );
        assert_eq!(
            (PREFS_FILE, LOAD_KEY, FOLDER_KEY, HAVE_SELECTION_KEY, SELECTION_KEY, PROMPT_URL_KEY, TIMEOUT_KEY),
            (
                "termurion-settings.toml",
                "LoadPrefsFromCustomFolder",
                "PrefsCustomFolder",
                "NoSyncNeverRemindPrefsChangesLostForFile",
                "NoSyncNeverRemindPrefsChangesLostForFile_selection",
                "NoSyncPromptBeforeLoadingPrefsFromURL",
                "NoSyncDownloadPrefsTimeout"
            )
        );
    }

    /// A Mac's settings plist: two globals, one at its default, a key Termurion does not read, and
    /// a profile with a color, a non-default size, a default size and an image blob.
    const MAC_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>QuitWhenAllWindowsClosed</key><true/>
<key>PromptOnQuit</key><true/>
<key>SUEnableAutomaticChecks</key><true/>
<key>MacOnlyFutureKey</key><string>keep me</string>
<key>HotkeyMigratedFromSingleToMulti</key><true/>
<key>Default Bookmark Guid</key><string>G1</string>
<key>New Bookmarks</key><array><dict>
<key>Guid</key><string>G1</string>
<key>Name</key><string>Mac</string>
<key>Columns</key><integer>120</integer>
<key>Rows</key><integer>25</integer>
<key>Foreground Color</key><dict><key>Color Space</key><string>sRGB</string><key>Red Component</key><real>0.5</real><key>Green Component</key><real>0.25</real><key>Blue Component</key><real>1</real><key>Alpha Component</key><real>1</real></dict>
<key>Background Image Data</key><data>AAEC</data>
</dict></array>
</dict></plist>"#;

    #[test]
    fn a_folder_with_only_the_iterm2_plist_uses_it() {
        let base = Path::new(r"D:\icloud\iterm");
        let only_plist = |p: &Path| p == base.join(ITERM2_FILE);
        assert_eq!(prefs_file(base, &only_plist), base.join(ITERM2_FILE));
        let both = |p: &Path| p == base.join(ITERM2_FILE) || p == base.join(PREFS_FILE);
        assert_eq!(prefs_file(base, &both), base.join(PREFS_FILE), "Termurion's own file wins");
        let none = |_: &Path| false;
        assert_eq!(prefs_file(base, &none), base.join(PREFS_FILE), "a new folder gets Termurion's file");
        let named = base.join(ITERM2_FILE);
        let is_named = |p: &Path| p == named;
        assert_eq!(prefs_file(&named, &is_named), named, "a plist named directly");
        assert!(is_plist(&named) && !is_plist(&base.join(PREFS_FILE)));
    }

    #[test]
    fn the_iterm2_plist_reads_as_import_does() {
        let snap = Snapshot::parse_plist(MAC_PLIST.as_bytes()).expect("parses");
        assert_eq!(snap.default, "G1");
        assert_eq!(snap.settings.get("QuitWhenAllWindowsClosed"), Some(&Value::Boolean(true)));
        assert!(!snap.settings.contains_key("PromptOnQuit"), "a default is left out");
        assert!(!snap.settings.contains_key("SUEnableAutomaticChecks") && !snap.settings.contains_key("MacOnlyFutureKey"));
        let p = &snap.profiles[0];
        assert_eq!(p.get("Name"), Some(&Value::String("Mac".into())));
        assert_eq!(p.get("Columns"), Some(&Value::Integer(120)));
        assert!(!p.contains_key("Rows"), "a profile default is left out, as file_profiles does");
        assert!(!p.contains_key("Background Image Data"));
        let fg = p.get("Foreground Color").and_then(Value::as_table).expect("color");
        assert_eq!(fg.get("r"), Some(&Value::Float(0.5)));
        assert_eq!(Snapshot::parse_plist(b"not a plist"), None);
    }

    #[test]
    fn writing_the_plist_keeps_what_termurion_does_not_read() {
        let mut snap = Snapshot::parse_plist(MAC_PLIST.as_bytes()).unwrap();
        snap.settings.remove("QuitWhenAllWindowsClosed");
        snap.profiles[0].insert("Columns".into(), Value::Integer(100));
        snap.profiles[0].insert("Name".into(), Value::String("Both".into()));
        let out = snap.to_plist(Some(MAC_PLIST.as_bytes())).unwrap();
        let root = plist::Value::from_reader(std::io::Cursor::new(&out)).unwrap().into_dictionary().unwrap();
        assert_eq!(root.get("MacOnlyFutureKey").and_then(plist::Value::as_string), Some("keep me"));
        assert_eq!(root.get("SUEnableAutomaticChecks").and_then(plist::Value::as_boolean), Some(true));
        assert!(!root.contains_key("QuitWhenAllWindowsClosed"), "a key back at its default goes, so iTerm2 reads its default");
        assert_eq!(root.get("PromptOnQuit").and_then(plist::Value::as_boolean), Some(true), "a key already at its default stays");
        let b = root.get(BOOKMARKS).and_then(plist::Value::as_array).unwrap()[0].as_dictionary().unwrap();
        assert_eq!(b.get("Name").and_then(plist::Value::as_string), Some("Both"));
        assert_eq!(b.get("Columns").and_then(plist::Value::as_signed_integer), Some(100));
        assert_eq!(b.get("Rows").and_then(plist::Value::as_signed_integer), Some(25));
        assert!(b.get("Background Image Data").and_then(plist::Value::as_data).is_some(), "image data stays");
        let fg = b.get("Foreground Color").and_then(plist::Value::as_dictionary).unwrap();
        assert_eq!(fg.get("Red Component").and_then(plist::Value::as_real), Some(0.5));
        assert_eq!(fg.get("Color Space").and_then(plist::Value::as_string), Some("sRGB"));
        // What was written reads back as the snapshot that wrote it, so no change is seen.
        assert_eq!(Snapshot::parse_plist(&out), Some(snap.plist_view()));
    }

    #[test]
    fn a_new_plist_holds_the_local_snapshot() {
        let snap = Snapshot::from_local(
            &map(&[("QuitWhenAllWindowsClosed", Value::Boolean(true)), (LOAD_KEY, Value::Boolean(true)), ("NoSyncX", Value::Boolean(true))]),
            "G2",
            &[map(&[("Guid", Value::String("G2".into())), ("Name", Value::String("Win".into())), ("Columns", Value::Integer(90))])],
        );
        let out = snap.to_plist(None).unwrap();
        let root = plist::Value::from_reader(std::io::Cursor::new(&out)).unwrap().into_dictionary().unwrap();
        assert!(!root.contains_key(LOAD_KEY) && !root.contains_key("NoSyncX"), "only syncable keys go");
        assert_eq!(root.get(DEFAULT_GUID).and_then(plist::Value::as_string), Some("G2"));
        assert_eq!(Snapshot::parse_plist(&out), Some(snap.plist_view()));
    }
}
