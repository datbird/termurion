//! HDR and Display P3 in a window: what its surface allows, which panes ask for a wide surface,
//! and the per-pane inputs `scene::pane_with` draws HDR text and cursors with (iTerm2's
//! `wantsHDRFramebuffer`, `iTermHDRText` and the cursor category).

use super::*;
use crate::hdr::{self, DisplayCaps, FrameHdr, PaneHdr, SurfaceMode};

/// What a window's surface was made with. It lives in the window's `Gpu`, so `swap_live` moves
/// it with the window. The backends tell it through `App::on_surface_mode` and
/// `App::on_display_caps`.
pub(super) struct HdrWin {
    pub(super) mode: SurfaceMode,
    pub(super) caps: DisplayCaps,
}

impl Default for HdrWin {
    fn default() -> HdrWin {
        HdrWin { mode: SurfaceMode::Sdr, caps: DisplayCaps::default() }
    }
}

/// iTerm2's `wantsHDRFramebuffer`: some visible pane's profile has `HDR Cursor` or `HDR Text`
/// on. `P3` and `AllowHDR` alone never ask for a wide surface.
pub fn wants_hdr<'a>(profiles: impl IntoIterator<Item = &'a Profile>, dark: bool) -> bool {
    profiles.into_iter().any(|p| p.bool_for("HDR Cursor", dark) || p.bool_for("HDR Text", dark))
}

/// The panes a window shows: those of its front tab.
pub(super) fn visible_panes(tabs: &[Tab], active: usize) -> Vec<PaneId> {
    tabs.get(active).map(|t| t.layout.panes()).unwrap_or_default()
}

/// `wants_hdr` for the panes of the front tab, with each pane's profile found by `profile_of`.
pub(super) fn wants_hdr_in<'a>(tabs: &[Tab], active: usize, dark: bool, profile_of: impl Fn(PaneId) -> Option<&'a Profile>) -> bool {
    wants_hdr(visible_panes(tabs, active).into_iter().filter_map(profile_of), dark)
}

/// A pane's HDR settings against the surface's headroom. An SDR surface gives the default (no
/// HDR), so nothing about an SDR frame changes.
pub fn pane_hdr(profile: &Profile, dark: bool, headroom: f32) -> PaneHdr {
    if headroom <= 1.0 {
        return PaneHdr::default();
    }
    let level = |key: &str, default: f32, min: f32, max: f32| {
        let v = profile.float_for(key, dark) as f32;
        if v.is_finite() && v > 0.0 { v.clamp(min, max) } else { default }
    };
    PaneHdr {
        headroom,
        text: profile.bool_for("HDR Text", dark).then(|| level("HDR Text Brightness", hdr::TEXT_DEFAULT, hdr::TEXT_MIN, hdr::TEXT_MAX)),
        cursor: profile.bool_for("HDR Cursor", dark).then(|| level("HDR Cursor Brightness", hdr::CURSOR_MAX, 1.0, hdr::CURSOR_MAX)),
    }
}

impl App {
    /// Whether this window's front tab has a pane that asks for HDR. The wide-surface decision
    /// (`hdr::pick_mode`) reads it on events only: a tab, profile, focus or screen change.
    pub(super) fn wants_hdr(&self) -> bool {
        wants_hdr_in(&self.tabs, self.active, self.dark(), |id| self.panes.get(&id).and_then(|p| self.store.get(&p.profile)))
    }

    fn surface_mode(&self) -> SurfaceMode {
        self.gpu.as_ref().map_or(SurfaceMode::Sdr, |g| g.hdr.mode)
    }

    /// What the frame tells the renderers: the surface's headroom, and whether it outputs P3
    /// (pure color management: every color keeps its sRGB look).
    pub(super) fn frame_hdr(&self) -> FrameHdr {
        let Some(g) = self.gpu.as_ref() else { return FrameHdr::default() };
        let output_p3 = hdr::output_p3(g.hdr.mode, self.globals.bool("P3"), g.hdr.caps, cfg!(target_os = "macos"));
        FrameHdr { headroom: hdr::headroom_of(g.hdr.mode), output_p3 }
    }

    /// The HDR inputs for `id`'s rows, from its profile and the surface.
    pub(super) fn pane_hdr_for(&self, id: PaneId) -> PaneHdr {
        let headroom = hdr::headroom_of(self.surface_mode());
        if headroom <= 1.0 {
            return PaneHdr::default();
        }
        let Some(profile) = self.panes.get(&id).and_then(|p| self.store.get(&p.profile)) else { return PaneHdr::default() };
        pane_hdr(profile, self.dark(), headroom)
    }

    /// The window's surface changed mode (the backend made it Wide or SDR): the kept frame is stale.
    pub(super) fn on_surface_mode(&mut self, mode: SurfaceMode) {
        let Some(caps) = self.gpu.as_ref().map(|g| g.hdr.caps) else { return };
        self.set_hdr_state(mode, caps);
    }

    /// The window's display changed what it can do (moved to another screen, HDR switched).
    pub(super) fn on_display_caps(&mut self, caps: DisplayCaps) {
        let mode = self.surface_mode();
        self.set_hdr_state(mode, caps);
    }

    fn set_hdr_state(&mut self, mode: SurfaceMode, caps: DisplayCaps) {
        let Some(g) = self.gpu.as_mut() else { return };
        if g.hdr.mode == mode && g.hdr.caps == caps {
            return;
        }
        g.hdr.mode = mode;
        g.hdr.caps = caps;
        g.scene.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(on: &[&str]) -> Profile {
        let mut p = Profile::new("x");
        // A stock profile keeps separate light and dark values; these tests set the plain key.
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(false));
        for k in on {
            p.set(k, toml::Value::Boolean(true));
        }
        p
    }

    #[test]
    fn wants_hdr_from_any_visible_profile() {
        let (plain, text, cursor) = (profile(&[]), profile(&["HDR Text"]), profile(&["HDR Cursor"]));
        assert!(!wants_hdr([&plain], true));
        assert!(wants_hdr([&plain, &text], true));
        assert!(wants_hdr([&cursor], false));
        assert!(!wants_hdr(std::iter::empty(), true));
    }

    /// The P3 and AllowHDR globals act on the frame and the tab outline, never on whether the
    /// window goes wide: no HDR profile, no wide mode, whatever they say.
    #[test]
    fn p3_and_allow_hdr_alone_do_not_want_hdr() {
        let plain = profile(&[]);
        let wants = wants_hdr([&plain], true);
        let caps = DisplayCaps { wide_format: true, headroom: Some(4.0), wide_gamut: true, sdr_white_nits: None };
        let mode = hdr::pick_mode(wants, caps);
        assert_eq!(mode, SurfaceMode::Sdr);
        // P3 still reaches the output, and AllowHDR still has no headroom to brighten with.
        assert!(hdr::output_p3(mode, true, caps, true));
        assert_eq!(crate::tab_theme::hdr_outline_white(true, hdr::headroom_of(mode)), None);
    }

    /// Only the front tab's panes ask: an HDR profile in a hidden tab does not.
    #[test]
    fn hidden_pane_profile_does_not_want_hdr() {
        use crate::layout::Layout;
        let tabs = vec![Tab::new(1, Layout::new(10), 10), Tab::new(2, Layout::new(20), 20)];
        let (plain, hdr_text) = (profile(&[]), profile(&["HDR Text"]));
        let of = |id: PaneId| Some(if id == 20 { &hdr_text } else { &plain });
        assert!(!wants_hdr_in(&tabs, 0, true, of), "the HDR pane is in the hidden tab");
        assert!(wants_hdr_in(&tabs, 1, true, of), "now it is in front");
        assert!(!wants_hdr_in(&tabs, 5, true, of));
        assert_eq!(visible_panes(&tabs, 0), vec![10]);
    }

    /// A stock profile reads the variant for the system appearance.
    #[test]
    fn light_and_dark_variants_are_read() {
        let mut p = Profile::new("x");
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(true));
        p.set("HDR Text (Dark)", toml::Value::Boolean(true));
        assert!(wants_hdr([&p], true));
        assert!(!wants_hdr([&p], false));
    }

    #[test]
    fn pane_hdr_is_off_on_an_sdr_surface() {
        let p = profile(&["HDR Text", "HDR Cursor"]);
        assert_eq!(pane_hdr(&p, true, 1.0), PaneHdr::default());
        let wide = pane_hdr(&p, true, 4.0);
        assert_eq!(wide.headroom, 4.0);
        assert!(wide.text.is_some() && wide.cursor.is_some());
        assert_eq!(pane_hdr(&profile(&[]), true, 4.0).text, None);
    }
}
