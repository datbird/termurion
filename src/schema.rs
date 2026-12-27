//! The iTerm2 profile schema: every profile key with its type, default, label, and tab.
//! The data lives in schema/profile.toml, built from iTerm2's source.

use std::sync::OnceLock;

use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Bool,
    Int,
    Float,
    String,
    Color,
    Enum,
    Font,
    List,
    Dict,
    Data,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Choice {
    pub value: toml::Value,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Setting {
    pub key: String,
    pub tab: String,
    #[serde(default)]
    pub section: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: Kind,
    pub default: Option<toml::Value>,
    /// `default` for each OS (`macos`, `linux`, `windows`); this OS's entry replaces it.
    pub default_by_os: Option<toml::Table>,
    /// iTerm2's values for a missing "(Light)" or "(Dark)" variant key.
    pub default_light: Option<toml::Value>,
    pub default_dark: Option<toml::Value>,
    /// What a new profile starts with, when it differs from `default` (iTerm2's
    /// DefaultBookmark.plist). `default` is what iTerm2 reads for a missing key.
    pub seed: Option<toml::Value>,
    pub seed_light: Option<toml::Value>,
    pub seed_dark: Option<toml::Value>,
    pub min: Option<toml::Value>,
    pub max: Option<toml::Value>,
    pub step: Option<toml::Value>,
    #[serde(default)]
    pub choices: Vec<Choice>,
    #[serde(default)]
    pub help: String,
    #[serde(default)]
    pub light_dark: bool,
    #[serde(default)]
    pub macos_only: bool,
    /// The only OS (`std::env::consts::OS`) where the row works: it is an ordinary row there and
    /// greyed out, with a note, everywhere else.
    #[serde(default)]
    pub only_on: Option<String>,
    /// The checkbox shows the opposite of the stored bool (iTerm2's
    /// `kPreferenceInfoTypeInvertedCheckbox`, e.g. `HideTab` as "Show tab bar...").
    #[serde(default)]
    pub inverted: bool,
    /// "terminal" or "browser": the row is on the profile page only for a profile of that type
    /// (iTerm2's `iTermTerminalModeEnclosure` and `iTermBrowserModeEnclosure`). None: both.
    #[serde(default)]
    pub mode: Option<String>,
    /// The row is on the page only while `BrowserProfiles` is on (iTerm2's
    /// `iTermHiddenModeEnclosure`, which holds the Profile type control).
    #[serde(default)]
    pub hidden_mode: bool,
}

fn number(v: &toml::Value) -> Option<f64> {
    v.as_float().or_else(|| v.as_integer().map(|i| i as f64))
}

impl Setting {
    /// The row cannot be changed on this OS: Termurion has the iTerm2 setting on no OS
    /// (`macos_only`, greyed everywhere), or it belongs to another OS (`only_on`).
    pub fn unavailable_here(&self) -> bool {
        self.macos_only || self.only_on.as_deref().is_some_and(|os| os != std::env::consts::OS)
    }

    /// The label as a sentence names the setting: iTerm2's caption without its trailing colon.
    pub fn name(&self) -> &str {
        self.label.trim_end().trim_end_matches(':')
    }

    pub fn min_f64(&self) -> Option<f64> {
        self.min.as_ref().and_then(number)
    }

    pub fn max_f64(&self) -> Option<f64> {
        self.max.as_ref().and_then(number)
    }

    pub fn step_f64(&self) -> Option<f64> {
        self.step.as_ref().and_then(number)
    }

    /// iTerm2's DEFINE_OPTIONAL_BOOL: a bool with no default, so a key never set reads as
    /// "unspecified" and the Advanced pane offers Unspecified, No and Yes.
    pub fn optional_bool(&self) -> bool {
        self.kind == Kind::Bool && self.default.is_none()
    }
}

#[derive(Deserialize)]
struct File {
    setting: Vec<Setting>,
}

/// The iTerm2 profile editor's tabs, in its order.
pub const TABS: [&str; 8] = ["General", "Colors", "Text", "Window", "Terminal", "Session", "Keys", "Advanced"];

/// The file's settings with their wording in this OS's words (Finder for Explorer, the Mac's key
/// names for Win, Dock for taskbar on macOS; unchanged elsewhere). Keys and values are untouched.
fn worded(mut settings: Vec<Setting>) -> Vec<Setting> {
    use crate::platform::native_words;
    for s in &mut settings {
        s.label = native_words(&s.label).into_owned();
        s.help = native_words(&s.help).into_owned();
        for c in &mut s.choices {
            c.label = native_words(&c.label).into_owned();
        }
    }
    settings
}

/// Each setting's `default_by_os` entry for this OS becomes its default.
fn this_os_defaults(mut settings: Vec<Setting>) -> Vec<Setting> {
    let os = if cfg!(target_os = "macos") { "macos" } else if crate::platform::IS_WINDOWS { "windows" } else { "linux" };
    for s in &mut settings {
        if let Some(d) = s.default_by_os.as_ref().and_then(|t| t.get(os)) {
            s.default = Some(d.clone());
        }
    }
    settings
}

pub fn profile() -> &'static [Setting] {
    static SETTINGS: OnceLock<Vec<Setting>> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        worded(
            toml::from_str::<File>(include_str!("../schema/profile.toml"))
                .expect("schema/profile.toml must parse; the schema tests check it")
                .setting,
        )
    })
}

pub fn find(key: &str) -> Option<&'static Setting> {
    profile().iter().find(|s| s.key == key)
}

/// Global settings (iTerm2 user defaults), from schema/global.toml.
pub fn global() -> &'static [Setting] {
    static SETTINGS: OnceLock<Vec<Setting>> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        this_os_defaults(worded(
            toml::from_str::<File>(include_str!("../schema/global.toml"))
                .expect("schema/global.toml must parse; the globals tests check it")
                .setting,
        ))
    })
}

/// A hash lookup: the frame loop reads settings many times a frame.
pub fn find_global(key: &str) -> Option<&'static Setting> {
    static INDEX: OnceLock<rustc_hash::FxHashMap<&'static str, usize>> = OnceLock::new();
    let index = INDEX.get_or_init(|| {
        let mut m = rustc_hash::FxHashMap::default();
        for (i, s) in global().iter().enumerate() {
            // The first of a repeated key wins, as the old scan did.
            m.entry(s.key.as_str()).or_insert(i);
        }
        m
    });
    index.get(key).map(|&i| &global()[i])
}

/// True when a setting's default has the shape its kind needs.
pub fn default_fits(s: &Setting) -> bool {
    let Some(d) = &s.default else { return true };
    match s.kind {
        Kind::Bool => d.is_bool(),
        Kind::Int => d.is_integer(),
        Kind::Float => d.is_float() || d.is_integer(),
        Kind::String | Kind::Font => d.is_str(),
        Kind::Color => d.as_table().is_some_and(|t| ["r", "g", "b"].iter().all(|c| t.get(*c).is_some_and(|v| v.is_float() || v.is_integer()))),
        Kind::Enum => s.choices.is_empty() || s.choices.iter().any(|c| &c.value == d),
        Kind::List => d.is_array(),
        Kind::Dict => d.is_table(),
        Kind::Data => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `.rs` file under `dir`, with its path.
    fn rust_files(dir: &std::path::Path, out: &mut Vec<(std::path::PathBuf, String)>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                rust_files(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push((p.clone(), std::fs::read_to_string(&p).unwrap()));
            }
        }
    }

    /// `macos_only` greys a row on every OS, macOS too: it is for an iTerm2 setting Termurion
    /// has nowhere. A row some code reads has a feature, so it is `only_on = "macos"` instead.
    /// Only the files that list rows by key (labels, search, the settings pages) may name it.
    #[test]
    fn no_macos_only_row_is_read_by_any_code() {
        const LISTS: &[&str] = &["ui_labels.rs", "settings_search.rs", "settings_ui.rs", "schema.rs"];
        let mut files = Vec::new();
        rust_files(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        let mut wrong = Vec::new();
        for s in profile().iter().chain(global()).filter(|s| s.macos_only) {
            assert!(s.only_on.is_none(), "{}: macos_only and only_on together", s.key);
            let quoted = format!("\"{}\"", s.key);
            for (path, text) in &files {
                if !LISTS.iter().any(|l| path.ends_with(l)) && text.contains(&quoted) {
                    wrong.push(format!("{} (read in {})", s.key, path.display()));
                }
            }
        }
        assert!(wrong.is_empty(), "macos_only rows that code reads: {wrong:?}");
    }

    #[test]
    fn hdr_help_has_no_static_sdr_note() {
        let toml: toml::Table = toml::from_str(include_str!("../schema/profile.toml")).unwrap();
        for key in ["HDR Cursor", "HDR Text"] {
            let want = toml["setting"].as_array().unwrap().iter().find(|t| t["key"].as_str() == Some(key)).unwrap()["help"].as_str().unwrap();
            let got = &find(key).unwrap().help;
            assert!(!got.contains("standard dynamic range"), "{key}: {got}");
            assert_eq!(got.as_str(), want, "{key}");
        }
    }

    #[test]
    fn find_global_finds_every_key_and_no_other() {
        for s in global() {
            let first = global().iter().find(|t| t.key == s.key).unwrap();
            assert!(std::ptr::eq(find_global(&s.key).unwrap(), first), "{}", s.key);
        }
        assert!(find_global("NoSuchKey").is_none());
    }

    /// Invariant 6: no raw non-ASCII ellipsis in the schema (labels use escapes).
    #[test]
    fn global_schema_has_no_raw_ellipsis() {
        assert!(!include_str!("../schema/global.toml").contains('\u{2026}'));
    }

    /// Invariant 6: typographic quotes in help and labels are `\u2018` to `\u201d` escapes, never raw.
    #[test]
    fn schema_text_has_no_raw_typographic_quotes() {
        for (name, text) in [("global", include_str!("../schema/global.toml")), ("profile", include_str!("../schema/profile.toml"))] {
            for (n, line) in text.lines().enumerate() {
                assert!(!line.contains(['\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}']), "{name}.toml:{}: raw typographic quote; use a \\u escape", n + 1);
            }
        }
    }

    /// The wording follows the OS: Windows keeps the file's text, Linux calls the Win key Super, and
    /// macOS says Finder, the Keychain, the Dock and the Mac's key names.
    #[test]
    fn wording_follows_this_os() {
        let by = crate::platform::by_cmd;
        let linux = cfg!(target_os = "linux");
        let left = find_global("LeftCommand").expect("LeftCommand");
        assert_eq!(left.label, by(if linux { "Remap left Super key to:" } else { "Remap left Win key to:" }, "Remap left command (\u{2318}) key to:"));
        assert_eq!(left.choices.iter().find(|c| c.value.as_integer() == Some(7)).map(|c| c.label.as_str()), Some(by(if linux { "Left Super" } else { "Left Win" }, "Left Command")));
        let export = find_global("RevealExportedSettingsAndData").expect("the export reveal row");
        assert_eq!(export.label.contains("Finder"), crate::platform::keys::CMD_IS_A_KEY, "{}", export.label);
        if crate::platform::keys::CMD_IS_A_KEY {
            for s in global().iter().chain(profile()).filter(|s| !crate::settings_keys::row_hidden(&s.key)) {
                for text in std::iter::once(&s.label).chain(std::iter::once(&s.help)).chain(s.choices.iter().map(|c| &c.label)) {
                    for word in ["Explorer", "taskbar", "Win key", "Credential Manager", "Ctrl key", "Alt key"] {
                        assert!(!text.contains(word), "{}: {text}", s.key);
                    }
                }
            }
        }
    }

    #[test]
    fn loads_every_setting() {
        assert!(profile().len() >= 242, "{}", profile().len());
    }

    #[test]
    fn every_tab_has_settings() {
        for tab in TABS {
            assert!(profile().iter().any(|s| s.tab == tab), "no settings in {tab}");
        }
        assert!(profile().iter().all(|s| s.tab.is_empty() || TABS.contains(&s.tab.as_str())), "a setting names an unknown tab");
    }

    #[test]
    fn known_keys_are_present() {
        for key in ["Ansi 0 Color", "Ansi 15 Color", "Foreground Color", "Normal Font", "Cursor Type", "Columns", "Rows", "Scrollback Lines", "Command", "Custom Command", "Working Directory", "Option Key Sends", "Triggers", "Smart Selection Rules"] {
            assert!(find(key).is_some(), "{key} missing");
        }
    }

    #[test]
    fn defaults_match_their_kind() {
        for s in profile() {
            assert!(default_fits(s), "{}: default {:?} does not fit {:?}", s.key, s.default, s.kind);
        }
    }

    #[test]
    fn keys_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for s in profile() {
            assert!(seen.insert(s.key.as_str()), "duplicate key {}", s.key);
        }
    }

    #[test]
    fn notification_settings_can_be_set() {
        for k in ["SilentUserNotifications", "SimpleNotifications", "SessionEndMessageText"] {
            assert!(find_global(k).is_some(), "{k} is used but not in schema/global.toml");
        }
    }

    #[test]
    fn coprocess_and_aps_settings_can_be_set() {
        for k in ["FileDropCoprocess", "DisableTopRightIndicators", "ShowAutomaticProfileSwitchingBanner", "PreserveFontSizeOnAutomaticProfileSwitch"] {
            assert!(find_global(k).is_some(), "{k} is used but not in schema/global.toml");
        }
    }

    /// The spec's "The Settings switch": its label and help, word for word.
    #[test]
    fn the_switch_follows_the_spec() {
        let s = find_global("ReadSessionOutputInApp").expect("the switch is in the schema");
        assert_eq!((s.tab.as_str(), s.section.as_str(), s.kind), ("Advanced", "Session", Kind::Bool));
        assert_eq!(s.label, "Read session output in Termurion, not through termurion-host.");
        assert_eq!(
            s.help,
            "Read session output in Termurion, not through termurion-host.\nWhile a window shows a session, Termurion reads the program's output itself. A flood of output is faster and uses less CPU. Sessions still survive crashes, force quits, and upgrades, but after a crash the session shows only the output from before Termurion took over, then the live session. Turn this off to keep a full replay after a crash.\nThe change applies to sessions as they attach."
        );
    }

    /// The default is this OS's entry of `default_by_os`.
    #[test]
    fn the_switch_default_follows_this_os() {
        let s = find_global("ReadSessionOutputInApp").expect("the switch is in the schema");
        let os = if cfg!(target_os = "macos") { "macos" } else if crate::platform::IS_WINDOWS { "windows" } else { "linux" };
        let by_os = s.default_by_os.as_ref().expect("a default per OS");
        assert_eq!(s.default.as_ref(), by_os.get(os), "{os}");
        for name in ["macos", "linux", "windows"] {
            assert!(by_os.get(name).is_some_and(|v| v.is_bool()), "{name}");
        }
        // Measured in Task 18: direct is faster on macOS and Linux; Windows keeps the relay.
        assert_eq!(by_os.get("macos"), Some(&toml::Value::Boolean(true)));
        assert_eq!(by_os.get("linux"), Some(&toml::Value::Boolean(true)));
        assert_eq!(by_os.get("windows"), Some(&toml::Value::Boolean(false)));
    }

    /// R3 (`01:207`): iTerm2's stock profile reports the mouse; no note, no seed row left over.
    #[test]
    fn mouse_reporting_defaults_on() {
        assert_eq!(find("Mouse Reporting").unwrap().default, Some(toml::Value::Boolean(true)));
        assert!(find("Mouse Reporting").unwrap().seed.is_none());
        let file: toml::Value = toml::from_str(include_str!("../schema/profile.toml")).unwrap();
        let row = file["setting"].as_array().unwrap().iter().find(|r| r["key"].as_str() == Some("Mouse Reporting")).unwrap();
        assert!(row.get("default_note").is_none(), "the note about the old default goes");
    }

    #[test]
    fn hdr_brightness_follows_iterm2() {
        let s = find("HDR Cursor Brightness").expect("HDR Cursor Brightness is in the schema");
        assert_eq!((s.tab.as_str(), s.section.as_str(), s.kind), ("Colors", "Cursor", Kind::Float));
        assert!(s.light_dark);
        assert!(!s.macos_only);
        assert_eq!(s.label, "HDR cursor brightness");
        assert_eq!(s.default, Some(toml::Value::Float(16.0)));
        assert_eq!(s.default_light, Some(toml::Value::Float(16.0)));
        assert_eq!(s.default_dark, Some(toml::Value::Float(16.0)));
        assert_eq!((s.min_f64(), s.max_f64(), s.step_f64()), (Some(2.0), Some(16.0), Some(1.0)));
        assert!(
            s.help.starts_with("Peak brightness of the HDR cursor, as a multiple of normal white. The display shows at most what its current HDR headroom allows, so higher values may look the same."),
            "{}",
            s.help
        );
        let p = crate::profile::Profile::default();
        assert_eq!(p.float_for("HDR Cursor Brightness", false), 16.0);
        assert_eq!(p.float_for("HDR Cursor Brightness", true), 16.0);
    }

    #[test]
    fn hdr_text_follows_iterm2() {
        let text = find("HDR Text").expect("HDR Text is in the schema");
        assert_eq!((text.tab.as_str(), text.kind), ("Colors", Kind::Bool));
        assert!(text.light_dark);
        assert!(!text.macos_only);
        assert_eq!(text.label, "HDR text in focused pane");
        assert_eq!(text.default, Some(toml::Value::Boolean(false)));
        assert_eq!(text.default_light, Some(toml::Value::Boolean(false)));
        assert_eq!(text.default_dark, Some(toml::Value::Boolean(false)));
        assert!(
            text.help.starts_with("When enabled, and when the current display can use HDR (High Dynamic Range), text in the focused pane is drawn brighter than any white that normally appears in an application. Only applies over a dark background."),
            "{}",
            text.help
        );

        let bright = find("HDR Text Brightness").expect("HDR Text Brightness is in the schema");
        assert_eq!((bright.tab.as_str(), bright.kind), ("Colors", Kind::Float));
        assert!(bright.light_dark);
        assert!(!bright.macos_only);
        assert_eq!(bright.label, "HDR text brightness");
        assert_eq!(bright.default, Some(toml::Value::Float(3.0)));
        assert_eq!(bright.default_light, Some(toml::Value::Float(3.0)));
        assert_eq!(bright.default_dark, Some(toml::Value::Float(3.0)));
        assert_eq!((bright.min_f64(), bright.max_f64(), bright.step_f64()), (Some(1.5), Some(16.0), Some(0.5)));
        assert!(
            bright.help.starts_with("Brightness of HDR text, as a multiple of normal white. Dim colors get brighter by the same factor. The display shows at most what its HDR headroom allows."),
            "{}",
            bright.help
        );
        let p = crate::profile::Profile::default();
        assert!(!p.bool_for("HDR Text", false));
        assert!(!p.bool_for("HDR Text", true));
        assert_eq!(p.float_for("HDR Text Brightness", false), 3.0);
        assert_eq!(p.float_for("HDR Text Brightness", true), 3.0);
    }
}
