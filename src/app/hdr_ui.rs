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
    /// The display was read once (the first frame does it), so a moved window can tell a new screen.
    looked: bool,
    monitor: Option<winit::monitor::MonitorHandle>,
}

impl Default for HdrWin {
    fn default() -> HdrWin {
        HdrWin { mode: SurfaceMode::Sdr, caps: DisplayCaps::default(), looked: false, monitor: None }
    }
}

/// A screen color event is on its way to the loop (the platform sends one for a burst).
pub(super) static SCREEN_COLOR_OWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A surface that changed mode has new buffers or new brightness: the window needs a new frame.
pub(super) fn mode_change_needs_redraw(before: SurfaceMode, after: SurfaceMode) -> bool {
    before != after
}

/// What the debug log says about a surface that changed mode: the new mode, its headroom and SDR
/// scale, the display's gamut, and why (a pane wants HDR, none does, or the display cannot).
pub(super) fn mode_change_line(after: SurfaceMode, wants: bool, caps: DisplayCaps) -> (&'static str, f32, f32, &'static str, &'static str) {
    let gamut = if caps.wide_gamut { "wide" } else { "srgb" };
    match after {
        SurfaceMode::Wide { headroom, sdr_scale } => ("wide", headroom, sdr_scale, gamut, "wants HDR"),
        SurfaceMode::Sdr => ("sdr", 1.0, 1.0, gamut, if wants { "caps" } else { "no pane wants HDR" }),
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

    /// Reads what the window's display can do and puts the surface in the mode the front tab asks
    /// for (`hdr::pick_mode`). The window makes the surface change; this tells the frame about it.
    /// Events only: a move to another screen, a scale or focus change, a tab or setting change.
    pub(super) fn reevaluate_hdr(&mut self) {
        let wants = self.wants_hdr();
        let Some(g) = self.gpu.as_mut() else { return };
        g.hdr.looked = true;
        g.hdr.monitor = g.window.current_monitor();
        let before = g.hdr.mode;
        let report = g.win.reevaluate_hdr(wants);
        // A new swap chain holds nothing: a window that is idle must be painted again. A move
        // between same-DPI screens sends no other event that would.
        if mode_change_needs_redraw(before, report.mode) {
            g.scene.invalidate();
            g.redraw();
            let (mode, headroom, sdr_scale, gamut, reason) = mode_change_line(report.mode, wants, report.caps);
            crate::dlog!("surface mode {} headroom {} sdr_scale {} gamut {} reason {}", mode, headroom, sdr_scale, gamut, reason);
        }
        if let Some(e) = &report.error {
            crate::host_base::log(&format!("renderer: no wide surface: {e}"));
        }
        self.on_display_caps(report.caps);
        self.on_surface_mode(report.mode);
    }

    /// A tab or setting changed: the display is read again only when the front tab's want no
    /// longer matches the surface (a pane gained or lost HDR Text or HDR Cursor).
    pub(super) fn hdr_settings_changed(&mut self) {
        let wide = self.surface_mode() != SurfaceMode::Sdr;
        if self.wants_hdr() != wide {
            self.reevaluate_hdr();
        }
    }

    /// The window gained focus: the display is read again, unless nothing here wants HDR and the
    /// surface is SDR (off macOS the read is two driver queries, and Alt-Tab stays free).
    pub(super) fn hdr_focus_gained(&mut self) {
        if let Some(g) = self.gpu.as_ref()
            && hdr::claim_active_caps(u64::from(g.window.id()), g.hdr.caps)
        {
            self.redraw_settings_windows();
        }
        if cfg!(target_os = "macos") || self.wants_hdr() || self.surface_mode() != SurfaceMode::Sdr {
            self.reevaluate_hdr();
        }
    }

    /// A screen's color or EDR setup may have changed (macOS: a window changed screen, a profile
    /// or a screen parameter changed): every window reads its display again.
    pub(super) fn hdr_screens_changed(&mut self) {
        SCREEN_COLOR_OWED.store(false, std::sync::atomic::Ordering::Release);
        let back = self.current_window();
        let ids: Vec<WindowId> = self.registry.order().into_iter().filter_map(|k| self.window_id_of_key(k)).collect();
        for id in ids {
            if self.enter(id) {
                self.reevaluate_hdr();
            }
        }
        if let Some(b) = back {
            self.enter(b);
        }
    }

    /// The window was moved: only a move onto another screen reads the display again.
    pub(super) fn hdr_screen_moved(&mut self) {
        if self.gpu.as_ref().is_some_and(|g| g.hdr.monitor != g.window.current_monitor()) {
            self.reevaluate_hdr();
        }
    }

    /// The first frame of a window (or of one whose GPU was made again) reads its display once.
    pub(super) fn hdr_first_look(&mut self) {
        if self.gpu.as_ref().is_some_and(|g| !g.hdr.looked) {
            // macOS hears screen and profile changes from here on (a no-op elsewhere, and after the first call).
            crate::platform::display::watch_screen_color();
            self.reevaluate_hdr();
        }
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
        let published = hdr::publish_active_caps(u64::from(g.window.id()), caps);
        if g.hdr.mode != mode || g.hdr.caps != caps {
            g.hdr.mode = mode;
            g.hdr.caps = caps;
            g.scene.invalidate();
        }
        if published {
            self.redraw_settings_windows();
        }
    }

    /// A terminal window is being destroyed. If it owned the published caps, a surviving window
    /// takes them over (and its caps are published); with none left they clear.
    pub(super) fn hdr_window_gone(&self, gone: Option<winit::window::WindowId>) {
        let Some(gone) = gone else { return };
        let heir = self.gpu.iter().chain(self.windows.parked().filter_map(|(_, s)| s.gpu.as_ref())).find(|g| g.window.id() != gone).map(|g| (u64::from(g.window.id()), g.hdr.caps));
        if hdr::release_active_caps(u64::from(gone), heir) {
            self.redraw_settings_windows();
        }
    }

    /// The Settings notice follows the published caps: an idle Settings window draws again.
    fn redraw_settings_windows(&self) {
        for w in [self.settings.as_ref(), self.profiles_win.as_ref()].into_iter().flatten() {
            w.request_redraw();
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

    /// A reevaluation that flips the surface between SDR and Wide asks for a repaint, and one that
    /// changes nothing (or only the headroom) does not; the method asks through that rule.
    #[test]
    fn a_mode_change_from_reevaluation_requests_a_redraw() {
        let wide = SurfaceMode::Wide { headroom: 4.0, sdr_scale: 1.0 };
        assert!(mode_change_needs_redraw(SurfaceMode::Sdr, wide));
        assert!(mode_change_needs_redraw(wide, SurfaceMode::Sdr));
        assert!(!mode_change_needs_redraw(SurfaceMode::Sdr, SurfaceMode::Sdr));
        assert!(mode_change_needs_redraw(wide, SurfaceMode::Wide { headroom: 2.0, sdr_scale: 3.0 }));
        assert!(!mode_change_needs_redraw(wide, wide));
        let src = include_str!("hdr_ui.rs");
        let body = &src[src.find("pub(super) fn reevaluate_hdr").unwrap()..];
        let body = &body[..body.find("\n    }\n").unwrap()];
        assert!(body.contains("mode_change_needs_redraw(before, report.mode)") && body.contains("g.redraw()"));
    }

    /// Entering and leaving Wide each log one line with the mode, headroom, SDR scale, gamut and
    /// reason; the line is in `reevaluate_hdr`'s mode-change branch, so a frame never logs it.
    #[test]
    fn a_mode_change_logs_one_line_with_its_reason() {
        let p3 = DisplayCaps { wide_format: true, headroom: Some(4.0), wide_gamut: true, sdr_white_nits: Some(160.0) };
        assert_eq!(mode_change_line(SurfaceMode::Wide { headroom: 4.0, sdr_scale: 2.0 }, true, p3), ("wide", 4.0, 2.0, "wide", "wants HDR"));
        assert_eq!(mode_change_line(SurfaceMode::Sdr, false, p3), ("sdr", 1.0, 1.0, "wide", "no pane wants HDR"));
        assert_eq!(mode_change_line(SurfaceMode::Sdr, true, DisplayCaps::default()), ("sdr", 1.0, 1.0, "srgb", "caps"));
        let src = include_str!("hdr_ui.rs");
        let body = &src[src.find("pub(super) fn reevaluate_hdr").unwrap()..];
        let body = &body[..body.find("\n    }\n").unwrap()];
        let branch = &body[body.find("if mode_change_needs_redraw(before, report.mode)").unwrap()..];
        let branch = &branch[..branch.find("\n        }\n").unwrap()];
        assert_eq!(branch.matches("crate::dlog!(").count(), 1, "{branch}");
        let live = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        assert_eq!(live.matches("crate::dlog!(").count(), 1, "one line per mode change, none per frame");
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
