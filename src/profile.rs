//! A profile: iTerm2 keys mapped to values. A key with no value reads the schema default.

use std::collections::BTreeMap;

use toml::Value;

use crate::palette::{Rgb, rgb};
use crate::schema;

pub const GUID: &str = "Guid";
pub const NAME: &str = "Name";
/// The Windows stand-in for iTerm2's default Monaco 12.
pub const WINDOWS_FONT: &str = "Cascadia Mono 12";

/// Linux's default when it is installed (stock Ubuntu, Debian and Fedora have it).
pub const LINUX_FONT: &str = "DejaVu Sans Mono 12";

/// Linux's default as settled against the installed fonts (`settle_default_font`).
static LINUX_SETTLED: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The default font for `os`: iTerm2's own Monaco 12 on macOS (Menlo 12 when Monaco is missing),
/// an installed monospace on Linux, the Cascadia stand-in on Windows.
fn default_font_for(os: &str, monaco_present: bool) -> &'static str {
    match (os, monaco_present) {
        ("macOS", true) => "Monaco 12",
        ("macOS", false) => "Menlo 12",
        ("Linux", _) => LINUX_SETTLED.get().map_or(LINUX_FONT, String::as_str),
        _ => WINDOWS_FONT,
    }
}

/// The Linux default on this machine: DejaVu Sans Mono when installed, else the first installed
/// monospace family (the fontconfig font set the renderer reads), else DejaVu Sans Mono anyway.
pub fn linux_default(installed: &dyn Fn(&str) -> bool, monospaced: &[String]) -> String {
    let dejavu = parse_font(LINUX_FONT).family;
    if installed(&dejavu) {
        return LINUX_FONT.to_string();
    }
    let mut mono: Vec<&String> = monospaced.iter().collect();
    mono.sort();
    mono.first().map_or_else(|| LINUX_FONT.to_string(), |f| format!("{f} 12"))
}

/// Fixes Linux's default to a font that is installed, once the renderer can say which are; a
/// no-op elsewhere. A new profile then names the font it draws with.
pub fn settle_default_font(os: &str, installed: &dyn Fn(&str) -> bool, monospaced: &dyn Fn() -> Vec<String>) {
    if os == "Linux" && LINUX_SETTLED.get().is_none() {
        let _ = LINUX_SETTLED.set(linux_default(installed, &monospaced()));
    }
}

/// What a new profile's font is on this machine.
pub fn default_font() -> &'static str {
    // Asked on every frame; the file does not come and go while the app runs.
    static MONACO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    default_font_for(crate::platform::OS_NAME, *MONACO.get_or_init(|| std::path::Path::new("/System/Library/Fonts/Monaco.ttf").exists()))
}

/// Pixels per point at scale 1, the way this OS's own apps size type. macOS counts 72 points to
/// its logical inch, so a point is one pixel (iTerm2's Monaco 12 is 12 pixels). Windows and Linux
/// (GTK, Qt, fontconfig) count 96 pixels to the inch, so a point is 4/3 of a pixel (Windows
/// Terminal's Cascadia Mono 12 and Ptyxis's DejaVu Sans Mono 12 are 16 pixels).
pub const PX_PER_PT: f32 = if cfg!(target_os = "macos") { 1.0 } else { 4.0 / 3.0 };

/// The pixel size of terminal text of `pt` points at the window's `scale`, so a size matches the
/// same font and size in the OS's own terminal.
pub fn text_px(pt: f32, scale: f32) -> f32 {
    pt * PX_PER_PT * scale
}

/// The keys that hold a font as "<family> <size>".
pub const FONT_KEYS: [&str; 2] = ["Normal Font", "Non Ascii Font"];

/// A saved font value that names a default Termurion shipped on this OS (the Cascadia Mono it
/// once had on macOS and Linux, and Linux's DejaVu Sans Mono), with that font not installed: the
/// value with this OS's default family and the same size. None when the value stays (Windows
/// itself, any other family, the font installed, or already this OS's default). A DejaVu Sans
/// Mono on macOS was the person's own pick, so it stays and the missing-font banner names it.
pub fn migrated_font(os: &str, value: &str, installed: &dyn Fn(&str) -> bool, default: &str) -> Option<String> {
    if os == "Windows" {
        return None;
    }
    let f = parse_font(value);
    let home = parse_font(default).family;
    let mut shipped = vec![parse_font(WINDOWS_FONT).family];
    if os == "Linux" {
        shipped.push(parse_font(LINUX_FONT).family);
    }
    if !shipped.iter().any(|s| f.family.eq_ignore_ascii_case(s)) || f.family.eq_ignore_ascii_case(&home) || installed(&f.family) {
        return None;
    }
    Some(format!("{home} {}", f.size_pt))
}

/// `migrated_font` over the font keys of a value table; true when one changed.
pub fn migrate_font_table(table: &mut toml::Table, os: &str, installed: &dyn Fn(&str) -> bool, default: &str) -> bool {
    let mut changed = false;
    for key in FONT_KEYS {
        let new = table.get(key).and_then(|v| v.as_str()).and_then(|v| migrated_font(os, v, installed, default));
        if let Some(n) = new {
            table.insert(key.to_string(), Value::String(n));
            changed = true;
        }
    }
    changed
}

/// The fonts a banner may name: the ones that are missing, never the font Termurion ships as
/// this OS's default (that one falls back to a monospace face without a word).
pub fn banner_fonts(families: Vec<String>, default: &str, installed: &dyn Fn(&str) -> bool) -> Vec<String> {
    let shipped = parse_font(default).family;
    families.into_iter().filter(|f| !installed(f) && !f.eq_ignore_ascii_case(&shipped)).collect()
}

#[derive(Clone, Debug, Default)]
pub struct Profile {
    pub values: BTreeMap<String, Value>,
    /// Renewed by every write of a key the Profiles menu shows (Name, Tags, Shortcut) and by
    /// `from_values`, so the menu is rebuilt only when one moved (`profile_menu::MenuCache`).
    menu_stamp: u64,
}

/// Two profiles are equal when their values are; the stamp is bookkeeping.
impl PartialEq for Profile {
    fn eq(&self, other: &Profile) -> bool {
        self.values == other.values
    }
}

/// The source of `Profile::menu_stamp` values (each one is used once).
static MENU_STAMPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_menu_stamp() -> u64 {
    MENU_STAMPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The keys the Profiles menu shows.
fn shown_in_menu(key: &str) -> bool {
    matches!(key, NAME | TAGS_KEY | "Shortcut")
}

#[derive(Clone, Debug, PartialEq)]
pub struct FontSpec {
    pub family: String,
    pub size_pt: f32,
    pub features: FontFeatures,
}

/// The font features the Settings font menu sets, as iTerm2 keeps them in a font descriptor
/// (`OptionsButtonController`): the stylistic alternate sets that are on (the AAT type 35 "on"
/// selectors, 2 for set 1, 4 for set 2, and so on) and whether Contextual Alternates are turned off
/// (type 36, selector 1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FontFeatures {
    pub stylistic: Vec<u32>,
    pub calt_off: bool,
}

/// `kStylisticAlternativesType`, `kContextualAlternatesType` and `kContextualAlternatesOffSelector`.
const STYLISTIC_TYPE: i64 = 35;
const CALT_TYPE: i64 = 36;
const CALT_OFF: i64 = 1;
const TYPE_KEY: &str = "CTFeatureTypeIdentifier";
const SELECTOR_KEY: &str = "CTFeatureSelectorIdentifier";

impl FontFeatures {
    pub fn is_empty(&self) -> bool {
        self.stylistic.is_empty() && !self.calt_off
    }

    /// The suffix of iTerm2's stored font string: a space and the JSON of the descriptor's
    /// `featureSettings` (`NSFont+iTerm.m stringValue`); empty with no feature.
    pub fn suffix(&self) -> String {
        if self.is_empty() {
            return String::new();
        }
        let mut list: Vec<serde_json::Value> = Vec::new();
        for s in &self.stylistic {
            list.push(serde_json::json!({ SELECTOR_KEY: s, TYPE_KEY: STYLISTIC_TYPE }));
        }
        if self.calt_off {
            list.push(serde_json::json!({ SELECTOR_KEY: CALT_OFF, TYPE_KEY: CALT_TYPE }));
        }
        format!(" {}", serde_json::json!({ "featureSettings": list }))
    }

    /// Reads the JSON after a font's size. The "off" halves of the stylistic pairs and the baseline
    /// selector add nothing (`set(font:)` drops them), so only the "on" selectors are kept.
    fn from_json(text: &str) -> Option<FontFeatures> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        let list = v.get("featureSettings")?.as_array()?;
        let mut f = FontFeatures::default();
        for item in list {
            let (Some(t), Some(s)) = (item.get(TYPE_KEY).and_then(|v| v.as_i64()), item.get(SELECTOR_KEY).and_then(|v| v.as_i64())) else { continue };
            if t == STYLISTIC_TYPE && s >= 2 && s % 2 == 0 && !f.stylistic.contains(&(s as u32)) {
                f.stylistic.push(s as u32);
            } else if t == CALT_TYPE && s == CALT_OFF {
                f.calt_off = true;
            }
        }
        f.stylistic.sort_unstable();
        Some(f)
    }
}

/// Parses iTerm2's font form, "<family> <size>" and, when the font has features, " {json}" after
/// the size. A missing size reads as 12.
pub fn parse_font(s: &str) -> FontSpec {
    let s = s.trim();
    let (s, features) = match s.find(" {").map(|i| (i, FontFeatures::from_json(&s[i + 1..]))) {
        Some((i, Some(f))) => (s[..i].trim_end(), f),
        _ => (s, FontFeatures::default()),
    };
    match s.rsplit_once(' ') {
        Some((family, size)) if size.parse::<f32>().is_ok() => {
            FontSpec { family: family.trim().to_string(), size_pt: size.parse().unwrap(), features }
        }
        _ => FontSpec { family: s.to_string(), size_pt: 12.0, features },
    }
}

/// `value` ("<family> <size>") with its size grown by `delta` points (`NSFont+iTerm.m` `fontWithSize:`
/// takes the integer part of size plus delta). Kept between 4 and 128, the range `Profile::font`
/// draws, so no step is hidden (iTerm2 keeps 2 to 200).
pub fn grow_font_value(value: &str, delta: f32) -> String {
    let f = parse_font(value);
    // The size is first seen as drawn (4 to 128), as `Profile::font` reads it.
    let size = (f.size_pt.clamp(4.0, 128.0) + delta).trunc().clamp(4.0, 128.0);
    format!("{} {}{}", f.family, size as u32, f.features.suffix())
}

/// How many points `current` is bigger than `original` (what an Automatic Profile Switch keeps).
pub fn font_delta(current: &str, original: &str) -> f32 {
    parse_font(current).size_pt - parse_font(original).size_pt
}

pub fn color_value(c: Rgb) -> Value {
    let mut t = toml::Table::new();
    t.insert("r".into(), Value::Float(c.r as f64 / 255.0));
    t.insert("g".into(), Value::Float(c.g as f64 / 255.0));
    t.insert("b".into(), Value::Float(c.b as f64 / 255.0));
    t.insert("a".into(), Value::Float(1.0));
    Value::Table(t)
}

fn to_rgb(v: &Value) -> Option<Rgb> {
    let t = v.as_table()?;
    let c = |k: &str| t.get(k).and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)));
    let byte = |f: f64| (f.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(rgb(byte(c("r")?), byte(c("g")?), byte(c("b")?)))
}

/// The profile's tag list.
const TAGS_KEY: &str = "Tags";
const TRIGGERS_KEY: &str = "Triggers";

impl Profile {
    /// The values iTerm2 gives a new profile (its DefaultBookmark), with no Guid or name.
    /// `Profile::default()` is an empty profile: every key reads iTerm2's missing-key value,
    /// which is how an imported profile's absent keys behave.
    pub fn stock() -> Profile {
        let mut p = Profile::default();
        for s in schema::profile() {
            if let Some(v) = &s.seed {
                p.set(&s.key, v.clone());
            }
            if let Some(v) = &s.seed_light {
                p.set(&format!("{} (Light)", s.key), v.clone());
            }
            if let Some(v) = &s.seed_dark {
                p.set(&format!("{} (Dark)", s.key), v.clone());
            }
        }
        p
    }

    pub fn new(name: &str) -> Profile {
        let mut p = Profile::stock();
        p.set(GUID, Value::String(uuid::Uuid::new_v4().to_string().to_uppercase()));
        p.set(NAME, Value::String(name.to_string()));
        p.set("Normal Font", Value::String(default_font().into()));
        p.set("Non Ascii Font", Value::String(default_font().into()));
        p
    }

    /// The profile's own value, or the schema default.
    pub fn get(&self, key: &str) -> Option<Value> {
        self.values.get(key).cloned().or_else(|| schema::find(key).and_then(|s| s.default.clone()))
    }

    /// The TERM the profile reports. iTerm2 seeds "xterm-256color" into every profile it makes,
    /// so a profile with no stored type (one made before Termurion had the key) reads that, not the
    /// schema's "xterm" fallback.
    pub fn terminal_type(&self) -> String {
        match self.values.get("Terminal Type") {
            Some(v) => v.as_str().unwrap_or_default().to_string(),
            None => "xterm-256color".to_string(),
        }
    }

    /// A profile from a stored or imported table.
    /// A profile from a stored or imported table; its "Bindings" is cleaned (`bindings::clean`).
    pub fn from_values(mut values: BTreeMap<String, Value>) -> Profile {
        crate::dynamic_profiles::strip_internal(&mut values);
        if let Some(b) = values.remove(crate::bindings::KEY).and_then(crate::bindings::clean) {
            values.insert(crate::bindings::KEY.to_string(), b);
        }
        if let Some(t) = values.remove(TAGS_KEY)
            && let Some(t) = crate::profile_list::clean_tags(t) {
                values.insert(TAGS_KEY.to_string(), t);
            }
        if let Some(t) = values.remove(TRIGGERS_KEY) {
            values.insert(TRIGGERS_KEY.to_string(), crate::triggers::clean(&t));
        }
        Profile { values, menu_stamp: next_menu_stamp() }
    }

    /// The one write: the Settings window, the API, an arrangement's session copy and the
    /// escape codes all land here. "Bindings" is cleaned once, so every reader sees at most
    /// `bindings::MAX_TABLE` bindable entries, and "Tags" the same way (`profile_list::clean_tags`).
    pub fn set(&mut self, key: &str, value: Value) {
        if shown_in_menu(key) {
            self.menu_stamp = next_menu_stamp();
        }
        if key == crate::bindings::KEY {
            match crate::bindings::clean(value) {
                Some(b) => self.values.insert(key.to_string(), b),
                None => self.values.remove(key),
            };
            return;
        }
        if key == TRIGGERS_KEY {
            self.values.insert(key.to_string(), crate::triggers::clean(&value));
            return;
        }
        if key == TAGS_KEY {
            match crate::profile_list::clean_tags(value) {
                Some(t) => self.values.insert(key.to_string(), t),
                None => self.values.remove(key),
            };
            return;
        }
        self.values.insert(key.to_string(), value);
    }

    /// Removes a key's own value (the schema default reads again).
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        if shown_in_menu(key) {
            self.menu_stamp = next_menu_stamp();
        }
        self.values.remove(key)
    }

    /// Changes whenever a value the Profiles menu shows was written.
    pub fn menu_stamp(&self) -> u64 {
        self.menu_stamp
    }

    pub fn bool(&self, key: &str) -> bool {
        self.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
    }

    pub fn int(&self, key: &str) -> i64 {
        self.get(key).and_then(|v| v.as_integer().or_else(|| v.as_float().map(|f| f as i64))).unwrap_or(0)
    }

    pub fn float(&self, key: &str) -> f64 {
        self.get(key).and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64))).unwrap_or(0.0)
    }

    pub fn string(&self, key: &str) -> String {
        self.get(key).and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
    }

    /// `string` borrowed: the profile's own text or the schema default's, no copy (a font table
    /// can be 256 KiB, and a frame reads it for every pane).
    pub fn str_ref(&self, key: &str) -> &str {
        let own = self.values.get(key);
        let stock = || schema::find(key).and_then(|s| s.default.as_ref());
        own.or_else(stock).and_then(|v| v.as_str()).unwrap_or("")
    }

    pub fn color(&self, key: &str) -> Rgb {
        self.get(key).as_ref().and_then(to_rgb).unwrap_or(rgb(0, 0, 0))
    }

    /// A color that may have Light and Dark variants ("<key> (Dark)").
    pub fn color_for(&self, key: &str, dark: bool) -> Rgb {
        if self.bool("Use Separate Colors for Light and Dark Mode") {
            let variant = format!("{key} ({})", if dark { "Dark" } else { "Light" });
            let stock = schema::find(key).and_then(|s| if dark { s.default_dark.as_ref() } else { s.default_light.as_ref() });
            if let Some(c) = self.values.get(&variant).or(stock).and_then(to_rgb) {
                return c;
            }
        }
        self.color(key)
    }

    /// A color's alpha (the badge color keeps one), with Light and Dark variants like
    /// `color_for`; 1 when the color has none.
    pub fn alpha_for(&self, key: &str, dark: bool) -> f32 {
        let a = |v: &Value| v.as_table().and_then(|t| t.get("a").or_else(|| t.get("Alpha Component"))).and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)));
        if self.bool("Use Separate Colors for Light and Dark Mode") {
            let variant = format!("{key} ({})", if dark { "Dark" } else { "Light" });
            let stock = schema::find(key).and_then(|s| if dark { s.default_dark.as_ref() } else { s.default_light.as_ref() });
            if let Some(v) = self.values.get(&variant).or(stock).and_then(a) {
                return v as f32;
            }
        }
        self.get(key).as_ref().and_then(a).map_or(1.0, |v| v as f32)
    }

    /// A font, with its size kept between 4 and 128 points.
    pub fn font(&self, key: &str) -> FontSpec {
        let mut f = parse_font(&self.string(key));
        f.size_pt = f.size_pt.clamp(4.0, 128.0);
        f
    }

    /// A bool that may have Light and Dark variants, read like `color_for`.
    pub fn bool_for(&self, key: &str, dark: bool) -> bool {
        if self.bool("Use Separate Colors for Light and Dark Mode") {
            let variant = format!("{key} ({})", if dark { "Dark" } else { "Light" });
            let stock = schema::find(key).and_then(|s| if dark { s.default_dark.as_ref() } else { s.default_light.as_ref() });
            if let Some(b) = self.values.get(&variant).or(stock).and_then(|v| v.as_bool()) {
                return b;
            }
        }
        self.bool(key)
    }

    /// A number that may have Light and Dark variants, read like `bool_for`.
    pub fn float_for(&self, key: &str, dark: bool) -> f64 {
        if self.bool("Use Separate Colors for Light and Dark Mode") {
            let variant = format!("{key} ({})", if dark { "Dark" } else { "Light" });
            let stock = schema::find(key).and_then(|s| if dark { s.default_dark.as_ref() } else { s.default_light.as_ref() });
            if let Some(f) = self.values.get(&variant).or(stock).and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64))) {
                return f;
            }
        }
        self.float(key)
    }

    /// The tab's color (Use Tab Color and Tab Color, for the mode); None without one.
    pub fn tab_color(&self, dark: bool) -> Option<Rgb> {
        if !self.bool_for("Use Tab Color", dark) {
            return None;
        }
        let variant = format!("Tab Color ({})", if dark { "Dark" } else { "Light" });
        let separate = self.bool("Use Separate Colors for Light and Dark Mode");
        separate.then(|| self.values.get(&variant)).flatten().or_else(|| self.values.get("Tab Color")).and_then(to_rgb)
    }

    /// Gives this profile a new Guid.
    pub fn renew_guid(&mut self) {
        self.set(GUID, Value::String(uuid::Uuid::new_v4().to_string().to_uppercase()));
    }

    pub fn guid(&self) -> String {
        self.string(GUID)
    }

    pub fn name(&self) -> String {
        self.string(NAME)
    }
}

/// Whether the profile's command type is SSH (`Custom Command` "SSH").
pub fn is_ssh(p: &Profile) -> bool {
    p.string("Custom Command") == "SSH"
}

/// Whether an SSH profile runs through Termurion's `it2ssh` (`AB:893-926`): SSH with a non-blank
/// Command, SSH Integration on, and `it2ssh` usable.
pub fn ssh_integrated(p: &Profile, it2ssh: Option<&std::path::Path>) -> bool {
    is_ssh(p) && !p.string("Command").trim().is_empty() && crate::ssh_config::from_profile(p).ssh_integration && it2ssh.is_some()
}

/// The remote folder an SSH profile's session starts in: the custom Working Directory, only
/// when it is a POSIX path (starts with `/` or `~`); a Windows path cannot name a remote
/// folder (iTerm2 sends the local `PWD`, `PS:20129-20132`).
pub fn ssh_initial_directory(p: &Profile) -> Option<String> {
    if p.string("Custom Directory") != "Yes" {
        return None;
    }
    let wanted = p.string("Working Directory");
    let wanted = wanted.trim();
    wanted.starts_with(['/', '~']).then(|| wanted.to_string())
}

/// The command line a profile starts. "Login Shell" means the Windows default shell. SSH runs
/// `ssh <Command>`, or `it2ssh.exe <Command>` with SSH Integration (`AB:862-926`); the joined
/// text is trimmed, and a blank Command runs the shell.
pub fn command_line(p: &Profile, default_shell: &str, it2ssh: Option<&std::path::Path>) -> String {
    match p.string("Custom Command").as_str() {
        "Yes" | "Custom Shell" if !p.string("Command").trim().is_empty() => p.string("Command"),
        "SSH" if !p.string("Command").trim().is_empty() => {
            let integrated = ssh_integrated(p, it2ssh);
            let program = match it2ssh.filter(|_| integrated) {
                // Windows runs the line itself, with no login shell.
                Some(exe) if crate::platform::IS_WINDOWS => format!("\"{}\"", exe.display()),
                Some(exe) => program_word_for_login_shell(&exe.display().to_string()),
                None => "ssh".to_string(),
            };
            let no_si = if integrated && !p.bool("Load Shell Integration Automatically") {
                "--no-shell-integration "
            } else {
                ""
            };
            format!("{program} {no_si}{}", p.string("Command")).trim().to_string()
        }
        _ => default_shell.to_string(),
    }
}

/// `path` as the program word of a line the login shell runs with `-c`: bare when nothing in it
/// needs quoting, as nushell and xonsh take a quoted first word as a value, not a program
/// (iTerm2 6ced1cb28). Otherwise single-quoted.
pub fn program_word_for_login_shell(path: &str) -> String {
    let plain = !path.is_empty() && path.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+".contains(&b));
    if plain { path.to_string() } else { crate::codecierge::sh_quote(path) }
}

/// Whether the profile's custom Command goes through the login shell ("Run Command In Login Shell").
pub fn login_wrapped(p: &Profile) -> bool {
    p.string("Custom Command") == "Yes" && p.bool("Run Command In Login Shell") && !p.string("Command").trim().is_empty()
}

/// `command` (`command_line`'s, answers already in) wrapped when `login_wrapped` says so, and an
/// SSH profile's `it2ssh` always (`AB:933-961`: dotfiles run first, so ssh sees the person's
/// environment, an `SSH_AUTH_SOCK` for one). `it2ssh` is what `command_line` was given. The wrap
/// comes last, as iTerm2's does, so nothing substituted lands inside the quoting.
pub fn in_login_shell(p: &Profile, command: String, default_shell: &str, it2ssh: Option<&std::path::Path>) -> String {
    if login_wrapped(p) || ssh_integrated(p, it2ssh) { crate::platform::pty::in_login_shell(default_shell, &command) } else { command }
}

/// The directory a session starts in, and a warning when the profile's directory is
/// unusable. Home is the person's home folder; "~" expands to it. A directory that does not exist
/// (an imported macOS path, for example) falls back to home, as iTerm2 does.
pub fn start_dir(p: &Profile) -> (std::path::PathBuf, Option<String>) {
    start_dir_with(p, None)
}

/// A reported directory as a local path: on Windows "/C:/Users/rob" (OSC 7 URL form) or
/// "C:\Users\rob", on Unix an absolute path. None for a path from another OS (a remote one).
pub fn local_path(reported: &str) -> Option<std::path::PathBuf> {
    crate::platform::paths::local_path(reported)
}

/// A saved folder as the Windows path a shell starts in: `local_path`'s, or "~" or a path
/// under it in the home folder (iTerm2 standardizes the path, expanding the tilde, before it
/// checks it, `iTermSessionFactory.m:346-354`). None for any other path ("~user", WSL, MSYS,
/// relative).
pub fn local_folder(saved: &str) -> Option<std::path::PathBuf> {
    let Some(rest) = saved.strip_prefix('~') else { return local_path(saved) };
    if !rest.is_empty() && !rest.starts_with(['/', '\\']) {
        return None;
    }
    let rest = rest.trim_start_matches(['/', '\\']);
    Some(if rest.is_empty() { home() } else { home().join(rest.replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR)) })
}

/// The home folder a session starts in (the temp folder when none is known).
pub fn home() -> std::path::PathBuf {
    crate::platform::paths::home_dir().unwrap_or_else(std::env::temp_dir)
}

/// `start_dir`, with the directory of the session a new one comes from ("Reuse previous
/// session's directory"). A missing or unusable directory falls back to home.
pub fn start_dir_with(p: &Profile, previous: Option<&std::path::Path>) -> (std::path::PathBuf, Option<String>) {
    start_dir_probing(p, previous, &|d| crate::localfs::is_local_dir(d))
}

/// `start_dir_with`, with the local folder check given (tests record what it is asked). A
/// tab's directory (`start_dir::resolve`), without interpolation: the app expands for a session.
pub fn start_dir_probing(p: &Profile, previous: Option<&std::path::Path>, is_dir: &dyn Fn(&std::path::Path) -> bool) -> (std::path::PathBuf, Option<String>) {
    crate::start_dir::resolve(&crate::start_dir::mode(p, crate::start_dir::Object::Tab), previous, &home(), &|t| t.to_string(), is_dir)
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    /// Task 5 fix r2 item 4: a profile built from outside values never carries the loader's marks.
    #[test]
    fn from_values_drops_the_dynamic_marks() {
        let mut v = BTreeMap::new();
        v.insert("Name".to_string(), Value::String("N".into()));
        for key in crate::dynamic_profiles::INTERNAL_KEYS {
            v.insert(key.to_string(), Value::Boolean(true));
        }
        let p = Profile::from_values(v);
        assert_eq!(p.values.keys().cloned().collect::<Vec<_>>(), ["Name"]);
    }

    use super::*;
    use crate::palette::rgb;

    /// `NSFont+iTerm.m:32-47` with Termurion's drawn range (pre-flight P2: 4 to 128, not 2 to 200).
    #[test]
    fn grown_fonts_follow_iterm2() {
        assert_eq!(grow_font_value("Consolas 12", 1.0), "Consolas 13");
        assert_eq!(grow_font_value("Consolas 12.5", 1.0), "Consolas 13");
        assert_eq!(grow_font_value("Consolas 12.5", -1.0), "Consolas 11");
        assert_eq!(grow_font_value("Cascadia Mono 12", 2.0), "Cascadia Mono 14");
        assert_eq!(grow_font_value("Consolas 4", -1.0), "Consolas 4");
        assert_eq!(grow_font_value("Consolas 128", 1.0), "Consolas 128");
        // A stored size outside the drawn range is first seen as drawn, so a step always acts.
        assert_eq!(grow_font_value("Consolas 2", 1.0), "Consolas 5");
        assert_eq!(grow_font_value("Consolas 200", -1.0), "Consolas 127");
        assert_eq!(font_delta("Consolas 14", "Consolas 12"), 2.0);
        assert_eq!(font_delta("Consolas 10", "Consolas 12.5"), -2.5);
    }

    #[test]
    fn run_command_in_login_shell_wraps_custom_command() {
        let mut p = Profile::default();
        p.set("Custom Command", toml::Value::String("Yes".into()));
        p.set("Command", toml::Value::String("echo 'a b'".into()));
        let shell = "/bin/zsh -l";
        assert_eq!(in_login_shell(&p, "echo 'a b'".into(), shell, None), "echo 'a b'", "off by default");
        p.set("Run Command In Login Shell", toml::Value::Boolean(true));
        assert!(login_wrapped(&p));
        let got = in_login_shell(&p, "echo 'a b'".into(), shell, None);
        if crate::platform::IS_WINDOWS {
            assert_eq!(got, "echo 'a b'");
        } else {
            assert_eq!(crate::posix_words::split(&got).unwrap(), ["/bin/zsh", "-l", "-i", "-c", "echo 'a b'"]);
            // tcsh takes -l only on its own.
            let got = in_login_shell(&p, "ls".into(), "/bin/tcsh -l", None);
            assert_eq!(crate::posix_words::split(&got).unwrap(), ["/bin/tcsh", "-i", "-c", "ls", "--termurion-login-argv0"]);
        }
        p.set("Custom Command", toml::Value::String("Custom Shell".into()));
        assert!(!login_wrapped(&p), "only a custom command");
        assert_eq!(in_login_shell(&p, "x".into(), shell, None), "x");
    }

    #[test]
    fn an_ssh_profiles_it2ssh_runs_in_the_login_shell() {
        let mut p = Profile::default();
        p.set("Custom Command", toml::Value::String("SSH".into()));
        p.set("Command", toml::Value::String("user@host".into()));
        let exe = std::path::Path::new("/opt/t/it2ssh");
        let shell = "/bin/zsh -l";
        let line = command_line(&p, shell, Some(exe));
        assert!(line.ends_with(" user@host"), "{line}");
        let got = in_login_shell(&p, line.clone(), shell, Some(exe));
        if crate::platform::IS_WINDOWS {
            assert_eq!(got, line);
        } else {
            assert_eq!(crate::posix_words::split(&got).unwrap(), ["/bin/zsh", "-l", "-i", "-c", line.as_str()]);
        }
        // Plain ssh (no it2ssh to run) is not wrapped, as iTerm2's `ssh <command>`.
        let plain = command_line(&p, shell, None);
        assert_eq!(in_login_shell(&p, plain.clone(), shell, None), plain);
    }

    /// An SSH profile's command line for the it2ssh at `exe`.
    fn it2ssh_line(exe: &str) -> String {
        let mut p = Profile::default();
        p.set("Custom Command", toml::Value::String("SSH".into()));
        p.set("Command", toml::Value::String("user@host".into()));
        p.set("Load Shell Integration Automatically", toml::Value::Boolean(true));
        command_line(&p, "/bin/zsh -l", Some(std::path::Path::new(exe)))
    }

    /// nushell and xonsh take a quoted string at the start of a line as a value (iTerm2 6ced1cb28).
    #[test]
    fn it2ssh_path_is_bare_when_plain() {
        let exe = "/Applications/Termurion.app/Contents/Resources/utilities/it2ssh";
        assert_eq!(program_word_for_login_shell(exe), exe);
        assert_eq!(program_word_for_login_shell("/a.b/c_d-e+f/it2ssh"), "/a.b/c_d-e+f/it2ssh");
        if !crate::platform::IS_WINDOWS {
            assert_eq!(it2ssh_line(exe), format!("{exe} user@host"));
            let got = crate::platform::pty::in_login_shell("/bin/zsh -l", &it2ssh_line(exe));
            assert_eq!(crate::posix_words::split(&got).unwrap().last(), Some(&format!("{exe} user@host")));
        }
    }

    #[test]
    fn it2ssh_path_is_quoted_when_it_has_a_space() {
        assert_eq!(program_word_for_login_shell("/Apps/Termurion 2.app/it2ssh"), "'/Apps/Termurion 2.app/it2ssh'");
        assert_eq!(program_word_for_login_shell("/o'k/it2ssh"), "'/o'\\''k/it2ssh'");
        assert_eq!(program_word_for_login_shell(""), "''");
        if !crate::platform::IS_WINDOWS {
            let line = it2ssh_line("/o t/it2ssh");
            assert_eq!(line, "'/o t/it2ssh' user@host");
            assert_eq!(crate::posix_words::split(&line).unwrap(), ["/o t/it2ssh", "user@host"]);
        }
    }

    #[test]
    fn windows_it2ssh_path_keeps_its_quotes() {
        if crate::platform::IS_WINDOWS {
            assert_eq!(it2ssh_line(r"C:\T\it2ssh.exe"), r#""C:\T\it2ssh.exe" user@host"#);
            assert_eq!(it2ssh_line(r"C:\Program Files\T\it2ssh.exe"), r#""C:\Program Files\T\it2ssh.exe" user@host"#);
        }
    }

    #[test]
    fn recycle_uses_the_previous_directory() {
        let mut p = Profile::default();
        p.set("Custom Directory", toml::Value::String("Recycle".into()));
        let _td = TempDir::new("t");
        let dir = _td.to_path_buf();
        assert_eq!(start_dir_with(&p, Some(&dir)).0, dir);
    }

    #[test]
    fn recycle_falls_back_home() {
        let mut p = Profile::default();
        p.set("Custom Directory", toml::Value::String("Recycle".into()));
        let home = start_dir(&Profile::default()).0;
        assert_eq!(start_dir_with(&p, None).0, home);
        assert_eq!(start_dir_with(&p, Some(std::path::Path::new("Z:\\no\\such\\dir"))).0, home);
    }

    #[test]
    fn url_paths_become_windows_paths() {
        if crate::platform::IS_WINDOWS {
            assert_eq!(local_path("/C:/Users/rob"), Some(std::path::PathBuf::from("C:\\Users\\rob")));
            assert_eq!(local_path("C:\\Users\\rob"), Some(std::path::PathBuf::from("C:\\Users\\rob")));
            assert_eq!(local_path("/home/rob"), None);
            assert_eq!(local_folder("/D:/x"), Some(std::path::PathBuf::from("D:\\x")));
            assert_eq!(local_folder("~/www/a"), Some(home().join("www\\a")));
            assert_eq!(local_folder("~\\www"), Some(home().join("www")));
            assert_eq!(local_folder("~"), Some(home()));
            assert_eq!(local_folder("~rob/www"), None);
            assert_eq!(local_folder("/home/rob"), None);
            assert_eq!(local_folder("src"), None);
        } else {
            assert_eq!(local_path("/home/rob"), Some(std::path::PathBuf::from("/home/rob")));
            assert_eq!(local_path("C:\\Users\\rob"), None);
            assert_eq!(local_folder("/srv/x"), Some(std::path::PathBuf::from("/srv/x")));
            assert_eq!(local_folder("~/www/a"), Some(home().join("www/a")));
            assert_eq!(local_folder("~"), Some(home()));
            assert_eq!(local_folder("~rob/www"), None);
            assert_eq!(local_folder("src"), None);
            assert_eq!(local_folder("D:\\x"), None);
        }
    }

    #[test]
    fn unset_keys_read_the_schema_default() {
        let p = Profile::default();
        assert_eq!(p.int("Columns"), 80);
        assert_eq!(p.int("Rows"), 25);
        assert!(p.bool("Use Bright Bold"));
        assert_eq!(p.int("Cursor Type"), 2);
    }

    #[test]
    fn set_values_win() {
        let mut p = Profile::default();
        p.set("Columns", toml::Value::Integer(120));
        assert_eq!(p.int("Columns"), 120);
    }

    #[test]
    fn colors_round_trip() {
        let mut p = Profile::default();
        p.set("Ansi 1 Color", color_value(rgb(0x12, 0x34, 0x56)));
        assert_eq!(p.color("Ansi 1 Color"), rgb(0x12, 0x34, 0x56));
    }

    #[test]
    fn light_and_dark_colors() {
        let mut p = Profile::stock();
        p.set("Foreground Color", color_value(rgb(1, 1, 1)));
        p.set("Foreground Color (Dark)", color_value(rgb(9, 9, 9)));
        // iTerm2's stock profile keeps separate Light and Dark colors, so switch that off first.
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(false));
        assert_eq!(p.color_for("Foreground Color", true), rgb(1, 1, 1));
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(true));
        assert_eq!(p.color_for("Foreground Color", true), rgb(9, 9, 9));
        // With separate colors on, an unset variant reads iTerm2's stock Light value, not the plain key.
        assert_eq!(p.color_for("Foreground Color", false), rgb(16, 16, 16));
    }

    #[test]
    fn float_for_reads_the_variant() {
        let mut p = Profile::stock();
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(true));
        p.set("Cursor Boost (Dark)", toml::Value::Float(0.4));
        p.set("Cursor Boost (Light)", toml::Value::Float(0.1));
        assert_eq!(p.float_for("Cursor Boost", true), 0.4);
        assert_eq!(p.float_for("Cursor Boost", false), 0.1);
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(false));
        p.set("Cursor Boost", toml::Value::Float(0.3));
        assert_eq!(p.float_for("Cursor Boost", true), 0.3);
        assert_eq!(p.float_for("Cursor Boost", false), 0.3);
    }

    #[test]
    fn minimum_contrast_reads_the_dark_variant() {
        let mut p = Profile::stock();
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(true));
        p.set("Minimum Contrast (Dark)", toml::Value::Float(0.6));
        p.set("Minimum Contrast (Light)", toml::Value::Float(0.2));
        assert_eq!(p.float_for("Minimum Contrast", true), 0.6);
        assert_eq!(p.float_for("Minimum Contrast", false), 0.2);
    }

    #[test]
    fn ssh_command_line_follows_iterm2() {
        let u = std::path::Path::new(crate::platform::w(r"C:\T\utilities\it2ssh.exe"));
        let s = |v: &str| toml::Value::String(v.into());
        let mut p = Profile::default();
        p.set("Custom Command", s("SSH"));
        p.set("Command", s("user@host -p 2222"));
        assert!(is_ssh(&p));
        // Windows quotes the path; a login shell gets a plain one bare.
        let exe = crate::platform::by_os("\"C:\\T\\utilities\\it2ssh.exe\"", "/c/T/utilities/it2ssh.exe");
        // "Load Shell Integration Automatically" defaults to false: SSH profile passes --no-shell-integration.
        assert_eq!(command_line(&p, "pwsh.exe", Some(u)), format!("{exe} --no-shell-integration user@host -p 2222"));
        p.set("Load Shell Integration Automatically", toml::Value::Boolean(true));
        assert_eq!(command_line(&p, "pwsh.exe", Some(u)), format!("{exe} user@host -p 2222"));
        assert!(ssh_integrated(&p, Some(u)));
        assert!(!ssh_integrated(&p, None));
        assert_eq!(command_line(&p, "pwsh.exe", None), "ssh user@host -p 2222");
        let mut off = toml::Table::new();
        off.insert("sshIntegration".into(), toml::Value::Boolean(false));
        let mut q = p.clone();
        q.set("SSH", toml::Value::Table(off));
        assert_eq!(command_line(&q, "pwsh.exe", Some(u)), "ssh user@host -p 2222");
        assert!(!ssh_integrated(&q, Some(u)));
        p.set("Command", s("  host \n"));
        assert_eq!(command_line(&p, "pwsh.exe", None), "ssh   host", "the joined string is trimmed, as iTerm2 trims");
        p.set("Command", s("   "));
        assert_eq!(command_line(&p, "pwsh.exe", Some(u)), "pwsh.exe");
        assert!(!ssh_integrated(&p, Some(u)), "a blank Command runs the shell");
        p.set("Custom Command", s("Yes"));
        p.set("Command", s("x"));
        assert!(!is_ssh(&p));
        assert_eq!(command_line(&p, "pwsh.exe", Some(u)), "x");
        p.set("Custom Command", s("No"));
        assert_eq!(command_line(&p, "pwsh.exe", Some(u)), "pwsh.exe");
    }

    /// The font menu's features are stored as iTerm2 stores them: JSON after the size
    /// (`NSFont+iTerm.m stringValue`), read back by `fontValueWithLigaturesEnabled:`.
    #[test]
    fn font_features_are_iterm2s_stored_form() {
        let f = FontFeatures { stylistic: vec![2, 6], calt_off: true };
        let stored = format!("Cascadia Code 13{}", f.suffix());
        assert_eq!(
            stored,
            r#"Cascadia Code 13 {"featureSettings":[{"CTFeatureSelectorIdentifier":2,"CTFeatureTypeIdentifier":35},{"CTFeatureSelectorIdentifier":6,"CTFeatureTypeIdentifier":35},{"CTFeatureSelectorIdentifier":1,"CTFeatureTypeIdentifier":36}]}"#
        );
        let back = parse_font(&stored);
        assert_eq!((back.family.as_str(), back.size_pt, &back.features), ("Cascadia Code", 13.0, &f));
        assert_eq!(FontFeatures::default().suffix(), "");
        // The off halves and the baseline selector are what the picker drops; a file from iTerm2 may hold them.
        let theirs = r#"Monaco 12 {"featureSettings":[{"CTFeatureTypeIdentifier":35,"CTFeatureSelectorIdentifier":0},{"CTFeatureTypeIdentifier":35,"CTFeatureSelectorIdentifier":3},{"CTFeatureTypeIdentifier":35,"CTFeatureSelectorIdentifier":4}]}"#;
        assert_eq!(parse_font(theirs).features, FontFeatures { stylistic: vec![4], calt_off: false });
        assert_eq!(parse_font("Monaco 12 {not json").family, "Monaco 12 {not json", "text that is not the JSON stays in the name");
        assert_eq!(grow_font_value(&stored, 1.0), format!("Cascadia Code 14{}", f.suffix()), "a size change keeps the features");
    }

    #[test]
    fn ssh_initial_directory_follows_windows() {
        let s = |v: &str| toml::Value::String(v.into());
        let mut p = Profile::default();
        p.set("Custom Directory", s("Yes"));
        p.set("Working Directory", s("/srv/app"));
        assert_eq!(ssh_initial_directory(&p).as_deref(), Some("/srv/app"));
        p.set("Working Directory", s("~/proj"));
        assert_eq!(ssh_initial_directory(&p).as_deref(), Some("~/proj"));
        p.set("Working Directory", s("C:\\work"));
        assert_eq!(ssh_initial_directory(&p), None, "a Windows path cannot name a remote folder");
        p.set("Working Directory", s("/srv/app"));
        p.set("Custom Directory", s("No"));
        assert_eq!(ssh_initial_directory(&p), None);
        p.set("Custom Directory", s("Recycle"));
        assert_eq!(ssh_initial_directory(&p), None);
    }

    #[test]
    fn command_line_follows_custom_command() {
        let mut p = Profile::default();
        assert_eq!(command_line(&p, "pwsh.exe", None), "pwsh.exe");
        p.set("Custom Command", toml::Value::String("Yes".into()));
        p.set("Command", toml::Value::String("wsl.exe -d Ubuntu".into()));
        assert_eq!(command_line(&p, "pwsh.exe", None), "wsl.exe -d Ubuntu");
    }

    #[test]
    fn start_dir_follows_custom_directory() {
        let mut p = Profile::default();
        p.set("Custom Directory", toml::Value::String("Yes".into()));
        let _td = TempDir::new("t");
        let dir = _td.to_path_buf();
        p.set("Working Directory", toml::Value::String(dir.to_string_lossy().into_owned()));
        assert_eq!(start_dir(&p), (dir, None));
    }

    #[test]
    fn a_missing_key_reads_iterm2s_fallback_not_the_new_profile_seed() {
        // iTerm2 reads NO for a missing "Use Separate Colors" key, though new profiles start with YES.
        assert!(!Profile::default().bool("Use Separate Colors for Light and Dark Mode"));
        assert!(Profile::stock().bool("Use Separate Colors for Light and Dark Mode"));
        assert!(Profile::new("x").bool("Use Separate Colors for Light and Dark Mode"));
    }

    #[test]
    fn stock_dark_colors_come_from_the_schema() {
        // iTerm2's stock profile keeps separate colors; its Dark background is 0.081 0.099 0.121.
        let p = Profile::stock();
        assert_eq!(p.color_for("Background Color", true), rgb(21, 25, 31));
        assert_eq!(p.color_for("Background Color", false), rgb(250, 250, 250));
    }

    #[test]
    fn fonts_parse_family_and_size() {
        assert_eq!(parse_font("MesloLGS NF 13"), FontSpec { family: "MesloLGS NF".into(), size_pt: 13.0, features: Default::default() });
        assert_eq!(parse_font("Cascadia Mono 12.5"), FontSpec { family: "Cascadia Mono".into(), size_pt: 12.5, features: Default::default() });
        assert_eq!(parse_font("Consolas"), FontSpec { family: "Consolas".into(), size_pt: 12.0, features: Default::default() });
    }

    #[test]
    fn font_sizes_stay_in_a_usable_range() {
        // A half-typed size ("Cascadia Mono 1") must not shrink the font to nothing.
        let mut p = Profile::default();
        p.set("Normal Font", toml::Value::String("Cascadia Mono 1".into()));
        assert_eq!(p.font("Normal Font").size_pt, 4.0);
        p.set("Normal Font", toml::Value::String("Cascadia Mono 999".into()));
        assert_eq!(p.font("Normal Font").size_pt, 128.0);
    }

    #[test]
    fn start_dir_is_home_by_default_and_expands_tilde() {
        let home = crate::platform::paths::home_dir().unwrap();
        let mut p = Profile::default();
        assert_eq!(start_dir(&p), (home.clone(), None));
        p.set("Custom Directory", toml::Value::String("Yes".into()));
        p.set("Working Directory", toml::Value::String("~".into()));
        assert_eq!(start_dir(&p), (home.clone(), None));
    }

    #[test]
    fn a_missing_start_dir_falls_back_to_home_with_a_warning() {
        let home = crate::platform::paths::home_dir().unwrap();
        let mut p = Profile::default();
        p.set("Custom Directory", toml::Value::String("Yes".into()));
        p.set("Working Directory", toml::Value::String("/Users/rupert/src".into()));
        let (dir, warning) = start_dir(&p);
        assert_eq!(dir, home);
        assert!(warning.unwrap().contains("/Users/rupert/src"));
    }

    #[test]
    fn bools_with_light_and_dark_variants() {
        let mut p = Profile::stock();
        p.set("Brighten Bold Text (Dark)", toml::Value::Boolean(false));
        assert!(!p.bool_for("Brighten Bold Text", true));
        assert!(!crate::palette::Palette::from_profile(&p, true).bright_bold);
    }

    #[test]
    fn profile_tab_colors_follow_the_mode() {
        assert_eq!(Profile::stock().tab_color(false), None, "off in the stock profile");
        let mut p = Profile::default();
        assert_eq!(p.tab_color(false), None, "off by default");
        p.set("Use Tab Color", toml::Value::Boolean(true));
        assert_eq!(p.tab_color(false), None, "on, but no color picked");
        p.set("Tab Color", color_value(rgb(10, 20, 30)));
        assert_eq!(p.tab_color(false), Some(rgb(10, 20, 30)));
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(true));
        p.set("Use Tab Color (Dark)", toml::Value::Boolean(true));
        p.set("Tab Color (Dark)", color_value(rgb(1, 2, 3)));
        assert_eq!(p.tab_color(true), Some(rgb(1, 2, 3)));
        p.set("Use Tab Color (Light)", toml::Value::Boolean(false));
        assert_eq!(p.tab_color(false), None, "light mode has it off");
    }

    #[test]
    fn new_profiles_get_an_id_and_windows_fonts() {
        let a = Profile::new("A");
        let b = Profile::new("B");
        assert_ne!(a.guid(), b.guid());
        assert_eq!(a.name(), "A");
        assert_eq!(a.font("Normal Font").family, parse_font(default_font()).family);
    }

    #[test]
    fn the_default_font_is_per_os() {
        assert_eq!(default_font_for("Windows", true), "Cascadia Mono 12");
        assert_eq!(default_font_for("Linux", true), LINUX_SETTLED.get().map_or(LINUX_FONT, String::as_str));
        assert_eq!(default_font_for("macOS", true), "Monaco 12");
        assert_eq!(default_font_for("macOS", false), "Menlo 12");
    }

    /// Linux settles on an installed font: DejaVu Sans Mono, else the first installed monospace.
    #[test]
    fn the_linux_default_is_an_installed_font() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(linux_default(&|f| f == "DejaVu Sans Mono", &names(&["Liberation Mono"])), "DejaVu Sans Mono 12");
        assert_eq!(linux_default(&|_| false, &names(&["Ubuntu Mono", "Liberation Mono"])), "Liberation Mono 12");
        assert_eq!(linux_default(&|_| false, &[]), "DejaVu Sans Mono 12", "nothing to choose: the name stays");
    }

    #[test]
    fn stock_terminal_type_is_xterm_256color() {
        assert_eq!(Profile::stock().string("Terminal Type"), "xterm-256color");
    }

    /// Profiles made before the key existed have none stored: they keep reporting
    /// xterm-256color (iTerm2's seeded value), and a stored value, even "xterm", wins.
    #[test]
    fn a_profile_without_a_terminal_type_reports_xterm_256color() {
        let mut p = Profile::stock();
        p.values.remove("Terminal Type");
        assert_eq!(p.terminal_type(), "xterm-256color");
        // The editor reads `get`, which must say the same thing as the TERM that is reported.
        assert_eq!(p.get("Terminal Type"), Some(Value::String("xterm-256color".into())));
        p.set("Terminal Type", Value::String("xterm".into()));
        assert_eq!(p.terminal_type(), "xterm");
        p.set("Terminal Type", Value::String(String::new()));
        assert_eq!(p.terminal_type(), "", "a stored empty type is reported as it is");
    }
}
