//! The menu bar drawn in the terminal window (Linux, and a see-through window on Windows).
//! `menu_overlay` owns the state and the layout; this is the window side: the strip the layout
//! keeps free, the events that reach the overlay first, and drawing its egui output on the frame
//! after the terminal.

use super::*;
use crate::menu_overlay::{Consumed, Overlay};

/// Cache key for the closed, static menu bar strip. When unchanged and no dropdown/popup is open,
/// the already-uploaded egui buffers and clipped primitives are replayed with zero egui work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BarKey {
    size: (u32, u32),
    scale_bits: u32,
    dark: bool,
    hover: Option<usize>,
    bar_id: u64,
}

/// One window's overlay and the egui parts that draw it.
pub(super) struct BarUi {
    overlay: Overlay,
    ctx: egui::Context,
    #[cfg(not(target_os = "macos"))]
    renderer: Option<egui_wgpu::Renderer>,
    /// The format `renderer` draws in; a window that goes wide draws the bar in another.
    #[cfg(not(target_os = "macos"))]
    renderer_format: Option<wgpu::TextureFormat>,
    #[cfg(not(target_os = "macos"))]
    dark: Option<bool>,
    /// A pop-up asked for, drawn by the next frame that gets to the surface.
    pending: Option<crate::platform::chrome::QueuedPopup>,
    /// Present only when the last uploaded frame was a closed, static bar strip matching this key.
    cached_key: Option<BarKey>,
    #[cfg(not(target_os = "macos"))]
    cached_jobs: Vec<egui::ClippedPrimitive>,
    #[cfg(not(target_os = "macos"))]
    cached_ppp: f32,
    #[cfg(not(target_os = "macos"))]
    pending_free: Vec<egui::TextureId>,
}

impl Default for BarUi {
    fn default() -> Self {
        let ctx = egui::Context::default();
        crate::egui_host::install_menu_fonts(&ctx);
        BarUi {
            overlay: Overlay::new(),
            ctx,
            #[cfg(not(target_os = "macos"))]
            renderer: None,
            #[cfg(not(target_os = "macos"))]
            renderer_format: None,
            #[cfg(not(target_os = "macos"))]
            dark: None,
            pending: None,
            cached_key: None,
            #[cfg(not(target_os = "macos"))]
            cached_jobs: Vec::new(),
            #[cfg(not(target_os = "macos"))]
            cached_ppp: 1.0,
            #[cfg(not(target_os = "macos"))]
            pending_free: Vec::new(),
        }
    }
}

/// Frame parameters binding `BarUi` to `gpu_window::WindowOverlay` for one frame.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(super) struct BarOverlay<'a> {
    pub ui: &'a mut BarUi,
    pub bar: Option<&'a muda::Menu>,
    pub bar_id: Option<u64>,
    pub scale: f32,
    pub dark: bool,
}

impl BarUi {
    /// Something of the bar's is to be drawn: a menu is open or a pop-up waits.
    pub(super) fn busy(&self) -> bool {
        self.overlay.is_open() || self.pending.is_some() || self.overlay.has_choice()
    }

    /// True when the bar's pixels differ from the last drawn frame (open/pending menu, or a
    /// changed size/scale/theme/hover/menu generation). False for a closed, static bar strip.
    pub(super) fn needs_redraw(&self, size: (u32, u32), scale: f32, dark: bool, bar_id: Option<u64>) -> bool {
        if self.busy() {
            return true;
        }
        match bar_id {
            Some(id) => self.cached_key != Some(BarKey { size, scale_bits: scale.to_bits(), dark, hover: self.overlay.hover_title(), bar_id: id }),
            None => self.cached_key.is_some(),
        }
    }

    /// Drops the cached closed-bar key (called when the bar is hidden so showing it rebuilds).
    pub(super) fn clear_cache(&mut self) {
        self.cached_key = None;
        #[cfg(not(target_os = "macos"))]
        self.cached_jobs.clear();
    }

    /// The window's surface changed format (it went wide or came back): the renderer and the
    /// egui context start over, so the new renderer is sent every texture again.
    #[cfg(not(target_os = "macos"))]
    fn remake_for_format(&mut self) {
        self.renderer = None;
        self.renderer_format = None;
        self.ctx = egui::Context::default();
        crate::egui_host::install_menu_fonts(&self.ctx);
        self.dark = None;
        self.pending_free.clear();
        self.clear_cache();
    }

    /// A menu scrolls under a resting pointer: the window asks for the next frame.
    pub(super) fn animating(&self) -> bool {
        self.overlay.animating()
    }

    pub(super) fn queue(&mut self, popup: crate::platform::chrome::QueuedPopup) {
        self.pending = Some(popup);
        self.cached_key = None;
    }

    /// Prepares the bar into `encoder`: returns immediately on a closed-bar cache hit, else runs
    /// egui layout, tessellation and buffer upload.
    #[cfg(not(target_os = "macos"))]
    fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        format: wgpu::TextureFormat,
        size: (u32, u32),
        scale: f32,
        dark: bool,
        bar: Option<&muda::Menu>,
        bar_id: Option<u64>,
    ) -> (Option<String>, Vec<wgpu::CommandBuffer>) {
        if self.renderer_format.is_some_and(|f| f != format) {
            self.remake_for_format();
        }
        let key = (!self.busy())
            .then_some(bar_id)
            .flatten()
            .map(|id| BarKey { size, scale_bits: scale.to_bits(), dark, hover: self.overlay.hover_title(), bar_id: id });
        if key.is_some() && self.cached_key == key && self.renderer.is_some() {
            return (None, Vec::new());
        }
        self.overlay.set_screen(size.0 as f32, size.1 as f32, scale);
        if self.dark != Some(dark) {
            self.dark = Some(dark);
            self.overlay.set_dark(&self.ctx, dark);
        }
        if let Some(p) = self.pending.take() {
            match p.at {
                Some((x, y)) => self.overlay.open_popup(p.items, egui::pos2(x / scale, y / scale)),
                None => self.overlay.open_popup_at_pointer(p.items),
            }
        }
        let chosen = self.overlay.paint(&self.ctx, bar);
        let Some(mut out) = self.overlay.take_output() else {
            self.cached_jobs.clear();
            self.cached_key = None;
            return (chosen, Vec::new());
        };
        self.renderer_format = Some(format);
        let renderer = self.renderer.get_or_insert_with(|| egui_wgpu::Renderer::new(device, format, egui_wgpu::RendererOptions::default()));
        let jobs = self.ctx.tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [size.0, size.1], pixels_per_point: out.pixels_per_point };
        for (id, deltas) in &out.textures_delta.set {
            for delta in deltas {
                renderer.update_texture(device, queue, *id, delta);
            }
        }
        let extra = renderer.update_buffers(device, queue, encoder, &jobs, &screen);
        self.cached_jobs = jobs;
        self.cached_ppp = out.pixels_per_point;
        self.pending_free.extend(std::mem::take(&mut out.textures_delta.free));
        out.textures_delta.clear();
        self.cached_key = if !self.busy() && chosen.is_none() { key } else { None };
        (chosen, extra)
    }

    #[cfg(not(target_os = "macos"))]
    fn render(&self, pass: &mut wgpu::RenderPass<'static>, size: (u32, u32)) {
        if self.cached_jobs.is_empty() {
            return;
        }
        if let Some(renderer) = &self.renderer {
            let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [size.0, size.1], pixels_per_point: self.cached_ppp };
            renderer.render(pass, &self.cached_jobs, &screen);
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn finish_textures(&mut self) {
        if self.pending_free.is_empty() {
            return;
        }
        if let Some(renderer) = &mut self.renderer {
            for id in self.pending_free.drain(..) {
                renderer.free_texture(&id);
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl crate::gpu_window::WindowOverlay for BarOverlay<'_> {
    fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        format: wgpu::TextureFormat,
        size: (u32, u32),
    ) -> (Option<String>, Vec<wgpu::CommandBuffer>) {
        self.ui.prepare(device, queue, encoder, format, size, self.scale, self.dark, self.bar, self.bar_id)
    }

    fn render(&self, pass: &mut wgpu::RenderPass<'static>, size: (u32, u32)) {
        self.ui.render(pass, size);
    }

    fn finish(&mut self) {
        self.ui.finish_textures();
    }
}

#[cfg(target_os = "macos")]
impl crate::gpu_window::WindowOverlay for BarOverlay<'_> {}

/// Whether a hosted page shows: a child window covers whatever the scene draws, so it steps aside
/// while the suggestions list or a menu of the in-window bar is open (Decision: a list over the
/// page cannot be drawn by the scene).
pub(super) fn page_shown(suggestions_open: bool, bar_busy: bool) -> bool {
    !suggestions_open && !bar_busy
}

impl App {
    /// The strip the in-window bar takes at the top of this window, in pixels; None when no bar
    /// shows (another OS, no menus built, hidden, a Minimal or Compact window, full screen).
    pub(super) fn bar_strip(&self) -> Option<f32> {
        (self.in_window_bar() && self.menu_bar.is_some() && !self.want_menu_hidden() && !self.full_screen()).then(|| Overlay::bar_height(self.scale()))
    }

    /// Gives a window event to the overlay first while it is open or can be under the pointer.
    /// True when the event is the menu's and goes no further.
    pub(super) fn bar_event(&mut self, event: &WindowEvent) -> bool {
        if !self.in_window_bar() {
            return false;
        }
        let shown = self.bar_strip().is_some();
        let Some(g) = self.gpu.as_mut() else { return false };
        if !shown && !g.bar.overlay.is_open() {
            return false;
        }
        let ctx = g.bar.ctx.clone();
        let taken = g.bar.overlay.event(&ctx, event) == Consumed::Yes;
        let dirty = g.bar.overlay.take_dirty();
        if taken || dirty {
            g.redraw();
        }
        taken
    }

    /// A menu of this window's in-window bar is open (or about to draw, or its choice is being
    /// delivered): a hosted page steps aside.
    pub(super) fn bar_menu_open(&self) -> bool {
        self.gpu.as_ref().is_some_and(|g| g.bar.busy())
    }

    /// Sends a chosen item's id the way a native menu does.
    pub(super) fn bar_choice(&self, id: String) {
        let _ = self.proxy.lock().map(|p| p.send_event(UserEvent::Menu(id)));
    }
}

#[cfg(test)]
#[cfg(not(target_os = "macos"))] // test: muda menus are the main thread's on macOS
mod tests {
    use super::*;
    use muda::{Menu, MenuItem};
    use winit::event::{DeviceId, ElementState, MouseButton};

    fn mouse(ui: &mut BarUi, e: WindowEvent) {
        let ctx = ui.ctx.clone();
        ui.overlay.event(&ctx, &e);
    }

    /// R2 N2: a page steps aside while a bar menu is open, and comes back once the choice is
    /// delivered, also for a choice that changes nothing on screen (Copy): the delivery places the
    /// pages again and asks for a frame itself.
    #[test]
    fn a_choice_that_changes_nothing_brings_the_pages_back() {
        let menu = Menu::new();
        menu.append(&MenuItem::with_id("copy", "Copy", true, None)).unwrap();
        let mut ui = BarUi::default();
        ui.overlay.set_screen(400.0, 300.0, 1.0);
        assert!(super::page_shown(false, ui.busy()), "no menu: the page shows");
        ui.queue(crate::platform::chrome::QueuedPopup { items: menu.items(), at: Some((10.0, 10.0)) });
        assert!(!super::page_shown(false, ui.busy()), "a menu waits: the page steps aside");
        let ctx = ui.ctx.clone();
        let p = ui.pending.take().unwrap();
        ui.overlay.open_popup(p.items, egui::pos2(10.0, 10.0));
        assert_eq!(ui.overlay.paint(&ctx, None), None);
        assert!(!super::page_shown(false, ui.busy()), "the menu is open: the page stays aside");
        let at = ui.overlay.row_rect(0, "Copy").unwrap().center();
        let id = DeviceId::dummy();
        mouse(&mut ui, WindowEvent::CursorMoved { device_id: id, position: winit::dpi::PhysicalPosition::new(at.x as f64, at.y as f64) });
        mouse(&mut ui, WindowEvent::MouseInput { device_id: id, state: ElementState::Pressed, button: MouseButton::Left });
        mouse(&mut ui, WindowEvent::MouseInput { device_id: id, state: ElementState::Released, button: MouseButton::Left });
        assert!(!super::page_shown(false, ui.busy()), "the frame that delivers the choice still hides it");
        assert_eq!(ui.overlay.paint(&ctx, None).as_deref(), Some("copy"));
        assert!(super::page_shown(false, ui.busy()), "after the delivery the page may show again");
        assert!(!super::page_shown(true, ui.busy()), "the suggestions list still hides it");
        // The delivery itself places the pages again and asks for a frame: nothing else will.
        let m = include_str!("mod.rs");
        let deliver = &m[m.find("if let Some(id) = chosen {").unwrap()..];
        let deliver = &deliver[..deliver.find("\n        }\n").unwrap()];
        assert!(deliver.contains("self.bar_choice(id);") && deliver.contains("self.place_browser_views();") && deliver.contains("self.redraw();"), "{deliver}");
        let app = include_str!("browser_app.rs");
        assert!(app.contains(concat!("v.set_", "visible(super::menu_bar_ui::page_shown(bv.bar.keys && !bv.bar.suggestions.is_empty(), bar_menu_open));")));
    }

    #[test]
    fn a_pop_up_choice_with_no_bar_is_delivered_once() {
        let menu = Menu::new();
        menu.append(&MenuItem::with_id("pick", "Pick", true, None)).unwrap();
        let mut ui = BarUi::default();
        ui.overlay.set_screen(400.0, 300.0, 1.0);
        ui.queue(crate::platform::chrome::QueuedPopup { items: menu.items(), at: Some((10.0, 10.0)) });
        let ctx = ui.ctx.clone();
        // What `draw` does with the queue, without a GPU.
        let p = ui.pending.take().unwrap();
        ui.overlay.open_popup(p.items, egui::pos2(10.0, 10.0));
        assert_eq!(ui.overlay.paint(&ctx, None), None);
        let at = ui.overlay.row_rect(0, "Pick").unwrap().center();
        let id = DeviceId::dummy();
        mouse(&mut ui, WindowEvent::CursorMoved { device_id: id, position: winit::dpi::PhysicalPosition::new(at.x as f64, at.y as f64) });
        mouse(&mut ui, WindowEvent::MouseInput { device_id: id, state: ElementState::Pressed, button: MouseButton::Left });
        mouse(&mut ui, WindowEvent::MouseInput { device_id: id, state: ElementState::Released, button: MouseButton::Left });
        assert!(!ui.overlay.is_open(), "the choice closed the menu");
        assert!(ui.busy(), "the frame that delivers the choice must still run");
        assert_eq!(ui.overlay.paint(&ctx, None).as_deref(), Some("pick"));
        assert!(!ui.busy());
        assert_eq!(ui.overlay.paint(&ctx, None), None, "delivered exactly once");
    }

    #[test]
    fn closed_bar_cache_reuses_until_state_changes() {
        let mut ui = BarUi::default();
        let size = (800, 600);
        // First draw always needs an upload.
        assert!(ui.needs_redraw(size, 1.0, true, Some(1)));
        // Simulate a cached closed-bar upload for bar_id 1.
        ui.cached_key = Some(BarKey { size, scale_bits: 1.0f32.to_bits(), dark: true, hover: None, bar_id: 1 });
        assert!(!ui.needs_redraw(size, 1.0, true, Some(1)), "unchanged closed bar hits cache");
        assert!(ui.needs_redraw((801, 600), 1.0, true, Some(1)), "resize misses cache");
        assert!(ui.needs_redraw(size, 2.0, true, Some(1)), "scale change misses cache");
        assert!(ui.needs_redraw(size, 1.0, false, Some(1)), "theme change misses cache");
        assert!(ui.needs_redraw(size, 1.0, true, Some(2)), "rebuilt menu bar misses cache");
        assert!(ui.needs_redraw(size, 1.0, true, None), "hiding bar invalidates cache");
        ui.clear_cache();
        assert!(!ui.needs_redraw(size, 1.0, true, None), "hidden bar stays clean");
        assert!(ui.needs_redraw(size, 1.0, true, Some(1)), "showing bar rebuilds");
    }

    #[test]
    fn web_menu_toggle_invalidates_bar_cache() {
        let menu = Menu::new();
        for name in ["Termurion", "Shell", "Edit", "View", "Session", "Help"] {
            menu.append(&muda::Submenu::new(name, true)).unwrap();
        }
        let mut bar = super::super::menu::MenuBar::empty_for_test(menu, Some(muda::Submenu::new("Web", true)), 5);
        let mut ui = BarUi::default();
        let size = (800, 600);
        ui.cached_key = Some(BarKey { size, scale_bits: 1.0f32.to_bits(), dark: true, hover: None, bar_id: bar.id });
        assert!(!ui.needs_redraw(size, 1.0, true, Some(bar.id)));

        bar.set_web_visible(true);
        assert!(ui.needs_redraw(size, 1.0, true, Some(bar.id)), "showing Web bumps bar.id and invalidates BarUi cache");
        ui.cached_key = Some(BarKey { size, scale_bits: 1.0f32.to_bits(), dark: true, hover: None, bar_id: bar.id });
        bar.set_web_visible(false);
        assert!(ui.needs_redraw(size, 1.0, true, Some(bar.id)), "hiding Web bumps bar.id and invalidates BarUi cache");
    }
}
