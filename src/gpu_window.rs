//! Each terminal window's GPU side as one object: its surface, its renderer, its effect chain and
//! the frame loop's acquire, draw and present. The app asks it for frames and never touches a
//! surface or a texture, so a second backend adds one arm here.

#[cfg(not(target_os = "macos"))]
use std::sync::Arc;
use std::time::Duration;
#[cfg(not(target_os = "macos"))]
use std::time::Instant;

#[cfg(not(target_os = "macos"))]
use winit::window::Window;

use crate::gpu_shared::GpuShared;
#[cfg(not(target_os = "macos"))]
use crate::hdr;
use crate::hdr::{DisplayCaps, SurfaceMode};
use crate::render::Renderer;
use crate::render_fx::{Compiled, FrameRegion, RegionTerms, Uniforms};
#[cfg(not(target_os = "macos"))]
use crate::render_fx_gpu::{self, Chain};
use crate::scene::Frame;

#[cfg(not(target_os = "macos"))]
/// One wgpu instance with its adapter, device and queue.
#[derive(Clone)]
pub struct GpuHandles {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

#[cfg(not(target_os = "macos"))]
impl GpuHandles {
    pub fn shared(&self) -> GpuShared {
        GpuShared::Wgpu { instance: self.instance.clone(), adapter: self.adapter.clone(), device: self.device.clone(), queue: self.queue.clone() }
    }

    /// The wgpu handles of a shared GPU; an error for a GPU wgpu does not drive.
    pub fn of(shared: &GpuShared) -> Result<GpuHandles, String> {
        match shared {
            GpuShared::Wgpu { instance, adapter, device, queue } => Ok(GpuHandles { instance: instance.clone(), adapter: adapter.clone(), device: device.clone(), queue: queue.clone() }),
            #[cfg(target_os = "macos")]
            GpuShared::Metal(_) => Err("the Metal device has no wgpu handles".to_string()),
        }
    }
}

/// Where a window's surface stands: `configured` changes on every configure, `content` when the
/// surface is configured at a new size or made again (it has presented nothing since). A hotkey
/// fade that holds presents reads both (`HotkeyWin::holds_presents`, `HotkeyWin::drawn_on`).
/// Marks are unique in the process, so a new window never repeats an old one's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceGen {
    pub configured: u64,
    pub content: u64,
}

/// Every configure of a terminal window's surface notes itself here (`note`), in the backend's one
/// configure path, so no caller can configure without the hotkey fade knowing.
#[derive(Debug, Default)]
pub struct SurfaceMarks {
    now: std::cell::Cell<SurfaceGen>,
    size: std::cell::Cell<(u32, u32)>,
}

impl SurfaceMarks {
    /// A configure at `size`; `made`: the surface was made again (remade, rebuilt, opened).
    pub fn note(&self, size: (u32, u32), made: bool) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut g = self.now.get();
        g.configured = n;
        if made || self.size.get() != size {
            g.content = n;
        }
        self.now.set(g);
        self.size.set(size);
    }

    pub fn now(&self) -> SurfaceGen {
        self.now.get()
    }
}

/// What a frame's effects need: the packed uniforms and where they may draw.
pub struct FxFrame<'a> {
    pub uniforms: &'a Uniforms,
    pub region: Option<&'a FrameRegion>,
    /// The frame is the one drawn last time: with the picture kept, only the passes run.
    pub same_scene: bool,
    /// The chain may keep its output for a next frame that shades only a region.
    pub keep_output: bool,
}

/// Why a frame was not drawn.
#[derive(Debug, PartialEq)]
pub enum RenderError {
    /// No drawable this time (a timeout, an occluded window): the frame is left out.
    Skip,
    /// The surface was out of date and is configured again: the next frame draws.
    Outdated,
    /// The surface was lost (the text says so); `remake_surface` makes a new one.
    Lost(String),
    /// The GPU refused the frame (the text is the banner's).
    Refused(String),
}

/// A frame that was drawn and presented.
#[derive(Debug)]
pub struct Drawn {
    /// The menu bar item the overlay chose.
    pub bar: Option<String>,
    /// Ok when the picture drew and the screen now shows it (it may be kept), else why not.
    pub kept: Result<(), String>,
    /// How long the draw and the present took, with draw timing on (`set_timing`).
    pub draw: Option<Duration>,
    pub present: Option<Duration>,
}

/// How the last drawable request went, for Copy Performance Stats.
#[derive(Clone, Copy, Debug, Default)]
pub struct Acquire {
    pub wait: Duration,
    /// The drawable did not come (timeout, occluded).
    pub dropped: bool,
}

/// Two-phase in-window menu bar overlay (Linux): prepared into the frame's command encoder before
/// the render pass, drawn inside the final pass (or a pass in the same encoder), then cleaned up
/// after the single `queue.submit`.
#[cfg(not(target_os = "macos"))]
pub trait WindowOverlay {
    fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        format: wgpu::TextureFormat,
        size: (u32, u32),
    ) -> (Option<String>, Vec<wgpu::CommandBuffer>);
    fn render(&self, pass: &mut wgpu::RenderPass<'static>, size: (u32, u32));
    fn finish(&mut self);
}

/// macOS has no in-window bar (the menu is the system's): nothing to draw on.
#[cfg(target_os = "macos")]
pub trait WindowOverlay {}

/// Draws over a frame and answers the menu item chosen.
pub type OverlayDraw<'a> = &'a mut dyn WindowOverlay;

/// What a display link tick asks for (`WindowGpu::take_display_tick`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayTick {
    /// The link fired since the last call.
    pub ticked: bool,
    /// ...and a frame that found no free surface is owed: draw it now.
    pub owed: bool,
}

/// A terminal window's GPU backend.
pub enum WindowGpu {
    #[cfg(not(target_os = "macos"))]
    Wgpu(WgpuWindow),
    /// The native Metal backend: the only one on macOS.
    #[cfg(target_os = "macos")]
    Metal(crate::metal_backend::MetalWindow),
}

/// What re-reading a window's display found and what the surface is now (`WindowGpu::reevaluate_hdr`).
#[derive(Clone, Debug, PartialEq)]
pub struct HdrReport {
    pub caps: DisplayCaps,
    pub mode: SurfaceMode,
    /// Why the wide surface was refused (the window stays SDR).
    pub error: Option<String>,
}

#[cfg(not(target_os = "macos"))]
/// Copies a texture to the surface scaled by `scale.x`: SDR white in the surface's units.
const PRESENT: &str = "
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<uniform> scale: vec4<f32>;
@fragment
fn fs_main(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(src, vec2<i32>(p.xy), 0);
    return vec4<f32>(c.rgb * scale.x, c.a);
}
";

#[cfg(not(target_os = "macos"))]
/// The overlay's 8-bit sRGB texture, read as linear and premultiplied, for the blend over the frame.
const OVERLAY_OVER: &str = "
@group(0) @binding(0) var src: texture_2d<f32>;
@fragment
fn fs_main(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(src, vec2<i32>(p.xy), 0);
}
";

#[cfg(not(target_os = "macos"))]
/// A texture, its view and the bind group a copy pass reads it with, at one size.
struct Sheet {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    bind: wgpu::BindGroup,
    size: (u32, u32),
}

#[cfg(not(target_os = "macos"))]
/// Windows scRGB puts SDR white at the display's SDR white level, not at 1.0: the frame is drawn
/// into `scene` and one pass scales it into the surface.
struct Present {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    scale: wgpu::Buffer,
    scene: Option<Sheet>,
}

#[cfg(not(target_os = "macos"))]
/// The in-window overlay (egui) cannot draw on a float target: it draws into an 8-bit sRGB
/// texture of its own, and this blends that over the frame in linear space.
struct OverlayOver {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sheet: Option<Sheet>,
}

#[cfg(not(target_os = "macos"))]
/// The state of a window whose surface is wide (`WgpuWindow::set_surface_mode`).
struct Wide {
    headroom: f32,
    sdr_scale: f32,
    /// The surface configuration before it went wide: the way back.
    sdr: wgpu::SurfaceConfiguration,
    present: Option<Present>,
    overlay: Option<OverlayOver>,
}

#[cfg(not(target_os = "macos"))]
/// The wgpu backend of one window.
pub struct WgpuWindow {
    /// None for an offscreen window (tests): it captures but never presents.
    surface: Option<wgpu::Surface<'static>>,
    config: wgpu::SurfaceConfiguration,
    /// The primary handles (the first window's): every egui window, prompt and new opaque window
    /// takes them from here, whatever kind this window's own surface is.
    primary: GpuHandles,
    /// Set on a window that needs alpha: the handles its surface and renderer were made on.
    alpha: Option<GpuHandles>,
    renderer: Renderer,
    /// The render plugin chain (`set_effect`); None when no effect runs.
    chain: Option<Chain>,
    /// The shaders and terms `chain` was built from, for `capture`'s own chain.
    effect: Option<(Vec<Compiled>, RegionTerms)>,
    /// `capture`'s chain, made on first use, so a capture leaves the live chain's state alone.
    capture_chain: Option<Chain>,
    acquire: Acquire,
    /// Draw and present times are measured (Copy Performance Stats' draw timing).
    timing: bool,
    window: Option<Arc<Window>>,
    /// Set while the surface is wide (Rgba16Float scRGB).
    wide: Option<Wide>,
    /// A wide frame goes through the SDR-white scaling pass (Windows).
    scale_present: bool,
    /// The display's answer a wide surface was refused for: asked for again only when it changes.
    wide_refused: Option<DisplayCaps>,
    /// A test window draws into a texture of its own in place of a surface's.
    #[cfg(test)]
    offscreen: Option<wgpu::Texture>,
    /// What a test says the display can do.
    #[cfg(test)]
    caps_override: Option<DisplayCaps>,
    marks: SurfaceMarks,
}

#[cfg(not(target_os = "macos"))]
/// What a frame draws into.
enum Target {
    Surface(wgpu::SurfaceTexture),
    #[cfg(test)]
    Offscreen(wgpu::Texture),
}

#[cfg(not(target_os = "macos"))]
impl Target {
    fn texture(&self) -> &wgpu::Texture {
        match self {
            Target::Surface(t) => &t.texture,
            #[cfg(test)]
            Target::Offscreen(t) => t,
        }
    }
}

#[cfg(not(target_os = "macos"))]
/// The format a surface draws in: the first sRGB one it offers, else its first.
fn pick_format(caps: &wgpu::SurfaceCapabilities) -> Option<wgpu::TextureFormat> {
    caps.formats.iter().copied().find(|f| f.is_srgb()).or_else(|| caps.formats.first().copied())
}

#[cfg(not(target_os = "macos"))]
impl WgpuWindow {
    /// A window's surface on `on` (the handles it draws with), configured at the window's size, and
    /// a renderer on the same device. `primary` is what windows opened from it share. A window on the
    /// see-through instance (`alpha`) gets the non-sRGB view the fade pass needs.
    pub fn open(window: Arc<Window>, surface: wgpu::Surface<'static>, on: &GpuHandles, primary: &GpuHandles, alpha: bool, font: &str, px: f32) -> Result<WindowGpu, String> {
        let caps = surface.get_capabilities(&on.adapter);
        let format = pick_format(&caps).ok_or("the surface offers no format")?;
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | (caps.usages & wgpu::TextureUsages::COPY_DST),
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: crate::transparency::pick_alpha_mode(&caps.alpha_modes, false),
            // The fade pass scales the stored values on a non-sRGB view of the target (render.rs).
            view_formats: if alpha && format.is_srgb() && render_fx_gpu::view_formats_supported(&on.adapter) { vec![format.remove_srgb_suffix()] } else { vec![] },
            desired_maximum_frame_latency: 2,
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        let mut renderer = Renderer::new(&on.device, &on.queue, format, font, px);
        renderer.set_view_formats(render_fx_gpu::view_formats_supported(&on.adapter));
        let w = WgpuWindow::new(Some(surface), config, primary.clone(), alpha.then(|| on.clone()), renderer, Some(window));
        w.configure_as(true);
        Ok(WindowGpu::Wgpu(w))
    }

    fn new(surface: Option<wgpu::Surface<'static>>, config: wgpu::SurfaceConfiguration, primary: GpuHandles, alpha: Option<GpuHandles>, renderer: Renderer, window: Option<Arc<Window>>) -> WgpuWindow {
        WgpuWindow {
            surface,
            config,
            primary,
            alpha,
            renderer,
            chain: None,
            effect: None,
            capture_chain: None,
            acquire: Acquire::default(),
            timing: false,
            window,
            wide: None,
            scale_present: crate::platform::IS_WINDOWS,
            wide_refused: None,
            #[cfg(test)]
            offscreen: None,
            #[cfg(test)]
            caps_override: None,
            marks: SurfaceMarks::default(),
        }
    }

    /// `open` with a new surface made on `on`'s instance.
    pub fn open_new(window: Arc<Window>, on: &GpuHandles, primary: &GpuHandles, alpha: bool, font: &str, px: f32) -> Result<WindowGpu, String> {
        let surface = on.instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
        WgpuWindow::open(window, surface, on, primary, alpha, font, px)
    }

    /// A window with no surface, `w` by `h` in `format`, for tests: `render` draws into a
    /// texture of its own (`offscreen_texture`).
    #[cfg(test)]
    pub fn offscreen(on: &GpuHandles, renderer: Renderer, format: wgpu::TextureFormat, (w, h): (u32, u32)) -> WgpuWindow {
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: w,
            height: h,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: wgpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        let mut w = WgpuWindow::new(None, config, on.clone(), None, renderer, None);
        w.offscreen = Some(w.offscreen_target());
        w.configure_as(true);
        w
    }

    /// A texture as the surface would hand out: its format, size and view formats.
    #[cfg(test)]
    fn offscreen_target(&self) -> wgpu::Texture {
        self.on().device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen window"),
            size: wgpu::Extent3d { width: self.config.width, height: self.config.height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &self.config.view_formats,
        })
    }

    /// The test window's texture, as the last `render` left it.
    #[cfg(test)]
    pub fn offscreen_texture(&self) -> &wgpu::Texture {
        self.offscreen.as_ref().expect("an offscreen window")
    }

    /// The window's chain (tests).
    #[cfg(test)]
    pub fn chain(&self) -> Option<&Chain> {
        self.chain.as_ref()
    }

    fn on(&self) -> &GpuHandles {
        self.alpha.as_ref().unwrap_or(&self.primary)
    }

    fn configure(&self) {
        self.configure_as(false);
    }

    /// `configure` for a surface that was just made: it has presented nothing.
    fn configure_as(&self, made: bool) {
        configure_surface(&self.marks, self.surface.as_ref(), &self.on().device, &self.config, made);
    }

    fn wants_raw_out(&self) -> bool {
        self.chain.as_ref().is_some_and(|c| c.wants_raw_out())
    }

    fn render(&mut self, frame: &Frame, fx: Option<FxFrame<'_>>, overlay: Option<OverlayDraw<'_>>) -> Result<Drawn, RenderError> {
        let wait_start = Instant::now();
        let Some(surface) = self.surface.as_ref() else {
            #[cfg(test)]
            if self.offscreen.is_some() {
                // Made again each frame: the size or the view formats may have changed.
                let t = self.offscreen_target();
                self.offscreen = Some(t.clone());
                self.acquire = Acquire { wait: wait_start.elapsed(), dropped: false };
                return self.draw_into(Target::Offscreen(t), frame, fx, overlay);
            }
            self.acquire = Acquire { wait: wait_start.elapsed(), dropped: true };
            return Err(RenderError::Skip);
        };
        let acquired = {
            let _wd = crate::ui_watchdog::PhaseGuard::enter(crate::ui_watchdog::Phase::RenderAcquire);
            surface.get_current_texture()
        };
        let dropped = matches!(acquired, wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded);
        self.acquire = Acquire { wait: wait_start.elapsed(), dropped };
        let texture = match acquired {
            wgpu::CurrentSurfaceTexture::Success(t) => t,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => return Err(RenderError::Skip),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Suboptimal(_) => {
                self.configure();
                return Err(RenderError::Outdated);
            }
            wgpu::CurrentSurfaceTexture::Lost => return Err(RenderError::Lost("Lost the window surface".into())),
            wgpu::CurrentSurfaceTexture::Validation => return Err(RenderError::Refused("GPU validation error".into())),
        };
        self.draw_into(Target::Surface(texture), frame, fx, overlay)
    }

    /// Draws `frame` into a drawable, lets `overlay` draw over it in the same command buffer and
    /// submit, and presents it.
    fn draw_into(&mut self, target: Target, frame: &Frame, fx: Option<FxFrame<'_>>, mut overlay: Option<OverlayDraw<'_>>) -> Result<Drawn, RenderError> {
        let wd_draw = crate::ui_watchdog::PhaseGuard::enter(crate::ui_watchdog::Phase::RenderDraw);
        let (w, h) = (self.config.width, self.config.height);
        let wide = self.wide.is_some();
        if wide {
            self.make_wide_sheets(overlay.is_some());
        }
        // The frame draws into the surface's texture, or on a wide window that scales into the
        // surface, into the scene texture first.
        let scene_tex = self.wide.as_ref().and_then(|x| x.present.as_ref()).and_then(|p| p.scene.as_ref()).map(|s| &s.texture);
        let texture = scene_tex.unwrap_or_else(|| target.texture());
        let fx = fx.filter(|_| self.chain.is_some());
        let bar_draws = overlay.is_some();
        // A wide window's overlay has a target of its own: it is blended over the frame afterwards.
        let bar_in_pass = bar_draws && !wide;
        // An effect chain that writes the raw view never reads the sRGB one, unless the bar draws on it.
        let fx_raw = fx.is_some() && self.wants_raw_out();
        let view = (!fx_raw || bar_in_pass).then(|| texture.create_view(&wgpu::TextureViewDescriptor::default()));
        // The non-sRGB view a fade needs on an sRGB target; no fade, no view.
        let raw = self.config.view_formats.first().filter(|_| frame.fade < 1.0).map(|f| texture.create_view(&wgpu::TextureViewDescriptor { format: Some(*f), ..Default::default() }));
        let copy_dst = self.config.usage.contains(wgpu::TextureUsages::COPY_DST);
        let draw_start = self.timing.then(Instant::now);
        let on = self.on().clone();
        let mut encoder = on.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
        let (bar, bar_extra) = match overlay.as_deref_mut() {
            Some(ov) => ov.prepare(&on.device, &on.queue, &mut encoder, if wide { wgpu::TextureFormat::Rgba8UnormSrgb } else { self.config.format }, (w, h)),
            None => (None, Vec::new()),
        };
        let (kept, ran_overlay) = match (fx, self.chain.as_mut()) {
            (Some(fx), Some(chain)) => {
                // The passes write the window through its non-sRGB view (set_effect made sure it has one).
                // A frame shades only its region (`draw_fx_for`); a frame whose own region is
                // full tells the chain no next frame can, so it skips the kept output.
                chain.keep_output(fx.keep_output);
                // Without view formats (OpenGL) the chain's last copy writes the window's own sRGB view,
                // so the menu bar can draw inside that exact same render pass.
                let wants_raw = chain.wants_raw_out();
                let out = if wants_raw { texture.create_view(&wgpu::TextureViewDescriptor { format: Some(render_fx_gpu::raw_format(self.config.format)), ..Default::default() }) } else { view.clone().expect("made unless the chain writes the raw view") };
                let out_tex = (wants_raw && copy_dst).then_some(texture);
                let mut draw_bar = |rp: &mut wgpu::RenderPass<'static>| {
                    if let Some(ov) = overlay.as_deref() {
                        ov.render(rp, (w, h));
                    }
                };
                let after = (!wants_raw && bar_in_pass).then_some(&mut draw_bar as &mut dyn FnMut(&mut wgpu::RenderPass<'static>));
                match self.renderer.draw_fx_into(frame, chain, fx.uniforms, &out, out_tex, w, h, fx.same_scene, fx.region, &mut encoder, after) {
                    Ok(ran) => (Ok(()), ran),
                    Err(e) => (Err(e), false),
                }
            }
            _ => {
                let mut draw_bar = |rp: &mut wgpu::RenderPass<'static>| {
                    if let Some(ov) = overlay.as_deref() {
                        ov.render(rp, (w, h));
                    }
                };
                let after = bar_in_pass.then_some(&mut draw_bar as &mut dyn FnMut(&mut wgpu::RenderPass<'static>));
                match self.renderer.draw_with_into(frame, view.as_ref().expect("made without effects"), raw.as_ref(), w, h, &mut encoder, after) {
                    Ok(ran) => (Ok(()), ran),
                    Err(e) => (Err(e), false),
                }
            }
        };
        if kept.is_ok()
            && !ran_overlay
            && bar_in_pass
            && let Some(ov) = overlay.as_deref()
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("menu bar"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: view.as_ref().expect("made when the bar draws"), depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let mut pass = pass.forget_lifetime();
            ov.render(&mut pass, (w, h));
        }
        if kept.is_ok()
            && let Some(x) = self.wide.as_ref()
        {
            if let (Some(over), Some(ov)) = (x.overlay.as_ref().and_then(|o| o.sheet.as_ref().map(|s| (o, s))), overlay.as_deref()) {
                let (o, sheet) = over;
                // The overlay in its own texture, cleared clear, then blended over the frame.
                {
                    let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("menu bar"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &sheet.view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store } })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    let mut pass = pass.forget_lifetime();
                    ov.render(&mut pass, (w, h));
                }
                let dst = texture.create_view(&wgpu::TextureViewDescriptor::default());
                Self::fullscreen(&mut encoder, "menu bar over", &o.pipeline, &sheet.bind, &dst, wgpu::LoadOp::Load);
            }
            if let Some(p) = &x.present {
                // The scene, scaled to SDR white, into the surface.
                if let Some(scene) = &p.scene {
                    let dst = target.texture().create_view(&wgpu::TextureViewDescriptor::default());
                    Self::fullscreen(&mut encoder, "present", &p.pipeline, &scene.bind, &dst, wgpu::LoadOp::Clear(wgpu::Color::BLACK));
                }
            }
        }
        if kept.is_ok() {
            self.renderer.submit_uploads(bar_extra.into_iter().chain(Some(encoder.finish())));
        }
        if let Some(ov) = overlay.as_deref_mut() {
            ov.finish();
        }
        let draw = draw_start.map(|t| t.elapsed());
        drop(wd_draw);
        let present_start = self.timing.then(Instant::now);
        match target {
            Target::Surface(t) => {
                let _wd = crate::ui_watchdog::PhaseGuard::enter(crate::ui_watchdog::Phase::RenderPresent);
                // Wayland: winit holds the next redraw until the frame callback, so a hidden window
                // never reaches a FIFO present that waits on one (the main thread stopped while minimized).
                if let Some(win) = &self.window {
                    win.pre_present_notify();
                }
                self.on().queue.present(t);
            }
            #[cfg(test)]
            Target::Offscreen(_) => {}
        }
        Ok(Drawn { bar, kept, draw, present: present_start.map(|t| t.elapsed()) })
    }

    fn capture(&mut self, frame: &Frame, fx: Option<FxFrame<'_>>, w: u32, h: u32) -> Result<Vec<u8>, String> {
        let Some(fx) = fx.filter(|_| self.chain.is_some()) else { return self.renderer.draw_offscreen(frame, w, h) };
        // Its own chain: the live one keeps its kept picture and still-check state.
        if self.capture_chain.is_none() {
            let (shaders, terms) = self.effect.clone().expect("kept with the chain");
            self.capture_chain = Some(self.make_chain(shaders, terms)?);
        }
        let chain = self.capture_chain.as_mut().expect("made above");
        self.renderer.draw_offscreen_fx(frame, Some((chain, fx.uniforms)), w, h)
    }

    /// A chain as the window runs it: on its device, through copy passes where views are missing.
    fn make_chain(&self, shaders: Vec<Compiled>, terms: RegionTerms) -> Result<Chain, String> {
        let device = &self.on().device;
        let mut c = Chain::new(device, self.config.format, shaders, self.keeps_alpha())?;
        c.set_region_terms(terms);
        Ok(if render_fx_gpu::view_formats_supported(&self.on().adapter) { c } else { c.without_view_formats(device) })
    }

    fn set_effect(&mut self, compiled: Option<Vec<Compiled>>, terms: RegionTerms) -> Result<(), String> {
        self.chain = None;
        self.effect = None;
        self.capture_chain = None;
        let Some(shaders) = compiled else { return Ok(()) };
        self.ensure_raw_view();
        if shaders.is_empty() {
            return Ok(());
        }
        self.chain = Some(self.make_chain(shaders.clone(), terms.clone())?);
        self.effect = Some((shaders, terms));
        Ok(())
    }

    /// The passes write the window through its non-sRGB view, so the surface must offer one.
    /// A card with no second view (OpenGL) gets copy passes instead (`without_view_formats`); a
    /// format with no sRGB twin (the wide surface) needs none.
    fn ensure_raw_view(&mut self) {
        let views = render_fx_gpu::view_formats_supported(&self.on().adapter);
        let format = self.config.format;
        let raw = render_fx_gpu::raw_format(format);
        if views && raw != format && !self.config.view_formats.contains(&raw) {
            self.config.view_formats.push(raw);
            self.configure();
        }
    }

    fn keeps_alpha(&self) -> bool {
        self.config.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied
    }

    /// What the display behind the window can do now. Asked on events (a move, a focus, a setting),
    /// never per frame.
    pub fn display_caps(&self) -> DisplayCaps {
        #[cfg(test)]
        if let Some(c) = self.caps_override {
            return c;
        }
        let Some(surface) = &self.surface else { return DisplayCaps::default() };
        let on = self.on();
        let caps = surface.get_capabilities(&on.adapter);
        let wide_format = caps.color_spaces(wgpu::TextureFormat::Rgba16Float).contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR);
        let info = surface.display_hdr_info(&on.adapter);
        // Linux has no headroom query: a wide surface there assumes a fixed one.
        let headroom = info.tone_map_headroom().or((!crate::platform::IS_WINDOWS && wide_format).then_some(hdr::LINUX_ASSUMED_HEADROOM));
        let wide_gamut = if crate::platform::IS_WINDOWS { info.coarse.and_then(|c| c.gamut).is_some_and(|g| g != wgpu::DisplayGamut::Srgb) } else { wide_format };
        let sdr_white_nits = if crate::platform::IS_WINDOWS { info.luminance.and_then(|l| l.sdr_white_nits) } else { None };
        DisplayCaps { wide_format, headroom, wide_gamut, sdr_white_nits }
    }

    /// The mode the surface is configured in now.
    pub fn surface_mode(&self) -> SurfaceMode {
        self.wide.as_ref().map_or(SurfaceMode::Sdr, |w| SurfaceMode::Wide { headroom: w.headroom, sdr_scale: w.sdr_scale })
    }

    /// Reads what the display can do and moves the surface to the mode `wants_hdr` asks for.
    fn reevaluate(&mut self, wants_hdr: bool) -> HdrReport {
        let caps = self.display_caps();
        let mut want = hdr::pick_mode(wants_hdr, caps);
        // A surface the card refused is not asked for again until the display says something else.
        if self.wide_refused.is_some_and(|c| c != caps) {
            self.wide_refused = None;
        }
        if want != SurfaceMode::Sdr && self.wide_refused.is_some() {
            want = SurfaceMode::Sdr;
        }
        let error = self.set_surface_mode(want).err();
        if error.is_some() {
            self.wide_refused = Some(caps);
        }
        HdrReport { caps, mode: self.surface_mode(), error }
    }

    /// Configures the surface for `mode`. SDR is exactly the configuration the window opened with.
    /// Wide is `Rgba16Float` in linear scRGB; the renderer's pipelines are made again for it, and on
    /// Windows the frame goes through one pass that scales it to the display's SDR white. When the
    /// card refuses it the window is SDR again and the reason comes back.
    pub fn set_surface_mode(&mut self, mode: SurfaceMode) -> Result<(), String> {
        match (mode, self.wide.is_some()) {
            (SurfaceMode::Sdr, false) => Ok(()),
            (SurfaceMode::Sdr, true) => {
                self.leave_wide();
                Ok(())
            }
            (SurfaceMode::Wide { headroom, sdr_scale }, true) => {
                let on = self.on().clone();
                if let Some(w) = self.wide.as_mut() {
                    (w.headroom, w.sdr_scale) = (headroom, sdr_scale);
                    if let Some(p) = &w.present {
                        on.queue.write_buffer(&p.scale, 0, bytemuck::cast_slice(&[sdr_scale, 0.0, 0.0, 0.0]));
                    }
                }
                Ok(())
            }
            (SurfaceMode::Wide { headroom, sdr_scale }, false) => self.enter_wide(headroom, sdr_scale).inspect_err(|_| self.leave_wide()),
        }
    }

    fn enter_wide(&mut self, headroom: f32, sdr_scale: f32) -> Result<(), String> {
        let on = self.on().clone();
        let mut wide_config = self.config.clone();
        wide_config.format = wgpu::TextureFormat::Rgba16Float;
        wide_config.color_space = wgpu::SurfaceColorSpace::ExtendedSrgbLinear;
        wide_config.view_formats = vec![];
        if let Some(surface) = &self.surface {
            let caps = surface.get_capabilities(&on.adapter);
            if !caps.color_spaces(wide_config.format).contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR) {
                return Err("the surface has no scRGB format".to_string());
            }
            if !caps.alpha_modes.contains(&wide_config.alpha_mode) {
                wide_config.alpha_mode = crate::transparency::pick_alpha_mode(&caps.alpha_modes, false);
            }
            let scope = on.device.push_error_scope(wgpu::ErrorFilter::Validation);
            configure_surface(&self.marks, Some(surface), &on.device, &wide_config, false);
            if let Some(e) = render_fx_gpu::ready(&on.device, scope.pop()) {
                self.configure();
                return Err(format!("the surface refused scRGB: {e}"));
            }
        }
        let present = self.scale_present.then(|| self.make_present(&on.device, &on.queue, sdr_scale));
        let sdr = std::mem::replace(&mut self.config, wide_config);
        self.wide = Some(Wide { headroom, sdr_scale, sdr, present, overlay: None });
        self.renderer.rebuild_gpu(&on.device, &on.queue, wgpu::TextureFormat::Rgba16Float);
        self.remake_chain()
    }

    /// The way back to the configuration the window had before it went wide. A no-op when it is not.
    fn leave_wide(&mut self) {
        let Some(w) = self.wide.take() else { return };
        let on = self.on().clone();
        let mut config = w.sdr;
        // Size and see-through mode may have changed while wide.
        (config.width, config.height, config.alpha_mode) = (self.config.width, self.config.height, self.config.alpha_mode);
        // An effect set while wide needs the raw view the opening configuration did not ask for.
        let raw = render_fx_gpu::raw_format(config.format);
        if self.effect.is_some() && raw != config.format && render_fx_gpu::view_formats_supported(&on.adapter) && !config.view_formats.contains(&raw) {
            config.view_formats.push(raw);
        }
        self.config = config;
        self.configure();
        self.renderer.rebuild_gpu(&on.device, &on.queue, self.config.format);
        if let Err(e) = self.remake_chain() {
            self.chain = None;
            crate::host_base::log(&format!("renderer: the effects were dropped leaving the wide surface: {e}"));
        }
    }

    /// The effect chain made again for the surface's format.
    fn remake_chain(&mut self) -> Result<(), String> {
        self.chain = None;
        self.capture_chain = None;
        let Some((shaders, terms)) = self.effect.clone() else { return Ok(()) };
        self.chain = Some(self.make_chain(shaders, terms)?);
        Ok(())
    }

    fn make_present(&self, device: &wgpu::Device, queue: &wgpu::Queue, sdr_scale: f32) -> Present {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("present"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let pipeline = Self::copy_pipeline(device, &layout, PRESENT, wgpu::TextureFormat::Rgba16Float, None);
        let scale = device.create_buffer(&wgpu::BufferDescriptor { label: Some("present scale"), size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        queue.write_buffer(&scale, 0, bytemuck::cast_slice(&[sdr_scale, 0.0, 0.0, 0.0]));
        Present { pipeline, layout, scale, scene: None }
    }

    /// A full-screen copy pipeline writing `format` from the one texture (and uniform) `layout` names.
    fn copy_pipeline(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, src: &'static str, format: wgpu::TextureFormat, blend: Option<wgpu::BlendState>) -> wgpu::RenderPipeline {
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("wide copy"), bind_group_layouts: &[Some(layout)], ..Default::default() });
        let vertex = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("wide copy vertex"), source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(render_fx_gpu::VERTEX)) });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("wide copy"), source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(src)) });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("wide copy"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &vertex, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs_main"), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })] }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        })
    }

    /// A texture of the window's size with the view and bind group a copy pass reads it with.
    fn sheet(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, format: wgpu::TextureFormat, (w, h): (u32, u32), uniform: Option<&wgpu::Buffer>) -> Sheet {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("wide sheet"),
            size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut entries = vec![wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }];
        if let Some(u) = uniform {
            entries.push(wgpu::BindGroupEntry { binding: 1, resource: u.as_entire_binding() });
        }
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("wide sheet"), layout, entries: &entries });
        Sheet { texture, view, bind, size: (w, h) }
    }

    /// Makes the textures a wide frame needs at the window's size: the scene texture (Windows) and,
    /// for a frame with an overlay, the overlay's texture. Both are dropped with the wide mode, and the
    /// overlay's when no overlay draws.
    fn make_wide_sheets(&mut self, overlay: bool) {
        let size = (self.config.width, self.config.height);
        let device = self.on().device.clone();
        let Some(wide) = self.wide.as_mut() else { return };
        if let Some(p) = wide.present.as_mut()
            && p.scene.as_ref().map(|s| s.size) != Some(size)
        {
            p.scene = Some(Self::sheet(&device, &p.layout, wgpu::TextureFormat::Rgba16Float, size, Some(&p.scale)));
        }
        if !overlay {
            // The blend pipeline stays for the next popup; only the texture goes.
            if let Some(o) = wide.overlay.as_mut() {
                o.sheet = None;
            }
            return;
        }
        let over = wide.overlay.get_or_insert_with(|| {
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("menu bar over"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                }],
            });
            // Premultiplied: the overlay's color plus what it leaves of the frame.
            let over = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add };
            let pipeline = Self::copy_pipeline(&device, &layout, OVERLAY_OVER, wgpu::TextureFormat::Rgba16Float, Some(wgpu::BlendState { color: over, alpha: over }));
            OverlayOver { pipeline, layout, sheet: None }
        });
        if over.sheet.as_ref().map(|s| s.size) != Some(size) {
            over.sheet = Some(Self::sheet(&device, &over.layout, wgpu::TextureFormat::Rgba8UnormSrgb, size, None));
        }
    }

    /// One full-screen pass of `pipeline` over `bind` into `dst`.
    fn fullscreen(encoder: &mut wgpu::CommandEncoder, label: &'static str, pipeline: &wgpu::RenderPipeline, bind: &wgpu::BindGroup, dst: &wgpu::TextureView, load: wgpu::LoadOp<wgpu::Color>) {
        let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: dst, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        rp.set_pipeline(pipeline);
        rp.set_bind_group(0, bind, &[]);
        rp.draw(0..3, 0..1);
    }

    fn rebuild(&mut self, shared: &GpuShared, alpha: Option<&GpuShared>) -> Result<(), String> {
        let primary = GpuHandles::of(shared)?;
        let target = match (rebuilt_alpha(self.alpha.is_some(), alpha.is_some(), crate::platform::IS_WINDOWS)?, alpha) {
            (true, Some(a)) => Some(GpuHandles::of(a)?),
            _ => None,
        };
        // A Linux window that loses its see-through handles draws opaque from now on.
        let goes_opaque = self.alpha.is_some() && target.is_none();
        let on = target.as_ref().unwrap_or(&primary);
        // A test window has no surface to make: its renderer moves and it counts as made again.
        #[cfg(test)]
        if self.offscreen.is_some() {
            self.renderer.rebuild_gpu(&on.device, &on.queue, self.config.format);
            self.primary = primary.clone();
            self.configure_as(true);
            self.offscreen = Some(self.offscreen_target());
            return Ok(());
        }
        let window = self.window.clone().ok_or("no window")?;
        // Made before the old surface goes: a failure leaves the window as it was.
        let surface = on.instance.create_surface(window).map_err(|e| format!("no surface: {e}"))?;
        let caps = surface.get_capabilities(&on.adapter);
        let Some(format) = pick_format(&caps) else { return Err("the surface offers no format".to_string()) };
        // One swap chain per window: the old one goes before the new one is configured.
        drop(self.surface.take());
        let old = &self.config;
        let alpha_mode = if caps.alpha_modes.contains(&old.alpha_mode) && !goes_opaque { old.alpha_mode } else { crate::transparency::pick_alpha_mode(&caps.alpha_modes, false) };
        let view_formats = if target.is_some() && format.is_srgb() && render_fx_gpu::view_formats_supported(&on.adapter) { vec![format.remove_srgb_suffix()] } else { vec![] };
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | (caps.usages & wgpu::TextureUsages::COPY_DST);
        // A new surface starts SDR: the wide state goes, and the display is asked again.
        self.wide = None;
        self.wide_refused = None;
        self.config = wgpu::SurfaceConfiguration { usage, format, alpha_mode, view_formats, color_space: wgpu::SurfaceColorSpace::Auto, ..self.config.clone() };
        configure_surface(&self.marks, Some(&surface), &on.device, &self.config, true);
        // The atlas, rows and spare lists start over with the backend (`Renderer::rebuild_gpu`).
        self.renderer.rebuild_gpu(&on.device, &on.queue, format);
        self.renderer.set_view_formats(render_fx_gpu::view_formats_supported(&on.adapter));
        self.surface = Some(surface);
        self.chain = None;
        self.effect = None;
        self.capture_chain = None;
        self.alpha = target;
        self.primary = primary;
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
/// The one place a terminal window's wgpu surface is configured: the marks follow every configure.
/// A test window with no surface still counts its configures.
fn configure_surface(marks: &SurfaceMarks, surface: Option<&wgpu::Surface<'static>>, device: &wgpu::Device, config: &wgpu::SurfaceConfiguration, made: bool) {
    if let Some(s) = surface {
        let _wd = crate::ui_watchdog::PhaseGuard::enter(crate::ui_watchdog::Phase::SurfaceConfigure);
        s.configure(device, config);
    }
    marks.note((config.width, config.height), made);
}

#[cfg(not(target_os = "macos"))]
/// Whether a rebuilt window stays on see-through handles: it `had` them and the recovery made new ones
/// (`given`). Without them a Linux window is rebuilt opaque on the primary device; a Windows one (no
/// redirection bitmap) cannot draw opaque, so its rebuild fails.
fn rebuilt_alpha(had: bool, given: bool, windows: bool) -> Result<bool, String> {
    match (had, given) {
        (true, true) => Ok(true),
        (true, false) if windows => Err("no see-through instance".to_string()),
        _ => Ok(false),
    }
}

/// What `build_effects` made of a window's effect list.
pub struct BuiltEffects {
    /// Every plugin that is missing, failed to compile or was refused, in the banner's words.
    pub errors: Vec<String>,
    /// The chain runs (at least one shader compiled and the card took them).
    pub active: bool,
    /// Where the plugins say they draw (`render_fx::chain_region`).
    pub terms: RegionTerms,
    pub animations: Vec<crate::render_fx::Animation>,
    /// The first plugin's cursor color.
    pub preset: Option<[f32; 3]>,
}

/// Compiles the plugins `ids` names (from `plugins`) with `switches` and builds `win`'s chain from
/// the ones that compiled. A plugin that is missing or fails is left out and named in `errors`,
/// never silently dropped (`App::fx_sync`).
pub fn build_effects(win: &mut WindowGpu, plugins: &[crate::render_fx::Plugin], ids: &[String], switches: &[(&str, bool)]) -> BuiltEffects {
    let (mut shaders, mut errors, mut animations, mut manifests, mut preset) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), None);
    for id in ids {
        let Some(p) = plugins.iter().find(|p| &p.id == id) else {
            errors.push(format!("{id}: no such effect"));
            continue;
        };
        match p.compile_with(switches) {
            Ok(list) => {
                shaders.extend(list);
                animations.push(p.manifest.animation);
                manifests.push(&p.manifest);
                preset = preset.or_else(|| p.manifest.cursor_color.as_deref().and_then(crate::render_fx::hex_color));
            }
            Err(e) => errors.push(e),
        }
    }
    // Where the plugins say they draw: an animation frame shades only there.
    let any = !shaders.is_empty();
    let terms = if any { crate::render_fx::chain_region(&manifests) } else { None };
    let active = match win.set_effect(Some(shaders), terms.clone()) {
        Ok(()) => any,
        Err(e) => {
            errors.push(format!("the graphics card refused an effect: {e}"));
            false
        }
    };
    BuiltEffects { errors, active, terms, animations, preset }
}

impl WindowGpu {
    /// Where the surface stands: what a hotkey fade's hold and its last frame are checked against.
    pub fn marks(&self) -> SurfaceGen {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.marks.now(),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.marks(),
        }
    }

    /// The surface's size in pixels.
    pub fn size(&self) -> (u32, u32) {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => (w.config.width, w.config.height),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.size(),
        }
    }

    /// Takes a new size. The surface's contents are undefined after it (the caller invalidates
    /// what it kept). `scale` is the window's backing scale.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub fn resize(&mut self, w: u32, h: u32, scale: f64) {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(g) => {
                g.config.width = w;
                g.config.height = h;
                g.configure();
            }
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(g) => g.resize(w, h, scale),
        }
    }

    /// Acquires a drawable, draws `frame` (through the effects with `fx`), lets `overlay` draw over
    /// it, and presents.
    pub fn render(&mut self, frame: &Frame, fx: Option<FxFrame<'_>>, overlay: Option<OverlayDraw<'_>>) -> Result<Drawn, RenderError> {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.render(frame, fx, overlay),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.render(frame, fx, overlay),
        }
    }

    /// Draws `frame` into an offscreen image of `w` by `h` and returns its RGBA pixels.
    pub fn capture(&mut self, frame: &Frame, fx: Option<FxFrame<'_>>, w: u32, h: u32) -> Result<Vec<u8>, String> {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(g) => g.capture(frame, fx, w, h),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(g) => g.capture(frame, fx, w, h),
        }
    }

    /// Builds the effect chain from `compiled` (None: no effect), or says why the card refused it.
    /// An empty list still readies the surface for the passes.
    pub fn set_effect(&mut self, compiled: Option<Vec<Compiled>>, terms: RegionTerms) -> Result<(), String> {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.set_effect(compiled, terms),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.set_effect(compiled, terms),
        }
    }

    /// Whether an effect frame with `u` would show what the window already shows
    /// (`Chain::skip_if_still`). False with no chain.
    pub fn skip_if_still(&mut self, u: &Uniforms, eligible: bool) -> bool {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => {
                let size = (w.config.width, w.config.height);
                w.chain.as_mut().is_some_and(|c| c.skip_if_still(u, size, eligible))
            }
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.skip_if_still(u, eligible),
        }
    }

    /// Moves the window onto a new GPU after a device loss: a new surface, the renderer's
    /// resources made again, no effect chain. `alpha` is the see-through instance's handles, for a
    /// window drawn on it. On an error the window is left as it was.
    pub fn rebuild(&mut self, shared: &GpuShared, alpha: Option<&GpuShared>) -> Result<(), String> {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.rebuild(shared, alpha),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.rebuild(shared, alpha),
        }
    }

    /// Makes the surface again after it was lost, then configures it (the old one when that fails).
    pub fn remake_surface(&mut self) -> Result<(), String> {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => {
                let made = match &w.window {
                    Some(window) => w.on().instance.create_surface(window.clone()).map_err(|e| e.to_string()),
                    None => Err("no window".to_string()),
                };
                let made = made.map(|s| w.surface = Some(s));
                // Lost or made again, it shows nothing it presented before.
                w.configure_as(true);
                made
            }
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.remake_surface(),
        }
    }

    /// Makes the surface see-through or opaque. True when it changed (the caller invalidates
    /// what it kept).
    pub fn set_transparent(&mut self, transparent: bool) -> bool {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => {
                if w.keeps_alpha() == transparent {
                    return false;
                }
                let Some(surface) = &w.surface else { return false };
                let caps = surface.get_capabilities(&w.on().adapter);
                let mode = crate::transparency::pick_alpha_mode(&caps.alpha_modes, transparent);
                if mode == w.config.alpha_mode {
                    return false;
                }
                w.config.alpha_mode = mode;
                w.configure();
                true
            }
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.set_transparent(transparent),
        }
    }

    /// The surface keeps the shaders' alpha (a see-through window).
    pub fn keeps_alpha(&self) -> bool {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.keeps_alpha(),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.keeps_alpha(),
        }
    }

    /// The window is made for alpha: on the see-through instance (wgpu), or a Metal window allowed it.
    pub fn has_alpha(&self) -> bool {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.alpha.is_some(),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.has_alpha(),
        }
    }

    /// Makes a live window one made for alpha, where the backend can (Metal: the layer's opaque flag
    /// is all it takes). False for wgpu, whose see-through surface needs a new window.
    pub fn allow_alpha_in_place(&mut self) -> bool {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(_) => false,
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => {
                w.allow_alpha();
                true
            }
        }
    }

    /// What the display behind the window can do now.
    pub fn display_caps(&self) -> DisplayCaps {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.display_caps(),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.display_caps(),
        }
    }

    /// The mode the surface is in now.
    pub fn surface_mode(&self) -> SurfaceMode {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.surface_mode(),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.surface_mode(),
        }
    }

    /// Reads the display again and puts the surface in the mode `wants_hdr` and the display allow.
    /// Called on events (a move to another screen, a scale or focus change, a setting), never per
    /// frame: a mode change reconfigures the surface. The caller invalidates what it kept when
    /// the report differs from what it knew.
    pub fn reevaluate_hdr(&mut self, wants_hdr: bool) -> HdrReport {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.reevaluate(wants_hdr),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.reevaluate(wants_hdr),
        }
    }

    /// Measures the draw and the present of the frames to come (`Drawn::draw`, `Drawn::present`).
    pub fn set_timing(&mut self, on: bool) {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.timing = on,
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.set_timing(on),
        }
    }

    /// Effect frames `gap` apart follow the display's refresh (None inside: the display's own
    /// rate), or stop doing so (None). Metal only; elsewhere they follow the loop timer.
    pub fn follow_display(&self, gap: Option<Option<std::time::Duration>>) {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(_) => { let _ = gap; }
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.follow_display(gap),
        }
    }

    /// The display's refresh period while effect frames follow it; None when they follow the
    /// loop timer.
    pub fn display_period(&self) -> Option<std::time::Duration> {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(_) => None,
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.display_period(),
        }
    }

    /// Whether the display link fired since the last call, and whether a frame that found no
    /// free surface is owed on it (never off macOS).
    pub fn take_display_tick(&self) -> DisplayTick {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(_) => DisplayTick::default(),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.take_display_tick(),
        }
    }

    /// How the last drawable request went.
    pub fn last_acquire(&self) -> Acquire {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.acquire,
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.last_acquire(),
        }
    }

    /// The handles every window opened from this one shares.
    pub fn shared(&self) -> GpuShared {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.primary.shared(),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.shared(),
        }
    }

    #[cfg(not(target_os = "macos"))]
    /// The adapter the window's surface draws on.
    pub fn adapter_info(&self) -> wgpu::AdapterInfo {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.on().adapter.get_info(),
        }
    }

    /// The largest texture side the shared device allows.
    pub fn max_texture_side(&self) -> u32 {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w.primary.device.limits().max_texture_dimension_2d,
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(_) => crate::metal_backend::MAX_TEXTURE_SIDE,
        }
    }

    #[cfg(not(target_os = "macos"))]
    /// The device the window draws on, for the debug build's frame capture.
    #[cfg(debug_assertions)]
    pub fn wgpu_device(&self) -> Option<&wgpu::Device> {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => Some(&w.on().device),
        }
    }

    /// The adapter the window's surface draws on, as the GPU pick lists it.
    pub fn facts(&self) -> crate::gpu_pick::Facts {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => crate::gpu_pick::Facts::of(&w.on().adapter.get_info()),
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.facts(),
        }
    }

    pub fn renderer(&self) -> &Renderer {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => &w.renderer,
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.renderer(),
        }
    }

    pub fn renderer_mut(&mut self) -> &mut Renderer {
        match self {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => &mut w.renderer,
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(w) => w.renderer_mut(),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #[cfg_attr(target_os = "macos", allow(unused_imports))]
    use super::*;

    #[cfg(not(target_os = "macos"))]
    /// A frame with some text and quads.
    fn frame(w: u32, h: u32) -> Frame {
        let mut s = crate::screen::Screen::new(40, 6);
        s.feed("\x1b[1;31mred\x1b[0m plain \x1b[44m blue \x1b[0m\r\n$ ls -la".as_bytes());
        let mut f = Frame { clear: [0.1, 0.1, 0.12, 1.0], fade: 1.0, ..Default::default() };
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
        let draw = crate::scene::DrawPrefs::default();
        crate::scene::pane_with(&mut f, &s, rect, (9.0, 18.0), true, &crate::cursor_look::CursorLook::shown(true), &draw, None, 0, None);
        f
    }

    #[cfg(not(target_os = "macos"))]
    fn renderer(on: &GpuHandles) -> Renderer {
        let mut r = Renderer::new(&on.device, &on.queue, wgpu::TextureFormat::Bgra8UnormSrgb, "monospace", 16.0);
        r.set_view_formats(render_fx_gpu::view_formats_supported(&on.adapter));
        r
    }

    #[cfg(not(target_os = "macos"))]
    /// A texture's texels as the card stores them, row by row with no padding.
    fn read_texels(on: &GpuHandles, tex: &wgpu::Texture) -> (Vec<u8>, usize) {
        let (w, h) = (tex.width(), tex.height());
        let bpp = if tex.format() == wgpu::TextureFormat::Rgba16Float { 8 } else { 4 };
        let row = w as usize * bpp;
        let padded = row.div_ceil(256) * 256;
        let buf = on.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (padded * h as usize) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        let mut enc = on.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded as u32), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        on.queue.submit(Some(enc.finish()));
        buf.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
        on.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let data = buf.slice(..).get_mapped_range().unwrap().to_vec();
        let mut out = Vec::with_capacity(row * h as usize);
        for y in 0..h as usize {
            out.extend_from_slice(&data[y * padded..y * padded + row]);
        }
        (out, bpp)
    }

    #[cfg(not(target_os = "macos"))]
    /// A texture's pixels as 8-bit RGBA, row by row (BGRA targets swapped), as `draw_offscreen` reads
    /// them; a wide target comes back as the sRGB bytes a screenshot holds.
    pub(crate) fn read_back(on: &GpuHandles, tex: &wgpu::Texture) -> Vec<u8> {
        let (data, bpp) = read_texels(on, tex);
        if bpp == 8 {
            return data.as_chunks::<8>().0.iter().flat_map(|t| crate::render::wide_texel_to_srgb8(*t)).collect();
        }
        let bgra = matches!(tex.format(), wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        data.as_chunks::<4>().0.iter().flat_map(|p| if bgra { [p[2], p[1], p[0], p[3]] } else { *p }).collect()
    }

    #[cfg(not(target_os = "macos"))]
    /// A wide texture's pixels as floats (linear scRGB), row by row.
    fn read_floats(on: &GpuHandles, tex: &wgpu::Texture) -> Vec<[f32; 4]> {
        let (data, bpp) = read_texels(on, tex);
        assert_eq!(bpp, 8, "a half-float texture");
        let half = |t: &[u8; 8], i: usize| crate::render::half_to_f32(u16::from_le_bytes([t[i * 2], t[i * 2 + 1]]));
        data.as_chunks::<8>().0.iter().map(|t| [half(t, 0), half(t, 1), half(t, 2), half(t, 3)]).collect()
    }

    #[cfg(not(target_os = "macos"))]
    pub(crate) fn handles() -> GpuHandles {
        let (instance, adapter, device, queue) = crate::render::test_gpu::shared_all();
        crate::render::test_gpu::serial_on_gl(&adapter);
        GpuHandles { instance, adapter, device, queue }
    }

    #[cfg(not(target_os = "macos"))]
    const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;

    #[cfg(not(target_os = "macos"))]
    /// The wgpu window inside (these tests make only wgpu ones).
    fn wgpu_of(win: &WindowGpu) -> &WgpuWindow {
        match win {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w,
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(_) => panic!("a wgpu window"),
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn wgpu_mut(win: &mut WindowGpu) -> &mut WgpuWindow {
        match win {
            #[cfg(not(target_os = "macos"))]
            WindowGpu::Wgpu(w) => w,
            #[cfg(target_os = "macos")]
            WindowGpu::Metal(_) => panic!("a wgpu window"),
        }
    }

    #[cfg(not(target_os = "macos"))]
    /// Draws through `render` (views, the effect's out view, the fade's raw view) and reads it back.
    fn rendered(on: &GpuHandles, win: &mut WindowGpu, f: &Frame, fx: Option<FxFrame<'_>>) -> Vec<u8> {
        let drawn = win.render(f, fx, None).expect("an offscreen window always draws");
        drawn.kept.unwrap();
        read_back(on, wgpu_of(win).offscreen_texture())
    }

    #[cfg(not(target_os = "macos"))]
    fn uniforms_at(ms: u64, size: (u32, u32)) -> Uniforms {
        let mut u = Uniforms::default();
        let t0 = Instant::now();
        let mut clock = crate::render_fx::Clock::default();
        clock.frame(&mut u, t0, size, None, true);
        clock.frame(&mut u, t0 + Duration::from_millis(ms), size, None, true);
        u
    }

    #[cfg(not(target_os = "macos"))]
    /// Fix round 1, I2: a recovery that has no see-through handles rebuilds a Linux alpha window opaque on
    /// the primary device; a Windows one (no redirection bitmap) cannot draw opaque and fails as before.
    #[test]
    fn a_recovery_without_alpha_rebuilds_linux_windows_opaque() {
        assert_eq!(rebuilt_alpha(true, true, false), Ok(true));
        assert_eq!(rebuilt_alpha(true, false, false), Ok(false));
        assert_eq!(rebuilt_alpha(true, false, true), Err("no see-through instance".to_string()));
        assert_eq!(rebuilt_alpha(false, true, true), Ok(false));
        assert_eq!(rebuilt_alpha(false, false, false), Ok(false));
    }

    #[cfg(not(target_os = "macos"))]
    /// E4b: a wgpu window cannot become see-through in place (an X11 visual and a Windows redirection
    /// bitmap are chosen when the window is made): the app makes a new window for it.
    #[test]
    fn a_wgpu_window_gets_no_alpha_in_place() {
        let on = handles();
        let mut win = WindowGpu::Wgpu(WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (16, 16)));
        assert!(!win.allow_alpha_in_place());
        assert!(!win.has_alpha());
    }

    #[cfg(not(target_os = "macos"))]
    /// Frames drawn through the window's `render` equal the renderer's own offscreen draw (the
    /// old app path drew with the same calls): plain, fading through the raw view, and
    /// through an effect, a fresh frame and then an animation-only one that reuses the kept picture.
    #[test]
    fn render_matches_the_renderer() {
        let on = handles();
        let (w, h) = (320, 120);
        let f = frame(w, h);
        let fading = Frame { fade: 0.6, ..frame(w, h) };
        let mut win = WindowGpu::Wgpu(WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (w, h)));
        let mut r = renderer(&on);
        crate::render_pixel_tests::assert_same("plain", &rendered(&on, &mut win, &f, None), &r.draw_offscreen(&f, w, h).unwrap(), w);
        // An effect adds the raw view where the card has one; the fade then draws through it.
        let plugin = crate::render_fx::discover(None).0.into_iter().next().expect("a shipped effect");
        win.set_effect(Some(plugin.compile().unwrap()), None).unwrap();
        crate::render_pixel_tests::assert_same("fade with views", &rendered(&on, &mut win, &fading, None), &r.draw_offscreen(&fading, w, h).unwrap(), w);
        let mut chain = Chain::new(&on.device, FORMAT, plugin.compile().unwrap(), false).unwrap();
        if !render_fx_gpu::view_formats_supported(&on.adapter) {
            chain = chain.without_view_formats(&on.device);
        }
        for (name, ms, same_scene) in [("fx fresh", 0, false), ("fx animation only", 400, true)] {
            let u = uniforms_at(ms, (w, h));
            let fx = FxFrame { uniforms: &u, region: None, same_scene, keep_output: false };
            crate::render_pixel_tests::assert_same(name, &rendered(&on, &mut win, &f, Some(fx)), &r.draw_offscreen_fx(&f, Some((&mut chain, &u)), w, h).unwrap(), w);
        }
        let inner = wgpu_of(&win);
        assert!(inner.chain.as_ref().unwrap().frame_kept(), "the animation-only frame reused the kept picture");
    }

    #[cfg(not(target_os = "macos"))]
    /// Every baseline and agent pixel case drawn through `render` equals the renderer's own draw,
    /// each at its own size (the window resized to it).
    #[test]
    fn render_matches_the_renderer_on_the_pixel_cases() {
        let on = handles();
        let make = || {
            let mut r = Renderer::new(&on.device, &on.queue, FORMAT, crate::render_pixel_tests::FACE, 14.0);
            r.set_view_formats(render_fx_gpu::view_formats_supported(&on.adapter));
            r
        };
        let mut r = make();
        let cases = crate::render_pixel_tests::pixel_cases(&r);
        let mut win = WindowGpu::Wgpu(WgpuWindow::offscreen(&on, make(), FORMAT, (808, 486)));
        let mut n = 0;
        for c in cases.iter().filter(|c| !c.name.starts_with("cjk_flood-")) {
            let (w, h) = c.size;
            win.resize(w, h, 1.0);
            crate::render_pixel_tests::assert_same(&c.name, &rendered(&on, &mut win, &c.frame, None), &r.draw_offscreen(&c.frame, w, h).unwrap(), w);
            n += 1;
        }
        assert!(n > 10, "{n} cases");
    }

    #[cfg(not(target_os = "macos"))]
    /// A capture through the effect leaves the live chain as it was: the next frame with the same
    /// uniforms is still left out, as in a window that never captured, and the pictures agree.
    #[test]
    fn a_capture_leaves_the_live_chain_alone() {
        let on = handles();
        let (w, h) = (320, 120);
        let f = frame(w, h);
        let plugin = crate::render_fx::discover(None).0.into_iter().next().expect("a shipped effect");
        let mut a = WindowGpu::Wgpu(WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (w, h)));
        let mut b = WindowGpu::Wgpu(WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (w, h)));
        let u = uniforms_at(0, (w, h));
        let fx = || FxFrame { uniforms: &u, region: None, same_scene: false, keep_output: false };
        for win in [&mut a, &mut b] {
            win.set_effect(Some(plugin.compile().unwrap()), None).unwrap();
            rendered(&on, win, &f, Some(fx()));
        }
        let shot = a.capture(&frame(200, 80), Some(fx()), 200, 80).unwrap();
        assert_eq!(shot.len(), 200 * 80 * 4);
        assert!(b.skip_if_still(&u, true), "an unchanged effect frame is left out");
        assert!(a.skip_if_still(&u, true), "the capture did not touch the live chain");
        let later = uniforms_at(300, (w, h));
        let next = |u| FxFrame { uniforms: u, region: None, same_scene: true, keep_output: false };
        assert_eq!(rendered(&on, &mut a, &f, Some(next(&later))), rendered(&on, &mut b, &f, Some(next(&later))));
        let kept = |win: &WindowGpu| wgpu_of(win).chain.as_ref().unwrap().kept_made();
        assert_eq!(kept(&a), kept(&b));
    }

    #[cfg(not(target_os = "macos"))]
    /// A window with no drawable reports the request like any other.
    #[test]
    fn a_window_without_a_surface_counts_a_dropped_frame() {
        let on = handles();
        let mut w = WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (40, 20));
        w.offscreen = None;
        let mut win = WindowGpu::Wgpu(w);
        assert_eq!(win.render(&frame(40, 20), None, None).unwrap_err(), RenderError::Skip);
        assert!(win.last_acquire().dropped);
    }

    #[cfg(not(target_os = "macos"))]
    fn wide_caps(headroom: f32) -> DisplayCaps {
        DisplayCaps { wide_format: true, headroom: Some(headroom), wide_gamut: true, sdr_white_nits: None }
    }

    #[cfg(not(target_os = "macos"))]
    const WIDE: SurfaceMode = SurfaceMode::Wide { headroom: 4.0, sdr_scale: 1.0 };

    #[cfg(not(target_os = "macos"))]
    fn assert_within(name: &str, got: &[u8], want: &[u8], tolerance: i32) {
        assert_eq!(got.len(), want.len(), "{name}: size");
        let worst = got.iter().zip(want).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap_or(0);
        assert!(worst <= tolerance, "{name}: a channel is {worst} levels off");
    }

    #[cfg(not(target_os = "macos"))]
    /// Going wide and coming back leaves the configuration as the window opened with it.
    #[test]
    fn sdr_mode_config_is_unchanged() {
        let on = handles();
        let mut w = WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (64, 32));
        let before = format!("{:?}", w.config);
        assert_eq!(w.surface_mode(), SurfaceMode::Sdr);
        w.set_surface_mode(SurfaceMode::Sdr).unwrap();
        assert_eq!(format!("{:?}", w.config), before, "SDR on an SDR window changes nothing");
        w.set_surface_mode(WIDE).unwrap();
        assert_eq!((w.config.format, w.config.color_space), (wgpu::TextureFormat::Rgba16Float, wgpu::SurfaceColorSpace::ExtendedSrgbLinear));
        assert!(w.config.view_formats.is_empty());
        assert_eq!(w.surface_mode(), WIDE);
        w.set_surface_mode(SurfaceMode::Sdr).unwrap();
        assert_eq!(format!("{:?}", w.config), before, "back to the opening configuration");
        assert_eq!(WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (8, 8)).scale_present, crate::platform::IS_WINDOWS, "only Windows scales into SDR white");
    }

    #[cfg(not(target_os = "macos"))]
    /// A wide window's captures and frames hold the same sRGB bytes an SDR window's do.
    #[test]
    fn wide_capture_reads_back_srgb_bytes() {
        let on = handles();
        let (w, h) = (320, 120);
        let f = frame(w, h);
        let mut sdr = WindowGpu::Wgpu(WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (w, h)));
        let mut wide = WindowGpu::Wgpu(WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (w, h)));
        wgpu_mut(&mut wide).set_surface_mode(WIDE).unwrap();
        assert_within("capture", &wide.capture(&f, None, w, h).unwrap(), &sdr.capture(&f, None, w, h).unwrap(), 1);
        assert_within("frame", &rendered(&on, &mut wide, &f, None), &rendered(&on, &mut sdr, &f, None), 1);
    }

    #[cfg(not(target_os = "macos"))]
    /// The display losing HDR puts the window back on its 8-bit format, drops what only a wide
    /// window holds, and the next frame still draws.
    #[test]
    fn wide_mode_falls_back_when_display_loses_hdr() {
        let on = handles();
        let (w, h) = (320, 120);
        let mut inner = WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (w, h));
        inner.scale_present = true;
        inner.caps_override = Some(wide_caps(4.0));
        let mut win = WindowGpu::Wgpu(inner);
        let report = win.reevaluate_hdr(true);
        assert_eq!(report.mode, SurfaceMode::Wide { headroom: 4.0, sdr_scale: 1.0 });
        let f = frame(w, h);
        let mut bar = RedHalf::default();
        win.render(&f, None, Some(&mut bar)).unwrap().kept.unwrap();
        let sheets = |win: &WindowGpu| wgpu_of(win).wide.as_ref().map(|x| (x.present.as_ref().is_some_and(|p| p.scene.is_some()), x.overlay.as_ref().is_some_and(|o| o.sheet.is_some())));
        assert_eq!(sheets(&win), Some((true, true)), "the scene and overlay textures exist while wide");
        // A frame with no overlay drops the overlay's texture but keeps its blend pipeline.
        win.render(&f, None, None).unwrap().kept.unwrap();
        assert_eq!(wgpu_of(&win).wide.as_ref().map(|x| x.overlay.as_ref().map(|o| o.sheet.is_some())), Some(Some(false)));
        win.render(&f, None, Some(&mut bar)).unwrap().kept.unwrap();
        wgpu_mut(&mut win).caps_override = Some(DisplayCaps { wide_format: false, ..wide_caps(4.0) });
        let report = win.reevaluate_hdr(true);
        assert_eq!(report.mode, SurfaceMode::Sdr);
        assert_eq!(report.error, None);
        assert_eq!(wgpu_of(&win).config.format, FORMAT);
        assert_eq!(sheets(&win), None, "the wide textures are gone");
        let lit = rendered(&on, &mut win, &f, None);
        assert!(lit.iter().any(|b| *b != 0), "the frame after the fallback is not black");
    }

    #[cfg(not(target_os = "macos"))]
    /// A see-through wide window fades premultiplied: half the fade, half the alpha.
    #[test]
    fn wide_alpha_surface_fades() {
        let on = handles();
        let (w, h) = (64, 32);
        let mut inner = WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (w, h));
        inner.config.alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
        inner.set_surface_mode(WIDE).unwrap();
        let mut win = WindowGpu::Wgpu(inner);
        let f = Frame { clear: [0.8, 0.4, 0.2, 1.0], fade: 0.5, ..Default::default() };
        win.render(&f, None, None).unwrap().kept.unwrap();
        let px = read_floats(&on, wgpu_of(&win).offscreen_texture());
        let mid = px[(h / 2 * w + w / 2) as usize];
        assert!((mid[3] - 0.5).abs() < 0.01, "alpha {mid:?}");
        assert!((mid[0] - 0.4).abs() < 0.01, "premultiplied red {mid:?}");
    }

    #[cfg(not(target_os = "macos"))]
    /// With the scaling pass (Windows; forced on here so every OS runs it), SDR white 1.0 reaches
    /// the surface as the display's SDR white level.
    #[test]
    fn windows_present_scales_by_sdr_white() {
        let on = handles();
        let (w, h) = (64, 32);
        let mut inner = WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (w, h));
        inner.scale_present = true;
        inner.set_surface_mode(SurfaceMode::Wide { headroom: 4.0, sdr_scale: 3.0 }).unwrap();
        let mut win = WindowGpu::Wgpu(inner);
        let f = Frame { clear: [1.0, 1.0, 1.0, 1.0], ..Default::default() };
        win.render(&f, None, None).unwrap().kept.unwrap();
        let mid = read_floats(&on, wgpu_of(&win).offscreen_texture())[(h / 2 * w + w / 2) as usize];
        assert!((mid[0] - 3.0).abs() < 0.02 && (mid[2] - 3.0).abs() < 0.02, "{mid:?}");
        assert!((mid[3] - 1.0).abs() < 0.01, "alpha is not scaled: {mid:?}");
        // A new SDR white level reaches the next frame without a new surface.
        wgpu_mut(&mut win).set_surface_mode(SurfaceMode::Wide { headroom: 4.0, sdr_scale: 2.0 }).unwrap();
        win.render(&f, None, None).unwrap().kept.unwrap();
        let mid = read_floats(&on, wgpu_of(&win).offscreen_texture())[(h / 2 * w + w / 2) as usize];
        assert!((mid[0] - 2.0).abs() < 0.02, "{mid:?}");
    }

    #[cfg(not(target_os = "macos"))]
    /// An overlay that draws half-covering red in an 8-bit sRGB target.
    #[derive(Default)]
    struct RedHalf {
        pipeline: Option<wgpu::RenderPipeline>,
        format: Option<wgpu::TextureFormat>,
    }

    #[cfg(not(target_os = "macos"))]
    impl WindowOverlay for RedHalf {
        fn prepare(&mut self, device: &wgpu::Device, _queue: &wgpu::Queue, _encoder: &mut wgpu::CommandEncoder, format: wgpu::TextureFormat, _size: (u32, u32)) -> (Option<String>, Vec<wgpu::CommandBuffer>) {
            self.format = Some(format);
            let vertex = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(render_fx_gpu::VERTEX.into()) });
            let fragment = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: None,
                source: wgpu::ShaderSource::Wgsl("@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(0.5, 0.0, 0.0, 0.5); }".into()),
            });
            self.pipeline = Some(device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: None,
                layout: None,
                vertex: wgpu::VertexState { module: &vertex, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState { module: &fragment, entry_point: Some("fs_main"), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })] }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            }));
            (None, Vec::new())
        }

        fn render(&self, pass: &mut wgpu::RenderPass<'static>, _size: (u32, u32)) {
            pass.set_pipeline(self.pipeline.as_ref().unwrap());
            pass.draw(0..3, 0..1);
        }

        fn finish(&mut self) {}
    }

    #[cfg(not(target_os = "macos"))]
    /// The overlay draws in an 8-bit sRGB texture and is blended premultiplied in linear space:
    /// half-covering linear 0.5 red over linear 0.2 gray is 0.5 + 0.2 * 0.5.
    #[test]
    fn wide_overlay_blends_premultiplied_in_linear_space() {
        let on = handles();
        let (w, h) = (64, 32);
        let mut inner = WgpuWindow::offscreen(&on, renderer(&on), FORMAT, (w, h));
        inner.set_surface_mode(WIDE).unwrap();
        let mut win = WindowGpu::Wgpu(inner);
        let f = Frame { clear: [0.2, 0.2, 0.2, 1.0], ..Default::default() };
        let mut bar = RedHalf::default();
        win.render(&f, None, Some(&mut bar)).unwrap().kept.unwrap();
        assert_eq!(bar.format, Some(wgpu::TextureFormat::Rgba8UnormSrgb), "the overlay is asked for an sRGB 8-bit target");
        let mid = read_floats(&on, wgpu_of(&win).offscreen_texture())[(h / 2 * w + w / 2) as usize];
        assert!((mid[0] - 0.6).abs() < 0.015 && (mid[1] - 0.1).abs() < 0.01 && (mid[3] - 1.0).abs() < 0.01, "{mid:?}");
    }

    /// HC-L7: every present tells the window first (`pre_present_notify`), so on Wayland winit
    /// holds the next redraw until the compositor's frame callback. A minimized window then draws
    /// nothing, instead of blocking the main thread in a FIFO present that waits for a callback a
    /// hidden surface never gets.
    #[test]
    fn every_present_is_announced_to_the_window() {
        for (file, src) in [("gpu_window.rs", include_str!("gpu_window.rs")), ("egui_host.rs", include_str!("egui_host.rs"))] {
            let code = &src[..src.find(concat!("#[cfg(", "test)]\n", "pub(crate) mod tests")).or_else(|| src.find(concat!("#[cfg(", "test)]\n", "mod tests"))).unwrap_or(src.len())];
            let mut n = 0;
            for (at, _) in code.match_indices("queue.present(") {
                let before = &code[at.saturating_sub(400)..at];
                assert!(before.contains("pre_present_notify()"), "{file}: a present at byte {at} is not announced");
                n += 1;
            }
            assert!(n >= 1, "{file}: no present found");
        }
    }

    /// The app asks the window object for frames; it never touches a surface or a texture itself.
    #[test]
    fn app_names_no_surface() {
        let src = include_str!("app/mod.rs");
        for banned in ["get_current_texture", "surface.configure", "create_view"] {
            assert!(!src.contains(banned), "src/app/mod.rs still calls {banned}");
        }
    }

    /// HC-W4: `ResizeBuffers` keeps a swapchain's alpha mode, so a DirectComposition surface first
    /// configured opaque and then premultiplied kept ignoring alpha (a see-through window drew over
    /// black). Vendored wgpu-hal makes a new swapchain when the alpha mode changes.
    #[test]
    fn dx12_configure_remakes_the_swapchain_for_a_new_alpha_mode() {
        let src = include_str!("../crates/wgpu-hal/src/dx12/mod.rs");
        let sc = &src[src.find("struct SwapChain {").unwrap()..];
        assert!(sc[..sc.find("\n}\n").unwrap()].contains("alpha_mode: wgt::CompositeAlphaMode"), "the swapchain keeps its alpha mode");
        let configure = &src[src.find("unsafe fn configure(").unwrap()..];
        let configure = &configure[..configure.find("unsafe fn unconfigure(").unwrap()];
        let check = configure.find("sc.alpha_mode != config.composite_alpha_mode").expect("an alpha change is seen");
        assert!(check < configure.find("raw.ResizeBuffers(").unwrap(), "before the swapchain is resized");
        assert!(configure.contains("alpha_mode: config.composite_alpha_mode,"), "a new swapchain records its mode");
    }

    /// Vendored wgpu-hal must propagate WAIT_TIMEOUT from DX12 `SwapChain::wait` as
    /// `SurfaceError::Timeout` so a stalled swapchain never falls through into blocking Present.
    #[test]
    fn dx12_acquire_texture_returns_timeout_on_wait_timeout() {
        let src = include_str!("../crates/wgpu-hal/src/dx12/mod.rs");
        let body = &src[src.find("unsafe fn acquire_texture(").unwrap()..];
        let body = &body[..body.find("GetCurrentBackBufferIndex").unwrap()];
        assert!(body.contains("if !unsafe { sc.wait(timeout) }?"), "acquire_texture must check sc.wait(timeout) bool");
        assert!(body.contains("return Err(crate::SurfaceError::Timeout);"), "acquire_texture must return Timeout on false");
    }

    /// Vendored wgpu-hal must pass DXGI_PRESENT_DO_NOT_WAIT on Fifo/Mailbox, handle
    /// DXGI_ERROR_WAS_STILL_DRAWING as Timeout (not DeviceError::Lost), and reconfigure on the
    /// next acquire_texture so the waitable semaphore never leaks a permit.
    #[test]
    fn dx12_present_uses_do_not_wait_and_handles_was_still_drawing() {
        let src = include_str!("../crates/wgpu-hal/src/dx12/mod.rs");
        let present = &src[src.find("unsafe fn present(").unwrap()..];
        let present = &present[..present.find("unsafe fn get_timestamp_period(").unwrap()];
        assert!(present.contains("wgt::PresentMode::Immediate => (0, Dxgi::DXGI_PRESENT_ALLOW_TEARING)"), "Immediate must not combine DO_NOT_WAIT with ALLOW_TEARING");
        assert!(present.contains("wgt::PresentMode::Mailbox => (0, Dxgi::DXGI_PRESENT_DO_NOT_WAIT)"), "Mailbox must use DXGI_PRESENT_DO_NOT_WAIT");
        assert!(present.contains("wgt::PresentMode::Fifo => (1, Dxgi::DXGI_PRESENT_DO_NOT_WAIT)"), "Fifo must use DXGI_PRESENT_DO_NOT_WAIT");
        assert!(present.contains("Dxgi::DXGI_ERROR_WAS_STILL_DRAWING"), "present must check DXGI_ERROR_WAS_STILL_DRAWING");
        assert!(present.contains("sc.needs_reconfigure = true;"), "present must flag needs_reconfigure on WAS_STILL_DRAWING");
        assert!(present.contains("return Err(crate::SurfaceError::Timeout);"), "present must return Timeout on WAS_STILL_DRAWING");

        let acquire = &src[src.find("unsafe fn acquire_texture(").unwrap()..];
        let acquire = &acquire[..acquire.find("GetCurrentBackBufferIndex").unwrap()];
        let reconf_at = acquire.find("if sc.needs_reconfigure").expect("acquire_texture must check sc.needs_reconfigure");
        let wait_at = acquire.find("sc.wait(timeout)").expect("acquire_texture calls sc.wait");
        assert!(reconf_at < wait_at, "needs_reconfigure must run before sc.wait(timeout)");
        assert!(acquire[reconf_at..wait_at].contains("sc.needs_reconfigure = false;") && acquire[reconf_at..wait_at].contains("return Err(crate::SurfaceError::Outdated);"));
    }

    /// Vendored wgpu-hal must bound wait_for_present_queue_idle so a wedged DWM/present queue
    /// returns DeviceError::Lost instead of hanging the UI thread forever.
    #[test]
    fn dx12_wait_for_present_queue_idle_is_bounded() {
        let src = include_str!("../crates/wgpu-hal/src/dx12/device.rs");
        let body = &src[src.find("unsafe fn wait_for_present_queue_idle(").unwrap()..];
        let body = &body[..body.find("\n    }").unwrap()];
        assert!(body.contains("PRESENT_QUEUE_IDLE_TIMEOUT_MS"), "wait_for_present_queue_idle must define a bounded timeout");
        assert!(!body.contains("INFINITE"), "wait_for_present_queue_idle must never wait INFINITE");
        assert!(body.contains("Foundation::WAIT_OBJECT_0 => Ok(())"));
        assert!(body.contains("Foundation::WAIT_TIMEOUT") && body.contains("Err(crate::DeviceError::Lost)"));
        assert!(body.contains("Foundation::WAIT_ABANDONED | Foundation::WAIT_FAILED"));
    }
}
