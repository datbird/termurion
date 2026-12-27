//! How a hotkey window moves when it shows and hides: the edge styles slide in from outside
//! their edge (top, bottom, and right, as in iTerm2; left does not), over 0.25 s with CSS
//! ease-in, unless the hidden frame would lie on another monitor. Every style
//! also fades (opacity 0 to 1 on a show, 1 to 0 on a hide) over the same time.

use std::time::Duration;

use crate::frames;
use crate::layout::Rect;

/// iTerm2's hotkeyTermAnimationDuration default.
pub const DURATION: Duration = Duration::from_millis(250);

/// Whether a window style slides (the others show and hide at once).
pub fn slides(style: i64) -> bool {
    matches!(style, frames::TOP_PERCENT | frames::TOP_CELLS | frames::BOTTOM_PERCENT | frames::BOTTOM_CELLS | frames::RIGHT_PERCENT | frames::RIGHT_CELLS)
}

/// Where a shown frame `shown` sits while hidden, for its style, on the monitor work area
/// `work` (Windows coordinates, y down).
pub fn hidden_origin(style: i64, shown: Rect, work: Rect) -> (f32, f32) {
    match style {
        frames::TOP_PERCENT | frames::TOP_CELLS => (shown.x, work.y - shown.h),
        frames::BOTTOM_PERCENT | frames::BOTTOM_CELLS => (shown.x, work.y + work.h),
        frames::RIGHT_PERCENT | frames::RIGHT_CELLS => (work.x + work.w, shown.y),
        _ => (shown.x, shown.y),
    }
}

/// A slide is allowed unless the hidden frame overlaps a monitor other than `own`.
pub fn slide_allowed(hidden: Rect, own: Rect, monitors: &[Rect]) -> bool {
    let overlaps = |a: Rect, b: Rect| a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
    !monitors.iter().any(|m| *m != own && overlaps(hidden, *m))
}

/// CSS ease-in, cubic-bezier(0.42, 0, 1, 1): progress at time fraction `t`.
pub fn ease_in(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t == 0.0 || t == 1.0 {
        return t;
    }
    let bezier = |s: f64, p1: f64, p2: f64| 3.0 * (1.0 - s) * (1.0 - s) * s * p1 + 3.0 * (1.0 - s) * s * s * p2 + s * s * s;
    // x(s) rises from 0 to 1: find s where x(s) = t, then y(s).
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    for _ in 0..40 {
        let mid = (lo + hi) / 2.0;
        if bezier(mid, 0.42, 1.0) < t as f64 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    bezier((lo + hi) / 2.0, 0.0, 1.0) as f32
}

/// A window moving from one origin to another.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    pub from: (f32, f32),
    pub to: (f32, f32),
    pub duration: Duration,
    /// The window's opacity at the start and at the end (a show runs 0 to 1, a hide 1 to 0).
    pub alpha: (f32, f32),
    /// Whether position and opacity ease in (the style's curve) or run linearly.
    pub ease: bool,
}

impl Motion {
    /// The origin and the opacity `elapsed` into the motion, and whether it is over.
    pub fn at(&self, elapsed: Duration) -> ((f32, f32), f32, bool) {
        if self.duration.is_zero() || elapsed >= self.duration {
            return (self.to, self.alpha.1, true);
        }
        // An edge or left style eases in (position and opacity together, even when the slide is refused); the others are linear.
        let t = elapsed.as_secs_f32() / self.duration.as_secs_f32();
        let p = if self.ease { ease_in(t) } else { t };
        ((self.from.0 + (self.to.0 - self.from.0) * p, self.from.1 + (self.to.1 - self.from.1) * p), self.alpha.0 + (self.alpha.1 - self.alpha.0) * p, false)
    }
}

/// Whether a window style fades while it shows and hides (every style: iTerm2 fades traditional
/// full screen too, `PHK:747-757`; only Lion full screen asserts, and Termurion has none).
pub fn fades(_style: i64) -> bool {
    true
}

/// Whether a style's motion eases in: the edge styles and the left styles, whether or not the
/// slide runs (`PHK:513-535`, `:726-768`); the others are linear.
pub fn eases(style: i64) -> bool {
    slides(style) || matches!(style, frames::LEFT_PERCENT | frames::LEFT_CELLS)
}

/// The two ways a window can fade.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FadePath {
    /// The window's own opacity (a layered window with `LWA_ALPHA` on Windows, the window's
    /// alpha value on macOS, the opacity property on X11): the whole window fades, title bar
    /// included, as iTerm2 animates the window's `alphaValue`. Either surface.
    Layered,
    /// The renderer scales the premultiplied target (a window on the alpha surface): only the
    /// client drawing fades, so it is used only when the layered path is off.
    Composed,
}

/// The layered path is on: the desktop-session check on the Windows test machine (Intel UHD 770
/// and NVIDIA RTX 4080 SUPER) recorded a clean, linear 250 ms fade of the whole window, title bar
/// included, with no blank, black or flashing frame, as iTerm2's fade. The ruling is in
/// docs/superpowers/rulings/m13u-rulings.txt (FADE_LAYERED).
pub const FADE_LAYERED: bool = true;
pub const FADE_COMPOSED: bool = true;

/// Whether a window must draw and present a frame before its fade starts: the frame it last
/// presented (`drawn`, at the surface's size then) is not at the window's size now (a new window,
/// one resized while hidden, one the show moved to a monitor of another size), or its surface is
/// not at the window's size yet. Where a fade presents nothing
/// (`platform::hotkey::FADE_SKIPS_PRESENTS`), it would otherwise fade in an empty or stretched
/// surface.
pub fn needs_frame(drawn: Option<(u32, u32)>, surface: (u32, u32), window: (u32, u32)) -> bool {
    surface != window || drawn != Some(window)
}

/// Whether a layered fade still holds presents: only where fades skip them (`skips`, Windows), and
/// only while the surface has not been configured since the hold began (`held`, the surface's
/// configure mark then). Any configure (a resize, a scale change's resize, Outdated, Lost, a GPU
/// rebuild) ends the hold: the window then presents live for the rest of the fade.
pub fn holds(skips: bool, layered: bool, held: Option<u64>, configured: u64) -> bool {
    skips && layered && held == Some(configured)
}

/// The size of the frame a window last presented, if its surface still has it: a surface
/// configured at a new size or made again since (`content` moved on) has presented nothing.
pub fn drawn_on(drawn: Option<((u32, u32), u64)>, content: u64) -> Option<(u32, u32)> {
    drawn.filter(|(_, c)| *c == content).map(|(size, _)| size)
}

/// The configure mark a show's layered fade holds presents under (`holds`): only while the
/// window already shows a frame at its size, the pre-show frame or the one it hid with. A
/// pre-show frame that met Outdated or Lost presented nothing, so the window presents live.
pub fn show_hold(drawn: Option<(u32, u32)>, window: Option<(u32, u32)>, configured: u64) -> Option<u64> {
    (window.is_some() && drawn == window).then_some(configured)
}

/// Whether a Resized configures the surface. Where fades skip presents (Windows) a surface already
/// at that size is left alone (a show resized it first, and a configure would end its hold); the
/// other platforms configure on every Resized (the Metal configure also takes the scale).
pub fn resize_configures(skips: bool, surface: (u32, u32), size: (u32, u32)) -> bool {
    !skips || surface != size
}

/// How a window fades, or None to show and hide it at once. The layered path fades the whole
/// window on either surface (the desktop check found it clean on the see-through window too, where
/// the composed path left the title bar and menu row unfaded); the composed path is the fallback
/// for a see-through window while the layered path is off.
pub fn fade_path(alpha_surface: bool, layered_ok: bool, composed_ok: bool, present_failed: bool) -> Option<FadePath> {
    if present_failed {
        return None;
    }
    if layered_ok {
        return Some(FadePath::Layered);
    }
    (alpha_surface && composed_ok).then_some(FadePath::Composed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_show_holds_only_a_frame_it_has() {
        assert_eq!(show_hold(Some((640, 400)), Some((640, 400)), 7), Some(7));
        assert_eq!(show_hold(None, Some((640, 400)), 7), None, "the pre-show frame presented nothing");
        assert_eq!(show_hold(Some((800, 500)), Some((640, 400)), 7), None, "a frame at another size");
        assert_eq!(show_hold(None, None, 7), None);
    }

    const WORK: Rect = Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1040.0 };

    #[test]
    fn hidden_origins_follow_iterm2() {
        let top = Rect { x: 0.0, y: 0.0, w: 1920.0, h: 400.0 };
        assert!(slides(frames::TOP_PERCENT) && slides(frames::TOP_CELLS) && slides(frames::BOTTOM_PERCENT) && slides(frames::RIGHT_CELLS));
        assert!(!slides(frames::LEFT_PERCENT) && !slides(frames::LEFT_CELLS), "left windows do not slide in iTerm2");
        assert!(!slides(frames::NORMAL) && !slides(frames::MAXIMIZED) && !slides(frames::CENTERED) && !slides(frames::FULL_SCREEN));
        assert_eq!(hidden_origin(frames::TOP_PERCENT, top, WORK), (0.0, -400.0));
        let bottom = Rect { x: 0.0, y: 640.0, w: 1920.0, h: 400.0 };
        assert_eq!(hidden_origin(frames::BOTTOM_CELLS, bottom, WORK), (0.0, 1040.0));
        let right = Rect { x: 1420.0, y: 0.0, w: 500.0, h: 1040.0 };
        assert_eq!(hidden_origin(frames::RIGHT_PERCENT, right, WORK), (1920.0, 0.0));
        let normal = Rect { x: 100.0, y: 100.0, w: 800.0, h: 600.0 };
        assert_eq!(hidden_origin(frames::NORMAL, normal, WORK), (100.0, 100.0));
    }

    #[test]
    fn slides_stay_on_their_monitor() {
        let upper = Rect { x: 0.0, y: -1080.0, w: 1920.0, h: 1080.0 };
        let lower = Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
        // A top window on the lower monitor: hidden above it, which is the upper monitor.
        let hidden = Rect { x: 0.0, y: -400.0, w: 1920.0, h: 400.0 };
        assert!(!slide_allowed(hidden, lower, &[upper, lower]));
        assert!(slide_allowed(hidden, lower, &[lower]), "nothing above: it slides");
        let beside = Rect { x: 1920.0, y: 0.0, w: 1920.0, h: 1080.0 };
        assert!(slide_allowed(hidden, lower, &[lower, beside]), "a monitor beside is not in the way");
    }

    #[test]
    fn ease_in_matches_the_curve() {
        assert_eq!(ease_in(0.0), 0.0);
        assert_eq!(ease_in(1.0), 1.0);
        assert!((ease_in(0.5) - 0.3153).abs() < 0.002, "{}", ease_in(0.5));
        assert!((ease_in(0.25) - 0.0935).abs() < 0.002, "{}", ease_in(0.25));
        let mut last = 0.0;
        for i in 1..=100 {
            let v = ease_in(i as f32 / 100.0);
            assert!(v >= last, "never goes back");
            last = v;
        }
        assert_eq!((ease_in(-1.0), ease_in(2.0)), (0.0, 1.0));
    }

    #[test]
    fn motion_ends_at_the_target() {
        let m = Motion { from: (0.0, -400.0), to: (0.0, 0.0), duration: DURATION, alpha: (0.0, 1.0), ease: true };
        assert_eq!(m.at(Duration::ZERO), ((0.0, -400.0), 0.0, false));
        let (mid, _, done) = m.at(Duration::from_millis(125));
        assert!(!done && mid.1 > -400.0 && mid.1 < -200.0, "ease-in starts slowly: {mid:?}");
        assert_eq!(m.at(DURATION), ((0.0, 0.0), 1.0, true));
        assert_eq!(m.at(Duration::from_secs(5)), ((0.0, 0.0), 1.0, true));
        let instant = Motion { from: (1.0, 1.0), to: (5.0, 5.0), duration: Duration::ZERO, alpha: (0.0, 1.0), ease: true };
        assert_eq!(instant.at(Duration::ZERO), ((5.0, 5.0), 1.0, true));
    }

    #[test]
    fn fade_allowed_follows_the_probe() {
        // The layered path fades the whole window, title bar included, on either surface.
        assert_eq!(fade_path(false, true, true, false), Some(FadePath::Layered));
        assert_eq!(fade_path(true, true, true, false), Some(FadePath::Layered));
        assert_eq!(fade_path(true, true, false, false), Some(FadePath::Layered));
        // With it off, only a see-through window fades, through the renderer.
        assert_eq!(fade_path(false, false, true, false), None);
        assert_eq!(fade_path(true, false, true, false), Some(FadePath::Composed));
        assert_eq!(fade_path(true, false, false, false), None);
        // The shipped flags: every hotkey window fades the whole window.
        assert_eq!(fade_path(true, FADE_LAYERED, FADE_COMPOSED, false), Some(FadePath::Layered));
        // A present error during a fade ends fading for the rest of the run.
        assert_eq!(fade_path(false, true, true, true), None);
        assert_eq!(fade_path(true, true, true, true), None);
    }

    #[test]
    #[allow(clippy::assertions_on_constants)] // the test pins a constant's value on purpose
    fn opaque_fade_ships_on() {
        // The desktop-session check passed on Intel and NVIDIA (docs/superpowers/rulings/m13u-rulings.txt).
        assert!(FADE_LAYERED);
    }

    /// NI1: a window with no frame at its size draws one before the fade.
    #[test]
    fn a_window_with_no_frame_at_its_size_draws_first() {
        assert!(needs_frame(None, (800, 600), (800, 600)), "a new window");
        assert!(needs_frame(Some((800, 600)), (1024, 600), (1024, 600)), "resized while hidden");
        assert!(!needs_frame(Some((800, 600)), (800, 600), (800, 600)), "its frame is current");
        // A show that moved the window to a monitor of another size: the window has its new size,
        // the surface not yet, and the frame is of the old one.
        assert!(needs_frame(Some((800, 600)), (800, 600), (1200, 900)), "the surface differs from the window");
        assert!(needs_frame(Some((1200, 900)), (800, 600), (1200, 900)), "even when the drawn size matches the window");
    }

    /// NI2: only Windows holds presents back during a fade; X11 and macOS draw as they fade.
    #[test]
    fn the_present_gate_is_windows_only() {
        assert_eq!(crate::platform::hotkey::FADE_SKIPS_PRESENTS, crate::platform::IS_WINDOWS);
    }

    /// Fix round 4: any configure during a held fade ends the hold.
    #[test]
    fn a_configure_ends_the_hold() {
        assert!(holds(true, true, Some(7), 7));
        assert!(!holds(true, true, Some(7), 8), "configured since");
        assert!(!holds(false, true, Some(7), 7), "X11 and macOS present as they fade");
        assert!(!holds(true, false, Some(7), 7), "a slide or a composed fade");
        assert!(!holds(true, true, None, 7));
        assert_eq!(drawn_on(Some(((800, 600), 3)), 3), Some((800, 600)));
        assert_eq!(drawn_on(Some(((800, 600), 3)), 4), None, "made again or resized since");
        // R3-M1: the same-size skip is Windows only.
        assert!(!resize_configures(true, (800, 600), (800, 600)));
        assert!(resize_configures(true, (800, 600), (900, 600)));
        assert!(resize_configures(false, (800, 600), (800, 600)), "macOS and X11 configure on every Resized");
    }

    #[test]
    fn left_and_off_monitor_fades_ease_in() {
        // iTerm2 eases the left styles in too, and an edge style whose slide is refused keeps its curve.
        for s in [frames::LEFT_PERCENT, frames::LEFT_CELLS, frames::TOP_PERCENT, frames::BOTTOM_CELLS, frames::RIGHT_PERCENT] {
            assert!(eases(s), "{s}");
            let m = Motion { from: (5.0, 5.0), to: (5.0, 5.0), duration: DURATION, alpha: (0.0, 1.0), ease: eases(s) };
            assert!((m.at(Duration::from_millis(125)).1 - ease_in(0.5)).abs() < 1e-4, "{s}");
        }
        for s in [frames::NORMAL, frames::CENTERED, frames::MAXIMIZED, frames::FULL_SCREEN] {
            assert!(!eases(s), "{s}");
        }
    }

    #[test]
    fn fade_follows_iterm2() {
        let at = |m: &Motion, ms: u64| m.at(Duration::from_millis(ms));
        // A top-style show: alpha 0 to 1 and the origin moving with ease-in, together.
        let top = Motion { from: (0.0, -400.0), to: (0.0, 0.0), duration: DURATION, alpha: (0.0, 1.0), ease: true };
        assert_eq!(at(&top, 0), ((0.0, -400.0), 0.0, false));
        assert_eq!(at(&top, 250), ((0.0, 0.0), 1.0, true));
        let (pos, alpha, _) = at(&top, 125);
        assert!((alpha - ease_in(0.5)).abs() < 1e-4 && (pos.1 + 400.0 * (1.0 - ease_in(0.5))).abs() < 1e-3, "{pos:?} {alpha}");
        // A normal-style show: the origin stays, the alpha is linear.
        let normal = Motion { from: (100.0, 100.0), to: (100.0, 100.0), duration: DURATION, alpha: (0.0, 1.0), ease: false };
        let (pos, alpha, done) = at(&normal, 125);
        assert_eq!((pos, done), ((100.0, 100.0), false));
        assert!((alpha - 0.5).abs() < 1e-4, "{alpha}");
        // A hide runs the alpha from 1 to 0.
        let hide = Motion { alpha: (1.0, 0.0), ..normal };
        assert_eq!(at(&hide, 0).1, 1.0);
        assert!((at(&hide, 125).1 - 0.5).abs() < 1e-4);
        assert_eq!(at(&hide, 250), ((100.0, 100.0), 0.0, true));
        // A left style shows from where it already is, and fades.
        let shown = Rect { x: 0.0, y: 0.0, w: 500.0, h: 1040.0 };
        assert_eq!(hidden_origin(frames::LEFT_PERCENT, shown, WORK), (0.0, 0.0), "the left styles hide in place");
        assert!(fades(frames::LEFT_PERCENT) && fades(frames::LEFT_CELLS));
        // Every style fades; the edges still slide and the others do not.
        for s in [frames::TOP_PERCENT, frames::TOP_CELLS, frames::BOTTOM_PERCENT, frames::BOTTOM_CELLS, frames::RIGHT_PERCENT, frames::RIGHT_CELLS, frames::NORMAL, frames::MAXIMIZED, frames::CENTERED] {
            assert!(fades(s));
        }
        assert!(fades(frames::FULL_SCREEN), "traditional full screen fades (PHK:747-757)");
        assert!(slides(frames::TOP_CELLS) && slides(frames::BOTTOM_PERCENT) && slides(frames::RIGHT_CELLS) && !slides(frames::LEFT_PERCENT));
        // The edges and the left styles ease in, the others are linear.
        assert!(eases(frames::TOP_PERCENT) && !eases(frames::NORMAL) && eases(frames::LEFT_CELLS));
    }
}
