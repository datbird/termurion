//! The shared `NSColorPanel` run as a modal dialog with OK and Cancel.

use objc2::sel;
use objc2::MainThreadOnly;
use objc2_app_kit::{NSApplication, NSButton, NSColor, NSColorPanel, NSColorSpace, NSModalResponseStop, NSView, NSWindowStyleMask};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

use crate::palette::{Rgb, rgb};

/// The picked color, or None for Cancel. Every caller is on the UI thread; off it nothing can be
/// shown, which is logged and reads as Cancel.
pub fn choose(initial: Option<Rgb>) -> Option<Rgb> {
    let Some(mtm) = MainThreadMarker::new() else {
        crate::dlog!("The color dialog needs the main thread");
        return None;
    };
    let app = NSApplication::sharedApplication(mtm);
    let panel = NSColorPanel::sharedColorPanel(mtm);
    if let Some(c) = initial {
        panel.setColor(&ns_color(c));
    }
    panel.setShowsAlpha(false);
    let row = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(200.0, 40.0)));
    // Both buttons message the app itself, which ends the modal session.
    let button = |title: &str, action, key: &str, x: f64| {
        // SAFETY: the target outlives the button, and both selectors are NSApplication's.
        let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(&app), Some(action), mtm) };
        b.setKeyEquivalent(&NSString::from_str(key));
        b.setFrame(NSRect::new(NSPoint::new(x, 4.0), NSSize::new(92.0, 32.0)));
        row.addSubview(&b);
    };
    button("Cancel", sel!(abortModal), "\u{1b}", 4.0);
    button("OK", sel!(stopModal), "\r", 104.0);
    panel.setAccessoryView(Some(&row));
    // A closed panel would leave the modal session running with nothing to click.
    let style = panel.styleMask();
    panel.setStyleMask(style & !NSWindowStyleMask::Closable);
    let answer = app.runModalForWindow(&panel);
    let picked = panel.color();
    panel.orderOut(None);
    panel.setAccessoryView(None);
    panel.setStyleMask(style);
    (answer == NSModalResponseStop).then(|| rgb_of(&picked)).flatten()
}

fn ns_color(Rgb { r, g, b }: Rgb) -> objc2::rc::Retained<NSColor> {
    let part = |v: u8| f64::from(v) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(part(r), part(g), part(b), 1.0)
}

/// The color as 8-bit sRGB; None for one with no RGB form.
fn rgb_of(color: &NSColor) -> Option<Rgb> {
    let c = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    let part = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(rgb(part(c.redComponent()), part(c.greenComponent()), part(c.blueComponent())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_color_keeps_its_bytes_through_nscolor() {
        for c in [rgb(0, 0, 0), rgb(0xfb, 0x6b, 0x62), rgb(255, 255, 255)] {
            assert_eq!(rgb_of(&ns_color(c)), Some(c));
        }
    }
}
