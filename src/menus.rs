//! iTerm2's menus, from schema/menus.toml (generated from MainMenu.xib), and the
//! Windows chord for each item. Cmd is the Win key and Option is Alt (spec 3.4).

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::api_proto::pb;

#[derive(Clone, Debug, Deserialize)]
pub struct Item {
    pub path: Vec<String>,
    #[serde(default)]
    pub selector: String,
    /// The XIB identifier, what the Python API's MenuItem request names; empty when the
    /// XIB gives none.
    #[serde(default)]
    pub identifier: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub mods: Vec<String>,
    #[serde(default)]
    pub separator: bool,
    #[serde(default)]
    pub submenu: bool,
    #[serde(default)]
    pub alternate: bool,
}

#[derive(Deserialize)]
struct File {
    item: Vec<Item>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ChordKey {
    Char(char),
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    F(u8),
    Enter,
    Tab,
    Escape,
    Backspace,
    Space,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub key: ChordKey,
    /// The Win key, standing in for Cmd.
    pub cmd: bool,
    /// Alt, standing in for Option.
    pub alt: bool,
    pub shift: bool,
    pub ctrl: bool,
}

/// Characters that need Shift on a US keyboard, and the key that types them.
pub(crate) const SHIFTED: [(char, char); 21] = [
    ('~', '`'), ('!', '1'), ('@', '2'), ('#', '3'), ('$', '4'), ('%', '5'), ('^', '6'),
    ('&', '7'), ('*', '8'), ('(', '9'), (')', '0'), ('_', '-'), ('+', '='), ('{', '['),
    ('}', ']'), ('|', '\\'), (':', ';'), ('"', '\''), ('<', ','), ('>', '.'), ('?', '/'),
];

/// Items iTerm2 removes from the menu (`AD:402-419`): Capture GPU Frame in release builds, and
/// Check Settings Control Truncation unless built for development (Termurion's Settings wrap text,
/// so it is never built, R5). The one rule every menu copy and list of menu actions applies.
pub fn hidden_in_menu(selector: &str, debug_build: bool) -> bool {
    hidden_on(selector, debug_build, crate::platform::IS_WINDOWS) || (cfg!(target_os = "linux") && linux_hidden(selector))
}

/// Items with nothing to do on Linux: the Windows default terminal pair (a registry setting).
fn linux_hidden(selector: &str) -> bool {
    matches!(selector, "makeDefaultTerminal:" | "unmakeDefaultTerminal:")
}

/// The Mac's Services submenu: the system fills it on macOS; Linux has no such thing.
fn services_hidden(i: &Item) -> bool {
    cfg!(target_os = "linux") && i.path == ["Termurion", "Services"]
}

/// `hidden_in_menu` for a given OS. Shell > tmux's psmux and WSL starters are Windows programs:
/// other systems do not list them.
pub fn hidden_on(selector: &str, debug_build: bool, windows: bool) -> bool {
    match selector {
        "newPsmuxSession:" | "newWslTmuxSession:" => !windows,
        "captureNextMetalFrame:" => !debug_build,
        "debugCheckSettingsControlTruncation:" => true,
        // The browser toolbar's Debug Autofill Fields (`iTermBrowserToolbar.swift:370-378`, `#if DEBUG`).
        "debugAutofillMenuItemSelected:" => !debug_build,
        _ => false,
    }
}

/// The items of this build's menus: `items()` without what `hidden_in_menu` removes. Every menu
/// builder and list of menu actions reads this, never `items()`.
pub fn shown_items() -> impl Iterator<Item = &'static Item> {
    items().iter().filter(|i| !hidden_in_menu(&i.selector, cfg!(debug_assertions)) && !services_hidden(i))
}

/// `shown_items` for the setting "Allow the use of large language model APIs?": with it off the AI
/// items are out, and so is the separator that closed the Explain item's section, so no two
/// separators stand together (iTerm2 98339d24f).
pub fn shown_items_llm(allowed: bool) -> Vec<&'static Item> {
    let mut out: Vec<&Item> = Vec::new();
    let mut drop_separator = false;
    for i in shown_items() {
        if !allowed && crate::ai_gate::hidden_when_llm_off(&i.selector) {
            drop_separator = i.selector == "explainOutputWithAI:";
            continue;
        }
        if i.separator && drop_separator {
            drop_separator = false;
            continue;
        }
        drop_separator = false;
        out.push(i);
    }
    out
}

pub fn items() -> &'static [Item] {
    static ITEMS: OnceLock<Vec<Item>> = OnceLock::new();
    ITEMS.get_or_init(|| {
        toml::from_str::<File>(include_str!("../schema/menus.toml")).expect("schema/menus.toml must parse; the menus tests check it").item
    })
}

impl Item {
    pub fn label(&self) -> &str {
        self.path.last().map_or("", |s| s.as_str())
    }

    pub fn id(&self) -> String {
        self.path.join(" > ")
    }

    /// True when this item belongs to the dynamic top-level Web menu.
    pub fn is_web(&self) -> bool {
        self.path.first().map(String::as_str) == Some("Web")
    }

    /// The chord iTerm2's xib gives this item, shared or not.
    fn xib_chord(&self) -> Option<Chord> {
        let has = |m: &str| self.mods.iter().any(|x| x == m);
        chord_of_key(&self.key, has("cmd"), has("opt"), has("shift"), has("ctrl"))
    }

    /// The chord this item keeps on every OS, if it has one. iTerm2's xib gives a few pairs the
    /// same chord (Select Pane Above and Decrease Height, Select Pane Below and Increase Height,
    /// Show Clippings and Make Text Bigger); AppKit runs the first item in menu order, so the
    /// later one of a pair has no shortcut here.
    pub fn chord(&self) -> Option<Chord> {
        let chord = self.xib_chord()?;
        (!losers().contains(&self.id())).then_some(chord)
    }
}

/// The items that lose a chord to an earlier item of the same chord (alternates count last, as
/// AppKit and `items_for` order them), by id. Web menu items are deduplicated separately so they
/// do not displace terminal shortcuts (or lose to them) when shown only for browser sessions.
fn losers() -> &'static std::collections::HashSet<String> {
    static LOSERS: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    LOSERS.get_or_init(|| {
        let commands = shown_items().filter(|i| !i.separator && !i.submenu && !i.selector.is_empty());
        let (normal, alternates): (Vec<_>, Vec<_>) = commands.partition(|i| !i.alternate);
        let mut seen_other = Vec::new();
        let mut seen_web = Vec::new();
        let mut out = std::collections::HashSet::new();
        for i in normal.into_iter().chain(alternates) {
            let Some(c) = i.xib_chord() else { continue };
            let seen = if i.is_web() { &mut seen_web } else { &mut seen_other };
            if seen.contains(&c) {
                out.insert(i.id());
            } else {
                seen.push(c);
            }
        }
        out
    })
}

/// The chord for a key equivalent string (iTerm2's key characters, the same ones AppKit reports as
/// the characters of a key event) with its modifiers. None for an empty or multi-character string.
pub fn chord_of_key(key: &str, cmd: bool, alt: bool, shift: bool, ctrl: bool) -> Option<Chord> {
    let mut chars = key.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    {
        let (key, implied_shift) = match c {
            '\u{f700}' => (ChordKey::Up, false),
            '\u{f701}' => (ChordKey::Down, false),
            '\u{f702}' => (ChordKey::Left, false),
            '\u{f703}' => (ChordKey::Right, false),
            '\u{f729}' => (ChordKey::Home, false),
            '\u{f72b}' => (ChordKey::End, false),
            '\u{f72c}' => (ChordKey::PageUp, false),
            '\u{f72d}' => (ChordKey::PageDown, false),
            '\u{f728}' | '\u{7f}' => (ChordKey::Delete, false),
            '\r' => (ChordKey::Enter, false),
            '\t' => (ChordKey::Tab, false),
            '\u{1b}' => (ChordKey::Escape, false),
            '\u{8}' => (ChordKey::Backspace, false),
            ' ' => (ChordKey::Space, false),
            c if ('\u{f704}'..='\u{f70f}').contains(&c) => (ChordKey::F((c as u32 - 0xf704 + 1) as u8), false),
            c => match SHIFTED.iter().find(|(s, _)| *s == c) {
                Some((_, base)) => (ChordKey::Char(*base), true),
                None => (ChordKey::Char(c.to_ascii_lowercase()), false),
            },
        };
        Some(Chord { key, cmd, alt, shift: shift || implied_shift, ctrl })
    }
}

/// A menu title as Termurion shows it (the menu bar, Open Quickly): iTerm2's with "Finder" as
/// this OS's file manager (Decision) and the Option key as this OS's (Alt off macOS, as the other
/// Option texts are mapped). The schema keeps iTerm2's titles, which menu ids are made of.
pub fn shown_label(label: &str) -> String {
    let label = label.replace("Finder", crate::platform::shell_open::FILE_MANAGER);
    if cfg!(target_os = "macos") {
        return label;
    }
    // The word itself only ("Options" stays).
    let mut out = String::with_capacity(label.len());
    let mut rest = label.as_str();
    while let Some(at) = rest.find("Option") {
        let after = &rest[at + "Option".len()..];
        let whole = !rest[..at].ends_with(char::is_alphanumeric) && !after.starts_with(char::is_alphanumeric);
        out.push_str(&rest[..at]);
        out.push_str(if whole { "Alt" } else { "Option" });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The native key equivalent of a chord, for a bar that draws its own shortcuts (macOS). None
/// when the key has no `Code` (the caller then shows the item with no shortcut).
pub fn accelerator(c: &Chord) -> Option<muda::accelerator::Accelerator> {
    use muda::accelerator::{Accelerator, Code, Modifiers};
    let code = match c.key {
        ChordKey::Char(ch) => match ch {
            'a'..='z' => *[Code::KeyA, Code::KeyB, Code::KeyC, Code::KeyD, Code::KeyE, Code::KeyF, Code::KeyG, Code::KeyH, Code::KeyI, Code::KeyJ, Code::KeyK, Code::KeyL, Code::KeyM, Code::KeyN, Code::KeyO, Code::KeyP, Code::KeyQ, Code::KeyR, Code::KeyS, Code::KeyT, Code::KeyU, Code::KeyV, Code::KeyW, Code::KeyX, Code::KeyY, Code::KeyZ].get(ch as usize - 'a' as usize)?,
            '0'..='9' => *[Code::Digit0, Code::Digit1, Code::Digit2, Code::Digit3, Code::Digit4, Code::Digit5, Code::Digit6, Code::Digit7, Code::Digit8, Code::Digit9].get(ch as usize - '0' as usize)?,
            '`' => Code::Backquote,
            '-' => Code::Minus,
            '=' => Code::Equal,
            '[' => Code::BracketLeft,
            ']' => Code::BracketRight,
            '\\' => Code::Backslash,
            ';' => Code::Semicolon,
            '\'' => Code::Quote,
            ',' => Code::Comma,
            '.' => Code::Period,
            '/' => Code::Slash,
            _ => return None,
        },
        ChordKey::Up => Code::ArrowUp,
        ChordKey::Down => Code::ArrowDown,
        ChordKey::Left => Code::ArrowLeft,
        ChordKey::Right => Code::ArrowRight,
        ChordKey::Home => Code::Home,
        ChordKey::End => Code::End,
        ChordKey::PageUp => Code::PageUp,
        ChordKey::PageDown => Code::PageDown,
        ChordKey::Delete => Code::Delete,
        ChordKey::F(n) => *[
            Code::F1, Code::F2, Code::F3, Code::F4, Code::F5, Code::F6, Code::F7, Code::F8, Code::F9, Code::F10, Code::F11, Code::F12,
            Code::F13, Code::F14, Code::F15, Code::F16, Code::F17, Code::F18, Code::F19, Code::F20, Code::F21, Code::F22, Code::F23, Code::F24,
        ]
        .get((n as usize).checked_sub(1)?)?,
        ChordKey::Enter => Code::Enter,
        ChordKey::Tab => Code::Tab,
        ChordKey::Escape => Code::Escape,
        ChordKey::Backspace => Code::Backspace,
        ChordKey::Space => Code::Space,
    };
    let mut mods = Modifiers::empty();
    for (on, m) in [(c.cmd, Modifiers::META), (c.alt, Modifiers::ALT), (c.ctrl, Modifiers::CONTROL), (c.shift, Modifiers::SHIFT)] {
        if on {
            mods |= m;
        }
    }
    Some(Accelerator::new(mods, code))
}

pub fn by_id(id: &str) -> Option<&'static Item> {
    shown_items().find(|i| !i.separator && i.id() == id)
}

/// Whether an item of the main menu has this id on any OS, shown in this build or not: a binding
/// that names one is not looked up by title when the item is disabled or hidden here.
pub fn names(id: &str) -> bool {
    items().iter().any(|i| !i.separator && i.id() == id)
}

/// The leaf item (not a separator, not a submenu) with this XIB identifier, first in
/// menu order, as iTerm2 searches its main menu (`H:1526-1539`).
pub fn by_identifier(id: &str) -> Option<&'static Item> {
    shown_items().find(|i| !i.separator && !i.submenu && !i.identifier.is_empty() && i.identifier == id)
}

/// iTerm2's MenuItem answer (`H:3524-3547`) for the item found (None when no leaf has the
/// identifier), whether it is enabled and checked now, and whether the request only asks;
/// with whether to run the item's command.
pub fn menu_answer(item: Option<&Item>, enabled: bool, checked: bool, query_only: bool) -> (pb::MenuItemResponse, bool) {
    use pb::menu_item_response::Status;
    let mut r = pb::MenuItemResponse::default();
    if item.is_none() {
        r.status = Some(Status::BadIdentifier as i32);
        return (r, false);
    }
    if !enabled && !query_only {
        r.status = Some(Status::Disabled as i32);
        return (r, false);
    }
    r.checked = Some(checked);
    r.enabled = Some(enabled);
    r.status = Some(Status::Ok as i32);
    (r, !query_only)
}

/// The command a chord runs. When items share a chord, the first in menu order wins,
/// and alternates (macOS Option variants) come after every normal item.
pub fn command_for(chord: &Chord) -> Option<&'static Item> {
    static TABLE: OnceLock<HashMap<Chord, &'static Item>> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            let mut t = HashMap::new();
            let commands = shown_items().filter(|i| !i.separator && !i.submenu && !i.selector.is_empty() && !i.is_web());
            let (normal, alternates): (Vec<_>, Vec<_>) = commands.partition(|i| !i.alternate);
            for i in normal.into_iter().chain(alternates) {
                if let Some(c) = i.chord() {
                    t.entry(c).or_insert(i);
                }
            }
            t
        })
        .get(chord)
        .copied()
}

/// Every command with this chord, in menu order, alternates last.
pub fn items_for(chord: &Chord) -> Vec<&'static Item> {
    let commands = shown_items().filter(|i| !i.separator && !i.submenu && !i.selector.is_empty());
    let (normal, alternates): (Vec<_>, Vec<_>) = commands.partition(|i| !i.alternate);
    normal.into_iter().chain(alternates).filter(|i| i.chord().as_ref() == Some(chord)).collect()
}

/// "Win+Shift+D": how Windows menus show a chord.
/// Windows keeps Win+L (Lock) with any other modifiers, so such a chord never reaches Termurion
/// and the menu does not show it.
pub fn reaches_termurion(c: &Chord) -> bool {
    crate::platform::keys::CMD_IS_A_KEY || !(c.cmd && c.key == ChordKey::Char('l'))
}

/// A chord key as Windows menus show it.
pub fn key_label(k: &ChordKey) -> String {
    match k {
        ChordKey::Char(ch) => ch.to_ascii_uppercase().to_string(),
        ChordKey::F(n) => format!("F{n}"),
        ChordKey::PageUp => "PgUp".into(),
        ChordKey::PageDown => "PgDn".into(),
        ChordKey::Delete => "Del".into(),
        ChordKey::Escape => "Esc".into(),
        other => format!("{other:?}"),
    }
}

pub fn chord_label(c: &Chord) -> String {
    let mut parts: Vec<String> = Vec::new();
    if c.cmd {
        parts.push("Win".into());
    }
    if c.ctrl {
        parts.push("Ctrl".into());
    }
    if c.alt {
        parts.push("Alt".into());
    }
    if c.shift {
        parts.push("Shift".into());
    }
    parts.push(key_label(&c.key));
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Windows default terminal pair (a registry setting) and the Mac's Services submenu have
    /// nothing to do on Linux, so its menus leave them out.
    /// iTerm2's xib shares three chords between pairs of items; the later item of a pair has no
    /// shortcut, so no two shown items share one on any OS.
    #[test]
    fn no_two_menu_items_share_a_chord() {
        let with: Vec<(&Item, Chord)> = shown_items().filter(|i| !i.separator && !i.submenu && !i.selector.is_empty()).filter_map(|i| i.chord().map(|c| (i, c))).collect();
        for (n, (a, c)) in with.iter().enumerate() {
            for (b, d) in &with[n + 1..] {
                if a.is_web() == b.is_web() {
                    assert!(c != d, "{} and {} share {}", a.id(), b.id(), chord_label(c));
                }
            }
        }
    }

    #[test]
    fn web_chords_do_not_displace_terminal_menu_shortcuts() {
        let by = |sel: &str| shown_items().find(|i| i.selector == sel).unwrap_or_else(|| panic!("{sel}"));
        for (sel, key) in [
            ("clearToStartOfSelection:", 'l'),
            ("previousPane:", '['),
            ("nextPane:", ']'),
            ("reset:", 'r'),
            ("performNaturalLanguageQuery:", 'y'),
        ] {
            let want = win(ChordKey::Char(key));
            assert_eq!(by(sel).chord(), Some(want), "{sel} keeps its chord on terminal panes");
        }
        for (sel, key) in [
            ("browserOpenLocation:", 'l'),
            ("browserBack:", '['),
            ("browserForward:", ']'),
            ("browserReload:", 'r'),
            ("browserHistory:", 'y'),
        ] {
            let want = win(ChordKey::Char(key));
            assert_eq!(by(sel).chord(), Some(want), "{sel} keeps its Web chord");
        }
    }

    /// The winners are the items first in iTerm2's menu order.
    #[test]
    fn show_clippings_is_shift_alt_shortcut_g() {
        let by = |sel: &str| shown_items().find(|i| i.selector == sel).unwrap();
        let want = Chord { key: ChordKey::Char('g'), cmd: true, alt: true, shift: true, ctrl: false };
        assert_eq!(by("toggleShowClippings:").chord(), Some(want.clone()));
        assert_eq!(items_for(&want).len(), 1, "nothing else wants it");
    }

    #[test]
    fn make_text_bigger_owns_shift_equals() {
        let by = |sel: &str| shown_items().find(|i| i.selector == sel).unwrap();
        let chord = Chord { key: ChordKey::Char('='), cmd: true, alt: false, shift: true, ctrl: false };
        assert_eq!(by("biggerFont:").chord(), Some(chord.clone()));
        assert_eq!(items_for(&chord).iter().map(|i| i.selector.as_str()).collect::<Vec<_>>(), ["biggerFont:"]);
    }

    #[test]
    fn the_first_item_in_menu_order_keeps_a_shared_chord() {
        let up = Chord { key: ChordKey::Up, cmd: true, alt: true, shift: false, ctrl: false };
        let down = Chord { key: ChordKey::Down, cmd: true, alt: true, shift: false, ctrl: false };
        let by = |sel: &str| shown_items().find(|i| i.selector == sel).unwrap();
        assert_eq!(by("selectPaneUp:").chord(), Some(up.clone()));
        assert_eq!(by("selectPaneDown:").chord(), Some(down.clone()));
        assert_eq!(by("decreaseHeight:").chord(), None);
        assert_eq!(by("increaseHeight:").chord(), None);
        assert!(by("toggleShowClippings:").chord().is_some());
        assert_eq!(items_for(&up).len(), 1);
    }

    #[test]
    fn linux_menus_leave_out_the_windows_and_mac_only_items() {
        let linux = cfg!(target_os = "linux");
        for sel in ["makeDefaultTerminal:", "unmakeDefaultTerminal:"] {
            assert_eq!(shown_items().any(|i| i.selector == sel), !linux, "{sel}");
        }
        assert_eq!(shown_items().any(|i| i.path == ["Termurion", "Services"]), !linux, "Services");
    }

    /// The class (Task 3 round 1): ONE filter hides Capture GPU Frame (release) and Check Settings
    /// Control Truncation (always) from every menu copy and every list of menu actions: the window
    /// menu, the tray's Main Menu, the key-binding targets, Open Quickly and the API's lookups.
    /// A list is built from `shown_items()`; `items()` is only searched by selector.
    #[test]
    fn every_menu_list_goes_through_the_one_filter() {
        for sel in ["newPsmuxSession:", "newWslTmuxSession:"] {
            assert!(!hidden_on(sel, false, true) && hidden_on(sel, false, false), "{sel} is Windows only");
            assert_eq!(shown_items().any(|i| i.selector == sel), crate::platform::IS_WINDOWS, "{sel}");
        }
        assert!(hidden_in_menu("captureNextMetalFrame:", false));
        assert!(!hidden_in_menu("captureNextMetalFrame:", true));
        assert!(hidden_in_menu("debugCheckSettingsControlTruncation:", true));
        assert!(shown_items().all(|i| i.selector != "debugCheckSettingsControlTruncation:"));
        assert_eq!(shown_items().any(|i| i.selector == "captureNextMetalFrame:"), cfg!(debug_assertions));
        assert!(by_id(&item("debugCheckSettingsControlTruncation:").id()).is_none(), "the API cannot reach a hidden item by id");
        assert!(by_identifier("Check Settings Control Truncation").is_none());
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let raw = regex::Regex::new(r"menus::items\(\)").unwrap();
        let lookup = regex::Regex::new(r"menus::items\(\)\s*\.iter\(\)\s*\.find\(\|i\| i\.selector").unwrap();
        let (mut dirs, mut builders) = (vec![src], 0);
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") && !p.ends_with("menus.rs") {
                    let t = std::fs::read_to_string(&p).unwrap();
                    let live = t.split("#[cfg(test)]").next().unwrap_or("");
                    let (all, finds) = (raw.find_iter(live).count(), lookup.find_iter(live).count());
                    assert_eq!(all, finds, "{p:?}: a list of menu items must come from menus::shown_items(), not menus::items()");
                    builders += live.matches("shown_items()").count();
                }
            }
        }
        assert!(builders >= 5, "the window menu, the tray menu, the binding targets and Open Quickly: {builders}");
        let own = include_str!("menus.rs");
        let own = own.split("#[cfg(test)]").next().unwrap();
        for f in ["pub fn by_id", "pub fn by_identifier", "pub fn items_for"] {
            let body = &own[own.find(f).unwrap()..];
            assert!(body[..body.find("\n}\n").unwrap()].contains("shown_items()"), "{f}");
        }
    }

    fn item(selector: &str) -> &'static Item {
        items().iter().find(|i| i.selector == selector).unwrap_or_else(|| panic!("{selector}"))
    }

    fn win(key: ChordKey) -> Chord {
        Chord { key, cmd: true, alt: false, shift: false, ctrl: false }
    }

    /// m14r Task 7: the menu bar shows the product name; identifiers keep iTerm2's text (the Python API's).
    #[test]
    fn menu_displays_product_name() {
        for i in items().iter().filter(|i| !i.separator) {
            assert!(i.path.iter().all(|p| !p.contains("iTerm2") && !p.contains("Tandem")), "{:?}", i.path);
        }
        assert!(items().iter().any(|i| i.path == ["Termurion", "About Termurion"]));
        assert!(items().iter().any(|i| i.path == ["Termurion", "Quit Termurion"]));
        assert!(items().iter().any(|i| i.path == ["Help", "Termurion Help"]));
    }

    #[test]
    fn loads_the_whole_menu() {
        assert!(items().len() >= 431, "{}", items().len());
        let top: Vec<&str> = items().iter().filter(|i| !i.separator && i.path.len() == 1).map(|i| i.label()).collect();
        assert_eq!(top, ["Termurion", "Shell", "Edit", "View", "Session", "Web", "Scripts", "Profiles", "Window", "Help"]);
    }

    #[test]
    fn split_chords_match_iterm2() {
        assert_eq!(item("splitVertically:").chord(), Some(win(ChordKey::Char('d'))));
        assert_eq!(item("splitHorizontally:").chord(), Some(Chord { shift: true, ..win(ChordKey::Char('d')) }));
        assert_eq!(chord_label(&item("splitHorizontally:").chord().unwrap()), "Win+Shift+D");
    }

    #[test]
    fn arrow_keys_decode() {
        let up = item("selectPaneUp:").chord().unwrap();
        assert_eq!(up, Chord { alt: true, ..win(ChordKey::Up) });
        assert_eq!(chord_label(&up), "Win+Alt+Up");
    }

    #[test]
    fn shifted_punctuation_matches_its_key() {
        assert_eq!(item("biggerFont:").xib_chord(), Some(Chord { shift: true, ..win(ChordKey::Char('=')) }));
        assert_eq!(item("showHelp:").chord(), Some(Chord { shift: true, ..win(ChordKey::Char('/')) }));
    }

    #[test]
    fn the_first_item_in_menu_order_wins_a_shared_chord() {
        let chord = Chord { alt: true, ..win(ChordKey::Up) };
        assert_eq!(command_for(&chord).unwrap().selector, "selectPaneUp:");
    }

    #[test]
    fn commands_are_found_by_chord_and_id() {
        assert_eq!(command_for(&win(ChordKey::Char('t'))).unwrap().selector, "newSession:");
        assert_eq!(command_for(&win(ChordKey::Char(','))).unwrap().selector, "showPrefWindow:");
        let id = item("newSession:").id();
        assert_eq!(id, "Shell > New Tab");
        assert_eq!(by_id(&id).unwrap().selector, "newSession:");
    }

    #[test]
    fn item_ids_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for i in items().iter().filter(|i| !i.separator) {
            assert!(seen.insert(i.id()), "duplicate id {}", i.id());
        }
    }

    #[test]
    fn identifiers_follow_the_xib() {
        let label = |id: &str| by_identifier(id).unwrap_or_else(|| panic!("{id}")).label().to_string();
        assert_eq!(label("New Tab"), "New Tab");
        assert_eq!(label("trmux.Pause Pane"), "Pause Pane");
        assert_eq!(label("Paste Special.Paste Slowly"), "Paste Slowly");
        assert_eq!(label("Find.Find Globally..."), "Find Globally...");
        assert_eq!(label("Open Interactive Window"), "Open Python REPL");
        assert_eq!(label("Script Console"), "Console");
        assert_eq!(label("Run Coprocess\u{2026}"), "Run Coprocess...");
        assert!(by_identifier("Check For Updates\u{2026}").is_some());
        assert!(by_identifier("New Tab ").is_none());
        assert!(by_identifier("").is_none());
        // A submenu's identifier names nothing a MenuItem request can run: the XIB's own
        // submenu identifiers find no item unless a leaf shares the identifier.
        assert!(by_identifier("View").is_none(), "the View menu itself");
        assert!(by_identifier("Edit.Snippets").is_none(), "a submenu inside Edit");
        let submenus: Vec<&Item> = items().iter().filter(|i| i.submenu && !i.identifier.is_empty()).collect();
        assert!(submenus.len() > 5, "the XIB has named submenus");
        for i in submenus {
            let leaf = items().iter().any(|l| !l.submenu && !l.separator && l.identifier == i.identifier);
            assert_eq!(by_identifier(&i.identifier).is_some(), leaf, "{} is a submenu", i.identifier);
        }
        let mut seen = std::collections::HashSet::new();
        for i in items().iter().filter(|i| !i.identifier.is_empty()) {
            assert!(seen.insert(i.identifier.as_str()), "duplicate identifier {}", i.identifier);
        }
    }

    #[test]
    fn menu_answers_follow_iterm2() {
        use pb::menu_item_response::Status;
        let i = by_identifier("New Tab");
        let (r, run) = menu_answer(None, true, false, false);
        assert_eq!((r.status, r.checked, r.enabled, run), (Some(Status::BadIdentifier as i32), None, None, false));
        let (r, run) = menu_answer(i, false, false, false);
        assert_eq!((r.status, r.checked, r.enabled, run), (Some(Status::Disabled as i32), None, None, false));
        let (r, run) = menu_answer(i, false, true, true);
        assert_eq!((r.status, r.checked, r.enabled, run), (Some(Status::Ok as i32), Some(true), Some(false), false));
        let (r, run) = menu_answer(i, true, false, false);
        assert_eq!((r.status, r.checked, r.enabled, run), (Some(Status::Ok as i32), Some(false), Some(true), true));
    }

    #[test]
    fn script_labels_follow_this_os() {
        let manager = if cfg!(target_os = "macos") { "Finder" } else { "Explorer" };
        assert_eq!(shown_label("Reveal Scripts in Finder"), format!("Reveal Scripts in {manager}"));
        assert_eq!(shown_label("New Tab"), "New Tab");
    }

    /// HC-W5: the Option key is Alt off macOS, as the other Option texts are mapped (`ui_labels::mac_words`).
    #[test]
    fn the_option_key_is_this_os_one() {
        let key = if cfg!(target_os = "macos") { "Option" } else { "Alt" };
        assert_eq!(shown_label("Press Option for New Window"), format!("Press {key} for New Window"));
        assert_eq!(shown_label("Paste Options"), "Paste Options", "only the key's own word");
        // The snippets menu's own hint, built outside the schema, goes through the same mapping.
        let snippets = include_str!("app/snippets_ui.rs");
        assert!(snippets.contains("shown_label(SNIPPETS_OPTION_HINT)") && snippets.contains("\"Press Option to Edit Before Sending\""));
        for item in shown_items().filter(|i| !i.separator) {
            let l = shown_label(item.label());
            assert!(cfg!(target_os = "macos") || !l.split(|c: char| !c.is_alphanumeric()).any(|w| w == "Option"), "{l}");
        }
    }

    #[test]
    fn the_file_manager_is_this_os_one() {
        use crate::platform::shell_open::FILE_MANAGER;
        assert_eq!(shown_label("Reveal in Finder"), format!("Reveal in {FILE_MANAGER}"));
        assert_eq!(FILE_MANAGER, if cfg!(target_os = "macos") { "Finder" } else { "Explorer" });
    }

    #[test]
    fn accelerators_follow_the_chords() {
        use muda::accelerator::{Accelerator, Code, Modifiers};
        let c = |key, cmd, alt, shift, ctrl| Chord { key, cmd, alt, shift, ctrl };
        assert_eq!(accelerator(&c(ChordKey::Char('t'), true, false, false, false)), Some(Accelerator::new(Modifiers::META, Code::KeyT)));
        assert_eq!(accelerator(&c(ChordKey::Char(']'), true, false, true, false)), Some(Accelerator::new(Modifiers::META | Modifiers::SHIFT, Code::BracketRight)));
        assert_eq!(accelerator(&c(ChordKey::F(1), true, true, true, true)), Some(Accelerator::new(Modifiers::META | Modifiers::ALT | Modifiers::CONTROL | Modifiers::SHIFT, Code::F1)));
        assert_eq!(accelerator(&c(ChordKey::Up, true, false, false, false)), Some(Accelerator::new(Modifiers::META, Code::ArrowUp)));
        assert_eq!(accelerator(&c(ChordKey::F(25), false, false, false, false)), None);
        let missing: Vec<String> = shown_items().filter_map(|i| i.chord()).filter(|c| accelerator(c).is_none()).map(|c| format!("{c:?}")).collect();
        assert!(missing.is_empty(), "no accelerator for {missing:?}");
    }

    #[test]
    fn win_l_chords_stay_with_windows() {
        let l = Chord { key: ChordKey::Char('l'), cmd: true, alt: false, shift: true, ctrl: false };
        assert_eq!(reaches_termurion(&l), crate::platform::keys::CMD_IS_A_KEY);
        assert!(reaches_termurion(&Chord { key: ChordKey::Char('k'), ..l }));
        assert!(reaches_termurion(&Chord { cmd: false, ..l }));
    }

    #[test]
    fn menu_keys_follow_gen_menus_lowercase_rule() {
        for item in items() {
            if item.key.chars().count() == 1 {
                let c = item.key.chars().next().unwrap();
                assert!(!c.is_ascii_uppercase(), "{} has uppercase key {:?}", item.id(), item.key);
            }
        }
    }

    /// iTerm2 98339d24f: with LLM APIs disallowed no AI item is in the menu, and the separator the
    /// Explain item closed its section with goes too, so there are no two in a row.
    #[test]
    fn llm_off_hides_every_ai_menu_item() {
        let on: Vec<&Item> = shown_items_llm(true);
        for sel in crate::ai_gate::AI_MENU_SELECTORS {
            assert!(on.iter().any(|i| i.selector == *sel), "{sel} is a menu item");
        }
        let off = shown_items_llm(false);
        for i in &off {
            assert!(!crate::ai_gate::hidden_when_llm_off(&i.selector), "{} is shown with LLMs off", i.id());
        }
        assert!(off.len() < on.len());
        assert!(off.iter().any(|i| i.selector == "uninstallClaudeCodeIntegration:"), "an install can still be removed");
        // Hiding adds no run of separators the full menu does not already have.
        let runs = |v: &[&Item]| v.windows(2).filter(|p| p[0].separator && p[1].separator && p[0].path == p[1].path).count();
        assert_eq!(runs(&off), runs(&on));
    }
}
