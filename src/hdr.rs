//! Shared HDR rules (iTerm2's iTermHDRText and cursor HDR category): the same numbers for the
//! Metal and wgpu renderers, kept free of any GPU types so they can be tested anywhere.

/// Highest linear brightness the cursor may reach.
pub const CURSOR_MAX: f32 = 16.0;
/// HDR text brightness a new profile asks for.
pub const TEXT_DEFAULT: f32 = 3.0;
pub const TEXT_MIN: f32 = 1.5;
pub const TEXT_MAX: f32 = 16.0;
/// Linux has no headroom query, so a wide surface assumes this much.
pub const LINUX_ASSUMED_HEADROOM: f32 = 4.0;

/// The gain applied to foreground text. Brightening only adds contrast over a dark background,
/// and only a focused window with real headroom takes part.
pub fn text_gain(requested: f32, enabled: bool, focused: bool, background_dark: bool, headroom: f32) -> f32 {
    if !enabled || !focused || headroom <= 1.0 || !background_dark {
        return 1.0;
    }
    requested.min(headroom).min(TEXT_MAX).max(1.0)
}

/// Whether the cursor takes part in HDR: a dark background and headroom above 1.
pub fn cursor_on(enabled: bool, background_dark: bool, headroom: f32) -> bool {
    enabled && background_dark && headroom > 1.0
}

/// Every cursor is forced to HDR white except an unfocused box (drawn as an outline).
pub fn cursor_forces_white(box_cursor: bool, focused: bool) -> bool {
    !box_cursor || focused
}

/// The cursor's linear brightness, bounded by the display and `CURSOR_MAX`.
pub fn cursor_linear(requested: f32, headroom: f32) -> f32 {
    requested.min(headroom).min(CURSOR_MAX).max(1.0)
}

/// CPU twin of the shader's boost: scales linear color by `gain`, but never past `headroom` at
/// the brightest channel, so the hue holds. Negative components count as 0.
pub fn boost(linear: [f32; 3], gain: f32, headroom: f32) -> [f32; 3] {
    if !(gain > 1.0) {
        return linear;
    }
    let c = linear.map(|v| v.max(0.0));
    let peak = c[0].max(c[1]).max(c[2]);
    let g = if peak > 0.0 { gain.min((headroom.max(1.0) / peak).max(1.0)) } else { gain };
    c.map(|v| v * g)
}

/// The sRGB transfer function, mirrored for negatives and open above 1 (extended sRGB).
pub fn ext_encode(v: f32) -> f32 {
    let a = v.abs();
    let e = if a <= 0.003_130_8 { a * 12.92 } else { 1.055 * a.powf(1.0 / 2.4) - 0.055 };
    e.copysign(v)
}

/// Inverse of `ext_encode`.
pub fn ext_decode(v: f32) -> f32 {
    let a = v.abs();
    let l = if a <= 0.040_45 { a / 12.92 } else { ((a + 0.055) / 1.055).powf(2.4) };
    l.copysign(v)
}

/// Linear sRGB to linear Display P3: the rows the quad, image and text shaders use at output.
pub fn srgb_to_p3(c: [f32; 3]) -> [f32; 3] {
    [
        0.822462 * c[0] + 0.177538 * c[1],
        0.0331942 * c[0] + 0.9668057 * c[1],
        0.0170827 * c[0] + 0.0723975 * c[1] + 0.91052 * c[2],
    ]
}

/// How the window surface is configured.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SurfaceMode {
    Sdr,
    /// A float surface: `headroom` is the display's peak over SDR white, `sdr_scale` is SDR
    /// white in units of 80 nits.
    Wide { headroom: f32, sdr_scale: f32 },
}

/// What the display and backend can do.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayCaps {
    pub wide_format: bool,
    pub headroom: Option<f32>,
    pub wide_gamut: bool,
    pub sdr_white_nits: Option<f32>,
}

/// The display caps of the active terminal window, for the Settings notice (the Settings window
/// has no `App`). "Active" means the last terminal window that was focused, so the notice keeps
/// following that window's display while Settings itself has focus. One packed atomic, so a read
/// never pairs a new headroom with an old `wide_format`; the notice reads it every frame and no
/// window waits on it.
static ACTIVE_CAPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The window (as `WindowId::into_u64`) whose caps `ACTIVE_CAPS` holds; 0 before any focus.
static ACTIVE_OWNER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn pack(caps: DisplayCaps) -> u64 {
    u64::from(caps.headroom.unwrap_or(0.0).to_bits()) | (u64::from(caps.wide_format) << 32)
}

/// A window gained focus: it is the active one from now on. True when the published caps changed.
pub fn claim_active_caps(window: u64, caps: DisplayCaps) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    ACTIVE_OWNER.store(window, Relaxed);
    ACTIVE_CAPS.swap(pack(caps), Relaxed) != pack(caps)
}

/// A window's caps changed: published only when it is the active window (or none was chosen yet,
/// then it becomes the active one). True when the published caps changed.
pub fn publish_active_caps(window: u64, caps: DisplayCaps) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    if ACTIVE_OWNER.load(Relaxed) != window && ACTIVE_OWNER.compare_exchange(0, window, Relaxed, Relaxed).is_err() {
        return false;
    }
    ACTIVE_CAPS.swap(pack(caps), Relaxed) != pack(caps)
}

/// A window was destroyed. When it owned the published caps, ownership goes to `heir` (a surviving
/// terminal window and its caps) or, with none left, clears. True when the published caps changed.
pub fn release_active_caps(gone: u64, heir: Option<(u64, DisplayCaps)>) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    if ACTIVE_OWNER.load(Relaxed) != gone {
        return false;
    }
    let (owner, caps) = heir.map_or((0, DisplayCaps::default()), |(w, c)| (w, c));
    ACTIVE_OWNER.store(owner, Relaxed);
    ACTIVE_CAPS.swap(pack(caps), Relaxed) != pack(caps)
}

/// The active window's display caps as last published (`wide_gamut` and white level are not kept).
pub fn active_caps() -> DisplayCaps {
    let v = std::sync::atomic::AtomicU64::load(&ACTIVE_CAPS, std::sync::atomic::Ordering::Relaxed);
    let h = f32::from_bits(v as u32);
    DisplayCaps { wide_format: v >> 32 != 0, headroom: (h > 0.0).then_some(h), ..DisplayCaps::default() }
}

/// Test helper: the published state, to put back afterwards (the statics are process-wide).
#[cfg(test)]
pub fn active_state() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (ACTIVE_OWNER.load(Relaxed), ACTIVE_CAPS.load(Relaxed))
}

/// Puts the published state back when dropped, so a failing assert still restores it.
#[cfg(test)]
pub struct ActiveStateGuard((u64, u64));

#[cfg(test)]
impl ActiveStateGuard {
    pub fn new() -> ActiveStateGuard {
        ActiveStateGuard(active_state())
    }
}

#[cfg(test)]
impl Drop for ActiveStateGuard {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        ACTIVE_OWNER.store(self.0.0, Relaxed);
        ACTIVE_CAPS.store(self.0.1, Relaxed);
    }
}

/// iTerm2's `wantsHDRFramebuffer`: wide only when asked for and the display really has headroom.
pub fn pick_mode(wants_hdr: bool, caps: DisplayCaps) -> SurfaceMode {
    match caps.headroom {
        Some(headroom) if wants_hdr && caps.wide_format && headroom > 1.0 => {
            SurfaceMode::Wide { headroom, sdr_scale: caps.sdr_white_nits.map_or(1.0, |n| n / 80.0) }
        }
        _ => SurfaceMode::Sdr,
    }
}

/// Whether colors are written as Display P3: macOS on a wide-gamut display, when the setting is
/// on or the surface is wide.
pub fn output_p3(mode: SurfaceMode, p3_setting: bool, caps: DisplayCaps, is_macos: bool) -> bool {
    is_macos && caps.wide_gamut && (p3_setting || mode != SurfaceMode::Sdr)
}

/// Per-frame HDR inputs the renderers share.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameHdr {
    pub headroom: f32,
    pub output_p3: bool,
}

impl Default for FrameHdr {
    fn default() -> Self {
        FrameHdr { headroom: 1.0, output_p3: false }
    }
}

/// A pane's HDR settings against its window: what `scene::pane_with` needs besides the focus.
/// The default (no headroom, nothing requested) is an SDR pane.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PaneHdr {
    /// The window surface's headroom (1.0 or less: an SDR surface).
    pub headroom: f32,
    /// `HDR Text Brightness` when `HDR Text` is on.
    pub text: Option<f32>,
    /// `HDR Cursor Brightness` when `HDR Cursor` is on.
    pub cursor: Option<f32>,
}

/// The headroom a surface mode offers: 1.0 for SDR.
pub fn headroom_of(mode: SurfaceMode) -> f32 {
    match mode {
        SurfaceMode::Sdr => 1.0,
        SurfaceMode::Wide { headroom, .. } => headroom.max(1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_gain_follows_iterm2() {
        assert_eq!(text_gain(3.0, true, true, true, 8.0), 3.0);
        assert_eq!(text_gain(3.0, true, true, true, 2.0), 2.0);
        assert_eq!(text_gain(40.0, true, true, true, 64.0), 16.0);
        assert_eq!(text_gain(3.0, false, true, true, 8.0), 1.0);
        assert_eq!(text_gain(3.0, true, false, true, 8.0), 1.0);
        assert_eq!(text_gain(3.0, true, true, true, 1.0), 1.0);
    }
    #[test]
    fn text_gain_is_one_over_light_background() {
        assert_eq!(text_gain(3.0, true, true, false, 8.0), 1.0);
    }
    #[test]
    fn boost_keeps_hue_at_headroom() {
        let out = boost([1.0, 0.5, 0.0], 8.0, 2.0);
        assert!((out[0] - 2.0).abs() < 1e-6 && (out[1] - 1.0).abs() < 1e-6 && out[2] == 0.0);
        assert_eq!(boost([0.2, 0.2, 0.2], 1.0, 8.0), [0.2, 0.2, 0.2]);
        assert_eq!(boost([-0.1, 0.5, 0.5], 2.0, 8.0)[0], 0.0);
    }
    #[test]
    fn cursor_rules_follow_iterm2() {
        assert_eq!(cursor_linear(16.0, 4.0), 4.0);
        assert_eq!(cursor_linear(40.0, 64.0), 16.0);
        assert!(!cursor_on(true, false, 8.0) && !cursor_on(true, true, 1.0) && cursor_on(true, true, 1.5));
        assert!(!cursor_forces_white(true, false) && cursor_forces_white(true, true) && cursor_forces_white(false, false));
    }
    #[test]
    fn ext_transfer_round_trips_above_one_and_below_zero() {
        for v in [-0.5f32, 0.0, 0.002, 0.5, 1.0, 4.0, 16.0] {
            assert!((ext_decode(ext_encode(v)) - v).abs() < 1e-4);
        }
    }
    #[test]
    fn pick_mode_follows_iterm2_wants_hdr_framebuffer() {
        let hdr = DisplayCaps { wide_format: true, headroom: Some(4.0), wide_gamut: true, sdr_white_nits: Some(240.0) };
        assert_eq!(pick_mode(false, hdr), SurfaceMode::Sdr);
        assert_eq!(pick_mode(true, hdr), SurfaceMode::Wide { headroom: 4.0, sdr_scale: 3.0 });
        assert_eq!(pick_mode(true, DisplayCaps { headroom: Some(1.0), ..hdr }), SurfaceMode::Sdr);
        assert_eq!(pick_mode(true, DisplayCaps { headroom: None, ..hdr }), SurfaceMode::Sdr);
        assert_eq!(pick_mode(true, DisplayCaps { wide_format: false, ..hdr }), SurfaceMode::Sdr);
    }
    #[test]
    fn output_p3_only_on_wide_gamut_macos() {
        let p3 = DisplayCaps { wide_format: true, headroom: Some(1.0), wide_gamut: true, sdr_white_nits: None };
        assert!(output_p3(SurfaceMode::Sdr, true, p3, true));
        assert!(!output_p3(SurfaceMode::Sdr, false, p3, true));
        assert!(output_p3(SurfaceMode::Wide { headroom: 4.0, sdr_scale: 1.0 }, false, p3, true));
        assert!(!output_p3(SurfaceMode::Sdr, true, DisplayCaps { wide_gamut: false, ..p3 }, true));
        assert!(!output_p3(SurfaceMode::Sdr, true, p3, false));
    }
    #[test]
    fn srgb_to_p3_keeps_white_and_pulls_red_in() {
        let white = srgb_to_p3([1.0; 3]);
        assert!(white.iter().all(|c| (c - 1.0).abs() < 0.001), "{white:?}");
        let red = srgb_to_p3([1.0, 0.0, 0.0]);
        assert!((red[0] - 0.822462).abs() < 1e-5 && red[1] > 0.0 && red[2] > 0.0, "{red:?}");
    }

    #[test]
    fn headroom_of_a_mode() {
        assert_eq!(headroom_of(SurfaceMode::Sdr), 1.0);
        assert_eq!(headroom_of(SurfaceMode::Wide { headroom: 4.0, sdr_scale: 1.0 }), 4.0);
    }
    #[test]
    fn frame_hdr_defaults_to_sdr() {
        assert_eq!(FrameHdr::default(), FrameHdr { headroom: 1.0, output_p3: false });
    }
}
