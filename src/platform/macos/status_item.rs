//! The menu bar status item: the macOS form of the Windows notification area icon. It is there
//! under the same rule (`resident::icon_wanted`), and a click opens the same menu
//! (`App::show_tray_menu`), popped from the item itself. Main thread only.

use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use block2::RcBlock;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{define_class, msg_send, sel, AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSCellImagePosition, NSColor, NSCompositingOperation, NSEventMask, NSFont, NSFontAttributeName, NSFontWeightBold, NSForegroundColorAttributeName,
    NSImage, NSMenu, NSMutableParagraphStyle, NSParagraphStyleAttributeName, NSRectFillUsingOperation, NSStatusBar, NSStatusBarButton, NSStatusItem, NSStringDrawing, NSTextAlignment,
};
use objc2_foundation::{NSAttributedStringKey, NSData, NSDictionary, NSNotification, NSNotificationCenter, NSObject, NSPoint, NSRect, NSSize, NSString};

type Click = Box<dyn Fn(bool) + Send + Sync>;
static ON_CLICK: OnceLock<Click> = OnceLock::new();

/// NSVariableStatusItemLength: adapts to icon alone or icon + text.
const VARIABLE: f64 = -1.0;
/// The picture is drawn at 36 px and shown at 18 points (sharp on Retina).
const PIXELS: u32 = 36;
const POINTS: f64 = 18.0;

define_class!(
    // Takes the item's click and hands it to the app, which opens the menu.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TermurionStatusItemTarget"]
    struct Target;

    impl Target {
        #[unsafe(method(clicked:))]
        fn clicked(&self, _sender: &AnyObject) {
            fire(ON_CLICK.get());
        }
    }
);

/// Any click is the menu, as a status item's is (true is the tray's menu click).
fn fire(on: Option<&Click>) {
    if let Some(f) = on {
        f(true);
    }
}

struct Item {
    item: Retained<NSStatusItem>,
    _target: Retained<Target>,
    base_image: Option<Retained<NSImage>>,
}

thread_local! {
    static ITEM: RefCell<Option<Item>> = const { RefCell::new(None) };
    static DISPLAY: RefCell<crate::menu_bar_item::Display> = RefCell::new(crate::menu_bar_item::Display::default());
}

/// What a click on the item does.
pub fn on_click(f: Click) {
    let _ = ON_CLICK.set(f);
}

fn picture() -> Option<Retained<NSImage>> {
    let png = crate::presence::tray_template_png(PIXELS);
    if png.is_empty() {
        return None;
    }
    let data = NSData::with_bytes(&png);
    let image = NSImage::initWithData(NSImage::alloc(), &data)?;
    image.setSize(NSSize::new(POINTS, POINTS));
    // A template is tinted by AppKit, so it reads on a light and a dark menu bar.
    image.setTemplate(true);
    Some(image)
}

fn render_badge_image(label: &str, base: &NSImage) -> Retained<NSImage> {
    let size = base.size();
    let base_copy: Retained<NSImage> = Retained::from(base);
    let text = NSString::from_str(label);
    let block = RcBlock::new(move |rect: NSRect| -> Bool {
        let color = NSColor::systemOrangeColor();
        color.setFill();
        NSRectFillUsingOperation(rect, NSCompositingOperation::SourceOver);
        base_copy.drawInRect_fromRect_operation_fraction(
            rect,
            NSRect::new(NSPoint::new(0.0, 0.0), base_copy.size()),
            NSCompositingOperation::DestinationIn,
            1.0,
        );
        // Clear the center of the sun/ring mark and draw the badge glyph in orange.
        let clear = NSRect::new(NSPoint::new(4.5, 3.5), NSSize::new(9.0, 11.0));
        NSRectFillUsingOperation(clear, NSCompositingOperation::Clear);

        let label_rect = NSRect::new(NSPoint::new(4.0, 2.5), NSSize::new(10.0, 13.0));
        let para = NSMutableParagraphStyle::new();
        para.setAlignment(NSTextAlignment::Center);
        let font = unsafe { NSFont::monospacedDigitSystemFontOfSize_weight(10.5, NSFontWeightBold) };
        let keys: [&NSAttributedStringKey; 3] = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyleAttributeName] };
        let font_obj: &AnyObject = (&*font).as_ref();
        let color_obj: &AnyObject = (&*color).as_ref();
        let para_obj: &AnyObject = (&*para).as_ref();
        let attrs = NSDictionary::from_slices(&keys, &[font_obj, color_obj, para_obj]);
        unsafe {
            let text_size = text.sizeWithAttributes(Some(&attrs));
            let text_rect = NSRect::new(
                NSPoint::new(label_rect.origin.x, label_rect.origin.y + (label_rect.size.height - text_size.height) / 2.0),
                NSSize::new(label_rect.size.width, text_size.height),
            );
            text.drawInRect_withAttributes(text_rect, Some(&attrs));
        }
        Bool::YES
    });
    let img = NSImage::imageWithSize_flipped_drawingHandler(size, false, &block);
    img.setTemplate(false);
    img
}

fn apply_display(button: &NSStatusBarButton, base: Option<&NSImage>, display: &crate::menu_bar_item::Display) {
    if display.error {
        match base {
            Some(img) => {
                button.setImage(Some(img));
                button.setTitle(&NSString::from_str(&display.text));
            }
            None => button.setTitle(&NSString::from_str(&format!("T {}", display.text))),
        }
    } else if let Some(label) = &display.badge {
        button.setTitle(&NSString::from_str(""));
        match base {
            Some(img) => {
                let badged = render_badge_image(label, img);
                button.setImage(Some(&badged));
            }
            None => button.setTitle(&NSString::from_str(label)),
        }
    } else {
        match base {
            Some(img) => {
                button.setImage(Some(img));
                button.setTitle(&NSString::from_str(&display.text));
            }
            None => {
                let fallback = if display.text.is_empty() { "T".to_string() } else { format!("T {}", display.text) };
                button.setTitle(&NSString::from_str(&fallback));
            }
        }
    }
    button.setToolTip(Some(&NSString::from_str(&crate::menu_bar_item::tooltip(display))));
}

/// Updates the menu bar status item text, badge, and tooltip without recreating the item.
pub fn set_display(display: &crate::menu_bar_item::Display) {
    DISPLAY.with_borrow_mut(|d| *d = display.clone());
    let Some(mtm) = MainThreadMarker::new() else { return };
    ITEM.with_borrow(|slot| {
        let Some(item) = slot.as_ref() else { return };
        let Some(button) = item.item.button(mtm) else { return };
        apply_display(&button, item.base_image.as_deref(), display);
    });
}

/// Puts the item in the menu bar, or takes it out. Twice is safe.
pub fn set(on: bool) -> Result<(), String> {
    let Some(mtm) = MainThreadMarker::new() else { return Err("The menu bar icon can only change on the main thread".into()) };
    ITEM.with_borrow_mut(|slot| {
        if !on {
            if let Some(old) = slot.take() {
                // The button's target is unretained: clear it so no pointer outlives the target.
                if let Some(b) = old.item.button(mtm) {
                    unsafe { b.setTarget(None) };
                }
                NSStatusBar::systemStatusBar().removeStatusItem(&old.item);
            }
            return Ok(());
        }
        if slot.is_some() {
            return Ok(());
        }
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(VARIABLE);
        let Some(button) = item.button(mtm) else {
            NSStatusBar::systemStatusBar().removeStatusItem(&item);
            return Err("The menu bar gave Termurion no icon button".into());
        };
        button.setImagePosition(NSCellImagePosition::ImageLeading);
        let base_image = picture();
        let display = DISPLAY.with_borrow(|d| d.clone());
        apply_display(&button, base_image.as_deref(), &display);
        let target: Retained<Target> = unsafe { msg_send![Target::alloc(mtm), init] };
        // SAFETY: the target lives as long as the item (both are kept in ITEM).
        unsafe {
            button.setTarget(Some(&target));
            button.setAction(Some(sel!(clicked:)));
        }
        // Open on the press, as menu bar items do, for either button.
        let _ = button.sendActionOn(NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown);
        *slot = Some(Item { item, _target: target, base_image });
        Ok(())
    })
}

/// The item's button view (the menu's anchor), while it is in the menu bar.
pub fn button_view() -> Option<isize> {
    let mtm = MainThreadMarker::new()?;
    ITEM.with_borrow(|slot| slot.as_ref().and_then(|i| i.item.button(mtm)).map(|b| Retained::as_ptr(&b) as isize))
}

/// Opens `menu` from the item, under it in the menu bar. True only when an item was picked;
/// false for a dismissed menu or when `view` is not the item's button.
pub fn pop(view: isize, menu: *mut std::ffi::c_void) -> bool {
    if menu.is_null() || button_view() != Some(view) {
        return false;
    }
    let Some(mtm) = MainThreadMarker::new() else { return false };
    // Taken out of ITEM first: the menu runs its own loop, and a pass in it may change the item.
    // The target is kept too, so it outlives the click even if the item is taken down meanwhile.
    let Some((item, _target)) = ITEM.with_borrow(|slot| slot.as_ref().map(|i| (i.item.clone(), i._target.clone()))) else { return false };
    let Some(button) = item.button(mtm) else { return false };
    // SAFETY: muda's live NSMenu, kept by the caller for this call.
    let menu: &NSMenu = unsafe { &*(menu as *const NSMenu) };
    // The item owns the menu only while it is open, so a later click comes to `clicked:` again.
    item.setMenu(Some(menu));
    // The menu posts this when an item sends its action; a dismissal posts nothing.
    let picked = Arc::new(AtomicBool::new(false));
    let seen = picked.clone();
    let block = RcBlock::new(move |_n: NonNull<NSNotification>| seen.store(true, Ordering::Relaxed));
    let center = NSNotificationCenter::defaultCenter();
    let name = NSString::from_str("NSMenuDidSendActionNotification");
    // SAFETY: main thread; the block touches only an atomic. The guard removes it, a panic too.
    let token = unsafe { center.addObserverForName_object_queue_usingBlock(Some(&name), None, None, &block) };
    let _observer = Observer { center: center.clone(), token };
    unsafe { button.performClick(None) };
    item.setMenu(None);
    picked.load(Ordering::Relaxed)
}

/// An observer token taken off its notification center when the guard goes, however `pop` ends.
struct Observer<T: objc2::Message> {
    center: Retained<NSNotificationCenter>,
    token: Retained<T>,
}

impl<T: objc2::Message> Drop for Observer<T> {
    fn drop(&mut self) {
        // SAFETY: the token is the object the center handed out for this observer.
        unsafe { self.center.removeObserver(&*(Retained::as_ptr(&self.token) as *const AnyObject)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A click on the item is the tray's menu click, and no handler is no crash.
    #[test]
    fn a_click_is_the_tray_menu_click() {
        let got = Arc::new(AtomicBool::new(false));
        let seen = got.clone();
        let handler: Click = Box::new(move |menu| seen.store(menu, Ordering::SeqCst));
        fire(None);
        assert!(!got.load(Ordering::SeqCst));
        fire(Some(&handler));
        assert!(got.load(Ordering::SeqCst));
    }
}

thread_local! {
    static DOCK: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// The Dock icon: Regular shows it, Accessory takes it away (closed to the menu bar). Coming
/// back to Regular does not activate the app, so it is activated here and a window made key.
/// Only a change does anything, so a modal that is open is left alone. Main thread only.
pub fn set_dock(on: bool) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // A launch starts Regular: nothing to do until the Dock icon has to go.
    if DOCK.get().unwrap_or(true) == on {
        DOCK.set(Some(on));
        return;
    }
    let app = NSApplication::sharedApplication(mtm);
    let policy = if on { NSApplicationActivationPolicy::Regular } else { NSApplicationActivationPolicy::Accessory };
    if !app.setActivationPolicy(policy) {
        return;
    }
    DOCK.set(Some(on));
    if on {
        app.activateIgnoringOtherApps(true);
        let windows = app.windows();
        // Only a window of ours: `NSApp.windows` also lists AppKit's (a menu's, the color panel).
        if let Some(w) = windows.iter().find(|w| is_winit_window(w) && w.isVisible() && w.canBecomeKeyWindow()) {
            w.makeKeyAndOrderFront(None);
        }
    }
}

/// Whether `w` is one of winit's windows (every terminal, settings and panel window is), not one
/// AppKit made for itself.
pub fn is_winit_window(w: &objc2_app_kit::NSWindow) -> bool {
    use objc2::runtime::{AnyClass, NSObjectProtocol};
    AnyClass::get(c"WinitWindow").is_some_and(|cls| w.isKindOfClass(cls))
}
