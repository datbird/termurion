//! The menu bar stays off a Minimal or Compact window on every path that attaches one. The bar
//! flashed into view while a window was resized: a bar attached behind the app's remembered "it is
//! hidden" note (a window recreated for transparency, a rebuild) sat under the client, and each
//! resize's non-client repaint made muda draw it over the client until the next frame.

use super::menu_needs_change;
#[cfg(windows)] // test file: real windows
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow};

/// Source of a file without its test modules.
fn live(src: &str) -> &str {
    src.split("#[cfg(test)]").next().unwrap()
}

/// The text of `fn_name`'s body: up to the next function at the same indent.
fn body<'a>(src: &'a str, head: &str) -> &'a str {
    let rest = src.split(head).nth(1).unwrap_or_else(|| panic!("{head} is gone"));
    rest.split("\n    pub(super) fn ").next().unwrap().split("\n    fn ").next().unwrap()
}

#[test]
fn the_window_is_asked_never_a_remembered_note() {
    let chrome = live(include_str!("chrome_ui.rs"));
    let sync = body(chrome, "pub(super) fn sync_menu_hidden");
    assert!(sync.contains("menu_attached(hwnd)"), "sync reads what the window has");
    assert!(!sync.contains("self.menu_hidden"), "no remembered hidden flag decides it");
    for (name, src) in [("mod.rs", include_str!("mod.rs")), ("windows_ui.rs", include_str!("windows_ui.rs")), ("chrome_ui.rs", include_str!("chrome_ui.rs"))] {
        assert!(!src.contains("menu_hidden:") && !src.contains("self.menu_hidden") && !src.contains("s.menu_hidden"), "{name} keeps no hidden flag");
    }
}

#[test]
fn a_built_bar_is_hidden_as_it_attaches() {
    let menu = live(include_str!("menu.rs"));
    let install = body(menu, "pub(super) fn install_menus");
    assert!(install.contains("self.want_menu_hidden()"), "install_menus passes what the window wants");
    let helper = include_str!("../platform/windows/chrome.rs").split("pub fn replace_menu_bar").nth(1).unwrap().split("\n}\n").next().unwrap();
    assert!(helper.contains("hide_for_hwnd"), "the helper hides the new bar itself");
}

#[test]
fn a_resize_settles_the_bar() {
    let m = include_str!("mod.rs");
    let resized = m.split("WindowEvent::Resized(size) =>").nth(1).unwrap().split("WindowEvent::ScaleFactorChanged").next().unwrap();
    assert!(resized.contains("self.sync_menu_hidden()"));
}

#[test]
fn a_bar_is_changed_only_when_the_window_differs_from_what_is_wanted() {
    assert!(menu_needs_change(true, true), "attached but to be hidden");
    assert!(menu_needs_change(false, false), "detached but to be shown");
    assert!(!menu_needs_change(true, false));
    assert!(!menu_needs_change(false, true));
}

#[cfg(windows)] // test file: real windows
fn window() -> isize {
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    // SAFETY: a hidden window of the system's STATIC class on this thread, destroyed by the test.
    let w = unsafe { CreateWindowExW(0, class.as_ptr(), std::ptr::null(), 0, 0, 0, 10, 10, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
    assert!(!w.is_null());
    w as isize
}

#[cfg(windows)] // test file: real windows
fn bar() -> muda::Menu {
    let m = muda::Menu::new();
    let shell = muda::Submenu::new("Shell", true);
    shell.append(&muda::MenuItem::new("New Window", true, None)).unwrap();
    m.append(&shell).unwrap();
    m
}

#[test]
#[cfg(windows)] // a real HWND and muda's Win32 bar
fn the_window_reports_its_own_bar() {
    use super::menu_attached;
    let w = window();
    assert!(!menu_attached(w));
    let b = bar();
    unsafe { b.init_for_hwnd(w) }.unwrap();
    assert!(menu_attached(w), "a bar attached by anyone is seen");
    super::hide_menu(&b, w).unwrap();
    assert!(!menu_attached(w));
    drop(b);
    unsafe { DestroyWindow(w as _) };
}

/// HC-W4: a see-through window on Windows has no redirection bitmap, so the native bar (drawn with
/// GDI in the non-client area) cannot show: the row was clear. Its bar is the one drawn in the
/// window, as on Linux, and the native one is kept hidden.
#[test]
fn a_see_through_windows_window_draws_its_own_bar() {
    use super::bar_in_window;
    assert!(bar_in_window(true, false, false), "Linux always draws its bar");
    assert!(bar_in_window(true, false, true));
    assert!(!bar_in_window(false, true, false), "an opaque Windows window keeps the native bar");
    assert!(bar_in_window(false, true, true), "a see-through Windows window draws its own");
    assert!(!bar_in_window(false, false, true), "macOS has the screen's bar");
    let ui = live(include_str!("menu_bar_ui.rs"));
    assert!(body(ui, "pub(super) fn bar_strip").contains("self.in_window_bar()"));
    assert!(body(ui, "pub(super) fn bar_event").contains("self.in_window_bar()"));
    let chrome = live(include_str!("chrome_ui.rs"));
    assert!(body(chrome, "pub(super) fn sync_menu_hidden").contains("self.native_bar_hidden()"));
    let install = body(live(include_str!("menu.rs")), "pub(super) fn install_menus");
    assert!(install.contains("self.want_menu_hidden() || self.in_window_bar()"), "a bar built for such a window attaches hidden");
}

/// R1 I4: a page is a child window, which covers whatever the scene draws, so while the in-window
/// bar has a menu open the pages step aside (as for the suggestions list), and on a Windows window
/// with no native bar Alt tapped alone pops the whole menu natively (DefWindowProc has no menu to
/// activate there). F10 goes to the session, in every window type.
#[test]
fn an_open_bar_menu_is_never_under_a_page() {
    let app = live(include_str!("browser_app.rs"));
    let show = app.split("fn show_browser_view(").nth(1).unwrap();
    // Split: the show-or-hide scan reads this file and takes a whole call for a window's.
    assert!(show.contains(concat!("v.set_", "visible(super::menu_bar_ui::page_shown(bv.bar.keys && !bv.bar.suggestions.is_empty(), bar_menu_open));")), "pages step aside while a bar menu is open");
    assert!(body(app, "pub(super) fn place_browser_views").contains("self.bar_menu_open()"));
    let ui = live(include_str!("menu_bar_ui.rs"));
    assert!(body(ui, "pub(super) fn bar_menu_open").contains("g.bar.busy()"));
    let chrome = live(include_str!("chrome_ui.rs"));
    let key = body(chrome, "pub(super) fn bar_menu_key");
    assert!(!key.contains("NamedKey::F10") && key.contains("self.bar_alt.key(") && key.contains("crate::platform::chrome::popup("));
    assert!(key.contains("crate::platform::IS_WINDOWS && self.in_window_bar()"), "only where the native bar is gone");
}

/// R2 N1 and N6: the in-window bar's Alt tap follows the caption's `KeyMenu` rules (one class):
/// a mouse press, Shift or Ctrl held, another key or a lost focus cancels it; a synthetic key (the
/// held modifiers winit replays when the window gets the focus, as after Alt+Tab back) is never
/// a tap; F10 never pops the menu, it goes to the session (mc and htop need it, as in Windows
/// Terminal).
#[test]
fn the_bar_alt_tap_has_the_key_menu_rules() {
    use super::BarAltTap;
    let tap = |steps: &[(&str, bool)]| {
        let mut t = BarAltTap::default();
        let mut popped = false;
        for (step, flag) in steps {
            popped = match *step {
                "alt_down" => t.key(true, true, false, *flag, false),
                "alt_up" => t.key(true, false, false, *flag, false),
                "alt_down_held_mod" => t.key(true, true, false, false, true),
                "other_down" => t.key(false, true, false, false, false),
                "f10" => t.key(false, true, false, false, false),
                "press" => {
                    t.pointer();
                    false
                }
                "blur" => {
                    t.focus_lost();
                    false
                }
                _ => unreachable!(),
            };
        }
        popped
    };
    assert!(tap(&[("alt_down", false), ("alt_up", false)]), "Alt alone pops");
    assert!(!tap(&[("alt_down", false), ("press", false), ("alt_up", false)]), "Alt+click is not a tap");
    assert!(!tap(&[("alt_down_held_mod", false), ("alt_up", false)]), "Shift or Ctrl held");
    assert!(!tap(&[("alt_down", false), ("other_down", false), ("alt_up", false)]), "an Alt chord");
    assert!(!tap(&[("alt_down", true), ("alt_up", false)]), "Alt+Tab back: the replayed press is synthetic");
    assert!(!tap(&[("alt_down", false), ("blur", false), ("alt_up", false)]), "focus lost between");
    assert!(!tap(&[("f10", false)]), "F10 goes to the session");
    assert!(!tap(&[("alt_down", false), ("alt_up", true)]), "a synthetic release never pops");
    // The app feeds it every press, before the bar or anything else can take it, and the focus
    // loss, and passes F10 on.
    let m = live(include_str!("mod.rs"));
    let press = m.find("WindowEvent::MouseInput { state: ElementState::Pressed, .. }) {\n            self.bar_alt.pointer();").expect("every press cancels the tap");
    assert!(press < m.find("if self.bar_event(&event) {").unwrap(), "before the bar takes its own presses");
    assert!(m.contains("self.bar_alt.focus_lost();"));
    assert!(m.contains("self.bar_menu_key(&event, is_synthetic);\n                self.key(&event, event_loop);"), "every key still reaches the session");
}
