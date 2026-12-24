//! macOS window pieces: the Dock icon suite badge (`ShowSuiteNameInDockIcon`), the title bar's
//! proxy icon and the system's window restoration setting.

use std::cell::RefCell;
use std::path::Path;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{MainThreadMarker, msg_send};
use objc2_app_kit::{
    NSApplication, NSBezierPath, NSColor, NSCompositingOperation, NSFont, NSFontAttributeName,
    NSForegroundColorAttributeName, NSImage, NSMutableParagraphStyle, NSParagraphStyleAttributeName,
    NSStringDrawing, NSTextAlignment, NSView,
};
use objc2_foundation::{NSAttributedStringKey, NSDictionary, NSPoint, NSRect, NSSize, NSString, NSURL, NSUserDefaults, ns_string};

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
