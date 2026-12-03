//! Leaving the taskbar and Alt+Tab (13g): when Termurion acts as iTerm2's UI element, and what a
//! window's styles are. Pure; `app::presence_ui` applies it.

/// The signed macOS bundle's identifier (`packaging/macos/Info.plist.in`, `scripts/mac-bundle`).
pub const MAC_BUNDLE_ID: &str = "dev.termurion.Termurion";

pub const UI_ELEMENT_KEY: &str = "HideFromDockAndAppSwitcher";
pub const REQUIRES_HOTKEYS_KEY: &str = "UIElementRequiresHotkeys";
pub const EXCLUDED_FROM_CYCLING_KEY: &str = "HotkeyWindowsExcludedFromCycling";

/// The persistent warning before the setting turns on (`APV:251-262`, Mac words replaced).
pub const EXCLUDE_HEADING: &str = "Warning";
pub const EXCLUDE_WARNING: &str = "When Termurion is excluded from the taskbar, you can always get back to Settings using the notification area icon. Look for a Termurion icon on the right side of your taskbar.";
pub const EXCLUDE_ACTION: &str = "Exclude From Taskbar and Alt+Tab Switcher";
pub const CANCEL: &str = "Cancel";

/// Whether Termurion is a UI element now (`AD:3756-3765`): the setting, narrowed by the second
/// to "every terminal window is a hotkey window" (true on an empty list, as `allWithBlock`).
pub fn is_ui_element(ui_element: bool, requires_hotkeys: bool, windows: usize, hotkey_windows: usize) -> bool {
    ui_element && (!requires_hotkeys || hotkey_windows >= windows)
}

/// A window's two presence styles: `WS_EX_TOOLWINDOW` (no taskbar button, not in Alt+Tab) and
/// the taskbar skip alone (winit's `set_skip_taskbar`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub tool_window: bool,
    pub skip_taskbar: bool,
}

/// The styles of a window. `hotkey` is None for a regular window, Some(open) for a hotkey
/// window (`PT:1026-1047`). A hotkey window never shows a taskbar button; it is in Alt+Tab
/// only while open and not excluded from cycling. A hidden one is cloaked, which already keeps
/// it out of Alt+Tab, so it never carries the tool style (toggling it would hide and show the
/// window and trip the hotkey window's focus-loss hide).
pub fn window_look(ui_element_now: bool, hotkey: Option<bool>, excluded_from_cycling: bool) -> Look {
    let tool_window = ui_element_now || (hotkey == Some(true) && excluded_from_cycling);
    Look { tool_window, skip_taskbar: ui_element_now || hotkey.is_some() }
}

/// The window that owns the tray menu: the current terminal window, else the notification window
/// (a hidden top-level window), so the menu opens with no terminal window made yet. A zero handle is none.
pub fn tray_menu_owner(terminal: Option<isize>, notify: Option<isize>) -> Option<isize> {
    terminal.filter(|h| *h != 0).or(notify.filter(|h| *h != 0))
}

/// Where the tray menu opens: macOS opens it at its menu bar status item (`at_icon`), as a status
/// item's menu does; Windows on a window of its own (`tray_menu_owner`).
pub fn tray_menu_anchor(at_icon: bool, terminal: Option<isize>, icon: Option<isize>) -> Option<isize> {
    if at_icon { tray_menu_owner(icon, terminal) } else { tray_menu_owner(terminal, icon) }
}

/// An Accessory window (`frames::ACCESSORY`) keeps its own taskbar skip.
pub fn with_accessory(look: Look, accessory: bool) -> Look {
    Look { tool_window: look.tool_window, skip_taskbar: look.skip_taskbar || accessory }
}

/// Whether a style change must hide and show the window for the taskbar to follow: a visible
/// regular window only. A hotkey window has no button, and hiding it would drop its focus.
pub fn restyle_needs_reshow(hotkey: bool, visible: bool) -> bool {
    visible && !hotkey
}

/// How a window is shown again after its style flipped (`ShowWindow`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reshow {
    /// SW_SHOWMINNOACTIVE: a minimized window stays minimized.
    MinimizedNoActivate,
    /// SW_SHOWMAXIMIZED: a maximized window stays maximized.
    Maximized,
    /// SW_SHOW: the focused window keeps its activation.
    Show,
    /// SW_SHOWNA: any other window, no focus change.
    ShowNoActivate,
}

/// The show command after the hide of a style flip. `maximized` is an OS-maximized window (not
/// full screen, which is sized by hand and shows as a normal window).
pub fn reshow_command(minimized: bool, maximized: bool, focused: bool) -> Reshow {
    if minimized {
        Reshow::MinimizedNoActivate
    } else if maximized {
        Reshow::Maximized
    } else if focused {
        Reshow::Show
    } else {
        Reshow::ShowNoActivate
    }
}

/// Whether Next and Previous Window pass a hotkey window by (`PT:1026-1047`).
pub fn cycling_skips(hotkey: Option<bool>, excluded_from_cycling: bool) -> bool {
    match hotkey {
        Some(open) => !open || excluded_from_cycling,
        None => false,
    }
}

pub const STATUS_BAR_ICON_KEY: &str = "StatusBarIcon";
/// The notification area icon's tip.
pub const TRAY_TIP: &str = "Termurion";

/// The icon's menu (`AD:1846-1880`): label, and the selector of the menu item it runs or the
/// kind of submenu ("buried", "main").
pub const TRAY_ITEMS: [(&str, &str); 7] = [
    ("New Window", "newWindow:"),
    ("Settings", "showPrefWindow:"),
    ("Bring All Windows to Front", "arrangeInFront:"),
    ("Buried Sessions", "buried"),
    ("Check For Updates", "checkForUpdatesFromMenu:"),
    ("Main Menu", "main"),
    ("Quit Termurion", "terminate:"),
];

/// "HotKey Window Dock Click Action" values.
pub const DOCK_DO_NOT_SHOW: i64 = 0;
pub const DOCK_ALWAYS_SHOW: i64 = 1;
pub const DOCK_SHOW_IF_NONE: i64 = 2;

/// Whether the notification area icon is there: iTerm2's rule (`APP:979-993`), the status item
/// exists only in UI-element mode and with `StatusBarIcon` on (read at start). The way back
/// without it is starting Termurion again, which acts as the dock click (`launch::Request::Reopen`).
pub fn tray_wanted(ui_element_now: bool, status_bar_icon: bool) -> bool {
    ui_element_now && status_bar_icon
}

/// The icon's state after a pass tried to reach `want`: a failed add or remove leaves it as it
/// was, so the next pass tries again (an Explorer that is not up yet, at logon).
pub fn tray_settle(want: bool, on: bool, done: bool) -> bool {
    if done {
        want
    } else {
        on
    }
}

/// Whether a pass has anything to do for the icon.
pub fn tray_changes(want: bool, on: bool) -> bool {
    want != on
}

/// How many failures in a row end the backoff: from here the retry stays at 30 s (and is logged once).
pub const TRAY_MAX_ATTEMPTS: u32 = 12;

/// The wait after `failures` failed adds in a row: 1 s, doubling, at most 30 s, for as long as it
/// keeps failing (never gives up); None for no failure at all.
pub fn tray_retry_delay(failures: u32) -> Option<std::time::Duration> {
    if failures == 0 {
        return None;
    }
    Some(std::time::Duration::from_secs((1u64 << (failures - 1).min(5)).min(30)))
}

/// Whether a pass tries the icon now: it differs from what is wanted and the last failure's delay
/// has passed. `_failures` no longer limits it: a resident Termurion keeps trying.
pub fn tray_attempt_due(want: bool, on: bool, _failures: u32, due: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    tray_changes(want, on) && due.is_none_or(|d| now >= d)
}

/// How soon an add made before the panel answered is tried again.
pub const TRAY_EARLY_RETRY: std::time::Duration = std::time::Duration::from_millis(500);

/// An add that failed only because the panel has not answered yet (Linux at login): it is
/// retried soon and counts as no failure.
pub fn tray_add_early(want: bool, ok: bool, panel_unknown: bool) -> bool {
    want && !ok && panel_unknown
}

/// Whether this failure is the one that ends the backoff (logged once).
pub fn tray_enters_steady_retry(before: u32, after: u32) -> bool {
    before < TRAY_MAX_ATTEMPTS && after == TRAY_MAX_ATTEMPTS
}

/// A notification area operation for adding the icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayOp {
    Add,
    Modify,
}

/// The operations to try, in order, to get the icon up. When it is added, or an earlier add failed
/// (it may have timed out after succeeding), a modify goes first: success means it exists, and a
/// duplicate add is never made.
pub fn tray_add_order(added: bool, add_unsure: bool) -> &'static [TrayOp] {
    if added || add_unsure {
        &[TrayOp::Modify, TrayOp::Add]
    } else {
        &[TrayOp::Add]
    }
}

/// The failure count after an attempt: cleared by a success.
pub fn tray_failures_after(failures: u32, ok: bool) -> u32 {
    if ok {
        0
    } else {
        failures.saturating_add(1)
    }
}

/// The AppUserModelID of Termurion: the taskbar groups its windows and shows its icon under this id.
pub const APP_USER_MODEL_ID: &str = "Termurion.Terminal";

/// Sets the process AppUserModelID; before the first window. A refusal is ignored (the taskbar then
/// groups by exe path, as it would have).
#[cfg(windows)]
pub fn set_app_user_model_id() {
    let id: Vec<u16> = APP_USER_MODEL_ID.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `id` is NUL-terminated and outlives the call.
    unsafe { windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(id.as_ptr()) };
}

/// Termurion's icon (docs/assets/termurion/termurion-icon-*.png) as RGBA pixels: the 16 px art for
/// `size` 16 and the 32 px art otherwise. Empty if the embedded art cannot be decoded.
pub fn tray_icon_rgba(size: u32) -> Vec<u8> {
    icon_rgba(size).0
}

/// The menu bar status item's picture (macOS): Termurion's mark as a black shape on clear, `side`
/// pixels square, the ring tilted around the sun with its moon. AppKit tints it for a light or dark bar.
pub fn tray_template_rgba(side: u32) -> Vec<u8> {
    let n = side as f32;
    let (c, tilt) = (n / 2.0, (-24f32).to_radians());
    let (rx, ry, stroke) = (n * 0.44, n * 0.2, (n * 0.075).max(1.0));
    let sun = n * 0.17;
    // The moon sits on the ring, up and to the right of the sun.
    let (mu, mv) = (rx * 0.35f32.cos(), -ry * 0.35f32.sin());
    let (moon_x, moon_y) = (c + mu * tilt.cos() - mv * tilt.sin(), c + mu * tilt.sin() + mv * tilt.cos());
    let inside = |x: f32, y: f32| -> bool {
        let (dx, dy) = (x - c, y - c);
        if dx.hypot(dy) <= sun || (x - moon_x).hypot(y - moon_y) <= n * 0.08 {
            return true;
        }
        // The ring: distance from the tilted ellipse, scaled to the stroke.
        let (u, v) = (dx * tilt.cos() + dy * tilt.sin(), -dx * tilt.sin() + dy * tilt.cos());
        let r = ((u / rx).powi(2) + (v / ry).powi(2)).sqrt();
        let near = (r - 1.0).abs() * ry.min(rx);
        // A gap around the sun keeps the ring from melting into it.
        near <= stroke / 2.0 && dx.hypot(dy) > sun + stroke
    };
    // 4x4 samples per pixel for smooth edges.
    let mut out = Vec::with_capacity((side * side * 4) as usize);
    for py in 0..side {
        for px in 0..side {
            let hits = (0..16).filter(|i| inside(px as f32 + (i % 4) as f32 / 4.0 + 0.125, py as f32 + (i / 4) as f32 / 4.0 + 0.125)).count();
            out.extend_from_slice(&[0, 0, 0, (hits * 255 / 16) as u8]);
        }
    }
    out
}

/// The status item's picture as PNG bytes; empty if it could not be encoded.
pub fn tray_template_png(side: u32) -> Vec<u8> {
    let mut png = Vec::new();
    let ok = image::RgbaImage::from_raw(side, side, tray_template_rgba(side)).is_some_and(|img| img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).is_ok());
    if ok { png } else { Vec::new() }
}

/// Termurion's icon for a window's title bar and taskbar button (the 48 px art).
pub fn window_icon() -> Option<winit::window::Icon> {
    let (rgba, side) = icon_rgba(48);
    winit::window::Icon::from_rgba(rgba, side, side).ok()
}

/// The pixels and side of the art nearest `size`: 16, 32 or 48 px.
pub fn icon_rgba(size: u32) -> (Vec<u8>, u32) {
    let png: &[u8] = match size {
        0..=16 => include_bytes!("../docs/assets/termurion/termurion-icon-16.png"),
        17..=32 => include_bytes!("../docs/assets/termurion/termurion-icon-32.png"),
        _ => include_bytes!("../docs/assets/termurion/termurion-icon-48.png"),
    };
    match image::load_from_memory_with_format(png, image::ImageFormat::Png) {
        Ok(img) => {
            let rgba = img.into_rgba8();
            let side = rgba.width();
            (rgba.into_raw(), side)
        }
        Err(_) => (Vec::new(), 0),
    }
}

/// What the reopen (a dock click with no preference handling it) does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reopen<T> {
    Focus(T),
    NewWindow,
    Nothing,
}

/// The reopen's target among `states` (id, Some(shown) for a hotkey window, on screen): the last
/// window comes forward unless it is a hidden hotkey window (the preference says "Don't do
/// anything special"); with no window on screen a new one opens.
pub fn reopen_target<T: Copy + PartialEq>(last: Option<T>, states: &[(T, Option<bool>, bool)]) -> Reopen<T> {
    if let Some(w) = last
        && states.iter().any(|(id, h, _)| *id == w && *h != Some(false)) {
            return Reopen::Focus(w);
        }
    if states.iter().all(|(_, _, on)| !on) {
        Reopen::NewWindow
    } else {
        Reopen::Nothing
    }
}

const PANEL_PREFIX: &str = "tray-panel:";

/// The tray menu entries for windows outside the terminal list (Settings, chat, panels):
/// (menu id, title) from (window id, title).
pub fn tray_panel_items(panels: &[(u64, String)]) -> Vec<(String, String)> {
    panels.iter().map(|(id, t)| (format!("{PANEL_PREFIX}{id}"), if t.is_empty() { "Termurion".to_string() } else { t.clone() })).collect()
}

/// The window id of a tray panel menu id.
pub fn tray_panel_pick(id: &str) -> Option<u64> {
    id.strip_prefix(PANEL_PREFIX)?.parse().ok()
}

/// What a click on the icon does (`HKC:362-402`, `dockIconClicked`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockClick {
    /// Every open hotkey window hides.
    HideHotkeyWindows,
    /// These profiles' hotkey windows show.
    Show(Vec<String>),
    /// Nothing happened: the platform's default reopen runs (the last window comes forward,
    /// or a new one opens).
    Unhandled,
}

/// The dock click decision: a visible hotkey window hides them all; otherwise each profile
/// (guid, its "HotKey Window Dock Click Action") may show its window.
pub fn dock_click(visible_hotkey_windows: usize, profiles: &[(String, i64)], visible_terminal_windows: usize) -> DockClick {
    if visible_hotkey_windows > 0 {
        return DockClick::HideHotkeyWindows;
    }
    let show: Vec<String> = profiles.iter().filter(|(_, a)| *a == DOCK_ALWAYS_SHOW || (*a == DOCK_SHOW_IF_NONE && visible_terminal_windows == 0)).map(|(g, _)| g.clone()).collect();
    if show.is_empty() {
        DockClick::Unhandled
    } else {
        DockClick::Show(show)
    }
}

#[cfg(test)]
mod tests {
    /// Review R4: an add before the panel's first answer is early, not a failure, and the
    /// failure banner goes once the icon is up.
    #[test]
    fn an_early_add_is_no_failure() {
        assert!(tray_add_early(true, false, true));
        assert!(!tray_add_early(true, false, false), "a real failure counts");
        assert!(!tray_add_early(true, true, true));
        assert!(!tray_add_early(false, false, true), "a remove is never early");
        let src = include_str!("app/presence_ui.rs");
        let tick = src.split("fn tray_tick").nth(1).unwrap().split("\n    }\n").next().unwrap();
        let early = tick.find("presence::tray_add_early(").expect("the early case is decided");
        assert!(early < tick.find("tray_failures_after(").unwrap() && early < tick.find("self.banners.set_clearing(\"tray\"").unwrap(), "before any count or banner");
        let reset = tick.find("self.tray_failures = 0;").unwrap();
        assert!(tick[reset..].contains("self.banners.clear(\"tray\")"), "the stale banner goes when the icon is up");
    }

    use super::*;

    /// The bundle template, filled, is a plist that names Termurion and no iTerm2.
    #[test]
    fn the_mac_bundle_plist_names_termurion() {
        let text = include_str!("../packaging/macos/Info.plist.in")
            .replace("@VERSION@", "1.2.3")
            .replace("@SHORT_VERSION@", "1.2")
            .replace("@BUNDLE_ID@", MAC_BUNDLE_ID);
        let v = plist::Value::from_reader_xml(text.as_bytes()).expect("parses");
        let d = v.as_dictionary().unwrap();
        assert_eq!(d.get("CFBundleIdentifier").and_then(|v| v.as_string()), Some(MAC_BUNDLE_ID));
        assert_eq!(d.get("CFBundleExecutable").and_then(|v| v.as_string()), Some("termurion"));
        let mut usage = 0;
        for (k, val) in d {
            if k.ends_with("UsageDescription") {
                let s = val.as_string().unwrap();
                assert!(s.contains("Termurion") && !s.contains("iTerm2"), "{k}: {s}");
                usage += 1;
            }
        }
        assert!(usage >= 17, "fourteen plus three folder keys, got {usage}");
        for k in ["NSDesktopFolderUsageDescription", "NSDocumentsFolderUsageDescription", "NSDownloadsFolderUsageDescription"] {
            assert!(d.contains_key(k), "{k}");
        }
    }

    /// Every window gets Termurion's icon, not the default one: the terminal windows (made in
    /// three places) and the egui windows.
    #[test]
    fn every_window_gets_the_termurion_icon() {
        assert!(window_icon().is_some(), "the embedded art decodes");
        let read = |p: &str| std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(p)).unwrap();
        for p in ["src/app/mod.rs", "src/app/windows_ui.rs", "src/app/transparency_ui.rs", "src/egui_host.rs"] {
            assert!(read(p).contains("with_window_icon(crate::presence::window_icon())"), "{p} sets the icon");
        }
    }

    /// `AD:3756-3765` (`updateProcessType`).
    #[test]
    fn ui_element_follows_iterm2() {
        assert!(!is_ui_element(false, false, 2, 0));
        assert!(!is_ui_element(false, true, 2, 2));
        assert!(is_ui_element(true, false, 2, 0));
        assert!(!is_ui_element(true, true, 2, 1));
        assert!(is_ui_element(true, true, 2, 2));
        // `allWithBlock` is true on an empty list.
        assert!(is_ui_element(true, true, 0, 0));
    }

    /// `PT:1026-1047`, with pre-flight B5 and B6.
    /// The tray menu is owned by the current terminal window, else by the notification window (a
    /// top-level window since 96f2a4a), so it opens with no window made yet (UI element mode).
    #[test]
    fn tray_menu_owner_falls_back_to_the_notify_window() {
        assert_eq!(tray_menu_owner(Some(7), Some(9)), Some(7));
        assert_eq!(tray_menu_owner(None, Some(9)), Some(9));
        assert_eq!(tray_menu_owner(None, None), None);
        assert_eq!(tray_menu_owner(Some(0), Some(9)), Some(9));
    }

    /// macOS opens the menu at the status item, Windows on its own window as before.
    #[test]
    fn tray_menu_opens_at_the_status_item_on_macos() {
        assert_eq!(tray_menu_anchor(true, Some(7), Some(9)), Some(9));
        assert_eq!(tray_menu_anchor(true, Some(7), None), Some(7));
        assert_eq!(tray_menu_anchor(false, Some(7), Some(9)), Some(7));
        assert_eq!(tray_menu_anchor(false, None, Some(9)), Some(9));
    }

    /// The status item's picture is a template: black only, with a shape, and clear corners.
    #[test]
    fn tray_template_is_a_black_shape_on_clear() {
        let px = tray_template_rgba(36);
        assert_eq!(px.len(), 36 * 36 * 4);
        assert!(px.chunks(4).all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0), "only alpha carries the shape");
        let solid = px.chunks(4).filter(|p| p[3] > 200).count();
        assert!(solid > 36 * 36 / 12 && solid < 36 * 36 / 2, "{solid} solid pixels");
        assert_eq!(px[3], 0, "the corner is clear");
        let centre = ((18 * 36 + 18) * 4 + 3) as usize;
        assert_eq!(px[centre], 255, "the sun is in the middle");
        assert!(tray_template_png(36).starts_with(b"\x89PNG"));
    }

    #[test]
    fn window_look_follows_iterm2() {
        let l = |tool_window, skip_taskbar| Look { tool_window, skip_taskbar };
        assert_eq!(window_look(true, None, false), l(true, true));
        assert_eq!(window_look(false, None, false), l(false, false));
        // An open hotkey window: no taskbar button, in Alt+Tab.
        assert_eq!(window_look(false, Some(true), false), l(false, true));
        assert_eq!(window_look(false, Some(true), true), l(true, true));
        // A hidden one is cloaked and out of Alt+Tab already: its style never toggles (B5).
        assert_eq!(window_look(false, Some(false), false), l(false, true));
        assert_eq!(window_look(false, Some(false), true), l(false, true));
        assert_eq!(window_look(true, Some(true), false), l(true, true));
        assert_eq!(window_look(true, Some(false), false), l(true, true));
    }

    /// An Accessory window never gets its taskbar button back (B6).
    #[test]
    fn accessory_keeps_its_skip() {
        assert_eq!(with_accessory(window_look(false, None, false), true), Look { tool_window: false, skip_taskbar: true });
        assert_eq!(with_accessory(window_look(false, None, false), false), Look { tool_window: false, skip_taskbar: false });
    }

    /// Only a window with a taskbar button flips its style with a hide and show (B5).
    #[test]
    fn restyle_hides_only_a_regular_visible_window() {
        assert!(restyle_needs_reshow(false, true));
        assert!(!restyle_needs_reshow(true, true));
        assert!(!restyle_needs_reshow(false, false));
    }

    /// Next Window skips an open hotkey window under the exclusion (P6).
    #[test]
    fn cycling_skips_follow_the_setting() {
        assert!(cycling_skips(Some(false), false));
        assert!(!cycling_skips(Some(true), false));
        assert!(cycling_skips(Some(true), true));
        assert!(!cycling_skips(None, true));
    }

    /// `APV:251-262`.
    #[test]
    fn exclude_warning_follows_iterm2() {
        assert_eq!(EXCLUDE_WARNING, "When Termurion is excluded from the taskbar, you can always get back to Settings using the notification area icon. Look for a Termurion icon on the right side of your taskbar.");
        assert_eq!(EXCLUDE_ACTION, "Exclude From Taskbar and Alt+Tab Switcher");
        assert_eq!(CANCEL, "Cancel");
        assert_eq!(EXCLUDE_HEADING, "Warning");
        assert_eq!(UI_ELEMENT_KEY, "HideFromDockAndAppSwitcher");
        assert_eq!(REQUIRES_HOTKEYS_KEY, "UIElementRequiresHotkeys");
        assert_eq!(EXCLUDED_FROM_CYCLING_KEY, "HotkeyWindowsExcludedFromCycling");
    }

    /// `AD:1846-1880`.
    #[test]
    fn tray_items_follow_iterm2() {
        assert_eq!(
            TRAY_ITEMS,
            [("New Window", "newWindow:"), ("Settings", "showPrefWindow:"), ("Bring All Windows to Front", "arrangeInFront:"), ("Buried Sessions", "buried"), ("Check For Updates", "checkForUpdatesFromMenu:"), ("Main Menu", "main"), ("Quit Termurion", "terminate:")]
        );
        for (_, sel) in TRAY_ITEMS.iter().filter(|(_, s)| s.ends_with(':')) {
            assert!(crate::menus::items().iter().any(|i| i.selector == *sel), "{sel}");
        }
        assert_eq!(STATUS_BAR_ICON_KEY, "StatusBarIcon");
        assert_eq!(TRAY_TIP, "Termurion");
    }

    /// `HKC:362-402`.
    #[test]
    fn dock_click_follows_iterm2() {
        let p = |g: &str, a| (g.to_string(), a);
        assert_eq!(dock_click(1, &[p("a", 1)], 3), DockClick::HideHotkeyWindows);
        let three = [p("a", DOCK_DO_NOT_SHOW), p("b", DOCK_ALWAYS_SHOW), p("c", DOCK_SHOW_IF_NONE)];
        assert_eq!(dock_click(0, &three, 1), DockClick::Show(vec!["b".into()]));
        assert_eq!(dock_click(0, &three, 0), DockClick::Show(vec!["b".into(), "c".into()]));
        assert_eq!(dock_click(0, &[p("a", 0)], 0), DockClick::Unhandled);
        assert_eq!(dock_click(0, &[], 0), DockClick::Unhandled);
    }

    /// `APP:979-993`: the icon exists only in UI-element mode AND with `StatusBarIcon` on.
    #[test]
    fn tray_wanted_follows_iterm2() {
        assert!(tray_wanted(true, true));
        assert!(!tray_wanted(true, false));
        assert!(!tray_wanted(false, true));
        assert!(!tray_wanted(false, false));
    }

    /// A failed add leaves the icon off, so the next pass tries again (task 9 review 1).
    #[test]
    fn tray_retries_a_failed_add() {
        assert!(!tray_settle(true, false, false), "failed add stays off");
        assert!(tray_settle(true, false, true));
        assert!(tray_settle(false, true, false), "failed remove stays on");
        assert!(!tray_settle(false, true, true));
        // A pass changes something only while the wanted and actual states differ.
        assert!(tray_changes(true, false));
        assert!(!tray_changes(true, true));
    }

    /// TWEAKS 8: while resident the icon is tried at once, retried on a growing delay a bounded
    /// number of times, and a TaskbarCreated starts over.
    #[test]
    fn tray_retry_is_bounded_and_backs_off() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        // Nothing to do when the icon is as wanted.
        assert!(!tray_attempt_due(true, true, 0, None, t0));
        // A first attempt needs no wait.
        assert!(tray_attempt_due(true, false, 0, None, t0));
        // After a failure the attempt waits for its due time.
        let due = t0 + tray_retry_delay(1).unwrap();
        assert!(!tray_attempt_due(true, false, 1, Some(due), t0));
        assert!(tray_attempt_due(true, false, 1, Some(due), due));
        // The delay grows and is capped; the retries end.
        assert!(tray_retry_delay(2).unwrap() > tray_retry_delay(1).unwrap());
        assert_eq!(tray_retry_delay(TRAY_MAX_ATTEMPTS - 1), Some(Duration::from_secs(30)));
        // TWEAKS 8 review I3: never give up; past the backoff it stays at 30 s.
        assert_eq!(tray_retry_delay(TRAY_MAX_ATTEMPTS), Some(Duration::from_secs(30)));
        assert_eq!(tray_retry_delay(500), Some(Duration::from_secs(30)));
        assert_eq!(tray_retry_delay(0), None);
        assert!(tray_attempt_due(true, false, TRAY_MAX_ATTEMPTS + 40, None, t0), "still retrying while resident with no icon");
        assert!(!tray_attempt_due(true, false, TRAY_MAX_ATTEMPTS + 40, Some(t0 + Duration::from_secs(30)), t0));
        // The steady retry is logged once, on the pass that enters it.
        assert!(!tray_enters_steady_retry(TRAY_MAX_ATTEMPTS - 2, TRAY_MAX_ATTEMPTS - 1));
        assert!(tray_enters_steady_retry(TRAY_MAX_ATTEMPTS - 1, TRAY_MAX_ATTEMPTS));
        assert!(!tray_enters_steady_retry(TRAY_MAX_ATTEMPTS, TRAY_MAX_ATTEMPTS + 1));
        assert!(!tray_enters_steady_retry(TRAY_MAX_ATTEMPTS, 0));
        // A result counts or clears the failures.
        assert_eq!(tray_failures_after(0, false), 1);
        assert_eq!(tray_failures_after(5, true), 0);
    }

    /// TWEAKS 8 review I2: an add that failed or timed out may have succeeded, so the next try is a
    /// modify first, then an add.
    #[test]
    fn tray_add_tries_modify_first_when_the_add_is_unsure() {
        assert_eq!(tray_add_order(false, false), &[TrayOp::Add]);
        assert_eq!(tray_add_order(false, true), &[TrayOp::Modify, TrayOp::Add], "after a failed add");
        assert_eq!(tray_add_order(true, false), &[TrayOp::Modify, TrayOp::Add], "already added");
    }

    /// TWEAKS 8: the icon for the tray is Termurion's art, the right size, not blank.
    #[test]
    fn tray_icon_is_the_logo() {
        let px = tray_icon_rgba(32);
        assert_eq!(px.len(), 32 * 32 * 4);
        assert_eq!(px[3], 0, "the corner is clear");
        let opaque = px.chunks(4).filter(|p| p[3] == 255).count();
        assert!(opaque > 300, "the art is drawn");
        assert_eq!(tray_icon_rgba(16).len(), 16 * 16 * 4, "the 16 px art for 16");
    }

    /// TWEAKS 8: the menu opens with a way to a window, and ends with Quit.
    #[test]
    fn tray_menu_offers_new_window_and_quit() {
        assert_eq!(TRAY_ITEMS[0], ("New Window", "newWindow:"));
        assert_eq!(TRAY_ITEMS[TRAY_ITEMS.len() - 1], ("Quit Termurion", "terminate:"));
    }

    /// iTerm2's reopen (`AD:946-952`): the last window comes forward, never a hidden hotkey
    /// window ("Don't do anything special"); with nothing on screen a window opens.
    #[test]
    fn reopen_never_shows_a_hidden_hotkey_window() {
        // (id, Some(shown) for a hotkey window, on screen)
        let hidden_hotkey = [(1u32, Some(false), false)];
        assert_eq!(reopen_target(Some(1), &hidden_hotkey), Reopen::NewWindow);
        assert_eq!(reopen_target(None, &hidden_hotkey), Reopen::NewWindow);
        let with_regular = [(1u32, Some(false), false), (2, None, true)];
        assert_eq!(reopen_target(Some(1), &with_regular), Reopen::Nothing, "a window is already on screen");
        assert_eq!(reopen_target(Some(2), &with_regular), Reopen::Focus(2));
        let minimized = [(3u32, None, false)];
        assert_eq!(reopen_target(Some(3), &minimized), Reopen::Focus(3));
        assert_eq!(reopen_target(Some(9), &minimized), Reopen::NewWindow);
        let shown_hotkey = [(4u32, Some(true), true)];
        assert_eq!(reopen_target(Some(4), &shown_hotkey), Reopen::Focus(4));
    }

    /// Windows that left the taskbar (Settings, chat, panels) are in the tray menu too.
    #[test]
    fn tray_lists_panel_windows() {
        let items = tray_panel_items(&[(7, "Settings".to_string()), (9, "Chat".to_string())]);
        assert_eq!(items.len(), 2);
        assert_eq!(tray_panel_pick(&items[1].0), Some(9));
        assert_eq!(tray_panel_pick("window-3"), None);
        assert_eq!(tray_panel_pick("tray-panel:x"), None);
    }

    /// A style flip keeps the window's state (Task 8 review): minimized stays minimized,
    /// maximized stays maximized, the focused window keeps its activation.
    #[test]
    fn reshow_keeps_the_window_state() {
        assert_eq!(reshow_command(true, false, false), Reshow::MinimizedNoActivate);
        assert_eq!(reshow_command(true, true, true), Reshow::MinimizedNoActivate);
        assert_eq!(reshow_command(false, true, false), Reshow::Maximized);
        assert_eq!(reshow_command(false, true, true), Reshow::Maximized);
        assert_eq!(reshow_command(false, false, true), Reshow::Show);
        assert_eq!(reshow_command(false, false, false), Reshow::ShowNoActivate);
    }
}
