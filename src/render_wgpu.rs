//! The wgpu backend: runs a `DrawList` with the quad and image pipelines and glyphon's wgpu
//! backend.

use glyphon::wgpu_backend::{GpuAtlas, GpuRows, GpuText};
use glyphon::{Resolution, RowRenderer, TextAtlas, Viewport};
use wgpu::util::DeviceExt;

use crate::draw_list::{BufferWrite, DrawList, ImageDraw, QuadBuf, Shadow, Uploads, IMAGE_STRIDE, QUAD_STRIDE};

/// Rectangles: two triangles each, position and color per vertex.
struct QuadPipeline {
    pipeline: wgpu::RenderPipeline,
    /// Scales what is already in the target by the blend constant (the fade pass).
    fader: wgpu::RenderPipeline,
    /// The fade pass for a target with no non-sRGB view (GL): the target's own format. Built on
    /// the first such fade, so other backends never compile it.
    fader_view: Option<wgpu::RenderPipeline>,
    shader: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
    uniform: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

impl QuadPipeline {
    /// The fade pass on the target's own (sRGB) view, scaling in linear space.
    fn fade_for_view(&self, device: &wgpu::Device) -> wgpu::RenderPipeline {
        let scale = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::Constant, operation: wgpu::BlendOperation::Add };
        Self::make(device, &self.shader, &self.pipeline_layout, "quad fade view", self.format, wgpu::BlendState { color: scale, alpha: scale })
    }

    /// One quad pipeline writing `format` with `blend`.
    fn make(device: &wgpu::Device, shader: &wgpu::ShaderModule, pipeline_layout: &wgpu::PipelineLayout, label: &'static str, format: wgpu::TextureFormat, blend: wgpu::BlendState) -> wgpu::RenderPipeline {
        let attributes = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4];
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(pipeline_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: QUAD_STRIDE,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &attributes,
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    }

    fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("quad"),
            source: wgpu::ShaderSource::Wgsl(include_str!("quad.wgsl").into()),
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("quad screen"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let make = |label: &'static str, format: wgpu::TextureFormat, blend: wgpu::BlendState| Self::make(device, &shader, &pipeline_layout, label, format, blend);
        let pipeline = make("quad", format, wgpu::BlendState::ALPHA_BLENDING);
        // result = destination * constant, in every channel: a premultiplied target scaled whole.
        let scale = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::Constant, operation: wgpu::BlendOperation::Add };
        // Run on the target's non-sRGB view: the stored values are what DirectComposition reads as
        // premultiplied, so they are scaled as stored (an sRGB view would scale in linear space and
        // leave the color above the alpha).
        let fade_blend = wgpu::BlendState { color: scale, alpha: scale };
        let fader = make("quad fade", format.remove_srgb_suffix(), fade_blend);
        QuadPipeline { pipeline, fader, fader_view: None, shader, pipeline_layout, format, uniform, bind_group }
    }
}

/// Inline images: textured rectangles, one texture per picture.
struct ImagePipeline {
    pipeline: wgpu::RenderPipeline,
    screen_group: wgpu::BindGroup,
    texture_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// Tiled background images repeat.
    repeat_sampler: wgpu::Sampler,
    /// Textures by picture (and whether it repeats), with the frame count they were last
    /// drawn at.
    cache: std::collections::HashMap<((u64, usize), bool), (wgpu::BindGroup, u64)>,
    uploads: usize,
    frames: u64,
}

/// A texture no frame drew for this many frames is dropped.
const TEXTURE_KEEP: u64 = 120;

impl ImagePipeline {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, uniform: &wgpu::Buffer) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("image"),
            source: wgpu::ShaderSource::Wgsl(include_str!("image.wgsl").into()),
        });
        let screen_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            }],
        });
        let screen_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &screen_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() }],
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let repeat_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            ..Default::default()
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&screen_layout), Some(&texture_layout)],
            ..Default::default()
        });
        let attributes = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("image"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: IMAGE_STRIDE,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &attributes,
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        ImagePipeline { pipeline, screen_group, texture_layout, sampler, repeat_sampler, cache: Default::default(), uploads: 0, frames: 0 }
    }

    /// Draws `list` from `vertices`; a picture with no texture (too big, bad data) is skipped.
    fn draw(&self, pass: &mut wgpu::RenderPass<'_>, vertices: wgpu::BufferSlice<'_>, list: &[ImageDraw]) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.screen_group, &[]);
        pass.set_vertex_buffer(0, vertices);
        for d in list {
            let Some((group, _)) = self.cache.get(&(d.key, d.repeat)) else { continue };
            pass.set_bind_group(1, group, &[]);
            pass.draw(d.vertices.clone(), 0..1);
        }
    }

    /// Makes sure every picture in `images` has a texture; drops ones long unused.
    fn prepare<'a>(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, images: impl IntoIterator<Item = &'a ImageDraw>) {
        self.frames += 1;
        for q in images {
            if let Some(entry) = self.cache.get_mut(&(q.key, q.repeat)) {
                entry.1 = self.frames;
                continue;
            }
            let (w, h) = q.size;
            let max = device.limits().max_texture_dimension_2d;
            if w == 0 || h == 0 || w > max || h > max || q.pixels.len() != (w as usize) * (h as usize) * 4 {
                continue;
            }
            let texture = device.create_texture_with_data(
                queue,
                &wgpu::TextureDescriptor {
                    label: Some("image"),
                    size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &q.pixels,
            );
            let view = texture.create_view(&Default::default());
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.texture_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(if q.repeat { &self.repeat_sampler } else { &self.sampler }) },
                ],
            });
            if (q.key.0 & crate::platform::browser::STREAM_IMAGE_TAG) != 0 {
                self.cache.retain(|&(k, _), _| k.0 != q.key.0 || k.1 == q.key.1);
            }
            self.cache.insert((q.key, q.repeat), (group, self.frames));
            self.uploads += 1;
        }
        let now = self.frames;
        self.cache.retain(|_, (_, used)| now - *used <= TEXTURE_KEEP);
    }
}

/// One persistent vertex buffer on the GPU; `Shadow` on the CPU decides what to write.
struct GpuVec {
    buf: wgpu::Buffer,
}

impl GpuVec {
    fn new(device: &wgpu::Device) -> GpuVec {
        GpuVec { buf: Self::alloc(device, Shadow::START) }
    }

    fn alloc(device: &wgpu::Device, cap: u64) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor { label: None, size: cap, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false })
    }
}

/// The GPU half of the renderer: pipelines, the glyph atlas textures and text buffers, the
/// persistent vertex buffers and the upload belt every buffer write goes through.
pub struct WgpuDraw {
    quads: QuadPipeline,
    images: ImagePipeline,
    atlas: GpuAtlas,
    viewport: Viewport,
    text: GpuText,
    /// The text rows' instances, kept on the GPU between frames.
    rows: GpuRows,
    /// Every buffer write of a frame goes up through this, ahead of the frame's commands.
    pub(crate) uploads: glyphon::UploadBelt,
    /// What the quad uniform holds, so it is written only when it changes.
    quad_uniform: Option<[f32; 4]>,
    bufs: [GpuVec; 8],
    format: wgpu::TextureFormat,
}

impl WgpuDraw {
    /// The GPU half for a new (empty) glyph atlas and row renderer.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, atlas: &TextAtlas, rows: &RowRenderer) -> WgpuDraw {
        let cache = glyphon::Cache::new(device);
        let viewport = Viewport::new(device, &cache);
        let text = GpuText::new(device, &cache, format, wgpu::MultisampleState::default(), None);
        let rows = GpuRows::new(device, &cache, format, wgpu::MultisampleState::default(), rows);
        let atlas = GpuAtlas::new(device, &cache, atlas);
        let quads = QuadPipeline::new(device, format);
        let images = ImagePipeline::new(device, format, &quads.uniform);
        WgpuDraw {
            quads,
            images,
            atlas,
            viewport,
            text,
            rows,
            uploads: glyphon::UploadBelt::new(),
            quad_uniform: None,
            bufs: QuadBuf::ALL.map(|_| GpuVec::new(device)),
            format,
        }
    }

    /// The texture format the pipelines draw into.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// How many image textures were uploaded.
    pub fn image_uploads(&self) -> usize {
        self.images.uploads
    }

    /// Staging buffers the upload path made so far (tests).
    pub fn upload_buffers_made(&self) -> u64 {
        self.uploads.buffers_made()
    }

    /// Draws `list` into `view`. `raw` is a non-sRGB view of the same target for the fade pass
    /// (see `Renderer::draw_with`).
    pub fn run(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, list: &DrawList, up: &Uploads, view: &wgpu::TextureView, raw: Option<&wgpu::TextureView>) -> Result<(), String> {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        self.encode(device, queue, &mut encoder, list, up, view, raw, None)?;
        self.uploads.submit(queue, Some(encoder.finish()));
        Ok(())
    }

    /// Records `list` and its uploads into `encoder` without submitting. Returns true if `after`
    /// ran inside the main render pass (skipped when a fade pass follows, so the caller runs it
    /// after the fade).
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        list: &DrawList,
        up: &Uploads,
        view: &wgpu::TextureView,
        raw: Option<&wgpu::TextureView>,
        after: Option<&mut dyn FnMut(&mut wgpu::RenderPass<'static>)>,
    ) -> Result<bool, String> {
        if self.quad_uniform != Some(list.quad_uniform) {
            self.uploads.write_into(device, encoder, &self.quads.uniform, 0, bytemuck::cast_slice(&list.quad_uniform));
            self.quad_uniform = Some(list.quad_uniform);
        }
        for w in &up.buffers {
            match w {
                BufferWrite::Grow { which, size } => self.bufs[which.index()].buf = GpuVec::alloc(device, *size),
                BufferWrite::Quads { which, offset, bytes } => self.uploads.write_into(device, encoder, &self.bufs[which.index()].buf, *offset, up.bytes_of(bytes)),
            }
        }
        // The glyphs the CPU placed, the rows' slots and table, then this frame's glyph instances.
        self.atlas.apply(device, queue, &up.atlas);
        self.rows.apply(device, &mut self.uploads, &list.rows);
        self.text.prepare(device, queue, Some(&mut self.uploads), &list.glyphs);
        let (width, height) = list.size;
        self.viewport.update(queue, Resolution { width, height });
        self.viewport.update_hdr(queue, list.hdr.headroom, list.hdr.output_p3);

        // Background images and inline images share one texture cache.
        self.images.prepare(device, queue, list.backdrop.iter().chain(&list.picture_below).chain(&list.picture).chain(&list.picture_over));
        // Only the list's own length: a list that shrank leaves its old tail unread.
        let quads = |which: QuadBuf, verts: u32| self.bufs[which.index()].buf.slice(..verts as u64 * QUAD_STRIDE);
        let pictures = |which: QuadBuf, list: &[ImageDraw]| self.bufs[which.index()].buf.slice(..list.len() as u64 * 6 * IMAGE_STRIDE);

        let mut ran_after = false;
        {
            let [r, g, b, a] = list.clear;
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: r as f64, g: g as f64, b: b as f64, a: a as f64 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if !list.backdrop.is_empty() {
                self.images.draw(&mut pass, pictures(QuadBuf::Backdrop, &list.backdrop), &list.backdrop);
            }
            if !list.picture_below.is_empty() {
                self.images.draw(&mut pass, pictures(QuadBuf::PictureBelow, &list.picture_below), &list.picture_below);
            }
            pass.set_pipeline(&self.quads.pipeline);
            pass.set_bind_group(0, &self.quads.bind_group, &[]);
            if !list.under.is_empty() {
                pass.set_vertex_buffer(0, quads(QuadBuf::Under, list.under.end));
                pass.draw(list.under.clone(), 0..1);
            }
            if !list.picture.is_empty() {
                self.images.draw(&mut pass, pictures(QuadBuf::Picture, &list.picture), &list.picture);
            }
            // Popup boxes cover images and quads; their text and what they cut stay on top.
            if !list.pops.is_empty() {
                pass.set_pipeline(&self.quads.pipeline);
                pass.set_bind_group(0, &self.quads.bind_group, &[]);
                pass.set_vertex_buffer(0, quads(QuadBuf::Pops, list.pops.end));
                pass.draw(list.pops.clone(), 0..1);
            }
            self.rows.render(&self.atlas, &self.viewport, &mut pass, &list.rows).map_err(|e| format!("text render: {e:?}"))?;
            self.text.render(&self.atlas, &self.viewport, &mut pass).map_err(|e| format!("text render: {e:?}"))?;
            if !list.picture_over.is_empty() {
                self.images.draw(&mut pass, pictures(QuadBuf::PictureOver, &list.picture_over), &list.picture_over);
            }
            if !list.over.is_empty() {
                pass.set_pipeline(&self.quads.pipeline);
                pass.set_bind_group(0, &self.quads.bind_group, &[]);
                pass.set_vertex_buffer(0, quads(QuadBuf::Over, list.over.end));
                pass.draw(list.over.clone(), 0..1);
            }
            if list.fade.is_none()
                && let Some(after) = after
            {
                let mut pass = pass.forget_lifetime();
                after(&mut pass);
                ran_after = true;
            }
        }
        // A fading window: the whole target, premultiplied, scaled by the fade, in a pass of its own
        // on the non-sRGB view.
        if let Some(f) = list.fade {
            let f = f as f64;
            if raw.is_none() && self.quads.format.is_srgb() && self.quads.fader_view.is_none() {
                self.quads.fader_view = Some(self.quads.fade_for_view(device));
            }
            let fader = match (raw, &self.quads.fader_view) {
                (None, Some(v)) if self.quads.format.is_srgb() => v,
                _ => &self.quads.fader,
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: raw.unwrap_or(view),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(fader);
            pass.set_bind_group(0, &self.quads.bind_group, &[]);
            pass.set_blend_constant(wgpu::Color { r: f, g: f, b: f, a: f });
            pass.set_vertex_buffer(0, quads(QuadBuf::Cover, 6));
            pass.draw(0..6, 0..1);
        }
        Ok(ran_after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw_list::quad_flags;
    use crate::hdr::ext_encode;
    use std::sync::Arc;

    const W: u32 = 32;

    fn half(h: u16) -> f32 {
        let e = ((h >> 10) & 0x1f) as i32;
        let m = (h & 0x3ff) as f32;
        let v = if e == 0 { m * 2f32.powi(-24) } else { (1.0 + m / 1024.0) * 2f32.powi(e - 15) };
        if h >> 15 == 1 { -v } else { v }
    }

    /// Draws `list` into a cleared `Rgba16Float` target and returns its center texel.
    fn center(list: &DrawList, up: &Uploads) -> [f32; 4] {
        let (device, queue) = crate::render::test_gpu::shared();
        let format = wgpu::TextureFormat::Rgba16Float;
        let atlas = TextAtlas::new(device.limits().max_texture_dimension_2d);
        let rows = RowRenderer::new(&atlas);
        let mut draw = WgpuDraw::new(&device, format, &atlas, &rows);
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: W, height: W, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        draw.run(&device, &queue, list, up, &view, None).unwrap();
        let out = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (W * W * 8) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        let mut enc = device.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &target, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &out, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 8), rows_per_image: Some(W) } },
            wgpu::Extent3d { width: W, height: W, depth_or_array_layers: 1 },
        );
        queue.submit(Some(enc.finish()));
        out.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let bytes = out.slice(..).get_mapped_range().unwrap().to_vec();
        let at = ((W / 2 * W + W / 2) * 8) as usize;
        [0, 2, 4, 6].map(|i| half(u16::from_le_bytes([bytes[at + i], bytes[at + i + 1]])))
    }

    /// A list with one quad covering the target in `color`.
    fn quad_list(color: [f32; 4], flags: f32) -> (DrawList, Uploads) {
        let mut v: Vec<f32> = Vec::new();
        let n = W as f32;
        for (x, y) in [(0.0, 0.0), (n, 0.0), (0.0, n), (0.0, n), (n, 0.0), (n, n)] {
            v.extend_from_slice(&[x, y]);
            v.extend_from_slice(&color);
        }
        let mut up = Uploads::default();
        Shadow::new(QuadBuf::Under).write(bytemuck::cast_slice(&v), &mut up);
        let list = DrawList { size: (W, W), quad_uniform: [n, n, flags, 0.0], under: 0..6, ..Default::default() };
        (list, up)
    }

    fn near(got: [f32; 4], want: [f32; 3], tol: f32) {
        assert!((0..3).all(|i| (got[i] - want[i]).abs() <= tol), "got {got:?}, want {want:?}");
    }

    #[test]
    fn quad_above_one_stays_above_one_on_float_target() {
        let e = ext_encode(4.0);
        let (list, up) = quad_list([e, e, e, 1.0], quad_flags(false, true));
        near(center(&list, &up), [4.0; 3], 0.02);
        // A negative (wide gamut) component survives the decode too.
        let (list, up) = quad_list([ext_encode(2.0), ext_encode(-0.25), ext_encode(0.5), 1.0], quad_flags(false, true));
        near(center(&list, &up), [2.0, -0.25, 0.5], 0.02);
    }

    #[test]
    fn encoded_quad_with_alpha_blends_the_decoded_color() {
        // Straight color, a = 0.5, over cleared black: 4.0 * 0.5, the alpha blend applying alpha once.
        let e = ext_encode(4.0);
        let (list, up) = quad_list([e, e, e, 0.5], quad_flags(false, true));
        near(center(&list, &up), [2.0; 3], 0.02);
        // The same color through the linear path (no encoded bit) gives the same blend rule.
        let (list, up) = quad_list([4.0, 4.0, 4.0, 0.5], 0.0);
        near(center(&list, &up), [2.0; 3], 0.02);
    }

    #[test]
    fn quad_flags_zero_draws_the_stored_color() {
        let (list, up) = quad_list([0.25, 0.5, 2.0, 1.0], 0.0);
        near(center(&list, &up), [0.25, 0.5, 2.0], 0.01);
    }

    #[test]
    fn quad_output_p3_converts_linear_srgb_to_p3() {
        let (list, up) = quad_list([1.0, 0.0, 0.0, 1.0], quad_flags(true, false));
        near(center(&list, &up), [0.822462, 0.0331942, 0.0170827], 0.005);
        // A gray stays gray: every row sums to 1.
        let (list, up) = quad_list([0.5, 0.5, 0.5, 1.0], quad_flags(true, false));
        near(center(&list, &up), [0.5; 3], 0.005);
    }

    #[test]
    fn image_output_p3_converts_like_quads() {
        let n = W as f32;
        let mut v: Vec<f32> = Vec::new();
        for (x, y, u, w) in [(0.0, 0.0, 0.0, 0.0), (n, 0.0, 1.0, 0.0), (0.0, n, 0.0, 1.0), (0.0, n, 0.0, 1.0), (n, 0.0, 1.0, 0.0), (n, n, 1.0, 1.0)] {
            v.extend_from_slice(&[x, y, u, w]);
        }
        let mut up = Uploads::default();
        Shadow::new(QuadBuf::Picture).write(bytemuck::cast_slice(&v), &mut up);
        let picture = ImageDraw { key: (1, 0), repeat: false, size: (1, 1), pixels: Arc::new(vec![255, 0, 0, 255]), vertices: 0..6 };
        let mut list = DrawList { size: (W, W), quad_uniform: [n, n, quad_flags(true, false), 0.0], picture: vec![picture.clone()], ..Default::default() };
        near(center(&list, &up), [0.822462, 0.0331942, 0.0170827], 0.005);
        list.quad_uniform[2] = 0.0;
        near(center(&list, &up), [1.0, 0.0, 0.0], 0.005);
    }
}
