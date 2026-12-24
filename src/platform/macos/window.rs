//! macOS window pieces: the Dock icon suite badge (`ShowSuiteNameInDockIcon`), the title bar's
//! proxy icon and the system's window restoration setting.

use std::cell::{Cell, RefCell};
use std::path::Path;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol};
use objc2::{MainThreadMarker, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationPresentationOptions, NSBezierPath, NSColor, NSCompositingOperation, NSFont, NSFontAttributeName,
    NSForegroundColorAttributeName, NSImage, NSMutableParagraphStyle, NSParagraphStyleAttributeName,
    NSStringDrawing, NSTextAlignment, NSView,
};
use objc2_foundation::{NSAttributedStringKey, NSDictionary, NSPoint, NSRect, NSSize, NSString, NSURL, NSUserDefaults, ns_string};
use winit::platform::macos::WindowExtMacOS;
use winit::window::{Window, WindowId};

use crate::platform::window::{Presentation, SimpleFullScreen, presentation};

thread_local! {
    static ORIGINAL_ICON: RefCell<Option<Retained<NSImage>>> = const { RefCell::new(None) };
    static SUITE_ICON_CACHE: RefCell<Option<(String, Retained<NSImage>)>> = const { RefCell::new(None) };
}

fn render_suite_icon(base: &NSImage, label: &str) -> Retained<NSImage> {
    let size = base.size();
    let w = size.width.max(128.0);
    let h = size.height.max(128.0);
    let target_size = NSSize::new(w, h);
    let base_copy: Retained<NSImage> = Retained::from(base);
    let text = NSString::from_str(label);

    let block = RcBlock::new(move |rect: NSRect| -> Bool {
        base_copy.drawInRect_fromRect_operation_fraction(
            rect,
            NSRect::new(NSPoint::new(0.0, 0.0), base_copy.size()),
            NSCompositingOperation::SourceOver,
            1.0,
        );

        let pill_h = (rect.size.height * 0.28).max(24.0);
        let margin_x = rect.size.width * 0.05;
        let pill_rect = NSRect::new(
            NSPoint::new(margin_x, rect.size.height * 0.05),
            NSSize::new((rect.size.width - margin_x * 2.0).max(20.0), pill_h),
        );
        let radius = pill_h * 0.35;
        let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(pill_rect, radius, radius);
        NSColor::colorWithSRGBRed_green_blue_alpha(0.08, 0.09, 0.12, 0.90).setFill();
        path.fill();
        NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, 0.35).setStroke();
        path.setLineWidth((rect.size.height * 0.015).max(1.0));
        path.stroke();

        let para = NSMutableParagraphStyle::new();
        para.setAlignment(NSTextAlignment::Center);
        let fg = NSColor::whiteColor();
        let keys: [&NSAttributedStringKey; 3] = unsafe {
            [NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyleAttributeName]
        };

        let max_text_w = (pill_rect.size.width - pill_h * 0.35).max(10.0);
        let mut font_size = (pill_h * 0.62).max(10.0);
        while font_size > 8.0 {
            let font = NSFont::boldSystemFontOfSize(font_size);
            let font_obj: &AnyObject = (&*font).as_ref();
            let fg_obj: &AnyObject = (&*fg).as_ref();
            let para_obj: &AnyObject = (&*para).as_ref();
            let attrs = NSDictionary::from_slices(&keys, &[font_obj, fg_obj, para_obj]);
            let measured = unsafe { text.sizeWithAttributes(Some(&attrs)) };
            if measured.width <= max_text_w || font_size <= 8.5 {
                let text_rect = NSRect::new(
                    NSPoint::new(
                        pill_rect.origin.x,
                        pill_rect.origin.y + (pill_rect.size.height - measured.height) / 2.0,
                    ),
                    NSSize::new(pill_rect.size.width, measured.height),
                );
                unsafe { text.drawInRect_withAttributes(text_rect, Some(&attrs)) };
                break;
            }
            font_size -= 1.0;
        }
        Bool::YES
    });

    NSImage::imageWithSize_flipped_drawingHandler(target_size, false, &block)
}

/// Applies or clears the `-suite` name badge on the macOS Dock icon.
pub fn set_suite_badge(_handle: isize, badge: Option<&str>) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let orig = ORIGINAL_ICON.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = app.applicationIconImage();
        }
        slot.clone()
    });
    let Some(base) = orig else {
        return;
    };
    let clean = badge.map(crate::suite::badge_label).filter(|s| !s.is_empty());
    let next = match clean.as_deref() {
        Some(label) => SUITE_ICON_CACHE.with(|cache| {
            let mut slot = cache.borrow_mut();
            if let Some((cached_label, cached_img)) = slot.as_ref()
                && cached_label == label
            {
                return cached_img.clone();
            }
            let rendered = render_suite_icon(&base, label);
            *slot = Some((label.to_string(), rendered.clone()));
            rendered
        }),
        None => base,
    };
    unsafe {
        let _: () = msg_send![&*app, setApplicationIconImage: Some(&*next)];
    }
}

/// System Settings > Desktop & Dock > "Close windows when quitting an application" turned off.
pub fn system_keeps_windows() -> bool {
    keeps_windows(&NSUserDefaults::standardUserDefaults())
}

fn keeps_windows(defaults: &NSUserDefaults) -> bool {
    defaults.boolForKey(ns_string!("NSQuitAlwaysKeepsWindows"))
}

/// AppKit's private flag for "Reopen windows when logging back in" (and restart), which iTerm2
/// reads too (`iTermRestorableStateController.m:72`). False where AppKit no longer has it.
pub fn restores_on_next_launch() -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let app = NSApplication::sharedApplication(mtm);
    if !app.respondsToSelector(objc2::sel!(shouldRestoreStateOnNextLaunch)) {
        return false;
    }
    // A BOOL getter with no arguments, checked above.
    let answer: Bool = unsafe { msg_send![&*app, shouldRestoreStateOnNextLaunch] };
    answer.as_bool()
}

/// Whether `dir` is on a volume of this Mac. AppKit reads the folder for the proxy icon, so a
/// network mount under /Volumes or /net is refused. Reads the mount table: not on the UI thread.
pub fn on_local_volume(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return false };
    let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // statfs fills `fs` when it returns 0, and only then is it read.
    unsafe { libc::statfs(path.as_ptr(), fs.as_mut_ptr()) == 0 && fs.assume_init().f_flags & libc::MNT_LOCAL as u32 != 0 }
}

/// The non-native full screen windows of this run (main thread).
#[derive(Default)]
struct Simple {
    state: SimpleFullScreen<WindowId>,
    views: Vec<(WindowId, isize)>,
    /// Wanted full screen while on no screen: entered once they hold the keyboard.
    waiting: Vec<WindowId>,
}

thread_local! {
    static SIMPLE: RefCell<Simple> = RefCell::default();
    /// "Auto-hide menu bar in non-native fullscreen", on by default as in iTerm2.
    static HIDE_MENU: Cell<bool> = const { Cell::new(true) };
}

pub fn set_hide_menu_bar(on: bool) {
    HIDE_MENU.set(on);
}

pub fn enter_simple(window: &Window) {
    let id = window.id();
    // winit panics entering on a window with no screen (one ordered out at launch).
    if window.current_monitor().is_none() {
        SIMPLE.with_borrow_mut(|s| s.waiting.push(id));
        return;
    }
    if !window.set_simple_fullscreen(true) {
        return;
    }
    SIMPLE.with_borrow_mut(|s| {
        s.views.retain(|v| v.0 != id);
        s.views.extend(crate::platform::window::view_of(window).map(|v| (id, v)));
        s.state.entered(id, window.has_focus());
    });
    apply_presentation();
}

pub fn leave_simple(window: &Window) {
    let id = window.id();
    if window.simple_fullscreen() {
        window.set_simple_fullscreen(false);
    }
    let changed = SIMPLE.with_borrow_mut(|s| {
        s.waiting.retain(|w| *w != id);
        s.views.retain(|v| v.0 != id);
        s.state.left(&id)
    });
    if changed {
        apply_presentation();
    }
}

pub fn full_screen_focus(window: &Window, focused: bool) {
    let id = window.id();
    let waited = focused && SIMPLE.with_borrow_mut(|s| s.waiting.iter().position(|w| *w == id).map(|i| s.waiting.remove(i)).is_some());
    if waited {
        enter_simple(window);
    }
    if SIMPLE.with_borrow_mut(|s| s.state.focused(id, focused)) {
        apply_presentation();
    }
}

/// Sets the app's presentation options from the key window, over whatever winit just saved or
/// restored, and keeps a full screen window under a menu bar that stays.
fn apply_presentation() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(mtm);
    let (full, view) = SIMPLE.with_borrow(|s| (s.state.key_is_full(), s.views.iter().find(|v| Some(v.0) == s.state.key()).map(|v| v.1)));
    let ui_element = app.activationPolicy() != NSApplicationActivationPolicy::Regular;
    let want = presentation(full, HIDE_MENU.get(), ui_element);
    app.setPresentationOptions(match want {
        Presentation::Normal => NSApplicationPresentationOptions::Default,
        Presentation::HideDock => NSApplicationPresentationOptions::AutoHideDock,
        Presentation::HideDockAndMenuBar => NSApplicationPresentationOptions::AutoHideDock | NSApplicationPresentationOptions::AutoHideMenuBar,
    });
    let Some(view) = view.filter(|_| full) else { return };
    // A view in `views` belongs to a live window: `leave_simple` takes it out before the window goes.
    let view: &NSView = unsafe { &*(view as *const NSView) };
    let Some(window) = view.window() else { return };
    let Some(screen) = window.screen() else { return };
    let mut frame = screen.frame();
    if want == Presentation::HideDock {
        let visible = screen.visibleFrame();
        frame.size.height = visible.origin.y + visible.size.height - frame.origin.y;
    }
    window.setFrame_display(frame, true);
}

/// Sets the represented URL of the window holding `view` to `dir`, which the caller has judged local.
pub fn set_proxy_icon(view: isize, dir: Option<&Path>) {
    if MainThreadMarker::new().is_none() || view == 0 {
        return;
    }
    // The handle is the live window's NSView, and this is the main thread.
    let view: &NSView = unsafe { &*(view as *const NSView) };
    let Some(window) = view.window() else { return };
    let url = dir.and_then(Path::to_str).map(|d| NSURL::fileURLWithPath_isDirectory(&NSString::from_str(d), true));
    window.setRepresentedURL(url.as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::AnyThread;

    #[test]
    fn appkit_still_answers_should_restore_on_next_launch() {
        use objc2::ClassType;
        assert!(NSApplication::class().instance_method(objc2::sel!(shouldRestoreStateOnNextLaunch)).is_some());
    }

    #[test]
    fn restoration_policy_0_reads_nsquitalwayskeepswindows() {
        let suite = NSString::from_str("dev.termurion.test.restoration");
        let d = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite)).expect("a suite");
        for on in [true, false] {
            d.setBool_forKey(on, ns_string!("NSQuitAlwaysKeepsWindows"));
            assert_eq!(keeps_windows(&d), on);
        }
        d.removePersistentDomainForName(&suite);
    }
}
