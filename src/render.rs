//! Draws a scene Frame: fonts, shaping and `prepare` (the CPU half, building a `DrawList`) here,
//! the GPU half in `render_wgpu` (Windows and Linux) or `metal_backend` (macOS).

use glyphon::{Attrs, Buffer, Color, ContentType, CustomGlyph, Family, FontSystem, Metrics, RasterizeCustomGlyphRequest, RasterizedCustomGlyph, RowArea, Shaping, Style, SwashCache, TextArea, TextBounds, Weight, Wrap};

use glyphon::cosmic_text::CacheKeyFlags;

use crate::draw_list::{Bounds, DrawList, ImageDraw, QuadBuf, Shadow, Uploads};
use crate::fonts;
#[cfg(not(target_os = "macos"))]
use crate::render_wgpu::WgpuDraw;
use crate::scene::{Frame, Quad, Span, Spans, TextRow};

/// Two triangles per rectangle: position and color per vertex.
fn quad_vertices<'q>(quads: impl IntoIterator<Item = &'q Quad>, v: &mut Vec<f32>) {
    v.clear();
    for q in quads {
        let (x0, y0, x1, y1) = (q.rect.x, q.rect.y, q.rect.x + q.rect.w, q.rect.y + q.rect.h);
        for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x0, y1), (x1, y0), (x1, y1)] {
            v.extend_from_slice(&[x, y]);
            v.extend_from_slice(&q.color);
        }
    }
}

/// Two triangles per picture: position and uv per vertex.
fn image_vertices(images: &[crate::scene::ImageQuad], v: &mut Vec<f32>) {
    v.clear();
    for q in images {
        let (x0, y0, x1, y1) = (q.rect.x, q.rect.y, q.rect.x + q.rect.w, q.rect.y + q.rect.h);
        let [u0, v0, u1, v1] = q.uv;
        for (x, y, u, w) in [(x0, y0, u0, v0), (x1, y0, u1, v0), (x0, y1, u0, v1), (x0, y1, u0, v1), (x1, y0, u1, v0), (x1, y1, u1, v1)] {
            v.extend_from_slice(&[x, y, u, w]);
        }
    }
}

#[cfg(not(target_os = "macos"))]
/// What drawing on a `cpu_only` renderer returns.
const NO_DEVICE: &str = "this renderer has no graphics device";

/// The most glyph placements kept for gap cutting.
const INK_CACHE_MAX: usize = 16384;

/// The face every row without a pane of its own draws with, and the one `set_fonts` makes.
pub const DEFAULT_FACE: u16 = 0;

/// The most faces one renderer keeps; past it `face` hands back the nearest size.
const MAX_FACES: usize = 512;
/// The names `resolve_family` and `has_family` remember before they start over.
const LOOKUP_CAP: usize = 4096;

/// The ids glyphon caches Termurion's custom glyphs by. Its cache key is only the id, the size and
/// the subpixel bin, and every `TextArea` here draws at scale 1, so the device scale (which sets
/// a stroke's thickness) is part of the id: a character at another scale is another glyph, and a
/// mask is never reused across a DPI change. The rasterizer maps an id back to its pair.
#[derive(Default)]
pub struct CustomIds {
    ids: std::collections::HashMap<(char, u32), u16>,
    list: Vec<(char, f32)>,
}

impl CustomIds {
    /// The id of `c` at `scale`; `None` once the table is full (the glyph is skipped).
    pub fn id(&mut self, c: char, scale: f32) -> Option<u16> {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let key = (c, scale.to_bits());
        if let Some(id) = self.ids.get(&key) {
            return Some(*id);
        }
        let id = u16::try_from(self.list.len()).ok().filter(|id| *id < u16::MAX)?;
        self.ids.insert(key, id);
        self.list.push((c, scale));
        Some(id)
    }

    /// The character and scale an id stands for.
    pub fn get(&self, id: u16) -> Option<(char, f32)> {
        self.list.get(id as usize).copied()
    }
}

/// What makes two faces the same: the fonts, the pixel size, the spacings, and the profile's
/// drawing switches later tasks pack into `profile_bits`. The size is in physical pixels,
/// rounded to 1/64 pixel (`FaceKey::new`), so a key built twice from the same profile is equal.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FaceKey {
    pub family: String,
    pub alt_family: Option<String>,
    pub px_bits: u32,
    pub h_bits: u32,
    pub v_bits: u32,
    pub profile_bits: u64,
    /// The profile's Use Bold Font and Use Italic Font (a face that ignores a switch is another face).
    pub use_bold: bool,
    pub use_italic: bool,
    /// The profile's ASCII Ligatures and Non-ASCII Ligatures (a face that ignores a switch is
    /// another face, as with bold).
    pub ascii_ligatures: bool,
    pub non_ascii_ligatures: bool,
    /// The profile's ASCII Anti Aliased and Non-ASCII Anti Aliased (a face that ignores a switch
    /// is another face, as with bold).
    pub ascii_aa: bool,
    pub non_ascii_aa: bool,
    /// The profile's Thin Strokes setting (0 to 4).
    pub thin: u8,
    /// The profile's Draw Powerline Glyphs (a face that ignores the switch is another face).
    pub powerline: bool,
    /// The profile's Special Font Config, normalized (`font_table::normalized`): the table itself
    /// and not a hash of it, so two tables never share a face (P5).
    pub table: Option<std::sync::Arc<str>>,
    /// The weight of the regular face, 400 unless the profile's font names another member of the
    /// family ("CascadiaMono-Light"); bold is picked relative to it.
    pub weight: u16,
    /// The Normal Font's and the Non-ASCII Font's stylistic sets and Contextual Alternates choice
    /// (Settings' font menu); they shape text that ligatures.
    pub ascii_features: crate::profile::FontFeatures,
    pub non_ascii_features: crate::profile::FontFeatures,
}

impl FaceKey {
    pub fn new(family: &str, alt_family: Option<&str>, px: f32, h: f32, v: f32) -> FaceKey {
        FaceKey { family: family.to_string(), alt_family: alt_family.map(str::to_string), px_bits: quantize_px(px).to_bits(), h_bits: h.to_bits(), v_bits: v.to_bits(), profile_bits: 0, use_bold: true, use_italic: true, ascii_ligatures: false, non_ascii_ligatures: false, ascii_aa: true, non_ascii_aa: true, thin: 4, powerline: false, table: None, weight: 400, ascii_features: Default::default(), non_ascii_features: Default::default() }
    }

    pub fn px(&self) -> f32 {
        f32::from_bits(self.px_bits)
    }

    /// Whether `other` is this key at another size (every other input equal).
    fn same_but_size(&self, other: &FaceKey) -> bool {
        FaceKey { px_bits: other.px_bits, ..self.clone() } == *other
    }
}

/// The weight and slant a terminal span draws in: the profile's regular member, its bold member
/// for bold (the regular one when Use Bold Font is off or none is heavy enough; the double strike
/// is a second row), italic only with Use Italic Font.
fn terminal_style(s: &Span, regular: u16, use_bold: bool, bold: Option<u16>, use_italic: bool) -> (Weight, bool) {
    let weight = if !s.bold {
        Weight(regular)
    } else if s.fake_bold {
        match (use_bold, bold) {
            (true, Some(w)) => Weight(w),
            _ => Weight::NORMAL,
        }
    } else {
        Weight::BOLD
    };
    (weight, s.italic && use_italic)
}

/// The advance of one shaped "W" in `family` at this weight and slant (0 when it has none).
fn w_advance(fs: &mut FontSystem, family: &str, weight: Weight, italic: bool, px: f32) -> f32 {
    let mut b = Buffer::new(fs, Metrics::new(px, px * 1.2));
    b.set_size(None, None);
    b.set_wrap(Wrap::None);
    let attrs = Attrs::new().family(Family::Name(family)).weight(weight).style(if italic { Style::Italic } else { Style::Normal });
    b.set_text("W", &attrs, Shaping::Advanced, None);
    b.shape_until_scroll(fs, false);
    b.layout_runs().next().map_or(0.0, |r| r.line_w)
}

/// Lays every line of `buffer` out from its left edge, right-to-left ones too.
fn left_align(buffer: &mut Buffer) {
    for line in &mut buffer.lines {
        line.set_align(Some(glyphon::cosmic_text::Align::Left));
    }
}

/// The installed font and size a Special Font Config entry draws a terminal span in (None: the
/// span is not an entry's, the entry is past the table, or its font is not installed, so the
/// face's own fonts draw it). The size is None when the entry draws at the face's size.
fn table_font<'a>(s: &Span, table: &'a [TableFont]) -> Option<(&'a str, Option<f32>)> {
    if s.icon || s.badge || s.toolbelt || s.prose {
        return None;
    }
    let entry = (s.font as usize).checked_sub(1).and_then(|i| table.get(i))?;
    Some((entry.family.as_deref()?, entry.px))
}

/// The rich text of a row: each span with its attributes, and the character at each byte offset
/// in `fixes` split out with that much more tracking (in ems).
fn pieces<'a>(spans: &'a [Span], attrs: &[Attrs<'a>], tracking: &[f32], fixes: &[(usize, f32)]) -> Vec<(&'a str, Attrs<'a>)> {
    let mut out = Vec::new();
    let mut off = 0;
    for ((s, a), &t) in spans.iter().zip(attrs).zip(tracking) {
        let end = off + s.text.len();
        let mut at = off;
        for &(b, extra) in fixes.iter().filter(|(b, _)| *b >= off && *b < end) {
            if b > at {
                out.push((&s.text[at - off..b - off], a.clone()));
            }
            let len = s.text[b - off..].chars().next().map_or(1, char::len_utf8);
            out.push((&s.text[b - off..b - off + len], a.clone().letter_spacing(t + extra)));
            at = b + len;
        }
        if at < end {
            out.push((&s.text[at - off..], a.clone()));
        }
        off = end;
    }
    out
}

/// A hash of what shapes a row (its spans, clip width, scale, face and the badge weight); the
/// position is not in it. Equal rows hash equal, and the cache still compares the inputs.
fn shape_hash(spans: &[Span], w: f32, scale: f32, face: u16, badge_bold: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    (w.to_bits(), scale.to_bits(), face, badge_bold, spans.len()).hash(&mut h);
    for s in spans {
        s.text.hash(&mut h);
        ((s.color.r, s.color.g, s.color.b), s.bold, s.italic, s.alt_font, s.icon, s.prose, s.badge, s.toolbelt, s.fake_bold, s.ligatures, s.mask, s.font).hash(&mut h);
        s.hdr.hash(&mut h);
    }
    h.finish()
}

/// Where a shaped row's glyphs do not advance one cell per column they cover (a ligature that
/// stands for several characters, a glyph whose advance is not the font's "W"): the byte offset
/// of each such cluster and the tracking (in ems) that makes it whole cells. Glyphs that share a
/// cluster split the difference, since each takes the tracking of the cluster's first character.
/// Only left-to-right ASCII clusters are fixed: other characters are each their own piece at
/// their cell in a pane (scene), a joined run (Arabic) keeps its letters touching, and interface
/// text in the terminal font keeps the advances its own layout measured. The last cluster is
/// left alone: nothing follows it, so its advance moves nothing.
/// `text` and `fixes` are scratch kept from row to row; `fixes` holds the answer.
fn cluster_fixes(buffer: &Buffer, spans: &[Span], cell: f32, text: &mut String, fixes: &mut Vec<(usize, f32)>) {
    use unicode_width::UnicodeWidthChar;
    text.clear();
    text.extend(spans.iter().map(|s| s.text.as_str()));
    fixes.clear();
    for run in buffer.layout_runs() {
        let glyphs = run.glyphs;
        let mut i = 0;
        while i < glyphs.len() {
            let g = &glyphs[i];
            let k = glyphs[i..].iter().take_while(|o| o.start == g.start).count();
            let end = glyphs[i..i + k].iter().map(|o| o.end).max().unwrap_or(g.end);
            let advance: f32 = glyphs[i..i + k].iter().map(|o| o.w).sum();
            let chars = text.get(g.start..end).unwrap_or("");
            let cells: usize = chars.chars().map(|c| c.width().unwrap_or(0)).sum();
            let want = cells as f32 * cell;
            let last = i + k == glyphs.len();
            if !last && chars.is_ascii() && !g.level.is_rtl() && (want - advance).abs() > 0.01 && g.font_size > 0.0 {
                fixes.push((g.start, (want - advance) / (k as f32 * g.font_size)));
            }
            i += k;
        }
    }
    fixes.sort_by_key(|f| f.0);
}

/// A pixel size to 1/64 pixel: faces re-measured after a scale change land on the keys the app
/// builds for the new scale.
pub fn quantize_px(px: f32) -> f32 {
    (px * 64.0).round() / 64.0
}

/// A profile's font as Settings' menus show it (`Renderer::describe_font`).
#[derive(Clone, Debug, PartialEq)]
pub struct FontInfo {
    pub family: String,
    pub weight: u16,
    /// The stylistic sets the font offers: (AAT selector, name), by name (`fonts::stylistic_sets`).
    pub sets: Vec<(u32, String)>,
    /// (title, the name a profile stores, weight), lightest first.
    pub members: Vec<(String, String, u16)>,
}

/// A measured face: what `draw` shapes a row with and what the cursor and underlines read.
#[derive(Clone, Debug)]
pub struct Face {
    pub key: FaceKey,
    /// The cell with the spacings applied.
    pub cell: (f32, f32),
    /// The font's own cell, without the spacings (`cellSizeWithoutSpacing`).
    pub base: (f32, f32),
    /// The underline numbers at this size (zero when the face did not load).
    pub ul: crate::underline::Metrics,
    /// The baseline's distance from the cell top (`ul.baseline`).
    pub baseline: f32,
    pub px: f32,
    /// The weight of the bold face the family has for this regular face (`fonts::bold_weight`);
    /// None when no weight is heavy enough and bold is double-struck.
    pub bold: Option<u16>,
    pub use_bold: bool,
    pub use_italic: bool,
    /// The Normal Font's and the Non-ASCII Font's PostScript names are on iTerm2's ligature
    /// blacklist (`fonts::blacklisted`).
    pub blacklisted: bool,
    pub alt_blacklisted: bool,
    /// The profile's Special Font Config, and the font each of its entries draws in (same order).
    pub table: Option<std::sync::Arc<crate::font_table::Config>>,
    pub table_fonts: std::sync::Arc<[TableFont]>,
    /// The drawn face gives every ASCII glyph the same advance. When it does not, the terminal
    /// draws each cell apart (`scene::DrawPrefs::monospace`).
    pub monospace: bool,
}

/// One Special Font Config entry's font, resolved once when the face is built.
#[derive(Clone, Debug, PartialEq)]
pub struct TableFont {
    /// The installed family; None when the font is not installed (the face's own fonts draw).
    pub family: Option<String>,
    /// The entry's size in physical pixels; None draws at the face's size.
    pub px: Option<f32>,
}

/// A shaped word no shaping frame used for this many shaping frames is dropped from
/// cosmic-text's run cache (idle frames shape nothing and age nothing).
const SHAPE_KEEP_FRAMES: u64 = 60;

/// One shaped row: its buffer, then what shaped it (spans, clip width, scale, face, badge weight)
/// and its serial.
pub(crate) type Shaped = (Buffer, Spans, f32, f32, u16, bool, u64);

/// The largest texture side a renderer with no device lets its atlas grow to: wgpu's default
/// limit, which the Metal backend keeps too (`metal_backend::MAX_TEXTURE_SIDE`).
#[cfg(not(target_os = "macos"))]
const DEFAULT_MAX_SIDE: u32 = wgpu::Limits::defaults().max_texture_dimension_2d;
#[cfg(target_os = "macos")]
const DEFAULT_MAX_SIDE: u32 = crate::metal_backend::MAX_TEXTURE_SIDE;

/// The device a renderer draws on and its wgpu backend.
#[cfg(not(target_os = "macos"))]
struct GpuHalf {
    device: wgpu::Device,
    queue: wgpu::Queue,
    draw: WgpuDraw,
}

/// What `prepare` uses to find and shape rows, kept from frame to frame.
#[derive(Default)]
struct RowScratch {
    /// Last frame's buffers, each taken when a row finds it.
    old: Vec<Option<Shaped>>,
    /// Each old buffer's `shape_hash` and index, sorted.
    keys: Vec<(u64, usize)>,
    /// This frame's rows' found buffers, None for a row to shape.
    found: Vec<Option<Shaped>>,
    /// A row's spans' tracking, its text and its cluster fixes.
    tracking: Vec<f32>,
    text: String,
    fixes: Vec<(usize, f32)>,
}

pub struct Renderer {
    #[cfg(not(target_os = "macos"))]
    /// None for `cpu_only`: such a renderer measures and prepares but never draws.
    gpu: Option<GpuHalf>,
    /// What each persistent vertex buffer holds, in `QuadBuf` order.
    shadows: [Shadow; 8],
    /// This frame's vertex lists, in `QuadBuf` order; kept so a frame does not allocate them.
    verts: [Vec<f32>; 8],
    /// The last drawn list and uploads, reused by the next `prepare`.
    spare: Option<(DrawList, Uploads)>,
    /// The spare list holds row writes a failed `prepare` made: owed to the GPU, so the next
    /// `prepare` keeps them and adds its own.
    unsent: bool,
    /// The box glyph groups' clips (`glyph_groups`).
    clips: Vec<crate::layout::Rect>,
    /// The box and block glyphs, one group per clip rectangle (`glyph_groups`), kept so a frame
    /// does not allocate them.
    groups: Vec<(Bounds, Vec<CustomGlyph>)>,
    /// The glyph atlas, the row renderer and the text renderer: glyphon's CPU half. Each frame's
    /// atlas changes and glyph instances go to the backend in the `DrawList` and `Uploads`.
    glyph_atlas: glyphon::TextAtlas,
    row_text: glyphon::RowRenderer,
    /// How the atlas stores color glyphs; always Accurate outside tests.
    color_mode: glyphon::ColorMode,
    text: glyphon::TextRenderer,
    font_system: FontSystem,
    swash: SwashCache,
    /// Each glyph's ink placement (left, top, width, height) from the swash image, keyed by the
    /// glyph; `None` for a glyph with no ink. Cleared past `INK_CACHE_MAX`.
    ink_cache: std::collections::HashMap<glyphon::cosmic_text::CacheKey, Option<(i32, i32, u32, u32)>>,
    /// Whether text rows draw through `rows` (`RedrawOnlyChangedRows`); off, every row goes through
    /// `text` each frame.
    row_instances: bool,
    /// The last serial given to a shaped buffer.
    serial: u64,
    /// The last frame's text buffers, one per drawn row in frame order, each with what it shaped:
    /// spans, clip width, scale, face and the badge weight, then its serial (new each time it is
    /// shaped). A row finds its buffer by those, not by its slot, so a row that only moved is not
    /// shaped again.
    buffers: Vec<Shaped>,
    /// Text buffers no row of the last frame took: a row whose text changed is shaped into one
    /// (its lines, attributes and shaped glyphs keep their storage) before a new one is made.
    /// Never more than the misses of this frame or the last (`last_misses`), so a quiet screen
    /// holds none after two frames, and none survive a font or settings change.
    spare_rows: Vec<Buffer>,
    /// The rows the last frame shaped.
    last_misses: usize,
    /// The row shaping's scratch, kept so a frame does not allocate it.
    row_scratch: RowScratch,
    /// A porthole's prose font: Segoe UI Variable, else Segoe UI.
    prose_family: String,
    /// The badge font (bold): the default profile's Badge Font, Arial when not installed.
    badge_family: String,
    /// Whether the badge draws bold (`BadgeFontIsBold`).
    badge_bold: bool,
    /// Counts every setting change that alters how the same frame draws (`look_epoch`).
    look: u64,
    /// The toolbelt's list font: `toolbeltFont` when installed, else Consolas.
    toolbelt_family: String,
    /// The toolbelt font's size in points (`toolbeltFontSize`, 0 meaning 11).
    toolbelt_pt: f32,
    /// The advance of "W" in a terminal span's font: (face, Special Font Config entry, weight,
    /// italic). Cleared with the shaped rows whenever fonts or faces change.
    advances: std::collections::HashMap<(u16, u16, u16, bool), f32>,
    /// How many times a frame row was shaped (tests count the second pass of `cluster_fixes`).
    shapes: usize,
    /// Widths of prose words already measured: (text, pixel size bits, bold) to pixels.
    widths: std::collections::HashMap<(String, u32, bool), f32>,
    /// Widths of runs already measured in the toolbelt font: (text, pixel size bits) to pixels.
    toolbelt_widths: WidthCache,
    family: String,
    alt_family: Option<String>,
    /// Segoe Fluent Icons (Windows 11), else Segoe MDL2 Assets (Windows 10, same code points).
    icon_family: String,
    h_spacing: f32,
    v_spacing: f32,
    font_px: f32,
    pub cell: (f32, f32),
    /// The primary face's underline numbers (`set_font_px`).
    ul_metrics: Option<crate::underline::Metrics>,
    /// The font's own cell, without the spacings (`fonts::cell_size`).
    base_cell: (f32, f32),
    /// `FontsForGenerousRounding`: the families that get the generous line height.
    generous_list: String,
    /// `MinimumWeightDifferenceForBoldFont`, read when faces are built.
    bold_difference: i32,
    /// `EnableContextualAlternates`: ligature level 2 instead of 1.
    calt: bool,
    /// Whether each family's PostScript name is on the ligature blacklist, looked up once.
    blacklist: std::cell::RefCell<std::collections::HashMap<String, bool>>,
    /// The default face's bold weight (`bold_face`).
    default_bold: Option<u16>,
    /// The weights each family's regular-style faces have (a variable face counts every 100-step
    /// of its range), looked up once per family.
    weights: std::cell::RefCell<std::collections::HashMap<String, Vec<u16>>>,
    /// Whether the card can view a texture in a second format (not on OpenGL).
    view_formats: bool,
    /// The faces, by id; id 0 is the default face `set_fonts` makes.
    faces: Vec<Face>,
    face_ids: std::collections::HashMap<FaceKey, u16>,
    /// Memoized `resolve_family` and `has_family`: one scan of the installed fonts per name.
    resolved: std::cell::RefCell<std::collections::HashMap<String, String>>,
    /// The weight each font name asks for (`resolve_weight`).
    named_weights: std::cell::RefCell<std::collections::HashMap<String, u16>>,
    installed: std::cell::RefCell<std::collections::HashMap<String, bool>>,
    scans: std::cell::Cell<usize>,
    /// The device scale the faces' sizes are in (`set_scale`).
    scale: f32,
    /// The ids of the box and block glyphs drawn so far (`draw`).
    custom: CustomIds,
    /// An empty buffer: the `TextArea`s that carry only custom glyphs need one.
    blank: Buffer,
    /// The face cap was reached and logged.
    capped: bool,
    /// How many faces the table holds (`MAX_FACES`; tests lower it).
    face_cap: usize,
    /// `NaturalWidthComplexScripts`: the shaped-word table the scene lays complex-script words
    /// out by (`natural_width`); None with the setting off.
    natural: Option<std::sync::Arc<crate::natural_width::Words>>,
    /// The `look` the table's words were shaped under: any other look starts it over.
    natural_look: u64,
    /// The last `prepare` shaped words a frame was waiting for: the frame is drawn again.
    natural_resolved: bool,
}

impl Renderer {
    #[cfg(not(target_os = "macos"))]
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat, family: &str, font_px: f32) -> Renderer {
        // The atlas is sized for the device from the start, so nothing is built twice.
        let mut r = Renderer::with_atlas_side(family, font_px, device.limits().max_texture_dimension_2d);
        r.set_backend(device, queue, format);
        r
    }

    #[cfg(not(target_os = "macos"))]
    /// Draws on `device` from now on. The glyph atlas and rows start over with it (the atlas may
    /// grow to the device's largest texture), so the backend's new textures and buffers hold
    /// exactly what the CPU half thinks they do.
    fn attach(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) {
        self.reset_glyphs(device.limits().max_texture_dimension_2d);
        self.set_backend(device, queue, format);
    }

    #[cfg(not(target_os = "macos"))]
    /// A new backend over the current (empty) glyph atlas and row renderer.
    fn set_backend(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) {
        let draw = WgpuDraw::new(device, format, &self.glyph_atlas, &self.row_text);
        self.gpu = Some(GpuHalf { device: device.clone(), queue: queue.clone(), draw });
        // The new buffers hold nothing.
        self.shadows = QuadBuf::ALL.map(Shadow::new);
    }

    /// Starts the GPU-facing CPU state over for a backend that is not wgpu's (the Metal one, made
    /// again after a device loss): an empty glyph atlas that may grow to `max_side`, empty rows, and
    /// vertex buffers that hold nothing. Fonts, faces and settings are kept.
    #[cfg(target_os = "macos")]
    pub(crate) fn restart_for_backend(&mut self, max_side: u32) {
        self.reset_glyphs(max_side);
        self.shadows = QuadBuf::ALL.map(Shadow::new);
    }

    /// The glyph atlas and row renderer, whose sizes a new backend starts its textures and
    /// buffers at.
    #[cfg(target_os = "macos")]
    pub(crate) fn glyph_state(&self) -> (&glyphon::TextAtlas, &glyphon::RowRenderer) {
        (&self.glyph_atlas, &self.row_text)
    }

    /// Starts the glyph atlas over in `mode` (tests: every atlas is Accurate otherwise).
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn set_color_mode(&mut self, mode: glyphon::ColorMode) {
        self.color_mode = mode;
        self.reset_glyphs(DEFAULT_MAX_SIDE);
    }

    /// A new, empty glyph atlas and row renderer. Writes owed to the old device are dropped.
    fn reset_glyphs(&mut self, max_side: u32) {
        self.glyph_atlas = glyphon::TextAtlas::with_color_mode(max_side, self.color_mode);
        self.row_text = glyphon::RowRenderer::new(&self.glyph_atlas);
        self.spare = None;
        self.unsent = false;
    }

    /// A renderer with no device: fonts, measuring and `prepare` work, drawing does not.
    pub fn cpu_only(family: &str, font_px: f32) -> Renderer {
        // With no device the atlas may grow as far as wgpu's default limit allows.
        Renderer::with_atlas_side(family, font_px, DEFAULT_MAX_SIDE)
    }

    /// `cpu_only`, with a glyph atlas that may grow to `max_side` pixels per side.
    fn with_atlas_side(family: &str, font_px: f32, max_side: u32) -> Renderer {
        // Aliased and thin-stroke glyph masks are filtered in the vendored glyphon (patch 1); the
        // filter is process-wide, so a second window's renderer sets the same function again.
        glyphon::set_mask_filter(|flags, alpha| fonts::filter_mask(fonts::MaskMode::of_flags(flags), alpha));
        let mut font_system = FontSystem::new();
        let blank = Buffer::new(&mut font_system, Metrics::new(12.0, 14.0));
        let glyph_atlas = glyphon::TextAtlas::new(max_side);
        let row_text = glyphon::RowRenderer::new(&glyph_atlas);
        let mut r = Renderer {
            #[cfg(not(target_os = "macos"))]
            gpu: None,
            shadows: QuadBuf::ALL.map(Shadow::new),
            verts: Default::default(),
            spare: None,
            unsent: false,
            clips: Vec::new(),
            groups: Vec::new(),
            glyph_atlas,
            row_text,
            color_mode: glyphon::ColorMode::Accurate,
            text: glyphon::TextRenderer::new(),
            font_system,
            swash: SwashCache::new(),
            ink_cache: std::collections::HashMap::new(),
            row_instances: true,
            serial: 0,
            buffers: Vec::new(),
            spare_rows: Vec::new(),
            last_misses: 0,
            row_scratch: RowScratch::default(),
            family: family.to_string(),
            view_formats: true,
            alt_family: None,
            icon_family: String::new(),
            prose_family: String::new(),
            badge_family: "Arial".into(),
            badge_bold: true,
            look: 0,
            toolbelt_family: "Consolas".into(),
            toolbelt_pt: 11.0,
            widths: std::collections::HashMap::new(),
            advances: std::collections::HashMap::new(),
            shapes: 0,
            toolbelt_widths: WidthCache::default(),
            h_spacing: 1.0,
            v_spacing: 1.0,
            font_px,
            cell: (0.0, 0.0),
            ul_metrics: None,
            base_cell: (0.0, 0.0),
            generous_list: "consolas".into(),
            bold_difference: 4,
            calt: true,
            blacklist: Default::default(),
            default_bold: None,
            weights: Default::default(),
            faces: Vec::new(),
            face_ids: std::collections::HashMap::new(),
            resolved: Default::default(),
            named_weights: Default::default(),
            installed: Default::default(),
            scans: Default::default(),
            scale: 1.0,
            custom: CustomIds::default(),
            blank,
            capped: false,
            face_cap: MAX_FACES,
            natural: None,
            natural_look: 0,
            natural_resolved: false,
        };
        r.prose_family = if r.has_family("Segoe UI Variable") { "Segoe UI Variable" } else { "Segoe UI" }.to_string();
        r.icon_family = if r.has_family("Segoe Fluent Icons") {
            "Segoe Fluent Icons"
        } else if r.has_family("Segoe MDL2 Assets") {
            "Segoe MDL2 Assets"
        } else {
            // No Segoe (every system but Windows): the bundled symbols face draws the icons.
            r.font_system.db_mut().load_font_data(crate::egui_host::symbols_face());
            "TermurionSymbols"
        }
        .to_string();
        r.set_font_px(font_px);
        r
    }

    #[cfg(not(target_os = "macos"))]
    /// Makes every GPU resource again on a new device (after a device loss): the pipelines, the glyph
    /// atlas, the viewport and the image textures (re-uploaded when next drawn). Fonts, faces and
    /// settings are kept.
    pub fn rebuild_gpu(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) {
        self.attach(device, queue, format);
    }

    #[cfg(not(target_os = "macos"))]
    /// Bytes the persistent vertex buffers uploaded so far (tests).
    #[cfg(test)]
    pub(crate) fn bytes_written(&self) -> u64 {
        self.shadows.iter().map(|v| v.written).sum()
    }

    #[cfg(not(target_os = "macos"))]
    /// Staging buffers the upload path made so far (tests).
    #[cfg(test)]
    pub(crate) fn upload_buffers_made(&self) -> u64 {
        self.gpu.as_ref().map_or(0, |g| g.draw.upload_buffers_made())
    }

    #[cfg(not(target_os = "macos"))]
    /// Forgets what the vertex buffers hold, so the next frame uploads every byte (tests).
    #[cfg(test)]
    pub(crate) fn forget_buffers(&mut self) {
        for v in &mut self.shadows {
            v.forget();
        }
    }

    /// The glyph atlas (tests).
    #[cfg(test)]
    pub(crate) fn atlas(&mut self) -> &mut glyphon::TextAtlas {
        &mut self.glyph_atlas
    }

    /// Sets the font size and measures the cell: the advance of "W" by the font's own line
    /// height (`fonts::cell_size`; R3, it was 1.2 times the size).
    /// The width is not rounded. Glyphs advance by the exact width, so a rounded cell
    /// would drift away from the text along a row (the cursor landed two cells short).
    pub fn set_font_px(&mut self, px: f32) {
        self.look += 1;
        self.font_px = px;
        let family = self.family.clone();
        let (cell, base, ul) = self.measure(&family, px, self.h_spacing, self.v_spacing);
        (self.cell, self.base_cell, self.ul_metrics) = (cell, base, ul);
        self.default_bold = self.bold_face(&family, 400);
        self.sync_default_face();
        self.buffers.clear();
        self.spare_rows.clear();
        self.advances.clear();
        self.font_system.shape_run_cache.clear();
        self.widths.clear();
    }

    /// A font's vertical metrics and the advance of one shaped "W" at `px` pixels (iTerm2
    /// measures "W", `FontSizeEstimator.m:75-120`), with the font the "W" came from for the
    /// underline numbers. None when the family has no glyph for "W".
    fn read_metrics(&mut self, family: &str, px: f32) -> Option<(fonts::Metrics, crate::underline::Metrics)> {
        let mut b = Buffer::new(&mut self.font_system, Metrics::new(px, px * 1.2));
        b.set_size(None, None);
        b.set_wrap(Wrap::None);
        let family = self.drawn_family(family);
        b.set_text("W", &Attrs::new().family(Family::Name(&family)), Shaping::Advanced, None);
        b.shape_until_scroll(&mut self.font_system, false);
        let run = b.layout_runs().next()?;
        let g = run.glyphs.first()?;
        let advance_w = run.line_w;
        let font = self.font_system.get_font(g.font_id, g.font_weight)?;
        let m = font.as_swash().metrics(&[]).scale(px);
        let metrics = fonts::Metrics { ascent: m.ascent, descent: m.descent, leading: m.leading, advance_w };
        let ul = crate::underline::Metrics { underline_offset: m.underline_offset.abs(), thickness: m.stroke_size, x_height: m.x_height, baseline: 0.0 };
        (advance_w > 0.0).then_some((metrics, ul))
    }

    /// Whether a family draws "i", "W" and "m" at one advance (a face that did not load counts as
    /// monospace: its stand-in is). The fontdb fixed-pitch flag is not trusted, some fonts lack it.
    fn is_monospace(&mut self, family: &str, px: f32) -> bool {
        let family = self.drawn_family(family);
        let mut advance = |text: &str| {
            let mut b = Buffer::new(&mut self.font_system, Metrics::new(px, px * 1.2));
            b.set_size(None, None);
            b.set_wrap(Wrap::None);
            b.set_text(text, &Attrs::new().family(Family::Name(&family)), Shaping::Advanced, None);
            b.shape_until_scroll(&mut self.font_system, false);
            b.layout_runs().next().map_or(0.0, |r| r.line_w)
        };
        let (i, w, m) = (advance("i"), advance("W"), advance("m"));
        (i - w).abs() < 0.01 && (m - w).abs() < 0.01
    }

    /// The metrics `fonts::cell_size` is fed for a family at `px` (tests).
    pub fn face_font_metrics(&mut self, family: &str, px: f32) -> Option<fonts::Metrics> {
        self.read_metrics(family, px).map(|(m, _)| m)
    }

    /// A face's cell, spacing-free cell and underline numbers at `px` pixels.
    fn measure(&mut self, family: &str, px: f32, h: f32, v: f32) -> ((f32, f32), (f32, f32), Option<crate::underline::Metrics>) {
        let generous = fonts::generous(family, &self.generous_list);
        let Some((m, mut ul)) = self.read_metrics(family, px) else {
            // The family did not load: a plain 1.2 line with 0.6 em advance, until it does.
            let m = fonts::Metrics { ascent: px * 0.95, descent: px * 0.25, leading: 0.0, advance_w: px * 0.6 };
            let (cell, base) = fonts::cell_size(m, false, h, v);
            return (cell, base, None);
        };
        let (cell, base) = fonts::cell_size(m, generous, h, v);
        ul.baseline = fonts::baseline(m, cell.1);
        (cell, base, Some(ul))
    }

    /// A new `FontsForGenerousRounding`: every face is measured again in place (ids stay valid).
    pub fn set_generous_list(&mut self, list: &str) {
        if list == self.generous_list {
            return;
        }
        self.look += 1;
        self.generous_list = list.to_string();
        self.set_font_px(self.font_px);
        for i in 1..self.faces.len() {
            let key = self.faces[i].key.clone();
            self.faces[i] = self.build_face(&key);
        }
        self.buffers.clear();
        self.spare_rows.clear();
        self.advances.clear();
        self.font_system.shape_run_cache.clear();
        self.widths.clear();
    }

    /// A new `MinimumWeightDifferenceForBoldFont`: every face picks its bold weight again in
    /// place (ids stay valid).
    pub fn set_bold_difference(&mut self, difference: i32) {
        if difference == self.bold_difference {
            return;
        }
        self.look += 1;
        self.bold_difference = difference;
        self.default_bold = self.bold_face(&self.family.clone(), 400);
        for i in 0..self.faces.len() {
            let (family, weight) = (self.faces[i].key.family.clone(), self.faces[i].key.weight);
            self.faces[i].bold = self.bold_face(&family, weight);
        }
        self.buffers.clear();
        self.spare_rows.clear();
        self.advances.clear();
        self.font_system.shape_run_cache.clear();
    }

    /// The weights of `family`'s regular-style faces, sorted (looked up once per family).
    fn family_weights(&mut self, family: &str) -> Vec<u16> {
        if let Some(w) = self.weights.borrow().get(family) {
            return w.clone();
        }
        let db = self.font_system.db();
        let found: Vec<(glyphon::fontdb::ID, u16)> = db
            .faces()
            .filter(|f| f.style == glyphon::fontdb::Style::Normal && f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(family)))
            .map(|f| (f.id, f.weight.0))
            .collect();
        let mut out = Vec::new();
        for (id, weight) in found {
            // A variable face has one entry in the database and every weight of its axis.
            let range = self.font_system.get_font(id, glyphon::fontdb::Weight(weight)).and_then(|font| {
                let wght = u32::from_be_bytes(*b"wght");
                font.as_swash().variations().find(|v| v.tag() == wght).map(|v| (v.min_value(), v.max_value()))
            });
            match range {
                Some((lo, hi)) if hi > lo => out.extend(fonts::range_weights(lo.max(0.0) as u16, hi.min(1000.0) as u16)),
                _ => out.push(weight),
            }
        }
        out.sort_unstable();
        out.dedup();
        self.weights.borrow_mut().insert(family.to_string(), out.clone());
        out
    }

    /// The bold weight `family` has for its regular face, None when it needs the double strike.
    fn bold_face(&mut self, family: &str, weight: u16) -> Option<u16> {
        let weights = self.family_weights(family);
        let regular = fonts::nearest_weight(&weights, weight)?;
        fonts::bold_weight(regular, &weights, self.bold_difference)
    }

    /// The face a key describes, measured now.
    fn build_face(&mut self, key: &FaceKey) -> Face {
        let px = key.px();
        let (cell, base, ul) = self.measure(&key.family, px, f32::from_bits(key.h_bits), f32::from_bits(key.v_bits));
        let ul = ul.unwrap_or(crate::underline::Metrics { underline_offset: 0.0, thickness: 0.0, x_height: 0.0, baseline: 0.0 });
        let blacklisted = self.family_blacklisted(&key.family);
        let alt_blacklisted = key.alt_family.as_deref().map_or(blacklisted, |f| self.family_blacklisted(f));
        let (table, table_fonts) = self.table_of(key);
        let monospace = self.is_monospace(&key.family, px);
        Face { key: key.clone(), cell, base, baseline: ul.baseline, ul, px, bold: self.bold_face(&key.family, key.weight), use_bold: key.use_bold, use_italic: key.use_italic, blacklisted, alt_blacklisted, table, table_fonts: table_fonts.into(), monospace }
    }

    /// The Special Font Config a key carries and the font of each entry: every name is resolved
    /// through the memoized lookups (at most `font_table::MAX_ENTRIES` of them, once per name), and
    /// a name that is not installed draws as the face does. A key whose text does not parse has no
    /// table (the app only builds keys from `font_table::normalized`).
    fn table_of(&self, key: &FaceKey) -> (Option<std::sync::Arc<crate::font_table::Config>>, Vec<TableFont>) {
        let Some(config) = key.table.as_deref().and_then(crate::font_table::Config::parse).map(|c| c.resolved()).filter(|c| !c.entries.is_empty()) else { return (None, Vec::new()) };
        let fonts = config
            .entries
            .iter()
            .map(|e| {
                let family = self.resolve_family(&e.font_name);
                TableFont { family: self.has_family(&family).then_some(family), px: e.point_size.map(|pt| quantize_px(crate::profile::text_px(pt as f32, self.scale))) }
            })
            .collect();
        (Some(std::sync::Arc::new(config)), fonts)
    }

    /// Whether the family's regular face (the one nearest weight 400) has a PostScript name on
    /// iTerm2's ligature blacklist; looked up once per family.
    fn family_blacklisted(&self, family: &str) -> bool {
        if let Some(b) = self.blacklist.borrow().get(family) {
            return *b;
        }
        let db = self.font_system.db();
        let name = db
            .faces()
            .filter(|f| f.style == glyphon::fontdb::Style::Normal && f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(family)))
            .min_by_key(|f| ((f.weight.0 as i32 - 400).abs(), f.weight.0))
            .map(|f| f.post_script_name.clone());
        let b = name.is_some_and(|n| fonts::blacklisted(&n));
        self.blacklist.borrow_mut().insert(family.to_string(), b);
        b
    }

    /// `EnableContextualAlternates` changed: faces keep their ids, rows shape again.
    pub fn set_contextual_alternates(&mut self, calt: bool) {
        if calt != self.calt {
            self.look += 1;
            self.calt = calt;
            self.buffers.clear();
            self.spare_rows.clear();
            self.advances.clear();
            self.font_system.shape_run_cache.clear();
        }
    }

    /// Termurion's `ShapeCache`: off, every word is shaped each time it is drawn.
    pub fn set_shape_cache(&mut self, on: bool) {
        let cache = &mut self.font_system.shape_run_cache;
        cache.set_enabled(on);
        cache.clear();
        self.buffers.clear();
        self.spare_rows.clear();
    }

    /// The shape cache's runs, hits and misses (tests).
    #[cfg(test)]
    pub(crate) fn shape_cache_stats(&self) -> (usize, u64, u64) {
        let cache = &self.font_system.shape_run_cache;
        let (hits, misses) = cache.stats();
        (cache.len(), hits, misses)
    }

    /// The anti-aliasing rules of face `id` for `scene::DrawPrefs`: the profile's switches and
    /// Thin Strokes, with the window's Retina-ness and the global force switch.
    pub fn face_masks(&self, id: u16, retina: bool, force_aa_on_retina: bool) -> fonts::MaskRules {
        let k = &self.face_of(id).key;
        fonts::MaskRules { use_non_ascii_font: k.alt_family.is_some(), ascii_aa: k.ascii_aa, non_ascii_aa: k.non_ascii_aa, retina, force_aa_on_retina, thin: i64::from(k.thin) }
    }

    /// The Special Font Config of face `id` (None: the face has no table).
    pub fn face_table(&self, id: u16) -> Option<std::sync::Arc<crate::font_table::Config>> {
        self.face_of(id).table.clone()
    }

    /// The installed font families, each once, for the Special Exceptions window's picker. Scans
    /// the font database: called when the window opens, never per frame.
    pub fn installed_families(&self) -> Vec<String> {
        let mut names: Vec<String> = self.font_system.db().faces().flat_map(|f| f.families.iter().map(|(n, _)| n.clone())).collect();
        names.sort();
        names.dedup();
        names
    }

    /// Whether `family`'s regular face asks to be smoothed at `ppem` pixels per em, from its `gasp`
    /// table (Settings' "(recommended for this font)"). A font with no such table does not ask.
    pub fn font_wants_antialiasing(&self, family: &str, ppem: u16) -> bool {
        let resolved = self.resolve_family(family);
        let db = self.font_system.db();
        let face = db
            .faces()
            .filter(|f| f.style == glyphon::fontdb::Style::Normal && f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(&resolved)))
            .min_by_key(|f| ((f.weight.0 as i32 - 400).abs(), f.weight.0))
            .map(|f| f.id);
        face.and_then(|id| db.with_face_data(id, |data, index| fonts::sfnt_table(data, index, b"gasp").is_some_and(|t| fonts::gasp_smooths(t, ppem)))).unwrap_or(false)
    }

    /// Whether face `id` draws every ASCII glyph at one advance (`Face::monospace`).
    pub fn face_monospace(&self, id: u16) -> bool {
        self.face_of(id).monospace
    }

    /// Whether face `id`'s profile draws Powerline symbols itself.
    pub fn face_powerline(&self, id: u16) -> bool {
        self.face_of(id).key.powerline
    }

    /// The ligature rules of face `id` for `scene::DrawPrefs`: the profile's two switches, the
    /// font's level, and the Non-ASCII Font's level.
    pub fn face_ligatures(&self, id: u16, prefer_speed: bool) -> (fonts::LigatureRules, u8) {
        let f = self.face_of(id);
        let level = fonts::ligature_level(f.blacklisted, self.calt);
        let alt = fonts::ligature_level(f.alt_blacklisted, self.calt);
        (fonts::LigatureRules { ascii: f.key.ascii_ligatures, non_ascii: f.key.non_ascii_ligatures, prefer_speed, level }, alt)
    }

    /// Face 0 is the default fonts, kept in step with the fields `set_font_px` fills.
    fn sync_default_face(&mut self) {
        let mut key = FaceKey::new(&self.family, self.alt_family.as_deref(), self.font_px, self.h_spacing, self.v_spacing);
        key.profile_bits = 0;
        let ul = self.ul_metrics.unwrap_or(crate::underline::Metrics { underline_offset: 0.0, thickness: 0.0, x_height: 0.0, baseline: 0.0 });
        let family = self.family.clone();
        let monospace = self.is_monospace(&family, self.font_px);
        let face = Face { key: key.clone(), cell: self.cell, base: self.base_cell, baseline: ul.baseline, ul, px: self.font_px, bold: self.default_bold, use_bold: key.use_bold, use_italic: key.use_italic, blacklisted: false, alt_blacklisted: false, table: None, table_fonts: Default::default(), monospace };
        if self.faces.is_empty() {
            self.faces.push(face);
        } else {
            let old = std::mem::replace(&mut self.faces[0], face);
            if self.face_ids.get(&old.key) == Some(&DEFAULT_FACE) {
                self.face_ids.remove(&old.key);
            }
        }
        self.face_ids.insert(key, DEFAULT_FACE);
    }

    /// The primary face's underline metrics in pixels (all zero when the face did not load, which
    /// `scene::DrawPrefs` reads as "derive from the cell").
    pub fn underline_metrics(&mut self) -> crate::underline::Metrics {
        self.ul_metrics.unwrap_or(crate::underline::Metrics { underline_offset: 0.0, thickness: 0.0, x_height: 0.0, baseline: 0.0 })
    }

    /// The font's own cell, without the spacings: what iTerm2 calls `cellSizeWithoutSpacing`.
    pub fn base_cell(&self) -> (f32, f32) {
        self.base_cell
    }

    /// The installed family for an iTerm2 font name, which is usually a PostScript
    /// name ("JetBrainsMono-Regular"). Tries a family name, then the installed fonts'
    /// PostScript names, then a guess from the dashes.
    pub fn resolve_family(&self, name: &str) -> String {
        if let Some(r) = self.resolved.borrow().get(name) {
            return r.clone();
        }
        self.scans.set(self.scans.get() + 1);
        let r = self.scan_family(name);
        let mut resolved = self.resolved.borrow_mut();
        // A script that keeps naming new fonts (a Special Font Config set over the API) cannot grow this without end.
        if resolved.len() >= LOOKUP_CAP {
            resolved.clear();
        }
        resolved.insert(name.to_string(), r.clone());
        r
    }

    /// `resolve_family`'s scan of the installed fonts, run once per name.
    fn scan_family(&self, name: &str) -> String {
        let db = self.font_system.db();
        if let Some(f) = db.faces().flat_map(|f| f.families.iter()).find(|(n, _)| n.eq_ignore_ascii_case(name)) {
            return f.0.clone();
        }
        if let Some(face) = db.faces().find(|f| f.post_script_name.eq_ignore_ascii_case(name))
            && let Some((family, _)) = face.families.first() {
                return family.clone();
            }
        // "CascadiaMono-Regular" or "JetBrainsMono-Bold": drop the style word, then match
        // family names with spaces removed ("Cascadia Mono", "JetBrains Mono").
        let guess = crate::import::family_from_postscript(name);
        let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace() && *c != '-').collect::<String>().to_lowercase();
        let want = squash(&guess);
        db.faces()
            .flat_map(|f| f.families.iter())
            .find(|(n, _)| squash(n) == want)
            .map_or(guess, |(n, _)| n.clone())
    }

    /// The weight a profile's font name asks for: a family name is its regular face (400), a PostScript
    /// name ("CascadiaMono-Light") the weight of that installed face, else its style word's.
    pub fn resolve_weight(&self, name: &str) -> u16 {
        if let Some(w) = self.named_weights.borrow().get(name) {
            return *w;
        }
        let db = self.font_system.db();
        let w = if db.faces().any(|f| f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(name))) {
            400
        } else if let Some(f) = db.faces().find(|f| f.post_script_name.eq_ignore_ascii_case(name)) {
            f.weight.0
        } else {
            fonts::weight_from_style_word(name)
        };
        let mut known = self.named_weights.borrow_mut();
        if known.len() >= LOOKUP_CAP {
            known.clear();
        }
        known.insert(name.to_string(), w);
        w
    }

    /// What Settings' font menus show for a profile's font name: the installed family it resolves
    /// to, the weight it asks for, and the family's members (upright faces by weight) as (title,
    /// the name a profile stores for it, weight). The family's regular member is stored as the
    /// family name, so the default draws as it always did.
    pub fn describe_font(&self, name: &str) -> FontInfo {
        let family = self.resolve_family(name);
        let weight = self.resolve_weight(name);
        let db = self.font_system.db();
        let mut faces: Vec<(u16, String)> = db
            .faces()
            .filter(|f| f.style == glyphon::fontdb::Style::Normal && f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(&family)))
            .map(|f| (f.weight.0, f.post_script_name.clone()))
            .collect();
        faces.sort();
        faces.dedup_by_key(|f| f.0);
        let regular = fonts::regular_weight(&faces.iter().map(|f| f.0).collect::<Vec<_>>());
        let members = faces
            .into_iter()
            .map(|(w, ps)| (fonts::weight_name(w), if Some(w) == regular { family.clone() } else { ps }, w))
            .collect();
        // The sets come from the regular face's GSUB table.
        let first = db.faces().find(|f| f.style == glyphon::fontdb::Style::Normal && f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(&family))).map(|f| f.id);
        let sets = first.and_then(|id| db.with_face_data(id, fonts::stylistic_sets)).unwrap_or_default();
        FontInfo { family, weight, sets, members }
    }

    /// A porthole run's width: the cell width per column for the profile's font, the shaped
    /// width for the prose font (remembered per word).
    pub fn text_width(&mut self, text: &str, prose: bool, scale: f32) -> f32 {
        self.text_width_in(DEFAULT_FACE, text, prose, scale)
    }

    /// `text_width` in a pane's face: its cell, and its size for the prose font.
    pub fn text_width_in(&mut self, face: u16, text: &str, prose: bool, scale: f32) -> f32 {
        use unicode_width::UnicodeWidthStr;
        if !prose {
            return text.width() as f32 * self.face_cell(face).0 * scale;
        }
        self.prose_width_in(face, text, false, scale)
    }

    /// A text's shaped width in the prose font, bold or not (remembered per text).
    pub fn prose_width(&mut self, text: &str, bold: bool, scale: f32) -> f32 {
        self.prose_width_in(DEFAULT_FACE, text, bold, scale)
    }

    /// `prose_width` at a pane's face size.
    pub fn prose_width_in(&mut self, face: u16, text: &str, bold: bool, scale: f32) -> f32 {
        let (px, ch) = {
            let f = self.face_of(face);
            (f.px, f.cell.1)
        };
        let key = (text.to_string(), (px * scale).to_bits(), bold);
        if let Some(w) = self.widths.get(&key) {
            return *w;
        }
        let mut b = Buffer::new(&mut self.font_system, Metrics::new(px * scale, ch * scale));
        b.set_size(None, None);
        b.set_wrap(Wrap::None);
        let weight = if bold { Weight::BOLD } else { Weight::NORMAL };
        b.set_text(text, &Attrs::new().family(Family::Name(&self.prose_family)).weight(weight), Shaping::Advanced, None);
        b.shape_until_scroll(&mut self.font_system, false);
        let w = b.layout_runs().map(|r| r.line_w).fold(0.0, f32::max);
        if self.widths.len() > 200_000 {
            self.widths.clear();
        }
        self.widths.insert(key, w);
        w
    }

    /// The terminal font's size in pixels.
    pub fn font_px(&self) -> f32 {
        self.font_px
    }

    /// The badge font: `name` when installed (Helvetica is not on Windows), else Arial.
    pub fn set_badge_family(&mut self, name: &str) {
        let resolved = self.resolve_family(name);
        let family = if self.has_family(&resolved) { resolved } else { "Arial".into() };
        if family != self.badge_family {
            self.look += 1;
            self.buffers.clear();
            self.spare_rows.clear();
            self.badge_family = family;
        }
    }

    /// `BadgeFontIsBold`: the badge draws and measures in the bold face, or the regular one.
    pub fn set_badge_bold(&mut self, bold: bool) {
        self.look += u64::from(bold != self.badge_bold);
        self.badge_bold = bold;
    }

    /// The toolbelt font: `name` when installed (Menlo, iTerm2's default, is not on Windows),
    /// else Consolas, Windows' monospaced system font.
    pub fn set_toolbelt_family(&mut self, name: &str) {
        let resolved = self.resolve_family(name);
        let family = if self.has_family(&resolved) { resolved } else { "Consolas".into() };
        if family != self.toolbelt_family {
            self.look += 1;
            self.buffers.clear();
            self.spare_rows.clear();
            self.toolbelt_family = family;
        }
        self.toolbelt_widths.clear();
    }

    /// The toolbelt font's size in points; 0 is the system default, 11 points
    /// (`smallSystemFontSize`).
    pub fn set_toolbelt_size(&mut self, points: f32) {
        let pt = if points > 0.0 { points } else { 11.0 };
        if pt != self.toolbelt_pt {
            self.look += 1;
            self.buffers.clear();
            self.spare_rows.clear();
        }
        self.toolbelt_pt = pt;
    }

    /// The toolbelt font's size in pixels at `scale`.
    pub fn toolbelt_px(&self, scale: f32) -> f32 {
        self.toolbelt_pt * 4.0 / 3.0 * scale
    }

    /// A run's width in the toolbelt font at its size, at `scale` (remembered: the tools measure
    /// their rows every frame).
    pub fn toolbelt_width(&mut self, text: &str, scale: f32) -> f32 {
        let px = self.toolbelt_px(scale).max(1.0);
        if let Some(w) = self.toolbelt_widths.get(text, px.to_bits()) {
            return w;
        }
        let mut b = Buffer::new(&mut self.font_system, Metrics::new(px, px * 1.2));
        b.set_size(None, None);
        b.set_wrap(Wrap::None);
        b.set_text(text, &Attrs::new().family(Family::Name(&self.toolbelt_family)), Shaping::Advanced, None);
        b.shape_until_scroll(&mut self.font_system, false);
        let w = b.layout_runs().map(|r| r.line_w).fold(0.0, f32::max);
        self.toolbelt_widths.insert(text, px.to_bits(), w);
        w
    }

    /// A key for the toolbelt font at `scale` (family and pixel size): a width measured with
    /// one key holds for as long as the key does (`text_edit::WrapCache`).
    pub fn toolbelt_font_key(&self, scale: f32) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.toolbelt_family.hash(&mut h);
        self.toolbelt_px(scale).max(1.0).to_bits().hash(&mut h);
        h.finish()
    }

    fn badge_weight(&self) -> Weight {
        if self.badge_bold { Weight::BOLD } else { Weight::NORMAL }
    }

    /// A badge line's width at `px` pixels, in the badge font (bold while `BadgeFontIsBold`).
    pub fn badge_width(&mut self, text: &str, px: f32) -> f32 {
        let mut b = Buffer::new(&mut self.font_system, Metrics::new(px.max(1.0), px.max(1.0) * 1.2));
        b.set_size(None, None);
        b.set_wrap(Wrap::None);
        b.set_text(text, &Attrs::new().family(Family::Name(&self.badge_family)).weight(self.badge_weight()), Shaping::Advanced, None);
        b.shape_until_scroll(&mut self.font_system, false);
        b.layout_runs().map(|r| r.line_w).fold(0.0, f32::max)
    }

    /// The family a terminal face draws with: the font itself when it is installed, else the first
    /// installed monospace face (a missing font must not fall to a proportional one, whose glyphs
    /// would not fill the cell), else the name as it is.
    fn drawn_family(&self, name: &str) -> String {
        const MONOSPACE: [&str; 11] = ["Menlo", "Monaco", "SF Mono", "Consolas", "DejaVu Sans Mono", "Liberation Mono", "Noto Sans Mono", "Courier New", "Courier", "Lucida Console", "Cascadia Mono"];
        if self.has_family(name) {
            return name.to_string();
        }
        MONOSPACE.iter().find(|f| self.has_family(f)).map_or_else(|| name.to_string(), |f| f.to_string())
    }

    /// The installed monospace families, each once.
    pub fn monospace_families(&self) -> Vec<String> {
        let mut out: Vec<String> = self.font_system.db().faces().filter(|f| f.monospaced).filter_map(|f| f.families.first().map(|(n, _)| n.clone())).collect();
        out.sort();
        out.dedup();
        out
    }

    /// True when a font family with this name is installed.
    pub fn has_family(&self, name: &str) -> bool {
        if let Some(r) = self.installed.borrow().get(name) {
            return *r;
        }
        self.scans.set(self.scans.get() + 1);
        let r = self.font_system.db().faces().any(|f| f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)));
        let mut installed = self.installed.borrow_mut();
        if installed.len() >= LOOKUP_CAP {
            installed.clear();
        }
        installed.insert(name.to_string(), r);
        r
    }

    /// Sets the fonts and size. Spacing multiplies the cell width and height, as
    /// iTerm2's horizontal and vertical spacing do.
    pub fn set_fonts(&mut self, normal: &str, non_ascii: Option<&str>, px: f32, h_spacing: f32, v_spacing: f32) {
        self.family = normal.to_string();
        self.alt_family = non_ascii.map(str::to_string);
        self.h_spacing = h_spacing;
        self.v_spacing = v_spacing;
        self.set_font_px(px);
    }

    /// The id of the face for `key`, measured on first use (the GPU thread; never per frame).
    /// Past `MAX_FACES` a new key gets the existing face that differs from it in size alone (same
    /// fonts, spacings, switches and table) nearest in size, else the default face: never another
    /// profile's Special Exceptions or switches. The table never shrinks and never renumbers, so
    /// an id held in a slice stays valid.
    pub fn face(&mut self, key: &FaceKey) -> u16 {
        if let Some(id) = self.face_ids.get(key) {
            return *id;
        }
        if self.faces.len() >= self.face_cap {
            if !std::mem::replace(&mut self.capped, true) {
                crate::host_base::log("fonts: too many faces; new sizes use the nearest one");
            }
            let nearest = (0..self.faces.len())
                .filter(|i| self.faces[*i].key.same_but_size(key))
                .min_by(|a, b| (self.faces[*a].px - key.px()).abs().total_cmp(&(self.faces[*b].px - key.px()).abs()));
            return nearest.unwrap_or(0) as u16;
        }
        let face = self.build_face(key);
        let id = self.faces.len() as u16;
        self.faces.push(face);
        self.face_ids.insert(key.clone(), id);
        id
    }

    fn face_of(&self, id: u16) -> &Face {
        self.faces.get(id as usize).unwrap_or(&self.faces[0])
    }

    /// The cell of face `id` (the default face's for an id that is not one).
    pub fn face_cell(&self, id: u16) -> (f32, f32) {
        self.face_of(id).cell
    }

    /// The font's own cell of face `id`, without the spacings.
    pub fn face_base(&self, id: u16) -> (f32, f32) {
        self.face_of(id).base
    }

    /// The bold weight of face `id` (None: bold is double-struck).
    pub fn face_bold(&self, id: u16) -> Option<u16> {
        self.face_of(id).bold
    }

    /// The underline numbers of face `id` (all zero when it did not load).
    pub fn face_underline(&self, id: u16) -> crate::underline::Metrics {
        self.face_of(id).ul
    }

    /// The scale the faces are measured at; faces re-measure in place when it changes: the same
    /// ids, new cells (a key the app builds at the new scale finds its face again).
    pub fn set_scale(&mut self, scale: f32) {
        self.look += u64::from(scale != self.scale);
        if scale == self.scale || self.scale <= 0.0 {
            self.scale = scale;
            return;
        }
        let ratio = scale / self.scale;
        self.scale = scale;
        for i in 1..self.faces.len() {
            let mut key = self.faces[i].key.clone();
            key.px_bits = quantize_px(key.px() * ratio).to_bits();
            let face = self.build_face(&key);
            self.faces[i] = face;
        }
        self.face_ids.clear();
        for (i, f) in self.faces.iter().enumerate() {
            self.face_ids.insert(f.key.clone(), i as u16);
        }
        self.buffers.clear();
        self.spare_rows.clear();
        self.advances.clear();
        self.font_system.shape_run_cache.clear();
        self.widths.clear();
    }

    /// How many times `resolve_family` or `has_family` scanned the installed fonts (tests).
    pub fn resolve_scans(&self) -> usize {
        self.scans.get()
    }

    /// How many faces exist (tests).
    pub fn face_count(&self) -> usize {
        self.faces.len()
    }

    #[cfg(not(target_os = "macos"))]
    /// How many image textures were uploaded (tests).
    pub fn uploads(&self) -> usize {
        self.gpu.as_ref().map_or(0, |g| g.draw.image_uploads())
    }

    #[cfg(not(target_os = "macos"))]
    /// Draws a frame into an offscreen texture and returns its pixels as RGBA, row by row.
    pub fn draw_offscreen(&mut self, frame: &Frame, w: u32, h: u32) -> Result<Vec<u8>, String> {
        self.draw_offscreen_fx(frame, None, w, h)
    }

    #[cfg(not(target_os = "macos"))]
    /// Draws `frame` through the render plugin chain: the frame goes into the chain's
    /// offscreen texture, then the passes write `out`, a non-sRGB view of the target.
    pub fn draw_fx(&mut self, frame: &Frame, chain: &mut crate::render_fx_gpu::Chain, uniforms: &crate::render_fx::Uniforms, out: &wgpu::TextureView, w: u32, h: u32) -> Result<(), String> {
        chain.unstage();
        self.draw_fx_for(frame, chain, uniforms, out, w, h, false, None)
    }

    #[cfg(not(target_os = "macos"))]
    /// `draw_fx` for the window. With `same_scene` (the frame is the one drawn last time) and the
    /// last picture still in the chain's frame texture, only the passes run: an animation frame
    /// costs the shaders, as in Ghostty, not a full redraw of the terminal. Such a frame shades
    /// only `region.with_last` when the chain allows it (`Chain::run_in`); a frame drawn anew
    /// shades only `region.own` over its new picture (`Shade::Fresh`).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_fx_for(&mut self, frame: &Frame, chain: &mut crate::render_fx_gpu::Chain, uniforms: &crate::render_fx::Uniforms, out: &wgpu::TextureView, w: u32, h: u32, same_scene: bool, region: Option<&crate::render_fx::FrameRegion>) -> Result<(), String> {
        let device = self.gpu.as_ref().ok_or(NO_DEVICE)?.device.clone();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("render_fx") });
        self.draw_fx_into(frame, chain, uniforms, out, None, w, h, same_scene, region, &mut encoder, None)?;
        self.submit_uploads(Some(encoder.finish()));
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    /// `draw_fx_for` recording into `encoder` without submitting, so the window can merge the
    /// effect chain and in-window menu bar into one command buffer and one `queue.submit`.
    /// Returns true when `after_out` was already invoked inside the final pass on `out`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_fx_into(
        &mut self,
        frame: &Frame,
        chain: &mut crate::render_fx_gpu::Chain,
        uniforms: &crate::render_fx::Uniforms,
        out: &wgpu::TextureView,
        out_tex: Option<&wgpu::Texture>,
        w: u32,
        h: u32,
        same_scene: bool,
        region: Option<&crate::render_fx::FrameRegion>,
        encoder: &mut wgpu::CommandEncoder,
        after_out: Option<&mut dyn FnMut(&mut wgpu::RenderPass<'static>)>,
    ) -> Result<bool, String> {
        let device = self.gpu.as_ref().ok_or(NO_DEVICE)?.device.clone();
        let (view, raw) = chain.frame_views(&device, (w, h));
        let (view, raw) = (view.clone(), raw.cloned());
        let animation_only = same_scene && chain.frame_kept();
        if !animation_only {
            // Not the window's picture until the draw succeeds.
            chain.set_frame_drawn(false);
            self.draw_with_into(frame, &view, raw.as_ref(), w, h, encoder, None)?;
            chain.set_frame_drawn(true);
        }
        use crate::render_fx_gpu::Shade;
        let rects = region.and_then(|r| if animation_only { r.with_last.as_deref().map(Shade::Kept) } else { r.own.as_deref().map(Shade::Fresh) });
        let shade = rects.unwrap_or(Shade::Full);
        let g = self.gpu.as_mut().ok_or(NO_DEVICE)?;
        Ok(chain.encode_with(&g.device, &g.queue, Some(&mut g.draw.uploads), encoder, uniforms, out, out_tex, shade, after_out))
    }

    #[cfg(not(target_os = "macos"))]
    /// Submits any staged uploads ahead of `commands` in a single `queue.submit`.
    pub fn submit_uploads(&mut self, commands: impl IntoIterator<Item = wgpu::CommandBuffer>) {
        if let Some(g) = self.gpu.as_mut() {
            g.draw.uploads.submit(&g.queue, commands);
        }
    }

    /// Changes whenever a setting changed that alters how an equal frame draws: a frame equal to
    /// the last one may skip the draw only while this stays the same.
    pub fn look_epoch(&self) -> u64 {
        self.look
    }

    /// `NaturalWidthComplexScripts`: lay complex-script words out at their natural width. Called
    /// every frame; a font or drawing change since the words were shaped starts the table over.
    pub fn set_natural_width(&mut self, on: bool) {
        if on != self.natural.is_some() {
            self.natural = on.then(Default::default);
            self.look += 1;
        }
        if let Some(words) = &self.natural
            && self.natural_look != self.look
        {
            words.clear();
        }
        self.natural_look = self.look;
    }

    /// The shaped-word table for the scene's draw settings; None with the setting off.
    pub fn natural_words(&self) -> Option<crate::natural_width::Natural> {
        self.natural.clone().map(crate::natural_width::Natural)
    }

    /// Whether the last `prepare` shaped words a frame waited for (the window draws again).
    pub fn take_natural_resolved(&mut self) -> bool {
        std::mem::take(&mut self.natural_resolved)
    }

    /// Shapes the words the scene asked for since the last frame, exactly as `prepare` shapes a
    /// row holding only that word, and records each word's glyph groups.
    fn resolve_natural(&mut self) {
        let Some(words) = self.natural.clone() else { return };
        let misses = words.take_misses();
        if misses.is_empty() {
            return;
        }
        let badge_weight = self.badge_weight();
        let mut scratch = std::mem::take(&mut self.row_scratch);
        let mut buffer = self.spare_rows.pop().unwrap_or_else(|| self.new_row_buffer());
        for key in misses {
            let groups = self.shape_word(&mut buffer, &key, badge_weight, &mut scratch);
            words.insert(key, groups);
        }
        self.spare_rows.push(buffer);
        self.row_scratch = scratch;
        self.natural_resolved = true;
    }

    /// The glyph groups of one natural-width word in its face, or None when it has no left-to-right
    /// layout (a right-to-left glyph, or nothing drawn).
    fn shape_word(&mut self, buffer: &mut Buffer, key: &crate::natural_width::WordKey, badge_weight: Weight, scratch: &mut RowScratch) -> Option<Vec<crate::natural_width::Group>> {
        let face = self.faces.get(key.face as usize)?;
        let (cw, ch) = face.cell;
        let family = self.drawn_family(&face.key.family);
        let row = crate::scene::natural_row(key, (0.0, 0.0), crate::palette::rgb(255, 255, 255), 0, false, crate::layout::Rect { x: 0.0, y: 0.0, w: (key.cuts.len() as f32 + 8.0) * cw * 4.0, h: ch });
        self.shape_row(buffer, &row, &family, badge_weight, scratch);
        let mut glyphs = Vec::new();
        for run in buffer.layout_runs() {
            for g in run.glyphs {
                if g.level.is_rtl() {
                    return None;
                }
                glyphs.push((g.start, g.x, g.w));
            }
        }
        crate::natural_width::groups_of(glyphs, &key.cuts).filter(|g| !g.is_empty())
    }

    /// Says whether the card can view a texture in a second format (`render_fx_gpu::view_formats_supported`).
    pub fn set_view_formats(&mut self, ok: bool) {
        self.look += u64::from(ok != self.view_formats);
        self.view_formats = ok;
    }

    /// Draws text rows through the row renderer (on by default) or prepares every row each frame.
    /// The pixels are the same either way.
    pub fn set_row_instances(&mut self, on: bool) {
        if on == self.row_instances {
            return;
        }
        self.row_instances = on;
        if !on {
            // Lets go of every glyph the kept rows hold.
            self.row_text.release(&mut self.glyph_atlas);
        }
    }

    /// How many rows the row renderer prepared since it was made (it is made again on a new device).
    pub fn row_prepares(&self) -> u64 {
        self.row_text.prepared_rows()
    }

    #[cfg(not(target_os = "macos"))]
    /// The device and queue this renderer draws with (not for a `cpu_only` one).
    pub fn gpu(&self) -> (&wgpu::Device, &wgpu::Queue) {
        let g = self.gpu.as_ref().expect("a renderer made with a device");
        (&g.device, &g.queue)
    }

    #[cfg(not(target_os = "macos"))]
    /// `draw_offscreen`, optionally through a render plugin chain.
    pub fn draw_offscreen_fx(&mut self, frame: &Frame, fx: Option<(&mut crate::render_fx_gpu::Chain, &crate::render_fx::Uniforms)>, w: u32, h: u32) -> Result<Vec<u8>, String> {
        let (device, queue, format) = match &self.gpu {
            Some(g) => (g.device.clone(), g.queue.clone(), g.draw.format()),
            None => return Err(NO_DEVICE.into()),
        };
        let max = device.limits().max_texture_dimension_2d;
        if w == 0 || h == 0 || w > max || h > max {
            return Err(format!("an image of {w} x {h} pixels is larger than the graphics card allows ({max})"));
        }
        let raw_format = format.remove_srgb_suffix();
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            // A second view only where the card has them (not OpenGL) and the format has an sRGB twin.
            view_formats: if self.view_formats && format.is_srgb() { std::slice::from_ref(&raw_format) } else { &[] },
        });
        let view = tex.create_view(&Default::default());
        let raw = (self.view_formats && format.is_srgb()).then(|| tex.create_view(&wgpu::TextureViewDescriptor { format: Some(raw_format), ..Default::default() }));
        match fx {
            Some((chain, uniforms)) => {
                let out = if chain.wants_raw_out() { raw.as_ref().unwrap_or(&view) } else { &view };
                self.draw_fx(frame, chain, uniforms, out, w, h)?;
                // The screenshot's picture now fills the frame texture, not the window's.
                chain.set_frame_drawn(false);
            }
            None => self.draw_with(frame, &view, raw.as_ref(), w, h)?,
        }
        // Rows are copied out padded to 256 bytes, then the padding is dropped. A wide (half
        // float) target reads back as 8 bytes a texel and is brought to sRGB bytes below.
        let wide = format == wgpu::TextureFormat::Rgba16Float;
        let row = w * if wide { 8 } else { 4 };
        let padded = row.div_ceil(256) * 256;
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("offscreen read"),
            size: (padded * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        queue.submit(Some(enc.finish()));
        let (tx, rx) = std::sync::mpsc::channel();
        buf.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| format!("waiting for the graphics card: {e:?}"))?;
        rx.recv().map_err(|e| e.to_string())?.map_err(|e| format!("reading the image back: {e:?}"))?;
        let data = buf.slice(..).get_mapped_range().map_err(|e| format!("reading the image back: {e:?}"))?.to_vec();
        let bgra = matches!(format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as usize {
            let line = &data[y * padded as usize..y * padded as usize + row as usize];
            if wide {
                for t in line.as_chunks::<8>().0 {
                    out.extend_from_slice(&wide_texel_to_srgb8(*t));
                }
            } else if bgra {
                for p in line.as_chunks::<4>().0 {
                    out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
                }
            } else {
                out.extend_from_slice(line);
            }
        }
        Ok(out)
    }

    /// `frame.underlines` cut around the ink of the glyphs in their row (`SolidUnderlines` off). Only
    /// rows that carry a stroke are measured, and each glyph's ink placement is looked up once and
    /// kept in `ink_cache`, so a steady screen costs a hash lookup per glyph, not a rasterization.
    fn gapped_underlines<'f>(&mut self, frame: &'f Frame, rows: &[TextRow]) -> std::borrow::Cow<'f, [Quad]> {
        if !frame.gap_underlines || frame.underlines.is_empty() {
            return std::borrow::Cow::Borrowed(&frame.underlines);
        }
        if self.ink_cache.len() > INK_CACHE_MAX {
            self.ink_cache.clear();
        }
        let mut bands = Vec::new();
        for (slot, row) in self.buffers.iter().zip(rows) {
            let ch = self.faces.get(row.face as usize).unwrap_or(&self.faces[0]).cell.1;
            // A badge is drawn behind the text; iTerm2's mask never sees it.
            if row.spans.iter().any(|s| s.badge) {
                continue;
            }
            let (top, bottom) = (row.y, row.y + ch * row.scale);
            let (left, right) = (row.clip.x, row.clip.x + row.clip.w);
            let holds = |q: &Quad| q.rect.y >= top - 0.5 && q.rect.y + q.rect.h <= bottom + 0.5 && q.rect.x < right && q.rect.x + q.rect.w > left;
            if !frame.underlines.iter().any(holds) {
                continue;
            }
            let mut inks = Vec::new();
            for run in slot.0.layout_runs() {
                let line_y = run.line_y.round() as i32;
                for g in run.glyphs.iter() {
                    let p = g.physical((row.x, row.y), 1.0);
                    let swash = &mut self.swash;
                    let fonts = &mut self.font_system;
                    let place = *self.ink_cache.entry(p.cache_key).or_insert_with(|| {
                        swash.get_image_uncached(fonts, p.cache_key).filter(|i| i.placement.width > 0 && i.placement.height > 0).map(|i| (i.placement.left, i.placement.top, i.placement.width, i.placement.height))
                    });
                    if let Some((l, t, w, h)) = place {
                        inks.push(((p.x + l) as f32, (p.y + line_y - t) as f32, w as f32, h as f32));
                    }
                }
            }
            crate::underline::merge_band(&mut bands, crate::underline::Band { top, bottom, left, right, inks });
        }
        std::borrow::Cow::Owned(crate::underline::cut_quads_around(&frame.underlines, &bands, 1.0))
    }

    /// The second copies of bold terminal text whose face has no bold weight (iTerm2's `fakeBold`
    /// double strike): one row per such row, one physical pixel to the right, carrying only the
    /// bold spans (every other span is blank advance of the same width, so nothing else is
    /// struck twice). They come after `frame.rows`, which keeps the row indexes the underline
    /// gaps read (`gapped_underlines`) and never take part in those gaps.
    fn double_strikes(&self, rows: &[TextRow]) -> Vec<TextRow> {
        use unicode_width::UnicodeWidthChar;
        let struck = |s: &Span| s.fake_bold && s.bold && !(s.icon || s.badge || s.toolbelt || s.prose);
        let blank = |text: &str| {
            let mut out = String::with_capacity(text.len());
            for c in text.chars() {
                out.extend(std::iter::repeat_n(' ', c.width().unwrap_or(0)));
            }
            out
        };
        let mut out = Vec::new();
        for row in rows {
            let face = self.face_of(row.face);
            if !(face.use_bold && face.bold.is_none() && row.spans.iter().any(struck)) {
                continue;
            }
            // iTerm2 shifts an anti-aliased copy by `antiAliasedShift` and an aliased one by a
            // pixel (`iTermTextDrawingHelper.m:2340`): one copy per shift among the row's struck spans.
            let mut shifts: Vec<f32> = Vec::new();
            for s in row.spans.iter().filter(|s| struck(s)) {
                let shift = fonts::double_strike_shift(fonts::MaskMode::from_code(s.mask), self.scale);
                if !shifts.contains(&shift) {
                    shifts.push(shift);
                }
            }
            for shift in shifts {
                let hit = |s: &Span| struck(s) && fonts::double_strike_shift(fonts::MaskMode::from_code(s.mask), self.scale) == shift;
                out.push(TextRow {
                    x: row.x + shift,
                    spans: row.spans.iter().map(|s| if hit(s) { s.clone() } else { Span { text: blank(&s.text), color: s.color, bold: false, italic: false, alt_font: s.alt_font, icon: s.icon, prose: s.prose, badge: s.badge, toolbelt: s.toolbelt, fake_bold: false, ligatures: s.ligatures, mask: s.mask, font: s.font, hdr: s.hdr } }).collect(),
                    ..row.clone()
                });
            }
        }
        out
    }

    /// A row whose spans differ in ligature level, as one row per run of equal level: cosmic-text
    /// shapes a whole word with the features of its first span, so a run at another level must
    /// be shaped on its own. Each run sits at its cell (the width of the text before it, in
    /// cells), and a row of one level is left as it is. Every frame row keeps its own slot (its
    /// first run, or the whole row); the later runs follow all of them, so a split that comes
    /// and goes (the cursor moving through ligature text) does not reshape the rows after it.
    fn split_levels(&self, rows: &[TextRow]) -> Vec<TextRow> {
        use unicode_width::UnicodeWidthChar;
        let mut out = Vec::with_capacity(rows.len());
        let mut later = Vec::new();
        for row in rows {
            if row.spans.windows(2).all(|w| w[0].ligatures == w[1].ligatures) {
                out.push(row.clone());
                continue;
            }
            let cw = self.face_of(row.face).cell.0 * row.scale;
            let mut at = 0.0;
            let mut run: Vec<Span> = Vec::new();
            let mut start = 0.0;
            let mut first = true;
            let mut put = |run: Vec<Span>, start: f32, first: &mut bool| {
                let piece = TextRow { x: row.x + start, spans: run.into(), ..row.clone() };
                if std::mem::take(first) { out.push(piece) } else { later.push(piece) }
            };
            for s in row.spans.iter() {
                if run.last().is_some_and(|l| l.ligatures != s.ligatures) {
                    put(std::mem::take(&mut run), start, &mut first);
                    start = at;
                }
                run.push(s.clone());
                at += s.text.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>() as f32 * cw;
            }
            put(run, start, &mut first);
        }
        out.extend(later);
        out
    }

    /// The frame's box and block glyphs as glyphon custom glyphs, grouped by clip rectangle. Each
    /// cell is snapped to whole pixels on both edges (`round(x)` to `round(x + w)`), so neighbors
    /// meet exactly at a fractional cell width; a cell of no size, or too big, is skipped.
    fn glyph_groups(&mut self, glyphs: &[crate::scene::CellGlyph], groups: &mut Vec<(Bounds, Vec<CustomGlyph>)>) {
        // Last frame's groups keep their glyph lists' storage.
        let mut n = 0;
        self.clips.clear();
        for g in glyphs {
            let (x0, x1) = (g.rect.x.round(), (g.rect.x + g.rect.w).round());
            let (y0, y1) = (g.rect.y.round(), (g.rect.y + g.rect.h).round());
            let (w, h) = (x1 - x0, y1 - y0);
            if !(w >= 1.0 && h >= 1.0 && w <= 1024.0 && h <= 1024.0) {
                continue;
            }
            let Some(id) = self.custom.id(g.c, self.scale) else { continue };
            let glyph = CustomGlyph { id, left: x0, top: y0, width: w, height: h, color: Some(Color::rgb(g.color.r, g.color.g, g.color.b)), snap_to_physical_pixel: true, metadata: 0 };
            // Grouped by the clip itself, not its rounded bounds.
            match self.clips.iter().rposition(|clip| *clip == g.clip) {
                Some(at) => groups[at].1.push(glyph),
                None => {
                    let c = g.clip;
                    let bounds = [c.x.round() as i32, c.y.round() as i32, (c.x + c.w).round() as i32, (c.y + c.h).round() as i32];
                    if n < groups.len() {
                        groups[n].0 = bounds;
                        groups[n].1.clear();
                        groups[n].1.push(glyph);
                    } else {
                        groups.push((bounds, vec![glyph]));
                    }
                    self.clips.push(c);
                    n += 1;
                }
            }
        }
        groups.truncate(n);
    }

    #[cfg(not(target_os = "macos"))]
    pub fn draw(&mut self, frame: &Frame, view: &wgpu::TextureView, width: u32, height: u32) -> Result<(), String> {
        self.draw_with(frame, view, None, width, height)
    }

    #[cfg(not(target_os = "macos"))]
    /// `draw`, with `raw` a view of the same target in its non-sRGB format. A fading frame needs it
    /// on an sRGB target (the target must list that format in its view formats); without it the
    /// fade runs on `view`, which is exact only on a non-sRGB target.
    pub fn draw_with(&mut self, frame: &Frame, view: &wgpu::TextureView, raw: Option<&wgpu::TextureView>, width: u32, height: u32) -> Result<(), String> {
        if self.gpu.is_none() {
            return Err(NO_DEVICE.into());
        }
        let (list, up) = self.prepare(frame, width, height)?;
        let g = self.gpu.as_mut().expect("checked above");
        let drawn = g.draw.run(&g.device, &g.queue, &list, &up, view, raw);
        self.recycle(list, up);
        drawn
    }

    #[cfg(not(target_os = "macos"))]
    /// `draw_with` recording into `encoder` without submitting. Returns true if `after` ran inside
    /// the main render pass (false when a fade pass followed).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_with_into(
        &mut self,
        frame: &Frame,
        view: &wgpu::TextureView,
        raw: Option<&wgpu::TextureView>,
        width: u32,
        height: u32,
        encoder: &mut wgpu::CommandEncoder,
        after: Option<&mut dyn FnMut(&mut wgpu::RenderPass<'static>)>,
    ) -> Result<bool, String> {
        if self.gpu.is_none() {
            return Err(NO_DEVICE.into());
        }
        let (list, up) = self.prepare(frame, width, height)?;
        let g = self.gpu.as_mut().expect("checked above");
        let drawn = g.draw.encode(&g.device, &g.queue, encoder, &list, &up, view, raw, after);
        self.recycle(list, up);
        drawn
    }

    /// Hands a drawn frame's list and uploads back, so the next `prepare` reuses their storage.
    pub(crate) fn recycle(&mut self, list: DrawList, up: Uploads) {
        self.spare = Some((list, up));
    }

    /// A buffer for a row's text, before it is shaped.
    pub(crate) fn new_row_buffer(&mut self) -> Buffer {
        let metrics = Metrics::new(self.font_px, self.cell.1);
        Buffer::new(&mut self.font_system, metrics)
    }

    /// Shapes `row` into `buffer`, a new buffer or one that held another row: every setting the
    /// row's shape depends on is set again. `family` is the row's face's drawn family. The cluster
    /// fixes it applied are left in `scratch.fixes`.
    fn shape_row(&mut self, buffer: &mut Buffer, row: &TextRow, family: &str, badge_weight: Weight, scratch: &mut RowScratch) {
        // The row's own face: its fonts, pixel size and cell (a row of another face is never
        // shaped with these).
        let face = self.faces.get(row.face as usize).unwrap_or(&self.faces[0]);
        let ((cw, ch), px) = (face.cell, face.px);
        let alt_family = face.key.alt_family.as_deref();
        let (bold_weight, use_bold, use_italic, regular_weight) = (face.bold, face.use_bold, face.use_italic, face.key.weight);
        let table_fonts = &face.table_fonts;
        let metrics = Metrics::new(px * row.scale, ch * row.scale);
        buffer.set_metrics_and_size(metrics, Some(row.clip.w + cw * row.scale), Some(ch * row.scale));
        buffer.set_wrap(Wrap::None);
        // Terminal text of a monospace face places its own glyphs on the grid: each span is
        // tracked by the cell minus its font's advance, so a glyph keeps its natural size at
        // the start of its cell (iTerm2's horizontal spacing), and a wider bold or a Special
        // Font Config entry still fits. Whatever the shaper then advances differently (a
        // ligature, a glyph wider than "W") is corrected per cluster (`cluster_fixes`).
        // cosmic-text's monospace width is not used there: it rounds advances to multiples of
        // cell / px, which drifts at a fractional px (any zoom step). The toolbelt keeps its
        // own advance.
        let terminal = !row.spans.iter().any(|s| s.prose || s.badge || s.icon || s.toolbelt);
        let own_advance = terminal && face.monospace;
        buffer.set_monospace_width((!own_advance && !row.spans.iter().any(|s| s.toolbelt)).then_some(cw));
        let mut tracking = std::mem::take(&mut scratch.tracking);
        tracking.clear();
        tracking.extend(row.spans.iter().map(|s| {
            if !own_advance || s.alt_font {
                return 0.0;
            }
            // The font and size the span draws in (a Special Font Config entry's own).
            let (font, size) = table_font(s, table_fonts).map_or((family, px), |(f, size)| (f, size.unwrap_or(px)));
            let (weight, italic) = terminal_style(s, regular_weight, use_bold, bold_weight, use_italic);
            let entry = if table_font(s, table_fonts).is_some() { s.font } else { 0 };
            let advance = *self.advances.entry((row.face, entry, weight.0, italic)).or_insert_with(|| w_advance(&mut self.font_system, font, weight, italic, size));
            if advance > 0.0 { (cw - advance) / size } else { 0.0 }
        }));
        let base = Attrs::new().family(Family::Name(family));
        let alt = alt_family.map(|f| Attrs::new().family(Family::Name(f)));
        let icons = Attrs::new().family(Family::Name(&self.icon_family));
        let prose = Attrs::new().family(Family::Name(&self.prose_family));
        let badge = Attrs::new().family(Family::Name(&self.badge_family));
        let toolbelt = Attrs::new().family(Family::Name(&self.toolbelt_family));
        let attrs: Vec<Attrs> = row.spans.iter().zip(&tracking).map(|(s, &tracking)| {
            // A terminal span a Special Font Config entry draws takes that entry's font and size.
            let start = if let Some((family, size)) = table_font(s, table_fonts) {
                let attrs = Attrs::new().family(Family::Name(family));
                match size {
                    Some(px) => attrs.metrics(Metrics::new(px * row.scale, ch * row.scale)),
                    None => attrs,
                }
            } else if s.icon {
                icons.clone()
            } else if s.badge {
                badge.clone()
            } else if s.toolbelt {
                toolbelt.clone()
            } else if s.prose {
                prose.clone()
            } else if s.alt_font {
                alt.clone().unwrap_or_else(|| base.clone())
            } else {
                base.clone()
            };
            // Terminal text follows its profile's switches (Use Bold Font, Use Italic Font);
            // chrome and prose never do. A terminal bold span draws in the face's bold weight,
            // or in the regular one when none is heavy enough (the double strike is a second row).
            let terminal = !(s.icon || s.badge || s.toolbelt || s.prose);
            let (weight, slant) = if s.badge {
                (badge_weight, s.italic)
            } else if terminal {
                terminal_style(s, regular_weight, use_bold, bold_weight, use_italic)
            } else {
                (if s.bold { Weight::BOLD } else { Weight::NORMAL }, s.italic)
            };
            // Terminal text shapes with its ligature level's features. Non-ASCII text at level 0
            // is one cell per piece (or a joined run of a cursive script), so it keeps the
            // shaper's own features: nothing can ligate there and Arabic keeps its forms.
            let chosen = if s.alt_font { &face.key.non_ascii_features } else { &face.key.ascii_features };
            let start = if terminal && (s.ligatures > 0 || s.text.is_ascii()) { start.font_features(fonts::features_with(s.ligatures, chosen)) } else { start };
            // Terminal text carries its mask mode in the glyph cache key (`from_bits_retain`
            // keeps Termurion's bits), so each mode is cached apart and filtered in glyphon.
            let start = if terminal { start.cache_key_flags(CacheKeyFlags::from_bits_retain(fonts::MaskMode::from_code(s.mask).flags())) } else { start };
            let start = if tracking != 0.0 { start.letter_spacing(tracking) } else { start };
            let attrs = start
                .color(Color::rgb(s.color.r, s.color.g, s.color.b))
                .weight(weight)
                .style(if slant { Style::Italic } else { Style::Normal });
            // The glyphs the row's gain applies to (the shader boosts only these).
            let attrs = if s.hdr { attrs.metadata(glyphon::GLYPH_META_HDR) } else { attrs };
            attrs
        }).collect();
        buffer.set_rich_text(pieces(&row.spans, &attrs, &tracking, &[]), &base, Shaping::Advanced, None);
        // A terminal piece starts at its cell, the row's x, also when it reads right to left
        // (cosmic-text lays an RTL line out from the right edge of the buffer by default).
        if terminal {
            left_align(buffer);
        }
        buffer.shape_until_scroll(&mut self.font_system, false);
        self.shapes += 1;
        scratch.fixes.clear();
        if own_advance {
            cluster_fixes(buffer, &row.spans, cw * row.scale, &mut scratch.text, &mut scratch.fixes);
            if !scratch.fixes.is_empty() {
                buffer.set_rich_text(pieces(&row.spans, &attrs, &tracking, &scratch.fixes), &base, Shaping::Advanced, None);
                left_align(buffer);
                buffer.shape_until_scroll(&mut self.font_system, false);
                self.shapes += 1;
            }
        }
        drop(attrs);
        scratch.tracking = tracking;
    }

    #[cfg(test)]
    pub(crate) fn spare_rows_held(&self) -> usize {
        self.spare_rows.len()
    }

    #[cfg(test)]
    /// `shape_row` as `prepare` calls it, returning the cluster fixes.
    pub(crate) fn shape_row_into(&mut self, buffer: &mut Buffer, row: &TextRow) -> Vec<(usize, f32)> {
        let drawn: Vec<String> = self.faces.iter().map(|f| self.drawn_family(&f.key.family)).collect();
        let family = drawn.get(row.face as usize).unwrap_or(&drawn[0]);
        let mut scratch = std::mem::take(&mut self.row_scratch);
        let badge_weight = self.badge_weight();
        self.shape_row(buffer, row, family, badge_weight, &mut scratch);
        let fixes = scratch.fixes.clone();
        self.row_scratch = scratch;
        fixes
    }

    /// The CPU half of a draw: shapes the rows, prepares their glyphs (atlas changes and glyph
    /// instances), builds the vertex lists and works out which bytes of the persistent buffers
    /// change. No GPU is touched. It already counts the returned list's row writes and the
    /// `Uploads` as on the GPU: they must reach the backend before the next `prepare`, or the
    /// GPU falls behind for good. A failed glyph prepare (a full atlas) keeps what it wrote for
    /// the next frame.
    pub(crate) fn prepare(&mut self, frame: &Frame, width: u32, height: u32) -> Result<(DrawList, Uploads), String> {
        self.resolve_natural();
        let mixed = frame.rows.iter().any(|r| r.spans.windows(2).any(|w| w[0].ligatures != w[1].ligatures));
        let split;
        let rows: &[TextRow] = if mixed {
            split = self.split_levels(&frame.rows);
            &split
        } else {
            &frame.rows
        };
        let doubles = self.double_strikes(rows);
        let all_rows: Vec<&TextRow> = rows.iter().chain(&doubles).collect();
        // Last frame's buffers, found again by what shaped them. The ones no row takes are spares
        // for this frame's new rows, so the cache never holds more than one frame of rows.
        let bold_badge = self.badge_bold;
        let shapes = self.shapes;
        let mut scratch = std::mem::take(&mut self.row_scratch);
        let mut used = std::mem::take(&mut self.buffers);
        scratch.old.clear();
        scratch.old.extend(used.drain(..).map(Some));
        scratch.keys.clear();
        scratch.keys.extend(scratch.old.iter().enumerate().filter_map(|(i, o)| o.as_ref().map(|(_, spans, w, scale, face, bold, _)| (shape_hash(spans, *w, *scale, *face, *bold), i))));
        scratch.keys.sort_unstable();
        scratch.found.clear();
        for row in all_rows.iter().copied() {
            // Two rows with the same text each take their own buffer, so both draw.
            let h = shape_hash(&row.spans, row.clip.w, row.scale, row.face, bold_badge);
            let from = scratch.keys.partition_point(|k| k.0 < h);
            let old = &mut scratch.old;
            let hit = scratch.keys[from..].iter().take_while(|k| k.0 == h).map(|k| k.1).find(|&i| matches!(&old[i], Some((_, s, w, sc, f, b, _)) if *s == row.spans && *w == row.clip.w && *sc == row.scale && *f == row.face && *b == bold_badge));
            scratch.found.push(hit.and_then(|i| old[i].take()));
        }
        self.spare_rows.extend(scratch.old.drain(..).flatten().map(|(buffer, ..)| buffer));
        // Each face's drawn family, looked up once a row needs shaping.
        let mut drawn: Vec<String> = Vec::new();
        let badge_weight = self.badge_weight();
        let mut found_rows = std::mem::take(&mut scratch.found);
        let mut misses = 0;
        for (row, found) in all_rows.iter().copied().zip(found_rows.drain(..)) {
            if let Some(found) = found {
                used.push(found);
                continue;
            }
            if drawn.is_empty() {
                drawn = self.faces.iter().map(|f| self.drawn_family(&f.key.family)).collect();
            }
            misses += 1;
            let mut buffer = self.spare_rows.pop().unwrap_or_else(|| self.new_row_buffer());
            let family = drawn.get(row.face as usize).unwrap_or(&drawn[0]);
            self.shape_row(&mut buffer, row, family, badge_weight, &mut scratch);
            self.serial += 1;
            used.push((buffer, row.spans.clone(), row.clip.w, row.scale, row.face, bold_badge, self.serial));
        }
        scratch.found = found_rows;
        self.row_scratch = scratch;
        // Spares are kept for as many new rows as this frame or the last had, no more.
        self.spare_rows.truncate(misses.max(self.last_misses));
        self.last_misses = misses;
        self.buffers = used;
        if self.shapes != shapes {
            self.font_system.shape_run_cache.trim(SHAPE_KEEP_FRAMES);
        }

        let (mut list, mut up) = self.spare.take().unwrap_or_default();
        up.reset();
        if !std::mem::take(&mut self.unsent) {
            list.rows.clear_writes();
        }
        let mut groups = std::mem::take(&mut self.groups);
        self.glyph_groups(&frame.glyphs, &mut groups);
        let prepared = self.prepare_text(&all_rows, &groups, width, height, &mut list);
        self.groups = groups;
        if let Err(e) = prepared {
            // No trim here: the failed frame's glyphs stay in use until the next frame that
            // prepares, as when `run` failed before (the next success trims them).
            // The atlas keeps its changes until they are taken; the row writes wait in the list.
            self.spare = Some((list, up));
            self.unsent = true;
            return Err(e);
        }
        self.glyph_atlas.take_ops(&mut up.atlas);

        // Underline strokes lie under the overlay (the dimming, the cursor extras); with gaps on they
        // break around the ink of the glyphs in their row, strikethrough stays whole.
        let underlines = self.gapped_underlines(frame, rows);
        let fade = (frame.fade < 1.0).then(|| frame.fade.clamp(0.0, 1.0));
        let cover = Quad { rect: crate::layout::Rect { x: 0.0, y: 0.0, w: width as f32, h: height as f32 }, color: [0.0; 4] };
        let [under, over, pops, picture, picture_below, picture_over, backdrop, covers] = &mut self.verts;
        quad_vertices(&frame.quads, under);
        quad_vertices(underlines.iter().chain(&frame.strikes).chain(&frame.scrollbars).chain(&frame.overlay), over);
        quad_vertices(&frame.popups, pops);
        image_vertices(&frame.images, picture);
        image_vertices(&frame.images_below, picture_below);
        image_vertices(&frame.images_over, picture_over);
        image_vertices(&frame.backgrounds, backdrop);
        quad_vertices(fade.map(|_| &cover), covers);
        for which in QuadBuf::ALL {
            // An empty list (the cover with no fade) writes nothing.
            self.shadows[which.index()].write(bytemuck::cast_slice(&self.verts[which.index()]), &mut up);
        }
        // Six vertices of 6 floats per quad.
        let verts = |v: &[f32]| 0..(v.len() / 6) as u32;
        let images = |out: &mut Vec<ImageDraw>, list: &[crate::scene::ImageQuad]| {
            out.clear();
            out.extend(list.iter().enumerate().map(|(i, q)| ImageDraw { key: q.key, repeat: q.repeat, size: q.size, pixels: q.pixels.clone(), vertices: (i * 6) as u32..(i * 6 + 6) as u32 }));
        };
        images(&mut list.backdrop, &frame.backgrounds);
        images(&mut list.picture_below, &frame.images_below);
        images(&mut list.picture, &frame.images);
        images(&mut list.picture_over, &frame.images_over);
        list.clear = frame.clear;
        list.size = (width, height);
        list.quad_uniform = [width as f32, height as f32, crate::draw_list::quad_flags(frame.hdr.output_p3, false), 0.0];
        list.hdr = frame.hdr;
        list.under = verts(&self.verts[QuadBuf::Under.index()]);
        list.pops = verts(&self.verts[QuadBuf::Pops.index()]);
        list.over = verts(&self.verts[QuadBuf::Over.index()]);
        list.fade = fade;
        Ok((list, up))
    }

    /// The text of a frame on the CPU: the rows (through the row renderer when it is on), then the
    /// box and block glyphs, into `list.rows` and `list.glyphs`. `rows` pairs with `self.buffers`.
    fn prepare_text(&mut self, rows: &[&TextRow], groups: &[(Bounds, Vec<CustomGlyph>)], width: u32, height: u32, list: &mut DrawList) -> Result<(), String> {
        let resolution = glyphon::Resolution { width, height };
        let clip = |r: &TextRow| TextBounds { left: r.clip.x as i32, top: r.clip.y as i32, right: (r.clip.x + r.clip.w) as i32, bottom: (r.clip.y + r.clip.h) as i32 };
        let white = Color::rgb(255, 255, 255);
        let shaped = self.buffers.iter().zip(rows.iter().copied());
        // A row's scale is already in its buffer's metrics, so every area draws at scale 1.
        let areas = shaped.clone().map(|((buffer, ..), r)| TextArea { buffer, left: r.x, top: r.y, scale: 1.0, bounds: clip(r), default_color: white, custom_glyphs: &[], gain: r.gain });
        let row_areas = shaped.map(|((buffer, .., serial), r)| RowArea { serial: *serial, buffer, left: r.x, top: r.y, bounds: clip(r), default_color: white, gain: r.gain });
        // Box and block glyphs: one more `TextArea` per clip rectangle, an empty buffer carrying the
        // glyphs as custom glyphs (rasterized by `boxdraw` on request, cached by id and size).
        let blank = &self.blank;
        let glyph_areas = groups.iter().map(|(b, glyphs)| TextArea { buffer: blank, left: 0.0, top: 0.0, scale: 1.0, bounds: TextBounds { left: b[0], top: b[1], right: b[2], bottom: b[3] }, default_color: white, custom_glyphs: glyphs, gain: 1.0 });
        let custom = &self.custom;
        let rasterize = |request: RasterizeCustomGlyphRequest| {
            // Total for every interned id: the same mask each time, never `None` once it was `Some`.
            let (c, scale) = custom.get(request.id)?;
            Some(RasterizedCustomGlyph { data: crate::boxdraw::rasterize(c, request.width, request.height, scale), content_type: ContentType::Mask })
        };
        let failed = |e: glyphon::PrepareError| format!("text prepare: {e:?}");
        list.rows.batches.clear();
        if self.row_instances {
            // The rows, then the box and block glyphs, both on one atlas: when either grows it, the
            // rows prepare again, until neither moves it.
            loop {
                self.row_text.prepare_cpu(&mut self.font_system, &mut self.glyph_atlas, resolution, row_areas.clone(), &mut self.swash, &rasterize, &mut list.rows).map_err(failed)?;
                let seen = self.glyph_atlas.generation();
                self.text.prepare_cpu(&mut self.font_system, &mut self.glyph_atlas, resolution, glyph_areas.clone(), &mut self.swash, &rasterize, &mut list.glyphs).map_err(failed)?;
                if self.glyph_atlas.generation() == seen {
                    break;
                }
            }
        } else {
            self.text.prepare_cpu(&mut self.font_system, &mut self.glyph_atlas, resolution, areas.chain(glyph_areas), &mut self.swash, &rasterize, &mut list.glyphs).map_err(failed)?;
        }
        // The frame is prepared: nothing it used is in use any more.
        self.glyph_atlas.trim();
        Ok(())
    }
}

/// Measured widths, (text, size bits) to pixels, capped by the bytes of text held: a run
/// longer than `WIDTH_CACHE_LONGEST` is measured every time (a wrapped Notes line is short; a
/// whole pasted paragraph is not worth keeping), and past `WIDTH_CACHE_BYTES` the cache starts
/// over.
#[derive(Default)]
struct WidthCache {
    map: std::collections::HashMap<(String, u32), f32>,
    bytes: usize,
}

const WIDTH_CACHE_LONGEST: usize = 512;
const WIDTH_CACHE_BYTES: usize = 8 << 20;

impl WidthCache {
    fn get(&self, text: &str, size: u32) -> Option<f32> {
        if text.len() > WIDTH_CACHE_LONGEST {
            return None;
        }
        self.map.get(&(text.to_string(), size)).copied()
    }

    fn insert(&mut self, text: &str, size: u32, w: f32) {
        if text.len() > WIDTH_CACHE_LONGEST {
            return;
        }
        if self.bytes + text.len() > WIDTH_CACHE_BYTES {
            self.clear();
        }
        if self.map.insert((text.to_string(), size), w).is_none() {
            self.bytes += text.len();
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
    }
}

/// IEEE half-float bits as an f32.
pub(crate) fn half_to_f32(bits: u16) -> f32 {
    let (e, m) = (((bits >> 10) & 0x1f) as i32, (bits & 0x3ff) as f32);
    let v = match e {
        0 => m * 2f32.powi(-24),
        31 if m == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    };
    if bits >> 15 == 1 { -v } else { v }
}

/// One `Rgba16Float` texel (linear scRGB, little endian) as the 8-bit sRGB bytes a screenshot holds:
/// color through the extended sRGB curve, clamped, rounded; alpha as it is.
pub(crate) fn wide_texel_to_srgb8(t: [u8; 8]) -> [u8; 4] {
    let ch = |i: usize| half_to_f32(u16::from_le_bytes([t[i * 2], t[i * 2 + 1]]));
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [byte(crate::hdr::ext_encode(ch(0))), byte(crate::hdr::ext_encode(ch(1))), byte(crate::hdr::ext_encode(ch(2))), byte(ch(3))]
}

/// One GPU per test process (final review fix 1). Every test that needs a device takes it from
/// here: the instance, adapter and device are made once, under `LOCK`, and never dropped, so no
/// `vkDestroyInstance` ever runs while another thread creates one.
#[cfg(test)]
pub(crate) mod test_gpu {
    use std::sync::Mutex;
    #[cfg(not(target_os = "macos"))]
    use std::sync::OnceLock;

    /// Serializes anything that makes its own instance against the shared one's creation.
    pub(crate) static LOCK: Mutex<()> = Mutex::new(());
    #[cfg(not(target_os = "macos"))]
    static GPU: OnceLock<(wgpu::Instance, wgpu::Adapter, wgpu::Device, wgpu::Queue)> = OnceLock::new();

    #[cfg(not(target_os = "macos"))]
    /// The shared device and queue. On GL the calling test thread also takes the GL lock (`serial_on_gl`).
    pub(crate) fn shared() -> (wgpu::Device, wgpu::Queue) {
        let (_, adapter, device, queue) = shared_all();
        serial_on_gl(&adapter);
        (device, queue)
    }

    #[cfg(not(target_os = "macos"))]
    /// GL has one context behind a lock that panics after a second ("most-likely a deadlock"), and
    /// drawing from several threads at once on it gives black pictures. So on GL each test thread
    /// takes this lock once, on first use, and keeps it until the test ends: tests run one at a time.
    pub(crate) fn serial_on_gl(adapter: &wgpu::Adapter) {
        use std::cell::RefCell;
        use std::sync::MutexGuard;
        static ONE: Mutex<()> = Mutex::new(());
        thread_local!(static HELD: RefCell<Option<MutexGuard<'static, ()>>> = const { RefCell::new(None) });
        if adapter.get_info().backend != wgpu::Backend::Gl {
            return;
        }
        HELD.with(|h| {
            let mut h = h.borrow_mut();
            if h.is_none() {
                *h = Some(ONE.lock().unwrap_or_else(|e| e.into_inner()));
            }
        });
    }

    #[cfg(not(target_os = "macos"))]
    /// The shared instance and adapter with the device and queue (a probe that needs a surface).
    pub(crate) fn shared_all() -> (wgpu::Instance, wgpu::Adapter, wgpu::Device, wgpu::Queue) {
        GPU.get_or_init(|| {
            let _gpu = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            // FXC, as the app uses (make_handles): a dxcompiler.dll on PATH must not change what passes.
            let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
            desc.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
            // TERMURION_TEST_BACKEND (gl, vulkan, metal, dx12) picks the backend; unset keeps the default.
            if let Ok(name) = std::env::var("TERMURION_TEST_BACKEND") {
                desc.backends = match name.as_str() {
                    "gl" => wgpu::Backends::GL,
                    "vulkan" => wgpu::Backends::VULKAN,
                    "metal" => wgpu::Backends::METAL,
                    "dx12" => wgpu::Backends::DX12,
                    other => panic!("TERMURION_TEST_BACKEND={other}: use gl, vulkan, metal or dx12"),
                };
            }
            let instance = wgpu::Instance::new(desc);
            // The discrete GPU where there are two: some integrated drivers (an Intel UHD 770 on
            // Vulkan and DX12) draw a stray text pixel now and then from identical commands.
            let pick = wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, ..Default::default() };
            let adapter = pollster::block_on(instance.request_adapter(&pick)).unwrap();
            let made = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
            // Kept for the life of the process: dropping an instance is the racy call.
            let (device, queue) = made;
            (instance, adapter, device, queue)
        })
        .clone()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #[cfg(not(target_os = "macos"))]
    use crate::test_tmp::TempDir;
    use super::*;
    use crate::layout::Rect;
    use crate::palette::rgb;
    #[cfg(not(target_os = "macos"))]
    use crate::scene::Quad;
    use crate::scene::{Span, rgba};

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn fade_scales_the_premultiplied_target() {
        // A faded frame is the same frame with every channel (alpha too) scaled: the see-through
        // window's fade, on the shared device (no new GPU instance).
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8Unorm, "Consolas", 16.0);
        r.set_fonts("Consolas", None, 16.0, 1.0, 1.0);
        let at = |r: &mut Renderer, fade: f32| {
            let frame = Frame { clear: [0.8, 0.4, 0.2, 1.0], fade, ..Default::default() };
            let px = r.draw_offscreen(&frame, 8, 8).unwrap();
            [px[0], px[1], px[2], px[3]]
        };
        assert_eq!(at(&mut r, 1.0), [204, 102, 51, 255], "no fade draws as before");
        let half = at(&mut r, 0.5);
        for (got, want) in half.iter().zip([102i32, 51, 26, 128]) {
            assert!((*got as i32 - want).abs() <= 1, "{half:?}");
        }
        assert_eq!(at(&mut r, 0.0), [0, 0, 0, 0]);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn fade_on_an_srgb_target_scales_the_stored_values() {
        // The app's alpha surface is sRGB. DirectComposition reads the stored (encoded) values as
        // premultiplied, so a fade must scale them as stored: encoded color times f beside alpha
        // times f. Scaling in linear space would leave the color above alpha and brighten the window.
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Consolas", 16.0);
        r.set_fonts("Consolas", None, 16.0, 1.0, 1.0);
        let at = |r: &mut Renderer, fade: f32| {
            let frame = Frame { clear: [0.8, 0.4, 0.2, 1.0], fade, ..Default::default() };
            let px = r.draw_offscreen(&frame, 8, 8).unwrap();
            [px[0], px[1], px[2], px[3]]
        };
        let full = at(&mut r, 1.0);
        // Without view formats (GL) the fade runs on the sRGB view and scales in linear space.
        let linear = !views_supported();
        let (decode, encode) = (|c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }, |c: f32| if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 });
        for f in [0.5f32, 0.25] {
            let faded = at(&mut r, f);
            for i in 0..3 {
                let c = full[i] as f32 / 255.0;
                let want = if linear { encode(decode(c) * f) * 255.0 } else { full[i] as f32 * f };
                assert!((faded[i] as f32 - want).abs() <= 1.5, "channel {i} at {f}: {faded:?} from {full:?}");
            }
            assert!((faded[3] as f32 - 255.0 * f).abs() <= 1.5, "alpha at {f}: {faded:?}");
        }
        assert_eq!(at(&mut r, 0.0), [0, 0, 0, 0]);
    }

    #[test]
    fn cell_metrics_keep_the_spacing_free_cell() {
        let close = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4;
        let m = fonts::Metrics { ascent: 12.4, descent: 3.2, leading: 0.0, advance_w: 9.6 };
        let (cell, base) = fonts::cell_size(m, false, 1.0, 1.0);
        assert!(close(cell, (9.6, 16.0)) && close(base, (9.6, 16.0)), "{cell:?} {base:?}");
        let (cell, base) = fonts::cell_size(m, false, 1.2, 1.25);
        assert!(close(cell, (11.52, 20.0)) && close(base, (9.6, 16.0)), "{cell:?} {base:?}");
    }

    #[test]
    fn cells_follow_font_metrics() {
        // R3: the cell height is the font's own (swash metrics, generous list), not round(px * 1.2).
        let mut r = font_renderer("Consolas", 16.0);
        r.set_fonts("Consolas", None, 16.0, 1.0, 1.0);
        let m = r.face_font_metrics("Consolas", 16.0).expect("Consolas is installed on the test machine");
        let (cell, base) = fonts::cell_size(m, fonts::generous("Consolas", "consolas"), 1.0, 1.0);
        assert_eq!(r.cell, cell);
        assert_eq!(r.base_cell(), base);
        // (A stand-in monospace face can land on 19.2 by chance.)
        if r.has_family("Consolas") {
            assert_ne!(r.cell.1, (16.0f32 * 1.2).round(), "still the old 1.2 line");
        }
        // The width is the unrounded advance of "W".
        assert!((r.cell.0 - m.advance_w).abs() < 1e-3);
        // Underline baseline is where the shaped line puts the glyphs.
        let mut b = Buffer::new(&mut r.font_system, Metrics::new(16.0, r.cell.1));
        b.set_size(None, None);
        let drawn = r.drawn_family("Consolas");
        b.set_text("W", &Attrs::new().family(Family::Name(&drawn)), Shaping::Advanced, None);
        b.shape_until_scroll(&mut r.font_system, false);
        let y = b.layout_runs().next().unwrap().line_y;
        assert!((r.face_underline(DEFAULT_FACE).baseline - y).abs() < 0.51, "{} vs {y}", r.face_underline(DEFAULT_FACE).baseline);
        // Cascadia Mono is not in the generous list: ascent plus descent.
        let c = r.face(&key("Cascadia Mono", 16.0, 1.0, 1.0));
        if let Some(m) = r.face_font_metrics("Cascadia Mono", 16.0) {
            assert_eq!(r.face_cell(c), fonts::cell_size(m, false, 1.0, 1.0).0);
        }
        // A new generous list re-measures every face in place.
        r.set_generous_list("");
        assert_eq!(r.face_cell(c), fonts::cell_size(r.face_font_metrics("Cascadia Mono", 16.0).unwrap(), true, 1.0, 1.0).0);
        r.set_generous_list("consolas");
    }

    #[cfg(not(target_os = "macos"))]
    fn device() -> (wgpu::Device, wgpu::Queue) {
        super::test_gpu::shared()
    }

    /// macOS has no wgpu device: the tests that only measure and shape take this stand-in.
    #[cfg(target_os = "macos")]
    fn device() -> ((), ()) {
        ((), ())
    }

    #[cfg(not(target_os = "macos"))]
    /// A chain as the app makes it: with no view formats on a device that has none (GL).
    fn test_chain(device: &wgpu::Device, format: wgpu::TextureFormat, compiled: Vec<crate::render_fx::Compiled>, keep_alpha: bool) -> Result<crate::render_fx_gpu::Chain, String> {
        let c = crate::render_fx_gpu::Chain::new(device, format, compiled, keep_alpha)?;
        Ok(if views_supported() { c } else { c.without_view_formats(device) })
    }

    /// A renderer for a test that measures and shapes but never draws: on the shared device as
    /// before where wgpu is, with no device on macOS (no wgpu there).
    pub(crate) fn font_renderer(family: &str, px: f32) -> Renderer {
        #[cfg(not(target_os = "macos"))]
        {
            let (device, queue) = device();
            test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, family, px)
        }
        #[cfg(target_os = "macos")]
        Renderer::cpu_only(family, px)
    }

    #[cfg(not(target_os = "macos"))]
    /// A renderer as the app makes it: told whether this device has view formats (GL has none).
    fn test_renderer(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat, family: &str, px: f32) -> Renderer {
        let mut r = Renderer::new(device, queue, format, family, px);
        r.set_view_formats(views_supported());
        r
    }

    /// Final review fix 1: no GPU test makes its own instance. The Vulkan loader (vulkan-1.dll
    /// 1.4.341) faults when instances are created and destroyed on several threads at once, so a
    /// test takes the process-wide device from `test_gpu::shared`, and only `adapters_are_recorded`
    /// (which must build its own two) makes instances, under `test_gpu::LOCK`.
    #[test]
    fn gpu_tests_share_one_instance() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let call = concat!("wgpu::Instance", "::new(");
        let mut files = Vec::new();
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        let mut bad = Vec::new();
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap();
            let is_render = f == std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("render.rs");
            // Production code may build instances; only what follows a test marker is checked.
            let test_part = match text.find(concat!("#[cfg(", "test)]")) {
                Some(at) => &text[at..],
                None => continue,
            };
            let n = test_part.matches(call).count();
            // render.rs: the shared helper (1), adapters_are_recorded (2) and each_api_honors_the_gpu_preference_and_draws (1), nothing else.
            let allowed = if is_render { 4 } else { 0 };
            if is_render && !test_part.contains("mod test_gpu") {
                bad.push("render.rs: the shared test_gpu module is gone".to_string());
            }
            if n > allowed {
                bad.push(format!("{}: {n} test instances, {allowed} allowed", f.display()));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
        let own = include_str!("render.rs");
        let rec = &own[own.find("fn adapters_are_recorded").unwrap()..];
        assert!(rec[..400].contains("test_gpu::LOCK"), "adapters_are_recorded must hold the GPU lock");
    }

    #[cfg(not(target_os = "macos"))]
    fn read(device: &wgpu::Device, queue: &wgpu::Queue, tex: &wgpu::Texture, w: u32, h: u32) -> Vec<u8> {
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (w * h * 4) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        queue.submit(Some(enc.finish()));
        buf.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        buf.slice(..).get_mapped_range().unwrap().to_vec()
    }

    #[cfg(not(target_os = "macos"))]
    /// Device loss, simulated with `Device::destroy`: the loss is reported to `gpu_pick::take_lost`, and the
    /// same renderer (its fonts and faces kept) draws again on a new device after `rebuild_gpu`.
    #[test]
    fn a_destroyed_device_is_reported_and_the_renderer_rebuilds() {
        // The shared adapter first: making it takes the lock.
        let (_instance, adapter, _shared, _queue) = super::test_gpu::shared_all();
        super::test_gpu::serial_on_gl(&adapter);
        let _gpu = super::test_gpu::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let make = || pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let frame = Frame {
            clear: rgba(rgb(0, 0, 255), 1.0),
            quads: vec![Quad { rect: Rect { x: 0.0, y: 0.0, w: 10.0, h: 5.0 }, color: rgba(rgb(255, 0, 0), 1.0) }],
            ..Default::default()
        };
        let (device, queue) = make();
        crate::gpu_pick::next_generation();
        crate::gpu_pick::watch(&device, crate::gpu_pick::current_generation());
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 16.0);
        let cell = r.cell;
        assert_eq!(&r.draw_offscreen(&frame, 64, 8).unwrap()[0..4], &[255, 0, 0, 255]);
        assert!(crate::gpu_pick::take_lost().is_none(), "no loss yet");
        device.destroy();
        let mut why = None;
        for _ in 0..100 {
            let _ = device.poll(wgpu::PollType::Poll);
            why = crate::gpu_pick::take_lost();
            if why.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let why = why.expect("the destroyed device is reported lost");
        assert!(why.contains("device lost"), "{why}");
        // Recovery: a new generation, a new device, the same renderer.
        crate::gpu_pick::next_generation();
        let (device2, queue2) = make();
        crate::gpu_pick::watch(&device2, crate::gpu_pick::current_generation());
        r.rebuild_gpu(&device2, &queue2, format);
        assert_eq!(r.cell, cell, "fonts and metrics are kept");
        let px = r.draw_offscreen(&frame, 64, 8).unwrap();
        assert_eq!(&px[0..4], &[255, 0, 0, 255], "draws again");
        assert!(crate::gpu_pick::take_lost().is_none(), "the replaced device's late reports are ignored");
        std::mem::forget((device, queue, device2, queue2));
    }

    #[cfg(not(target_os = "macos"))]
    /// Every API the build host offers, headless: the adapters each lists, the one a preference lands
    /// on (the choice logic's `honored` check against what wgpu really handed out), and the time of
    /// a 1200 x 800 offscreen frame with 40 rows of text on each (printed; compare with --nocapture).
    #[test]
    fn each_api_honors_the_gpu_preference_and_draws() {
        let _gpu = super::test_gpu::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut drew = 0;
        for (backends, label) in crate::gpu_pick::backend_order(crate::platform::IS_WINDOWS, None) {
            let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
            desc.backends = backends;
            let instance = wgpu::Instance::new(desc);
            let list: Vec<_> = pollster::block_on(instance.enumerate_adapters(backends)).iter().map(|a| crate::gpu_pick::Facts::of(&a.get_info())).collect();
            println!("API {label}: {}", crate::gpu_pick::describe(&list));
            for prefer_integrated in [true, false] {
                let pref = crate::gpu_pick::preference(prefer_integrated);
                let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: pref, ..Default::default() })) else {
                    println!("API {label}: no adapter for {pref:?}");
                    continue;
                };
                let got = crate::gpu_pick::Facts::of(&adapter.get_info());
                println!("API {label} prefer_integrated={prefer_integrated}: {}", crate::gpu_pick::why(pref, &list, &got));
                assert!(crate::gpu_pick::honored(&list, pref, &got), "{label} ignored {pref:?}: got {got:?} of {list:?}");
                let Ok((device, queue)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else { continue };
                // OpenGL cannot make the renderer's offscreen target (no view formats): it is the last resort only.
                if !adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::VIEW_FORMATS) {
                    println!("API {label}: no view formats, frame not drawn");
                    continue;
                }
                let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 16.0);
                let rows = (0..40)
                    .map(|i| TextRow {
                        x: 4.0,
                        y: i as f32 * 18.0,
                        spans: vec![Span { text: format!("row {i} the quick brown fox jumps over the lazy dog 0123456789"), color: rgb(220, 220, 220), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false }].into(),
                        clip: Rect { x: 0.0, y: i as f32 * 18.0, w: 1200.0, h: 18.0 },
                        scale: 1.0,
                        face: crate::render::DEFAULT_FACE,
                        gain: 1.0,
                    })
                    .collect();
                let frame = Frame { clear: rgba(rgb(10, 10, 10), 1.0), rows, ..Default::default() };
                let px = r.draw_offscreen(&frame, 1200, 800).unwrap();
                assert!(px.chunks(4).any(|p| p[0] > 150), "{label} drew no text");
                for _ in 0..5 {
                    r.draw_offscreen(&frame, 1200, 800).unwrap();
                }
                let n = 100;
                let t = std::time::Instant::now();
                for _ in 0..n {
                    r.draw_offscreen(&frame, 1200, 800).unwrap();
                }
                println!("FRAMETIME {label} on {} ({pref:?}): {:.2} ms per frame (1200x800, 40 rows, with readback)", got.name, t.elapsed().as_secs_f64() * 1000.0 / n as f64);
                drew += 1;
                std::mem::forget((device, queue));
            }
            // An instance is never dropped here: see `test_gpu`.
            std::mem::forget(instance);
        }
        assert!(drew > 0, "no API drew a frame");
    }

    #[cfg(not(target_os = "macos"))]
    /// Today's backend per adapter, and whether a default instance and a DX12 `DxgiFromVisual` one
    /// make devices in one process (13g renderer ruling). Headless: no event loop, so both
    /// instances are built without a display handle.
    #[test]
    fn adapters_are_recorded() {
        let _gpu = super::test_gpu::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let default = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::DX12;
        desc.backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
        let visual = wgpu::Instance::new(desc);
        let describe = |label: &str, instance: &wgpu::Instance| {
            let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
            if adapters.is_empty() {
                println!("ADAPTER {label}: no adapter");
            }
            for a in &adapters {
                let i = a.get_info();
                println!("ADAPTER {label}: backend={:?} name={} vendor={:#06x} device_type={:?}", i.backend, i.name, i.vendor, i.device_type);
            }
            adapters
        };
        let first = describe("default", &default);
        let second = describe("dx12-visual", &visual);
        let device_of = |label: &str, instance: &wgpu::Instance| {
            let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
            let made = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()));
            let i = adapter.get_info();
            println!("DEVICE {label}: picked {:?} {} -> {}", i.backend, i.name, if made.is_ok() { "created" } else { "failed" });
            made.ok()
        };
        let a = device_of("default", &default);
        let b = device_of("dx12-visual", &visual);
        if first.is_empty() || second.is_empty() {
            println!("COEXIST: skipped (an instance has no adapter)");
        } else {
            println!("COEXIST: both devices alive at once = {}", a.is_some() && b.is_some());
        }
        // The record must be in the rulings file.
        let rulings = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/superpowers/rulings/m13g-rulings.txt"))
            .unwrap_or_default();
        assert!(rulings.contains("Today's backend per adapter on the Windows test machine:"), "m13g-rulings.txt must record the backend");
    }

    fn key(family: &str, px: f32, h: f32, v: f32) -> FaceKey {
        FaceKey::new(family, None, px, h, v)
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn faces_follow_profiles() {
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 16.0);
        r.set_fonts("Cascadia Mono", None, 16.0, 1.0, 1.0);
        assert_eq!(r.face_cell(DEFAULT_FACE), r.cell, "the default face is what set_fonts made");
        assert_eq!(r.face(&key("Consolas", 16.0, 1.0, 1.0)), 1);
        assert_eq!(r.face(&key("Consolas", 16.0, 1.0, 1.0)), 1, "a key is measured once");
        assert_eq!(r.face(&key("Consolas", 20.0, 1.0, 1.0)), 2);
        assert!(r.face_cell(2).1 > r.face_cell(1).1, "{:?} {:?}", r.face_cell(2), r.face_cell(1));
        assert!(r.face_cell(2).0 > r.face_cell(1).0);
        // Two rows, one in each face: both draw, the larger one wider.
        let (w, h) = (256u32, 64u32);
        let tex = target(&device, w, h);
        let view = tex.create_view(&Default::default());
        let (c1, c2) = (r.face_cell(1), r.face_cell(2));
        let block = |x: f32, y: f32, face: u16| TextRow {
            x,
            y,
            spans: vec![Span { text: "\u{2588}".repeat(4), color: rgb(255, 255, 255), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false }].into(),
            clip: Rect { x: 0.0, y, w: w as f32, h: if face == 1 { c1.1 } else { c2.1 } },
            scale: 1.0,
            face,
            gain: 1.0,
        };
        let frame = Frame { clear: rgba(rgb(0, 0, 0), 1.0), rows: vec![block(0.0, 0.0, 1), block(0.0, c1.1 + 2.0, 2)], ..Default::default() };
        r.draw(&frame, &view, w, h).unwrap();
        let px = read(&device, &queue, &tex, w, h);
        let right = |y0: f32, y1: f32| {
            (0..w).rev().find(|&x| (y0 as u32..y1 as u32).any(|y| px[((y * w + x) * 4) as usize] > 128)).map(|x| x as f32 + 1.0)
        };
        let one = right(0.0, c1.1).expect("the face 1 row drew");
        let two = right(c1.1 + 2.0, c1.1 + 2.0 + c2.1).expect("the face 2 row drew");
        assert!((one - 4.0 * c1.0).abs() < c1.0 / 2.0, "face 1 ends at {one}, its cells at {}", 4.0 * c1.0);
        assert!((two - 4.0 * c2.0).abs() < c2.0 / 2.0, "face 2 ends at {two}, its cells at {}", 4.0 * c2.0);
        assert!(two > one + 2.0, "the larger face is wider: {one} {two}");
    }

    /// An HDR row on a half-float target reaches the CPU twin's brightness: `hdr::boost` of white
    /// at gain 3 and headroom 2 is 2.0, the same row without the HDR glyph bit stays 1.0, and a
    /// frame whose headroom is 1 stays 1.0 whatever the gain.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn hdr_row_reaches_the_boost_twin_on_a_float_target() {
        hdr_row_check(true);
    }

    /// The same with the row path off (`RedrawOnlyChangedRows` off): the text goes through the
    /// plain `TextArea` path, which carries the gain too.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn hdr_row_boosts_with_the_row_path_off() {
        hdr_row_check(false);
    }

    #[cfg(not(target_os = "macos"))]
    fn hdr_row_check(row_path: bool) {
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Rgba16Float;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 16.0);
        r.set_row_instances(row_path);
        let (cw, ch) = r.cell;
        let (w, h) = (256u32, 64u32);
        let block = |y: f32, hdr: bool| TextRow {
            x: 0.0,
            y,
            spans: vec![Span { hdr, ..masked("\u{2588}\u{2588}\u{2588}\u{2588}", false, 0) }].into(),
            clip: Rect { x: 0.0, y, w: w as f32, h: ch },
            scale: 1.0,
            face: DEFAULT_FACE,
            gain: 3.0,
        };
        let shoot_at = |r: &mut Renderer, headroom: f32| -> (f32, f32) {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            let frame = Frame { clear: [0.0, 0.0, 0.0, 1.0], rows: vec![block(0.0, true), block(ch + 2.0, false)], hdr: crate::hdr::FrameHdr { headroom, output_p3: false }, ..Default::default() };
            r.draw(&frame, &view, w, h).unwrap();
            // 8 bytes a texel; rows are padded to 256 bytes for the copy.
            let row_bytes = (w * 8).next_multiple_of(256);
            let buf = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (row_bytes * h) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes), rows_per_image: Some(h) } },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            queue.submit(Some(enc.finish()));
            buf.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let data = buf.slice(..).get_mapped_range().unwrap().to_vec();
            let red_at = |x: f32, y: f32| {
                let at = (y as u32 * row_bytes + x as u32 * 8) as usize;
                half_to_f32(u16::from_le_bytes([data[at], data[at + 1]]))
            };
            (red_at(1.5 * cw, ch / 2.0), red_at(1.5 * cw, ch + 2.0 + ch / 2.0))
        };
        let want = crate::hdr::boost([1.0; 3], 3.0, 2.0)[0];
        assert_eq!(want, 2.0);
        let (boosted, plain) = shoot_at(&mut r, 2.0);
        assert!((boosted - want).abs() < 0.02, "the HDR row is {boosted}, the twin says {want}");
        assert!((plain - 1.0).abs() < 0.02, "the row without the glyph bit is {plain}");
        let (sdr, _) = shoot_at(&mut r, 1.0);
        assert!((sdr - 1.0).abs() < 0.02, "no headroom, no boost: {sdr}");
    }

    #[cfg(not(target_os = "macos"))]
    /// A span of terminal text drawn by Special Font Config entry `font` (1 plus its index).
    fn tabled(text: &str, font: u16) -> Span {
        Span { font, ..masked(text, false, 0) }
    }

    #[cfg(not(target_os = "macos"))]
    fn table_key(family: &str, entries: Vec<crate::font_table::Entry>) -> FaceKey {
        let text = crate::font_table::Config::with_entries(entries).string();
        FaceKey { table: Some(std::sync::Arc::from(text.as_str())), ..key(family, 16.0, 1.0, 1.0) }
    }

    #[cfg(not(target_os = "macos"))]
    /// Task 9: a face with a table draws a cell its table names from the table's font, in the
    /// entry's size, while the face's own family draws the rest; a font that is not installed
    /// draws as the face does.
    #[test]
    fn a_face_table_picks_the_font_per_span() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        if !r.has_family("Consolas") || !r.has_family("Cascadia Mono") {
            println!("skip: Consolas or Cascadia Mono is not installed");
            return;
        }
        let entry = |font: &str, size: Option<f64>| crate::font_table::Entry { start: 0x3A9, count: 1, destination: None, font_name: font.into(), point_size: size };
        let plain = r.face(&key("Cascadia Mono", 16.0, 1.0, 1.0));
        let tabled_face = r.face(&table_key("Cascadia Mono", vec![entry("Consolas", None)]));
        let missing_face = r.face(&table_key("Cascadia Mono", vec![entry("No Such Font Anywhere", None)]));
        let big_face = r.face(&table_key("Cascadia Mono", vec![entry("Consolas", Some(40.0))]));
        assert!(plain != tabled_face && tabled_face != missing_face && tabled_face != big_face, "a table makes a face");
        assert_eq!(r.face_table(plain).map(|t| t.entries.len()), None);
        assert_eq!(r.face_table(tabled_face).map(|t| t.entries.len()), Some(1));
        let size = (128u32, 64u32);
        let mut shot = |face: u16, font: u16| shoot(&mut r, &device, &queue, face, vec![tabled("\u{3a9}", font)], size);
        let own = shot(plain, 0);
        assert!(own.chunks(4).any(|p| p[0] > 128), "the face draws the character");
        assert_eq!(shot(tabled_face, 0), own, "a span that names no entry draws in the face's family");
        let from_table = shot(tabled_face, 1);
        assert_ne!(from_table, own, "the cell the table names draws from Consolas");
        assert_eq!(shot(missing_face, 1), own, "a font that is not installed falls back to the face's");
        let lit = |px: &[u8]| px.chunks(4).filter(|p| p[0] > 64).count();
        assert!(lit(&shot(big_face, 1)) > lit(&from_table) * 3 / 2, "the entry's size is used");
        // An entry number past the table draws as the face does, never panics.
        assert_eq!(shot(tabled_face, 9), own);
    }

    /// 13n final 3: a face built from an overlapping table with an ASCII start carries the resolved
    /// table (disjoint, nothing below U+80), and one font per resolved entry.
    #[test]
    fn a_face_carries_the_resolved_table() {
        let mut r = font_renderer("Cascadia Mono", 16.0);
        let text = r#"{"entries":[{"start":57344,"count":16,"fontName":"A"},{"start":57352,"count":16,"fontName":"B"},{"start":32,"count":16,"fontName":"C"}],"version":2}"#;
        let face = r.face(&FaceKey { table: Some(std::sync::Arc::from(text)), ..key("Cascadia Mono", 16.0, 1.0, 1.0) });
        let table = r.face_table(face).expect("a table");
        let ranges: Vec<_> = table.entries.iter().map(|e| e.range()).collect();
        assert_eq!(ranges, vec![0xE000..0xE010, 0xE010..0xE018], "clipped, and the ASCII entry gone");
        assert_eq!(r.face_of(face).table_fonts.len(), 2);
    }

    /// A frame equal to the last may skip the draw only while no setting that changes how it
    /// draws has changed (`look_epoch`).
    #[test]
    fn a_look_setting_moves_the_look_epoch_and_a_repeat_does_not() {
        let mut r = font_renderer("Cascadia Mono", 16.0);
        let e = r.look_epoch();
        r.set_contextual_alternates(!r.calt);
        assert!(r.look_epoch() > e, "contextual alternates");
        let e = r.look_epoch();
        let same = r.calt;
        r.set_contextual_alternates(same);
        r.set_scale(r.scale);
        r.set_badge_bold(r.badge_bold);
        assert_eq!(r.look_epoch(), e, "repeating a setting changes nothing");
        r.set_bold_difference(r.bold_difference + 100);
        assert!(r.look_epoch() > e, "bold difference");
        let e = r.look_epoch();
        r.set_generous_list("X");
        assert!(r.look_epoch() > e, "generous list");
        let e = r.look_epoch();
        r.set_badge_bold(!r.badge_bold);
        assert!(r.look_epoch() > e, "badge bold");
        let e = r.look_epoch();
        r.set_toolbelt_size(r.toolbelt_pt + 1.0);
        assert!(r.look_epoch() > e, "toolbelt size");
        let e = r.look_epoch();
        r.set_scale(r.scale * 2.0);
        assert!(r.look_epoch() > e, "scale");
    }

    /// The installed families that have a Normal face and no weight that `bold_weight` accepts
    /// at the default difference, found from the font database (tests).
    fn family_without_bold(r: &Renderer) -> Option<String> {
        let db = r.font_system.db();
        let mut names: Vec<String> = db.faces().flat_map(|f| f.families.iter().map(|(n, _)| n.clone())).collect();
        names.sort();
        names.dedup();
        names.into_iter().find(|n| {
            let w: Vec<u16> = db.faces().filter(|f| f.style == glyphon::fontdb::Style::Normal && f.families.iter().any(|(m, _)| m == n)).map(|f| f.weight.0).collect();
            !w.is_empty() && w.iter().all(|w| *w < 600) && w.contains(&400) && db.faces().filter(|f| f.families.iter().any(|(m, _)| m == n)).all(|f| f.weight.0 < 600)
        })
    }

    /// 13w Task 8: the badge is bold only while `BadgeFontIsBold` says so.
    #[test]
    fn badge_weight_follows_the_key() {
        let mut r = font_renderer("Cascadia Mono", 16.0);
        r.set_badge_family("Arial");
        r.set_badge_bold(false);
        let regular = r.badge_width("bbb ddd", 40.0);
        r.set_badge_bold(true);
        let bold = r.badge_width("bbb ddd", 40.0);
        assert!(regular < bold, "regular {regular} is narrower than bold {bold}");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn bold_and_italic_switches_follow_iterm2() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        let (w, h) = (128u32, 40u32);
        let tex = target(&device, w, h);
        let view = tex.create_view(&Default::default());
        // The pixels of "W" drawn in `face` as a bold and italic span as asked.
        let shot = |r: &mut Renderer, face: u16, bold: bool, italic: bool, mask: u8| -> Vec<u8> {
            let span = Span { text: "W".into(), color: rgb(255, 255, 255), bold, italic, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: bold, ligatures: 0, mask, font: 0, hdr: false };
            let cell = r.face_cell(face);
            let row = TextRow { x: 4.0, y: 4.0, spans: vec![span].into(), clip: Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 }, scale: 1.0, face, gain: 1.0 };
            let frame = Frame { clear: rgba(rgb(0, 0, 0), 1.0), rows: vec![row], ..Default::default() };
            r.draw(&frame, &view, w, h).unwrap();
            let _ = cell;
            read(&device, &queue, &tex, w, h)
        };
        let on = r.face(&key("Cascadia Mono", 20.0, 1.0, 1.0));
        let mut k = key("Cascadia Mono", 20.0, 1.0, 1.0);
        (k.use_bold, k.use_italic) = (false, false);
        let off = r.face(&k);
        assert_ne!(on, off, "a face that ignores a switch is another face");
        let regular = shot(&mut r, on, false, false, 0);
        // Use Bold Font off: a bold span is the regular face; on: it is not.
        assert_eq!(shot(&mut r, off, true, false, 0), regular, "bold with Use Bold Font off draws regular");
        assert_ne!(shot(&mut r, on, true, false, 0), regular, "bold with Use Bold Font on draws the bold face");
        // Use Italic Font off: italics are upright.
        assert_eq!(shot(&mut r, off, false, true, 0), regular, "italic with Use Italic Font off draws upright");
        assert_ne!(shot(&mut r, on, false, true, 0), regular, "italic with Use Italic Font on slants");
        // A family without a heavy enough bold: double-struck, one column wider.
        let Some(family) = family_without_bold(&r) else {
            println!("skip: every installed family has a bold face");
            return;
        };
        let plain = r.face(&key(&family, 20.0, 1.0, 1.0));
        assert_eq!(r.face_bold(plain), None, "{family} has no bold weight");
        let cols = |px: &[u8]| -> (u32, u32) {
            let lit = |x: u32| (0..h).any(|y| px[((y * w + x) * 4) as usize] > 128);
            ((0..w).find(|x| lit(*x)).unwrap(), (0..w).rev().find(|x| lit(*x)).unwrap())
        };
        // Aliased text is double-struck one pixel right (the anti-aliased shift has its own test).
        let regular = shot(&mut r, plain, false, false, 1);
        let bold = shot(&mut r, plain, true, false, 1);
        let (l0, r0) = cols(&regular);
        let (l1, r1) = cols(&bold);
        assert!(r1 - l1 > r0 - l0 && l1 == l0, "{family}: regular {l0}..{r0}, bold {l1}..{r1}");
    }

    /// The glyph ids `text` shapes to in `family` with `features` (None: the attributes the
    /// renderer used before this task, no features at all). A ligature font may keep two glyphs
    /// per pair (Cascadia Code's calt swaps each for a joined half), so a ligature is told by
    /// the ids changing, not by the count.
    fn glyph_ids(fs: &mut FontSystem, family: &str, text: &str, features: Option<glyphon::cosmic_text::FontFeatures>) -> Vec<u16> {
        let mut b = Buffer::new(fs, Metrics::new(20.0, 24.0));
        b.set_size(None, None);
        b.set_wrap(Wrap::None);
        let mut attrs = Attrs::new().family(Family::Name(family));
        if let Some(f) = features {
            attrs = attrs.font_features(f);
        }
        b.set_rich_text([(text, attrs.clone())], &attrs, Shaping::Advanced, None);
        b.shape_until_scroll(fs, false);
        b.layout_runs().flat_map(|r| r.glyphs.iter().map(|g| g.glyph_id).collect::<Vec<_>>()).collect()
    }

    /// Step 1 of 13n Task 4 (the live check, headless): do "->" and "!=" form ligatures in an
    /// installed ligature font with today's attributes, and does `features(0)` switch them off?
    #[test]
    fn ligature_check_on_this_machine() {
        let mut fs = FontSystem::new();
        let installed = |fs: &FontSystem, n: &str| fs.db().faces().any(|f| f.families.iter().any(|(m, _)| m.eq_ignore_ascii_case(n)));
        let Some(family) = ["Cascadia Code", "Fira Code", "JetBrains Mono"].into_iter().find(|n| installed(&fs, n)) else {
            println!("LIGATURES TODAY: no ligature font installed");
            return;
        };
        let mut shape = |f: Option<glyphon::cosmic_text::FontFeatures>| -> Vec<Vec<u16>> { ["->", "!=", "a->b"].iter().map(|t| glyph_ids(&mut fs, family, t, f.clone())).collect() };
        let today = shape(None);
        let off = shape(Some(fonts::features(0)));
        let (l1, l2) = (shape(Some(fonts::features(1))), shape(Some(fonts::features(2))));
        // Each character alone: what "no ligature" means.
        let alone: Vec<Vec<u16>> = ["->", "!=", "a->b"].iter().map(|t| t.chars().flat_map(|c| glyph_ids(&mut fs, family, &c.to_string(), Some(fonts::features(0)))).collect()).collect();
        let report = |label: &str, v: &[Vec<u16>]| {
            println!("{label}: {family} -> glyphs={} != glyphs={} a->b glyphs={} ids {:?} ligated={}", v[0].len(), v[1].len(), v[2].len(), v, v != alone.as_slice());
        };
        report("LIGATURES TODAY", &today);
        report("LIGATURES level 1", &l1);
        report("LIGATURES level 2", &l2);
        report("LIGATURES level 0", &off);
        assert_eq!(off, alone, "features(0) must shape each character as it does alone in {family}");
        assert!(off.iter().take(2).all(|v| v.len() == 2), "each pair is two glyphs with features(0) in {family}");
    }

    /// The font menu on a real font: Cascadia Code lists stylistic sets, a chosen set changes the
    /// glyphs, and turning Contextual Alternates off changes how its ligatures form.
    #[test]
    fn font_menu_choices_shape_a_real_font() {
        let mut fs = FontSystem::new();
        let id = fs.db().faces().find(|f| f.style == glyphon::fontdb::Style::Normal && f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case("Cascadia Code"))).map(|f| f.id);
        let Some(id) = id else {
            println!("skip: Cascadia Code is not installed");
            return;
        };
        let sets = fs.db().with_face_data(id, fonts::stylistic_sets).unwrap_or_default();
        println!("STYLISTIC SETS: {sets:?}");
        assert!(!sets.is_empty(), "Cascadia Code has stylistic sets");
        let text = "abcdefghijklmnopqrstuvwxyz0123456789@&$%*{}<>|\\~`^";
        let plain = glyph_ids(&mut fs, "Cascadia Code", text, Some(fonts::features_with(2, &Default::default())));
        let changes = sets.iter().any(|(sel, _)| {
            let chosen = crate::profile::FontFeatures { stylistic: vec![*sel], calt_off: false };
            glyph_ids(&mut fs, "Cascadia Code", text, Some(fonts::features_with(2, &chosen))) != plain
        });
        assert!(changes, "a stylistic set the font lists must change some glyph");
        let ligated = glyph_ids(&mut fs, "Cascadia Code", "<=>->!=", Some(fonts::features_with(2, &Default::default())));
        let off = glyph_ids(&mut fs, "Cascadia Code", "<=>->!=", Some(fonts::features_with(2, &crate::profile::FontFeatures { stylistic: Vec::new(), calt_off: true })));
        assert_ne!(ligated, off, "Contextual Alternates off changes the ligatures");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn ligature_levels_draw_per_span() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        if !["Cascadia Code"].iter().all(|n| r.has_family(n)) {
            println!("skip: Cascadia Code is not installed");
            return;
        }
        let (w, h) = (256u32, 40u32);
        let tex = target(&device, w, h);
        let view = tex.create_view(&Default::default());
        let face = r.face(&key("Cascadia Code", 20.0, 1.0, 1.0));
        let cw = r.face_cell(face).0;
        let sp = |text: &str, ligatures: u8| Span { text: text.into(), color: rgb(255, 255, 255), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures, mask: 0, font: 0, hdr: false };
        let clip = Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
        let mut shot = |rows: Vec<TextRow>| -> Vec<u8> {
            let frame = Frame { clear: rgba(rgb(0, 0, 0), 1.0), rows, ..Default::default() };
            r.draw(&frame, &view, w, h).unwrap();
            read(&device, &queue, &tex, w, h)
        };
        let row = |x: f32, spans: Vec<Span>| TextRow { x, y: 4.0, spans: spans.into(), clip, scale: 1.0, face, gain: 1.0 };
        let flat = shot(vec![row(4.0, vec![sp("a->b", 0)])]);
        let joined = shot(vec![row(4.0, vec![sp("a->b", 2)])]);
        assert_ne!(flat, joined, "level 2 joins the arrow in Cascadia Code, level 0 does not");
        // A mixed row draws as its runs side by side, each at its cell: the arrow joins even
        // though the letters around it are at level 0.
        let mixed = shot(vec![row(4.0, vec![sp("a", 0), sp("->", 2), sp("b", 0)])]);
        let apart = shot(vec![row(4.0, vec![sp("a", 0)]), row(4.0 + cw, vec![sp("->", 2)]), row(4.0 + 3.0 * cw, vec![sp("b", 0)])]);
        assert_eq!(mixed, apart, "the runs of a mixed row draw where their cells are");
        assert_ne!(mixed, flat, "the arrow in the mixed row is joined");
    }

    #[test]
    fn faces_keep_their_ids_across_a_scale_change() {
        let mut r = font_renderer("Cascadia Mono", 16.0);
        let a = r.face(&key("Consolas", 16.0, 1.0, 1.0));
        let b = r.face(&key("Cascadia Mono", 18.0, 1.0, 1.25));
        let (before, count) = (r.face_cell(a), r.face_count());
        r.set_scale(2.0);
        let after = r.face_cell(a);
        assert!(after.0 > before.0 * 1.8 && after.1 > before.1 * 1.8, "{before:?} {after:?}");
        assert_eq!(r.face_count(), count, "no face is dropped or added");
        // The keys the app builds at the new scale find the same ids.
        assert_eq!(r.face(&key("Consolas", 32.0, 1.0, 1.0)), a);
        assert_eq!(r.face(&key("Cascadia Mono", 36.0, 1.0, 1.25)), b);
        assert_eq!(r.face_count(), count);
    }

    #[test]
    fn faces_carry_their_own_cell_metrics() {
        // `underline_metrics_follow_the_pane_face` and the base of `cursor_geometry_uses_the_pane_base_cell`:
        // a face reports its own spacing-free cell and underline numbers, not the default face's.
        let mut r = font_renderer("Cascadia Mono", 16.0);
        r.set_fonts("Cascadia Mono", None, 16.0, 1.0, 1.0);
        let big = r.face(&key("Cascadia Mono", 32.0, 1.0, 1.0));
        let spaced = r.face(&key("Cascadia Mono", 32.0, 1.25, 1.5));
        assert_eq!(r.face_base(DEFAULT_FACE), r.base_cell());
        assert_eq!(r.face_underline(DEFAULT_FACE), r.ul_metrics.unwrap());
        // The same font at twice the size: twice the cell, twice the underline offset and x-height.
        let (d, f) = (r.face_underline(DEFAULT_FACE), r.face_underline(big));
        // (A face with no x-height number gives 0 at every size.)
        assert!(f.underline_offset > d.underline_offset * 1.5 && f.x_height >= d.x_height * 1.5, "{d:?} {f:?}");
        assert!(r.face_base(big).0 > r.face_base(DEFAULT_FACE).0 * 1.8);
        // Spacing multiplies the cell and never the base cell.
        assert_eq!(r.face_base(spaced), r.face_base(big));
        let (cell, base) = (r.face_cell(spaced), r.face_base(spaced));
        assert!((cell.0 - base.0 * 1.25).abs() < 1e-3, "{cell:?} {base:?}");
        let m = r.face_font_metrics("Cascadia Mono", 32.0).unwrap();
        assert_eq!(cell.1, fonts::cell_size(m, false, 1.25, 1.5).0.1);
        // An id that is not a face reads the default face.
        assert_eq!(r.face_cell(999), r.cell);
    }

    #[test]
    fn face_lookup_does_not_scan_fonts_per_call() {
        let (ps, family) = postscript_pair();
        let r = font_renderer(&family, 16.0);
        let before = r.resolve_scans();
        for _ in 0..1000 {
            assert_eq!(r.resolve_family(&ps), family);
            assert!(r.has_family(&family));
        }
        // The renderer already looked up the family when it measured the face.
        assert_eq!(r.resolve_scans() - before, 1, "one scan for each name, then memoized");
    }

    /// An installed face whose PostScript name is not its family name ("DejaVuSansMono" for
    /// "DejaVu Sans Mono", "AndaleMono" for "Andale Mono"): (PostScript name, family). The tests
    /// that resolve PostScript names use it, so they hold on any machine, not only one with
    /// Cascadia Mono installed.
    fn postscript_pair() -> (String, String) {
        let mut db = glyphon::fontdb::Database::new();
        db.load_system_fonts();
        let squash = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
        let mut pairs: Vec<(bool, String, String)> = db
            .faces()
            .filter_map(|f| {
                let (family, _) = f.families.first()?;
                let ps = &f.post_script_name;
                let guess = crate::import::family_from_postscript(ps);
                (family.contains(' ') && !ps.contains(' ') && squash(&guess) == squash(family)
                    // The name must not also be some face's family, or it resolves as itself.
                    && !db.faces().any(|g| g.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(ps))))
                .then(|| (!f.monospaced, ps.clone(), family.clone()))
            })
            .collect();
        pairs.sort();
        let (_, ps, family) = pairs.into_iter().next().expect("an installed font whose PostScript name differs from its family name");
        (ps, family)
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn renders_a_range_offscreen() {
        let (device, queue) = device();
        // The window's usual format: BGRA comes back as RGBA.
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 16.0);
        let frame = Frame {
            clear: rgba(rgb(0, 0, 255), 1.0),
            quads: vec![Quad { rect: Rect { x: 0.0, y: 0.0, w: 10.0, h: 5.0 }, color: rgba(rgb(255, 0, 0), 1.0) }],
            ..Default::default()
        };
        // 300 wide: rows are not a multiple of 256 bytes, so padding must be removed.
        let px = r.draw_offscreen(&frame, 300, 20).unwrap();
        assert_eq!(px.len(), 300 * 20 * 4);
        assert_eq!(&px[0..4], &[255, 0, 0, 255], "a red quad at the top left, in RGBA order");
        let at = |x: usize, y: usize| &px[(y * 300 + x) * 4..(y * 300 + x) * 4 + 4];
        assert_eq!(at(299, 19), &[0, 0, 255, 255], "the clear color elsewhere");
        assert_eq!(at(20, 2), &[0, 0, 255, 255]);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn text_advance_matches_the_cell_width() {
        // The cursor and backgrounds use `cell`. If glyphs advance by a different width,
        // text drifts away from them along the row.
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 16.0);
        let (w, h) = (512u32, 32u32);
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let n = 40;
        let frame = Frame {
            clear: rgba(rgb(0, 0, 0), 1.0),
            fade: 1.0,
            quads: vec![],
            images_below: vec![],
            images: vec![],
            rows: vec![TextRow {
                x: 0.0,
                y: 0.0,
                spans: vec![Span { text: "\u{2588}".repeat(n), color: rgb(255, 255, 255), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false }].into(),
                clip: Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 },
                scale: 1.0,
                face: crate::render::DEFAULT_FACE,
                gain: 1.0,
            }],
            glyphs: vec![],
            images_over: vec![],
            overlay: vec![],
            underlines: vec![],
            strikes: vec![],
            gap_underlines: false,
            popups: vec![],
            scrollbars: vec![],
            backgrounds: vec![],
            face_heights: vec![],
            fx: None,
            hdr: Default::default(),
            pending: Default::default(),
            layouts_out: None,
        };
        r.draw(&frame, &view, w, h).unwrap();
        let px = read(&device, &queue, &tex, w, h);
        let lit = |x: u32| (0..h).any(|y| px[((y * w + x) * 4) as usize] > 128);
        let right = (0..w).rev().find(|&x| lit(x)).unwrap() as f32 + 1.0;
        let want = n as f32 * r.cell.0;
        assert!((right - want).abs() < r.cell.0 / 2.0, "text ends at {right} px, cells end at {want} px (cell {:?})", r.cell);
    }

    #[cfg(not(target_os = "macos"))]
    /// The x of every glyph a row shaped, from the layout the renderer drew.
    fn laid_out_xs(r: &mut Renderer, device: &wgpu::Device, queue: &wgpu::Queue, text: &str) -> Vec<f32> {
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: 600, height: 32, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let frame = Frame {
            clear: rgba(rgb(0, 0, 0), 1.0),
            fade: 1.0,
            quads: vec![],
            images_below: vec![],
            images: vec![],
            rows: vec![TextRow {
                x: 0.0,
                y: 0.0,
                spans: vec![Span { text: text.into(), color: rgb(255, 255, 255), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false }].into(),
                clip: Rect { x: 0.0, y: 0.0, w: 600.0, h: 32.0 },
                scale: 1.0,
                face: crate::render::DEFAULT_FACE,
                gain: 1.0,
            }],
            glyphs: vec![],
            images_over: vec![],
            overlay: vec![],
            underlines: vec![],
            strikes: vec![],
            gap_underlines: false,
            popups: vec![],
            scrollbars: vec![],
            backgrounds: vec![],
            face_heights: vec![],
            fx: None,
            hdr: Default::default(),
            pending: Default::default(),
            layouts_out: None,
        };
        r.draw(&frame, &view, 600, 32).unwrap();
        let _ = queue;
        r.buffers[0].0.layout_runs().flat_map(|run| run.glyphs.iter().map(|g| g.x).collect::<Vec<_>>()).collect()
    }

    /// The x of every glyph a frame's rows drew, from the layout the renderer shaped (each
    /// buffer is drawn at its row's x).
    fn drawn_xs(r: &mut Renderer, frame: &Frame, w: u32, h: u32) -> Vec<f32> {
        // macOS: the CPU half shapes the rows the same way; the Metal tests draw them.
        #[cfg(target_os = "macos")]
        {
            let (list, up) = r.prepare(frame, w, h).unwrap();
            r.recycle(list, up);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let format = wgpu::TextureFormat::Rgba8UnormSrgb;
            let tex = r.gpu().0.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            r.draw(frame, &view, w, h).unwrap();
        }
        let mut xs: Vec<f32> = r.buffers.iter().zip(&frame.rows).flat_map(|((b, ..), row)| b.layout_runs().flat_map(|run| run.glyphs.iter().map(|g| row.x + g.x).collect::<Vec<_>>()).collect::<Vec<_>>()).collect();
        xs.sort_by(f32::total_cmp);
        xs
    }

    /// Item (b): with a proportional face (narrow "i", wide "W") every glyph a pane draws sits on
    /// its column, and the cursor, at column * cell width, sits on the glyph of its column.
    #[test]
    fn a_proportional_face_still_follows_the_cell_grid() {
        // Any installed proportional face (DejaVu Sans when it is there): a box with none fails
        // here instead of passing without checking anything.
        let probe = font_renderer("DejaVu Sans", 16.0);
        let face = if probe.has_family("DejaVu Sans") {
            "DejaVu Sans".to_string()
        } else {
            let mut names: Vec<String> = probe.font_system.db().faces().filter(|f| !f.monospaced).filter_map(|f| f.families.first().map(|(n, _)| n.clone())).collect();
            names.sort();
            names.into_iter().next().expect("this test needs one proportional font installed")
        };
        let mut r = font_renderer(&face, 16.0);
        assert!(!r.face_monospace(DEFAULT_FACE), "{face} is proportional");
        // The cursor goes back onto the first "m" (column 13).
        let mut screen = crate::screen::Screen::new(40, 2);
        screen.feed(b"iiilllWWWiii mmm\x1b[3D");
        let cell = r.cell;
        let rect = Rect { x: 0.0, y: 0.0, w: 40.0 * cell.0, h: 2.0 * cell.1 };
        let prefs = crate::scene::DrawPrefs { monospace: r.face_monospace(DEFAULT_FACE), ..Default::default() };
        let mut frame = Frame::default();
        crate::scene::pane_with(&mut frame, &screen, rect, cell, true, &crate::cursor_look::CursorLook::shown(true), &prefs, None, DEFAULT_FACE, None);
        let xs = drawn_xs(&mut r, &frame, rect.w.ceil() as u32, rect.h.ceil() as u32);
        let cols: Vec<usize> = "iiilllWWWiii mmm".char_indices().filter(|(_, c)| *c != ' ').map(|(i, _)| i).collect();
        assert_eq!(xs.len(), cols.len(), "{xs:?}");
        for (x, col) in xs.iter().zip(&cols) {
            assert!((x - *col as f32 * cell.0).abs() < 0.01, "glyph of column {col} at x {x}, column x {} (cell {cell:?})", *col as f32 * cell.0);
        }
        let cursor = frame.quads.iter().find(|q| q.color == rgba(screen.palette.cursor, 1.0)).expect("the cursor box").rect;
        assert!((cursor.x - xs[cols.iter().position(|c| *c == 13).unwrap()]).abs() < 0.01, "cursor at {}, glyph at {:?}", cursor.x, xs);
    }

    /// Interface text (tab titles, the status bar, tooltips) keeps its own proportional advances:
    /// a prose row draws to the width `prose_width` measured for its slot, not to whole cells.
    #[test]
    fn interface_text_draws_at_its_measured_width() {
        let mut r = font_renderer("DejaVu Sans Mono", 16.0);
        for (text, bold) in [("Allow? New Tab", false), ("iiil WWW mmm", true)] {
            let span = Span { text: text.into(), color: rgb(255, 255, 255), bold, italic: false, alt_font: false, icon: false, prose: true, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
            let row = TextRow { x: 0.0, y: 0.0, spans: vec![span].into(), clip: Rect { x: 0.0, y: 0.0, w: 600.0, h: 32.0 }, scale: 1.0, face: DEFAULT_FACE, gain: 1.0 };
            let frame = Frame { rows: vec![row], ..Frame::default() };
            drawn_xs(&mut r, &frame, 600, 32);
            let end = r.buffers[0].0.layout_runs().flat_map(|run| run.glyphs.iter().map(|g| g.x + g.w).collect::<Vec<_>>()).fold(0.0, f32::max);
            let want = r.prose_width(text, bold, 1.0);
            // cosmic-text rounds each advance of a row with a monospace width to a multiple of
            // the cell's em width (cell / px, about 0.6 px), so each glyph may move by half that.
            // Snapping to whole cells (the old vendored patch) was off by about 20 px.
            let slack = text.chars().count() as f32 * r.cell.0 / 16.0 / 2.0 + 0.01;
            assert!((end - want).abs() <= slack, "{text:?} draws to {end} px, measured {want} px (slack {slack})");
        }
    }

    const WIDE_BOLD_TEST: &str = "Termurion Wide Bold Test";
    const LIGATURE_TEST: &str = "Termurion Ligature Test";
    const RTL_TEST: &str = "Termurion RTL Test";

    /// A renderer with the test fonts of tests/fixtures/fonts loaded.
    #[cfg(not(target_os = "macos"))]
    fn fixture_renderer(device: &wgpu::Device, queue: &wgpu::Queue) -> Renderer {
        with_fixture_fonts(test_renderer(device, queue, wgpu::TextureFormat::Rgba8UnormSrgb, WIDE_BOLD_TEST, 16.0))
    }

    #[cfg(target_os = "macos")]
    fn fixture_renderer(_: &(), _: &()) -> Renderer {
        with_fixture_fonts(Renderer::cpu_only(WIDE_BOLD_TEST, 16.0))
    }

    fn with_fixture_fonts(mut r: Renderer) -> Renderer {
        for data in [
            &include_bytes!("../tests/fixtures/fonts/TermurionWideBoldTest-Regular.ttf")[..],
            &include_bytes!("../tests/fixtures/fonts/TermurionWideBoldTest-Bold.ttf")[..],
            &include_bytes!("../tests/fixtures/fonts/TermurionLigatureTest-Regular.ttf")[..],
            &include_bytes!("../tests/fixtures/fonts/TermurionRtlTest-Regular.ttf")[..],
        ] {
            r.font_system.db_mut().load_font_data(data.to_vec());
        }
        r.set_fonts(WIDE_BOLD_TEST, None, 16.0, 1.0, 1.0);
        r
    }

    /// The x, advance and first byte of every glyph of row `slot` the last frame shaped.
    fn slot_glyphs(r: &Renderer, slot: usize) -> Vec<(f32, f32, usize)> {
        r.buffers[slot].0.layout_runs().flat_map(|run| run.glyphs.iter().map(|g| (g.x, g.w, g.start)).collect::<Vec<_>>()).collect()
    }

    /// Review 1 and 4: text that is not a ligature or ASCII keeps the advance its font gives. A
    /// lone non-ASCII cell (scene draws each as its own piece at its cell) is shaped once, not
    /// twice for a trailing advance nothing reads, and interface text in the terminal font ("é"
    /// is 1.5 cells wide in the test font) is not stretched or squeezed to whole cells.
    #[test]
    fn non_ascii_text_keeps_its_own_advance_and_is_shaped_once() {
        let (device, queue) = device();
        let mut r = fixture_renderer(&device, &queue);
        r.set_fonts(LIGATURE_TEST, None, quantize_px(13.0 * 8.0 / 3.0), 1.0, 1.0);
        let lone = Span { alt_font: true, ..terminal_span("\u{e9}", false, false) };
        let before = r.shapes;
        row_glyphs(&mut r, vec![lone]);
        assert_eq!(r.shapes - before, 1, "a lone non-ASCII cell is shaped once");
        let glyphs = { row_glyphs(&mut r, vec![terminal_span("a\u{e9}b", false, false)]); slot_glyphs(&r, 0) };
        let cell = r.cell.0;
        assert_eq!(glyphs.len(), 3);
        assert!((glyphs[1].0 - cell).abs() < 0.05, "{glyphs:?}");
        assert!((glyphs[1].1 - 1.5 * cell).abs() < 0.05, "\u{e9} keeps its 1.5 cells: {glyphs:?} (cell {cell})");
        assert!((glyphs[2].0 - 2.5 * cell).abs() < 0.05, "{glyphs:?}");
    }

    /// Review 3: a joined (cursive) run keeps its letters touching: no tracking is added between
    /// them, at any spacing (iTerm2 draws a joined Arabic run as one piece at its own advances).
    #[test]
    fn a_joined_run_keeps_its_own_advances() {
        let (device, queue) = device();
        let mut r = fixture_renderer(&device, &queue);
        let text = "\u{633}\u{644}\u{627}\u{645}";
        for h in [1.0f32, 1.25] {
            r.set_fonts(LIGATURE_TEST, Some(RTL_TEST), 16.0, h, 1.0);
            row_glyphs(&mut r, vec![Span { alt_font: true, ..terminal_span(text, false, false) }]);
            let drawn: f32 = slot_glyphs(&r, 0).iter().map(|g| g.1).sum();
            let natural = {
                let mut b = Buffer::new(&mut r.font_system, Metrics::new(16.0, 19.0));
                b.set_size(None, None);
                b.set_text(text, &Attrs::new().family(Family::Name(RTL_TEST)), Shaping::Advanced, None);
                b.shape_until_scroll(&mut r.font_system, false);
                b.layout_runs().next().unwrap().line_w
            };
            assert!((drawn - natural).abs() < 0.05, "h {h}: the run is {drawn} px, its letters {natural} px");
        }
    }

    /// Review 9: a right-to-left piece (a Hebrew letter, a joined Arabic run) starts at its cell,
    /// the row's x: cosmic-text lays an RTL line out from the right edge unless told otherwise.
    #[test]
    fn a_right_to_left_piece_starts_at_its_cell() {
        let (device, queue) = device();
        let mut r = fixture_renderer(&device, &queue);
        r.set_fonts(LIGATURE_TEST, Some(RTL_TEST), 16.0, 1.0, 1.0);
        for text in ["\u{5e9}", "\u{633}\u{644}\u{627}\u{645}"] {
            row_glyphs(&mut r, vec![Span { alt_font: true, ..terminal_span(text, false, false) }]);
            let left = slot_glyphs(&r, 0).iter().map(|g| g.0).fold(f32::MAX, f32::min);
            assert!(left.abs() < 0.5, "{text:?} starts at x {left}, its cell at 0");
        }
    }

    /// Review 7: the measured advances follow a font change.
    #[test]
    fn the_advance_cache_is_cleared_when_fonts_change() {
        let (device, queue) = device();
        let mut r = fixture_renderer(&device, &queue);
        row_glyphs(&mut r, vec![terminal_span("WWW", false, false)]);
        assert!(!r.advances.is_empty());
        r.set_fonts(LIGATURE_TEST, None, 17.0, 1.0, 1.0);
        assert!(r.advances.is_empty(), "a font change clears the measured advances");
    }

    /// One frame row per slot, `y` rows down, in face `face`.
    fn slot_row(y: usize, spans: Vec<Span>, face: u16) -> TextRow {
        TextRow { x: 0.0, y: y as f32 * 24.0, spans: spans.into(), clip: Rect { x: 0.0, y: y as f32 * 24.0, w: 800.0, h: 24.0 }, scale: 1.0, face, gain: 1.0 }
    }

    #[cfg(not(target_os = "macos"))]
    /// Every layout glyph of every slot the last frame shaped, as text (glyph id, font, x, y,
    /// width, offsets, level, bytes, size, flags and color).
    fn every_layout_glyph(r: &Renderer) -> Vec<String> {
        r.buffers.iter().map(|(b, ..)| b.layout_runs().flat_map(|run| run.glyphs.iter().map(|g| format!("{g:?}")).collect::<Vec<_>>()).collect::<Vec<_>>().join("\n")).collect()
    }

    /// A flood line as the bench prints it: the number, "flood" in a color, then prose.
    fn flood_line(n: usize, words: &str) -> Vec<Span> {
        let colors = [rgb(205, 0, 0), rgb(0, 205, 0), rgb(205, 205, 0), rgb(0, 0, 238), rgb(205, 0, 205), rgb(0, 205, 205)];
        vec![terminal_span(&format!("{n:07} "), false, false), Span { color: colors[n % 6], ..terminal_span("flood", false, false) }, terminal_span(&format!(" {words}"), false, false)]
    }

    #[cfg(not(target_os = "macos"))]
    /// Task 8f, the render quality gate: with the shape cache off, on and cold, and on and warm,
    /// every row draws the same layout glyphs and the same pixels.
    #[test]
    fn the_shape_cache_draws_the_same_glyphs_and_pixels() {
        let (device, queue) = device();
        let mut r = fixture_renderer(&device, &queue);
        let ligature_font = ["Fira Code", "Cascadia Code", "JetBrains Mono"].into_iter().find(|f| r.has_family(f));
        if ligature_font.is_none() {
            println!("skip: no ligature font installed");
        }
        // AAT (morx) fonts, the macOS defaults the cache was made for.
        let aat_fonts: Vec<&str> = ["Menlo", "SF Mono"].into_iter().filter(|f| r.has_family(f)).collect();
        for f in ["Menlo", "SF Mono"] {
            if !aat_fonts.contains(&f) {
                println!("skip: {f} is not installed");
            }
        }
        for spacing in [1.0f32, 1.25] {
            r.set_fonts(LIGATURE_TEST, Some(RTL_TEST), 16.0, spacing, 1.0);
            let wide = r.face(&FaceKey::new(WIDE_BOLD_TEST, None, 16.0, spacing, 1.0));
            let mut rows: Vec<(Vec<Span>, u16)> = vec![
                (flood_line(1234, "the renderer keeps each row it built and draws"), DEFAULT_FACE),
                (vec![terminal_span("the the the", false, false)], DEFAULT_FACE),
            ];
            for level in [0, 1, 2] {
                rows.push((vec![Span { ligatures: level, ..terminal_span("a->b != c <=> d |> e", false, false) }], DEFAULT_FACE));
            }
            if let Some(f) = ligature_font {
                let face = r.face(&FaceKey::new(f, None, 16.0, spacing, 1.0));
                for level in [0, 2] {
                    rows.push((vec![Span { ligatures: level, ..terminal_span("a->b != c <=> d |> e", false, false) }], face));
                }
            }
            for f in &aat_fonts {
                let face = r.face(&FaceKey::new(f, None, 16.0, spacing, 1.0));
                for level in [0, 2] {
                    rows.push((vec![Span { ligatures: level, ..terminal_span("flood the renderer fi -> != 0001234", false, false) }], face));
                }
                rows.push((vec![terminal_span("bold text", true, false), terminal_span(" italic text", false, true)], face));
            }
            for (bold, italic) in [(true, false), (false, true), (true, true)] {
                rows.push((vec![terminal_span("Wide Bold text", bold, italic)], wide));
            }
            for text in [
                "\u{1f600} \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} \u{1f1fa}\u{1f1f8} \u{2764}\u{fe0f}",
                "\u{4e00}\u{4e8c}\u{4e09} \u{65e5}\u{672c}",
                "e\u{301} a\u{308}\u{323} n\u{303}",
            ] {
                rows.push((vec![Span { alt_font: true, ..terminal_span(text, false, false) }], DEFAULT_FACE));
            }
            for text in ["\u{5e9}\u{5dc}\u{5d5}\u{5dd} (12) \u{5e9}\u{5dc}\u{5d5}\u{5dd}", "\u{633}\u{644}\u{627}\u{645} \u{633}\u{644}\u{627}\u{645}"] {
                rows.push((vec![Span { alt_font: true, ..terminal_span(text, false, false) }], DEFAULT_FACE));
            }
            rows.push((vec![terminal_span("abc ", false, false), Span { alt_font: true, ..terminal_span("\u{5e9}\u{5dc}", false, false) }, terminal_span(" (1) def", false, false)], DEFAULT_FACE));
            // One "<>" word in each direction with the same attributes: a cache that ignored the
            // direction would draw the second one unmirrored.
            for text in ["\u{e9} <> b", "\u{5e9}\u{5dc}\u{5d5}\u{5dd} <> \u{5e9}\u{5dc}\u{5d5}\u{5dd}"] {
                rows.push((vec![Span { alt_font: true, ..terminal_span(text, false, false) }], DEFAULT_FACE));
            }
            rows.push((vec![Span { prose: true, ..terminal_span("the renderer keeps", false, false) }], DEFAULT_FACE));
            rows.push((vec![terminal_span("word ", false, false), Span { color: rgb(0, 205, 0), ..terminal_span("word", false, false) }], DEFAULT_FACE));
            rows.push((vec![terminal_span(&"x".repeat(300), false, false)], DEFAULT_FACE));
            let frame = gate_frame(rows);
            r.set_shape_cache(false);
            let off = gate_shot(&mut r, &frame);
            assert_eq!(r.shape_cache_stats(), (0, 0, 0), "spacing {spacing}: the off draw stores nothing");
            r.set_shape_cache(true);
            let cold = gate_shot(&mut r, &frame);
            let (_, hits, misses) = r.shape_cache_stats();
            let warm = gate_shot(&mut r, &frame);
            let (_, warm_hits, warm_misses) = r.shape_cache_stats();
            assert!(warm_hits > hits, "spacing {spacing}: the warm draw reuses words");
            assert_eq!(warm_misses - misses, 1, "spacing {spacing}: only the run too long to keep misses warm");
            assert_same_draws(&format!("spacing {spacing}"), &off, &[("cold", &cold), ("warm", &warm)]);
        }
        // Words cached in one face are found again in faces of another spacing and size, two of
        // them in one frame, with nothing cleared between the draws.
        let face = |r: &mut Renderer, px: f32, spacing: f32| r.face(&FaceKey::new(LIGATURE_TEST, Some(RTL_TEST), px, spacing, 1.0));
        let (a, b, c) = (face(&mut r, 16.0, 1.0), face(&mut r, 16.0, 1.25), face(&mut r, 20.0, 1.0));
        let texts = ["flood the renderer keeps", "a->b != c", "\u{5e9}\u{5dc}\u{5d5}\u{5dd} <> (12)"];
        let rows_in = |faces: &[u16]| -> Vec<(Vec<Span>, u16)> {
            faces.iter().flat_map(|&f| texts.iter().map(move |t| (vec![Span { alt_font: !t.is_ascii(), ligatures: 1, ..terminal_span(t, false, false) }], f))).collect()
        };
        let (first, mixed) = (gate_frame(rows_in(&[a])), gate_frame(rows_in(&[b, c])));
        r.set_shape_cache(false);
        let off = gate_shot(&mut r, &mixed);
        r.set_shape_cache(true);
        gate_shot(&mut r, &first);
        let (len, hits, _) = r.shape_cache_stats();
        assert!(len > 0);
        let warm = gate_shot(&mut r, &mixed);
        assert!(r.shape_cache_stats().1 > hits, "the other faces reuse the first face's words");
        assert_same_draws("across faces", &off, &[("warm", &warm)]);
    }

    #[cfg(not(target_os = "macos"))]
    /// The gate's frame: one row per 24 px band on black.
    fn gate_frame(rows: Vec<(Vec<Span>, u16)>) -> Frame {
        Frame { clear: rgba(rgb(0, 0, 0), 1.0), rows: rows.into_iter().enumerate().map(|(i, (spans, face))| slot_row(i, spans, face)).collect(), ..Default::default() }
    }

    #[cfg(not(target_os = "macos"))]
    /// Draws `frame` from fresh row buffers on a texture as tall as its rows: every layout glyph
    /// and the pixels. 832 wide, not 800: a texture copy's rows are 256-byte aligned.
    fn gate_shot(r: &mut Renderer, frame: &Frame) -> (Vec<String>, Vec<u8>) {
        let (w, h) = (832u32, frame.rows.len() as u32 * 24);
        let (device, queue) = (r.gpu().0.clone(), r.gpu().1.clone());
        let tex = target(&device, w, h);
        let view = tex.create_view(&Default::default());
        r.buffers.clear();
        r.draw(frame, &view, w, h).unwrap();
        let px = read(&device, &queue, &tex, w, h);
        // Every row band drew something: equal blank frames would prove nothing.
        let band_bytes = 24 * w as usize * 4;
        for band in 0..frame.rows.len() {
            let rows = &px[band * band_bytes..(band + 1) * band_bytes];
            assert!(rows.chunks(4).any(|p| p[..3] != [0, 0, 0]), "row {band} drew nothing");
        }
        (every_layout_glyph(r), px)
    }

    #[cfg(not(target_os = "macos"))]
    /// The same layout glyphs in every slot and the same pixels as the uncached draw.
    fn assert_same_draws(pass: &str, off: &(Vec<String>, Vec<u8>), others: &[(&str, &(Vec<String>, Vec<u8>))]) {
        for (name, (glyphs, pixels)) in others {
            assert_eq!(glyphs.len(), off.0.len());
            for (slot, (a, b)) in off.0.iter().zip(glyphs.iter()).enumerate() {
                assert_eq!(a, b, "{pass}: slot {slot} lays out other glyphs {name}");
            }
            assert!(*pixels == off.1, "{pass}: the {name} draw has other pixels");
        }
    }

    /// Task 8f: a flood's words are shaped once; a new frame of flood rows shapes only its numbers.
    #[test]
    fn flood_rows_shape_mostly_from_the_cache() {
        let (device, queue) = device();
        let mut r = fixture_renderer(&device, &queue);
        r.set_fonts(LIGATURE_TEST, None, 16.0, 1.0, 1.0);
        let words = ["the", "renderer", "keeps", "each", "row", "it", "built", "and", "draws", "again"];
        let frame = |numbers: std::ops::Range<usize>, rev: bool| {
            let rows = numbers
                .enumerate()
                .map(|(i, n)| {
                    let mut w: Vec<&str> = words.to_vec();
                    w.rotate_left(i % words.len());
                    if rev {
                        w.reverse();
                    }
                    slot_row(i % 20, flood_line(n, &w.join(" ")), DEFAULT_FACE)
                })
                .collect();
            Frame { rows, ..Default::default() }
        };
        drawn_xs(&mut r, &frame(1..41, false), 800, 480);
        let (_, hits, misses) = r.shape_cache_stats();
        drawn_xs(&mut r, &frame(41..81, true), 800, 480);
        let (len, hits2, misses2) = r.shape_cache_stats();
        assert_eq!(misses2 - misses, 40, "one miss per new number");
        assert!(hits2 - hits >= 400, "{} hits", hits2 - hits);
        println!("flood frame: {} hits, {} misses, {len} runs held", hits2 - hits, misses2 - misses);
    }

    /// Task 8f, review 2: no cached run outlives the fonts or features that shaped it.
    #[test]
    fn font_changes_clear_the_shape_cache() {
        let (device, queue) = device();
        let mut r = fixture_renderer(&device, &queue);
        let draw = |r: &mut Renderer| {
            r.buffers.clear();
            row_glyphs(r, vec![terminal_span("flood words", false, false)]);
            assert!(r.shape_cache_stats().0 > 0);
        };
        draw(&mut r);
        let changes: [(&str, fn(&mut Renderer)); 7] = [
            ("size", |r| r.set_font_px(17.0)),
            ("fonts", |r| r.set_fonts(LIGATURE_TEST, None, 16.0, 1.0, 1.0)),
            ("scale", |r| r.set_scale(2.0)),
            ("contextual alternates", |r| r.set_contextual_alternates(!r.calt)),
            ("bold difference", |r| r.set_bold_difference(r.bold_difference + 1)),
            ("generous list", |r| r.set_generous_list("Termurion Ligature Test")),
            ("a font load", |r| {
                r.font_system.db_mut().load_font_data(include_bytes!("../tests/fixtures/fonts/TermurionRtlTest-Regular.ttf").to_vec());
            }),
        ];
        for (name, change) in changes {
            change(&mut r);
            assert_eq!(r.shape_cache_stats().0, 0, "{name} leaves shaped words cached");
            draw(&mut r);
        }
    }

    /// Task 8f: a word no shaping frame used for `SHAPE_KEEP_FRAMES` shaping frames is shaped again.
    #[test]
    fn the_shape_cache_ages_out_between_frames() {
        let (device, queue) = device();
        let mut r = fixture_renderer(&device, &queue);
        let draw = |r: &mut Renderer, text: &str| {
            r.buffers.clear();
            row_glyphs(r, vec![terminal_span(text, false, false)]);
            r.shape_cache_stats().2
        };
        draw(&mut r, "alpha");
        draw(&mut r, "0000001");
        let misses = r.shape_cache_stats().2;
        assert_eq!(draw(&mut r, "alpha"), misses, "one frame later alpha is still cached");
        let mut misses = misses;
        for n in 0..=SHAPE_KEEP_FRAMES {
            misses = draw(&mut r, &format!("{:07}", 100 + n));
        }
        assert_eq!(draw(&mut r, "alpha"), misses + 1, "alpha aged out after {} shaping frames", SHAPE_KEEP_FRAMES + 1);
    }

    /// Task 8f: a frame that shapes nothing (every row found again) ages nothing.
    #[test]
    fn an_idle_frame_ages_nothing() {
        let (device, queue) = device();
        let mut r = fixture_renderer(&device, &queue);
        row_glyphs(&mut r, vec![terminal_span("alpha", false, false)]);
        let shapes = r.shapes;
        for _ in 0..100 {
            row_glyphs(&mut r, vec![terminal_span("0000001", false, false)]);
        }
        assert_eq!(r.shapes - shapes, 1, "the unchanged frame is shaped once");
        let misses = r.shape_cache_stats().2;
        r.buffers.clear();
        row_glyphs(&mut r, vec![terminal_span("alpha", false, false)]);
        assert_eq!(r.shape_cache_stats().2, misses, "alpha is still cached after 100 idle frames");
    }

    /// Task 8f: `ShapeCache` off clears the cache, keeps it empty and draws what it drew on.
    #[test]
    fn the_shape_cache_setting_turns_it_off_and_on() {
        let (device, queue) = device();
        let mut r = fixture_renderer(&device, &queue);
        let on = row_glyphs(&mut r, vec![terminal_span("flood words", false, false)]);
        assert!(r.shape_cache_stats().0 > 0);
        r.set_shape_cache(false);
        assert_eq!(r.shape_cache_stats(), (0, 0, 0));
        let off = row_glyphs(&mut r, vec![terminal_span("flood words", false, false)]);
        assert_eq!(on, off);
        assert_eq!(r.shape_cache_stats(), (0, 0, 0), "off stores nothing");
        r.set_shape_cache(true);
        row_glyphs(&mut r, vec![terminal_span("flood words", false, false)]);
        assert!(r.shape_cache_stats().0 > 0);
    }

    /// Every glyph of a frame row drawn in the renderer's default face: (x, font size).
    fn row_glyphs(r: &mut Renderer, spans: Vec<Span>) -> Vec<(f32, f32)> {
        let row = TextRow { x: 0.0, y: 0.0, spans: spans.into(), clip: Rect { x: 0.0, y: 0.0, w: 600.0, h: 32.0 }, scale: 1.0, face: DEFAULT_FACE, gain: 1.0 };
        let frame = Frame { rows: vec![row], ..Frame::default() };
        drawn_xs(r, &frame, 600, 32);
        r.buffers[0].0.layout_runs().flat_map(|run| run.glyphs.iter().map(|g| (g.x, g.font_size)).collect::<Vec<_>>()).collect()
    }

    fn terminal_span(text: &str, bold: bool, italic: bool) -> Span {
        Span { text: text.into(), color: rgb(255, 255, 255), bold, italic, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: bold, ligatures: 0, mask: 0, font: 0, hdr: false }
    }

    /// A zoom lands the font on a fractional pixel size (13 pt at 2x is 34.67 px). Every glyph of a
    /// long row must still sit at column * cell width, where the backgrounds and the cursor are,
    /// with or without Horizontal Spacing. Spacing widens the cell and leaves the glyph its own
    /// size, at the start of the cell (iTerm2 places each glyph at column * cell width).
    /// The fonts run from tests/fixtures/fonts, so every system measures the same faces: the
    /// DejaVu Sans Mono subsets are also Menlo's design (Menlo is derived from Bitstream Vera and
    /// DejaVu Sans Mono), the Mac default the zoom bug was seen with.
    #[test]
    fn glyphs_stay_on_the_cell_grid_at_fractional_sizes() {
        let (device, queue) = device();
        for family in [WIDE_BOLD_TEST, LIGATURE_TEST] {
            for pt in [9.0f32, 11.0, 12.0, 13.0, 14.0, 17.0, 19.0] {
                for scale in [1.0f32, 2.0] {
                    for h in [1.0f32, 0.9, 1.1, 1.25] {
                        let px = quantize_px(crate::profile::text_px(pt, scale));
                        let mut r = fixture_renderer(&device, &queue);
                        r.set_fonts(family, None, px, h, 1.0);
                        let n = 200;
                        let glyphs = row_glyphs(&mut r, vec![terminal_span(&"W".repeat(n), false, false)]);
                        assert_eq!(glyphs.len(), n);
                        for (col, (x, size)) in glyphs.iter().enumerate() {
                            let want = col as f32 * r.cell.0;
                            assert!((x - want).abs() < 0.05, "{family} {pt}pt x{scale} h {h} ({px} px): glyph {col} at x {x}, column x {want} (cell {:?})", r.cell);
                            assert!((size - px).abs() < 0.01, "{family} {pt}pt x{scale} h {h}: glyph {col} drawn at {size} px, the font is {px} px");
                        }
                    }
                }
            }
        }
    }

    /// A bold (or italic) member of the family wider than the regular one still lands every glyph
    /// on its column: the cell is the regular advance, the bold run is tracked down to it.
    #[test]
    fn a_wider_bold_face_stays_on_the_cell_grid() {
        let mut r = font_renderer("DejaVu Sans Mono", 16.0);
        r.font_system.db_mut().load_font_data(include_bytes!("../tests/fixtures/fonts/TermurionWideBoldTest-Regular.ttf").to_vec());
        r.font_system.db_mut().load_font_data(include_bytes!("../tests/fixtures/fonts/TermurionWideBoldTest-Bold.ttf").to_vec());
        let family = "Termurion Wide Bold Test";
        for px in [16.0f32, quantize_px(13.0 * 8.0 / 3.0)] {
            for h in [1.0f32, 1.25] {
                r.set_fonts(family, None, px, h, 1.0);
                let regular = w_advance(&mut r.font_system, family, Weight(400), false, px);
                let bold = w_advance(&mut r.font_system, family, Weight(700), false, px);
                assert!(bold > regular * 1.05, "the test font's bold is wider ({bold} vs {regular})");
                assert!(r.face_monospace(DEFAULT_FACE));
                // Regular, bold, bold italic, italic, regular: 10 columns each.
                let spans = vec![terminal_span("WWWWWWWWWW", false, false), terminal_span("WWWWWWWWWW", true, false), terminal_span("WWWWWWWWWW", true, true), terminal_span("WWWWWWWWWW", false, true), terminal_span("WWWWWWWWWW", false, false)];
                let glyphs = row_glyphs(&mut r, spans);
                assert_eq!(glyphs.len(), 50);
                for (col, (x, size)) in glyphs.iter().enumerate() {
                    let want = col as f32 * r.cell.0;
                    assert!((x - want).abs() < 0.05, "{px} px h {h}: glyph {col} at x {x}, column x {want} (cell {:?})", r.cell);
                    assert!((size - px).abs() < 0.01, "glyph {col} drawn at {size} px, the font is {px} px");
                }
            }
        }
    }

    /// A Special Font Config entry draws its span in another font and size; that span still keeps
    /// to the cells, at a zoomed size and with spacing.
    #[test]
    fn a_special_font_config_span_stays_on_the_cell_grid() {
        let (device, queue) = device();
        let mut r = fixture_renderer(&device, &queue);
        let family = WIDE_BOLD_TEST;
        for px in [16.0f32, quantize_px(13.0 * 8.0 / 3.0)] {
            for h in [1.0f32, 1.25] {
                r.set_fonts(family, None, px, h, 1.0);
                // The entry draws in another shipped family at 0.9 of the size: another advance.
                r.faces[DEFAULT_FACE as usize].table_fonts = vec![TableFont { family: Some(LIGATURE_TEST.into()), px: Some(quantize_px(px * 0.9)) }].into();
                let entry = Span { font: 1, ..terminal_span("WWWWWWWWWW", false, false) };
                let glyphs = row_glyphs(&mut r, vec![terminal_span("WWWWWWWWWW", false, false), entry, terminal_span("WWWWWWWWWW", false, false)]);
                assert_eq!(glyphs.len(), 30);
                for (col, (x, _)) in glyphs.iter().enumerate() {
                    let want = col as f32 * r.cell.0;
                    assert!((x - want).abs() < 0.05, "{px} px h {h}: glyph {col} at x {x}, column x {want} (cell {:?})", r.cell);
                }
            }
        }
    }

    /// A ligature glyph that stands for several characters advances one cell per character: what
    /// follows "=>" and "===" stays on its column (the test font draws each as one arrow one cell
    /// wide). Each glyph sits at the column of the first character it covers.
    #[test]
    fn a_ligature_advances_one_cell_per_character() {
        let mut r = font_renderer("DejaVu Sans Mono", 16.0);
        r.font_system.db_mut().load_font_data(include_bytes!("../tests/fixtures/fonts/TermurionLigatureTest-Regular.ttf").to_vec());
        let family = "Termurion Ligature Test";
        let text = "a=>b===c==W";
        for px in [16.0f32, quantize_px(13.0 * 8.0 / 3.0)] {
            for h in [1.0f32, 1.25] {
                r.set_fonts(family, None, px, h, 1.0);
                let span = Span { ligatures: 1, ..terminal_span(text, false, false) };
                let row = TextRow { x: 0.0, y: 0.0, spans: vec![span].into(), clip: Rect { x: 0.0, y: 0.0, w: 600.0, h: 32.0 }, scale: 1.0, face: DEFAULT_FACE, gain: 1.0 };
                drawn_xs(&mut r, &Frame { rows: vec![row], ..Frame::default() }, 600, 32);
                let glyphs: Vec<(usize, f32)> = r.buffers[0].0.layout_runs().flat_map(|run| run.glyphs.iter().map(|g| (g.start, g.x)).collect::<Vec<_>>()).collect();
                assert_eq!(glyphs.iter().map(|g| g.0).collect::<Vec<_>>(), vec![0, 1, 3, 4, 7, 8, 9, 10], "the two arrows are ligatures");
                for (col, x) in glyphs {
                    let want = col as f32 * r.cell.0;
                    assert!((x - want).abs() < 0.05, "{px} px h {h}: the glyph of column {col} at x {x}, column x {want} (cell {:?})", r.cell);
                }
            }
        }
    }

    #[test]
    fn disabled_ligatures_stay_off_when_not_preferring_speed_draws_two_glyphs() {
        let mut r = font_renderer("DejaVu Sans Mono", 16.0);
        r.font_system.db_mut().load_font_data(include_bytes!("../tests/fixtures/fonts/TermurionRtlTest-Regular.ttf").to_vec());
        r.font_system.db_mut().load_font_data(include_bytes!("../tests/fixtures/fonts/TermurionLigatureTest-Regular.ttf").to_vec());
        r.set_fonts(RTL_TEST, None, 16.0, 1.0, 1.0);
        let glyphs = row_glyphs(&mut r, vec![Span { ligatures: 0, ..terminal_span("fi", false, false) }]);
        assert_eq!(glyphs.len(), 2, "'fi' with ligatures off must draw two glyphs: {glyphs:?}");
        r.set_fonts(LIGATURE_TEST, None, 16.0, 1.0, 1.0);
        let glyphs = row_glyphs(&mut r, vec![Span { ligatures: 0, ..terminal_span("=>", false, false) }]);
        assert_eq!(glyphs.len(), 2, "'=>' with ligatures off must draw two glyphs: {glyphs:?}");
    }

    #[cfg(not(target_os = "macos"))]
    /// Item (b): a font that is not installed draws in a monospace face, and on the grid.
    #[test]
    fn a_missing_font_falls_back_to_a_monospace_face_on_the_grid() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "No Such Font Anywhere", 16.0);
        let xs = laid_out_xs(&mut r, &device, &queue, "iiilllWWWiii mmm");
        assert_eq!(xs.len(), 16);
        for (col, x) in xs.iter().enumerate() {
            assert!((x - col as f32 * r.cell.0).abs() < 0.01, "glyph {col} at x {x}, column x {} (cell {:?})", col as f32 * r.cell.0, r.cell);
        }
        let g = r.buffers[0].0.layout_runs().next().unwrap().glyphs[0].font_id;
        let mono = r.font_system.db().face(g).is_some_and(|f| f.monospaced);
        assert!(mono, "the fallback face is not monospace");
    }

    /// Item (e) follow-up: the terminal's own icon buttons (command buttons at a pane's top right)
    /// are drawn from the renderer's icon family. Every glyph they use is in a face the renderer
    /// loads, so a Mac or Linux box with no Segoe shows icons, not boxes.
    #[test]
    fn the_command_button_icons_are_in_the_icon_face() {
        use crate::cmdbuttons::Button::*;
        let mut r = font_renderer("Cascadia Mono", 16.0);
        let family = r.icon_family.clone();
        for b in [Settings, Copy, Bookmark, Share, Info, Fold, Unfold] {
            let c = b.glyph();
            let mut buf = Buffer::new(&mut r.font_system, Metrics::new(16.0, 19.0));
            buf.set_size(None, None);
            buf.set_text(&c.to_string(), &Attrs::new().family(Family::Name(&family)), Shaping::Advanced, None);
            buf.shape_until_scroll(&mut r.font_system, false);
            let g = buf.layout_runs().next().and_then(|run| run.glyphs.first().cloned()).expect("a glyph");
            let font = r.font_system.get_font(g.font_id, g.font_weight).expect("a font");
            let mapped = font.as_swash().charmap().map(c);
            assert!(mapped != 0, "{b:?} U+{:04X} is not in any face the renderer loads", c as u32);
        }
    }

    /// Rounds 3 and 5: every Segoe icon code point in src/ (the renderer's chrome and the egui
    /// windows both draw them through the bundled symbols face) is in a face the renderer loads,
    /// so icons draw as shapes, not boxes, where Segoe is not installed. Not icons: the E000
    /// sentinel, Powerline (E0A0..E0FF, drawn by boxdraw) and NSFunctionKey (F700..F8FF).
    #[test]
    fn every_chrome_icon_is_in_the_icon_face() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let mut files = Vec::new();
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        let not_icon = |n: u32| n == 0xE000 || (0xE0A0..=0xE0FF).contains(&n) || (0xF700..=0xF8FF).contains(&n);
        let mut points = std::collections::BTreeSet::new();
        for f in &files {
            let src = std::fs::read_to_string(f).unwrap();
            for part in src.split("\\u{").skip(1) {
                let hex: String = part.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
                if let Ok(n) = u32::from_str_radix(&hex, 16)
                    && (0xE000..=0xF8FF).contains(&n)
                    && !not_icon(n) {
                        points.insert(n);
                    }
            }
        }
        // The files round 3 missed are in the scan.
        for n in [0xE8BB, 0xE765, 0xE72B, 0xE895] {
            assert!(points.contains(&n), "U+{n:04X} is in the scan");
        }
        let mut r = font_renderer("Cascadia Mono", 16.0);
        let family = r.icon_family.clone();
        let mut missing = Vec::new();
        for n in points {
            let c = char::from_u32(n).unwrap();
            let mut buf = Buffer::new(&mut r.font_system, Metrics::new(16.0, 19.0));
            buf.set_size(None, None);
            buf.set_text(&c.to_string(), &Attrs::new().family(Family::Name(&family)), Shaping::Advanced, None);
            buf.shape_until_scroll(&mut r.font_system, false);
            let mapped = buf.layout_runs().next().and_then(|run| run.glyphs.first().cloned()).and_then(|g| r.font_system.get_font(g.font_id, g.font_weight)).is_some_and(|f| f.as_swash().charmap().map(c) != 0);
            if !mapped {
                missing.push(format!("U+{n:04X}"));
            }
        }
        assert!(missing.is_empty(), "no face of the renderer has {missing:?} (icon family {family})");
    }

    #[test]
    fn postscript_names_resolve_to_installed_families() {
        let (ps, family) = postscript_pair();
        let r = font_renderer(&family, 16.0);
        assert_eq!(r.resolve_family(&ps), family);
        assert_eq!(r.resolve_family(&family), family);
        assert_eq!(r.resolve_family(&family.to_uppercase()), family, "case does not matter");
        // Not installed: the dash heuristic is the best guess.
        assert_eq!(r.resolve_family("MesloLGS-NF-Regular"), "MesloLGS NF");
    }

    #[cfg(not(target_os = "macos"))]
    /// The promo video's shots (promo/README.md). Each shot in the JSON file `TERMURION_PROMO`
    /// names is a full Termurion window (the real tab bar, split panes, Claude Code or a shell in
    /// each pane) drawn by the scene, the renderer and the effect chain at 60 fps, one PNG per
    /// frame into `<out>/<id>/`, with `<out>/cues.json` (keystrokes, Enter, done, for the music).
    /// The window's effect is the focused pane's, as in the app. Run by hand:
    /// `TERMURION_PROMO=... cargo test --release --lib render_promo_shots -- --ignored`.
    #[test]
    #[ignore]
    fn render_promo_shots() {
        use crate::render_fx::{Clock, Signals, Uniforms, discover};
        use serde_json::Value;
        use std::time::{Duration, Instant};
        let spec: Value = serde_json::from_str(&std::fs::read_to_string(std::env::var("TERMURION_PROMO").unwrap()).unwrap()).unwrap();
        let out = std::path::PathBuf::from(spec["out"].as_str().unwrap());
        std::fs::create_dir_all(&out).unwrap();
        let (w, h) = (spec["width"].as_u64().unwrap() as u32, spec["height"].as_u64().unwrap() as u32);
        let ui = spec["scale"].as_f64().unwrap() as f32;
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let plugins = discover(None).0;
        let bg = crate::palette::rgb(22, 24, 30);
        let only: Option<Vec<String>> = std::env::var("TERMURION_PROMO_ONLY").ok().map(|s| s.split(',').map(String::from).collect());
        let strs = |v: &Value| -> Vec<String> { v.as_array().map_or(Vec::new(), |a| a.iter().map(|x| x.as_str().unwrap().to_string()).collect()) };
        // A new profile's switches, so the effects look as a user sees them.
        let switches: Vec<(&str, bool)> = crate::render_fx::SWITCHES.iter().filter_map(|(_, c, _, on, _)| c.map(|c| (c, *on))).collect();
        let mut chains: std::collections::HashMap<String, crate::render_fx_gpu::Chain> = Default::default();
        let mut cues = Vec::new();

        struct P {
            effect: String,
            claude: bool,
            prompt: String,
            history: Vec<String>,
            typed: String,
            queue: Vec<char>,
            every: usize,
            next: usize,
            busy: Option<usize>,
            status: bool,
            sig: Signals,
            printing: Vec<String>,
        }
        for shot in spec["shots"].as_array().unwrap() {
            let id = shot["id"].as_str().unwrap();
            if only.as_ref().is_some_and(|o| !o.iter().any(|x| x == id)) {
                continue;
            }
            let frames = shot["frames"].as_u64().unwrap() as usize;
            let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", shot["px"].as_f64().unwrap() as f32);
            let cell = r.cell;
            let dir = out.join(id);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut tabs = strs(&shot["tabs"]);
            let mut active = shot["active"].as_u64().unwrap_or(0) as usize;
            let mut panes: Vec<P> = shot["panes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| P {
                    effect: p["effect"].as_str().unwrap().to_string(),
                    claude: p["kind"].as_str() != Some("shell"),
                    prompt: p["prompt"].as_str().unwrap_or("").to_string(),
                    history: strs(&p["history"]),
                    typed: p["typed"].as_str().unwrap_or("").to_string(),
                    queue: Vec::new(),
                    every: 6,
                    next: 0,
                    busy: None,
                    status: p["status"].as_bool().unwrap_or(true),
                    sig: Signals::default(),
                    printing: Vec::new(),
                })
                .collect();
            let mut focus = shot["focus"].as_u64().unwrap_or(0) as usize;
            let (mut clock, mut u) = (Clock::default(), Uniforms::default());
            let mut running = String::new();
            let events = shot["events"].as_array().cloned().unwrap_or_default();
            let t0 = Instant::now();
            let spin = ["\u{00b7}", "\u{2722}", "\u{2736}", "\u{273b}", "\u{273d}", "\u{273b}", "\u{2736}", "\u{2722}"];
            for f in 0..frames {
                let now = t0 + Duration::from_micros(f as u64 * 1_000_000 / 60);
                for e in events.iter().filter(|e| e["f"].as_u64() == Some(f as u64)) {
                    let k = e["pane"].as_u64().map_or(focus, |k| k as usize);
                    let p = &mut panes[k];
                    match e["t"].as_str().unwrap() {
                        "set" => p.typed = e["text"].as_str().unwrap().to_string(),
                        "type" => {
                            p.queue = e["text"].as_str().unwrap().chars().rev().collect();
                            p.every = e["every"].as_u64().unwrap_or(6) as usize;
                            p.next = f;
                        }
                        "enter" => {
                            p.sig.enter(now, &crate::fx_profile::FxRules::default().done);
                            cues.push(serde_json::json!({"shot": id, "f": f, "type": "enter", "fx": p.effect}));
                            if p.claude {
                                p.history.push(format!("\u{0}{}", p.typed));
                                p.busy = Some(f);
                            } else {
                                p.history.push(format!("{}{}", p.prompt, p.typed));
                                p.history.extend(strs(&e["out"]));
                                if e["claude"].as_bool() == Some(true) {
                                    p.claude = true;
                                    p.history = strs(&e["welcome"]);
                                }
                            }
                            p.typed.clear();
                            p.queue.clear();
                        }
                        "done" => {
                            p.sig.command_ended(now);
                            cues.push(serde_json::json!({"shot": id, "f": f, "type": "done", "fx": p.effect}));
                            p.history.push(format!("\x1b[38;5;252m\u{25cf}\x1b[0m {}", e["answer"].as_str().unwrap_or("Done.")));
                            p.busy = None;
                        }
                        "print" => {
                            p.printing = strs(&e["lines"]);
                            p.printing.reverse();
                            p.every = e["every"].as_u64().unwrap_or(3) as usize;
                            p.next = f;
                        }
                        "history" => p.history = strs(&e["lines"]),
                        "focus" => focus = k,
                        "effect" => p.effect = e["effect"].as_str().unwrap().to_string(),
                        "addtab" => {
                            tabs.push(e["title"].as_str().unwrap().to_string());
                            active = tabs.len() - 1;
                        }
                        "tab" => active = e["index"].as_u64().unwrap() as usize,
                        other => panic!("unknown event {other}"),
                    }
                }
                for p in panes.iter_mut() {
                    if !p.queue.is_empty() && f >= p.next {
                        p.typed.push(p.queue.pop().unwrap());
                        cues.push(serde_json::json!({"shot": id, "f": f, "type": "key", "fx": p.effect}));
                        p.next = f + p.every;
                    }
                    if !p.printing.is_empty() && f >= p.next {
                        p.history.push(p.printing.pop().unwrap());
                        p.next = f + p.every;
                    }
                    if p.busy.is_some() {
                        p.sig.output(now);
                    }
                }
                // The window: the tab bar on top (when the shot has tabs), the panes side by side.
                let mut frame = Frame { clear: rgba(bg, 1.0), fade: 1.0, ..Default::default() };
                let mut top = 0.0f32;
                if !tabs.is_empty() {
                    use crate::tab_layout::{self, TabInput};
                    let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
                    let looks: Vec<crate::scene::TabLook> = tabs.iter().enumerate().map(|(i, t)| crate::scene::TabLook { title: t.clone(), number: i + 1, ..Default::default() }).collect();
                    let inputs: Vec<TabInput> = looks.iter().map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() }).collect();
                    let font_px = r.font_px().max(1.0);
                    let rr = std::cell::RefCell::new(&mut r);
                    let measure = |text: &str, pt: f32, bold: bool| {
                        let mut r = rr.borrow_mut();
                        r.prose_width(text, bold, pt * ui / font_px) / ui
                    };
                    let bar = tab_layout::build(&inputs, active, w as f32 / ui, 0.0, None, &s, &measure);
                    drop(rr);
                    let style = crate::tab_theme::TabStyle::Automatic;
                    let inputs = crate::tab_theme::Inputs {
                        system_dark: true,
                        system_high_contrast: false,
                        focused: true,
                        light_darkness: 0.07,
                        dark_darkness: 0.5,
                        high_visibility: false,
                        session_bg: bg,
                        dimming: 0.0,
                        minimal: Default::default(),
                        colored_outline: 0.5,
                        colored_text_prominence: 0.5,
                        tabs: tabs.len(),
                    };
                    let mut pal = crate::tab_theme::palette(style, &inputs);
                    pal.attached = crate::tab_theme::attached(style, true);
                    let bh = (bar.height * ui).round();
                    let area = crate::layout::Rect { x: 0.0, y: 0.0, w: w as f32, h: bh };
                    crate::scene::tab_bar(&mut frame, &looks, active, &bar, area, ui, ui / font_px, cell.1, true, false, &pal);
                    top = bh;
                }
                let n = panes.len();
                let gap = (1.0 * ui).round();
                let pw = ((w as f32 - gap * (n - 1) as f32) / n as f32).floor();
                let pad = (cell.1 * 0.5).round();
                let draw_order: Vec<usize> = (0..n).filter(|&k| k != focus).chain(std::iter::once(focus)).collect();
                for &k in &draw_order {
                    let p = &panes[k];
                    let x0 = k as f32 * (pw + gap);
                    let cols = ((pw - 2.0 * pad) / cell.0).floor() as usize;
                    let rows = ((h as f32 - top - 2.0 * pad) / cell.1).floor() as usize;
                    let mut s = crate::screen::Screen::new(cols, rows);
                    s.palette.bg = bg;
                    s.palette.fg = crate::palette::rgb(222, 222, 222);
                    let wrap = |text: &str, width: usize| -> Vec<String> {
                        let chars: Vec<char> = text.chars().collect();
                        if chars.is_empty() { vec![String::new()] } else { chars.chunks(width.max(1)).map(|c| c.iter().collect()).collect() }
                    };
                    // No autowrap: a long line ends at the pane's edge, as a sent prompt is
                    // wrapped here like Claude Code wraps it.
                    let mut o = String::from("\x1b[2J\x1b[?7l");
                    let history: Vec<String> = p
                        .history
                        .iter()
                        .flat_map(|l| match l.strip_prefix('\u{0}') {
                            Some(sent) => wrap(sent, cols - 4).into_iter().enumerate().map(|(i, part)| format!("\x1b[48;5;236m{} {part}\x1b[K\x1b[0m", if i == 0 { "\u{276f}" } else { " " })).collect::<Vec<_>>(),
                            None => vec![l.clone()],
                        })
                        .collect();
                    if p.claude {
                        let line = "\u{2500}".repeat(cols);
                        let input = wrap(&p.typed, cols - 4);
                        let bottom = if p.status { rows - 1 } else { rows };
                        let topl = bottom - input.len() - 1;
                        let spinner = p.busy.map(|b| format!("{} Orchestrating\u{2026} \x1b[38;5;245m(esc to interrupt)", spin[((f - b) / 6) % spin.len()]));
                        let room = topl.saturating_sub(if spinner.is_some() { 2 } else { 1 });
                        let skip = history.len().saturating_sub(room);
                        for (i, l) in history.iter().skip(skip).enumerate() {
                            o.push_str(&format!("\x1b[{};1H{l}", i + 1));
                        }
                        if let Some(sp) = spinner {
                            o.push_str(&format!("\x1b[{};1H\x1b[38;5;209m{sp}\x1b[0m", topl - 1));
                        }
                        o.push_str(&format!("\x1b[{topl};1H\x1b[38;5;240m{line}\x1b[0m"));
                        for (i, l) in input.iter().enumerate() {
                            o.push_str(&format!("\x1b[{};1H{} {l}", topl + 1 + i, if i == 0 { "\u{276f}" } else { " " }));
                        }
                        o.push_str(&format!("\x1b[{bottom};1H\x1b[38;5;240m{line}\x1b[0m"));
                        if p.status {
                            o.push_str(&format!("\x1b[{rows};1H\x1b[38;5;245m  \u{23f5}\u{23f5} accept edits on (shift+tab to cycle)\x1b[0m"));
                        }
                        o.push_str(&format!("\x1b[{};{}H", topl + input.len(), 3 + input.last().unwrap().chars().count()));
                    } else {
                        let skip = history.len().saturating_sub(rows - 1);
                        let mut row = 1;
                        for l in history.iter().skip(skip) {
                            o.push_str(&format!("\x1b[{row};1H{l}"));
                            row += 1;
                        }
                        o.push_str(&format!("\x1b[{row};1H{}{}", p.prompt, p.typed));
                    }
                    s.feed(o.as_bytes());
                    let rect = crate::layout::Rect { x: x0 + pad, y: top + pad, w: cols as f32 * cell.0, h: rows as f32 * cell.1 };
                    let c = crate::render_fx::hex_color(plugins.iter().find(|q| q.id == panes[focus].effect).unwrap().manifest.cursor_color.as_deref().unwrap()).unwrap();
                    let draw = crate::scene::DrawPrefs { fx_cursor: Some(crate::palette::rgb((c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8)), ..Default::default() };
                    crate::scene::pane_with(&mut frame, &s, rect, cell, k == focus, &crate::cursor_look::CursorLook::shown(true), &draw, None, DEFAULT_FACE, None);
                }
                if n > 1 {
                    let divs: Vec<crate::layout::Divider> = (1..n)
                        .map(|k| crate::layout::Divider { rect: crate::layout::Rect { x: k as f32 * (pw + gap) - gap, y: top, w: gap, h: h as f32 - top }, path: Vec::new(), axis: crate::layout::Axis::Row, parent: crate::layout::Rect { x: 0.0, y: top, w: w as f32, h: h as f32 - top } })
                        .collect();
                    crate::scene::dividers(&mut frame, &divs, crate::palette::rgb(64, 66, 76));
                }
                // The focused pane's effect runs over the window; a new effect starts a new clock.
                let fp = &panes[focus];
                if running != fp.effect {
                    running = fp.effect.clone();
                    clock = Clock::default();
                    u = Uniforms::default();
                }
                let p = plugins.iter().find(|q| q.id == running).unwrap();
                let chain = chains.entry(running.clone()).or_insert_with(|| test_chain(&device, format, p.compile_with(&switches).unwrap(), false).unwrap());
                let c = crate::render_fx::hex_color(p.manifest.cursor_color.as_deref().unwrap()).unwrap();
                let preset = [(c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8];
                let fx = frame.fx.clone().unwrap();
                let mut cur = fx.cursor;
                if let Some(c) = cur.as_mut() {
                    let [cr, cg, cb] = fp.sig.apply(preset, now);
                    c.color = [cr as f32 / 255.0, cg as f32 / 255.0, cb as f32 / 255.0, 1.0];
                }
                clock.frame(&mut u, now, (w, h), cur, true);
                u.background = [bg.r as f32 / 255.0, bg.g as f32 / 255.0, bg.b as f32 / 255.0];
                u.foreground = [222.0 / 255.0; 3];
                u.input_box = fx.input_box.map_or([0.0; 4], |b| b.uniform());
                u.input_box_x = fx.input_box.map_or([0.0; 4], |b| b.uniform_x());
                u.prompt_mark = fx.uniform_mark();
                let px = r.draw_offscreen_fx(&frame, Some((chain, &u)), w, h).unwrap();
                let img = image::RgbImage::from_fn(w, h, |x, y| {
                    let i = ((y * w + x) * 4) as usize;
                    image::Rgb([px[i], px[i + 1], px[i + 2]])
                });
                let file = std::fs::File::create(dir.join(format!("f{f:05}.png"))).unwrap();
                let enc = image::codecs::png::PngEncoder::new_with_quality(std::io::BufWriter::new(file), image::codecs::png::CompressionType::Fast, image::codecs::png::FilterType::Sub);
                image::ImageEncoder::write_image(enc, img.as_raw(), w, h, image::ExtendedColorType::Rgb8).unwrap();
            }
        }
        let cues_path = out.join(if only.is_some() { "cues-partial.json" } else { "cues.json" });
        std::fs::write(&cues_path, serde_json::to_string_pretty(&serde_json::json!({ "cues": cues })).unwrap()).unwrap();
        eprintln!("PROMO shots in {}", out.display());
    }

    #[cfg(not(target_os = "macos"))]
    /// The demo video (docs/assets/render-plugins.mp4): a scripted Claude Code session drawn by
    /// Termurion's own scene, renderer and effect chain, one PNG per frame at 30 fps, into
    /// `%TEMP%\termurion-demo`. Every built-in effect types, sends (its Enter look) and gets an
    /// answer (its done look); Neon's prompt runs three lines, so its input box grows. Run by
    /// hand: `cargo test --release --lib render_demo_video -- --ignored`.
    #[test]
    #[ignore]
    fn render_demo_video() {
        use crate::render_fx::{Clock, Signals, Uniforms, discover};
        use std::time::{Duration, Instant};
        let _td = TempDir::new("demo");
        let out = _td.to_path_buf();
        std::fs::create_dir_all(&out).unwrap();
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 22.0);
        let cell = r.cell;
        let (cols, rows) = (78usize, 14usize);
        let pad = 16.0f32;
        let (w, h) = (((cols as f32 * cell.0) + 2.0 * pad).ceil() as u32 & !1, ((rows as f32 * cell.1) + 2.0 * pad).ceil() as u32 & !1);
        let plugins = discover(None).0;
        let bg = crate::palette::rgb(22, 24, 30);
        let line = "\u{2500}".repeat(cols);
        let width = cols - 4;
        // The prompt as Claude Code wraps it in its input box.
        let wrap = |text: &str| -> Vec<String> {
            let chars: Vec<char> = text.chars().collect();
            if chars.is_empty() {
                return vec![String::new()];
            }
            chars.chunks(width).map(|c| c.iter().collect()).collect()
        };
        // One screen: history rows from the top, the spinner over the box, the box (its top line
        // moves up as the prompt grows) and the status row; the cursor ends the prompt.
        let draw_screen = |history: &[String], typed: &str, spinner: Option<&str>| -> crate::screen::Screen {
            let mut s = crate::screen::Screen::new(cols, rows);
            s.palette.bg = bg;
            s.palette.fg = crate::palette::rgb(222, 222, 222);
            let input = wrap(typed);
            let bottom = rows - 1;
            let top = bottom - input.len() - 1;
            let mut o = String::from("\x1b[2J");
            for (i, l) in history.iter().enumerate().take(top.saturating_sub(3)) {
                o.push_str(&format!("\x1b[{};1H{l}", i + 1));
            }
            if let Some(sp) = spinner {
                o.push_str(&format!("\x1b[{};1H\x1b[38;5;209m{sp}\x1b[0m", top - 1));
            }
            o.push_str(&format!("\x1b[{top};1H\x1b[38;5;240m{line}\x1b[0m"));
            for (i, l) in input.iter().enumerate() {
                o.push_str(&format!("\x1b[{};1H{} {l}", top + 1 + i, if i == 0 { "\u{276f}" } else { " " }));
            }
            o.push_str(&format!("\x1b[{bottom};1H\x1b[38;5;240m{line}\x1b[0m\x1b[{rows};1H\x1b[38;5;245m  \u{23f5}\u{23f5} accept edits on (shift+tab to cycle)\x1b[0m"));
            let last = input.last().unwrap();
            o.push_str(&format!("\x1b[{};{}H", top + input.len(), 3 + last.chars().count()));
            s.feed(o.as_bytes());
            s
        };
        let tagline = |d: &str, max: usize| -> String {
            let first = d.split([';', '.']).next().unwrap_or(d).trim();
            if first.chars().count() <= max { first.to_string() } else { format!("{}\u{2026}", first.chars().take(max - 1).collect::<String>()) }
        };
        let n = std::cell::Cell::new(0usize);
        let t0 = Instant::now();
        let fps = 30u64;
        let now_of = |k: usize| t0 + Duration::from_millis(k as u64 * 1000 / fps);
        let spin = ["\u{00b7}", "\u{2722}", "\u{2736}", "\u{273b}", "\u{273d}", "\u{273b}", "\u{2736}", "\u{2722}"];
        let effects: Vec<(&str, &str, &str, usize)> = vec![
            ("lightning", "make the cursor effects awesome", "Done: thirteen effects, each with its own cursor.", 0),
            ("neon", "now write the README section that explains how to turn the effects on, which settings they share, and how the Enter and done surges know when to play", "Added it under docs/render-plugins.md.", 0),
            ("cyber", "decrypt the logs", "Found 3 warnings, no errors.", 10),
            ("glitch", "why is the build flaky", "A race in the test GPU setup; fixed.", 10),
            ("hologram", "draw the architecture", "Here is the diagram.", 10),
            ("embers", "warm up the cache", "Cache warmed in 1.2 s.", 10),
            ("katana", "cut the dead code", "Removed 412 lines.", 10),
            ("fireworks", "ship it", "Released 0.0.1-beta10.", 10),
            ("aurora", "make it calm", "Idle animation set to gentle.", 10),
            ("mecha", "deploy the robots", "All five hosts updated.", 10),
            ("phosphor", "show the old terminal", "Scanlines on.", 10),
            ("shockwave", "ping every host", "All hosts answered.", 10),
            ("teleport", "beam me up", "Energizing.", 10),
        ];
        for (id, prompt, answer, typed_before) in effects {
            let p = plugins.iter().find(|p| p.id == id).unwrap();
            let c = crate::render_fx::hex_color(p.manifest.cursor_color.as_deref().unwrap()).unwrap();
            let preset = [(c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8];
            let mut chain = test_chain(&device, format, p.compile().unwrap(), false).unwrap();
            let (mut clock, mut u, mut sig) = (Clock::default(), Uniforms::default(), Signals::default());
            let title = format!("\x1b[1m  {}\x1b[0m  \x1b[38;5;245m{}\x1b[0m", p.title(), tagline(&p.manifest.description, cols - p.title().len() - 6));
            let base = vec![title.clone(), String::new(), "\x1b[38;5;252m\u{25cf}\x1b[0m Updated the effects and the README.".to_string(), "  \u{2514} 2 files changed, 41 insertions(+)".to_string()];
            let mut shoot = |s: &crate::screen::Screen, frames: usize, busy: bool, sig: &mut Signals, clock: &mut Clock, u: &mut Uniforms| {
                for _ in 0..frames {
                    let now = now_of(n.get());
                    if busy {
                        sig.output(now);
                    }
                    sig.tick(now);
                    let rect = crate::layout::Rect { x: pad, y: pad, w: cols as f32 * cell.0, h: rows as f32 * cell.1 };
                    let draw = crate::scene::DrawPrefs { fx_cursor: Some(crate::palette::rgb(preset[0], preset[1], preset[2])), ..Default::default() };
                    let mut frame = Frame { clear: rgba(bg, 1.0), fade: 1.0, ..Default::default() };
                    crate::scene::pane_with(&mut frame, s, rect, cell, true, &crate::cursor_look::CursorLook::shown(true), &draw, None, DEFAULT_FACE, None);
                    let fx = frame.fx.clone().unwrap();
                    let mut cur = fx.cursor;
                    if let Some(c) = cur.as_mut() {
                        let [cr, cg, cb] = sig.apply(preset, now);
                        c.color = [cr as f32 / 255.0, cg as f32 / 255.0, cb as f32 / 255.0, 1.0];
                    }
                    clock.frame(u, now, (w, h), cur, true);
                    u.background = [bg.r as f32 / 255.0, bg.g as f32 / 255.0, bg.b as f32 / 255.0];
                    u.foreground = [222.0 / 255.0; 3];
                    u.input_box = fx.input_box.map_or([0.0; 4], |b| b.uniform());
                    u.input_box_x = fx.input_box.map_or([0.0; 4], |b| b.uniform_x());
                    u.prompt_mark = fx.uniform_mark();
                    let px = r.draw_offscreen_fx(&frame, Some((&mut chain, u)), w, h).unwrap();
                    image::RgbaImage::from_raw(w, h, px).unwrap().save(out.join(format!("f{:05}.png", n.get()))).unwrap();
                    n.set(n.get() + 1);
                }
            };
            let chars: Vec<char> = prompt.chars().collect();
            let start = if typed_before > 0 { chars.len().saturating_sub(typed_before) } else { 0 };
            let typed_at = |i: usize| chars.iter().take(i).collect::<String>();
            shoot(&draw_screen(&base, &typed_at(start), None), 6, false, &mut sig, &mut clock, &mut u);
            // Long prompts type faster, so every act stays short.
            let per = if chars.len() - start > 60 { 1 } else { 3 };
            for i in start + 1..=chars.len() {
                shoot(&draw_screen(&base, &typed_at(i), None), per, false, &mut sig, &mut clock, &mut u);
            }
            shoot(&draw_screen(&base, prompt, None), 6, false, &mut sig, &mut clock, &mut u);
            // Enter: the prompt moves into the history and the box clears.
            sig.enter(now_of(n.get()), &crate::fx_profile::FxRules::default().done);
            let mut sent = base.clone();
            for (i, l) in wrap(prompt).iter().enumerate() {
                sent.push(format!("\x1b[48;5;236m{} {l}\x1b[K\x1b[0m", if i == 0 { "\u{276f}" } else { " " }));
            }
            let spinning = if id == "lightning" { 70 } else { 40 };
            for k in 0..spinning {
                let sp = format!("{} Orchestrating\u{2026} \x1b[38;5;245m(esc to interrupt)", spin[(k / 3) % spin.len()]);
                shoot(&draw_screen(&sent, "", Some(&sp)), 1, true, &mut sig, &mut clock, &mut u);
            }
            let mut done = sent.clone();
            done.push(format!("\x1b[38;5;252m\u{25cf}\x1b[0m {answer}"));
            // Done plays 1.2 s after the last output (Termurion's own signal), then it settles.
            shoot(&draw_screen(&done, "", None), if id == "lightning" { 80 } else { 56 }, false, &mut sig, &mut clock, &mut u);
        }
        eprintln!("DEMO {} frames {w}x{h} in {}", n.get(), out.display());
    }

    #[cfg(not(target_os = "macos"))]
    /// Every built-in effect's Enter look on Claude Code's input region, as ghostty-cursor-fx's
    /// media/effects images show it: one PNG per effect and moment into
    /// `%TEMP%\termurion-enter`. Run by hand: `--ignored render_enter_gallery`.
    #[test]
    #[ignore]
    fn render_enter_gallery() {
        use crate::render_fx::{Clock, Signals, Uniforms, discover};
        use std::time::{Duration, Instant};
        let _td = TempDir::new("enter");
        let out = _td.to_path_buf();
        std::fs::create_dir_all(&out).unwrap();
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 20.0);
        let cell = r.cell;
        let (cols, rows) = (70usize, 7usize);
        let (w, h) = ((cols as f32 * cell.0).ceil() as u32 & !1, (rows as f32 * cell.1).ceil() as u32 & !1);
        let bg = crate::palette::rgb(40, 40, 40);
        let line = "\u{2500}".repeat(cols);
        let screen = |typed: &str, sent: bool| {
            let mut s = crate::screen::Screen::new(cols, rows);
            s.palette.bg = bg;
            s.palette.fg = crate::palette::rgb(222, 222, 222);
            let mut o = String::from("\x1b[2J\x1b[1;1H  \u{2514} 2 files changed, 41 insertions(+)");
            if sent {
                o.push_str("\x1b[2;1H\x1b[48;5;236m\u{276f} make the cursor effects awesome\x1b[K\x1b[0m\x1b[3;1H\x1b[38;5;209m\u{273b} Orchestrating\u{2026}\x1b[0m \x1b[38;5;245m(esc to interrupt)\x1b[0m");
            }
            o.push_str(&format!("\x1b[4;1H\x1b[38;5;240m{line}\x1b[0m\x1b[5;1H\u{276f} {typed}\x1b[6;1H\x1b[38;5;240m{line}\x1b[0m\x1b[7;1H\x1b[38;5;245m  \u{23f5}\u{23f5} accept edits on (shift+tab to cycle)\x1b[0m\x1b[5;{}H", 3 + typed.chars().count()));
            s.feed(o.as_bytes());
            s
        };
        for p in discover(None).0 {
            let c = crate::render_fx::hex_color(p.manifest.cursor_color.as_deref().unwrap()).unwrap();
            let preset = [(c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8];
            let mut chain = test_chain(&device, format, p.compile().unwrap(), false).unwrap();
            let (mut clock, mut u, mut sig) = (Clock::default(), Uniforms::default(), Signals::default());
            let t0 = Instant::now();
            let mut frame_at = |ms: u64, s: &crate::screen::Screen, save: Option<String>, sig: &Signals, clock: &mut Clock, u: &mut Uniforms| {
                let now = t0 + Duration::from_millis(ms);
                let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
                let draw = crate::scene::DrawPrefs { fx_cursor: Some(crate::palette::rgb(preset[0], preset[1], preset[2])), ..Default::default() };
                let mut frame = Frame { clear: rgba(bg, 1.0), fade: 1.0, ..Default::default() };
                crate::scene::pane_with(&mut frame, s, rect, cell, true, &crate::cursor_look::CursorLook::shown(true), &draw, None, DEFAULT_FACE, None);
                let mut cur = frame.fx.clone().unwrap().cursor;
                if let Some(c) = cur.as_mut() {
                    let [cr, cg, cb] = sig.apply(preset, now);
                    c.color = [cr as f32 / 255.0, cg as f32 / 255.0, cb as f32 / 255.0, 1.0];
                }
                clock.frame(u, now, (w, h), cur, true);
                u.background = [bg.r as f32 / 255.0, bg.g as f32 / 255.0, bg.b as f32 / 255.0];
                u.input_box = frame.fx.as_ref().and_then(|f| f.input_box).map_or([0.0; 4], |b| b.uniform());
                u.input_box_x = frame.fx.as_ref().and_then(|f| f.input_box).map_or([0.0; 4], |b| b.uniform_x());
                u.prompt_mark = frame.fx.as_ref().map_or([0.0; 4], |f| f.uniform_mark());
                let px = r.draw_offscreen_fx(&frame, Some((&mut chain, u)), w, h).unwrap();
                if let Some(name) = save {
                    image::RgbaImage::from_raw(w, h, px).unwrap().save(out.join(name)).unwrap();
                }
            };
            let typed = screen("make the cursor effects awesome", false);
            let sent = screen("", true);
            // Typed and still, then Enter (the input clears as Claude Code takes the prompt).
            for ms in (0..1500).step_by(33) {
                frame_at(ms, &typed, None, &sig, &mut clock, &mut u);
            }
            sig.enter(t0 + Duration::from_millis(1500), &crate::fx_profile::FxRules::default().done);
            for ms in (1500..3600).step_by(33) {
                let save = [1650u64, 1800, 2000, 2300, 2700].iter().find(|m| (ms as i64 - **m as i64).abs() < 17).map(|m| format!("{}-{:04}.png", p.id, m - 1500));
                frame_at(ms, &sent, save, &sig, &mut clock, &mut u);
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    /// Every built-in effect's Enter look reaches both of Claude Code's input box lines, for two
    /// fonts, two sizes and an input box of 1, 3 and 6 lines (it grows upward as the prompt
    /// grows). The lit pixels are counted on each line's row, at the best of a few moments.
    #[test]
    fn every_effect_lights_both_box_lines_on_enter() {
        use crate::render_fx::{Clock, Signals, Uniforms, discover};
        use std::time::{Duration, Instant};
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let bg = crate::palette::rgb(30, 31, 36);
        let mut bad = Vec::new();
        let mut report = Vec::new();
        for (family, px) in [("Cascadia Mono", 14.0f32), ("Consolas", 20.0)] {
            let mut r = test_renderer(&device, &queue, format, family, px);
            let cell = r.cell;
            let (cols, rows) = (72usize, 14usize);
            let (w, h) = ((cols as f32 * cell.0).ceil() as u32, (rows as f32 * cell.1).ceil() as u32);
            let line = "\u{2500}".repeat(cols);
            for input in [1usize, 3, 6] {
                // Rows (1-based): the box's top line, `input` rows of text, the bottom line, status.
                let bottom = rows - 1;
                let top = bottom - input - 1;
                let mut s = crate::screen::Screen::new(cols, rows);
                s.palette.bg = bg;
                let mut o = format!("\x1b[2J\x1b[1;1H\u{25cf} Done.\x1b[{top};1H\x1b[38;5;240m{line}\x1b[0m");
                for i in 0..input {
                    o.push_str(&format!("\x1b[{};1H{} this prompt goes on for a while, line {}", top + 1 + i, if i == 0 { "\u{276f}" } else { " " }, i + 1));
                }
                o.push_str(&format!("\x1b[{bottom};1H\x1b[38;5;240m{line}\x1b[0m\x1b[{};1H  status\x1b[{};{}H", rows, top + input, 44));
                s.feed(o.as_bytes());
                let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
                for p in discover(None).0 {
                    let c = crate::render_fx::hex_color(p.manifest.cursor_color.as_deref().unwrap()).unwrap();
                    let preset = [(c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8];
                    let draw = crate::scene::DrawPrefs { fx_cursor: Some(crate::palette::rgb(preset[0], preset[1], preset[2])), ..Default::default() };
                    let mut frame = Frame { clear: rgba(bg, 1.0), fade: 1.0, ..Default::default() };
                    crate::scene::pane_with(&mut frame, &s, rect, cell, true, &crate::cursor_look::CursorLook::shown(true), &draw, None, DEFAULT_FACE, None);
                    let plain = r.draw_offscreen(&frame, w, h).unwrap();
                    let mut chain = test_chain(&device, format, p.compile().unwrap(), false).unwrap();
                    let (mut clock, mut u, mut sig) = (Clock::default(), Uniforms::default(), Signals::default());
                    u.background = [bg.r as f32 / 255.0, bg.g as f32 / 255.0, bg.b as f32 / 255.0];
                    u.input_box = frame.fx.as_ref().and_then(|f| f.input_box).map_or([0.0; 4], |b| b.uniform());
                    u.input_box_x = frame.fx.as_ref().and_then(|f| f.input_box).map_or([0.0; 4], |b| b.uniform_x());
                    u.prompt_mark = frame.fx.as_ref().map_or([0.0; 4], |f| f.uniform_mark());
                    assert!(u.input_box[2] > 0.5, "{family} {px} input {input}: the scene finds the box");
                    let t0 = Instant::now();
                    let mut best = (0usize, 0usize);
                    let lit_row = |lit: &[u8], row: usize| -> usize {
                        let (y0, y1) = (((row - 1) as f32 * cell.1) as usize, ((row as f32) * cell.1) as usize);
                        (y0..y1.min(h as usize)).flat_map(|y| (0..w as usize).map(move |x| (y * w as usize + x) * 4)).filter(|&i| (0..3).any(|k| (lit[i + k] as i32 - plain[i + k] as i32).abs() > 30)).count()
                    };
                    for ms in (0u64..2600).step_by(50) {
                        if ms == 1000 {
                            sig.enter(t0 + Duration::from_millis(ms), &crate::fx_profile::FxRules::default().done);
                        }
                        let now = t0 + Duration::from_millis(ms);
                        let mut cur = frame.fx.clone().unwrap().cursor;
                        if let Some(c) = cur.as_mut() {
                            let [cr, cg, cb] = sig.apply(preset, now);
                            c.color = [cr as f32 / 255.0, cg as f32 / 255.0, cb as f32 / 255.0, 1.0];
                        }
                        clock.frame(&mut u, now, (w, h), cur, true);
                        if ms >= 1050 && ms % 150 == 0 {
                            let lit = r.draw_offscreen_fx(&frame, Some((&mut chain, &u)), w, h).unwrap();
                            best = (best.0.max(lit_row(&lit, top)), best.1.max(lit_row(&lit, bottom)));
                        }
                    }
                    report.push(format!("{family} {px} input {input} {}: top {} bottom {}", p.id, best.0, best.1));
                    if best.0 < 40 || best.1 < 40 {
                        bad.push(report.last().unwrap().clone());
                    }
                }
            }
        }
        eprintln!("{}", report.join("\n"));
        assert!(bad.is_empty(), "box lines not lit:\n{}", bad.join("\n"));
    }

    /// A recorded agent screen (tests/fixtures/agents) at 100 by 30 cells, the cursor where
    /// `cursors.txt` says, drawn with the effect cursor in `preset`. Returns the frame, its size
    /// and the screen's background.
    pub(crate) fn agent_frame(r: &Renderer, name: &str, preset: [u8; 3]) -> (Frame, (u32, u32), crate::palette::Rgb) {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents/");
        let mut s = crate::screen::Screen::new(100, 30);
        if let Ok(raw) = std::fs::read(format!("{dir}{name}.raw")) {
            s.feed(&raw);
        } else {
            let text = std::fs::read_to_string(format!("{dir}{name}.ansi")).unwrap();
            let cursors = std::fs::read_to_string(format!("{dir}cursors.txt")).unwrap();
            let line = cursors.lines().find(|l| l.split(' ').next() == Some(name)).unwrap();
            let num = |key: &str| -> usize { line.split(' ').find_map(|w| w.strip_prefix(key)).unwrap().parse().unwrap() };
            let rows: Vec<String> = text.trim_end_matches('\n').split('\n').map(|r| format!("\x1b[0m{r}")).collect();
            s.feed(format!("\x1b[2J\x1b[H{}\x1b[{};{}H", rows.join("\r\n"), num("y=") + 1, num("x=") + 1).as_bytes());
        }
        let cell = r.cell;
        let (w, h) = ((100.0 * cell.0).ceil() as u32, (30.0 * cell.1).ceil() as u32);
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
        // A `.marks` file lists the profile's prompt marks in place of the stock ones.
        let fx_rules = std::fs::read_to_string(format!("{dir}{name}.marks")).ok().map(|m| std::sync::Arc::new(crate::fx_profile::FxRules { prompt_marks: m.trim().chars().collect(), ..Default::default() }));
        let draw = crate::scene::DrawPrefs { fx_cursor: Some(rgb(preset[0], preset[1], preset[2])), fx_rules, ..Default::default() };
        let mut frame = Frame { clear: rgba(s.palette.bg, 1.0), fade: 1.0, ..Default::default() };
        crate::scene::pane_with(&mut frame, &s, rect, cell, true, &crate::cursor_look::CursorLook::shown(true), &draw, None, DEFAULT_FACE, None);
        (frame, (w, h), s.palette.bg)
    }

    #[cfg(not(target_os = "macos"))]
    /// The effect's frames at each of `shots` (ms, multiples of 50), with Enter at 1000 ms when
    /// `enter`. `boxed` false gives the shader no input box (iInputBox zeros).
    #[allow(clippy::too_many_arguments)]
    fn fx_shots(r: &mut Renderer, compiled: Vec<crate::render_fx::Compiled>, frame: &Frame, (w, h): (u32, u32), bg: crate::palette::Rgb, preset: [u8; 3], boxed: bool, enter: bool, shots: &[u64]) -> Vec<Vec<u8>> {
        use crate::render_fx::{Clock, Signals, Uniforms};
        use std::time::{Duration, Instant};
        let (device, _) = device();
        let mut chain = test_chain(&device, wgpu::TextureFormat::Bgra8UnormSrgb, compiled, false).unwrap();
        let (mut clock, mut u, mut sig) = (Clock::default(), Uniforms::default(), Signals::default());
        u.background = [bg.r as f32 / 255.0, bg.g as f32 / 255.0, bg.b as f32 / 255.0];
        let fg = frame.fx.as_ref().unwrap().fg;
        u.foreground = [fg.r as f32 / 255.0, fg.g as f32 / 255.0, fg.b as f32 / 255.0];
        let b = frame.fx.as_ref().and_then(|f| f.input_box).filter(|_| boxed);
        u.input_box = b.map_or([0.0; 4], |b| b.uniform());
        u.input_box_x = b.map_or([0.0; 4], |b| b.uniform_x());
        u.prompt_mark = frame.fx.as_ref().map_or([0.0; 4], |f| f.uniform_mark());
        let t0 = Instant::now();
        let mut out = Vec::new();
        for ms in (0..=shots.iter().copied().max().unwrap_or(0)).step_by(50) {
            let now = t0 + Duration::from_millis(ms);
            if enter && ms == 1000 {
                sig.enter(now, &crate::fx_profile::FxRules::default().done);
            }
            let mut cur = frame.fx.clone().unwrap().cursor;
            if let Some(c) = cur.as_mut() {
                let [cr, cg, cb] = sig.apply(preset, now);
                c.color = [cr as f32 / 255.0, cg as f32 / 255.0, cb as f32 / 255.0, 1.0];
            }
            clock.frame(&mut u, now, (w, h), cur, true);
            if shots.contains(&ms) {
                out.push(r.draw_offscreen_fx(frame, Some((&mut chain, &u)), w, h).unwrap());
            }
        }
        out
    }

    #[cfg(not(target_os = "macos"))]
    /// Pixels in rows `ys` and columns `xs` that differ from `plain` by more than 30 in a channel.
    fn lit_in(lit: &[u8], plain: &[u8], w: u32, ys: std::ops::Range<f32>, xs: std::ops::Range<f32>) -> usize {
        let (y0, y1) = (ys.start.max(0.0).round() as usize, (ys.end.max(0.0).round() as usize).min(lit.len() / 4 / w as usize));
        let (x0, x1) = (xs.start.max(0.0).round() as usize, (xs.end.max(0.0).round() as usize).min(w as usize));
        (y0..y1).flat_map(|y| (x0..x1).map(move |x| (y * w as usize + x) * 4)).filter(|&i| (0..3).any(|k| (lit[i + k] as i32 - plain[i + k] as i32).abs() > 30)).count()
    }

    pub(crate) fn preset_of(p: &crate::render_fx::Plugin) -> [u8; 3] {
        let c = crate::render_fx::hex_color(p.manifest.cursor_color.as_deref().unwrap()).unwrap();
        [(c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8]
    }

    #[cfg(not(target_os = "macos"))]
    /// Enter shots like `every_effect_lights_both_box_lines_on_enter`: every 150 ms after it.
    const ENTER_SHOTS: [u64; 11] = [1050, 1200, 1350, 1500, 1650, 1800, 1950, 2100, 2250, 2400, 2550];

    #[cfg(not(target_os = "macos"))]
    /// Every built-in effect's Enter look runs along a shaded band's top and bottom edges (Codex,
    /// opencode after a prompt), and leaves the band's middle as it is with no box at all.
    #[test]
    fn every_effect_lights_a_bands_edges_on_enter() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let ch = r.cell.1;
        let mut bad = Vec::new();
        let mut report = Vec::new();
        for name in ["codex", "opencode-after"] {
            for p in crate::render_fx::discover(None).0 {
                let preset = preset_of(&p);
                let (frame, size, bg) = agent_frame(&r, name, preset);
                let b = frame.fx.as_ref().and_then(|f| f.input_box).expect("a band");
                assert_eq!(b.kind, crate::scene::BoxKind::Band, "{name}");
                let plain = r.draw_offscreen(&frame, size.0, size.1).unwrap();
                let lit = fx_shots(&mut r, p.compile().unwrap(), &frame, size, bg, preset, true, true, &ENTER_SHOTS);
                let unboxed = fx_shots(&mut r, p.compile().unwrap(), &frame, size, bg, preset, false, true, &ENTER_SHOTS);
                let cols = b.left..b.right;
                let near = |y: f32| (y - 0.25 * ch)..(y + 0.25 * ch);
                let middle = (b.top + 0.5 * ch)..(b.bottom - 0.5 * ch);
                let best = |shots: &[Vec<u8>], ys: std::ops::Range<f32>| shots.iter().map(|s| lit_in(s, &plain, size.0, ys.clone(), cols.clone())).max().unwrap_or(0);
                let (top, bottom) = (best(&lit, near(b.top)), best(&lit, near(b.bottom)));
                let (mid, mid_unboxed) = (best(&lit, middle.clone()), best(&unboxed, middle.clone()));
                report.push(format!("{name} {}: top {top} bottom {bottom} middle {mid} (no box {mid_unboxed})", p.id));
                if top < 40 || bottom < 40 || mid > mid_unboxed {
                    bad.push(report.last().unwrap().clone());
                }
            }
        }
        eprintln!("{}", report.join("\n"));
        assert!(bad.is_empty(), "band edges not lit, or its middle lit:\n{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// opencode's start screen centers its input panel at 75% of the width: the effects light its
    /// edges only between the panel's left and right edge.
    #[test]
    fn a_band_lights_only_inside_its_columns() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let ch = r.cell.1;
        let mut bad = Vec::new();
        for p in crate::render_fx::discover(None).0 {
            let preset = preset_of(&p);
            let (frame, size, bg) = agent_frame(&r, "opencode", preset);
            let b = frame.fx.as_ref().and_then(|f| f.input_box).expect("a band");
            assert!(b.left > 0.0 && b.right < size.0 as f32, "the panel is narrower than the window");
            let plain = r.draw_offscreen(&frame, size.0, size.1).unwrap();
            let lit = fx_shots(&mut r, p.compile().unwrap(), &frame, size, bg, preset, true, true, &ENTER_SHOTS);
            for edge in [b.top, b.bottom] {
                let ys = (edge - 0.25 * ch)..(edge + 0.25 * ch);
                let out = lit.iter().map(|s| lit_in(s, &plain, size.0, ys.clone(), 0.0..b.left) + lit_in(s, &plain, size.0, ys.clone(), b.right..size.0 as f32)).max().unwrap_or(0);
                let inside = lit.iter().map(|s| lit_in(s, &plain, size.0, ys.clone(), b.left..b.right)).max().unwrap_or(0);
                if out > 0 || inside < 40 {
                    bad.push(format!("{} edge {edge}: {out} lit outside the panel, {inside} inside", p.id));
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// Claude Code in the right tmux pane: the lines light only between the pane's border and
    /// the window's edge, none over the other pane.
    #[test]
    fn a_line_box_in_a_split_pane_lights_only_inside_the_pane() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let ch = r.cell.1;
        let mut bad = Vec::new();
        for p in crate::render_fx::discover(None).0 {
            let preset = preset_of(&p);
            let (frame, size, bg) = agent_frame(&r, "tmux-split-right", preset);
            let b = frame.fx.as_ref().and_then(|f| f.input_box).expect("a line box");
            assert!(b.kind == crate::scene::BoxKind::Lines && b.left > 0.0 && b.right > b.left, "the pane's edges are set");
            let plain = r.draw_offscreen(&frame, size.0, size.1).unwrap();
            let lit = fx_shots(&mut r, p.compile().unwrap(), &frame, size, bg, preset, true, true, &ENTER_SHOTS);
            for edge in [b.top, b.bottom] {
                let ys = (edge - 0.25 * ch)..(edge + 0.25 * ch);
                let out = lit.iter().map(|s| lit_in(s, &plain, size.0, ys.clone(), 0.0..b.left)).max().unwrap_or(0);
                let inside = lit.iter().map(|s| lit_in(s, &plain, size.0, ys.clone(), b.left..b.right)).max().unwrap_or(0);
                if out > 0 || inside < 40 {
                    bad.push(format!("{} line {edge}: {out} lit outside the pane, {inside} inside", p.id));
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// LINE_TINT with no signal: a band has no line ink, so each edge gets a thin line inside the
    /// band's columns, colored as lineTint colors Claude Code's lines: a grey halfway from the
    /// background to the text, tinted toward the cursor by the plugin's LINE_COLOR. LINE_EFFECT is
    /// off so its light (on in Fireworks) does not cover the tint.
    #[test]
    fn line_tint_draws_a_bands_edges() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let cw = r.cell.0;
        let amount_re = regex::Regex::new(r"const float LINE_COLOR\s*=\s*([0-9.]+);").unwrap();
        let mut bad = Vec::new();
        for p in crate::render_fx::discover(None).0 {
            let text = p.shader_text(&p.manifest.shaders[0]).unwrap();
            let own: f32 = amount_re.captures(&text).expect("LINE_COLOR")[1].parse().unwrap();
            let preset = preset_of(&p);
            let mut codex_at = Vec::new();
            for (name, amount) in [("codex", own), ("opencode", own), ("opencode-after", own), ("codex", 1.0)] {
                let (frame, size, bg) = agent_frame(&r, name, preset);
                let plain = r.draw_offscreen(&frame, size.0, size.1).unwrap();
                let fx = frame.fx.as_ref().unwrap();
                let (b, fg) = (fx.input_box.expect("a band"), fx.fg);
                let cursor_x = fx.cursor.map(|c| c.rect[0]).unwrap();
                let body = amount_re.replace(&text, format!("const float LINE_COLOR = {amount:.2};").as_str());
                let compiled = crate::render_fx::compile_glsl(&crate::render_fx::with_switches(&body, &[("LINE_TINT", true), ("LINE_EFFECT", false)])).unwrap();
                let shot = fx_shots(&mut r, vec![compiled], &frame, size, bg, preset, true, false, &[600]).remove(0);
                let px = |img: &[u8], x: usize, y: usize| { let i = (y * size.0 as usize + x) * 4; [img[i] as f32, img[i + 1] as f32, img[i + 2] as f32] };
                // lineTint's formula, in 0..255.
                let expect = |base: [f32; 3]| {
                    let lum = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
                    let k = [preset[0] as f32, preset[1] as f32, preset[2] as f32];
                    let scale = 1.25 * lum(base) / lum(k).max(1e-3);
                    [0, 1, 2].map(|c| base[c] + ((k[c] * scale).min(255.0) - base[c]) * amount)
                };
                for edge in [b.top, b.bottom] {
                    let rows = [(edge - 0.5).floor().max(0.0) as usize, (edge + 0.5).floor() as usize];
                    let beside = if edge == b.top { (edge - 4.0) as usize } else { (edge + 4.0) as usize };
                    let xs: Vec<usize> = (0..40).map(|i| (b.left + cw + (b.right - b.left - 2.0 * cw) * i as f32 / 39.0) as usize).filter(|&x| (x as f32 - cursor_x).abs() > 2.0 * cw).collect();
                    let mut hits = 0;
                    for &x in &xs {
                        let o = px(&plain, x, beside);
                        let want = expect([0, 1, 2].map(|c| 0.5 * (o[c] + [fg.r, fg.g, fg.b][c] as f32)));
                        if rows.iter().any(|&y| (0..3).all(|c| (px(&shot, x, y)[c] - want[c]).abs() <= 16.0)) {
                            hits += 1;
                        }
                        if name == "codex" {
                            codex_at.push((amount, px(&shot, x, rows[0]), px(&shot, x, rows[1])));
                        }
                    }
                    if hits * 10 < xs.len() * 9 {
                        bad.push(format!("{name} {} LINE_COLOR {amount} edge {edge}: {hits} of {} points in the tinted line color", p.id, xs.len()));
                    }
                }
            }
            // LINE_COLOR changes the line: codex at the plugin's own amount against 1.0.
            type Px = (f32, [f32; 3], [f32; 3]);
            let (own_px, full_px): (Vec<&Px>, Vec<&Px>) = codex_at.iter().partition(|c| c.0 == own);
            let changed = own_px.iter().zip(&full_px).filter(|(a, b)| (0..3).any(|c| (a.1[c] - b.1[c]).abs() > 6.0 || (a.2[c] - b.2[c]).abs() > 6.0)).count();
            if (own - 1.0).abs() > 0.05 && changed * 2 < own_px.len() {
                bad.push(format!("{}: LINE_COLOR {own} and 1.0 look the same at {} of {} points", p.id, own_px.len() - changed, own_px.len()));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// PROMPT_EFFECT restyles Codex's bold `›` and agy's `>` prompt mark, in every built-in that
    /// has it.
    #[test]
    fn prompt_marks_of_codex_and_agy_change_their_look() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let (cw, ch) = r.cell;
        let mut bad = Vec::new();
        for (name, row) in [("codex", 26.0f32), ("agy", 8.0)] {
            for p in crate::render_fx::discover(None).0 {
                if !p.shader_text(&p.manifest.shaders[0]).unwrap().contains("PROMPT_EFFECT") {
                    continue;
                }
                let preset = preset_of(&p);
                let (frame, size, bg) = agent_frame(&r, name, preset);
                let plain = r.draw_offscreen(&frame, size.0, size.1).unwrap();
                let shot = fx_shots(&mut r, p.compile_with(&[("PROMPT_EFFECT", true)]).unwrap(), &frame, size, bg, preset, true, false, &[600]).remove(0);
                let lit = lit_in(&shot, &plain, size.0, (row * ch)..((row + 1.0) * ch), 0.0..cw);
                if lit < 8 {
                    bad.push(format!("{name} {}: {lit} pixels of the mark's cell changed", p.id));
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// A prompt mark no pixel check would take for a chevron (a `λ`) is restyled by PROMPT_EFFECT
    /// in every built-in once the profile names it, and left alone under the Shell rules.
    #[test]
    fn a_profile_mark_changes_its_look_in_every_effect() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let (cw, ch) = r.cell;
        let bg = crate::palette::rgb(30, 31, 36);
        let (cols, rows) = (60usize, 12usize);
        let (w, h) = ((cols as f32 * cw).ceil() as u32, (rows as f32 * ch).ceil() as u32);
        let mut s = crate::screen::Screen::new(cols, rows);
        s.palette.bg = bg;
        s.feed("\x1b[2J\x1b[6;1H\u{3bb} ls".as_bytes());
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
        let mut bad = Vec::new();
        for p in crate::render_fx::discover(None).0 {
            if !p.shader_text(&p.manifest.shaders[0]).unwrap().contains("PROMPT_EFFECT") {
                continue;
            }
            let preset = preset_of(&p);
            let mut lit_with = |rules: crate::fx_profile::FxRules| {
                let draw = crate::scene::DrawPrefs { fx_cursor: Some(rgb(preset[0], preset[1], preset[2])), fx_rules: Some(std::sync::Arc::new(rules)), ..Default::default() };
                let mut frame = Frame { clear: rgba(bg, 1.0), fade: 1.0, ..Default::default() };
                crate::scene::pane_with(&mut frame, &s, rect, (cw, ch), true, &crate::cursor_look::CursorLook::shown(true), &draw, None, DEFAULT_FACE, None);
                let plain = r.draw_offscreen(&frame, w, h).unwrap();
                let shot = fx_shots(&mut r, p.compile_with(&[("PROMPT_EFFECT", true)]).unwrap(), &frame, (w, h), bg, preset, false, false, &[600]).remove(0);
                lit_in(&shot, &plain, w, (5.0 * ch)..(6.0 * ch), 0.0..cw)
            };
            let mut custom = crate::fx_profile::FxRules::default();
            custom.prompt_marks = vec!['\u{3bb}'];
            let (named, unnamed) = (lit_with(custom), lit_with(crate::fx_profile::FxRules::default()));
            if named < 8 || unnamed >= 8 {
                bad.push(format!("{}: {named} pixels changed with the mark named, {unnamed} without", p.id));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// Lightning's Enter surge runs along Claude Code's input box lines (above and below the
    /// prompt), drawn the way Termurion really draws them, for several fonts and sizes and a
    /// dark tinted background like a real profile's. The uniforms come from the frame, as the
    /// app fills them (`fx_ui::prepare`).
    #[test]
    fn lightning_enter_surge_finds_the_claude_box_lines() {
        use crate::render_fx::{Clock, Uniforms, discover};
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let lightning = discover(None).0.into_iter().find(|p| p.id == "lightning").unwrap();
        let preset = crate::palette::rgb(0x9f, 0xd0, 0xfe);
        let unit = |c: crate::palette::Rgb| [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0];
        let mut report = Vec::new();
        for family in ["Cascadia Mono", "Consolas", "Courier New"] {
            for px in [13.0f32, 16.0, 19.0, 24.0] {
                let mut r = test_renderer(&device, &queue, format, family, px);
                let cell = r.cell;
                let (cols, rows) = (80usize, 8usize);
                let (w, h) = ((cols as f32 * cell.0).ceil() as u32, (rows as f32 * cell.1).ceil() as u32);
                let mut s = crate::screen::Screen::new(cols, rows);
                s.palette.bg = crate::palette::rgb(21, 25, 31);
                s.palette.fg = crate::palette::rgb(220, 220, 220);
                let line = "\u{2500}".repeat(cols);
                let out = format!("\x1b[2J\x1b[3;1H\x1b[38;5;244m{line}\x1b[0m\x1b[4;1H\u{276f} make it shine\x1b[5;1H\x1b[38;5;244m{line}\x1b[0m\x1b[6;1H  status\x1b[4;16H");
                s.feed(out.as_bytes());
                let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
                let draw = crate::scene::DrawPrefs { fx_cursor: Some(preset), ..Default::default() };
                let mut frame = Frame { clear: rgba(s.palette.bg, 1.0), fade: 1.0, ..Default::default() };
                crate::scene::pane_with(&mut frame, &s, rect, cell, true, &crate::cursor_look::CursorLook::shown(true), &draw, None, DEFAULT_FACE, None);
                let fx = frame.fx.clone().expect("the scene records the pane");
                let mut chain = test_chain(&device, format, lightning.compile().unwrap(), false).unwrap();
                let mut clock = Clock::default();
                let mut u = Uniforms { background: unit(fx.bg), foreground: unit(fx.fg), ..Default::default() };
                let t0 = std::time::Instant::now();
                let mut cur = fx.cursor.unwrap();
                cur.color = [unit(preset)[0], unit(preset)[1], unit(preset)[2], 1.0];
                clock.frame(&mut u, t0, (w, h), Some(cur), true);
                // fx-signal.sh's Enter: blue's lowest bit set, red's flipped.
                cur.color = [(0x9e as f32) / 255.0, (0xd0 as f32) / 255.0, (0xff as f32) / 255.0, 1.0];
                clock.frame(&mut u, t0 + std::time::Duration::from_millis(500), (w, h), Some(cur), true);
                clock.frame(&mut u, t0 + std::time::Duration::from_millis(650), (w, h), Some(cur), true);
                let plain = r.draw_offscreen(&frame, w, h).unwrap();
                let lit = r.draw_offscreen_fx(&frame, Some((&mut chain, &u)), w, h).unwrap();
                // Lit pixels per row band: rows 3 and 5 hold the box lines, row 4 the prompt.
                let band = |row: usize| -> usize {
                    let (y0, y1) = ((row as f32 * cell.1) as usize, (((row + 1) as f32) * cell.1) as usize);
                    (y0..y1.min(h as usize)).flat_map(|y| (0..w as usize).map(move |x| (x, y))).filter(|&(x, y)| {
                        let i = (y * w as usize + x) * 4;
                        lit[i + 2] as i32 - plain[i + 2] as i32 > 40
                    }).count()
                };
                let (above, prompt, below) = (band(2), band(3), band(4));
                report.push(format!("{family} {px}px cell {:.1}x{:.1}: above {above} prompt {prompt} below {below}", cell.0, cell.1));
                if above < 200 || below < 200 {
                    let _td = TempDir::new("surge");
                    let _ = image::RgbaImage::from_raw(w, h, lit.clone()).map(|im| im.save(_td.file("x.png")));
                }
            }
        }
        let text = report.join("\n");
        eprintln!("{text}");
        assert!(report.iter().all(|l| {
            let n: Vec<usize> = l.split(|c: char| !c.is_ascii_digit()).filter_map(|x| x.parse().ok()).collect();
            let k = n.len();
            n[k - 3] >= 200 && n[k - 1] >= 200
        }), "{text}");
    }

    #[cfg(not(target_os = "macos"))]
    /// Two tmux panes side by side, the cursor moved from one to the other: every built-in
    /// effect draws in the new pane only, and Lightning's bolt shows on that very frame.
    #[test]
    fn pane_clip_every_effect_draws_in_the_new_pane_only() {
        use crate::render_fx::{Clock, Uniforms, discover};
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 16.0);
        let cell = r.cell;
        let (w, h) = ((80.0 * cell.0).ceil() as u32, (12.0 * cell.1).ceil() as u32);
        let preset = crate::palette::rgb(0x9f, 0xd0, 0xfe);
        let draw = crate::scene::DrawPrefs { fx_cursor: Some(preset), ..Default::default() };
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
        let frame_at = |cursor: &str| {
            let mut s = crate::screen::Screen::new(80, 12);
            s.palette.bg = crate::palette::rgb(21, 25, 31);
            let walls: String = (1..=12).map(|row| format!("\x1b[{row};40H\u{2502}")).collect();
            s.feed(format!("\x1b[?1049h\x1b[2J{walls}\x1b[5;1H$ \x1b[5;41H$ \x1b[{cursor}H").as_bytes());
            let mut frame = Frame { clear: rgba(s.palette.bg, 1.0), fade: 1.0, ..Default::default() };
            crate::scene::pane_with(&mut frame, &s, rect, cell, true, &crate::cursor_look::CursorLook::shown(true), &draw, None, DEFAULT_FACE, None);
            frame
        };
        let (left, right) = (frame_at("5;3"), frame_at("5;43"));
        for plugin in discover(None).0.into_iter().filter(|p| p.builtin()) {
            let mut chain = test_chain(&device, format, plugin.compile().unwrap(), false).unwrap();
            let (mut clock, mut u) = (Clock::default(), Uniforms { background: [21.0 / 255.0, 25.0 / 255.0, 31.0 / 255.0], ..Default::default() });
            let t0 = std::time::Instant::now();
            for (ms, frame) in [(0, &left), (600, &left), (1200, &right)] {
                let fx = frame.fx.as_ref().unwrap();
                let mut cur = fx.cursor.unwrap();
                cur.color = [preset.r as f32 / 255.0, preset.g as f32 / 255.0, preset.b as f32 / 255.0, 1.0];
                clock.frame(&mut u, t0 + std::time::Duration::from_millis(ms), (w, h), Some(cur), true);
                u.input_box = fx.input_box.map_or([0.0; 4], |b| b.uniform());
                u.input_box_x = fx.input_box.map_or([0.0; 4], |b| b.uniform_x());
                u.prompt_mark = fx.uniform_mark();
                u.enter_pane(fx.clip);
            }
            let plain = r.draw_offscreen(&right, w, h).unwrap();
            let lit = r.draw_offscreen_fx(&right, Some((&mut chain, &u)), w, h).unwrap();
            let changed = |x0: usize, x1: usize| (0..h as usize).flat_map(|y| (x0..x1).map(move |x| (y * w as usize + x) * 4)).filter(|&i| (0..3).any(|k| (lit[i + k] as i32 - plain[i + k] as i32).abs() > 8)).count();
            let edge = (39.0 * cell.0) as usize;
            assert_eq!(changed(0, edge), 0, "{}: drew in the pane that was left", plugin.id);
            if plugin.id == "lightning" {
                // Right of the cursor's own look: only the bolt reaches there.
                let far = changed((55.0 * cell.0) as usize, w as usize);
                assert!(far > 100, "no bolt in the new pane: {far} pixels");
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    /// An animation frame of the same scene runs the passes over the picture already in the
    /// chain, but only while that picture is the window's: a screenshot, a new size or a chain
    /// whose passes write the frame texture each make the next frame draw the terminal again.
    #[test]
    fn same_scene_frames_keep_the_window_picture() {
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 16.0);
        let frame = Frame { clear: rgba(rgb(0, 0, 0), 1.0), fade: 1.0, ..Default::default() };
        let copy = || crate::render_fx::compile_glsl("void mainImage(out vec4 c, in vec2 p) { c = texture(iChannel0, p / iResolution.xy); }").unwrap();
        let u = crate::render_fx::Uniforms { resolution: [64.0, 32.0, 1.0], ..Default::default() };
        let out_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: 64, height: 32, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // A chain with view formats writes the raw twin; one without writes the sRGB view (GL).
            format: if views_supported() { format.remove_srgb_suffix() } else { format },
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let out = out_tex.create_view(&Default::default());
        let mut chain = test_chain(&device, format, vec![copy()], false).unwrap();
        assert!(!chain.frame_kept(), "nothing drawn yet");
        r.draw_fx_for(&frame, &mut chain, &u, &out, 64, 32, false, None).unwrap();
        assert!(chain.frame_kept(), "the window's picture is in the chain");
        r.draw_fx_for(&frame, &mut chain, &u, &out, 64, 32, true, None).unwrap();
        assert!(chain.frame_kept(), "a same-scene frame leaves it there");
        r.draw_offscreen_fx(&frame, Some((&mut chain, &u)), 64, 32).unwrap();
        assert!(!chain.frame_kept(), "a screenshot replaced it");
        r.draw_fx_for(&frame, &mut chain, &u, &out, 64, 32, true, None).unwrap();
        assert!(chain.frame_kept(), "drawn again for the window");
        let _ = chain.frame_views(&device, (65, 32));
        assert!(!chain.frame_kept(), "a new size makes new textures");
        let mut three = test_chain(&device, format, vec![copy(), copy(), copy()], false).unwrap();
        r.draw_fx_for(&frame, &mut three, &u, &out, 64, 32, false, None).unwrap();
        // With view formats the third pass writes the frame texture; the copy-pass chain (GL) never does.
        assert_eq!(three.frame_kept(), !views_supported(), "a third pass writes the frame texture only on a chain with view formats");
    }

    #[cfg(not(target_os = "macos"))]
    /// Whether the test device has view formats (not on GL). Kinds with `views: true` need them.
    fn views_supported() -> bool {
        let (_, adapter, _, _) = super::test_gpu::shared_all();
        crate::render_fx_gpu::view_formats_supported(&adapter)
    }

    #[cfg(not(target_os = "macos"))]
    /// On GL each test thread takes the one GL lock (see `test_gpu::serial_on_gl`).
    fn serial_on_gl() {
        let (_, adapter, _, _) = super::test_gpu::shared_all();
        super::test_gpu::serial_on_gl(&adapter);
    }

    #[cfg(not(target_os = "macos"))]
    /// True when `kind` can run here; otherwise prints why it was skipped, so a skip is never silent.
    fn runs_here(kind: ChainKind, test: &str) -> bool {
        if kind.views && !views_supported() {
            eprintln!("SKIPPED {test} {kind:?}: this backend has no view formats");
            return false;
        }
        true
    }

    #[cfg(not(target_os = "macos"))]
    /// A window texture for the region tests: the sRGB format with its raw twin, read back.
    struct Window {
        tex: wgpu::Texture,
        srgb: wgpu::TextureView,
        raw: wgpu::TextureView,
        size: (u32, u32),
    }

    #[cfg(not(target_os = "macos"))]
    impl Window {
        fn new(device: &wgpu::Device, (w, h): (u32, u32)) -> Window {
            serial_on_gl();
            let format = wgpu::TextureFormat::Bgra8UnormSrgb;
            let (views, twin) = (views_supported(), [format.remove_srgb_suffix()]);
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                // GL cannot make a raw twin of an sRGB texture: leave it out there, and only the views-off kinds run.
                view_formats: if views { &twin } else { &[] },
            });
            let srgb = tex.create_view(&Default::default());
            let raw = if views {
                tex.create_view(&wgpu::TextureViewDescriptor { format: Some(format.remove_srgb_suffix()), ..Default::default() })
            } else {
                tex.create_view(&Default::default())
            };
            Window { tex, srgb, raw, size: (w, h) }
        }

        /// The view a chain of `kind` writes: the raw twin with view formats, else the sRGB view.
        fn out(&self, kind: ChainKind) -> &wgpu::TextureView {
            if kind.views { &self.raw } else { &self.srgb }
        }

        /// The pixels, rows unpadded.
        fn read(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<u8> {
            let (w, h) = self.size;
            let (row, padded) = (w * 4, (w * 4).div_ceil(256) * 256);
            let buf = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (padded * h) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo { texture: &self.tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) } },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            queue.submit(Some(enc.finish()));
            buf.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let data = buf.slice(..).get_mapped_range().unwrap().to_vec();
            data.chunks(padded as usize).flat_map(|r| r[..row as usize].to_vec()).collect()
        }
    }

    #[cfg(not(target_os = "macos"))]
    /// One way of running a chain: with or without view formats, opaque or keeping alpha.
    #[derive(Clone, Copy, Debug)]
    struct ChainKind {
        views: bool,
        keep_alpha: bool,
        /// The "Live Lines" switch (LINE_EFFECT) on: the box lines animate while idle.
        live_lines: bool,
    }

    #[cfg(not(target_os = "macos"))]
    const CHAIN_KINDS: [ChainKind; 4] = [
        ChainKind { views: true, keep_alpha: false, live_lines: false },
        ChainKind { views: false, keep_alpha: false, live_lines: true },
        ChainKind { views: true, keep_alpha: true, live_lines: true },
        ChainKind { views: false, keep_alpha: true, live_lines: false },
    ];

    #[cfg(not(target_os = "macos"))]
    /// The kinds this backend can run. A kind that needs view formats is left out on GL, and
    /// the skip is printed so nothing passes silently with nothing checked.
    fn kinds() -> Vec<ChainKind> {
        serial_on_gl();
        CHAIN_KINDS.into_iter().filter(|k| runs_here(*k, "region tests")).collect()
    }

    #[cfg(not(target_os = "macos"))]
    fn pick(i: usize) -> ChainKind {
        let all = kinds();
        all[i % all.len()]
    }

    #[cfg(not(target_os = "macos"))]
    fn compiled_for(p: &crate::render_fx::Plugin, kind: ChainKind) -> Vec<crate::render_fx::Compiled> {
        p.compile_with(&[("LINE_EFFECT", kind.live_lines)]).unwrap()
    }

    #[cfg(not(target_os = "macos"))]
    fn chain_of(device: &wgpu::Device, compiled: Vec<crate::render_fx::Compiled>, kind: ChainKind, terms: Option<Vec<crate::render_fx::RegionTerm>>) -> crate::render_fx_gpu::Chain {
        let mut c = crate::render_fx_gpu::Chain::new(device, wgpu::TextureFormat::Bgra8UnormSrgb, compiled, kind.keep_alpha).unwrap();
        if !kind.views {
            c = c.without_view_formats(device);
        }
        c.set_region_terms(terms);
        c
    }

    #[cfg(not(target_os = "macos"))]
    /// One compared frame of `region_shots`: the region chain's pixels and the full pass's for
    /// the same uniforms, with the rects asked for and whether the chain shaded only them.
    struct RegionShot {
        ms: u64,
        region: Vec<u8>,
        full: Vec<u8>,
        rects: Option<Vec<crate::render_fx::PxRect>>,
        region_path: bool,
        /// The frame was drawn anew (`Plan::built`).
        built: bool,
        cursor: [f32; 4],
        last_cursor: [f32; 4],
    }

    /// How `region_shots` runs.
    // On macOS only the Metal tests' `region_timeline` reads it, and not every field.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    #[derive(Clone, Default)]
    pub(crate) struct Plan {
        /// The events (`event_times`); without them the cursor stays still (idle).
        pub(crate) events: bool,
        /// How long the cursor stays still after the last event (or from the start).
        pub(crate) hold: u64,
        /// Region terms in place of the plugin's.
        pub(crate) terms: Option<Vec<crate::render_fx::RegionTerm>>,
        /// An underline cursor (the shaders' cellH is then twice the cursor width).
        pub(crate) underline: bool,
        /// The cursor on a wide character (two cells wide).
        pub(crate) wide: bool,
        /// Region frames are compared every this many ms (and always the first after a full one).
        pub(crate) every: u64,
        /// Every this many frames one is drawn anew (0: only the first), its rows switched
        /// between the frame's own and `changed`'s.
        pub(crate) built: u64,
        /// The other rows a built frame draws.
        pub(crate) changed: Option<Frame>,
        /// A second effect after the plugin's: a chain of two passes.
        pub(crate) then: Option<crate::render_fx::Plugin>,
    }

    /// The longest `full_after_change` of `terms`, in ms.
    fn full_window(terms: &[crate::render_fx::RegionTerm]) -> u64 {
        terms.iter().filter_map(|t| if let crate::render_fx::RegionTerm::FullAfterChange(d) = t { Some(d.as_millis() as u64) } else { None }).max().unwrap_or(0)
    }

    /// When the events happen: a one-cell move, a 20-row jump, Enter and the first of five typed
    /// keys (50 ms apart). Each comes 750 ms of region frames after the last one's full window
    /// (`window` ms) closed, so the hand-over from an event look back to region frames is seen.
    fn event_times(window: u64) -> [u64; 4] {
        let gap = window.div_ceil(50) * 50 + 750;
        [300, 300 + gap, 300 + 2 * gap, 300 + 3 * gap]
    }

    /// The region tests' timeline over `frame`, a frame every 50 ms: frame 0 is drawn anew, every
    /// later frame is animation-only (`draw_fx_for` with the scene kept and `frame_region`, the
    /// chain told `keep_output` as the app does), except those `plan.built` draws anew with
    /// their own region over new rows. With `plan.events` the cursor moves one cell,
    /// jumps 20 rows, Enter is sent and five keys are typed (`event_times`), then it holds still
    /// for `plan.hold`. Region frames are compared with the full pass for the same uniforms; a
    /// full frame that no compared frame follows is not drawn (it depends on no earlier frame).
    /// One frame of the region tests' timeline (`region_timeline`).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(crate) struct RegionStep {
        pub ms: u64,
        pub u: crate::render_fx::Uniforms,
        /// Last frame's cursor.
        pub last_cursor: [f32; 4],
        /// `frame_rects` of this frame.
        pub both: crate::render_fx::FrameRegion,
        /// Drawn anew (`Plan::built`); frame 0 always is.
        pub built: bool,
        /// A built frame after the first: the scene switches to the other rows.
        pub switch: bool,
    }

    /// The region tests' timeline over `frame`, a frame every 50 ms, as uniforms and regions: with
    /// `plan.events` the cursor moves one cell, jumps 20 rows, Enter is sent and five keys are
    /// typed (`event_times`), then it holds still for `plan.hold`. Every `plan.built` frames one
    /// is drawn anew over the other rows.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn region_timeline(cell: (f32, f32), terms: &[crate::render_fx::RegionTerm], frame: &Frame, size: (u32, u32), bg: crate::palette::Rgb, preset: [u8; 3], live_lines: bool, plan: &Plan) -> Vec<RegionStep> {
        use crate::render_fx::{Clock, Signals, Uniforms};
        use std::time::{Duration, Instant};
        let (mut clock, mut u, mut sig) = (Clock::default(), Uniforms::default(), Signals::default());
        u.background = [bg.r as f32 / 255.0, bg.g as f32 / 255.0, bg.b as f32 / 255.0];
        let fx = frame.fx.clone().unwrap();
        u.foreground = [fx.fg.r as f32 / 255.0, fx.fg.g as f32 / 255.0, fx.fg.b as f32 / 255.0];
        u.input_box = fx.input_box.map_or([0.0; 4], |b| b.uniform());
        u.input_box_x = fx.input_box.map_or([0.0; 4], |b| b.uniform_x());
        u.prompt_mark = fx.uniform_mark();
        let (cw, ch) = cell;
        let mut base = fx.cursor.expect("a cursor");
        if plan.wide {
            base.rect[2] *= 2.0;
        }
        if plan.underline {
            base.rect = [base.rect[0], base.rect[1] + base.rect[3] - 2.0, base.rect[2], 2.0];
            base.style = 3;
        }
        let rows = size.1 as f32 / ch;
        // 20 rows toward the side with room.
        let jump = if base.rect[1] / ch > rows / 2.0 { -20.0 * ch } else { 20.0 * ch };
        let [step, jumped, enter, typing] = event_times(full_window(terms));
        let until = if plan.events { typing + 200 + plan.hold } else { plan.hold };
        let t0 = Instant::now();
        let mut out = Vec::new();
        for ms in (0..=until).step_by(50) {
            let now = t0 + Duration::from_millis(ms);
            if plan.events && ms == enter {
                sig.enter(now, &crate::fx_profile::FxRules::default().done);
            }
            let mut c = base;
            if plan.events {
                let typed = if ms >= typing { ((ms - typing) / 50 + 1).min(5) } else { 0 };
                c.rect[0] += cw * (u32::from(ms >= step) as f32 + typed as f32);
                c.rect[1] += if ms >= jumped { jump } else { 0.0 };
            }
            let [cr, cg, cb] = sig.apply(preset, now);
            c.color = [cr as f32 / 255.0, cg as f32 / 255.0, cb as f32 / 255.0, 1.0];
            let last = u.clone();
            clock.frame(&mut u, now, size, Some(c), true);
            let both = crate::render_fx::frame_rects(terms, &u, &last, cell, live_lines, size);
            let built = ms == 0 || (plan.built > 0 && (ms / 50) % plan.built == plan.built - 1);
            out.push(RegionStep { ms, u: u.clone(), last_cursor: last.current_cursor, both, built, switch: built && ms > 0 });
        }
        out
    }

    #[cfg(not(target_os = "macos"))]
    /// The region tests' timeline (`region_timeline`) drawn: frame 0 is drawn anew, every later
    /// frame is animation-only (`draw_fx_for` with the scene kept and `frame_region`, the chain
    /// told `keep_output` as the app does), except those `plan.built` draws anew with their own
    /// region over new rows. Region frames are compared with the full pass for the same uniforms;
    /// a full frame that no compared frame follows is not drawn (it depends on no earlier frame).
    #[allow(clippy::too_many_arguments)]
    fn region_shots(r: &mut Renderer, p: &crate::render_fx::Plugin, frame: &Frame, size: (u32, u32), bg: crate::palette::Rgb, preset: [u8; 3], kind: ChainKind, plan: &Plan) -> Vec<RegionShot> {
        use crate::render_fx::Uniforms;
        let (device, queue) = device();
        let manifests: Vec<_> = std::iter::once(p).chain(&plan.then).map(|p| &p.manifest).collect();
        let terms = plan.terms.clone().or_else(|| crate::render_fx::chain_region(&manifests)).expect("a region");
        let compiled = || std::iter::once(p).chain(&plan.then).flat_map(|p| compiled_for(p, kind)).collect::<Vec<_>>();
        let mut region = chain_of(&device, compiled(), kind, Some(terms.clone()));
        let mut full = chain_of(&device, compiled(), kind, None);
        let (win_r, win_f) = (Window::new(&device, size), Window::new(&device, size));
        let cell = r.cell;
        let mut out = Vec::new();
        // The last frame not drawn yet (a full one), and the scene each chain drew last.
        let mut pending: Option<(Uniforms, crate::render_fx::FrameRegion)> = None;
        let (mut drawn, mut drawn_full): (Option<&Frame>, Option<&Frame>) = (None, None);
        let mut last_compared: Option<u64> = None;
        // The rows switch on every built frame.
        let changed = plan.changed.as_ref().map(|c| with_rows_of(frame, c, cell.1));
        let other = |f: &Frame| if std::ptr::eq(f, frame) { changed.as_ref().unwrap_or(frame) } else { frame };
        let same = |a: Option<&Frame>, b: &Frame| a.is_some_and(|a| std::ptr::eq(a, b));
        let mut showing = frame;
        let draw = |r: &mut Renderer, region: &mut crate::render_fx_gpu::Chain, scene: &Frame, u: &Uniforms, rects: &crate::render_fx::FrameRegion, same: bool| {
            region.keep_output(rects.own.is_some());
            r.draw_fx_for(scene, region, u, win_r.out(kind), size.0, size.1, same, Some(rects)).unwrap();
        };
        for st in region_timeline(cell, &terms, frame, size, bg, preset, kind.live_lines, plan) {
            let (ms, u, both, built) = (st.ms, &st.u, &st.both, st.built);
            let rects = if built { both.own.clone() } else { both.with_last.clone() };
            if rects.is_none() && ms > 0 {
                // Drawn full, its own region still telling the chain whether the next may build on it.
                pending = Some((u.clone(), crate::render_fx::FrameRegion { own: both.own.clone(), with_last: None }));
                last_compared = None;
                if st.switch {
                    showing = other(showing);
                }
                continue;
            }
            // A region frame builds on the frame before it: draw that one first, full as it was.
            if let Some((before, rects)) = pending.take() {
                draw(r, &mut region, showing, &before, &rects, same(drawn, showing));
                drawn = Some(showing);
            }
            if st.switch {
                showing = other(showing);
            }
            draw(r, &mut region, showing, u, both, !built && same(drawn, showing));
            drawn = Some(showing);
            // The first region frame after full ones, then one every `plan.every` ms.
            if last_compared.is_none_or(|t| ms - t >= plan.every.max(50)) {
                last_compared = Some(ms);
                r.draw_fx_for(showing, &mut full, u, win_f.out(kind), size.0, size.1, same(drawn_full, showing), None).unwrap();
                drawn_full = Some(showing);
                out.push(RegionShot { ms, region: win_r.read(&device, &queue), full: win_f.read(&device, &queue), rects, region_path: region.shaded_region(), built, cursor: u.current_cursor, last_cursor: st.last_cursor });
            }
        }
        out
    }

    /// `frame` with `other`'s text rows, except around the cursor and the input box: there the
    /// shaders look for the box lines and the prompt mark themselves, and what they find must
    /// stay what the uniforms (made from `frame`) say. The box lines are `frame`'s own.
    pub(crate) fn with_rows_of(frame: &Frame, other: &Frame, ch: f32) -> Frame {
        let fx = frame.fx.as_ref().expect("an effect pane");
        let c = fx.cursor.expect("a cursor").rect;
        // A wrapped prompt's mark is looked for up to 10.5 rows above the cursor.
        let (mut top, mut bottom) = (c[1] - 11.0 * ch, c[1] + c[3] + 3.0 * ch);
        if let Some(b) = fx.input_box {
            (top, bottom) = (top.min(b.top - ch), bottom.max(b.bottom + ch));
        }
        let kept = |r: &TextRow| r.y + ch > top && r.y < bottom;
        let rows = frame.rows.iter().filter(|r| kept(r)).chain(other.rows.iter().filter(|r| !kept(r))).cloned().collect();
        Frame { rows, ..frame.clone() }
    }

    #[cfg(not(target_os = "macos"))]
    /// Where two pictures differ: the count and the bounding box (left, top, right, bottom).
    fn diff_box(a: &[u8], b: &[u8], w: u32) -> Option<(usize, [usize; 4])> {
        let mut n = 0;
        let mut bx = [usize::MAX, usize::MAX, 0, 0];
        for (i, (pa, pb)) in a.chunks(4).zip(b.chunks(4)).enumerate() {
            if pa != pb {
                let (x, y) = (i % w as usize, i / w as usize);
                n += 1;
                bx = [bx[0].min(x), bx[1].min(y), bx[2].max(x), bx[3].max(y)];
            }
        }
        (n > 0).then_some((n, bx))
    }

    #[cfg(not(target_os = "macos"))]
    /// Whether the effect restyles pixels outside its region from the picture alone (`StillLooks`).
    fn still_looks(p: &crate::render_fx::Plugin) -> bool {
        p.manifest.region.as_ref().is_some_and(|t| t.contains(&crate::render_fx::RegionTerm::StillLooks))
    }

    #[cfg(not(target_os = "macos"))]
    fn region_plugins() -> Vec<crate::render_fx::Plugin> {
        crate::render_fx::discover(None).0.into_iter().filter(|p| p.manifest.region.as_ref().is_some_and(|t| !t.contains(&crate::render_fx::RegionTerm::Full))).collect()
    }

    /// `shell-rules`: a shell with full-width rules around the cursor that are no box lines to
    /// Termurion (a junction, a title) and a `>` prompt its profile does not list, the cursor far
    /// right of it. The shaders find both themselves.
    pub(crate) const AGENT_SCREENS: [&str; 15] = ["agy", "codex", "codex-after", "hermes", "hermes-after", "opencode", "opencode-after", "tmux-other-has-box", "tmux-split-band", "tmux-split-left", "tmux-split-right", "tmux-stacked", "tmux-three", "tmux-title-row", "shell-rules"];

    /// Region checks running at once in the whole test process. Each holds a renderer, two chains
    /// and every frame it compares (about 180 MB on llvmpipe), and four tests fan out over all the
    /// region effects: unbounded, a loaded full run grew past 12 GB (R-INFRA-a). At eight the whole
    /// render group peaked at 5.2 GB (the four region tests alone near 3.7 GB), under the 8G cap.
    /// More slots do not shorten the run: the work is llvmpipe's on the one shared device (its
    /// threads were busy while the checks waited on them).
    #[cfg(not(target_os = "macos"))]
    const REGION_WORKERS: usize = 8;

    /// `REGION_WORKERS`, or TERMURION_REGION_WORKERS (1 to 64) to measure another count.
    #[cfg(not(target_os = "macos"))]
    fn region_workers() -> usize {
        std::env::var("TERMURION_REGION_WORKERS").ok().and_then(|v| v.parse().ok()).filter(|n| (1..=64).contains(n)).unwrap_or(REGION_WORKERS)
    }
    #[cfg(not(target_os = "macos"))]
    static REGION_SLOTS: (std::sync::Mutex<usize>, std::sync::Condvar) = (std::sync::Mutex::new(0), std::sync::Condvar::new());

    /// One of the `REGION_WORKERS` slots, held while a check runs.
    #[cfg(not(target_os = "macos"))]
    struct RegionSlot;

    #[cfg(not(target_os = "macos"))]
    impl RegionSlot {
        fn take() -> RegionSlot {
            let (lock, freed) = &REGION_SLOTS;
            let mut busy = lock.lock().unwrap_or_else(|e| e.into_inner());
            while *busy >= region_workers() {
                busy = freed.wait(busy).unwrap_or_else(|e| e.into_inner());
            }
            *busy += 1;
            RegionSlot
        }
    }

    #[cfg(not(target_os = "macos"))]
    impl Drop for RegionSlot {
        fn drop(&mut self) {
            let (lock, freed) = &REGION_SLOTS;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
            freed.notify_one();
        }
    }

    /// R-INFRA-a: however many tests fan out over the region effects at once, at most
    /// `REGION_WORKERS` checks run, and every effect is still checked once per test.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn region_checks_run_a_few_at_a_time() {
        let n = region_plugins().len();
        assert!(n > region_workers(), "{n} region effects");
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let (active, peak) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let check = |_: &crate::render_fx::Plugin| {
            peak.fetch_max(active.fetch_add(1, SeqCst) + 1, SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(30));
            active.fetch_sub(1, SeqCst);
            (1, Vec::new())
        };
        let runs: Vec<usize> = std::thread::scope(|s| {
            let a = s.spawn(|| per_region_plugin(&check).0);
            let b = s.spawn(|| per_region_plugin(&check).0);
            vec![a.join().unwrap(), b.join().unwrap()]
        });
        assert_eq!(runs, vec![n, n]);
        let peak = peak.load(SeqCst);
        assert!(peak <= region_workers(), "{peak} region checks ran at once");
    }

    #[cfg(not(target_os = "macos"))]
    /// Runs `check` for every shipped effect with a region (or only TERMURION_REGION_ONLY), one
    /// thread each (lavapipe runs one submission on few cores), `REGION_WORKERS` at a time in the
    /// process. Returns the shots and the misses.
    fn per_region_plugin(check: &(dyn Fn(&crate::render_fx::Plugin) -> (usize, Vec<String>) + Sync)) -> (usize, Vec<String>) {
        let only = std::env::var("TERMURION_REGION_ONLY").ok();
        let plugins: Vec<_> = region_plugins().into_iter().filter(|p| only.as_deref().is_none_or(|o| o == p.id)).collect();
        // GL keeps one context behind a lock that gives up after a while ("most-likely a deadlock"):
        // many threads queued on it abort the run, so there the plugins go one after another.
        if !views_supported() {
            return plugins.iter().map(check).fold((0, Vec::new()), |(n, mut bad), (m, b)| {
                bad.extend(b);
                (n + m, bad)
            });
        }
        std::thread::scope(|scope| {
            // A thread each, but only `REGION_WORKERS` checks hold their frames at once.
            let runs: Vec<_> = plugins.iter().map(|p| scope.spawn(move || {
                let _slot = RegionSlot::take();
                check(p)
            })).collect();
            runs.into_iter().map(|h| h.join().unwrap()).fold((0, Vec::new()), |(n, mut bad), (m, b)| {
                bad.extend(b);
                (n + m, bad)
            })
        })
    }

    #[cfg(not(target_os = "macos"))]
    /// Checks `shots` of one run: each region frame byte-equal to the full pass, alpha 255 on an
    /// opaque window. Returns how many frames shaded only their region.
    fn check_shots(shots: &[RegionShot], kind: ChainKind, size: (u32, u32), what: &str, bad: &mut Vec<String>) -> usize {
        for s in shots {
            if let Some((n, bx)) = diff_box(&s.region, &s.full, size.0) {
                let i = s.region.chunks(4).zip(s.full.chunks(4)).position(|(a, b)| a != b).unwrap_or(0) * 4;
                let at = (i / 4 % size.0 as usize, i / 4 / size.0 as usize);
                bad.push(format!("{what} {kind:?} {} ms: {n} pixels differ in {bx:?}, first {at:?} {:?} not {:?}; cursor {:?} last {:?}, rects {:?}", s.ms, &s.region[i..i + 4], &s.full[i..i + 4], s.cursor, s.last_cursor, s.rects));
            }
            if !kind.keep_alpha && s.region.chunks(4).any(|px| px[3] != 255) {
                bad.push(format!("{what} {} ms: an opaque window got alpha below 255", s.ms));
            }
        }
        shots.iter().filter(|s| s.region_path).count()
    }

    #[cfg(not(target_os = "macos"))]
    /// Change 2: an animation-only frame that shades only the effect's region shows the same
    /// bytes as the full pass, for every shipped effect with a region, on every agent screen,
    /// through a cursor step, a 20-row jump, Enter and typing, each followed by region frames
    /// once its full window closed. The chain kinds (view formats, alpha, Live Lines) take turns
    /// over the screens; a small cell and scale 2 run a few more.
    #[test]
    fn region_frames_match_full_frames_for_every_shipped_plugin() {
        let (runs, bad) = per_region_plugin(&|p| {
            let (device, queue) = device();
            let (mut regions, mut bad) = (0, Vec::new());
            let plan = Plan { events: true, hold: 1000, every: 50, ..Default::default() };
            let fonts: [(f32, &[&str]); 3] = [(14.0, &AGENT_SCREENS), (10.0, &["codex", "tmux-split-right"]), (28.0, &["hermes", "tmux-stacked"])];
            for (px, screens) in fonts {
                let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", px);
                let preset = preset_of(p);
                for (i, name) in screens.iter().enumerate() {
                    let kind = pick(i + p.id.len());
                    let (frame, size, bg) = agent_frame(&r, name, preset);
                    let shots = region_shots(&mut r, p, &frame, size, bg, preset, kind, &plan);
                    regions += check_shots(&shots, kind, size, &format!("{} {px}px {name}", p.id), &mut bad);
                }
            }
            if regions == 0 {
                bad.push(format!("{}: no frame shaded only its region", p.id));
            }
            (regions, bad)
        });
        assert!(runs > 0);
        assert!(bad.is_empty(), "{} misses in {runs} region frames:\n{}", bad.len(), bad.join("\n"));
    }

    /// The `shell-rules` screen keeps its point: Termurion finds no input box and no prompt mark
    /// there, so the region must cover where the shaders search for them.
    #[test]
    fn the_shell_rules_screen_has_no_box_or_mark() {
        let r = font_renderer("Cascadia Mono", 14.0);
        let (frame, _, _) = agent_frame(&r, "shell-rules", [255, 0, 0]);
        let fx = frame.fx.unwrap();
        assert!(fx.input_box.is_none() && fx.prompt_mark.is_none(), "{:?} {:?}", fx.input_box, fx.prompt_mark);
        assert!(fx.cursor.unwrap().rect[0] > 20.0 * r.cell.0, "the cursor sits far right of the mark");
    }

    #[cfg(not(target_os = "macos"))]
    /// The shaders still find the `shell-rules` rules and mark themselves: Neon's full pass
    /// restyles pixels outside the cursor:3 rect, where a region without the search areas
    /// would leave the plain picture.
    #[test]
    fn the_shaders_restyle_the_shell_rules_screen_outside_the_cursor() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let p = region_plugins().into_iter().find(|p| p.id == "neon").expect("neon");
        let preset = preset_of(&p);
        let (frame, size, bg) = agent_frame(&r, "shell-rules", preset);
        let plain = plain_through_chain(&mut r, &frame, size);
        let shots = region_shots(&mut r, &p, &frame, size, bg, preset, kinds()[0], &Plan { hold: 100, every: 50, ..Default::default() });
        let full = &shots.last().expect("a shot").full;
        let c = frame.fx.as_ref().unwrap().cursor.unwrap().rect;
        let pad = 3.0 * r.cell.1.max(2.0 * r.cell.0).max(c[3]);
        let near = |x: f32, y: f32| x >= c[0] - pad && x <= c[0] + c[2] + pad && y >= c[1] - pad && y <= c[1] + c[3] + pad;
        let w = size.0 as usize;
        let outside = (0..full.len() / 4).filter(|&i| !near((i % w) as f32, (i / w) as f32) && full[i * 4..i * 4 + 4] != plain[i * 4..i * 4 + 4]).count();
        assert!(outside > 0, "the full pass left everything outside cursor:3 plain");
    }

    #[cfg(not(target_os = "macos"))]
    /// A frame drawn anew shades only its own region over the new picture: the same timeline as
    /// `region_frames_match_full_frames_for_every_shipped_plugin`, but every frame built with
    /// its rows switched to the next agent screen's and back, byte-equal to the full pass. Each
    /// chain kind runs on every plugin (the kinds take turns over the screens).
    #[test]
    fn built_region_frames_match_full_frames() {
        let (runs, bad) = per_region_plugin(&|p| {
            let (device, queue) = device();
            let (mut regions, mut bad) = (0, Vec::new());
            let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
            let preset = preset_of(p);
            for (i, name) in AGENT_SCREENS.iter().enumerate() {
                let kind = pick(i + p.id.len());
                let (frame, size, bg) = agent_frame(&r, name, preset);
                let next = agent_frame(&r, AGENT_SCREENS[(i + 1) % AGENT_SCREENS.len()], preset).0;
                let plan = Plan { events: true, hold: 1000, every: 50, built: 1, changed: Some(next), ..Default::default() };
                let shots = region_shots(&mut r, p, &frame, size, bg, preset, kind, &plan);
                regions += check_shots(&shots, kind, size, &format!("{} built {name}", p.id), &mut bad);
            }
            // An effect with still looks outside its region runs a built frame full.
            let still = still_looks(p);
            if (regions == 0) != still {
                bad.push(format!("{}: {regions} built frames shaded only their region, still looks {still}", p.id));
            }
            (regions, bad)
        });
        assert!(runs > 0);
        assert!(bad.is_empty(), "{} misses in {runs} region frames:\n{}", bad.len(), bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// Animation-only, built, animation-only in a row: the animation frame after a built one
    /// builds on what the built frame kept, and each matches the full pass, on every chain kind.
    #[test]
    fn a_built_frame_after_an_animation_frame_matches() {
        let (runs, bad) = per_region_plugin(&|p| {
            let (device, queue) = device();
            let (mut built, mut animated, mut bad) = (0, 0, Vec::new());
            let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
            let preset = preset_of(p);
            // Every frame in the first full_after_change window is full: hold 750 ms past it so
            // region frames follow.
            let hold = full_window(p.manifest.region.as_deref().unwrap_or_default()) + 750;
            for (i, (name, next)) in [("hermes", "codex"), ("codex", "tmux-split-band"), ("shell-rules", "hermes")].iter().enumerate() {
                let (frame, size, bg) = agent_frame(&r, name, preset);
                let next = agent_frame(&r, next, preset).0;
                let (mut on_built, mut on_screen) = (0, 0);
                for kind in kinds() {
                    let plan = Plan { events: i == 0, hold, every: 50, built: 2, changed: Some(next.clone()), ..Default::default() };
                    let shots = region_shots(&mut r, p, &frame, size, bg, preset, kind, &plan);
                    check_shots(&shots, kind, size, &format!("{} mixed {name}", p.id), &mut bad);
                    on_built += shots.iter().filter(|s| s.region_path && s.built).count();
                    on_screen += shots.iter().filter(|s| s.region_path).count();
                    animated += shots.iter().filter(|s| s.region_path && !s.built).count();
                }
                // Each screen compares region frames, built ones too unless the effect has still looks.
                if on_screen == 0 || (on_built == 0) != still_looks(p) {
                    bad.push(format!("{} {name}: {on_screen} region frames, {on_built} of them built", p.id));
                }
                built += on_built;
            }
            if (built == 0) != still_looks(p) || animated == 0 {
                bad.push(format!("{}: {built} built and {animated} animation-only frames shaded only their region", p.id));
            }
            (built + animated, bad)
        });
        assert!(runs > 0);
        assert!(bad.is_empty(), "{} misses in {runs} region frames:\n{}", bad.len(), bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// A chain of two effects (two passes, the middle one written by the fill too) shades only
    /// its region on built and animation-only frames alike, matching the full pass.
    #[test]
    fn a_two_pass_chain_matches_on_built_frames() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let find = |id: &str| region_plugins().into_iter().find(|p| p.id == id).expect(id);
        let (mut regions, mut bad) = (0, Vec::new());
        for (a, b) in [("neon", "shockwave"), ("embers", "phosphor")] {
            let (p, then) = (find(a), find(b));
            let preset = preset_of(&p);
            let (frame, size, bg) = agent_frame(&r, "hermes", preset);
            let next = agent_frame(&r, "codex", preset).0;
            for kind in kinds() {
                let plan = Plan { events: true, hold: 300, every: 50, built: 2, changed: Some(next.clone()), then: Some(then.clone()), ..Default::default() };
                let shots = region_shots(&mut r, &p, &frame, size, bg, preset, kind, &plan);
                check_shots(&shots, kind, size, &format!("{a}+{b}"), &mut bad);
                regions += shots.iter().filter(|s| s.region_path && s.built).count();
            }
        }
        assert!(regions > 0, "no built frame of a two-pass chain shaded only its region");
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// The idle animations (a breathing glow, a stray ember, a sonar ping, a glint along the
    /// box lines) come every few seconds: 6 s of a still cursor, region frames against the full
    /// pass every 100 ms, on a line box and a band.
    #[test]
    fn idle_region_frames_match_full_frames() {
        let (runs, bad) = per_region_plugin(&|p| {
            let (device, queue) = device();
            let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
            let (mut regions, mut bad) = (0, Vec::new());
            let preset = preset_of(p);
            let plan = Plan { hold: 6000, every: 100, ..Default::default() };
            for (i, name) in ["hermes", "codex"].iter().enumerate() {
                let kind = pick(i * 2 + p.id.len());
                let (frame, size, bg) = agent_frame(&r, name, preset);
                let shots = region_shots(&mut r, p, &frame, size, bg, preset, kind, &plan);
                regions += check_shots(&shots, kind, size, &format!("{} {name}", p.id), &mut bad);
            }
            if regions == 0 {
                bad.push(format!("{}: no frame shaded only its region", p.id));
            }
            (regions, bad)
        });
        assert!(runs > 0);
        assert!(bad.is_empty(), "{} misses in {runs} region frames:\n{}", bad.len(), bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// Horizontal Spacing 200% under an underline cursor: the shaders' cellH is twice the cell
    /// width, about twice the cell height, so pads in cell heights would cut Shockwave's idle
    /// sonar ping (2.5 cellH) short. Pads in `render_fx::pad_unit` hold it.
    #[test]
    fn pads_hold_the_looks_of_a_wide_cell() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        r.cell.0 *= 2.0;
        let p = region_plugins().into_iter().find(|p| p.id == "shockwave").expect("shockwave");
        let preset = preset_of(&p);
        let (frame, size, bg) = agent_frame(&r, "hermes", preset);
        let plan = Plan { hold: 6000, every: 50, underline: true, ..Default::default() };
        let mut bad = Vec::new();
        let shots = region_shots(&mut r, &p, &frame, size, bg, preset, kinds()[0], &plan);
        let regions = check_shots(&shots, kinds()[0], size, "shockwave wide", &mut bad);
        assert!(regions > 0, "no frame shaded only its region");
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// The shaders' cellH follows the cursor, not the cell: an underline cursor on a wide
    /// character (two cells) gives cellH = 4 cell widths, about twice the cell height at the
    /// default spacing. Shockwave's sonar ping must stay inside its pads.
    #[test]
    fn pads_hold_the_looks_of_a_wide_underline_cursor() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let p = region_plugins().into_iter().find(|p| p.id == "shockwave").expect("shockwave");
        let preset = preset_of(&p);
        let (frame, size, bg) = agent_frame(&r, "hermes", preset);
        let plan = Plan { hold: 6000, every: 50, underline: true, wide: true, ..Default::default() };
        let mut bad = Vec::new();
        let shots = region_shots(&mut r, &p, &frame, size, bg, preset, kinds()[0], &plan);
        assert!(check_shots(&shots, kinds()[0], size, "shockwave wide underline", &mut bad) > 0, "no frame shaded only its region");
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// A block cursor on a wide character with tall rows (Vertical Spacing, the cell 2.9 times as
    /// tall as wide): the block is at least 1.4 times as tall as wide, so the shaders do not halve
    /// it and cellH = 4 cell widths, above the cell's own bound. Shockwave's ping with a 2.75 pad
    /// (tighter than its shipped 4, so the unit decides) stays inside.
    #[test]
    fn pads_hold_the_looks_of_a_wide_block_in_tall_rows() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        r.cell.1 = r.cell.0 * 2.9;
        let p = region_plugins().into_iter().find(|p| p.id == "shockwave").expect("shockwave");
        let preset = preset_of(&p);
        let (frame, size, bg) = agent_frame(&r, "hermes", preset);
        let mut bad = Vec::new();
        for kind in kinds() {
            let mut terms = vec![crate::render_fx::RegionTerm::FullAfterChange(std::time::Duration::from_millis(1300)), crate::render_fx::RegionTerm::Cursor(2.75)];
            // Live Lines animate the box lines, which sit outside a cursor-only region.
            if kind.live_lines {
                terms.push(crate::render_fx::RegionTerm::InputBox(2.0));
            }
            let plan = Plan { hold: 6000, every: 50, wide: true, terms: Some(terms), ..Default::default() };
            let shots = region_shots(&mut r, &p, &frame, size, bg, preset, kind, &plan);
            assert!(check_shots(&shots, kind, size, "shockwave wide block", &mut bad) > 0, "no frame shaded only its region");
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// The compare catches a region that is too small: Neon's breathing halo reaches past a
    /// region of the bare cursor.
    #[test]
    fn a_too_small_region_is_caught() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let p = region_plugins().into_iter().find(|p| p.id == "neon").expect("neon");
        let preset = preset_of(&p);
        let (frame, size, bg) = agent_frame(&r, "hermes", preset);
        let plan = Plan { hold: 1500, every: 100, terms: Some(vec![crate::render_fx::RegionTerm::Cursor(0.0)]), ..Default::default() };
        let mut bad = Vec::new();
        let shots = region_shots(&mut r, &p, &frame, size, bg, preset, kinds()[0], &plan);
        assert!(check_shots(&shots, kinds()[0], size, "neon cursor:0", &mut bad) > 0);
        assert!(!bad.is_empty(), "a region of the bare cursor passed");
    }

    #[cfg(not(target_os = "macos"))]
    /// The frame's own bytes through a chain (an identity pass), read like the region shots.
    fn plain_through_chain(r: &mut Renderer, frame: &Frame, size: (u32, u32)) -> Vec<u8> {
        let (device, queue) = device();
        let copy = crate::render_fx::compile_glsl("void mainImage(out vec4 c, in vec2 p) { c = texture(iChannel0, p / iResolution.xy); }").unwrap();
        let mut chain = chain_of(&device, vec![copy], kinds()[0], None);
        let win = Window::new(&device, size);
        let u = crate::render_fx::Uniforms { resolution: [size.0 as f32, size.1 as f32, 1.0], ..Default::default() };
        r.draw_fx_for(frame, &mut chain, &u, win.out(kinds()[0]), size.0, size.1, false, None).unwrap();
        win.read(&device, &queue)
    }

    #[cfg(not(target_os = "macos"))]
    /// Review focus 3: the cursor jumps 20 rows between region frames. The plugins' own regions
    /// make that frame full (`full_after_change`), so their terms run here without it: the jump
    /// frame shades this frame's region united with last frame's. Around the old cursor it shows
    /// the plain picture wherever the full pass does: no glow is left.
    #[test]
    fn a_cursor_jump_erases_the_old_glow() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let ch = r.cell.1;
        let mut bad = Vec::new();
        let plugins = region_plugins();
        assert!(!plugins.is_empty());
        for (i, p) in plugins.iter().enumerate() {
            let preset = preset_of(p);
            let (frame, size, bg) = agent_frame(&r, "hermes", preset);
            let plain = plain_through_chain(&mut r, &frame, size);
            let kind = pick(i);
            let terms: Vec<_> = p.manifest.region.clone().unwrap().into_iter().filter(|t| !matches!(t, crate::render_fx::RegionTerm::FullAfterChange(_))).collect();
            let jumped = event_times(0)[1];
            let plan = Plan { events: true, hold: 0, every: 50, terms: Some(terms), ..Default::default() };
            let shot = region_shots(&mut r, p, &frame, size, bg, preset, kind, &plan).into_iter().find(|s| s.ms == jumped).expect("the jump frame");
            assert!(shot.region_path, "{}: the jump frame shaded only its region", p.id);
            assert!((shot.cursor[1] - shot.last_cursor[1]).abs() >= 19.0 * ch, "the cursor jumped");
            // The old cursor (y-down, y its bottom edge) and 3 cells around it.
            let [x, y, cw, chh] = shot.last_cursor;
            let (x0, y0) = ((x - 3.0 * ch).max(0.0) as usize, (y - chh - 3.0 * ch).max(0.0) as usize);
            let (x1, y1) = (((x + cw + 3.0 * ch) as usize).min(size.0 as usize), ((y + 3.0 * ch) as usize).min(size.1 as usize));
            let mut left = 0;
            for yy in y0..y1 {
                for xx in x0..x1 {
                    let k = (yy * size.0 as usize + xx) * 4;
                    if shot.full[k..k + 4] == plain[k..k + 4] && shot.region[k..k + 4] != plain[k..k + 4] {
                        left += 1;
                    }
                }
            }
            if left > 0 {
                bad.push(format!("{} {kind:?}: {left} pixels of old glow left near {:?}", p.id, shot.last_cursor));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// Review focus 4: after a new window size the next animation-only frame runs the full pass
    /// (its rects are ignored) and the kept output is made again at the new size.
    #[test]
    fn a_new_size_runs_the_full_pass() {
        use crate::render_fx::{FrameRegion, PxRect, Uniforms};
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let p = region_plugins().into_iter().next().expect("a plugin with a region");
        let preset = preset_of(&p);
        let (frame, size, _) = agent_frame(&r, "hermes", preset);
        let bigger = (size.0 + 64, size.1 + 32);
        // Shades nothing: only a full pass draws the effect.
        let tiny = FrameRegion { own: None, with_last: Some(vec![PxRect { x: 0, y: 0, w: 1, h: 1 }]) };
        for kind in kinds() {
            let mut region = chain_of(&device, compiled_for(&p, kind), kind, p.manifest.region.clone());
            let mut full = chain_of(&device, compiled_for(&p, kind), kind, None);
            let mut u = Uniforms { resolution: [size.0 as f32, size.1 as f32, 1.0], time: 0.5, ..Default::default() };
            u.current_cursor = frame.fx.as_ref().unwrap().cursor.map_or([0.0; 4], |c| [c.rect[0], c.rect[1] + c.rect[3], c.rect[2], c.rect[3]]);
            let win = Window::new(&device, size);
            r.draw_fx_for(&frame, &mut region, &u, win.out(kind), size.0, size.1, false, None).unwrap();
            r.draw_fx_for(&frame, &mut region, &u, win.out(kind), size.0, size.1, true, Some(&tiny)).unwrap();
            let made = region.kept_made();
            let (win_r, win_f) = (Window::new(&device, bigger), Window::new(&device, bigger));
            u.resolution = [bigger.0 as f32, bigger.1 as f32, 1.0];
            u.time = 1.0;
            r.draw_fx_for(&frame, &mut region, &u, win_r.out(kind), bigger.0, bigger.1, true, Some(&tiny)).unwrap();
            r.draw_fx_for(&frame, &mut full, &u, win_f.out(kind), bigger.0, bigger.1, false, None).unwrap();
            assert_eq!(region.kept_made(), made + 1, "{kind:?}: the kept output is made again");
            assert!(diff_box(&win_r.read(&device, &queue), &win_f.read(&device, &queue), bigger.0).is_none(), "{kind:?}: the new size drew the full pass");
            // The chain alone: new textures leave nothing kept, so the rects are ignored there too.
            let _ = region.frame_views(&device, size);
            assert_eq!(region.kept_made(), made + 2);
            u.resolution = [size.0 as f32, size.1 as f32, 1.0];
            let (win_r, win_f) = (Window::new(&device, size), Window::new(&device, size));
            r.draw_fx_for(&frame, &mut region, &u, win_r.out(kind), size.0, size.1, true, Some(&tiny)).unwrap();
            assert!(!region.shaded_region(), "{kind:?}: nothing kept at the old size again");
            r.draw_fx_for(&frame, &mut full, &u, win_f.out(kind), size.0, size.1, false, None).unwrap();
            assert!(diff_box(&win_r.read(&device, &queue), &win_f.read(&device, &queue), size.0).is_none(), "{kind:?}: back at the old size, the full pass");
        }
    }

    #[cfg(not(target_os = "macos"))]
    /// A full frame no region frame can follow (`keep_output(false)`) writes the window as the
    /// full pass does and leaves nothing kept, so the next frame's rects are ignored.
    #[test]
    fn a_full_frame_with_no_region_after_it_keeps_nothing() {
        use crate::render_fx::{FrameRegion, PxRect, Uniforms};
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let p = region_plugins().into_iter().next().expect("a plugin with a region");
        let (frame, size, _) = agent_frame(&r, "hermes", preset_of(&p));
        let tiny = FrameRegion { own: None, with_last: Some(vec![PxRect { x: 0, y: 0, w: 1, h: 1 }]) };
        for kind in kinds() {
            let mut region = chain_of(&device, compiled_for(&p, kind), kind, p.manifest.region.clone());
            let mut full = chain_of(&device, compiled_for(&p, kind), kind, None);
            let mut u = Uniforms { resolution: [size.0 as f32, size.1 as f32, 1.0], time: 0.5, ..Default::default() };
            u.current_cursor = frame.fx.as_ref().unwrap().cursor.map_or([0.0; 4], |c| [c.rect[0], c.rect[1] + c.rect[3], c.rect[2], c.rect[3]]);
            let (win_r, win_f) = (Window::new(&device, size), Window::new(&device, size));
            region.keep_output(false);
            r.draw_fx_for(&frame, &mut region, &u, win_r.out(kind), size.0, size.1, false, None).unwrap();
            r.draw_fx_for(&frame, &mut full, &u, win_f.out(kind), size.0, size.1, false, None).unwrap();
            assert!(diff_box(&win_r.read(&device, &queue), &win_f.read(&device, &queue), size.0).is_none(), "{kind:?}: the window got the full pass");
            region.keep_output(true);
            u.time = 1.0;
            r.draw_fx_for(&frame, &mut region, &u, win_r.out(kind), size.0, size.1, true, Some(&tiny)).unwrap();
            r.draw_fx_for(&frame, &mut full, &u, win_f.out(kind), size.0, size.1, true, None).unwrap();
            // Without view formats the copies run anyway, so the output stays kept there.
            assert_eq!(region.shaded_region(), !kind.views, "{kind:?}");
            if kind.views {
                assert!(diff_box(&win_r.read(&device, &queue), &win_f.read(&device, &queue), size.0).is_none(), "{kind:?}: the rects were ignored");
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    /// A frame with a new picture shades only the region for a bundled effect, but runs the full
    /// pass for the same effect loaded from the user's folder: only the bundled ones are proven
    /// to look the same that way (the region pixel tests).
    #[test]
    fn a_user_plugin_region_limits_only_animation_frames() {
        use crate::render_fx::{RegionTerm, Uniforms, frame_rects};
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let td = TempDir::new("render_user_region_");
        let user = td.to_path_buf();
        let dir = user.join("mine");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plugin.toml"), "name = \"Mine\"\nshaders = \"m.glsl\"\nanimation = \"always\"\nregion = [\"cursor\"]").unwrap();
        std::fs::write(dir.join("m.glsl"), "void mainImage(out vec4 c, in vec2 p) { vec4 t = texture(iChannel0, p / iResolution.xy); c = vec4(t.rgb * 0.5, 1.0); }").unwrap();
        let (list, errors) = crate::render_fx::discover(Some(&user));
        assert!(errors.is_empty(), "{errors:?}");
        let mine = list.iter().find(|p| p.id == "mine").expect("the user plugin");
        let bundled = region_plugins().into_iter().find(|p| !still_looks(p)).expect("a bundled plugin with a region");
        let (frame, size, _) = agent_frame(&r, "hermes", preset_of(&bundled));
        let mut u = Uniforms { resolution: [size.0 as f32, size.1 as f32, 1.0], time: 30.0, ..Default::default() };
        u.current_cursor = frame.fx.as_ref().unwrap().cursor.map_or([0.0; 4], |c| [c.rect[0], c.rect[1] + c.rect[3], c.rect[2], c.rect[3]]);
        u.previous_cursor = u.current_cursor;
        let built = |r: &mut Renderer, p: &crate::render_fx::Plugin, kind: ChainKind| {
            let terms: Vec<RegionTerm> = crate::render_fx::chain_region(&[&p.manifest]).expect("a region");
            let mut chain = chain_of(&device, compiled_for(p, kind), kind, Some(terms.clone()));
            let mut full = chain_of(&device, compiled_for(p, kind), kind, None);
            let rects = frame_rects(&terms, &u, &u, r.cell, kind.live_lines, size);
            assert!(rects.own.is_some(), "{} {kind:?}: a bounded region", p.id);
            let (win, win_f) = (Window::new(&device, size), Window::new(&device, size));
            // Two built frames: the first makes the kept output.
            for _ in 0..2 {
                chain.keep_output(true);
                r.draw_fx_for(&frame, &mut chain, &u, win.out(kind), size.0, size.1, false, Some(&rects)).unwrap();
            }
            r.draw_fx_for(&frame, &mut full, &u, win_f.out(kind), size.0, size.1, false, None).unwrap();
            let same = diff_box(&win.read(&device, &queue), &win_f.read(&device, &queue), size.0).is_none();
            (chain.shaded_region(), same)
        };
        // Live Lines makes the region full; the other two kinds cover both view format paths.
        for kind in kinds().into_iter().filter(|k| !k.live_lines) {
            assert_eq!(built(&mut r, mine, kind), (false, true), "{kind:?}: a user plugin's built frame runs the full pass");
            assert!(built(&mut r, &bundled, kind).0, "{kind:?}: a bundled plugin's built frame shades only its region");
        }
    }

    #[cfg(not(target_os = "macos"))]
    /// An opaque window (keep_alpha false) keeps every alpha byte at 255 on region frames, with
    /// and without view formats, over a transparent clear.
    #[test]
    fn an_opaque_window_keeps_alpha_one() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb, "Cascadia Mono", 14.0);
        let mut bad = Vec::new();
        let plugins = region_plugins();
        assert!(!plugins.is_empty());
        for p in plugins {
            let preset = preset_of(&p);
            let (mut frame, size, bg) = agent_frame(&r, "codex", preset);
            frame.clear = rgba(bg, 0.0);
            let plan = Plan { hold: full_window(p.manifest.region.as_deref().unwrap()) + 600, every: 300, ..Default::default() };
            for kind in kinds().into_iter().filter(|k| !k.keep_alpha) {
                let shots = region_shots(&mut r, &p, &frame, size, bg, preset, kind, &plan);
                if !shots.iter().any(|s| s.region_path) {
                    bad.push(format!("{} {kind:?}: no frame shaded only its region", p.id));
                }
                for s in shots {
                    let low = s.region.chunks(4).filter(|px| px[3] != 255).count();
                    if low > 0 {
                        bad.push(format!("{} {kind:?} {} ms: {low} pixels below alpha 255", p.id, s.ms));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// Render plugins: the frame goes through each pass in order, with no vertical flip and no
    /// sRGB round trip (a copy pass gives back the frame's own bytes).
    #[test]
    fn render_plugins_run_over_the_frame() {
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 16.0);
        let (w, h) = (64u32, 32u32);
        let frame = Frame { clear: rgba(rgb(0, 0, 0), 1.0), fade: 1.0, quads: vec![Quad { rect: Rect { x: 0.0, y: 0.0, w: 32.0, h: 16.0 }, color: rgba(rgb(200, 40, 10), 1.0) }], ..Default::default() };
        let plain = r.draw_offscreen(&frame, w, h).unwrap();
        let copy = crate::render_fx::compile_glsl("void mainImage(out vec4 c, in vec2 p) { c = texture(iChannel0, p / iResolution.xy); }").unwrap();
        let swap = crate::render_fx::compile_glsl("void mainImage(out vec4 c, in vec2 p) { c = texture(iChannel0, p / iResolution.xy).bgra; }").unwrap();
        let mut chain = test_chain(&device, format, vec![copy, swap], false).unwrap();
        let u = crate::render_fx::Uniforms { resolution: [w as f32, h as f32, 1.0], ..Default::default() };
        let px = r.draw_offscreen_fx(&frame, Some((&mut chain, &u)), w, h).unwrap();
        let at = |b: &[u8], x: usize, y: usize| [b[(y * w as usize + x) * 4], b[(y * w as usize + x) * 4 + 1], b[(y * w as usize + x) * 4 + 2]];
        let [pr, pg, pb] = at(&plain, 5, 5);
        assert_eq!(at(&px, 5, 5), [pb, pg, pr], "the top-left quad, red and blue swapped, same bytes");
        assert_eq!(at(&px, 5, 25), at(&plain, 5, 25), "no vertical flip: the bottom stays the clear color");
        assert_eq!(at(&px, 50, 5), at(&plain, 50, 5));
        // A shader's alpha reaches an opaque window's target only when the window keeps alpha.
        let clear_alpha = || crate::render_fx::compile_glsl("void mainImage(out vec4 c, in vec2 p) { c = vec4(texture(iChannel0, p / iResolution.xy).rgb, 0.0); }").unwrap();
        for (keep, want) in [(false, 255u8), (true, 0u8)] {
            let mut c = test_chain(&device, format, vec![clear_alpha()], keep).unwrap();
            let px = r.draw_offscreen_fx(&frame, Some((&mut c, &u)), w, h).unwrap();
            assert_eq!(px[(5 * w as usize + 5) * 4 + 3], want, "keep_alpha {keep}");
        }
        // Every built-in effect builds a pipeline on this device and runs, and away from the
        // cursor it leaves the frame as it was (the effects draw near the cursor only).
        let mut clock = crate::render_fx::Clock::default();
        let mut u = u;
        let cursor = crate::render_fx::Cursor { rect: [40.0, 20.0, 8.0, 10.0], color: [0.62, 0.82, 0.996, 1.0], style: crate::render_fx::style::BLOCK, visible: true };
        clock.frame(&mut u, std::time::Instant::now(), (w, h), Some(cursor), true);
        let mut bad = Vec::new();
        for p in crate::render_fx::discover(None).0 {
            let mut c = test_chain(&device, format, p.compile().unwrap(), false).unwrap_or_else(|e| panic!("{}: {e}", p.id));
            let out = r.draw_offscreen_fx(&frame, Some((&mut c, &u)), w, h).unwrap_or_else(|e| panic!("{}: {e}", p.id));
            if at(&out, 5, 5) != at(&plain, 5, 5) {
                bad.push(format!("{}: {:?} where the frame has {:?}", p.id, at(&out, 5, 5), at(&plain, 5, 5)));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    /// A frame and chains for the bind group and uniform tests: (renderer, frame, a Lightning
    /// pass list's compile, uniforms with a cursor).
    fn fx_bench() -> (wgpu::Device, wgpu::Queue, Frame, crate::render_fx::Uniforms) {
        let (device, queue) = device();
        let frame = Frame {
            clear: rgba(rgb(20, 22, 30), 1.0),
            fade: 1.0,
            quads: vec![Quad { rect: Rect { x: 0.0, y: 0.0, w: 40.0, h: 20.0 }, color: rgba(rgb(200, 40, 10), 1.0) }],
            ..Default::default()
        };
        let u = crate::render_fx::Uniforms { resolution: [96.0, 48.0, 1.0], current_cursor: [50.0, 24.0, 8.0, 12.0], ..Default::default() };
        (device, queue, frame, u)
    }

    #[cfg(not(target_os = "macos"))]
    /// The with-views leg needs a second view of a texture, which GL cannot make; there only the
    /// plain-texture leg (what the app runs on GL) exists.
    fn view_legs() -> Vec<bool> {
        if views_supported() { vec![true, false] } else { vec![false] }
    }

    #[cfg(not(target_os = "macos"))]
    /// A Lightning chain for a device with or without view formats.
    fn lightning_chain(device: &wgpu::Device, format: wgpu::TextureFormat, views: bool) -> crate::render_fx_gpu::Chain {
        let c = test_chain(device, format, lightning().compile().unwrap(), false).unwrap();
        if views { c } else { c.without_view_formats(device) }
    }

    #[cfg(not(target_os = "macos"))]
    fn lightning() -> crate::render_fx::Plugin {
        crate::render_fx::discover(None).0.into_iter().find(|p| p.id.contains("lightning")).expect("the Lightning plugin")
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn chain_keeps_its_bind_groups_between_frames() {
        serial_on_gl();
        let (device, queue, frame, u) = fx_bench();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 16.0);
        for views in view_legs() {
            r.set_view_formats(views);
            let mut chain = test_chain(&device, format, lightning().compile().unwrap(), false).unwrap();
            if !views {
                chain = chain.without_view_formats(&device);
            }
            r.draw_offscreen_fx(&frame, Some((&mut chain, &u)), 96, 48).unwrap();
            let made = chain.bind_groups_made();
            assert!(made > 0, "views {views}: the first frame makes them");
            r.draw_offscreen_fx(&frame, Some((&mut chain, &u)), 96, 48).unwrap();
            r.draw_offscreen_fx(&frame, Some((&mut chain, &u)), 96, 48).unwrap();
            assert_eq!(chain.bind_groups_made(), made, "views {views}: later frames at one size make none");
            r.draw_offscreen_fx(&frame, Some((&mut chain, &u)), 80, 40).unwrap();
            assert!(chain.bind_groups_made() > made, "views {views}: a new size makes new ones");
        }
        r.set_view_formats(true);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn unchanged_uniforms_are_not_written() {
        serial_on_gl();
        let (device, queue, frame, mut u) = fx_bench();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 16.0);
        let views = views_supported();
        r.set_view_formats(views);
        let shaders = lightning().compile().unwrap();
        let with_layout = shaders.iter().filter(|s| crate::render_fx::uniform_layout(&s.module).is_some()).count() as u64;
        assert!(with_layout > 0);
        let mut chain = lightning_chain(&device, format, views);
        r.draw_offscreen_fx(&frame, Some((&mut chain, &u)), 96, 48).unwrap();
        assert_eq!(chain.uniform_writes(), with_layout, "the first frame writes every pass");
        r.draw_offscreen_fx(&frame, Some((&mut chain, &u)), 96, 48).unwrap();
        assert_eq!(chain.uniform_writes(), with_layout, "the same uniforms write nothing");
        u.time += 0.5;
        r.draw_offscreen_fx(&frame, Some((&mut chain, &u)), 96, 48).unwrap();
        assert_eq!(chain.uniform_writes(), with_layout * 2, "a new time writes every pass with a layout");
    }

    #[cfg(not(target_os = "macos"))]
    /// A frame of the same scene whose passes pack the bytes they packed last time shows what
    /// the window shows: the chain says so (`skip_if_still`), and a changed `time`, a new size
    /// or a picture a screenshot drew into the frame texture says no.
    #[test]
    fn a_still_effect_frame_is_not_drawn() {
        serial_on_gl();
        let (device, queue, frame, mut u) = fx_bench();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 16.0);
        let views = views_supported();
        r.set_view_formats(views);
        let twin = [format.remove_srgb_suffix()];
        let window = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: 96, height: 48, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: if views { &twin } else { &[] },
        });
        let out = if views { window.create_view(&wgpu::TextureViewDescriptor { format: Some(format.remove_srgb_suffix()), ..Default::default() }) } else { window.create_view(&Default::default()) };
        let mut chain = lightning_chain(&device, format, views);
        assert!(!chain.skip_if_still(&u, (96, 48), true), "a chain that never ran has drawn nothing");
        r.draw_fx_for(&frame, &mut chain, &u, &out, 96, 48, false, None).unwrap();
        assert!(chain.skip_if_still(&u, (96, 48), true), "the same bytes show the same window");
        assert_eq!(chain.skips(), 1);
        u.time += 0.033;
        assert!(!chain.skip_if_still(&u, (96, 48), true), "a new time draws");
        assert_eq!(chain.skips(), 1);
        r.draw_fx_for(&frame, &mut chain, &u, &out, 96, 48, true, None).unwrap();
        assert!(chain.skip_if_still(&u, (96, 48), true));
        assert!(!chain.skip_if_still(&u, (96, 48), false), "the caller's scene changed");
        assert!(!chain.skip_if_still(&u, (80, 40), true), "another size draws");
        // A screenshot fills the frame texture with something else.
        r.draw_offscreen_fx(&frame, Some((&mut chain, &u)), 96, 48).unwrap();
        assert!(!chain.skip_if_still(&u, (96, 48), true), "the window's picture is gone");
        assert_eq!(chain.skips(), 2);
    }

    #[cfg(not(target_os = "macos"))]
    /// Ten animation frames through one chain, with its kept bind groups and skipped writes,
    /// give the bytes a fresh chain gives each frame.
    #[test]
    fn kept_bind_groups_draw_the_same_pixels() {
        serial_on_gl();
        let (device, queue, frame, u) = fx_bench();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 16.0);
        for views in view_legs() {
            r.set_view_formats(views);
            let make = || {
                let c = test_chain(&device, format, lightning().compile().unwrap(), false).unwrap();
                if views { c } else { c.without_view_formats(&device) }
            };
            let mut kept = make();
            let mut clock = crate::render_fx::Clock::default();
            let mut u = u.clone();
            let t0 = std::time::Instant::now();
            let cursor = crate::render_fx::Cursor { rect: [50.0, 24.0, 8.0, 12.0], color: [0.62, 0.82, 0.996, 1.0], style: crate::render_fx::style::BLOCK, visible: true };
            for i in 0..10u64 {
                // Every other frame the cursor holds still, so the kept buffers see both a change and none.
                let c = crate::render_fx::Cursor { rect: [50.0 + (i / 2) as f32, 24.0, 8.0, 12.0], ..cursor };
                clock.frame(&mut u, t0 + std::time::Duration::from_millis(33 * i), (96, 48), Some(c), true);
                let a = r.draw_offscreen_fx(&frame, Some((&mut kept, &u)), 96, 48).unwrap();
                let mut fresh = make();
                let b = r.draw_offscreen_fx(&frame, Some((&mut fresh, &u)), 96, 48).unwrap();
                assert!(a == b, "views {views}: frame {i} differs");
            }
        }
        r.set_view_formats(true);
    }

    #[cfg(not(target_os = "macos"))]
    /// OpenGL has no second view of a texture, so the chain copies the frame into plain textures
    /// and back (`without_view_formats`). Every built-in effect must give the same pixels both
    /// ways, so an effect looks the same on OpenGL as on Vulkan, Metal and DirectX.
    #[test]
    fn effects_look_the_same_without_view_formats() {
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 16.0);
        let (w, h) = (96u32, 48u32);
        let frame = Frame {
            clear: rgba(rgb(20, 22, 30), 1.0),
            fade: 1.0,
            quads: vec![Quad { rect: Rect { x: 0.0, y: 0.0, w: 40.0, h: 20.0 }, color: rgba(rgb(200, 40, 10), 1.0) }, Quad { rect: Rect { x: 50.0, y: 24.0, w: 8.0, h: 12.0 }, color: rgba(rgb(158, 209, 254), 1.0) }],
            ..Default::default()
        };
        let mut u = crate::render_fx::Uniforms { resolution: [w as f32, h as f32, 1.0], ..Default::default() };
        let mut clock = crate::render_fx::Clock::default();
        let cursor = crate::render_fx::Cursor { rect: [50.0, 24.0, 8.0, 12.0], color: [0.62, 0.82, 0.996, 1.0], style: crate::render_fx::style::BLOCK, visible: true };
        clock.frame(&mut u, std::time::Instant::now(), (w, h), Some(cursor), true);
        let mut bad = Vec::new();
        let views = views_supported();
        if !views {
            eprintln!("this backend has no view formats: running the plain path only, nothing to compare it with");
        }
        for p in crate::render_fx::discover(None).0 {
            for keep in [false, true] {
                let mut plain = crate::render_fx_gpu::Chain::new(&device, format, p.compile().unwrap(), keep).unwrap().without_view_formats(&device);
                assert!(!plain.wants_raw_out());
                r.set_view_formats(false);
                let b = r.draw_offscreen_fx(&frame, Some((&mut plain, &u)), w, h).unwrap();
                if !views {
                    // Nothing to compare with here: at least the picture is not one flat color.
                    if b.chunks(4).all(|px| px == &b[..4]) {
                        bad.push(format!("{} (keep alpha {keep}): the plain chain drew one flat color", p.id));
                    }
                    continue;
                }
                r.set_view_formats(true);
                let mut with = crate::render_fx_gpu::Chain::new(&device, format, p.compile().unwrap(), keep).unwrap();
                assert!(with.wants_raw_out());
                let a = r.draw_offscreen_fx(&frame, Some((&mut with, &u)), w, h).unwrap();
                let worst = a.iter().zip(&b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
                if worst > 1 {
                    bad.push(format!("{} (keep alpha {keep}): a channel differs by {worst}", p.id));
                }
            }
        }
        r.set_view_formats(views);
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn draws_quads_and_text_offscreen() {
        let (device, queue) = device();
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let mut r = test_renderer(&device, &queue, format, "Cascadia Mono", 24.0);
        assert!(r.cell.0 > 5.0 && r.cell.1 > 10.0, "{:?}", r.cell);
        let (w, h) = (64u32, 32u32);
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let frame = Frame {
            clear: rgba(rgb(0, 0, 0), 1.0),
            fade: 1.0,
            quads: vec![Quad { rect: Rect { x: 0.0, y: 0.0, w: 32.0, h: 32.0 }, color: rgba(rgb(255, 0, 0), 1.0) }],
            images_below: vec![],
            images: vec![],
            rows: vec![TextRow {
                x: 36.0,
                y: 0.0,
                spans: vec![Span { text: "\u{2588}".into(), color: rgb(255, 255, 255), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false }].into(),
                clip: Rect { x: 32.0, y: 0.0, w: 32.0, h: 32.0 },
                scale: 1.0,
                face: crate::render::DEFAULT_FACE,
                gain: 1.0,
            }],
            glyphs: vec![],
            images_over: vec![],
            overlay: vec![],
            underlines: vec![],
            strikes: vec![],
            gap_underlines: false,
            popups: vec![],
            scrollbars: vec![],
            backgrounds: vec![],
            face_heights: vec![],
            fx: None,
            hdr: Default::default(),
            pending: Default::default(),
            layouts_out: None,
        };
        r.draw(&frame, &view, w, h).unwrap();
        let px = read(&device, &queue, &tex, w, h);
        let at = |x: u32, y: u32| &px[((y * w + x) * 4) as usize..((y * w + x) * 4 + 3) as usize];
        assert_eq!(at(4, 4), &[255, 0, 0]);
        let white = (32..64).flat_map(|x| (0..32).map(move |y| (x, y))).any(|(x, y)| at(x, y)[0] > 200 && at(x, y)[2] > 200);
        assert!(white, "no text pixels drawn");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn underlines_break_around_glyph_ink() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 24.0);
        let (cw, ch) = r.cell;
        // Rows copy out in 256-byte multiples: 64 pixels.
        let (w, h) = (((cw * 3.0).ceil() as u32 + 2).next_multiple_of(64), ch.ceil() as u32 + 2);
        let tex = target(&device, w, h);
        let view = tex.create_view(&Default::default());
        let y = (ch / 2.0).floor();
        let red = rgba(rgb(255, 0, 0), 1.0);
        let frame = |gap: bool| Frame {
            clear: rgba(rgb(0, 0, 0), 1.0),
            rows: vec![TextRow {
                x: 0.0,
                y: 0.0,
                spans: vec![Span { text: " \u{2588} ".into(), color: rgb(255, 255, 255), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false }].into(),
                clip: Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 },
                scale: 1.0,
                face: crate::render::DEFAULT_FACE,
                gain: 1.0,
            }],
            underlines: vec![Quad { rect: Rect { x: 0.0, y, w: cw * 3.0, h: 1.0 }, color: red }],
            strikes: vec![Quad { rect: Rect { x: 0.0, y: y + 2.0, w: cw * 3.0, h: 1.0 }, color: red }],
            gap_underlines: gap,
            ..Default::default()
        };
        let look = |r: &mut Renderer, f: &Frame| {
            r.draw(f, &view, w, h).unwrap();
            let px = read(&device, &queue, &tex, w, h);
            let at = move |x: f32, y: f32| px[((y as u32 * w + x as u32) * 4) as usize..((y as u32 * w + x as u32) * 4 + 3) as usize].to_vec();
            (at(cw * 0.5, y), at(cw * 1.5, y), at(cw * 2.5, y), at(cw * 1.5, y + 2.0))
        };
        // Gaps on: the block's columns are text, the cells either side carry the line, and the
        // strikethrough crosses the block whole.
        let (left, mid, right, strike) = look(&mut r, &frame(true));
        assert_eq!((left, right), (vec![255, 0, 0], vec![255, 0, 0]));
        assert_eq!(mid, vec![255, 255, 255], "the underline breaks around the ink");
        assert_eq!(strike, vec![255, 0, 0], "strikethrough never breaks");
        // SolidUnderlines: whole.
        let (_, mid, _, _) = look(&mut r, &frame(false));
        assert_eq!(mid, vec![255, 0, 0]);
    }

    #[cfg(not(target_os = "macos"))]
    /// A stroke gaps around the glyphs of its own line: every piece of the line counts (a
    /// non-ASCII character splits a line into rows), and a badge's rows, drawn behind the text,
    /// never cut a pane's underline.
    #[test]
    fn underline_gaps_use_the_whole_line_and_never_a_badge() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 24.0);
        let (cw, ch) = r.cell;
        let (w, h) = (((cw * 3.0).ceil() as u32 + 2).next_multiple_of(64), ch.ceil() as u32 + 2);
        let tex = target(&device, w, h);
        let view = tex.create_view(&Default::default());
        let y = (ch / 2.0).floor();
        let red = rgba(rgb(255, 0, 0), 1.0);
        let clip = Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
        let span = |text: &str, badge: bool| Span { text: text.into(), color: rgb(255, 255, 255), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        let row = |x: f32, text: &str, badge: bool| TextRow { x, y: 0.0, spans: vec![span(text, badge)].into(), clip, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 };
        let frame = |rows: Vec<TextRow>| Frame {
            clear: rgba(rgb(0, 0, 0), 1.0),
            rows,
            underlines: vec![Quad { rect: Rect { x: 0.0, y, w: cw * 3.0, h: 1.0 }, color: red }],
            gap_underlines: true,
            ..Default::default()
        };
        let mid = |r: &mut Renderer, f: &Frame, col: f32| {
            r.draw(f, &view, w, h).unwrap();
            let px = read(&device, &queue, &tex, w, h);
            let i = ((y as u32 * w + (cw * col) as u32) * 4) as usize;
            px[i..i + 3].to_vec()
        };
        // A blank first piece, then the block two cells in as its own row: the third cell gaps.
        let f = frame(vec![row(0.0, " ", false), row(cw * 2.0, "\u{2588}", false)]);
        assert_eq!(mid(&mut r, &f, 2.5), vec![255, 255, 255], "ink in a later piece of the line gaps the stroke");
        assert_eq!(mid(&mut r, &f, 0.5), vec![255, 0, 0], "the blank cell keeps its line");
        // A badge row with a full block over the pane's line: the pane's underline stays whole.
        let f = frame(vec![row(0.0, "\u{2588}\u{2588}\u{2588}", true), row(0.0, " ", false)]);
        assert_eq!(mid(&mut r, &f, 1.5), vec![255, 0, 0], "badge ink never cuts a pane underline");
    }

    /// A span of terminal text in `mask` mode (0 smooth, 1 aliased, 2 thin strokes).
    fn masked(text: &str, bold: bool, mask: u8) -> Span {
        Span { text: text.into(), color: rgb(255, 255, 255), bold, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: bold, ligatures: 0, mask, font: 0, hdr: false }
    }

    #[cfg(not(target_os = "macos"))]
    /// Draws one row of `spans` in `face` at (4, 4) on black and reads the target back.
    fn shoot(r: &mut Renderer, device: &wgpu::Device, queue: &wgpu::Queue, face: u16, spans: Vec<Span>, (w, h): (u32, u32)) -> Vec<u8> {
        let tex = target(device, w, h);
        let view = tex.create_view(&Default::default());
        let row = TextRow { x: 4.0, y: 4.0, spans: spans.into(), clip: Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 }, scale: 1.0, face, gain: 1.0 };
        let frame = Frame { clear: rgba(rgb(0, 0, 0), 1.0), rows: vec![row], ..Default::default() };
        r.draw(&frame, &view, w, h).unwrap();
        read(device, queue, &tex, w, h)
    }

    #[cfg(not(target_os = "macos"))]
    /// The distinct red levels of a readback, sorted.
    fn levels(px: &[u8]) -> Vec<u8> {
        let mut v: Vec<u8> = px.chunks(4).map(|p| p[0]).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    #[cfg(not(target_os = "macos"))]
    /// Step 1 of 13n Task 5 (the live check, headless: an offscreen draw, no window): does text
    /// come out smoothed today, and does an Aliased span draw exactly two alpha levels with the
    /// vendored glyphon filter in place? Run with `-- --nocapture` for the ledger line.
    #[test]
    fn antialias_check_on_this_machine() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        if !r.has_family("Consolas") {
            println!("skip: Consolas is not installed");
            return;
        }
        let face = r.face(&key("Consolas", 16.0, 1.0, 1.0));
        let size = (64u32, 40u32);
        let smooth = levels(&shoot(&mut r, &device, &queue, face, vec![masked("W", false, 0)], size));
        println!("AA TODAY: distinct alpha levels={}", smooth.len());
        assert!(smooth.len() > 2, "an unfiltered span is smoothed: {smooth:?}");
        let aliased = levels(&shoot(&mut r, &device, &queue, face, vec![masked("W", false, 1)], size));
        assert_eq!(aliased, vec![0, 255], "an Aliased span has no partial coverage");
        // Thin strokes square the coverage: still smoothed, but lighter.
        let sum = |px: &[u8]| px.chunks(4).map(|p| p[0] as u32).sum::<u32>();
        let plain = shoot(&mut r, &device, &queue, face, vec![masked("W", false, 0)], size);
        let thin = shoot(&mut r, &device, &queue, face, vec![masked("W", false, 2)], size);
        assert!(levels(&thin).len() > 2 && sum(&thin) < sum(&plain), "thin {} plain {}", sum(&thin), sum(&plain));
    }

    #[cfg(not(target_os = "macos"))]
    /// The 13m-o review ruling: a glyph atlas that grows re-rasterizes every cached glyph, and
    /// the re-rasterized masks must go through the filter too. glyphon evicts the glyphs not in
    /// use before it grows, so the aliased and thin "W"s are in the growth frame itself: they are
    /// in use when the atlas grows, and their pixels in that frame are the re-rasterized masks.
    #[test]
    fn aliased_masks_survive_atlas_growth() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        if !r.has_family("Consolas") {
            println!("skip: Consolas is not installed");
            return;
        }
        let Some(cjk) = ["Microsoft YaHei", "Yu Gothic", "MS Gothic", "SimSun", "Malgun Gothic"].into_iter().find(|f| r.has_family(f)) else {
            println!("skip: no CJK family is installed");
            return;
        };
        let face = r.face(&key("Consolas", 16.0, 1.0, 1.0));
        let size = (64u32, 40u32);
        let both = |r: &mut Renderer| {
            (
                shoot(r, &device, &queue, face, vec![masked("W", false, 1)], size),
                shoot(r, &device, &queue, face, vec![masked("W", false, 2)], size),
            )
        };
        let (aliased, thin) = both(&mut r);
        assert_eq!(levels(&aliased), vec![0, 255]);
        let before = r.atlas().mask_size();
        // Enough distinct large glyphs to pass the atlas's initial size: a screen of ideographs,
        // with the aliased and thin "W"s drawn in the same frame, in the free right-hand strip (48
        // columns of 64 pixels leave it clear even for a family whose ideographs run wide).
        let big = r.face(&key(cjk, 64.0, 1.0, 1.0));
        let (bw, bh) = (3584u32, 3584u32);
        let clip = Rect { x: 0.0, y: 0.0, w: bw as f32, h: bh as f32 };
        let ideographs: Vec<TextRow> = (0..56u32)
            .map(|i| TextRow {
                x: 0.0,
                y: (i * 64) as f32,
                spans: vec![masked(&(0..48u32).filter_map(|j| char::from_u32(0x4e00 + i * 56 + j)).collect::<String>(), false, 0)].into(),
                clip,
                scale: 1.0,
                face: big,
                gain: 1.0,
            })
            .collect();
        // The same rows `shoot` draws, moved 3456 right so their 64 by 40 crops are comparable, and
        // first in the frame: they are prepared (in use) before the ideographs make the atlas grow.
        let mut rows: Vec<TextRow> = [(100.0, 1u8), (300.0, 2u8)].into_iter().map(|(y, mask)| TextRow { x: 3460.0, y, spans: vec![masked("W", false, mask)].into(), clip, scale: 1.0, face, gain: 1.0 }).collect();
        rows.extend(ideographs);
        let tex = target(&device, bw, bh);
        let view = tex.create_view(&Default::default());
        r.draw(&Frame { clear: rgba(rgb(0, 0, 0), 1.0), rows, ..Default::default() }, &view, bw, bh).unwrap();
        let after = r.atlas().mask_size();
        assert!(after > before, "the mask atlas grew: {before} to {after}");
        let px = read(&device, &queue, &tex, bw, bh);
        let crop = |top: u32| -> Vec<u8> {
            (0..size.1).flat_map(|y| px[(((top + y) * bw + 3456) * 4) as usize..(((top + y) * bw + 3456 + size.0) * 4) as usize].to_vec()).collect()
        };
        assert_eq!(levels(&crop(96)), vec![0, 255], "an aliased glyph in use while the atlas grew is still filtered");
        assert_eq!(crop(96), aliased, "its re-rasterized mask equals the first draw's");
        assert_eq!(crop(296), thin, "and so does the thin one");
        let (aliased2, thin2) = both(&mut r);
        assert_eq!(aliased2, aliased);
        assert_eq!(thin2, thin);
    }

    #[test]
    fn custom_glyph_ids_split_by_scale() {
        let mut ids = CustomIds::default();
        let a = ids.id('\u{2500}', 1.0).unwrap();
        assert_eq!(ids.id('\u{2500}', 1.0), Some(a), "one id per character and scale");
        let b = ids.id('\u{2500}', 2.0).unwrap();
        let c = ids.id('\u{2502}', 1.0).unwrap();
        assert!(a != b && a != c && b != c, "{a} {b} {c}");
        assert_eq!(ids.get(a), Some(('\u{2500}', 1.0)));
        assert_eq!(ids.get(b), Some(('\u{2500}', 2.0)));
        assert_eq!(ids.get(c), Some(('\u{2502}', 1.0)));
        assert_eq!(ids.get(60000), None);
        // A table that fills up hands out nothing more instead of reusing an id.
        let mut seen = std::collections::HashSet::new();
        for n in 0..70_000u32 {
            let scale = 1.0 + n as f32 * 0.001;
            match ids.id('\u{2500}', scale) {
                Some(id) => assert!(seen.insert(id) || n < 3, "id {id} reused"),
                None => {
                    assert!(n > 60_000, "full too early: {n}");
                    return;
                }
            }
        }
        panic!("the table never filled");
    }

    #[cfg(not(target_os = "macos"))]
    /// Lines of three fractional-width cells meet with no gap, and the second draw (a new scale
    /// and a new size) is a new mask, not the first one scaled.
    #[test]
    fn box_glyphs_draw_edge_to_edge_offscreen() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        let (w, h) = (64u32, 24u32);
        let tex = target(&device, w, h);
        let view = tex.create_view(&Default::default());
        let clip = Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
        let cw = 9.4_f32;
        let glyphs = |c: char| -> Vec<crate::scene::CellGlyph> { (0..3).map(|i| crate::scene::CellGlyph { c, rect: Rect { x: i as f32 * cw, y: 0.0, w: cw, h: 19.0 }, color: rgb(255, 255, 255), face: 0, clip }).collect() };
        let frame = Frame { clear: rgba(rgb(0, 0, 0), 1.0), glyphs: glyphs('\u{2500}'), ..Default::default() };
        r.draw(&frame, &view, w, h).unwrap();
        let px = read(&device, &queue, &tex, w, h);
        let red = |x: u32, y: u32| px[((y * w + x) * 4) as usize];
        let rows: Vec<u32> = (0..h).filter(|&y| red(0, y) > 200).collect();
        assert_eq!(rows, vec![9], "one pixel row, at the center of 19");
        assert!((0..28).all(|x| red(x, 9) == 255), "no gap between the cells: {:?}", (0..30).map(|x| red(x, 9)).collect::<Vec<_>>());
        assert_eq!(red(28, 9), 0, "the line ends at the third cell's right edge");
        // A block fills the cell and nothing else.
        let frame = Frame { clear: rgba(rgb(0, 0, 0), 1.0), glyphs: glyphs('\u{2588}'), ..Default::default() };
        r.draw(&frame, &view, w, h).unwrap();
        let px = read(&device, &queue, &tex, w, h);
        let red = |x: u32, y: u32| px[((y * w + x) * 4) as usize];
        assert!((0..28).all(|x| (0..19).all(|y| red(x, y) == 255)));
        assert_eq!((red(28, 5), red(5, 19)), (0, 0));
    }

    #[cfg(not(target_os = "macos"))]
    /// A glyph's clip trims it: a popup that cut a cell leaves the rest drawn and the rest dark.
    #[test]
    fn box_glyph_clip_trims_the_mask() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        let (w, h) = (64u32, 24u32);
        let tex = target(&device, w, h);
        let view = tex.create_view(&Default::default());
        let cell = Rect { x: 0.0, y: 0.0, w: 20.0, h: 20.0 };
        let glyph = |clip: Rect| crate::scene::CellGlyph { c: '\u{2588}', rect: cell, color: rgb(255, 255, 255), face: 0, clip };
        let frame = Frame { clear: rgba(rgb(0, 0, 0), 1.0), glyphs: vec![glyph(Rect { x: 0.0, y: 0.0, w: 8.0, h: 20.0 }), glyph(Rect { x: 14.0, y: 0.0, w: 6.0, h: 20.0 })], ..Default::default() };
        r.draw(&frame, &view, w, h).unwrap();
        let px = read(&device, &queue, &tex, w, h);
        let row: Vec<u8> = (0..24).map(|x| px[((5 * w + x) * 4) as usize]).collect();
        let want: Vec<u8> = (0..24).map(|x| if x < 8 || (14..20).contains(&x) { 255 } else { 0 }).collect();
        assert_eq!(row, want);
    }

    #[cfg(not(target_os = "macos"))]
    /// A box mask re-rasterized after the atlas grew is the mask it was before (glyphon panics when
    /// a re-rasterization differs in size, and a stale mask would show as a broken line).
    #[test]
    fn box_mask_is_stable_across_atlas_growth() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        let Some(cjk) = ["Microsoft YaHei", "Yu Gothic", "MS Gothic", "SimSun", "Malgun Gothic"].into_iter().find(|f| r.has_family(f)) else {
            println!("skip: no CJK family is installed");
            return;
        };
        let (w, h) = (64u32, 24u32);
        let clip = Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32 };
        let line = |r: &mut Renderer| {
            let tex = target(&device, w, h);
            let view = tex.create_view(&Default::default());
            let glyphs = vec![crate::scene::CellGlyph { c: '\u{256D}', rect: Rect { x: 2.0, y: 2.0, w: 10.0, h: 19.0 }, color: rgb(255, 255, 255), face: 0, clip }];
            r.draw(&Frame { clear: rgba(rgb(0, 0, 0), 1.0), glyphs, ..Default::default() }, &view, w, h).unwrap();
            read(&device, &queue, &tex, w, h)
        };
        let before_px = line(&mut r);
        assert!(before_px.chunks(4).any(|p| p[0] > 200), "the arc drew");
        let before = r.atlas().mask_size();
        let big = r.face(&key(cjk, 64.0, 1.0, 1.0));
        let (bw, bh) = (3584u32, 3584u32);
        let rows: Vec<TextRow> = (0..56u32)
            .map(|i| TextRow {
                x: 0.0,
                y: (i * 64) as f32,
                spans: vec![masked(&(0..56u32).filter_map(|j| char::from_u32(0x4e00 + i * 56 + j)).collect::<String>(), false, 0)].into(),
                clip: Rect { x: 0.0, y: 0.0, w: bw as f32, h: bh as f32 },
                scale: 1.0,
                face: big,
                gain: 1.0,
            })
            .collect();
        let tex = target(&device, bw, bh);
        let view = tex.create_view(&Default::default());
        r.draw(&Frame { clear: rgba(rgb(0, 0, 0), 1.0), rows, ..Default::default() }, &view, bw, bh).unwrap();
        assert!(r.atlas().mask_size() > before, "the mask atlas grew");
        assert_eq!(line(&mut r), before_px, "the arc is the same after the atlas grew");
    }

    /// iTerm2 shifts the second copy of fake bold by `antiAliasedShift` when anti-aliased (0.5 pt
    /// on a Retina-class scale, else 0) and by one pixel when not (`iTermTextDrawingHelper.m:2340`).
    #[test]
    fn double_strike_follows_the_anti_alias_setting() {
        let mut r = font_renderer("Cascadia Mono", 16.0);
        let Some(family) = family_without_bold(&r) else {
            println!("skip: every installed family has a bold face");
            return;
        };
        let plain = r.face(&key(&family, 20.0, 1.0, 1.0));
        assert_eq!(r.face_bold(plain), None);
        let row = |mask: u8| TextRow { x: 10.0, y: 0.0, spans: vec![masked("W", true, mask)].into(), clip: Rect { x: 0.0, y: 0.0, w: 100.0, h: 40.0 }, scale: 1.0, face: plain, gain: 1.0 };
        let shift = |r: &Renderer, mask: u8| r.double_strikes(&[row(mask)]).iter().map(|d| d.x - 10.0).collect::<Vec<f32>>();
        assert_eq!(shift(&r, 1), vec![1.0], "aliased: one pixel");
        assert_eq!(shift(&r, 0), vec![0.0], "anti-aliased at 1x: the copy lands in place");
        assert_eq!(shift(&r, 2), vec![0.0], "thin strokes are anti-aliased");
        r.scale = 2.0;
        assert_eq!(shift(&r, 0), vec![1.0], "anti-aliased on a Retina-class scale: 0.5 pt");
        assert_eq!(shift(&r, 1), vec![1.0]);
        // A row that mixes an aliased and an anti-aliased bold span strikes each at its own shift.
        r.scale = 1.0;
        let mixed = TextRow { spans: vec![masked("W", true, 0), masked("W", true, 1)].into(), ..row(0) };
        let copies = r.double_strikes(&[mixed]);
        assert_eq!(copies.iter().map(|d| d.x - 10.0).collect::<Vec<f32>>(), vec![0.0, 1.0]);
        // Each copy carries only its own spans; the other is blank advance.
        assert_eq!(copies[0].spans.iter().map(|s| s.text.trim().is_empty()).collect::<Vec<_>>(), vec![false, true]);
        assert_eq!(copies[1].spans.iter().map(|s| s.text.trim().is_empty()).collect::<Vec<_>>(), vec![true, false]);
    }

    /// 13n final 5: the vendored glyphon README keeps no emoji (the repo's writing rule).
    #[test]
    fn the_vendored_glyphon_readme_is_ascii() {
        let readme = include_str!("../crates/glyphon/README.md");
        assert!(readme.is_ascii(), "{:?}", readme.lines().find(|l| !l.is_ascii()));
    }

    /// 13n final 5: past the face cap a new key borrows the nearest SIZE of the same face (same
    /// fonts, switches and table), and a key that matches none draws in the default face instead
    /// of another profile's Special Exceptions or switches.
    #[test]
    fn the_face_cap_never_borrows_another_profiles_switches() {
        let mut r = font_renderer("Cascadia Mono", 16.0);
        let a = r.face(&key("Cascadia Mono", 20.0, 1.0, 1.0));
        let table = std::sync::Arc::<str>::from(r#"{"entries":[{"start":57344,"count":16,"fontName":"Consolas"}],"version":2}"#);
        let with_table = r.face(&FaceKey { table: Some(table.clone()), ..key("Cascadia Mono", 30.0, 1.0, 1.0) });
        assert_ne!(a, with_table);
        r.face_cap = r.faces.len();
        // Another size of A's face: the nearest size of the same face.
        assert_eq!(r.face(&key("Cascadia Mono", 21.0, 1.0, 1.0)), a);
        assert_eq!(r.face(&FaceKey { table: Some(table.clone()), ..key("Cascadia Mono", 29.0, 1.0, 1.0) }), with_table, "and the table's face for the table's key");
        // Switches or a table no face has: the default face, not the family's nearest size.
        let no_bold = FaceKey { use_bold: false, ..key("Cascadia Mono", 30.0, 1.0, 1.0) };
        assert_eq!(r.face(&no_bold), DEFAULT_FACE, "a face with other switches is never borrowed");
        let other_table = FaceKey { table: Some(std::sync::Arc::from(r#"{"entries":[{"start":57344,"count":16,"fontName":"Meiryo"}],"version":2}"#)), ..key("Cascadia Mono", 30.0, 1.0, 1.0) };
        assert_eq!(r.face(&other_table), DEFAULT_FACE, "nor another table");
        assert!(r.capped);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn scrolled_rows_are_not_shaped_again() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        let lines: Vec<String> = (0..21).map(|i| format!("row number {i} {}", "ab".repeat(i % 5 + 1))).collect();
        let frame_of = |from: usize| {
            let mut f = Frame::default();
            for (slot, text) in lines[from..from + 20].iter().enumerate() {
                f.rows.push(TextRow { x: 10.0, y: slot as f32 * 20.0, spans: vec![masked(text, false, 0)].into(), clip: Rect { x: 0.0, y: 0.0, w: 400.0, h: 400.0 }, scale: 1.0, face: DEFAULT_FACE, gain: 1.0 });
            }
            f
        };
        r.draw_offscreen(&frame_of(0), 400, 400).unwrap();
        let before = r.shapes;
        let scrolled = r.draw_offscreen(&frame_of(1), 400, 400).unwrap();
        assert!(r.shapes - before <= 1, "a scroll shapes only the new row, not {}", r.shapes - before);
        let mut fresh = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        assert!(fresh.draw_offscreen(&frame_of(1), 400, 400).unwrap() == scrolled, "reused rows draw the same pixels as shaped ones");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn identical_rows_in_one_frame_both_draw() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        let mut f = Frame::default();
        for y in [0.0, 30.0] {
            f.rows.push(TextRow { x: 10.0, y, spans: vec![masked("same", false, 0)].into(), clip: Rect { x: 0.0, y: 0.0, w: 400.0, h: 100.0 }, scale: 1.0, face: DEFAULT_FACE, gain: 1.0 });
        }
        r.draw_offscreen(&f, 200, 100).unwrap();
        r.draw_offscreen(&f, 200, 100).unwrap();
        assert_eq!(r.buffers.len(), 2);
        let after = r.shapes;
        r.draw_offscreen(&f, 200, 100).unwrap();
        assert_eq!(r.shapes, after, "an unchanged frame shapes nothing");
    }

    /// 13n final 5: a row that mixes ligature levels keeps its own slot (its first run); the other
    /// runs follow every frame row, so the slots after it are not reshaped when a split appears.
    #[test]
    fn split_levels_keeps_every_frame_row_in_its_slot() {
        let r = font_renderer("Cascadia Mono", 16.0);
        let level = |text: &str, ligatures: u8| Span { ligatures, ..masked(text, false, 0) };
        let row = |y: f32, spans: Vec<Span>| TextRow { x: 10.0, y, spans: spans.into(), clip: Rect { x: 0.0, y: 0.0, w: 400.0, h: 100.0 }, scale: 1.0, face: DEFAULT_FACE, gain: 1.0 };
        let rows = vec![row(0.0, vec![level("ab", 0), level("->", 2)]), row(20.0, vec![level("cd", 0)]), row(40.0, vec![level("e", 0), level("=>", 2), level("f", 0)])];
        let out = r.split_levels(&rows);
        assert_eq!(out.len(), 6, "three rows and three extra runs");
        assert_eq!(out[..3].iter().map(|o| o.y).collect::<Vec<_>>(), vec![0.0, 20.0, 40.0], "the frame rows keep their slots");
        assert_eq!(out[..3].iter().map(|o| o.spans.len()).collect::<Vec<_>>(), vec![1, 1, 1], "each slot holds the row's first run");
        assert_eq!(out[1].spans[0].text, "cd");
        let extras: Vec<(f32, f32, &str)> = out[3..].iter().map(|o| (o.x, o.y, o.spans[0].text.as_str())).collect();
        let cw = r.face_cell(DEFAULT_FACE).0;
        assert_eq!(extras, vec![(10.0 + 2.0 * cw, 0.0, "->"), (10.0 + cw, 40.0, "=>"), (10.0 + 3.0 * cw, 40.0, "f")], "the later runs sit at their cells, in row order");
    }

    #[cfg(not(target_os = "macos"))]
    fn target(device: &wgpu::Device, w: u32, h: u32) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    }

    #[cfg(not(target_os = "macos"))]
    fn picture(key: u64) -> crate::scene::ImageQuad {
        // Two pixels: red, then blue.
        let px = vec![255, 0, 0, 255, 0, 0, 255, 255];
        crate::scene::ImageQuad {
            rect: Rect { x: 0.0, y: 0.0, w: 32.0, h: 16.0 },
            uv: [0.0, 0.0, 1.0, 1.0],
            key: (key, 0),
            pixels: std::sync::Arc::new(px),
            size: (2, 1),
            repeat: false,
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn draws_an_image_offscreen() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        // Readback rows must be a multiple of 256 bytes: 64 px wide.
        let tex = target(&device, 64, 16);
        let view = tex.create_view(&Default::default());
        let frame = Frame { clear: rgba(rgb(0, 0, 0), 1.0), images: vec![picture(1)], ..Default::default() };
        r.draw(&frame, &view, 64, 16).unwrap();
        let px = read(&device, &queue, &tex, 64, 16);
        let at = |x: u32, y: u32| &px[((y * 64 + x) * 4) as usize..((y * 64 + x) * 4 + 3) as usize];
        assert!(at(2, 8)[0] > 200 && at(2, 8)[2] < 50, "{:?}", at(2, 8));
        assert!(at(29, 8)[2] > 200 && at(29, 8)[0] < 50, "{:?}", at(29, 8));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn textures_upload_once() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        let tex = target(&device, 32, 16);
        let view = tex.create_view(&Default::default());
        let frame = Frame { images: (0..100).map(picture).collect(), ..Default::default() };
        r.draw(&frame, &view, 32, 16).unwrap();
        r.draw(&frame, &view, 32, 16).unwrap();
        assert_eq!(r.uploads(), 100);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn oversized_images_are_skipped() {
        let (device, queue) = device();
        let mut r = test_renderer(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb, "Cascadia Mono", 16.0);
        let tex = target(&device, 64, 16);
        let view = tex.create_view(&Default::default());
        let wide = crate::scene::ImageQuad { size: (9000, 1), pixels: std::sync::Arc::new(vec![0; 9000 * 4]), ..picture(5) };
        let frame = Frame { images: vec![wide], ..Default::default() };
        r.draw(&frame, &view, 64, 16).unwrap();
        assert_eq!(r.uploads(), 0);
    }

    #[test]
    fn width_cache_is_capped_by_bytes() {
        let mut c = WidthCache::default();
        let long = "x".repeat(WIDTH_CACHE_LONGEST + 1);
        c.insert(&long, 1, 5.0);
        assert_eq!(c.get(&long, 1), None, "a long run is not kept");
        assert_eq!(c.bytes, 0);
        c.insert("ab", 1, 2.0);
        c.insert("ab", 1, 2.0);
        assert_eq!((c.get("ab", 1), c.get("ab", 2), c.bytes), (Some(2.0), None, 2));
        let run = "y".repeat(WIDTH_CACHE_LONGEST);
        for i in 0..WIDTH_CACHE_BYTES / WIDTH_CACHE_LONGEST + 1 {
            c.insert(&run, i as u32, 1.0);
            assert!(c.bytes <= WIDTH_CACHE_BYTES);
        }
        assert_eq!(c.get("ab", 1), None, "past the cap the cache starts over");
    }
}

/// NaturalWidthComplexScripts (iTerm2 89ed9c888 and its group): what the renderer and the scene
/// draw for complex-script words, with the setting on and off.
#[cfg(test)]
pub(crate) mod natural_tests {
    use super::*;
    use crate::layout::Rect;
    use crate::scene::rgba;
    use crate::screen::Screen;
    use alacritty_terminal::grid::Dimensions;

    /// क्या (three cells: क्, य, ा) and किनो (four: क, ि, न, ो), then ASCII.
    pub(crate) const LINE: &str = "\u{915}\u{94d}\u{92f}\u{93e} \u{915}\u{93f}\u{928}\u{94b} ab";
    pub(crate) const FIRST: &str = "\u{915}\u{94d}\u{92f}\u{93e}";
    pub(crate) const SECOND: &str = "\u{915}\u{93f}\u{928}\u{94b}";

    /// Monospace faces the three OSes ship (Linux, Windows, macOS).
    const MONOS: [&str; 3] = ["DejaVu Sans Mono", "Consolas", "Menlo"];

    pub(crate) fn renderer(on: bool) -> Renderer {
        let mut r = Renderer::cpu_only(MONOS[0], 16.0);
        if let Some(f) = MONOS.into_iter().find(|f| r.has_family(f)).filter(|f| *f != MONOS[0]) {
            r.set_fonts(f, None, 16.0, 1.0, 1.0);
        }
        r.set_natural_width(on);
        r
    }

    pub(crate) fn prefs(r: &Renderer) -> crate::scene::DrawPrefs {
        crate::scene::DrawPrefs { natural: r.natural_words(), live: true, monospace: r.face_monospace(DEFAULT_FACE), ..Default::default() }
    }

    pub(crate) fn screen(text: &str) -> Screen {
        let mut s = Screen::new(30, 2);
        s.feed(text.as_bytes());
        s
    }

    pub(crate) fn rect(r: &Renderer, s: &Screen) -> Rect {
        let t = s.term();
        Rect { x: 0.0, y: 0.0, w: t.columns() as f32 * r.cell.0, h: t.screen_lines() as f32 * r.cell.1 }
    }

    pub(crate) fn frame(r: &Renderer, s: &Screen) -> Frame {
        frame_with(r, s, &crate::cursor_look::CursorLook::shown(true), None)
    }

    pub(crate) fn frame_with(r: &Renderer, s: &Screen, look: &crate::cursor_look::CursorLook, hl: Option<&crate::scene::Highlights>) -> Frame {
        let mut f = Frame::default();
        crate::scene::pane_with(&mut f, s, rect(r, s), r.cell, true, look, &prefs(r), hl, DEFAULT_FACE, None);
        f
    }

    pub(crate) fn prepare(r: &mut Renderer, f: &Frame) {
        let (list, up) = r.prepare(f, 1024, 256).expect("prepare");
        r.recycle(list, up);
    }

    /// The frame once its words are shaped: the first frame asks for them and its prepare
    /// shapes them, so the window draws again.
    pub(crate) fn settled(r: &mut Renderer, s: &Screen) -> Frame {
        let first = frame(r, s);
        prepare(r, &first);
        assert!(r.take_natural_resolved(), "the first frame asked for its words");
        let f = frame(r, s);
        prepare(r, &f);
        assert!(!r.take_natural_resolved(), "nothing is left to shape");
        f
    }

    /// The glyph groups the renderer drew the row holding `text` with, and the row's x.
    pub(crate) fn drawn_groups(r: &Renderer, f: &Frame, text: &str) -> (f32, Vec<crate::natural_width::Group>) {
        let i = f.rows.iter().position(|row| row.spans.iter().map(|s| s.text.as_str()).collect::<String>() == text).unwrap_or_else(|| panic!("a row draws {text:?}: {:?}", f.rows));
        let mut glyphs = Vec::new();
        for run in r.buffers[i].0.layout_runs() {
            for g in run.glyphs {
                assert_ne!(g.glyph_id, 0, "this test needs a font with Devanagari ({text:?} drew a missing glyph)");
                glyphs.push((g.start, g.x, g.w));
            }
        }
        (f.rows[i].x, crate::natural_width::groups_of(glyphs, &cells_of(text)).expect("glyphs inside the text"))
    }

    /// The byte length of each cell `text` takes (a virama rides on its consonant).
    fn cells_of(text: &str) -> Vec<u16> {
        let mut cuts: Vec<u16> = Vec::new();
        for c in text.chars() {
            if unicode_width::UnicodeWidthChar::width(c) == Some(0) && !cuts.is_empty() {
                *cuts.last_mut().unwrap() += c.len_utf8() as u16;
            } else {
                cuts.push(c.len_utf8() as u16);
            }
        }
        cuts
    }

    /// Row 0's layout as the pane at the origin was last drawn: what the mouse reads.
    pub(crate) fn layout(r: &Renderer, _drawn: &Screen) -> Option<crate::natural_width::RowLayout> {
        r.natural_words()?.0.drawn((0.0, 0.0), r.cell.0, 0).map(|l| (*l).clone())
    }

    /// Highlights with labels and a blink phase, nothing else.
    fn highlights<'a>(labels: &'a [(crate::find::Pos, String)], blink_on: bool) -> crate::scene::Highlights<'a> {
        let black = crate::palette::rgb(0, 0, 0);
        crate::scene::Highlights { matches: &[], color: black, hover: None, link: black, labels, notes: &[], dim: crate::dim::Dim::LEGACY, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: blink_on, selections: &[], command_region: None, shade: None, outline: [black; 2] }
    }

    /// The mouse's layout of row 0 is exactly what the frame drew: every laid-out word is a row
    /// of the frame at its column, and every complex-script piece of several cells is laid out.
    fn mouse_matches_screen(r: &Renderer, f: &Frame, s: &Screen) {
        let l = layout(r, s);
        let words: Vec<&crate::natural_width::Laid> = l.as_ref().map_or(Vec::new(), |l| l.words.iter().collect());
        for w in &words {
            let x = l.as_ref().unwrap().geometry.x(w.cells.start) - w.first;
            assert!(f.rows.iter().any(|row| row.spans[0].text == w.key.text && (row.x - x).abs() < 0.01), "the mouse lays out {:?} but the frame does not draw it there: {:?}", w.key.text, f.rows);
        }
        for row in f.rows.iter().filter(|row| row.y < r.cell.1 && row.spans.iter().any(|s| s.text.chars().count() > 1 && s.text.chars().any(crate::natural_width::needs_cross_cell_shaping))) {
            let text: String = row.spans.iter().map(|s| s.text.as_str()).collect();
            assert!(words.iter().any(|w| w.key.text == text), "the frame draws {text:?} at natural width but the mouse does not know it");
        }
    }

    /// R-F3c (3d08ff7c9): a find tag and a shown note's box sit where the row draws their columns.
    #[test]
    fn find_tags_and_note_boxes_follow_the_drawn_columns() {
        use crate::find::{Match, Pos};
        let mut r = renderer(true);
        let s = screen(LINE);
        settled(&mut r, &s);
        let l = layout(&r, &s).unwrap();
        let x5 = l.geometry.x(5);
        assert!((x5 - 5.0 * r.cell.0).abs() > 0.01, "column 5 (inside \u{915}\u{93f}) is off the grid here");
        // A shown note's box starts two columns after its text, where the row draws that column.
        let notes = [(Match { start: Pos { row: 0, col: 0 }, end: Pos { row: 0, col: 3 } }, Some("note".to_string()))];
        let mut hl = highlights(&[], true);
        hl.notes = &notes;
        let f = frame_with(&r, &s, &crate::cursor_look::CursorLook::shown(true), Some(&hl));
        assert!(f.rows.iter().any(|row| row.spans[0].text == "note" && (row.x - (x5 + r.cell.0 * 0.5)).abs() < 0.01), "the note box at {x5}: {:?}", f.rows);
        // A find tag hides the text under it, so the row is laid out again: the tag sits where
        // that frame draws its column.
        let labels = [(Pos { row: 0, col: 5 }, "x".to_string())];
        let f = frame_with(&r, &s, &crate::cursor_look::CursorLook::shown(true), Some(&highlights(&labels, true)));
        let tag = layout(&r, &s).map_or(5.0 * r.cell.0, |l| l.geometry.x(5));
        assert!(f.rows.iter().any(|row| row.spans[0].text == "x" && (row.x - tag).abs() < 0.01), "the tag at {tag}: {:?}", f.rows);
    }

    /// A pointer half a cell past the right edge of a natural-width row takes the last column's
    /// right half, so a drag there keeps the last character (as on the grid).
    #[test]
    fn a_drag_past_the_right_edge_keeps_the_last_character() {
        let mut r = renderer(true);
        let mut s = Screen::new(8, 2);
        // किनो fills columns 4 to 7, the last ones.
        s.feed(format!("abc {SECOND}").as_bytes());
        settled(&mut r, &s);
        let l = layout(&r, &s).expect("the word is laid out");
        let cw = r.cell.0;
        for x in [8.0 * cw + 0.1, 8.5 * cw, 30.0 * cw] {
            let (col, frac) = crate::natural_width::pointer(&l, x, 8);
            assert_eq!(col, 7, "x {x}");
            assert_eq!(crate::seltext::side_for(frac, 0.5), alacritty_terminal::index::Side::Right, "x {x}: the last character stays in the drag");
        }
        // Inside the word the side is that of the column under the pointer.
        let mid = (l.geometry.x(7) + l.geometry.x(8)) / 2.0 + 0.01;
        assert_eq!(crate::natural_width::pointer(&l, mid, 8).0, 7);
    }

    /// I4: the mouse reads the columns the frame drew, also for concealed text, a find label
    /// over a word and blinking text in either phase.
    #[test]
    fn the_mouse_reads_the_columns_last_drawn() {
        let mut r = renderer(true);
        // Concealed (SGR 8) text draws its letters in the background color: laid out, and the
        // mouse follows it.
        let s = screen(&format!("\x1b[8m{SECOND}\x1b[0m ab"));
        let f = settled(&mut r, &s);
        assert!(layout(&r, &s).is_some(), "concealed text is drawn at natural width");
        mouse_matches_screen(&r, &f, &s);
        // A label over the first two cells: what is left is drawn and hit alike.
        let s = screen(LINE);
        settled(&mut r, &s);
        let labels = [(crate::find::Pos { row: 0, col: 4 }, "xy".to_string())];
        let hl = highlights(&labels, true);
        let f = frame_with(&r, &s, &crate::cursor_look::CursorLook::shown(true), Some(&hl));
        prepare(&mut r, &f);
        let f = frame_with(&r, &s, &crate::cursor_look::CursorLook::shown(true), Some(&hl));
        mouse_matches_screen(&r, &f, &s);
        assert!(!f.rows.iter().any(|row| row.spans[0].text == SECOND), "the label hides part of the word");
        // Blinking text: on screen in one phase, spaces in the other, and the mouse follows both.
        let mut s = screen(&format!("\x1b[5m{SECOND}\x1b[0m ab"));
        s.blink_allowed = true;
        for on in [true, false, true] {
            let hl = highlights(&[], on);
            let f = frame_with(&r, &s, &crate::cursor_look::CursorLook::shown(true), Some(&hl));
            prepare(&mut r, &f);
            let f = frame_with(&r, &s, &crate::cursor_look::CursorLook::shown(true), Some(&hl));
            mouse_matches_screen(&r, &f, &s);
            assert_eq!(layout(&r, &s).is_some(), on, "blink phase {on}");
        }
    }

    /// N1: under Parse While Drawing the pane is deferred, and its rows (and the layouts the mouse
    /// and the copy-mode cursor read) are built only when the frame settles. The copy-mode cursor
    /// drawn before that still ends on the column the settled rows draw.
    #[test]
    fn the_copy_mode_cursor_follows_a_deferred_pane() {
        let mut r = renderer(true);
        let s = screen(LINE);
        settled(&mut r, &s);
        let cell = r.cell;
        // A pane at another origin, never drawn before.
        let rect = Rect { x: 40.0, y: 30.0, ..rect(&r, &s) };
        let draw = prefs(&r);
        let look = crate::cursor_look::CursorLook::shown(true);
        let natural = r.natural_words().unwrap();
        let mut f = Frame::default();
        let mut copy = Box::<crate::scene::PaneCopy>::default();
        copy.take(&s, rect, cell, true, &look, &draw, false, true);
        f.defer(crate::scene::Deferred::new(1, copy, None, rect, cell, true, look.clone(), draw.clone(), DEFAULT_FACE));
        // What the old order read: nothing yet for this pane, so the cursor stayed on the grid.
        assert!(natural.0.drawn((rect.x, rect.y), cell.0, 0).is_none(), "the deferred pane has recorded nothing before it settles");
        crate::scene::copy_cursor_live(&mut f, rect, cell, 0, 5, false, Some(&natural));
        f.settle();
        let l = natural.0.drawn((rect.x, rect.y), cell.0, 0).expect("the settled pane recorded its layouts");
        let dx = l.geometry.x(5) - 5.0 * cell.0;
        assert!(dx.abs() > 0.01, "column 5 (inside \u{915}\u{93f}) is off the grid here: {dx}");
        let mut g = Frame::default();
        crate::scene::copy_cursor(&mut g, rect, cell, 0, 5, false);
        for q in &g.overlay {
            assert!(f.overlay.iter().any(|o| (o.rect.x - (q.rect.x + dx)).abs() < 0.01 && o.rect.y == q.rect.y && o.rect.w == q.rect.w && o.color == q.color), "{q:?} moved by {dx}: {:?}", f.overlay);
        }
        assert!(!g.overlay.iter().any(|q| f.overlay.iter().any(|o| o.rect == q.rect && o.color == q.color)), "nothing of the cursor is left on the grid");
    }

    /// N2: a preview or a screenshot of a pane (draw settings not `live`) never replaces or
    /// flushes what the live pane recorded for the mouse.
    #[test]
    fn previews_leave_the_live_layouts_alone() {
        let mut r = renderer(true);
        let s = screen(LINE);
        settled(&mut r, &s);
        let live = layout(&r, &s).expect("the live pane recorded its layouts");
        let preview = crate::scene::DrawPrefs { live: false, ..prefs(&r) };
        // The same origin with other text, and another origin.
        let other = screen("plain");
        for (sc, rc) in [(&other, rect(&r, &other)), (&s, Rect { x: 500.0, ..rect(&r, &s) })] {
            let mut f = Frame::default();
            crate::scene::pane_with(&mut f, sc, rc, r.cell, false, &crate::cursor_look::CursorLook::shown(true), &preview, None, DEFAULT_FACE, None);
        }
        assert_eq!(layout(&r, &s), Some(live), "the live entry stands");
        assert!(r.natural_words().unwrap().0.drawn((500.0, 0.0), r.cell.0, 0).is_none(), "the preview recorded nothing");
    }

    /// I2: the IME composition and caret and the copy-mode cursor go to their column's left edge
    /// on a natural-width row and keep their size (438e97e06).
    #[test]
    fn ime_and_copy_mode_cursors_follow_the_drawn_columns() {
        use crate::ime::{Drawn, Piece};
        let mut r = renderer(true);
        let s = screen(LINE);
        settled(&mut r, &s);
        let l = layout(&r, &s).unwrap();
        let (cw, ch) = r.cell;
        let yellow = crate::palette::rgb(255, 255, 0);
        let mut look = crate::cursor_look::CursorLook::shown(true);
        look.ime = Some(Drawn { pieces: vec![Piece { row: 0, col: 6, text: "x".to_string(), cells: 1 }], caret: (0, 6), caret_color: yellow });
        let f = frame_with(&r, &s, &look, None);
        let x = l.geometry.x(6);
        assert!(f.popups.iter().any(|q| (q.rect.x - x).abs() < 0.01 && (q.rect.w - cw).abs() < 0.01), "composition at {x}: {:?}", f.popups);
        assert!(f.overlay.iter().any(|q| q.color == rgba(yellow, 1.0) && (q.rect.x - x).abs() < 0.01), "caret at {x}: {:?}", f.overlay);
        // The copy-mode cursor as the app draws it (R-F3b): placed when the frame settles.
        let mut f = Frame::default();
        crate::scene::copy_cursor_live(&mut f, rect(&r, &s), r.cell, 0, 6, false, r.natural_words().as_ref());
        f.settle();
        let mut g = Frame::default();
        crate::scene::copy_cursor(&mut g, rect(&r, &s), r.cell, 0, 6, false);
        let shift = l.geometry.x(6) - 6.0 * cw;
        assert_eq!(f.overlay.len(), g.overlay.len());
        for (a, b) in f.overlay.iter().zip(&g.overlay) {
            assert!((a.rect.x - b.rect.x - shift).abs() < 0.01 && a.rect.w == b.rect.w && a.rect.y == b.rect.y && a.rect.y < ch, "{a:?} {b:?}");
        }
    }

    #[test]
    fn devanagari_word_draws_at_natural_width() {
        let mut r = renderer(true);
        let s = screen(LINE);
        let f = settled(&mut r, &s);
        let cw = r.cell.0;
        let l = layout(&r, &s).expect("both words are laid out");
        assert_eq!(l.words.iter().map(|w| w.cells.clone()).collect::<Vec<_>>(), vec![0..3, 4..8]);
        // Each word is one piece from its own first cell, shaped whole: no mark drawn alone.
        for (text, start) in [(FIRST, 0), (SECOND, 4)] {
            let (x, groups) = drawn_groups(&r, &f, text);
            let first = groups[0].baseline;
            assert!((x + first - start as f32 * cw).abs() < 0.01, "{text:?} starts at its cell: {x} + {first}");
            // Every column edge is where the shaper put the glyph group drawn from that cell.
            for g in &groups {
                let want = x + g.baseline;
                let edge = l.geometry.x(start + g.cell);
                assert!((edge - want).abs() < 0.01, "{text:?} cell {}: column edge {edge}, drawn at {want}", g.cell);
            }
        }
        assert!(!f.rows.iter().any(|row| row.spans.iter().any(|s| s.text == "\u{93e}" || s.text == "\u{93f}" || s.text == "\u{94b}")), "no vowel sign is drawn on its own: {:?}", f.rows);
        // कि and नो are one group each: their two cells share its width.
        let (_, groups) = drawn_groups(&r, &f, SECOND);
        assert_eq!(groups.iter().map(|g| g.cell).collect::<Vec<_>>(), vec![0, 2], "{groups:?}");
        // The ASCII after the words stays on the grid.
        let ab = f.rows.iter().find(|row| row.spans.iter().any(|s| s.text.ends_with("ab"))).expect("the ASCII piece");
        let lead = ab.spans[0].text.len() - ab.spans[0].text.trim_start().len();
        assert!((ab.x + lead as f32 * cw - 9.0 * cw).abs() < 0.01, "ab at {} after {lead} spaces", ab.x);
    }

    #[test]
    fn selection_covers_whole_clusters() {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let mut r = renderer(true);
        let mut s = screen(LINE);
        s.palette.selection = crate::palette::rgb(10, 20, 30);
        let selected = rgba(s.palette.selection, 1.0);
        let select = |s: &mut Screen, a: usize, b: usize| {
            let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(a)), Side::Left);
            sel.update(Point::new(Line(0), Column(b)), Side::Right);
            s.term_mut().selection = Some(sel);
        };
        // The cells of कि: the selection is the drawn cluster, not two grid cells.
        select(&mut s, 4, 5);
        let f = settled(&mut r, &s);
        let l = layout(&r, &s).unwrap();
        let (x, groups) = drawn_groups(&r, &f, SECOND);
        let quads: Vec<Rect> = f.quads.iter().filter(|q| q.color == selected).map(|q| q.rect).collect();
        assert_eq!(quads.len(), 1, "{quads:?}");
        let q = quads[0];
        assert!((q.x - (x + groups[0].baseline)).abs() < 0.01 && (q.x + q.w - (x + groups[1].baseline)).abs() < 0.01, "selection {q:?}, cluster from {} to {}", x + groups[0].baseline, x + groups[1].baseline);
        // The word stays whole: drawn in the selection's text color over the selected columns
        // and in its own beside them, each clipped where the selection ends.
        let pieces: Vec<&crate::scene::TextRow> = f.rows.iter().filter(|row| row.spans[0].text == SECOND).collect();
        assert_eq!(pieces.len(), 2, "{pieces:?}");
        assert!((pieces[0].clip.x + pieces[0].clip.w - (q.x + q.w)).abs() < 0.01 && (pieces[1].clip.x - (q.x + q.w)).abs() < 0.01, "{pieces:?}");
        assert_ne!(pieces[0].spans[0].color, pieces[1].spans[0].color);
        // The whole word: the selection reaches the end of what it draws.
        select(&mut s, 4, 7);
        let f = frame(&r, &s);
        let quads: Vec<Rect> = f.quads.iter().filter(|q| q.color == selected).map(|q| q.rect).collect();
        assert_eq!(quads.len(), 1, "{quads:?}");
        let ink_end = x + groups.iter().map(|g| g.extent).fold(0.0, f32::max);
        assert!((quads[0].x - l.geometry.x(4)).abs() < 0.01 && quads[0].x + quads[0].w >= ink_end - 0.01, "selection {:?}, word drawn to {ink_end}", quads[0]);
    }

    #[test]
    fn setting_off_is_byte_identical_scene() {
        let s = screen(LINE);
        let mut hebrew = Screen::new(30, 2);
        hebrew.feed("ab \u{5d0}\u{5d1}\u{5d2} \u{915}\u{93e} cd".as_bytes());
        let ascii = screen("plain text, no complex script");
        let off = renderer(false);
        assert!(off.natural_words().is_none() && prefs(&off).natural.is_none());
        let text = |f: &Frame| format!("{f:?}");
        // Off, a Devanagari row draws as before: every cell its own piece at its cell.
        let f = frame(&off, &s);
        let cw = off.cell.0;
        for (col, cell) in [(0usize, "\u{915}\u{94d}"), (1, "\u{92f}"), (2, "\u{93e}"), (5, "\u{93f}")] {
            assert!(f.rows.iter().any(|row| row.spans.len() == 1 && row.spans[0].text == cell && (row.x - col as f32 * cw).abs() < 0.001), "{cell:?} at column {col}: {:?}", f.rows);
        }
        // On, a row the layout leaves alone (no complex script, a bidi row, a word not shaped
        // yet) is the same frame, byte for byte.
        let mut on = renderer(true);
        for sc in [&s, &hebrew, &ascii] {
            assert_eq!(text(&frame(&on, sc)), text(&frame(&off, sc)), "before any word is shaped");
        }
        let _ = settled(&mut on, &s);
        for sc in [&hebrew, &ascii] {
            assert_eq!(text(&frame(&on, sc)), text(&frame(&off, sc)), "rows without words to lay out");
        }
        // Turned off again, the scene and the shaped glyphs are those of a renderer that never had it.
        on.set_natural_width(false);
        let (a, b) = (frame(&on, &s), frame(&off, &s));
        assert_eq!(text(&a), text(&b));
        let mut off = off;
        prepare(&mut on, &a);
        prepare(&mut off, &b);
        let glyphs = |r: &Renderer| r.buffers.iter().map(|(b, ..)| b.layout_runs().flat_map(|run| run.glyphs.iter().map(|g| format!("{:?}", (g.start, g.end, g.x, g.w, g.glyph_id)))).collect::<Vec<_>>()).collect::<Vec<_>>();
        assert_eq!(glyphs(&on), glyphs(&off));
    }
}
