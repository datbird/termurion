//! Virtual desktops in the window (13g): the shell manager, and putting a restored window back
//! on the desktop it was saved on.

use super::*;
use crate::arrangement::Value;

impl App {
    /// The shell's virtual desktop manager, made on first use. None (logged once) when the
    /// session has no desktop shell, which turns every desktop feature off quietly (P7).
    pub(super) fn desktops(&mut self) -> Option<&crate::desktops::win::Manager> {
        if !self.desktops_tried {
            self.desktops_tried = true;
            self.desktops = crate::desktops::win::Manager::new();
            if self.desktops.is_none() {
                eprintln!("virtual desktop manager unavailable; desktop features are off");
            }
        }
        self.desktops.as_ref()
    }

    /// Cross-OS window handle for virtual desktops / Spaces: HWND on Windows,
    /// X11 window ID on Linux, NSView on macOS.
    pub(super) fn desktop_handle(&self) -> Option<isize> {
        self.hwnd().or_else(|| self.view())
    }

    pub(super) fn window_desktop_handle(window: &winit::window::Window) -> Option<isize> {
        super::menu::hwnd_of(window).or_else(|| crate::platform::window::view_of(window))
    }

    /// Restore windows to same desktops: a window restored at launch moves to the desktop its
    /// saved table names, when the setting is on and that desktop still exists. A failure is a
    /// log line only.
    pub(super) fn restore_desktop(&mut self, saved_window: &Value) {
        if !self.globals.bool(crate::desktops::RESTORE_KEY) {
            return;
        }
        let Some(saved) = crate::desktops::saved(saved_window) else { return };
        let Some(handle) = self.desktop_handle() else { return };
        let Some(m) = self.desktops() else { return };
        if !m.supports_per_space_restore() {
            return;
        }
        let Some(target) = crate::desktops::restore_target(Some(saved), &m.list()) else { return };
        if let Err(e) = m.move_window(handle, target) {
            eprintln!("could not move the window to its saved desktop: {e}");
            return;
        }
        let elsewhere = crate::desktops::landed_elsewhere(target, m.current());
        if elsewhere {
            self.spaces_notice(handle);
        }
    }

    /// A restored window landed on another desktop: the first time for a person who never chose
    /// this setting, say so (iTerm2 73b4492f1). Handles are recorded only while a notice is
    /// wanted (or already open from an earlier window in the same restore batch).
    fn spaces_notice(&mut self, hwnd: isize) {
        let g = &self.globals;
        let row = crate::desktops::restore_row_enabled(g.bool("OpenArrangementAtStartup"), g.bool("OpenNoWindowsAtStartup"));
        let wanted = crate::desktops::notice_wanted(g.bool(crate::desktops::RESTORE_KEY), g.optional_bool(crate::desktops::RESTORE_KEY).is_some(), g.bool(crate::desktops::NOTICE_SHOWN_KEY), row);
        if !wanted && self.spaces_moved.is_empty() {
            return;
        }
        self.spaces_moved.push(hwnd);
        if !wanted {
            return;
        }
        self.globals.set(crate::desktops::NOTICE_SHOWN_KEY, Value::Boolean(true));
        self.save_globals();
        let ask = scripts_alerts::ask(crate::desktops::NOTICE_HEADING, crate::desktops::NOTICE_BODY, &[crate::desktops::NOTICE_KEEP, crate::desktops::NOTICE_REVERT], None, crate::warnings::Kind::Persistent, scripts_alerts::Then::SpacesRestored);
        self.ask_scripts(ask);
    }

    /// Restore Windows to Current Space: the setting goes off, and each restored window that is on
    /// another desktop comes to the one in front. A window that closed or moved meanwhile is skipped.
    pub(super) fn spaces_notice_reverted(&mut self) {
        self.globals.set(crate::desktops::RESTORE_KEY, Value::Boolean(false));
        self.save_globals();
        let moved = std::mem::take(&mut self.spaces_moved);
        let Some(m) = self.desktops() else { return };
        let Some(now) = m.current() else { return };
        for hwnd in moved {
            if m.window_desktop(hwnd).is_some_and(|d| d != now)
                && let Err(e) = m.move_window(hwnd, now) {
                    eprintln!("could not bring the window to this desktop: {e}");
                }
        }
    }
}

impl App {
    /// A new window's profile Space (`iTermController.m:1052-1061`, `iTermSessionLauncher.m:729`):
    /// a numbered desktop moves the window there and activates it (Windows then switches, which
    /// stands in for iTerm2's Ctrl+number; UNVERIFIED, P18c: a window that stays on another
    /// desktop is left there without an error), All Desktops makes it follow, a missing desktop
    /// notifies once per run. Nothing happens without a desktop manager (P7).
    pub(super) fn apply_space(&mut self, space: i64) {
        use crate::desktops::{space_target, Target};
        if !crate::desktops::space_applies(self.hotkey.is_some(), space) || self.desktops().is_none() {
            return;
        }
        let list = self.desktops.as_ref().map(|m| m.list()).unwrap_or_default();
        match space_target(space, &list) {
            Target::Current => {}
            Target::All => {
                let uses_native = self.desktops.as_ref().is_some_and(|m| m.uses_native_all_spaces());
                let supports_restore = self.desktops.as_ref().is_some_and(|m| m.supports_per_space_restore());
                if uses_native || !supports_restore {
                    if let Some(handle) = self.desktop_handle()
                        && let Some(m) = self.desktops.as_ref()
                        && let Err(e) = m.pin_all_spaces(handle, true)
                    {
                        eprintln!("could not pin window to all spaces: {e}");
                    }
                } else {
                    self.win_follow_desktop = true;
                    self.follow_now();
                }
            }
            Target::Desktop(id) => {
                // iTerm2 switches spaces only for windows the session launcher opens; a hotkey
                // window shows on the current desktop (`roll_in`).
                if self.hotkey.is_some() {
                    return;
                }
                let Some(handle) = self.desktop_handle() else { return };
                let moved = self.desktops.as_ref().is_some_and(|m| match m.move_window(handle, id) {
                    Ok(()) => true,
                    Err(e) => {
                        eprintln!("could not move the new window to desktop {space}: {e}");
                        false
                    }
                });
                if moved {
                    if let Some(w) = self.current_window() {
                        self.focus_terminal_window(w);
                    }
                    self.switch_recheck = Some((handle, space, Instant::now() + crate::desktops::SWITCH_RECHECK));
                }
            }
            Target::Missing(n) => {
                if !self.desktops.as_ref().is_some_and(|m| m.supports_per_space_restore()) {
                    if !std::mem::replace(&mut self.space_complained, true)
                        && let Some(m) = self.desktops.as_ref()
                        && let Err(e) = m.move_window(self.desktop_handle().unwrap_or(0), crate::desktops::from_x11_index(n as u32))
                    {
                        eprintln!("could not move the new window to space {n}: {e}");
                    }
                    return;
                }
                if !std::mem::replace(&mut self.space_complained, true) {
                    let _ = self.show_notification(&crate::desktops::cant_switch(n), crate::desktops::CANT_SWITCH_FIX, false);
                }
            }
        }
    }

    /// Moves the current window to the current desktop when it is on another (no activation).
    pub(super) fn follow_now(&mut self) {
        let Some(handle) = self.desktop_handle() else { return };
        let Some(m) = self.desktops() else { return };
        Self::follow(m, handle);
    }

    fn follow(m: &crate::desktops::win::Manager, hwnd: isize) {
        if m.on_current(hwnd) == Some(false)
            && let Some(now) = m.current()
                && let Err(e) = m.move_window(hwnd, now) {
                    eprintln!("could not follow the current desktop: {e}");
                }
    }

    /// After `SWITCH_RECHECK`: the window activated on its desktop should now be on the current
    /// one; when not, one log line per run (P18c: the window is left where it is). The time the
    /// check is next due.
    fn switch_recheck_tick(&mut self) -> Option<Instant> {
        let (hwnd, space, due) = self.switch_recheck?;
        if Instant::now() < due {
            return Some(due);
        }
        self.switch_recheck = None;
        let failed = self.desktops().is_some_and(|m| crate::desktops::switch_failed(m.on_current(hwnd)));
        if failed && !std::mem::replace(&mut self.switch_logged, true) {
            eprintln!("Windows did not switch to desktop {space} when its window was activated; the window stays there");
        }
        None
    }

    /// Checks every visible following window (current or parked) against the current desktop,
    /// at most once per `FOLLOW_EVERY`. The next time it needs to run, None when no window follows.
    pub(super) fn desktop_tick(&mut self) -> Option<Instant> {
        let recheck = self.switch_recheck_tick();
        let follow = self.follow_tick();
        [recheck, follow].into_iter().flatten().min()
    }

    fn follow_tick(&mut self) -> Option<Instant> {
        let visible = |g: &Gpu| g.window.is_visible() != Some(false);
        let mut hwnds: Vec<isize> = Vec::new();
        if self.win_follow_desktop {
            hwnds.extend(self.gpu.as_ref().filter(|g| visible(g)).and_then(|g| Self::window_desktop_handle(&g.window)));
        }
        for (_, s) in self.windows.parked() {
            if s.win_follow_desktop {
                hwnds.extend(s.gpu.as_ref().filter(|g| visible(g)).and_then(|g| Self::window_desktop_handle(&g.window)));
            }
        }
        if hwnds.is_empty() {
            self.desktop_due = None;
            return None;
        }
        let now = Instant::now();
        if self.desktop_due.is_some_and(|t| now < t) {
            return self.desktop_due;
        }
        self.desktop_due = Some(now + crate::desktops::FOLLOW_EVERY);
        if let Some(m) = self.desktops() {
            for h in hwnds {
                Self::follow(m, h);
            }
        }
        self.desktop_due
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn spaces_moved_collects_handles_only_when_notice_wanted() {
        let src = include_str!("desktops_ui.rs").split("#[cfg(test)]").next().unwrap();
        let f = &src[src.find("fn spaces_notice(").unwrap()..];
        let f = &f[..f.find("\n    }\n").unwrap()];
        let gate = f.find("if !wanted && self.spaces_moved.is_empty()").unwrap();
        let push = f.find("self.spaces_moved.push(hwnd)").unwrap();
        assert!(gate < push, "must check wanted before collecting handles");
        let alerts = include_str!("scripts_alerts.rs");
        let arm = &alerts[alerts.find("Then::SpacesRestored =>").unwrap()..];
        assert!(arm[..arm.find("Then::ExcludeFromTaskbar").unwrap()].contains("self.spaces_moved.clear()"));
    }

    #[test]
    fn desktop_callers_use_cross_os_handle_and_respect_capabilities() {
        let src = include_str!("desktops_ui.rs").split("#[cfg(test)]").next().unwrap();
        assert!(src.contains("fn desktop_handle("));
        assert!(src.contains("self.hwnd().or_else(|| self.view())"));
        assert_eq!(src.matches("self.hwnd()").count(), 1, "desktops_ui callers must use self.desktop_handle(), not self.hwnd()");
        assert!(!src.contains("super::menu::hwnd_of(&g.window)"), "follow_tick must use window_desktop_handle");
        assert!(src.contains("m.supports_per_space_restore()"));
        assert!(src.contains("m.uses_native_all_spaces()"));
        assert!(src.contains("m.pin_all_spaces(handle, true)"));
        let arrange = include_str!("arrange_ui.rs");
        assert!(arrange.contains("self.desktop_handle()"));
    }
}
