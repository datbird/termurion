//! HDR and Display P3 in a window: what its surface allows, which panes ask for a wide surface,
//! and the per-pane inputs `scene::pane_with` draws HDR text and cursors with (iTerm2's
//! `wantsHDRFramebuffer`, `iTermHDRText` and the cursor category).

use super::*;
use crate::hdr::{self, DisplayCaps, FrameHdr, PaneHdr, SurfaceMode};
use crate::palette::Encoding;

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
        let dark = self.dark();
        let profiles: Vec<&Profile> = visible_panes(&self.tabs, self.active).iter().filter_map(|id| self.panes.get(id)).filter_map(|p| self.store.get(&p.profile)).collect();
        wants_hdr(profiles, dark)
    }

    fn surface_mode(&self) -> SurfaceMode {
        self.gpu.as_ref().map_or(SurfaceMode::Sdr, |g| g.hdr.mode)
    }

    /// What the frame tells the renderers: the surface's headroom, and whether it outputs P3.
    pub(super) fn frame_hdr(&self) -> FrameHdr {
        let Some(g) = self.gpu.as_ref() else { return FrameHdr::default() };
        let output_p3 = hdr::output_p3(g.hdr.mode, self.globals.bool("P3"), g.hdr.caps, cfg!(target_os = "macos"));
        FrameHdr { headroom: hdr::headroom_of(g.hdr.mode), output_p3 }
    }

    /// The encoding of this window's pane palettes: Display P3 when the global `P3` is on and
    /// the surface outputs P3 or is wide.
    pub(super) fn palette_encoding(&self) -> Encoding {
        let Some(g) = self.gpu.as_ref() else { return Encoding::Srgb };
        let p3 = self.globals.bool("P3");
        let out = hdr::output_p3(g.hdr.mode, p3, g.hdr.caps, cfg!(target_os = "macos"));
        if hdr::p3_palette(g.hdr.mode, p3, out) { Encoding::DisplayP3 } else { Encoding::Srgb }
    }

    /// A pane's palette in this window's encoding.
    pub(super) fn palette_for(&self, p: &Profile) -> crate::palette::Palette {
        crate::palette::Palette::from_profile_encoded(p, self.dark(), self.palette_encoding())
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

    /// The window's surface changed mode (the backend made it Wide or SDR). The palettes follow
    /// when their encoding changes, and the kept frame is stale either way.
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
        let before = self.palette_encoding();
        let Some(g) = self.gpu.as_mut() else { return };
        if g.hdr.mode == mode && g.hdr.caps == caps {
            return;
        }
        g.hdr.mode = mode;
        g.hdr.caps = caps;
        if self.palette_encoding() != before {
            self.restyle_window_panes();
        }
        if let Some(g) = self.gpu.as_ref() {
            g.scene.invalidate();
        }
    }

    /// Writes every pane this window shows its palette again, in the window's encoding.
    fn restyle_window_panes(&mut self) {
        let (dark, enc) = (self.dark(), self.palette_encoding());
        let ids: Vec<PaneId> = self.tabs.iter().flat_map(|t| t.layout.panes()).collect();
        for id in ids {
            let Some(pane) = self.panes.get_mut(&id) else { continue };
            let Some(p) = self.store.get(&pane.profile) else { continue };
            pane.restyle(crate::palette::Palette::from_profile_encoded(p, dark, enc), crate::screen::Look::from_profile(p));
        }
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

    #[test]
    fn p3_and_allow_hdr_alone_do_not_want_hdr() {
        // P3 and AllowHDR are global settings; only a profile's HDR switches ask.
        let p = profile(&["P3", "AllowHDR"]);
        assert!(!wants_hdr([&p], true));
    }

    #[test]
    fn hidden_pane_profile_does_not_want_hdr() {
        use crate::layout::Layout;
        let tabs = vec![Tab::new(1, Layout::new(10), 10), Tab::new(2, Layout::new(20), 20)];
        assert_eq!(visible_panes(&tabs, 0), vec![10]);
        assert_eq!(visible_panes(&tabs, 1), vec![20]);
        assert!(visible_panes(&tabs, 5).is_empty());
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
