//! The menu bar and pop-up menus on macOS. One bar serves the whole screen, so a focused window's
//! bar becomes the app's (`bar_focused`). Window border, corners and the theme guard have no
//! meaning here and come from the shared Unix no-ops.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use muda::ContextMenu;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSEventModifierFlags, NSMenu, NSMenuItem, NSView};
use objc2_foundation::NSString;

use crate::platform::Unsupported;

pub use super::super::unix::chrome::{Lift, guard_theme, install_menu_tips, invisible_top_bottom, set_border, set_corners, shift_down, theme_reset_handled};

type SavedConflict = (Retained<NSMenuItem>, Retained<NSString>, NSEventModifierFlags);

thread_local! {
    /// Non-Web menu item key equivalents temporarily cleared while the Web menu is shown, keyed by `Menu::ns_menu() as usize`.
    static WEB_CONFLICTS: RefCell<HashMap<usize, Vec<SavedConflict>>> = RefCell::new(HashMap::new());
}

/// The bar is the screen's, not a strip in the window.
pub const IN_WINDOW_BAR: bool = false;

pub const MENU_ALTERNATES: bool = true;

/// muda has no alternate items, so AppKit's are set on the items of the bar itself.
pub fn mark_option_alternates(menu: &muda::Menu, under: &str, is_pair: fn(&str, &str) -> bool) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    // The menu is alive for the call and this is the main thread.
    let root: &NSMenu = unsafe { &*(menu.ns_menu() as *const NSMenu) };
    for item in root.itemArray() {
        if item.title().to_string() == under
            && let Some(sub) = item.submenu()
        {
            mark_alternates_in(&sub, is_pair);
        }
    }
}

fn mark_alternates_in(menu: &NSMenu, is_pair: fn(&str, &str) -> bool) {
    let items = menu.itemArray().to_vec();
    for sub in items.iter().filter_map(|i| i.submenu()) {
        mark_alternates_in(&sub, is_pair);
    }
    let titles: Vec<String> = items.iter().map(|i| i.title().to_string()).collect();
    for i in crate::platform::chrome::alternate_pairs(&titles, is_pair) {
        items[i - 1].setKeyEquivalentModifierMask(NSEventModifierFlags::empty());
        items[i].setKeyEquivalentModifierMask(NSEventModifierFlags::Option);
        items[i].setAlternate(true);
    }
}

/// AppKit draws each item's shortcut from its key equivalent.
pub const NATIVE_ACCELERATORS: bool = true;

/// A bar was handed to the app at least once.
static BAR_SET: AtomicBool = AtomicBool::new(false);

/// The menu (its NSMenu address) that is the app's main menu now.
static CURRENT: AtomicUsize = AtomicUsize::new(0);

const OFF_MAIN: &str = "AppKit menus can only be used on the main thread.";

pub fn available() -> Result<(), Unsupported> {
    Ok(())
}

/// The screen has one bar and macOS hides it in full screen itself: no meaning to do here.
pub fn hide_menu(_menu: &muda::Menu, _view: isize) -> Result<(), String> {
    Ok(())
}

/// See `hide_menu`.
pub fn show_menu(_menu: &muda::Menu, _view: isize) -> Result<(), String> {
    Ok(())
}

pub fn menu_attached(_view: isize) -> bool {
    BAR_SET.load(Ordering::Relaxed)
}

/// AppKit follows the system appearance; the bar has no theme of its own to set.
pub fn apply_menu_theme(_view: isize, _forced: Option<bool>, _high_contrast: bool, _bar: Option<&muda::Menu>) -> Result<(), String> {
    Ok(())
}

/// Makes `menu` the screen's bar, then drops the earlier one: a menu dropped while it is still the
/// app's main menu would take the bar away.
pub fn replace_menu_bar(earlier: Option<muda::Menu>, menu: &muda::Menu, _view: isize, _hide: bool) -> Result<(), String> {
    if MainThreadMarker::new().is_none() {
        return Err(OFF_MAIN.to_string());
    }
    if let Some(m) = &earlier {
        WEB_CONFLICTS.with(|c| c.borrow_mut().remove(&(m.ns_menu() as usize)));
    }
    menu.init_for_nsapp();
    CURRENT.store(menu.ns_menu() as usize, Ordering::Relaxed);
    drop(earlier);
    BAR_SET.store(true, Ordering::Relaxed);
    Ok(())
}

/// The window that came to the front hands its bar to the screen.
pub fn bar_focused(menu: &muda::Menu) {
    // Only when another window's bar is the app's: a focus gain on the same bar changes nothing.
    if MainThreadMarker::new().is_some() && CURRENT.swap(menu.ns_menu() as usize, Ordering::Relaxed) != menu.ns_menu() as usize {
        menu.init_for_nsapp();
    }
}

/// Termurion's Help menu gets AppKit's search field. Needs the bar attached first.
pub fn adopt_help_menu(sub: &muda::Submenu) {
    if MainThreadMarker::new().is_some() {
        sub.set_as_help_menu_for_nsapp();
    }
}

pub fn services_item() -> Option<muda::PredefinedMenuItem> {
    MainThreadMarker::new()?;
    Some(muda::PredefinedMenuItem::services(None))
}

pub fn claim_key_equivalents(view: isize, route: std::sync::Arc<std::sync::RwLock<crate::keyroute::Snapshot>>) -> Result<(), String> {
    super::key_claim::install(view, route)
}

/// Cmd-, Cmd-N and Cmd-Q while no window is key (see `key_claim::install_no_window_keys`).
pub fn claim_no_window_keys(run: Box<dyn Fn(String) + Send + Sync>) {
    super::key_claim::install_no_window_keys(run)
}

pub fn forget_key_equivalents(view: isize) {
    super::key_claim::forget(view)
}

fn scan_web_conflicts(menu: &NSMenu, web_keys: &[(String, NSEventModifierFlags)], out: &mut Vec<SavedConflict>) {
    let empty = NSString::from_str("");
    for item in menu.itemArray() {
        let key = item.keyEquivalent();
        let mods = item.keyEquivalentModifierMask();
        let key_str = key.to_string();
        if !key_str.is_empty() && web_keys.iter().any(|(wk, wm)| *wk == key_str && *wm == mods) {
            out.push((item.clone(), key, mods));
            item.setKeyEquivalent(&empty);
            item.setKeyEquivalentModifierMask(NSEventModifierFlags::empty());
        }
        if let Some(sub) = item.submenu() {
            scan_web_conflicts(&sub, web_keys, out);
        }
    }
}

/// Clears conflicting key equivalents on non-Web items before inserting the Web menu (`MainMenuMangler.swift:246-289`).
pub fn prepare_web_menu_show(menu: &muda::Menu, web: &muda::Submenu) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: `web` and `menu` are live muda menus created on the main thread.
    let web_ns: &NSMenu = unsafe { &*(web.ns_menu() as *const NSMenu) };
    let mut web_keys = Vec::new();
    for item in web_ns.itemArray() {
        let key = item.keyEquivalent().to_string();
        if !key.is_empty() {
            web_keys.push((key, item.keyEquivalentModifierMask()));
        }
    }
    if web_keys.is_empty() {
        return;
    }
    let menu_ns: &NSMenu = unsafe { &*(menu.ns_menu() as *const NSMenu) };
    let mut conflicts = Vec::new();
    scan_web_conflicts(menu_ns, &web_keys, &mut conflicts);
    if !conflicts.is_empty() {
        WEB_CONFLICTS.with(|c| c.borrow_mut().insert(menu.ns_menu() as usize, conflicts));
    }
}

/// Restores non-Web key equivalents cleared while the Web menu was visible (`MainMenuMangler.swift:304-309`).
pub fn restore_web_menu_conflicts(menu: &muda::Menu) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    if let Some(conflicts) = WEB_CONFLICTS.with(|c| c.borrow_mut().remove(&(menu.ns_menu() as usize))) {
        for (item, key, mods) in conflicts {
            item.setKeyEquivalent(&key);
            item.setKeyEquivalentModifierMask(mods);
        }
    }
}

/// Drops saved conflict entries when a menu bar is destroyed while the Web menu was visible.
pub fn forget_web_menu_conflicts(menu: &muda::Menu) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    WEB_CONFLICTS.with(|c| c.borrow_mut().remove(&(menu.ns_menu() as usize)));
}

/// Pops the menu up in the window's view. False for a dismissed menu, and also when there is no
/// live view on the main thread (muda would panic on a view with no window).
pub fn popup<M: muda::ContextMenu + ?Sized>(menu: &M, view: isize, position: Option<muda::dpi::Position>) -> bool {
    if view == 0 || MainThreadMarker::new().is_none() {
        return false;
    }
    // The tray menu opens from the menu bar status item, under it.
    if super::status_item::button_view() == Some(view) {
        return super::status_item::pop(view, menu.ns_menu());
    }
    // SAFETY: the app got this pointer from its own live window this call.
    let in_window = unsafe { (*(view as *const NSView)).window().is_some() };
    if !in_window {
        return false;
    }
    // SAFETY: a live NSView of a window, on the main thread.
    unsafe { menu.show_context_menu_for_nsview(view as *const c_void, position) }
}
