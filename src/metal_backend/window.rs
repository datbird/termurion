//! One terminal window on Metal: its layer, its renderer's CPU half and the Metal draw, with the
//! same frame contract as the wgpu window (`gpu_window::WgpuWindow`).

use std::sync::Arc;
use std::time::Instant;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLCommandBuffer, MTLDevice, MTLDrawable, MTLPixelFormat, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage};
use winit::window::Window;

use super::chain::MetalChain;
use super::draw::{raw_format, MetalDraw};
use super::text::TextStart;
use super::surface::{Gamut, InFlight, Next, Surface, FORMAT};
use super::{MetalShared, MAX_TEXTURE_SIDE};
use crate::gpu_shared::GpuShared;
use crate::gpu_window::{Acquire, Drawn, FxFrame, HdrReport, OverlayDraw, RenderError};
use crate::hdr::{self, DisplayCaps, SurfaceMode};
use crate::render::Renderer;
use crate::render_fx::{Compiled, FrameRegion, RegionTerms, Uniforms};
use crate::render_fx_gpu::Shade;
use crate::scene::Frame;

type Texture = Retained<ProtocolObject<dyn MTLTexture>>;

pub struct MetalWindow {
    shared: MetalShared,
    /// None for an offscreen window (tests): it captures but never presents.
    surface: Option<Surface>,
    size: (u32, u32),
    scale: f64,
    renderer: Renderer,
    draw: MetalDraw,
    /// The render plugin chain (`set_effect`); None when no effect runs.
    chain: Option<MetalChain>,
    /// The shaders and terms `chain` was built from, for `capture`'s own chain.
    effect: Option<(Vec<Compiled>, RegionTerms)>,
    /// `capture`'s chain, made on first use, so a capture leaves the live chain's state alone.
    capture_chain: Option<MetalChain>,
    /// The device generation this window's command buffers report a loss for.
    generation: u64,
    /// Set when a Metal failure left the GPU side behind the CPU side: both start over first.
    stale: Option<String>,
    acquire: Acquire,
    timing: bool,
    /// Keeps the view the layer sits in alive as long as the window draws.
    _window: Option<Arc<Window>>,
    /// What the window draws in: `FORMAT`, or `RGBA16Float` while the surface is wide.
    format: MTLPixelFormat,
    /// The surface mode: SDR (an 8-bit sRGB layer) or Wide (an EDR float layer).
    mode: SurfaceMode,
    /// The display's answer a wide surface was refused for: asked for again only when it changes.
    wide_refused: Option<DisplayCaps>,
    /// Made for alpha (`allow_alpha`): only such a window turns see-through.
    alpha: bool,
    /// The layers are not opaque, so the frame's premultiplied alpha reaches the window server.
    see_through: bool,
    /// Makes the next wide surface refused (tests).
    #[cfg(test)]
    refuse_wide: bool,
    /// A test window's display, in place of the screen's.
    #[cfg(test)]
    caps_override: Option<DisplayCaps>,
    /// A test window draws into a texture of its own in place of a drawable.
    #[cfg(test)]
    offscreen: Option<Texture>,
    /// Every configure of the layer (`configure_as`), for a hotkey fade.
    marks: crate::gpu_window::SurfaceMarks,
}

/// A `w` by `h` render target in `format`; `views` lets it be viewed as non-sRGB too.
fn target(device: &ProtocolObject<dyn MTLDevice>, format: MTLPixelFormat, (w, h): (u32, u32), views: bool) -> Result<Texture, String> {
    // SAFETY: a plain 2D descriptor; callers keep the size inside the limit.
    let desc = unsafe { MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(format, w as usize, h as usize, false) };
    let usage = MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead;
    desc.setUsage(if views { usage | MTLTextureUsage::PixelFormatView } else { usage });
    desc.setStorageMode(MTLStorageMode::Private);
    super::new_texture(device, &desc).ok_or_else(|| format!("no Metal texture of {w} x {h}"))
}

/// Where a frame goes once drawn.
enum Present {
    Drawable(Retained<ProtocolObject<dyn objc2_quartz_core::CAMetalDrawable>>, InFlight),
    /// The layer's surface with this index (`Surface::next_contents`).
    Contents(usize),
    /// A test window's own texture: nowhere.
    #[cfg_attr(not(test), allow(dead_code))]
    Offscreen,
}

/// Why a frame did not draw: the CPU prepare (nothing reached the GPU side; the next frame takes
/// it up) or the Metal side (the two are apart until `MetalWindow::in_step`).
enum Failed {
    Prepare(String),
    Metal(String),
}

/// Restarts `renderer`'s atlas, rows, spare lists and buffer shadows, and makes a draw whose
/// textures and buffers start at their sizes.
fn fresh_draw(device: &ProtocolObject<dyn MTLDevice>, format: MTLPixelFormat, renderer: &mut Renderer) -> Result<MetalDraw, String> {
    renderer.restart_for_backend(MAX_TEXTURE_SIDE);
    let (atlas, rows) = renderer.glyph_state();
    MetalDraw::new(device, format, &TextStart::of(atlas, rows))
}

impl MetalWindow {
    /// A window's layer on `shared`, configured at the window's size and scale, and a renderer.
    pub fn open(window: Arc<Window>, shared: &MetalShared, font: &str, px: f32) -> Result<crate::gpu_window::WindowGpu, String> {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let view = match window.window_handle().map_err(|e| e.to_string())?.as_raw() {
            RawWindowHandle::AppKit(h) => h.ns_view,
            _ => return Err("not an AppKit window".to_string()),
        };
        let surface = Surface::attach_terminal(view)?;
        let size = window.inner_size();
        let w = MetalWindow::new(shared, Some(surface), (size.width.max(1), size.height.max(1)), window.scale_factor(), Renderer::cpu_only(font, px), Some(window))?;
        w.configure();
        Ok(crate::gpu_window::WindowGpu::Metal(w))
    }

    fn new(shared: &MetalShared, surface: Option<Surface>, size: (u32, u32), scale: f64, mut renderer: Renderer, window: Option<Arc<Window>>) -> Result<MetalWindow, String> {
        let draw = fresh_draw(&shared.device, FORMAT, &mut renderer)?;
        Ok(MetalWindow {
            shared: shared.clone(),
            surface,
            size,
            scale,
            renderer,
            draw,
            chain: None,
            effect: None,
            capture_chain: None,
            generation: crate::gpu_pick::current_generation(),
            stale: None,
            acquire: Acquire::default(),
            timing: false,
            _window: window,
            format: FORMAT,
            mode: SurfaceMode::Sdr,
            wide_refused: None,
            alpha: false,
            see_through: false,
            #[cfg(test)]
            refuse_wide: false,
            #[cfg(test)]
            caps_override: None,
            #[cfg(test)]
            offscreen: None,
            marks: crate::gpu_window::SurfaceMarks::default(),
        })
    }

    /// A window with no layer, `w` by `h`, for tests: `render` draws into a texture of its own.
    #[cfg(test)]
    pub fn offscreen(shared: &MetalShared, renderer: Renderer, size: (u32, u32)) -> MetalWindow {
        let mut w = MetalWindow::new(shared, None, size, 1.0, renderer, None).expect("the Metal pipelines");
        w.offscreen = Some(target(&shared.device, FORMAT, size, true).expect("a texture"));
        w
    }

    /// A window over a layer in no window (tests): the layer is configured as a window's is.
    #[cfg(test)]
    pub fn on_detached_layer(shared: &MetalShared, renderer: Renderer, size: (u32, u32), scale: f64) -> MetalWindow {
        let w = MetalWindow::new(shared, Some(Surface::detached()), size, scale, renderer, None).expect("the Metal pipelines");
        w.configure();
        w
    }

    /// A window over a test layer that shows its own surfaces, ticked by hand (`surface()`).
    #[cfg(test)]
    pub fn on_contents_layer(shared: &MetalShared, renderer: Renderer, size: (u32, u32)) -> MetalWindow {
        let w = MetalWindow::new(shared, Some(Surface::contents_for_tests()), size, 1.0, renderer, None).expect("the Metal pipelines");
        w.configure();
        w
    }

    /// The window's surface (tests).
    #[cfg(test)]
    pub(super) fn surface(&self) -> &Surface {
        self.surface.as_ref().expect("a layer")
    }

    /// Gives the test window a display of its own (tests).
    #[cfg(test)]
    pub fn set_caps(&mut self, caps: DisplayCaps) {
        self.caps_override = Some(caps);
    }

    /// Whether a wide surface is refused from now on (tests).
    #[cfg(test)]
    pub fn refuse_wide(&mut self, refuse: bool) {
        self.refuse_wide = refuse;
    }

    /// What the window's pipelines draw in (tests).
    #[cfg(test)]
    pub fn format(&self) -> MTLPixelFormat {
        self.format
    }

    /// The layer (tests).
    #[cfg(test)]
    pub fn layer(&self) -> &objc2_quartz_core::CAMetalLayer {
        &self.surface.as_ref().expect("a layer").layer
    }

    /// The test window's texture, as the last `render` left it.
    #[cfg(test)]
    pub fn offscreen_texture(&self) -> &ProtocolObject<dyn MTLTexture> {
        self.offscreen.as_ref().expect("an offscreen window")
    }

    /// The screen size the last frame's quads and images were drawn with (tests).
    #[cfg(test)]
    pub fn last_uniform(&self) -> [f32; 4] {
        self.draw.last_uniform
    }

    /// Staging chunks the window's draw made so far (tests).
    #[cfg(test)]
    pub fn staging_made(&self) -> u64 {
        self.draw.staging_made()
    }

    /// Text buffers and atlas textures the window's draw made so far (tests).
    #[cfg(test)]
    pub fn text_objects_made(&self) -> u64 {
        self.draw.text.made
    }

    /// The device generation the window reports a loss for (tests).
    #[cfg(test)]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn configure(&self) {
        self.configure_as(false);
    }

    /// The one place this window's layer is configured: the marks follow every configure (`made`:
    /// set up again after a loss or on a new device).
    fn configure_as(&self, made: bool) {
        if let Some(s) = &self.surface {
            s.configure_as(&self.shared.device, self.size, self.scale, self.format, false);
        }
        self.marks.note(self.size, made);
    }

    /// Where the layer stands (`gpu_window::SurfaceGen`).
    pub fn marks(&self) -> crate::gpu_window::SurfaceGen {
        self.marks.now()
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Lets this window turn see-through (`set_transparent`); it stays opaque until then.
    pub fn allow_alpha(&mut self) {
        self.alpha = true;
    }

    pub fn has_alpha(&self) -> bool {
        self.alpha
    }

    pub fn keeps_alpha(&self) -> bool {
        self.see_through
    }

    /// Clears or sets the layers' opaque flag of a window made for alpha. True when it changed.
    pub fn set_transparent(&mut self, on: bool) -> bool {
        if !self.alpha || self.see_through == on {
            return false;
        }
        self.see_through = on;
        if let Some(s) = &self.surface {
            s.set_opaque(!on);
        }
        true
    }

    pub fn resize(&mut self, w: u32, h: u32, scale: f64) {
        self.size = (w, h);
        self.scale = scale;
        self.configure();
    }

    pub fn render(&mut self, frame: &Frame, fx: Option<FxFrame<'_>>, _overlay: Option<OverlayDraw<'_>>) -> Result<Drawn, RenderError> {
        // Each frame's command buffer, encoders and drawable go with the frame, not with AppKit's
        // event pool (or a test thread's, which never drains).
        objc2::rc::autoreleasepool(|_| self.render_frame(frame, fx))
    }

    fn render_frame(&mut self, frame: &Frame, fx: Option<FxFrame<'_>>) -> Result<Drawn, RenderError> {
        // The last frame's staging use is complete: its spares are let go here.
        self.draw.staging_frame();
        // A text reset that fails is a Metal failure like any other: recovery, not a banner.
        self.in_step().map_err(|e| self.metal_failed(e))?;
        // An effect frame with no chain draws as a plain one, as on a wgpu window; the in-window
        // menu bar is Linux only.
        let fx = fx.filter(|_| self.chain.is_some());
        let wait_start = Instant::now();
        let Some(surface) = self.surface.as_ref() else {
            #[cfg(test)]
            if let Some(old) = self.offscreen.clone() {
                // Made again when the size changed.
                let same = (old.width() as u32, old.height() as u32) == self.size && old.pixelFormat() == self.format;
                let t = if same { old } else { target(&self.shared.device, self.format, self.size, true).map_err(|e| self.metal_failed(e))? };
                self.offscreen = Some(t.clone());
                self.acquire = Acquire { wait: wait_start.elapsed(), dropped: false };
                return self.draw_into(Present::Offscreen, &t, frame, fx);
            }
            self.acquire = Acquire { wait: wait_start.elapsed(), dropped: true };
            return Err(RenderError::Skip);
        };
        let gamut = Gamut::of(frame.hdr.output_p3);
        let next = if surface.shows_contents() {
            surface.next_contents(&self.shared.device, self.size, gamut)
        } else {
            // A float layer follows the primaries the frame is drawn in; an 8-bit one is tagged.
            if self.mode == SurfaceMode::Sdr { surface.tag_drawables(gamut) } else { surface.follow_gamut(gamut) }
            Ok(surface.next())
        };
        // A surface that cannot be made is an allocation failure like any other in the frame.
        let next = next.map_err(|e| self.metal_failed(e))?;
        self.acquire = Acquire { wait: wait_start.elapsed(), dropped: !matches!(next, Next::Drawable(..) | Next::Contents(..)) };
        match next {
            Next::Drawable(drawable, texture, held) => self.draw_into(Present::Drawable(drawable, held), &texture, frame, fx),
            Next::Contents(i, texture) => self.draw_into(Present::Contents(i), &texture, frame, fx),
            Next::Occluded | Next::Timeout => Err(RenderError::Skip),
        }
    }

    /// Draws `frame` into `texture` and presents it as `present` says.
    fn draw_into(&mut self, present: Present, texture: &ProtocolObject<dyn MTLTexture>, frame: &Frame, fx: Option<FxFrame<'_>>) -> Result<Drawn, RenderError> {
        let cb = match self.shared.command_buffer(self.generation) {
            Ok(cb) => cb,
            Err(e) => {
                if let (Present::Contents(i), Some(s)) = (&present, &self.surface) {
                    s.give_back(*i);
                }
                return Err(RenderError::Refused(e));
            }
        };
        let draw_start = self.timing.then(Instant::now);
        let kept = match fx {
            Some(fx) => self.encode_fx(&cb, frame, fx, texture),
            // A drawable has no non-sRGB view: the fade runs on its own view, as on a wgpu surface
            // without view formats.
            None => self.encode(&cb, frame, texture, None),
        };
        let kept = match kept {
            Ok(()) => Ok(()),
            Err(Failed::Prepare(e)) => Err(e),
            Err(Failed::Metal(_)) => {
                self.show(&present, &cb, false);
                cb.commit();
                // Reported as a lost device: the app's recovery rebuilds the window, with its
                // tries and backoff, and shows the restart banner once they run out.
                return Err(RenderError::Skip);
            }
        };
        let draw = draw_start.map(|t| t.elapsed());
        let present_start = self.timing.then(Instant::now);
        // A frame that failed before it drew (no buffer, a refused prepare) is not shown: the
        // window keeps its last picture. It is still committed, so its staging chunk comes back.
        self.show(&present, &cb, kept.is_ok());
        cb.commit();
        #[cfg(test)]
        if matches!(present, Present::Offscreen) {
            cb.waitUntilCompleted();
        }
        Ok(Drawn { bar: None, kept, draw, present: present_start.map(|t| t.elapsed()) })
    }

    /// Puts the frame in `cb` on screen once it completes; `drawn`: false for a frame that failed,
    /// which only gives its surface back.
    fn show(&self, present: &Present, cb: &ProtocolObject<dyn MTLCommandBuffer>, drawn: bool) {
        match present {
            Present::Drawable(d, held) if drawn => {
                cb.presentDrawable(ProtocolObject::<dyn MTLDrawable>::from_ref(&**d));
                // Counted until the frame is done; a frame that failed lets it go with `present`.
                held.until_done(cb);
            }
            Present::Contents(i) => {
                if let Some(s) = &self.surface {
                    if drawn {
                        s.show(*i, cb);
                    } else {
                        s.give_back(*i);
                    }
                }
            }
            _ => {}
        }
    }

    /// The CPU half prepares the frame and the Metal draw encodes it. A Metal failure leaves the
    /// GPU side without changes the CPU side counts as sent (a grown atlas, a row slot), so the
    /// window is marked to start both over (`in_step`) before it draws again.
    fn encode(&mut self, cb: &ProtocolObject<dyn MTLCommandBuffer>, frame: &Frame, view: &ProtocolObject<dyn MTLTexture>, raw: Option<&ProtocolObject<dyn MTLTexture>>) -> Result<(), Failed> {
        let (w, h) = (view.width() as u32, view.height() as u32);
        let (list, up) = self.renderer.prepare(frame, w, h).map_err(Failed::Prepare)?;
        let drawn = self.draw.run(&self.shared.device, cb, &list, &up, view, raw);
        self.renderer.recycle(list, up);
        drawn.map_err(|e| {
            self.metal_failed(e);
            Failed::Metal(self.stale.clone().unwrap_or_default())
        })
    }

    /// `Renderer::draw_fx_for` on Metal: the frame into the chain's frame texture unless the kept
    /// picture is this frame's, then the passes into `out`. A Metal failure in the chain is a
    /// Metal failure of the frame.
    fn encode_fx(&mut self, cb: &ProtocolObject<dyn MTLCommandBuffer>, frame: &Frame, fx: FxFrame<'_>, out: &ProtocolObject<dyn MTLTexture>) -> Result<(), Failed> {
        let mut chain = self.chain.take().expect("only called with a chain");
        let drawn = self.encode_chain(cb, &mut chain, frame, fx.uniforms, fx.same_scene, fx.region, Some(fx.keep_output), out);
        self.chain = Some(chain);
        drawn
    }

    /// Runs `chain` over `frame` into `out`. `keep` is the app's word on whether a next frame may
    /// shade only a region (None: a screenshot, which never tells the chain). A screenshot's own
    /// chain failing is only an error: its textures are the screenshot's, and a scene it drew is
    /// committed with the text changes.
    #[allow(clippy::too_many_arguments)]
    fn encode_chain(&mut self, cb: &ProtocolObject<dyn MTLCommandBuffer>, chain: &mut MetalChain, frame: &Frame, uniforms: &Uniforms, same_scene: bool, region: Option<&FrameRegion>, keep: Option<bool>, out: &ProtocolObject<dyn MTLTexture>) -> Result<(), Failed> {
        if let Some(k) = keep {
            chain.keep_output(k);
        }
        let size = (out.width() as u32, out.height() as u32);
        let live = keep.is_some();
        let failed = |w: &mut MetalWindow, chain: &mut MetalChain, e: String| {
            chain.forget();
            if !live {
                return Failed::Prepare(e);
            }
            w.metal_failed(e);
            Failed::Metal(w.stale.clone().unwrap_or_default())
        };
        let (view, raw) = match chain.frame_views(&self.shared.device, size) {
            Ok(v) => v,
            Err(e) => return Err(failed(self, chain, e)),
        };
        let animation_only = same_scene && chain.frame_kept();
        if !animation_only {
            // Not the window's picture until the draw succeeds.
            chain.set_frame_drawn(false);
            self.encode(cb, frame, &view, Some(&raw))?;
            chain.set_frame_drawn(true);
        }
        let rects = region.and_then(|r| if animation_only { r.with_last.as_deref().map(Shade::Kept) } else { r.own.as_deref().map(Shade::Fresh) });
        match chain.run(&self.shared.device, cb, &mut self.draw, uniforms, out, rects.unwrap_or(Shade::Full)) {
            Ok(()) => Ok(()),
            Err(e) => Err(failed(self, chain, e)),
        }
    }

    /// A Metal allocation failed: the window starts its text over before it draws again, and the
    /// failure goes to the app as a lost device (`gpu_pick::report_lost`), so recovery remakes
    /// the device a limited number of times and then shows the restart banner. The frame itself
    /// is skipped, so nothing redraws in a loop meanwhile.
    fn metal_failed(&mut self, why: String) -> RenderError {
        let why = format!("Metal: {why}");
        crate::gpu_pick::report_lost(self.generation, why.clone());
        self.stale = Some(why);
        RenderError::Skip
    }

    /// Starts the text over on both sides when a Metal failure left them apart: the CPU atlas,
    /// rows, spare lists and buffer shadows, and a new draw sized from them.
    fn in_step(&mut self) -> Result<(), String> {
        if self.stale.is_none() {
            return Ok(());
        }
        // The chains' pictures and uniform buffers may be a failed frame's.
        for c in self.chain.iter_mut().chain(self.capture_chain.iter_mut()) {
            c.forget();
        }
        self.draw = fresh_draw(&self.shared.device, self.format, &mut self.renderer)?;
        self.stale = None;
        Ok(())
    }

    /// Why the window must start over before its next frame, if it must (tests).
    #[cfg(test)]
    pub fn stale(&self) -> Option<&str> {
        self.stale.as_deref()
    }

    /// Starts the atlas over in `mode`, on both sides (tests).
    #[cfg(test)]
    pub fn set_color_mode(&mut self, mode: glyphon::ColorMode) {
        self.renderer.set_color_mode(mode);
        self.draw = fresh_draw(&self.shared.device, self.format, &mut self.renderer).expect("the Metal draw");
    }

    /// Draws `frame` into an offscreen texture of `w` by `h` and reads it back as RGBA.
    pub fn capture(&mut self, frame: &Frame, fx: Option<FxFrame<'_>>, w: u32, h: u32) -> Result<Vec<u8>, String> {
        let fx = fx.filter(|_| self.chain.is_some()).map(|f| f.uniforms);
        objc2::rc::autoreleasepool(|_| self.capture_frame(frame, fx, w, h))
    }

    fn capture_frame(&mut self, frame: &Frame, fx: Option<&Uniforms>, w: u32, h: u32) -> Result<Vec<u8>, String> {
        self.in_step()?;
        let max = MAX_TEXTURE_SIDE;
        if w == 0 || h == 0 || w > max || h > max {
            return Err(format!("an image of {w} x {h} pixels is larger than the graphics card allows ({max})"));
        }
        // With a second view, as the wgpu backend's screenshot texture has where the card allows.
        // Nothing has changed yet: a screenshot too big for the memory left is only an error, not
        // a lost device.
        let tex = target(&self.shared.device, self.format, (w, h), true)?;
        let cb = self.shared.command_buffer(self.generation)?;
        let drawn = match fx {
            Some(u) => self.capture_fx(&cb, frame, u, &tex),
            None => {
                let raw = tex.newTextureViewWithPixelFormat(raw_format(self.format)).ok_or("no Metal texture view")?;
                self.encode(&cb, frame, &tex, Some(&raw))
            }
        };
        cb.commit();
        drawn.map_err(|(Failed::Prepare(e) | Failed::Metal(e))| e)?;
        super::readback::read_rgba(&self.shared.queue, &tex, w, h)
    }

    /// The screenshot through the effects, on its own chain (`Renderer::draw_offscreen_fx`).
    fn capture_fx(&mut self, cb: &ProtocolObject<dyn MTLCommandBuffer>, frame: &Frame, u: &Uniforms, tex: &ProtocolObject<dyn MTLTexture>) -> Result<(), Failed> {
        let mut chain = match self.capture_chain.take() {
            Some(c) => c,
            None => {
                let (shaders, terms) = self.effect.clone().expect("kept with the chain");
                self.make_chain(shaders, terms).map_err(Failed::Prepare)?
            }
        };
        chain.unstage();
        let drawn = self.encode_chain(cb, &mut chain, frame, u, false, None, None, tex);
        // The screenshot's picture now fills the frame texture, not the window's.
        chain.set_frame_drawn(false);
        self.capture_chain = Some(chain);
        drawn
    }

    /// A chain as the window runs it: opaque, on the window's device.
    fn make_chain(&self, shaders: Vec<Compiled>, terms: RegionTerms) -> Result<MetalChain, String> {
        let mut c = MetalChain::new(&self.shared.device, self.format, shaders, self.see_through)?;
        c.set_region_terms(terms);
        Ok(c)
    }

    /// Builds the effect chain from `compiled` (None: no effect), or says why Metal refused it.
    pub fn set_effect(&mut self, compiled: Option<Vec<Compiled>>, terms: RegionTerms) -> Result<(), String> {
        self.chain = None;
        self.effect = None;
        self.capture_chain = None;
        let Some(shaders) = compiled.filter(|s| !s.is_empty()) else { return Ok(()) };
        self.chain = Some(self.make_chain(shaders.clone(), terms.clone())?);
        self.effect = Some((shaders, terms));
        Ok(())
    }

    /// `Chain::skip_if_still` on the window's chain; false with none.
    pub fn skip_if_still(&mut self, u: &Uniforms, eligible: bool) -> bool {
        let size = self.size;
        self.chain.as_mut().is_some_and(|c| c.skip_if_still(u, size, eligible))
    }

    /// The window's chain (tests).
    #[cfg(test)]
    pub(crate) fn chain(&self) -> Option<&MetalChain> {
        self.chain.as_ref()
    }

    /// Moves the window onto a new Metal device after a loss: new pipelines, buffers and atlas
    /// textures, the layer set to the new device, the glyph atlas, rows and spare lists started
    /// over with them. On an error the window starts over again at its next frame.
    pub fn rebuild(&mut self, shared: &GpuShared, _alpha: Option<&GpuShared>) -> Result<(), String> {
        let GpuShared::Metal(m) = shared;
        self.shared = m.clone();
        self.generation = crate::gpu_pick::current_generation();
        // As on wgpu: the effects are built again by the app (`fx_sync`) for the new device.
        self.chain = None;
        self.effect = None;
        self.capture_chain = None;
        self.configure_as(true);
        self.stale = Some("a new Metal device".to_string());
        self.in_step()
    }

    /// The layer outlives a lost drawable: it is only set up again, and text a Metal failure left
    /// apart starts over.
    pub fn remake_surface(&mut self) -> Result<(), String> {
        self.configure_as(true);
        self.in_step()
    }

    /// What the display behind the window can do now. Asked on events (a move, a focus, a screen
    /// or profile change), never per frame.
    pub fn display_caps(&self) -> DisplayCaps {
        #[cfg(test)]
        if let Some(c) = self.caps_override {
            return c;
        }
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Some(window) = &self._window else { return DisplayCaps::default() };
        let Ok(RawWindowHandle::AppKit(h)) = window.window_handle().map(|h| h.as_raw()) else { return DisplayCaps::default() };
        // SAFETY: winit's AppKit handle is a live NSView, alive as long as its window.
        let view: &objc2::runtime::NSObject = unsafe { h.ns_view.cast().as_ref() };
        let ns_window: Option<Retained<objc2_app_kit::NSWindow>> = unsafe { objc2::msg_send![view, window] };
        ns_window.map_or_else(DisplayCaps::default, |w| crate::platform::macos::screens::screen_caps(&w))
    }

    /// The mode the surface is in now.
    pub fn surface_mode(&self) -> SurfaceMode {
        self.mode
    }

    /// Reads what the display can do and moves the surface to the mode `wants_hdr` asks for.
    pub fn reevaluate(&mut self, wants_hdr: bool) -> HdrReport {
        let caps = self.display_caps();
        let mut want = hdr::pick_mode(wants_hdr, caps);
        // A surface Metal refused is not asked for again until the display says something else.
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

    /// Configures the surface for `mode`. SDR keeps the window's own surfaces on a plain layer
    /// (`BGRA8Unorm_sRGB`). Wide swaps that layer for a `CAMetalLayer` that asks for EDR content,
    /// `RGBA16Float` in the extended linear space of the screen's gamut; the pipelines and the
    /// effect chain are made again for the format. When Metal refuses it the window is SDR again
    /// and the reason comes back.
    pub fn set_surface_mode(&mut self, mode: SurfaceMode) -> Result<(), String> {
        match (mode, self.mode) {
            (SurfaceMode::Sdr, SurfaceMode::Sdr) => Ok(()),
            (SurfaceMode::Sdr, _) => {
                self.leave_wide();
                Ok(())
            }
            (SurfaceMode::Wide { .. }, SurfaceMode::Wide { .. }) => {
                // The headroom changed, or the screen's gamut did: only the layer's space follows.
                self.mode = mode;
                if let Some(s) = &self.surface {
                    s.follow_gamut(Gamut::of(self.display_caps().wide_gamut));
                }
                Ok(())
            }
            (SurfaceMode::Wide { .. }, SurfaceMode::Sdr) => self.enter_wide(mode).inspect_err(|_| self.leave_wide()),
        }
    }

    fn enter_wide(&mut self, mode: SurfaceMode) -> Result<(), String> {
        #[cfg(test)]
        if self.refuse_wide {
            return Err("a refused wide surface".to_string());
        }
        let gamut = Gamut::of(self.display_caps().wide_gamut);
        // A layer that cannot be swapped changes nothing.
        if let Some(s) = self.surface.as_mut() {
            s.enter_edr(gamut)?;
        }
        self.restyle(MTLPixelFormat::RGBA16Float)?;
        self.mode = mode;
        self.configure();
        Ok(())
    }

    /// The way back to the opening configuration. A no-op when the window is SDR.
    fn leave_wide(&mut self) {
        if let Some(Err(e)) = self.surface.as_mut().map(Surface::leave_edr) {
            // Still on the drawable path with no layer to go back to: the window's surface is
            // made again by the app's recovery.
            crate::host_base::log(&format!("renderer: leaving the wide surface: {e}"));
            self.metal_failed(e);
        }
        self.mode = SurfaceMode::Sdr;
        if let Err(e) = self.restyle(FORMAT) {
            // The pipelines are the wide ones still: the window starts them over before its next frame.
            self.format = FORMAT;
            self.chain = None;
            self.effect = None;
            self.capture_chain = None;
            self.stale = Some(e.clone());
            crate::host_base::log(&format!("renderer: the effects were dropped leaving the wide surface: {e}"));
        }
        self.configure();
    }

    /// Makes the window's draw and effect chain again for `format`, text starting over on both
    /// sides. Nothing changes when the new pipelines cannot be made.
    fn restyle(&mut self, format: MTLPixelFormat) -> Result<(), String> {
        let old = std::mem::replace(&mut self.format, format);
        let chain = match self.effect.clone() {
            Some((shaders, terms)) => match self.make_chain(shaders, terms) {
                Ok(c) => Some(c),
                Err(e) => {
                    self.format = old;
                    return Err(e);
                }
            },
            None => None,
        };
        match fresh_draw(&self.shared.device, format, &mut self.renderer) {
            Ok(draw) => {
                self.draw = draw;
                self.chain = chain;
                self.capture_chain = None;
                self.stale = None;
                Ok(())
            }
            Err(e) => {
                // The atlas and rows started over without a draw to match: both start over again.
                self.format = old;
                self.stale = Some(e.clone());
                Err(e)
            }
        }
    }

    /// Effect frames `gap` apart follow the display (None inside: its rate); None stops that.
    pub fn follow_display(&self, gap: Option<Option<std::time::Duration>>) {
        if let Some(s) = &self.surface {
            s.follow_display(gap);
        }
    }

    /// `Surface::display_period`.
    pub fn display_period(&self) -> Option<std::time::Duration> {
        self.surface.as_ref()?.display_period()
    }

    /// `Surface::take_display_tick`.
    pub fn take_display_tick(&self) -> crate::gpu_window::DisplayTick {
        self.surface.as_ref().map(Surface::take_display_tick).unwrap_or_default()
    }

    pub fn set_timing(&mut self, on: bool) {
        self.timing = on;
    }

    pub fn last_acquire(&self) -> Acquire {
        self.acquire
    }

    pub fn shared(&self) -> GpuShared {
        GpuShared::Metal(self.shared.clone())
    }

    pub fn facts(&self) -> crate::gpu_pick::Facts {
        self.shared.facts()
    }

    pub fn renderer(&self) -> &Renderer {
        &self.renderer
    }

    pub fn renderer_mut(&mut self) -> &mut Renderer {
        &mut self.renderer
    }
}
