//! Leaving the taskbar and Alt+Tab (13g): applies `presence` to every window each loop pass.

use super::*;
use crate::presence::{self, Look, Reshow};
use crate::platform::window::{self as native, Show};

/// Whether the window's actual extended style carries the tool window bit.
fn has_tool_style(hwnd: isize) -> bool {
    native::tool_style(hwnd)
}

/// Sets the tool window bit when it differs from `want`, inside `keep_client` so the client area
/// keeps its size across the caption change (P9). A visible window with a taskbar button is hidden
/// and shown again so the taskbar drops or adds it, in the state it was in (minimized, maximized,
/// focused). A hotkey window is never hidden by this (its focus loss would auto-hide it).
/// Returns whether the style changed.
fn set_tool_style(window: &winit::window::Window, hwnd: isize, want: bool, hotkey: bool) -> bool {
    if has_tool_style(hwnd) == want {
        return false;
    }
    crate::platform::caption::keep_client(hwnd, || native::set_tool_style(hwnd, want));
    if presence::restyle_needs_reshow(hotkey, window.is_visible() != Some(false)) {
        let minimized = native::is_minimized(hwnd);
        let maximized = native::is_maximized(hwnd) && !crate::platform::window::is_full_screen(window);
        let focused = native::is_foreground(hwnd);
        native::show(hwnd, Show::Hide);
        native::show(
            hwnd,
            match presence::reshow_command(minimized, maximized, focused) {
                Reshow::MinimizedNoActivate => Show::ShowMinimizedNoActivate,
                Reshow::Maximized => Show::ShowMaximized,
                Reshow::Show => Show::Show,
                Reshow::ShowNoActivate => Show::ShowAsIs,
            },
        );
    }
    true
}

/// Applies `look` to a terminal window: winit's skip only on a change, the tool style against
/// the window's actual style every pass (winit rewrites the style on its own flag changes).
fn apply_look(window: &winit::window::Window, look: Look, seen: &mut Option<Look>, hotkey: bool) -> bool {
    let mut changed = false;
    // A hotkey window is made without a taskbar button; a regular one with.
    let before = seen.map_or(hotkey, |l| l.skip_taskbar);
    if before != look.skip_taskbar {
        crate::platform::window_style::set_skip_taskbar(window, look.skip_taskbar);
    }
    if let Some(hwnd) = super::menu::hwnd_of(window) {
        changed = set_tool_style(window, hwnd, look.tool_window, hotkey);
    }
    *seen = Some(look);
    changed
}

/// Cached menu bar item evaluation state so unchanged ticks do zero work.
#[derive(Default)]
pub(super) struct MenuBarCache {
    template: String,
    draws_badge: bool,
    status_stamp: u64,
    app_vars_gen: u64,
    dark: bool,
    pushed: bool,
    display: crate::menu_bar_item::Display,
}

impl App {
    /// Each loop pass: whether Termurion is a UI element now, and every window's look. Returns
    /// the UI element value (Task 9's notification area icon follows it).
    pub(super) fn presence_tick(&mut self) -> bool {
        let windows = self.registry.order().len();
        let hotkeys = self.hotkey_windows().len();
        let now = presence::is_ui_element(self.globals.bool(presence::UI_ELEMENT_KEY), self.globals.bool(presence::REQUIRES_HOTKEYS_KEY), windows, hotkeys);
        if self.ui_element_now != now {
            self.ui_element_now = now;
            if let Some(s) = &self.settings {
                s.request_redraw();
            }
        }
        let excluded = self.globals.bool(presence::EXCLUDED_FROM_CYCLING_KEY);
        let look_of = |hotkey: Option<bool>, style: i64| presence::with_accessory(presence::window_look(now, hotkey, excluded), style == crate::frames::ACCESSORY);
        let mut flipped = false;
        // A resident window stays hidden and off the taskbar: no look is applied to it.
        if let (Some(g), false) = (&self.gpu, self.resident) {
            let hotkey = self.hotkey.as_ref().map(|h| h.shown);
            flipped = apply_look(&g.window, look_of(hotkey, self.win_style), &mut self.look_seen, hotkey.is_some());
        }
        if flipped {
            // The caption math follows the style (13e): the frame is re-checked and the panes refit.
            self.refresh_caption_frame();
            self.relayout();
        }
        for (_, s) in self.windows.parked_mut() {
            let hotkey = s.hotkey.as_ref().map(|h| h.shown);
            if let Some(g) = &s.gpu {
                apply_look(&g.window, look_of(hotkey, s.win_style), &mut s.look_seen, hotkey.is_some());
            }
        }
        // Settings, panels and chat windows: the tool style alone (they keep winit's skip).
        for w in crate::egui_host::taskbar_windows() {
            if let Some(hwnd) = super::menu::hwnd_of(&w) {
                set_tool_style(&w, hwnd, now, false);
            }
        }
        now
    }

    /// Settings changed: turning Exclude on asks first (a persistent warning, `APV:246-283`);
    /// turning it off applies at once. `ui_element_confirmed` follows every applied value.
    pub(super) fn presence_globals_changed(&mut self) {
        let want = self.globals.bool(presence::UI_ELEMENT_KEY);
        if want && !self.ui_element_confirmed {
            // Back to off until the person answers.
            self.globals.set(presence::UI_ELEMENT_KEY, crate::arrangement::Value::Boolean(false));
            self.save_globals();
            if !self.alert_waits(|t| *t == scripts_alerts::Then::ExcludeFromTaskbar) {
                let ask = scripts_alerts::ask(presence::EXCLUDE_HEADING, presence::EXCLUDE_WARNING, &[presence::EXCLUDE_ACTION, presence::CANCEL], None, crate::warnings::Kind::Persistent, scripts_alerts::Then::ExcludeFromTaskbar);
                self.ask_scripts(ask);
            }
        } else {
            self.ui_element_confirmed = want;
        }
    }

    /// The warning's first button: the setting turns on and saves.
    pub(super) fn exclude_from_taskbar_confirmed(&mut self) {
        self.ui_element_confirmed = true;
        self.globals.set(presence::UI_ELEMENT_KEY, crate::arrangement::Value::Boolean(true));
        self.globals_changed(true);
    }
}

/// The tray menu's own id for Bring All Windows to Front (the menu bar's item focuses only the
/// current window).
const TRAY_BRING_ALL_ID: &str = "tray-bring-all";
const TRAY_MENU_BAR_ERROR_ID: &str = "tray-menu-bar-item-error";

impl App {
    /// Evaluates `MenuBarItemString` in global scope and pushes updates to the OS tray/status
    /// item only when inputs or display state actually change (zero work on steady ticks).
    fn menu_bar_tick(&mut self, want: bool) {
        if !want || !self.tray_on {
            if !want {
                self.menu_bar_error = None;
            }
            self.menu_bar_cache.pushed = false;
            return;
        }
        let template = self.globals.string(crate::menu_bar_item::STRING_KEY);
        let draws_badge = self.globals.bool(crate::menu_bar_item::DRAWS_BADGE_KEY);
        let interpolated = template.contains('\\');
        let status_stamp = if interpolated {
            let mut s = self.panes.len() as u64;
            for (id, p) in &self.panes {
                s ^= id.rotate_left(17) ^ p.own().tab_status_gen.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            }
            s
        } else {
            0
        };
        let app_vars_gen = if interpolated { self.api_vars.app_gen() } else { 0 };
        let dark = if interpolated { self.dark() } else { false };
        let c = &self.menu_bar_cache;
        if c.pushed
            && c.template == template
            && c.draws_badge == draws_badge
            && (!interpolated || (c.status_stamp == status_stamp && c.app_vars_gen == app_vars_gen && c.dark == dark))
        {
            return;
        }

        let eval = if template.is_empty() {
            Ok(String::new())
        } else if !interpolated {
            Ok(template.clone())
        } else {
            let vars = self.app_variables();
            let mut app_values = crate::api_vars::scope_values(&vars, crate::api_vars::Scope::App);
            crate::api_vars::typed_users(&self.api_vars, &vars, crate::api_vars::Scope::App, "", &mut app_values);
            crate::menu_bar_item::evaluate(&template, &app_values)
        };
        self.menu_bar_error = eval.as_ref().err().map(|e| (template.clone(), e.clone()));
        let display = crate::menu_bar_item::Display::from_eval(eval.as_deref().map_err(String::as_str), draws_badge);
        let needs_push = display != self.menu_bar_cache.display
            || (!self.menu_bar_cache.pushed && display != crate::menu_bar_item::Display::default());
        if needs_push {
            crate::platform::tray::set_display(&display);
        }
        self.menu_bar_cache = MenuBarCache {
            template,
            draws_badge,
            status_stamp,
            app_vars_gen,
            dark,
            pushed: true,
            display,
        };
    }

    /// Follows `presence_tick`'s value: the notification area icon is added or removed on a change.
    /// A failed add is retried on a growing delay (`presence::tray_retry_delay`), woken through the
    /// pass's wake array, so a resident Termurion with no events still gets its icon once Explorer is
    /// up. Returns the next retry's due time. Every result is logged to host.log.
    pub(super) fn tray_tick(&mut self, ui_element_now: bool) -> Option<Instant> {
        let show_menu_bar = self.globals.bool(crate::menu_bar_item::SHOW_KEY);
        let want = crate::resident::icon_wanted(presence::tray_wanted(ui_element_now, self.globals.bool(presence::STATUS_BAR_ICON_KEY)) || show_menu_bar, self.resident);
        // A panel (Settings, updates) is a window too: it keeps the Dock icon and the menu bar.
        let panels = crate::egui_host::taskbar_windows().iter().any(|w| w.is_visible() != Some(false));
        crate::platform::notify::set_dock_icon(crate::resident::dock_icon_wanted(ui_element_now, self.resident, panels));
        let now = Instant::now();
        let up = crate::platform::notify::icon_state() == crate::resident::Icon::Up;
        // Linux's add finished on its own thread since: the failures in a row end there.
        if want && self.tray_on && up && self.tray_failures > 0 {
            self.tray_failures = 0;
            self.tray_due = None;
            // A failure's banner is stale once the icon is up (review R4).
            self.banners.clear("tray");
        }
        let next_due = if !presence::tray_attempt_due(want, self.tray_on, self.tray_failures, self.tray_due, now) {
            // Waiting for a retry's time, or nothing to do.
            if presence::tray_changes(want, self.tray_on) { self.tray_due } else { None }
        } else {
            // A failure leaves the state as it was, so the next try is the retry (Explorer not up yet).
            let result = crate::platform::notify::set_resident(want);
            // Before the panel's first answer (Linux, at login) an add is early, not failed: no count,
            // no banner, and it is tried again shortly (review R4).
            if presence::tray_add_early(want, result.is_ok(), crate::platform::notify::icon_state() == crate::resident::Icon::Unknown) {
                crate::host_base::log("tray: add waits for the panel's first answer");
                self.tray_due = Some(now + presence::TRAY_EARLY_RETRY);
                self.tray_due
            } else {
                self.tray_on = presence::tray_settle(want, self.tray_on, result.is_ok());
                let before = self.tray_failures;
                // An add Linux started is counted when it ends (`tray_lost`, or the reset above).
                let settled = result.is_err() || !want || crate::platform::notify::icon_state() == crate::resident::Icon::Up;
                if settled {
                    self.tray_failures = presence::tray_failures_after(self.tray_failures, result.is_ok());
                }
                if presence::tray_enters_steady_retry(before, self.tray_failures) {
                    crate::host_base::log(&format!("tray: {before} failures, retrying every 30 s while resident with no icon"));
                }
                let verb = if want { "add" } else { "remove" };
                match &result {
                    Ok(()) => crate::host_base::log(&format!("tray: {verb} ok")),
                    Err(e) => {
                        crate::host_base::log(&format!("tray: {verb} failed ({e}), failures in a row {}", self.tray_failures));
                        self.banners.set_clearing("tray", e.clone());
                    }
                }
                self.tray_due = presence::tray_retry_delay(self.tray_failures).map(|d| now + d);
                self.tray_due
            }
        };
        self.menu_bar_tick(want);
        next_due
    }

    /// Explorer restarted and dropped every icon: add it again from a clean count.
    pub(super) fn taskbar_created(&mut self) {
        crate::host_base::log("tray: TaskbarCreated, adding the icon again");
        self.tray_on = false;
        self.tray_failures = 0;
        self.tray_due = None;
        // The live UI element state, as the loop's own tick passes it.
        let ui_element = self.presence_tick();
        self.tray_tick(ui_element);
    }

    /// Terminal windows: (id, Some(shown) for a hotkey window, on screen), current first.
    pub(super) fn terminal_window_states(&self) -> Vec<(WindowId, Option<bool>, bool)> {
        let on_screen = |w: &winit::window::Window| w.is_visible() != Some(false) && w.is_minimized() != Some(true);
        let mut out = Vec::new();
        if let Some(g) = &self.gpu {
            // The resident window is never on screen (Wayland calls an unmapped one visible).
            let shown = self.hotkey.as_ref().map(|h| h.shown);
            out.push((g.window.id(), shown, super::frames_ui::current_on_screen(self.resident, g.window.is_visible(), g.window.is_minimized(), None)));
        }
        for (_, s) in self.windows.parked() {
            if let Some(g) = &s.gpu {
                out.push((g.window.id(), s.hotkey.as_ref().map(|h| h.shown), on_screen(&g.window)));
            }
        }
        out
    }

    /// A click on the notification area icon: a right click shows its menu, a left click is the
    /// dock click (`HKC:362-402`, `AD:946-952`).
    pub(super) fn tray_clicked(&mut self, right: bool, event_loop: &ActiveEventLoop) {
        if right {
            // The panel asked for the menu it shows; an icon gone meanwhile wants none, and the
            // anchor would fall back to the terminal window (review M3).
            if crate::platform::notify::MENU_EXPORTED && crate::platform::notify::window_handle().is_none() {
                return;
            }
            return self.show_tray_menu();
        }
        // The panel's token for this click, so the window it wakes may come front (GNOME).
        if let Some(t) = crate::platform::notify::take_tray_token() {
            self.activation = Some(t);
        }
        self.dock_click_now(event_loop);
        self.drop_unused_activation();
    }

    /// The icon stopped being a way back (Linux). A failed add counts as tray_tick's own failures
    /// do (the retry waits its delay); the pass after this checks Termurion can still be reached.
    pub(super) fn tray_lost(&mut self, why: Option<String>) {
        let Some(e) = why else {
            crate::host_base::log("tray: the panel that showed the icon is gone");
            return;
        };
        self.tray_on = false;
        let before = self.tray_failures;
        self.tray_failures = presence::tray_failures_after(self.tray_failures, false);
        if presence::tray_enters_steady_retry(before, self.tray_failures) {
            crate::host_base::log(&format!("tray: {before} failures, retrying every 30 s while resident with no icon"));
        }
        crate::host_base::log(&format!("tray: add failed ({e}), failures in a row {}", self.tray_failures));
        self.banners.set_clearing("tray", e);
        self.tray_due = presence::tray_retry_delay(self.tray_failures).map(|d| Instant::now() + d);
    }

    /// iTerm2's dock click (`AD:946-952`): the icon's left click, and a second bare start of
    /// `termurion.exe` (`launch::Request::Reopen`, which reaches here over the launch pipe).
    pub(super) fn dock_click_now(&mut self, event_loop: &ActiveEventLoop) {
        let states = self.terminal_window_states();
        let hotkeys = states.iter().filter(|(_, h, on)| *h == Some(true) && *on).count();
        let regular = states.iter().filter(|(_, h, on)| h.is_none() && *on).count();
        let profiles: Vec<(String, i64)> = self.store.profiles.iter().filter(|p| crate::hotkey::Prefs::from_profile(p).active()).map(|p| (p.guid(), p.int("HotKey Window Dock Click Action"))).collect();
        let back = self.current_window();
        match presence::dock_click(hotkeys, &profiles, regular) {
            presence::DockClick::HideHotkeyWindows => {
                for w in self.hotkey_windows() {
                    self.enter(w);
                    self.roll_out(true);
                }
                if let Some(b) = back {
                    self.enter(b);
                }
            }
            presence::DockClick::Show(guids) => {
                for g in guids {
                    self.show_hotkey_window(&g, 0);
                }
            }
            // The reopen macOS runs: the last window comes forward, or a new one opens.
            presence::DockClick::Unhandled => self.reopen(event_loop),
        }
    }

    /// Bring All Windows to Front from the tray: every window, in registry order.
    fn tray_bring_all(&mut self) {
        // arrangeInFront skips closed hotkey windows: a hidden one is not rolled in.
        let ids: Vec<WindowId> = self.registry.order().into_iter().filter(|k| !self.hidden_hotkey_key(*k)).filter_map(|k| self.window_id_of_key(k)).collect();
        for w in ids {
            self.focus_terminal_window(w);
        }
    }

    /// The icon's menu (`AD:1846-1880`) on the current terminal window (a cloaked hotkey window
    /// still has a handle), else on the notification window (a hidden top-level window), so it also
    /// opens with no terminal window made yet.
    fn show_tray_menu(&mut self) {
        use muda::{Menu, MenuItem, PredefinedMenuItem, Submenu};
        let at_icon = crate::platform::notify::MENU_AT_ICON;
        let Some(hwnd) = presence::tray_menu_anchor(at_icon, self.view(), crate::platform::notify::window_handle()) else { return };
        let menu = Menu::new();
        if self.menu_bar_error.is_some() {
            let _ = menu.append(&MenuItem::with_id(TRAY_MENU_BAR_ERROR_ID, crate::menu_bar_item::ERROR_MENU_ITEM, true, None));
            let _ = menu.append(&PredefinedMenuItem::separator());
        }
        // Every window first: one that left the taskbar and Alt+Tab (or was minimized) has no
        // other way back. A pick runs `window_list_picked`.
        let windows = super::menu::tray_window_items(&self.window_menu_entries(), self.last_window.map(super::windows_ui::key), self.globals.bool("IncludeShortcutInWindowsMenu"), self.globals.int("SwitchWindowModifier"));
        for (id, text) in &windows {
            let _ = menu.append(&MenuItem::with_id(id.clone(), text.replace('&', "&&"), true, None));
        }
        for (id, text) in presence::tray_panel_items(&Self::panel_windows()) {
            let _ = menu.append(&MenuItem::with_id(id, text.replace('&', "&&"), true, None));
        }
        if !windows.is_empty() || !Self::panel_windows().is_empty() {
            let _ = menu.append(&PredefinedMenuItem::separator());
        }
        for (label, what) in presence::TRAY_ITEMS {
            let appended = match what {
                "buried" => {
                    let sub = Submenu::new(label, true);
                    let entries = self.buried_entries();
                    for (id, text) in &entries {
                        let _ = if id.0.is_empty() { sub.append(&PredefinedMenuItem::separator()) } else { sub.append(&MenuItem::with_id(id.clone(), text.replace('&', "&&"), true, None)) };
                    }
                    sub.set_enabled(!entries.is_empty());
                    menu.append(&sub)
                }
                "main" => menu.append(&self.main_menu_tree()),
                "arrangeInFront:" => menu.append(&MenuItem::with_id(TRAY_BRING_ALL_ID, label, true, None)),
                selector => match crate::menus::items().iter().find(|i| i.selector == selector) {
                    Some(item) => menu.append(&MenuItem::with_id(item.id(), label, Self::menu_enabled(item), None)),
                    None => continue,
                },
            };
            if let Err(e) = appended {
                self.banners.set("menu", format!("Notification area menu: {e}"));
            }
        }
        // A cloaked or background window still has to be foreground for the menu to close on a click away.
        if !at_icon {
            native::set_foreground(hwnd);
        }
        let picked = crate::platform::chrome::popup(&menu, hwnd, None);
        crate::host_base::log(&format!("tray: menu on {hwnd:#x} (notification window {}), picked {picked}", Some(hwnd) == crate::platform::notify::window_handle()));
        self.tray_pick = picked;
        // Its pick (posted while the menu ran) runs in the next pass (`menu_pick_waits`).
        self.tray_menu_pass = Some(self.waits);
        // The pick arrives after the menu closes, so the menu lives until the next one.
        self.popup_menu = Some(menu);
    }

    /// Settings, chat and panel windows that left the taskbar: (window id, title).
    fn panel_windows() -> Vec<(u64, String)> {
        crate::egui_host::taskbar_windows().iter().map(|w| (u64::from(w.id()), w.title())).collect()
    }

    /// A pick from the tray's own items. False for other ids.
    pub(super) fn tray_picked(&mut self, id: &str) -> bool {
        if id == TRAY_MENU_BAR_ERROR_ID {
            if let Some((template, error)) = self.menu_bar_error.clone() {
                let body = crate::menu_bar_item::error_message(&template, &error);
                let ask = scripts_alerts::ask(
                    crate::menu_bar_item::ERROR_HEADING,
                    &body,
                    &[crate::api_auth::OK],
                    None,
                    crate::warnings::Kind::Persistent,
                    scripts_alerts::Then::Acknowledged,
                );
                self.ask_scripts(ask);
            }
            return true;
        }
        if let Some(n) = presence::tray_panel_pick(id) {
            if let Some(w) = crate::egui_host::taskbar_windows().into_iter().find(|w| u64::from(w.id()) == n) {
                w.set_minimized(false);
                w.focus_window();
            }
            return true;
        }
        if id != TRAY_BRING_ALL_ID {
            return false;
        }
        self.tray_bring_all();
        true
    }
}

#[cfg(test)]
mod tests {
    /// The macOS menu bar item opens the very menu the Windows tray does: the one builder, the
    /// same items in the same words, nothing per OS but where it opens.
    #[test]
    fn the_status_item_menu_is_the_tray_menu() {
        let src = include_str!("presence_ui.rs");
        let body = src.split("fn show_tray_menu").nth(1).and_then(|r| r.split("\n    fn panel_windows").next()).expect("show_tray_menu");
        assert!(body.contains("for (label, what) in presence::TRAY_ITEMS"));
        assert!(!body.contains("cfg"), "no item differs by OS");
        assert!(body.contains("presence::tray_menu_anchor(at_icon"));
        let labels: Vec<&str> = crate::presence::TRAY_ITEMS.iter().map(|(l, _)| *l).collect();
        assert_eq!(labels, ["New Window", "Settings", "Bring All Windows to Front", "Buried Sessions", "Check For Updates", "Main Menu", "Quit Termurion"]);
        // muda drops a lone & on macOS (a mnemonic on Windows), so none may be in a label.
        assert!(labels.iter().all(|l| !l.contains('&')));
    }

    /// The tick hands the Dock decision to the platform (nothing else does).
    #[test]
    fn the_tick_sets_the_dock_icon_from_the_rule() {
        let src = include_str!("presence_ui.rs");
        let body = src.split("fn tray_tick").nth(1).and_then(|r| r.split("\n    }\n").next()).expect("tray_tick");
        assert!(body.contains("set_dock_icon(crate::resident::dock_icon_wanted(ui_element_now, self.resident, panels))"));
        assert!(body.contains("taskbar_windows()"), "panels count as windows");
        let mk = include_str!("mod.rs");
        let gate = "if self.globals.bool(crate::presence::UI_ELEMENT_KEY) && !self.globals.bool(crate::presence::REQUIRES_HOTKEYS_KEY) {\n            crate::platform::notify::set_dock_icon(false);";
        let at = mk.find(gate).expect("hidden from the Dock is Accessory, under its two settings");
        let made = mk[at..].find("event_loop.create_window(attrs)").expect("the first window is made after it");
        assert!(made < 400, "the Dock choice comes right before the first window is made");
    }

    /// Minor 5: tray "Bring All Windows to Front" skips hidden hotkey windows (arrangeInFront does).
    #[test]
    fn tray_bring_all_skips_hidden_hotkey_windows() {
        let src = include_str!("presence_ui.rs");
        let body = src.split("fn tray_bring_all").nth(1).expect("tray_bring_all");
        let body = body.split("\n    }\n").next().unwrap();
        assert!(body.contains("hidden_hotkey_key"), "a hidden hotkey window is not rolled in");
    }

    /// The style flip of a visible window keeps the client area (P9): it runs inside
    /// `caption_ui::keep_client`, and the current window re-checks its caption frame.
    #[test]
    fn style_flip_keeps_the_client_size() {
        let src = include_str!("presence_ui.rs");
        let flip = src.split("fn set_tool_style").nth(1).and_then(|r| r.split("\nfn apply_look").next()).expect("set_tool_style");
        assert!(flip.contains("keep_client("), "the flip runs inside keep_client");
        let tick = src.split("fn presence_tick").nth(1).and_then(|r| r.split("fn presence_globals_changed").next()).expect("presence_tick");
        assert!(tick.contains("refresh_caption_frame()"), "the current window re-checks its caption frame");
    }

    /// Every non-crash exit takes the process down through `teardown_process`: the keyboard hook,
    /// the person's layout and the icon (13u Task 5 review). The scan covers every exit site.
    #[test]
    fn every_exit_path_runs_the_one_teardown() {
        const CALL: &str = "teardown_process()";
        let m = include_str!("mod.rs");
        let after = m.split("event_loop.run_app(&mut app)").nth(1).expect("run_app");
        assert!(after[..400].contains(CALL), "torn down after the event loop ends");
        let hook = m.split("std::panic::set_hook").nth(1).and_then(|r| r.split("let event_loop").next()).expect("panic hook");
        assert!(hook.contains(CALL), "the panic hook tears down");
        let logoff = include_str!("logout_ui.rs").split("fn logoff_now").nth(1).and_then(|r| r.split("\n}").next()).expect("logoff_now");
        assert!(logoff.contains(CALL), "a logoff tears down");
        // Every std::process::exit in the app (outside tests) is preceded by the teardown.
        let mut sites = 0;
        let mut dirs = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let path = e.path();
                let name = path.file_name().unwrap().to_string_lossy().to_string();
                if path.is_dir() {
                    // bin/ holds separate programs with no hook of ours.
                    if name != "bin" {
                        dirs.push(path);
                    }
                    continue;
                }
                // The console tools (a probe run) never install the hook or change the layout.
                if !name.ends_with(".rs") || name == "util_console.rs" {
                    continue;
                }
                let src = std::fs::read_to_string(&path).unwrap();
                let code = src.split("#[cfg(test)]").next().unwrap();
                for (at, _) in code.match_indices("std::process::exit(") {
                    sites += 1;
                    let before = &code[at.saturating_sub(600)..at];
                    assert!(before.contains(CALL), "{name}: process::exit without the teardown before it");
                }
                assert!(!code.contains("process::abort("), "{name}: an abort skips the teardown");
            }
        }
        assert!(sites >= 1, "the scan found Erase All's exit");
    }

    /// Every non-crash exit removes the notification area icon (task 9 review 2), and the
    /// icon window hears the taskbar's broadcast (review 1), and a second start is the reopen.
    #[test]
    fn the_icon_is_removed_on_exit_and_survives_explorer() {
        let m = include_str!("mod.rs");
        let after = m.split("event_loop.run_app(&mut app)").nth(1).expect("run_app");
        assert!(after[..400].contains("teardown_process()"), "removed right after the event loop ends");
        let teardown = m.split("fn teardown_process").nth(1).and_then(|r| r.split("\n}").next()).expect("teardown_process");
        assert!(teardown.contains("notify::remove"), "the teardown removes the icon");
        assert!(teardown.contains("watch::stop_all"), "the teardown stops the Dynamic Profiles watch");
        let relaunch = include_str!("settings_export_ui.rs");
        let tail = relaunch.split("self.leave_host(false);").nth(1).expect("relaunch exit");
        let before_exit = tail.split("std::process::exit(0)").next().unwrap();
        assert!(before_exit.contains("teardown_process()"), "removed before the relaunch exit");
        let n = include_str!("../platform/windows/notify.rs");
        let win = n.split("fn window()").nth(1).and_then(|r| r.split("\nfn base").next()).expect("window()");
        assert!(!win.contains("HWND_MESSAGE"), "a message-only window never hears TaskbarCreated");
        let run = m.split("pub fn run()").nth(1).and_then(|r| r.split("let event_loop").next()).expect("run");
        let after_wait = run.split("wait_for_pid(pid)").nth(1).expect("the wait comes first");
        assert!(after_wait.contains("forwardable_start(&request, wait_pid.is_some())") && after_wait.contains("hand_to_running(&request)"), "a second bare start hands its Reopen to the running Termurion, after the import wait");
        assert!(include_str!("launch_ui.rs").contains("Request::Reopen => self.dock_click_now"), "and the running Termurion acts as the dock click");
        assert!(!include_str!("../platform/windows/notify.rs").contains("forward_reopen"), "no second start channel beside the pipe");
    }
}
