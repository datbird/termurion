//! Termurion patch 9: the core is GPU-free. Every core file is scanned for the GPU API's name.

/// The files that make up the GPU-free core.
const CORE: [(&str, &str); 7] = [
    ("lib.rs", include_str!("lib.rs")),
    ("custom_glyph.rs", include_str!("custom_glyph.rs")),
    ("error.rs", include_str!("error.rs")),
    ("text_atlas.rs", include_str!("text_atlas.rs")),
    ("text_render.rs", include_str!("text_render.rs")),
    ("row_render.rs", include_str!("row_render.rs")),
    ("keep.rs", include_str!("keep.rs")),
];

#[test]
fn core_names_no_wgpu() {
    let gpu = concat!("wg", "pu");
    let gate = concat!("feature = \"", "wg", "pu\"");
    for (file, src) in CORE {
        // The crate root wires the backend in: a line gated on the feature, and the item after it.
        let mut gated = false;
        for (n, line) in src.lines().enumerate() {
            let line = line.trim();
            if line.starts_with("#[cfg(") && line.contains(gate) {
                gated = true;
                continue;
            }
            assert!(gated || !line.contains(gpu), "{file}:{} names {gpu}: {line}", n + 1);
            gated = false;
        }
    }
}

/// Files that may name it: the backend and its tests. Any other file in `src` must be in `CORE`.
const BACKEND: [&str; 6] = ["cache.rs", "upload.rs", "viewport.rs", "wgpu_backend.rs", "test_gpu.rs", "core_tests.rs"];

#[test]
fn every_source_file_is_core_or_backend() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
    for entry in std::fs::read_dir(dir).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if name.ends_with(".rs") {
            assert!(CORE.iter().any(|(f, _)| *f == name) || BACKEND.contains(&name.as_str()), "{name} is neither core nor backend");
        }
    }
}

// Termurion patch 11: row gain, the HDR glyph bit and Display P3 decode and encode.

use crate::row_render::RowUniform;
use crate::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Resolution, RowArea, RowDraws, RowRenderer, RowWrite, Shaping, SwashCache, TextAtlas, TextBounds};

#[test]
fn row_uniform_is_still_32_bytes() {
    assert_eq!(std::mem::size_of::<RowUniform>(), 32);
    assert_eq!(crate::ROW_UNIFORM_SIZE, 32);
}

const FONT: &[u8] = include_bytes!("../../../tests/fixtures/fonts/TermurionWideBoldTest-Regular.ttf");
const FAMILY: &str = "Termurion Wide Bold Test";

fn shaped(fonts: &mut FontSystem, hdr: bool) -> Buffer {
    let mut buffer = Buffer::new(fonts, Metrics::new(100.0, 110.0));
    let attrs = Attrs::new().family(Family::Name(FAMILY)).metadata(if hdr { crate::GLYPH_META_HDR } else { 0 });
    buffer.set_text("M", &attrs, Shaping::Advanced, None);
    buffer.shape_until_scroll(fonts, false);
    buffer
}

fn area(buffer: &Buffer, gain: f32, flags: u32, color: Color) -> RowArea<'_> {
    RowArea {
        serial: 1,
        buffer,
        left: 4.0,
        top: 0.0,
        bounds: TextBounds { left: 0, top: 0, right: 128, bottom: 128 },
        default_color: color,
        gain,
        flags,
    }
}

#[test]
fn gain_change_rewrites_only_the_table() {
    let mut fonts = FontSystem::new_with_fonts([]);
    fonts.db_mut().load_font_data(FONT.to_vec());
    let mut swash = SwashCache::new();
    let mut atlas = TextAtlas::new(2048);
    let mut rows = RowRenderer::new(&atlas);
    let mut out = RowDraws::default();
    let buffer = shaped(&mut fonts, true);
    let mut prepare = |gain: f32, flags: u32, out: &mut RowDraws| {
        out.clear_writes();
        rows.prepare_cpu(&mut fonts, &mut atlas, Resolution { width: 128, height: 128 }, [area(&buffer, gain, flags, Color::rgb(255, 255, 255))], &mut swash, |_| None, out).unwrap();
    };
    prepare(1.0, 0, &mut out);
    assert!(out.writes.iter().any(|w| matches!(w, RowWrite::Instances { .. })), "the first frame writes the instances");
    prepare(1.0, 0, &mut out);
    assert!(out.writes.is_empty(), "an unchanged row writes nothing: {:?}", out.writes);
    for (gain, flags) in [(3.0, 0), (3.0, crate::ROW_P3_ENCODED), (1.0, 0)] {
        prepare(gain, flags, &mut out);
        let tables = out.writes.iter().filter(|w| matches!(w, RowWrite::Table { .. })).count();
        assert_eq!((tables, out.writes.len()), (1, 1), "gain {gain} flags {flags}: {:?}", out.writes);
    }
}

#[cfg(feature = "wgpu")]
mod rig {
    use super::*;
    use crate::wgpu_backend::{GpuAtlas, GpuRows};
    use crate::{Cache, ColorMode, UploadBelt, Viewport};

    pub const W: u32 = 128;

    pub struct Spec {
        pub gain: f32,
        pub flags: u32,
        pub hdr_glyph: bool,
        pub headroom: f32,
        pub output_p3: bool,
        pub web: bool,
        pub color: Color,
    }

    impl Default for Spec {
        fn default() -> Self {
            Spec { gain: 1.0, flags: 0, hdr_glyph: true, headroom: 1.0, output_p3: false, web: false, color: Color::rgb(255, 255, 255) }
        }
    }

    fn half(h: u16) -> f32 {
        let e = ((h >> 10) & 0x1f) as i32;
        let m = (h & 0x3ff) as f32;
        let v = if e == 0 { m * 2f32.powi(-24) } else { (1.0 + m / 1024.0) * 2f32.powi(e - 15) };
        if h >> 15 == 1 { -v } else { v }
    }

    /// One tall letter drawn into a cleared `Rgba16Float` target, read back as RGBA floats.
    pub fn draw(spec: &Spec) -> Vec<[f32; 4]> {
        let (device, queue) = crate::test_gpu::shared();
        let cache = Cache::new(&device);
        let mut viewport = Viewport::new(&device, &cache);
        viewport.update(&queue, Resolution { width: W, height: W });
        viewport.update_hdr(&queue, spec.headroom, spec.output_p3);
        let mut fonts = FontSystem::new_with_fonts([]);
        fonts.db_mut().load_font_data(FONT.to_vec());
        let buffer = shaped(&mut fonts, spec.hdr_glyph);
        let mode = if spec.web { ColorMode::Web } else { ColorMode::Accurate };
        let mut atlas = TextAtlas::with_color_mode(device.limits().max_texture_dimension_2d, mode);
        let mut gpu_atlas = GpuAtlas::new(&device, &cache, &atlas);
        let mut rows = RowRenderer::new(&atlas);
        let format = wgpu::TextureFormat::Rgba16Float;
        let mut gpu_rows = GpuRows::new(&device, &cache, format, wgpu::MultisampleState::default(), &rows);
        let mut draws = RowDraws::default();
        rows.prepare_cpu(&mut fonts, &mut atlas, Resolution { width: W, height: W }, [area(&buffer, spec.gain, spec.flags, spec.color)], &mut SwashCache::new(), |_| None, &mut draws).unwrap();
        let mut ops = Vec::new();
        atlas.take_ops(&mut ops);
        gpu_atlas.apply(&device, &queue, &ops);
        let mut uploads = UploadBelt::new();
        gpu_rows.apply(&device, &mut uploads, &draws);
        uploads.submit(&queue, []);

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
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            gpu_rows.render(&gpu_atlas, &viewport, &mut pass, &draws).unwrap();
        }
        let out = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (W * W * 8) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &target, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &out, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 8), rows_per_image: Some(W) } },
            wgpu::Extent3d { width: W, height: W, depth_or_array_layers: 1 },
        );
        queue.submit(Some(enc.finish()));
        out.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let bytes = out.slice(..).get_mapped_range().unwrap().to_vec();
        bytes.chunks_exact(8).map(|p| [0, 2, 4, 6].map(|i| half(u16::from_le_bytes([p[i], p[i + 1]])))).collect()
    }

    /// The most opaque pixel: the inside of the letter's stem.
    pub fn solid(px: &[[f32; 4]]) -> [f32; 4] {
        let best = px.iter().copied().fold([0.0; 4], |a, p| if p[3] > a[3] { p } else { a });
        assert!(best[3] > 0.999, "no fully covered pixel (best alpha {})", best[3]);
        best
    }
}

/// `hdr::boost` in `src/hdr.rs`, kept in step by hand (this crate cannot name the application).
#[cfg(feature = "wgpu")]
fn boost(linear: [f32; 3], gain: f32, headroom: f32) -> [f32; 3] {
    if !(gain > 1.0) {
        return linear;
    }
    let c = linear.map(|v| v.max(0.0));
    let peak = c[0].max(c[1]).max(c[2]);
    let g = if peak > 0.0 { gain.min((headroom.max(1.0) / peak).max(1.0)) } else { gain };
    c.map(|v| v * g)
}

#[cfg(feature = "wgpu")]
fn linear(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

#[cfg(feature = "wgpu")]
fn near(got: [f32; 4], want: [f32; 3], tol: f32, what: &str) {
    for i in 0..3 {
        assert!((got[i] - want[i]).abs() <= tol, "{what}: got {:?}, want {:?}", &got[..3], want);
    }
}

#[cfg(feature = "wgpu")]
#[test]
fn row_gain_one_draws_identical_pixels() {
    let plain = rig::draw(&rig::Spec { hdr_glyph: false, ..Default::default() });
    // Gain 1.0 with the bit set, a headroom, and a red that boosts to something else at gain 3.
    let marked = rig::draw(&rig::Spec { headroom: 4.0, ..Default::default() });
    for (a, b) in plain.iter().zip(&marked) {
        for i in 0..4 {
            assert!((a[i] - b[i]).abs() <= 1.0 / 255.0, "{a:?} vs {b:?}");
        }
    }
    near(rig::solid(&marked), [1.0; 3], 1.0 / 255.0, "gain 1.0 white");
}

#[cfg(feature = "wgpu")]
#[test]
fn row_gain_boost_matches_cpu_twin() {
    let spec = |color: Color, hdr_glyph: bool| rig::Spec { gain: 3.0, headroom: 2.0, hdr_glyph, color, ..Default::default() };
    near(rig::solid(&rig::draw(&spec(Color::rgb(255, 255, 255), true))), boost([1.0; 3], 3.0, 2.0), 0.01, "white");
    // The glyph without the bit stays 1.0.
    near(rig::solid(&rig::draw(&spec(Color::rgb(255, 255, 255), false))), [1.0; 3], 0.01, "white, no GLYPH_HDR");
    // A saturated color is scaled together, so the hue holds at the headroom.
    let orange = [linear(255), linear(128), linear(0)];
    near(rig::solid(&rig::draw(&spec(Color::rgb(255, 128, 0), true))), boost(orange, 3.0, 2.0), 0.01, "orange");
    // Dim color: the full gain fits under the headroom.
    let gray = [linear(60); 3];
    near(rig::solid(&rig::draw(&spec(Color::rgb(60, 60, 60), true))), boost(gray, 3.0, 2.0), 0.01, "gray");
}

#[cfg(feature = "wgpu")]
#[test]
fn p3_flag_widens_red() {
    let got = rig::solid(&rig::draw(&rig::Spec { flags: crate::ROW_P3_ENCODED, color: Color::rgb(255, 0, 0), ..Default::default() }));
    assert!(got[0] > 1.0 && got[1] < 0.0, "P3 red decoded to {got:?}");
    near(got, [1.2249401, -0.0420569, -0.0196376], 0.01, "P3 red");
}

#[cfg(feature = "wgpu")]
#[test]
fn output_p3_round_trips_p3_red() {
    let got = rig::solid(&rig::draw(&rig::Spec { flags: crate::ROW_P3_ENCODED, output_p3: true, color: Color::rgb(255, 0, 0), ..Default::default() }));
    near(got, [1.0, 0.0, 0.0], 0.005, "P3 red out as P3");
    // An sRGB row read as P3 shrinks: sRGB red in P3 is (0.8225, 0.0332, 0.0171).
    let got = rig::solid(&rig::draw(&rig::Spec { output_p3: true, color: Color::rgb(255, 0, 0), ..Default::default() }));
    near(got, [0.822462, 0.0331942, 0.0170827], 0.005, "sRGB red out as P3");
}

#[cfg(feature = "wgpu")]
#[test]
fn web_color_mode_ignores_gain_and_p3() {
    let got = rig::solid(&rig::draw(&rig::Spec { gain: 3.0, headroom: 2.0, flags: crate::ROW_P3_ENCODED, output_p3: true, web: true, color: Color::rgb(255, 0, 0), ..Default::default() }));
    near(got, [1.0, 0.0, 0.0], 0.005, "Web mode");
}
