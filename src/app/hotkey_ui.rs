//! Hotkey windows in the window: registering the profiles' hotkeys, a press showing or
//! hiding a profile's dedicated window (with its siblings), the slide, auto-hide when focus
//! leaves, reopen when Termurion is active again, Pin Hotkey Window, and focus going back to
//! the app that was in front.

use std::time::{Duration, Instant};

use super::*;
use super::windows_ui::NewWindow;
use crate::hotkey::{self, Act, Prefs, Win};
use crate::hotkey_motion::{self, FadePath, Motion};

/// A hotkey window's own state (kept in its `WinSlot`).
pub(super) struct HotkeyWin {
    /// The profile whose hotkey it belongs to.
    pub guid: String,
    /// Shown (not cloaked).
    pub shown: bool,
    pub roll: Option<Roll>,
    /// It hid because another app took focus (Reopen on activation brings it back).
    pub was_auto_hidden: bool,
    /// The window in front before it showed, to get focus back when the hotkey hides it.
    pub previous: Option<isize>,
    /// The opacity the renderer draws the frame at on an alpha surface (1.0 outside a fade).
    pub fade: f32,
    /// The thread stepping a layered fade's opacity, where the platform has one.
    pub fader: Option<crate::platform::hotkey::Fader>,
    /// The surface size of the last frame it presented and the surface's content mark then
    /// (`gpu_window::SurfaceGen`); read through `drawn_on`.
    pub drawn: Option<((u32, u32), u64)>,
    /// It has had focus since it was last shown. Only then does a loss of focus auto-hide it, as
    /// iTerm2 hides it when it resigns key: a loss reported before the window manager has acted
    /// on the show is the previous state, not a click elsewhere.
    pub had_focus: bool,
}

pub(super) struct Roll {
    motion: Motion,
    /// How the window fades during the roll, None when it only slides.
    fade: Option<FadePath>,
    start: Instant,
    hiding: bool,
    /// A hide by the hotkey returns focus to the previous window; an auto-hide does not.
    by_key: bool,
    /// The surface's configure mark when a layered fade began holding presents.
    held: Option<u64>,
}

impl HotkeyWin {
    /// A loss of focus may auto-hide it: shown, not rolling, and focused since the show.
    pub(super) fn loss_may_hide(&self) -> bool {
        self.shown && self.roll.is_none() && self.had_focus
    }

    /// A fade is running (a present error now stops fading).
    pub(super) fn fading(&self) -> bool {
        self.roll.as_ref().is_some_and(|r| r.fade.is_some())
    }

    /// A layered fade is running where such a fade presents nothing (Windows): the window shows
    /// the frame it already has, and no frame is presented until the fade ends. A configure of the
    /// surface since the fade began ends the hold (`hotkey_motion::holds`).
    pub(super) fn holds_presents(&self, surface: crate::gpu_window::SurfaceGen) -> bool {
        self.holds(crate::platform::hotkey::FADE_SKIPS_PRESENTS, surface)
    }

    fn holds(&self, skips: bool, surface: crate::gpu_window::SurfaceGen) -> bool {
        self.roll.as_ref().is_some_and(|r| hotkey_motion::holds(skips, r.fade == Some(FadePath::Layered), r.held, surface.configured))
    }

    /// The size of the frame the window shows, if its surface has not been made again or
    /// configured at a new size since it presented it.
    pub(super) fn drawn_on(&self, surface: crate::gpu_window::SurfaceGen) -> Option<(u32, u32)> {
        hotkey_motion::drawn_on(self.drawn, surface.content)
    }

    pub(super) fn new(guid: String) -> HotkeyWin {
        HotkeyWin { guid, shown: false, roll: None, was_auto_hidden: false, previous: None, fade: 1.0, fader: None, drawn: None, had_focus: false }
    }
}

/// Whether a Resized configures the surface: Windows leaves one already at that size alone (a
/// hotkey show sized it first); macOS and X11 configure on every Resized.
pub(super) fn resize_configures(surface: (u32, u32), size: (u32, u32)) -> bool {
    hotkey_motion::resize_configures(crate::platform::hotkey::FADE_SKIPS_PRESENTS, surface, size)
}

/// The id of the app hotkey (Show/hide all windows); profile hotkeys count from 1.
pub(super) const APP_HOTKEY: u32 = 0;
/// The id of the Open Quickly hotkey (Settings > Keys > Hotkey).
pub(super) const OPEN_QUICKLY_HOTKEY: u32 = u32::MAX;

/// A window of Termurion is in front.
pub(super) fn termurion_in_front() -> bool {
    ours(foreground())
}

pub(super) fn foreground() -> isize {
    crate::platform::hotkey::foreground()
}

/// A window of this process (a terminal window, Settings, a dialog).
pub(super) fn ours(hwnd: isize) -> bool {
    crate::platform::hotkey::ours(hwnd)
}

impl App {
    /// Every profile's hotkey settings.
    pub(super) fn hotkey_prefs(&self) -> Vec<(String, Prefs)> {
        self.store.profiles.iter().map(|p| (p.guid(), Prefs::from_profile(p))).collect()
    }

    /// Registers the profiles' hotkeys (and the app hotkey). Called once the keyboard hook
    /// runs and again when profiles or settings change. Failures are kept per profile for
    /// the Configure Hotkey Window sheet.
    /// True when some hotkey is working, or none was asked for.
    pub(super) fn register_hotkeys(&mut self) -> bool {
        let mut chords = Vec::new();
        let mut taps = Vec::new();
        self.hotkey_ids.clear();
        if self.globals.bool("Hotkey")
            && let Some(c) = hotkey::chord(&self.app_hotkey()) {
                chords.push((APP_HOTKEY, c));
            }
        // Registered whenever it is set (`iTermOpenQuicklyHotKeyProvider`: no leader, no switch).
        if let Some(c) = crate::settings_hotkey::quickly_hotkey(&self.globals).as_ref().and_then(hotkey::chord) {
            chords.push((OPEN_QUICKLY_HOTKEY, c));
        }
        // Profile ids stay below the session ids.
        let mut too_many = false;
        for (guid, prefs) in self.hotkey_prefs() {
            if !prefs.active() {
                continue;
            }
            if self.hotkey_ids.len() + 1 >= crate::session_hotkeys::SESSION_HOTKEY_BASE as usize {
                too_many = true;
                break;
            }
            self.hotkey_ids.push(guid);
            let id = self.hotkey_ids.len() as u32;
            chords.extend(prefs.shortcuts().into_iter().filter_map(hotkey::chord).map(|c| (id, c)));
            if let Some(m) = prefs.double_tap {
                taps.push((id, m));
            }
        }
        // The sessions' hotkeys the person set or allowed, after every other hotkey (those win a
        // clash), at most 16 chords; a refused one is shown in its row.
        let reserved: Vec<hotkey::Chord> = chords.iter().map(|(_, c)| *c).collect();
        let live: Vec<(PaneId, hotkey::Shortcut)> = self.session_hotkeys.live().iter().filter(|(p, _)| self.panes.contains_key(p)).cloned().collect();
        let plan = crate::session_hotkeys::plan(&live, &reserved);
        self.session_hotkey_ids.clear();
        for (i, (chord, panes)) in plan.groups.into_iter().enumerate() {
            chords.push((crate::session_hotkeys::SESSION_HOTKEY_BASE + i as u32, chord));
            self.session_hotkey_ids.push(panes);
        }
        let secs = |k: &str, d: f64| Duration::from_secs_f64(self.globals.get(k).and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64))).unwrap_or(d).clamp(0.0, 5.0));
        let (min, max) = (secs("HotKeyDoubleTapMinDelay", 0.01), secs("HotKeyDoubleTapMaxDelay", 0.3));
        self.hotkey_errors.clear();
        for (pane, why) in plan.refused {
            self.hotkey_errors.insert(crate::session_hotkeys::error_key(pane), why.text().to_string());
        }
        // With no hotkey set nothing was asked for: an OS without system-wide hotkeys says nothing
        // at launch (an Unsupported shows only when a person uses the feature). A session chord
        // the plan refused was asked for too.
        let asked = !chords.is_empty() || !taps.is_empty() || !self.hotkey_errors.is_empty();
        // A double tap the platform watches itself is a way in with no result of its own.
        let tapped: Vec<u32> = if crate::platform::keys::DOUBLE_TAPS_HOOKED { taps.iter().map(|(id, _)| *id).collect() } else { Vec::new() };
        let windows: Vec<u32> = (1..=self.hotkey_ids.len() as u32).filter(|id| !tapped.contains(id)).collect();
        let tap_ids: Vec<u32> = taps.iter().map(|(id, _)| *id).collect();
        let answer = crate::platform::keys::set_hotkeys(chords, taps, min, max);
        let worked = hotkey::grabs_worked(asked, &answer, &windows);
        self.hotkeys_reachable = hotkey::reachable_profiles(&answer, &self.hotkey_ids, &tapped);
        match answer {
            Ok(results) => {
                for (id, r) in results {
                    if let Err(e) = r {
                        let owner = match id {
                            APP_HOTKEY => "App Hotkey".to_string(),
                            OPEN_QUICKLY_HOTKEY => "Open Quickly Hotkey".to_string(),
                            // A refused session chord is shown on each session that uses it.
                            id if crate::session_hotkeys::is_session_id(id) => {
                                for key in crate::session_hotkeys::error_keys(id, &self.session_hotkey_ids) {
                                    self.hotkey_errors.insert(key, e.clone());
                                }
                                continue;
                            }
                            _ => self.hotkey_ids.get((id as usize).wrapping_sub(1)).cloned().unwrap_or_default(),
                        };
                        self.hotkey_errors.insert(owner, e);
                    }
                }
                self.banners.clear("hotkeys");
            }
            Err(_) if !asked => self.banners.clear("hotkeys"),
            Err(e) => self.banners.set_clearing("hotkeys", format!("Hotkeys are unavailable: {e}")),
        }
        // Watched, with a limit (macOS without Input Monitoring): said, the window stays hidden.
        match crate::platform::keys::tap_note().filter(|_| !tap_ids.is_empty()) {
            Some(note) => {
                for id in tap_ids {
                    if let Some(guid) = self.hotkey_ids.get((id as usize).wrapping_sub(1)) {
                        self.hotkey_errors.entry(guid.clone()).or_insert_with(|| note.to_string());
                    }
                }
                self.banners.set_clearing("hotkeytap", note);
            }
            None => self.banners.clear("hotkeytap"),
        }
        if too_many {
            self.banners.set_clearing("hotkeys", "Too many profiles have a hotkey: the rest are not registered.");
        }
        for s in [self.settings.as_mut(), self.profiles_win.as_mut()].into_iter().flatten() {
            s.hotkeys.errors = self.hotkey_errors.clone();
        }
        self.release_hotkey_windows(false);
        worked
    }

    /// At launch, when a hotkey window's own hotkey could not be set: the app made it hidden, and
    /// nothing can show it now, so it becomes a regular window. A hotkey window whose own hotkey
    /// works stays as it is, whatever happened to another profile's.
    pub(super) fn open_window_for_failed_hotkeys(&mut self) {
        self.release_hotkey_windows(true);
    }

    /// A hotkey window whose profile lost its hotkey (turned off, or deleted), and when
    /// `unreachable` one whose own hotkey did not register, becomes a regular window: shown, with
    /// a taskbar button, so it can be reached and closed.
    pub(super) fn release_hotkey_windows(&mut self, unreachable: bool) {
        let back = self.current_window();
        let prefs = self.hotkey_prefs();
        for w in self.hotkey_windows() {
            self.enter(w);
            let Some(guid) = self.hotkey.as_ref().map(|h| h.guid.clone()) else { continue };
            let lost = unreachable && hotkey::unreachable_window(&guid, &self.hotkeys_reachable);
            if !lost && hotkey::stale_windows(&[guid], &prefs).is_empty() {
                continue;
            }
            self.hotkey = None;
            if let (Some(hwnd), Some(g)) = (self.view(), &self.gpu) {
                // The taskbar button comes back through `presence_tick`.
                g.window.set_window_level(winit::window::WindowLevel::Normal);
                g.show_window(true);
                crate::platform::hotkey::cloak(hwnd, false);
            }
        }
        if let Some(b) = back {
            self.enter(b);
        }
    }

    /// The app hotkey (Settings > Keys > Hotkey), iTerm2's global keys.
    pub(super) fn app_hotkey(&self) -> hotkey::Shortcut {
        let ch = self.globals.int("HotkeyChar");
        let text = char::from_u32(ch as u32).filter(|_| ch > 0).map(String::from).unwrap_or_default();
        hotkey::Shortcut { keycode: self.globals.int("HotkeyCode").clamp(0, u16::MAX as i64) as u16, flags: self.globals.int("HotkeyModifiers").max(0) as u64, chars: text.clone(), chars_ignoring: text }
    }

    /// The hotkey window of a profile, if one was made.
    pub(super) fn hotkey_window_of(&self, guid: &str) -> Option<WindowId> {
        if self.hotkey.as_ref().is_some_and(|h| h.guid == guid) {
            return self.current_window();
        }
        self.windows.parked().find(|(_, s)| s.hotkey.as_ref().is_some_and(|h| h.guid == guid)).and_then(|(_, s)| s.gpu.as_ref().map(|g| g.window.id()))
    }

    /// Every hotkey window, shown or hidden.
    pub(super) fn hotkey_windows(&self) -> Vec<WindowId> {
        let mut out: Vec<WindowId> = self.windows.parked().filter(|(_, s)| s.hotkey.is_some()).filter_map(|(_, s)| s.gpu.as_ref().map(|g| g.window.id())).collect();
        if self.hotkey.is_some() {
            out.extend(self.current_window());
        }
        out
    }

    /// A registered hotkey was pressed.
    /// A press, with every hotkey it matched (siblings share a chord or a double tap).
    pub(super) fn hotkey_pressed(&mut self, ids: &[u32], event_loop: &ActiveEventLoop) {
        // A session's hotkey brings its window forward, so it is routed first and never meets the
        // tail below that returns to the window before.
        let route = crate::session_hotkeys::route(ids);
        for index in &route.sessions {
            self.session_hotkey_pressed(*index);
        }
        if !route.tail_applies() {
            return;
        }
        let ids = &route.others[..];
        if ids.contains(&APP_HOTKEY) {
            self.app_hotkey_pressed();
        }
        // The palette alone comes forward; Termurion follows only when a row is committed.
        if ids.contains(&OPEN_QUICKLY_HOTKEY) {
            self.open_quickly(event_loop);
        }
        let pressed: Vec<String> = ids.iter().filter(|id| **id != APP_HOTKEY && **id != OPEN_QUICKLY_HOTKEY).filter_map(|id| self.hotkey_ids.get(*id as usize - 1).cloned()).collect();
        let all = self.hotkey_prefs();
        let back = self.current_window();
        for group in hotkey::groups_for(&pressed, &all) {
            self.press_group(&group, &all);
        }
        // A hotkey window that showed is current; otherwise the window before comes back.
        if let (Some(b), false) = (back, self.hotkey.as_ref().is_some_and(|h| h.shown)) {
            self.enter(b);
        }
    }

    /// One press for one sibling group (iTerm2's hotKeyPressedWithSiblings).
    fn press_group(&mut self, group: &[String], all: &[(String, Prefs)]) {
        let fg = foreground();
        let mut wins = Vec::new();
        for g in group {
            let pinned = all.iter().find(|(x, _)| x == g).is_some_and(|(_, p)| !p.auto_hides);
            let w = match self.hotkey_window_of(g) {
                Some(w) => {
                    self.enter(w);
                    let h = self.hotkey.as_ref().expect("a hotkey window");
                    // Never split a group mid-slide.
                    if h.roll.is_some() {
                        return;
                    }
                    // Minimized counts as hidden: the press brings it back.
                    let minimized = self.gpu.as_ref().is_some_and(|g| g.window.is_minimized().unwrap_or(false));
                    let open = h.shown && !minimized;
                    Win { open, focused: open && self.view() == Some(fg), pinned }
                }
                None => Win { open: false, focused: false, pinned },
            };
            wins.push(w);
        }
        for (g, act) in group.iter().zip(hotkey::press(&wins)) {
            match act {
                Act::Show => self.show_hotkey_window(g, fg),
                Act::Hide => {
                    if let Some(w) = self.hotkey_window_of(g) {
                        self.enter(w);
                        self.roll_out(true);
                    }
                }
                Act::Focus => {
                    if let Some(w) = self.hotkey_window_of(g) {
                        self.focus_terminal_window(w);
                    }
                }
                Act::Nothing => {}
            }
        }
    }

    pub(super) fn show_hotkey_window(&mut self, guid: &str, fg: isize) {
        if let Err(e) = crate::platform::hotkey::available() {
            return self.banners.set("hotkey-window", e.to_string());
        }
        crate::rlog!("dropdown window shown");
        let previous = (!ours(fg)).then_some(fg);
        match self.hotkey_window_of(guid) {
            Some(w) => {
                self.enter(w);
                if let Some(h) = self.hotkey.as_mut() {
                    h.previous = previous;
                    h.was_auto_hidden = false;
                    // A minimized window shows again (it may still count as shown).
                    h.shown = h.shown && !self.gpu.as_ref().is_some_and(|g| g.window.is_minimized().unwrap_or(false));
                }
                self.roll_in();
            }
            // Already on its way (a second press before the event loop made it).
            None if self.pending_windows.iter().any(|w| matches!(w, NewWindow::Hotkey(g, _) if g == guid)) => {}
            // Made on the next turn of the event loop, then rolled in.
            None => self.pending_windows.push(NewWindow::Hotkey(guid.to_string(), previous)),
        }
    }

    /// Shows the current (hotkey) window: from its hidden place for the edge styles that
    /// slide, at once otherwise.
    pub(super) fn roll_in(&mut self) {
        let Some(hwnd) = self.view() else { return };
        let guid = match &self.hotkey {
            Some(h) if !h.shown && h.roll.is_none() => h.guid.clone(),
            _ => return,
        };
        // Cleared before the show is asked for, so no gain the show brings can come before it.
        if let Some(h) = self.hotkey.as_mut() {
            h.had_focus = false;
        }
        let prefs = self.store.get(&guid).map(Prefs::from_profile);
        let floats = prefs.as_ref().is_some_and(|p| p.floats);
        let animates = prefs.as_ref().is_some_and(|p| p.animates);
        let follows_space = self.store.get(&guid).is_some_and(|p| crate::desktops::follows(p.int("Space")));
        let native_all = self.desktops().is_some_and(|m| m.uses_native_all_spaces());
        // Placed while cloaked, so nothing flashes at the old place.
        crate::platform::hotkey::cloak(hwnd, true);
        if native_all {
            if let Some(m) = self.desktops()
                && let Err(e) = m.pin_all_spaces(hwnd, follows_space)
            {
                eprintln!("could not update hotkey window space pinning: {e}");
            }
            if follows_space {
                crate::platform::hotkey::allow_fullscreen_auxiliary(hwnd);
            } else {
                crate::platform::hotkey::join_active_space(hwnd);
            }
            self.win_follow_desktop = false;
        } else {
            // Opens on the Space the person is on before showing.
            crate::platform::hotkey::join_active_space(hwnd);
        }
        let Some(g) = &self.gpu else { return };
        g.show_window(true);
        g.minimize_window(false);
        if !native_all {
            // A hotkey window shows on the desktop the person is on (iTerm2 opens it in the active
            // space; its Space only matters for All Desktops). It keeps following only while the
            // profile's Space is All Desktops; the saved state does not carry the flag.
            self.win_follow_desktop = follows_space;
            self.follow_now();
        }
        let Some(g) = &self.gpu else { return };
        g.window.set_window_level(if floats { winit::window::WindowLevel::AlwaysOnTop } else { winit::window::WindowLevel::Normal });
        // The profile's Screen: the window shows on that monitor, in its style's frame there.
        self.move_to_preferred_screen(&guid);
        let Some(g) = &self.gpu else { return };
        let shown = Self::outer_rect(g);
        let fade = self.fade_path_now(animates);
        let slide = self.slide_for(shown, animates);
        let duration = self.hotkey_duration();
        // A fade with no slide (left, normal, centered...) runs from the shown place to itself.
        let motion = (slide.is_some() || fade.is_some()).then(|| Motion { from: slide.unwrap_or((shown.x, shown.y)), to: (shown.x, shown.y), duration, alpha: (if fade.is_some() { 0.0 } else { 1.0 }, 1.0), ease: hotkey_motion::eases(self.win_style) });
        if let Some(m) = &motion {
            g.window.set_outer_position(winit::dpi::PhysicalPosition::new(m.from.0.round() as i32, m.from.1.round() as i32));
        }
        // The first frame is already transparent: nothing flashes at full opacity.
        match fade {
            Some(FadePath::Layered) => {
                if !crate::platform::hotkey::set_alpha(hwnd, 0.0) {
                    self.fade_failed = true;
                }
            }
            Some(FadePath::Composed) => {
                if let Some(h) = self.hotkey.as_mut() {
                    h.fade = 0.0;
                }
            }
            None => {}
        }
        // A refused attribute ends fading for the run: the window shows at once (a slide still runs).
        let (motion, fade) = if self.fade_failed && fade.is_some() {
            self.end_fade();
            (slide.map(|from| Motion { from, to: (shown.x, shown.y), duration, alpha: (1.0, 1.0), ease: hotkey_motion::eases(self.win_style) }), None)
        } else {
            (motion, fade)
        };
        if fade == Some(FadePath::Composed) {
            // Drawn at opacity 0 before the window shows, so the last frame it hid with does not flash.
            if let Some(h) = self.hotkey.as_mut() {
                h.shown = true;
                h.roll = motion.map(|motion| Roll { motion, fade, start: Instant::now(), hiding: false, by_key: true, held: None });
            }
            self.render();
        } else if fade == Some(FadePath::Layered) && crate::platform::hotkey::FADE_SKIPS_PRESENTS {
            // The show may have moved the window to a monitor of another size: its Resized waits
            // until this returns, so the surface takes the window's real size now, as that arm does.
            let window = self.gpu.as_ref().map(|g| g.window.inner_size()).and_then(|s| super::usable_size(s.width, s.height));
            if let (Some((w, h)), Some(g)) = (window, self.gpu.as_mut())
                && g.win.size() != (w, h)
            {
                g.resize(w, h);
                self.apply_width_pins();
                self.relayout();
            }
            // A window with no frame at that size (a new one, resized while hidden, moved to
            // another monitor) draws one now, while cloaked: the fade presents nothing, and would
            // show an empty or stretched surface.
            let marks = self.gpu.as_ref().map(|g| g.win.marks()).unwrap_or_default();
            let surface = self.gpu.as_ref().map(|g| g.win.size());
            let drawn = self.hotkey.as_ref().and_then(|h| h.drawn_on(marks));
            if let (Some(window), Some(surface)) = (window, surface)
                && hotkey_motion::needs_frame(drawn, surface, window)
            {
                self.render_prepared();
            }
        }
        let Some(g) = &self.gpu else { return };
        crate::platform::hotkey::cloak(hwnd, false);
        g.window.focus_window();
        // Where winit's own request is too early or too weak, the window manager is asked as a pager would.
        crate::platform::hotkey::take_focus(hwnd);
        let now = Instant::now();
        // A layered fade's steps run on their own thread where the platform has one.
        let fader = match (fade, motion) {
            (Some(FadePath::Layered), Some(m)) => crate::platform::hotkey::start_fader(hwnd, m, now),
            _ => None,
        };
        // Read after the pre-show frame: one that met Outdated or Lost left no frame to hold.
        let held = self.gpu.as_ref().and_then(|g| {
            let marks = g.win.marks();
            let window = g.window.inner_size();
            let drawn = self.hotkey.as_ref().and_then(|h| h.drawn_on(marks));
            hotkey_motion::show_hold(drawn, super::usable_size(window.width, window.height), marks.configured)
        });
        if let Some(h) = self.hotkey.as_mut() {
            h.shown = true;
            h.roll = motion.map(|motion| Roll { motion, fade, start: now, hiding: false, by_key: true, held });
            h.fader = fader;
        }
        if let Some(w) = self.current_window() {
            self.last_window = Some(w);
        }
        self.redraw();
    }

    /// Hides the current (hotkey) window. `by_key`: the hotkey hid it, so focus goes back to
    /// the window that was in front before it showed.
    pub(super) fn roll_out(&mut self, by_key: bool) {
        let guid = match &self.hotkey {
            Some(h) if h.shown && h.roll.is_none() => h.guid.clone(),
            _ => return,
        };
        crate::rlog!("dropdown window hidden");
        let animates = self.store.get(&guid).is_some_and(|p| Prefs::from_profile(p).animates);
        let Some(g) = &self.gpu else { return };
        let shown = Self::outer_rect(g);
        let fade = self.fade_path_now(animates);
        let slide = self.slide_for(shown, animates);
        if slide.is_none() && fade.is_none() {
            return self.finish_hide(by_key, None);
        }
        let motion = Motion { from: (shown.x, shown.y), to: slide.unwrap_or((shown.x, shown.y)), duration: self.hotkey_duration(), alpha: (1.0, if fade.is_some() { 0.0 } else { 1.0 }), ease: hotkey_motion::eases(self.win_style) };
        let now = Instant::now();
        let mut fader = None;
        if fade == Some(FadePath::Layered)
            && let Some(hwnd) = self.view()
        {
            // Layered at full opacity first (a step below 1 adds the style; 0.999 rounds to 255).
            if crate::platform::hotkey::set_alpha(hwnd, 0.999) {
                fader = crate::platform::hotkey::start_fader(hwnd, motion, now);
            } else {
                self.fade_failed = true;
            }
        }
        let held = self.gpu.as_ref().map(|g| g.win.marks().configured);
        if let Some(h) = self.hotkey.as_mut() {
            h.fade = 1.0;
            h.roll = Some(Roll { motion, fade, start: now, hiding: true, by_key, held });
            h.fader = fader;
        }
    }

    /// How the current window fades, or None to show and hide it at once: "Animate hotkey window"
    /// on, the style fades, the probe passed for the surface it presents on, and no present has
    /// failed this run.
    fn fade_path_now(&self, animates: bool) -> Option<FadePath> {
        if !animates || !hotkey_motion::fades(self.win_style) {
            return None;
        }
        let alpha_surface = self.win_alpha_surface == crate::transparency::SurfaceKind::Alpha;
        let path = hotkey_motion::fade_path(alpha_surface, hotkey_motion::FADE_LAYERED, hotkey_motion::FADE_COMPOSED, self.fade_failed);
        // An alpha-surface window that is not drawing see-through has an opaque alpha mode: scaling
        // its target would darken it, not fade it. The window's own opacity fades it either way.
        if path == Some(FadePath::Composed) && !self.see_through_now() {
            return None;
        }
        path
    }

    /// Puts the current window back to full opacity (the layered style off, the renderer's fade 1).
    fn end_fade(&mut self) {
        // The fade thread is done (or stopped) before the style comes off.
        if let Some(f) = self.hotkey.as_mut().and_then(|h| h.fader.take()) {
            f.finish();
        }
        if let Some(hwnd) = self.view() {
            crate::platform::hotkey::set_alpha(hwnd, 1.0);
        }
        if let Some(h) = self.hotkey.as_mut() {
            h.fade = 1.0;
        }
    }

    /// The window was recreated (its surface kind changed): its new surface has presented nothing
    /// yet, and a fade running ends with the window shown at once; a slide still finishes.
    pub(super) fn end_fade_on_recreate(&mut self) {
        if let Some(h) = self.hotkey.as_mut() {
            h.drawn = None;
        }
        if let Some(r) = self.hotkey.as_mut().and_then(|h| h.roll.as_mut()) {
            r.fade = None;
            r.motion.alpha = (1.0, 1.0);
        }
        self.end_fade();
    }

    /// Moves the current window onto its profile's Screen (-1: the one with the pointer) and
    /// frames it there by its style.
    /// True when the window was moved (and so framed by its style).
    pub(super) fn move_to_preferred_screen(&mut self, guid: &str) -> bool {
        use crate::placement;
        let monitors: Vec<Rect> = placement::primary_first(super::requests_ui::work_areas().into_iter().map(|(x, y, w, h)| Rect { x: x as f32, y: y as f32, w: w as f32, h: h as f32 }).collect());
        let Some(g) = &self.gpu else { return false };
        let r = Self::outer_rect(g);
        let inside = |m: &Rect, x: f32, y: f32| x >= m.x && x < m.x + m.w && y >= m.y && y < m.y + m.h;
        let window_monitor = monitors.iter().position(|m| inside(m, r.x + r.w / 2.0, r.y + r.h / 2.0)).unwrap_or(0);
        let cursor_monitor = match crate::platform::window::cursor_pos() {
            Some(pt) => monitors.iter().position(|m| inside(m, pt.0 as f32, pt.1 as f32)).unwrap_or(window_monitor),
            None => window_monitor,
        };
        let pref = self.store.get(guid).and_then(|p| p.get("Screen")).and_then(|v| v.as_integer()).unwrap_or(-1);
        let work = placement::screen_for(pref, &monitors, window_monitor, cursor_monitor);
        if inside(&work, r.x + r.w / 2.0, r.y + r.h / 2.0) {
            return false;
        }
        g.window.set_outer_position(winit::dpi::PhysicalPosition::new(work.x.round() as i32, work.y.round() as i32));
        let style = self.win_style;
        if style != crate::frames::NORMAL {
            self.reframe_hotkey_window(style);
        }
        true
    }

    /// The hotkey window takes its style's frame on its screen. A Centered style only centers
    /// again and keeps the size the person gave it, up to the screen's (iTerm2 498eb0bf9); every
    /// other style takes its canonical frame.
    pub(super) fn reframe_hotkey_window(&mut self, style: i64) {
        use crate::frames::{self, Refit};
        if frames::refit(style) != Refit::Recenter {
            return self.apply_window_style(style, false);
        }
        let Some((work, _)) = self.monitor_rects() else { return };
        let Some(g) = self.gpu.as_ref() else { return };
        let w = g.window.clone();
        super::chrome_ui::set_outer_frame(&w, frames::recenter(Self::outer_rect(g), work));
    }

    /// The hidden origin to slide from or to, or None to show and hide at once.
    fn slide_for(&self, shown: Rect, animates: bool) -> Option<(f32, f32)> {
        if !animates || !hotkey_motion::slides(self.win_style) {
            return None;
        }
        let monitors: Vec<Rect> = super::requests_ui::work_areas().into_iter().map(|(x, y, w, h)| Rect { x: x as f32, y: y as f32, w: w as f32, h: h as f32 }).collect();
        let center = (shown.x + shown.w / 2.0, shown.y + shown.h / 2.0);
        let own = monitors.iter().copied().find(|m| center.0 >= m.x && center.0 < m.x + m.w && center.1 >= m.y && center.1 < m.y + m.h)?;
        let (x, y) = hotkey_motion::hidden_origin(self.win_style, shown, own);
        hotkey_motion::slide_allowed(Rect { x, y, ..shown }, own, &monitors).then_some((x, y))
    }

    fn hotkey_duration(&self) -> Duration {
        Duration::from_secs_f64(self.globals.get("HotkeyTermAnimationDuration").and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64))).unwrap_or(0.25).clamp(0.0, 5.0))
    }

    /// Cloaks the current hotkey window and, after a hide by the hotkey, gives focus back.
    /// `back` is where a slide left it: the shown place, so the next show starts right.
    fn finish_hide(&mut self, by_key: bool, back: Option<(f32, f32)>) {
        let Some(hwnd) = self.view() else { return };
        crate::platform::hotkey::cloak(hwnd, true);
        // Full opacity again, while it is cloaked: the next show starts from its own first frame.
        self.end_fade();
        if let Some(g) = &self.gpu {
            if let Some((x, y)) = back {
                g.window.set_outer_position(winit::dpi::PhysicalPosition::new(x.round() as i32, y.round() as i32));
            }
            // Cloaking does not take focus away: hiding the window makes Windows activate the
            // next one, so typing never goes into an invisible shell.
            g.show_window(false);
        }
        let previous = self.hotkey.as_mut().and_then(|h| {
            h.shown = false;
            h.roll = None;
            h.previous.take()
        });
        if by_key
            && let Some(p) = previous.filter(|p| crate::platform::hotkey::is_window(*p)) {
                crate::platform::window::set_foreground(p);
            }
    }

    /// Moves every sliding hotkey window; the next wake while any still moves.
    pub(super) fn tick_hotkeys(&mut self) -> Option<Instant> {
        // Only windows that are sliding (checked without swapping every window in).
        let mut moving: Vec<WindowId> = self.windows.parked().filter(|(_, s)| s.hotkey.as_ref().is_some_and(|h| h.roll.is_some())).filter_map(|(_, s)| s.gpu.as_ref().map(|g| g.window.id())).collect();
        if self.hotkey.as_ref().is_some_and(|h| h.roll.is_some()) {
            moving.extend(self.current_window());
        }
        if moving.is_empty() {
            return None;
        }
        let back = self.current_window();
        let mut next = None;
        for w in moving {
            self.enter(w);
            let Some(roll) = self.hotkey.as_ref().and_then(|h| h.roll.as_ref()) else { continue };
            let (motion, hiding, by_key, fade) = (roll.motion, roll.hiding, roll.by_key, roll.fade);
            let (mut pos, alpha, mut done) = motion.at(roll.start.elapsed());
            let origin = motion.from;
            // A fade that failed ends at once: shown or hidden where it was going.
            if fade.is_some() && self.fade_failed {
                (pos, done) = (motion.to, true);
                self.end_fade();
            } else if fade == Some(FadePath::Layered) {
                let threaded = self.hotkey.as_ref().and_then(|h| h.fader.as_ref()).map(|f| f.failed());
                let hwnd = self.view();
                // The fade thread steps the opacity; without one this tick does. The last step of a
                // show is full opacity (the style comes off); a hide ends at 0.
                let refused = match threaded {
                    Some(failed) => failed,
                    None => hwnd.is_none_or(|h| !crate::platform::hotkey::set_alpha(h, alpha)),
                };
                if refused {
                    self.fade_failed = true;
                    (pos, done) = (motion.to, true);
                    self.end_fade();
                }
            } else if fade == Some(FadePath::Composed) {
                if let Some(h) = self.hotkey.as_mut() {
                    h.fade = alpha;
                }
                self.redraw();
            }
            let (x, y) = pos;
            if let Some(g) = &self.gpu {
                let (cx, cy) = (x.round() as i32, y.round() as i32);
                if g.window.outer_position().map_or(true, |p| (p.x, p.y) != (cx, cy)) {
                    g.window.set_outer_position(winit::dpi::PhysicalPosition::new(cx, cy));
                }
            }
            if !done {
                next = Some(Instant::now() + Duration::from_millis(8));
            } else if hiding {
                self.finish_hide(by_key, Some(origin));
            } else {
                self.end_fade();
                if let Some(h) = self.hotkey.as_mut() {
                    h.roll = None;
                }
                // Focus that went to another of Termurion's windows during the show comes back
                // (`rollInFinished`); focus in another app stays there (focus_window would force
                // Termurion to the front).
                let fg = foreground();
                if let Some(hwnd) = self.view()
                    && hotkey::retakes_focus_after_show(ours(fg), fg == hwnd)
                    && let Some(g) = &self.gpu
                {
                    g.window.focus_window();
                    crate::platform::hotkey::take_focus(hwnd);
                }
                self.redraw();
            }
        }
        if let Some(b) = back {
            self.enter(b);
        }
        next
    }

    /// The current hotkey window lost focus: an auto-hiding one hides unless focus went to
    /// one of Termurion's own non-terminal windows (Settings, a dialog) or to a sibling.
    pub(super) fn hotkey_focus_lost(&mut self) {
        let guid = match &self.hotkey {
            Some(h) if h.loss_may_hide() => h.guid.clone(),
            _ => return,
        };
        if !self.store.get(&guid).is_some_and(|p| Prefs::from_profile(p).auto_hides) {
            return;
        }
        let fg = foreground();
        let fg_terminal = self.terminal_window_of_hwnd(fg);
        if ours(fg) {
            let Some(other) = fg_terminal else { return };
            let siblings = hotkey::siblings(&guid, &self.hotkey_prefs());
            let sibling = self.hotkey_windows().into_iter().any(|w| w == other) && {
                let me = self.current_window();
                self.enter(other);
                let s = self.hotkey.as_ref().is_some_and(|h| siblings.contains(&h.guid));
                if let Some(m) = me {
                    self.enter(m);
                }
                s
            };
            if sibling || Some(other) == self.current_window() {
                return;
            }
            self.roll_out(false);
        } else {
            self.roll_out(false);
            if let Some(h) = self.hotkey.as_mut() {
                h.was_auto_hidden = true;
            }
        }
    }

    /// The terminal window with this OS handle.
    pub(super) fn terminal_window_of_hwnd(&self, hwnd: isize) -> Option<WindowId> {
        let of = |g: &Gpu| (crate::platform::window::view_of(&g.window) == Some(hwnd)).then(|| g.window.id());
        self.gpu.as_ref().and_then(of).or_else(|| self.windows.parked().find_map(|(_, s)| s.gpu.as_ref().and_then(of)))
    }

    /// Termurion became active again: hotkey windows that hid because another app took focus
    /// come back when their profile says so (Reopen on activation).
    pub(super) fn hotkey_reactivated(&mut self) {
        let back = self.current_window();
        let mut shown = false;
        for w in self.hotkey_windows() {
            self.enter(w);
            let reopen = self.hotkey.as_ref().filter(|h| h.was_auto_hidden && !h.shown).is_some_and(|h| self.store.get(&h.guid).is_some_and(|p| Prefs::from_profile(p).reopens));
            if reopen {
                if let Some(h) = self.hotkey.as_mut() {
                    h.was_auto_hidden = false;
                }
                self.roll_in();
                shown = true;
            }
        }
        if let (Some(b), false) = (back, shown) {
            self.enter(b);
        }
    }

    /// Window > Pin Hotkey Window and the Toggle Pin Hotkey Window key action: the profile's
    /// Pin setting (it is a profile setting, so every window of the profile follows).
    pub(super) fn toggle_pin_hotkey(&mut self, guid: &str) {
        let Some(p) = self.store.get(guid) else { return };
        // Pinned means it does not auto-hide: a window that hides now becomes pinned.
        let becomes_pinned = p.bool("HotKey Window AutoHides");
        self.set_pin_hotkey(guid, becomes_pinned);
    }

    /// The pin indicator's Unpin link (`unpinHotkeyWindowFromURL:`): the session's window, when it is
    /// a pinned hotkey window, hides on losing focus again. Any other session changes nothing.
    pub(super) fn unpin_hotkey_window(&mut self, reference: &str) {
        // Only a pane of this window is in this window's hotkey.
        let in_window = self.ref_pane(reference).is_some_and(|p| self.panes.contains_key(&p));
        let hotkey = self.hotkey.as_ref().map(|h| h.guid.clone()).filter(|_| in_window);
        if let Some(guid) = hotkey::unpin_target(hotkey.as_deref(), self.hotkey_pinned()) {
            let guid = guid.to_string();
            self.set_pin_hotkey(&guid, false);
        }
    }

    /// Writes the profile's Pin setting and refreshes what shows it.
    fn set_pin_hotkey(&mut self, guid: &str, pinned: bool) {
        let Some(p) = self.store.get_mut(guid) else { return };
        p.set("HotKey Window AutoHides", toml::Value::Boolean(!pinned));
        if let Err(e) = self.save_store() {
            self.banners.set("settings", format!("Settings not saved: {e}"));
        }
        self.menus_dirty = true;
        self.sync_checks();
    }

    /// Brings the current window forward; a hidden hotkey window shows the way its hotkey
    /// shows it (nothing may focus it while it is cloaked).
    pub(super) fn bring_forward(&mut self) {
        if self.hotkey.as_ref().is_some_and(|h| !h.shown) {
            self.roll_in();
            return;
        }
        let token = self.activation.take();
        if let Some(g) = &self.gpu {
            g.minimize_window(false);
            match crate::platform::window::activate(&g.window, token.as_deref()) {
                Ok(true) => {}
                Ok(false) => g.window.focus_window(),
                Err(_) => {
                    crate::dlog!("The notification click's window activation failed");
                    g.window.focus_window();
                }
            }
        }
    }

    /// Puts a window on top of Termurion's others and makes it the current one without
    /// activating Termurion, as iTerm2's `makeKeyAndOrderFront:` orders a window front within the
    /// app (Activate's `order_window_front`, `H:3072-3079`); a minimized window is restored
    /// without activation. A hidden hotkey window shows the way its hotkey shows it.
    pub(super) fn order_front(&mut self, id: WindowId) {
        if !self.enter(id) {
            return;
        }
        self.last_window = Some(id);
        if self.hotkey.as_ref().is_some_and(|h| !h.shown) {
            self.roll_in();
            return;
        }
        let Some(h) = self.view() else { return };
        let minimized = self.gpu.as_ref().is_some_and(|g| g.window.is_minimized() == Some(true));
        crate::platform::hotkey::order_front(h, minimized);
    }

    /// Whether the current window is a pinned hotkey window (the menu check).
    pub(super) fn hotkey_pinned(&self) -> bool {
        self.hotkey.as_ref().and_then(|h| self.store.get(&h.guid)).is_some_and(|p| !p.bool("HotKey Window AutoHides"))
    }

    /// Whether the pin indicator shows on this window's panes: the Advanced switch is on and
    /// this is a hotkey window whose profile does not auto-hide (`PS:14295-14304`).
    pub(super) fn in_pinned_hotkey_window(&self) -> bool {
        self.globals.bool("ShowPinnedIndicator") && self.hotkey_pinned()
    }

    /// A window the switcher and Next Window skip: a hidden hotkey window.
    pub(super) fn hidden_hotkey_key(&self, k: u64) -> bool {
        if self.windows.current() == Some(k) {
            return self.hotkey.as_ref().is_some_and(|h| !h.shown);
        }
        self.windows.parked().any(|(kk, s)| *kk == k && s.hotkey.as_ref().is_some_and(|h| !h.shown))
    }

    /// A window Next and Previous Window pass by: a hidden hotkey window, or an open one while
    /// Hotkey windows are excluded from Cycle Through Windows (P6).
    pub(super) fn cycling_skips_key(&self, k: u64) -> bool {
        let state = if self.windows.current() == Some(k) { self.hotkey.as_ref().map(|h| h.shown) } else { self.windows.parked().find(|(kk, _)| **kk == k).and_then(|(_, s)| s.hotkey.as_ref().map(|h| h.shown)) };
        crate::presence::cycling_skips(state, self.globals.bool(crate::presence::EXCLUDED_FROM_CYCLING_KEY))
    }

    /// The app hotkey: Show/hide all windows. Windows has no "hide app", so the terminal
    /// windows are minimized (and shown hotkey windows hidden), then restored. macOS hides the
    /// app only, as iTerm2 does (`hotkey::app_hiding`).
    fn app_hotkey_pressed(&mut self) {
        let hotkeys = self.hotkey_windows();
        let regular: Vec<WindowId> = self.registry.order().into_iter().filter_map(|k| self.window_id_of_key(k)).filter(|w| !hotkeys.contains(w)).collect();
        let how = hotkey::app_hiding(crate::platform::app_events::HAS_APP_HIDING);
        match hotkey::app_press(termurion_in_front(), regular.len()) {
            hotkey::AppAct::HideAll => {
                self.app_hidden.clear();
                for w in regular.iter().copied().filter(|_| how.minimize) {
                    self.enter(w);
                    if let Some(g) = &self.gpu
                        && !g.window.is_minimized().unwrap_or(false) {
                            g.minimize_window(true);
                            self.app_hidden.push(w);
                        }
                }
                for w in hotkeys {
                    self.enter(w);
                    self.roll_out(false);
                }
                if let Some(b) = self.last_window {
                    self.enter(b);
                }
                // macOS keeps an app with no window in front; hiding it hands the front to the app before.
                if how.hide_app {
                    crate::platform::app_events::hide_app();
                }
            }
            hotkey::AppAct::ShowAll => {
                let back = std::mem::take(&mut self.app_hidden);
                for w in &back {
                    if self.enter(*w)
                        && let Some(g) = &self.gpu {
                            g.minimize_window(false);
                        }
                }
                let Some(w) = self.last_window.filter(|w| regular.contains(w)).or_else(|| regular.last().copied()) else { return };
                if !how.show_activates_app {
                    return self.focus_terminal_window(w);
                }
                // The app comes back and forward in one go, its last window key.
                crate::platform::app_events::unhide_app();
                if self.enter(w)
                    && let Some(h) = self.view() {
                        crate::platform::window::set_foreground(h);
                        self.last_window = Some(w);
                    }
            }
            hotkey::AppAct::OpenWindow => self.pending_windows.push(NewWindow::Profile(None)),
        }
    }
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use super::*;

    #[test]
    fn roll_in_all_spaces_sets_fullscreen_auxiliary_without_move_to_active_space() {
        let src = include_str!("hotkey_ui.rs").split("#[cfg(test)]").next().unwrap();
        let body = &src[src.find("fn roll_in(").unwrap()..];
        let body = &body[..body.find("\n    }\n").unwrap()];
        assert!(body.contains("allow_fullscreen_auxiliary(hwnd)"));
        assert!(body.contains("if follows_space") && body.contains("join_active_space(hwnd)"));
    }

    #[cfg(not(target_os = "macos"))]
    fn offscreen(size: (u32, u32)) -> crate::gpu_window::WindowGpu {
        let on = crate::gpu_window::tests::handles();
        let r = crate::render::Renderer::new(&on.device, &on.queue, wgpu::TextureFormat::Bgra8UnormSrgb, "monospace", 16.0);
        crate::gpu_window::WindowGpu::Wgpu(crate::gpu_window::WgpuWindow::offscreen(&on, r, wgpu::TextureFormat::Bgra8UnormSrgb, size))
    }

    /// A loss of focus auto-hides the hotkey window only once it has had focus since its show:
    /// a loss the window manager reports before it has acted on the show leaves it up.
    #[test]
    fn a_loss_before_the_first_focus_does_not_hide() {
        let mut h = HotkeyWin::new("g".into());
        h.shown = true;
        assert!(!h.loss_may_hide(), "shown, never focused");
        h.had_focus = true;
        assert!(h.loss_may_hide(), "focused since the show");
        h.roll = held_show().roll;
        assert!(!h.loss_may_hide(), "rolling");
        let g = super::super::focus_actions(crate::webhost::FocusStep::Normal, true);
        assert!(g.hotkey_focus, "a reported gain notes the focus");
        assert!(super::super::focus_actions(crate::webhost::FocusStep::ReturnFromChild, true).hotkey_focus, "the window is key again");
        for (step, gained) in [(crate::webhost::FocusStep::Normal, false), (crate::webhost::FocusStep::IntoOwnChild, false)] {
            assert!(!super::super::focus_actions(step, gained).hotkey_focus, "{step:?} {gained}");
        }
        // The show clears it, after any frame drawn for the show.
        let src = include_str!("hotkey_ui.rs").split("#[cfg(test)]").next().unwrap();
        let roll_in = &src[src.find("pub(super) fn roll_in(").unwrap()..src.find("pub(super) fn roll_out(").unwrap()];
        let cleared = roll_in.find("h.had_focus = false;").expect("the show clears it");
        assert!(cleared < roll_in.find("focus_window()").unwrap(), "before the show asks for focus");
    }

    fn held_show() -> HotkeyWin {
        let mut h = HotkeyWin::new("g".into());
        h.shown = true;
        let motion = Motion { from: (0.0, 0.0), to: (0.0, 0.0), duration: Duration::from_millis(250), alpha: (0.0, 1.0), ease: false };
        h.roll = Some(Roll { motion, fade: Some(FadePath::Layered), start: Instant::now(), hiding: false, by_key: true, held: None });
        h
    }

    /// Fix round 4, NI1: a move to a monitor at another scale leaves two buffered Resized events
    /// (winit's DPI size, then the style's) after the frame drawn before the show. The late one
    /// configures the surface: the hold ends and the window presents live for the rest of the fade.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn two_late_resizes_end_the_hold_and_present_live() {
        let (b1, b2) = ((900, 700), (1200, 900));
        let mut win = offscreen(b2);
        let mut h = held_show();
        // The frame drawn before the show, at the style's size, then the hold begins.
        win.render(&crate::scene::Frame::default(), None, None).expect("the frame before the show");
        h.drawn = Some((b2, win.marks().content));
        h.roll.as_mut().unwrap().held = Some(win.marks().configured);
        assert!(h.holds(true, win.marks()), "the show holds presents");
        // The Resized arm's surface work for each buffered event.
        for (w, ht) in [b1, b2] {
            if hotkey_motion::resize_configures(true, win.size(), (w, ht)) {
                win.resize(w, ht, 1.0);
            }
        }
        assert!(!h.holds(true, win.marks()), "a configure during the hold ends it");
        assert_eq!(h.drawn_on(win.marks()), None, "the frame before the show is gone");
        assert!(h.fading(), "the opacity steps keep going");
        win.render(&crate::scene::Frame::default(), None, None).expect("a live present");
        assert_eq!(win.size(), b2, "at the style's size");
        // One buffered Resized at the size the show already took leaves the hold alone.
        let mut h = held_show();
        h.roll.as_mut().unwrap().held = Some(win.marks().configured);
        if hotkey_motion::resize_configures(true, win.size(), b2) {
            win.resize(b2.0, b2.1, 1.0);
        }
        assert!(h.holds(true, win.marks()), "no configure, the hold stays");
    }

    /// R4-M1: a pre-show frame that met Lost (the surface made again) presented nothing, so the
    /// show holds no frame and the window presents live; one that presented is held.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_failed_pre_show_frame_holds_nothing() {
        let size = (640, 400);
        let mut win = offscreen(size);
        let mut h = HotkeyWin::new("g".into());
        win.render(&crate::scene::Frame::default(), None, None).unwrap();
        h.drawn = Some((win.size(), win.marks().content));
        let hold = |h: &HotkeyWin, win: &crate::gpu_window::WindowGpu| hotkey_motion::show_hold(h.drawn_on(win.marks()), Some(size), win.marks().configured);
        assert_eq!(hold(&h, &win), Some(win.marks().configured), "the presented frame is held");
        let _ = win.remake_surface();
        assert_eq!(hold(&h, &win), None, "a Lost pre-show frame leaves nothing to hold");
        let src = include_str!("hotkey_ui.rs").split("#[cfg(test)]").next().unwrap();
        let show = &src[src.find("fn roll_in").unwrap()..src.find("fn roll_out").unwrap()];
        assert!(show.contains("hotkey_motion::show_hold("), "roll_in holds through show_hold");
    }

    /// Fix round 4, R3-M2: a remade surface, a rebuilt one and one configured at a new size have
    /// presented nothing, so the next show draws first; a configure at the same size keeps the frame.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_remade_rebuilt_or_resized_surface_has_no_frame() {
        let size = (640, 400);
        let mut win = offscreen(size);
        let mut h = HotkeyWin::new("g".into());
        let present = |win: &mut crate::gpu_window::WindowGpu, h: &mut HotkeyWin| {
            win.render(&crate::scene::Frame::default(), None, None).unwrap();
            h.drawn = Some((win.size(), win.marks().content));
            assert!(!hotkey_motion::needs_frame(h.drawn_on(win.marks()), win.size(), win.size()), "the frame is current");
        };
        present(&mut win, &mut h);
        win.resize(size.0, size.1, 1.0);
        assert_eq!(h.drawn_on(win.marks()), Some(size), "the same size keeps it");
        let _ = win.remake_surface();
        assert!(hotkey_motion::needs_frame(h.drawn_on(win.marks()), win.size(), size), "remade");
        present(&mut win, &mut h);
        let on = crate::gpu_window::tests::handles();
        win.rebuild(&on.shared(), None).expect("a test rebuild");
        assert!(hotkey_motion::needs_frame(h.drawn_on(win.marks()), win.size(), size), "rebuilt");
        present(&mut win, &mut h);
        win.resize(800, 500, 1.0);
        win.resize(size.0, size.1, 1.0);
        assert!(hotkey_motion::needs_frame(h.drawn_on(win.marks()), win.size(), size), "configured at a new size, even back again");
    }

    /// Fix round 4: every configure of a wgpu or Metal surface goes through the one function that
    /// keeps the marks, so a new caller cannot configure without ending a hold.
    #[test]
    fn every_surface_configure_keeps_the_marks() {
        let wgpu_src = include_str!("../gpu_window.rs").split("pub(crate) mod tests").next().unwrap();
        assert_eq!(wgpu_src.matches(".configure(").count() - wgpu_src.matches(".configure()").count(), 1, "one raw configure");
        let one = wgpu_src.split("fn configure_surface(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(one.contains("s.configure(device, config);") && one.contains("marks.note("), "{one}");
        let metal = include_str!("../metal_backend/window.rs");
        // A raw `Surface::configure` would pass a count of `configure_as` alone.
        assert_eq!(metal.matches(".configure(&").count() + metal.matches(".configure_as(&").count(), 1, "one Metal configure");
        let one = metal.split("fn configure_as(&self, made: bool)").nth(1).unwrap().split("\n    }\n").next().unwrap();
        assert!(one.contains("self.marks.note(self.size, made);"), "{one}");
    }
}
