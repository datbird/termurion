//! Physical pixel bounds conversion to AppKit `NSRect` points.

use objc2_app_kit::NSView;
use objc2_foundation::{NSPoint, NSRect, NSSize};

/// Converts physical top-left pixel bounds `(left, top, right, bottom)` to bottom-left AppKit
/// points inside a content view of `content_height_pt` points.
pub fn to_view_frame(bounds_px: (i32, i32, i32, i32), scale: f64, content_height_pt: f64) -> NSRect {
    to_view_frame_flipped(bounds_px, scale, content_height_pt, false)
}

/// Converts physical top-left pixel bounds `(left, top, right, bottom)` to points, flipping the
/// vertical axis unless `flipped` is true (as in winit's `WinitView`).
pub fn to_view_frame_flipped(
    bounds_px: (i32, i32, i32, i32),
    scale: f64,
    content_height_pt: f64,
    flipped: bool,
) -> NSRect {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let (left, top, right, bottom) = bounds_px;
    let x_pt = f64::from(left) / s;
    let top_pt = f64::from(top) / s;
    let w_pt = f64::from(right.saturating_sub(left).max(0)) / s;
    let h_pt = f64::from(bottom.saturating_sub(top).max(0)) / s;
    let y_pt = if flipped {
        top_pt
    } else {
        content_height_pt - top_pt - h_pt
    };
    NSRect::new(NSPoint::new(x_pt, y_pt), NSSize::new(w_pt, h_pt))
}

/// Computes the AppKit frame for `bounds_px` inside `parent`, respecting `flipped` and `scale`.
pub fn frame_for_parent(
    parent: &NSView,
    bounds_px: (i32, i32, i32, i32),
    scale_override: Option<f64>,
    flipped: bool,
) -> NSRect {
    let scale = scale_override
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or_else(|| {
            parent
                .window()
                .map(|w| w.backingScaleFactor())
                .filter(|s| s.is_finite() && *s > 0.0)
                .unwrap_or(1.0)
        });
    let height_pt = parent.bounds().size.height;
    to_view_frame_flipped(bounds_px, scale, height_pt, flipped)
}
