//! The tray Quit crash of 1.1.21 (macOS), replayed against the vendored winit: Termurion's menu
//! bar status item opens its menu (`status_item::pop`, a nested menu loop) from a user event,
//! inside winit's end-of-pass callback; the pick posts another user event that the same drain
//! takes at once and ends the loop there, so winit's exit runs in that callback while AppKit's menu
//! window still waits in its pool. Stock winit sent `-close` to every window then, AppKit's too,
//! which crashed in the pool drain on macOS 27. A window this probe makes with plain AppKit stands
//! for AppKit's own: the exit must leave it alone and close winit's window.
//!
//! It needs the main thread and the GUI session: `scripts/check-unix --mac-only --probe trayquit`
//! runs it there (`launchctl asuser`). Prints PASS or FAIL lines; exits non-zero on a failure.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    std::process::exit(macos::run());
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    use core_foundation_sys::date::CFAbsoluteTimeGetCurrent;
    use core_foundation_sys::base::CFRelease;
    use core_foundation_sys::runloop::{CFRunLoopAddTimer, CFRunLoopGetMain, CFRunLoopTimerCreate, CFRunLoopTimerInvalidate, CFRunLoopTimerRef, kCFRunLoopCommonModes};
    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSApplication, NSBackingStoreType, NSMenu, NSWindow, NSWindowStyleMask};
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
    use termurion::platform::macos::status_item;
    use winit::application::ApplicationHandler;
    use winit::event::WindowEvent;
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
    use winit::platform::run_on_demand::EventLoopExtRunOnDemand;
    use winit::window::{Window, WindowId};

    #[derive(Debug)]
    enum Ev {
        /// The status item was clicked: open its menu (Termurion's `UserEvent::Tray`).
        Tray,
        /// The menu's item was picked (Termurion's `UserEvent::Menu("... Quit Termurion")`).
        Quit,
    }

    thread_local! {
        static OPEN_MENU: Cell<*const NSMenu> = const { Cell::new(std::ptr::null()) };
    }

    /// Fires inside the menu's own tracking loop: pick the item, as a person would.
    extern "C" fn pick(_t: CFRunLoopTimerRef, _info: *mut c_void) {
        let m = OPEN_MENU.get();
        if m.is_null() {
            return;
        }
        // SAFETY: the menu is alive for the whole `pop` call that this timer fires within.
        let menu = unsafe { &*m };
        println!("windows while the menu is open: {}", windows());
        menu.performActionForItemAtIndex(0);
        menu.cancelTracking();
    }

    fn windows() -> String {
        let mtm = MainThreadMarker::new().unwrap();
        let app = NSApplication::sharedApplication(mtm);
        let names: Vec<String> = app.windows().iter().map(|w| format!("{}{}", w.class().name().to_string_lossy(), if w.isVisible() { "" } else { " (hidden)" })).collect();
        names.join(", ")
    }

    struct Probe {
        proxy: EventLoopProxy<Ev>,
        window: Option<Window>,
        foreign: Option<Retained<NSWindow>>,
        menu: Option<muda::Menu>,
        started: Instant,
        clicked: bool,
        /// From the menu's `pop` until this pass's `about_to_wait`: the drain that ran the menu.
        menu_drain: bool,
        picked: bool,
        quit_in_pop: bool,
        destroyed: bool,
        fails: u32,
    }

    impl Probe {
        fn check(&mut self, ok: bool, what: &str) {
            if ok {
                println!("PASS {what}");
            } else {
                println!("FAIL {what}");
                self.fails += 1;
            }
        }
    }

    impl ApplicationHandler<Ev> for Probe {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.window.is_some() {
                return;
            }
            let attrs = Window::default_attributes().with_title("tray quit probe").with_inner_size(winit::dpi::LogicalSize::new(320.0, 200.0));
            self.window = Some(event_loop.create_window(attrs).expect("a winit window"));
            let mtm = MainThreadMarker::new().unwrap();
            let frame = NSRect::new(NSPoint::new(420.0, 300.0), NSSize::new(300.0, 160.0));
            // SAFETY: main thread; a plain titled window that this probe keeps.
            let w = unsafe { NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), frame, NSWindowStyleMask::Titled, NSBackingStoreType::Buffered, false) };
            // SAFETY: the probe holds the window, so a close must not free it.
            unsafe { w.setReleasedWhenClosed(false) };
            w.setTitle(&NSString::from_str("not winit's"));
            w.orderFront(None);
            self.foreign = Some(w);
            if let Err(e) = status_item::set(true) {
                println!("FAIL the status item: {e}");
                self.fails += 1;
                event_loop.exit();
            }
        }

        fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Ev) {
            match event {
                Ev::Tray => {
                    self.clicked = true;
                    let menu = muda::Menu::new();
                    menu.append(&muda::MenuItem::with_id("quit", "Quit Probe", true, None)).unwrap();
                    let ns = muda::ContextMenu::ns_menu(&menu);
                    OPEN_MENU.set(ns as *const NSMenu);
                    // SAFETY: a one-shot timer on the main run loop in the common modes, which
                    // include the menu's tracking mode. Invalidated and released after `pop`.
                    let timer = unsafe {
                        let t = CFRunLoopTimerCreate(std::ptr::null(), CFAbsoluteTimeGetCurrent() + 0.6, 0.0, 0, 0, pick, std::ptr::null_mut());
                        CFRunLoopAddTimer(CFRunLoopGetMain(), t, kCFRunLoopCommonModes);
                        t
                    };
                    let Some(view) = status_item::button_view() else {
                        println!("FAIL the status item has no button");
                        self.fails += 1;
                        return event_loop.exit();
                    };
                    self.menu_drain = true;
                    self.picked = status_item::pop(view, ns);
                    OPEN_MENU.set(std::ptr::null());
                    // SAFETY: the timer made above; invalidating a fired one-shot timer is a no-op.
                    unsafe {
                        CFRunLoopTimerInvalidate(timer);
                        CFRelease(timer as *const c_void);
                    }
                    println!("windows after the menu closed: {}", windows());
                    // As the pick handler kept it (`popup_menu`) until the pick arrives.
                    self.menu = Some(menu);
                }
                Ev::Quit => {
                    // The pre-fix path: the Quit runs in the drain that ran the menu.
                    self.quit_in_pop = self.menu_drain;
                    // As `quit_write_out` does: the status item goes, then the loop ends.
                    let _ = status_item::set(false);
                    event_loop.exit();
                }
            }
        }

        fn window_event(&mut self, _event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
            if matches!(event, WindowEvent::Destroyed) {
                self.destroyed = true;
            }
        }

        fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
            // The drain that ran the menu is over.
            self.menu_drain = false;
            // The status item needs a moment in the menu bar before its button can be clicked.
            if !self.clicked && self.started.elapsed() > Duration::from_millis(1500) {
                let _ = self.proxy.send_event(Ev::Tray);
            }
            // No pick at all. A menu that never closes keeps this from running; check-unix's stall
            // guard is the backstop for that hang.
            if self.started.elapsed() > Duration::from_secs(20) {
                println!("FAIL no pick ended the loop");
                self.fails += 1;
                event_loop.exit();
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(100)));
        }
    }

    pub fn run() -> i32 {
        let mut event_loop = EventLoop::<Ev>::with_user_event().build().expect("an event loop on the main thread");
        let proxy = event_loop.create_proxy();
        let picks = proxy.clone();
        muda::MenuEvent::set_event_handler(Some(move |_e: muda::MenuEvent| {
            let _ = picks.send_event(Ev::Quit);
        }));
        let mut probe = Probe { proxy, window: None, foreign: None, menu: None, started: Instant::now(), clicked: false, menu_drain: false, picked: false, quit_in_pop: false, destroyed: false, fails: 0 };
        let ran = event_loop.run_app_on_demand(&mut probe);
        // Reaching here at all means the pool of the callback that ran the menu drained cleanly.
        probe.check(ran.is_ok(), "the loop ended without an error");
        probe.check(probe.clicked && probe.picked, "the status item menu opened and an item was picked in it");
        probe.check(probe.quit_in_pop, "the Quit ended the loop in the drain that ran the menu");
        probe.check(probe.destroyed, "winit's exit closed winit's own window");
        let foreign_open = probe.foreign.as_ref().is_some_and(|w| w.isVisible());
        probe.check(foreign_open, "winit's exit left a window it did not make open (Termurion patch 8)");
        println!("windows at the end: {}", windows());
        drop(probe.menu.take());
        if let Some(w) = probe.foreign.take() {
            w.close();
        }
        if probe.fails == 0 {
            println!("tray quit probe: no crash, every check passed");
            0
        } else {
            1
        }
    }
}
