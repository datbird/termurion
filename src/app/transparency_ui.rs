//! See-through windows: which panes draw below full opacity, the surface alpha mode, the handles windows
//! that need alpha draw on (a second wgpu instance on Windows, the primary one on Linux, the same Metal
//! device on macOS), and making a window see-through when it starts needing it: a new window on Windows
//! and Linux, the live window on macOS.

use super::windows_ui::{NewWindow, init_gpu_shared, key};
use super::*;
use crate::transparency::{self, SurfaceKind};
use winit::dpi::{PhysicalPosition, PhysicalSize};

#[cfg(not(target_os = "macos"))]
/// A window made for alpha: its surface, device and queue come from the second instance (`alpha`); the
/// primary handles ride along for everything that opens from this window (egui windows, new opaque windows).
fn init_gpu_alpha(window: Arc<Window>, primary: &crate::gpu_shared::GpuShared, alpha: &AlphaGpu) -> Result<Gpu, String> {
    let shared = crate::gpu_window::GpuHandles::of(primary)?;
    let win = crate::gpu_window::WgpuWindow::open_new(window.clone(), alpha, &shared, true, &super::first_font(), FONT_PX * window.scale_factor() as f32)?;
    Ok(Gpu {
        win,
        shape: None,
        fx: None,
        bar: Default::default(),
        layout: None,
        title_sent: Default::default(), proxy_sent: Default::default(),
        scene: Default::default(),
        painted_at: 0,
        display_hz: super::display_hz_of(&window),
        hdr: Default::default(),
        window,
    })
}

/// The first window can be made for alpha before any primary device exists: on Linux the see-through
/// handles are the primary ones, made from that window. Windows needs the DX12 instance beside a primary,
/// and macOS switches the open window anyway.
const FIRST_WINDOW_ALPHA: bool = !crate::platform::IS_WINDOWS && !cfg!(target_os = "macos");

/// The profiles a window opens with, as (Transparency, Blur), for `transparency::wants_alpha_surface`.
fn facts_of(profile: &crate::profile::Profile) -> (f64, bool) {
    (profile.float("Transparency"), profile.bool("Blur"))
}

impl App {
    /// The current window's Use Transparency toggle (iTerm2's `useTransparency`). It does not mean some
    /// session is see-through: a window whose profiles all have Transparency 0 can answer true. macOS' own
    /// full screen is opaque (`PT:7545-7550`).
    pub(super) fn window_uses_transparency(&self) -> bool {
        self.win_transparency.on && !self.gpu.as_ref().is_some_and(|g| crate::platform::window::in_native_full_screen(&g.window))
    }

    /// View > Use Transparency (Win+U, `PT:6296-6305`): flips this window's state and redraws it.
    pub(super) fn toggle_use_transparency(&mut self) {
        self.win_transparency.toggle();
        self.transparency_changed();
    }

    /// View > Disable Transparency for Active Window (`AD:3331-3335`): flips the global, saves it and
    /// redraws every window.
    pub(super) fn toggle_disable_for_key_window(&mut self) {
        let now = self.globals.bool(transparency::DISABLE_KEY_WINDOW_KEY);
        self.globals.set(transparency::DISABLE_KEY_WINDOW_KEY, toml::Value::Boolean(!now));
        self.save_globals();
        self.menus_dirty = true;
        self.sync_checks();
        self.transparency_changed();
    }

    /// Everything that follows a change of a pane's alpha: the border rule (13f reads
    /// `any_pane_is_transparent`), the menu check marks and every window's drawing.
    fn transparency_changed(&mut self) {
        self.apply_border();
        self.sync_blur();
        self.menus_dirty = true;
        self.sync_checks();
        self.redraw();
    }

    /// Runs the Use Transparency full screen state machine for a window about to enter or leave full
    /// screen (`PTWS:587-600`), then the border rule. Callers that set full screen themselves call this
    /// with the window's state before the change.
    pub(super) fn before_fullscreen_toggle(&mut self, full_screen_now: bool) {
        let disable = self.globals.bool(transparency::DISABLE_FULLSCREEN_KEY);
        self.win_transparency.before_fullscreen_toggle(full_screen_now, disable);
    }

    /// The kind of full screen the current window takes in `style` (macOS), with the menu bar
    /// setting the non-native kind reads.
    pub(super) fn full_screen_native(&self, style: i64) -> bool {
        crate::platform::window::set_hide_menu_bar_in_full_screen(self.globals.bool("HideMenuBarInFullscreen"));
        crate::platform::window::native_full_screen(self.globals.bool("UseLionStyleFullscreen"), self.hotkey.is_some(), style == crate::frames::ACCESSORY)
    }

    /// Enters or leaves full screen for the current window, the one entry point (the menu, the API, the key
    /// action). The window's Use Transparency follows `DisableFullscreenTransparency`.
    pub(super) fn toggle_fullscreen(&mut self) {
        let Some(w) = self.gpu.as_ref().map(|g| g.window.clone()) else { return };
        let is_full = crate::platform::window::is_full_screen(&w);
        self.before_fullscreen_toggle(is_full);
        crate::platform::window::set_full_screen(&w, !is_full, self.full_screen_native(self.win_style), None);
        self.transparency_changed();
    }

    /// The alpha of each visible pane of `tab` (`1 - Transparency` of the pane's profile while the
    /// window's Use Transparency is on).
    pub(super) fn pane_alphas(&self, tab: &Tab) -> Vec<(PaneId, f32)> {
        let disable_for_key = self.globals.bool(transparency::DISABLE_KEY_WINDOW_KEY);
        let key_window = self.focused && self.app_active;
        let uses = self.window_uses_transparency();
        self.visible(tab)
            .into_iter()
            .map(|(id, _)| {
                let t = self.panes.get(&id).and_then(|p| self.store.get(&p.profile)).map_or(0.0, |p| p.float("Transparency"));
                (id, transparency::pane_alpha(t, uses, key_window, disable_for_key))
            })
            .collect()
    }

    /// Applies the blur behind the current window when what it should have differs from what the system was
    /// last told (`PTYTab.m:3027-3066`): the active tab's sessions, the window's toggle, not while minimized.
    /// A refused blur (Windows 10, before 22H2) is not retried until the wanted state changes again.
    pub(super) fn sync_blur(&mut self) {
        let Some(shown) = self.gpu.as_ref().map(|g| g.window.clone()) else { return };
        if shown.is_minimized().unwrap_or(false) {
            return;
        }
        let want = self.tabs.get(self.active).and_then(|tab| {
            let sessions: Vec<transparency::BlurInput> = tab
                .all_panes()
                .into_iter()
                .filter_map(|id| self.panes.get(&id).and_then(|p| self.store.get(&p.profile)))
                .map(|p| transparency::BlurInput { transparency: p.float("Transparency"), blur: p.bool("Blur"), radius: p.get("Blur Radius").map(|_| p.float("Blur Radius")) })
                .collect();
            transparency::tab_blur(&sessions, self.window_uses_transparency()).then(|| transparency::tab_blur_radius(&sessions) as f32)
        });
        let see_through = !self.transparency_unavailable && !self.win_alpha_failed;
        // Before the early return: a window can turn out opaque after its blur was asked for.
        if want.is_some() && !see_through {
            self.tell_no_blur(crate::platform::display::blur_notice(false, true));
        }
        // Only a window that was blurred is switched back: margins set by other code stay.
        if want == self.blur_applied {
            return;
        }
        let Some(window) = self.view() else { return };
        let on = want.is_some();
        crate::platform::display::set_window_blur(&shown, on);
        let applied = crate::platform::display::set_blur(window, on, want.unwrap_or(0.0));
        self.blur_applied = want;
        if on && see_through {
            self.tell_no_blur(crate::platform::display::blur_notice(true, applied));
        }
    }

    /// The one notice per run that a wanted blur does not show.
    fn tell_no_blur(&mut self, why: Option<crate::platform::Unsupported>) {
        static TOLD: std::sync::Once = std::sync::Once::new();
        let Some(why) = why else { return };
        TOLD.call_once(|| {
            let verb = if why.plural { "are" } else { "is" };
            crate::rlog!("{} {} not available on {} yet", why.feature, verb, crate::platform::OS_NAME);
            self.banners.set("blur", why.to_string());
        });
    }

    /// The one banner that says no window here can be see-through.
    pub(super) fn tell_no_transparency(&mut self) {
        if self.transparency_banner {
            return;
        }
        self.transparency_banner = true;
        let text = crate::platform::display::transparency_unavailable_text();
        match crate::platform::display::transparency_unsupported() {
            None => crate::rlog!("transparency needs Direct3D 12"),
            Some(why) => crate::rlog!("{} is not available on {} yet", why.feature, crate::platform::OS_NAME),
        }
        self.banners.set_standing("transparency", text, "this system has no such effect");
    }

    /// Reconfigures the current window's surface when the alpha mode it should have differs from the one
    /// it has. An opaque window never asks for a premultiplied mode. True when it reconfigured.
    pub(super) fn sync_surface_alpha(&mut self, transparent: bool) -> bool {
        if self.win_alpha_surface != SurfaceKind::Alpha {
            return false;
        }
        let Some(g) = self.gpu.as_mut() else { return false };
        if !g.win.set_transparent(transparent) {
            return false;
        }
        g.scene.invalidate();
        true
    }

    /// The see-through handles, made on first use against `window`'s surface (a window made for alpha).
    /// None, with `transparency_unavailable` set, when this machine cannot draw one (no DX12 adapter; on
    /// Linux no compositing manager or no premultiplied surface).
    pub(super) fn alpha_gpu_on(&mut self, event_loop: &ActiveEventLoop, window: &Arc<Window>, primary: &crate::gpu_shared::GpuShared) -> Option<&AlphaGpu> {
        if self.alpha_gpu.is_none() && !self.transparency_unavailable {
            match make_alpha_gpu(&event_loop.owned_display_handle(), window, primary) {
                Ok(a) => self.alpha_gpu = Some(a),
                Err(e) => self.transparency_refused(&e),
            }
        }
        self.alpha_gpu.as_ref()
    }

    /// No window here can be see-through now, for `why`. Only a missing compositing manager is looked at
    /// again (`retry_transparency`); a surface without premultiplied alpha stays refused.
    pub(super) fn transparency_refused(&mut self, why: &str) {
        eprintln!("transparency unavailable: {why}");
        self.transparency_unavailable = true;
        self.alpha_waits_compositor = transparency::refusal_passes(why);
        // The log takes only fixed text: the two Linux reasons are told apart, anything else is named.
        let reason = [transparency::NO_COMPOSITOR, transparency::NO_PREMULTIPLIED].into_iter().find(|r| *r == why).unwrap_or("the see-through device could not be made");
        crate::rlog!("transparency unavailable: {}", reason);
    }

    /// After a refusal that can pass: once a compositing manager runs, transparency is tried again (the
    /// banner goes, windows that stayed opaque may be made again). True when it was.
    pub(super) fn retry_transparency(&mut self) -> bool {
        let waiting = self.transparency_unavailable && self.alpha_waits_compositor;
        if !transparency::retry_alpha(self.transparency_unavailable, self.alpha_waits_compositor, waiting && crate::platform::display::compositor_alpha()) {
            return false;
        }
        crate::rlog!("transparency: a compositing manager runs now, trying again");
        self.transparency_unavailable = false;
        self.alpha_waits_compositor = false;
        self.transparency_banner = false;
        self.banners.clear("transparency");
        self.win_alpha_failed = false;
        for (_, s) in self.windows.parked_mut() {
            s.win_alpha_failed = false;
        }
        true
    }

    /// Shows the one banner when a pane wants transparency and this machine cannot draw it.
    pub(super) fn warn_transparency_unavailable(&mut self, alphas: &[(PaneId, f32)]) {
        if self.transparency_unavailable && transparency::needs_alpha(&alphas.iter().map(|(_, a)| *a).collect::<Vec<_>>()) {
            self.tell_no_transparency();
        }
    }

    /// The (Transparency, Blur) of every profile a window opens with.
    pub(super) fn new_window_facts(&self, first: &NewWindow) -> Vec<(f64, bool)> {
        let of_guid = |g: Option<&str>| g.and_then(|g| self.store.get(g)).unwrap_or_else(|| self.store.default_profile());
        let of_tab = |t: &Tab| t.layout.panes().into_iter().filter_map(|id| self.panes.get(&id).and_then(|p| self.store.get(&p.profile)).map(facts_of)).collect::<Vec<_>>();
        match first {
            NewWindow::Profile(g) => vec![facts_of(of_guid(g.as_deref()))],
            NewWindow::ProfilesIn(first, rest) => std::iter::once(first).chain(rest.guids()).map(|g| facts_of(of_guid(Some(g)))).collect(),
            NewWindow::Tab(t) | NewWindow::TornOff(t, _) => of_tab(t),
            NewWindow::Tabs(ts) => ts.iter().flat_map(of_tab).collect(),
            NewWindow::Arrangement(w, _) | NewWindow::Restored(w) => self.arrangement_facts(w),
            NewWindow::Orphans(_) => vec![facts_of(self.store.default_profile())],
            NewWindow::Hotkey(g, _) => vec![facts_of(of_guid(Some(g)))],
            NewWindow::HotkeyRestored(g, w) => {
                let mut v = self.arrangement_facts(w);
                v.push(facts_of(of_guid(Some(g))));
                v
            }
        }
    }

    /// Every session profile of an arrangement's window.
    fn arrangement_facts(&self, w: &crate::arrangement::Value) -> Vec<(f64, bool)> {
        let saved = self.profile_list();
        let num = |t: &toml::Table, k: &str| t.get(k).and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)));
        let tabs = w.get("Tabs").and_then(|t| t.as_array()).cloned().unwrap_or_default();
        let mut out = Vec::new();
        for tab in &tabs {
            let Some(tree) = tab.get("Root").and_then(|r| crate::arrangement::tree_of(r).ok()) else { continue };
            for leaf in tree.leaves() {
                out.push(match crate::arrangement::choose_profile(leaf, &saved) {
                    crate::arrangement::ProfileChoice::Saved(g) => facts_of(self.store.get(&g).unwrap_or_else(|| self.store.default_profile())),
                    crate::arrangement::ProfileChoice::Embedded(t) => (num(&t, "Transparency").unwrap_or(0.0), t.get("Blur").and_then(|v| v.as_bool()).unwrap_or(false)),
                    crate::arrangement::ProfileChoice::Broken | crate::arrangement::ProfileChoice::Default => facts_of(self.store.default_profile()),
                });
            }
        }
        out
    }

    /// The surface kind a window about to open should have.
    /// On Linux the first window is made for alpha from the start (its ARGB visual is chosen at creation),
    /// so it never shows opaque and is then made again.
    pub(super) fn surface_kind_for(&self, first: &NewWindow) -> SurfaceKind {
        transparency::alpha_kind(self.transparency_unavailable, self.gpu.is_some(), FIRST_WINDOW_ALPHA, &self.new_window_facts(first))
    }

    /// A `Gpu` for a new window of `kind`: alpha windows on the see-through handles, everything else exactly as
    /// before (on the first window's device, or a fresh instance for the very first window).
    pub(super) fn gpu_for(&mut self, event_loop: &ActiveEventLoop, window: Arc<Window>, kind: SurfaceKind) -> Result<Gpu, String> {
        // Every terminal window allows the IME, one that is recreated for alpha too.
        window.set_ime_allowed(true);
        if kind == SurfaceKind::Alpha {
            let primary = match self.gpu.as_ref() {
                Some(g) => g.shared(),
                // The first window (Linux only, `FIRST_WINDOW_ALPHA`): its own device is the primary one.
                // The opaque surface made on it goes before the see-through one is made.
                None => init_gpu(window.clone(), event_loop, power::chosen_preference(self.globals.bool("preferIntegratedGPU")))?.shared(),
            };
            let alpha = self.alpha_gpu_on(event_loop, &window, &primary).cloned().ok_or_else(crate::platform::display::transparency_unavailable_text)?;
            return init_gpu_alpha(window, &primary, &alpha);
        }
        match self.gpu.as_ref() {
            Some(g) => init_gpu_shared(window, g),
            None => init_gpu(window, event_loop, power::chosen_preference(self.globals.bool("preferIntegratedGPU"))),
        }
    }

    /// Marks every window whose surface kind no longer fits the profiles it shows (after a profile edit, a
    /// new tab or split, an arrangement restore or a hotkey window opening); `alpha_recreate_tick` rebuilds them.
    pub(super) fn check_alpha_surfaces(&mut self) {
        self.retry_transparency();
        if self.transparency_unavailable {
            return;
        }
        let facts = |tabs: &[Tab], panes: &HashMap<PaneId, Pane>, store: &Store| -> Vec<(f64, bool)> {
            tabs.iter().flat_map(|t| t.layout.panes()).filter_map(|id| panes.get(&id).and_then(|p| store.get(&p.profile)).map(facts_of)).collect()
        };
        let mut due: Vec<WindowId> = Vec::new();
        if let (Some(g), true) = (&self.gpu, transparency::recreate_due(self.win_alpha_surface, &facts(&self.tabs, &self.panes, &self.store), self.win_alpha_failed)) {
            due.push(g.window.id());
        }
        for (_, s) in self.windows.parked() {
            if let Some(g) = &s.gpu
                && transparency::recreate_due(s.win_alpha_surface, &facts(&s.tabs, &self.panes, &self.store), s.win_alpha_failed) {
                    due.push(g.window.id());
                }
        }
        for id in due {
            if !self.alpha_pending.contains(&id) {
                self.alpha_pending.push(id);
            }
        }
    }

    /// Recreates the windows `check_alpha_surfaces` marked, then re-enters the window that was current.
    pub(super) fn alpha_recreate_tick(&mut self, event_loop: &ActiveEventLoop) {
        if self.alpha_pending.is_empty() {
            return;
        }
        let back = self.current_window();
        let mut back_now = back;
        for id in std::mem::take(&mut self.alpha_pending) {
            if !self.enter(id) {
                continue;
            }
            match self.recreate_window_for_alpha(event_loop) {
                Ok(new) if back == Some(id) => back_now = Some(new),
                Ok(_) => {}
                Err(e) => {
                    // This window stays opaque and is not tried again; one banner says so.
                    eprintln!("transparency: could not recreate a window: {e}");
                    // Only this window stays opaque; windows that already work keep their alpha.
                    self.win_alpha_failed = true;
                    self.tell_no_transparency();
                }
            }
        }
        if let Some(b) = back_now {
            self.enter(b);
        }
    }

    /// Replaces the current window with one made for alpha: the same position, size, style, visibility and
    /// title, the same tabs and panes (the whole slot moves), every map keyed by its id re-keyed, the old
    /// window dropped last. `WS_EX_NOREDIRECTIONBITMAP` and an X11 visual cannot be added to a live window,
    /// hence the new one. A Metal window turns see-through in place: it keeps its id.
    pub(super) fn recreate_window_for_alpha(&mut self, event_loop: &ActiveEventLoop) -> Result<WindowId, String> {
        let old = self.gpu.as_ref().ok_or("no current window")?.window.clone();
        if self.win_alpha_surface == SurfaceKind::Alpha {
            return Ok(old.id());
        }
        if self.gpu.as_mut().is_some_and(|g| g.win.allow_alpha_in_place()) {
            // The NSWindow goes non-opaque with a clear background, as a window made transparent does.
            old.set_transparent(true);
            self.win_alpha_surface = SurfaceKind::Alpha;
            // The blur is asked for again on the window that can now show it.
            self.blur_applied = None;
            if let Some(g) = self.gpu.as_mut() {
                g.scene.invalidate();
            }
            old.request_redraw();
            return Ok(old.id());
        }
        let floating_hotkey = self.hotkey.as_ref().is_some_and(|h| h.shown) && self.hotkey.as_ref().and_then(|h| self.store.get(&h.guid)).is_some_and(|p| crate::hotkey::Prefs::from_profile(p).floats);
        let old_hwnd = menu::hwnd_of(&old);
        let placement = old_hwnd.and_then(placement_of);
        let has_placement = placement.is_some();
        // Unix has no placement: the live state is carried, the window keeps its live frame.
        let placed = placement.unwrap_or_else(|| transparency::live_placed(old.is_minimized().unwrap_or(false), old.is_maximized()));
        let carried = transparency::carry(crate::platform::window::is_full_screen(&old), self.win_style == crate::frames::ACCESSORY, floating_hotkey, old.is_visible() != Some(false), self.focused, &placed);
        // A minimized or maximized window's rectangle is the iconic or screen-filling one: its normal
        // frame (from the placement) is what the new window takes, and the state is applied after.
        let restore_frame = transparency::restores_frame(has_placement, &placed);
        let [pl, pt, pr, pb] = placed.frame;
        let position = if restore_frame { Some(PhysicalPosition::new(pl, pt)) } else { old.outer_position().ok() };
        let size: PhysicalSize<u32> = if restore_frame { PhysicalSize::new((pr - pl).max(1) as u32, (pb - pt).max(1) as u32) } else { old.inner_size() };
        // The old window's desktop (None for a cloaked hotkey window or a session without a shell): the
        // new window is created on the current desktop and moved there before it shows.
        let old_handle = Self::window_desktop_handle(&old);
        let was_pinned_all = old_handle
            .is_some_and(|h| self.desktops().is_some_and(|m| m.uses_native_all_spaces() && m.is_pinned_all_spaces(h)));
        let old_desktop = if was_pinned_all {
            None
        } else {
            old_handle.and_then(|h| self.desktops().filter(|m| m.supports_per_space_restore()).and_then(|m| m.window_desktop(h)))
        };
        let hotkey_shown = self.hotkey.as_ref().map(|h| h.shown);
        let look = crate::presence::with_accessory(crate::presence::window_look(self.ui_element_now, hotkey_shown, self.globals.bool(crate::presence::EXCLUDED_FROM_CYCLING_KEY)), self.win_style == crate::frames::ACCESSORY);
        let mut attrs = crate::platform::window::attributes()
            .with_title(old.title())
            .with_window_icon(crate::presence::window_icon())
            .with_inner_size(size)
            .with_decorations(old.is_decorated())
            .with_resizable(old.is_resizable())
            .with_visible(false)
            .with_active(false);
        attrs = crate::platform::window_style::no_redirection_bitmap(crate::platform::window_style::skip_taskbar_if(attrs, look.skip_taskbar));
        if let Some(p) = position {
            attrs = attrs.with_position(p);
        }
        let window = Arc::new(event_loop.create_window(attrs).map_err(|e| e.to_string())?);
        let gpu = self.gpu_for(event_loop, window.clone(), SurfaceKind::Alpha)?;
        // A manager owned by the old window would be destroyed with it: close it, so it can open again.
        // Only now: a refused see-through window leaves the old one and its manager as they were.
        self.close_pwm();
        if let Some(p) = position {
            window.set_outer_position(PhysicalPosition::new(p.x, p.y));
        }
        let (old_id, new_id) = (old.id(), window.id());
        let old_gpu = self.gpu.replace(gpu);
        self.win_alpha_surface = SurfaceKind::Alpha;
        // A hotkey window that was fading shows at once on its new window.
        self.end_fade_on_recreate();
        // The new handle has no backdrop yet.
        self.blur_applied = None;
        self.look_seen = None;
        // The new handle's IME has been given no candidate area yet.
        self.ime.system_reset();
        self.rekey_window(old_id, new_id);
        // Hosted web views (tool views, popovers) follow the new handle before the old window is destroyed.
        if let Some(h) = crate::platform::window::view_of(&window) {
            self.window_remade(h);
        }
        menu::window_gone(&old);
        // Everything the code installs per window handle, on the new one (as `open_window_with` does).
        self.menu_bar = None;
        self.border_applied = None;
        self.theme_applied = None;
        self.install_sizing();
        self.guard_theme();
        self.access_reinstall_host(key(old_id));
        // The display change subclass (the old handle's goes with its window).
        if let Some(h) = menu::hwnd_of(&window) {
            crate::platform::display::watch(h);
            crate::platform::input::first_mouse_watch(h);
            self.taskbar_watch(h);
            crate::platform::logout::watch(h);
        }
        self.apply_suite_badge();
        self.refresh_caption_frame();
        self.apply_corners();
        self.font_sig = String::new();
        self.pane_faces = Default::default();
        self.apply_fonts();
        self.install_menus();
        self.relayout();
        if carried.fullscreen {
            crate::platform::window::set_full_screen(&window, true, self.full_screen_native(self.win_style), old.current_monitor());
        }
        // After full screen, so the border rule sees the state the window ends in.
        self.apply_border();
        // Windows takes on top, the frame and maximized on the hidden window; elsewhere only the frame
        // here, and the window manager state once the window shows (`show_and_after`).
        let mut state = NewWindowState { window: &window, frame: crate::layout::Rect { x: pl as f32, y: pt as f32, w: (pr - pl) as f32, h: (pb - pt) as f32 } };
        transparency::before_show(&mut state, &carried, restore_frame);
        // Before the window shows, so it never appears on the wrong desktop (P18b: our own window).
        if let Some(h) = Self::window_desktop_handle(&window)
            && let Some(m) = self.desktops()
        {
            if was_pinned_all && m.uses_native_all_spaces() {
                if let Err(e) = m.pin_all_spaces(h, true) {
                    eprintln!("transparency: could not pin the new window to all spaces: {e}");
                }
                if self.hotkey.is_some() {
                    crate::platform::hotkey::allow_fullscreen_auxiliary(h);
                }
            } else if let Some(id) = old_desktop
                && m.supports_per_space_restore()
                && let Err(e) = m.move_window(h, id)
            {
                eprintln!("transparency: could not move the new window to its desktop: {e}");
            }
        }
        transparency::show_and_after(&mut state, &carried);
        if carried.activate {
            window.focus_window();
        }
        window.request_redraw();
        // The old window goes last: its surface, then its window.
        drop(old_gpu);
        drop(old);
        Ok(new_id)
    }

    /// Every app-wide record keyed by a window's id follows the window to its new id.
    pub(super) fn rekey_window(&mut self, old: WindowId, new: WindowId) {
        self.registry.rekey(key(old), key(new));
        self.windows.rekey_current(key(old), key(new));
        self.buried.rekey(key(old), key(new));
        let swap = |w: &mut WindowId| {
            if *w == old {
                *w = new;
            }
        };
        if let Some(w) = self.last_window.as_mut() {
            swap(w);
        }
        for w in self.app_hidden.iter_mut() {
            swap(w);
        }
        for (w, _) in self.pending_tab_closes.iter_mut() {
            swap(w);
        }
        if let Some((w, _)) = self.tab_join.as_mut() {
            swap(w);
        }
        if let Some((w, _)) = self.action_edit_undo.as_mut() {
            swap(w);
        }
        if let Some((Some(w), _, _)) = self.checks_key.as_mut() {
            swap(w);
        }
        if let Some(n) = self.jobs_wanted.remove(&old) {
            self.jobs_wanted.insert(new, n);
        }
    }
}

/// A recreate's new window, as `transparency::before_show` and `show_and_after` drive it.
struct NewWindowState<'a> {
    window: &'a Window,
    /// The old window's normal frame, for `frame`.
    frame: crate::layout::Rect,
}

impl transparency::Remade for NewWindowState<'_> {
    fn has_handle(&self) -> bool {
        menu::hwnd_of(self.window).is_some()
    }
    fn on_top(&mut self) {
        self.window.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
    }
    fn frame(&mut self) {
        super::chrome_ui::set_outer_frame(self.window, self.frame);
    }
    fn maximize(&mut self) {
        self.window.set_maximized(true);
    }
    fn show(&mut self) {
        self.window.set_visible(true);
    }
    fn show_minimized(&mut self) -> bool {
        let Some(h) = menu::hwnd_of(self.window) else { return false };
        // Minimized shows without activation, over the frame set before.
        crate::platform::window::show(h, crate::platform::window::Show::ShowMinimizedNoActivate);
        true
    }
    fn minimize(&mut self) {
        self.window.set_minimized(true);
    }
}

/// The old window's placement (`GetWindowPlacement`): its normal frame in screen coordinates and its
/// minimized and maximized state. A tool window's placement is in screen coordinates already; any other
/// window's is relative to the work area.
fn placement_of(hwnd: isize) -> Option<transparency::Placed> {
    let (show_cmd, flags, rect, shift) = crate::platform::window::placement(hwnd)?;
    Some(transparency::placed(show_cmd, flags, rect, shift))
}

#[cfg(not(target_os = "macos"))]
/// The handles see-through windows draw on. Linux: the primary instance (`primary`), once a compositing
/// manager runs and `window`'s surface offers premultiplied alpha. Windows: a second instance, DX12 only,
/// DirectComposition swapchains (the only kind that offers a premultiplied alpha mode), its adapter chosen
/// against `window`'s surface. The probe surface is dropped before the window's real one is made.
pub(super) fn make_alpha_gpu(display: &winit::event_loop::OwnedDisplayHandle, window: &Arc<Window>, primary: &crate::gpu_shared::GpuShared) -> Result<AlphaGpu, String> {
    if !crate::platform::IS_WINDOWS {
        let primary = GpuHandles::of(primary)?;
        let modes = primary.instance.create_surface(window.clone()).map_err(|e| e.to_string())?.get_capabilities(&primary.adapter).alpha_modes;
        if let Some(why) = transparency::alpha_refusal(crate::platform::display::compositor_alpha(), &modes) {
            return Err(why.to_string());
        }
        return Ok(primary);
    }
    let mut desc = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display.clone()));
    desc.backends = wgpu::Backends::DX12;
    desc.backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    desc.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
    let instance = wgpu::Instance::new(desc);
    let adapter = {
        let probe = instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: power::chosen(), compatible_surface: Some(&probe), ..Default::default() })).map_err(|e| e.to_string())?
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).map_err(|e| e.to_string())?;
    crate::gpu_pick::watch(&device, crate::gpu_pick::current_generation());
    Ok(GpuHandles { instance, adapter, device, queue })
}

/// A window made for alpha on Metal: the primary device, allowed to clear its layers' opaque flag.
#[cfg(target_os = "macos")]
fn init_gpu_alpha(window: Arc<Window>, primary: &crate::gpu_shared::GpuShared, _alpha: &AlphaGpu) -> Result<Gpu, String> {
    let mut g = super::windows_ui::init_gpu_from(window, primary)?;
    g.win.allow_alpha_in_place();
    Ok(g)
}

/// Metal always composites a window's alpha: nothing to make.
#[cfg(target_os = "macos")]
pub(super) fn make_alpha_gpu(_display: &winit::event_loop::OwnedDisplayHandle, _window: &Arc<Window>, _primary: &crate::gpu_shared::GpuShared) -> Result<AlphaGpu, String> {
    Ok(AlphaGpu)
}

#[cfg(test)]
mod watch_tests {
    /// A window recreated for alpha gets display change notifications like every other window
    /// (review of 13e): the recreate installs the subclass on the new handle.
    /// Important 2: the new window is moved to the old window's desktop before it shows (Restore windows
    /// to same desktops holds for a transparent first window).
    #[test]
    fn recreate_moves_the_new_window_to_the_old_desktop_before_showing() {
        let src = include_str!("transparency_ui.rs");
        let body = src.split("fn recreate_window_for_alpha").nth(1).expect("recreate_window_for_alpha");
        let body = body.split("\n    }\n").next().unwrap();
        let read = body.find("window_desktop(").expect("the old window's desktop is read");
        let made = body.find("create_window(").expect("the new window is created");
        let moved = body.find("move_window(").expect("the new window is moved to that desktop");
        let shown = body.find("show_and_after(").expect("the new window is shown");
        assert!(read < made && made < moved && moved < shown, "read, create, move, then show");
    }

    /// Minor 3: the new window's taskbar skip comes from its current look, so the presence pass has nothing
    /// to flip (no second hide and show, no button flash).
    #[test]
    fn recreate_builds_the_taskbar_skip_from_the_look() {
        let src = include_str!("transparency_ui.rs");
        let body = src.split("fn recreate_window_for_alpha").nth(1).expect("recreate_window_for_alpha");
        let body = body.split("\n    }\n").next().unwrap();
        assert!(body.contains("skip_taskbar_if(attrs, look.skip_taskbar)"), "skip from the look, not only for hotkey windows");
        assert!(body.contains("placement_of"), "the old placement is read");
    }

    /// E4b: a window that can turn see-through in place (Metal) does so, before any new window is made.
    #[test]
    fn recreate_switches_in_place_before_making_a_window() {
        let src = include_str!("transparency_ui.rs").split("#[cfg(test)]").next().unwrap();
        let body = &src[src.find("fn recreate_window_for_alpha(").unwrap()..];
        let body = &body[..body.find("\n    }\n").unwrap()];
        let in_place = body.find("allow_alpha_in_place()").expect("asks the GPU side first");
        let window = body.find("set_transparent(true)").expect("the live window turns see-through");
        let made = body.find("create_window(").expect("else a new window");
        assert!(in_place < window && window < made);
    }

    /// E4b: off Windows the see-through windows draw on the primary instance (the DX12 one is Windows
    /// only), once the compositor and the surface can keep alpha.
    #[test]
    fn only_windows_makes_a_dx12_instance() {
        let src = include_str!("transparency_ui.rs").split("#[cfg(test)]").next().unwrap();
        let body = &src[src.find("fn make_alpha_gpu(").unwrap()..];
        let body = &body[..body.find("\n}\n").unwrap()];
        let primary = body.find("if !crate::platform::IS_WINDOWS").expect("a primary-instance path off Windows");
        let refusal = body.find("alpha_refusal(").expect("asks whether alpha shows");
        let dx12 = body.find("Backends::DX12").expect("the Windows instance");
        assert!(primary < refusal && refusal < dx12);
    }

    #[test]
    fn recreate_watches_the_new_window() {
        let src = include_str!("transparency_ui.rs");
        let body = src.split("fn recreate_window_for_alpha").nth(1).expect("recreate_window_for_alpha");
        let body = body.split("\n    }\n").next().unwrap();
        assert!(body.contains("display::watch"), "the new HWND must be watched");
    }

    #[test]
    fn recreate_preserves_native_all_spaces_pinning() {
        let src = include_str!("transparency_ui.rs").split("#[cfg(test)]").next().unwrap();
        let body = &src[src.find("fn recreate_window_for_alpha(").unwrap()..];
        let body = &body[..body.find("\n    }\n").unwrap()];
        let check = body.find("is_pinned_all_spaces(").expect("checks native all-spaces pinning");
        let made = body.find("create_window(").expect("creates window");
        let pin = body.find("pin_all_spaces(").expect("restores native all-spaces pinning");
        let shown = body.find("show_and_after(").expect("shows window");
        assert!(check < made && made < pin && pin < shown);
    }
}
