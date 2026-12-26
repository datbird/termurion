//! Native Metal against its stored frame hashes (`reference`). They were recorded from native
//! Metal while it still matched wgpu's Metal backend byte for byte in one process, frame for frame.

use std::sync::Arc;

use objc2_metal::MTLTexture;

use super::{test_device, MetalWindow};
use crate::gpu_window::WindowGpu;
use crate::layout::Rect;
use crate::render::Renderer;
use crate::render_pixel_tests::FACE;
use crate::scene::{Frame, ImageQuad, Quad};

const PX: f32 = 14.0;
const SIZE: (u32, u32) = (808, 486);

fn metal_window(size: (u32, u32)) -> MetalWindow {
    MetalWindow::offscreen(test_device(), Renderer::cpu_only(FACE, PX), size)
}

/// A picture `w` by `h` with a different color in every texel.
fn picture(key: u64, rect: Rect, (w, h): (u32, u32), uv: [f32; 4], repeat: bool) -> ImageQuad {
    let px: Vec<u8> = (0..w * h).flat_map(|i| [(i * 37 % 256) as u8, (i * 91 % 256) as u8, (255 - i * 13 % 256) as u8, 255]).collect();
    ImageQuad { rect, uv, key: (key, 0), pixels: Arc::new(px), size: (w, h), repeat }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

/// Frames with pictures: inline ones scaled up and down at fractional places, a tiled
/// background, translucent quads over and under them, popups, and a fade.
fn image_cases() -> Vec<(String, Frame)> {
    let quad = |r: Rect, c: [f32; 4]| Quad { rect: r, color: c };
    let pictures = Frame {
        clear: [0.05, 0.1, 0.2, 1.0],
        fade: 1.0,
        backgrounds: vec![picture(1, rect(0.0, 0.0, 808.0, 486.0), (7, 5), [0.0, 0.0, 9.3, 4.1], true)],
        quads: vec![quad(rect(10.5, 20.25, 300.0, 40.0), [1.0, 0.0, 0.0, 0.5]), quad(rect(0.0, 300.0, 808.0, 3.0), [0.2, 0.9, 0.3, 1.0])],
        images: vec![picture(2, rect(40.3, 60.7, 401.0, 211.0), (13, 9), [0.0, 0.0, 1.0, 1.0], false), picture(3, rect(500.0, 100.0, 37.5, 19.25), (64, 40), [0.1, 0.2, 0.9, 0.8], false)],
        popups: vec![quad(rect(380.0, 200.0, 200.0, 120.0), [0.9, 0.9, 0.8, 0.95])],
        overlay: vec![quad(rect(0.0, 0.0, 808.0, 486.0), [0.0, 0.0, 0.0, 0.3])],
        ..Default::default()
    };
    let fading = Frame { fade: 0.6, ..pictures.clone() };
    let only_background = Frame { clear: [0.0, 0.0, 0.0, 1.0], fade: 1.0, backgrounds: vec![picture(4, rect(-3.5, 2.0, 700.0, 400.0), (31, 17), [0.0, 0.0, 1.0, 1.0], false)], ..Default::default() };
    vec![("pictures".into(), pictures), ("pictures-fading".into(), fading), ("background-only".into(), only_background)]
}

/// Every baseline frame without its text (the text cases follow below), then the picture cases.
fn cases() -> Vec<(String, Frame)> {
    let mut out: Vec<(String, Frame)> = crate::scene::agent_box_tests::baseline_cases()
        .into_iter()
        .map(|(name, mut frame, _)| {
            frame.rows.clear();
            frame.glyphs.clear();
            (name, frame)
        })
        .collect();
    out.extend(image_cases());
    out
}

/// What a test checks Metal against: its stored index (`reference`). The hash of every frame
/// must match: no frame may be even one step apart.
struct Check {
    index: super::reference::Index,
}

impl Check {
    fn new(test: &str) -> Check {
        Check { index: super::reference::Index::open(test) }
    }

    /// Metal's picture, `w` wide, against the stored one.
    fn pixels(&mut self, name: &str, metal: &[u8], w: u32) {
        let h = (metal.len() / 4) as u32 / w.max(1);
        self.index.take(super::reference::Entry::Pixels { name: name.to_string(), w, h, rgba: metal.to_vec() });
    }

    /// A value the test compares (chain state, error texts), against the stored one.
    fn text(&mut self, name: &str, text: String) {
        self.index.take(super::reference::Entry::Text { name: name.to_string(), text });
    }

    fn finish(self) {
        self.index.finish();
    }
}

#[test]
fn metal_matches_wgpu_on_quads_and_images() {
    let mut metal = metal_window(SIZE);
    let mut check = Check::new("metal_matches_wgpu_on_quads_and_images");
    let cases = cases();
    assert!(cases.len() > 10, "{} cases", cases.len());
    for (name, frame) in &cases {
        let (w, h) = SIZE;
        // Screenshots: the texture with its second (non-sRGB) view.
        let b = metal.capture(frame, None, w, h).unwrap();
        check.pixels(&format!("{name} capture"), &b, w);
        // The window's own frame: no second view, so a fade runs on the sRGB view.
        metal.render(frame, None, None).unwrap().kept.unwrap();
        let b = super::readback::read_rgba(&test_device().queue, metal.offscreen_texture(), w, h).unwrap();
        check.pixels(&format!("{name} render"), &b, w);
    }
    check.finish();
}

/// A new scale reaches the layer at once, and the next frame draws at the new size with the new
/// screen size in the shaders.
#[test]
fn a_new_scale_resizes_the_drawable() {
    let layer_size = |m: &MetalWindow| {
        let s = m.layer().drawableSize();
        ((s.width as u32, s.height as u32), m.layer().contentsScale())
    };
    let mut on_layer = MetalWindow::on_detached_layer(test_device(), Renderer::cpu_only(FACE, PX), (400, 200), 2.0);
    assert_eq!(layer_size(&on_layer), ((400, 200), 2.0));
    assert!(!on_layer.layer().framebufferOnly() && on_layer.layer().maximumDrawableCount() == 3 && on_layer.layer().displaySyncEnabled());
    on_layer.resize(200, 100, 1.0);
    assert_eq!(layer_size(&on_layer), ((200, 100), 1.0));

    let mut win = metal_window((400, 200));
    let frame = Frame { clear: [0.0, 0.0, 0.0, 1.0], fade: 1.0, quads: vec![Quad { rect: rect(0.0, 0.0, 100.0, 50.0), color: [1.0, 0.0, 0.0, 1.0] }], ..Default::default() };
    win.render(&frame, None, None).unwrap().kept.unwrap();
    assert_eq!(win.last_uniform(), [400.0, 200.0, 0.0, 0.0]);
    win.resize(200, 100, 1.0);
    win.render(&frame, None, None).unwrap().kept.unwrap();
    let t = win.offscreen_texture();
    assert_eq!((t.width(), t.height()), (200, 100));
    assert_eq!(win.last_uniform(), [200.0, 100.0, 0.0, 0.0]);
    // The quad keeps its pixel size: the top-left quarter is red, the rest black.
    let px = super::readback::read_rgba(&test_device().queue, t, 200, 100).unwrap();
    let at = |x: usize, y: usize| &px[(y * 200 + x) * 4..(y * 200 + x) * 4 + 4];
    assert_eq!((at(99, 49), at(100, 50)), (&[255, 0, 0, 255][..], &[0, 0, 0, 255][..]));
}

/// A command buffer that failed with a removed device reaches `gpu_pick::take_lost`; a good frame,
/// another kind of error and a stale device's report do not.
#[test]
fn a_lost_device_is_reported() {
    let _one = loss_reports();
    let _ = crate::gpu_pick::take_lost();
    let generation = crate::gpu_pick::next_generation();
    let mut win = metal_window((64, 32));
    assert_eq!(win.generation(), generation);
    win.render(&Frame { fade: 1.0, ..Default::default() }, None, None).unwrap().kept.unwrap();
    assert!(crate::gpu_pick::take_lost().is_none(), "a good frame is no loss");
    // Through the completed handler's own path: the status, then the error's domain and code.
    // A Metal command buffer cannot be made to fail on purpose, so the handler's two reads of
    // the buffer (`status`, `error`) are the only part not run here.
    use objc2_metal::{MTLCommandBufferError as E, MTLCommandBufferStatus as S};
    // SAFETY: a constant NSString Metal exports.
    let domain = unsafe { objc2_metal::MTLCommandBufferErrorDomain };
    let error = |code: E| objc2_foundation::NSError::new(code.0 as isize, domain);
    super::completed(generation, S::Completed, None);
    super::completed(generation, S::Error, Some(&error(E::Internal)));
    assert!(crate::gpu_pick::take_lost().is_none(), "an internal error is logged, not a loss");
    super::completed(generation, S::Error, Some(&objc2_foundation::NSError::new(E::DeviceRemoved.0 as isize, objc2_foundation::ns_string!("SomeOtherDomain"))));
    assert!(crate::gpu_pick::take_lost().is_none(), "another domain's code 11 is no loss");
    super::completed(generation - 1, S::Error, Some(&error(E::DeviceRemoved)));
    assert!(crate::gpu_pick::take_lost().is_none(), "a replaced device's report is ignored");
    super::completed(generation, S::Error, Some(&error(E::DeviceRemoved)));
    let why = crate::gpu_pick::take_lost().expect("the removed device is reported lost");
    assert!(why.contains("device lost") && why.contains("Metal error 11"), "{why}");
    // The window moves onto a new device and draws again.
    crate::gpu_pick::next_generation();
    let fresh = super::MetalShared::new(crate::gpu_pick::PowerPreference::HighPerformance).unwrap();
    win.rebuild(&crate::gpu_shared::GpuShared::Metal(fresh), None).unwrap();
    win.render(&Frame { clear: [0.0, 1.0, 0.0, 1.0], fade: 1.0, ..Default::default() }, None, None).unwrap().kept.unwrap();
    let px = super::readback::read_rgba(&test_device().queue, win.offscreen_texture(), 64, 32).unwrap();
    assert_eq!(&px[0..4], &[0, 255, 0, 255]);
}

/// The loss reports are process-wide, so tests that take them run one at a time under
/// `test_gpu::LOCK`.
fn loss_reports() -> std::sync::MutexGuard<'static, ()> {
    crate::render::test_gpu::LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A Metal window whose renderer draws rows through the row renderer (`rows`) or prepares every
/// row each frame.
fn text_window(rows: bool) -> MetalWindow {
    let mut metal = metal_window(SIZE);
    metal.renderer_mut().set_row_instances(rows);
    metal
}

/// Draws `cases` in order, the state carried from case to case, and checks every screenshot.
/// Cases of the window's own size are also drawn through `render`.
fn match_in_order(metal: &mut MetalWindow, cases: &[crate::render_pixel_tests::PixelCase], tag: &str, check: &mut Check) {
    for c in cases {
        let (w, h) = c.size;
        let name = format!("{} ({tag})", c.name);
        let b = metal.capture(&c.frame, None, w, h).unwrap_or_else(|e| panic!("{name}: Metal: {e}"));
        check.pixels(&format!("{name} capture"), &b, w);
        if c.size != SIZE {
            continue;
        }
        metal.render(&c.frame, None, None).unwrap().kept.unwrap_or_else(|e| panic!("{name}: Metal render: {e}"));
        // The window's own queue: after a rebuild it is not the test device's.
        let crate::gpu_shared::GpuShared::Metal(m) = metal.shared();
        let b = super::readback::read_rgba(&m.queue, metal.offscreen_texture(), w, h).unwrap();
        check.pixels(&format!("{name} render"), &b, w);
    }
}

/// Every pixel case (baseline frames, agent screens, the 300 `cjk_flood` frames), on the row path
/// and on the full path, drawn in order on one window each.
#[test]
fn metal_matches_wgpu_on_every_pixel_case() {
    let mut check = Check::new("metal_matches_wgpu_on_every_pixel_case");
    for rows in [true, false] {
        let mut metal = text_window(rows);
        let cases = crate::render_pixel_tests::pixel_cases(metal.renderer());
        assert!(cases.len() > 300, "{} cases", cases.len());
        // Equal pictures prove nothing if neither drew the text.
        let c = cases.iter().find(|c| !c.frame.rows.is_empty()).expect("a case with text");
        let bare = Frame { rows: Vec::new(), ..c.frame.clone() };
        let mut probe = metal_window(c.size);
        probe.renderer_mut().set_row_instances(rows);
        assert_ne!(probe.capture(&c.frame, None, c.size.0, c.size.1).unwrap(), probe.capture(&bare, None, c.size.0, c.size.1).unwrap(), "{}: Metal drew no text", c.name);
        match_in_order(&mut metal, &cases, if rows { "rows" } else { "full" }, &mut check);
        if rows {
            assert!(metal.renderer().row_prepares() > 0, "the row path drew no rows");
        }
    }
    check.finish();
}

/// The flood with the atlas capped at 512: it grows from 256 once mid run, then evicts, and the
/// Metal textures follow every grow and upload.
#[test]
fn metal_matches_wgpu_through_atlas_growth() {
    let mut check = Check::new("metal_matches_wgpu_through_atlas_growth");
    for rows in [true, false] {
        let mut metal = text_window(rows);
        metal.renderer_mut().atlas().set_max_size(512);
        let cases: Vec<_> = crate::render_pixel_tests::pixel_cases(metal.renderer()).into_iter().filter(|c| c.name.starts_with("cjk_flood")).collect();
        let (grown, evicted) = (metal.renderer_mut().atlas().generation(), metal.renderer_mut().atlas().evictions());
        match_in_order(&mut metal, &cases, if rows { "rows, capped" } else { "full, capped" }, &mut check);
        assert!(metal.renderer_mut().atlas().generation() != grown, "the capped flood never grew the atlas");
        assert!(metal.renderer_mut().atlas().evictions() > evicted, "the capped flood never evicted");
    }
    check.finish();
}

/// A pane of `s` filling `size`, drawn with `r`'s cell.
fn screen_case(name: String, r: &Renderer, s: &crate::screen::Screen, size: (u32, u32)) -> crate::render_pixel_tests::PixelCase {
    let rect = rect(0.0, 0.0, size.0 as f32, size.1 as f32);
    let mut frame = Frame { clear: crate::scene::rgba(s.palette.bg, 1.0), fade: 1.0, ..Default::default() };
    let look = crate::cursor_look::CursorLook::shown(true);
    crate::scene::pane_with(&mut frame, s, rect, r.cell, true, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
    crate::render_pixel_tests::PixelCase { name, frame, size }
}

/// A screen scrolling one line at a time: the rows that only moved keep their instances (only
/// the new line is prepared), and Metal draws them where it did when recorded.
#[test]
fn metal_matches_wgpu_on_scrolled_rows() {
    let mut metal = text_window(true);
    let cell = metal.renderer().cell;
    let size = ((80.0 * cell.0).ceil() as u32, (20.0 * cell.1).ceil() as u32);
    let mut s = crate::screen::Screen::new(80, 20);
    for n in 0..20 {
        let end = if n < 19 { "\r\n" } else { "" };
        s.feed(format!("line {n:02} of the scroll test{end}").as_bytes());
    }
    let mut check = Check::new("metal_matches_wgpu_on_scrolled_rows");
    let first = screen_case("twenty rows".into(), metal.renderer(), &s, size);
    match_in_order(&mut metal, &[first], "scroll", &mut check);
    for n in 20..32 {
        let before = metal.renderer().row_prepares();
        s.feed(format!("\r\nline {n:02} of the scroll test").as_bytes());
        let c = screen_case(format!("scrolled to line {n}"), metal.renderer(), &s, size);
        match_in_order(&mut metal, &[c], "scroll", &mut check);
        let prepared = metal.renderer().row_prepares() - before;
        assert!(prepared <= 2, "scrolling one line prepared {prepared} rows");
    }
    check.finish();
}

/// A frame whose text cannot fit fails, but what it prepared first (a row's slot, its glyphs)
/// still reaches the Metal buffers with the next frame, which reuses the row.
#[test]
fn a_failed_prepare_loses_no_write_on_metal() {
    let size = (320, 120);
    let window = rect(0.0, 0.0, size.0 as f32, size.1 as f32);
    let row = |text: &str, y: f32, scale: f32| {
        let span = crate::scene::Span { text: text.into(), color: crate::palette::rgb(230, 230, 230), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        crate::scene::TextRow { x: 4.0, y, spans: vec![span].into(), clip: window, scale, face: crate::render::DEFAULT_FACE, gain: 1.0 }
    };
    let frame = |rows| Frame { clear: [0.0, 0.0, 0.0, 1.0], fade: 1.0, rows, ..Default::default() };
    let kept = row("a row prepared before the failure", 4.0, 1.0);
    let mut metal = MetalWindow::offscreen(test_device(), Renderer::cpu_only(FACE, PX), size);
    metal.renderer_mut().atlas().set_max_size(256);
    // One glyph bigger than the whole capped atlas.
    let failed = metal.capture(&frame(vec![kept.clone(), row("W", 30.0, 24.0)]), None, size.0, size.1).expect_err("the huge glyph fit");
    assert!(failed.contains("AtlasFull"), "failed for another reason: {failed}");
    assert!(metal.stale().is_none(), "a failed prepare is no Metal failure");
    let prepared = metal.renderer().row_prepares();
    let got = metal.capture(&frame(vec![kept.clone()]), None, size.0, size.1).unwrap();
    assert_eq!(metal.renderer().row_prepares(), prepared, "the row was prepared again, so this proves nothing");
    let mut check = Check::new("a_failed_prepare_loses_no_write_on_metal");
    check.pixels("after a failed frame", &got, size.0);
    check.finish();
}

/// A window moved onto a new device starts its atlas and rows over with it, and draws text as a
/// fresh window did when recorded.
#[test]
fn text_draws_the_same_after_a_rebuild() {
    let mut metal = text_window(true);
    let cases: Vec<_> = crate::render_pixel_tests::pixel_cases(metal.renderer()).into_iter().filter(|c| !c.name.starts_with("cjk_flood") || c.name.ends_with("0")).collect();
    let mut check = Check::new("text_draws_the_same_after_a_rebuild");
    match_in_order(&mut metal, &cases[..cases.len() / 2], "before", &mut check);
    let fresh = super::MetalShared::new(crate::gpu_pick::PowerPreference::HighPerformance).unwrap();
    metal.rebuild(&crate::gpu_shared::GpuShared::Metal(fresh), None).unwrap();
    assert_eq!((metal.renderer_mut().atlas().generation(), metal.renderer().row_prepares()), (0, 0), "the atlas and rows started over");
    match_in_order(&mut metal, &cases, "after", &mut check);
    check.finish();
}

/// Steady text frames (the same screen with one line changing) make no Metal buffer, texture or
/// staging chunk once the first frames sized them.
#[test]
fn steady_text_frames_make_no_buffers() {
    let mut metal = metal_window(SIZE);
    let mut s = crate::screen::Screen::new(80, 20);
    for n in 0..19 {
        s.feed(format!("steady line {n:02}\r\n").as_bytes());
    }
    let mut made = None;
    for i in 0..40 {
        s.feed(format!("\rtick {:02}", i % 10).as_bytes());
        let c = screen_case(format!("tick {i}"), metal.renderer(), &s, SIZE);
        metal.render(&c.frame, None, None).unwrap().kept.unwrap();
        // The first ten frames place every glyph the ticks use.
        if i == 10 {
            made = Some((metal.text_objects_made(), metal.staging_made()));
        }
    }
    let (objects, staging) = made.unwrap();
    assert_eq!(metal.text_objects_made(), objects, "steady frames made text buffers or textures");
    // Each offscreen frame waits for its command buffer, so the one chunk comes back every time.
    assert_eq!(metal.staging_made(), staging, "steady frames made staging chunks");
}

/// The atlas in Web color mode (color glyphs in RGBA8Unorm, not sRGB) on both sides.
#[test]
fn metal_matches_wgpu_in_web_color_mode() {
    let mut metal = text_window(true);
    metal.set_color_mode(glyphon::ColorMode::Web);
    let cases: Vec<_> = crate::render_pixel_tests::pixel_cases(metal.renderer()).into_iter().filter(|c| !c.name.starts_with("cjk_flood") || c.name.ends_with('0')).collect();
    // The mode must change something: a flood frame (it has emoji) draws otherwise in Accurate.
    let flood = cases.iter().find(|c| c.name.starts_with("cjk_flood")).expect("a flood frame");
    let mut accurate = metal_window(flood.size);
    assert_ne!(metal.capture(&flood.frame, None, flood.size.0, flood.size.1).unwrap(), accurate.capture(&flood.frame, None, flood.size.0, flood.size.1).unwrap(), "Web mode drew as Accurate");
    metal.set_color_mode(glyphon::ColorMode::Web);
    let mut check = Check::new("metal_matches_wgpu_in_web_color_mode");
    match_in_order(&mut metal, &cases, "web", &mut check);
    check.finish();
}

/// A Metal allocation that fails mid-frame (a grown atlas or row buffer, a staging chunk, a quad
/// buffer, a picture) leaves the CPU side counting changes the GPU never got: the frame is
/// skipped and reported as a lost device, and once recovery rebuilds the window both sides start
/// over and draw as recorded.
#[test]
fn a_failed_metal_allocation_starts_both_sides_over() {
    let _one = loss_reports();
    let _ = crate::gpu_pick::take_lost();
    let probe = text_window(true);
    let mut cases: Vec<_> = crate::render_pixel_tests::pixel_cases(probe.renderer()).into_iter().filter(|c| c.name.starts_with("cjk_flood")).take(40).collect();
    let size = cases[0].size;
    // Many quads grow a quad buffer. The picture frame has the text of the frame before it, so
    // its one new texture is the picture's.
    let quads = Frame { clear: [0.0, 0.0, 0.0, 1.0], fade: 1.0, quads: (0..4000).map(|k| Quad { rect: rect((k % 100) as f32 * 8.0, (k / 100) as f32 * 8.0, 6.0, 6.0), color: [0.5, 0.2, 0.9, 1.0] }).collect(), ..cases[3].frame.clone() };
    let pictured = Frame { images: vec![picture(9, rect(20.5, 30.0, 200.0, 100.0), (17, 11), [0.0, 0.0, 1.0, 1.0], false)], ..cases[5].frame.clone() };
    cases.insert(4, crate::render_pixel_tests::PixelCase { name: "many quads".into(), frame: quads, size });
    cases.insert(7, crate::render_pixel_tests::PixelCase { name: "a picture".into(), frame: pictured, size });
    assert_eq!(cases[6].frame.rows, cases[7].frame.rows);
    let mut metal = metal_window(size);
    let mut lost = Vec::new();
    let mut check = Check::new("a_failed_metal_allocation_starts_both_sides_over");
    for (i, c) in cases.iter().enumerate() {
        // The first frame's first allocation (its staging chunk), the quad frame's first (the
        // grown buffer), and the picture frame's texture.
        match i {
            0 | 4 => super::fail_allocations(1),
            7 => super::fail_textures(1),
            _ => {}
        }
        match metal.render(&c.frame, None, None) {
            Err(crate::gpu_window::RenderError::Skip) => {
                let why = crate::gpu_pick::take_lost().expect("the failure is reported as a lost device");
                assert!(why.starts_with("Metal: "), "{why}");
                if i == 7 {
                    assert!(why.contains("picture"), "not the picture's texture: {why}");
                }
                lost.push(c.name.clone());
                assert!(metal.stale().is_some());
                // As recovery does: the window rebuilt on the device, then it draws again.
                metal.rebuild(&crate::gpu_shared::GpuShared::Metal(test_device().clone()), None).unwrap();
                assert!(metal.stale().is_none());
                assert_eq!(metal.renderer_mut().atlas().generation(), 0, "the atlas started over");
                metal.render(&c.frame, None, None).unwrap().kept.unwrap();
            }
            other => other.unwrap_or_else(|_| panic!("{}: an error that is not a skipped frame", c.name)).kept.unwrap(),
        }
        super::fail_allocations(0);
        super::fail_textures(0);
        let got = super::readback::read_rgba(&test_device().queue, metal.offscreen_texture(), size.0, size.1).unwrap();
        check.pixels(&c.name, &got, size.0);
    }
    check.finish();
    assert_eq!(lost, [cases[0].name.as_str(), "many quads", "a picture"]);
    assert!(crate::gpu_pick::take_lost().is_none());
}

/// With allocations failing for good, the app's recovery (`gpu_pick::Recovery`, driven here as
/// `gpu_recovery_tick` drives it) tries to rebuild the window `MAX_TRIES` times and gives up,
/// which is when the restart banner shows; meanwhile no frame redraws. A failure again right
/// after a recovery gives up at once.
#[test]
fn a_lasting_allocation_failure_ends_in_the_restart_banner() {
    use crate::gpu_pick::{Action, Recovery, MAX_TRIES};
    use crate::gpu_window::RenderError;
    let _one = loss_reports();
    let _ = crate::gpu_pick::take_lost();
    let frame = Frame { clear: [0.0, 0.0, 0.0, 1.0], fade: 1.0, quads: vec![Quad { rect: rect(1.0, 1.0, 9.0, 9.0), color: [1.0, 0.0, 0.0, 1.0] }], ..Default::default() };
    // Every Metal allocation of this thread fails from here on.
    let mut win = metal_window((64, 32));
    super::fail_allocations(u32::MAX);
    let mut recovery = Recovery::new(1);
    let mut now = std::time::Instant::now();
    assert!(matches!(win.render(&frame, None, None), Err(RenderError::Skip)));
    recovery.lost(now);
    assert!(crate::gpu_pick::take_lost().is_some());
    let mut attempts = 0;
    loop {
        match recovery.poll(now) {
            Action::Attempt { .. } => {
                attempts += 1;
                crate::gpu_pick::next_generation();
                match win.rebuild(&crate::gpu_shared::GpuShared::Metal(test_device().clone()), None) {
                    Ok(()) => panic!("a rebuild with no allocations worked"),
                    Err(_) => recovery.failed(now),
                }
            }
            Action::WaitUntil(t) => now = t,
            Action::GaveUp => break,
            Action::Idle => panic!("recovery went idle while the window is stale"),
        }
    }
    assert_eq!(attempts, MAX_TRIES);
    // The window stays stale and skips the frame (reported as lost again) rather than looping.
    assert!(win.stale().is_some());
    assert!(matches!(win.render(&frame, None, None), Err(RenderError::Skip)));
    assert!(crate::gpu_pick::take_lost().expect("the failed text reset is reported").starts_with("Metal: "));
    super::fail_allocations(0);

    // A rebuild that works, then the same failure within a minute: recovery gives up.
    let mut win = metal_window((64, 32));
    let mut recovery = Recovery::new(1);
    let now = std::time::Instant::now();
    super::fail_allocations(1);
    let fresh = Frame { quads: vec![Quad { rect: rect(0.0, 0.0, 4.0, 4.0), color: [0.0, 1.0, 0.0, 1.0] }], ..frame.clone() };
    assert!(matches!(win.render(&fresh, None, None), Err(RenderError::Skip)));
    assert!(crate::gpu_pick::take_lost().is_some());
    recovery.lost(now);
    assert!(matches!(recovery.poll(now), Action::Attempt { .. }));
    win.rebuild(&crate::gpu_shared::GpuShared::Metal(test_device().clone()), None).unwrap();
    recovery.recovered(now);
    win.render(&frame, None, None).unwrap().kept.unwrap();
    // The staging chunk is reused now, so a new picture is what allocates.
    let pictured = Frame { images: vec![picture(11, rect(2.0, 2.0, 20.0, 10.0), (5, 3), [0.0, 0.0, 1.0, 1.0], false)], ..frame.clone() };
    super::fail_textures(1);
    assert!(matches!(win.render(&pictured, None, None), Err(RenderError::Skip)));
    super::fail_textures(0);
    assert!(crate::gpu_pick::take_lost().is_some());
    recovery.lost(now + std::time::Duration::from_secs(1));
    assert_eq!(recovery.poll(now), Action::GaveUp);
}

/// A screenshot whose texture cannot be made fails alone: it changed nothing, so no loss is
/// reported, the window is not stale, and the next frame draws as recorded.
#[test]
fn a_failed_capture_texture_is_only_an_error() {
    let _one = loss_reports();
    let _ = crate::gpu_pick::take_lost();
    let probe = text_window(true);
    let c = crate::render_pixel_tests::pixel_cases(probe.renderer()).into_iter().find(|c| !c.frame.rows.is_empty()).expect("a case with text");
    let mut metal = metal_window(c.size);
    super::fail_textures(1);
    assert!(metal.capture(&c.frame, None, c.size.0, c.size.1).is_err(), "the capture texture was made");
    super::fail_textures(0);
    assert!(crate::gpu_pick::take_lost().is_none(), "a failed screenshot was reported as a lost device");
    assert!(metal.stale().is_none());
    metal.render(&c.frame, None, None).unwrap().kept.unwrap();
    let got = super::readback::read_rgba(&test_device().queue, metal.offscreen_texture(), c.size.0, c.size.1).unwrap();
    let mut check = Check::new("a_failed_capture_texture_is_only_an_error");
    check.pixels(&c.name, &got, c.size.0);
    check.finish();
}

/// The window's layer follows its root layer's bounds and scale, as wgpu's raw-window-metal layer
/// does, and takes the drawable size it is given.
#[test]
fn the_layer_follows_its_root_layer() {
    use objc2_foundation::{NSPoint as CGPoint, NSRect as CGRect, NSSize as CGSize};
    let root = objc2_quartz_core::CALayer::new();
    root.setContentsScale(2.0);
    root.setBounds(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(300.0, 150.0)));
    let surface = super::surface::Surface::under(&root);
    assert_eq!((surface.layer.contentsScale(), surface.layer.bounds().size), (2.0, CGSize::new(300.0, 150.0)), "the first values come at once");
    root.setContentsScale(1.0);
    root.setBounds(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(200.5, 90.0)));
    assert_eq!((surface.layer.contentsScale(), surface.layer.bounds().size), (1.0, CGSize::new(200.5, 90.0)), "fractional bounds are kept");
    surface.configure(&test_device().device, (201, 90), 1.0);
    assert_eq!(surface.layer.drawableSize(), CGSize::new(201.0, 90.0));
    assert_eq!(surface.layer.contentsScale(), 1.0, "the root's scale, not the argument's, wins under a root");
}

/// Waits up to 5 s for `f`, polling (a completed handler runs on Metal's own queue, at or after
/// a wait's end).
fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !f() {
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "{what}");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// A frame with nothing on it.
fn blank() -> Frame {
    Frame { fade: 1.0, ..Default::default() }
}

/// The layer's own surfaces (macOS 14 and later): up to three are drawn into at once; a failed
/// frame gives its surface back unshown; a shown surface stays out of use until a later frame
/// replaces it as the layer's contents; one the window server still uses is never handed out; a
/// new size makes new ones.
#[test]
fn frames_go_to_the_layers_own_surfaces() {
    use super::surface::{Next, Surface, FORMAT};
    use objc2_metal::MTLCommandBuffer;
    let shared = test_device();
    let surface = Surface::contents_for_tests();
    let take = |size| match surface.next_contents(&shared.device, size, super::surface::Gamut::Srgb).unwrap() {
        Next::Contents(i, t) => Some((i, t)),
        _ => None,
    };
    let held: Vec<_> = (0..3).map(|_| take((64, 32)).expect("a free surface")).collect();
    let mut ids: Vec<usize> = held.iter().map(|(i, _)| *i).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 3);
    assert!(held.iter().all(|(_, t)| (t.width(), t.height(), t.pixelFormat()) == (64, 32, FORMAT)));
    assert!(take((64, 32)).is_none(), "all three are drawn into");
    // SAFETY: reading the layer's contents object.
    let contents = || unsafe { surface.shown_layer().contents() }.map(|c| objc2::rc::Retained::as_ptr(&c));
    let before = contents();
    let generation = crate::gpu_pick::current_generation();
    let (a, b, c) = (held[0].0, held[1].0, held[2].0);
    surface.give_back(a);
    assert_eq!(take((64, 32)).map(|(i, _)| i), Some(a), "a failed frame gives its surface back");
    assert_eq!(contents(), before, "and is not shown");
    // b shows; c, which never got a command buffer, comes back; a is still drawn into.
    let show = |i| {
        let cb = shared.command_buffer(generation).unwrap();
        surface.show(i, &cb);
        cb.commit();
        cb.waitUntilCompleted();
    };
    show(b);
    eventually("the completed frame is the layer's contents", || contents().is_some() && contents() != before);
    let first = contents();
    surface.give_back(c);
    surface.give_back(a);
    let mut free: Vec<usize> = std::iter::from_fn(|| take((64, 32)).map(|(i, _)| i)).collect();
    free.sort();
    assert_eq!(free, [a.min(c), a.max(c)], "the surface on screen stays out of use");
    // A later frame replaces it; then it is free again, and the later one is not.
    show(a);
    eventually("the later frame is the layer's contents", || contents() != first);
    surface.give_back(c);
    let mut free: Vec<usize> = std::iter::from_fn(|| take((64, 32)).map(|(i, _)| i)).collect();
    free.sort();
    assert_eq!(free, [b.min(c), b.max(c)], "the replaced surface is free, the shown one is not");
    // One the window server still holds is never handed out.
    surface.give_back(b);
    surface.give_back(c);
    surface.hold_in_server(b, true);
    let free: Vec<usize> = std::iter::from_fn(|| take((64, 32)).map(|(i, _)| i)).collect();
    assert_eq!(free, [c], "a surface the window server uses is not handed out");
    surface.hold_in_server(b, false);
    surface.give_back(c);
    assert!(take((64, 32)).is_some(), "let go, it is free again");
    let (j, t) = take((80, 40)).expect("a surface of the new size");
    assert_eq!((t.width(), t.height()), (80, 40));
    surface.give_back(j);
    // The steady frame on this path makes no Rust allocation: handing out a surface, showing it.
    let cb = shared.command_buffer(generation).unwrap();
    let (i, allocs) = crate::render_fx::counting::count(|| match surface.next_contents(&shared.device, (80, 40), super::surface::Gamut::Srgb) {
        Ok(Next::Contents(i, _)) => {
            surface.show(i, &cb);
            Some(i)
        }
        _ => None,
    });
    assert!(i.is_some());
    assert_eq!(allocs, 0, "a frame on its own surfaces allocated");
    cb.commit();
    cb.waitUntilCompleted();
}

/// A surface that cannot be made mid-frame follows the allocation rule: the frame is a lost
/// device (the app's recovery, with its tries and the restart banner), and the window draws
/// again once rebuilt.
#[test]
fn a_failed_surface_is_a_lost_device() {
    let _one = loss_reports();
    let _ = crate::gpu_pick::take_lost();
    let mut win = MetalWindow::on_contents_layer(test_device(), Renderer::cpu_only(FACE, PX), (64, 32));
    super::fail_textures(1);
    assert_eq!(win.render(&blank(), None, None).unwrap_err(), crate::gpu_window::RenderError::Skip);
    super::fail_textures(0);
    let why = crate::gpu_pick::take_lost().expect("reported as a lost device");
    assert!(why.starts_with("Metal: ") && why.contains("surface"), "{why}");
    win.rebuild(&crate::gpu_shared::GpuShared::Metal(test_device().clone()), None).unwrap();
    win.render(&blank(), None, None).unwrap().kept.unwrap();
}

/// A frame that finds no free surface is owed: the display link's next tick asks for it again,
/// with no other event, and it draws then.
#[test]
fn a_frame_with_no_free_surface_draws_on_a_later_tick() {
    let mut win = MetalWindow::on_contents_layer(test_device(), Renderer::cpu_only(FACE, PX), (64, 32));
    // The window server holds every surface, as right after each was shown, until all three
    // are made and held.
    let mut held = 0;
    let skipped = loop {
        let made = win.surface().targets_made();
        for i in held..made {
            win.surface().hold_in_server(i, true);
        }
        held = made;
        match win.render(&blank(), None, None) {
            Ok(d) => {
                d.kept.unwrap();
                assert!(held < 3, "a fourth surface");
            }
            Err(e) => break e,
        }
    };
    assert_eq!((skipped, held), (crate::gpu_window::RenderError::Skip, 3));
    assert!(win.last_acquire().dropped);
    // Every frame drawn so far is done (a later buffer on the same queue is).
    let cb = test_device().command_buffer(crate::gpu_pick::current_generation()).unwrap();
    objc2_metal::MTLCommandBuffer::commit(&*cb);
    objc2_metal::MTLCommandBuffer::waitUntilCompleted(&*cb);
    std::thread::sleep(std::time::Duration::from_millis(50));
    let none = crate::gpu_window::DisplayTick::default();
    assert_eq!(win.take_display_tick(), none, "no tick yet: nothing asks");
    for i in 0..held {
        win.surface().hold_in_server(i, false);
    }
    win.surface().tick();
    assert_eq!(win.take_display_tick(), crate::gpu_window::DisplayTick { ticked: true, owed: true }, "the tick asks for the owed frame");
    win.render(&blank(), None, None).expect("the owed frame draws").kept.unwrap();
    win.surface().tick();
    assert_eq!(win.take_display_tick(), crate::gpu_window::DisplayTick { ticked: true, owed: false }, "asked once");
}

/// A window closed while its frame is on the way: the frame's completed handler never holds
/// the layer's last reference, so the layer (and its observers on the root) go on the thread
/// that made them (`TrackingLayer`'s drop checks it).
#[test]
fn a_closed_windows_layer_goes_on_its_own_thread() {
    use objc2_metal::MTLCommandBuffer;
    let shared = test_device();
    for _ in 0..20 {
        let mut win = MetalWindow::on_contents_layer(shared, Renderer::cpu_only(FACE, PX), (64, 32));
        win.render(&blank(), None, None).unwrap().kept.unwrap();
        drop(win);
    }
    // Every handler has run once a later buffer on the same queue is done, and some time after.
    let cb = shared.command_buffer(crate::gpu_pick::current_generation()).unwrap();
    cb.commit();
    cb.waitUntilCompleted();
    std::thread::sleep(std::time::Duration::from_millis(100));
}

/// A drawable window (egui, macOS before 14) closed with a presented frame on the way: the
/// drawable may let go of the layer last, on another thread, but the root's observers are gone
/// on the window's own thread first (`TrackingLayer`'s drop checks that).
#[test]
fn a_closed_drawable_layer_goes_on_its_own_thread() {
    use objc2_metal::{MTLCommandBuffer, MTLDrawable};
    let shared = test_device();
    let root = objc2_quartz_core::CALayer::new();
    for _ in 0..5 {
        let surface = super::surface::Surface::under(&root);
        surface.configure(&shared.device, (64, 32), 1.0);
        let super::surface::Next::Drawable(d, ..) = surface.next() else { panic!("a drawable") };
        let cb = shared.command_buffer(crate::gpu_pick::current_generation()).unwrap();
        cb.presentDrawable(objc2::runtime::ProtocolObject::<dyn MTLDrawable>::from_ref(&*d));
        cb.commit();
        drop(d);
        drop(surface);
        cb.waitUntilCompleted();
    }
    // Whatever still holds the layers lets go meanwhile.
    std::thread::sleep(std::time::Duration::from_millis(500));
}

/// The own surfaces show on a plain layer, never on the CAMetalLayer (whose contents are its own:
/// setting them is undefined behavior). The plain layer follows its root's bounds and scale and
/// is opaque, as the CAMetalLayer was in its place.
#[test]
fn own_surfaces_show_on_a_plain_layer() {
    use objc2::ClassType;
    use objc2_foundation::{NSPoint as CGPoint, NSRect as CGRect, NSSize as CGSize};
    let mut win = MetalWindow::on_contents_layer(test_device(), Renderer::cpu_only(FACE, PX), (64, 32));
    let shown = win.surface().shown_layer();
    // SAFETY: a class check.
    let metal: bool = unsafe { objc2::msg_send![shown, isKindOfClass: objc2_quartz_core::CAMetalLayer::class()] };
    assert!(!metal, "a plain layer");
    assert!(shown.isOpaque());
    let root = shown.superlayer().expect("in the tree");
    root.setContentsScale(2.0);
    root.setBounds(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(32.5, 16.0)));
    assert_eq!((shown.contentsScale(), shown.bounds().size), (2.0, CGSize::new(32.5, 16.0)));
    assert!(win.layer().superlayer().is_none(), "the CAMetalLayer is in no tree");
    // SAFETY: reading the layers' contents objects.
    let metal_layer = objc2::Message::retain(win.layer());
    let metal = || unsafe { metal_layer.contents() }.map(|c| objc2::rc::Retained::as_ptr(&c));
    let before = metal();
    win.render(&blank(), None, None).unwrap().kept.unwrap();
    eventually("the frame is the plain layer's contents", || unsafe { win.surface().shown_layer().contents() }.is_some());
    assert_eq!(metal(), before, "the CAMetalLayer's contents are left alone");
}

/// Steady frames reuse their staging chunks: no new Metal buffer per frame.
#[test]
fn steady_frames_make_no_staging_buffers() {
    let mut win = metal_window((320, 200));
    for i in 0..30 {
        let c = (i % 7) as f32 / 7.0;
        let frame = Frame { fade: 1.0, quads: (0..40).map(|k| Quad { rect: rect(k as f32 * 7.0, 10.0, 6.0, 6.0 + i as f32), color: [c, 0.5, 1.0 - c, 1.0] }).collect(), ..Default::default() };
        win.render(&frame, None, None).unwrap().kept.unwrap();
    }
    // A chunk is free again once its command buffer completed; a frame or two may still hold one.
    assert!(win.staging_made() <= 3, "{} staging buffers for 30 frames", win.staging_made());
}

/// The Metal window's pixels as its last `render` left them.
fn metal_pixels(m: &MetalWindow) -> Vec<u8> {
    let crate::gpu_shared::GpuShared::Metal(shared) = m.shared();
    let t = m.offscreen_texture();
    super::readback::read_rgba(&shared.queue, t, t.width() as u32, t.height() as u32).unwrap()
}

/// A window at `size` with `compiled` as its effect over `terms`.
fn effect_window(size: (u32, u32), compiled: &[crate::render_fx::Compiled], terms: crate::render_fx::RegionTerms) -> MetalWindow {
    let mut metal = metal_window(size);
    metal.set_effect(Some(compiled.to_vec()), terms).unwrap();
    metal
}

/// Draws `steps` as the app does (`render` with the frame's region, the scene kept unless the
/// frame is built, `keep_output` from its own region, a frame the chain can leave out left out)
/// and checks every frame and the chain's state after it. The scene switches to
/// `changed` and back on each built frame. Returns how many frames shaded only their region.
fn match_effect_frames(metal: &mut MetalWindow, frame: &Frame, changed: Option<&Frame>, steps: &[crate::render::tests::RegionStep], name: &str, check: &mut Check) -> usize {
    let mut showing = frame;
    let mut regions = 0;
    for st in steps {
        if st.switch {
            showing = if std::ptr::eq(showing, frame) { changed.unwrap_or(frame) } else { frame };
        }
        let fx = || crate::gpu_window::FxFrame { uniforms: &st.u, region: Some(&st.both), same_scene: !st.built, keep_output: st.both.own.is_some() };
        if metal.skip_if_still(&st.u, !st.built) {
            check.text(&format!("{name} {} ms still", st.ms), "still".into());
            continue;
        }
        metal.render(showing, Some(fx()), None).unwrap().kept.unwrap();
        check.pixels(&format!("{name} {} ms", st.ms), &metal_pixels(metal), metal.size().0);
        let b = metal.chain().expect("a Metal chain");
        check.text(&format!("{name} {} ms state", st.ms), format!("shaded region {}, frame kept {}", b.shaded_region(), b.frame_kept()));
        regions += usize::from(b.shaded_region());
    }
    let b = metal.chain().unwrap();
    check.text(&format!("{name} counts"), format!("uniform writes {}, kept outputs made {}, skips {}", b.uniform_writes(), b.kept_made(), b.skips()));
    regions
}

/// Every shipped plugin on Metal against the stored frames, through the region tests' timeline
/// (`region_timeline`): the events timeline on one agent screen, and the same with every third
/// frame drawn anew over the next screen's rows on another, Live Lines on for every other plugin.
/// Every frame is byte-equal, the chains shade the same region frames, and a screenshot through
/// the effect (each window's own capture chain) is equal too and differs from the plain picture.
#[test]
fn metal_effects_match_wgpu_for_every_plugin() {
    use crate::render::tests::{agent_frame, preset_of, region_timeline, with_rows_of, Plan, AGENT_SCREENS};
    let plugins: Vec<_> = crate::render_fx::discover(None).0.into_iter().filter(|p| p.builtin()).collect();
    assert_eq!(plugins.len(), 13);
    let probe = metal_window(SIZE);
    let mut check = Check::new("metal_effects_match_wgpu_for_every_plugin");
    let mut regions = 0;
    for (i, p) in plugins.iter().enumerate() {
        let live_lines = i % 2 == 1;
        let compiled = p.compile_with(&[("LINE_EFFECT", live_lines)]).unwrap();
        let terms = crate::render_fx::chain_region(&[&p.manifest]);
        let preset = preset_of(p);
        let screens = [AGENT_SCREENS[i % AGENT_SCREENS.len()], AGENT_SCREENS[(i + 7) % AGENT_SCREENS.len()]];
        for (k, screen) in screens.iter().enumerate() {
            let (frame, size, bg) = agent_frame(probe.renderer(), screen, preset);
            let next = agent_frame(probe.renderer(), AGENT_SCREENS[(i + 8) % AGENT_SCREENS.len()], preset).0;
            let changed = with_rows_of(&frame, &next, probe.renderer().cell.1);
            let plan = if k == 0 { Plan { events: true, hold: 1000, every: 50, ..Default::default() } } else { Plan { events: true, hold: 500, every: 50, built: 3, ..Default::default() } };
            let steps = region_timeline(probe.renderer().cell, terms.as_deref().expect("a region"), &frame, size, bg, preset, live_lines, &plan);
            let mut metal = effect_window(size, &compiled, terms.clone());
            let name = format!("{} {screen}{}", p.id, if k == 0 { "" } else { " built" });
            regions += match_effect_frames(&mut metal, &frame, Some(&changed), &steps, &name, &mut check);
            // A screenshot shows the effect as the screen does: one taken while an event's look
            // runs full screen.
            let st = steps.iter().find(|st| st.ms > 0 && st.both.with_last.is_none()).unwrap_or(steps.last().unwrap());
            let fx = || Some(crate::gpu_window::FxFrame { uniforms: &st.u, region: None, same_scene: false, keep_output: false });
            let shot = metal.capture(&frame, fx(), size.0, size.1).unwrap();
            check.pixels(&format!("{name} capture"), &shot, size.0);
            assert_ne!(shot, metal.capture(&frame, None, size.0, size.1).unwrap(), "{name}: the effect changed nothing");
        }
    }
    assert!(regions > 0, "no frame shaded only its region");
    check.finish();
}

/// Effect frames that only animate make no Metal buffer, texture, view or staging chunk once the
/// first frames sized them: the chain reuses its textures, uniform buffers, drawable views and
/// staging, with region terms and without.
#[test]
fn steady_effect_frames_make_no_metal_objects() {
    use crate::render::tests::{agent_frame, preset_of, region_timeline, Plan};
    let p = crate::render_fx::discover(None).0.into_iter().find(|p| p.id == "lightning").expect("lightning");
    let probe = metal_window(SIZE);
    let preset = preset_of(&p);
    let (frame, size, bg) = agent_frame(probe.renderer(), "codex", preset);
    let terms = crate::render_fx::chain_region(&[&p.manifest]);
    let mut metal = metal_window(size);
    metal.set_effect(Some(p.compile().unwrap()), terms.clone()).unwrap();
    let steps = region_timeline(probe.renderer().cell, terms.as_deref().unwrap(), &frame, size, bg, preset, false, &Plan { hold: 2000, ..Default::default() });
    let made = |m: &MetalWindow| (m.chain().unwrap().objects_made(), m.staging_made(), m.text_objects_made());
    let mut after = None;
    for (n, st) in steps.iter().enumerate() {
        let fx = crate::gpu_window::FxFrame { uniforms: &st.u, region: Some(&st.both), same_scene: !st.built, keep_output: st.both.own.is_some() };
        metal.render(&frame, Some(fx), None).unwrap().kept.unwrap();
        if n == 2 {
            after = Some(made(&metal));
        }
    }
    assert!(steps.len() > 30);
    assert_eq!(made(&metal), after.unwrap(), "animation frames made Metal objects");
    assert!(metal.chain().unwrap().uniform_writes() as usize >= steps.len(), "every frame wrote its clock");
    // A plugin with no region terms writes the drawable directly every frame, through the
    // drawable's own non-sRGB view, made once per drawable.
    let mut plain = metal_window(size);
    plain.set_effect(Some(vec![crate::render_fx::compile_named("ripple.wgsl", USER_WGSL).unwrap()]), None).unwrap();
    for (n, st) in steps.iter().enumerate() {
        let fx = crate::gpu_window::FxFrame { uniforms: &st.u, region: None, same_scene: n > 0, keep_output: false };
        plain.render(&frame, Some(fx), None).unwrap().kept.unwrap();
        if n == 2 {
            after = Some(made(&plain));
        }
    }
    assert_eq!(made(&plain), after.unwrap(), "regionless frames made Metal objects or views");
    assert!(!plain.chain().unwrap().shaded_region());
}

/// User plugin folders, each (id, files as name and text), in a temp folder of their own.
fn user_plugins(tag: &str, plugins: &[(&str, &[(&str, &str)])]) -> crate::test_tmp::TempDir {
    let dir = crate::test_tmp::TempDir::new(tag);
    for (id, files) in plugins {
        std::fs::create_dir_all(dir.file(id)).unwrap();
        for (name, text) in *files {
            std::fs::write(dir.file(id).join(name), text).unwrap();
        }
    }
    dir
}

/// `App::fx_sync`'s build for one window (`gpu_window::build_effects`), no switches set: the
/// errors, whether the effect runs and its region terms.
fn sync_effects(win: &mut WindowGpu, wanted: &[&str], user: &std::path::Path) -> (Vec<String>, bool, crate::render_fx::RegionTerms) {
    let (plugins, _) = crate::render_fx::discover(Some(user));
    let ids: Vec<String> = wanted.iter().map(|s| s.to_string()).collect();
    let built = crate::gpu_window::build_effects(win, &plugins, &ids, &[]);
    (built.errors, built.active, built.terms)
}

fn metal_of(win: &WindowGpu) -> &MetalWindow {
    let WindowGpu::Metal(m) = win;
    m
}

const BROKEN_GLSL: &str = "// A user's effect with a mistake on line 7.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec4 c = texture(iChannel0, uv);
    float glow = 0.5 + 0.5 * sin(iTime);
    c.rgb *= glow;
    c.rgb += no_such_value;
    fragColor = c;
}
";

/// A user GLSL plugin with an error on line 7 reports the same text and line on both backends,
/// and the window keeps drawing: alone it leaves no effect (the plain picture), beside a good
/// plugin the good one still runs, equal on both.
#[test]
fn a_bad_plugin_reports_the_same_error_on_metal() {
    let dir = user_plugins("bad", &[("broken", &[("plugin.toml", "name = \"Broken\"\nshaders = [\"broken.glsl\"]\nanimation = \"always\"\n"), ("broken.glsl", BROKEN_GLSL)])]);
    let probe = metal_window(SIZE);
    let (frame, size, bg) = crate::render::tests::agent_frame(probe.renderer(), "codex", [255, 128, 0]);
    let mut metal = WindowGpu::Metal(metal_window(size));
    let mut check = Check::new("a_bad_plugin_reports_the_same_error_on_metal");
    for wanted in [&["broken"][..], &["broken", "aurora"][..]] {
        let (a, a_active, terms) = sync_effects(&mut metal, wanted, &dir);
        check.text(&format!("{wanted:?} errors"), format!("{a:?}, active {a_active}"));
        assert_eq!(a.len(), 1, "{a:?}");
        assert!(a[0].starts_with("Broken (broken.glsl):\nline 7: "), "{}", a[0]);
        assert_eq!(a_active, wanted.len() > 1);
        let u = {
            let mut u = crate::render_fx::Uniforms::default();
            let mut clock = crate::render_fx::Clock::default();
            let t0 = std::time::Instant::now();
            clock.frame(&mut u, t0, size, frame.fx.as_ref().and_then(|f| f.cursor), true);
            clock.frame(&mut u, t0 + std::time::Duration::from_millis(400), size, frame.fx.as_ref().and_then(|f| f.cursor), true);
            u.background = [bg.r as f32 / 255.0, bg.g as f32 / 255.0, bg.b as f32 / 255.0];
            u
        };
        // As the app: the effect frame only while one runs.
        let fx = || a_active.then(|| crate::gpu_window::FxFrame { uniforms: &u, region: None, same_scene: false, keep_output: terms.is_some() });
        metal.render(&frame, fx(), None).unwrap().kept.unwrap();
        let got = metal_pixels(metal_of(&metal));
        check.pixels(&format!("{wanted:?}"), &got, size.0);
        let plain = metal.capture(&frame, None, size.0, size.1).unwrap();
        assert_eq!(got == plain, !a_active, "{wanted:?}: an effect ran {}", a_active);
    }
    check.finish();
}

const USER_WGSL: &str = "
struct Globals {
    iResolution: vec3<f32>,
    iTime: f32,
}
@group(0) @binding(0) var screen: texture_2d<f32>;
@group(0) @binding(1) var<uniform> g: Globals;
@group(0) @binding(2) var smp: sampler;

@fragment
fn fs_main(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = p.xy / g.iResolution.xy;
    let c = textureSampleLevel(screen, smp, uv + vec2<f32>(0.003 * sin(g.iTime * 3.0 + uv.y * 40.0), 0.0), 0.0);
    let wave = 0.5 + 0.5 * sin(g.iTime * 2.0 + uv.x * 12.0);
    return vec4<f32>(mix(c.rgb, vec3<f32>(1.0) - c.rgb, 0.35 * wave), 0.25);
}
";

/// A user WGSL plugin (its own uniform struct, the same bindings) runs on Metal over the region
/// timeline: every frame byte-equal with the stored ones, and the effect shows.
#[test]
fn a_user_wgsl_plugin_runs_on_metal() {
    use crate::render::tests::{agent_frame, region_timeline, Plan};
    let dir = user_plugins("wgsl", &[("ripple", &[("plugin.toml", "name = \"Ripple\"\nshaders = [\"ripple.wgsl\"]\nanimation = \"always\"\nregion = [\"cursor:3\"]\n"), ("ripple.wgsl", USER_WGSL)])]);
    let probe = metal_window(SIZE);
    let (frame, size, bg) = agent_frame(probe.renderer(), "hermes", [200, 80, 255]);
    let mut metal = WindowGpu::Metal(metal_window(size));
    let (a, active, terms) = sync_effects(&mut metal, &["ripple"], &dir);
    assert!(a.is_empty() && active, "{a:?}");
    let steps = region_timeline(probe.renderer().cell, terms.as_deref().unwrap(), &frame, size, bg, [200, 80, 255], false, &Plan { events: true, hold: 300, every: 50, ..Default::default() });
    let WindowGpu::Metal(mut m) = metal;
    let mut check = Check::new("a_user_wgsl_plugin_runs_on_metal");
    match_effect_frames(&mut m, &frame, None, &steps, "ripple", &mut check);
    assert_ne!(metal_pixels(&m), m.capture(&frame, None, size.0, size.1).unwrap(), "the effect changed nothing");
    check.finish();
}

/// An effect texture that cannot be made mid-frame follows the allocation rule: the frame is
/// skipped and reported as a lost device; once rebuilt (and the effect built again, as the app
/// does) the window draws as recorded. A screenshot chain's texture failing is only an error.
#[test]
fn a_failed_effect_allocation_is_a_lost_device() {
    use crate::render::tests::{agent_frame, preset_of, region_timeline, Plan};
    let _one = loss_reports();
    let _ = crate::gpu_pick::take_lost();
    let p = crate::render_fx::discover(None).0.into_iter().find(|p| p.id == "neon").expect("neon");
    let probe = metal_window(SIZE);
    let preset = preset_of(&p);
    let (frame, size, bg) = agent_frame(probe.renderer(), "opencode", preset);
    let compiled = p.compile().unwrap();
    let terms = crate::render_fx::chain_region(&[&p.manifest]);
    let mut metal = effect_window(size, &compiled, terms.clone());
    let steps = region_timeline(probe.renderer().cell, terms.as_deref().unwrap(), &frame, size, bg, preset, false, &Plan { hold: 400, ..Default::default() });
    let st = &steps[0];
    let fx = || Some(crate::gpu_window::FxFrame { uniforms: &st.u, region: Some(&st.both), same_scene: false, keep_output: st.both.own.is_some() });
    // The frame's first texture is the chain's frame texture.
    super::fail_textures(1);
    assert_eq!(metal.render(&frame, fx(), None).unwrap_err(), crate::gpu_window::RenderError::Skip);
    super::fail_textures(0);
    let why = crate::gpu_pick::take_lost().expect("reported as a lost device");
    assert!(why.starts_with("Metal: ") && why.contains("effect"), "{why}");
    metal.rebuild(&crate::gpu_shared::GpuShared::Metal(test_device().clone()), None).unwrap();
    assert!(metal.chain().is_none(), "a rebuilt window builds its effect again");
    metal.set_effect(Some(compiled.clone()), terms.clone()).unwrap();
    let mut check = Check::new("a_failed_effect_allocation_is_a_lost_device");
    match_effect_frames(&mut metal, &frame, None, &steps, "neon after a lost frame", &mut check);
    // A screenshot's own chain: only an error, and the live chain draws on.
    let mut fresh = metal_window(size);
    fresh.set_effect(Some(compiled), terms).unwrap();
    // The screenshot's own texture first, then the capture chain's frame texture.
    super::fail_textures_after(1, 1);
    let e = fresh.capture(&frame, fx(), size.0, size.1).expect_err("the capture chain's texture was made");
    assert!(e.contains("effect texture"), "failed for another reason: {e}");
    super::fail_textures(0);
    assert!(crate::gpu_pick::take_lost().is_none(), "a failed screenshot was reported as a lost device");
    assert!(fresh.stale().is_none());
    let shot = fresh.capture(&frame, fx(), size.0, size.1).unwrap();
    check.pixels("capture after a failed one", &shot, size.0);
    check.finish();
}

/// One egui frame, tessellated once: what both painters get.
struct EguiFrame {
    name: String,
    jobs: Vec<egui::ClippedPrimitive>,
    deltas: egui::TexturesDelta,
    size: [u32; 2],
    ppp: f32,
}

impl Drop for EguiFrame {
    fn drop(&mut self) {
        // Both painters took them; egui's debug build checks no delta is dropped unhandled.
        self.deltas.clear();
    }
}

/// `frames` frames of `ui` on a new context of `points` at `ppp` pixels per point, run and
/// tessellated as `EguiHost::paint_with` runs them.
fn egui_frames(name: &str, points: (f32, f32), ppp: f32, dark: bool, frames: usize, setup: impl FnOnce(&egui::Context), mut ui: impl FnMut(&mut egui::Ui, usize)) -> Vec<EguiFrame> {
    let ctx = egui::Context::default();
    crate::egui_host::install_menu_fonts(&ctx);
    ctx.set_visuals(if dark { egui::Visuals::dark() } else { egui::Visuals::light() });
    setup(&ctx);
    let size = [(points.0 * ppp).round() as u32, (points.1 * ppp).round() as u32];
    (0..frames)
        .map(|n| {
            let mut input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(points.0, points.1))), time: Some(n as f64 / 60.0), max_texture_side: Some(super::MAX_TEXTURE_SIDE as usize), ..Default::default() };
            input.viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo { native_pixels_per_point: Some(ppp), ..Default::default() });
            // The pointer over the window, so hover looks are drawn too.
            input.events.push(egui::Event::PointerMoved(egui::pos2(points.0 * 0.3, points.1 * 0.2)));
            let out = ctx.run_ui(input, |u| ui(u, n));
            assert_eq!(out.pixels_per_point, ppp);
            let jobs = ctx.tessellate(out.shapes, out.pixels_per_point);
            EguiFrame { name: format!("{name} {n}"), jobs, deltas: out.textures_delta, size, ppp }
        })
        .collect()
}

/// A Settings page: tabs, a profile list, and a column of real setting controls (switches,
/// numbers, sliders, choices, colors, text), on a Retina scale. The second frame turns the page,
/// so new glyphs reach the font atlas as a partial update.
fn settings_frames() -> Vec<EguiFrame> {
    let mut profile = crate::profile::Profile::new("Default");
    let wanted = |s: &&crate::schema::Setting| matches!(s.kind, crate::schema::Kind::Bool | crate::schema::Kind::Int | crate::schema::Kind::Float | crate::schema::Kind::Enum | crate::schema::Kind::Color | crate::schema::Kind::String);
    let settings: Vec<&crate::schema::Setting> = crate::schema::profile().iter().filter(wanted).collect();
    assert!(settings.len() > 60, "{} settings", settings.len());
    egui_frames("settings", (980.0, 720.0), 2.0, true, 3, crate::settings_keys::add_icon_font, move |ui, n| {
        egui::Panel::top("tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                for (i, t) in ["General", "Appearance", "Profiles", "Keys", "Arrangements", "Pointer", "Advanced"].iter().enumerate() {
                    let _ = ui.selectable_label(i == 2, *t);
                }
            });
        });
        egui::Panel::left("profiles").show(ui, |ui| {
            for p in ["Default", "Work \u{2318}", "SSH box", "Late night"] {
                let _ = ui.selectable_label(p == "Default", p);
            }
        });
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                let page = if n == 0 { &settings[..30] } else { &settings[30..60] };
                for s in page {
                    crate::settings_ui::control(ui, &mut profile, s, true);
                }
            });
        });
    })
}

/// An alert: its frame, text, a checkbox and buttons, at 1x, in the light look.
fn prompt_frames() -> Vec<EguiFrame> {
    let mut remember = false;
    egui_frames("prompt", (480.0, 220.0), 1.0, false, 2, |_| {}, move |ui, _| {
        let _ = crate::dialog_frame::show(ui, "Termurion", crate::dialog_frame::OWN_FRAME, crate::dialog_frame::FIT, &mut |ui| {
            ui.label("Close this window? The session \u{201c}zsh\u{201d} is still running a job (cargo test).");
            ui.checkbox(&mut remember, "Remember my choice");
            ui.horizontal(|ui| {
                let _ = ui.button("Cancel");
                let _ = ui.button("Close");
            });
        });
    })
}

/// A popover at a fractional scale: two columns of text clipped by a scroll area, and pictures
/// with every filter and wrap mode, stretched past their edges. The last frame drops one
/// picture, so its texture is freed.
fn popover_frames() -> Vec<EguiFrame> {
    use egui::{TextureFilter as F, TextureOptions, TextureWrapMode as W};
    let image = |w: usize, h: usize| egui::ColorImage::from_rgba_unmultiplied([w, h], &(0..w * h).flat_map(|i| [(i * 37 % 256) as u8, (i * 91 % 256) as u8, (255 - i * 13 % 256) as u8, (128 + i * 7 % 128) as u8]).collect::<Vec<u8>>());
    let mut pictures: Vec<egui::TextureHandle> = Vec::new();
    let opts = [
        TextureOptions { magnification: F::Nearest, minification: F::Nearest, wrap_mode: W::Repeat, mipmap_mode: None },
        TextureOptions { magnification: F::Linear, minification: F::Linear, wrap_mode: W::MirroredRepeat, mipmap_mode: None },
        TextureOptions { magnification: F::Linear, minification: F::Nearest, wrap_mode: W::ClampToEdge, mipmap_mode: None },
    ];
    egui_frames("popover", (320.0, 180.0), 1.5, true, 3, |_| {}, move |ui, n| {
        if pictures.is_empty() {
            pictures = opts.iter().enumerate().map(|(i, o)| ui.ctx().load_texture(format!("picture {i}"), image(7 + i * 5, 5 + i * 3), *o)).collect();
        }
        if n == 2 {
            pictures.truncate(2);
        }
        egui::ScrollArea::vertical().max_height(70.3).show(ui, |ui| {
            egui::Grid::new("info").num_columns(2).show(ui, |ui| {
                for (k, v) in [("Command", "cargo test --lib"), ("Directory", "~/src/termurion"), ("Started", "12:04:31"), ("Exit status", "running"), ("PID", "41377")] {
                    ui.label(k);
                    ui.label(v);
                    ui.end_row();
                }
            });
        });
        ui.horizontal(|ui| {
            for p in &pictures {
                ui.add(egui::Image::new(p).fit_to_exact_size(egui::vec2(61.3, 33.7)).uv(egui::Rect::from_min_max(egui::pos2(-0.4, -0.2), egui::pos2(1.7, 1.3))));
            }
        });
    })
}

/// `EguiPainter` on the Metal device, into a fresh texture per frame.
fn metal_egui(painter: &mut super::EguiPainter, f: &EguiFrame) -> Result<Vec<u8>, String> {
    let t = super::egui_painter::offscreen_target(&test_device().device, (f.size[0], f.size[1]))?;
    metal_egui_into(painter, f, &t)
}

fn metal_egui_into(painter: &mut super::EguiPainter, f: &EguiFrame, t: &objc2::runtime::ProtocolObject<dyn MTLTexture>) -> Result<Vec<u8>, String> {
    let dev = test_device();
    painter.paint(dev, super::egui_painter::Target::Texture(t), &f.jobs, &f.deltas, super::egui_painter::ScreenDescriptor { size_in_pixels: f.size, pixels_per_point: f.ppp })?;
    super::readback::read_rgba(&dev.queue, t, t.width() as u32, t.height() as u32)
}

/// The Settings window, a prompt and a popover, each frame tessellated once and painted by
/// `EguiPainter`: equal bytes with the stored frames (recorded equal to egui-wgpu's).
#[test]
fn metal_egui_matches_wgpu() {
    let mut check = Check::new("metal_egui_matches_wgpu");
    let popover = popover_frames();
    assert!(popover.iter().any(|f| f.deltas.free.len() == 1), "the dropped picture is freed");
    for frames in [settings_frames(), prompt_frames(), popover] {
        let mut painter = super::EguiPainter::new(&test_device().device).unwrap();
        for f in &frames {
            assert!(!f.jobs.is_empty(), "{}: nothing drawn", f.name);
            let b = metal_egui(&mut painter, f).unwrap_or_else(|e| panic!("{}: {e}", f.name));
            assert!(b.chunks(4).any(|p| p[..3] != [0, 0, 0]), "{}: a black picture", f.name);
            check.pixels(&f.name, &b, f.size[0]);
        }
        // The first frame uploads the font atlas whole; the later ones grew it in place.
        assert!(frames[0].deltas.set.values().flatten().any(|d| d.pos.is_none()));
    }
    check.finish();
}

/// With no terminal window open, the app keeps the device the last one drew on (`prefs_gpu`):
/// on macOS that is the Metal device, and an egui window opens and paints on it with no wgpu
/// device made for it.
#[test]
fn egui_opens_with_no_terminal_window() {
    // As the last window's close keeps it: `self.prefs_gpu = self.gpu.as_ref().map(Gpu::shared)`.
    let app = include_str!("../app/mod.rs");
    assert!(app.contains("self.prefs_gpu = self.gpu.as_ref().map(Gpu::shared);"));
    let win = WindowGpu::Metal(metal_window((64, 32)));
    let prefs = win.shared();
    drop(win);
    let crate::gpu_shared::GpuShared::Metal(m) = &prefs;
    // Settings opens on `prefs_gpu`, and `EguiHost` opens a Metal canvas for a Metal device.
    assert!(app.contains(".or_else(|| self.prefs_gpu.clone())"));
    let host = include_str!("../egui_host.rs").split("#[cfg(test)]").next().unwrap();
    assert!(host.contains("GpuShared::Metal(m) => (Canvas::Metal(crate::metal_backend::EguiCanvas::open(&window, m)?)"));
    assert!(!host.contains("for_egui") && !include_str!("mod.rs").contains("fn egui_wgpu"), "no wgpu device for the egui windows");
    let frames = prompt_frames();
    let mut canvas = super::EguiCanvas::offscreen(m, (frames[0].size[0], frames[0].size[1])).unwrap();
    for f in &frames {
        assert_eq!(canvas.paint(&f.jobs, &f.deltas, f.ppp), super::egui_painter::Shown::Drawn, "{}", f.name);
    }
    let px = canvas.pixels();
    assert_eq!(px.len(), (frames[0].size[0] * frames[0].size[1] * 4) as usize);
    // The light dialog's panel, not the black clear.
    assert!(px.chunks(4).filter(|p| p[0] > 200).count() > px.len() / 8, "the prompt did not paint");
}

/// Make Screenshot's drawing (`App::render_lines`) on both backends: several batches, a
/// background image laid over the whole picture, the cursor, and color text.
#[test]
fn screenshot_matches_wgpu() {
    let mut metal = WindowGpu::Metal(text_window(true));
    let cell = metal.renderer().cell;
    let mut s = crate::screen::Screen::new(60, 24);
    for n in 0..620 {
        s.feed(format!("\x1b[3{}mline {n:03}\x1b[0m of the \x1b[1mscreenshot\x1b[0m test \u{4e2d}\u{6587}\r\n", n % 8).as_bytes());
    }
    s.feed(b"$ ls");
    let px: Vec<u8> = (0..13 * 9).flat_map(|i| [(i * 29 % 256) as u8, (i * 53 % 256) as u8, 200, 255]).collect();
    let image = Arc::new(crate::bgimage::Loaded { path: "shot.png".into(), key: 77, size: (13, 9), rgba: Arc::new(px) });
    let look = crate::app::LinesLook { cell, face: crate::render::DEFAULT_FACE, pad: 5.0, background: Some((image, crate::bgimage::Mode::Tile, 0.4)), draw: Default::default() };
    use alacritty_terminal::grid::Dimensions;
    let last = s.term().grid().history_size() + s.term().grid().screen_lines() - 1;
    let max_rows = ((8192.0 / cell.1).floor() as usize).clamp(1, 1000);
    assert!(last + 1 > max_rows, "one batch only: {} lines, {max_rows} a batch", last + 1);
    let mut check = Check::new("screenshot_matches_wgpu");
    for (first, cursor) in [(0, true), (last - 30, false)] {
        let (w, h, b) = crate::app::draw_lines(&mut metal, &look, &s, first, last, cursor, None).unwrap();
        assert_eq!(b.len(), (w * h * 4) as usize);
        check.pixels(&format!("screenshot from line {first}"), &b, w);
    }
    check.finish();
}

/// An unchanged egui frame on Metal makes nothing: the vertex and index buffers, the textures and
/// the staging chunks are reused.
#[test]
fn steady_egui_frames_make_no_metal_objects() {
    let frames = egui_frames("steady", (400.0, 300.0), 2.0, true, 40, |_| {}, |ui, _| {
        ui.heading("Profiles");
        for i in 0..40 {
            ui.label(format!("row {i}: a line of text that repeats every frame"));
        }
    });
    let mut painter = super::EguiPainter::new(&test_device().device).unwrap();
    let mut made = Vec::new();
    for f in &frames {
        metal_egui(&mut painter, f).unwrap();
        made.push(painter.objects_made());
    }
    assert!(frames[5..].iter().all(|f| f.deltas.is_empty()), "the frames change no texture");
    assert!(made.iter().all(|m| m.0 == made[0].0), "textures or buffers made after the first frame: {made:?}");
    // A chunk is free again once its command buffer completed; a frame or two may still hold one.
    assert!(made[39].1 <= 3, "{} staging chunks for 40 frames", made[39].1);
}

/// A Metal allocation that fails in an egui frame (a texture upload, a staging chunk) skips the
/// frame and is reported as a lost device; the texture changes wait, and the next frame draws
/// as stored.
#[test]
fn a_failed_egui_allocation_is_a_lost_device() {
    let _one = loss_reports();
    let _ = crate::gpu_pick::take_lost();
    let frames = popover_frames();
    let mut painter = super::EguiPainter::new(&test_device().device).unwrap();
    let target = |f: &EguiFrame| super::egui_painter::offscreen_target(&test_device().device, (f.size[0], f.size[1])).unwrap();
    // The first frame's first egui texture fails, then the second frame's first allocation.
    let t = target(&frames[0]);
    super::fail_textures(1);
    let err = metal_egui_into(&mut painter, &frames[0], &t).unwrap_err();
    super::fail_textures(0);
    assert!(err.contains("egui"), "{err}");
    let why = crate::gpu_pick::take_lost().expect("reported as a lost device");
    assert!(why.starts_with("Metal: ") && why.contains("egui"), "{why}");
    assert!(painter.pending() > 0, "the texture changes wait");
    let t = target(&frames[1]);
    super::fail_allocations(1);
    assert!(metal_egui_into(&mut painter, &frames[1], &t).is_err());
    super::fail_allocations(0);
    assert!(crate::gpu_pick::take_lost().is_some());
    // Both frames' changes go through with the next one, which then matches the stored frame.
    let mut check = Check::new("a_failed_egui_allocation_is_a_lost_device");
    let got = metal_egui(&mut painter, &frames[2]).unwrap();
    assert_eq!(painter.pending(), 0);
    check.pixels("after the failures", &got, frames[2].size[0]);
    check.finish();
    assert!(crate::gpu_pick::take_lost().is_none());
}

/// A frame laid out for a window bigger than its drawable (a resize the drawable has not caught up
/// with) is cut to the drawable: no scissor or viewport past it, and what fits draws where the
/// full-size frame draws it.
#[test]
fn an_egui_frame_bigger_than_its_target_is_cut_to_it() {
    let frames = egui_frames("cut", (400.0, 300.0), 1.0, false, 2, |_| {}, |ui, _| {
        ui.heading("Profiles");
        for i in 0..20 {
            ui.label(format!("row {i}: text that runs past the cut on the right side of the window"));
        }
        egui::ScrollArea::vertical().max_height(400.0).show(ui, |ui| ui.label("clipped past the bottom"));
    });
    let mut full = super::EguiPainter::new(&test_device().device).unwrap();
    let mut cut = super::EguiPainter::new(&test_device().device).unwrap();
    let small = super::egui_painter::offscreen_target(&test_device().device, (300, 200)).unwrap();
    for f in &frames {
        let whole = metal_egui(&mut full, f).unwrap();
        let got = metal_egui_into(&mut cut, f, &small).unwrap();
        let want: Vec<u8> = (0..200).flat_map(|y| whole[y * 400 * 4..y * 400 * 4 + 300 * 4].to_vec()).collect();
        crate::render_pixel_tests::assert_same(&f.name, &want, &got, 300);
    }
    let s = super::egui_painter::fit(super::egui_painter::ScreenDescriptor { size_in_pixels: [400, 150], pixels_per_point: 2.0 }, (300, 200));
    assert_eq!((s.size_in_pixels, s.pixels_per_point), ([300, 150], 2.0));
}

/// The egui samplers go through the allocation hook: one that fails is a lost device like any
/// other Metal failure, and once made it is counted and kept.
#[test]
fn a_failed_egui_sampler_is_a_lost_device() {
    let _one = loss_reports();
    let _ = crate::gpu_pick::take_lost();
    let frames = prompt_frames();
    let mut painter = super::EguiPainter::new(&test_device().device).unwrap();
    let t = super::egui_painter::offscreen_target(&test_device().device, (frames[0].size[0], frames[0].size[1])).unwrap();
    let before = painter.objects_made().0;
    // The first allocation of the first frame is its first texture's sampler.
    super::fail_allocations(1);
    let err = metal_egui_into(&mut painter, &frames[0], &t).unwrap_err();
    super::fail_allocations(0);
    assert!(err.contains("sampler"), "{err}");
    assert!(crate::gpu_pick::take_lost().is_some_and(|w| w.contains("egui")));
    assert_eq!(painter.objects_made().0, before, "nothing made by the failed frame");
    metal_egui_into(&mut painter, &frames[0], &t).unwrap();
    let made = painter.objects_made().0;
    assert!(made > before + 1, "the sampler and the font texture are counted");
    metal_egui_into(&mut painter, &frames[1], &t).unwrap();
    assert_eq!(painter.objects_made().0, made, "the sampler is kept");
    assert!(crate::gpu_pick::take_lost().is_none());
}

/// Staging chunks past the old 8 MiB cap are kept while frames need them: a steady 12 MiB frame
/// makes no chunk after the first, and once frames are small for the decay window the big chunk
/// is let go.
#[test]
fn steady_big_staging_keeps_its_chunks() {
    let mut rig = StagingRig::default();
    rig.frame(&[12 << 20], false);
    let made = rig.staging.made;
    for _ in 0..20 {
        rig.frame(&[12 << 20], false);
    }
    assert_eq!(rig.staging.made, made, "steady big frames made staging chunks");
    for _ in 0..glyphon::DECAY_FRAMES + 1 {
        rig.frame(&[4096], false);
    }
    assert!(rig.staging.held() <= 1 << 20, "{} staging bytes kept after the burst", rig.staging.held());
}

/// Mixed and alternating take sizes, done at once or pipelined (each frame's command buffers
/// finish only after the next frame took its chunks): after warm-up no chunk is made.
#[test]
fn mixed_staging_takes_make_no_chunks() {
    let mixed: Vec<usize> = std::iter::once(3 << 20).chain(std::iter::repeat_n(256 << 10, 20)).collect();
    let small = vec![256 << 10; 20];
    for pipelined in [false, true] {
        let mut rig = StagingRig::default();
        let frames = [vec![3 << 20], small.clone(), mixed.clone()];
        for f in 0..6 {
            rig.frame(&frames[f % 3], pipelined);
        }
        let made = rig.staging.made;
        for f in 0..60 {
            rig.frame(&frames[f % 3], pipelined);
        }
        assert_eq!(rig.staging.made, made, "takes (pipelined {pipelined}) made staging chunks");
    }
}

/// Drives a `Staging` frame by frame, one command buffer a frame.
#[derive(Default)]
struct StagingRig {
    staging: super::draw::Staging,
    last: Vec<objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_metal::MTLCommandBuffer>>>,
}

impl StagingRig {
    fn frame(&mut self, lens: &[usize], pipelined: bool) {
        use objc2_metal::{MTLCommandBuffer, MTLCommandQueue};
        let shared = test_device();
        self.staging.frame();
        // One command buffer holds the frame's takes. Pipelined, it is committed only after the
        // next frame took its chunks, so two frames hold chunks at once every time.
        let cb = shared.queue.commandBuffer().unwrap();
        for &len in lens {
            self.staging.take(&shared.device, &cb, len).unwrap();
        }
        let held = if pipelined { lens.len() } else { 0 };
        let wait = if pipelined { std::mem::replace(&mut self.last, vec![cb]) } else { vec![cb] };
        for cb in wait {
            cb.commit();
            cb.waitUntilCompleted();
        }
        // Completed handlers run on Metal's own thread, a moment after the wait returns.
        eventually("the finished chunks are free", || self.staging.busy() <= held);
    }
}

// The Wide surface: an EDR float layer while HDR is in use, the plain contents layer otherwise.
mod wide {
    use super::*;
    use crate::hdr::{DisplayCaps, FrameHdr, SurfaceMode};
    use crate::metal_backend::surface::{Gamut, FORMAT};
    use objc2::runtime::NSObjectProtocol;
    use objc2::{ClassType, Message};
    use objc2_metal::MTLPixelFormat;
    use objc2_quartz_core::{CALayer, CAMetalLayer};

    const WIDE: SurfaceMode = SurfaceMode::Wide { headroom: 4.0, sdr_scale: 1.0 };

    fn caps(wide_gamut: bool) -> DisplayCaps {
        DisplayCaps { wide_format: true, headroom: Some(4.0), wide_gamut, sdr_white_nits: None }
    }

    fn on_contents(size: (u32, u32)) -> MetalWindow {
        MetalWindow::on_contents_layer(test_device(), Renderer::cpu_only(FACE, PX), size)
    }

    fn is_metal_layer(l: &CALayer) -> bool {
        l.isKindOfClass(CAMetalLayer::class())
    }

    fn plain(clear: [f32; 4], hdr: FrameHdr) -> Frame {
        Frame { clear, fade: 1.0, hdr, ..Default::default() }
    }

    /// The channel gap of two same-size pictures.
    fn worst(a: &[u8], b: &[u8]) -> i32 {
        assert_eq!(a.len(), b.len());
        a.iter().zip(b).map(|(x, y)| (*x as i32 - *y as i32).abs()).max().unwrap_or(0)
    }

    #[test]
    fn sdr_window_keeps_contents_layer() {
        let mut win = on_contents((64, 32));
        win.set_caps(caps(true));
        assert_eq!(win.surface_mode(), SurfaceMode::Sdr);
        assert!(win.surface().shows_contents());
        assert!(!is_metal_layer(win.surface().shown_layer()), "a plain layer shows the surfaces");
        assert_eq!(win.format(), FORMAT);
        win.render(&blank(), None, None).unwrap().kept.unwrap();
        assert_eq!(win.surface().target_texture(0).pixelFormat(), MTLPixelFormat::BGRA8Unorm_sRGB);
        // Asking for SDR again changes nothing.
        win.set_surface_mode(SurfaceMode::Sdr).unwrap();
        assert!(win.surface().shows_contents());
    }

    #[test]
    fn wide_window_uses_edr_metal_layer() {
        for gamut in [true, false] {
            let mut win = on_contents((64, 32));
            win.set_caps(caps(gamut));
            win.set_surface_mode(WIDE).unwrap();
            assert_eq!(win.surface_mode(), WIDE);
            let s = win.surface();
            assert!(!s.shows_contents());
            assert!(is_metal_layer(s.shown_layer()), "the CAMetalLayer is in the tree");
            assert_eq!(win.layer().pixelFormat(), MTLPixelFormat::RGBA16Float);
            assert!(s.wants_edr());
            assert!(s.colorspace_is(if gamut { Gamut::DisplayP3 } else { Gamut::Srgb }), "wide gamut {gamut}");
            assert_eq!(win.format(), MTLPixelFormat::RGBA16Float);
            win.render(&plain([0.2, 0.1, 0.05, 1.0], FrameHdr { headroom: 4.0, output_p3: gamut }), None, None).unwrap().kept.unwrap();
        }
    }

    #[test]
    fn sdr_p3_tags_contents_surfaces() {
        let mut on = on_contents((64, 32));
        on.set_caps(caps(true));
        on.render(&plain([0.2, 0.1, 0.05, 1.0], FrameHdr { headroom: 1.0, output_p3: true }), None, None).unwrap().kept.unwrap();
        assert!(on.surface().shows_contents());
        assert_eq!(on.format(), FORMAT);
        assert!(on.surface().surface_is_tagged(0, Gamut::DisplayP3), "P3 on: the surface says Display P3");
        let mut off = on_contents((64, 32));
        off.render(&plain([0.2, 0.1, 0.05, 1.0], FrameHdr::default()), None, None).unwrap().kept.unwrap();
        assert!(off.surface().surface_is_untagged(0), "P3 off: no tag, which is sRGB as before");
        // A surface that carried P3 and is handed out for an sRGB frame is tagged sRGB again.
        let surface = super::super::surface::Surface::contents_for_tests();
        let first = |g| match surface.next_contents(&test_device().device, (32, 16), g).unwrap() {
            super::super::surface::Next::Contents(i, _) => i,
            _ => panic!("a surface"),
        };
        let i = first(Gamut::DisplayP3);
        assert!(surface.surface_is_tagged(i, Gamut::DisplayP3));
        surface.give_back(i);
        assert_eq!(first(Gamut::Srgb), i);
        assert!(surface.surface_is_tagged(i, Gamut::Srgb));
    }

    #[test]
    fn surface_returns_to_contents_layer_on_sdr() {
        let mut win = on_contents((64, 32));
        win.set_caps(caps(true));
        win.set_surface_mode(WIDE).unwrap();
        win.render(&plain([0.5, 0.25, 0.75, 1.0], FrameHdr { headroom: 4.0, output_p3: true }), None, None).unwrap().kept.unwrap();
        let metal = win.layer().retain();
        assert!(metal.superlayer().is_some());
        win.set_surface_mode(SurfaceMode::Sdr).unwrap();
        assert_eq!(win.surface_mode(), SurfaceMode::Sdr);
        assert!(metal.superlayer().is_none(), "the Metal layer is out of the tree");
        assert!(win.surface().shows_contents());
        assert!(!is_metal_layer(win.surface().shown_layer()));
        assert_eq!(win.format(), FORMAT);
        win.render(&plain([0.5, 0.25, 0.75, 1.0], FrameHdr::default()), None, None).unwrap().kept.unwrap();
        let px = super::super::readback::read_rgba(&test_device().queue, &win.surface().target_texture(0), 64, 32).unwrap();
        // Linear 0.5, 0.25, 0.75 as sRGB bytes.
        assert!(worst(&px[0..3], &[188, 137, 225]) <= 1, "{:?}", &px[0..4]);
    }

    /// A wide window's screenshot holds the same sRGB bytes an SDR window's does.
    #[test]
    fn wide_capture_reads_back_srgb_bytes() {
        let quad = |x: f32, c: [f32; 4]| Quad { rect: rect(x, 4.0, 40.0, 20.0), color: c };
        let frame = Frame { clear: [0.1, 0.3, 0.5, 1.0], fade: 1.0, quads: vec![quad(8.0, [0.6, 0.2, 0.05, 1.0]), quad(60.0, [0.05, 0.7, 0.3, 0.5])], ..Default::default() };
        let (w, h) = (128, 48);
        let mut win = metal_window((w, h));
        let sdr = win.capture(&frame, None, w, h).unwrap();
        win.set_surface_mode(WIDE).unwrap();
        assert_eq!(win.format(), MTLPixelFormat::RGBA16Float);
        let wide = win.capture(&frame, None, w, h).unwrap();
        assert_eq!(sdr.len(), (w * h * 4) as usize);
        assert!(worst(&sdr, &wide) <= 1, "{} levels apart", worst(&sdr, &wide));
        // The window's own frame reads back as bytes too.
        win.render(&frame, None, None).unwrap().kept.unwrap();
        let shown = super::super::readback::read_rgba(&test_device().queue, win.offscreen_texture(), w, h).unwrap();
        assert!(worst(&sdr, &shown) <= 1);
        // And back: the opening configuration.
        win.set_surface_mode(SurfaceMode::Sdr).unwrap();
        assert_eq!(win.format(), FORMAT);
        assert_eq!(win.capture(&frame, None, w, h).unwrap(), sdr);
    }

    /// An HDR cursor frame reaches the headroom in the float target, unclamped.
    #[test]
    fn wide_cursor_reaches_headroom() {
        let mut win = metal_window((64, 32));
        win.set_surface_mode(WIDE).unwrap();
        let level = crate::hdr::cursor_linear(4.0, 4.0);
        let cursor = Quad { rect: rect(8.0, 8.0, 16.0, 16.0), color: [level, level, level, 1.0] };
        let frame = Frame { clear: [0.0, 0.0, 0.0, 1.0], fade: 1.0, quads: vec![cursor], hdr: FrameHdr { headroom: 4.0, output_p3: false }, ..Default::default() };
        win.render(&frame, None, None).unwrap().kept.unwrap();
        let raw = super::super::readback::read_raw(&test_device().queue, win.offscreen_texture(), 64, 32).unwrap();
        let at = (12 * 64 + 12) * 8;
        let red = crate::render::half_to_f32(u16::from_le_bytes([raw[at], raw[at + 1]]));
        assert!((red - 4.0).abs() < 0.02, "the cursor texel is {red}");
        let outside = crate::render::half_to_f32(u16::from_le_bytes([raw[0], raw[1]]));
        assert!(outside.abs() < 0.001, "the clear stays black: {outside}");
    }

    /// A Display P3 frame converts every pipeline's color: a quad, the clear, and the readback of
    /// a wide window agree with an SDR window drawing the same P3 frame.
    #[test]
    fn p3_output_converts_quads_and_clear() {
        let frame = |p3: bool| Frame {
            clear: [0.0, 0.2, 0.0, 1.0],
            fade: 1.0,
            quads: vec![Quad { rect: rect(8.0, 8.0, 16.0, 16.0), color: [1.0, 0.0, 0.0, 1.0] }],
            hdr: FrameHdr { headroom: 1.0, output_p3: p3 },
            ..Default::default()
        };
        let shot = |f: &Frame, wide: bool| {
            let mut win = metal_window((64, 32));
            if wide {
                win.set_surface_mode(WIDE).unwrap();
            }
            win.capture(f, None, 64, 32).unwrap()
        };
        let (plain, p3) = (shot(&frame(false), false), shot(&frame(true), false));
        let px = |b: &[u8], x: usize, y: usize| b[(y * 64 + x) * 4..(y * 64 + x) * 4 + 3].to_vec();
        assert_eq!(px(&plain, 12, 12), [255, 0, 0]);
        // Linear 0.822462 as an sRGB byte: P3 red is less saturated in sRGB terms, so the quad is not pure red.
        let want = (crate::hdr::ext_encode(0.822462) * 255.0).round() as i32;
        assert!((px(&p3, 12, 12)[0] as i32 - want).abs() <= 1, "{:?} against {want}", px(&p3, 12, 12));
        assert!(px(&p3, 12, 12)[1] > 0, "red leaks into green as a P3 primary");
        assert_ne!(px(&p3, 0, 0), px(&plain, 0, 0), "the clear converts too");
        assert!(worst(&shot(&frame(true), true), &p3) <= 1);
    }

    /// HDR text on the float target reaches the boost twin on both text paths: the gain rides the
    /// row and the glyph's HDR bit through the translated shaders.
    #[test]
    fn wide_hdr_text_reaches_the_boost_twin() {
        for row_path in [true, false] {
            let mut win = metal_window((256, 64));
            win.renderer_mut().set_row_instances(row_path);
            win.set_surface_mode(WIDE).unwrap();
            let (cw, ch) = win.renderer().cell;
            let block = |y: f32, hdr: bool| {
                let span = crate::scene::Span { text: "\u{2588}\u{2588}\u{2588}\u{2588}".into(), color: crate::palette::rgb(255, 255, 255), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr };
                crate::scene::TextRow { x: 0.0, y, spans: vec![span].into(), clip: rect(0.0, y, 256.0, ch), scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 3.0 }
            };
            let mut shoot = |headroom: f32| -> (f32, f32) {
                let frame = Frame { clear: [0.0, 0.0, 0.0, 1.0], fade: 1.0, rows: vec![block(0.0, true), block(ch + 2.0, false)], hdr: FrameHdr { headroom, output_p3: false }, ..Default::default() };
                win.render(&frame, None, None).unwrap().kept.unwrap();
                let raw = super::super::readback::read_raw(&test_device().queue, win.offscreen_texture(), 256, 64).unwrap();
                let red = |x: f32, y: f32| {
                    let at = (y as usize * 256 + x as usize) * 8;
                    crate::render::half_to_f32(u16::from_le_bytes([raw[at], raw[at + 1]]))
                };
                (red(1.5 * cw, ch / 2.0), red(1.5 * cw, ch + 2.0 + ch / 2.0))
            };
            let want = crate::hdr::boost([1.0; 3], 3.0, 2.0)[0];
            let (boosted, plain) = shoot(2.0);
            assert!((boosted - want).abs() < 0.02, "row path {row_path}: the HDR row is {boosted}, the twin says {want}");
            assert!((plain - 1.0).abs() < 0.02, "row path {row_path}: no glyph bit, no boost: {plain}");
            let (sdr, _) = shoot(1.0);
            assert!((sdr - 1.0).abs() < 0.02, "row path {row_path}: no headroom, no boost: {sdr}");
        }
    }

    /// A wide window's effect chain gives a plugin the gamma values an 8-bit window gives it.
    #[test]
    fn wide_chain_keeps_plugin_input_in_gamma() {
        let frame = Frame {
            clear: [0.1, 0.03, 0.35, 1.0],
            fade: 1.0,
            quads: vec![Quad { rect: rect(8.0, 4.0, 40.0, 20.0), color: [0.6, 0.05, 0.003, 1.0] }, Quad { rect: rect(60.0, 10.0, 50.0, 30.0), color: [0.003, 0.45, 0.1, 0.5] }],
            ..Default::default()
        };
        let (w, h) = (128u32, 48u32);
        let uniforms = crate::render_fx::Uniforms { resolution: [w as f32, h as f32, 1.0], ..Default::default() };
        let shot = |wide: bool, body: &str| {
            let mut win = metal_window((w, h));
            if wide {
                win.set_surface_mode(WIDE).unwrap();
            }
            win.set_effect(Some(vec![crate::render_fx::compile_glsl(body).unwrap()]), None).unwrap();
            win.capture(&frame, Some(crate::gpu_window::FxFrame { uniforms: &uniforms, region: None, same_scene: false, keep_output: false }), w, h).unwrap()
        };
        for (name, body) in [
            ("copy", "void mainImage(out vec4 c, in vec2 p) { c = texture(iChannel0, p / iResolution.xy); }"),
            ("square", "void mainImage(out vec4 c, in vec2 p) { vec4 t = texture(iChannel0, p / iResolution.xy); c = vec4(t.rgb * t.rgb, t.a); }"),
        ] {
            let (sdr, wide) = (shot(false, body), shot(true, body));
            assert!(worst(&sdr, &wide) <= 1, "{name}: {} levels off", worst(&sdr, &wide));
        }
        // A live frame through the chain draws on the float layer too.
        let mut win = on_contents((w, h));
        win.set_caps(caps(true));
        win.set_effect(Some(vec![crate::render_fx::compile_glsl("void mainImage(out vec4 c, in vec2 p) { c = texture(iChannel0, p / iResolution.xy); }").unwrap()]), None).unwrap();
        win.set_surface_mode(WIDE).unwrap();
        assert!(win.chain().is_some(), "the effect follows the window into wide");
        let fx = crate::gpu_window::FxFrame { uniforms: &uniforms, region: None, same_scene: false, keep_output: false };
        win.render(&frame, Some(fx), None).unwrap().kept.unwrap();
    }

    /// The display decides the mode: a screen that loses its headroom takes the window back to SDR,
    /// and a surface Metal refuses is not asked for again until the display changes.
    #[test]
    fn wide_mode_follows_the_display() {
        let mut win = on_contents((64, 32));
        win.set_caps(caps(true));
        let report = win.reevaluate(true);
        assert_eq!((report.mode, report.error), (WIDE, None));
        assert_eq!(win.reevaluate(false).mode, SurfaceMode::Sdr, "nothing asks for HDR");
        assert_eq!(win.reevaluate(true).mode, WIDE);
        win.set_caps(DisplayCaps { headroom: Some(1.0), ..caps(true) });
        let report = win.reevaluate(true);
        assert_eq!(report.mode, SurfaceMode::Sdr, "no headroom");
        assert!(win.surface().shows_contents());
        // The gamut changes under a wide window: the layer's space follows.
        win.set_caps(caps(true));
        win.reevaluate(true);
        assert!(win.surface().colorspace_is(Gamut::DisplayP3));
        win.set_caps(caps(false));
        win.reevaluate(true);
        assert!(win.surface().colorspace_is(Gamut::Srgb));
    }

    /// egui's linear entry point on a float target paints what the gamma one paints on 8 bits:
    /// the flat panel color is the same sRGB byte after readback.
    #[test]
    fn egui_overlay_matches_on_wide() {
        let device = &test_device().device;
        let frames = prompt_frames();
        let f = &frames[0];
        let size = (f.size[0], f.size[1]);
        let mut gamma = super::super::EguiPainter::new(device).unwrap();
        let sdr = metal_egui(&mut gamma, f).unwrap();
        let mut linear = super::super::EguiPainter::for_format(device, MTLPixelFormat::RGBA16Float).unwrap();
        let target = super::super::egui_painter::offscreen_target_in(device, MTLPixelFormat::RGBA16Float, size).unwrap();
        let wide = metal_egui_into(&mut linear, f, &target).unwrap();
        // The panel fill is the commonest pixel of the opaque picture.
        let mut counts = std::collections::HashMap::<[u8; 4], usize>::new();
        for p in sdr.chunks(4) {
            *counts.entry([p[0], p[1], p[2], p[3]]).or_default() += 1;
        }
        let (fill, n) = counts.into_iter().max_by_key(|(_, n)| *n).unwrap();
        assert!(n > sdr.len() / 16, "a flat panel of {n} pixels");
        let same = sdr.chunks(4).zip(wide.chunks(4)).filter(|(a, _)| **a == fill).filter(|(_, b)| worst(&fill[..3], &b[..3]) <= 1).count();
        assert_eq!(same, n, "the panel's pixels differ between SDR and wide");
    }

    /// A layer with every drawable out gives no drawable and no wait: the frame is owed, the next
    /// tick asks again, and it draws once a drawable is done with.
    #[test]
    fn a_wide_frame_with_every_drawable_out_is_owed_not_waited_for() {
        use super::super::surface::{Next, Surface};
        let shared = test_device();
        let root = CALayer::new();
        let surface = Surface::under(&root);
        surface.configure_as(&shared.device, (64, 32), 1.0, MTLPixelFormat::RGBA16Float, false);
        let mut held = Vec::new();
        let started = std::time::Instant::now();
        let timed_out = loop {
            match surface.next() {
                Next::Timeout => break true,
                d @ Next::Drawable(..) => held.push(d),
                _ => break false,
            }
            assert!(held.len() <= 4, "a fourth drawable was handed out");
        };
        assert!(timed_out, "the gate stopped it");
        assert_eq!((held.len(), surface.drawables_in_flight()), (3, 3));
        assert!(started.elapsed() < std::time::Duration::from_millis(900), "no wait on the window server");
        assert!(surface.layer.allowsNextDrawableTimeout(), "the backstop is on");
        surface.tick();
        assert_eq!(surface.take_display_tick(), crate::gpu_window::DisplayTick { ticked: true, owed: true });
        // A frame is done: its drawable is let go and the next tick's frame draws.
        held.pop();
        assert!(matches!(surface.next(), Next::Drawable(..)), "a later tick draws");
    }

    /// A refused wide surface leaves the window SDR and is not asked for again until the display
    /// changes.
    #[test]
    fn a_refused_wide_surface_is_not_retried_until_the_display_changes() {
        let mut win = on_contents((64, 32));
        win.set_caps(caps(true));
        win.refuse_wide(true);
        let report = win.reevaluate(true);
        assert_eq!(report.mode, SurfaceMode::Sdr);
        assert!(report.error.is_some());
        assert!(win.surface().shows_contents(), "back on the plain layer");
        win.refuse_wide(false);
        let again = win.reevaluate(true);
        assert_eq!((again.mode, again.error), (SurfaceMode::Sdr, None), "the same display is not asked again");
        win.set_caps(DisplayCaps { headroom: Some(8.0), ..caps(true) });
        assert!(matches!(win.reevaluate(true).mode, SurfaceMode::Wide { .. }), "a changed display is");
    }

    /// The layer swap keeps the layer's place among its siblings.
    #[test]
    fn the_wide_layer_takes_the_plain_layers_place() {
        let mut win = on_contents((64, 32));
        win.set_caps(caps(true));
        let index = |w: &MetalWindow| {
            let l = w.surface().shown_layer();
            let root = l.superlayer().unwrap();
            // SAFETY: a read of the layer tree.
            let subs = unsafe { root.sublayers() }.unwrap();
            (subs.iter().position(|x| std::ptr::eq(&*x, l)).unwrap(), subs.len())
        };
        let above = CALayer::new();
        win.surface().shown_layer().superlayer().unwrap().addSublayer(&above);
        let before = index(&win);
        win.set_surface_mode(WIDE).unwrap();
        assert_eq!(index(&win), before);
        win.set_surface_mode(SurfaceMode::Sdr).unwrap();
        assert_eq!(index(&win), before);
    }

    /// A color glyph (emoji) converts to Display P3 like every other color: the saturated interior
    /// pixels of the P3 frame equal the sRGB frame's through the primaries matrix.
    #[test]
    fn color_glyphs_convert_to_p3() {
        let (w, h) = (96u32, 48u32);
        let row = || {
            let span = crate::scene::Span { text: "\u{1F34E}\u{1F7E5}".into(), color: crate::palette::rgb(255, 255, 255), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
            crate::scene::TextRow { x: 4.0, y: 4.0, spans: vec![span].into(), clip: rect(0.0, 0.0, w as f32, h as f32), scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 }
        };
        let shot = |p3: bool| {
            let mut win = metal_window((w, h));
            let r = row();
            let frame = Frame { clear: [0.0, 0.0, 0.0, 1.0], fade: 1.0, rows: vec![r], hdr: FrameHdr { headroom: 1.0, output_p3: p3 }, ..Default::default() };
            win.capture(&frame, None, w, h).unwrap()
        };
        let (plain, p3) = (shot(false), shot(true));
        let sat = |p: &[u8]| p[..3].iter().max().unwrap() - p[..3].iter().min().unwrap();
        let mut strong: Vec<usize> = (0..(w * h) as usize).filter(|i| sat(&plain[i * 4..i * 4 + 4]) > 120 && plain[i * 4..i * 4 + 3].iter().max().unwrap() > &150).collect();
        assert!(strong.len() > 20, "the emoji drew {} saturated pixels", strong.len());
        strong.truncate(400);
        let mut off = 0;
        for i in &strong {
            let lin = |b: u8| crate::hdr::ext_decode(b as f32 / 255.0);
            let want = crate::hdr::srgb_to_p3([lin(plain[i * 4]), lin(plain[i * 4 + 1]), lin(plain[i * 4 + 2])]);
            for c in 0..3 {
                let w8 = (crate::hdr::ext_encode(want[c]) * 255.0).round() as i32;
                if (p3[i * 4 + c] as i32 - w8).abs() > 3 {
                    off += 1;
                }
            }
        }
        assert!(off * 10 < strong.len() * 3, "{off} channels of {} pixels are off the matrix", strong.len());
        assert_ne!(&plain, &p3, "P3 output changes the picture");
    }

    /// A counted drawable stays counted until its command buffer completes, not when the frame
    /// is encoded, on the terminal path and on the egui path alike.
    #[test]
    fn a_drawable_is_counted_until_its_command_buffer_completes() {
        use super::super::surface::{Next, Surface};
        use objc2_metal::{MTLCommandBuffer, MTLDevice, MTLDrawable, MTLEvent, MTLSharedEvent};
        let shared = test_device();
        let generation = crate::gpu_pick::current_generation();
        let root = CALayer::new();
        // A frame behind a command buffer that waits for the event is held back by the queue.
        let stall = |event: &objc2::runtime::ProtocolObject<dyn MTLSharedEvent>| {
            let cb = shared.command_buffer(generation).unwrap();
            cb.encodeWaitForEvent_value(objc2::runtime::ProtocolObject::<dyn MTLEvent>::from_ref(event), 1);
            cb.commit();
        };
        let counted = |s: &Surface, n: usize, what: &str| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert_eq!(s.drawables_in_flight(), n, "{what}");
        };
        // The terminal path: `until_done` on the frame's own command buffer.
        let surface = Surface::under(&root);
        surface.configure_as(&shared.device, (64, 32), 1.0, MTLPixelFormat::RGBA16Float, false);
        let event = shared.device.newSharedEvent().unwrap();
        stall(&event);
        let Next::Drawable(d, _, held) = surface.next() else { panic!("a drawable") };
        let cb = shared.command_buffer(generation).unwrap();
        cb.presentDrawable(objc2::runtime::ProtocolObject::<dyn MTLDrawable>::from_ref(&*d));
        held.until_done(&cb);
        cb.commit();
        drop(held);
        counted(&surface, 1, "still counted while the frame waits on the queue");
        event.setSignaledValue(1);
        eventually("the count falls once the frame is done", || surface.drawables_in_flight() == 0);
        // The egui path: the painter carries the count into its own command buffer.
        let surface = Surface::under(&root);
        surface.configure_as(&shared.device, (64, 32), 1.0, super::super::egui_painter::FORMAT, true);
        let event = shared.device.newSharedEvent().unwrap();
        stall(&event);
        let Next::Drawable(d, _, held) = surface.next() else { panic!("a drawable") };
        let frames = prompt_frames();
        let f = &frames[0];
        let mut painter = super::super::EguiPainter::new(&shared.device).unwrap();
        let screen = super::super::egui_painter::ScreenDescriptor { size_in_pixels: [64, 32], pixels_per_point: 1.0 };
        painter.paint(shared, super::super::egui_painter::Target::Drawable(&d, &held), &f.jobs, &f.deltas, screen).unwrap();
        drop(held);
        counted(&surface, 1, "egui: still counted while the frame waits on the queue");
        event.setSignaledValue(1);
        eventually("egui: the count falls once the frame is done", || surface.drawables_in_flight() == 0);
    }
}

/// E4b: a window made for alpha clears the opaque flag of the layer it shows on and of the
/// CAMetalLayer, keeps it over a resize, and sets it back when nothing is see-through. A window
/// not made for alpha never changes: opaque windows keep today's path.
#[test]
fn a_see_through_window_clears_both_layers_opaque_flags() {
    let opaque = |g: &WindowGpu| {
        let w = metal_of(g);
        (w.layer().isOpaque(), w.surface().shown_layer().isOpaque())
    };
    for contents in [true, false] {
        let w = if contents { MetalWindow::on_contents_layer(test_device(), Renderer::cpu_only(FACE, PX), (64, 32)) } else { MetalWindow::on_detached_layer(test_device(), Renderer::cpu_only(FACE, PX), (64, 32), 2.0) };
        let mut gpu = WindowGpu::Metal(w);
        assert!(!gpu.set_transparent(true), "a window not made for alpha stays opaque");
        assert!(!gpu.keeps_alpha() && !gpu.has_alpha());
        assert_eq!(opaque(&gpu), (true, true));
        assert!(gpu.allow_alpha_in_place(), "Metal switches a live window");
        assert!(gpu.has_alpha() && !gpu.keeps_alpha(), "made for alpha, opaque until a pane is see-through");
        assert_eq!(opaque(&gpu), (true, true));
        assert!(gpu.set_transparent(true));
        assert!(!gpu.set_transparent(true), "no change, nothing to invalidate");
        assert!(gpu.keeps_alpha());
        assert_eq!(opaque(&gpu), (false, false));
        gpu.resize(80, 40, 2.0);
        assert_eq!(opaque(&gpu), (false, false), "a configure keeps the flag");
        assert!(gpu.set_transparent(false));
        assert_eq!(opaque(&gpu), (true, true));
        assert!(!gpu.keeps_alpha());
    }
}
