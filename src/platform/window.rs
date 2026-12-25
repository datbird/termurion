//! Raw native-handle window operations: the pointer, the window under a point, show and hide, the
//! tool-window style, monitors. A handle is the HWND on Windows. On Unix an app window has no such
//! handle (`hwnd_of` is None), so the app never reaches the rest with one; the Unix versions answer
//! None or false for a handle they are given anyway.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use winit::window::Window;

use crate::layout::Rect;

#[cfg(unix)]
use super::unix::window as imp;
#[cfg(windows)]
use super::windows::window as imp;

/// The app id: the macOS bundle id, the X11 window class and the Wayland app id, and the name of
/// the Linux `.desktop` file, so a launcher finds the running window.
pub const APP_ID: &str = "dev.termurion.Termurion";

/// Alerts and small dialogs draw their own frame (Linux: winit cannot take minimize and maximize
/// off a frame there); Windows and macOS keep the system's.
pub const DIALOGS_DRAW_OWN_FRAME: bool = cfg!(target_os = "linux");

/// Alerts and small dialogs on Windows have only a close button in the system's title bar, as Linux's
/// own title row does (macOS keeps its traffic lights).
pub const DIALOGS_CLOSE_ONLY: bool = cfg!(target_os = "windows");

/// Alerts and small dialogs take their content's height (measured before they show), on every OS.
pub const DIALOGS_FIT_CONTENT: bool = cfg!(any(target_os = "linux", target_os = "macos", target_os = "windows"));

/// A new window's attributes: every Termurion window starts here, so each carries the app id
/// and a dock groups them all under the one launcher.
pub fn attributes() -> winit::window::WindowAttributes {
    with_app_id(Window::default_attributes())
}

/// `attrs` carrying the app id where the window system takes one (X11 class, Wayland app id).
pub fn with_app_id(attrs: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
    #[cfg(all(unix, not(target_os = "macos")))]
    let attrs = {
        use winit::platform::wayland::WindowAttributesExtWayland;
        use winit::platform::x11::WindowAttributesExtX11;
        WindowAttributesExtX11::with_name(WindowAttributesExtWayland::with_name(attrs, APP_ID, "termurion"), APP_ID, "termurion")
    };
    attrs
}

/// How `show` changes a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    Hide,
    Show,
    ShowNoActivate,
    ShowMaximized,
    ShowMinimizedNoActivate,
    /// Shown, with no activation, in whatever state it last had (`SW_SHOWNA`).
    ShowAsIs,
}

/// How `flash` calls for attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flash {
    /// The taskbar button once.
    Once,
    /// The taskbar button until the window is in front.
    UntilFront,
    /// The button and the caption once.
    OnceAll,
    /// Stops a flash.
    Stop,
}

/// A window's native handle, when the OS gives it one.
/// `title` as the OS title bar can draw it. Linux leaves out a character no installed font has
/// (the desktop draws the bar with its own fonts); Windows and macOS fall back to a font that has it.
pub fn os_title(title: &str) -> std::borrow::Cow<'_, str> {
    imp::os_title(title)
}

/// The title a window last sent to the window system, kept with that window so it goes when the
/// window goes (a closed window's id can come back for a new one). A title is sent only when it
/// changes: Wayland passes every `set_title` to the compositor, and the frame loop computes it
/// each frame.
#[derive(Default)]
pub struct SentTitle(Option<String>);

impl SentTitle {
    /// True when `title` differs from what was sent last (and records it).
    pub fn changed(&mut self, title: &str) -> bool {
        if self.0.as_deref() == Some(title) {
            return false;
        }
        self.0 = Some(title.to_string());
        true
    }

    /// Sets `window`'s title unless this window already sent that one.
    pub fn send(&mut self, window: &Window, title: &str) {
        if self.changed(title) {
            window.set_title(title);
        }
    }
}

/// The proxy icon a window last asked for, kept with that window like `SentTitle`, and the
/// answer of the folder probe, which runs off the UI thread (a dead mount must not stop frames).
#[derive(Default)]
pub struct SentProxy {
    sent: Option<PathBuf>,
    asked: u64,
    answer: Arc<Mutex<Option<(u64, Option<PathBuf>)>>>,
}

impl SentProxy {
    /// True when `dir` differs from what was asked last (and records it).
    pub fn changed(&mut self, dir: Option<&Path>) -> bool {
        if self.sent.as_deref() == dir {
            return false;
        }
        self.sent = dir.map(Into::into);
        self.asked += 1;
        true
    }

    /// Asks `ok` about `dir` on a thread of its own, then calls `wake`.
    pub fn probe(&self, dir: PathBuf, ok: impl FnOnce(&Path) -> bool + Send + 'static, wake: impl FnOnce() + Send + 'static) {
        let (asked, answer) = (self.asked, self.answer.clone());
        let _ = std::thread::Builder::new().name("proxy-icon".into()).spawn(move || {
            let shown = ok(&dir).then_some(dir);
            {
                let mut slot = answer.lock().unwrap_or_else(|e| e.into_inner());
                if slot.as_ref().is_none_or(|(t, _)| *t < asked) {
                    *slot = Some((asked, shown));
                }
            }
            wake();
        });
    }

    /// The finished probe's folder (None inside: show no icon), once, and only while it is
    /// still the one wanted.
    pub fn answer(&mut self) -> Option<Option<PathBuf>> {
        let done = self.answer.lock().unwrap_or_else(|e| e.into_inner()).take();
        done.filter(|(t, _)| *t == self.asked).map(|(_, dir)| dir)
    }
}

/// The folder the proxy icon should show: `local_dir` (the session's, None for a remote one) while
/// the setting is on.
pub fn proxy_target(enabled: bool, local_dir: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    if enabled { local_dir() } else { None }
}

/// Whether the icon may show `dir`: a folder the path judge passes, on a volume of this machine.
pub fn proxy_dir_ok(dir: &Path) -> bool {
    crate::localfs::is_local_dir(dir) && imp::on_local_volume(dir)
}

/// Whether AppKit will restore windows at the next launch whatever the setting (log in, restart).
pub fn restores_on_next_launch() -> bool {
    imp::restores_on_next_launch()
}

/// What the app asks of the Dock and menu bar for its non-native full screen windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presentation {
    Normal,
    /// The Dock hides itself; the menu bar stays.
    HideDock,
    HideDockAndMenuBar,
}

/// What the key non-native full screen window's screen carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenHas {
    pub dock: bool,
    pub menu: bool,
}

/// Only the key window counts (`iTermPresentationController`): `key` is its screen when it is in
/// non-native full screen. `hide_menu` is "Auto-hide menu bar in non-native fullscreen"; a
/// UIElement cannot affect the menu bar. AppKit auto-hides a menu bar only with the Dock hidden.
pub fn presentation(key: Option<ScreenHas>, hide_menu: bool, ui_element: bool) -> Presentation {
    let Some(screen) = key else { return Presentation::Normal };
    if hide_menu && !ui_element && screen.menu {
        Presentation::HideDockAndMenuBar
    } else if screen.dock {
        Presentation::HideDock
    } else {
        Presentation::Normal
    }
}

/// `NSApplicationPresentationOptions` bits.
pub const AUTO_HIDE_DOCK: usize = 1 << 0;
const HIDE_DOCK: usize = 1 << 1;
pub const AUTO_HIDE_MENU_BAR: usize = 1 << 2;
pub const NATIVE_FULL_SCREEN: usize = 1 << 10;
/// Disable process switching, force quit, session termination and menu bar transparency.
const NEEDS_HIDDEN_DOCK: usize = 1 << 5 | 1 << 6 | 1 << 7 | 1 << 9;

/// What the presentation options should read, from what they were (before winit wrote its own),
/// with iTerm2's guards; None to write nothing. macOS drops them while the app is inactive.
pub fn presentation_options(current: usize, want: Presentation, active: bool) -> Option<usize> {
    if !active {
        return None;
    }
    let mask = AUTO_HIDE_DOCK | AUTO_HIDE_MENU_BAR;
    let mut options = current & !mask
        | match want {
            Presentation::Normal => 0,
            Presentation::HideDock => AUTO_HIDE_DOCK,
            Presentation::HideDockAndMenuBar => mask,
        };
    // A native full screen space loses its title bar without its auto-hide bits (issue 9164).
    if options & NATIVE_FULL_SCREEN != 0 {
        options |= current & mask;
    }
    // AppKit raises on these without a hidden Dock; a Spaces change shows them for a moment.
    if options & NEEDS_HIDDEN_DOCK != 0 && options & (AUTO_HIDE_DOCK | HIDE_DOCK) == 0 {
        return None;
    }
    Some(options)
}

/// The screen the Dock was last seen on, after options `options` were written with the key
/// window on `key` (its screen, and whether the Dock shows there). Only a screen seen with the
/// Dock counts; while the Dock stays hidden the last one is kept, and showing it forgets it
/// (`_lastScreen = currentScreenWithDock ?: _lastScreen`, `iTermPresentationController.m`).
pub fn dock_screen_after<R: Copy>(prev: Option<R>, options: usize, key: Option<(R, bool)>) -> Option<R> {
    if options & AUTO_HIDE_DOCK == 0 {
        return None;
    }
    match key {
        Some((screen, true)) => Some(screen),
        _ => prev,
    }
}

/// How many times options AppKit would refuse are tried again (`maxAttempts`).
const PRESENTATION_RETRIES: u32 = 10;

/// After the try numbered `attempt` found options AppKit would refuse (a Spaces change shows
/// their bits for a moment): the next try's number and when it runs, a second later, up to
/// `PRESENTATION_RETRIES` (`retryUpdateWithAttempt:`); None to wait for the next update.
pub fn presentation_retry(attempt: u32) -> Option<(u32, std::time::Duration)> {
    (attempt < PRESENTATION_RETRIES).then(|| (attempt + 1, std::time::Duration::from_secs(1)))
}

/// Which windows are in non-native full screen and which holds the keyboard. winit saves and
/// restores the options per window, which sticks with two windows or a hidden one, so the app
/// sets them from this after every change. Each method answers whether to apply them again.
pub struct SimpleFullScreen<K> {
    full: Vec<K>,
    key: Option<K>,
    /// A write was skipped: the next focus change makes it, full screen windows or not.
    owed: bool,
}

impl<K> Default for SimpleFullScreen<K> {
    fn default() -> Self {
        SimpleFullScreen { full: Vec::new(), key: None, owed: false }
    }
}

impl<K: Copy + PartialEq> SimpleFullScreen<K> {
    pub fn entered(&mut self, window: K, has_focus: bool) -> bool {
        if !self.full.contains(&window) {
            self.full.push(window);
        }
        if has_focus {
            self.key = Some(window);
        }
        true
    }

    /// Left full screen, or closed.
    pub fn left(&mut self, window: &K) -> bool {
        let had = self.full.len();
        self.full.retain(|w| w != window);
        had != self.full.len()
    }

    /// A hidden window loses the keyboard too.
    pub fn focused(&mut self, window: K, on: bool) -> bool {
        if on {
            self.key = Some(window);
        } else if self.key == Some(window) {
            self.key = None;
        }
        !self.full.is_empty() || self.owed
    }

    pub fn defer(&mut self) {
        self.owed = true;
    }

    pub fn applied(&mut self) {
        self.owed = false;
    }

    pub fn key_is_full(&self) -> bool {
        self.key.is_some_and(|k| self.full.contains(&k))
    }

    pub fn key(&self) -> Option<K> {
        self.key
    }
}

/// "Auto-hide menu bar in non-native fullscreen", as the next change applies it.
pub fn set_hide_menu_bar_in_full_screen(on: bool) {
    imp::set_hide_menu_bar_in_full_screen(on)
}

/// A window gained or lost the keyboard.
pub fn full_screen_focus(window: &Window, focused: bool) {
    imp::full_screen_focus(window, focused)
}

/// Shows `dir` as the title bar's proxy icon (macOS representedURL), or takes the icon away.
pub fn set_proxy_icon(window: &Window, dir: Option<&std::path::Path>) -> Result<(), super::Unsupported> {
    imp::set_proxy_icon(window, dir)
}

/// The system's "keep windows when quitting" setting, None where the OS has none.
pub fn system_keeps_windows() -> Option<bool> {
    imp::system_keeps_windows()
}

/// Whether full screen uses the OS's own (`UseLionStyleFullscreen`): hotkey windows and floating
/// panels never do (`toggleFullScreenShouldUseLionFullScreen`).
pub fn native_full_screen(lion_setting: bool, hotkey: bool, accessory: bool) -> bool {
    lion_setting && !hotkey && !accessory
}

/// Full screen of either kind.
pub fn is_full_screen(window: &Window) -> bool {
    imp::is_full_screen(window)
}

/// In macOS's own full screen (its own Space). False elsewhere.
pub fn in_native_full_screen(window: &Window) -> bool {
    cfg!(target_os = "macos") && window.fullscreen().is_some()
}

/// Enters or leaves full screen. `native` picks the kind on macOS; leaving undoes whichever is on.
pub fn set_full_screen(window: &Window, on: bool, native: bool, monitor: Option<winit::monitor::MonitorHandle>) {
    imp::set_full_screen(window, on, native, monitor)
}

/// For a window about to go: non-native full screen hides the Dock and menu bar app-wide, so it
/// is left first.
pub fn leave_simple_full_screen(window: &Window) {
    imp::leave_simple_full_screen(window)
}

/// Why a macOS-only window setting does nothing here.
pub fn unsupported_setting(key: &str) -> Option<super::Unsupported> {
    let (feature, plural) = match key {
        "EnableProxyIcon" => ("The proxy icon", false),
        "UseLionStyleFullscreen" => ("Native full screen windows", true),
        _ => return None,
    };
    (!cfg!(target_os = "macos")).then_some(super::Unsupported { feature, plural })
}

/// Starts, off the UI thread, what `os_title` needs to know (Linux: the title bar's font).
pub fn prepare_os_title(window: &Window) {
    imp::prepare_os_title(window)
}

pub fn hwnd_of(window: &Window) -> Option<isize> {
    imp::hwnd_of(window)
}

/// The native handle menus and the hotkey window take: the HWND on Windows (the same value
/// `hwnd_of` gives), the window's NSView on macOS, none on Linux. `hwnd_of` stays None on macOS so
/// no Windows-only path wakes up there.
pub fn view_of(window: &Window) -> Option<isize> {
    imp::view_of(window)
}

/// Brings `window` front with a notification click's activation token where the window system
/// asks for one (Wayland). Ok(false): nothing was done, raise it the usual way.
pub fn activate(window: &Window, token: Option<&str>) -> Result<bool, String> {
    imp::activate(window, token)
}

/// Lets go of what `activate` keeps on the window system's display, while the display lives.
pub fn forget_activation() {
    imp::forget_activation()
}

/// The pointer's screen point.
/// Flashes the window for attention. Unix has no handle to flash (the app never holds one).
pub fn flash(hwnd: isize, how: Flash) {
    imp::flash(hwnd, how)
}

/// Applies or clears the Dock/taskbar/title suite badge (`ShowSuiteNameInDockIcon`).
pub fn set_suite_badge(handle: isize, badge: Option<&str>) {
    imp::set_suite_badge(handle, badge)
}

/// Drops any per-window suite badge tracking when a window closes.
pub fn forget_suite_badge(handle: isize) {
    imp::forget_suite_badge(handle)
}

/// The window is snapped to a half or a quarter of the screen (`IsWindowArranged`, Windows 10 and later).
pub fn is_arranged(hwnd: isize) -> bool {
    imp::is_arranged(hwnd)
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    imp::cursor_pos()
}

/// The top-level window under a screen point.
pub fn root_at(x: i32, y: i32) -> Option<isize> {
    imp::root_at(x, y)
}

/// A screen point in a window's client pixels.
pub fn screen_to_client(hwnd: isize, x: i32, y: i32) -> Option<(i32, i32)> {
    imp::screen_to_client(hwnd, x, y)
}

/// Asks the OS to put a window in front. False when it refused or cannot.
pub fn set_foreground(hwnd: isize) -> bool {
    imp::set_foreground(hwnd)
}

/// Whether a window is the foreground one.
pub fn is_foreground(hwnd: isize) -> bool {
    imp::is_foreground(hwnd)
}

pub fn is_minimized(hwnd: isize) -> bool {
    imp::is_minimized(hwnd)
}

pub fn is_maximized(hwnd: isize) -> bool {
    imp::is_maximized(hwnd)
}

/// Shows or hides a window.
pub fn show(hwnd: isize, how: Show) {
    imp::show(hwnd, how)
}

/// Whether a window has the tool-window style (no taskbar button, no Alt+Tab entry).
pub fn tool_style(hwnd: isize) -> bool {
    imp::tool_style(hwnd)
}

/// Sets or clears the tool-window style.
pub fn set_tool_style(hwnd: isize, want: bool) {
    imp::set_tool_style(hwnd, want)
}

/// Makes a popup click-through, never active, and out of the taskbar.
pub fn set_overlay_style(hwnd: isize) {
    imp::set_overlay_style(hwnd)
}

/// The work area and the whole of the monitor a window is on, in pixels.
pub fn monitor_rects(hwnd: isize) -> Option<(Rect, Rect)> {
    imp::monitor_rects(hwnd)
}

/// A window's restore placement: (show command, flags, normal rect as left/top/right/bottom, shift of
/// the work area from the monitor origin). The shift is zero for a tool window, whose placement is
/// in screen coordinates already.
pub fn placement(hwnd: isize) -> Option<(u32, u32, [i32; 4], (i32, i32))> {
    imp::placement(hwnd)
}

#[cfg(all(test, target_os = "linux"))] // test: windows on a private X server are Linux's
mod tests {

    /// Every window is built from `attributes`, so none goes without the app id (on Wayland a
    /// dock would not group it with the launcher).
    #[test]
    fn every_window_carries_the_app_id() {
        fn walk(dir: &std::path::Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    if !p.ends_with("platform") {
                        walk(&p, out);
                    }
                } else if p.extension().is_some_and(|x| x == "rs") && std::fs::read_to_string(&p).unwrap().contains(concat!("default_", "attributes()")) {
                    out.push(p.display().to_string());
                }
            }
        }
        let mut found = Vec::new();
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
        assert!(found.is_empty(), "windows built without platform::window::attributes: {found:?}");
    }
    use std::io::Read;

    #[test]
    fn the_desktop_file_names_the_app_id() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/linux");
        let file = dir.join(format!("{}.desktop", super::APP_ID));
        let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        let has = |line: &str| text.lines().any(|l| l == line);
        assert!(has(&format!("StartupWMClass={}", super::APP_ID)), "{text}");
        assert!(has("Exec=termurion %U"), "{text}");
        assert!(has("Categories=System;TerminalEmulator;"), "{text}");
    }

    use std::process::{Command, Stdio};

    use winit::application::ApplicationHandler;
    use winit::event::WindowEvent;
    use winit::event_loop::{ActiveEventLoop, EventLoop};
    use winit::platform::pump_events::EventLoopExtPumpEvents;
    use winit::platform::x11::EventLoopBuilderExtX11;
    use winit::window::{Window, WindowId};

    struct Two(Vec<Window>);

    impl ApplicationHandler for Two {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            if self.0.is_empty() {
                for _ in 0..2 {
                    self.0.push(el.create_window(Window::default_attributes()).unwrap());
                }
            }
        }
        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    }

    /// The part that needs a display: the parent test starts one and runs this in a child.
    #[test]
    #[ignore = "run by linux_views_are_distinct_per_window, which gives it an X server"]
    fn two_windows_on_the_display() {
        let mut el = EventLoop::builder().with_x11().with_any_thread(true).build().unwrap();
        let mut app = Two(Vec::new());
        el.pump_app_events(Some(std::time::Duration::from_millis(200)), &mut app);
        assert_eq!(app.0.len(), 2, "both windows exist");
        let a = super::view_of(&app.0[0]).expect("a view for the first");
        let b = super::view_of(&app.0[1]).expect("a view for the second");
        println!("VIEWS {a} {b}");
        assert_ne!(a, b, "one token per window");
        assert!(super::hwnd_of(&app.0[0]).is_none(), "no HWND on Linux");
    }

    #[test]
    fn linux_views_are_distinct_per_window() {
        // A private X server on a display it picks itself.
        let mut xvfb = Command::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", "800x600x24", "-nolisten", "tcp"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("Xvfb is installed (the Linux checks need it)");
        let mut num = String::new();
        let mut out = xvfb.stdout.take().unwrap();
        let mut byte = [0u8; 1];
        while out.read(&mut byte).unwrap_or(0) == 1 && byte[0] != b'\n' {
            num.push(byte[0] as char);
        }
        let me = std::env::current_exe().unwrap();
        let run = Command::new(me)
            .args(["--exact", "platform::window::tests::two_windows_on_the_display", "--ignored", "--nocapture", "--test-threads=1"])
            .env("DISPLAY", format!(":{}", num.trim()))
            .env_remove("WAYLAND_DISPLAY")
            .output();
        let _ = xvfb.kill();
        let _ = xvfb.wait();
        let run = run.unwrap();
        let text = String::from_utf8_lossy(&run.stdout).to_string() + &String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{text}");
        assert!(text.contains("VIEWS "), "{text}");
    }
}

#[cfg(test)]
mod title_tests {
    use super::SentTitle;

    /// A title goes out only when it changes.
    #[test]
    fn a_title_is_sent_only_when_it_changes() {
        let mut t = SentTitle::default();
        assert!(t.changed("x"));
        assert!(!t.changed("x"), "the same title again: nothing sent");
        assert!(t.changed("y"));
        assert!(t.changed("x"));
    }

    /// A window that closes takes its last title with it: a new window, even one that gets the
    /// closed window's id back (a freed address on Wayland and macOS, a reused HWND), sends the same
    /// title again. The record lives in the window's own state, never in a table keyed by id.
    #[test]
    fn a_new_window_on_a_reused_id_still_sends_its_title() {
        let (id, title) = (winit::window::WindowId::from(7u64), "user@host: ~    Alt+Shift+1");
        let mut windows: std::collections::HashMap<winit::window::WindowId, SentTitle> = Default::default();
        assert!(windows.entry(id).or_default().changed(title));
        windows.remove(&id); // closed: its state is dropped
        assert!(windows.entry(id).or_default().changed(title), "the new window on the same id sends it");
        let me = include_str!("window.rs").split("#[cfg(test)]").next().unwrap();
        assert!(!me.contains("thread_local!") && !me.contains("HashMap<winit::window::WindowId"), "no title table keyed by id");
        let app = include_str!("../app/mod.rs");
        let gpu = &app[app.find("struct Gpu {").unwrap()..];
        assert!(gpu[..gpu.find("\n}").unwrap()].contains("title_sent: crate::platform::window::SentTitle"), "kept with the window");
        assert!(app.contains("gpu.title_sent.send(&gpu.window, "));
    }
}

#[cfg(test)]
mod portable_tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// Waits for the probe thread's answer.
    fn answer(sent: &mut SentProxy, woken: &std::sync::mpsc::Receiver<()>) -> Option<Option<PathBuf>> {
        woken.recv_timeout(std::time::Duration::from_secs(10)).expect("the probe wakes the window");
        sent.answer()
    }

    #[test]
    fn proxy_icon_follows_the_session_directory() {
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        let mut sent = SentProxy::default();
        assert!(!sent.changed(None), "a new window has no icon to take away");
        assert!(sent.changed(Some(a)));
        assert!(!sent.changed(Some(a)));
        assert!(sent.changed(Some(b)), "cd moves the icon");
        assert!(sent.changed(None), "a remote session or the setting off clears it");

        assert_eq!(proxy_target(false, || panic!("off: the pane is not asked")), None);
        assert_eq!(proxy_target(true, || None), None, "a remote pane has no directory");
        assert_eq!(proxy_target(true, || Some(a.into())), Some(a.into()));
    }

    #[test]
    fn proxy_icon_probe_runs_off_the_caller_and_drops_stale_answers() {
        let (tx, woken) = std::sync::mpsc::channel();
        let mut sent = SentProxy::default();
        let me = std::thread::current().id();
        sent.changed(Some(Path::new("/a")));
        let t = tx.clone();
        sent.probe("/a".into(), move |_| std::thread::current().id() != me, move || t.send(()).unwrap());
        assert_eq!(answer(&mut sent, &woken), Some(Some("/a".into())));
        assert_eq!(sent.answer(), None, "handed over once");
        // The directory moved on before the probe ended.
        let t = tx.clone();
        sent.probe("/a".into(), |_| true, move || t.send(()).unwrap());
        sent.changed(Some(Path::new("/b")));
        assert_eq!(answer(&mut sent, &woken), None);
        let t = tx.clone();
        sent.probe("/b".into(), |_| false, move || t.send(()).unwrap());
        assert_eq!(answer(&mut sent, &woken), Some(None), "a refused folder shows none");
    }

    #[test]
    fn proxy_icon_takes_only_a_local_folder() {
        let td = crate::test_tmp::TempDir::new("proxy-dir");
        let file = td.path().join("f");
        std::fs::write(&file, "x").unwrap();
        assert!(proxy_dir_ok(td.path()));
        assert!(!proxy_dir_ok(&file) && !proxy_dir_ok(&td.path().join("missing")));
    }

    #[test]
    fn lion_fullscreen_setting_picks_native() {
        use super::native_full_screen as native;
        assert!(native(true, false, false));
        assert!(!native(false, false, false), "UseLionStyleFullscreen off");
        assert!(!native(true, true, false), "hotkey windows cannot enter Lion full screen");
        assert!(!native(true, false, true), "nor can floating panels");
        let row = crate::schema::find_global("UseLionStyleFullscreen").expect("the row");
        assert_eq!((row.label.as_str(), row.default.as_ref().and_then(|d| d.as_bool()), row.only_on.as_deref()), ("Native full screen windows", Some(true), Some("macos")));
    }

    #[test]
    fn simple_full_screen_never_leaves_the_dock_hidden() {
        use Presentation::{HideDock, HideDockAndMenuBar, Normal};
        let on = |dock, menu| ScreenHas { dock, menu };
        assert_eq!(presentation(None, true, false), Normal);
        assert_eq!(presentation(Some(on(true, true)), true, false), HideDockAndMenuBar);
        assert_eq!(presentation(Some(on(true, true)), false, false), HideDock, "Auto-hide menu bar off");
        assert_eq!(presentation(Some(on(true, true)), true, true), HideDock, "a UIElement cannot touch the menu bar");
        assert_eq!(presentation(Some(on(false, true)), false, false), Normal, "the Dock is on another screen");
        assert_eq!(presentation(Some(on(false, false)), true, false), Normal, "neither is on this screen");
        assert_eq!(presentation(Some(on(false, true)), true, false), HideDockAndMenuBar, "AppKit hides no menu bar over a shown Dock");
        let now = |s: &SimpleFullScreen<u8>| presentation(s.key_is_full().then_some(on(true, true)), true, false);

        // A full screen hotkey window entered while hidden, then shown and hidden.
        let mut s = SimpleFullScreen::default();
        assert!(!s.focused(1, true), "nothing to apply with no full screen window");
        assert!(s.entered(2, false));
        assert_eq!(now(&s), Normal);
        assert!(s.focused(2, true));
        assert_eq!(now(&s), HideDockAndMenuBar);
        assert!(s.focused(2, false));
        assert_eq!(now(&s), Normal, "hidden or no longer key");
        assert!(s.focused(1, true));
        assert_eq!(now(&s), Normal);

        // Two full screen windows, left in either order.
        let mut s = SimpleFullScreen::default();
        s.entered(1, true);
        s.focused(1, false);
        s.entered(2, true);
        s.focused(2, false);
        s.focused(1, true);
        assert!(s.left(&1));
        assert_eq!(now(&s), Normal, "the key window left");
        s.focused(1, false);
        s.focused(2, true);
        assert_eq!(now(&s), HideDockAndMenuBar);
        assert!(s.left(&2));
        assert_eq!(now(&s), Normal);
        assert!(!s.left(&2), "a window that never entered changes nothing");
        assert!(!s.focused(1, true));

        // Closing a window that is not key leaves the key one hidden.
        let mut s = SimpleFullScreen::default();
        s.entered(1, true);
        s.entered(2, false);
        s.left(&2);
        assert_eq!(now(&s), HideDockAndMenuBar);
    }

    #[test]
    fn native_full_screen_keeps_its_presentation_options() {
        let mask = AUTO_HIDE_DOCK | AUTO_HIDE_MENU_BAR;
        // What AppKit holds while a native full screen window is key.
        let native = NATIVE_FULL_SCREEN | mask;
        // A full screen hotkey window is window 2, the native window is 3.
        for hotkey_shown_first in [false, true] {
            let mut s = SimpleFullScreen::default();
            s.entered(2, false);
            if hotkey_shown_first {
                s.focused(2, true);
                s.focused(2, false);
            }
            assert!(s.focused(3, true));
            assert!(!s.key_is_full(), "a native full screen window is not one of these");
            let want = presentation(None, true, false);
            assert_eq!(presentation_options(native, want, true), Some(native), "focusing it changes nothing");
        }
        // The hotkey window entering while the native one is key: winit writes over the options,
        // so the ones from before are put back.
        assert_eq!(presentation_options(native, Presentation::Normal, true), Some(native));
        assert_eq!(presentation_options(native, Presentation::HideDockAndMenuBar, true), Some(native));

        assert_eq!(presentation_options(mask, Presentation::Normal, true), Some(0));
        assert_eq!(presentation_options(0, Presentation::HideDock, true), Some(AUTO_HIDE_DOCK));
        assert_eq!(presentation_options(1 << 9 | mask, Presentation::Normal, true), None, "a bit that needs a hidden Dock: AppKit would raise");
        assert_eq!(presentation_options(mask, Presentation::Normal, false), None, "never written while inactive");

        // A window that left while the app was inactive is put right at the next focus.
        let mut s = SimpleFullScreen::default();
        s.entered(1, true);
        s.left(&1);
        s.defer();
        assert!(s.focused(9, true), "still owed");
        s.applied();
        assert!(!s.focused(9, true));
    }

    /// R-E5a: only a screen seen with the Dock is the Dock's (`_lastScreen = currentScreenWithDock
    /// ?: _lastScreen`); showing the Dock forgets it.
    #[test]
    fn the_dock_screen_is_one_seen_with_the_dock() {
        // The key window is on screen 1, the Dock on screen 2: hiding the Dock with the menu bar
        // records nothing new.
        assert_eq!(dock_screen_after(None, AUTO_HIDE_DOCK | AUTO_HIDE_MENU_BAR, Some((1, false))), None);
        assert_eq!(dock_screen_after(Some(2), AUTO_HIDE_DOCK | AUTO_HIDE_MENU_BAR, Some((1, false))), Some(2));
        assert_eq!(dock_screen_after(Some(2), AUTO_HIDE_DOCK, None), Some(2));
        assert_eq!(dock_screen_after(None, AUTO_HIDE_DOCK, Some((2, true))), Some(2));
        assert_eq!(dock_screen_after(Some(2), 0, Some((2, true))), None);
    }

    /// R-E5b: options AppKit would refuse are tried again a second later, up to 10 times.
    #[test]
    fn invalid_presentation_options_are_retried_each_second() {
        assert_eq!(presentation_retry(0), Some((1, std::time::Duration::from_secs(1))));
        assert_eq!(presentation_retry(9), Some((10, std::time::Duration::from_secs(1))));
        assert_eq!(presentation_retry(10), None);
    }

    #[test]
    fn menu_bar_setting_applies_at_once() {
        let m = include_str!("../app/mod.rs");
        let changed = &m[m.find("    pub(super) fn globals_changed(").unwrap()..];
        assert!(changed[..changed.find("\n    }\n").unwrap()].contains("set_hide_menu_bar_in_full_screen("));
    }
}
