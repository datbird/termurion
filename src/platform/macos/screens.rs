//! The screens as AppKit sees them, for SetWindowFrame (`PseudoTerminal windowSetFrame:`): the
//! visible frame of each (the menu bar and the Dock left out) and the narrowest a titled window can
//! be dragged.

use objc2::MainThreadMarker;
use objc2_app_kit::{NSDisplayGamut, NSScreen, NSWindow, NSWindowStyleMask};
use objc2_foundation::NSString;

/// Each screen's visible frame in points, top-left origin and y down from the top of the main screen
/// (the space `CGDisplayBounds` and winit use). None off the main thread.
pub fn visible_frames() -> Option<Vec<(f64, f64, f64, f64)>> {
    let mtm = MainThreadMarker::new()?;
    let screens = NSScreen::screens(mtm);
    let main_height = screens.firstObject()?.frame().size.height;
    Some(
        screens
            .iter()
            .map(|s| {
                let v = s.visibleFrame();
                crate::osc1337::from_appkit_frame((v.origin.x, v.origin.y, v.size.width, v.size.height), main_height)
            })
            .collect(),
    )
}

/// The style of Termurion's decorated window (winit's): a title bar with its close, minimize and zoom
/// buttons, which is what sets how narrow the bar can get.
fn title_bar_style() -> NSWindowStyleMask {
    NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable | NSWindowStyleMask::Resizable
}

/// `NSWindow.minFrameWidth(withTitle: "", styleMask: titled, closable, miniaturizable, resizable)`: how narrow a person can drag a titled
/// window (its title bar buttons need that much), in points.
pub fn min_titled_width() -> Option<f64> {
    let mtm = MainThreadMarker::new()?;
    Some(NSWindow::minFrameWidthWithTitle_styleMask(&NSString::from_str(""), title_bar_style(), mtm))
}

/// What the screen `window` is on can show: the EDR headroom it can reach (iTerm2's
/// `iTermHDREngager` reads the same property), whether it can represent Display P3, and that the
/// float layer format is always there. None of this is read per frame.
pub fn screen_caps(window: &NSWindow) -> crate::hdr::DisplayCaps {
    let Some(screen) = window.screen() else { return crate::hdr::DisplayCaps::default() };
    let headroom = screen.maximumPotentialExtendedDynamicRangeColorComponentValue() as f32;
    crate::hdr::DisplayCaps { wide_format: true, headroom: headroom.is_finite().then_some(headroom.max(1.0)), wide_gamut: screen.canRepresentDisplayGamut(NSDisplayGamut::P3), sdr_white_nits: None }
}
