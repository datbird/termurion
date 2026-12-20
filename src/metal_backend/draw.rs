//! Runs a `DrawList` on Metal in the wgpu backend's order (`render_wgpu::WgpuDraw::run`): the
//! buffer writes and atlas changes first, then one pass with the backdrop, the quads under the
//! pictures, the pictures, the popup boxes, the text and the strokes and overlay, then the fade
//! pass.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::Message;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBuffer, MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLCullMode, MTLDevice, MTLLoadAction, MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineState, MTLResourceOptions, MTLStoreAction,
    MTLTexture, MTLTriangleFillMode, MTLWinding,
};

use super::images::ImagePipeline;
use super::quads::{QuadPipeline, ScreenSlots};
use super::shaders;
use super::text::{Made, MetalText, TextStart};
use crate::draw_list::{BufferWrite, DrawList, ImageDraw, QuadBuf, Shadow, Uploads, IMAGE_STRIDE, QUAD_STRIDE};

/// The format a pass writes when it scales stored values: the target's without the sRGB suffix.
pub fn raw_format(format: MTLPixelFormat) -> MTLPixelFormat {
    match format {
        MTLPixelFormat::BGRA8Unorm_sRGB => MTLPixelFormat::BGRA8Unorm,
        MTLPixelFormat::RGBA8Unorm_sRGB => MTLPixelFormat::RGBA8Unorm,
        other => other,
    }
}

pub(super) type Buffer = Retained<ProtocolObject<dyn MTLBuffer>>;

/// The GPU half on Metal: pipelines, the persistent vertex buffers and the text state.
pub(crate) struct MetalDraw {
    quads: QuadPipeline,
    pub(super) images: ImagePipeline,
    pub(super) text: MetalText,
    bufs: [Buffer; 8],
    /// The quad and image shaders' screen size the last frame drew with (tests).
    pub(super) last_uniform: [f32; 4],
    staging: Staging,
}

/// The smallest staging chunk (wgpu's upload belt uses chunks of this size too).
const CHUNK_MIN: usize = 256 << 10;

/// Shared staging chunks the buffer writes go through. A chunk belongs to one command buffer
/// until it completes (its handler frees it), so the CPU never writes one the GPU still reads,
/// and steady frames reuse chunks instead of making buffers. Spares follow how many chunks of
/// each size recent frames held at once (glyphon patch 10), so a steady load of any size and
/// shape keeps its chunks.
#[derive(Default)]
pub(super) struct Staging {
    chunks: Vec<(Buffer, Arc<AtomicBool>)>,
    pub(super) made: u64,
    marks: glyphon::PoolMarks,
}

impl Staging {
    /// Ends a frame: notes what it held and lets go of the spares recent frames did not need.
    pub(super) fn frame(&mut self) {
        let free = |f: &AtomicBool| f.load(Ordering::Acquire);
        let mut owned = [0; glyphon::CLASSES];
        for (b, _) in &self.chunks {
            owned[glyphon::class_of(b.length())] += 1;
        }
        self.marks.end_frame(&mut owned, &mut self.chunks, |(b, f)| free(f).then(|| b.length()));
    }

    /// A free chunk of at least `len` bytes, now held by `cb`.
    pub(super) fn take(&mut self, device: &ProtocolObject<dyn MTLDevice>, cb: &ProtocolObject<dyn MTLCommandBuffer>, len: usize) -> Result<Buffer, String> {
        let free = |f: &AtomicBool| f.load(Ordering::Acquire);
        // A free chunk of this take's own size (a power of two), so each size keeps its count and
        // a small take never holds a big chunk.
        let size = len.next_power_of_two().max(CHUNK_MIN);
        let fit = self.chunks.iter().position(|(b, f)| free(f) && b.length() == size);
        let i = match fit {
            Some(i) => i,
            None => {
                let buf = super::new_buffer(device, size, MTLResourceOptions::StorageModeShared).ok_or("no Metal staging buffer")?;
                self.made += 1;
                self.chunks.push((buf, Arc::new(AtomicBool::new(true))));
                self.chunks.len() - 1
            }
        };
        self.chunks[i].1.store(false, Ordering::Release);
        let mut now = [0; glyphon::CLASSES];
        for (b, _) in self.chunks.iter().filter(|(_, f)| !free(f)) {
            now[glyphon::class_of(b.length())] += 1;
        }
        self.marks.in_use(&now);
        let (buf, flag) = &self.chunks[i];
        let flag = flag.clone();
        let handler = block2::RcBlock::new(move |_cb: std::ptr::NonNull<ProtocolObject<dyn MTLCommandBuffer>>| flag.store(true, Ordering::Release));
        // SAFETY: Metal copies the block and calls it once the command buffer is done.
        unsafe { cb.addCompletedHandler(block2::RcBlock::as_ptr(&handler)) };
        Ok(buf.clone())
    }

    /// Chunks a command buffer still holds (tests).
    #[cfg(test)]
    pub(super) fn busy(&self) -> usize {
        self.chunks.iter().filter(|(_, f)| !f.load(Ordering::Acquire)).count()
    }

    /// Bytes of every chunk kept (tests).
    #[cfg(test)]
    pub(super) fn held(&self) -> usize {
        self.chunks.iter().map(|(b, _)| b.length()).sum()
    }
}

fn private_buffer(device: &ProtocolObject<dyn MTLDevice>, size: u64) -> Result<Buffer, String> {
    super::new_buffer(device, size as usize, MTLResourceOptions::StorageModePrivate).ok_or_else(|| format!("no Metal buffer of {size} bytes"))
}

impl MetalDraw {
    /// The draw for a renderer whose glyph atlas and rows are as `text` says (new ones).
    pub(super) fn new(device: &ProtocolObject<dyn MTLDevice>, format: MTLPixelFormat, text: &TextStart) -> Result<MetalDraw, String> {
        let buf = || private_buffer(device, Shadow::START);
        Ok(MetalDraw {
            quads: QuadPipeline::new(device, format)?,
            images: ImagePipeline::new(device, format)?,
            text: MetalText::new(device, format, text)?,
            bufs: [buf()?, buf()?, buf()?, buf()?, buf()?, buf()?, buf()?, buf()?],
            last_uniform: [0.0; 4],
            staging: Staging::default(),
        })
    }

    /// Encodes `list` into `cb`, drawing into `view`; `raw` is a non-sRGB view of the same target
    /// for the fade pass.
    pub fn run(&mut self, device: &ProtocolObject<dyn MTLDevice>, cb: &ProtocolObject<dyn MTLCommandBuffer>, list: &DrawList, up: &Uploads, view: &ProtocolObject<dyn MTLTexture>, raw: Option<&ProtocolObject<dyn MTLTexture>>) -> Result<(), String> {
        self.write_buffers(device, cb, list, up)?;
        self.images.prepare(device, list.backdrop.iter().chain(&list.picture_below).chain(&list.picture).chain(&list.picture_over))?;
        self.last_uniform = list.quad_uniform;
        self.text.set_hdr(list.hdr.headroom, list.hdr.output_p3);

        let pass = MTLRenderPassDescriptor::new();
        // SAFETY: index 0 is the one color attachment.
        let at = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        at.setTexture(Some(view));
        let [r, g, b, a] = list.clear;
        // The clear is linear sRGB like every color; a Display P3 target takes it in P3.
        let [r, g, b] = if list.hdr.output_p3 { crate::hdr::srgb_to_p3([r, g, b]) } else { [r, g, b] };
        at.setClearColor(MTLClearColor { red: r as f64, green: g as f64, blue: b as f64, alpha: a as f64 });
        at.setLoadAction(MTLLoadAction::Clear);
        at.setStoreAction(MTLStoreAction::Store);
        let enc = cb.renderCommandEncoderWithDescriptor(&pass).ok_or("no Metal render encoder")?;
        if !list.backdrop.is_empty() {
            self.draw_images(&enc, QuadBuf::Backdrop, &list.backdrop, list.quad_uniform);
        }
        if !list.picture_below.is_empty() {
            self.draw_images(&enc, QuadBuf::PictureBelow, &list.picture_below, list.quad_uniform);
        }
        if !list.under.is_empty() {
            self.draw_quads(&enc, &self.quads.pipeline, QuadBuf::Under, list.under.clone(), list.quad_uniform);
        }
        if !list.picture.is_empty() {
            self.draw_images(&enc, QuadBuf::Picture, &list.picture, list.quad_uniform);
        }
        // Popup boxes cover images and quads; their text and what they cut stay on top.
        if !list.pops.is_empty() {
            self.draw_quads(&enc, &self.quads.pipeline, QuadBuf::Pops, list.pops.clone(), list.quad_uniform);
        }
        self.text.draw_rows(&enc, &list.rows, list.size);
        self.text.draw_glyphs(&enc, list.size);
        if !list.picture_over.is_empty() {
            self.draw_images(&enc, QuadBuf::PictureOver, &list.picture_over, list.quad_uniform);
        }
        if !list.over.is_empty() {
            self.draw_quads(&enc, &self.quads.pipeline, QuadBuf::Over, list.over.clone(), list.quad_uniform);
        }
        enc.endEncoding();
        // A fading window: the whole target scaled by the fade, in a pass of its own, on the
        // non-sRGB view when there is one (as the wgpu backend picks `fader` or `fader_view`).
        if let Some(f) = list.fade {
            let fader = self.quads.fader(device, raw.is_some())?.retain();
            let pass = MTLRenderPassDescriptor::new();
            // SAFETY: index 0 is the one color attachment.
            let at = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
            at.setTexture(Some(raw.unwrap_or(view)));
            at.setLoadAction(MTLLoadAction::Load);
            at.setStoreAction(MTLStoreAction::Store);
            let enc = cb.renderCommandEncoderWithDescriptor(&pass).ok_or("no Metal render encoder")?;
            let f = f as f64 as f32;
            enc.setBlendColorRed_green_blue_alpha(f, f, f, f);
            self.draw_quads(&enc, &fader, QuadBuf::Cover, 0..6, list.quad_uniform);
            enc.endEncoding();
        }
        Ok(())
    }

    /// Applies the frame's buffer writes, atlas ops and row writes in order: a grown buffer or
    /// texture is made again, and the bytes go through a staging chunk and one blit, ahead of the
    /// frame's passes (as wgpu's upload belt and queue writes). Everything is made before anything
    /// is encoded, so a failed one leaves the frame empty.
    fn write_buffers(&mut self, device: &ProtocolObject<dyn MTLDevice>, cb: &ProtocolObject<dyn MTLCommandBuffer>, list: &DrawList, up: &Uploads) -> Result<(), String> {
        let quads: usize = up.buffers.iter().map(|w| if let BufferWrite::Quads { bytes, .. } = w { bytes.len().next_multiple_of(4) } else { 0 }).sum();
        let mut grown = Vec::new();
        for w in &up.buffers {
            if let BufferWrite::Grow { size, .. } = w {
                grown.push(private_buffer(device, *size)?);
            }
        }
        let mut made = Made::default();
        let total = quads + self.text.make(device, &up.atlas, &list.rows, &list.glyphs, &mut made)?;
        let staging = if total > 0 { Some(self.staging.take(device, cb, total)?) } else { None };
        // New atlas textures start cleared, before the copies into them.
        self.text.clear_new(cb, &made)?;
        let blit = match &staging {
            Some(_) => Some(cb.blitCommandEncoder().ok_or("no Metal blit encoder")?),
            None => None,
        };
        let mut grown = grown.into_iter();
        let mut at = 0usize;
        for w in &up.buffers {
            match w {
                BufferWrite::Grow { which, .. } => self.bufs[which.index()] = grown.next().expect("made above"),
                BufferWrite::Quads { which, offset, bytes } => {
                    let (Some(staging), Some(blit)) = (&staging, &blit) else { continue };
                    let bytes = up.bytes_of(bytes);
                    // SAFETY: the chunk is shared, at least `total` bytes, and no command buffer
                    // still reads it (`Staging::take`); this write fits at `at`.
                    unsafe {
                        let dst = staging.contents().as_ptr().cast::<u8>().add(at);
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                        blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(staging, at, &self.bufs[which.index()], *offset as usize, bytes.len());
                    }
                    at += bytes.len().next_multiple_of(4);
                }
            }
        }
        let copies = staging.as_deref().zip(blit.as_deref());
        self.text.write(copies, &mut at, &up.atlas, &list.rows, &list.glyphs, made);
        if let Some(blit) = blit {
            blit.endEncoding();
        }
        Ok(())
    }

    /// A staging chunk of at least `len` bytes, held by `cb` until it completes (the effect
    /// chain's uniform writes).
    pub(super) fn staging_chunk(&mut self, device: &ProtocolObject<dyn MTLDevice>, cb: &ProtocolObject<dyn MTLCommandBuffer>, len: usize) -> Result<Buffer, String> {
        self.staging.take(device, cb, len)
    }

    /// A new frame for the staging chunks (`Staging::frame`).
    pub(super) fn staging_frame(&mut self) {
        self.staging.frame();
    }

    /// Staging chunks made so far (tests).
    #[cfg(test)]
    pub(super) fn staging_made(&self) -> u64 {
        self.staging.made
    }

    /// Binds a vertex buffer as wgpu-hal does: the buffer at the top slot, the bound length in the
    /// sizes buffer vertex pulling reads, and the screen uniform.
    fn bind_vertices(&self, enc: &ProtocolObject<dyn MTLRenderCommandEncoder>, pipeline: &ProtocolObject<dyn MTLRenderPipelineState>, slots: ScreenSlots, which: QuadBuf, bytes: u64, screen: [f32; 4]) {
        enc.setRenderPipelineState(pipeline);
        enc.setFrontFacingWinding(MTLWinding::CounterClockwise);
        enc.setCullMode(MTLCullMode::None);
        enc.setTriangleFillMode(MTLTriangleFillMode::Fill);
        let sizes = [u32::try_from(bytes).unwrap_or(u32::MAX)];
        // SAFETY: the slots are the ones the shaders were translated with; the bytes outlive the calls.
        unsafe {
            enc.setVertexBuffer_offset_atIndex(Some(&self.bufs[which.index()]), 0, shaders::vertex_buffer_slot(0) as usize);
            enc.setVertexBytes_length_atIndex(std::ptr::NonNull::from(&sizes).cast(), 4, slots.sizes);
            enc.setVertexBytes_length_atIndex(std::ptr::NonNull::from(&screen).cast(), 16, slots.screen);
        }
    }

    fn draw_quads(&self, enc: &ProtocolObject<dyn MTLRenderCommandEncoder>, pipeline: &ProtocolObject<dyn MTLRenderPipelineState>, which: QuadBuf, verts: std::ops::Range<u32>, screen: [f32; 4]) {
        // Only the list's own length: a list that shrank leaves its old tail unread.
        self.bind_vertices(enc, pipeline, self.quads.slots, which, verts.end as u64 * QUAD_STRIDE, screen);
        // SAFETY: the range lies in what the buffer holds.
        unsafe { enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, verts.start as usize, verts.len()) };
    }

    /// Draws `list` from `which`; a picture with no texture is skipped.
    fn draw_images(&self, enc: &ProtocolObject<dyn MTLRenderCommandEncoder>, which: QuadBuf, list: &[ImageDraw], screen: [f32; 4]) {
        self.bind_vertices(enc, &self.images.pipeline, self.images.slots, which, list.len() as u64 * 6 * IMAGE_STRIDE, screen);
        for d in list {
            let Some((texture, sampler)) = self.images.bound(d) else { continue };
            // SAFETY: slot 0 of each kind is the picture's (`images::PICTURE`); the range is the picture's six vertices.
            unsafe {
                enc.setFragmentTexture_atIndex(Some(texture), 0);
                enc.setFragmentSamplerState_atIndex(Some(sampler), 0);
                enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, d.vertices.start as usize, d.vertices.len());
            }
        }
    }
}
