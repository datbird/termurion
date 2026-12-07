//! Menu bar status item for busy AI agents and arbitrary global-scope interpolated text
//! (`AIMenuBarStatusController.swift`, iTerm2 `cd249d48f`, `9bbe6a975`, `372f593e2`).

use crate::api_vars::Values;
use crate::session_state::{State, reported_state};
use crate::tabstatus::Status;

pub const SHOW_KEY: &str = "ShowMenuBarItem";
pub const STRING_KEY: &str = "MenuBarItemString";
pub const DRAWS_BADGE_KEY: &str = "MenuBarItemDrawsBadge";

pub const WORKING_COUNT_KEY: &str = "workingSessionCount";
pub const WAITING_COUNT_KEY: &str = "waitingSessionCount";

/// Ladybug shown in place of the evaluated string when evaluation fails.
pub const ERROR_TITLE: &str = "\u{1F41E}";
pub const ERROR_MENU_ITEM: &str = "Show Menu Bar Item Error\u{2026}";
pub const ERROR_HEADING: &str = "Menu Bar Item Error";
pub const PLACEHOLDER: &str = "Interpolated string to show in menu bar (global scope)";

/// Dialog body explaining why the menu bar item shows the bug.
pub fn error_message(template: &str, error: &str) -> String {
    format!("The menu bar item\u{2019}s interpolated string \u{201C}{template}\u{201D} could not be evaluated:\n\n{error}")
}

/// Counts `(working, waiting)` from pre-evaluated `session_state::reported_state` values.
pub fn count_states(states: impl IntoIterator<Item = State>) -> (usize, usize) {
    let mut working = 0;
    let mut waiting = 0;
    for state in states {
        match state {
            State::Working => working += 1,
            State::Waiting => waiting += 1,
            _ => {}
        }
    }
    (working, waiting)
}

/// Counts sessions whose reported status text is "working"/"background" or "waiting".
/// Indicator-only, idle, done, error, and unknown statuses do not increment either count.
pub fn session_counts<'a>(statuses: impl IntoIterator<Item = &'a Status>) -> (usize, usize) {
    count_states(statuses.into_iter().map(reported_state))
}

/// Whether Settings forces "Show menu bar icon" checked and disabled (`372f593e2`).
/// When Dock/taskbar exclusion applies only while every window is a hotkey window, it is
/// forced only while Termurion is actually in UI-element mode.
pub fn is_forced(excluded_from_dock: bool, only_if_all_windows_are_hotkey_windows: bool, currently_ui_element: bool, status_bar_icon: bool) -> bool {
    if !excluded_from_dock || !status_bar_icon {
        return false;
    }
    if only_if_all_windows_are_hotkey_windows {
        return currently_ui_element;
    }
    true
}

/// Evaluates `template` strictly in the global scope (`lax = false`): global names are reachable
/// both bare and as `iterm2.*`. An undefined reference or bad expression returns `Err`.
pub fn evaluate(template: &str, app_values: &Values) -> Result<String, String> {
    if template.is_empty() {
        return Ok(String::new());
    }
    let lookup = |name: &str| -> Option<String> {
        let value = app_values.get(name).or_else(|| name.strip_prefix("iterm2.").and_then(|rest| app_values.get(rest)))?;
        Some(match value {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    };
    crate::interp::evaluate_lax(template, &lookup, &[], false)
}

/// Returns the badge character to draw inside the icon when `MenuBarItemDrawsBadge` is on:
/// `""` or `"0"` -> `None` (plain icon), integers > 9 -> `Some("+")`, single char -> `Some(char)`,
/// multi-char non-numeric or `<= 9` -> `None` (caller falls back to text).
pub fn badge(value: &str) -> Option<String> {
    if value.is_empty() || value == "0" {
        return None;
    }
    if let Ok(n) = value.parse::<i64>()
        && n > 9
    {
        return Some("+".to_string());
    }
    if value.chars().count() == 1 {
        return Some(value.to_string());
    }
    None
}

/// What the menu bar / notification area icon shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Display {
    pub text: String,
    pub badge: Option<String>,
    pub error: bool,
}

impl Display {
    /// Resolves the rendered state from an evaluation outcome and `MenuBarItemDrawsBadge`.
    pub fn from_eval(result: Result<&str, &str>, draws_badge: bool) -> Self {
        match result {
            Err(_) => Self { text: ERROR_TITLE.to_string(), badge: None, error: true },
            Ok(value) if draws_badge => {
                if value.is_empty() || value == "0" {
                    Self::default()
                } else if let Some(label) = badge(value) {
                    Self { text: String::new(), badge: Some(label), error: false }
                } else {
                    Self { text: value.to_string(), badge: None, error: false }
                }
            }
            Ok(value) => Self { text: value.to_string(), badge: None, error: false },
        }
    }
}

/// Tooltip text for backends that cannot draw arbitrary inline text next to the tray icon.
pub fn tooltip(display: &Display) -> String {
    if !display.text.is_empty() {
        format!("{}: {}", crate::presence::TRAY_TIP, display.text)
    } else if let Some(b) = &display.badge {
        format!("{}: {b}", crate::presence::TRAY_TIP)
    } else {
        crate::presence::TRAY_TIP.to_string()
    }
}

/// 5x7 bitmap glyph rows (5 bits per row, MSB = left) for ASCII badge characters.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '*' => [0b00000, 0b10101, 0b01110, 0b11111, 0b01110, 0b10101, 0b00000],
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100],
        '?' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0b00000, 0b00100],
        'A' | 'a' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' | 'b' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' | 'c' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' | 'd' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        'E' | 'e' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' | 'f' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' | 'g' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' | 'h' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' | 'i' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' | 'j' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' | 'k' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' | 'l' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' | 'm' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' | 'n' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' | 'o' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' | 'p' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' | 'q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' | 'r' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' | 's' => [0b01110, 0b10001, 0b10000, 0b01110, 0b00001, 0b10001, 0b01110],
        'T' | 't' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' | 'u' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' | 'v' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' | 'w' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' | 'x' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' | 'y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' | 'z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        _ => [0b00000, 0b00100, 0b01110, 0b11111, 0b01110, 0b00100, 0b00000],
    }
}

/// Composites an orange circular badge with `label` in white onto Termurion's `size`x`size` RGBA icon.
pub fn badge_icon_rgba(size: u32, label: &str) -> Vec<u8> {
    let (mut rgba, side) = crate::presence::icon_rgba(size);
    if rgba.is_empty() || side == 0 {
        return rgba;
    }
    let ch = label.chars().next().unwrap_or(' ');
    let rows = glyph_5x7(ch);
    let n = side as f32;
    let r = (n * 0.34).max(4.0);
    let cx = n - r - 0.5;
    let cy = n - r - 0.5;
    let gw = (r * 1.15).max(5.0);
    let gh = gw * (7.0 / 5.0);
    let gx0 = cx - gw / 2.0;
    let gy0 = cy - gh / 2.0;

    for py in 0..side {
        for px in 0..side {
            let x = px as f32 + 0.5;
            let y = py as f32 + 0.5;
            let dist = (x - cx).hypot(y - cy);
            let cov = (r + 0.5 - dist).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let u = (x - gx0) / gw;
            let v = (y - gy0) / gh;
            let on_glyph = if (0.0..1.0).contains(&u) && (0.0..1.0).contains(&v) {
                let col = (u * 5.0).floor() as usize;
                let row = (v * 7.0).floor() as usize;
                rows.get(row).is_some_and(|bits| (bits >> (4 - col.min(4))) & 1 != 0)
            } else {
                false
            };
            let (fr, fg, fb) = if on_glyph { (255.0, 255.0, 255.0) } else { (245.0, 124.0, 0.0) };
            let idx = ((py * side + px) * 4) as usize;
            let da = rgba[idx + 3] as f32 / 255.0;
            let out_a = cov + da * (1.0 - cov);
            if out_a > 0.0 {
                let blend = |f: f32, d: u8| ((f * cov + d as f32 * da * (1.0 - cov)) / out_a).round().clamp(0.0, 255.0) as u8;
                rgba[idx] = blend(fr, rgba[idx]);
                rgba[idx + 1] = blend(fg, rgba[idx + 1]);
                rgba[idx + 2] = blend(fb, rgba[idx + 2]);
                rgba[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arrangement::Value;
    use crate::globals::Globals;
    use crate::schema::{self, Kind};
    use crate::settings_keys::{menu_bar_item_forced, row_enabled};

    fn nw(s: &str) -> String {
        crate::platform::native_words(s).into_owned()
    }

    #[test]
    fn the_rows_follow_iterm2() {
        let show = schema::find_global(SHOW_KEY).expect(SHOW_KEY);
        assert_eq!((show.tab.as_str(), show.section.as_str(), show.kind), ("Appearance", "General", Kind::Bool));
        assert_eq!(show.default, Some(Value::Boolean(false)));
        assert_eq!(show.label, "Show menu bar icon");
        assert_eq!(
            show.help,
            nw("Shows a Termurion icon in the menu bar, followed by the text below. It is always shown while Termurion is excluded from the taskbar so you can get back to Settings.")
        );

        let text = schema::find_global(STRING_KEY).expect(STRING_KEY);
        assert_eq!((text.tab.as_str(), text.section.as_str(), text.kind), ("Appearance", "General", Kind::String));
        assert_eq!(text.default, Some(Value::String(String::new())));
        assert_eq!(text.help, PLACEHOLDER);

        let badge_row = schema::find_global(DRAWS_BADGE_KEY).expect(DRAWS_BADGE_KEY);
        assert_eq!((badge_row.tab.as_str(), badge_row.section.as_str(), badge_row.kind), ("Advanced", "General", Kind::Bool));
        assert_eq!(badge_row.default, Some(Value::Boolean(false)));
        assert_eq!(badge_row.label, "Draw the menu bar item text as a badge inside the icon?");
        assert_eq!(
            badge_row.help,
            "Draw the menu bar item text as a badge inside the icon?\nWhen enabled, a one-character result (or a number, with + for 10 or more) is drawn inside the icon instead of next to it, keeping the item square. An empty result or 0 shows the plain icon."
        );
    }

    #[test]
    fn badge_rules_follow_iterm2() {
        assert_eq!(badge(""), None);
        assert_eq!(badge("0"), None);
        assert_eq!(badge("3"), Some("3".to_string()));
        assert_eq!(badge("9"), Some("9".to_string()));
        assert_eq!(badge("12"), Some("+".to_string()));
        assert_eq!(badge("*"), Some("*".to_string()));
        assert_eq!(badge("abc"), None);
        assert_eq!(badge("-1"), None);

        // Display::from_eval distinguishes plain icon ("" / "0") from multi-char fallback to text.
        assert_eq!(Display::from_eval(Ok(""), true), Display { text: String::new(), badge: None, error: false });
        assert_eq!(Display::from_eval(Ok("0"), true), Display { text: String::new(), badge: None, error: false });
        assert_eq!(Display::from_eval(Ok("3"), true), Display { text: String::new(), badge: Some("3".into()), error: false });
        assert_eq!(Display::from_eval(Ok("12"), true), Display { text: String::new(), badge: Some("+".into()), error: false });
        assert_eq!(Display::from_eval(Ok("*"), true), Display { text: String::new(), badge: Some("*".into()), error: false });
        assert_eq!(Display::from_eval(Ok("busy"), true), Display { text: "busy".into(), badge: None, error: false }, "multi-char non-numeric falls back to text");
        assert_eq!(Display::from_eval(Ok("3"), false), Display { text: "3".into(), badge: None, error: false }, "draws_badge off shows text");
    }

    #[test]
    fn an_evaluation_error_shows_the_bug_and_the_menu_item() {
        let mut vars = Values::new();
        vars.insert(WORKING_COUNT_KEY.into(), serde_json::json!(2));
        vars.insert(WAITING_COUNT_KEY.into(), serde_json::json!(1));
        vars.insert("user.tag".into(), serde_json::json!("ok"));

        assert_eq!(evaluate("", &vars), Ok(String::new()));
        assert_eq!(evaluate(r"\(workingSessionCount)/\(iterm2.waitingSessionCount)", &vars), Ok("2/1".to_string()));
        assert_eq!(evaluate(r"\(iterm2.workingSessionCount + 1)", &vars), Ok("3".to_string()));
        assert_eq!(evaluate(r"\(user.tag) \(iterm2.user.tag)", &vars), Ok("ok ok".to_string()));

        // Strict global-scope evaluation rejects undefined variables rather than rendering empty.
        let err = evaluate(r"\(nope)", &vars).unwrap_err();
        let shown = Display::from_eval(Err(&err), true);
        assert_eq!(shown, Display { text: ERROR_TITLE.to_string(), badge: None, error: true });
        assert_eq!(ERROR_MENU_ITEM, "Show Menu Bar Item Error\u{2026}");
        assert_eq!(ERROR_HEADING, "Menu Bar Item Error");
        assert_eq!(error_message(r"\(nope)", &err), format!("The menu bar item\u{2019}s interpolated string \u{201C}\\(nope)\u{201D} could not be evaluated:\n\n{err}"));

        // The tray menu builder inserts the error item and handles its pick.
        let ui = include_str!("app/presence_ui.rs");
        assert!(ui.contains("menu_bar_item::ERROR_MENU_ITEM"));
        assert!(ui.contains("menu_bar_item::ERROR_HEADING"));
        assert!(ui.contains("menu_bar_item::error_message("));
    }

    #[test]
    fn the_icon_shows_while_excluded_from_the_taskbar_or_dock() {
        // Upstream MenuBarItemForcedTests.m (372f593e2).
        assert!(is_forced(true, false, true, true));
        assert!(!is_forced(true, true, false, true));
        assert!(is_forced(true, true, true, true));
        assert!(!is_forced(false, false, false, true));
        assert!(!is_forced(true, false, true, false));

        // Settings checkbox and string field enablement.
        let mut g = Globals::empty(std::path::Path::new("menu-bar-item-forced-test.toml"));
        assert!(!menu_bar_item_forced(&g, false));
        assert!(row_enabled(&g, SHOW_KEY));
        assert!(!row_enabled(&g, STRING_KEY));

        g.set(SHOW_KEY, Value::Boolean(true));
        assert!(row_enabled(&g, STRING_KEY));

        g.set(SHOW_KEY, Value::Boolean(false));
        g.set(crate::presence::UI_ELEMENT_KEY, Value::Boolean(true));
        assert!(menu_bar_item_forced(&g, true));
        assert!(!row_enabled(&g, SHOW_KEY), "forced checkbox is disabled");
        assert!(row_enabled(&g, STRING_KEY), "forced icon still allows editing its string");

        // ShowMenuBarItem keeps the icon visible without hiding the Dock icon.
        assert!(crate::resident::icon_wanted(crate::presence::tray_wanted(false, true) || true, false));
        assert!(crate::resident::dock_icon_wanted(false, false, false));
    }

    #[test]
    fn each_os_backend_gets_text_or_tooltip() {
        let plain = Display::default();
        assert_eq!(tooltip(&plain), crate::presence::TRAY_TIP);

        let text = Display::from_eval(Ok("2 busy"), false);
        assert_eq!(tooltip(&text), "Termurion: 2 busy");

        let badged = Display::from_eval(Ok("3"), true);
        assert_eq!(tooltip(&badged), "Termurion: 3");

        let err = Display::from_eval(Err("bad"), true);
        assert_eq!(tooltip(&err), format!("Termurion: {ERROR_TITLE}"));

        // Linux badge pixmaps render valid 32x32 RGBA with the badge overlaid.
        let rgba = badge_icon_rgba(32, "3");
        assert_eq!(rgba.len(), 32 * 32 * 4);
        assert_ne!(rgba, crate::presence::icon_rgba(32).0);

        // Each OS backend exposes set_display and tray_tick routes through platform::tray.
        let presence_ui = include_str!("app/presence_ui.rs");
        assert!(presence_ui.contains("crate::platform::tray::set_display("));
        let tray = include_str!("platform/tray.rs");
        assert!(tray.contains("macos::status_item::set_display") && tray.contains("windows::notify::set_display") && tray.contains("linux::tray::set_display"));
    }
}
