//! What to draw, as plain data: rectangles and rows of text. The app builds a
//! Frame from its panes, and the renderer draws it.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::point_to_viewport;
use alacritty_terminal::vte::ansi::CursorShape;

use crate::cursor_look::{CursorLook, box_rect, cursor_rect};
use crate::layout::{Divider, Rect};
use crate::palette::{Rgb, rgb};
use crate::scene_rows::{RowCache, RowKey, RowOut};
use crate::screen::Screen;

mod frame_copy;
pub use frame_copy::{Deferred, KeptHighlights, List, Mark, NaturalCursor, PaneCopy, shows_images};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quad {
    pub rect: Rect,
    pub color: [f32; 4],
}

#[derive(Clone, PartialEq)]
pub struct Span {
    pub text: String,
    pub color: Rgb,
    pub bold: bool,
    pub italic: bool,
    /// Draw with the profile's non-ASCII font, when it has one.
    pub alt_font: bool,
    /// Draw with the icon font (Segoe Fluent Icons).
    pub icon: bool,
    /// Draw with the prose font (a porthole's markdown).
    pub prose: bool,
    /// Draw with the badge font (bold).
    pub badge: bool,
    /// Draw with the toolbelt font (`toolbeltFont`, else Consolas).
    pub toolbelt: bool,
    /// A bold span of a terminal cell: when its face has no bold weight heavy enough, the
    /// renderer double-strikes it (a second copy one pixel right, iTerm2's `fakeBold`). Chrome
    /// text never sets it, so it is never struck twice.
    pub fake_bold: bool,
    /// The ligature level the renderer shapes the span at (`fonts::features`): 0 none, 1 standard,
    /// 2 standard plus contextual alternates. `pane_with` sets it from the profile's switches;
    /// spans of different levels never merge.
    pub ligatures: u8,
    /// The mask mode the renderer draws the span's glyphs in (`fonts::MaskMode::code`): 0 smooth,
    /// 1 aliased, 2 thin strokes. `pane_with` sets it from the profile; spans of different modes
    /// never merge, and each mode is cached apart in the glyph atlas.
    pub mask: u8,
    /// The Special Font Config entry that draws the span, as 1 plus its index in the face's table
    /// (`render::Face::table`); 0 draws in the face's own fonts. `pane_with` sets it; spans of
    /// different entries never merge, and a tabled span's text is the code points to draw.
    pub font: u16,
    /// The span's glyphs take the row's HDR gain (`hdr::text_gain` above 1, over a dark cell
    /// background). `pane_with` sets it; spans that differ in it never merge.
    pub hdr: bool,
}

/// What `derive(Debug)` prints for the fields before `hdr`, then `hdr` only when set: the golden
/// fixtures print frames, and an SDR frame prints as it always did.
impl std::fmt::Debug for Span {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("Span");
        d.field("text", &self.text)
            .field("color", &self.color)
            .field("bold", &self.bold)
            .field("italic", &self.italic)
            .field("alt_font", &self.alt_font)
            .field("icon", &self.icon)
            .field("prose", &self.prose)
            .field("badge", &self.badge)
            .field("toolbelt", &self.toolbelt)
            .field("fake_bold", &self.fake_bold)
            .field("ligatures", &self.ligatures)
            .field("mask", &self.mask)
            .field("font", &self.font);
        if self.hdr {
            d.field("hdr", &self.hdr);
        }
        d.finish()
    }
}

/// A row's spans, shared: the row cache, the frame and the renderer's shape key hold one
/// allocation instead of copying the text. Writing through `DerefMut` copies only if shared.
#[derive(Clone, Default)]
pub struct Spans(std::sync::Arc<Vec<Span>>);

impl Spans {
    pub fn ptr_eq(a: &Spans, b: &Spans) -> bool {
        std::sync::Arc::ptr_eq(&a.0, &b.0)
    }
}

impl PartialEq for Spans {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0) || self.0 == other.0
    }
}

impl std::fmt::Debug for Spans {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Exactly a Vec's output: the golden fixtures print frames.
        std::fmt::Debug::fmt(&*self.0, f)
    }
}

impl std::ops::Deref for Spans {
    type Target = Vec<Span>;
    fn deref(&self) -> &Vec<Span> {
        &self.0
    }
}

impl std::ops::DerefMut for Spans {
    fn deref_mut(&mut self) -> &mut Vec<Span> {
        std::sync::Arc::make_mut(&mut self.0)
    }
}

impl From<Vec<Span>> for Spans {
    fn from(v: Vec<Span>) -> Self {
        Spans(std::sync::Arc::new(v))
    }
}

impl FromIterator<Span> for Spans {
    fn from_iter<I: IntoIterator<Item = Span>>(it: I) -> Self {
        it.into_iter().collect::<Vec<_>>().into()
    }
}

#[derive(Clone, PartialEq)]
pub struct TextRow {
    pub x: f32,
    pub y: f32,
    pub spans: Spans,
    pub clip: Rect,
    /// Text size against the terminal font (a porthole's headings).
    pub scale: f32,
    /// The renderer's face the row is shaped and sized with (`render::Renderer::face`): a pane's
    /// rows carry their profile's face, every other row the default one.
    pub face: u16,
    /// The brightness multiplier of the row's HDR glyphs (`Span::hdr`); 1.0 draws as before.
    pub gain: f32,
}

/// `derive(Debug)`'s text, with `gain` only when it is not the default.
impl std::fmt::Debug for TextRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("TextRow");
        d.field("x", &self.x).field("y", &self.y).field("spans", &self.spans).field("clip", &self.clip).field("scale", &self.scale).field("face", &self.face);
        if self.gain != 1.0 {
            d.field("gain", &self.gain);
        }
        d.finish()
    }
}

/// A piece of an inline image: where it goes, which part of the picture (u0, v0, u1, v1),
/// and the picture (`key` names it for the renderer's texture cache).
#[derive(Clone, Debug, PartialEq)]
pub struct ImageQuad {
    pub rect: Rect,
    pub uv: [f32; 4],
    pub key: (u64, usize),
    pub pixels: std::sync::Arc<Vec<u8>>,
    pub size: (u32, u32),
    /// The texture repeats past uv 0..1 (a tiled background image).
    pub repeat: bool,
}

/// A character Termurion draws itself to fill its cell (`boxdraw`): a box line, a block, a sextant.
/// It draws with the text, so it is cut, covered and held exactly like a row.
#[derive(Clone, Debug, PartialEq)]
pub struct CellGlyph {
    pub c: char,
    /// The cell (or cells) the character fills.
    pub rect: Rect,
    pub color: Rgb,
    /// The renderer face of the pane the cell is in.
    pub face: u16,
    /// Where it may draw: the pane's text rectangle, narrowed where a popup covers it. It also
    /// groups a pane's glyphs into one `TextArea`.
    pub clip: Rect,
}

/// Draw order: `backgrounds`, `images_below`, `quads`, `images`, `popups`, `rows`/`glyphs`,
/// `images_over`, `underlines`/`strikes`, `scrollbars`, `overlay`.
#[derive(Clone, PartialEq)]
pub struct Frame {
    pub clear: [f32; 4],
    /// Background images, drawn before everything else.
    pub backgrounds: Vec<ImageQuad>,
    pub quads: Vec<Quad>,
    /// Kitty placements with z-index below `i32::MIN / 2` (under non-default cell backgrounds).
    pub images_below: Vec<ImageQuad>,
    pub images: Vec<ImageQuad>,
    pub rows: Vec<TextRow>,
    /// Box and block characters Termurion draws itself, drawn with the rows.
    pub glyphs: Vec<CellGlyph>,
    /// Kitty placements with z-index >= 0 (drawn over text).
    pub images_over: Vec<ImageQuad>,
    pub overlay: Vec<Quad>,
    /// Underline and strikethrough strokes: drawn after the text, right before `overlay`, so
    /// the dimming and the cursor extras lie over them. Trimmed under popups by `cut_quads`.
    pub underlines: Vec<Quad>,
    /// Strikethrough strokes: drawn with `underlines`, trimmed and covered like them, but never
    /// broken around glyph ink (iTerm2's mask leaves strikethrough whole).
    pub strikes: Vec<Quad>,
    /// Break `underlines` around the ink of glyphs in their row (`SolidUnderlines` off).
    pub gap_underlines: bool,
    /// Popup boxes over the terminal: drawn after images, before text.
    pub popups: Vec<Quad>,
    /// Scrollbars and their ticks: no text, drawn after the strokes and before `overlay` (the
    /// dimming covers them). `cut_quads` trims them under a popup, so popups lie over a bar.
    pub scrollbars: Vec<Quad>,
    /// The line height of each non-default face a pane drew rows in (`pane_with` records it):
    /// what `cut_out` and `cut_rows_from` measure a pane row by, since a zoomed pane's rows are
    /// taller than the chrome's line.
    pub face_heights: Vec<(u16, f32)>,
    /// The whole drawn target's opacity, 1.0 unless a hotkey window fades on an alpha surface
    /// (the renderer's last pass scales the premultiplied target by it).
    pub fade: f32,
    /// What render plugins read: the focused pane's cursor and colors (else the first pane's).
    pub fx: Option<FxPane>,
    /// What the window's surface allows: HDR headroom and Display P3 output. The default is an
    /// SDR sRGB surface.
    pub hdr: crate::hdr::FrameHdr,
    /// Panes whose rows are built after the parse thread is let go (`Frame::defer`).
    pub(crate) pending: frame_copy::Pending,
    /// Asked for by an off-screen picture (Some): each built pane row's natural-width layout
    /// (None: drawn on the grid), in row order, so boxes over the picture follow the drawn text.
    pub(crate) layouts_out: Option<Vec<Option<std::sync::Arc<crate::natural_width::RowLayout>>>>,
}

/// Every field but `pending`, as `derive(Debug)` prints them (the baselines are this text).
impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Frame { clear, backgrounds, quads, images_below, images, rows, glyphs, images_over, overlay, underlines, strikes, gap_underlines, popups, scrollbars, face_heights, fade, fx, hdr, pending: _, layouts_out: _ } = self;
        let mut d = f.debug_struct("Frame");
        d.field("clear", clear)
            .field("backgrounds", backgrounds)
            .field("quads", quads);
        if !images_below.is_empty() {
            d.field("images_below", images_below);
        }
        d.field("images", images)
            .field("rows", rows)
            .field("glyphs", glyphs);
        if !images_over.is_empty() {
            d.field("images_over", images_over);
        }
        d.field("overlay", overlay)
            .field("underlines", underlines)
            .field("strikes", strikes)
            .field("gap_underlines", gap_underlines)
            .field("popups", popups)
            .field("scrollbars", scrollbars)
            .field("face_heights", face_heights)
            .field("fade", fade)
            .field("fx", fx);
        if *hdr != crate::hdr::FrameHdr::default() {
            d.field("hdr", hdr);
        }
        d.finish()
    }
}

/// The pane the render plugin uniforms describe (`render_fx`).
#[derive(Clone, Debug, PartialEq)]
pub struct FxPane {
    /// None while the cursor is hidden.
    pub cursor: Option<crate::render_fx::Cursor>,
    pub focused: bool,
    pub bg: Rgb,
    pub fg: Rgb,
    pub cursor_color: Rgb,
    /// The cursor color a program set with OSC 12, which wins over the profile's.
    pub program_cursor: Option<Rgb>,
    pub cursor_text: Rgb,
    pub selection: Rgb,
    pub selected_text: Option<Rgb>,
    pub ansi: [Rgb; 16],
    /// The input box around the cursor, read from the grid (Claude Code's lines, or a shaded
    /// band as Codex and opencode draw). None without a box.
    pub input_box: Option<InputBox>,
    /// The prompt mark's cell from the profile's glyphs (left, top, width, height in window
    /// pixels). None when the profile finds none.
    pub prompt_mark: Option<[f32; 4]>,
    /// The split pane holding the cursor (left, top, right, bottom in window pixels): the
    /// effects draw nowhere else. None without a split.
    pub clip: Option<[f32; 4]>,
}

impl FxPane {
    /// iPromptMark: x, y (top), z = 1 when set, w = the cell's width.
    pub fn uniform_mark(&self) -> [f32; 4] {
        self.prompt_mark.map_or([0.0; 4], |[x, y, w, _]| [x, y, 1.0, w])
    }
}

/// Which shape an input box has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BoxKind {
    Lines,
    Band,
}

/// An input box in window pixels. For lines: the middle of the top and bottom line row (the
/// box grows upward with a long prompt), left and right are 0, or the pane's edges when the
/// box sits in a split multiplexer pane. For a band: its top edge, its
/// bottom edge (the middle of a half-block edge row) and its left and right edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputBox {
    pub top: f32,
    pub bottom: f32,
    pub kind: BoxKind,
    pub left: f32,
    pub right: f32,
}

impl InputBox {
    /// iInputBox: top, bottom, z = 1 lines or 2 band, 0.
    pub fn uniform(&self) -> [f32; 4] {
        [self.top, self.bottom, if self.kind == BoxKind::Band { 2.0 } else { 1.0 }, 0.0]
    }

    /// iInputBoxX: left and right edge in pixels for a band, and for a line box inside one
    /// multiplexer pane. A full-width line box has zeros.
    pub fn uniform_x(&self) -> [f32; 4] {
        if self.kind == BoxKind::Band || self.right > 0.0 { [self.left, self.right, 0.0, 0.0] } else { [0.0; 4] }
    }
}

impl Default for Frame {
    fn default() -> Frame {
        Frame {
            clear: [0.0; 4],
            backgrounds: Vec::new(),
            quads: Vec::new(),
            images_below: Vec::new(),
            images: Vec::new(),
            rows: Vec::new(),
            glyphs: Vec::new(),
            images_over: Vec::new(),
            overlay: Vec::new(),
            underlines: Vec::new(),
            strikes: Vec::new(),
            gap_underlines: false,
            popups: Vec::new(),
            scrollbars: Vec::new(),
            face_heights: Vec::new(),
            fade: 1.0,
            fx: None,
            hdr: Default::default(),
            pending: Default::default(),
            layouts_out: None,
        }
    }
}

/// A row's height for the cuts: its own face's line (times its scale) for a pane's row, else the
/// caller's `line_h`.
fn row_height_in(heights: &[(u16, f32)], row: &TextRow, line_h: f32) -> f32 {
    let base = heights.iter().find(|(f, _)| *f == row.face).map_or(line_h, |(_, h)| *h);
    base * row.scale.max(1.0)
}

/// Which frame of an animated image shows at `now_ms`.
pub fn frame_at(frames: &[crate::images::Frame], now_ms: u64) -> usize {
    let total: u64 = frames.iter().map(|f| f.delay_ms as u64).sum();
    if total == 0 {
        return 0;
    }
    let mut t = now_ms % total;
    for (i, f) in frames.iter().enumerate() {
        if t < f.delay_ms as u64 {
            return i;
        }
        t -= f.delay_ms as u64;
    }
    0
}

/// Milliseconds until an animated image shows its next frame (None for a still image).
pub fn ms_to_next_frame(frames: &[crate::images::Frame], now_ms: u64) -> Option<u64> {
    let total: u64 = frames.iter().map(|f| f.delay_ms as u64).sum();
    if frames.len() < 2 || total == 0 {
        return None;
    }
    let mut t = now_ms % total;
    for f in frames {
        let d = f.delay_ms as u64;
        if t < d {
            return Some(d - t);
        }
        t -= d;
    }
    None
}

/// Kitty Unicode placeholder diacritic table (297 sorted codepoints matching kitty and iTerm2).
const KITTY_DIACRITICS: [char; 297] = [
    '\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}', '\u{033F}', '\u{0346}', '\u{034A}',
    '\u{034B}', '\u{034C}', '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}', '\u{035B}', '\u{0363}', '\u{0364}', '\u{0365}',
    '\u{0366}', '\u{0367}', '\u{0368}', '\u{0369}', '\u{036A}', '\u{036B}', '\u{036C}', '\u{036D}', '\u{036E}', '\u{036F}',
    '\u{0483}', '\u{0484}', '\u{0485}', '\u{0486}', '\u{0487}', '\u{0592}', '\u{0593}', '\u{0594}', '\u{0595}', '\u{0597}',
    '\u{0598}', '\u{0599}', '\u{059C}', '\u{059D}', '\u{059E}', '\u{059F}', '\u{05A0}', '\u{05A1}', '\u{05A8}', '\u{05A9}',
    '\u{05AB}', '\u{05AC}', '\u{05AF}', '\u{05C4}', '\u{0610}', '\u{0611}', '\u{0612}', '\u{0613}', '\u{0614}', '\u{0615}',
    '\u{0616}', '\u{0617}', '\u{0657}', '\u{0658}', '\u{0659}', '\u{065A}', '\u{065B}', '\u{065D}', '\u{065E}', '\u{06D6}',
    '\u{06D7}', '\u{06D8}', '\u{06D9}', '\u{06DA}', '\u{06DB}', '\u{06DC}', '\u{06DF}', '\u{06E0}', '\u{06E1}', '\u{06E2}',
    '\u{06E4}', '\u{06E7}', '\u{06E8}', '\u{06EB}', '\u{06EC}', '\u{0730}', '\u{0732}', '\u{0733}', '\u{0735}', '\u{0736}',
    '\u{073A}', '\u{073D}', '\u{073F}', '\u{0740}', '\u{0741}', '\u{0743}', '\u{0745}', '\u{0747}', '\u{0749}', '\u{074A}',
    '\u{07EB}', '\u{07EC}', '\u{07ED}', '\u{07EE}', '\u{07EF}', '\u{07F0}', '\u{07F1}', '\u{07F3}', '\u{0816}', '\u{0817}',
    '\u{0818}', '\u{0819}', '\u{081B}', '\u{081C}', '\u{081D}', '\u{081E}', '\u{081F}', '\u{0820}', '\u{0821}', '\u{0822}',
    '\u{0823}', '\u{0825}', '\u{0826}', '\u{0827}', '\u{0829}', '\u{082A}', '\u{082B}', '\u{082C}', '\u{082D}', '\u{0951}',
    '\u{0953}', '\u{0954}', '\u{0F82}', '\u{0F83}', '\u{0F86}', '\u{0F87}', '\u{135D}', '\u{135E}', '\u{135F}', '\u{17DD}',
    '\u{193A}', '\u{1A17}', '\u{1A75}', '\u{1A76}', '\u{1A77}', '\u{1A78}', '\u{1A79}', '\u{1A7A}', '\u{1A7B}', '\u{1A7C}',
    '\u{1B6B}', '\u{1B6D}', '\u{1B6E}', '\u{1B6F}', '\u{1B70}', '\u{1B71}', '\u{1B72}', '\u{1B73}', '\u{1CD0}', '\u{1CD1}',
    '\u{1CD2}', '\u{1CDA}', '\u{1CDB}', '\u{1CE0}', '\u{1DC0}', '\u{1DC1}', '\u{1DC3}', '\u{1DC4}', '\u{1DC5}', '\u{1DC6}',
    '\u{1DC7}', '\u{1DC8}', '\u{1DC9}', '\u{1DCB}', '\u{1DCC}', '\u{1DD1}', '\u{1DD2}', '\u{1DD3}', '\u{1DD4}', '\u{1DD5}',
    '\u{1DD6}', '\u{1DD7}', '\u{1DD8}', '\u{1DD9}', '\u{1DDA}', '\u{1DDB}', '\u{1DDC}', '\u{1DDD}', '\u{1DDE}', '\u{1DDF}',
    '\u{1DE0}', '\u{1DE1}', '\u{1DE2}', '\u{1DE3}', '\u{1DE4}', '\u{1DE5}', '\u{1DE6}', '\u{1DFE}', '\u{20D0}', '\u{20D1}',
    '\u{20D4}', '\u{20D5}', '\u{20D6}', '\u{20D7}', '\u{20DB}', '\u{20DC}', '\u{20E1}', '\u{20E7}', '\u{20E9}', '\u{20F0}',
    '\u{2CEF}', '\u{2CF0}', '\u{2CF1}', '\u{2DE0}', '\u{2DE1}', '\u{2DE2}', '\u{2DE3}', '\u{2DE4}', '\u{2DE5}', '\u{2DE6}',
    '\u{2DE7}', '\u{2DE8}', '\u{2DE9}', '\u{2DEA}', '\u{2DEB}', '\u{2DEC}', '\u{2DED}', '\u{2DEE}', '\u{2DEF}', '\u{2DF0}',
    '\u{2DF1}', '\u{2DF2}', '\u{2DF3}', '\u{2DF4}', '\u{2DF5}', '\u{2DF6}', '\u{2DF7}', '\u{2DF8}', '\u{2DF9}', '\u{2DFA}',
    '\u{2DFB}', '\u{2DFC}', '\u{2DFD}', '\u{2DFE}', '\u{2DFF}', '\u{A66F}', '\u{A67C}', '\u{A67D}', '\u{A6F0}', '\u{A6F1}',
    '\u{A8E0}', '\u{A8E1}', '\u{A8E2}', '\u{A8E3}', '\u{A8E4}', '\u{A8E5}', '\u{A8E6}', '\u{A8E7}', '\u{A8E8}', '\u{A8E9}',
    '\u{A8EA}', '\u{A8EB}', '\u{A8EC}', '\u{A8ED}', '\u{A8EE}', '\u{A8EF}', '\u{A8F0}', '\u{A8F1}', '\u{AAB0}', '\u{AAB2}',
    '\u{AAB3}', '\u{AAB7}', '\u{AAB8}', '\u{AABE}', '\u{AABF}', '\u{AAC1}', '\u{FE20}', '\u{FE21}', '\u{FE22}', '\u{FE23}',
    '\u{FE24}', '\u{FE25}', '\u{FE26}', '\u{10A0F}', '\u{10A38}', '\u{1D185}', '\u{1D186}', '\u{1D187}', '\u{1D188}', '\u{1D189}',
    '\u{1D1AA}', '\u{1D1AB}', '\u{1D1AC}', '\u{1D1AD}', '\u{1D242}', '\u{1D243}', '\u{1D244}',
];

#[derive(Default)]
struct KittyPlaceholderState {
    prev_col: Option<usize>,
    prev_image_id_low: u32,
    prev_placement_id: u32,
    prev_row: u32,
    prev_src_col: u32,
    prev_msb: u32,
}

fn decode_kitty_color(c: alacritty_terminal::vte::ansi::Color, msb: u32) -> Option<u32> {
    use alacritty_terminal::vte::ansi::{Color, NamedColor};
    let low = match c {
        Color::Spec(rgb) => ((rgb.r as u32) << 16) | ((rgb.g as u32) << 8) | (rgb.b as u32),
        Color::Indexed(i) => i as u32,
        Color::Named(n) => match n {
            NamedColor::Black => 0,
            NamedColor::Red => 1,
            NamedColor::Green => 2,
            NamedColor::Yellow => 3,
            NamedColor::Blue => 4,
            NamedColor::Magenta => 5,
            NamedColor::Cyan => 6,
            NamedColor::White => 7,
            NamedColor::BrightBlack => 8,
            NamedColor::BrightRed => 9,
            NamedColor::BrightGreen => 10,
            NamedColor::BrightYellow => 11,
            NamedColor::BrightBlue => 12,
            NamedColor::BrightMagenta => 13,
            NamedColor::BrightCyan => 14,
            NamedColor::BrightWhite => 15,
            _ => return None,
        },
    };
    Some(((msb & 0xff) << 24) | low)
}

fn decode_kitty_placeholder_at(
    c: &alacritty_terminal::term::cell::Cell,
    screen_col: usize,
    state: &mut KittyPlaceholderState,
) -> Option<(u32, u32, u32, u32)> {
    if c.c != '\u{10EEEE}' || c.image().is_some() {
        state.prev_col = None;
        return None;
    }
    // Kitty reads combining positions 0=row, 1=col, 2=msb strictly; a non-diacritic consumes its
    // position and leaves that component absent (`8f2c8bbe3`).
    let mut row: Option<u32> = None;
    let mut col: Option<u32> = None;
    let mut msb: Option<u32> = None;
    if let Some(extra) = c.zerowidth() {
        for (pos, &ch) in extra.iter().take(3).enumerate() {
            let idx = KITTY_DIACRITICS.binary_search(&ch).ok().map(|i| i as u32);
            match pos {
                0 => row = idx,
                1 => col = idx,
                2 => msb = idx,
                _ => break,
            }
        }
    }
    let Some(image_id_low) = decode_kitty_color(c.fg, 0) else {
        state.prev_col = None;
        return None;
    };
    let placement_id = c.underline_color().and_then(|u| decode_kitty_color(u, 0)).unwrap_or(0);
    let continues = state.prev_col.is_some_and(|p| p + 1 == screen_col)
        && image_id_low == state.prev_image_id_low
        && placement_id == state.prev_placement_id
        && row.is_none_or(|r| r == state.prev_row)
        && col.is_none_or(|x| x == state.prev_src_col + 1)
        && msb.is_none_or(|m| m == state.prev_msb);
    let (src_col, src_row, resolved_msb) = if continues {
        (state.prev_src_col + 1, state.prev_row, state.prev_msb)
    } else {
        (col.unwrap_or(0), row.unwrap_or(0), msb.unwrap_or(0))
    };
    state.prev_col = Some(screen_col);
    state.prev_image_id_low = image_id_low;
    state.prev_placement_id = placement_id;
    state.prev_row = src_row;
    state.prev_src_col = src_col;
    state.prev_msb = resolved_msb;
    Some((src_col, src_row, ((resolved_msb & 0xff) << 24) | image_id_low, placement_id))
}

#[cfg(test)]
fn decode_kitty_placeholder(c: &alacritty_terminal::term::cell::Cell, state: &mut KittyPlaceholderState) -> Option<(u32, u32, u32, u32)> {
    let col = state.prev_col.map_or(0, |p| p + 1);
    decode_kitty_placeholder_at(c, col, state)
}

/// Returns the topmost visible row and leftmost column `(abs_line, col)` of drawn `U+10EEEE`
/// placeholders for each `(image_id, placement_id)` virtual placement on `screen` (`85c707f07`).
pub(crate) fn screen_placeholder_anchors(screen: &Screen) -> std::collections::HashMap<(u32, u32), (i64, i32)> {
    let mut anchors: std::collections::HashMap<(u32, u32), (i64, i32)> = std::collections::HashMap::new();
    let alt_now = screen.alt_screen();
    let active_kitty = screen.active_kitty();
    let term = screen.term();
    let g = term.grid();
    let (cw, ch) = screen.cell_px();
    let cell_rect = Rect { x: 0.0, y: 0.0, w: cw.max(1) as f32, h: ch.max(1) as f32 };
    let display_offset = g.display_offset() as i32;
    let history = g.history_size() as i32;
    let first_visible_abs = g.dropped() as i64 + (history - display_offset) as i64;
    let rows = Rows::Live(g, display_offset);
    let cols = alacritty_terminal::grid::Dimensions::columns(g);
    let lines = alacritty_terminal::grid::Dimensions::screen_lines(g);
    for row in 0..lines {
        if !alt_now && rows.row_is_alt(row) {
            continue;
        }
        let cells = rows.row(row);
        if !cells.iter().any(|c| c.c == '\u{10EEEE}') {
            continue;
        }
        let mut ph_state = KittyPlaceholderState::default();
        let mut ph_run: Option<(usize, u32, u32, u32, u32, (u32, u32), u32)> = None;
        let flush_anchor = |ph_run: &mut Option<(usize, u32, u32, u32, u32, (u32, u32), u32)>, anchors: &mut std::collections::HashMap<(u32, u32), (i64, i32)>| {
            if let Some((dest_col, start_src_col, src_row, image_id, placement_id, (vp_img, vp_pid), span_w)) = ph_run.take()
                && let Some(q) = placeholder_quad_span(active_kitty, cell_rect, image_id, placement_id, start_src_col, src_row, (span_w, 1))
            {
                let skipped = (q.rect.x / cell_rect.w.max(1e-6)).max(0.0).floor() as usize;
                let first_col = (dest_col + skipped) as i32;
                let abs_line = first_visible_abs + row as i64;
                anchors
                    .entry((vp_img, vp_pid))
                    .and_modify(|e| {
                        e.0 = e.0.min(abs_line);
                        e.1 = e.1.min(first_col);
                    })
                    .or_insert((abs_line, first_col));
            }
        };
        for col in 0..cols {
            let c = &cells[col];
            if let Some((src_col, src_row, image_id, placement_id)) = decode_kitty_placeholder_at(c, col, &mut ph_state)
                && let Some(vp) = active_kitty.virtual_placement(image_id, placement_id)
            {
                let vp_key = (vp.image_id, vp.placement_id);
                if let Some(run) = ph_run.as_mut()
                    && run.5 == vp_key
                    && run.2 == src_row
                    && run.1 + run.6 == src_col
                    && run.0 + run.6 as usize == col
                {
                    run.6 += 1;
                } else {
                    flush_anchor(&mut ph_run, &mut anchors);
                    ph_run = Some((col, src_col, src_row, image_id, placement_id, vp_key, 1));
                }
            } else {
                flush_anchor(&mut ph_run, &mut anchors);
            }
        }
        flush_anchor(&mut ph_run, &mut anchors);
    }
    anchors
}

/// The cropped image quad for a rectangular span `(span_w, span_h)` of `U+10EEEE` Kitty Unicode
/// placeholder cells (`923838c76` + `5f1786330` + `37887e791`): scales the source cell size by
/// `span` before clipping to the virtual placement's `source` crop, shrinks `dest` in proportion,
/// and skips spans falling entirely in letterbox padding.
pub fn placeholder_quad_span(kitty: &crate::kitty::Kitty, cell_rect: Rect, image_id: u32, placement_id: u32, src_col: u32, src_row: u32, span: (u32, u32)) -> Option<ImageQuad> {
    let (span_w, span_h) = (span.0 as f32, span.1 as f32);
    if span_w <= 0.0 || span_h <= 0.0 {
        return None;
    }
    let vp = kitty.virtual_placement(image_id, placement_id)?;
    let (img_w, img_h, pixels, key) = kitty.image_entry(vp.image_id)?;
    let (p_cols, p_rows) = (
        vp.columns_req.map_or_else(|| (img_w as f32 / cell_rect.w.max(1e-6)).ceil().max(1.0), |c| c as f32),
        vp.rows_req.map_or_else(|| (img_h as f32 / cell_rect.h.max(1e-6)).ceil().max(1.0), |r| r as f32),
    );
    let (cw, ch) = (cell_rect.w, cell_rect.h);
    if p_cols <= 0.0 || p_rows <= 0.0 || cw <= 0.0 || ch <= 0.0 || img_w == 0 || img_h == 0 {
        return None;
    }
    let (sf_x, sf_y, sf_w, sf_h) = (vp.source.0 as f32, vp.source.1 as f32, vp.source.2 as f32, vp.source.3 as f32);
    if sf_w <= 0.0 || sf_h <= 0.0 {
        return None;
    }
    let total_w = p_cols * cw;
    let total_h = p_rows * ch;
    let image_aspect = sf_w / sf_h;
    let grid_aspect = total_w / total_h;
    let (scaled_w, scaled_h, src_cell_w, src_cell_h) = if image_aspect > grid_aspect {
        let sw = total_w;
        let sh = sw / image_aspect;
        let scw = sf_w / p_cols;
        let sch = scw * (ch / cw);
        (sw, sh, scw, sch)
    } else {
        let sh = total_h;
        let sw = sh * image_aspect;
        let sch = sf_h / p_rows;
        let scw = sch * (cw / ch);
        (sw, sh, scw, sch)
    };
    if src_cell_w <= 0.0 || src_cell_h <= 0.0 {
        return None;
    }
    let h_pad = (total_w - scaled_w) / 2.0;
    let v_pad = (total_h - scaled_h) / 2.0;
    let adj_x = src_col as f32 * src_cell_w - h_pad * (src_cell_w / cw);
    let adj_y = src_row as f32 * src_cell_h - v_pad * (src_cell_h / ch);
    let sr_x0 = sf_x + adj_x;
    let sr_y0 = sf_y + adj_y;
    let sr_x1 = sr_x0 + span_w * src_cell_w;
    let sr_y1 = sr_y0 + span_h * src_cell_h;
    let clip_x0 = sr_x0.max(sf_x);
    let clip_y0 = sr_y0.max(sf_y);
    let clip_x1 = sr_x1.min(sf_x + sf_w);
    let clip_y1 = sr_y1.min(sf_y + sf_h);
    if clip_x1 <= clip_x0 || clip_y1 <= clip_y0 {
        return None;
    }
    let x_scale = cw / src_cell_w;
    let y_scale = ch / src_cell_h;
    let (iw, ih) = (img_w as f32, img_h as f32);
    Some(ImageQuad {
        rect: Rect {
            x: cell_rect.x + (clip_x0 - sr_x0) * x_scale,
            y: cell_rect.y + (clip_y0 - sr_y0) * y_scale,
            w: (clip_x1 - clip_x0) * x_scale,
            h: (clip_y1 - clip_y0) * y_scale,
        },
        uv: [clip_x0 / iw, clip_y0 / ih, clip_x1 / iw, clip_y1 / ih],
        key,
        pixels: pixels.clone(),
        size: (img_w, img_h),
        repeat: false,
    })
}

/// The cropped image quad for one `U+10EEEE` Kitty Unicode placeholder cell (`923838c76` +
/// `5f1786330`): clips each cell's source rectangle to the virtual placement's `source` crop,
/// shrinks `dest` in proportion, and skips cells falling entirely in letterbox padding.
pub fn placeholder_quad(kitty: &crate::kitty::Kitty, cell_rect: Rect, image_id: u32, placement_id: u32, src_col: u32, src_row: u32) -> Option<ImageQuad> {
    placeholder_quad_span(kitty, cell_rect, image_id, placement_id, src_col, src_row, (1, 1))
}

/// The image pieces for one cell showing `tile` of `image` at `cell_rect`.
pub fn tile_quad(image: &crate::images::Image, tile: alacritty_terminal::term::cell::Tile, cell_rect: Rect, frame: usize) -> Option<ImageQuad> {
    let (cw, ch) = (cell_rect.w, cell_rect.h);
    let (bw, bh) = (image.cols as f32 * cw, image.rows as f32 * ch);
    let (iw, ih) = (image.width_px.max(1) as f32, image.height_px.max(1) as f32);
    // The picture's place in its box of cells: all of it, or fitted and centered.
    let (px, py, pw, ph) = if image.keep_aspect {
        let s = (bw / iw).min(bh / ih);
        ((bw - iw * s) / 2.0, (bh - ih * s) / 2.0, iw * s, ih * s)
    } else {
        (0.0, 0.0, bw, bh)
    };
    let (tx, ty) = (tile.x as f32 * cw, tile.y as f32 * ch);
    let (x0, y0) = (tx.max(px), ty.max(py));
    let (x1, y1) = ((tx + cw).min(px + pw), (ty + ch).min(py + ph));
    if x1 <= x0 || y1 <= y0 || pw <= 0.0 || ph <= 0.0 {
        return None;
    }
    let f = &image.frames[frame.min(image.frames.len().checked_sub(1)?)];
    Some(ImageQuad {
        rect: Rect { x: cell_rect.x + x0 - tx, y: cell_rect.y + y0 - ty, w: x1 - x0, h: y1 - y0 },
        uv: [(x0 - px) / pw, (y0 - py) / ph, (x1 - px) / pw, (y1 - py) / ph],
        key: (image.uid, frame.min(image.frames.len() - 1)),
        pixels: f.rgba.clone(),
        size: (image.width_px, image.height_px),
        repeat: false,
    })
}

pub const TAB_BAR: Rgb = rgb(0x1e, 0x1e, 0x1e);
const TAB_ACTIVE: Rgb = rgb(0x3a, 0x3a, 0x3a);
const TAB_TEXT: Rgb = rgb(0xc7, 0xc7, 0xc7);
const TAB_TEXT_DIM: Rgb = rgb(0x8a, 0x8a, 0x8a);
const DIVIDER: Rgb = rgb(0x4a, 0x4a, 0x4a);
const BANNER: Rgb = rgb(0x7a, 0x1e, 0x1e);
const FIND_BAR: Rgb = rgb(0x2b, 0x2b, 0x2b);
const LABEL_BG: Rgb = rgb(0xff, 0xd7, 0x00);
const NOTE: Rgb = rgb(0xff, 0xff, 0x00);
const STAMP_BG: Rgb = rgb(0x20, 0x20, 0x20);
/// The light toast's box.
const POPUP_LIGHT_BG: Rgb = rgb(0xf2, 0xf2, 0xf2);
/// The notice's link (a light blue that reads on the dark box).
const COMMAND_INFO_LINK: Rgb = rgb(0x6c, 0xb6, 0xff);
const NOTE_BG: Rgb = rgb(0xff, 0xf8, 0xc4);
const BAR_BUTTON: Rgb = rgb(0xff, 0xff, 0xff);
const LABEL_TEXT: Rgb = rgb(0x00, 0x00, 0x00);
pub const FIND_ERROR: Rgb = rgb(0xff, 0x6b, 0x6b);
/// How much an unfocused pane fades toward the background, as iTerm2 dims inactive splits.
pub(crate) const DIM_ALPHA: f32 = crate::dim::Dim::LEGACY.amount;

fn srgb_to_linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// The strips of `rect` that lie outside `grid` (its cell grid): top, bottom, then left and right
/// within the grid's rows. Zero-size strips are skipped.
pub fn margins(rect: Rect, grid: Rect) -> Vec<Rect> {
    let bottom = grid.y + grid.h;
    let right = grid.x + grid.w;
    [
        Rect { x: rect.x, y: rect.y, w: rect.w, h: grid.y - rect.y },
        Rect { x: rect.x, y: bottom, w: rect.w, h: rect.y + rect.h - bottom },
        Rect { x: rect.x, y: grid.y, w: grid.x - rect.x, h: grid.h },
        Rect { x: right, y: grid.y, w: rect.x + rect.w - right, h: grid.h },
    ]
    .into_iter()
    .filter(|r| r.w > 0.0 && r.h > 0.0)
    .collect()
}

/// The strips of `outer` outside `inner` (the cell grid), each with its color: the top and
/// bottom across the whole width in `fill.default`, then the left and right of each row in that
/// row's colors (adjacent rows of one color join). They never overlap.
fn margin_strips(outer: Rect, inner: Rect, cell_h: f32, fill: &crate::margins::Fill) -> Vec<(Rect, Rgb)> {
    let mut out = Vec::new();
    let mut put = |rect: Rect, color: Rgb| {
        if rect.w > 0.0 && rect.h > 0.0 {
            out.push((rect, color));
        }
    };
    let (bottom, right) = (inner.y + inner.h, inner.x + inner.w);
    put(Rect { x: outer.x, y: outer.y, w: outer.w, h: inner.y - outer.y }, fill.default);
    put(Rect { x: outer.x, y: bottom, w: outer.w, h: outer.y + outer.h - bottom }, fill.default);
    let rows = if cell_h > 0.0 { (inner.h / cell_h).round() as usize } else { 0 };
    let mut row = 0;
    while row < rows {
        let (l, r) = fill.rows.get(row).copied().unwrap_or((fill.default, fill.default));
        let mut end = row + 1;
        while end < rows && fill.rows.get(end).copied().unwrap_or((fill.default, fill.default)) == (l, r) {
            end += 1;
        }
        let y = inner.y + row as f32 * cell_h;
        // The last row runs to the grid's bottom edge.
        let h = if end == rows { bottom - y } else { (end - row) as f32 * cell_h };
        put(Rect { x: outer.x, y, w: inner.x - outer.x, h }, l);
        put(Rect { x: right, y, w: outer.x + outer.w - right, h }, r);
        row = end;
    }
    out
}

/// Paints the margins of a pane in an opaque window, under its text: the one painter of every
/// pane's margins (the alternate screen's colors included). A strip the window's clear color
/// already shows is not drawn.
pub fn margin_fill(frame: &mut Frame, outer: Rect, inner: Rect, cell_h: f32, fill: &crate::margins::Fill, image_bg: Option<Rgb>) {
    for (rect, color) in margin_strips(outer, inner, cell_h, fill) {
        // A pane with a background image: its veil already shows the pane's color here.
        if image_bg == Some(color) {
            continue;
        }
        let color = rgba(color, 1.0);
        if color != frame.clear {
            frame.quads.push(Quad { rect, color });
        }
    }
}

/// `margin_fill` for a see-through window: each strip is one layer at the pane's `alpha`, or
/// opaque when it is a non-default color (not `pane_bg`) and `opaque_colors` is on (13g).
#[allow(clippy::too_many_arguments)] // a parameter struct would only move the list; callers pass the pieces they already hold
pub fn margin_fill_alpha(frame: &mut Frame, outer: Rect, inner: Rect, cell_h: f32, fill: &crate::margins::Fill, pane_bg: Rgb, alpha: f32, opaque_colors: bool, bg_image: bool) {
    for (rect, color) in margin_strips(outer, inner, cell_h, fill) {
        if bg_image && color == pane_bg {
            continue;
        }
        let a = if opaque_colors && color != pane_bg { 1.0 } else { alpha };
        frame.quads.push(Quad { rect, color: crate::transparency::premultiplied([color.r, color.g, color.b], a) });
    }
}

/// A color for the quad shader. The target is sRGB, so the shader works in linear light.
pub fn rgba(c: Rgb, a: f32) -> [f32; 4] {
    [srgb_to_linear(c.r), srgb_to_linear(c.g), srgb_to_linear(c.b), a]
}

/// iTerm2 draws no cursor at or below this alpha (`iTermTextDrawingHelper.m:3899-3913`).
const CURSOR_MIN_ALPHA: f32 = 0.001;

/// What a cell's underline asks for (`underline::style_for`, the SGR 58 color).
#[derive(Clone, Copy, PartialEq)]
struct Ul {
    style: crate::underline::Style,
    strike: bool,
    overline: bool,
    sgr: Option<Rgb>,
}

/// How the app draws underlines: the two Advanced switches, the face's metrics and the
/// window's scale. The default derives geometry from the cell (previews, tests).
#[derive(Clone, Debug, PartialEq)]
pub struct DrawPrefs {
    /// The pane's rectangle (left, top, right, bottom) when its tab shows several panes, tmux
    /// -CC ones among them.
    pub fx_clip: Option<[f32; 4]>,
    /// The pane may run a multiplexer (tmux, ssh or a program not known yet), so a bare rule
    /// across the whole alternate screen may be a stacked pane's border.
    pub mux_maybe: bool,
    /// `UnderlineHyperlinks`: OSC 8 links get iTerm2's dashes.
    pub underline_hyperlinks: bool,
    /// `SolidUnderlines`: underlines do not break around glyph ink (Task 7).
    pub solid_underlines: bool,
    pub metrics: crate::underline::Metrics,
    pub scale: f32,
    /// What the pane's profile and font say about ligatures (`fonts::span_level`).
    pub ligatures: crate::fonts::LigatureRules,
    /// The ligature level of the Non-ASCII Font (`fonts::ligature_level` of that font).
    pub alt_level: u8,
    /// What the pane's profile and the window say about anti-aliasing and thin strokes.
    pub masks: crate::fonts::MaskRules,
    /// Termurion draws box and block characters itself (`DisableCustomBoxDrawing` off).
    pub custom_boxes: bool,
    /// The pane's profile draws Powerline symbols itself (Draw Powerline Glyphs).
    pub powerline: bool,
    /// `SupportPowerlineExtendedSymbols`.
    pub powerline_extended: bool,
    /// `MakeSomePowerlineSymbolsWide`.
    pub powerline_wide: bool,
    /// The pane's Special Font Config (`render::Renderer::face_table`): the code points it
    /// covers draw in its fonts, remapped when an entry has a destination.
    pub table: Option<std::sync::Arc<crate::font_table::Config>>,
    /// A render plugin's cursor color (its `cursor_color`): the cursor draws in it, as Ghostty
    /// draws the cursor-fx presets, unless a program set one with OSC 12. The effects find the
    /// cursor on screen by this color. None draws the profile's cursor color.
    pub fx_cursor: Option<Rgb>,
    /// The pane's face gives every ASCII glyph one advance. When it does not (a proportional
    /// font), each ASCII cell is its own piece at its cell's x, as iTerm2 draws each glyph at its
    /// cell, so the text stays on the grid the cursor and backgrounds use.
    pub monospace: bool,
    /// The rules the pane's effects read its screen with (its FX profile). None is the Shell rules.
    pub fx_rules: Option<std::sync::Arc<FxRules>>,
    /// The union of every profile's rules, for finding the cursor to anchor on. None is the Shell rules.
    pub fx_find: Option<std::sync::Arc<FxRules>>,
    /// `RedrawOnlyChangedRows`: rebuild only the rows that changed since the last frame.
    pub reuse_rows: bool,
    /// The pane's HDR text and cursor settings against the window's headroom. Off (the default)
    /// draws a pane exactly as an SDR window does.
    pub hdr: crate::hdr::PaneHdr,
    /// `NaturalWidthComplexScripts`: the renderer's shaped-word table, by which complex-script
    /// words are drawn at their natural width (`natural_width`). None (the default) draws every
    /// row on the grid.
    pub natural: Option<crate::natural_width::Natural>,
    /// The live window draws the pane: its natural-width row layouts are recorded for the mouse.
    /// Previews and screenshots leave it off, so they never replace a live pane's layouts.
    pub live: bool,
}

impl Default for DrawPrefs {
    fn default() -> Self {
        DrawPrefs { fx_clip: None, mux_maybe: true, underline_hyperlinks: true, solid_underlines: false, metrics: crate::underline::Metrics { underline_offset: 0.0, thickness: 0.0, x_height: 0.0, baseline: 0.0 }, scale: 1.0, ligatures: STOCK_LIGATURES, alt_level: 2, masks: crate::fonts::MaskRules::STOCK, custom_boxes: true, powerline: false, powerline_extended: true, powerline_wide: true, table: None, fx_cursor: None, monospace: true, fx_rules: None, fx_find: None, reuse_rows: false, hdr: crate::hdr::PaneHdr::default(), natural: None, live: false }
    }
}

/// The stock profile's ligature rules: both switches off, speed preferred, a font at level 2.
pub const STOCK_LIGATURES: crate::fonts::LigatureRules = crate::fonts::LigatureRules { ascii: false, non_ascii: false, prefer_speed: true, level: 2 };

impl DrawPrefs {
    /// The prefs the live frame and a screenshot both draw with: the two Advanced switches from
    /// `globals`, the renderer's face metrics and the window's scale.
    pub fn from_globals(globals: &crate::globals::Globals, metrics: crate::underline::Metrics, scale: f32) -> DrawPrefs {
        DrawPrefs { fx_clip: None, mux_maybe: true, underline_hyperlinks: globals.bool("UnderlineHyperlinks"), solid_underlines: globals.bool("SolidUnderlines"), metrics, scale, ligatures: crate::fonts::LigatureRules { prefer_speed: globals.bool("PreferSpeedToFullLigatureSupport"), ..STOCK_LIGATURES }, alt_level: STOCK_LIGATURES.level, masks: crate::fonts::MaskRules { retina: scale >= 2.0, force_aa_on_retina: globals.bool("ForceAntialiasingOnRetina"), ..crate::fonts::MaskRules::STOCK }, custom_boxes: !globals.bool("DisableCustomBoxDrawing"), powerline: false, powerline_extended: globals.bool("SupportPowerlineExtendedSymbols"), powerline_wide: globals.bool("MakeSomePowerlineSymbolsWide"), table: None, fx_cursor: None, monospace: true, fx_rules: None, fx_find: None, reuse_rows: globals.bool("RedrawOnlyChangedRows"), hdr: crate::hdr::PaneHdr::default(), natural: None, live: false }
    }

    /// The metrics to draw with in a cell of height `ch`: the face's, or (none measured) an
    /// underline on the cell's last pixel and a strikethrough at mid cell.
    fn metrics_for(&self, ch: f32) -> crate::underline::Metrics {
        if self.metrics.thickness > 0.0 {
            self.metrics
        } else {
            crate::underline::Metrics { underline_offset: 0.0, thickness: 1.0, x_height: ch / 2.0, baseline: ch }
        }
    }
}

/// A stretch of cells on one row with one underline style and color.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Run {
    first: usize,
    last: usize,
    style: crate::underline::Style,
    strike: bool,
    overline: bool,
    color: Rgb,
}

/// The row's underline runs: adjacent cells with the same style, strikethrough, overline and
/// final color merge. A pure function of the row (13m splits runs into visual spans).
/// The color is the cell's SGR 58 color, else the profile's, else its final text color.
fn underline_runs(cells: &[CellLook], profile: Option<Rgb>) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for (col, c) in cells.iter().enumerate() {
        let Some(ul) = c.ul.filter(|u| u.style != crate::underline::Style::None || u.strike || u.overline) else { continue };
        let color = crate::underline::color_for(ul.sgr, profile, c.fg);
        match runs.last_mut() {
            Some(r) if r.last + 1 == col && r.style == ul.style && r.strike == ul.strike && r.overline == ul.overline && r.color == color => r.last = col,
            _ => runs.push(Run { first: col, last: col, style: ul.style, strike: ul.strike, overline: ul.overline, color }),
        }
    }
    runs
}

/// Pushes one run's strokes into `frame.underlines`. Dashes are phased by x from the pane's
/// left edge, so a split run keeps the pattern.
fn emit_run(frame: &mut Frame, rect: Rect, row: usize, cell: (f32, f32), run: &Run, draw: &DrawPrefs, geo: Option<&crate::natural_width::ColumnGeometry>) {
    let (cw, ch) = cell;
    let scale = draw.scale.max(1.0);
    let m = draw.metrics_for(ch);
    let top = rect.y + row as f32 * ch;
    let t = crate::underline::thickness(&m, scale);
    let all = crate::underline::strokes(run.style, top + crate::underline::underline_y(&m, ch, scale), top + ch, t, scale);
    let (x0, x1) = match geo {
        Some(g) => (g.x(run.first), g.x(run.last + 1)),
        None => (run.first as f32 * cw, (run.last + 1) as f32 * cw),
    };
    for s in &all {
        for (a, b) in crate::underline::dash_pieces(x0, x1, s) {
            frame.underlines.push(Quad { rect: Rect { x: rect.x + a, y: s.y, w: b - a, h: s.h }, color: rgba(run.color, 1.0) });
        }
    }
    // Strikethrough and overline never break around ink (iTerm2's mask leaves them whole), so they share the strikes list.
    if run.strike {
        let s = crate::underline::snap(crate::underline::Stroke { y: top + crate::underline::strike_y(&m, scale), h: t, on: 0.0, off: 0.0, shift: 0.0 });
        frame.strikes.push(Quad { rect: Rect { x: rect.x + x0, y: s.y, w: x1 - x0, h: s.h }, color: rgba(run.color, 1.0) });
    }
    if run.overline {
        let s = crate::underline::snap(crate::underline::Stroke { y: top, h: t, on: 0.0, off: 0.0, shift: 0.0 });
        frame.strikes.push(Quad { rect: Rect { x: rect.x + x0, y: s.y, w: x1 - x0, h: s.h }, color: rgba(run.color, 1.0) });
    }
}

pub(crate) struct CellLook {
    /// The underline and strikethrough the cell asks for.
    ul: Option<Ul>,
    text: crate::cell_text::CellText,
    fg: Rgb,
    bg: Rgb,
    bold: bool,
    italic: bool,
    /// The background comes from the selection or the cursor.
    selected: bool,
    /// The ligature level the cell's text is shaped at (`fonts::span_level`).
    level: u8,
    /// The mask mode of the cell's text (`fonts::MaskMode::code`).
    mask: u8,
    /// The terminal made the cell two columns (`Flags::WIDE_CHAR`): 13o's width rules widen
    /// cells unicode-width calls narrow (ambiguous, VS16, lone flags), so this, not the text's
    /// width, keeps a wide cell out of a ligature group (S2).
    wide: bool,
    /// The cell joins its neighbors when drawn (an Arabic letter in a right-to-left run): its
    /// run is one text piece, so the font can pick the joining forms.
    joins: bool,
    /// The Special Font Config entry that draws the cell (1 plus its index) and the code point
    /// it draws in place of the first one.
    table: Option<(u16, char)>,
}

/// The ligature level of a cell's text under the pane's rules (`fonts::span_level`): the font
/// the text draws in is the Non-ASCII Font for anything outside ASCII.
fn cell_level(text: &str, draw: &DrawPrefs) -> u8 {
    let ascii = text.is_ascii();
    let c = text.chars().next().unwrap_or(' ');
    let rules = if ascii { draw.ligatures } else { crate::fonts::LigatureRules { level: draw.alt_level, ..draw.ligatures } };
    crate::fonts::span_level(ascii, crate::fonts::fast_path(c, draw.ligatures.ascii), rules)
}

/// The mask mode code of a cell's text under the pane's rules (`fonts::MaskRules::mode`): plain
/// ASCII follows the ASCII switch, anything else the Non-ASCII switch.
fn cell_mask(text: &str, draw: &DrawPrefs, dark: bool) -> u8 {
    draw.masks.mode(text.is_ascii(), dark).code()
}

/// Explicit bidi controls never take part in a ligature piece (13m strips them from the text).
fn bidi_control(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// A one-column non-ASCII cell that Non-ASCII Ligatures may group with its neighbors (P7): wide
/// characters and emoji keep their own piece, and so do bidi controls. A cell the terminal made
/// wide never groups, whatever unicode-width says of its text (S2).
fn groupable(c: &CellLook) -> bool {
    use unicode_width::UnicodeWidthStr;
    !c.wide && !c.text.is_ascii() && c.text.as_str().width() == 1 && !c.text.chars().any(bidi_control)
}

/// The Special Font Config entry (1 plus its index) that draws a cell, and the code point it
/// draws in place of the cell's first one. ASCII never has an entry; a code point the table sends
/// to something that is not a character draws as it was sent.
fn table_cell(table: &crate::font_table::Config, text: &str) -> Option<(u16, char)> {
    let first = text.chars().next().filter(|c| !c.is_ascii())?;
    let (i, drawn) = table.find(u32::from(first))?;
    Some((u16::try_from(i + 1).ok()?, char::from_u32(drawn)?))
}

/// The text a cell draws: its own, with the first code point the table's when an entry remaps it.
fn shown_text(c: &CellLook) -> std::borrow::Cow<'_, str> {
    match c.table {
        Some((_, drawn)) => {
            let first = c.text.chars().next().map_or(0, char::len_utf8);
            std::borrow::Cow::Owned(format!("{drawn}{}", &c.text.as_str()[first..]))
        }
        None => std::borrow::Cow::Borrowed(c.text.as_str()),
    }
}

/// The one rule for whether `next` continues the text piece `prev` is in, two neighboring
/// cells of a row in display order (S3). A joined Arabic run (13m, `CellLook.joins`) is one
/// piece and is never split; nothing else joins it (bidi controls are stripped from it, P9). Any
/// other cell continues only within its font (ASCII, or grouped one-column non-ASCII under
/// Non-ASCII Ligatures, P7) and when no ligature boundary falls between (`ligature_break`).
fn piece_continues(prev: &CellLook, next: &CellLook, group: bool) -> bool {
    // A Special Font Config range boundary ends a piece: a font cannot join across fonts (P7).
    if prev.table.map(|t| t.0) != next.table.map(|t| t.0) {
        return false;
    }
    if prev.joins || next.joins {
        return prev.joins && next.joins;
    }
    !ligature_break(prev, next) && if next.text.is_ascii() { prev.text.is_ascii() } else { group && groupable(next) && groupable(prev) }
}

/// Whether a ligature must not join `prev` and `next`, two neighboring cells: only when one of
/// them is shaped with ligatures, a color change or the selection edge ends the run. A block
/// cursor keeps ligatures whole (`31f52b277`) and recolors only pixels inside the cursor box.
fn ligature_break(prev: &CellLook, next: &CellLook) -> bool {
    (prev.level > 0 || next.level > 0) && (prev.fg != next.fg || prev.selected != next.selected || prev.bold != next.bold || prev.italic != next.italic)
}

/// Find matches to mark in a pane.
pub struct Highlights<'a> {
    pub matches: &'a [crate::find::Match],
    pub color: Rgb,
    /// The Win-click target under the pointer, underlined in `link`.
    pub hover: Option<crate::find::Match>,
    pub link: Rgb,
    /// Shortcut labels, each over the cells from its position.
    pub labels: &'a [(crate::find::Pos, String)],
    /// Annotated text (a yellow underline), with the note's text for a note on show.
    pub notes: &'a [(crate::find::Match, Option<String>)],
    /// How the pane dims (`App::pane_dim`). The app lays the gray quad over the whole pane;
    /// with Dim Only Text `pane_with` dims the text and non-default backgrounds itself.
    pub dim: crate::dim::Dim,
    /// The key window's focused pane at a password prompt: the key glyph replaces the cursor
    /// (`iTermTextDrawingHelper.m:4053-4068`).
    pub key_cursor: bool,
    /// The pane's background alpha (`1 - Transparency`); 1 draws as before.
    pub bg_alpha: f32,
    /// Keep background colors opaque: non-default and selected cells stay solid.
    pub opaque_colors: bool,
    /// The blink phase for text with the blink attribute: false hides it when the profile
    /// allows blinking. True in tests and screenshots.
    pub text_blink_on: bool,
    /// The selections beside the live one (Win-drag, Select Matches), as buffer rows; the live
    /// one is alacritty's and draws from `term.selection`.
    pub selections: &'a [crate::seltext::Sub],
    /// The selected command's rows (buffer rows, inclusive) when one shows: everything else is
    /// shaded and the region outlined (`drawShadeOverNonSelectedCommands:`, 13s Task 9).
    pub command_region: Option<(usize, usize)>,
    /// The shade over the rest of the pane (`cmdsel::shade_color`); None draws none.
    pub shade: Option<[f32; 4]>,
    /// The outline's two frame colors, outer first (`cmdsel::outline_colors`).
    pub outline: [Rgb; 2],
}

/// Whether `sub` covers the cell at buffer `row`, `col` on a `width`-column screen.
pub fn sub_contains(sub: &crate::seltext::Sub, row: usize, col: usize, width: usize) -> bool {
    crate::seltext::row_span(sub, row, width).is_some_and(|(a, b)| col >= a && col <= b)
}

/// What the find bar shows.
pub struct FindBar<'a> {
    pub query: &'a str,
    pub count: &'a str,
    pub mode: &'a str,
    /// The query is not a valid regular expression.
    pub error: bool,
    /// A line under the field while a selected command restricts the search (`cmdsel::NOTICE`).
    pub notice: Option<&'a str>,
    /// How much of a chunked Filter has been read (`setFilterProgress:`): a 2-pixel line along
    /// the bar's bottom edge at that fraction, in `selection`; None while no run is under way.
    pub progress: Option<f32>,
    /// The pane's selection color.
    pub selection: Rgb,
}

/// Draws one pane's visible screen into `rect`.
/// `look` says how the cursor is drawn; `look.visible` false hides it (the blink phase).
pub fn pane(frame: &mut Frame, screen: &Screen, rect: Rect, cell: (f32, f32), focused: bool, look: &CursorLook) {
    pane_with(frame, screen, rect, cell, focused, look, &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None)
}

use crate::fx_profile::{BoxKindRule, BoxRule, CursorKind, FxRules, PaintedMark};

/// The Shell rules, for callers that have no profile.
fn shell_rules() -> &'static FxRules {
    static SHELL: std::sync::OnceLock<FxRules> = std::sync::OnceLock::new();
    SHELL.get_or_init(FxRules::default)
}

/// The cursor's screen row and column, and whether it sits on a wide character; None when
/// the program hid it or it is scrolled off the view.
pub fn cursor_cell(screen: &Screen) -> Option<(usize, usize, bool)> {
    let term = screen.term();
    let content = term.renderable_content();
    if content.cursor.shape == CursorShape::Hidden {
        return None;
    }
    let p = point_to_viewport(content.display_offset, content.cursor.point).filter(|p| p.line < term.screen_lines())?;
    let wide = term.grid()[content.cursor.point].flags.contains(Flags::WIDE_CHAR);
    Some((p.line, p.column.0, wide))
}

fn glyph(term: &alacritty_terminal::Term<crate::screen::Listener>, display_offset: usize, row: usize, col: usize) -> char {
    term.grid()[alacritty_terminal::index::Line(row as i32 - display_offset as i32)][alacritty_terminal::index::Column(col)].c
}

/// The prompt mark's cell (left, top, width, height in window pixels):
/// the first inked cell of the cursor's row (within 8 cells of the region's left edge, a blank
/// after it), when its glyph is in the profile's `prompt_marks`. A wrapped prompt (the cursor below the box's first text row) has it in the box's
/// first columns on the row under the top line instead. None when there is none.
fn prompt_mark_cell(term: &alacritty_terminal::Term<crate::screen::Listener>, display_offset: usize, rules: &FxRules, (row, col): (usize, usize), pane: (usize, usize), input_box: Option<&InputBox>, origin: (f32, f32), (cw, ch): (f32, f32)) -> Option<[f32; 4]> {
    let cols = term.columns();
    if rules.prompt_marks.is_empty() || row >= term.screen_lines() || cols == 0 {
        return None;
    }
    let cell = |r: usize, c: usize| [origin.0 + c as f32 * cw, origin.1 + r as f32 * ch, cw, ch];
    let is_mark = |c: char| rules.prompt_marks.contains(&c);
    // The row under the box's top line, when the cursor is further down than that.
    let first_row = input_box.map(|b| {
        let top = ((b.top - origin.1) / ch).floor().max(0.0) as usize;
        if b.kind == BoxKind::Lines { top + 1 } else { top }
    });
    if let Some(first) = first_row.filter(|&f| f < row) {
        let start = match input_box {
            Some(b) if b.kind == BoxKind::Band => (((b.left - origin.0) / cw).round().max(0.0) as usize).max(pane.0),
            _ => pane.0,
        };
        let end = (start + 3).min(pane.1 + 1).min(cols);
        for r in first..row {
            // The first glyph in the box's first cells; a row of blanks or edge glyphs is no text row.
            let found = (start..end).map(|c| (c, glyph(term, display_offset, r, c))).find(|&(_, g)| g != ' ' && g != '\0');
            match found {
                Some((_, g)) if rules.boxes.edge_glyphs.contains(&g) => continue,
                Some((c, g)) if is_mark(g) => return Some(cell(r, c)),
                Some(_) => return None,
                None => continue,
            }
        }
        // No text row above the cursor's (a band's padding): the cursor's row holds the mark.
    }
    // As the shaders' clMarkLeft did: from the region's left edge, the first inked cell within 8
    // cells is the candidate, and counts when a blank follows and it is not within 2 cells of the cursor.
    let blank = |c: usize| c >= cols || matches!(glyph(term, display_offset, row, c), ' ' | '\0');
    for c in pane.0..(pane.0 + 8).min(cols) {
        if c + 2 > col {
            return None;
        }
        if !blank(c) {
            return (is_mark(glyph(term, display_offset, row, c)) && blank(c + 1)).then(|| cell(row, c));
        }
    }
    None
}

/// A straight vertical border glyph, or a junction where a border meets another (tmux).
fn is_border_glyph(c: char) -> bool {
    matches!(c, '\u{2502}' | '\u{2503}' | '\u{2551}' | '|' | '\u{251C}' | '\u{2524}' | '\u{253C}' | '\u{252C}' | '\u{2534}' | '\u{2523}' | '\u{252B}' | '\u{254B}' | '\u{2533}' | '\u{253B}')
}

/// A glyph where a border meets another: only a border row has it in its cells.
fn is_junction_glyph(c: char) -> bool {
    matches!(c, '\u{251C}' | '\u{2524}' | '\u{253C}' | '\u{252C}' | '\u{2534}' | '\u{2523}' | '\u{252B}' | '\u{254B}' | '\u{2533}' | '\u{253B}'
        | '\u{255F}' | '\u{2562}' | '\u{2560}' | '\u{2563}' | '\u{2566}' | '\u{2569}' | '\u{256C}')
}

/// A frame corner: a pane frame's top or bottom row has one at the pane's edge.
fn is_corner_glyph(c: char) -> bool {
    ('\u{250C}'..='\u{2510}').contains(&c) || ('\u{2514}'..='\u{2518}').contains(&c) || ('\u{256D}'..='\u{2570}').contains(&c)
}

/// Whether a row carries a tmux pane title: two quotes with the title between them, closed
/// by the border line again (`──0 "title"──`).
fn title_row(term: &alacritty_terminal::Term<crate::screen::Listener>, display_offset: usize, row: usize) -> bool {
    let cells: Vec<char> = (0..term.columns()).map(|c| glyph(term, display_offset, row, c)).collect();
    let (Some(first), Some(last)) = (cells.iter().position(|&c| c == '"'), cells.iter().rposition(|&c| c == '"')) else { return false };
    if first >= last {
        return false;
    }
    let inside = &cells[first + 1..last];
    let line = |c: &char| matches!(c, '\u{2500}' | '\u{2501}');
    !inside.windows(3).any(|w| w.iter().all(line)) && cells[last + 1..].iter().find(|&&c| c != ' ').is_none_or(line)
}

/// The rows a column of border glyphs covers around `row`, if it is one at all: at least three
/// rows (or the whole screen when shorter), so a stray `|` in text is not a border.
fn border_run(term: &alacritty_terminal::Term<crate::screen::Listener>, display_offset: usize, col: usize, row: usize) -> Option<(usize, usize)> {
    let lines = term.screen_lines();
    if !is_border_glyph(glyph(term, display_offset, row, col)) {
        return None;
    }
    let mut top = row;
    while top > 0 && is_border_glyph(glyph(term, display_offset, top - 1, col)) {
        top -= 1;
    }
    let mut bottom = row;
    while bottom + 1 < lines && is_border_glyph(glyph(term, display_offset, bottom + 1, col)) {
        bottom += 1;
    }
    (bottom - top + 1 >= 3.min(lines)).then_some((top, bottom))
}

/// The columns (first, last) of the multiplexer pane that holds a cell: the nearest vertical
/// border on each side of it on its row, or the screen's edge when there is none.
fn pane_cols(term: &alacritty_terminal::Term<crate::screen::Listener>, display_offset: usize, row: usize, col: usize) -> (usize, usize) {
    let cols = term.columns();
    let left = (0..col.min(cols)).rev().find(|&c| border_run(term, display_offset, c, row).is_some()).map_or(0, |c| c + 1);
    let right = (col + 1..cols).find(|&c| border_run(term, display_offset, c, row).is_some()).map_or(cols.saturating_sub(1), |c| c - 1);
    (left, right)
}

/// Whether the border columns beside a pane's columns hold a border over rows top to bottom.
fn pane_walled(term: &alacritty_terminal::Term<crate::screen::Listener>, display_offset: usize, (left, right): (usize, usize), top: usize, bottom: usize) -> bool {
    let wall = |c: usize| (top..=bottom).all(|r| is_border_glyph(glyph(term, display_offset, r, c)));
    (left == 0 || wall(left - 1)) && (right + 1 >= term.columns() || wall(right + 1))
}

/// Whether a visible row is a box line: most of the pane's cells (columns `pane`, the whole
/// width without a split) are a horizontal line glyph. A tmux or zellij border row is not one:
/// it has a junction or frame corner at the pane's edge, a junction in its cells, or a pane title.
fn box_line(term: &alacritty_terminal::Term<crate::screen::Listener>, display_offset: usize, row: usize, pane: (usize, usize), rules: &BoxRule) -> bool {
    let cols = term.columns();
    let (left, right) = pane;
    if cols == 0 || right < left || right >= cols {
        return false;
    }
    let n = (left..=right).filter(|&c| rules.line_glyphs.contains(&glyph(term, display_offset, row, c))).count();
    let width = right - left + 1;
    if (n as f32) < width as f32 * rules.line_fill {
        return false;
    }
    let edges = [left.checked_sub(1), Some(right + 1).filter(|&c| c < cols)];
    let border = edges.iter().flatten().any(|&c| {
        let g = glyph(term, display_offset, row, c);
        is_junction_glyph(g) || is_corner_glyph(g)
    });
    let inner = (left..=right).any(|c| is_junction_glyph(glyph(term, display_offset, row, c)));
    !border && !inner && !title_row(term, display_offset, row)
}

/// The shaded band around the cursor cell, as Codex and opencode draw their input: a run of one
/// background color over at least half the columns on the cursor's row, grown up and down over
/// rows with the same run (within 2 cells). It is 2 to 12 rows and at most half the screen,
/// and the rows around it differ over its columns (or are the screen edge). A `▀` row (the rules' edge glyphs) in the
/// band color under it joins as a half row. Returns (top row, bottom row, first col, last col,
/// bottom is a half-block edge row). Colors compare as resolved RGB. The default background is
/// never a band, and neither is a run whose rows above and below are both single strips with the
/// band color past them (a vim window between status lines).
fn band_box(term: &alacritty_terminal::Term<crate::screen::Listener>, palette: &crate::palette::Palette, display_offset: usize, row: usize, col: usize, pane: (usize, usize), rules: &BoxRule) -> Option<(usize, usize, usize, usize, bool)> {
    use alacritty_terminal::index::{Column, Line};
    let (cols, lines) = (term.columns(), term.screen_lines());
    if row >= lines || col >= cols || pane.1 >= cols || col < pane.0 || col > pane.1 {
        return None;
    }
    let width = pane.1 - pane.0 + 1;
    let cell = |r: usize, c: usize| &term.grid()[Line(r as i32 - display_offset as i32)][Column(c)];
    let bg = |r: usize, c: usize| palette.cell_bg_of(cell(r, c));
    // The run of `color` on row `r` that holds column `at`.
    let run = |r: usize, at: usize, color: Rgb| -> Option<(usize, usize)> {
        if bg(r, at) != color {
            return None;
        }
        let mut l = at;
        while l > pane.0 && bg(r, l - 1) == color {
            l -= 1;
        }
        let mut e = at;
        while e < pane.1 && bg(r, e + 1) == color {
            e += 1;
        }
        Some((l, e))
    };
    let color = bg(row, col);
    // The default background is no band: a shell prompt under a colored row would be one.
    if color == palette.bg {
        return None;
    }
    let (left, right) = run(row, col, color)?;
    if ((right - left + 1) as f32) < width as f32 * rules.band_min_width {
        return None;
    }
    let mid = (left + right) / 2;
    let same = |r: usize| run(r, mid, color).is_some_and(|(l, e)| l.abs_diff(left) <= rules.band_tolerance && e.abs_diff(right) <= rules.band_tolerance);
    let (mut top, mut bottom) = (row, row);
    while top > 0 && same(top - 1) {
        top -= 1;
    }
    while bottom + 1 < lines && same(bottom + 1) {
        bottom += 1;
    }
    let rows = bottom - top + 1;
    if rows < rules.band_rows.0 || rows > rules.band_rows.1 || rows as f32 > lines as f32 * rules.band_max_screen {
        return None;
    }
    // A row differs from the band when under half of the band's columns have its color.
    let differs = |r: usize| (left..=right).filter(|&c| bg(r, c) == color).count() * 2 < right - left + 1;
    if top > 0 && !differs(top - 1) {
        return None;
    }
    // An edge row (`▀`): the band color on the upper half of most of the band's columns.
    let edge = bottom + 1 < lines && (left..=right).filter(|&c| rules.edge_glyphs.contains(&cell(bottom + 1, c).c) && palette.color(cell(bottom + 1, c).fg) == color).count() * 2 >= right - left + 1;
    let after = bottom + 1 + edge as usize;
    if after < lines && !differs(after) {
        return None;
    }
    // A vim window between two status lines: each neighbor is one row with the band color
    // again past it.
    let strip_above = top >= 2 && !differs(top - 2);
    let strip_below = after + 1 < lines && !differs(after + 1);
    if strip_above && strip_below {
        return None;
    }
    Some((top, if edge { bottom + 1 } else { bottom }, left, right, edge))
}

/// The screen's rows without a status bar (a top or bottom row with no default background),
/// as seen from the cursor's row.
fn content_rows(term: &alacritty_terminal::Term<crate::screen::Listener>, display_offset: usize, row: usize) -> (usize, usize) {
    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::vte::ansi::{Color, NamedColor};
    let (lines, cols) = (term.screen_lines(), term.columns());
    let bg = |r: usize, c: usize| term.grid()[Line(r as i32 - display_offset as i32)][Column(c)].bg;
    // A status bar is colored all along and unlike the row beside it (a program that paints its
    // whole background, as opencode does, colors both the same).
    let status = |r: usize, beside: usize| r != row && (0..cols).all(|c| bg(r, c) != Color::Named(NamedColor::Background)) && bg(r, 0) != bg(beside, 0);
    let first = if lines > 1 && status(0, 1) { 1 } else { 0 };
    let last = if lines > 1 && status(lines - 1, lines - 2) { lines - 2 } else { lines - 1 };
    (first, last)
}

/// Whether column `col` is a multiplexer's border beside row `row`: a border whose ends meet a
/// junction or the edge of the rows `first` to `last` (a program's own bars do not).
fn mux_wall(term: &alacritty_terminal::Term<crate::screen::Listener>, display_offset: usize, col: usize, row: usize, (first, last): (usize, usize)) -> bool {
    border_run(term, display_offset, col, row).is_some_and(|(top, bottom)| {
        (top <= first || is_junction_glyph(glyph(term, display_offset, top, col))) && (bottom >= last || is_junction_glyph(glyph(term, display_offset, bottom, col)))
    })
}

/// Whether row `r` is mostly line glyphs across columns (left, right), as an input box's line:
/// no frame corner (`╰──╯` is a framed box's edge).
fn input_line(term: &alacritty_terminal::Term<crate::screen::Listener>, display_offset: usize, r: usize, (left, right): (usize, usize), rules: &BoxRule) -> bool {
    let cells = || (left..=right).map(|c| glyph(term, display_offset, r, c));
    cells().filter(|g| rules.line_glyphs.contains(g)).count() as f32 >= (right - left + 1) as f32 * rules.line_fill && !cells().any(is_corner_glyph)
}

/// Whether row `r` is a multiplexer's border over the pane columns (left, right): lines and
/// junctions only, or with a pane's title on it (tmux's `pane-border-status`, which leaves two
/// line cells at each end). `rows` are the first and last content rows.
fn mux_border(term: &alacritty_terminal::Term<crate::screen::Listener>, display_offset: usize, r: usize, (left, right): (usize, usize), (first, last): (usize, usize)) -> bool {
    let cols = term.columns();
    let at = |r: usize, c: usize| glyph(term, display_offset, r, c);
    let line = |g: char| matches!(g, '\u{2500}' | '\u{2501}' | '\u{2550}') || is_junction_glyph(g);
    // tmux has no frame around the screen: a rule that joins one is a program's own.
    if (left == 0 && is_junction_glyph(at(r, 0))) || (right == cols - 1 && is_junction_glyph(at(r, right))) {
        return false;
    }
    if (left..=right).all(|c| line(at(r, c))) {
        return true;
    }
    let ends = |r: usize| right >= left + 4 && [left, left + 1, right - 1, right].into_iter().all(|c| line(at(r, c)));
    if !ends(r) {
        return false;
    }
    if (left, right) != (0, cols - 1) {
        // Beside another pane, a border meets the dividers in junctions.
        return (left == 0 || is_junction_glyph(at(r, left - 1))) && (right == cols - 1 || is_junction_glyph(at(r, right + 1)));
    }
    // Over the whole width nothing joins it. A quoted title is tmux's default; otherwise its
    // first or last content row carries a title too, which a program's captioned rule rarely has.
    let captioned = |r: usize| ends(r) && !line(at(r, left + 2));
    title_row(term, display_offset, r) || (captioned(r) && (captioned(first) || captioned(last)))
}

/// The split multiplexer pane holding the cursor cell, as the pixels (left, top, right, bottom)
/// the effects may draw in; a side with no border is open. None without a split, and on the
/// primary screen, where a rule in the output is no border (tmux uses the alternate one). The
/// top and bottom border rows belong to no pane and are included, so an input box's line that
/// reads like a border stays lit.
fn mux_pane_clip(term: &alacritty_terminal::Term<crate::screen::Listener>, display_offset: usize, rules: &FxRules, (row, col): (usize, usize), rect: Rect, (cw, ch): (f32, f32), mux_maybe: bool) -> Option<[f32; 4]> {
    let (lines, cols) = (term.screen_lines(), term.columns());
    // Under a program known not to be a multiplexer (vim, less) its rules and dividers are its own.
    if !mux_maybe || !term.mode().contains(alacritty_terminal::term::TermMode::ALT_SCREEN) || row >= lines || col >= cols {
        return None;
    }
    let (first, last) = content_rows(term, display_offset, row);
    let left = (0..col).rev().find(|&c| mux_wall(term, display_offset, c, row, (first, last)));
    let right = (col + 1..cols).find(|&c| mux_wall(term, display_offset, c, row, (first, last)));
    let span = (left.map_or(0, |c| c + 1), right.map_or(cols - 1, |c| c - 1));
    let cells = |r: usize| (span.0..=span.1).map(move |c| glyph(term, display_offset, r, c));
    let border = |r: usize| mux_border(term, display_offset, r, span, (first, last));
    // A line whose ends join a divider is the multiplexer's, not an input box's.
    let joined = |r: usize| (span.0 > 0 && is_junction_glyph(glyph(term, display_offset, r, span.0 - 1))) || (span.1 + 1 < cols && is_junction_glyph(glyph(term, display_offset, r, span.1 + 1)));
    let box_row = |r: usize| !joined(r) && input_line(term, display_offset, r, span, &rules.boxes);
    // The cursor's input box: its lines are not borders. Only a tight one counts (text on every
    // row, the prompt mark or the cursor on its first), so a shell between two borders is not one.
    let input_box = (row + 1..(last + 1).min(row + 1 + rules.boxes.bottom_within)).find(|&r| box_row(r)).and_then(|bottom| {
        let top = (first..row).rev().find(|&r| box_row(r))?;
        let marked = top + 1 == row || cells(top + 1).take(3).any(|g| rules.prompt_marks.contains(&g));
        (marked && (top + 1..bottom).all(|r| cells(r).any(|g| g != ' ' && g != '\0'))).then_some((top, bottom))
    });
    let (from, to) = input_box.unwrap_or((row, row));
    let top = (first..from).rev().find(|&r| border(r));
    let bottom = (to + 1..=last).find(|&r| border(r));
    if left.is_none() && right.is_none() && top.is_none() && bottom.is_none() {
        return None;
    }
    let x = |c: usize| rect.x + c as f32 * cw;
    let y = |r: usize| rect.y + r as f32 * ch;
    Some([
        left.map_or(0.0, |c| x(c + 1)),
        top.map_or(if first > 0 { y(first) } else { 0.0 }, y),
        right.map_or(OPEN_EDGE, x),
        bottom.map_or(if last + 1 < lines { y(last + 1) } else { OPEN_EDGE }, |r| y(r + 1)),
    ])
}

/// Past any window's right or bottom edge.
const OPEN_EDGE: f32 = 1.0e7;

/// The cells (top row, bottom row, first col, last col) whose printing after Enter is the
/// program's answer: the multiplexer pane around the effects' cursor, so another tmux pane's
/// output neither holds back nor fires done. Columns stop at a vertical border whose ends meet a
/// junction or the screen's edge (a program's own bars do not); rows stop at the nearest row of
/// nothing but line glyphs across those columns, past the input box's own lines. A status bar (a top or bottom row with no default background) is left out. Without
/// a cursor, None (everything counts).
pub fn output_watch(screen: &Screen, rules: &FxRules) -> Option<(usize, usize, usize, usize)> {
    let term = screen.term();
    let offset = term.grid().display_offset();
    let cols = term.columns();
    let (row, col, _) = effects_cursor(screen, rules)?;
    let (first, last) = content_rows(term, offset, row);
    let wall = |c: usize| mux_wall(term, offset, c, row, (first, last));
    let left = (0..col).rev().find(|&c| wall(c)).map_or(0, |c| c + 1);
    let right = (col + 1..cols).find(|&c| wall(c)).map_or(cols - 1, |c| c - 1);
    let cells = |r: usize| (left..=right).map(move |c| glyph(term, offset, r, c));
    let line = |g: char| matches!(g, '\u{2500}' | '\u{2501}');
    let box_row = |r: usize| input_line(term, offset, r, (left, right), &rules.boxes);
    // A pane border: line glyphs or junctions in every cell (a program's rules carry text or gaps).
    let border = |r: usize| cells(r).all(|g| line(g) || is_junction_glyph(g));
    // A line just under the cursor closes its input box; the box's top line is then skipped too.
    let box_bottom = (row + 1..(last + 1).min(row + 1 + rules.boxes.bottom_within)).find(|&r| box_row(r));
    let box_top = box_bottom.and_then(|_| (first..row).rev().find(|&r| box_row(r)));
    let bottom = (box_bottom.map_or(row + 1, |b| b + 1)..=last).find(|&r| border(r)).map_or(last, |r| r - 1);
    let top = (first..box_top.unwrap_or(row)).rev().find(|&r| border(r)).map_or(first, |r| r + 1);
    Some((top, bottom, left, right))
}

/// The cursor a program paints when it hides the real one: the one reverse-video cell between
/// the lowest two box lines on screen (Claude Code's input box), else the one reverse-video cell
/// on screen when it sits in a shaded band (`band_box`: Codex, opencode). Row, column, wide, as
/// `cursor_cell`.
pub fn painted_cursor(screen: &Screen, rules: &FxRules) -> Option<(usize, usize, bool)> {
    use alacritty_terminal::index::{Column, Line};
    let term = screen.term();
    let offset = term.grid().display_offset();
    let (bx, marks) = (&rules.boxes, &rules.cursor.marks);
    let palette = &screen.palette;
    let marked = |cell: &alacritty_terminal::term::cell::Cell| {
        marks.iter().any(|m| match m {
            PaintedMark::Reverse => cell.flags.contains(Flags::INVERSE),
            PaintedMark::Background(c) => palette.cell_bg_of(cell) == *c,
        })
    };
    let reverse = |rows: std::ops::Range<usize>| {
        rows.flat_map(move |row| {
            let line = &term.grid()[Line(row as i32 - offset as i32)];
            (0..term.columns()).filter(move |&c| marked(&line[Column(c)])).map(move |c| (row, c, line[Column(c)].flags.contains(Flags::WIDE_CHAR)))
        })
    };
    let whole = (0, term.columns().saturating_sub(1));
    let lines = term.screen_lines();
    // tmux leaves the hidden cursor on the active pane's caret, which is the painted cell. That
    // pane wins, even when it is too short to show its box's bottom line.
    let point = term.grid().cursor.point;
    let at = point.line.0 + offset as i32;
    if at >= 0 && (at as usize) < lines {
        let (row, col) = (at as usize, point.column.0);
        let cell = &term.grid()[Line(row as i32 - offset as i32)][Column(col)];
        if marked(cell) {
            let pane = pane_cols(term, offset, row, col);
            let top = (0..row).rev().find(|&r| box_line(term, offset, r, pane, bx) || box_line(term, offset, r, whole, bx));
            // One painted cell between the box's top line and the caret: not a selection.
            if top.is_some_and(|top| reverse(top + 1..row + 1).all(|(r, c, _)| c < pane.0 || c > pane.1 || (r, c) == (row, col))) {
                return Some((row, col, cell.flags.contains(Flags::WIDE_CHAR)));
            }
        }
    }
    // Every box with one reverse cell in it: tmux panes stacked or side by side can each hold
    // a Claude Code. Whole-width boxes are read from the bottom up.
    let mut found: Vec<(usize, usize, bool)> = Vec::new();
    // Each found cell's box, top and bottom line rows.
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut below = lines;
    while found.len() < 8 {
        let Some(bottom) = (1..below).rev().find(|&r| box_line(term, offset, r, whole, bx)) else { break };
        let Some(top) = (0..bottom).rev().find(|&r| box_line(term, offset, r, whole, bx)) else { break };
        let mut cells = reverse(top + 1..bottom);
        match cells.next().filter(|_| cells.next().is_none()) {
            Some(one) => {
                found.push(one);
                spans.push((top, bottom));
                below = top;
            }
            // A tmux border or a rule in the output: its top line may be a box's bottom.
            None => below = bottom,
        }
    }
    // A box in a split pane: a reverse cell with a line row just under it and one above, over
    // the pane's columns, and no other reverse cell between the two.
    for (row, col, wide) in reverse(0..lines).take(8) {
        let pane = pane_cols(term, offset, row, col);
        if pane == whole || found.contains(&(row, col, wide)) {
            continue;
        }
        let Some(bottom) = (row + 1..lines.min(row + 1 + bx.bottom_within)).find(|&r| box_line(term, offset, r, pane, bx)) else { continue };
        let Some(top) = (0..row).rev().find(|&r| box_line(term, offset, r, pane, bx)) else { continue };
        if !pane_walled(term, offset, pane, top, bottom) {
            continue;
        }
        if reverse(top + 1..bottom).all(|(r, c, _)| c < pane.0 || c > pane.1 || (r, c) == (row, col)) {
            found.push((row, col, wide));
            spans.push((top, bottom));
        }
    }
    if found.len() > 1 {
        // The pane being typed in: where the hidden cursor landed after the last keystroke,
        // else where it is now (the last thing tmux drew). Same pane first, then nearest row.
        // An echo counts only inside a box: a pane switch's first character is tmux's border.
        let in_box = |(line, col): (i32, usize)| {
            let row = line + offset as i32;
            found.iter().zip(&spans).any(|(&(r, c, _), &(top, bottom))| {
                let pane = pane_cols(term, offset, r, c);
                row > top as i32 && row < bottom as i32 && col >= pane.0 && col <= pane.1
            })
        };
        let at = screen.echo_at.filter(|&e| in_box(e)).unwrap_or((term.grid().cursor.point.line.0, term.grid().cursor.point.column.0));
        let (at_row, at_col) = (at.0 + offset as i32, at.1);
        return found.into_iter().min_by_key(|&(row, col, _)| {
            let pane = pane_cols(term, offset, row, col);
            let apart = (row as i32 - at_row).unsigned_abs();
            (at_col < pane.0 || at_col > pane.1, apart)
        });
    }
    if let Some(one) = found.pop() {
        return Some(one);
    }
    // A band: exactly one reverse cell on screen, and it sits in a band box. The scan stops at
    // a second cell, so band_box runs once at most.
    let mut cells = reverse(0..term.screen_lines());
    let one = cells.next()?;
    if cells.next().is_some() {
        return None;
    }
    band_box(term, &screen.palette, offset, one.0, one.1, pane_cols(term, offset, one.0, one.1), bx).map(|_| one)
}

/// Whether a box of the rules' kind surrounds the cursor cell: input lines above and just below
/// it, or a shaded band. The same reading the effects use for their ring, without the pixels.
pub fn has_box(screen: &Screen, rules: &BoxRule, row: usize, col: usize) -> bool {
    let term = screen.term();
    let offset = term.grid().display_offset();
    let (lines, cols) = (term.screen_lines(), term.columns());
    if row >= lines || col >= cols {
        return false;
    }
    let pane = pane_cols(term, offset, row, col);
    let whole = (0, cols.saturating_sub(1));
    let lines_in = |pane: (usize, usize)| {
        let bottom = (row + 1..lines.min(row + 1 + rules.bottom_within)).find(|&r| box_line(term, offset, r, pane, rules));
        let top = (0..row).rev().find(|&r| box_line(term, offset, r, pane, rules));
        match (top, bottom) {
            (Some(t), Some(b)) => pane == whole || pane_walled(term, offset, pane, t, b),
            _ => false,
        }
    };
    if matches!(rules.kind, BoxKindRule::Lines | BoxKindRule::Either) && (lines_in(pane) || (pane != whole && lines_in(whole))) {
        return true;
    }
    matches!(rules.kind, BoxKindRule::Band | BoxKindRule::Either) && band_box(term, &screen.palette, offset, row, col, pane, rules).is_some()
}

/// The cursor the effects anchor on: the real one, else (unless the rules say the app's cursor
/// is always real) the one the app paints.
pub fn effects_cursor(screen: &Screen, rules: &FxRules) -> Option<(usize, usize, bool)> {
    match rules.cursor.kind {
        CursorKind::Real => cursor_cell(screen),
        CursorKind::Painted | CursorKind::Either => cursor_cell(screen).or_else(|| painted_cursor(screen, rules)),
    }
}

/// What a set of FX rules finds in a screen, for the settings preview. Rows and columns count
/// from 0; the box rows are the first and last row it covers.
#[derive(Debug, PartialEq)]
pub struct FxFound {
    pub cursor: Option<(usize, usize, bool)>,
    pub input_box: Option<(BoxKind, usize, usize)>,
    pub prompt_mark: Option<(usize, usize, char)>,
}

/// Runs the same cursor, box and prompt mark reading the effects use, with these rules.
pub fn fx_found(screen: &Screen, rules: &FxRules) -> FxFound {
    let (cell, rows, cols) = ((10.0_f32, 20.0_f32), screen.term().screen_lines(), screen.term().columns());
    let rect = Rect { x: 0.0, y: 0.0, w: cols as f32 * cell.0, h: rows as f32 * cell.1 };
    let draw = DrawPrefs { fx_cursor: Some(crate::palette::rgb(255, 0, 0)), fx_rules: Some(std::sync::Arc::new(rules.clone())), ..Default::default() };
    let mut frame = Frame::default();
    pane_with(&mut frame, screen, rect, cell, true, &crate::cursor_look::CursorLook::shown(true), &draw, None, crate::render::DEFAULT_FACE, None);
    let row_of = |y: f32| (y / cell.1).floor().max(0.0) as usize;
    let fx = frame.fx;
    let input_box = fx.as_ref().and_then(|f| f.input_box).map(|b| {
        // A half row edge ends in the middle of its row, a whole row at the next one's top.
        let last = if b.bottom % cell.1 == 0.0 { row_of(b.bottom).saturating_sub(1) } else { row_of(b.bottom) };
        (b.kind, row_of(b.top), last)
    });
    let term = screen.term();
    let prompt_mark = fx.and_then(|f| f.prompt_mark).map(|m| {
        let (row, col) = (row_of(m[1]), (m[0] / cell.0).floor() as usize);
        (row, col, glyph(term, term.grid().display_offset(), row, col))
    });
    FxFound { cursor: effects_cursor(screen, rules), input_box, prompt_mark }
}

/// Whether the cursor blinks where someone can see it: a program that hid it (DECTCEM) or
/// scrolled it off the view leaves nothing to blink, so no blink clock runs for it.
pub fn cursor_blinks_shown(screen: &Screen) -> bool {
    screen.cursor_blinks() && cursor_cell(screen).is_some()
}

/// The leftmost visual column of the cells `col..col + cells` of a row in display order `order`.
fn visual_start(order: Option<&crate::bidi::Order>, col: usize, cells: usize) -> usize {
    order.and_then(|o| crate::bidi::visual_spans(o, col..col + cells).first().map(|r| r.start)).unwrap_or(col)
}

/// Where a composition starts: the cursor's cell, whether or not a program hid the cursor
/// (iTerm2 draws marked text regardless); the bottom-left of the visible grid when a scrolled
/// view has the cursor off screen.
pub fn ime_cell(screen: &Screen) -> (usize, usize) {
    let term = screen.term();
    match point_to_viewport(term.grid().display_offset(), term.grid().cursor.point).filter(|p| p.line < term.screen_lines()) {
        Some(p) => (p.line, p.column.0),
        None => (term.screen_lines().saturating_sub(1), 0),
    }
}

/// The find bar's row above a browser page: the bar's colour across the whole row, so the page's
/// edge is clean left of the (right-aligned) bar.
pub fn find_strip(frame: &mut Frame, row: Rect) {
    frame.quads.push(Quad { rect: row, color: rgba(FIND_BAR, 1.0) });
}

/// The find bar's height: one row of text and its padding, two rows with a notice. The browser
/// pane's strip is cut to the same height (`browser_find::split`).
pub fn find_bar_height(ch: f32, notice: bool) -> f32 {
    if notice { 2.0 * ch + 8.0 } else { ch + 8.0 }
}

/// Draws the find bar at the top right of `pane`, over the text. Returns the mode label's
/// rectangle, which opens the mode menu when clicked.
pub fn find_bar(frame: &mut Frame, bar: &FindBar, pane: Rect, cell: (f32, f32)) -> Rect {
    const FIELD: usize = 24;
    let (cw, ch) = cell;
    let mode = format!("[{}]", bar.mode);
    let chars = (1 + FIELD + 2 + bar.count.chars().count() + 2 + mode.chars().count() + 1).max(bar.notice.map_or(0, |n| n.chars().count() + 2));
    let w = (chars as f32 * cw).min(pane.w);
    let r = Rect { x: pane.x + pane.w - w, y: pane.y, w, h: find_bar_height(ch, bar.notice.is_some()) };
    frame.quads.push(Quad { rect: r, color: rgba(FIND_BAR, 1.0) });
    if let Some(p) = bar.progress {
        let w = (r.w * p.clamp(0.0, 1.0)).max(0.0);
        frame.quads.push(Quad { rect: Rect { x: r.x, y: r.y + r.h - 2.0, w, h: 2.0 }, color: rgba(bar.selection, 1.0) });
    }
    // The pane's text under the bar is cut off where the bar starts.
    cut_rows_from(frame, r, ch);
    // The end of a long query stays in view, with a caret after it.
    let shown: String = {
        let n = bar.query.chars().count();
        bar.query.chars().skip(n.saturating_sub(FIELD - 1)).collect()
    };
    let field = format!("{shown}_");
    let span = |text: String, color: Rgb| Span { text, color, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    let y = r.y + 4.0;
    let query_color = if bar.error { FIND_ERROR } else { TAB_TEXT };
    frame.rows.push(TextRow {
        x: r.x + cw,
        y,
        spans: vec![span(format!("{field:<FIELD$}  {}", bar.count), query_color)].into(),
        clip: r,
        scale: 1.0,
        face: crate::render::DEFAULT_FACE,
        gain: 1.0,
    });
    if let Some(notice) = bar.notice {
        frame.rows.push(TextRow { x: r.x + cw, y: y + ch, spans: vec![span(notice.to_string(), TAB_TEXT_DIM)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    let mode_x = r.x + (1 + FIELD + 2 + bar.count.chars().count() + 2) as f32 * cw;
    let mode_rect = Rect { x: mode_x, y: r.y, w: mode.chars().count() as f32 * cw, h: r.h };
    frame.rows.push(TextRow { x: mode_x, y, spans: vec![span(mode, TAB_TEXT_DIM)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    mode_rect
}

/// The rectangles of the old find bar a click lands on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OldFind {
    /// The field's left end, which opens the mode menu.
    pub mode: Rect,
    pub previous: Rect,
    pub next: Rect,
    pub close: Rect,
}

/// The find bar in `FindView.xib`'s old layout (`UseOldStyleDropDownViews`): a 288 by 28 point box
/// at the pane's top right with the search field, the previous/next pair and the close button at
/// the xib's frames (`dropdown_views::find_layout`, origin bottom-left, so y is flipped). The
/// xib's points become pixels by `scale` (the window's DPI scale). Returns the click targets.
pub fn find_bar_old(frame: &mut Frame, bar: &FindBar, pane: Rect, cell: (f32, f32), scale: f32) -> OldFind {
    let l = crate::dropdown_views::find_layout(true);
    let (w, h) = ((l.size.0 * scale).min(pane.w), l.size.1 * scale);
    let r = Rect { x: pane.x + pane.w - w, y: pane.y, w, h };
    let at = |f: crate::dropdown_views::Frame| Rect { x: r.x + f.x * scale, y: r.y + (h - (f.y + f.h) * scale), w: f.w * scale, h: f.h * scale };
    frame.quads.push(Quad { rect: r, color: rgba(FIND_BAR, 1.0) });
    cut_rows_from(frame, r, cell.1);
    let field = at(l.field);
    frame.quads.push(Quad { rect: field, color: rgba(rgb(0, 0, 0), 0.35) });
    if let Some(p) = bar.progress {
        frame.quads.push(Quad { rect: Rect { x: r.x, y: r.y + r.h - 2.0, w: (r.w * p.clamp(0.0, 1.0)).max(0.0), h: 2.0 }, color: rgba(bar.selection, 1.0) });
    }
    let span = |text: String, color: Rgb| Span { text, color, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    let color = if bar.error { FIND_ERROR } else { TAB_TEXT };
    let room = ((field.w - cell.0 * 2.0) / cell.0).max(1.0) as usize;
    let n = bar.query.chars().count();
    let shown: String = bar.query.chars().skip(n.saturating_sub(room.saturating_sub(1))).collect();
    let text_y = |b: Rect| b.y + ((b.h - cell.1) / 2.0).max(0.0);
    frame.rows.push(TextRow { x: field.x + cell.0, y: text_y(field), spans: vec![span(format!("{shown}_"), color)].into(), clip: field, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    let arrows = at(l.arrows);
    let (a, b) = crate::dropdown_views::ARROW_SEGMENTS;
    let (a, b) = (a * scale, b * scale);
    let previous = Rect { x: arrows.x, y: arrows.y, w: a, h: arrows.h };
    let next = Rect { x: arrows.x + a, y: arrows.y, w: b, h: arrows.h };
    frame.rows.push(TextRow { x: previous.x + (a - cell.0) / 2.0, y: text_y(arrows), spans: vec![span("<".into(), TAB_TEXT)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    frame.rows.push(TextRow { x: next.x + (b - cell.0) / 2.0, y: text_y(arrows), spans: vec![span(">".into(), TAB_TEXT)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    let close = at(l.close);
    frame.rows.push(TextRow { x: close.x + (close.w - cell.0) / 2.0, y: text_y(close), spans: vec![span("x".into(), TAB_TEXT_DIM)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    OldFind { mode: Rect { x: field.x, y: field.y, w: (cell.0 * 2.0).min(field.w), h: field.h }, previous, next, close }
}

/// The paste view's left edge in its pane, points (`iTermPasteViewManager.m:109`).
const PASTE_VIEW_LEFT: f32 = 20.0;

/// What a click on the paste view lands on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PasteHits {
    pub view: Rect,
    pub cancel: Rect,
    /// The keyboard button, drawn only while the paste waits for the prompt.
    pub keyboard: Option<Rect>,
    /// The hint callout under the button.
    pub hint: Option<Rect>,
}

/// The paste progress view at the pane's top right, in `PasteView.xib`'s (old) or
/// `MinimalPasteView.xib`'s (new) frames (`dropdown_views::paste_layout`, origin bottom-left, so y is
/// flipped): the label, the bar filled to `fraction`, Cancel, and while `waiting` the keyboard button
/// (lit when `passthrough`) a gap left of Cancel with the queued-keystrokes `hint` under it.
/// `view` is how far the view has slid in from above the pane and faded in (`updateFrame`) or
/// out (`closeWithCompletion:`); the part above the pane's top is cut off, as the pane's view
/// clips it. `under` is the color behind the view, which text fades toward. The new style has
/// the view's own drop shadow (`viewDidLoad`).
#[allow(clippy::too_many_arguments)]
pub fn paste_view(frame: &mut Frame, pane: Rect, cell: (f32, f32), scale: f32, old_style: bool, label: &str, fraction: f32, waiting: bool, passthrough: bool, hint: Option<crate::paste_view::HintLook>, view: crate::paste_view::ViewLook, under: Rgb) -> PasteHits {
    let l = crate::dropdown_views::paste_layout(old_style);
    let (w, h) = ((l.size.0 * scale).min((pane.w - PASTE_VIEW_LEFT * scale).max(0.0)), l.size.1 * scale);
    let alpha = view.alpha.clamp(0.0, 1.0);
    // 20 points in from the pane's left, as `showDropDownInView:` puts it; the find bar is at the right.
    let r = Rect { x: pane.x + PASTE_VIEW_LEFT * scale, y: pane.y - view.rise * h, w, h };
    let at = |f: crate::dropdown_views::Frame| Rect { x: r.x + f.x * scale, y: r.y + (h - (f.y + f.h) * scale), w: f.w * scale, h: f.h * scale };
    // The pane's top edge clips what has not slid in yet.
    let crop = |q: Rect| -> Option<Rect> {
        let top = q.y.max(pane.y);
        let bottom = q.y + q.h;
        (bottom > top).then_some(Rect { y: top, h: bottom - top, ..q })
    };
    let quad = |frame: &mut Frame, q: Rect, color: [f32; 4]| {
        if let Some(q) = crop(q) {
            frame.quads.push(Quad { rect: q, color });
        }
    };
    let clip_of = |c: Rect| crop(c).unwrap_or(Rect { h: 0.0, ..c });
    if !old_style && alpha > 0.0 {
        // `shadowOffset` (2, -2), blur 2, black at 0.3: two layers whose falloff is the blur's.
        let shadow = Rect { x: r.x + 2.0 * scale, y: r.y + 2.0 * scale, ..r };
        for (grow, a) in [(2.0, 0.075), (1.0, 0.225)] {
            let g = grow * scale;
            quad(frame, Rect { x: shadow.x - g, y: shadow.y - g, w: shadow.w + 2.0 * g, h: shadow.h + 2.0 * g }, rgba(rgb(0, 0, 0), a * alpha));
        }
    }
    quad(frame, r, rgba(FIND_BAR, alpha));
    cut_rows_from(frame, r, cell.1);
    let text_color = |c: Rgb| blend(under, c, alpha);
    let span = |text: String, color: Rgb| Span { text, color: text_color(color), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    let text_y = |b: Rect| b.y + ((b.h - cell.1) / 2.0).max(0.0);
    let text_at = |frame: &mut Frame, b: Rect, text: &str, color: Rgb, clip: Rect| frame.rows.push(TextRow { x: b.x + ((b.w - text.chars().count() as f32 * cell.0) / 2.0).max(0.0), y: text_y(b), spans: vec![span(text.to_string(), color)].into(), clip: clip_of(clip), scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    let lab = at(l.label);
    frame.rows.push(TextRow { x: lab.x, y: text_y(lab), spans: vec![span(label.to_string(), TAB_TEXT)].into(), clip: clip_of(lab), scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    let bar = at(l.bar);
    let mut bar_w = bar.w;
    let cancel = at(l.cancel);
    // The bar gives up the room of the keyboard button while it shows (`setWaitingForPrompt:`).
    let keyboard = waiting.then_some(Rect { x: cancel.x - cancel.w - crate::paste_view::BUTTON_GAP * scale, y: cancel.y, w: cancel.w, h: cancel.h });
    if let Some(k) = keyboard {
        bar_w = (bar_w - (k.w + crate::paste_view::BUTTON_GAP * scale)).max(0.0);
    }
    quad(frame, Rect { w: bar_w, ..bar }, rgba(rgb(0, 0, 0), 0.35 * alpha));
    quad(frame, Rect { w: bar_w * fraction.clamp(0.0, 1.0), ..bar }, rgba(rgb(0x3b, 0x78, 0xd8), alpha));
    text_at(frame, cancel, l.cancel_text, TAB_TEXT, r);
    if let Some(k) = keyboard {
        if passthrough {
            quad(frame, k, rgba(rgb(0x3b, 0x78, 0xd8), 0.45 * alpha));
        }
        text_at(frame, k, "\u{2328}", if passthrough { TAB_TEXT } else { TAB_TEXT_DIM }, r);
    }
    let hint_rect = keyboard.zip(hint).map(|(k, look)| paste_hint(frame, k, pane, cell, scale, look, under));
    PasteHits { view: r, cancel, keyboard, hint: hint_rect }
}

/// The queued-typing hint (`iTermPasteQueuedHintView`): a rounded callout of the message in
/// 220 points at most, a triangular pointer to the middle of `target` (the keyboard button), under
/// the button in the top half of `bounds` and above it elsewhere. It springs in from the
/// button's side by `look.offset` of 14 points and fades with `look.alpha`, the text with the box
/// (the layer's opacity), over its drop shadow (offset 2 points down, blur 8, black at 0.35).
/// `under` is the color behind the callout, which the text fades toward. Returns its box.
pub fn paste_hint(frame: &mut Frame, target: Rect, bounds: Rect, cell: (f32, f32), scale: f32, look: crate::paste_view::HintLook, under: Rgb) -> Rect {
    use crate::paste_view as pv;
    let a = look.alpha.clamp(0.0, 1.0);
    let span = |text: String| Span { text, color: blend(under, TAB_TEXT, a), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    let cols = (((pv::HINT_MAX_WIDTH - 2.0 * pv::PADDING_H) * scale) / cell.0).floor().max(8.0) as usize;
    let lines = wrap_words(pv::QUEUED_HINT, cols);
    let text_w = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as f32 * cell.0;
    let (pad_h, pad_v, ph, hw) = (pv::PADDING_H * scale, pv::PADDING_V * scale, pv::POINTER_HEIGHT * scale, pv::POINTER_HALF_WIDTH * scale);
    let body_h = lines.len() as f32 * cell.1 + 2.0 * pad_v;
    let (w, h) = (text_w + 2.0 * pad_h, body_h + ph);
    let below = target.y + target.h / 2.0 < bounds.y + bounds.h / 2.0;
    let x = (target.x + target.w / 2.0 - w / 2.0).clamp(bounds.x + 2.0, (bounds.x + bounds.w - w - 2.0).max(bounds.x + 2.0));
    let rest = if below { target.y + target.h + scale } else { target.y - h - scale };
    let y = rest + (if below { -1.0 } else { 1.0 }) * pv::SPRING_TRAVEL * scale * look.offset;
    let body = Rect { x, y: if below { y + ph } else { y }, w, h: body_h };
    let tip_x = (target.x + target.w / 2.0).clamp(x + pv::CORNER_RADIUS * scale + hw, x + w - pv::CORNER_RADIUS * scale - hw);
    let border = rgba(rgb(0x55, 0x55, 0x55), a);
    let fill = rgba(rgb(0x2b, 0x2b, 0x2b), a);
    let radius = pv::CORNER_RADIUS * scale;
    let edge = scale.max(1.0);
    cut_rows_from(frame, Rect { x, y, w, h }, cell.1);
    // The shadow, outermost layer first: each layer adds what the blur's falloff gains there.
    for (grow, alpha) in pv::shadow_layers() {
        let g = grow * scale;
        let rect = Rect { x: body.x - g, y: body.y + pv::SHADOW_DROP * scale - g, w: body.w + 2.0 * g, h: body.h + 2.0 * g };
        rounded_box(&mut frame.quads, rect, radius + g, rgba(rgb(0, 0, 0), alpha * a));
    }
    rounded_box(&mut frame.quads, body, radius, border);
    rounded_box(&mut frame.quads, Rect { x: body.x + edge, y: body.y + edge, w: body.w - 2.0 * edge, h: body.h - 2.0 * edge }, (radius - edge).max(0.0), fill);
    // The pointer: one-pixel slices narrowing toward the tip, over the body's edge.
    let steps = ph.ceil().max(1.0) as usize;
    for i in 0..steps {
        let t = (i as f32 + 0.5) / steps as f32;
        let half = hw * (1.0 - t);
        let (sy, sh) = if below { (body.y - 1.0 - i as f32, 1.0) } else { (body.y + body.h + i as f32, 1.0) };
        frame.quads.push(Quad { rect: Rect { x: tip_x - half - edge, y: sy, w: 2.0 * half + 2.0 * edge, h: sh }, color: border });
        frame.quads.push(Quad { rect: Rect { x: tip_x - half, y: sy, w: 2.0 * half, h: sh }, color: fill });
    }
    for (i, line) in lines.into_iter().enumerate() {
        frame.rows.push(TextRow { x: body.x + pad_h, y: body.y + pad_v + i as f32 * cell.1, spans: vec![span(line)].into(), clip: body, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    Rect { x, y, w, h }
}

/// The copy-mode cursor as the live window draws it: on the grid, and with
/// `NaturalWidthComplexScripts` (`natural`) moved to its column's drawn left edge once the
/// pane's rows are built (a deferred pane builds them only when the frame settles).
pub fn copy_cursor_live(frame: &mut Frame, rect: Rect, cell: (f32, f32), row: usize, col: usize, selecting: bool, natural: Option<&crate::natural_width::Natural>) {
    let from = frame.mark(List::Overlay);
    copy_cursor(frame, rect, cell, row, col, selecting);
    if let Some(n) = natural {
        let to = frame.mark(List::Overlay);
        frame.follow_natural(NaturalCursor { from, to, words: n.0.clone(), origin: (rect.x, rect.y), cw: cell.0, row, col });
    }
}

/// iTerm2's Copy Mode cursor: a flag in the lower third of the cell at `row`, `col` (on
/// screen), white, or light blue while selecting, with a black edge, on the grid
/// (`copy_cursor_live` moves it onto a natural-width row's drawn columns).
pub fn copy_cursor(frame: &mut Frame, rect: Rect, cell: (f32, f32), row: usize, col: usize, selecting: bool) {
    const SLICES: usize = 4;
    let (cw, ch) = cell;
    let x = rect.x + col as f32 * cw;
    let y = rect.y + row as f32 * ch;
    let (top, h) = (y + ch * 2.0 / 3.0, ch / 3.0 / SLICES as f32);
    let fill = if selecting { rgb(0xc1, 0xde, 0xff) } else { rgb(0xff, 0xff, 0xff) };
    // A triangle pointing up at the text, drawn as slices that widen toward the bottom.
    let slice = |i: usize, grow: f32| {
        let w = cw * (i + 1) as f32 / SLICES as f32;
        Rect { x: x + (cw - w) / 2.0 - grow, y: top + i as f32 * h - grow, w: w + 2.0 * grow, h: h + 2.0 * grow }
    };
    for i in 0..SLICES {
        frame.overlay.push(Quad { rect: slice(i, 1.0), color: rgba(rgb(0, 0, 0), 1.0) });
    }
    for i in 0..SLICES {
        frame.overlay.push(Quad { rect: slice(i, 0.0), color: rgba(fill, 1.0) });
    }
}

/// The cursor guide: a band of `color` (with its alpha) across the pane on screen row `row`.
pub fn cursor_guide(frame: &mut Frame, rect: Rect, cell: (f32, f32), row: usize, color: [f32; 4]) {
    let r = Rect { x: rect.x, y: rect.y + row as f32 * cell.1, w: rect.w, h: cell.1 };
    frame.quads.push(Quad { rect: r, color });
}

/// Per-line timestamps, in the profile's foreground on a 0.9-alpha block of its background
/// (`colors` is that pair), as iTerm2 draws every mode (`iTermTimestampDrawHelper.m`
/// `drawBackgroundInFrame:`). With no `column` each label is right-aligned on its screen row,
/// over the text, which stops where the label starts. With a `column` (Adjacent) the labels
/// form one block ending at the column's right edge: every label starts at the same x, and a
/// label equal to the one on the row above is two 1 px lines (`drawString:...`,
/// `rowIsRepeat:`). A block wider than the column extends left over the text, which then stops
/// where the block starts (`frameForStringGivenWidth:`, `x = MAX(0, maxX - w)`); it is never cut.
pub fn timestamps(frame: &mut Frame, labels: &[(usize, String)], rect: Rect, cell: (f32, f32), column: Option<Rect>, colors: (Rgb, Rgb)) {
    // It changes what the frame holds: deferred rows go in first.
    frame.settle();
    let (cw, ch) = cell;
    let (fg, bg) = colors;
    let span = |text: &str| Span { text: text.to_string(), color: fg, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    // The pane's text on a row, and its underlines and strikes, stop where its label's block starts.
    let clip_text = |frame: &mut Frame, y: f32, x: f32| {
        for r in frame.rows.iter_mut().filter(|r| r.y == y && r.clip.x + r.clip.w > x) {
            r.clip.w = (x - r.clip.x).max(0.0);
        }
        let band = Rect { x, y, w: 1.0e6, h: ch };
        cut_quads(frame, band);
        cut_glyphs(frame, band);
    };
    if let Some(col) = column {
        let right = col.x + col.w;
        let x = (right - crate::stamps::block_width(cw, labels)).max(rect.x);
        let over_text = x < rect.x + rect.w;
        let clip = Rect { x, w: right - x, ..col };
        let mut prev: Option<(usize, &str)> = None;
        for (row, text) in labels {
            let y = col.y + *row as f32 * ch;
            if over_text {
                clip_text(frame, y, x);
            }
            frame.quads.push(Quad { rect: Rect { x, y, w: right - x, h: ch }, color: rgba(bg, 0.9) });
            let repeat = prev.is_some_and(|(r, t)| r + 1 == *row && t == text);
            prev = Some((*row, text));
            if repeat {
                // The center of a repeat is 10 px into the block (`center = x + 10`).
                for dx in [-1.0, 1.0] {
                    frame.quads.push(Quad { rect: Rect { x: x + 10.0 + dx, y, w: 1.0, h: ch }, color: rgba(fg, 1.0) });
                }
                continue;
            }
            frame.rows.push(TextRow { x, y, spans: vec![span(text)].into(), clip, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
        return;
    }
    let right = rect.x + rect.w;
    for (row, text) in labels {
        let n = text.chars().count() as f32;
        let y = rect.y + *row as f32 * ch;
        let bg_rect = Rect { x: right - (n + 2.0) * cw, y, w: (n + 2.0) * cw, h: ch };
        frame.quads.push(Quad { rect: bg_rect, color: rgba(bg, 0.9) });
        clip_text(frame, y, bg_rect.x);
        frame.rows.push(TextRow { x: right - (n + 1.0) * cw, y, spans: vec![span(text)].into(), clip: rect, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
}

/// The tallest band `fill_polygon` fills (a smear is a cell or two; a profile's absurd values
/// must not make a frame loop for ever).
const POLYGON_MAX_BAND: f32 = 16384.0;

/// The first and last row of pixel bands a polygon covers, None for a polygon that cannot be
/// drawn: a point that is not finite, or a band taller than any pane.
pub fn polygon_band(points: &[(f32, f32)]) -> Option<(f32, f32)> {
    let top = points.iter().map(|p| p.1).fold(f32::INFINITY, f32::min).floor();
    let bottom = points.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max).ceil();
    if !top.is_finite() || !bottom.is_finite() || points.iter().any(|p| !p.0.is_finite() || !p.1.is_finite()) || bottom - top > POLYGON_MAX_BAND {
        return None;
    }
    Some((top, bottom))
}

/// Fills a convex polygon with one-pixel horizontal bands (a path renderer is not worth it
/// for the cursor's smear). Fewer than three points, or points that cannot be drawn, push
/// nothing.
pub fn fill_polygon(quads: &mut Vec<Quad>, points: &[(f32, f32)], color: [f32; 4]) {
    if points.len() < 3 {
        return;
    }
    let Some((top, bottom)) = polygon_band(points) else { return };
    let mut y = top;
    while y < bottom {
        let cy = y + 0.5;
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for i in 0..points.len() {
            let (p, q) = (points[i], points[(i + 1) % points.len()]);
            if p.1 != q.1 && cy >= p.1.min(q.1) && cy < p.1.max(q.1) {
                let x = p.0 + (q.0 - p.0) * (cy - p.1) / (q.1 - p.1);
                lo = lo.min(x);
                hi = hi.max(x);
            }
        }
        if hi > lo {
            quads.push(Quad { rect: Rect { x: lo, y, w: hi - lo, h: 1.0 }, color });
        }
        y += 1.0;
    }
}

/// Find Cursor: the window dims, except a clear circle of `radius` around `center`.
/// The x of the middle of column `col` from the row's left edge: on the grid, or where a
/// natural-width row's `layout` draws it.
pub fn cell_middle(layout: Option<&crate::natural_width::RowLayout>, col: usize, cw: f32) -> f32 {
    match layout {
        Some(l) => (l.geometry.x(col) + l.geometry.x(col + 1)) / 2.0,
        None => (col as f32 + 0.5) * cw,
    }
}

pub fn find_cursor(frame: &mut Frame, area: Rect, center: (f32, f32), radius: f32) {
    const BAND: f32 = 2.0;
    let color = rgba(rgb(0x40, 0x40, 0x40), 0.7);
    let (cx, cy) = center;
    let right = area.x + area.w;
    let mut y = area.y;
    while y < area.y + area.h {
        let h = BAND.min(area.y + area.h - y);
        let dy = y + h / 2.0 - cy;
        if dy.abs() < radius {
            // The circle's width on this band is left clear.
            let half = (radius * radius - dy * dy).sqrt();
            frame.overlay.push(Quad { rect: Rect { x: area.x, y, w: (cx - half - area.x).max(0.0), h }, color });
            let from = (cx + half).min(right);
            frame.overlay.push(Quad { rect: Rect { x: from, y, w: right - from, h }, color });
        } else {
            frame.overlay.push(Quad { rect: Rect { x: area.x, y, w: area.w, h }, color });
        }
        y += h;
    }
}

/// Black or white, whichever reads better on `bg`, as iTerm2 picks text on a match.
fn match_text(bg: Rgb) -> Rgb {
    let lum = 0.30 * bg.r as f32 + 0.59 * bg.g as f32 + 0.11 * bg.b as f32;
    if lum > 127.5 { rgb(0, 0, 0) } else { rgb(0xff, 0xff, 0xff) }
}

/// What one pane draws with: everything the rows share, so each row can be built on its own.
struct RowCtx<'a> {
    /// The pane's rows: its screen's, or a copy (`PaneCopy`).
    rows: Rows<'a>,
    images: Option<&'a crate::images::Store>,
    kitty: Option<&'a crate::kitty::Kitty>,
    alt_kitty: Option<&'a crate::kitty::Kitty>,
    alt_screen: bool,
    /// alacritty's selection (a visual selection's runs).
    term_selection: Option<&'a alacritty_terminal::selection::Selection>,
    blink_allowed: bool,
    normalization: crate::encoding::Form,
    rect: Rect,
    cell: (f32, f32),
    look: &'a CursorLook,
    draw: &'a DrawPrefs,
    highlights: Option<&'a Highlights<'a>>,
    face: u16,
    palette: &'a crate::palette::Palette,
    history: i32,
    display_offset: i32,
    cols: usize,
    /// The live selection, as alacritty reports it for the viewport.
    selection: Option<&'a alacritty_terminal::selection::SelectionRange>,
    /// The extra selections' columns on each visible row.
    extra_runs: &'a [Vec<(usize, usize)>],
    block_cursor: bool,
    /// The cursor's logical cell, and where it draws once the row is in display order.
    cursor_at: Option<(usize, usize)>,
    cursor: Option<(usize, usize)>,
    wide_cursor: bool,
    split_cursor: bool,
    cursor_box: Rgb,
    cursor_text: Rgb,
    bg_brightness: f32,
    bg_alpha: f32,
    opaque_colors: bool,
    orders: &'a [Option<std::sync::Arc<crate::bidi::Order>>],
    /// The looks buffer `build_row` reuses from row to row; None allocates one per row.
    scratch: Option<&'a std::cell::RefCell<Vec<CellLook>>>,
    /// The pane's text gain (`hdr::text_gain`): above 1 marks the spans over a dark cell.
    text_gain: f32,
    /// The linear brightness the cursor fills with when it draws as HDR white.
    cursor_white: Option<f32>,
}

impl RowCtx<'_> {
    /// Where the logical column `col` of `row` draws.
    fn visual_col(&self, row: usize, col: usize) -> usize {
        self.orders.get(row).and_then(|o| o.as_ref()).and_then(|o| o.lut.get(col)).map_or(col, |&v| v as usize)
    }
}

/// The looks of one viewport row's cells in display order, into `looks` (emptied first).
/// Pictures go to `images` and the hovered cells' (visual) columns to `hovered`.
fn row_looks(cx: &RowCtx, row: usize, frac: f32, images: &mut Vec<ImageQuad>, anchors: &mut Vec<(u32, u32, usize)>, hovered: &mut Vec<usize>, looks: &mut Vec<CellLook>) {
    let RowCtx { rect, look, draw, highlights, palette, history, display_offset, cols, block_cursor, cursor_at, cursor_text, bg_brightness, .. } = *cx;
    let cells = cx.rows.row(row);
    let (cw, ch) = cx.cell;
    // Thin Strokes on Dark Backgrounds is decided per cell: the cell's background is darker than
    // its text (`iTermTextDrawingHelper.m:3045`, `iTermMetalPerFrameState.m:2186`).
    let dark = |fg: Rgb, bg: Rgb| crate::tab_theme::hsp(bg) < crate::tab_theme::hsp(fg);
    let blank = || CellLook { ul: None, text: " ".into(), fg: palette.fg, bg: palette.bg, bold: false, italic: false, selected: false, level: cell_level(" ", draw), mask: cell_mask(" ", draw, dark(palette.fg, palette.bg)), wide: false, joins: false, table: None };
    looks.clear();
    looks.reserve(cols);
    let row_is_alt = cx.rows.row_is_alt(row);
    let kitty_for_row = if cx.alt_screen || row_is_alt { cx.alt_kitty } else { cx.kitty };
    let record_anchor = cx.alt_screen || !row_is_alt;
    let mut ph_state = KittyPlaceholderState::default();
    let mut ph_run: Option<(usize, u32, u32, u32, u32, (u32, u32), u32)> = None;
    let flush_ph = |ph_run: &mut Option<(usize, u32, u32, u32, u32, (u32, u32), u32)>, images: &mut Vec<ImageQuad>, anchors: &mut Vec<(u32, u32, usize)>| {
        if let Some((dest_col, start_src_col, src_row, image_id, placement_id, vp_key, span_w)) = ph_run.take()
            && let Some(kitty) = kitty_for_row
        {
            let r = Rect { x: rect.x + dest_col as f32 * cw, y: frac, w: cw, h: ch };
            if let Some(q) = placeholder_quad_span(kitty, r, image_id, placement_id, start_src_col, src_row, (span_w, 1)) {
                if record_anchor {
                    let skipped = ((q.rect.x - r.x) / cw.max(1e-6)).max(0.0).floor() as usize;
                    anchors.push((vp_key.0, vp_key.1, dest_col + skipped));
                }
                images.push(q);
            }
        }
    };
    for col in 0..cols {
        let point = alacritty_terminal::index::Point::new(alacritty_terminal::index::Line(row as i32 - display_offset), alacritty_terminal::index::Column(col));
        let c = &cells[col];
        let (raw_fg, raw_bg) = palette.cell_of(c);
        // Minimum contrast adjusts the raw text color against the raw background, before Cursor
        // Boost mutes and Dim Only Text dims (`iTermColorMap.m:318-360`). Block characters
        // (`contrastIneligible`, `iTermAttributedStringBuilder.m:755`) and hidden cells keep theirs.
        let exempt = c.flags.contains(Flags::HIDDEN) || (c.zerowidth().is_none() && crate::boxdraw::is_block(c.c));
        let adjust = |text: Rgb, against: Rgb| if exempt { text } else { crate::contrast::apply(text, against, palette.min_contrast) };
        // Cursor Boost mutes first, then Dim Only Text dims (`iTermColorMap.m:347-360`).
        let own_text = |against: Rgb| {
            let fg = crate::cursor_look::mute(adjust(raw_fg, against), palette.bg, look.boost);
            match highlights.map(|h| h.dim).filter(|d| d.only_text) {
                Some(d) => crate::dim::text_color(fg, d, bg_brightness),
                None => fg,
            }
        };
        let (mut fg, mut bg) = (own_text(raw_bg), crate::cursor_look::mute(raw_bg, palette.bg, look.boost));
        if let Some(d) = highlights.map(|h| h.dim).filter(|d| d.only_text) {
            bg = crate::dim::bg_color(bg, palette.bg, d, bg_brightness);
        }
        // The text and background the cell ended with, for the later choices; `own` while the
        // text is still the cell's own color.
        // The text a match or a hovered link chose, before any adjusting, so a selection over
        // the cell adjusts it against the selection color that draws (iTerm2 adjusts against the
        // background actually drawn).
        let (mut under, mut own) = (raw_bg, true);
        let mut raw_choice: Option<Rgb> = None;
        let mut hover = false;
        if let Some(h) = highlights {
            let at = crate::find::Pos { row: ((row as i32 - display_offset) + history) as usize, col };
            let i = h.matches.partition_point(|m| m.end < at);
            if h.matches.get(i).is_some_and(|m| m.start <= at) {
                // The match colors are muted by Cursor Boost like every other background and text.
                (fg, bg) = (crate::cursor_look::mute(adjust(match_text(h.color), h.color), palette.bg, look.boost), crate::cursor_look::mute(h.color, palette.bg, look.boost));
                (under, own) = (h.color, false);
                raw_choice = Some(match_text(h.color));
            }
            if h.hover.is_some_and(|m| m.start <= at && at <= m.end) {
                fg = adjust(h.link, under);
                own = false;
                raw_choice = Some(h.link);
                hover = true;
                hovered.push(cx.visual_col(row, col));
            }
        }
        let mut hidden = false;
        if let Some(h) = highlights {
            let at_row = ((row as i32 - display_offset) + history) as usize;
            if h.labels.iter().any(|(p, l)| p.row == at_row && col >= p.col && col < p.col + l.chars().count()) {
                (fg, bg) = (LABEL_TEXT, LABEL_BG);
                own = false;
                raw_choice = None;
                hidden = true;
            }
        }
        let mut selected = false;
        // A visual selection (bidi rows) is its runs inside the hull. A cell selected twice is
        // not selected, as a copy has it.
        let in_extra = cx.extra_runs[row].iter().filter(|&&(a, b)| col >= a && col <= b).count() % 2 == 1;
        if (cx.selection.is_some_and(|s| s.contains(point)) && cx.term_selection.is_none_or(|s| s.covers(point))) != in_extra {
            // The text is adjusted against the selection color; `fg` is already muted otherwise.
            fg = match palette.selected_text {
                Some(t) => crate::cursor_look::mute(adjust(t, palette.selection), palette.bg, look.boost),
                None if own => own_text(palette.selection),
                // Hover text is not muted (the hover ruling); a match's is.
                None => raw_choice.map_or(fg, |t| {
                    let a = adjust(t, palette.selection);
                    if hover { a } else { crate::cursor_look::mute(a, palette.bg, look.boost) }
                }),
            };
            bg = crate::cursor_look::mute(palette.selection, palette.bg, look.boost);
            selected = true;
        }
        if block_cursor && !cx.split_cursor && cursor_at == Some((row, col)) {
            // The cursor box is its own quad (after the background runs); the text takes its color.
            // A fading cursor (smooth blink) takes the text color part of the way.
            fg = if look.alpha < 1.0 { blend(fg, cursor_text, look.alpha) } else { cursor_text };
        }
        if let Some(t) = c.image() {
            flush_ph(&mut ph_run, images, anchors);
            ph_state = KittyPlaceholderState::default();
            if let Some(img) = cx.images.and_then(|i| i.by_id.get(&t.image)) {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
                // Row-relative, like every row: `RowOut::place` moves it down.
                let r = Rect { x: rect.x + col as f32 * cw, y: frac, w: cw, h: ch };
                if let Some(q) = tile_quad(img, t, r, img.paused.unwrap_or_else(|| frame_at(&img.frames, now))) {
                    images.push(q);
                }
            } else {
                // Missing image info draws a brown placeholder until the info arrives (`701a31261`).
                bg = rgb(0x99, 0x66, 0x33);
            }
        } else if let Some((src_col, src_row, image_id, placement_id)) = decode_kitty_placeholder_at(c, col, &mut ph_state)
            && let Some(kitty) = kitty_for_row
            && let Some(vp) = kitty.virtual_placement(image_id, placement_id)
        {
            let vp_key = (vp.image_id, vp.placement_id);
            if let Some(run) = ph_run.as_mut()
                && run.5 == vp_key
                && run.2 == src_row
                && run.1 + run.6 == src_col
                && run.0 + run.6 as usize == col
            {
                run.6 += 1;
            } else {
                flush_ph(&mut ph_run, images, anchors);
                ph_run = Some((col, src_col, src_row, image_id, placement_id, vp_key, 1));
            }
        } else {
            flush_ph(&mut ph_run, images, anchors);
        }
        // Blinking text hides in the off phase when the profile allows it
        // (`iTermMetalPerFrameState.m:1691`); the background keeps drawing, and so do the
        // neighbors' lines, but the cell's own underline and strikethrough go with its glyph.
        let blink_off = cx.blink_allowed && c.flags.contains(Flags::BLINK) && !highlights.is_none_or(|h| h.text_blink_on);
        let is_placeholder = c.c == '\u{10EEEE}';
        let text = draw_text(c, hidden || blink_off || is_placeholder, cx.normalization);
        // No underline under a label, a picture or a spacer's missing text; a faint cell's SGR 58
        // color is faint too (`iTermMetalPerFrameState.m:1613-1620`), nothing else touches it.
        let (style, strike) = crate::underline::style_for(c.flags, !hover && c.hyperlink().is_some(), draw.underline_hyperlinks);
        let overline = c.flags.contains(Flags::OVERLINE);
        let sgr = palette.underline_of(c).map(|u| {
            if c.flags.contains(Flags::DIM) { blend(palette.cell_of_flags(c, c.flags - Flags::DIM).1, u, palette.faint_alpha) } else { u }
        });
        let ul = (!hidden && !blink_off && c.image().is_none() && !is_placeholder).then_some(Ul { style, strike, overline, sgr });
        let level = cell_level(text.as_str(), draw);
        let mask = cell_mask(text.as_str(), draw, dark(fg, bg));
        looks.push(CellLook {
            ul,
            text,
            fg,
            bg,
            bold: c.flags.contains(Flags::BOLD),
            italic: c.flags.contains(Flags::ITALIC),
            selected,
            level,
            mask,
            wide: c.flags.contains(Flags::WIDE_CHAR),
            joins: false,
            table: None,
        });
    }
    flush_ph(&mut ph_run, images, anchors);

    // Right-to-left rows: the whole row of looks moves to its display order once, so the
    // backgrounds, text pieces, colors and selection all follow (P5). Mirrored characters draw
    // as their counterparts; Arabic letters are marked so a run is shaped as one piece.
    if let Some(o) = &cx.orders[row] {
        let mut old: Vec<Option<CellLook>> = std::mem::take(looks).into_iter().map(Some).collect();
        let mut new: Vec<CellLook> = (0..cols)
            .map(|visual| {
                let logical = o.inverse.get(visual).map_or(visual, |&l| l as usize);
                old[logical].take().unwrap_or_else(blank)
            })
            .collect();
        for (logical, &visual) in o.lut.iter().enumerate() {
            let cell = &mut new[visual as usize];
            let first = cell.text.chars().next();
            if o.mirrored[logical]
                && let Some(c) = first {
                    cell.text.replace_first(crate::bidi::mirror(c));
                }
            cell.joins = o.rtl[logical] && first.is_some_and(crate::bidi::joins);
        }
        *looks = new;
    }

    // Special Font Config: each cell a table entry covers takes its entry (after the display
    // order, so a mirrored character is the one looked up).
    if let Some(table) = draw.table.as_deref().filter(|t| !t.entries.is_empty()) {
        for cell in looks.iter_mut() {
            cell.table = table_cell(table, cell.text.as_str());
        }
    }
}

/// The text row a natural-width word draws as, at `pos` in `color`; the renderer shapes the
/// same row to lay the word out (`render::Renderer::resolve_natural`), so the widths it measures
/// are the widths drawn.
pub fn natural_row(key: &crate::natural_width::WordKey, pos: (f32, f32), color: Rgb, mask: u8, hdr: bool, clip: Rect) -> TextRow {
    let span = Span { text: key.text.clone(), color, bold: key.bold, italic: key.italic, alt_font: true, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: key.bold, ligatures: key.level, mask, font: 0, hdr };
    TextRow { x: pos.0, y: pos.1, spans: vec![span].into(), clip, scale: 1.0, face: key.face, gain: 1.0 }
}

/// A row's natural-width layout from its looks (display order), when `natural` is set and the
/// row has no display order (iTerm2 lays out only rows without bidi text).
fn natural_layout(cells: &[CellLook], cw: f32, face: u16, natural: Option<&crate::natural_width::Natural>, queue: bool) -> Option<crate::natural_width::RowLayout> {
    let words = &natural?.0;
    // Most rows hold nothing at or past U+0900: one comparison per cell, nothing allocated.
    if !cells.iter().any(|c| c.text.as_str().chars().next().is_some_and(crate::natural_width::may_start_word)) {
        return None;
    }
    let cells: Vec<crate::natural_width::NCell> = cells
        .iter()
        .map(|c| crate::natural_width::NCell { text: c.text.as_str(), blank: c.text.as_str() == " ", plain: !c.wide && !c.joins && c.table.is_none(), bold: c.bold, italic: c.italic, level: c.level })
        .collect();
    crate::natural_width::row_layout(&cells, cw, face, words, queue)
}

/// The text a cell draws: a space when it is hidden (concealed, blinked out, a placeholder),
/// none for a wide character's spacer, else its characters in the profile's normalization.
fn draw_text(c: &alacritty_terminal::term::cell::Cell, hidden: bool, normalization: crate::encoding::Form) -> crate::cell_text::CellText {
    let mut text = crate::cell_text::CellText::new();
    if hidden {
        text.push(' ');
    } else if !c.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
        // U+200B in a cell of its own (13o, Zero-Width Space Advances Cursor) draws as a
        // space: a zero-advance glyph in a shaped run would pull the text after it one cell
        // left (S3). A tab's first cell also draws as a space: the shaper gives a tab its
        // own width, which pulls the rest of the row off the grid.
        text.push(if matches!(c.c, '\u{200B}' | '\t') { ' ' } else { c.c });
        if let Some(extra) = c.zerowidth() {
            text.extend(extra.iter().copied());
        }
    }
    // The cell's text in the profile's Unicode Normalization form, before anything classifies
    // it (S1: `cell_level`, `cell_mask`, the box-glyph and ligature tests).
    text.normalize(normalization);
    text
}

/// One viewport row: its background runs, cursor box, text pieces, box glyphs, underlines and
/// strikes, and the pictures of its cells. Every `y` is measured from the whole pixel the row's
/// top is on (the row is built as row 0 of a pane at y `frac`) and every clip is a placeholder:
/// `RowOut::place` sets both.
fn build_row(cx: &RowCtx, row: usize, frac: f32) -> RowOut {
    let RowCtx { rect, look, draw, palette, cols, block_cursor, cursor, wide_cursor, cursor_box, bg_alpha, opaque_colors, face, cell, text_gain, cursor_white, .. } = *cx;
    let rect = Rect { y: frac, ..rect };
    let (cw, ch) = cell;
    let mut out = RowOut::default();
    let mut own = Vec::new();
    let mut shared = cx.scratch.map(|s| s.borrow_mut());
    let cells: &mut Vec<CellLook> = shared.as_deref_mut().unwrap_or(&mut own);
    row_looks(cx, row, frac, &mut out.images, &mut out.placeholder_anchors, &mut out.hovered, cells);
    let cells = &*cells;
    // NaturalWidthComplexScripts: a row with no display order draws its complex-script words at
    // their natural width, and every x below goes through the row's column edges.
    let natural = draw.natural.as_ref().filter(|_| cx.orders.get(row).is_none_or(|o| o.is_none())).and_then(|n| natural_layout(cells, cw, face, Some(n), true));
    let geo = natural.as_ref().map(|l| &l.geometry);
    let mut scratch = Frame::default();
    let frame = &mut scratch;
    {
    let y = frac;
    // Background runs. In a see-through pane the default background is drawn here too (one
    // layer per pixel, `iTermTextDrawingHelper.m:772-790`); Keep background colors opaque
    // keeps non-default and selected cells solid. The cursor box lies over this, opaque.
    let alpha_of = |c: &CellLook| {
        if opaque_colors && (c.bg != palette.bg || c.selected) { 1.0 } else { bg_alpha }
    };
    let mut col = 0;
    while col < cols {
        let (bg, alpha) = (cells[col].bg, alpha_of(&cells[col]));
        let start = col;
        while col < cols && cells[col].bg == bg && alpha_of(&cells[col]) == alpha {
            col += 1;
        }
        if bg != palette.bg || alpha < 1.0 {
            let r = match geo {
                Some(g) => Rect { x: rect.x + g.x(start), y, w: g.span(start, col - start), h: ch },
                None => Rect { x: rect.x + start as f32 * cw, y, w: (col - start) as f32 * cw, h: ch },
            };
            let color = if alpha < 1.0 { crate::transparency::premultiplied([bg.r, bg.g, bg.b], alpha) } else { rgba(bg, 1.0) };
            frame.quads.push(Quad { rect: r, color });
        }
    }
    if block_cursor && cursor.is_some_and(|(r, _)| r == row) {
        let (_, col) = cursor.unwrap();
        let mut r = box_rect(&look.geometry, (rect.x, frac), cell, 0, col, wide_cursor);
        if let Some(l) = &natural {
            // The box covers what its columns draw (`NaturalWidthCursorBox`).
            let (a, b) = l.cursor_edges(col, 1 + usize::from(wide_cursor));
            (r.x, r.w) = (rect.x + a, b - a);
        }
        r.x += look.offset.0;
        r.y += look.offset.1;
        let color = cursor_white.map_or_else(|| rgba(cursor_box, look.alpha), |v| [v, v, v, look.alpha]);
        frame.quads.push(Quad { rect: r, color });
    }
    // Text pieces. An ASCII run shares one piece. Any other character gets its own
    // piece at its cell's x, because fallback fonts (CJK, emoji) are not monospace
    // and would push the text after them off the grid.
    let flush = |piece: &mut Option<(usize, Vec<Span>)>, frame: &mut Frame| {
        if let Some((start, mut spans)) = piece.take() {
            while spans.last().is_some_and(|s| s.text.trim_end().is_empty()) {
                spans.pop();
            }
            if !spans.is_empty() {
                let x = match geo {
                    Some(g) => rect.x + g.x(start),
                    None => rect.x + start as f32 * cw,
                };
                frame.rows.push(TextRow { x, y, spans: spans.into(), clip: rect, scale: 1.0, face, gain: 1.0 });
            }
        }
    };
    // With Non-ASCII Ligatures a run of one-column non-ASCII cells shares a piece too (P7).
    let group = draw.ligatures.non_ascii;
    let mut piece: Option<(usize, Vec<Span>)> = None;
    let mut before: Option<usize> = None;
    let mut col = 0;
    while col < cells.len() {
        let c = &cells[col];
        if c.text.is_empty() {
            col += 1;
            continue;
        }
        if let Some(word) = natural.as_ref().and_then(|l| l.word_at(col)) {
            // A natural-width word is one piece from its first cell, shaped whole. Where its
            // colors change it is drawn whole again in each color, clipped to those columns.
            flush(&mut piece, frame);
            let g = geo.expect("a laid-out row has a geometry");
            let x = rect.x + g.x(word.cells.start) - word.first;
            let hdr_at = |at: usize| {
                let under_cursor = cursor_white.is_some() && block_cursor && cursor.is_some_and(|(r, col)| r == row && at >= col && at <= col + usize::from(wide_cursor));
                text_gain > 1.0 && !under_cursor && crate::tab_theme::perceived(cells[at].bg) < 0.5
            };
            let mut from = word.cells.start;
            while from < word.cells.end {
                let look_at = |at: usize| (cells[at].fg, cells[at].mask, hdr_at(at));
                let mut to = from + 1;
                while to < word.cells.end && look_at(to) == look_at(from) {
                    to += 1;
                }
                let left = if from == word.cells.start { rect.x } else { rect.x + g.x(from) };
                let right = if to == word.cells.end { rect.x + rect.w } else { rect.x + g.x(to) };
                let (fg, mask, hdr) = look_at(from);
                if from != word.cells.start || to != word.cells.end {
                    out.word_clips.push((frame.rows.len(), left, right));
                }
                frame.rows.push(natural_row(&word.key, (x, y), fg, mask, hdr, rect));
                from = to;
            }
            col = word.cells.end;
            before = None;
            continue;
        }
        let at = col;
        col += 1;
        // A box or block character is drawn by Termurion to fill its cell (iTerm2 does the
        // same): it leaves the text, ends the piece around it, and takes the cell's color.
        // The row is in display order here, so `at` is the VISUAL column and the character
        // is the mirrored one on a right-to-left row (S4); `c.fg` is the color after minimum
        // contrast, blocks exempt (S2); a blinked-out or hidden cell's text is a space (S7).
        let mut chars = c.text.chars();
        if let (true, Some(drawn), None) = (draw.custom_boxes, chars.next(), chars.next())
            && crate::boxdraw::drawn_with(drawn, draw.powerline, draw.powerline_extended, false) {
                flush(&mut piece, frame);
                // A wide Powerline symbol draws over the next cell too; the grid keeps one cell
                // (the next cell's text still lays out at its own column), as in iTerm2.
                let span = if draw.powerline && crate::powerline::wide(u32::from(drawn), draw.powerline_wide) { 2.0 } else { 1.0 };
                let x = match geo {
                    Some(g) => rect.x + g.x(at),
                    None => rect.x + at as f32 * cw,
                };
                frame.glyphs.push(CellGlyph { c: drawn, rect: Rect { x, y, w: cw * span, h: ch }, color: c.fg, face, clip: rect });
                before = None;
                continue;
            }
        let ascii = c.text.is_ascii();
        let joinable = group && groupable(c);
        // What the cell draws: the table's code point in place of the sent one.
        let shown = shown_text(c);
        // The previous cell, when it is the one right before (a wide character's spacer is empty).
        let prev = before.filter(|b| *b + 1 == at).map(|b| &cells[b]);
        // A piece advances one cell per column, so on a natural-width row it ends after a column
        // that is not one cell wide (a blank a word took room from).
        let off_grid = geo.is_some_and(|g| at > 0 && (g.span(at - 1, 1) - cw).abs() > 0.001);
        if !prev.is_some_and(|p| piece_continues(p, c, group)) || off_grid {
            flush(&mut piece, frame);
        }
        let (_, spans) = piece.get_or_insert_with(|| (at, Vec::new()));
        let font = c.table.map_or(0, |t| t.0);
        // The glyphs of a cell over a light background keep their plain color.
        // The cell under an HDR cursor box is not boosted: the box is HDR white, as in iTerm2.
        let under_cursor = cursor_white.is_some() && block_cursor && cursor.is_some_and(|(r, col)| r == row && at >= col && at <= col + usize::from(wide_cursor));
        let hdr = text_gain > 1.0 && !under_cursor && crate::tab_theme::perceived(c.bg) < 0.5;
        let same = |s: &Span| s.color == c.fg && s.bold == c.bold && s.italic == c.italic && s.ligatures == c.level && s.mask == c.mask && s.font == font && s.hdr == hdr;
        let span = |text: String| Span { text, color: c.fg, bold: c.bold, italic: c.italic, alt_font: !ascii, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: c.bold, ligatures: c.level, mask: c.mask, font: c.table.map_or(0, |t| t.0), hdr };
        if c.joins {
            // An Arabic run is one piece at its visual start, in logical order (the cells
            // read right to left on screen), so the font joins the letters: each cell goes
            // in front. The shaper runs its own bidi over the piece: explicit controls
            // riding on a cell must not reach it (P9).
            let text: String = shown.chars().filter(|&ch| !crate::bidi::is_explicit_control(ch)).collect();
            match spans.first_mut() {
                Some(s) if same(s) => s.text.insert_str(0, &text),
                _ => spans.insert(0, span(text)),
            }
        } else {
            match spans.last_mut() {
                Some(s) if same(s) => s.text.push_str(&shown),
                _ => spans.push(span(shown.to_string())),
            }
            // Any other non-ASCII character gets its own piece at its cell's x, because
            // fallback fonts (CJK, emoji) are not monospace. So does every cell of a face
            // that is not monospace.
            if (!ascii && !joinable) || !draw.monospace {
                flush(&mut piece, frame);
            }
        }
        before = Some(at);
    }
    flush(&mut piece, frame);
    for run in underline_runs(cells, palette.underline_color) {
        emit_run(frame, rect, 0, cell, &run, draw, geo);
    }

    }
    out.quads = scratch.quads;
    out.rows = scratch.rows;
    out.glyphs = scratch.glyphs;
    out.underlines = scratch.underlines;
    out.strikes = scratch.strikes;
    out.natural = natural.map(std::sync::Arc::new);
    out
}

/// Feeds `Debug` text straight into a hasher, so a whole struct can be hashed without a string.
struct HashWrite<'a>(&'a mut rustc_hash::FxHasher);

impl std::fmt::Write for HashWrite<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        std::hash::Hasher::write(self.0, s.as_bytes());
        Ok(())
    }
}

/// Hashes a value through its `Debug` text. Floats print exactly, and a field added later is
/// included without anyone remembering to list it.
fn hash_debug<T: std::fmt::Debug>(h: &mut rustc_hash::FxHasher, v: &T) {
    use std::fmt::Write;
    let _ = write!(HashWrite(h), "{v:?}");
}

/// What a row's look depends on besides its own cells: the pane-wide inputs that `row_looks` and
/// `build_row` read for a row that is not under the cursor. The cursor look matters only through
/// `boost`: its alpha, shape and the rest draw on the cursor's row, which is never cached.
///
/// The context is trusted as a 64-bit value (the cells are compared in full). It is pane-wide, so
/// a collision between two live values is not a worry even with a fast hash.
fn row_context(cx: &RowCtx, focused: bool) -> u64 {
    use std::hash::Hash;
    let mut h = rustc_hash::FxHasher::default();
    cx.rect.x.to_bits().hash(&mut h);
    cx.rect.w.to_bits().hash(&mut h);
    cx.cell.0.to_bits().hash(&mut h);
    cx.cell.1.to_bits().hash(&mut h);
    cx.face.hash(&mut h);
    focused.hash(&mut h);
    // The effects' rules only steer pane-level work after the rows.
    hash_debug(&mut h, &DrawPrefs { fx_rules: None, fx_find: None, ..cx.draw.clone() });
    cx.look.boost.to_bits().hash(&mut h);
    hash_debug(&mut h, cx.palette);
    cx.blink_allowed.hash(&mut h);
    hash_debug(&mut h, &cx.normalization);
    match cx.highlights {
        None => 0u8.hash(&mut h),
        Some(hl) => {
            1u8.hash(&mut h);
            hash_debug(&mut h, &(hl.color, hl.link, hl.dim, hl.bg_alpha, hl.opaque_colors, hl.key_cursor));
        }
    }
    std::hash::Hasher::finish(&h)
}

/// What a row with no highlight data hashes to.
const NO_HIGHLIGHTS: u64 = 0x6e6f_2d68_6967_686c;

/// The highlight data that reaches one viewport row (`RowKey::extra`): the matches, hover, label,
/// extra selection runs and live selection cells on it. A row with none of them hashes to
/// `NO_HIGHLIGHTS`, so a plain row that scrolled keeps its key; a row with some includes its
/// buffer row number. A row with blinking text also hashes the blink phase, so only that row
/// is built again when the text blinks. Notes, the command region and the hover underline are
/// drawn after the rows from the buffer, so they are not part of a row.
fn row_extra(cx: &RowCtx, row: usize, frac: f32) -> u64 {
    use alacritty_terminal::index::{Column, Line, Point};
    use std::hash::Hash;
    let mut h = rustc_hash::FxHasher::default();
    let mut any = false;
    let at_row = ((row as i32 - cx.display_offset) + cx.history) as usize;
    if let Some(hl) = cx.highlights {
        let (lo, hi) = (crate::find::Pos { row: at_row, col: 0 }, crate::find::Pos { row: at_row, col: usize::MAX });
        // `row_looks` reads the first match that ends at or after the cell.
        let mut i = hl.matches.partition_point(|m| m.end < lo);
        while let Some(m) = hl.matches.get(i).filter(|m| m.start <= hi) {
            (m.start.row, m.start.col, m.end.row, m.end.col).hash(&mut h);
            any = true;
            i += 1;
        }
        if let Some(m) = hl.hover.filter(|m| m.start <= hi && m.end >= lo) {
            (1u8, m.start.row, m.start.col, m.end.row, m.end.col).hash(&mut h);
            any = true;
        }
        for (p, label) in hl.labels.iter().filter(|(p, _)| p.row == at_row) {
            (2u8, p.col, label).hash(&mut h);
            any = true;
        }
    }
    if !cx.extra_runs[row].is_empty() {
        (3u8, &cx.extra_runs[row]).hash(&mut h);
        any = true;
    }
    if let Some(sel) = cx.selection {
        let line = row as i32 - cx.display_offset;
        if sel.start.line.0 <= line && line <= sel.end.line.0 {
            for col in 0..cx.cols {
                let point = Point::new(Line(line), Column(col));
                if sel.contains(point) && cx.term_selection.is_none_or(|s| s.covers(point)) {
                    (4u8, col).hash(&mut h);
                    any = true;
                }
            }
        }
    }
    // The row is built at its fraction of a pixel (strokes snap to whole pixels), so it is only
    // reused at the same fraction.
    if any {
        at_row.hash(&mut h);
    } else {
        NO_HIGHLIGHTS.hash(&mut h);
    }
    frac.to_bits().hash(&mut h);
    // The blink phase moves with the cursor's, so only a row that blinks may depend on it.
    if cx.blink_allowed {
        let cells = cx.rows.row(row);
        if cells.iter().any(|c| c.flags.contains(Flags::BLINK)) {
            cx.highlights.is_none_or(|hl| hl.text_blink_on).hash(&mut h);
        }
    }
    std::hash::Hasher::finish(&h)
}

/// What a pane's frame reads from its screen besides the cells of its rows: the sizes, the
/// live selection, the cursor and what the render plugins read. `read_pane` takes it while the
/// pane is locked, so the rows can be built later from a copy (`PaneCopy`).
#[derive(Clone, Debug)]
struct PaneRead {
    history: i32,
    display_offset: i32,
    cols: usize,
    lines: usize,
    selection: Option<alacritty_terminal::selection::SelectionRange>,
    shape: CursorShape,
    /// The cursor's own cell (`cursor_cell`), and the painted one an effect finds for a hidden one.
    own_cursor: Option<(usize, usize, bool)>,
    painted: Option<(usize, usize, bool)>,
    /// The cursor's logical cell, and where it draws once its row is in display order.
    cursor_at: Option<(usize, usize)>,
    cursor: Option<(usize, usize)>,
    wide_cursor: bool,
    block_cursor: bool,
    cursor_ligature: bool,
    cursor_box: Rgb,
    cursor_text: Rgb,
    /// The pane the render plugins read, when this pane is the one they describe.
    fx: Option<FxPane>,
}

impl Default for PaneRead {
    fn default() -> Self {
        PaneRead { history: 0, display_offset: 0, cols: 0, lines: 0, selection: None, shape: CursorShape::Hidden, own_cursor: None, painted: None, cursor_at: None, cursor: None, wide_cursor: false, block_cursor: false, cursor_ligature: false, cursor_box: rgb(0, 0, 0), cursor_text: rgb(0, 0, 0), fx: None }
    }
}

/// The rows a pane's frame is built from: the screen's grid, or a copy of its visible rows.
#[derive(Clone, Copy)]
enum Rows<'a> {
    Live(&'a alacritty_terminal::grid::Grid<alacritty_terminal::term::cell::Cell>, i32),
    Copy(&'a [Vec<alacritty_terminal::term::cell::Cell>]),
}

impl<'a> Rows<'a> {
    /// The cells of viewport row `row`.
    fn row(self, row: usize) -> &'a [alacritty_terminal::term::cell::Cell] {
        match self {
            Rows::Live(grid, offset) => &grid[alacritty_terminal::index::Line(row as i32 - offset)][..],
            Rows::Copy(rows) => &rows[row],
        }
    }

    fn row_is_alt(self, row: usize) -> bool {
        match self {
            Rows::Live(grid, offset) => grid[alacritty_terminal::index::Line(row as i32 - offset)].alt(),
            Rows::Copy(_) => false,
        }
    }
}

/// What the rows read from the screen besides their cells.
struct Src<'a> {
    rows: Rows<'a>,
    /// Inline images by id; a copy has none (a pane showing one is never copied).
    images: Option<&'a crate::images::Store>,
    /// Primary-screen kitty images and virtual placements; a copy has none.
    kitty: Option<&'a crate::kitty::Kitty>,
    /// Alternate-screen and alternate-history kitty images; a copy has none.
    alt_kitty: Option<&'a crate::kitty::Kitty>,
    /// alacritty's selection, for a visual selection's runs.
    term_selection: Option<&'a alacritty_terminal::selection::Selection>,
    blink_allowed: bool,
    normalization: crate::encoding::Form,
    dropped: u64,
    primary_abs_base: i64,
    alt_screen: bool,
}

/// Reads what the frame needs from `screen` besides the rows' cells, and fills `orders` with each
/// row's display order. `fx_wanted`: this pane is the one the render plugins describe.
#[allow(clippy::too_many_arguments)] // the pieces `pane_with` was given
fn read_pane(screen: &Screen, palette: &crate::palette::Palette, rect: Rect, cell: (f32, f32), focused: bool, look: &CursorLook, draw: &DrawPrefs, key_cursor: bool, fx_wanted: bool, orders: &mut Vec<Option<std::sync::Arc<crate::bidi::Order>>>) -> PaneRead {
    let term = screen.term();
    let history = term.grid().history_size() as i32;
    let (cw, ch) = cell;
    let (cols, lines) = (term.columns(), term.screen_lines());
    let content = term.renderable_content();
    // A composition in progress replaces the terminal cursor (`iTermTextDrawingHelper.m:4267`),
    // except at a password prompt, where the key glyph is the cursor (P11).
    let ime = look.ime.as_ref().filter(|_| !key_cursor);
    // The cursor's logical cell; `cursor` below is where it draws once rows are in display order.
    // While an effect runs, Claude Code's painted cursor stands in for a hidden real one, so the
    // effects find a cursor in their color (`painted_cursor`).
    let own_cursor = cursor_cell(screen);
    let painted = (draw.fx_cursor.is_some() && focused && ime.is_none() && own_cursor.is_none()).then(|| effects_cursor(screen, draw.fx_find.as_deref().unwrap_or(shell_rules()))).flatten();
    let shape = if painted.is_some() { CursorShape::Block } else { content.cursor.shape };
    let shape = crate::cursor_look::flash_shape(shape, look.esc_flash);
    let cursor_at = own_cursor.or(painted).filter(|_| ime.is_none() && look.visible && look.alpha > CURSOR_MIN_ALPHA && !(look.hide_unfocused && !focused)).map(|(row, col, _)| (row, col));
    let wide_cursor = own_cursor.or(painted).is_some_and(|(_, _, w)| w);
    let block_cursor = !key_cursor && focused && shape == CursorShape::Block;
    // Smart Cursor Color: a focused box only (`iTermMetalPerFrameState.m:455-490`). The cell's
    // own colors and its neighbors' backgrounds come before selection and match highlights.
    // A render plugin's cursor color wins: the effects find the cursor by it (`DrawPrefs::fx_cursor`).
    let smart_box = look.smart.filter(|_| block_cursor && draw.fx_cursor.is_none()).and_then(|(bg_t, fg_t)| {
        let (row, col) = cursor_at?;
        let at = |r: i64, c: i64| -> Option<alacritty_terminal::term::cell::Cell> {
            (r >= 0 && c >= 0 && (r as usize) < lines && (c as usize) < cols).then(|| term.grid()[alacritty_terminal::index::Point::new(alacritty_terminal::index::Line(r as i32 - content.display_offset as i32), alacritty_terminal::index::Column(c as usize))].clone())
        };
        let own = at(row as i64, col as i64)?;
        let (fg, bg) = palette.cell_of(&own);
        let (r, c) = (row as i64, col as i64);
        let neighbors: Vec<Rgb> = [(r - 1, c), (r, c - 1), (r, c + 1), (r + 1, c)]
            .into_iter()
            .filter_map(|(r, c)| at(r, c))
            .map(|n| palette.cell_of_flags(&n, n.flags - Flags::BOLD - Flags::DIM).1)
            .collect();
        Some(crate::cursor_look::smart_colors(fg, bg, &neighbors, bg_t as f64, fg_t as f64))
    });
    let cursor_box = smart_box.map_or(palette.cursor, |(b, _)| b);
    let cursor_text = smart_box.map_or(palette.cursor_text, |(_, t)| t);
    let cursor_ligature = block_cursor
        && cursor_at.is_some_and(|(r, c)| {
            let cell = &term.grid()[alacritty_terminal::index::Line(r as i32 - content.display_offset as i32)][alacritty_terminal::index::Column(c)];
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                return false;
            }
            let mut text = crate::cell_text::CellText::new();
            text.push(if matches!(cell.c, '\u{200B}' | '\t') { ' ' } else { cell.c });
            if let Some(extra) = cell.zerowidth() {
                text.extend(extra.iter().copied());
            }
            text.normalize(screen.normalization);
            cell_level(text.as_str(), draw) > 0
        });
    // Each row's display order (right-to-left text); None draws it as it is. A row is its own
    // line of program output: nothing here moves a cell to another row.
    let display_offset_u = content.display_offset;
    let display_offset = display_offset_u as i32;
    orders.clear();
    orders.extend((0..lines).map(|row| screen.row_order(row as i32 - display_offset).filter(|o| o.lut.len() <= cols)));
    let visual_col = |row: usize, col: usize| orders.get(row).and_then(|o| o.as_ref()).and_then(|o| o.lut.get(col)).map_or(col, |&v| v as usize);
    let cursor = cursor_at.map(|(row, col)| (row, visual_col(row, col)));
    let fx = fx_wanted.then(|| {
        use crate::render_fx::style;
        let fx_cursor = cursor.filter(|_| !key_cursor).map(|(row, col)| {
            let origin = (rect.x, rect.y);
            let block = box_rect(&look.geometry, origin, cell, row, col, wide_cursor);
            let solid = cursor_rect(&look.geometry, shape, origin, cell, row, col, wide_cursor);
            let (r, kind) = match shape {
                CursorShape::Beam => (solid, style::BAR),
                CursorShape::Underline => (solid, style::UNDERLINE),
                CursorShape::HollowBlock => (block, style::BLOCK_HOLLOW),
                _ if !focused => (block, style::BLOCK_HOLLOW),
                _ => (block, style::BLOCK),
            };
            let c = palette.cursor;
            crate::render_fx::Cursor { rect: [r.x, r.y, r.w, r.h], color: [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0, 1.0], style: kind, visible: true }
        });
        let program_cursor = term.colors()[alacritty_terminal::vte::ansi::NamedColor::Cursor as usize];
        let rules = draw.fx_rules.as_deref().unwrap_or(shell_rules());
        let input_box = cursor.and_then(|(row, col)| {
            let pane = pane_cols(term, display_offset_u, row, col);
            let whole = (0, term.columns().saturating_sub(1));
            let mid = |r: usize| rect.y + r as f32 * ch + ch / 2.0;
            let lines_in = |pane: (usize, usize)| {
                let box_row = |r: usize| box_line(term, display_offset_u, r, pane, &rules.boxes);
                let split = pane != whole;
                let bottom = (row + 1..lines.min(row + 1 + rules.boxes.bottom_within)).find(|&r| box_row(r))?;
                let top = (0..row).rev().find(|&r| box_row(r))?;
                if split && !pane_walled(term, display_offset_u, pane, top, bottom) {
                    return None;
                }
                // In a split pane the lines stop at the pane's edges.
                let (left, right) = if split { (rect.x + pane.0 as f32 * cw, rect.x + (pane.1 + 1) as f32 * cw) } else { (0.0, 0.0) };
                Some(InputBox { top: mid(top), bottom: mid(bottom), kind: BoxKind::Lines, left, right })
            };
            // A tall rounded box has `│` columns that look like a border: when the pane finds
            // nothing, the whole width is judged as before.
            let lines_box = if matches!(rules.boxes.kind, BoxKindRule::Lines | BoxKindRule::Either) { lines_in(pane).or_else(|| if pane != whole { lines_in(whole) } else { None }) } else { None };
            // A line box wins over a band.
            lines_box.or_else(|| {
                if !matches!(rules.boxes.kind, BoxKindRule::Band | BoxKindRule::Either) {
                    return None;
                }
                let (top, bottom, left, right, half) = band_box(term, palette, display_offset_u, row, col, pane, &rules.boxes)?;
                let bottom_px = if half { mid(bottom) } else { rect.y + (bottom + 1) as f32 * ch };
                Some(InputBox { top: rect.y + top as f32 * ch, bottom: bottom_px, kind: BoxKind::Band, left: rect.x + left as f32 * cw, right: rect.x + (right + 1) as f32 * cw })
            })
        });
        let prompt_mark = cursor.and_then(|(row, col)| {
            let pane = pane_cols(term, display_offset_u, row, col);
            prompt_mark_cell(term, display_offset_u, rules, (row, col), pane, input_box.as_ref(), (rect.x, rect.y), (cw, ch))
        });
        let split = cursor_at.filter(|_| !key_cursor).and_then(|at| mux_pane_clip(term, display_offset_u, rules, at, rect, cell, draw.mux_maybe));
        let clip = match (split, draw.fx_clip) {
            (Some(a), Some(b)) => Some([a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]),
            (a, b) => a.or(b),
        };
        FxPane {
            cursor: fx_cursor,
            focused,
            bg: palette.bg,
            fg: palette.fg,
            cursor_color: palette.cursor,
            program_cursor,
            cursor_text: palette.cursor_text,
            selection: palette.selection,
            selected_text: palette.selected_text,
            ansi: palette.ansi,
            input_box,
            prompt_mark,
            clip,
        }
    });
    PaneRead { history, display_offset, cols, lines, selection: content.selection, shape, own_cursor, painted, cursor_at, cursor, wide_cursor, block_cursor, cursor_ligature, cursor_box, cursor_text, fx }
}

#[allow(clippy::too_many_arguments)] // a parameter struct would only move the list; callers pass the pieces they already hold
pub fn pane_with(
    frame: &mut Frame,
    screen: &Screen,
    rect: Rect,
    cell: (f32, f32),
    focused: bool,
    look: &CursorLook,
    draw: &DrawPrefs,
    highlights: Option<&Highlights>,
    face: u16,
    rows: Option<&mut RowCache>,
) {
    let term = screen.term();
    let fx_palette;
    let palette = match draw.fx_cursor {
        Some(preset) => {
            let mut p = screen.palette.clone();
            p.cursor = term.colors()[alacritty_terminal::vte::ansi::NamedColor::Cursor as usize].unwrap_or(preset);
            fx_palette = p;
            &fx_palette
        }
        None => &screen.palette,
    };
    // Rows are reused only with a cache and the setting on; the cache also lends its buffers
    // (the orders, and the looks `build_row` fills) so a frame allocates neither.
    let mut cache = rows.filter(|_| draw.reuse_rows);
    let mut orders = cache.as_deref_mut().map(|c| std::mem::take(&mut c.orders)).unwrap_or_default();
    let read = read_pane(screen, palette, rect, cell, focused, look, draw, highlights.is_some_and(|h| h.key_cursor), focused || frame.fx.is_none(), &mut orders);
    let src = Src { rows: Rows::Live(term.grid(), read.display_offset), images: Some(&screen.images), kitty: Some(&screen.kitty), alt_kitty: Some(&screen.alt_kitty), term_selection: term.selection.as_ref(), blink_allowed: screen.blink_allowed, normalization: screen.normalization, dropped: term.grid().dropped(), primary_abs_base: term.grid().dropped() as i64 + read.history as i64, alt_screen: screen.alt_screen() };
    build_pane(frame, &src, &read, &orders, palette, rect, cell, focused, look, draw, highlights, face, cache.as_deref_mut());
    // Hand the orders back, emptied, for the next frame.
    if let Some(c) = cache {
        orders.clear();
        c.orders = orders;
    }
}

/// Draws a pane via `pane_with` and refreshes LRU recency for any kitty images rendered.
#[allow(clippy::too_many_arguments)]
pub fn draw_pane(
    frame: &mut Frame,
    screen: &mut Screen,
    rect: Rect,
    cell: (f32, f32),
    focused: bool,
    look: &CursorLook,
    draw: &DrawPrefs,
    highlights: Option<&Highlights>,
    face: u16,
    rows: Option<&mut RowCache>,
) {
    screen.recolor_indexed_kitty();
    screen.refresh_kitty_pictures();
    // A mark, not a length: a cut inside the draw settles rows that move this place.
    let from_below = frame.mark(List::ImagesBelow);
    let from = frame.mark(List::Images);
    let from_over = frame.mark(List::ImagesOver);
    pane_with(frame, screen, rect, cell, focused, look, draw, highlights, face, rows);
    let (from_below, from, from_over) = (frame.at(from_below), frame.at(from), frame.at(from_over));
    screen.touch_drawn_kitty(&frame.images_below[from_below..]);
    screen.touch_drawn_kitty(&frame.images[from..]);
    screen.touch_drawn_kitty(&frame.images_over[from_over..]);
}

/// Recolors pixels inside the focused block cursor box `box_r` on `cursor_row` (`row_y`) without
/// splitting ligature spans (`31f52b277`) and supporting smooth block cursor slides (`ea23bff03`):
/// `TextRow`s and `CellGlyph`s on that row whose horizontal extent overlaps `[x0, x1]` keep their
/// normal color outside `[x0, x1]` and draw a copy clipped to `[x0, x1]` in `cursor_text`
/// (crossfaded by `alpha`).
#[allow(clippy::too_many_arguments)]
fn split_block_cursor_row(
    frame: &mut Frame,
    rows_start: usize,
    glyphs_start: usize,
    rect: Rect,
    box_r: Rect,
    row_y: f32,
    cw: f32,
    cursor_text: Rgb,
    alpha: f32,
) {
    let x0 = box_r.x.max(rect.x);
    let x1 = (box_r.x + box_r.w).min(rect.x + rect.w);
    if x1 <= x0 {
        return;
    }
    let recolor = |c: Rgb| if alpha < 1.0 { blend(c, cursor_text, alpha) } else { cursor_text };

    let mut extra_rows = Vec::new();
    for row in frame.rows[rows_start..].iter_mut() {
        if (row.y - row_y).abs() >= 0.5 {
            continue;
        }
        let c = row.clip;
        let max_end = row.x + (row.spans.iter().map(|s| s.text.chars().count()).sum::<usize>() * 2 + 1) as f32 * cw;
        if row.x >= x1 || max_end <= x0 || c.x >= x1 || c.x + c.w <= x0 {
            continue;
        }
        let ix0 = x0.max(c.x);
        let ix1 = x1.min(c.x + c.w);
        if ix1 <= ix0 {
            continue;
        }
        let mut inside = row.clone();
        inside.clip = Rect { x: ix0, w: ix1 - ix0, ..c };
        for sp in inside.spans.iter_mut() {
            sp.color = recolor(sp.color);
        }
        let right = (c.x + c.w > x1 && max_end > x1).then(|| {
            let mut r = row.clone();
            r.clip = Rect { x: x1, w: c.x + c.w - x1, ..c };
            r
        });
        if x0 > c.x {
            row.clip = Rect { w: (x0 - c.x).min(c.w), ..c };
            extra_rows.push(inside);
            if let Some(r) = right {
                extra_rows.push(r);
            }
        } else {
            *row = inside;
            if let Some(r) = right {
                extra_rows.push(r);
            }
        }
    }
    frame.rows.extend(extra_rows);

    let mut extra_glyphs = Vec::new();
    for g in frame.glyphs[glyphs_start..].iter_mut() {
        if (g.rect.y - row_y).abs() >= 0.5 {
            continue;
        }
        let c = g.clip;
        if g.rect.x >= x1 || g.rect.x + g.rect.w <= x0 || c.x >= x1 || c.x + c.w <= x0 {
            continue;
        }
        let ix0 = x0.max(c.x);
        let ix1 = x1.min(c.x + c.w);
        if ix1 <= ix0 {
            continue;
        }
        let mut inside = g.clone();
        inside.clip = Rect { x: ix0, w: ix1 - ix0, ..c };
        inside.color = recolor(inside.color);
        let right = (c.x + c.w > x1 && g.rect.x + g.rect.w > x1).then(|| {
            let mut r = g.clone();
            r.clip = Rect { x: x1, w: c.x + c.w - x1, ..c };
            r
        });
        if x0 > c.x {
            g.clip = Rect { w: (x0 - c.x).min(c.w), ..c };
            extra_glyphs.push(inside);
            if let Some(r) = right {
                extra_glyphs.push(r);
            }
        } else {
            *g = inside;
            if let Some(r) = right {
                extra_glyphs.push(r);
            }
        }
    }
    frame.glyphs.extend(extra_glyphs);
}

/// Draws a pane's rows, cursor and highlights from what `read_pane` read and the rows in `src`
/// (the screen's own, or a copy). It reads no screen.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::single_range_in_vec_init)]
fn build_pane(frame: &mut Frame, src: &Src, read: &PaneRead, orders: &[Option<std::sync::Arc<crate::bidi::Order>>], palette: &crate::palette::Palette, rect: Rect, cell: (f32, f32), focused: bool, look: &CursorLook, draw: &DrawPrefs, highlights: Option<&Highlights>, face: u16, mut cache: Option<&mut RowCache>) {
    let PaneRead { history, display_offset, cols, lines, shape, own_cursor, painted, cursor_at, cursor, wide_cursor, block_cursor, cursor_ligature, cursor_box, cursor_text, .. } = *read;
    // Underlines and strikethrough come from the cells' flags (`CellLook.ul`); the Win-click
    // target under the pointer gets a solid line in the link color.
    let mut hovered: Vec<(usize, usize)> = Vec::new();
    let (cw, ch) = cell;
    if face != crate::render::DEFAULT_FACE && !frame.face_heights.iter().any(|(f, _)| *f == face) {
        frame.face_heights.push((face, ch));
    }
    // The extra selections' columns on each visible row, computed once per frame.
    let first_row = (history - display_offset).max(0) as usize;
    let mut extra_runs: Vec<Vec<(usize, usize)>> = vec![Vec::new(); lines];
    for sub in highlights.map_or(&[][..], |h| h.selections) {
        let (from, to) = (sub.start.row.max(first_row), sub.end.row.min(first_row + lines.saturating_sub(1)));
        for row in from..=to {
            if let Some(span) = crate::seltext::row_span(sub, row, cols) {
                extra_runs[row - first_row].push(span);
            }
        }
    }
    // Cursor Hidden When Unfocused (`iTermTextDrawingHelper.m:4254-4256`).
    let key_cursor = highlights.is_some_and(|h| h.key_cursor);
    let ime = look.ime.as_ref().filter(|_| !key_cursor);
    let bg_brightness = crate::tab_theme::perceived(palette.bg);
    let bg_alpha = highlights.map_or(1.0, |h| h.bg_alpha);
    let opaque_colors = highlights.is_some_and(|h| h.opaque_colors);
    let scratch = cache.as_deref_mut().map(|c| std::cell::RefCell::new(std::mem::take(c.scratch())));
    let visual_col = |row: usize, col: usize| orders.get(row).and_then(|o| o.as_ref()).and_then(|o| o.lut.get(col)).map_or(col, |&v| v as usize);
    let split_cursor = block_cursor && (look.offset != (0.0, 0.0) || cursor_ligature);
    // HDR (iTerm2's iTermHDRText and cursor category): only over a dark pane background, and
    // an unfocused box cursor stays the profile's outline.
    let bg_dark = bg_brightness < 0.5;
    let text_gain = draw.hdr.text.map_or(1.0, |want| crate::hdr::text_gain(want, true, focused, bg_dark, draw.hdr.headroom));
    let cursor_white = draw
        .hdr
        .cursor
        .filter(|_| crate::hdr::cursor_on(true, bg_dark, draw.hdr.headroom))
        .filter(|_| crate::hdr::cursor_forces_white(matches!(shape, CursorShape::Block | CursorShape::HollowBlock), focused))
        .map(|want| crate::hdr::cursor_linear(want, draw.hdr.headroom));
    let cx = RowCtx { rows: src.rows, images: src.images, kitty: src.kitty, alt_kitty: src.alt_kitty, alt_screen: src.alt_screen, term_selection: src.term_selection, blink_allowed: src.blink_allowed, normalization: src.normalization, rect, cell, look, draw, highlights, face, palette, history, display_offset, cols, selection: read.selection.as_ref(), extra_runs: &extra_runs, block_cursor, cursor_at, cursor, wide_cursor, split_cursor, cursor_box, cursor_text, bg_brightness, bg_alpha, opaque_colors, orders, scratch: scratch.as_ref(), text_gain, cursor_white };
    // These rows are always built: the
    // cursor's, the ones beside it when Smart Cursor Color looks at its neighbors, the ones under
    // the IME popup and any in a display order.
    let context = cache.is_some().then(|| row_context(&cx, focused));
    let mut fresh = vec![false; lines];
    // Rows alacritty did not touch since the last frame skip the compare.
    let clean = cache.as_deref_mut().map(|c| c.begin_rows(lines));
    if cache.is_some() {
        let mut mark = |r: usize| {
            if let Some(f) = fresh.get_mut(r) {
                *f = true;
            }
        };
        for r in [own_cursor.or(painted).map(|(r, _, _)| r), cursor_at.map(|(r, _)| r)].into_iter().flatten() {
            mark(r);
            if look.smart.is_some() {
                mark(r + 1);
                mark(r.wrapping_sub(1));
            }
        }
        if let Some(d) = ime {
            d.pieces.iter().for_each(|p| mark(p.row));
            mark(d.caret.0);
        }
        orders.iter().enumerate().filter(|(_, o)| o.is_some()).for_each(|(r, _)| mark(r));
    }
    let (rows_mark, glyphs_mark, images_mark) = (frame.mark(List::Rows), frame.mark(List::Glyphs), frame.mark(List::Images));
    let first_visible_abs_line = src.dropped as i64 + (history - display_offset) as i64;
    let mut anchors: std::collections::HashMap<(u32, u32), (i64, i32)> = std::collections::HashMap::new();
    // Each row's natural-width layout (`NaturalWidthComplexScripts`): the cursor, the hover
    // underline and notes drawn after the rows follow its columns. Empty with the setting off.
    let mut layouts: Vec<Option<std::sync::Arc<crate::natural_width::RowLayout>>> = Vec::new();
    if draw.natural.is_some() {
        layouts.resize(lines, None);
    }
    for row in 0..lines {
        // Every row is built near y 0 and moved to its place, so a reused row and a new one do
        // the same arithmetic.
        // The row is built at the fraction of its top and placed at the whole pixel: underlines
        // and strikes snap to device pixels, so they must see the fraction.
        let top = rect.y + row as f32 * ch;
        let (base, frac) = (top.floor(), top - top.floor());
        if let (Some(cache), Some(context)) = (cache.as_deref_mut(), context)
            && !fresh[row]
        {
            let cells = cx.rows.row(row);
            let extra = row_extra(&cx, row, frac);
            // A kept row was not an image row, and a clean row has not become one.
            if let Some(kept) = clean.as_ref().filter(|c| c[row]).and_then(|_| cache.kept(row, context, extra)) {
                kept.place(frame, base, rect, row, &mut hovered);
                if let Some(l) = layouts.get_mut(row) {
                    *l = kept.natural.clone();
                }
                continue;
            }
            if !cells.iter().any(|c| c.image().is_some() || c.c == '\u{10EEEE}') {
                let out = if let Some(hit) = cache.get_parts(context, cells, extra) {
                    hit.clone()
                } else {
                    let out = build_row(&cx, row, frac);
                    cache.put(RowKey { context, cells: cells.to_vec(), extra }, out)
                };
                out.place(frame, base, rect, row, &mut hovered);
                if let Some(l) = layouts.get_mut(row) {
                    *l = out.natural.clone();
                }
                cache.note_row(row, Some((context, extra, out)));
                continue;
            }
        }
        if let Some(c) = cache.as_deref_mut() {
            c.note_row(row, None);
        }
        let out = build_row(&cx, row, frac);
        if let Some(l) = layouts.get_mut(row) {
            *l = out.natural.clone();
        }
        if !out.placeholder_anchors.is_empty() {
            let abs_line = first_visible_abs_line + row as i64;
            for &(img_id, pid, first_col) in &out.placeholder_anchors {
                let first_col = first_col as i32;
                anchors
                    .entry((img_id, pid))
                    .and_modify(|e| {
                        e.0 = e.0.min(abs_line);
                        e.1 = e.1.min(first_col);
                    })
                    .or_insert((abs_line, first_col));
            }
        }
        out.place(frame, base, rect, row, &mut hovered);
    }
    // The pane's rows carry its HDR gain. Built rows are shared across frames and panes, so
    // it is set here, and only when it is not 1.
    if text_gain != 1.0 {
        let from = frame.at(rows_mark);
        for r in &mut frame.rows[from..] {
            r.gain = text_gain;
        }
    }

    // The mouse reads these, so it finds exactly the columns this frame drew.
    if let Some(n) = draw.natural.as_ref().filter(|_| draw.live) {
        n.0.record_drawn((rect.x, rect.y), cw, layouts.clone());
    }
    if let Some(out) = frame.layouts_out.as_mut() {
        out.extend((0..lines).map(|row| layouts.get(row).cloned().flatten()));
    }
    let layout_of = |row: usize| layouts.get(row).and_then(|l| l.as_deref());
    let cursor_layout = cursor.and_then(|(row, _)| layout_of(row));
    // A run of columns of `row` as drawn: its left edge and width.
    let columns = |row: usize, start: usize, count: usize| match layout_of(row) {
        Some(l) => (rect.x + l.geometry.x(start), l.geometry.span(start, count)),
        None => (rect.x + start as f32 * cw, count as f32 * cw),
    };
    if split_cursor && let Some((cursor_row, cursor_col)) = cursor {
        let mut box_r = box_rect(&look.geometry, (rect.x, rect.y), cell, cursor_row, cursor_col, wide_cursor);
        if let Some(l) = cursor_layout {
            let (a, b) = l.cursor_edges(cursor_col, 1 + usize::from(wide_cursor));
            (box_r.x, box_r.w) = (rect.x + a, b - a);
        }
        box_r.x += look.offset.0;
        box_r.y += look.offset.1;
        let row_y = rect.y + cursor_row as f32 * ch;
        let (rows_start, glyphs_start) = (frame.at(rows_mark), frame.at(glyphs_mark));
        split_block_cursor_row(frame, rows_start, glyphs_start, rect, box_r, row_y, cw, cursor_text, look.alpha);
    }

    if let Some(h) = highlights {
        let top = history - display_offset;
        for (p, label) in h.labels {
            let row = p.row as i32 - top;
            if row >= 0 && (row as usize) < lines {
                let span = Span { text: label.clone(), color: LABEL_TEXT, bold: true, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
                // The tag sits at the leftmost of the cells it covers, where the row draws them.
                let col = visual_start(orders.get(row as usize).and_then(|o| o.as_deref()), p.col, label.chars().count());
                frame.rows.push(TextRow { x: columns(row as usize, col, 1).0, y: rect.y + row as f32 * ch, spans: vec![span].into(), clip: rect, scale: 1.0, face, gain: 1.0 });
            }
        }
    }
    let underline_y = |row: usize| rect.y + row as f32 * ch + ch - 1.0;
    if let Some(h) = highlights {
        let top = history - display_offset;
        for (m, label) in h.notes {
            // iTerm2: a 1 px yellow line 2 px above the row's bottom under each annotated cell.
            // Only the rows on screen, and only columns inside the pane.
            let first = m.start.row.max(top.max(0) as usize);
            let last = m.end.row.min((top + lines as i32 - 1).max(0) as usize);
            for r in first..=last.max(first) {
                let row = r as i32 - top;
                if row < 0 || row as usize >= lines || r > m.end.row {
                    continue;
                }
                let a = (if r == m.start.row { m.start.col } else { 0 }).min(cols - 1);
                let b = (if r == m.end.row { m.end.col } else { cols - 1 }).min(cols - 1);
                let y = rect.y + row as f32 * ch + ch - 3.0;
                // One line per visual piece the annotated cells are drawn in.
                let pieces = match orders.get(row as usize).and_then(|o| o.as_deref()) {
                    Some(o) => crate::bidi::visual_spans(o, a..b + 1),
                    None => vec![a..b + 1],
                };
                for piece in pieces {
                    let (x, w) = columns(row as usize, piece.start, piece.end - piece.start);
                    frame.overlay.push(Quad { rect: Rect { x, y, w, h: 1.0 }, color: rgba(NOTE, 1.0) });
                }
            }
            // A note on show: its text in a box after the annotated text.
            let row = m.end.row as i32 - top;
            if let (Some(text), true) = (label, row >= 0 && (row as usize) < lines) {
                let shown: String = text.lines().next().unwrap_or_default().chars().take(40).collect();
                // The box follows the annotated text's rightmost visual cell.
                let from = if m.start.row == m.end.row { m.start.col } else { 0 };
                let end_col = orders.get(row as usize).and_then(|o| o.as_deref()).and_then(|o| crate::bidi::visual_spans(o, from.min(m.end.col)..m.end.col + 1).last().map(|r| r.end - 1)).unwrap_or(m.end.col);
                // Where the row draws the column two after it (a natural-width row moves it, 3d08ff7c9).
                let x = columns(row as usize, end_col + 2, 1).0.min(rect.x + (rect.w - (shown.chars().count() as f32 + 1.0) * cw).max(0.0));
                let y = rect.y + row as f32 * ch;
                let r = Rect { x, y, w: (shown.chars().count() as f32 + 1.0) * cw, h: ch };
                frame.quads.push(Quad { rect: r, color: rgba(NOTE_BG, 1.0) });
                let span = Span { text: shown, color: rgb(0, 0, 0), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
                frame.rows.push(TextRow { x: x + cw * 0.5, y, spans: vec![span].into(), clip: rect, scale: 1.0, face, gain: 1.0 });
            }
        }
    }
    // Right-to-left rows reverse the order the hovered cells were found in.
    hovered.sort_unstable();
    if let Some(h) = highlights {
        let mut i = 0;
        while i < hovered.len() {
            let (row, start) = hovered[i];
            let mut end = start;
            while i + 1 < hovered.len() && hovered[i + 1] == (row, end + 1) {
                i += 1;
                end += 1;
            }
            let (x, w) = columns(row, start, end - start + 1);
            let r = Rect { x, y: underline_y(row), w, h: 1.0 };
            frame.overlay.push(Quad { rect: r, color: rgba(h.link, 1.0) });
            i += 1;
        }
    }

    if let Some((row, col)) = cursor.filter(|_| key_cursor) {
        // Drawn over the cell, as iTerm2 draws its key image: light on a dark background, dark
        // on a light one (`key-light`, `key-dark`), sized to the cell (the icon font's em is
        // about the line height over 1.2).
        let r = Rect { x: columns(row, col, 1).0, y: rect.y + row as f32 * ch, w: cw, h: ch };
        let bg = { let mut v = Vec::new(); row_looks(&cx, row, 0.0, &mut Vec::new(), &mut Vec::new(), &mut Vec::new(), &mut v); v }.get(col).map_or(palette.bg, |c| c.bg);
        let scale = (cw * 1.2 / ch.max(1.0)).min(1.0);
        let span = Span { text: crate::pwm_prompt::KEY_GLYPH.to_string(), color: match_text(bg), bold: false, italic: false, alt_font: false, icon: true, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        frame.rows.push(TextRow { x: r.x, y: r.y + (ch - ch * scale) / 2.0, spans: vec![span].into(), clip: r, scale, face, gain: 1.0 });
    } else if let Some((row, col)) = cursor {
        let origin = (rect.x, rect.y);
        let mut r = box_rect(&look.geometry, origin, cell, row, col, wide_cursor);
        let mut solid = cursor_rect(&look.geometry, shape, origin, cell, row, col, wide_cursor);
        if let Some(l) = cursor_layout {
            // A box or underline covers what its columns draw; a bar goes to its column's left
            // edge and keeps its width.
            let (a, b) = l.cursor_edges(col, 1 + usize::from(wide_cursor));
            (r.x, r.w) = (rect.x + a, b - a);
            solid.x = rect.x + if shape == CursorShape::Beam { l.geometry.x(col) } else { a };
            if shape != CursorShape::Beam {
                solid.w = b - a;
            }
        }
        // A sliding bar or underline is drawn at its slid place, with its shadow and outline.
        solid.x += look.offset.0;
        solid.y += look.offset.1;
        let color = cursor_white.map_or_else(|| rgba(palette.cursor, look.alpha), |v| [v, v, v, look.alpha]);
        match shape {
            CursorShape::Beam | CursorShape::Underline => {
                frame.overlay.push(Quad { rect: solid, color });
                // The shadow follows the cursor and fades with it; the outline is a second
                // pass over the text (`iTermTextDrawingHelper.m:556-565`).
                if let Some((r, mut c)) = look.shadow.then(|| crate::cursor_look::shadow(shape, solid, palette.cursor, look.geometry.scale)).flatten() {
                    c[3] *= look.alpha;
                    frame.overlay.push(Quad { rect: r, color: c });
                }
                if look.outline {
                    for (r, mut c) in crate::cursor_look::outline(shape, solid, palette.bg, look.geometry.scale) {
                        c[3] *= look.alpha;
                        frame.overlay.push(Quad { rect: r, color: c });
                    }
                }
            }
            _ if !block_cursor => {
                let mut r = r;
                r.x += look.offset.0;
                r.y += look.offset.1;
                for edge in [
                    Rect { h: 1.0, ..r },
                    Rect { y: r.y + r.h - 1.0, h: 1.0, ..r },
                    Rect { w: 1.0, ..r },
                    Rect { x: r.x + r.w - 1.0, w: 1.0, ..r },
                ] {
                    frame.overlay.push(Quad { rect: edge, color: cursor_white.map_or_else(|| rgba(palette.cursor, 1.0), |v| [v, v, v, 1.0]) });
                }
            }
            _ => {}
        }
    }

    if let Some(fx) = &read.fx {
        frame.fx = Some(fx.clone());
    }

    // A smear (`CursorSmearView`) is the cursor color, drawn over the cell, under the dim.
    if let Some(poly) = look.smear.filter(|_| !key_cursor) {
        fill_polygon(&mut frame.overlay, &poly, rgba(palette.cursor, 1.0));
    }

    // The IME composition: each run on the default background (cut out of the grid's text) in
    // the default text color with an underline, then the caret in its color.
    if let Some(d) = ime {
        for piece in d.pieces.iter().filter(|p| p.row < lines) {
            // On a right-to-left row the cells the composition covers are drawn where the row's
            // order puts them: the piece starts at the first of their visual pieces.
            let col = visual_start(orders.get(piece.row).and_then(|o| o.as_deref()), piece.col, piece.cells);
            // On a natural-width row it starts at its column's left edge and keeps its size.
            let r = Rect { x: columns(piece.row, col, 1).0, y: rect.y + piece.row as f32 * ch, w: piece.cells as f32 * cw, h: ch };
            cut_out(frame, r, ch);
            frame.popups.push(Quad { rect: r, color: rgba(palette.bg, 1.0) });
            let span = Span { text: piece.text.clone(), color: palette.fg, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
            frame.rows.push(TextRow { x: r.x, y: r.y, spans: vec![span].into(), clip: Rect { w: rect.x + rect.w - r.x, ..r }, scale: 1.0, face, gain: 1.0 });
            let line = look.geometry.scale.max(1.0).round();
            frame.overlay.push(Quad { rect: Rect { y: r.y + ch - line, h: line, ..r }, color: rgba(palette.fg, 1.0) });
        }
        if d.caret.0 < lines {
            let caret = (d.caret.0, visual_col(d.caret.0, d.caret.1));
            let mut r = crate::ime::caret_rect(caret, (rect.x, rect.y), cell, look.geometry.base_cell.1, cols, look.geometry.scale);
            // The caret goes to its column's left edge on a natural-width row.
            if let Some(l) = layout_of(caret.0) {
                r.x = (rect.x + l.geometry.x(caret.1)).min(rect.x + cols as f32 * cw - r.w);
            }
            frame.overlay.push(Quad { rect: r, color: rgba(d.caret_color, 1.0) });
        }
    }

    // The selected command: the two-frame outline, then the shade over everything outside it, in
    // the overlay so they lie over the text and inside the pane's slice (13s P17).
    if let Some((region, shade)) = highlights.and_then(|h| h.command_region.zip(h.shade).map(|(r, s)| (r, (s, h.outline)))) {
        let (shade, outline) = shade;
        let grid = Rect { x: rect.x, y: rect.y, w: cols as f32 * cw, h: lines as f32 * ch };
        for r in crate::cmdsel::shade_rects(grid, ch, first_row, lines, region, look.geometry.scale) {
            frame.overlay.push(Quad { rect: r, color: shade });
        }
        for (layer, r) in crate::cmdsel::outline_edges(grid, ch, first_row, lines, region, look.geometry.scale) {
            frame.overlay.push(Quad { rect: r, color: rgba(outline[layer], 1.0) });
        }
    }

    // Highlights carry their own dim (the app's gray quad); the preview paths pass none and keep
    // today's fade until 13y.
    if !focused && highlights.is_none() {
        frame.overlay.push(Quad { rect, color: rgba(palette.bg, DIM_ALPHA) });
    }
    let images_start = frame.at(images_mark);
    merge_vertical_image_quads(&mut frame.images, images_start);
    if !src.alt_screen {
        // The alternate screen's placements in the shared history draw first in every layer, the
        // main screen's over them (iTerm2's `kittyImageDraws`: the hidden store's history, then
        // the shown store's).
        let mut under_end = images_start;
        if let Some(alt_kitty) = src.alt_kitty {
            let (below, under, over) = alt_kitty.history_direct_quads(src.primary_abs_base, first_visible_abs_line, rect, cell);
            frame.images_below.extend(below);
            under_end += under.len();
            if !under.is_empty() {
                frame.images.splice(images_start..images_start, under);
            }
            frame.images_over.extend(over);
        }
        if let Some(kitty) = src.kitty {
            let (below, under, over) = kitty.direct_quads(first_visible_abs_line, rect, cell, &anchors);
            frame.images_below.extend(below);
            if !under.is_empty() {
                frame.images.splice(under_end..under_end, under);
            }
            frame.images_over.extend(over);
        }
    } else if let Some(alt_kitty) = src.alt_kitty {
        let (below, under, over) = alt_kitty.direct_quads(first_visible_abs_line, rect, cell, &anchors);
        frame.images_below.extend(below);
        if !under.is_empty() {
            frame.images.splice(images_start..images_start, under);
        }
        frame.images_over.extend(over);
    }
    // Hand the looks buffer back, emptied, for the next frame.
    if let (Some(c), Some(buf)) = (cache, scratch) {
        c.scratch = buf.into_inner();
    }
}

/// Merges vertically contiguous aligned `ImageQuad`s emitted for a pane (`37887e791`).
fn merge_vertical_image_quads(images: &mut Vec<ImageQuad>, start: usize) {
    if images.len() <= start + 1 {
        return;
    }
    let can_merge = |prev: &ImageQuad, next: &ImageQuad| -> bool {
        !prev.repeat
            && !next.repeat
            && prev.key == next.key
            && (prev.rect.x - next.rect.x).abs() <= 1e-4
            && (prev.rect.w - next.rect.w).abs() <= 1e-4
            && (prev.rect.y + prev.rect.h - next.rect.y).abs() <= 1e-4
            && (prev.uv[0] - next.uv[0]).abs() <= 1e-5
            && (prev.uv[2] - next.uv[2]).abs() <= 1e-5
            && (prev.uv[3] - next.uv[1]).abs() <= 1e-5
    };
    let mut write = start;
    for read in start..images.len() {
        let mut merged = false;
        for k in (start..write).rev() {
            if can_merge(&images[k], &images[read]) {
                let bottom = images[read].rect.y + images[read].rect.h;
                let uv3 = images[read].uv[3];
                images[k].rect.h = bottom - images[k].rect.y;
                images[k].uv[3] = uv3;
                merged = true;
                break;
            }
        }
        if !merged {
            if write != read {
                images.swap(write, read);
            }
            write += 1;
        }
    }
    images.truncate(write);
}

/// Draws the tab bar across `area`. Returns each tab's rectangle, for clicks.
/// iTerm2's mark colors (iTermTextDrawingHelper), in sRGB.
pub fn mark_rgba(c: crate::marks::MarkColor) -> [f32; 4] {
    use crate::marks::MarkColor::*;
    let (r, g, b) = match c {
        Success => (0.538, 0.757, 1.0),
        Other => (0.857, 0.847, 0.426),
        Error => (0.987, 0.448, 0.426),
    };
    [r, g, b, 1.0]
}

/// The color of a mark's indicator (`TDH:1305-1346`): with "Use Theme Mark Colors" the ANSI
/// blue, yellow and red; otherwise iTerm2's fixed colors (`mark_rgba`).
pub fn mark_color(c: crate::marks::MarkColor, palette: &crate::palette::Palette, theme: bool) -> Rgb {
    use crate::marks::MarkColor::*;
    if theme {
        return palette.ansi[match c {
            Success => 4,
            Other => 3,
            Error => 1,
        }];
    }
    let [r, g, b, _] = mark_rgba(c);
    let u = |v: f32| (v * 255.0).round() as u8;
    Rgb { r: u(r), g: u(g), b: u(b) }
}

/// A line-style mark's line color (`TDH:1448-1456`): the mark color blended 50% with the
/// default background.
pub fn line_mark_color(mark: Rgb, bg: Rgb) -> Rgb {
    let mix = |m: u8, b: u8| ((m as f32 + b as f32) / 2.0).round() as u8;
    rgb(mix(mark.r, bg.r), mix(mark.g, bg.g), mix(mark.b, bg.b))
}

/// A line-style mark (`TDH:1380-1414`): a 1 px line across the pane at the row's top minus
/// half a cell, stopping 15 cells short of the right when the mark has a command.
pub fn line_mark(frame: &mut Frame, rect: Rect, row: usize, cell: (f32, f32), color: Rgb, has_command: bool, cols: usize) {
    let y = (rect.y + (row as f32 - 0.5) * cell.1).round();
    if y < rect.y {
        return;
    }
    let cells = if has_command { cols.saturating_sub(LINE_MARK_RIGHT_INSET) } else { cols };
    frame.overlay.push(Quad { rect: Rect { x: rect.x, y, w: cells as f32 * cell.0, h: 1.0 }, color: rgba(color, 1.0) });
}

/// A pane's scrollbar, over the text and the pane's backdrop margins (it holds no text).
/// The legacy style is an opaque track with a rounded knob when there is history; the
/// overlay style is a translucent thumb, 7 points wide, widening to the track's width
/// under the pointer. Gray, light or dark with the window.
pub fn scrollbar(frame: &mut Frame, g: &crate::scrollbar::Geometry, style: crate::scrollbar::Style, dark: bool, hover: bool) {
    use crate::scrollbar::{LEGACY_WIDTH, OVERLAY_WIDTH, Style};
    let gray = |v: f32, a: f32| [v, v, v, a];
    match style {
        Style::Legacy => {
            let scale = g.track.w / LEGACY_WIDTH;
            frame.scrollbars.push(Quad { rect: g.track, color: gray(if dark { 0.13 } else { 0.96 }, 1.0) });
            let edge = Rect { w: scale.max(1.0), ..g.track };
            frame.scrollbars.push(Quad { rect: edge, color: gray(if dark { 0.24 } else { 0.86 }, 1.0) });
            if g.thumb.h < g.track.h {
                let inset = 3.0 * scale;
                let knob = Rect { x: g.thumb.x + inset, y: g.thumb.y + 2.0 * scale, w: g.thumb.w - 2.0 * inset, h: (g.thumb.h - 4.0 * scale).max(1.0) };
                let v = match (dark, hover) {
                    (false, false) => 0.62,
                    (false, true) => 0.48,
                    (true, false) => 0.42,
                    (true, true) => 0.58,
                };
                rounded_box(&mut frame.scrollbars, knob, knob.w / 2.0, gray(v, 1.0));
            }
        }
        Style::Overlay => {
            let scale = g.track.w / OVERLAY_WIDTH;
            let w = if hover { g.track.w } else { 7.0 * scale };
            let thumb = Rect { x: g.track.x + g.track.w - w, w, ..g.thumb };
            let (v, a) = (if dark { 1.0 } else { 0.0 }, if hover { 0.65 } else { 0.45 });
            rounded_box(&mut frame.scrollbars, thumb, w / 2.0, gray(v, a));
        }
    }
}

/// Marks and search results along the scrollbar (`MM:85-125`): per non-empty series, each
/// tick a 1 px outline around a fill inset by 1, at `MINIMAP_ALPHA`. `track` is the minimap
/// rectangle (`Geometry::minimap`). Series draw in the order given.
pub fn scrollbar_ticks(frame: &mut Frame, track: Rect, series: &[(crate::scrollbar::Series, Vec<usize>)], total: usize, scale: f32) {
    use crate::scrollbar::{MINIMAP_ALPHA, series_colors, ticks};
    for (kind, lines) in series {
        let (outline, fill) = series_colors(*kind);
        for t in ticks(track, lines, total, false, scale) {
            let c = rgba(outline, MINIMAP_ALPHA);
            // The outline is half a point stroked, so a point wide at each side: `scale` px. The
            // side edges stop at the top and bottom edges so no corner draws twice.
            let o = scale.max(1.0);
            for edge in [Rect { h: o, ..t }, Rect { y: t.y + t.h - o, h: o, ..t }, Rect { y: t.y + o, h: (t.h - 2.0 * o).max(0.0), w: o, ..t }, Rect { x: t.x + t.w - o, y: t.y + o, h: (t.h - 2.0 * o).max(0.0), w: o }] {
                frame.scrollbars.push(Quad { rect: edge, color: c });
            }
            let inner = Rect { x: t.x + o, y: t.y + o, w: (t.w - 2.0 * o).max(0.0), h: (t.h - 2.0 * o).max(0.0) };
            frame.scrollbars.push(Quad { rect: inner, color: rgba(fill, MINIMAP_ALPHA) });
        }
    }
}

/// `iTermTextDrawingHelperLineStyleMarkRightInsetCells`: the cells a line-style mark leaves
/// free at the right for a command's buttons.
const LINE_MARK_RIGHT_INSET: usize = 15;

/// True when a line-style mark on `row` is not drawn: inside the selected command's rows
/// (first, last) or two rows after `last`, as iTerm2's `NSMaxRange + 1` (`TDH:1387-1394`).
pub fn line_mark_hidden(row: usize, region: Option<(usize, usize)>) -> bool {
    region.is_some_and(|(first, last)| (first..=last).contains(&row) || row == last + 2)
}

/// Mark indicators: a bar in the left padding beside each marked row on screen, in the
/// mark's color (`mark_color`).
pub fn mark_bars(frame: &mut Frame, marks: &[(usize, crate::marks::MarkColor)], inner: Rect, cell_h: f32, pad: f32, palette: &crate::palette::Palette, theme: bool) {
    let w = (pad * 0.75).max(1.0);
    for (row, color) in marks {
        let rect = Rect { x: inner.x - pad, y: inner.y + *row as f32 * cell_h, w, h: cell_h };
        frame.overlay.push(Quad { rect, color: rgba(mark_color(*color, palette, theme), 1.0) });
    }
}

/// Block gutter bars: `(view row, folded, hovered)`, in the left padding; filled, an
/// outline when folded, red (ANSI 1) when hovered.
pub fn block_bars(frame: &mut Frame, bars: &[(usize, bool, bool)], inner: Rect, cell_h: f32, pad: f32, fg: Rgb, red: Rgb) {
    let w = (pad - 2.0).max(1.0);
    for &(row, folded, hover) in bars {
        let r = Rect { x: inner.x - pad + 1.0, y: inner.y + row as f32 * cell_h, w, h: cell_h };
        let color = rgba(if hover { red } else { fg }, 1.0);
        if folded {
            for edge in [
                Rect { h: 1.0, ..r },
                Rect { y: r.y + r.h - 1.0, h: 1.0, ..r },
                Rect { w: 1.0, ..r },
                Rect { x: r.x + r.w - 1.0, w: 1.0, ..r },
            ] {
                frame.overlay.push(Quad { rect: edge, color });
            }
        } else {
            frame.overlay.push(Quad { rect: r, color });
        }
    }
}

/// A hovered block's pill: one rounded bar behind its buttons, a copy icon (two squares),
/// and a fold icon (bars drawn closer together, or apart when folded).
pub fn block_pill(frame: &mut Frame, buttons: &[(Rect, crate::blocks::PillButton)], folded: bool, bg: Rgb, fg: Rgb) {
    let (Some(first), Some(last)) = (buttons.iter().map(|b| b.0.x).reduce(f32::min), buttons.iter().map(|b| b.0.x + b.0.w).reduce(f32::max)) else { return };
    let r = buttons[0].0;
    let pill = Rect { x: first - 6.0, y: r.y, w: last - first + 12.0, h: r.h };
    frame.overlay.push(Quad { rect: pill, color: rgba(bg, 0.95) });
    for edge in [Rect { h: 1.0, ..pill }, Rect { y: pill.y + pill.h - 1.0, h: 1.0, ..pill }, Rect { w: 1.0, ..pill }, Rect { x: pill.x + pill.w - 1.0, w: 1.0, ..pill }] {
        frame.overlay.push(Quad { rect: edge, color: rgba(fg, 0.3) });
    }
    let c = rgba(fg, 1.0);
    for (b, kind) in buttons {
        let s = (b.h * 0.7).min(b.w * 0.7);
        let (x, y) = (b.x + (b.w - s) / 2.0, b.y + (b.h - s) / 2.0);
        match kind {
            crate::blocks::PillButton::Copy => {
                let q = s * 0.7;
                for (dx, dy) in [(0.0, 0.0), (s - q, s - q)] {
                    let sq = Rect { x: x + dx, y: y + dy, w: q, h: q };
                    for e in [Rect { h: 1.0, ..sq }, Rect { y: sq.y + q - 1.0, h: 1.0, ..sq }, Rect { w: 1.0, ..sq }, Rect { x: sq.x + q - 1.0, w: 1.0, ..sq }] {
                        frame.overlay.push(Quad { rect: e, color: c });
                    }
                }
            }
            crate::blocks::PillButton::Fold => {
                let gap = if folded { s * 0.45 } else { s * 0.15 };
                let mid = y + s / 2.0;
                frame.overlay.push(Quad { rect: Rect { x, y: mid - gap - 1.0, w: s, h: 1.5 }, color: c });
                frame.overlay.push(Quad { rect: Rect { x, y: mid + gap, w: s, h: 1.5 }, color: c });
            }
        }
    }
}

/// A porthole's look: colors, the language button's text, Wide, and the sideways scroll.
pub struct PortholeChrome<'a> {
    pub fg: Rgb,
    pub bg: Rgb,
    pub language: &'a str,
    pub wide: bool,
    pub scroll_x: f32,
}

/// Where a porthole's controls are, for clicks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PortholeControls {
    pub close: Rect,
    pub language: Rect,
    pub wide: Rect,
}

fn cut(r: Rect, clip: Rect) -> Option<Rect> {
    let x0 = r.x.max(clip.x);
    let y0 = r.y.max(clip.y);
    let x1 = (r.x + r.w).min(clip.x + clip.w);
    let y1 = (r.y + r.h).min(clip.y + clip.h);
    (x1 > x0 && y1 > y0).then_some(Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
}

/// `a` moved `t` of the way toward `b`: `b` at alpha `t` over `a` (text has no alpha of its
/// own; the one blend for scene, the status bar and the composer).
pub fn blend(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    rgb(m(a.r, b.r), m(a.g, b.g), m(a.b, b.b))
}

/// Pixels between a porthole's frame and its text.
pub const PORTHOLE_MARGIN: f32 = 8.0;

/// The lines of a laid-out document, cut to `area`: the `marks` (selection and find rectangles
/// from the text's top left, with their color and alpha) under the text, then each line's code
/// band, rule, underlines and runs. `origin` is where the text's top left sits; `band` is the
/// left edge and width a code band and a rule are drawn in (a rule stops `PORTHOLE_MARGIN` short
/// of the band's right edge); `back` and `fg` are the document's background and text colors.
#[allow(clippy::too_many_arguments)] // a parameter struct would only move the list; callers pass the pieces they already hold
pub fn doc_lines(frame: &mut Frame, origin: (f32, f32), lines: &[crate::porthole::render::VisualLine], marks: &[(Rect, Rgb, f32)], area: Rect, band: (f32, f32), back: Rgb, fg: Rgb) {
    let (ox, oy) = origin;
    // Selection and find marks, from the text's top left, under the text.
    for (m, color, alpha) in marks {
        if let Some(r) = cut(Rect { x: ox + m.x, y: oy + m.y, ..*m }, area) {
            frame.quads.push(Quad { rect: r, color: rgba(*color, *alpha) });
        }
    }
    for l in lines {
        let y = oy + l.y;
        if l.table_bg {
            let tw = l.spans.last().map_or(0.0, |(sx, sw)| sx + sw).max(band.1 - (ox + l.x - band.0) - PORTHOLE_MARGIN);
            if tw > 0.0
                && let Some(r) = cut(Rect { x: ox + l.x, y, w: tw, h: l.h }, area)
            {
                frame.quads.push(Quad { rect: r, color: rgba(blend(back, fg, 0.08), 1.0) });
            }
        }
        if l.code_bg
            && let Some(r) = cut(Rect { x: band.0, y, w: band.1, h: l.h }, area) {
                frame.quads.push(Quad { rect: r, color: rgba(blend(back, fg, 0.08), 1.0) });
            }
        for d in 0..l.quote_depth {
            let bx = ox + l.quote_x + d as f32 * l.quote_step + 2.0;
            if let Some(r) = cut(Rect { x: bx, y, w: 3.0, h: l.h }, area) {
                frame.quads.push(Quad { rect: r, color: rgba(fg, 0.3) });
            }
        }
        if l.rule
            && let Some(r) = cut(Rect { x: ox + l.x, y: y + l.h / 2.0, w: band.1 - PORTHOLE_MARGIN - l.x, h: 1.0 }, area) {
                frame.quads.push(Quad { rect: r, color: rgba(fg, 0.5) });
            }
        if l.table_rule {
            let tw = l.spans.last().map_or(0.0, |(sx, sw)| sx + sw).max(band.1 - (ox + l.x - band.0) - PORTHOLE_MARGIN);
            if tw > 0.0
                && let Some(r) = cut(Rect { x: ox + l.x, y: y + l.h - 1.0, w: tw, h: 1.0 }, area)
            {
                frame.quads.push(Quad { rect: r, color: rgba(fg, 0.3) });
            }
        }
        for (run, (sx, sw)) in l.runs.iter().zip(&l.spans) {
            if run.image.is_some()
                && let Some(r) = cut(Rect { x: ox + l.x + sx, y: y + 1.0, w: *sw, h: (l.h - 2.0).max(1.0) }, area)
            {
                frame.quads.push(Quad { rect: r, color: rgba(blend(back, fg, 0.12), 1.0) });
            }
            if run.underline
                && let Some(r) = cut(Rect { x: ox + l.x + sx, y: y + l.h - 2.0, w: *sw, h: 1.0 }, area) {
                    frame.quads.push(Quad { rect: r, color: rgba(run.color, 1.0) });
                }
            if run.strike
                && let Some(r) = cut(Rect { x: ox + l.x + sx, y: y + l.h * 0.52, w: *sw, h: 1.0 }, area)
            {
                frame.strikes.push(Quad { rect: r, color: rgba(run.color, 1.0) });
            }
        }
        if l.positioned {
            for (r, (sx, _)) in l.runs.iter().zip(&l.spans) {
                let span = Span { text: r.text.clone(), color: r.color, bold: r.bold, italic: r.italic, alt_font: false, icon: false, prose: r.face == crate::porthole::render::Face::Prose, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
                frame.rows.push(TextRow { x: ox + l.x + sx, y, spans: vec![span].into(), clip: area, scale: l.scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            }
        } else {
            let spans = l
                .runs
                .iter()
                .map(|r| Span { text: r.text.clone(), color: r.color, bold: r.bold, italic: r.italic, alt_font: false, icon: false, prose: r.face == crate::porthole::render::Face::Prose, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false })
                .collect();
            frame.rows.push(TextRow { x: ox + l.x, y, spans, clip: area, scale: l.scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
    }
}

/// A porthole over its rows (iTerm2's chrome): the background moved 20% toward grey, a 1 px
/// border in the text color at 50%, the close button, the language button, and Wide at the
/// top right, then the laid-out lines (`lines` holds the ones in view), all cut to `clip`.
pub fn porthole(frame: &mut Frame, rect: Rect, clip: Rect, lines: &[crate::porthole::render::VisualLine], marks: &[(Rect, Rgb, f32)], chrome: &PortholeChrome, cell: (f32, f32)) -> PortholeControls {
    let (fg, bg) = (chrome.fg, chrome.bg);
    let back = blend(bg, rgb(128, 128, 128), 0.2);
    if let Some(r) = cut(rect, clip) {
        frame.quads.push(Quad { rect: r, color: rgba(back, 1.0) });
    }
    for edge in [Rect { h: 1.0, ..rect }, Rect { y: rect.y + rect.h - 1.0, h: 1.0, ..rect }, Rect { w: 1.0, ..rect }, Rect { x: rect.x + rect.w - 1.0, w: 1.0, ..rect }] {
        if let Some(r) = cut(edge, clip) {
            frame.quads.push(Quad { rect: r, color: rgba(fg, 0.5) });
        }
    }
    let s = cell.1;
    let close = Rect { x: rect.x + rect.w - 2.0 - s, y: rect.y + 2.0, w: s, h: s };
    let lw = (chrome.language.chars().count() as f32 + 2.0) * cell.0;
    let language = Rect { x: close.x - 4.0 - lw, y: close.y, w: lw, h: s };
    let ww = 8.0 * cell.0;
    let wide = Rect { x: language.x - 2.0 - ww, y: close.y, w: ww, h: s };
    let text = |t: String, color: Rgb, icon: bool| Span { text: t, color, bold: false, italic: false, alt_font: false, icon, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    if let Some(c) = cut(close, clip) {
        frame.rows.push(TextRow { x: close.x + (s - cell.0) / 2.0, y: close.y, spans: vec![text("\u{E711}".into(), blend(bg, fg, 0.5), true)].into(), clip: c, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    if let Some(c) = cut(language, clip) {
        frame.quads.push(Quad { rect: c, color: rgba(blend(back, fg, 0.12), 1.0) });
        frame.rows.push(TextRow { x: language.x + cell.0, y: language.y, spans: vec![text(chrome.language.to_string(), fg, false)].into(), clip: c, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    if let Some(c) = cut(wide, clip) {
        let label = if chrome.wide { "[x] Wide" } else { "[ ] Wide" };
        frame.rows.push(TextRow { x: wide.x, y: wide.y, spans: vec![text(label.into(), fg, false)].into(), clip: c, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    let inner = Rect { x: rect.x + 4.0, y: rect.y + 4.0 + s, w: rect.w - 8.0, h: rect.h - 8.0 - s };
    let Some(area) = cut(inner, clip) else { return PortholeControls { close, language, wide } };
    let ox = rect.x + PORTHOLE_MARGIN - chrome.scroll_x;
    let oy = rect.y + PORTHOLE_MARGIN + s;
    doc_lines(frame, (ox, oy), lines, marks, area, (inner.x, inner.w), back, fg);
    PortholeControls { close, language, wide }
}

/// A badge behind the text: four copies in the background color make its outline, then the
/// fill in the badge color at its alpha over the background.
pub fn badge(frame: &mut Frame, pane: Rect, l: &crate::badge::BadgeLayout, color: Rgb, alpha: f32, bg: Rgb, font_px: f32) {
    let fill = blend(bg, color, alpha);
    let scale = l.size / font_px.max(1.0);
    let line_h = l.size * crate::badge::LINE;
    for (dx, dy, c) in [(-1.0, 0.0, bg), (1.0, 0.0, bg), (0.0, -1.0, bg), (0.0, 1.0, bg), (0.0, 0.0, fill)] {
        for (i, (text, w)) in l.lines.iter().zip(&l.widths).enumerate() {
            let x = pane.x + l.rect.x + l.rect.w - w + dx;
            let y = pane.y + l.rect.y + i as f32 * line_h + dy;
            let span = Span { text: text.clone(), color: c, bold: true, italic: false, alt_font: false, icon: false, prose: false, badge: true, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
            frame.rows.push(TextRow { x, y, spans: vec![span].into(), clip: pane, scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
    }
}

/// How an inline button looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ButtonFace {
    Copy,
    Icon(char),
    /// A custom button whose icon has no glyph: nothing is drawn.
    Blank,
}

/// A horizontal gradient over `rect` (`CAGradientLayer`: `colors` as sRGB floats with alpha at
/// evenly spaced locations, left to right), cut to `clip`, in vertical slices at most 2 pixels
/// wide in `frame.overlay` (OSC 9;4 progress bars).
pub fn gradient_bar(frame: &mut Frame, rect: Rect, colors: &[[f32; 4]], clip: Rect) {
    const SLICE: f32 = 2.0;
    if colors.is_empty() || rect.w <= 0.0 || rect.h <= 0.0 {
        return;
    }
    // Locations are i / (n - 1), a single color is flat (`CAGradientLayer.locations`).
    let color_at = |t: f32| -> [f32; 4] {
        if colors.len() == 1 {
            return colors[0];
        }
        let x = t.clamp(0.0, 1.0) * (colors.len() - 1) as f32;
        let i = (x.floor() as usize).min(colors.len() - 2);
        let f = x - i as f32;
        let (a, b) = (colors[i], colors[i + 1]);
        [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f, a[3] + (b[3] - a[3]) * f]
    };
    let linear = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
    let first = ((clip.x - rect.x) / SLICE).floor().max(0.0) as usize;
    let mut x = rect.x + first as f32 * SLICE;
    while x < rect.x + rect.w && x < clip.x + clip.w {
        let w = SLICE.min(rect.x + rect.w - x);
        let c = color_at((x + w / 2.0 - rect.x) / rect.w);
        if let Some(r) = cut(Rect { x, y: rect.y, w, h: rect.h }, clip) {
            frame.overlay.push(Quad { rect: r, color: [linear(c[0]), linear(c[1]), linear(c[2]), c[3]] });
        }
        x += SLICE;
    }
}

/// OSC 1337 inline buttons: a faint rounded box with the icon, at 40% when inert.
pub fn inline_buttons(frame: &mut Frame, buttons: &[(Rect, ButtonFace, bool)], bg: Rgb, fg: Rgb) {
    for (r, face, valid) in buttons {
        let a = if *valid { 1.0 } else { 0.4 };
        let mix = |t: f32| rgb((bg.r as f32 + (fg.r as f32 - bg.r as f32) * t).round() as u8, (bg.g as f32 + (fg.g as f32 - bg.g as f32) * t).round() as u8, (bg.b as f32 + (fg.b as f32 - bg.b as f32) * t).round() as u8);
        match face {
            ButtonFace::Blank => {}
            ButtonFace::Copy => {
                frame.quads.push(Quad { rect: *r, color: rgba(mix(0.15 * a), 1.0) });
                let s = (r.h * 0.6).min(r.w * 0.6);
                let q = s * 0.7;
                let (x, y) = (r.x + (r.w - s) / 2.0, r.y + (r.h - s) / 2.0);
                for (dx, dy) in [(0.0, 0.0), (s - q, s - q)] {
                    let sq = Rect { x: x + dx, y: y + dy, w: q, h: q };
                    for e in [Rect { h: 1.0, ..sq }, Rect { y: sq.y + q - 1.0, h: 1.0, ..sq }, Rect { w: 1.0, ..sq }, Rect { x: sq.x + q - 1.0, w: 1.0, ..sq }] {
                        frame.quads.push(Quad { rect: e, color: rgba(mix(a), 1.0) });
                    }
                }
            }
            ButtonFace::Icon(c) => {
                frame.quads.push(Quad { rect: *r, color: rgba(mix(0.15 * a), 1.0) });
                let span = Span { text: c.to_string(), color: mix(a), bold: false, italic: false, alt_font: false, icon: true, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
                frame.rows.push(TextRow { x: r.x + r.w / 4.0, y: r.y, spans: vec![span].into(), clip: *r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            }
        }
    }
}

/// One tab's look: its title, its subtitle line (the OSC 21337 status joined in), the status
/// dot, the tab color a program chose, the indicator, the spinner and the tab's number.
#[derive(Clone, Debug, Default)]
pub struct TabLook {
    pub title: String,
    pub subtitle: String,
    pub subtitle_color: Option<Rgb>,
    pub dot: Option<Rgb>,
    /// True when all active statuses in the tab are snoozed (renders dot as dimmed moon glyph).
    pub snoozed: bool,
    pub color: Option<Rgb>,
    /// The one indicator a tab shows (when no status dot does).
    pub icon: Option<TabIcon>,
    /// The activity spinner shows (`activity_ui::tab_processing`).
    pub processing: bool,
    /// Paused indeterminate indicator (`PSMPausedIndicator`) shows instead of the spinner.
    pub paused_indicator: bool,
    /// The tab's number, from 1.
    pub number: usize,
    /// The close button is held down (`closeButtonPressed`).
    pub close_pressed: bool,
    /// Dragged along the bar (`app::tab_drag_ui`): drawn on its own background, over the
    /// tabs it passes.
    pub dragged: bool,
    /// Pinned (`Tab.pinned`): the pin at the tab's left, and on a horizontal bar only the
    /// title's first character (`YS:915-1027`).
    pub pinned: bool,
    /// The tab's group: its name and color (`Tab.group`).
    pub group: Option<(String, Rgb)>,
    /// Hidden in a collapsed group: no cell (`tab_layout::TabInput::hidden`).
    pub hidden: bool,
    /// The session's icon (`PTYSession tabGraphic`), drawn 16 by 16 points at the tab's left.
    pub icon_image: Option<TabImage>,
    /// OSC 9;4 in the tab's cell (`TBC:305-356`): the tab's progress, its clock, the active
    /// pane's color scheme and whether the tab bar is dark. Set only when the cell shows one.
    pub progress: Option<ProgressLook>,
    /// Highlighted in the Control-Tab switcher once the overlay is visible (`_previewedTabViewItem`).
    pub previewed: bool,
    /// Part of a Shift-click multi-tab selection (`multiSelectedTabViewItems`); non-active tabs
    /// receive a 0.25 accent tint (`drawMultiSelectionHighlights`).
    pub multi_selected: bool,
}

/// What a progress bar draws from: the state, its animation clock, the color scheme's name, dark.
pub type ProgressLook = (crate::progress::Progress, crate::progress::Anim, String, bool);

/// The tab bar's progress bar is this many points high (`PSMTabBarProgressBarHeight`).
pub const TAB_PROGRESS_PT: f32 = 2.0;

/// One OSC 9;4 bar in `rect` (`iTermProgressBarView`), cut to `clip`: the profile's background
/// first when `bg` is given, then by state a determinate gradient to its eased width, two copies
/// of the bar-wide indeterminate gradient at their centers, or the error gradient pulsing toward
/// its light colors. The clock counts in fractions of the bar (see `progress::Anim`).
pub fn progress_bar(frame: &mut Frame, rect: Rect, look: &ProgressLook, bg: Option<Rgb>, clip: Rect, now: std::time::Instant) {
    use crate::progress::{self, Progress};
    let (p, anim, scheme, dark) = (look.0, &look.1, look.2.as_str(), look.3);
    let Some(clip) = cut(rect, clip).filter(|_| p != Progress::Stopped) else { return };
    if let Some(bg) = bg
        && let Some(r) = cut(rect, clip) {
            frame.overlay.push(Quad { rect: r, color: rgba(bg, 1.0) });
        }
    match p {
        Progress::Stopped => {}
        Progress::Error => {
            let (base, light) = progress::error_colors(dark);
            let t = anim.pulse(now);
            let mixed: Vec<[f32; 4]> = base.iter().zip(&light).map(|(b, l)| [b[0] + (l[0] - b[0]) * t, b[1] + (l[1] - b[1]) * t, b[2] + (l[2] - b[2]) * t, b[3] + (l[3] - b[3]) * t]).collect();
            gradient_bar(frame, rect, &mixed, clip);
        }
        Progress::Indeterminate => {
            let colors = progress::scheme_colors(scheme, dark, true);
            for center in anim.indeterminate_offsets(rect.w, dark, now) {
                gradient_bar(frame, Rect { x: rect.x + center - rect.w / 2.0, ..rect }, &colors, clip);
            }
        }
        Progress::PausedIndeterminate => {
            gradient_bar(frame, rect, &progress::paused_colors(dark), clip);
        }
        Progress::Success(_) | Progress::ErrorAt(_) | Progress::Warning(_) => {
            let w = (anim.width(now) * rect.w).clamp(0.0, rect.w);
            gradient_bar(frame, Rect { w, ..rect }, &progress::determinate_colors(p, scheme, dark), clip);
        }
    }
}

/// A tab's icon picture (`app::tab_groups_ui::tab_icon_for`): a decoded picture (a bundled icon
/// already tinted, or a custom image; `key` names it for the texture cache), or the letter icon
/// (`GS imageForLetter:`), the letter knocked out of a circle of the color.
#[derive(Clone, Debug, PartialEq)]
pub enum TabImage {
    Picture { key: u64, pixels: std::sync::Arc<Vec<u8>>, size: (u32, u32) },
    Letter { letter: String, color: Rgb },
}

/// The letter icon's letter: bold at this size in points (`GS:442`).
pub const LETTER_PT: f32 = 12.0;
/// The letter icon's circle sits this far inside the 16-point box (`GS:455`).
const LETTER_INSET: f32 = 1.0;

/// A group run's name block: the padding at each side of the name (`kPSMSquaredGroupNamePad`,
/// `YS:1352`).
pub const GROUP_NAME_PAD: f32 = 10.0;
/// The colored area between the name and the first tab (`kPSMSquaredGroupBArea`).
pub const GROUP_B_AREA: f32 = 6.0;
/// A collapsed chip's room for its chevron (`kPSMSquaredCollapsedChevron`).
pub const GROUP_CHEVRON: f32 = 14.0;
/// A collapsed chip's room for its attention icon (`kPSMSquaredCollapsedAttention`).
pub const GROUP_COLLAPSED_ATTENTION: f32 = 20.0;
/// Minimal collapsed chip's room for its attention icon.
pub const MIN_GROUP_COLLAPSED_ATTENTION: f32 = 16.0;
/// The group name's size in points: bold at the system font size (`YS squaredGroupNameFont`,
/// `NSFont systemFontSize`).
pub const GROUP_NAME_PT: f32 = 13.0;
/// How far the run's outline sits outside the tabs (`kPSMSquaredGroupOutset`).
const GROUP_OUTSET: f32 = 1.0;
/// A collapsed group a dragged tab would join is framed this many points thick, this far
/// outside its block, in the accent color (`YS:1497-1504`, `controlAccentColor`).
const JOIN_FRAME: f32 = 2.0;
const JOIN_FRAME_OUTSET: f32 = 1.0;
/// Segoe Fluent Icons "ChevronDown": the collapsed chip's chevron, drawn at this size.
const GROUP_CHEVRON_GLYPH: char = '\u{E70D}';
const GROUP_CHEVRON_PT: f32 = 8.0;
/// Minimal style group chip constants (`PSMMinimalTabStyle.m`).
pub const MIN_GROUP_FONT_PT: f32 = 11.0;
pub const MINIMAL_CHEVRON_GLYPH: char = '\u{E76C}';
const MIN_GROUP_CHIP_MARGIN: f32 = 6.0;
const MIN_GROUP_CHIP_PAD: f32 = 9.0;
const MIN_GROUP_CHIP_HEIGHT: f32 = 22.0;
const MIN_GROUP_DOT_SIZE: f32 = 10.0;
const MIN_GROUP_BADGE_GAP: f32 = 6.0;
const MIN_GROUP_CHEVRON_GAP: f32 = 5.0;
const MIN_GROUP_CHEVRON_WIDTH: f32 = 5.0;
const MIN_GROUP_CHEVRON_TRAIL_PAD: f32 = 8.0;
const MIN_GROUP_STRIP_WIDTH: f32 = 2.0;
const MIN_GROUP_STRIP_GAP: f32 = 1.0;
const MIN_GROUP_CHIP_FILL: f32 = 0.22;
const MIN_GROUP_BADGE_FILL: f32 = 0.40;
const MIN_GROUP_LABEL_FRACTION: f32 = 0.45;
const MIN_GROUP_WASH_ALPHA: f32 = 0.06;
const MIN_GROUP_MIN_CONTRAST: f32 = 4.5;
const SQUARED_SUBGROUP_INSET: f32 = 3.0;

/// The collapsed chip's label (`YS collapsedLabelForName:count:`): "Name  N", or "N" when the
/// group has no name.
pub fn collapsed_label(name: &str, count: usize) -> String {
    if name.is_empty() {
        count.to_string()
    } else {
        format!("{name}  {count}")
    }
}

/// A chip's width for its label's width `name_w` (`YS tabGroupChipCellWidthForName:`,
/// `tabGroupCollapsedChipCellWidthForName:memberCount:`): the name, padded each side, then the
/// colored area, or collapsed the chevron's room.
pub fn chip_width(name_w: f32, collapsed: bool) -> f32 {
    name_w.ceil() + GROUP_NAME_PAD * 2.0 + if collapsed { GROUP_CHEVRON } else { GROUP_B_AREA }
}

/// Squared chip width reserving the trailing 3pt inset on collapsed sub-group chips.
pub fn squared_chip_width(name_w: f32, collapsed: bool, nested: bool) -> f32 {
    chip_width(name_w, collapsed) + if collapsed && nested { SQUARED_SUBGROUP_INSET } else { 0.0 }
}

fn minimal_badge_size(count: usize, measure: &dyn Fn(&str, f32, bool) -> f32) -> (f32, f32) {
    let pt = MIN_GROUP_FONT_PT - 1.0;
    let h = (pt * 1.3).ceil() + 2.0;
    let w = h.max(measure(&count.to_string(), pt, true).ceil() + 8.0);
    (w, h)
}

/// Minimal capsule chip width (`PSMMinimalTabStyle.m`).
pub fn minimal_chip_width(name: &str, collapsed: bool, count: usize, measure: &dyn Fn(&str, f32, bool) -> f32) -> f32 {
    minimal_chip_width_with_attention(name, collapsed, count, false, measure)
}

/// Minimal capsule chip width, reserving room for an attention icon when `has_attention`.
pub fn minimal_chip_width_with_attention(name: &str, collapsed: bool, count: usize, has_attention: bool, measure: &dyn Fn(&str, f32, bool) -> f32) -> f32 {
    if collapsed {
        let (bw, _) = minimal_badge_size(count, measure);
        let att_room = if has_attention { MIN_GROUP_COLLAPSED_ATTENTION + MIN_GROUP_BADGE_GAP } else { 0.0 };
        let trailing = att_room + bw + MIN_GROUP_CHEVRON_GAP + MIN_GROUP_CHEVRON_WIDTH + MIN_GROUP_CHEVRON_TRAIL_PAD;
        let capsule = if name.is_empty() {
            trailing + MIN_GROUP_CHEVRON_TRAIL_PAD
        } else {
            MIN_GROUP_CHIP_PAD + measure(name, MIN_GROUP_FONT_PT, true).ceil() + MIN_GROUP_BADGE_GAP + trailing
        };
        MIN_GROUP_CHIP_MARGIN * 2.0 + capsule
    } else if name.is_empty() {
        MIN_GROUP_CHIP_MARGIN * 2.0 + MIN_GROUP_DOT_SIZE
    } else {
        MIN_GROUP_CHIP_MARGIN * 2.0 + MIN_GROUP_CHIP_PAD * 2.0 + measure(name, MIN_GROUP_FONT_PT, true).ceil()
    }
}

/// White or black text on `c` (`NSColor psmContrastingTextColor`, `NSColor+PSM.m:49-58`):
/// Rec.601 luma below 0.55 takes white.
pub fn contrasting(c: Rgb) -> Rgb {
    let luma = (0.299 * c.r as f32 + 0.587 * c.g as f32 + 0.114 * c.b as f32) / 255.0;
    if luma < 0.55 { rgb(0xff, 0xff, 0xff) } else { rgb(0, 0, 0) }
}

/// The color under a tmux window that is smaller than its tab (`PTYTab.m:1189-1208`): black in
/// full screen when the Advanced key says so, else the background 10% of the way toward white
/// when it is dark and toward black when it is light (half rounds up).
pub fn filler_color(bg: Rgb, dark_bg: bool, black: bool) -> Rgb {
    if black {
        return rgb(0, 0, 0);
    }
    // 0.1 * mix + 0.9 * component, in tenths so half rounds up exactly.
    let toward = if dark_bg { 255u32 } else { 0 };
    let mixed = |c: u8| ((toward + 9 * c as u32 + 5) / 10) as u8;
    rgb(mixed(bg.r), mixed(bg.g), mixed(bg.b))
}

/// Whether a background is dark for the filler: its brightness (the largest component) is under one half.
pub fn filler_dark(bg: Rgb) -> bool {
    bg.r.max(bg.g).max(bg.b) < 128
}

/// A pinned tab's mark (Segoe Fluent Icons "Pin"; iTerm2's SF Symbol "pin.fill").
pub const PIN_GLYPH: char = '\u{E718}';
/// The hover text of the indicator under (`x`, `y`) among a frame's indicator rectangles
/// (`IH:392`); None off every indicator and on those with no text.
pub fn indicator_tip<T>(hits: &[(T, Rect, IndicatorKind)], x: f32, y: f32) -> Option<&'static str> {
    match hits.iter().find(|(_, r, _)| r.contains(x, y))?.2 {
        IndicatorKind::Pin => Some(PIN_HOVER),
        IndicatorKind::DebugLogging => Some(crate::dlog::INDICATOR_HOVER),
        IndicatorKind::SecureUser => Some(crate::secure_keyboard::USER_HOVER),
        IndicatorKind::SecureForced => Some(crate::secure_keyboard::FORCED_HOVER),
        _ => None,
    }
}

/// The pinned hotkey window indicator's hover text (`IH:392`).
pub const PIN_HOVER: &str = "This Hotkey Window is pinned.";
/// `PinnedTabWidth`'s default in points (`AS:321`); the drawn width comes from the key.
pub const PINNED_TAB_WIDTH: f32 = 64.0;
/// The pin's alpha in a key window and otherwise (`YS:922`).
const PIN_ALPHA: (f32, f32) = (0.6, 0.3);

/// A tab's indicator, in iTerm2's order after the status dot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabIcon {
    Dead,
    Bell,
    NewOutput,
    Idle,
}

/// Collapsed group chip's most-urgent member attention icon (`iTermTabGroupAttention`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipAttention {
    Status(Rgb),
    Icon(TabIcon),
}

/// Moon glyph shown instead of the status dot when a tab is snoozed (`SFSymbol.moonZzz`).
pub const SNOOZED_GLYPH: char = '\u{E708}';
/// Opacity of the snoozed moon glyph (`color.withAlphaComponent(0.6)` in `iTermSessionTabStatus.snoozedImage`).
pub const SNOOZED_ALPHA: f32 = 0.6;

/// The indicator a tab shows: none when a status dot shows, else the first of dead, bell,
/// new output, and idle.
pub fn tab_icon(dot: bool, dead: bool, bell: bool, new_output: bool, idle: bool) -> Option<TabIcon> {
    if dot {
        return None;
    }
    [(dead, TabIcon::Dead), (bell, TabIcon::Bell), (new_output, TabIcon::NewOutput), (idle, TabIcon::Idle)].into_iter().find(|(on, _)| *on).map(|(_, i)| i)
}

/// The top-right indicator for a running coprocess (Segoe Fluent Icons "Switch").
pub const COPROCESS_GLYPH: char = '\u{E8AB}';
/// Broadcast input: this session sends (and receives), or only receives.
pub const BROADCAST_GLYPH: char = '\u{EC05}';
/// Debug logging is on (`IH:389`; Segoe Fluent Icons "Bug").
pub const DEBUG_LOGGING_GLYPH: char = '\u{EBE8}';
/// Secure Keyboard Entry is on (iTerm2's SF Symbol "key"; Segoe Fluent Icons "Permissions").
pub const SECURE_KEYBOARD_GLYPH: char = '\u{E192}';
pub const RECEIVE_ONLY_GLYPH: char = '\u{E701}';

/// The top-right glyphs in iTerm2's order (right to left): broadcast or receive-only,
/// then the coprocess, then the pin of a pinned hotkey window.
pub fn indicator_glyphs(sends: bool, receives: bool, coprocess: bool, linked: bool, streaming: bool, pinned: bool, debug_logging: bool) -> Vec<char> {
    indicators(sends, receives, coprocess, linked, streaming, pinned, debug_logging).into_iter().map(|(g, _)| g).collect()
}

/// What a press on an indicator glyph does, and which indicator it is. The one list of
/// indicators (`IH:302-321`) is `session_indicators`; a terminal pane's top-right corner and a
/// browser pane's toolbar both read it (13x6 B6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndicatorKind {
    Maximized,
    Broadcast,
    Receive,
    Coprocess,
    Alert,
    CopyMode,
    DebugLogging,
    SecureUser,
    SecureForced,
    Pin,
    AiLinked,
    AiStreaming,
    ShowRemembered,
}

impl IndicatorKind {
    /// Whether a press on it in a terminal pane's corner is Termurion's (the AI glyphs open their
    /// menu; the pin, the bug and the Secure Keyboard Entry keys show hover text); the others are
    /// drawn only.
    pub fn terminal_press(self) -> bool {
        matches!(self, IndicatorKind::AiLinked | IndicatorKind::AiStreaming | IndicatorKind::Pin | IndicatorKind::DebugLogging | IndicatorKind::SecureUser | IndicatorKind::SecureForced)
    }

    /// iTerm2's identifier, the browser toolbar button's tooltip (`IH:19-40`, `BIV:102`; the
    /// lower-case "t" of the two broadcast ones is iTerm2's own).
    pub fn identifier(self) -> &'static str {
        match self {
            IndicatorKind::Maximized => "kiTermIndicatorMaximized",
            IndicatorKind::Broadcast => "kItermIndicatorBroadcastInput",
            IndicatorKind::Receive => "kItermIndicatorBroadcastInputReceiver",
            IndicatorKind::Coprocess => "kiTermIndicatorCoprocess",
            IndicatorKind::Alert => "kiTermIndicatorAlert",
            IndicatorKind::CopyMode => "kiTermIndicatorCopyMode",
            IndicatorKind::DebugLogging => "kiTermIndicatorDebugLogging",
            IndicatorKind::SecureUser => "kiTermIndicatorSecureKeyboardEntry_User",
            IndicatorKind::SecureForced => "kiTermIndicatorSecureKeyboardEntry_Forced",
            IndicatorKind::Pin => "kiTermIndicatorPinned",
            IndicatorKind::AiLinked => "kiTermIndicatorAIChatLinked",
            IndicatorKind::AiStreaming => "kiTermIndicatorAIChatStreaming",
            IndicatorKind::ShowRemembered => "kiTermIndicatorShowRememberedAlerts",
        }
    }

    /// The help markdown (`IH:377-402`, "iTerm2" is "Termurion"). The AI links are not followed.
    pub fn help_markdown(self) -> &'static str {
        match self {
            IndicatorKind::Maximized => "This is a maximized split pane.",
            IndicatorKind::Broadcast => "Keyboard input gets broadcast to other sessions.",
            IndicatorKind::Receive => "Keyboard input from another session gets broadcast to this one, but this session is not an input source for broadcasting (anything you type here stays here).",
            IndicatorKind::Coprocess => "A coprocess is running.",
            IndicatorKind::Alert => "Will alert on next mark.",
            IndicatorKind::CopyMode => "In copy mode. See [documentation](https://github.com/datbird/termurion/blob/main/docs/help/copy-mode.md) for details.",
            IndicatorKind::DebugLogging => "Debug logging is enabled.",
            IndicatorKind::SecureUser => crate::secure_keyboard::USER_HELP,
            IndicatorKind::SecureForced => crate::secure_keyboard::FORCED_HELP,
            IndicatorKind::Pin => "This Hotkey Window is pinned. [Unpin](iterm2:unpin-hotkey-window)",
            IndicatorKind::AiLinked => "AI Chats can view or control this session.\n * [Unlink from AI Chat](iterm2:unlink-session-chat)\n * [Reveal AI Chat](iterm2:reveal-chat-for-session)",
            IndicatorKind::AiStreaming => "Commands run in this session are automatically sent to an AI chat, along with their output. [Stop sending](iterm2:disable-streaming-session-chat)",
            IndicatorKind::ShowRemembered => "Showing alerts with remembered selections. Disable in Termurion > Suppressed Alerts.",
        }
    }
}

/// A help markdown as plain text: a `[label](url)` link becomes its label.
pub fn plain_markdown(markdown: &str) -> String {
    let mut out = String::new();
    let mut rest = markdown;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        match (after.find("]("), after.find(']')) {
            (Some(mid), Some(close)) if mid == close => {
                let Some(end) = after[mid + 2..].find(')') else { break };
                out.push_str(&rest[..open]);
                out.push_str(&after[..mid]);
                rest = &after[mid + 2 + end + 1..];
            }
            _ => {
                out.push_str(&rest[..=open]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Maximized (Segoe Fluent Icons "FullScreen"), the eye of an alert on the next mark ("View"),
/// copy mode ("Copy") and the bell badge of remembered alerts ("Ringer").
pub const MAXIMIZED_GLYPH: char = '\u{E740}';
pub const ALERT_NEXT_GLYPH: char = '\u{E890}';
pub const COPY_MODE_GLYPH: char = '\u{E8C8}';
pub const SHOW_REMEMBERED_GLYPH: char = '\u{EA8F}';

/// Everything a pane's indicators depend on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndicatorFacts {
    pub maximized: bool,
    pub sends: bool,
    pub receives: bool,
    pub coprocess: bool,
    pub alert_next: bool,
    pub copy_mode: bool,
    pub debug_logging: bool,
    /// Secure Keyboard Entry is on by the person's choice, or because a prompt or another app asked.
    pub secure_user: bool,
    pub secure_forced: bool,
    pub pinned: bool,
    pub ai_linked: bool,
    pub ai_streaming: bool,
    pub show_remembered: bool,
}

/// The one indicator list, in iTerm2's order (`IH:302-321`): BroadcastInput when `sends`,
/// the receiver when `receives && !sends`; nothing when `disabled` (`IH:344-346`).
pub fn session_indicators(f: &IndicatorFacts, disabled: bool) -> Vec<(char, IndicatorKind)> {
    if disabled {
        return Vec::new();
    }
    let rows = [
        (f.maximized, MAXIMIZED_GLYPH, IndicatorKind::Maximized),
        (f.sends, BROADCAST_GLYPH, IndicatorKind::Broadcast),
        (f.receives && !f.sends, RECEIVE_ONLY_GLYPH, IndicatorKind::Receive),
        (f.coprocess, COPROCESS_GLYPH, IndicatorKind::Coprocess),
        (f.alert_next, ALERT_NEXT_GLYPH, IndicatorKind::Alert),
        (f.copy_mode, COPY_MODE_GLYPH, IndicatorKind::CopyMode),
        (f.debug_logging, DEBUG_LOGGING_GLYPH, IndicatorKind::DebugLogging),
        (f.secure_forced, SECURE_KEYBOARD_GLYPH, IndicatorKind::SecureForced),
        (f.secure_user, SECURE_KEYBOARD_GLYPH, IndicatorKind::SecureUser),
        (f.pinned, PIN_GLYPH, IndicatorKind::Pin),
        (f.ai_linked, AI_LINKED_GLYPH, IndicatorKind::AiLinked),
        (f.ai_streaming, AI_STREAMING_GLYPH, IndicatorKind::AiStreaming),
        (f.show_remembered, SHOW_REMEMBERED_GLYPH, IndicatorKind::ShowRemembered),
    ];
    rows.into_iter().filter(|r| r.0).map(|r| (r.1, r.2)).collect()
}

/// The terminal corner's glyphs with their kinds (the facts a terminal pane feeds so far).
pub fn indicators(sends: bool, receives: bool, coprocess: bool, linked: bool, streaming: bool, pinned: bool, debug_logging: bool) -> Vec<(char, IndicatorKind)> {
    indicators_secure(sends, receives, coprocess, linked, streaming, pinned, debug_logging, (false, false))
}

/// `indicators` with the Secure Keyboard Entry key: (the person's choice, forced by something else).
pub fn indicators_secure(sends: bool, receives: bool, coprocess: bool, linked: bool, streaming: bool, pinned: bool, debug_logging: bool, secure: (bool, bool)) -> Vec<(char, IndicatorKind)> {
    session_indicators(&IndicatorFacts { sends, receives, coprocess, ai_linked: linked, ai_streaming: streaming, pinned, debug_logging, secure_user: secure.0, secure_forced: secure.1, ..Default::default() }, false)
}

/// The AI chat indicators: a session linked to a chat, and one whose finished commands stream to
/// a chat (`IH:96-117`; iTerm2 gives the streaming one the receive-only symbol).
pub const AI_LINKED_GLYPH: char = '\u{E8BD}';
pub const AI_STREAMING_GLYPH: char = RECEIVE_ONLY_GLYPH;

/// iTerm2's broadcast stripes as a tile to repeat: red at alpha 64 in "/" bands at 45
/// degrees, 40 px on and 40 px off along each row (80 px tile), scaled by `scale`.
pub fn stripe_tile(scale: f32) -> (u32, Vec<u8>) {
    let n = (80.0 * scale.max(0.5)).round() as u32;
    let half = n / 2;
    let mut px = vec![0u8; (n * n * 4) as usize];
    for y in 0..n {
        for x in 0..n {
            if (x + y) % n < half {
                let i = ((y * n + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&[255, 0, 0, 64]);
            }
        }
    }
    (n, px)
}

/// A pane's top-right indicators, right to left from the corner.
/// Answers each glyph's rectangle, for the ones a press acts on.
pub fn top_right_indicators(frame: &mut Frame, pane: Rect, glyphs: &[char], color: Rgb, cell: (f32, f32)) -> Vec<Rect> {
    let step = cell.0 * 2.5;
    let mut hits = Vec::new();
    for (i, g) in glyphs.iter().enumerate() {
        let x = pane.x + pane.w - (i as f32 + 1.0) * step;
        let span = Span { text: g.to_string(), color, bold: false, italic: false, alt_font: false, icon: true, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        frame.rows.push(TextRow { x, y: pane.y + 4.0, spans: vec![span].into(), clip: pane, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        hits.push(Rect { x, y: pane.y + 4.0, w: cell.0 * 2.0, h: cell.1 });
    }
    hits
}

/// Segoe Fluent Icons glyphs for the indicators.
pub fn tab_icon_glyph(i: TabIcon) -> char {
    match i {
        TabIcon::Dead => '\u{E711}',
        TabIcon::Bell => '\u{EA8F}',
        TabIcon::NewOutput => '\u{E91F}',
        TabIcon::Idle => '\u{E708}',
    }
}

/// Segoe Fluent Icons "ChromeClose": a tab's close button.
pub const TAB_CLOSE_GLYPH: char = '\u{E8BB}';
/// How far a held close button's shade goes from the tab's color toward its text color.
const TAB_CLOSE_PRESSED: f32 = 0.3;
/// Segoe Fluent Icons "Add": the new tab button.
pub const TAB_ADD_GLYPH: char = '\u{E710}';
/// Segoe Fluent Icons "ChevronRight", drawn twice for the overflow button (iTerm2's
/// `overflowImage` is a right-pointing double chevron; the icon font has no double one).
pub const TAB_OVERFLOW_GLYPH: char = '\u{E76C}';
/// How far apart the overflow button's two chevrons are, in ems.
const TAB_OVERFLOW_GAP: f32 = 0.25;
/// Icon glyphs in a tab are drawn at this size in points (in the 16-point icon box).
const TAB_GLYPH_PT: f32 = 12.0;
/// The status dot's size in points.
const TAB_DOT_PT: f32 = 8.0;

/// Draws a laid-out tab bar (`tab_layout::build`) in `area`, `scale` pixels a point.
/// `font_scale` is a text row's scale for one point of type (the window scale over the terminal
/// font's pixel size) and `line` the terminal font's line height in pixels, so a label of `p`
/// points is a row of scale `p * font_scale`, `line * p * font_scale` pixels high.
/// `key` is the window being the key window of the active app (`windowIsMainAndAppIsActive`):
/// otherwise close buttons draw at half alpha. The tabs are cut to the room left of the "+"
/// pinned on a bar that scrolls (`tab_layout::tab_area_width`). `overflow_down`: the overflow
/// button's menu is open, so it draws pressed. The group runs are drawn over the tabs.
#[allow(clippy::too_many_arguments)]
pub fn tab_bar(frame: &mut Frame, tabs: &[TabLook], active: usize, bar: &crate::tab_layout::Bar, area: Rect, scale: f32, font_scale: f32, line: f32, key: bool, overflow_down: bool, pal: &crate::tab_theme::TabPalette) {
    draw_bar(frame, tabs, active, bar, area, scale, font_scale, line, key, overflow_down, pal);
}

/// Draws a side tab bar (milestone 13d) laid out by `tab_layout::build_vertical` in `area`, as
/// `tab_bar` draws a horizontal one (the same arguments): one row per shown tab and per group
/// chip, each drawn as a tab is, with the overflow button in the bottom row. Answers each tab's
/// row in pixels in `tabs` order (a zero-size rect for a tab with no row or a row wholly
/// outside `area`) and each chip shown with its group id.
#[allow(clippy::too_many_arguments)]
fn vertical_tabs_area(bar: &crate::tab_layout::Bar, area: Rect, scale: f32) -> Rect {
    if bar.vertical {
        let top_px = (bar.top_band * scale).clamp(0.0, area.h);
        Rect { x: area.x, y: area.y + top_px, w: area.w, h: (area.h - top_px).max(0.0) }
    } else {
        Rect { w: (crate::tab_layout::tab_area_width(bar, area.w / scale) * scale).min(area.w), ..area }
    }
}

pub fn tab_bar_vertical(frame: &mut Frame, tabs: &[TabLook], active: usize, bar: &crate::tab_layout::Bar, area: Rect, scale: f32, font_scale: f32, line: f32, key: bool, overflow_down: bool, pal: &crate::tab_theme::TabPalette) -> (Vec<Rect>, Vec<(Rect, String)>) {
    draw_bar(frame, tabs, active, bar, area, scale, font_scale, line, key, overflow_down, pal);
    let px = |r: Rect| Rect { x: area.x + r.x * scale, y: area.y + r.y * scale, w: r.w * scale, h: r.h * scale };
    let tabs_area = vertical_tabs_area(bar, area, scale);
    let mut rects = vec![Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 }; tabs.len()];
    for (i, _, r) in &bar.cells {
        let row = px(*r);
        if let (Some(slot), Some(_)) = (rects.get_mut(*i), cut(row, tabs_area)) {
            *slot = row;
        }
    }
    let chips = bar.chips.iter().filter_map(|(id, r)| cut(px(*r), tabs_area).map(|_| (px(*r), id.clone()))).collect();
    (rects, chips)
}

#[allow(clippy::too_many_arguments)]
fn draw_bar(frame: &mut Frame, tabs: &[TabLook], active: usize, bar: &crate::tab_layout::Bar, area: Rect, scale: f32, font_scale: f32, line: f32, key: bool, overflow_down: bool, pal: &crate::tab_theme::TabPalette) {
    // It changes what the frame holds: deferred rows go in first.
    frame.settle();
    use crate::tab_layout::{self, SUBTITLE_OFFSET, TITLE_OFFSET_WITH_SUBTITLE};
    use crate::tab_theme::over;
    frame.quads.push(Quad { rect: area, color: rgba(pal.bar, 1.0) });
    let px = |r: Rect| Rect { x: area.x + r.x * scale, y: area.y + r.y * scale, w: r.w * scale, h: r.h * scale };
    let tabs_area = vertical_tabs_area(bar, area, scale);
    // The bar's room beyond the last tab, collapsed chip, or section heading, in the margin fill
    // (iTerm2 968515251).
    let start_far = if bar.vertical { tabs_area.y } else { area.x };
    let cell_far = bar.cells.iter().map(|(_, _, r)| if bar.vertical { area.y + (r.y + r.h) * scale } else { area.x + (r.x + r.w) * scale });
    let chip_far = bar.chips.iter().map(|(_, r)| if bar.vertical { area.y + (r.y + r.h) * scale } else { area.x + (r.x + r.w) * scale });
    let heading_far = bar.section_headings.iter().map(|h| if bar.vertical { area.y + (h.rect.y + h.rect.h) * scale } else { area.x + (h.rect.x + h.rect.w) * scale });
    let far = cell_far.chain(chip_far).chain(heading_far).fold(start_far, f32::max);
    let margin = if bar.vertical { Rect { y: far, h: (area.y + area.h - far).max(0.0), ..area } } else { Rect { x: far, w: (area.x + area.w - far).max(0.0), ..area } };
    // Minimal's end inset with the selected tab in the overflow menu is the bar's color, the
    // selected tab's (`drawEndInset`, `MIN:437-451`); a side bar's is always the unselected one.
    let inset = if pal.minimal.is_some() && !bar.vertical && bar.hidden.contains(&active) { pal.selected } else { pal.margin };
    if margin.w > 0.0 && margin.h > 0.0 {
        fill_quad(frame, margin, inset);
    }
    let first_quad = frame.quads.len();
    let title_scale = bar.font * font_scale;
    let sub_scale = tab_layout::subtitle_size(bar.font) * font_scale;
    let (title_h, sub_h) = (line * title_scale, line * sub_scale);
    let turn = spinner_turn();
    let any_colored = tabs.iter().any(|t| t.color.is_some());
    // The selected tab's cell, effective fill and brightness (`tabColorBrightness`, `YOS:776-797`),
    // for what is drawn over the lines.
    let mut selected_deco: Option<(usize, Rect, Rgb, f32)> = None;
    let span = |text: String, color: Rgb, bold: bool, italic: bool, icon: bool| Span { text, color, bold, italic, alt_font: false, icon, prose: !icon, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    for (k, (i, c, r)) in bar.cells.iter().enumerate() {
        let Some(tab) = tabs.get(*i) else { continue };
        let cell = px(*r);
        // The parts inside a tab are placed from its top.
        let at = |q: Rect| px(Rect { y: q.y + r.y, ..q });
        let clip = clip_rect(cell, tabs_area);
        // Scrolled out of view.
        if clip.w <= 0.0 || clip.h <= 0.0 {
            continue;
        }
        let selected = *i == active;
        let (tab_fill, mut text_fill) = if selected { (pal.selected, pal.text_selected) } else { (pal.unselected, pal.text_unselected) };
        let mut back = over(pal.bar, tab_fill);
        // With any colored tab, a colored tab is filled with its color (`YOS:611-636`; Minimal:
        // the color itself at an alpha, `MIN:937-946`) and every tab's text follows the
        // brightness of its effective fill (`YOS:466-509`).
        let colored = tab.color.map(|col| match &pal.minimal {
            Some(m) => crate::tab_theme::minimal_colored_fill(col, selected, key, m.deselected_colored_alpha),
            None => crate::tab_theme::Fill { color: crate::tab_theme::colored_fill(col, selected, key), alpha: 1.0 },
        });
        if let Some(fill) = colored {
            back = over(back, fill);
        }
        if any_colored {
            text_fill = match colored {
                Some(_) => crate::tab_theme::colored_text(back, selected, pal.colored_text_prominence),
                None => crate::tab_theme::text_for_brightness(crate::tab_theme::fill_brightness(tab_fill, pal.dark_controls), selected, pal.colored_text_prominence),
            };
        }
        if selected {
            let brightness = if colored.is_some() { crate::tab_theme::hsp(back) } else { crate::tab_theme::fill_brightness(tab_fill, pal.dark_controls) };
            selected_deco = Some((k, cell, back, brightness));
        }
        // A dragged tab covers the tabs it passes, so it is opaque; so is an opaque color.
        if tab.dragged || colored.is_some_and(|f| f.alpha >= 1.0) {
            frame.quads.push(Quad { rect: cell, color: rgba(back, 1.0) });
        } else {
            fill_quad(frame, cell, tab_fill);
            if let Some(fill) = colored {
                fill_quad(frame, cell, fill);
            }
        }
        // OSC 9;4: the tab's bar, 2 points at the top of the cell (`PSMYosemiteTabStyle.m:266-272`).
        if let Some(look) = &tab.progress {
            progress_bar(frame, Rect { h: TAB_PROGRESS_PT * scale, ..cell }, look, None, clip, std::time::Instant::now());
        }
        let color = over(back, text_fill);
        // A glyph from the icon font centered in `box_`.
        let glyph = |frame: &mut Frame, ch: char, box_: Rect, color: Rgb| {
            let s = TAB_GLYPH_PT * font_scale;
            let em = TAB_GLYPH_PT * scale;
            let x = box_.x + ((box_.w - em) / 2.0).floor();
            let y = box_.y + ((box_.h - line * s) / 2.0).floor();
            frame.rows.push(TextRow { x, y, spans: vec![span(ch.to_string(), color, false, false, true)].into(), clip, scale: s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        };
        // `YS drawInteriorWithTabCell:`: the close button at its alpha, halved in a window that
        // is not key.
        if let Some(close) = c.close.filter(|_| c.close_alpha > 0.0) {
            let alpha = if key { c.close_alpha } else { c.close_alpha / 2.0 };
            let close = at(close);
            // Held down: iTerm2's darker "down" image, here a shade behind the glyph.
            if tab.close_pressed {
                frame.quads.push(Quad { rect: close, color: rgba(blend(back, color, TAB_CLOSE_PRESSED * alpha), 1.0) });
            }
            glyph(frame, TAB_CLOSE_GLYPH, close, blend(back, color, alpha));
        }
        // The pin at the cell's left margin, not under an icon on a horizontal bar (`YS:915-930`);
        // in a vertical bar, a pinned tab keeps its pin before any graphic (`01aad9fa5`).
        if tab.pinned && (bar.vertical || tab.icon_image.is_none()) {
            let alpha = if key { PIN_ALPHA.0 } else { PIN_ALPHA.1 };
            let em = TAB_GLYPH_PT * scale;
            let pin_rect = if let Some(rich) = bar.rich_cells.get(k).filter(|l| !l.is_empty()) {
                let mid = c
                    .graphic
                    .map(|g| cell.y + (g.y + g.h / 2.0) * scale)
                    .or_else(|| c.icon.map(|ic| cell.y + (ic.y + ic.h / 2.0) * scale))
                    .unwrap_or_else(|| {
                        let lf = if bar.line_factor > 0.0 { bar.line_factor } else { crate::tab_content::DEFAULT_LINE_FACTOR };
                        let h = crate::tab_content::single_line_height(rich[0].scale, bar.font, lf);
                        cell.y + (crate::tab_content::VERTICAL_PADDING + h / 2.0) * scale
                    });
                Rect { x: cell.x + tab_layout::CELL_MARGIN * scale, y: mid - em / 2.0, w: em, h: em }
            } else {
                Rect { x: cell.x + tab_layout::CELL_MARGIN * scale, w: em, ..cell }
            };
            glyph(frame, PIN_GLYPH, pin_rect, blend(back, color, alpha));
        }
        // The status dot is the tab's icon (`tabStatusDotImage`), or the dimmed moon when snoozed,
        // else the indicator glyph.
        if let Some(ir) = c.icon.map(at) {
            if let Some(dot) = tab.dot {
                if tab.snoozed {
                    glyph(frame, SNOOZED_GLYPH, ir, blend(back, dot, SNOOZED_ALPHA));
                } else {
                    let d = (TAB_DOT_PT * scale).round();
                    let rect = Rect { x: ir.x + ((ir.w - d) / 2.0).floor(), y: ir.y + ((ir.h - d) / 2.0).floor(), w: d, h: d };
                    frame.quads.push(Quad { rect, color: rgba(dot, 1.0) });
                }
            } else if let Some(icon) = tab.icon {
                glyph(frame, tab_icon_glyph(icon), ir, color);
            }
        }
        // The icon, over the close button's place and fading as the close button shows
        // (`YS:932-941`: alpha 1 less the close button's).
        if let (Some(g), Some(image)) = (c.graphic.map(at), tab.icon_image.as_ref()) {
            let close = if key { c.close_alpha } else { c.close_alpha / 2.0 };
            let letter_w = bar.texts.get(k).map_or(0.0, |t| t.letter_width);
            tab_graphic(frame, image, g, 1.0 - close, back, clip, scale, font_scale, line, letter_w);
        }
        if let Some(ind) = c.indicator.filter(|_| tab.processing || tab.paused_indicator) {
            if tab.paused_indicator {
                paused_indicator(frame, at(ind), pal.dark_controls, scale);
            } else {
                spinner(frame, at(ind), turn, color, scale);
            }
        }
        let Some(text) = bar.texts.get(k) else { continue };
        // `YS:1000`: a compact horizontal pinned tab with an icon shows no title; vertical keeps it (`01aad9fa5`).
        if !bar.vertical && tab.pinned && tab.icon_image.is_some() {
            continue;
        }
        // The number, centered in its box (`YS drawInteriorWithTabCell:...`).
        if let Some(cr) = c.counter.map(at).filter(|_| !text.counter.is_empty()) {
            let x = cr.x + ((cr.w - text.counter_width * scale) / 2.0).floor();
            let y = cr.y + ((cr.h - title_h) / 2.0).floor();
            frame.rows.push(TextRow { x, y, spans: vec![span(text.counter.clone(), color, false, false, false)].into(), clip, scale: title_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
        if let Some(rich) = bar.rich_cells.get(k).filter(|lines| !lines.is_empty()) {
            let dark_for_line = if colored.is_some() {
                crate::tab_theme::hsp(back) < 128.0
            } else {
                pal.dark_controls
            };
            draw_placed_rich_lines(
                frame,
                rich,
                bar.font,
                area,
                cell.y,
                clip,
                scale,
                font_scale,
                line,
                color,
                blend(back, color, 0.7),
                dark_for_line,
                true,
            );
            continue;
        }
        let subtitle = bar.subtitles.get(k).filter(|s| !s.is_empty());
        let offset = if subtitle.is_some() { TITLE_OFFSET_WITH_SUBTITLE * scale } else { 0.0 };
        // The title: centered in its label, left-aligned when truncated.
        let label = at(c.label);
        let width = text.title_width() * scale;
        let x = if c.truncate { label.x } else { label.x + (label.w - width) / 2.0 };
        let y = cell.y + ((cell.h - title_h) / 2.0).floor() + offset;
        let mut run_x = x;
        let font_px = bar.font * scale;
        // A highlighted search span renders black text over sRGB (1, 0.9, 0.2); `<font color>`
        // runs otherwise draw in their own color.
        let run_color = |r: &crate::tab_layout::Run| {
            if r.highlight {
                crate::tab_bar_order::SEARCH_HIGHLIGHT_FG
            } else {
                r.color.map_or(color, |[r, g, b]| crate::palette::rgb(r, g, b))
            }
        };
        for (run, w) in &text.runs {
            if run.highlight
                && let Some(hr) = cut(Rect { x: run_x, y, w: w * scale, h: title_h }, clip)
            {
                frame.quads.push(Quad { rect: hr, color: crate::tab_bar_order::SEARCH_HIGHLIGHT_BG_SRGB });
            }
            if run.underline {
                // Tab titles have no font underline metrics, so place the stroke just below the
                // centered title baseline (`0.8 * font_px`).
                let under = (y + (title_h + font_px * 0.8) / 2.0).round();
                frame.quads.push(Quad { rect: Rect { x: run_x, y: under, w: w * scale, h: 1.0 }, color: rgba(run_color(run), 1.0) });
            }
            run_x += w * scale;
        }
        let spans: Vec<Span> = text.runs.iter().map(|(r, _)| span(r.text.clone(), run_color(r), r.bold, r.italic, false)).collect();
        if !spans.is_empty() {
            frame.rows.push(TextRow { x, y, spans: spans.into(), clip, scale: title_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
        if let Some(sub) = subtitle {
            let sl = at(text.subtitle_label);
            let sw = text.subtitle_width * scale;
            let x = if text.subtitle_truncate { sl.x } else { sl.x + (sl.w - sw) / 2.0 };
            let y = cell.y + ((cell.h - sub_h) / 2.0).floor() + offset + title_h + SUBTITLE_OFFSET * scale;
            let sub_color = tab.subtitle_color.unwrap_or(color);
            if !text.subtitle_runs.is_empty() {
                let mut sx = x;
                for (_, w, hi) in &text.subtitle_runs {
                    if *hi
                        && let Some(hr) = cut(Rect { x: sx, y, w: w * scale, h: sub_h }, clip)
                    {
                        frame.quads.push(Quad { rect: hr, color: crate::tab_bar_order::SEARCH_HIGHLIGHT_BG_SRGB });
                    }
                    sx += w * scale;
                }
                let spans: Vec<Span> = text
                    .subtitle_runs
                    .iter()
                    .map(|(part, _, hi)| {
                        let col = if *hi { crate::tab_bar_order::SEARCH_HIGHLIGHT_FG } else { sub_color };
                        span(part.clone(), col, false, false, false)
                    })
                    .collect();
                frame.rows.push(TextRow { x, y, spans: spans.into(), clip, scale: sub_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            } else {
                frame.rows.push(TextRow { x, y, spans: vec![span(sub.clone(), sub_color, false, false, false)].into(), clip, scale: sub_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            }
        }
    }
    // Minimal: the bar's room before the first item is drawn as an unselected tab, or as the
    // selected one when the first tab is selected and the setting says so (`drawStartInset`,
    // `MIN:439-453`). Also fill section heading rows and the 12pt indent strip beside indented
    // tabs with the unselected tab fill (`PSMMinimalTabStyle.drawSectionBackgroundInRect`).
    if let Some(m) = &pal.minimal {
        let first_cell = bar.cells.iter().min_by(|a, b| (a.2.x + a.2.y).total_cmp(&(b.2.x + b.2.y)));
        let first_heading_y = if bar.vertical { bar.section_headings.iter().map(|h| px(h.rect).y).reduce(f32::min) } else { None };
        let start_y = tabs_area.y;
        match (first_cell, first_heading_y) {
            (Some((i, _, r)), hy) => {
                let cell_pos = px(*r);
                let heading_first = hy.is_some_and(|y| y < cell_pos.y);
                let gap = if bar.vertical {
                    let first_y = hy.map_or(cell_pos.y, |y| y.min(cell_pos.y));
                    Rect { x: tabs_area.x, y: start_y, w: tabs_area.w, h: (first_y - start_y).max(0.0) }
                } else {
                    Rect { w: (cell_pos.x - area.x).max(0.0), ..area }
                };
                if gap.w > 0.0 && gap.h > 0.0 {
                    let color = match selected_deco {
                        Some((_, _, back, _)) if !heading_first && *i == active && m.left_inset_is_first_tab => back,
                        _ => pal.margin.color,
                    };
                    frame.quads.push(Quad { rect: gap, color: rgba(color, 1.0) });
                }
            }
            (None, Some(y)) if bar.vertical => {
                let gap = Rect { x: tabs_area.x, y: start_y, w: tabs_area.w, h: (y - start_y).max(0.0) };
                if gap.w > 0.0 && gap.h > 0.0 {
                    frame.quads.push(Quad { rect: gap, color: rgba(pal.margin.color, 1.0) });
                }
            }
            _ => {}
        }
        if bar.vertical && !bar.section_headings.is_empty() {
            for h in &bar.section_headings {
                let hr = px(h.rect);
                fill_quad(frame, hr, pal.unselected);
            }
            for (i, _, r) in &bar.cells {
                if r.x > 0.0 {
                    let cell = px(*r);
                    let overlap = if tabs.get(*i).is_some_and(|t| t.color.is_some()) { 0.0 } else { 1.0 };
                    let strip = Rect { x: area.x, y: cell.y, w: (cell.x - area.x + overlap).max(0.0), h: cell.h };
                    fill_quad(frame, strip, pal.unselected);
                }
            }
        }
    }
    group_runs(frame, active, bar, area, tabs_area, scale, font_scale, line, pal);
    if bar.vertical && !bar.section_headings.is_empty() {
        draw_section_headings(frame, tabs, active, bar, area, tabs_area, scale, font_scale, line, pal);
    }
    // Tint multi-selected tabs with 0.25 of the accent color, including the active tab when selected
    // (`drawMultiSelectionHighlights`, iTerm2 `762b87a65`).
    if bar.cells.iter().filter(|(i, _, _)| tabs.get(*i).is_some_and(|t| t.multi_selected)).count() >= 2 {
        let (ar, ag, ab) = crate::platform::window_style::accent_color().unwrap_or((0x00, 0x67, 0xC0));
        let tint = rgba(rgb(ar, ag, ab), 0.25);
        for (i, _, r) in &bar.cells {
            if tabs.get(*i).is_some_and(|t| t.multi_selected) {
                frame.quads.push(Quad { rect: px(*r), color: tint });
            }
        }
    }
    // The tabs' quads (backgrounds, colors, dots, spinners, underlines, group runs, multi-select
    // tints) are cut like their text.
    let mut k = first_quad;
    while k < frame.quads.len() {
        match cut(frame.quads[k].rect, tabs_area) {
            Some(r) => {
                frame.quads[k].rect = r;
                k += 1;
            }
            None => {
                frame.quads.remove(k);
            }
        }
    }
    // The lines (`YOS:715-757`, `YOS:1313-1316`), clipped to the tabs' area grown by the pixel
    // the last tab's right line sits beyond its cell.
    {
        let grown = Rect { w: tabs_area.w + 1.0, h: tabs_area.h + 1.0, ..tabs_area };
        let line_quad = |frame: &mut Frame, r: Rect, f: crate::tab_theme::Fill| {
            if let Some(r) = cut(r, grown) {
                fill_quad(frame, r, f);
            }
        };
        let last = bar.cells.len().saturating_sub(1);
        let mut top_done = [false; 2];
        // The selected tab's lines first, then the unselected tabs' over them (`YOS:1290-1300`).
        let passes = [true, false].into_iter().flat_map(|pass| bar.cells.iter().enumerate().filter(move |(_, (i, _, _))| (*i == active) == pass));
        for (k, (i, _, r)) in passes {
            let cell = px(*r);
            let selected = *i == active;
            if bar.vertical {
                // A row's foot, across the row less the style's insets.
                let (l, rt) = pal.line_inset;
                line_quad(frame, Rect { x: cell.x + l * scale, y: cell.y + cell.h - 1.0, w: cell.w - (l + rt) * scale + 1.0, h: 1.0 }, pal.between);
            } else {
                // A left line before the first tab when it starts past the edge, the right line
                // inside every tab but the last and just past the last, from below the top pixel.
                if k == 0 && cell.x - area.x > 1.0 {
                    line_quad(frame, Rect { y: cell.y + 1.0, w: 1.0, h: cell.h - 1.0, ..cell }, pal.between);
                }
                let x = if k == last { cell.x + cell.w } else { cell.x + cell.w - 1.0 };
                line_quad(frame, Rect { x, y: cell.y + 1.0, w: 1.0, h: cell.h - 1.0 }, pal.between);
            }
            // The top line: a top bar (attached to the title bar) leaves it off the selected tab;
            // the other positions draw it on every tab (a side bar once per kind).
            let top = bar.position == crate::tab_position::TabPosition::Top;
            // (`shouldDrawTopLineSelected:attached:position:`, `YOS:1628-1646`): an unattached top
            // bar draws none.
            if (pal.attached || !top) && !(top && selected) && !(bar.vertical && std::mem::replace(&mut top_done[usize::from(selected)], true)) {
                line_quad(frame, Rect { y: area.y, h: 1.0, ..cell }, if selected { pal.top_selected } else { pal.top });
            }
        }
        // Past the "+" button the top line runs to the bar's end.
        if let (Some(add), crate::tab_position::TabPosition::Top, true) = (bar.add, bar.position, pal.attached) {
            let x = px(add).x;
            line_quad(frame, Rect { x, y: area.y, w: area.x + area.w - x, h: 1.0 }, pal.top);
        }
    }
    // The line between the bar and the content, along the content's side of the bar.
    {
        use crate::tab_position::TabPosition;
        let edge = match bar.position {
            TabPosition::Top => Rect { y: area.y + area.h - 1.0, h: 1.0, ..area },
            TabPosition::Bottom => Rect { h: 1.0, ..area },
            TabPosition::Left => Rect { x: area.x + area.w - 1.0, w: 1.0, ..area },
            TabPosition::Right => Rect { w: 1.0, ..area },
        };
        let solid = crate::tab_theme::Fill { color: rgb(0, 0, 0), alpha: 1.0 };
        // Attached or not, Dark's gradient (`DRK:113-125`) covers its 0.3 divider on the same row, so
        // the line stays solid.
        fill_quad(frame, edge, if pal.dark_edge_gradient { solid } else { pal.edge });
    }
    // What is drawn over the selected tab and the lines (`drawPostHocDecorationsOnSelectedCell:`),
    // only in a window with a colored tab: Minimal's underline (`MIN:278-325`) or the Regular
    // styles' outline (`YOS:805-839`).
    if let (true, Some((k, cell, _, brightness))) = (any_colored, selected_deco) {
        if let Some(m) = &pal.minimal {
            // Two 2-point strokes along the cell's bottom, from the bar's start when the first tab
            // takes the left inset. The tab's darkness is `brightness < 0` in iTerm2 (never true),
            // so the outer stroke is white over a dark bar.
            let from = if k == 0 && m.left_inset_is_first_tab && !bar.vertical { area.x } else { cell.x };
            let u = crate::tab_theme::minimal_underline(brightness < 0.0, pal.dark_controls, m.underline, key);
            let t = (2.0 * scale).round().max(1.0);
            for (rise, f) in [(t, u.outer), (2.0 * t, u.inner)] {
                fill_quad(frame, Rect { x: from, y: cell.y + cell.h - rise, w: cell.x + cell.w - from, h: t }, f);
            }
        } else {
            // The cell outset half a point sideways and inset half a point down, then each stroke
            // (centered on its rectangle's edge) `width` in from the last: the outer ring's outside
            // is `width / 2 - 1.5` in sideways and `width / 2 - 0.5` down, its inside and the inner
            // ring's outside `1.5 x width` less 1.5 and less 0.5, the inner ring's inside `2.5 x
            // width` less 1.5 and less 0.5. Each edge rounds to a pixel.
            let o = crate::tab_theme::selected_outline(brightness, pal.colored_outline, key);
            let w = o.width;
            let edge = |dx: f32, dy: f32| {
                let (x0, x1) = ((cell.x + dx * scale).round(), (cell.x + cell.w - dx * scale).round());
                let (y0, y1) = ((cell.y + dy * scale).round(), (cell.y + cell.h - dy * scale).round());
                Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
            };
            let bounds = [edge(w / 2.0 - 1.5, w / 2.0 - 0.5), edge(1.5 * w - 1.5, 1.5 * w - 0.5), edge(2.5 * w - 1.5, 2.5 * w - 0.5)];
            for (ring, f) in [(0, o.outer), (1, o.inner)] {
                let (out, inn) = (bounds[ring], bounds[ring + 1]);
                let bands = if inn.w <= 0.0 || inn.h <= 0.0 {
                    vec![out]
                } else {
                    // Each pixel once: the top and bottom in full, the sides between them.
                    vec![
                        Rect { h: inn.y - out.y, ..out },
                        Rect { y: inn.y + inn.h, h: out.y + out.h - inn.y - inn.h, ..out },
                        Rect { y: inn.y, w: inn.x - out.x, h: inn.h, ..out },
                        Rect { x: inn.x + inn.w, y: inn.y, w: out.x + out.w - inn.x - inn.w, h: inn.h },
                    ]
                };
                for band in bands {
                    if let Some(band) = cut(band, tabs_area) {
                        match pal.hdr_white.filter(|_| f.color == crate::tab_theme::WHITE && f.alpha > 0.0) {
                            // AllowHDR on a wide window: the white goes up to the headroom.
                            Some(w) => frame.quads.push(Quad { rect: band, color: [w, w, w, f.alpha] }),
                            None => fill_quad(frame, band, f),
                        }
                    }
                }
            }
        }
    }
    // Minimal: the outline notch around the selected tab replaces the edge line (`MIN:600-875`).
    if let Some(m) = &pal.minimal {
        let first = bar.cells.iter().map(|(i, _, r)| (*i, r.x + r.y)).min_by(|a, b| a.1.total_cmp(&b.1)).map(|c| c.0);
        let notch_bar = if bar.vertical { tabs_area } else { area };
        let heading_first = bar.vertical && bar.section_headings.first().is_some_and(|h| bar.cells.first().is_none_or(|c| h.rect.y <= c.2.y));
        use crate::tab_position::TabPosition;
        if let Some((_, _, r)) = bar.cells.iter().find(|(i, _, _)| *i == active) {
            // One tab in all (`bar.cells.count`, which also counts the overflow menu and collapsed
            // tabs, so the same count as `Inputs.tabs`): a bottom bar draws no outline, a top bar
            // none when the inset joins the tab (`MIN:594-598`, `:735-737`).
            let skip = tabs.len() == 1 && match bar.position {
                TabPosition::Top => m.left_inset_is_first_tab,
                TabPosition::Bottom => true,
                _ => false,
            };
            if !skip {
                for r in minimal_notch(notch_bar, px(*r), bar.position, m.left_inset_is_first_tab, !heading_first && first == Some(active)) {
                    fill_quad(frame, r, m.outline);
                }
            }
        } else if bar.hidden.contains(&active) && tabs.len() > 1 {
            // The selected tab is in the overflow menu: only the part before it is drawn, with the
            // right margin (24 points, `rightMarginForTabBarControlWithOverflow:`) standing in for
            // the tab on a horizontal bar and the overflow row on a side bar (`MIN:848-870`,
            // `:759-770`, `:890-911`, `:932-934`).
            let stand_in = if bar.vertical {
                bar.overflow.map(px)
            } else {
                let margin = crate::tab_layout::right_margin(true, bar.add.is_some()) * scale;
                Some(Rect { x: area.x + area.w - margin, w: margin, ..area })
            };
            if let Some(stand_in) = stand_in {
                for r in minimal_notch_parts(notch_bar, stand_in, bar.position, m.left_inset_is_first_tab, false).0 {
                    fill_quad(frame, r, m.outline);
                }
            }
        }
    }
    // Highlighted tab outline while the Control-Tab switcher overlay is visible (`drawPreviewedTabOutline`).
    if let Some((_, _, r)) = bar.cells.iter().find(|(i, _, _)| tabs.get(*i).is_some_and(|t| t.previewed)) {
        let cell = px(*r);
        let w = (2.0 * scale).round().max(1.0);
        let (ar, ag, ab) = crate::platform::window_style::accent_color().unwrap_or((0x00, 0x67, 0xC0));
        let accent = rgba(rgb(ar, ag, ab), 1.0);
        let bands = [
            Rect { x: cell.x, y: cell.y, w: cell.w, h: w },
            Rect { x: cell.x, y: cell.y + cell.h - w, w: cell.w, h: w },
            Rect { x: cell.x, y: cell.y + w, w, h: (cell.h - 2.0 * w).max(0.0) },
            Rect { x: cell.x + cell.w - w, y: cell.y + w, w, h: (cell.h - 2.0 * w).max(0.0) },
        ];
        for band in bands {
            if let Some(band) = cut(band, tabs_area) {
                frame.quads.push(Quad { rect: band, color: accent });
            }
        }
    }
    // The "+" and the overflow button (`PSM setupButtons`), over the tabs' right margin (a side
    // bar's overflow button is its bottom row). The overflow button is two chevrons a gap
    // apart, in the text color while its menu is open (`PSMOverflowPopUpButton`
    // `overflowImagePressed`).
    let s = TAB_GLYPH_PT * font_scale;
    let em = TAB_GLYPH_PT * scale;
    let (bright, dim) = (over(pal.bar, pal.text_selected), over(pal.bar, pal.text_unselected));
    let overflow_color = if overflow_down { bright } else { dim };
    let buttons = [(bar.add, TAB_ADD_GLYPH, 0.0, dim), (bar.overflow, TAB_OVERFLOW_GLYPH, TAB_OVERFLOW_GAP * em, overflow_color)];
    for (rect, ch, gap, color) in buttons.into_iter().filter_map(|(r, ch, gap, color)| r.map(|r| (px(r), ch, gap, color))) {
        let x = rect.x + ((rect.w - em - gap) / 2.0).floor();
        let y = rect.y + ((rect.h - line * s) / 2.0).floor();
        let xs: &[f32] = if gap > 0.0 { &[x, x + gap] } else { &[x] };
        for &x in xs {
            frame.rows.push(TextRow { x, y, spans: vec![span(ch.to_string(), color, false, false, true)].into(), clip: clip_rect(rect, area), scale: s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
    }
    if bar.vertical && bar.top_band > 0.0 {
        draw_top_accessory_band(frame, bar, area, scale, font_scale, line, pal);
    }
}

/// Draws Status/Directory section headings, their trailing hairline rule, the 1pt guide line
/// starting 2pt under the text at 12pt from the leading edge, and the 2pt OS-accent strip beside
/// the selected tab (`PSMTabBarControl drawSectionHeadingsInRect:` / `drawSectionGuidesInRect:`).
#[allow(clippy::too_many_arguments)]
fn draw_section_headings(
    frame: &mut Frame,
    _tabs: &[TabLook],
    active: usize,
    bar: &crate::tab_layout::Bar,
    area: Rect,
    tabs_area: Rect,
    scale: f32,
    font_scale: f32,
    line: f32,
    pal: &crate::tab_theme::TabPalette,
) {
    let px = |r: Rect| Rect { x: area.x + r.x * scale, y: area.y + r.y * scale, w: r.w * scale, h: r.h * scale };
    let text_base = crate::tab_theme::over(pal.bar, pal.text_unselected);
    let name_color = blend(text_base, pal.bar, 0.2);
    let dim_color = blend(text_base, pal.bar, 0.55);
    let rule_color = rgba(text_base, 0.25);
    let guide_color = rgba(text_base, 0.35);
    let guide_offset = crate::tab_bar_order::SECTION_INDENT * scale;
    let heading_scale = bar.font * font_scale;
    let heading_h_px = line * heading_scale;
    let span = |text: String, color: Rgb, bold: bool| Span {
        text,
        color,
        bold,
        italic: false,
        alt_font: false,
        icon: false,
        prose: true,
        badge: false,
        toolbelt: false,
        fake_bold: false,
        ligatures: 0,
        mask: 0,
        font: 0,
        hdr: false,
    };
    let active_cell = bar.cells.iter().find(|(i, _, _)| *i == active).map(|(_, _, r)| *r);
    let (ar, ag, ab) = crate::platform::window_style::accent_color().unwrap_or((0x00, 0x67, 0xC0));
    let accent = rgba(rgb(ar, ag, ab), 1.0);
    for h in &bar.section_headings {
        let r = px(h.rect);
        let text_x = r.x + guide_offset;
        let mid_y = (r.y + r.h / 2.0).round();
        if cut(r, tabs_area).is_some() {
            let text_y = (mid_y - heading_h_px / 2.0).round();
            let avail_w = (r.x + r.w - 10.0 * scale - text_x).max(0.0);
            let clip = clip_rect(Rect { x: text_x, y: r.y, w: avail_w, h: r.h }, tabs_area);
            if clip.w > 0.0 && clip.h > 0.0 {
                let mut spans = Vec::new();
                if let Some(detail) = h.detail.as_ref().filter(|d| !d.is_empty()) {
                    spans.push(span(detail.clone(), dim_color, false));
                }
                spans.push(span(h.name.clone(), name_color, true));
                frame.rows.push(TextRow { x: text_x, y: text_y, spans: spans.into(), clip, scale: heading_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            }
            let rule_min_x = text_x + (h.text_width * scale).ceil().min(avail_w) + 8.0 * scale;
            let rule_max_x = r.x + r.w - 10.0 * scale;
            if rule_max_x - rule_min_x >= 8.0 * scale {
                frame.quads.push(Quad { rect: Rect { x: rule_min_x, y: mid_y, w: rule_max_x - rule_min_x, h: 1.0 }, color: rule_color });
            }
        }
        let guide_top = (mid_y + (h.line_height * scale) / 2.0 + 2.0 * scale).round();
        let guide_bottom = area.y + h.guide_bottom * scale;
        if guide_bottom > guide_top {
            let gw = scale.round().max(1.0);
            frame.quads.push(Quad { rect: Rect { x: text_x, y: guide_top, w: gw, h: guide_bottom - guide_top }, color: guide_color });
            if let Some(sel) = active_cell
                && sel.x > 0.0
                && sel.y >= h.rect.y + h.rect.h - 0.5
                && sel.y + sel.h <= h.guide_bottom + 0.5
            {
                let sc = px(sel);
                let sw = (2.0 * scale).round().max(1.0);
                frame.quads.push(Quad { rect: Rect { x: text_x, y: sc.y, w: sw, h: sc.h }, color: accent });
            }
        }
    }
}

/// Draws the 32pt vertical tab bar top accessory band containing the `"Search Tabs"` field and the
/// group (`\u{E8FD}`) and sort (`\u{E8CB}`) buttons.
fn draw_top_accessory_band(frame: &mut Frame, bar: &crate::tab_layout::Bar, area: Rect, scale: f32, font_scale: f32, line: f32, pal: &crate::tab_theme::TabPalette) {
    let Some((band, search_field, clear_btn, order_btn, sort_btn)) = crate::tab_layout::accessory_rects(bar.width, bar.top_band) else {
        return;
    };
    let px = |r: Rect| Rect { x: area.x + r.x * scale, y: area.y + r.y * scale, w: r.w * scale, h: r.h * scale };
    let band_px = px(band);
    frame.quads.push(Quad { rect: band_px, color: rgba(pal.bar, 1.0) });
    fill_quad(frame, band_px, pal.margin);
    let divider_color = if pal.edge.alpha > 0.0 { rgba(pal.edge.color, pal.edge.alpha) } else { rgba(pal.text_unselected.color, 0.25) };
    frame.quads.push(Quad { rect: Rect { x: band_px.x, y: band_px.y + band_px.h - 1.0, w: band_px.w, h: 1.0 }, color: divider_color });

    let field_px = px(search_field);
    let clear_px = px(clear_btn);
    let order_px = px(order_btn);
    let sort_px = px(sort_btn);
    let (ink, field_bg) = if pal.dark_controls { (TAB_TEXT, FIELD_BG_DARK) } else { (BELT_TEXT_LIGHT, rgb(0xff, 0xff, 0xff)) };
    let dim_ink = crate::tab_theme::over(pal.bar, pal.text_unselected);
    let placeholder_ink = blend(ink, field_bg, 0.45);
    rounded_box(&mut frame.quads, field_px, 4.0 * scale, rgba(field_bg, 1.0));
    let border = if bar.search_focused { rgba(LIST_SELECTED, 1.0) } else { rgba(DIVIDER, if pal.dark_controls { 1.0 } else { 0.4 }) };
    frame_lines(&mut frame.quads, field_px, border);

    let span = |text: String, color: Rgb, icon: bool| Span {
        text,
        color,
        bold: false,
        italic: false,
        alt_font: false,
        icon,
        prose: !icon,
        badge: false,
        toolbelt: false,
        fake_bold: false,
        ligatures: 0,
        mask: 0,
        font: 0,
        hdr: false,
    };
    let icon_pt = 10.0;
    let icon_s = icon_pt * font_scale;
    let icon_em = icon_pt * scale;
    let search_icon_x = field_px.x + 6.0 * scale;
    let icon_y = field_px.y + ((field_px.h - line * icon_s) / 2.0).floor();
    frame.rows.push(TextRow { x: search_icon_x, y: icon_y, spans: vec![span("\u{E721}".into(), dim_ink, true)].into(), clip: field_px, scale: icon_s, face: crate::render::DEFAULT_FACE, gain: 1.0 });

    let text_x = search_icon_x + icon_em + 4.0 * scale;
    let right_limit = if !bar.search_query.is_empty() { clear_px.x - 2.0 * scale } else { field_px.x + field_px.w - 4.0 * scale };
    let t_scale = bar.font * font_scale;
    let t_h = line * t_scale;
    let text_y = field_px.y + ((field_px.h - t_h) / 2.0).floor();
    let text_clip = Rect { x: text_x, y: field_px.y + 1.0, w: (right_limit - text_x).max(0.0), h: (field_px.h - 2.0).max(0.0) };
    if text_clip.w > 0.0 && text_clip.h > 0.0 {
        if bar.search_query.is_empty() {
            frame.rows.push(TextRow { x: text_x, y: text_y, spans: vec![span(crate::tab_bar_order::SEARCH_PLACEHOLDER.into(), placeholder_ink, false)].into(), clip: text_clip, scale: t_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        } else {
            frame.rows.push(TextRow { x: text_x, y: text_y, spans: vec![span(bar.search_query.clone(), ink, false)].into(), clip: text_clip, scale: t_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
        if bar.search_focused {
            let caret_x = (text_x + bar.search_text_width * scale).min((right_limit - scale.max(1.0)).max(text_x));
            frame.quads.push(Quad { rect: Rect { x: caret_x, y: text_y, w: scale.max(1.0), h: t_h.min(text_clip.h) }, color: rgba(ink, 1.0) });
        }
    }
    if !bar.search_query.is_empty() {
        let cx = clear_px.x + ((clear_px.w - icon_em) / 2.0).floor();
        let cy = clear_px.y + ((clear_px.h - line * icon_s) / 2.0).floor();
        frame.rows.push(TextRow { x: cx, y: cy, spans: vec![span("\u{E711}".into(), dim_ink, true)].into(), clip: clear_px, scale: icon_s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }

    let grouped = bar.order_mode.group != crate::tab_bar_order::TabGroupBy::None;
    let sorted = bar.order_mode.sort != crate::tab_bar_order::TabSortBy::Manual;
    // A button is tinted while it changes the bar from the usual order. The group button first,
    // then the sort button (the existing arrows).
    for (button_px, glyph, on) in [(order_px, "\u{E8FD}", grouped), (sort_px, "\u{E8CB}", sorted)] {
        if on {
            rounded_box(&mut frame.quads, button_px, 4.0 * scale, rgba(LIST_SELECTED, 0.22));
        }
        let ox = button_px.x + ((button_px.w - icon_em) / 2.0).floor();
        let oy = button_px.y + ((button_px.h - line * icon_s) / 2.0).floor();
        let color = if on { LIST_SELECTED } else { dim_ink };
        frame.rows.push(TextRow { x: ox, y: oy, spans: vec![span(glyph.into(), color, true)].into(), clip: button_px, scale: icon_s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
}

/// The 1-pixel lines of the Minimal outline notch (`MIN:600-875`) as disjoint rectangles: along
/// the bar's content side up to the selected tab (`selected`), up its left side, down its right
/// side and on to the bar's far end. A first tab drops the part before it when the left inset
/// counts as part of it (a bottom bar drops it whatever the setting says). In a side bar the
/// lines run down the inner edge and across the selected row's first and last pixel rows.
pub fn minimal_notch(bar: Rect, selected: Rect, position: crate::tab_position::TabPosition, left_inset_is_first_tab: bool, first_selected: bool) -> Vec<Rect> {
    let (mut before, after) = minimal_notch_parts(bar, selected, position, left_inset_is_first_tab, first_selected);
    before.extend(after);
    before
}

/// `minimal_notch` as its two parts: the lines before the selected tab (and its near side) and the
/// lines from its far side on. With the selected tab in the overflow menu only the first is drawn.
pub fn minimal_notch_parts(bar: Rect, selected: Rect, position: crate::tab_position::TabPosition, left_inset_is_first_tab: bool, first_selected: bool) -> (Vec<Rect>, Vec<Rect>) {
    use crate::tab_position::TabPosition::{Bottom, Left, Right, Top};
    let (mut before, mut after_parts) = (Vec::new(), Vec::new());
    let add = |out: &mut Vec<Rect>, r: Rect| {
        if r.w > 0.0 && r.h > 0.0 {
            out.push(r);
        }
    };
    match position {
        Top | Bottom => {
            let top = position == Top;
            let (line_y, side_y) = if top { (bar.y + bar.h - 1.0, bar.y) } else { (bar.y, bar.y + 1.0) };
            let side_h = bar.h - 1.0;
            if !(first_selected && (!top || left_inset_is_first_tab)) {
                add(&mut before, Rect { x: bar.x, y: line_y, w: selected.x - bar.x, h: 1.0 });
                if selected.x - 1.0 >= bar.x {
                    add(&mut before, Rect { x: selected.x - 1.0, y: side_y, w: 1.0, h: side_h });
                }
            }
            let after = selected.x + selected.w;
            if after < bar.x + bar.w {
                add(&mut after_parts, Rect { x: after, y: side_y, w: 1.0, h: side_h });
                add(&mut after_parts, Rect { x: after, y: line_y, w: bar.x + bar.w - after, h: 1.0 });
            }
        }
        Left | Right => {
            let edge = if position == Left { bar.x + bar.w - 1.0 } else { bar.x };
            let (hx, hw) = if position == Left { (selected.x, (bar.x + bar.w - selected.x).max(0.0)) } else { (bar.x, (selected.x + selected.w - bar.x).max(0.0)) };
            if !(first_selected && left_inset_is_first_tab) {
                add(&mut before, Rect { x: edge, y: bar.y, w: 1.0, h: selected.y - bar.y });
                add(&mut before, Rect { x: hx, y: selected.y, w: hw, h: 1.0 });
            }
            let below = selected.y + selected.h;
            add(&mut after_parts, Rect { x: hx, y: below - 1.0, w: hw, h: 1.0 });
            add(&mut after_parts, Rect { x: edge, y: below, w: 1.0, h: bar.y + bar.h - below });
        }
    }
    (before, after_parts)
}

/// A quad of `f` over what is behind it; nothing when it is clear.
fn fill_quad(frame: &mut Frame, rect: Rect, f: crate::tab_theme::Fill) {
    if f.alpha > 0.0 {
        frame.quads.push(Quad { rect, color: rgba(f.color, f.alpha) });
    }
}

/// The icon font's size for the caption buttons' glyphs, in points (Windows 11's are 10).
const CAPTION_GLYPH_PT: f32 = 10.0;
/// Windows 11's caption button colors: the close button's red, and the hover and press tints of
/// the others (black on a light bar, white on a dark one).
const CAPTION_CLOSE: Rgb = rgb(0xc4, 0x2b, 0x1c);
const CAPTION_HOVER: (f32, f32) = (0.0373, 0.0605);
const CAPTION_PRESS: (f32, f32) = (0.0241, 0.0419);

/// The strip a Minimal or Compact window's tab bar and caption sit in, under everything drawn
/// there: the bar's material and its margin fill.
pub fn caption_bar(frame: &mut Frame, bar: Rect, pal: &crate::tab_theme::TabPalette) {
    frame.quads.push(Quad { rect: bar, color: rgba(pal.bar, 1.0) });
    fill_quad(frame, bar, pal.margin);
}

/// The three window buttons in their rects (`caption::layout`): each glyph from the icon font in
/// the selected tab's text color, a hover or press fill behind it (Windows 11's colors), the
/// close button red with a white glyph, Restore in place of Maximize in a maximized window.
#[allow(clippy::too_many_arguments)]
pub fn caption_buttons(frame: &mut Frame, buttons: &[(crate::caption::Button, Rect); 3], hover: Option<crate::caption::Button>, pressed: Option<crate::caption::Button>, maximized: bool, pal: &crate::tab_theme::TabPalette, scale: f32, font_scale: f32, line: f32) {
    use crate::caption::{Button, CLOSE_GLYPH, MAXIMIZE_GLYPH, MINIMIZE_GLYPH, RESTORE_GLYPH};
    let ink = crate::tab_theme::over(pal.bar, pal.text_selected);
    let s = CAPTION_GLYPH_PT * font_scale;
    let em = CAPTION_GLYPH_PT * scale;
    for (button, rect) in buttons {
        let down = pressed == Some(*button);
        let over = down || (pressed.is_none() && hover == Some(*button));
        let mut color = ink;
        if over {
            let fill = match (button, pal.dark_controls) {
                (Button::Close, _) => Some(rgba(CAPTION_CLOSE, if down { 0.9 } else { 1.0 })),
                (_, false) => Some(rgba(rgb(0, 0, 0), if down { CAPTION_PRESS.0 } else { CAPTION_HOVER.0 })),
                (_, true) => Some(rgba(rgb(255, 255, 255), if down { CAPTION_PRESS.1 } else { CAPTION_HOVER.1 })),
            };
            frame.quads.extend(fill.map(|color| Quad { rect: *rect, color }));
            if *button == Button::Close {
                color = rgb(255, 255, 255);
            }
        }
        let glyph = match button {
            Button::Minimize => MINIMIZE_GLYPH,
            Button::Maximize if maximized => RESTORE_GLYPH,
            Button::Maximize => MAXIMIZE_GLYPH,
            Button::Close => CLOSE_GLYPH,
        };
        let span = Span { text: glyph.to_string(), color, bold: false, italic: false, alt_font: false, icon: true, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        let x = rect.x + ((rect.w - em) / 2.0).floor();
        let y = rect.y + ((rect.h - line * s) / 2.0).floor();
        frame.rows.push(TextRow { x, y, spans: vec![span].into(), clip: *rect, scale: s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
}

/// The caption's menu button: the hamburger glyph in the selected text color, centered in `rect`.
pub fn caption_menu_button(frame: &mut Frame, rect: Rect, pal: &crate::tab_theme::TabPalette, scale: f32, font_scale: f32, line: f32) {
    let ink = crate::tab_theme::over(pal.bar, pal.text_selected);
    let s = CAPTION_GLYPH_PT * font_scale;
    let em = CAPTION_GLYPH_PT * scale;
    let span = Span { text: crate::caption::MENU_GLYPH.to_string(), color: ink, bold: false, italic: false, alt_font: false, icon: true, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    let x = rect.x + ((rect.w - em) / 2.0).floor();
    let y = rect.y + ((rect.h - line * s) / 2.0).floor();
    frame.rows.push(TextRow { x, y, spans: vec![span].into(), clip: rect, scale: s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
}

/// A caption text row in the bar's prose font, `width` pixels wide, at `x`.
#[allow(clippy::too_many_arguments)]
fn caption_row(frame: &mut Frame, text: &str, x: f32, rect: Rect, color: Rgb, pal: &crate::tab_theme::TabPalette, font_scale: f32, line: f32) {
    let s = pal.font_pt * font_scale;
    let span = Span { text: text.to_string(), color, bold: false, italic: false, alt_font: false, icon: false, prose: true, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    let y = rect.y + ((rect.h - line * s) / 2.0).floor();
    frame.rows.push(TextRow { x, y, spans: vec![span].into(), clip: rect, scale: s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
}

/// The window's title in the caption where no tab bar shows: centered in `rect` (left-aligned and
/// clipped when `width`, its measured pixels, is more than the room), in the selected text color.
#[allow(clippy::too_many_arguments)]
pub fn caption_title(frame: &mut Frame, text: &str, rect: Rect, width: f32, pal: &crate::tab_theme::TabPalette, _scale: f32, font_scale: f32, line: f32) {
    if text.is_empty() {
        return;
    }
    let x = rect.x + ((rect.w - width) / 2.0).floor().max(0.0);
    caption_row(frame, text, x, rect, crate::tab_theme::over(pal.bar, pal.text_selected), pal, font_scale, line);
}

/// The window name beside the tabs: left-aligned in `rect` at `NAME_ALPHA` over the bar in the
/// selected text color, cut with an ellipsis to the rect's width (`measure` gives a text's pixels).
#[allow(clippy::too_many_arguments)]
pub fn caption_name(frame: &mut Frame, text: &str, rect: Rect, measure: &mut dyn FnMut(&str) -> f32, pal: &crate::tab_theme::TabPalette, _scale: f32, font_scale: f32, line: f32) {
    let text = crate::caption::fit_name(text, rect.w, measure);
    if text.is_empty() {
        return;
    }
    let full = crate::tab_theme::over(pal.bar, pal.text_selected);
    let color = crate::tab_theme::over(pal.bar, crate::tab_theme::Fill { color: full, alpha: crate::caption::NAME_ALPHA });
    caption_row(frame, &text, rect.x, rect, color, pal, font_scale, line);
}

/// The window switch label (R11) right-aligned in `rect` (`caption::layout`'s shortcut, the
/// measured `width` plus padding, half of it on each side), in the unselected text color.
#[allow(clippy::too_many_arguments)]
pub fn caption_shortcut(frame: &mut Frame, text: &str, rect: Rect, width: f32, pal: &crate::tab_theme::TabPalette, scale: f32, font_scale: f32, line: f32) {
    if text.is_empty() {
        return;
    }
    let x = rect.x + rect.w - width - 4.0 * scale;
    caption_row(frame, text, x, rect, crate::tab_theme::over(pal.bar, pal.text_unselected), pal, font_scale, line);
}

fn squared_subgroup_box(mut b: Rect, vertical: bool) -> Rect {
    if vertical {
        b.x += SQUARED_SUBGROUP_INSET;
        b.w = (b.w - 2.0 * SQUARED_SUBGROUP_INSET).max(0.0);
        b.h = (b.h - SQUARED_SUBGROUP_INSET).max(0.0);
    } else {
        b.y += SQUARED_SUBGROUP_INSET;
        b.h = (b.h - 2.0 * SQUARED_SUBGROUP_INSET).max(0.0);
        b.w = (b.w - SQUARED_SUBGROUP_INSET).max(0.0);
    }
    b
}

fn srgb_luminance(c: Rgb) -> f32 {
    let lin = |v: u8| {
        let s = v as f32 / 255.0;
        if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

fn contrast_ratio(a: Rgb, b: Rgb) -> f32 {
    let (la, lb) = (srgb_luminance(a), srgb_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn minimal_label_color(group: Rgb, fill: Rgb, dark_controls: bool) -> Rgb {
    let fg = if dark_controls { rgb(255, 255, 255) } else { rgb(0, 0, 0) };
    let mut frac = MIN_GROUP_LABEL_FRACTION;
    let mut label = blend(group, fg, frac);
    while frac < 1.0 && contrast_ratio(label, fill) < MIN_GROUP_MIN_CONTRAST {
        frac = (frac + 0.1).min(1.0);
        label = blend(group, fg, frac);
    }
    label
}

fn minimal_capsule_rect(chip: Rect, width: f32, vertical: bool, pos: crate::tab_position::TabPosition) -> Rect {
    let mut leading = MIN_GROUP_CHIP_MARGIN;
    let mut trailing = MIN_GROUP_CHIP_MARGIN;
    if vertical {
        let strips = MIN_GROUP_STRIP_WIDTH * 2.0 + MIN_GROUP_STRIP_GAP;
        if pos == crate::tab_position::TabPosition::Right {
            trailing += strips;
        } else {
            leading += strips;
        }
    }
    let avail = (chip.w - leading - trailing).max(0.0);
    let h = MIN_GROUP_CHIP_HEIGHT.min((chip.h - 8.0).max(0.0));
    Rect { x: (chip.x + leading).round(), y: (chip.y + chip.h / 2.0 - h / 2.0).round(), w: width.min(avail).round(), h: h.round() }
}

/// Minimal style group runs (`PSMMinimalTabStyle.m`): tinted capsules, 2pt membership strips,
/// 0.06 alpha wash over unselected member tabs, and collapsed count + chevron badges.
#[allow(clippy::too_many_arguments)]
fn minimal_group_runs(frame: &mut Frame, active: usize, bar: &crate::tab_layout::Bar, area: Rect, tabs_area: Rect, scale: f32, font_scale: f32, line: f32, pal: &crate::tab_theme::TabPalette) {
    let px = |r: Rect| Rect { x: area.x + r.x * scale, y: area.y + r.y * scale, w: r.w * scale, h: r.h * scale };
    let name_scale = MIN_GROUP_FONT_PT * font_scale;
    let name_h = line * name_scale;
    let badge_pt = MIN_GROUP_FONT_PT - 1.0;
    let badge_scale = badge_pt * font_scale;
    let badge_h_pt = (badge_pt * 1.3).ceil() + 2.0;

    for ((id, chip), t) in bar.chips.iter().zip(&bar.chip_texts) {
        if t.collapsed {
            continue;
        }
        let mut shown: Vec<Rect> = bar.cells.iter().filter(|(i, _, _)| t.run.contains(i)).map(|c| c.2).collect();
        for (c_rect, ct) in bar.chips.iter().zip(&bar.chip_texts) {
            if ct.parent_id.as_deref() == Some(id.as_str()) {
                shown.push(c_rect.1);
            }
        }
        let Some(tabs_rect) = shown.iter().copied().reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
        }) else { continue };
        for (i, _, r) in &bar.cells {
            if t.run.contains(i) && *i != active {
                frame.quads.push(Quad { rect: px(*r), color: rgba(t.color, MIN_GROUP_WASH_ALPHA) });
            }
        }
        let extent = if bar.vertical {
            Rect { x: tabs_rect.x, y: chip.y, w: tabs_rect.w, h: (tabs_rect.y + tabs_rect.h - chip.y).max(0.0) }
        } else {
            Rect { x: chip.x, y: tabs_rect.y, w: (tabs_rect.x + tabs_rect.w - chip.x).max(0.0), h: tabs_rect.h }
        };
        if t.name.is_empty() {
            let cap = minimal_capsule_rect(*chip, MIN_GROUP_DOT_SIZE, bar.vertical, bar.position);
            let d = MIN_GROUP_DOT_SIZE.min(cap.w.min(cap.h));
            if d > 0.0 {
                let dot = px(Rect { x: cap.x, y: cap.y + cap.h / 2.0 - d / 2.0, w: d, h: d });
                rounded_box(&mut frame.quads, dot, dot.h / 2.0, rgba(t.color, 1.0));
            }
        } else {
            let cap = minimal_capsule_rect(*chip, t.name_width + MIN_GROUP_CHIP_PAD * 2.0, bar.vertical, bar.position);
            if cap.w > 0.0 && cap.h > 0.0 {
                let cap_px = px(cap);
                let fill = blend(pal.bar, t.color, MIN_GROUP_CHIP_FILL);
                rounded_box(&mut frame.quads, cap_px, cap_px.h / 2.0, rgba(fill, 1.0));
                let lcol = minimal_label_color(t.color, fill, pal.dark_controls);
                let cp = px(*chip);
                let x = cap_px.x + MIN_GROUP_CHIP_PAD * scale;
                let y = cp.y + ((cp.h - name_h) / 2.0).floor();
                let span = Span { text: t.name.clone(), color: lcol, bold: true, italic: false, alt_font: false, icon: false, prose: true, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
                frame.rows.push(TextRow { x, y, spans: vec![span].into(), clip: clip_rect(cap_px, tabs_area), scale: name_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            }
        }
        let depth = if t.parent_id.is_some() { MIN_GROUP_STRIP_WIDTH + MIN_GROUP_STRIP_GAP } else { 0.0 };
        let strip = match bar.position {
            crate::tab_position::TabPosition::Bottom => Rect { x: extent.x, y: extent.y + 1.0 + depth, w: extent.w, h: MIN_GROUP_STRIP_WIDTH },
            crate::tab_position::TabPosition::Top => Rect { x: extent.x, y: extent.y + extent.h - 1.0 - depth - MIN_GROUP_STRIP_WIDTH, w: extent.w, h: MIN_GROUP_STRIP_WIDTH },
            crate::tab_position::TabPosition::Right => Rect { x: extent.x + extent.w - depth - MIN_GROUP_STRIP_WIDTH, y: extent.y, w: MIN_GROUP_STRIP_WIDTH, h: extent.h },
            crate::tab_position::TabPosition::Left => Rect { x: extent.x + depth, y: extent.y, w: MIN_GROUP_STRIP_WIDTH, h: extent.h },
        };
        frame.quads.push(Quad { rect: px(strip), color: rgba(t.color, 1.0) });
    }

    for ((id, chip), t) in bar.chips.iter().zip(&bar.chip_texts) {
        if !t.collapsed {
            continue;
        }
        let count_str = t.count.to_string();
        let badge_w = badge_h_pt.max((count_str.chars().count() as f32 * badge_pt * 0.65).ceil() + 8.0);
        let att_room = if t.attention.is_some() { MIN_GROUP_COLLAPSED_ATTENTION + MIN_GROUP_BADGE_GAP } else { 0.0 };
        let trailing = att_room + badge_w + MIN_GROUP_CHEVRON_GAP + MIN_GROUP_CHEVRON_WIDTH + MIN_GROUP_CHEVRON_TRAIL_PAD;
        let leading_pad = if t.name.is_empty() { MIN_GROUP_CHEVRON_TRAIL_PAD } else { MIN_GROUP_CHIP_PAD };
        let name_part = if t.name.is_empty() { 0.0 } else { t.name_width + MIN_GROUP_BADGE_GAP };
        let cap = minimal_capsule_rect(*chip, leading_pad + name_part + trailing, bar.vertical, bar.position);
        if cap.w <= 0.0 || cap.h <= 0.0 {
            continue;
        }
        let cap_px = px(cap);
        let fill = blend(pal.bar, t.color, MIN_GROUP_CHIP_FILL);
        rounded_box(&mut frame.quads, cap_px, cap_px.h / 2.0, rgba(fill, 1.0));
        let lcol = minimal_label_color(t.color, fill, pal.dark_controls);
        let cp = px(*chip);
        let chevron_x = cap.x + cap.w - MIN_GROUP_CHEVRON_TRAIL_PAD - MIN_GROUP_CHEVRON_WIDTH;
        let badge = Rect { x: chevron_x - MIN_GROUP_CHEVRON_GAP - badge_w, y: (cap.y + cap.h / 2.0 - badge_h_pt / 2.0).round(), w: badge_w, h: badge_h_pt };
        let att_left = if t.attention.is_some() { badge.x - MIN_GROUP_BADGE_GAP - MIN_GROUP_COLLAPSED_ATTENTION } else { badge.x };
        if !t.name.is_empty() && att_left > cap.x + leading_pad + MIN_GROUP_BADGE_GAP {
            let name_clip = px(Rect { x: cap.x + leading_pad, y: cap.y, w: (att_left - MIN_GROUP_BADGE_GAP - cap.x - leading_pad).max(0.0), h: cap.h });
            let x = cap_px.x + leading_pad * scale;
            let y = cp.y + ((cp.h - name_h) / 2.0).floor();
            let span = Span { text: t.name.clone(), color: lcol, bold: true, italic: false, alt_font: false, icon: false, prose: true, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
            frame.rows.push(TextRow { x, y, spans: vec![span].into(), clip: clip_rect(name_clip, tabs_area), scale: name_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
        if let Some(att) = t.attention
            && att_left >= cap.x
        {
            let slot_cx = area.x + (att_left + MIN_GROUP_COLLAPSED_ATTENTION / 2.0) * scale;
            let slot_cy = cap_px.y + cap_px.h / 2.0;
            draw_chip_attention(frame, att, slot_cx, slot_cy, lcol, pal.bar, clip_rect(cap_px, tabs_area), scale, font_scale, line);
        }
        if badge.x >= cap.x {
            let bfill = blend(pal.bar, t.color, MIN_GROUP_BADGE_FILL);
            let bpx = px(badge);
            rounded_box(&mut frame.quads, bpx, bpx.h / 2.0, rgba(bfill, 1.0));
            let bcol = minimal_label_color(t.color, bfill, pal.dark_controls);
            let tw = count_str.chars().count() as f32 * badge_pt * 0.65;
            let bx = bpx.x + ((bpx.w - tw * scale) / 2.0).max(0.0).floor();
            let by = bpx.y + ((bpx.h - line * badge_scale) / 2.0).floor();
            let span = Span { text: count_str, color: bcol, bold: true, italic: false, alt_font: false, icon: false, prose: true, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
            frame.rows.push(TextRow { x: bx, y: by, spans: vec![span].into(), clip: clip_rect(bpx, tabs_area), scale: badge_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
        let s = GROUP_CHEVRON_PT * font_scale;
        let cx = area.x + (chevron_x + MIN_GROUP_CHEVRON_WIDTH / 2.0) * scale;
        let x = (cx - GROUP_CHEVRON_PT * scale / 2.0).floor();
        let y = cap_px.y + ((cap_px.h - line * s) / 2.0).floor();
        let span = Span { text: MINIMAL_CHEVRON_GLYPH.to_string(), color: lcol, bold: false, italic: false, alt_font: false, icon: true, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        frame.rows.push(TextRow { x, y, spans: vec![span].into(), clip: clip_rect(cap_px, tabs_area), scale: s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        if bar.join.as_deref() == Some(id.as_str()) {
            let out = JOIN_FRAME_OUTSET * scale;
            let framed = Rect { x: cap_px.x - out, y: cap_px.y - out, w: cap_px.w + 2.0 * out, h: cap_px.h + 2.0 * out };
            frame_edges(frame, framed, (JOIN_FRAME * scale).round().max(1.0), LIST_SELECTED);
        }
    }
}

/// The squared group run decoration of iTerm2's non-Tahoe styles (`YS:1348-1600`), over the
/// tabs: for each chip whose run shows a tab, a solid block of the group color from the chip
/// to the first tab with the name in bold in the contrasting color, and a 1-point outline in
/// the group color around the chip and the run's tabs, outset 1 across the bar and cut to the
/// bar, the trailing row (a side bar's column) left to the divider. A collapsed group's chip
/// is the block alone with "Name  N" and a chevron. Sub-groups are inset 3 points inside their
/// parent's outline (`PSMSquaredSubgroupBox`). Minimal style delegates to `minimal_group_runs`.
/// The quads are cut by the caller.
#[allow(clippy::too_many_arguments)]
fn group_runs(frame: &mut Frame, active: usize, bar: &crate::tab_layout::Bar, area: Rect, tabs_area: Rect, scale: f32, font_scale: f32, line: f32, pal: &crate::tab_theme::TabPalette) {
    if pal.minimal.is_some() {
        minimal_group_runs(frame, active, bar, area, tabs_area, scale, font_scale, line, pal);
        return;
    }
    let px = |r: Rect| Rect { x: area.x + r.x * scale, y: area.y + r.y * scale, w: r.w * scale, h: r.h * scale };
    let bounds = Rect { x: 0.0, y: 0.0, w: area.w / scale, h: area.h / scale };
    let stroke = scale.round().max(1.0);
    let name_scale = GROUP_NAME_PT * font_scale;
    let name_h = line * name_scale;
    for (chip_idx, ((id, chip), t)) in bar.chips.iter().zip(&bar.chip_texts).enumerate() {
        let color = t.color;
        let text = contrasting(color);
        let chip_rich = bar.rich_chips.get(chip_idx).filter(|l| !l.is_empty());
        // The run's tabs (and nested sub-group chips) shown, in order.
        let mut shown: Vec<Rect> = bar.cells.iter().filter(|(i, _, _)| t.run.contains(i)).map(|c| c.2).collect();
        for (c_rect, ct) in bar.chips.iter().zip(&bar.chip_texts) {
            if ct.parent_id.as_deref() == Some(id.as_str()) {
                shown.push(c_rect.1);
            }
        }
        let union = shown.iter().copied().reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
        });
        let (bx, mut box_rect, solid) = match union {
            Some(tabs_rect) => {
                let pill = if bar.vertical {
                    Rect { x: tabs_rect.x - GROUP_OUTSET, y: chip.y, w: tabs_rect.w + 2.0 * GROUP_OUTSET, h: tabs_rect.y + tabs_rect.h - chip.y }
                } else {
                    Rect { x: chip.x, y: tabs_rect.y - GROUP_OUTSET, w: tabs_rect.x + tabs_rect.w - chip.x, h: tabs_rect.h + 2.0 * GROUP_OUTSET }
                };
                let Some(bx) = trail(cut(pill, bounds), bar.vertical) else { continue };
                let box_rect = if t.parent_id.is_some() { squared_subgroup_box(bx, bar.vertical) } else { bx };
                let first = shown.iter().copied().fold(shown[0], |a, b| if (bar.vertical && b.y < a.y) || (!bar.vertical && b.x < a.x) { b } else { a });
                let solid = if bar.vertical {
                    Rect { h: (first.y - box_rect.y).max(0.0), ..box_rect }
                } else {
                    Rect { w: (first.x - box_rect.x).max(0.0), ..box_rect }
                };
                (bx, box_rect, solid)
            }
            None if t.collapsed => {
                let grown = if bar.vertical { *chip } else { Rect { y: chip.y - GROUP_OUTSET, h: chip.h + 2.0 * GROUP_OUTSET, ..*chip } };
                let Some(bx) = trail(cut(grown, bounds), bar.vertical) else { continue };
                let box_rect = if t.parent_id.is_some() { squared_subgroup_box(bx, bar.vertical) } else { bx };
                (bx, box_rect, box_rect)
            }
            // Every tab of an expanded run is in the overflow menu: nothing to enclose.
            None => continue,
        };
        if box_rect.w <= 0.0 || box_rect.h <= 0.0 {
            continue;
        }
        // Keep sub-group solid rect bounded inside box_rect.
        box_rect.w = box_rect.w.max(0.0);
        let (orig_b, b, sp) = (px(bx), px(box_rect), px(solid));
        frame.quads.push(Quad { rect: sp, color: rgba(color, 1.0) });
        let band_box = if t.collapsed && union.is_none() && chip_rich.is_some() {
            let band_h = bar.chip_name_bands.get(chip_idx).copied().unwrap_or(chip.h);
            Some(Rect { h: (band_h * scale).min(b.h), ..b })
        } else {
            None
        };
        if !t.label.is_empty() {
            let x = sp.x + GROUP_NAME_PAD * scale;
            let cy = band_box.unwrap_or_else(|| if bar.vertical && t.collapsed { orig_b } else { sp });
            let y = cy.y + ((cy.h - name_h) / 2.0).floor();
            let span = Span { text: t.label.clone(), color: text, bold: true, italic: false, alt_font: false, icon: false, prose: true, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
            frame.rows.push(TextRow { x, y, spans: vec![span].into(), clip: clip_rect(sp, tabs_area), scale: name_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
        if t.collapsed && union.is_none() {
            let cy = band_box.unwrap_or_else(|| if bar.vertical { orig_b } else { b });
            if let Some(att) = t.attention {
                let slot_cx = b.x + b.w - (GROUP_NAME_PAD + GROUP_CHEVRON + GROUP_COLLAPSED_ATTENTION / 2.0) * scale;
                let slot_cy = cy.y + cy.h / 2.0;
                draw_chip_attention(frame, att, slot_cx, slot_cy, text, pal.bar, clip_rect(b, tabs_area), scale, font_scale, line);
            }
            // The chevron, centered in its room at the block's end (`YS:1482-1494`).
            let s = GROUP_CHEVRON_PT * font_scale;
            let cx = b.x + b.w - (GROUP_NAME_PAD + GROUP_CHEVRON / 2.0) * scale;
            let x = (cx - GROUP_CHEVRON_PT * scale / 2.0).floor();
            let y = cy.y + ((cy.h - line * s) / 2.0).floor();
            let span = Span { text: GROUP_CHEVRON_GLYPH.to_string(), color: text, bold: false, italic: false, alt_font: false, icon: true, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
            frame.rows.push(TextRow { x, y, spans: vec![span].into(), clip: clip_rect(b, tabs_area), scale: s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            if let Some(rich) = chip_rich {
                let chip_clip = clip_rect(b, tabs_area);
                draw_placed_rich_lines(
                    frame,
                    rich,
                    bar.font,
                    area,
                    b.y,
                    chip_clip,
                    scale,
                    font_scale,
                    line,
                    text,
                    blend(color, text, 0.7),
                    false,
                    false,
                );
            }
        }
        // The squared outline.
        frame_edges(frame, b, stroke, color);
        // A collapsed group a dragged tab would join: the accent frame around its block.
        if t.collapsed && union.is_none() && bar.join.as_deref() == Some(id.as_str()) {
            let out = JOIN_FRAME_OUTSET * scale;
            let framed = Rect { x: b.x - out, y: b.y - out, w: b.w + 2.0 * out, h: b.h + 2.0 * out };
            frame_edges(frame, framed, (JOIN_FRAME * scale).round().max(1.0), LIST_SELECTED);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_placed_rich_lines(
    frame: &mut Frame,
    lines: &[crate::tab_layout::PlacedRichLine],
    base_font: f32,
    area: Rect,
    cell_y: f32,
    clip: Rect,
    scale: f32,
    font_scale: f32,
    line_factor: f32,
    text_color: Rgb,
    secondary_color: Rgb,
    dark_for_line: bool,
    allow_custom_color: bool,
) {
    if clip.w <= 0.0 || clip.h <= 0.0 {
        return;
    }
    for rl in lines {
        if rl.rows.is_empty() {
            continue;
        }
        let line_pt = crate::tab_content::line_font_size(base_font, rl.scale);
        let row_scale = line_pt * font_scale;
        let row_h_px = line_factor * row_scale;
        let font_px = line_pt * scale;
        let line_color = if allow_custom_color {
            let custom = if dark_for_line { rl.dark_color.or(rl.color) } else { rl.color };
            custom.map_or(if rl.secondary { secondary_color } else { text_color }, |[r, g, b]| rgb(r, g, b))
        } else if rl.secondary {
            secondary_color
        } else {
            text_color
        };
        let run_color = |r: &crate::tab_layout::Run| {
            if r.highlight {
                crate::tab_bar_order::SEARCH_HIGHLIGHT_FG
            } else if allow_custom_color {
                r.color.map_or(line_color, |[r, g, b]| rgb(r, g, b))
            } else {
                line_color
            }
        };
        for row in &rl.rows {
            let x = area.x + row.rect.x * scale;
            let y = cell_y + row.rect.y * scale + ((row.rect.h * scale - row_h_px) / 2.0).floor();
            let mut run_x = x;
            for (run, w) in &row.runs {
                if run.highlight
                    && let Some(hr) = cut(Rect { x: run_x, y, w: w * scale, h: row_h_px }, clip)
                {
                    frame.quads.push(Quad { rect: hr, color: crate::tab_bar_order::SEARCH_HIGHLIGHT_BG_SRGB });
                }
                if run.underline {
                    let under = (y + (row_h_px + font_px * 0.8) / 2.0).round();
                    frame.quads.push(Quad { rect: Rect { x: run_x, y: under, w: w * scale, h: 1.0 }, color: rgba(run_color(run), 1.0) });
                }
                run_x += w * scale;
            }
            let spans: Vec<Span> = row
                .runs
                .iter()
                .map(|(r, _)| Span {
                    text: r.text.clone(),
                    color: run_color(r),
                    bold: r.bold,
                    italic: r.italic,
                    alt_font: false,
                    icon: false,
                    prose: true,
                    badge: false,
                    toolbelt: false,
                    fake_bold: false,
                    ligatures: 0,
                    mask: 0,
                    font: 0,
                    hdr: false,
                })
                .collect();
            if !spans.is_empty() {
                frame.rows.push(TextRow { x, y, spans: spans.into(), clip, scale: row_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            }
        }
    }
}

/// Draws a collapsed tab group chip's most-urgent member attention icon centered at `(cx, cy)`.
#[allow(clippy::too_many_arguments)]
fn draw_chip_attention(frame: &mut Frame, att: ChipAttention, cx: f32, cy: f32, glyph_color: Rgb, halo_color: Rgb, clip: Rect, scale: f32, font_scale: f32, line: f32) {
    match att {
        ChipAttention::Status(dot) => {
            let d = (TAB_DOT_PT * scale).round();
            let pad = scale.round().max(1.0);
            let x = (cx - d / 2.0).floor();
            let y = (cy - d / 2.0).floor();
            frame.quads.push(Quad { rect: Rect { x: x - pad, y: y - pad, w: d + 2.0 * pad, h: d + 2.0 * pad }, color: rgba(halo_color, 1.0) });
            frame.quads.push(Quad { rect: Rect { x, y, w: d, h: d }, color: rgba(dot, 1.0) });
        }
        ChipAttention::Icon(icon) => {
            let s = TAB_GLYPH_PT * font_scale;
            let em = TAB_GLYPH_PT * scale;
            let x = (cx - em / 2.0).floor();
            let y = (cy - (line * s) / 2.0).floor();
            let span = Span { text: tab_icon_glyph(icon).to_string(), color: glyph_color, bold: false, italic: false, alt_font: false, icon: true, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
            frame.rows.push(TextRow { x, y, spans: vec![span].into(), clip, scale: s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
    }
}

/// Draws a tab's icon in its 16-point box `g` (pixels) at `alpha`, cut to `clip`: a picture as
/// an image (faded pixels under a separate key when not opaque), or the letter icon as a circle
/// 1 point inside the box with the letter bold in the tab's background `back` centered on it
/// (`letter_w` its width in points at `LETTER_PT`).
#[allow(clippy::too_many_arguments)]
fn tab_graphic(frame: &mut Frame, image: &TabImage, g: Rect, alpha: f32, back: Rgb, clip: Rect, scale: f32, font_scale: f32, line: f32, letter_w: f32) {
    if alpha <= 0.0 {
        return;
    }
    let g = Rect { x: g.x.round(), y: g.y.round(), w: g.w.round(), h: g.h.round() };
    match image {
        TabImage::Picture { key, pixels, size } => {
            let Some(rect) = cut(g, clip) else { return };
            let uv = [(rect.x - g.x) / g.w, (rect.y - g.y) / g.h, (rect.x + rect.w - g.x) / g.w, (rect.y + rect.h - g.y) / g.h];
            let level = 255 - (alpha.clamp(0.0, 1.0) * 255.0).round() as usize;
            let pixels = if level == 0 {
                pixels.clone()
            } else {
                std::sync::Arc::new(pixels.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2], (f32::from(p[3]) * alpha).round() as u8]).collect())
            };
            frame.images.push(ImageQuad { rect, uv, key: (*key, level), pixels, size: *size, repeat: false });
        }
        TabImage::Letter { letter, color } => {
            let inset = (LETTER_INSET * scale).round();
            let circle = Rect { x: g.x + inset, y: g.y + inset, w: g.w - 2.0 * inset, h: g.h - 2.0 * inset };
            rounded_box(&mut frame.quads, circle, circle.w / 2.0, rgba(blend(back, *color, alpha), 1.0));
            let s = LETTER_PT * font_scale;
            let x = circle.x + (circle.w - letter_w * scale) / 2.0;
            let y = circle.y + (circle.h - line * s) / 2.0;
            let span = Span { text: letter.clone(), color: back, bold: true, italic: false, alt_font: false, icon: false, prose: true, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
            frame.rows.push(TextRow { x, y, spans: vec![span].into(), clip, scale: s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
    }
}

/// A frame `stroke` pixels thick inside `r`.
fn frame_edges(frame: &mut Frame, r: Rect, stroke: f32, color: Rgb) {
    for edge in [
        Rect { h: stroke, ..r },
        Rect { y: r.y + r.h - stroke, h: stroke, ..r },
        Rect { w: stroke, ..r },
        Rect { x: r.x + r.w - stroke, w: stroke, ..r },
    ] {
        frame.quads.push(Quad { rect: edge, color: rgba(color, 1.0) });
    }
}

/// A run's box less its trailing row on a horizontal bar, or column on a side bar, which the
/// divider owns (`YS:1540-1551`); None when nothing is left.
fn trail(r: Option<Rect>, vertical: bool) -> Option<Rect> {
    let r = r?;
    let r = if vertical { Rect { w: r.w - 1.0, ..r } } else { Rect { h: r.h - 1.0, ..r } };
    (r.w > 0.0 && r.h > 0.0).then_some(r)
}

/// The spinner's turn, 0 to 1: an eighth more at each half-second activity tick.
fn spinner_turn() -> f32 {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    (spinner_step(ms) % 8) as f32 / 8.0
}

/// The spinner's step: one per half second.
pub fn spinner_step(ms_since_epoch: u128) -> u64 {
    (ms_since_epoch / 500) as u64
}

/// The activity spinner: a three-quarter arc of dots around `rect`'s center, fading toward its
/// tail, turned by `turn` (0 to 1).
pub fn spinner(frame: &mut Frame, rect: Rect, turn: f32, color: Rgb, scale: f32) {
    const DOTS: usize = 9;
    let d = (2.0 * scale).round().max(1.0);
    let radius = rect.w.min(rect.h) / 2.0 - d;
    let (cx, cy) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
    for k in 0..DOTS {
        let a = (turn + 0.75 * k as f32 / (DOTS - 1) as f32) * std::f32::consts::TAU;
        let rect = Rect { x: cx + radius * a.cos() - d / 2.0, y: cy + radius * a.sin() - d / 2.0, w: d, h: d };
        frame.quads.push(Quad { rect, color: rgba(color, 0.25 + 0.75 * k as f32 / (DOTS - 1) as f32) });
    }
}

/// Paused indeterminate indicator (`PSMPausedIndicator`, `49936d3a5`): faint track ring with
/// two centered vertical pause bars in warning amber, standing still.
pub fn paused_indicator(frame: &mut Frame, rect: Rect, dark: bool, scale: f32) {
    let color = if dark { rgb(255, 153, 26) } else { rgb(255, 128, 0) };
    const TRACK_DOTS: usize = 12;
    let d = (1.5 * scale).round().max(1.0);
    let radius = rect.w.min(rect.h) / 2.0 - d;
    let (cx, cy) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
    for k in 0..TRACK_DOTS {
        let a = (k as f32 / TRACK_DOTS as f32) * std::f32::consts::TAU;
        let dot = Rect { x: cx + radius * a.cos() - d / 2.0, y: cy + radius * a.sin() - d / 2.0, w: d, h: d };
        frame.quads.push(Quad { rect: dot, color: rgba(color, 0.20) });
    }
    let bar_w = (rect.w * 0.14).round().max((1.5 * scale).round()).max(1.0);
    let bar_h = (rect.h * 0.42).round().max(1.0);
    let gap = (rect.w * 0.12).round().max((1.5 * scale).round()).max(1.0);
    let left = (cx - (2.0 * bar_w + gap) / 2.0).round();
    let top = (cy - bar_h / 2.0).round();
    frame.quads.push(Quad { rect: Rect { x: left, y: top, w: bar_w, h: bar_h }, color: rgba(color, 1.0) });
    frame.quads.push(Quad { rect: Rect { x: left + bar_w + gap, y: top, w: bar_w, h: bar_h }, color: rgba(color, 1.0) });
}

/// The split pane dividers, in the theme's `color` (`App::divider_color`).
pub fn dividers(frame: &mut Frame, dividers: &[Divider], color: Rgb) {
    for d in dividers {
        frame.overlay.push(Quad { rect: d.rect, color: rgba(color, 1.0) });
    }
}

/// The line under the title bar (`chrome::division_visible`): across the window's full
/// width at `top` (under the in-window menu bar when there is one), `height` pixels tall (`chrome::division_height`), above a top status bar.
pub fn division_line(frame: &mut Frame, width: f32, top: f32, height: f32, color: Rgb) {
    let rect = Rect { x: 0.0, y: top, w: width, h: height };
    frame.quads.push(Quad { rect, color: rgba(color, 1.0) });
}

/// A pane's background image: its pieces first, then the pane's default background color
/// over them at `1 - blend` (iTerm2's blend with an opaque window). Cells with the default
/// background then draw nothing, so the veiled image shows; other cells cover it.
pub fn background(frame: &mut Frame, pane: Rect, pieces: &[crate::bgimage::Piece], image: &crate::bgimage::Loaded, bg: Rgb, blend: f32) {
    for (rect, uv, repeat) in pieces {
        frame.backgrounds.push(ImageQuad { rect: *rect, uv: *uv, key: (image.key, 0), pixels: image.rgba.clone(), size: image.size, repeat: *repeat });
    }
    frame.quads.push(Quad { rect: pane, color: rgba(bg, 1.0 - blend.clamp(0.0, 1.0)) });
}

/// iTerm2's announcement bar across the top of a pane: its text, buttons, and close box.
/// The pane's text under the bar is hidden.
/// Draws the bar and returns the box it drew (its hit rectangle).
pub fn info_bar(frame: &mut Frame, bar: &crate::infobar::Bar, l: &crate::infobar::Layout, cell: (f32, f32)) -> Rect {
    // It changes what the frame holds: deferred rows go in first.
    frame.settle();
    let r = l.bar;
    let bottom = r.y + r.h;
    for row in frame.rows.iter_mut() {
        if row.y < bottom && row.y + cell.1 > r.y && row.clip.x < r.x + r.w && row.clip.x + row.clip.w > r.x {
            // A row that reaches below the bar keeps that part; one wholly under it goes.
            let end = row.clip.y + row.clip.h;
            if row.y + cell.1 > bottom && end > bottom {
                let top = row.clip.y.max(bottom);
                row.clip = Rect { y: top, h: end - top, ..row.clip };
            } else {
                row.clip.w = 0.0;
            }
        }
    }
    cut_quads(frame, r);
    cut_glyphs(frame, r);
    frame.quads.push(Quad { rect: r, color: rgba(NOTE_BG, 1.0) });
    let span = |text: String| Span { text, color: LABEL_TEXT, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    // The text runs to the first button, or the whole width when the buttons sit below it,
    // wrapped as the layout says.
    for (i, line) in l.lines.iter().enumerate() {
        let y = r.y + 4.0 + i as f32 * cell.1;
        let clip = Rect { y, h: cell.1, ..l.text };
        frame.rows.push(TextRow { x: r.x + cell.0, y, spans: vec![span(line.clone())].into(), clip, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    for (i, b) in l.buttons.iter().enumerate() {
        frame.quads.push(Quad { rect: *b, color: rgba(BAR_BUTTON, 1.0) });
        frame.rows.push(TextRow { x: b.x + cell.0, y: b.y + 2.0, spans: vec![span(bar.label(i))].into(), clip: *b, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    frame.rows.push(TextRow { x: l.close.x + cell.0 / 2.0, y: r.y + 4.0, spans: vec![span("x".into())].into(), clip: l.close, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    r
}

/// The status bar's own colors when the layout sets none: the tab bar's background (no
/// macOS vibrancy on Windows), its text color (iTerm2's `labelColor`), and the edge
/// separator's line (the system separator color).
pub const STATUS_BAR_BG: Rgb = TAB_BAR;
pub const STATUS_BAR_TEXT: Rgb = TAB_TEXT;
pub const STATUS_BAR_EDGE: Rgb = DIVIDER;

/// One component's text on a status bar: where it starts, what it says, its color, its
/// size against the terminal font, and the component's own room (it is cut there).
pub struct BarText {
    pub x: f32,
    pub text: String,
    pub color: Rgb,
    pub scale: f32,
    pub clip: Rect,
    /// Drawn with the icon font (a component's Segoe Fluent Icons glyph).
    pub icon: bool,
    /// Pixels below the centered line (`statusBarComponentVerticalOffset`).
    pub dy: f32,
}

/// What a status bar shows, already placed in window pixels (`iTermStatusBarView`).
pub struct StatusBarDraw<'a> {
    pub rect: Rect,
    /// A bar in a pane's title bar: the title bar has painted the background and the edge.
    pub bare: bool,
    pub background: (Rgb, f32),
    /// Component background bands: from x, to x, color.
    pub bands: &'a [(f32, f32, Rgb, f32)],
    /// Separator lines' x; drawn only with a color.
    pub separators: &'a [f32],
    pub separator_color: Option<(Rgb, f32)>,
    /// Plain boxes over the bands (a field's border, the progress track): rect, color,
    /// alpha.
    pub boxes: &'a [(Rect, Rgb, f32)],
    /// Button faces (Call Script Function): rounded boxes, with the corner radius.
    pub buttons: &'a [(Rect, Rgb, f32, f32)],
    pub texts: &'a [BarText],
    /// The line between the bar and the terminal ("Draw separator between status bar and
    /// terminal"), already placed.
    pub edge: Option<Rect>,
    /// One point in pixels (the window's scale).
    pub scale: f32,
}

/// A rounded box as quads, one per pixel row inside each corner (a circle's inset there)
/// and one for the middle.
pub fn rounded_box(quads: &mut Vec<Quad>, r: Rect, radius: f32, color: [f32; 4]) {
    let rr = radius.round().clamp(0.0, (r.w / 2.0).min(r.h / 2.0).floor());
    let rows = rr as usize;
    for k in 0..rows {
        let d = rr - k as f32 - 0.5;
        let inset = (rr - (rr * rr - d * d).max(0.0).sqrt()).round();
        let w = r.w - 2.0 * inset;
        for y in [r.y + k as f32, r.y + r.h - 1.0 - k as f32] {
            quads.push(Quad { rect: Rect { x: r.x + inset, y, w, h: 1.0 }, color });
        }
    }
    let h = r.h - 2.0 * rr;
    if h > 0.0 {
        quads.push(Quad { rect: Rect { y: r.y + rr, h, ..r }, color });
    }
}

/// A pane's title bar to draw (`SessionTitleView`): where its parts sit, its colors, the
/// title, and whether the label shows (not while a status bar sits in the bar).
pub struct TitleBar<'a> {
    pub geometry: crate::pane_title::Geometry,
    pub look: crate::pane_title::Look,
    pub text: &'a str,
    pub show_label: bool,
    /// `HTMLTabTitles`: the label's `<b>`, `<i>`, `<u>` and font tags style it, as in the tab bar.
    pub html: bool,
}

/// Glyph size against a part's box (12 of the tab bar's 17 point close box).
const TITLE_GLYPH: f32 = 12.0 / 17.0;

/// A title bar: its background and (outside Minimal) the 1 point line, then the label, the
/// close, menu and lock glyphs. The background goes in `quads` so a status bar in the bar draws
/// over it; every row is clipped to its part. `Span` has no alpha, so each text color is
/// pre-blended into the background. `cell` is the terminal cell in pixels.
pub fn pane_title_bar(frame: &mut Frame, bar: &TitleBar, cell: (f32, f32)) {
    let (g, look) = (&bar.geometry, &bar.look);
    let back = look.background;
    // A see-through Minimal bar (P11) is premultiplied like the pane's margins; an opaque one is as before.
    let color = if look.background_alpha < 1.0 { crate::transparency::premultiplied([back.r, back.g, back.b], look.background_alpha) } else { rgba(back, 1.0) };
    frame.quads.push(Quad { rect: g.bar, color });
    if let Some((c, a)) = look.line {
        frame.quads.push(Quad { rect: g.line, color: rgba(c, a) });
    }
    let text = blend(back, look.text.0, look.text.1);
    let menu = blend(back, look.menu.0, look.menu.1);
    let span = |text: String, color: Rgb, icon: bool| Span { text, color, bold: false, italic: false, alt_font: false, icon, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    // The usable height centers the label above the line.
    let usable = if look.line.is_some() { g.line.y - g.bar.y } else { g.bar.h };
    if bar.show_label && g.label.w > 0.0 && cell.0 > 0.0 {
        let y = g.bar.y + ((usable - cell.1) / 2.0).floor();
        let cells = (g.label.w / cell.0) as usize;
        if bar.html {
            // The runs are parsed once per title (`html_runs_cached`), cut to the room, and each
            // drawn in its style; an underline is a line under its cells.
            let runs = crate::pane_title::html_label(bar.text, cells);
            let mut spans = Vec::new();
            let mut x = g.label.x;
            for r in runs.iter() {
                let w = unicode_width::UnicodeWidthStr::width(r.text.as_str()) as f32 * cell.0;
                let color = r.color.map_or(text, |[r, g, b]| rgb(r, g, b));
                if r.underline {
                    frame.quads.push(Quad { rect: Rect { x, y: y + cell.1 - 2.0, w, h: 1.0 }, color: rgba(color, 1.0) });
                }
                x += w;
                let mut s = span(r.text.clone(), color, false);
                (s.bold, s.italic) = (r.bold, r.italic);
                spans.push(s);
            }
            if !spans.is_empty() {
                frame.rows.push(TextRow { x: g.label.x, y, spans: spans.into(), clip: g.label, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            }
        } else {
            let label = crate::pane_title::fit_label(bar.text, cells);
            if !label.is_empty() {
                frame.rows.push(TextRow { x: g.label.x, y, spans: vec![span(label, text, false)].into(), clip: g.label, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            }
        }
    }
    let mut glyph = |ch: char, r: Rect, color: Rgb| {
        let em = r.h * TITLE_GLYPH;
        let s = em / cell.1.max(1.0);
        let x = r.x + ((r.w - em) / 2.0).floor();
        let y = r.y + ((r.h - cell.1 * s) / 2.0).floor();
        frame.rows.push(TextRow { x, y, spans: vec![span(ch.to_string(), color, true)].into(), clip: r, scale: s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    };
    glyph('\u{E711}', g.close, text);
    glyph('\u{E712}', g.menu, menu);
    if let Some(l) = g.lock {
        glyph('\u{E72E}', l, text);
    }
}

/// A status bar (`SV:151-162`): the background, the component bands, the boxes, the
/// separators (one point wide, three points in from the top and bottom), button faces, the
/// text, and the edge line.
pub fn status_bar(frame: &mut Frame, d: &StatusBarDraw, cell: (f32, f32)) {
    let r = d.rect;
    if !d.bare {
        frame.quads.push(Quad { rect: r, color: rgba(d.background.0, d.background.1) });
    }
    for &(x0, x1, c, a) in d.bands {
        if x1 > x0 {
            frame.quads.push(Quad { rect: Rect { x: x0, y: r.y, w: x1 - x0, h: r.h }, color: rgba(c, a) });
        }
    }
    for &(b, c, a) in d.boxes {
        frame.quads.push(Quad { rect: b, color: rgba(c, a) });
    }
    if let Some((c, a)) = d.separator_color {
        let inset = (3.0 * d.scale).round();
        let w = d.scale.round().max(1.0);
        for &x in d.separators {
            frame.quads.push(Quad { rect: Rect { x, y: r.y + inset, w, h: (r.h - 2.0 * inset).max(0.0) }, color: rgba(c, a) });
        }
    }
    for &(b, c, a, radius) in d.buttons {
        rounded_box(&mut frame.quads, b, radius, rgba(c, a));
    }
    for t in d.texts {
        let line_h = cell.1 * t.scale;
        let y = r.y + ((r.h - line_h) / 2.0).round() + t.dy;
        let span = Span { text: t.text.clone(), color: t.color, bold: false, italic: false, alt_font: false, icon: t.icon, prose: !t.icon, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        frame.rows.push(TextRow { x: t.x, y, spans: vec![span].into(), clip: t.clip, scale: t.scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    if let Some(e) = d.edge.filter(|_| !d.bare) {
        frame.quads.push(Quad { rect: e, color: rgba(STATUS_BAR_EDGE, 1.0) });
    }
}

/// Text already in the frame stops at `r` (a popup drawn over it): each line behind `r`
/// keeps its part left of `r` and gets a copy for its part right of it. `line_h` is a text
/// row's height (rows clip to their whole pane, so their own line decides). A popup's box
/// goes in `popups`, which draw after images and before text.
pub fn cut_out(frame: &mut Frame, r: Rect, line_h: f32) {
    // It changes what the frame holds: deferred rows go in first.
    frame.settle();
    frame.mark_cut();
    let mut extra = Vec::new();
    let heights = &frame.face_heights;
    for row in frame.rows.iter_mut() {
        let c = row.clip;
        let line_h = row_height_in(heights, row, line_h);
        if row.y >= r.y + r.h || row.y + line_h <= r.y || c.y >= r.y + r.h || c.y + c.h <= r.y || c.x >= r.x + r.w || c.x + c.w <= r.x {
            continue;
        }
        let right = r.x + r.w;
        if c.x + c.w > right {
            let mut copy = row.clone();
            copy.clip = Rect { x: right, w: c.x + c.w - right, ..c };
            extra.push(copy);
        }
        row.clip = Rect { w: (r.x - c.x).max(0.0), ..c };
    }
    frame.rows.extend(extra);
    cut_quads(frame, r);
    cut_glyphs(frame, r);
    cut_images(&mut frame.images_over, r);
}

/// A box drawn over the pane's rows: the text of the rows it touches stops where the box
/// starts, and so do those rows' underline and strikethrough strokes (the rule for every surface
/// that cuts text: its strokes go with it, or a program's SGR 4 line draws through the surface).
pub fn cut_rows_from(frame: &mut Frame, r: Rect, line_h: f32) {
    // It changes what the frame holds: deferred rows go in first.
    frame.settle();
    frame.mark_cut();
    // The box itself cuts every stroke under it, rows with text or not (a row of underlined
    // spaces pushes no text row).
    cut_quads(frame, r);
    // And every picture under it, in each layer, as `cut_out` does.
    cut_images(&mut frame.images, r);
    cut_images(&mut frame.images_below, r);
    cut_images(&mut frame.images_over, r);
    let mut bands: Vec<Rect> = Vec::new();
    let heights = &frame.face_heights;
    for row in frame.rows.iter_mut() {
        let h = row_height_in(heights, row, line_h);
        if row.y < r.y + r.h && row.y + h > r.y && row.clip.x + row.clip.w > r.x {
            row.clip.w = (r.x - row.clip.x).max(0.0);
            let band = Rect { x: r.x, y: row.y, w: 1.0e6, h };
            if !bands.iter().any(|b| b.y == band.y) {
                bands.push(band);
            }
        }
    }
    for b in bands {
        cut_quads(frame, b);
    }
    // The glyphs in the rows the box touches stop at its left edge, whole rows like the text.
    trim_glyphs(&mut frame.glyphs, |g| (g.rect.y < r.y + r.h && g.rect.y + g.rect.h > r.y).then_some(Rect { x: r.x, y: g.rect.y, w: 1.0e6, h: g.rect.h }));
}

/// The underline and strikethrough strokes already in the frame stop at `r` (a popup drawn over them): each
/// keeps the parts of it outside `r`. `cut_out` calls this, so every popup trims both.
pub fn cut_quads(frame: &mut Frame, r: Rect) {
    // It changes what the frame holds: deferred rows go in first.
    frame.settle();
    frame.mark_cut();
    for quads in [&mut frame.underlines, &mut frame.strikes, &mut frame.scrollbars] {
        *quads = quads.drain(..).flat_map(|q| outside(q.rect, r).into_iter().map(move |rect| Quad { rect, ..q })).collect();
    }
}

/// Box and block glyphs already in the frame stop at `r` (a popup drawn over them): each keeps the
/// parts of its visible area outside `r`, as `cut_out` does for a row. A glyph wholly under `r`
/// goes; one straddling it keeps a clip narrowed to what is outside (two glyphs when `r` is
/// inside it, as `cut_out` copies a row). Each piece keeps its cell, so its mask is unchanged.
pub fn cut_glyphs(frame: &mut Frame, r: Rect) {
    // It changes what the frame holds: deferred rows go in first.
    frame.settle();
    frame.mark_cut();
    trim_glyphs(&mut frame.glyphs, |_| Some(r));
}

/// Applies a hole to every glyph: `hole` names the part of the frame a glyph must not draw in.
fn trim_glyphs(glyphs: &mut Vec<CellGlyph>, hole: impl Fn(&CellGlyph) -> Option<Rect>) {
    let mut kept = Vec::with_capacity(glyphs.len());
    for g in glyphs.drain(..) {
        let Some(hole) = hole(&g) else {
            kept.push(g);
            continue;
        };
        // What shows of the glyph: its cell inside its clip.
        let (x0, x1) = (g.rect.x.max(g.clip.x), (g.rect.x + g.rect.w).min(g.clip.x + g.clip.w));
        let (y0, y1) = (g.rect.y.max(g.clip.y), (g.rect.y + g.rect.h).min(g.clip.y + g.clip.h));
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let visible = Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
        let parts = outside(visible, hole);
        if parts.len() == 1 && parts[0] == visible {
            kept.push(g);
            continue;
        }
        kept.extend(parts.into_iter().map(|clip| CellGlyph { clip, ..g.clone() }));
    }
    *glyphs = kept;
}

/// Lays `layer` (a flashing tab bar drawn apart) over what the frame has, at opacity
/// `alpha`: its boxes go in `popups` (over the sessions' backgrounds and images) with their
/// alpha scaled, its boxes' own popups and overlay likewise, and its text is blended from
/// `under` (the sessions' background) toward its color by `alpha`. The sessions' text behind
/// `area` is cut out while the bar is at least half opaque, and so is their overlay (which
/// draws after all text: dividers, dimming, cursors, underlines).
pub fn lay_over(frame: &mut Frame, layer: Frame, area: Rect, alpha: f32, under: Rgb, line_h: f32) {
    // It changes what the frame holds: deferred rows go in first.
    frame.settle();
    frame.mark_cut();
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha >= 0.5 {
        cut_out(frame, area, line_h);
        frame.overlay = frame.overlay.drain(..).flat_map(|q| outside(q.rect, area).into_iter().map(move |rect| Quad { rect, ..q })).collect();
        // `cut_out` already trimmed the underlines.
    }
    let faded = |q: Quad| Quad { color: [q.color[0], q.color[1], q.color[2], q.color[3] * alpha], ..q };
    frame.popups.extend(layer.quads.into_iter().chain(layer.popups).map(faded));
    frame.overlay.extend(layer.overlay.into_iter().map(faded));
    frame.scrollbars.extend(layer.scrollbars.into_iter().map(faded));
    frame.underlines.extend(layer.underlines.into_iter().map(faded));
    frame.strikes.extend(layer.strikes.into_iter().map(faded));
    // Pictures keep their full opacity and draw before popups (none in the bar yet).
    frame.images_below.extend(layer.images_below);
    frame.images.extend(layer.images);
    frame.images_over.extend(layer.images_over);
    frame.glyphs.extend(layer.glyphs.into_iter().map(|mut g| {
        g.color = blend(under, g.color, alpha);
        g
    }));
    frame.rows.extend(layer.rows.into_iter().map(|mut row| {
        for s in row.spans.iter_mut() {
            s.color = blend(under, s.color, alpha);
        }
        row
    }));
}

/// Draws a floating pane's 1pt outline border and corner resize handles into `frame` (inside `rect`).
pub fn draw_float_chrome(frame: &mut Frame, rect: Rect, outline_px: f32, border_color: Rgb, scale: f32, active: bool) {
    let t = outline_px.max(1.0);
    let c = rgba(border_color, 1.0);
    // 1pt outline around `rect`.
    for edge in [
        Rect { x: rect.x, y: rect.y, w: rect.w, h: t },
        Rect { x: rect.x, y: rect.y + (rect.h - t).max(0.0), w: rect.w, h: t },
        Rect { x: rect.x, y: rect.y, w: t, h: rect.h },
        Rect { x: rect.x + (rect.w - t).max(0.0), y: rect.y, w: t, h: rect.h },
    ] {
        if edge.w > 0.0 && edge.h > 0.0 {
            frame.overlay.push(Quad { rect: edge, color: c });
        }
    }
    // Corner resize handles on the outline.
    if rect.w >= 16.0 && rect.h >= 16.0 {
        let grip = (6.0 * scale).round().clamp(3.0, (rect.w * 0.25).min(rect.h * 0.25));
        let thick = (t * if active { 2.0 } else { 1.5 }).round().max(t);
        let handle_color = rgba(border_color, if active { 0.9 } else { 0.55 });
        let corners = [
            // Top-left
            Rect { x: rect.x, y: rect.y, w: grip, h: thick },
            Rect { x: rect.x, y: rect.y, w: thick, h: grip },
            // Top-right
            Rect { x: rect.x + rect.w - grip, y: rect.y, w: grip, h: thick },
            Rect { x: rect.x + rect.w - thick, y: rect.y, w: thick, h: grip },
            // Bottom-left
            Rect { x: rect.x, y: rect.y + rect.h - thick, w: grip, h: thick },
            Rect { x: rect.x, y: rect.y + rect.h - grip, w: thick, h: grip },
            // Bottom-right
            Rect { x: rect.x + rect.w - grip, y: rect.y + rect.h - thick, w: grip, h: thick },
            Rect { x: rect.x + rect.w - thick, y: rect.y + rect.h - grip, w: thick, h: grip },
        ];
        for r in corners {
            frame.overlay.push(Quad { rect: r, color: handle_color });
        }
    }
}

/// Draws the centered `COLS×ROWS` size readout inside `rect` while edge-resizing a float.
pub fn draw_float_size_readout(frame: &mut Frame, rect: Rect, cols: u16, rows: u16, cell: (f32, f32), scale: f32, dark: bool) {
    let text = format!("{cols}\u{00d7}{rows}");
    let s = scale.max(1.0);
    let pad_x = 6.0 * s;
    let pad_y = 2.0 * s;
    let tw = text.chars().count() as f32 * cell.0;
    let bw = tw + 2.0 * pad_x;
    let bh = cell.1 + 2.0 * pad_y;
    let bx = (rect.x + (rect.w - bw) / 2.0).round();
    let by = (rect.y + (rect.h - bh) / 2.0).round();
    let box_rect = Rect { x: bx, y: by, w: bw, h: bh };
    let bg = if dark { rgb(30, 30, 34) } else { rgb(245, 245, 248) };
    let fg = if dark { rgb(240, 240, 245) } else { rgb(24, 24, 28) };
    let border = if dark { rgb(95, 95, 105) } else { rgb(175, 175, 185) };
    cut_out(frame, box_rect, cell.1);
    frame.popups.push(Quad { rect: box_rect, color: rgba(bg, 0.9) });
    for side in [
        Rect { h: s, ..box_rect },
        Rect { y: box_rect.y + box_rect.h - s, h: s, ..box_rect },
        Rect { w: s, ..box_rect },
        Rect { x: box_rect.x + box_rect.w - s, w: s, ..box_rect },
    ] {
        frame.popups.push(Quad { rect: side, color: rgba(border, 0.9) });
    }
    let span = Span {
        text,
        color: fg,
        bold: true,
        italic: false,
        alt_font: false,
        icon: false,
        prose: false,
        badge: false,
        toolbelt: false,
        fake_bold: false,
        ligatures: 0,
        mask: 0,
        font: 0,
        hdr: false,
    };
    frame.rows.push(TextRow {
        x: bx + pad_x,
        y: by + pad_y,
        spans: vec![span].into(),
        clip: box_rect,
        scale: 1.0,
        face: crate::render::DEFAULT_FACE,
        gain: 1.0,
    });
}

/// Crops `images` so nothing inside `hole` draws, adjusting UV linearly for any kept pieces.
fn cut_images(images: &mut Vec<ImageQuad>, hole: Rect) {
    let mut kept = Vec::with_capacity(images.len());
    for img in images.drain(..) {
        let parts = outside(img.rect, hole);
        if parts.len() == 1 && parts[0] == img.rect {
            kept.push(img);
            continue;
        }
        let [u0, v0, u1, v1] = img.uv;
        let rw = img.rect.w.max(1e-6);
        let rh = img.rect.h.max(1e-6);
        for p in parts {
            let uv = [
                u0 + (p.x - img.rect.x) / rw * (u1 - u0),
                v0 + (p.y - img.rect.y) / rh * (v1 - v0),
                u0 + (p.x + p.w - img.rect.x) / rw * (u1 - u0),
                v0 + (p.y + p.h - img.rect.y) / rh * (v1 - v0),
            ];
            kept.push(ImageQuad { rect: p, uv, key: img.key, pixels: img.pixels.clone(), size: img.size, repeat: img.repeat });
        }
    }
    *images = kept;
}

/// Crops `images[from..]` so nothing inside `hole` draws.
pub(crate) fn cut_images_from(images: &mut Vec<ImageQuad>, from: usize, hole: Rect) {
    let mut tail = images.split_off(from.min(images.len()));
    cut_images(&mut tail, hole);
    images.extend(tail);
}

/// Trims a quad list to parts outside `hole`.
fn cut_quad_list(quads: &mut Vec<Quad>, hole: Rect) {
    let mut kept = Vec::with_capacity(quads.len());
    for q in quads.drain(..) {
        for rect in outside(q.rect, hole) {
            kept.push(Quad { rect, ..q });
        }
    }
    *quads = kept;
}

/// Composites a floating pane's `layer` (background, text, title bar, border, handles) over `frame`
/// inside `area`, cutting all tiled/lower-float content beneath `area` and adding a drop shadow
/// around `area` (`FloatingPaneOutlineView` shadow). Never called when no visible floats exist.
pub fn lay_float_over(frame: &mut Frame, mut layer: Frame, area: Rect, line_h: f32, scale: f32) {
    frame.settle();
    layer.settle();
    frame.mark_cut();
    cut_out(frame, area, line_h);
    cut_quad_list(&mut frame.overlay, area);
    cut_quad_list(&mut frame.popups, area);
    cut_quad_list(&mut frame.quads, area);
    cut_images(&mut frame.images_below, area);
    cut_images(&mut frame.images, area);
    cut_images(&mut frame.images_over, area);
    cut_images(&mut frame.backgrounds, area);

    // Drop shadow strictly outside `area`, in `overlay` so it shades tiled panes & text underneath.
    let dy = crate::floating::SHADOW_OFFSET_Y_PT * scale;
    let radius = crate::floating::SHADOW_RADIUS_PT * scale;
    for step in 0..3 {
        let spread = (step + 1) as f32 * (radius / 3.0);
        let shadow_rect = Rect {
            x: area.x - spread,
            y: area.y - spread * 0.5 + dy,
            w: area.w + 2.0 * spread,
            h: area.h + 1.5 * spread,
        };
        let alpha = crate::floating::SHADOW_ALPHA * (1.0 - step as f32 / 3.0) * 0.35;
        let color = [0.0, 0.0, 0.0, alpha];
        for r in outside(shadow_rect, area) {
            frame.overlay.push(Quad { rect: r, color });
        }
    }

    frame.backgrounds.extend(layer.backgrounds);
    frame.quads.extend(layer.quads);
    frame.images_below.extend(layer.images_below);
    frame.images.extend(layer.images);
    frame.popups.extend(layer.popups);
    frame.rows.extend(layer.rows);
    frame.glyphs.extend(layer.glyphs);
    frame.images_over.extend(layer.images_over);
    frame.underlines.extend(layer.underlines);
    frame.strikes.extend(layer.strikes);
    frame.scrollbars.extend(layer.scrollbars);
    frame.overlay.extend(layer.overlay);
    for fh in layer.face_heights {
        if !frame.face_heights.contains(&fh) {
            frame.face_heights.push(fh);
        }
    }
}

/// The parts of `r` outside `hole`: `r` itself when they do not meet, else up to four
/// pieces (above, below, then left and right of `hole` within its height); none when `hole`
/// covers `r`.
fn outside(r: Rect, hole: Rect) -> Vec<Rect> {
    let (top, bottom) = (r.y.max(hole.y), (r.y + r.h).min(hole.y + hole.h));
    let (left, right) = (r.x.max(hole.x), (r.x + r.w).min(hole.x + hole.w));
    if top >= bottom || left >= right {
        return vec![r];
    }
    [
        Rect { h: top - r.y, ..r },
        Rect { y: bottom, h: r.y + r.h - bottom, ..r },
        Rect { y: top, w: left - r.x, h: bottom - top, ..r },
        Rect { x: right, y: top, w: r.x + r.w - right, h: bottom - top },
    ]
    .into_iter()
    .filter(|p| p.w > 0.0 && p.h > 0.0)
    .collect()
}

/// The completion list's box, its first shown row and how many rows show (`None` without rows).
pub fn completion_rect(rows: &[String], selected: usize, footer: Option<&str>, at: (f32, f32), bounds: Rect, cell: (f32, f32)) -> Option<(Rect, usize, usize)> {
    const SHOWN: usize = 10;
    if rows.is_empty() {
        return None;
    }
    let first = selected.saturating_sub(SHOWN - 1);
    let shown = rows.len().min(first + SHOWN) - first;
    let widest = rows[first..first + shown].iter().map(|r| r.chars().count()).chain(footer.map(|f| f.chars().count())).max().unwrap_or(10).clamp(10, 60);
    let h = (shown + usize::from(footer.is_some())) as f32 * cell.1 + 4.0;
    let w = (widest + 2) as f32 * cell.0;
    // Below the cursor, or above it when it would not fit; kept inside the pane.
    let mut y = at.1;
    if y + h > bounds.y + bounds.h {
        y = (at.1 - cell.1 - h).max(bounds.y);
    }
    let x = at.0.min(bounds.x + bounds.w - w).max(bounds.x);
    Some((Rect { x, y, w, h }, first, shown))
}

/// The completion list at the cursor (Autocomplete, Auto Command Completion): rows with
/// the chosen one marked, and a footer. `at`: the cell below the cursor's top-left corner.
/// Draws the list and returns the box it drew (None when there is nothing to show).
/// `dark` is the theme's look (`tab_theme::popups_dark`): the dark box of the toast, or the light one.
pub fn completion_list(frame: &mut Frame, rows: &[String], selected: usize, footer: Option<&str>, at: (f32, f32), bounds: Rect, cell: (f32, f32), dark: bool) -> Option<Rect> {
    let (r, first, shown) = completion_rect(rows, selected, footer, at, bounds, cell)?;
    let visible = &rows[first..first + shown];
    let (x, y) = (r.x, r.y);
    let w = r.w;
    cut_out(frame, r, cell.1);
    let (back, ink) = if dark { (STAMP_BG, TAB_TEXT) } else { (NOTE_BG, LABEL_TEXT) };
    // The chosen row keeps the ink readable: white under dark text, a lifted gray under light.
    let chosen = if dark { TAB_ACTIVE } else { BAR_BUTTON };
    frame.popups.push(Quad { rect: r, color: rgba(back, 1.0) });
    let span = |text: String| Span { text, color: ink, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    for (i, text) in visible.iter().enumerate() {
        let ry = y + 2.0 + i as f32 * cell.1;
        if first + i == selected {
            frame.popups.push(Quad { rect: Rect { x, y: ry, w, h: cell.1 }, color: rgba(chosen, 1.0) });
        }
        frame.rows.push(TextRow { x: x + cell.0, y: ry, spans: vec![span(text.clone())].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    if let Some(f) = footer {
        frame.rows.push(TextRow { x: x + cell.0, y: y + 2.0 + visible.len() as f32 * cell.1, spans: vec![span(f.to_string())].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    Some(r)
}

/// The session picker's button (`SessionView.m:1203-1235`): a labelled box centered in the
/// pane, as wide as the label plus padding and never wider than the pane. The box goes in
/// `popups` (text over it stays text), the label in `rows`. Answers the box, which is the
/// button's hit rectangle.
pub fn session_picker_button(frame: &mut Frame, pane: Rect, label: &str, fg: Rgb, bg: Rgb, cell: (f32, f32), scale: f32) -> Rect {
    let (pad, height) = (2.0 * cell.0, cell.1 + 16.0 * scale);
    let w = (label.chars().count() as f32 * cell.0 + 2.0 * pad).min(pane.w);
    let h = height.min(pane.h);
    let r = Rect { x: pane.x + (pane.w - w) / 2.0, y: pane.y + (pane.h - h) / 2.0, w, h };
    cut_out(frame, r, cell.1);
    frame.popups.push(Quad { rect: r, color: rgba(blend(bg, fg, 0.18), 1.0) });
    frame_lines(&mut frame.popups, r, rgba(blend(bg, fg, 0.6), 1.0));
    let span = Span { text: label.to_string(), color: fg, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    frame.rows.push(TextRow { x: r.x + pad.min(r.w / 2.0), y: r.y + (h - cell.1) / 2.0, spans: vec![span].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    r
}

/// The session picker's button in a browser pane's toolbar strip (13x AI browser tools Task 6): the
/// strip is covered (the address field gives way while the pick lasts) and the button is centered
/// in it by `ai_browser::picker_in_toolbar`. Termurion draws it; the page cannot click or hide it.
/// Answers the button's hit rectangle.
pub fn browser_picker_button(frame: &mut Frame, bar: Rect, label: &str, fg: Rgb, bg: Rgb, cell: (f32, f32), scale: f32) -> Rect {
    let pad = 2.0 * cell.0;
    let r = crate::ai_browser::picker_in_toolbar(bar, label.chars().count() as f32 * cell.0, pad);
    cut_out(frame, bar, cell.1);
    frame.popups.push(Quad { rect: bar, color: rgba(blend(bg, fg, 0.08), 1.0) });
    frame.popups.push(Quad { rect: r, color: rgba(blend(bg, fg, 0.18), 1.0) });
    frame_lines(&mut frame.popups, r, rgba(blend(bg, fg, 0.6), 1.0));
    let _ = scale;
    let span = Span { text: label.to_string(), color: fg, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    frame.rows.push(TextRow { x: r.x + pad.min(r.w / 2.0), y: r.y + (r.h - cell.1) / 2.0, spans: vec![span].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    r
}

/// The selected command's buttons (`TV:6832-6917`): one pill per button on view row `row`, each
/// at its first column (`cmdbuttons::columns`) and two cells wide, filled with the text color at
/// a low alpha and holding the button's icon glyph. The pill goes in `popups` (the pane's text
/// under it is cut out first) and the glyph in `rows`. Answers each button's hit rectangle.
pub fn command_buttons(frame: &mut Frame, pane_inner: Rect, cell: (f32, f32), row: usize, buttons: &[(crate::cmdbuttons::Button, usize)], color: Rgb) -> Vec<(crate::cmdbuttons::Button, Rect)> {
    let mut hits = Vec::new();
    for &(button, col) in buttons {
        let r = Rect { x: pane_inner.x + col as f32 * cell.0, y: pane_inner.y + row as f32 * cell.1, w: 2.0 * cell.0, h: cell.1 };
        if r.x < pane_inner.x || r.x + r.w > pane_inner.x + pane_inner.w || r.y + r.h > pane_inner.y + pane_inner.h {
            continue;
        }
        cut_out(frame, r, cell.1);
        frame.popups.push(Quad { rect: r, color: rgba(color, 0.22) });
        frame_lines(&mut frame.popups, r, rgba(color, 0.5));
        let span = Span { text: button.glyph().to_string(), color, bold: false, italic: false, alt_font: false, icon: true, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        frame.rows.push(TextRow { x: r.x + (r.w - cell.0) / 2.0, y: r.y, spans: vec![span].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        hits.push((button, r));
    }
    hits
}

/// The offscreen command line (`TDH:3593-3617`): `band` is filled over the pane's top (the
/// rows, box glyphs and strokes under it are cut out first, so nothing of row 0 shows through),
/// outlined by a 1 pixel line at its top and bottom, and the command's cells on `line` are
/// drawn in it from `text_origin`. The box goes in `popups` and the text in `rows`, never in
/// `overlay`, which draws over text. `colors` is `offscreen::band_colors` (sRGB). `holes` are
/// Termurion's surfaces already drawn over the band's strip (info bar, find bar, indicators): the
/// band is drawn around them, so it is called last.
#[allow(clippy::too_many_arguments)] // a parameter struct would only move the list; callers pass the pieces they already hold
pub fn offscreen_band(frame: &mut Frame, screen: &Screen, band: Rect, text_origin: (f32, f32), cell: (f32, f32), line: i32, colors: ([f32; 4], [f32; 4]), face: u16, holes: &[Rect]) {
    let lin = |c: [f32; 4]| [srgb_to_linear((c[0] * 255.0).round() as u8), srgb_to_linear((c[1] * 255.0).round() as u8), srgb_to_linear((c[2] * 255.0).round() as u8), c[3]];
    // Around Termurion's own surfaces over the pane's top, which keep their pixels.
    let parts = crate::offscreen::band_pieces(band, holes);
    let (top, bottom) = (Rect { h: 1.0, ..band }, Rect { y: band.y + band.h - 1.0, h: 1.0, ..band });
    for part in &parts {
        cut_out(frame, *part, cell.1);
        frame.popups.push(Quad { rect: *part, color: lin(colors.0) });
        for edge in [top, bottom] {
            if let Some(r) = cut(edge, *part) {
                frame.popups.push(Quad { rect: r, color: lin(colors.1) });
            }
        }
    }
    if face != crate::render::DEFAULT_FACE && !frame.face_heights.iter().any(|(f, _)| *f == face) {
        frame.face_heights.push((face, cell.1));
    }
    let grid = screen.term().grid();
    if line < -(grid.history_size() as i32) || line >= grid.screen_lines() as i32 {
        return;
    }
    // The line's cells as the pane draws them: an ASCII run is one piece, any other character
    // its own piece at its cell (fallback fonts are not monospace). Box glyphs stay text here.
    let row = &grid[alacritty_terminal::index::Line(line)];
    let palette = &screen.palette;
    let mut piece: Option<(usize, Vec<Span>)> = None;
    let mut pieces: Vec<(usize, Vec<Span>)> = Vec::new();
    for col in 0..grid.columns() {
        let c = &row[alacritty_terminal::index::Column(col)];
        if c.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        let mut text = crate::styled_copy::cell_char(c).to_string();
        if let Some(extra) = c.zerowidth() {
            text.extend(extra);
        }
        // In the profile's Unicode Normalization form, as the pane draws it (S12, 13o).
        crate::encoding::normalize_in_place(&mut text, screen.normalization);
        let ascii = text.is_ascii();
        let (resolved_fg, resolved_bg) = palette.cell_of(c);
        let fg = if c.flags.contains(Flags::HIDDEN) { resolved_bg } else { resolved_fg };
        let (bold, italic) = (c.flags.contains(Flags::BOLD), c.flags.contains(Flags::ITALIC));
        let span = |text: String| Span { text, color: fg, bold, italic, alt_font: !ascii, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: bold, ligatures: 0, mask: 0, font: 0, hdr: false };
        if !ascii {
            pieces.extend(piece.take());
            pieces.push((col, vec![span(text)]));
            continue;
        }
        let (_, spans) = piece.get_or_insert_with(|| (col, Vec::new()));
        match spans.last_mut() {
            Some(l) if l.color == fg && l.bold == bold && l.italic == italic => l.text.push_str(&text),
            _ => spans.push(span(text)),
        }
    }
    pieces.extend(piece);
    for (col, mut spans) in pieces {
        while spans.last().is_some_and(|s| s.text.trim_end().is_empty()) {
            spans.pop();
        }
        if let Some(l) = spans.last_mut() {
            l.text.truncate(l.text.trim_end().len());
        }
        if spans.is_empty() {
            continue;
        }
        for part in &parts {
            frame.rows.push(TextRow { x: text_origin.0 + col as f32 * cell.0, y: text_origin.1, spans: spans.clone().into(), clip: *part, scale: 1.0, face, gain: 1.0 });
        }
    }
}

/// A tab's tooltip (`PT tabView:toolTipForTabViewItem:`): a framed box at `at` (under the
/// pointer) with one text row per line of `text`, moved left and up as far as it must to stay
/// inside `area` (the window).
pub fn tab_tooltip(frame: &mut Frame, text: &str, at: (f32, f32), area: Rect, cell: (f32, f32)) -> Rect {
    let lines: Vec<&str> = text.lines().collect();
    let widest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let (w, h) = ((widest + 2) as f32 * cell.0, lines.len() as f32 * cell.1 + 4.0);
    let x = at.0.min(area.x + area.w - w).max(area.x);
    let y = at.1.min(area.y + area.h - h).max(area.y);
    let r = Rect { x, y, w, h };
    cut_out(frame, r, cell.1);
    frame.popups.push(Quad { rect: r, color: rgba(FIND_BAR, 1.0) });
    frame_lines(&mut frame.popups, r, rgba(DIVIDER, 1.0));
    for (i, line) in lines.iter().enumerate() {
        frame.rows.push(TextRow { x: x + cell.0, y: y + 2.0 + i as f32 * cell.1, spans: vec![plain_span(line.to_string(), TAB_TEXT, false)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    r
}

/// One clipping as the panel draws it: its title and its detail's lines.
pub struct ClipRow {
    pub title: String,
    pub detail: Vec<String>,
}

/// What a Clippings panel shows.
pub struct ClipDraw<'a> {
    pub layout: &'a crate::clippings::Layout,
    pub panel: Rect,
    pub rows: &'a [ClipRow],
    pub selected: &'a [usize],
    pub enabled: crate::clippings::Enabled,
    /// "N/M" while an archive shows, or a hovered button's tooltip.
    pub status: Option<&'a str>,
    /// Where a dragged row would land.
    pub drop_y: Option<f32>,
}

const CLIP_BG: Rgb = rgb(0x25, 0x25, 0x28);
const CLIP_SELECTED: Rgb = rgb(0x2f, 0x5f, 0xa8);
const CLIP_DISABLED: Rgb = rgb(0x5a, 0x5a, 0x5a);

fn clip_span(text: String, color: Rgb, bold: bool, icon: bool) -> Span {
    Span { text, color, bold, italic: false, alt_font: false, icon, prose: !icon, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false }
}

/// The Clippings panel at the right of a session: the rows, the button strip, the status.
pub fn clippings_panel(frame: &mut Frame, d: &ClipDraw, cell: (f32, f32), scale: f32) {
    use crate::clippings::Button;
    let l = d.layout;
    frame.quads.push(Quad { rect: d.panel, color: rgba(CLIP_BG, 1.0) });
    frame.quads.push(Quad { rect: Rect { w: 1.0, ..d.panel }, color: rgba(DIVIDER, 1.0) });
    let pad = 6.0 * scale;
    for (i, (row, r)) in d.rows.iter().zip(&l.rows).enumerate() {
        if r.y >= l.list.y + l.list.h || r.y + r.h <= l.list.y {
            continue;
        }
        let top = r.y.max(l.list.y);
        let clip = Rect { x: r.x, y: top, w: r.w, h: (r.y + r.h).min(l.list.y + l.list.h) - top };
        if d.selected.contains(&i) {
            frame.quads.push(Quad { rect: clip, color: rgba(CLIP_SELECTED, 1.0) });
        }
        let line_y = r.y + r.h - 1.0;
        if line_y >= l.list.y && line_y < l.list.y + l.list.h {
            frame.quads.push(Quad { rect: Rect { x: r.x, y: line_y, w: r.w, h: 1.0 }, color: rgba(DIVIDER, 0.6) });
        }
        let x = r.x + 10.0 * scale;
        frame.rows.push(TextRow { x, y: r.y + pad, spans: vec![clip_span(row.title.clone(), TAB_TEXT, true, false)].into(), clip, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        for (k, line) in row.detail.iter().enumerate() {
            let y = r.y + pad + cell.1 + 2.0 * scale + k as f32 * cell.1;
            frame.rows.push(TextRow { x, y, spans: vec![clip_span(line.clone(), TAB_TEXT_DIM, false, false)].into(), clip, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
    }
    if let Some(y) = d.drop_y {
        frame.quads.push(Quad { rect: Rect { x: l.list.x, y: y - 1.0, w: l.list.w, h: 2.0 }, color: rgba(CLIP_SELECTED, 1.0) });
    }
    let e = d.enabled;
    for (b, r) in &l.buttons {
        let (glyph, on) = match b {
            Button::Add => ('\u{E710}', e.add),
            Button::Remove => ('\u{E738}', e.remove),
            Button::Archive => ('\u{E7B8}', e.archive),
            Button::Send => ('\u{E724}', e.send),
            Button::Copy => ('\u{E8C8}', e.copy),
            Button::Back => ('\u{E76B}', e.back),
            Button::Forward => ('\u{E76C}', e.forward),
            Button::Close => ('\u{E711}', true),
        };
        frame.quads.push(Quad { rect: *r, color: rgba(TAB_ACTIVE, 1.0) });
        let color = if on { TAB_TEXT } else { CLIP_DISABLED };
        frame.rows.push(TextRow { x: r.x + (r.w - cell.0) / 2.0, y: r.y + (r.h - cell.1) / 2.0, spans: vec![clip_span(glyph.to_string(), color, false, true)].into(), clip: *r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    if let Some(text) = d.status {
        let r = l.status;
        frame.rows.push(TextRow { x: r.x, y: r.y + (r.h - cell.1) / 2.0, spans: vec![clip_span(text.to_string(), TAB_TEXT_DIM, false, false)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
}

/// What the inline chat panel shows (Task 9: the toolbar and an empty band). The app fits the
/// title to its rectangle (`inline_chat::truncate_tail`); a hovered button's tip takes the
/// title's place.
pub struct InlineDraw<'a> {
    pub panel: Rect,
    pub layout: &'a crate::inline_chat::ToolbarLayout,
    pub title: &'a str,
    pub hover: Option<crate::inline_chat::Button>,
}

/// The inline chat panel at the right of a session: its toolbar band, the four glyph buttons,
/// the centered title, a separator under the toolbar and a leading hairline.
pub fn inline_chat_panel(frame: &mut Frame, d: &InlineDraw, cell: (f32, f32), scale: f32) {
    use crate::inline_chat::Button;
    let l = d.layout;
    frame.quads.push(Quad { rect: d.panel, color: rgba(CLIP_BG, 1.0) });
    frame.quads.push(Quad { rect: Rect { w: 1.0, ..d.panel }, color: rgba(DIVIDER, 1.0) });
    let band_h = crate::inline_chat::TOOLBAR_H * scale;
    frame.quads.push(Quad { rect: Rect { x: d.panel.x, y: d.panel.y + band_h - 1.0, w: d.panel.w, h: 1.0 }, color: rgba(DIVIDER, 1.0) });
    for (b, r) in [(Button::New, l.new), (Button::Switch, l.switch), (Button::Info, l.info), (Button::Hide, l.hide)] {
        if d.hover == Some(b) {
            frame.quads.push(Quad { rect: r, color: rgba(TAB_ACTIVE, 1.0) });
        }
        frame.rows.push(TextRow { x: r.x + (r.w - cell.0) / 2.0, y: r.y + (r.h - cell.1) / 2.0, spans: vec![clip_span(b.glyph().to_string(), TAB_TEXT, false, true)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    let text_w = d.title.chars().count() as f32 * cell.0;
    let t = l.title;
    frame.rows.push(TextRow { x: t.x + ((t.w - text_w) / 2.0).max(0.0), y: t.y + (t.h - cell.1) / 2.0, spans: vec![clip_span(d.title.to_string(), TAB_TEXT, true, false)].into(), clip: t, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
}

/// One conversation row of the inline panel, placed in pixels already: its bubble (zero width for
/// a date or the typing row), its text rectangle (where `lines` start), its buttons as (rectangle,
/// title, the title's width, destructive, enabled) and the copy glyph of each code block.
pub struct InlineRowDraw<'a> {
    pub bubble: Rect,
    pub text: Rect,
    pub user: bool,
    pub lines: &'a [crate::porthole::render::VisualLine],
    /// A date row's label (centered in `text`).
    pub date: Option<&'a str>,
    pub typing: bool,
    pub buttons: Vec<(Rect, &'a str, f32, bool, bool)>,
    pub copies: Vec<Rect>,
    /// Where "Copied" shows, beside the copy glyph of the block just copied.
    pub copied: Option<Rect>,
}

/// The input band: its box, the attach and send glyph rectangles, the editor's lines already
/// laid out (x, y, text), the selection and caret, the placeholder while empty.
pub struct InlineInputDraw<'a> {
    pub rect: Rect,
    pub attach: Rect,
    pub send: Rect,
    pub send_glyph: char,
    pub send_enabled: bool,
    pub clip: Rect,
    pub lines: &'a [(f32, f32, String)],
    pub selection: &'a [Rect],
    pub caret: Option<Rect>,
    pub placeholder: Option<&'a str>,
    pub focused: bool,
    pub text_scale: f32,
}

/// What the inline panel's body shows under its toolbar.
pub struct InlineBodyDraw<'a> {
    /// The conversation's visible area: everything in the rows is cut to it.
    pub area: Rect,
    pub rows: Vec<InlineRowDraw<'a>>,
    /// The line above the input: "Copied" or the pending attachments' names.
    pub strip: Option<(Rect, &'a str)>,
    pub input: InlineInputDraw<'a>,
}

/// The user's bubble color (the accent) and the text on it.
const BUBBLE_USER: Rgb = LIST_SELECTED;

/// The inline panel's conversation and input: bubbles as quads (the person's in the accent color
/// with white text), each row's text by `doc_lines`, buttons as bordered rows with centered titles
/// (destructive in red, disabled at half alpha), the typing row as three dots, the date rows
/// centered, then the input band.
pub fn inline_chat_body(frame: &mut Frame, d: &InlineBodyDraw, cell: (f32, f32), scale: f32) {
    let agent_bubble = blend(CLIP_BG, rgb(128, 128, 128), 0.25);
    for row in &d.rows {
        if row.bubble.w > 0.0
            && let Some(r) = cut(row.bubble, d.area) {
                frame.quads.push(Quad { rect: r, color: rgba(if row.user { BUBBLE_USER } else { agent_bubble }, 1.0) });
            }
        if let Some(label) = row.date {
            if let Some(c) = cut(row.text, d.area) {
                let w = label.chars().count() as f32 * cell.0 * 0.9;
                frame.rows.push(TextRow { x: row.text.x + ((row.text.w - w) / 2.0).max(0.0), y: row.text.y, spans: vec![clip_span(label.to_string(), TAB_TEXT_DIM, false, false)].into(), clip: c, scale: 0.85, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            }
            continue;
        }
        if row.typing {
            let dot = (4.0 * scale).max(3.0);
            let (gap, total) = (dot, dot * 5.0);
            let x0 = row.text.x + (row.text.w - total) / 2.0;
            for i in 0..3 {
                let r = Rect { x: x0 + i as f32 * (dot + gap), y: row.text.y + (row.text.h - dot) / 2.0, w: dot, h: dot };
                if let Some(r) = cut(r, d.area) {
                    frame.quads.push(Quad { rect: r, color: rgba(TAB_TEXT_DIM, 1.0) });
                }
            }
            continue;
        }
        let (fg, back) = if row.user { (rgb(255, 255, 255), BUBBLE_USER) } else { (TAB_TEXT, agent_bubble) };
        let area = cut(row.text, d.area);
        if let Some(area) = area {
            // A rule stops short of the text's right edge by `PORTHOLE_MARGIN`.
            doc_lines(frame, (row.text.x, row.text.y), row.lines, &[], area, (row.text.x, row.text.w + PORTHOLE_MARGIN), back, fg);
        }
        for r in &row.copies {
            if let Some(c) = cut(*r, d.area) {
                frame.quads.push(Quad { rect: c, color: rgba(blend(back, fg, 0.15), 1.0) });
                frame.rows.push(TextRow { x: r.x + (r.w - cell.0) / 2.0, y: r.y + (r.h - cell.1) / 2.0, spans: vec![clip_span(crate::chat_view::COPY_GLYPH.to_string(), fg, false, true)].into(), clip: c, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            }
        }
        if let Some(r) = row.copied
            && let Some(c) = cut(r, d.area) {
                frame.rows.push(TextRow { x: r.x, y: r.y + (r.h - cell.1) / 2.0, spans: vec![clip_span(crate::chat_view::COPIED.to_string(), blend(back, fg, 0.6), false, false)].into(), clip: c, scale: 0.85, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            }
        for (r, title, title_w, destructive, enabled) in &row.buttons {
            let Some(c) = cut(*r, d.area) else { continue };
            let alpha = if *enabled { 1.0 } else { 0.5 };
            let color = if *destructive { rgb(0xff, 0x45, 0x3a) } else { fg };
            // The separator above the button, then its title centered.
            frame.quads.push(Quad { rect: Rect { h: 1.0, ..c }, color: rgba(color, 0.35 * alpha) });
            frame_lines(&mut frame.quads, c, rgba(color, 0.25 * alpha));
            frame.rows.push(TextRow { x: r.x + ((r.w - title_w) / 2.0).max(0.0), y: r.y + (r.h - cell.1) / 2.0, spans: vec![clip_span((*title).to_string(), blend(back, color, alpha), false, false)].into(), clip: c, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
    }
    if let Some((r, text)) = d.strip {
        frame.rows.push(TextRow { x: r.x, y: r.y + (r.h - cell.1) / 2.0, spans: vec![clip_span(text.to_string(), TAB_TEXT_DIM, false, false)].into(), clip: r, scale: 0.85, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    let i = &d.input;
    frame.quads.push(Quad { rect: i.rect, color: rgba(FIELD_BG_DARK, 1.0) });
    frame_lines(&mut frame.quads, i.rect, if i.focused { rgba(LIST_SELECTED, 1.0) } else { rgba(DIVIDER, 1.0) });
    for r in i.selection {
        let r = clip_rect(*r, i.clip);
        if r.w > 0.0 && r.h > 0.0 {
            frame.quads.push(Quad { rect: r, color: rgba(LIST_SELECTED, NOTE_SELECTION_ALPHA) });
        }
    }
    for (x, y, line) in i.lines {
        if !line.is_empty() {
            frame.rows.push(TextRow { x: *x, y: *y, spans: vec![list_span(line.clone(), TAB_TEXT, false, 0)].into(), clip: i.clip, scale: i.text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
    }
    if let (Some(text), true) = (i.placeholder, i.lines.iter().all(|l| l.2.is_empty())) {
        frame.rows.push(TextRow { x: i.clip.x, y: i.clip.y, spans: vec![list_span(text.to_string(), TAB_TEXT_DIM, false, 0)].into(), clip: i.clip, scale: i.text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    if let Some(c) = i.caret.map(|c| clip_rect(c, i.clip)).filter(|c| c.h > 0.0) {
        frame.quads.push(Quad { rect: Rect { w: scale.max(1.0), ..c }, color: rgba(TAB_TEXT, 1.0) });
    }
    for (r, glyph, on) in [(i.attach, '\u{E710}', true), (i.send, i.send_glyph, i.send_enabled)] {
        let color = if on { TAB_TEXT } else { TAB_TEXT_DIM };
        frame.rows.push(TextRow { x: r.x + (r.w - cell.0) / 2.0, y: r.y + (r.h - cell.1) / 2.0, spans: vec![clip_span(glyph.to_string(), color, false, true)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
}

/// A clipping's preview over the terminal: its title and all of its detail that fits.
pub fn clip_preview(frame: &mut Frame, area: Rect, title: &str, lines: &[String], cell: (f32, f32), scale: f32) {
    let w = (700.0 * scale).min(area.w - 2.0 * cell.0).max(cell.0 * 10.0);
    let h = ((lines.len() + 2) as f32 * cell.1 + 16.0 * scale).min(480.0 * scale).min(area.h - cell.1);
    let r = Rect { x: area.x + (area.w - w) / 2.0, y: area.y + (area.h - h) / 2.0, w, h };
    cut_out(frame, r, cell.1);
    frame.popups.push(Quad { rect: r, color: rgba(CLIP_BG, 1.0) });
    let x = r.x + 12.0 * scale;
    let mut y = r.y + 8.0 * scale;
    frame.rows.push(TextRow { x, y, spans: vec![clip_span(title.to_string(), TAB_TEXT, true, false)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    y += cell.1 * 1.5;
    for line in lines {
        if y + cell.1 > r.y + r.h {
            break;
        }
        frame.rows.push(TextRow { x, y, spans: vec![clip_span(line.clone(), TAB_TEXT, false, false)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        y += cell.1;
    }
}

/// What the toolbelt panel shows. The app measures the text (the scene cannot): `titles` are
/// already tail truncated to their title rectangles, with their widths in `title_widths`, and
/// `empty` is `NO_TOOLS` wrapped to the empty label's width, each line with its width.
pub struct BeltDraw<'a> {
    pub layout: &'a crate::toolbelt_layout::BeltLayout,
    pub titles: &'a [&'a str],
    pub dark: bool,
    pub title_widths: &'a [f32],
    pub empty: &'a [(String, f32)],
    /// The rows' text size against the terminal font, for 13 point text.
    pub text_scale: f32,
}

/// The panel's background: iTerm2's sidebar is clear in dark (Termurion has no vibrancy, so a
/// sidebar gray) and white in light.
const BELT_BG_DARK: Rgb = rgb(0x25, 0x25, 0x28);
const BELT_BG_LIGHT: Rgb = rgb(0xff, 0xff, 0xff);
/// Dividers: white 122/255 at alpha 0.25 (`TBV:338`).
const BELT_DIVIDER: Rgb = rgb(122, 122, 122);
const BELT_TEXT_LIGHT: Rgb = rgb(0x1e, 0x1e, 0x1e);
const BELT_ICON_LIGHT: Rgb = rgb(0x6e, 0x6e, 0x6e);
/// The close glyph (Segoe Fluent Icons Cancel) and the hamburger (More).
pub const BELT_CLOSE_GLYPH: char = '\u{E711}';
pub const BELT_MENU_GLYPH: char = '\u{E712}';

fn belt_span(text: String, color: Rgb, icon: bool) -> Span {
    Span { text, color, bold: false, italic: false, alt_font: false, icon, prose: !icon, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false }
}

/// The toolbelt at the right of a window: the background, the dividers between wrappers, each
/// wrapper's close glyph and centered title, the hamburger, and the empty label. Tools draw
/// their own content (`scene::tool_list`) into each wrapper's content rectangle.
pub fn toolbelt(frame: &mut Frame, d: &BeltDraw, cell: (f32, f32), scale: f32) {
    let l = d.layout;
    let _ = scale;
    let bg = if d.dark { BELT_BG_DARK } else { BELT_BG_LIGHT };
    let (text, icon) = if d.dark { (TAB_TEXT, TAB_TEXT_DIM) } else { (BELT_TEXT_LIGHT, BELT_ICON_LIGHT) };
    frame.quads.push(Quad { rect: l.panel, color: rgba(bg, 1.0) });
    for r in &l.dividers {
        frame.quads.push(Quad { rect: *r, color: rgba(BELT_DIVIDER, 0.25) });
    }
    let line_h = cell.1 * d.text_scale;
    // Glyph width: the font's size, a line being 1.2 of it.
    let glyph_w = line_h / 1.2;
    let glyph = |frame: &mut Frame, r: Rect, c: char| {
        frame.rows.push(TextRow { x: r.x + (r.w - glyph_w) / 2.0, y: r.y + (r.h - line_h) / 2.0, spans: vec![belt_span(c.to_string(), icon, true)].into(), clip: r, scale: d.text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    };
    for (i, w) in l.wrappers.iter().enumerate() {
        glyph(frame, w.close, BELT_CLOSE_GLYPH);
        let (Some(title), Some(&width)) = (d.titles.get(i), d.title_widths.get(i)) else { continue };
        let r = w.title;
        if r.w <= 0.0 || title.is_empty() {
            continue;
        }
        let x = r.x + ((r.w - width) / 2.0).max(0.0);
        let clip = Rect { y: w.frame.y, h: w.frame.h.min(r.y - w.frame.y + r.h.max(line_h)), ..r };
        frame.rows.push(TextRow { x, y: r.y + (r.h - line_h) / 2.0, spans: vec![belt_span(title.to_string(), text, false)].into(), clip, scale: d.text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    glyph(frame, l.hamburger, BELT_MENU_GLYPH);
    if let Some(r) = l.empty_label {
        // Centered in the room below the 22 point band, or not at all when it does not fit
        // (`TBV:382-398`).
        let h = d.empty.len() as f32 * line_h;
        if h <= r.h {
            let mut y = r.y + (r.h - h) / 2.0;
            for (line, width) in d.empty {
                let x = r.x + ((r.w - width) / 2.0).max(0.0);
                frame.rows.push(TextRow { x, y, spans: vec![belt_span(line.clone(), text, false)].into(), clip: r, scale: d.text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
                y += line_h;
            }
        }
    }
}

/// One row of a toolbelt tool's list, as the app measured it: `text` and `second` (a smaller
/// second line, Profiles' tags) are already tail truncated to the row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ListRow {
    pub text: String,
    pub second: Option<String>,
    pub bold: bool,
    /// A glyph (icon font) before the text, in its color.
    pub icon: Option<(char, Rgb)>,
    /// Outline depth (Snippets' folders).
    pub depth: usize,
    /// A folder's disclosure glyph, before the icon.
    pub disclosure: Option<char>,
    /// Tag chips on a second line (Snippets): each text and its width at `CHIP_SCALE`.
    pub chips: Vec<(String, f32)>,
    /// Text right-aligned on the first line in the tertiary color, and its width (Session
    /// Status' shortcut).
    pub right: Option<(String, f32)>,
    /// Lines under the first, each one line tall. With `status_color`, the first of them is a
    /// status line in that color at the text's x (no room when it is empty) and the rest are
    /// in the secondary color `lines_indent` further in; without, all are in the text color
    /// at `lines_indent` (Captured Output's wrapped label).
    pub lines: Vec<String>,
    /// Points.
    pub lines_indent: f32,
    /// The text drawn at half strength (a snoozed row); the lead glyphs keep theirs.
    pub dim: bool,
    /// A 1 pixel rule along the row's top (above the first snoozed row).
    pub rule_above: bool,
    pub status_color: Option<Rgb>,
    /// Glyphs (icon font) before the text in their colors, each in its own slot
    /// (`lead_width`): Session Status' snooze, bell and indicator dot.
    pub lead: Vec<(char, Rgb)>,
}

/// Session Status' indicator dot (Segoe Fluent Icons CircleFill), drawn 6 points across in a
/// 10 point slot; every other lead glyph gets a 12 point slot. Each slot has its spacing after
/// it: 4 points after the dot, 3 after the others (`ToolStatusCellView.swift:42-54`).
pub const STATUS_DOT: char = '\u{EA3B}';
const DOT_SLOT: f32 = 10.0;
const DOT_GAP: f32 = 4.0;
const DOT_PT: f32 = 6.0;
const LEAD_SLOT: f32 = 12.0;
const LEAD_GAP: f32 = 3.0;
/// The snooze and bell symbols' size (`SymbolConfiguration(pointSize: 10)`).
const LEAD_PT: f32 = 10.0;

/// The room a row's lead glyphs take before its text, pixels.
pub fn lead_width(lead: &[(char, Rgb)], scale: f32) -> f32 {
    lead.iter().map(|(c, _)| if *c == STATUS_DOT { DOT_SLOT + DOT_GAP } else { LEAD_SLOT + LEAD_GAP }).sum::<f32>() * scale
}

/// The lists' secondary text color (Session Status' detail, and a status without a color of
/// its own).
pub fn list_secondary(dark: bool) -> Rgb {
    if dark { TAB_TEXT_DIM } else { BELT_ICON_LIGHT }
}

/// What a toolbelt tool's list widget shows. The app measures the text (the scene cannot).
pub struct ListDraw<'a> {
    pub layout: &'a crate::tool_list::ListLayout,
    /// The rows that show, from row `first` on (the app builds only those).
    pub rows: &'a [ListRow],
    pub first: usize,
    pub selected: &'a [usize],
    pub dark: bool,
    /// The field's text as shown (its end, when it is wider than the field) and that text's
    /// width, for the caret.
    pub field: Option<(&'a str, f32)>,
    /// The part of the tool that has the keyboard.
    pub focus: Option<crate::tool_list::Focus>,
    /// Buttons drawn dimmed (they do nothing now).
    pub disabled: &'a [crate::tool_list::ToolButton],
    /// The popup's label and whether it is enabled.
    pub popup: Option<(&'a str, bool)>,
    /// The second line's text size against the rows'.
    pub second_scale: f32,
    /// A row drag's drop line, at this y.
    pub drop_y: Option<f32>,
    /// Toggle buttons that are on (Session Status' armed bell and snoozed row), drawn in the
    /// selection color.
    pub lit: &'a [crate::tool_list::ToolButton],
}

/// Snippets' tag chips: white on orange, at 0.8 of the toolbelt font (`TS:677-681`).
pub const CHIP_SCALE: f32 = 0.8;
pub const CHIP_BG: Rgb = rgb(247, 120, 26);
/// The room between two chips, points.
pub const CHIP_GAP: f32 = 4.0;

/// A selected row (17, 108, 214, the brief's selection color).
pub const LIST_SELECTED: Rgb = rgb(17, 108, 214);
const FIELD_BG_DARK: Rgb = rgb(0x1e, 0x1e, 0x1e);
const FIELD_BG_LIGHT: Rgb = rgb(0xf3, 0xf3, 0xf3);
const LIST_DISABLED_DARK: Rgb = rgb(0x5a, 0x5a, 0x5a);
const LIST_DISABLED_LIGHT: Rgb = rgb(0xb4, 0xb4, 0xb4);
/// A row's cell inset (`NSTableView+iTerm.m:65-69`) and an outline level's indent, in points.
pub const LIST_INSET: f32 = 2.0;
pub const LIST_INDENT: f32 = 16.0;
/// The popup's disclosure glyph (Segoe Fluent Icons ChevronDown).
const POPUP_GLYPH: char = '\u{E70D}';

fn list_span(text: String, color: Rgb, bold: bool, font: u8) -> Span {
    // font: 0 the toolbelt font, 1 the prose font, 2 the icon font.
    Span { text, color, bold, italic: false, alt_font: false, icon: font == 2, prose: font == 1, badge: false, toolbelt: font == 0, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false }
}

/// A 1 pixel frame inside `r`.
fn frame_lines(quads: &mut Vec<Quad>, r: Rect, color: [f32; 4]) {
    quads.push(Quad { rect: Rect { h: 1.0, ..r }, color });
    quads.push(Quad { rect: Rect { y: r.y + r.h - 1.0, h: 1.0, ..r }, color });
    quads.push(Quad { rect: Rect { w: 1.0, ..r }, color });
    quads.push(Quad { rect: Rect { x: r.x + r.w - 1.0, w: 1.0, ..r }, color });
}

/// A toolbelt tool's list widget (`tool_list::layout`): the search field with its caret, the
/// visible rows with the selection, the top and bottom buttons, and the popup. `text_scale` is
/// the toolbelt font's size against the terminal font.
pub fn tool_list(frame: &mut Frame, d: &ListDraw, cell: (f32, f32), text_scale: f32, scale: f32) {
    use crate::tool_list::Focus;
    let l = d.layout;
    let (text, dim, disabled, field_bg) = if d.dark { (TAB_TEXT, TAB_TEXT_DIM, LIST_DISABLED_DARK, FIELD_BG_DARK) } else { (BELT_TEXT_LIGHT, BELT_ICON_LIGHT, LIST_DISABLED_LIGHT, FIELD_BG_LIGHT) };
    let line_h = cell.1 * text_scale;
    let glyph_w = line_h / 1.2;
    let inset = LIST_INSET * scale;

    if let (Some(r), Some((shown, width))) = (l.field, d.field) {
        frame.quads.push(Quad { rect: r, color: rgba(field_bg, 1.0) });
        let focused = d.focus == Some(Focus::Field);
        frame_lines(&mut frame.quads, r, if focused { rgba(LIST_SELECTED, 1.0) } else { rgba(DIVIDER, if d.dark { 1.0 } else { 0.4 }) });
        let x = r.x + 4.0 * scale;
        let y = r.y + (r.h - line_h) / 2.0;
        let clip = Rect { x: r.x + 1.0, w: (r.w - 2.0).max(0.0), ..r };
        if !shown.is_empty() {
            frame.rows.push(TextRow { x, y, spans: vec![list_span(shown.to_string(), text, false, 0)].into(), clip, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
        if focused {
            let cx = (x + width).min(r.x + r.w - 2.0);
            frame.quads.push(Quad { rect: Rect { x: cx, y, w: scale.max(1.0), h: line_h }, color: rgba(text, 1.0) });
        }
    }

    let list = l.list;
    for (i, (row, r)) in d.rows.iter().zip(l.rows.iter().skip(d.first)).enumerate() {
        let i = d.first + i;
        if r.y >= list.y + list.h || r.y + r.h <= list.y {
            continue;
        }
        let top = r.y.max(list.y);
        let clip = Rect { x: r.x, y: top, w: r.w, h: (r.y + r.h).min(list.y + list.h) - top };
        let selected = d.selected.contains(&i);
        if selected {
            frame.quads.push(Quad { rect: clip, color: rgba(LIST_SELECTED, 1.0) });
        }
        let (fg, fg2) = if selected { (rgb(0xff, 0xff, 0xff), rgb(0xe6, 0xe6, 0xe6)) } else { (text, dim) };
        let bg = if selected { LIST_SELECTED } else if d.dark { BELT_BG_DARK } else { BELT_BG_LIGHT };
        // Half strength over the row's background (a snoozed row, `setTextAlpha(0.5)`).
        let soft = |c: Rgb| if row.dim { blend(c, bg, 0.5) } else { c };
        let (fg, fg2) = (soft(fg), soft(fg2));
        if row.rule_above {
            frame.quads.push(Quad { rect: Rect { x: r.x, y: r.y, w: r.w, h: 1.0 }, color: rgba(DIVIDER, if d.dark { 1.0 } else { 0.4 }) });
        }
        let mut x = r.x + inset + row.depth as f32 * LIST_INDENT * scale;
        let y = r.y + inset;
        for &(c, color) in &row.lead {
            let color = if selected { rgb(0xff, 0xff, 0xff) } else { color };
            // Each glyph drawn `size` across, centered in its slot on the first line (a line at
            // scale `s` is `cell.1 * s` tall, a glyph `1 / 1.2` of that).
            let (slot, gap, size) = if c == STATUS_DOT { (DOT_SLOT, DOT_GAP, DOT_PT) } else { (LEAD_SLOT, LEAD_GAP, LEAD_PT) };
            let s = size * scale * 1.2 / cell.1.max(1.0);
            let gh = cell.1 * s;
            frame.rows.push(TextRow { x: x + (slot * scale - gh / 1.2) / 2.0, y: y + (line_h - gh) / 2.0, spans: vec![list_span(c.to_string(), color, false, 2)].into(), clip, scale: s, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            x += (slot + gap) * scale;
        }
        if let Some((right, w)) = &row.right {
            // The tertiary color; on the selection, white at 0.7 (`updateShortcutColor`).
            let color = if selected { blend(rgb(0xff, 0xff, 0xff), LIST_SELECTED, 0.3) } else { soft(blend(dim, bg, 0.35)) };
            frame.rows.push(TextRow { x: (r.x + r.w - inset - w).max(x), y, spans: vec![list_span(right.clone(), color, false, 0)].into(), clip, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
        if let Some(c) = row.disclosure {
            frame.rows.push(TextRow { x, y, spans: vec![list_span(c.to_string(), fg2, false, 2)].into(), clip, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            x += glyph_w + 2.0 * scale;
        }
        if let Some((c, color)) = row.icon {
            frame.rows.push(TextRow { x, y, spans: vec![list_span(c.to_string(), if selected { fg } else { color }, false, 2)].into(), clip, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            x += glyph_w + 4.0 * scale;
        }
        frame.rows.push(TextRow { x, y, spans: vec![list_span(row.text.clone(), fg, row.bold, 0)].into(), clip, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        if let Some(second) = &row.second {
            frame.rows.push(TextRow { x, y: y + line_h, spans: vec![list_span(second.clone(), fg2, false, 1)].into(), clip, scale: text_scale * d.second_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
        let mut ly = y + line_h;
        for (k, line) in row.lines.iter().enumerate() {
            let (lx, color) = match row.status_color {
                Some(c) if k == 0 => {
                    if line.is_empty() {
                        continue;
                    }
                    (x, if selected { fg } else { soft(c) })
                }
                Some(_) => (x + row.lines_indent * scale, fg2),
                None => (x + row.lines_indent * scale, fg),
            };
            frame.rows.push(TextRow { x: lx, y: ly, spans: vec![list_span(line.clone(), color, false, 0)].into(), clip, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            ly += line_h;
        }
        let mut cx = x;
        for (tag, w) in &row.chips {
            let chip = Rect { x: cx, y: y + line_h, w: *w, h: line_h * CHIP_SCALE };
            let shown = Rect { w: chip.w.min((clip.x + clip.w - cx).max(0.0)), ..chip };
            frame.quads.push(Quad { rect: shown, color: rgba(CHIP_BG, 1.0) });
            frame.rows.push(TextRow { x: cx, y: chip.y, spans: vec![list_span(tag.clone(), rgb(0xff, 0xff, 0xff), false, 0)].into(), clip, scale: text_scale * CHIP_SCALE, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            cx += w + CHIP_GAP * scale;
        }
    }

    if let Some(y) = d.drop_y.filter(|y| *y >= list.y - 1.0 && *y <= list.y + list.h + 1.0) {
        let h = (2.0 * scale).max(1.0);
        frame.quads.push(Quad { rect: Rect { x: list.x, y: (y - h / 2.0).clamp(list.y, (list.y + list.h - h).max(list.y)), w: list.w, h }, color: rgba(LIST_SELECTED, 1.0) });
    }

    for (b, r) in l.top.iter().chain(&l.buttons) {
        let color = if d.disabled.contains(b) {
            disabled
        } else if d.lit.contains(b) {
            LIST_SELECTED
        } else {
            dim
        };
        frame.rows.push(TextRow { x: r.x + (r.w - glyph_w) / 2.0, y: r.y + (r.h - line_h) / 2.0, spans: vec![list_span(b.glyph().to_string(), color, false, 2)].into(), clip: *r, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }

    if let (Some(r), Some((label, on))) = (l.popup, d.popup) {
        frame.quads.push(Quad { rect: r, color: rgba(field_bg, 1.0) });
        frame_lines(&mut frame.quads, r, rgba(DIVIDER, if d.dark { 1.0 } else { 0.4 }));
        let color = if on { text } else { disabled };
        let y = r.y + (r.h - line_h) / 2.0;
        let glyph_x = r.x + r.w - glyph_w - 6.0 * scale;
        let clip = Rect { w: (glyph_x - r.x).max(0.0), ..r };
        frame.rows.push(TextRow { x: r.x + 6.0 * scale, y, spans: vec![list_span(label.to_string(), color, false, 1)].into(), clip, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        frame.rows.push(TextRow { x: glyph_x, y, spans: vec![list_span(POPUP_GLYPH.to_string(), color, false, 2)].into(), clip: r, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
}

/// What the Notes tool shows (`TN`): the mode control's segments (each rectangle, label and
/// label width; `selected` is lit), the editor's frame with a 1 pixel border, its text lines
/// (x, y and text, already laid out and scrolled), the selection's rectangles, the caret while
/// it has the keyboard, and the scroller's thumb when the text is taller than the editor.
pub struct NoteDraw<'a> {
    pub segments: &'a [(Rect, &'a str, f32)],
    pub selected: usize,
    pub frame: Rect,
    /// The text's room inside the frame: lines, selection and caret are clipped to it.
    pub clip: Rect,
    pub lines: &'a [(f32, f32, String)],
    pub selection: &'a [Rect],
    pub caret: Option<Rect>,
    pub focused: bool,
    pub thumb: Option<Rect>,
    pub dark: bool,
    /// The segments' labels' size against the terminal font (the prose font).
    pub label_scale: f32,
}

/// The Notes selection: the brief's 17, 108, 214 at alpha 0.4.
pub const NOTE_SELECTION_ALPHA: f32 = 0.4;

/// A rectangle clipped to `clip` (zero-sized when outside it).
fn clip_rect(r: Rect, clip: Rect) -> Rect {
    let x = r.x.max(clip.x);
    let y = r.y.max(clip.y);
    let w = ((r.x + r.w).min(clip.x + clip.w) - x).max(0.0);
    let h = ((r.y + r.h).min(clip.y + clip.h) - y).max(0.0);
    Rect { x, y, w, h }
}

/// The Notes tool: the "Global" / "Session" segmented control, then the plain-text editor in
/// the toolbelt font (`NoteDraw`). `text_scale` is the toolbelt font against the terminal's.
pub fn note_editor(frame: &mut Frame, d: &NoteDraw, cell: (f32, f32), text_scale: f32, scale: f32) {
    let (text, field_bg) = if d.dark { (TAB_TEXT, FIELD_BG_DARK) } else { (BELT_TEXT_LIGHT, FIELD_BG_LIGHT) };
    let edge = rgba(DIVIDER, if d.dark { 1.0 } else { 0.4 });
    let label_h = cell.1 * d.label_scale;
    for (i, (r, label, w)) in d.segments.iter().enumerate() {
        let on = i == d.selected;
        frame.quads.push(Quad { rect: *r, color: rgba(if on { LIST_SELECTED } else { field_bg }, 1.0) });
        frame_lines(&mut frame.quads, *r, edge);
        let color = if on { rgb(0xff, 0xff, 0xff) } else { text };
        frame.rows.push(TextRow { x: r.x + ((r.w - w) / 2.0).max(0.0), y: r.y + (r.h - label_h) / 2.0, spans: vec![list_span(label.to_string(), color, false, 1)].into(), clip: *r, scale: d.label_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    frame.quads.push(Quad { rect: d.frame, color: rgba(field_bg, 1.0) });
    frame_lines(&mut frame.quads, d.frame, if d.focused { rgba(LIST_SELECTED, 1.0) } else { edge });
    for r in d.selection {
        let r = clip_rect(*r, d.clip);
        if r.w > 0.0 && r.h > 0.0 {
            frame.quads.push(Quad { rect: r, color: rgba(LIST_SELECTED, NOTE_SELECTION_ALPHA) });
        }
    }
    for (x, y, line) in d.lines {
        if !line.is_empty() {
            frame.rows.push(TextRow { x: *x, y: *y, spans: vec![list_span(line.clone(), text, false, 0)].into(), clip: d.clip, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
    }
    if let Some(c) = d.caret.map(|c| clip_rect(c, d.clip)).filter(|c| c.h > 0.0) {
        frame.quads.push(Quad { rect: Rect { w: scale.max(1.0), ..c }, color: rgba(text, 1.0) });
    }
    if let Some(t) = d.thumb {
        frame.quads.push(Quad { rect: t, color: rgba(TAB_TEXT_DIM, 0.6) });
    }
}

/// What the minimal composer shows (milestone 9l, `MCVC`/`MCXIB`): its panel (rounded, a 1
/// pixel gray border, the session's background), the editor's text lines already laid out,
/// wrapped, scrolled and colored in the pane's font (x, y, colored runs), the selection's
/// rectangles, the caret in the cursor color while it has the keyboard, the close glyph at the
/// top right, and the accessory row: the Help glyph, "AI" (when allowed) and the send tip
/// (x, y). `alpha` is the fade; `under` what the panel fades over (text has no alpha of its
/// own).
pub struct ComposerDraw<'a> {
    pub panel: Rect,
    pub radius: f32,
    pub alpha: f32,
    pub bg: Rgb,
    pub under: Rgb,
    pub fg: Rgb,
    pub clip: Rect,
    pub lines: &'a [(f32, f32, Vec<(String, Rgb, bool)>)],
    pub selection: &'a [Rect],
    pub caret: Option<(Rect, Rgb)>,
    pub close: Rect,
    pub help: Rect,
    pub ai: Option<Rect>,
    pub tip: Option<(f32, f32, &'a str)>,
    /// The AI completion warning left of the tip (`LCXIB:98`).
    pub warning: Option<(f32, f32, &'a str)>,
    /// The Help button's tooltip while the pointer is over it.
    pub tooltip: Option<&'a str>,
    /// The accessory row's text size against the pane's font.
    pub small: f32,
    pub line_h: f32,
    /// The Auto Composer: a plain box with this line (color, height) along its top, and none of
    /// the dropdown's border, buttons or tip.
    pub separator: Option<([f32; 4], f32)>,
    /// Backgrounds behind parts of the text (the Auto Composer's prompt).
    pub backs: &'a [(Rect, Rgb)],
}

/// The composer's gray border (`MCVC:154-156`, `NSColor.grayColor`).
pub const COMPOSER_BORDER: Rgb = rgb(0x80, 0x80, 0x80);
/// The close glyph (Segoe Fluent Icons Cancel) and the Help glyph (Help).
pub const COMPOSER_CLOSE_GLYPH: char = '\u{E711}';
pub const COMPOSER_HELP_GLYPH: char = '\u{E897}';


fn plain_span(text: String, color: Rgb, bold: bool) -> Span {
    Span { text, color, bold, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false }
}

/// The minimal composer over its pane (`ComposerDraw`). The panel is a popup box: the pane's
/// text under it is cut out and the box goes in `popups`, with the selection and the caret on
/// it; its own text rows come after.
/// Draws the composer and returns its panel (None when nothing was drawn).
pub fn composer(frame: &mut Frame, d: &ComposerDraw, cell: (f32, f32)) -> Option<Rect> {
    let a = d.alpha.clamp(0.0, 1.0);
    if a <= 0.0 || d.panel.w <= 2.0 || d.panel.h <= 2.0 {
        return None;
    }
    cut_out(frame, d.panel, d.line_h);
    let inner = Rect { x: d.panel.x + 1.0, y: d.panel.y + 1.0, w: d.panel.w - 2.0, h: d.panel.h - 2.0 };
    match d.separator {
        Some((color, h)) => {
            frame.popups.push(Quad { rect: d.panel, color: rgba(d.bg, a) });
            frame.popups.push(Quad { rect: Rect { h, ..d.panel }, color: [color[0], color[1], color[2], color[3] * a] });
        }
        None => {
            rounded_box(&mut frame.popups, d.panel, d.radius, rgba(COMPOSER_BORDER, a));
            rounded_box(&mut frame.popups, inner, (d.radius - 1.0).max(0.0), rgba(d.bg, a));
        }
    }
    for (r, color) in d.backs {
        let r = clip_rect(*r, d.clip);
        if r.w > 0.0 && r.h > 0.0 {
            frame.popups.push(Quad { rect: r, color: rgba(*color, a) });
        }
    }
    for r in d.selection {
        let r = clip_rect(*r, d.clip);
        if r.w > 0.0 && r.h > 0.0 {
            frame.popups.push(Quad { rect: r, color: rgba(LIST_SELECTED, NOTE_SELECTION_ALPHA * a) });
        }
    }
    if let Some((c, color)) = d.caret {
        let c = clip_rect(c, d.clip);
        if c.h > 0.0 && c.w > 0.0 {
            frame.popups.push(Quad { rect: c, color: rgba(color, a) });
        }
    }
    let under = |c: Rgb| blend(d.under, c, a);
    for (x, y, runs) in d.lines {
        let spans: Vec<Span> = runs.iter().filter(|(t, _, _)| !t.is_empty()).map(|(t, c, b)| plain_span(t.clone(), under(*c), *b)).collect();
        if !spans.is_empty() {
            frame.rows.push(TextRow { x: *x, y: *y, spans: spans.into(), clip: d.clip, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
    }
    if d.separator.is_some() {
        return Some(d.panel);
    }
    let icon = |frame: &mut Frame, r: Rect, glyph: char| {
        let (w, h) = (cell.0, cell.1);
        let span = Span { text: glyph.to_string(), color: under(d.fg), bold: false, italic: false, alt_font: false, icon: true, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        frame.rows.push(TextRow { x: r.x + ((r.w - w) / 2.0).max(0.0), y: r.y + ((r.h - h) / 2.0).max(0.0), spans: vec![span].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    };
    icon(frame, d.close, COMPOSER_CLOSE_GLYPH);
    icon(frame, d.help, COMPOSER_HELP_GLYPH);
    let small_h = cell.1 * d.small;
    if let Some(r) = d.ai {
        let w = 2.0 * cell.0 * d.small;
        frame.rows.push(TextRow { x: r.x + ((r.w - w) / 2.0).max(0.0), y: r.y + ((r.h - small_h) / 2.0).max(0.0), spans: vec![plain_span("AI".into(), under(d.fg), false)].into(), clip: r, scale: d.small, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    if let Some((x, y, text)) = d.warning {
        frame.rows.push(TextRow { x, y, spans: vec![plain_span(text.to_string(), under(TAB_TEXT_DIM), false)].into(), clip: inner, scale: d.small, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    if let Some((x, y, tip)) = d.tip {
        frame.rows.push(TextRow { x, y, spans: vec![plain_span(tip.to_string(), under(TAB_TEXT_DIM), false)].into(), clip: inner, scale: d.small, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    // The tooltip above the Help button, a small box of its own over the text.
    if let Some(t) = d.tooltip {
        let (w, h) = ((t.chars().count() as f32 + 2.0) * cell.0 * d.small, cell.1 * d.small + 6.0);
        let r = Rect { x: d.help.x, y: (d.help.y - h - 2.0).max(d.panel.y), w, h };
        cut_out(frame, r, d.line_h);
        frame.popups.push(Quad { rect: r, color: rgba(FIND_BAR, a) });
        frame_lines(&mut frame.popups, r, rgba(DIVIDER, a));
        frame.rows.push(TextRow { x: r.x + cell.0 * d.small, y: r.y + 3.0, spans: vec![plain_span(t.to_string(), under(TAB_TEXT), false)].into(), clip: r, scale: d.small, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    Some(d.panel)
}

/// What the composer's completion popup shows (`CW:199-274`): rows of (text, the bold typed
/// part's byte range, the kind's glyph), the selected row, the selected item's detail strip,
/// or the "Thinking..." placeholder alone; placed at the caret (`caret`: its x, top and
/// bottom) inside `bounds`.
pub struct ComposerPopupDraw<'a> {
    pub caret: (f32, f32, f32),
    pub bounds: Rect,
    pub rows: &'a [(String, Option<std::ops::Range<usize>>, char)],
    pub selected: Option<usize>,
    pub detail: Option<&'a str>,
    pub placeholder: Option<&'a str>,
    pub dark: bool,
    pub scale: f32,
}

/// The popup's sizes in points (`CW`): a row and the space between rows, the width's range,
/// the most height it takes, the detail strip, the corner radius, and how far left of the
/// caret it starts.
pub const POPUP_ROW: f32 = 20.0;
pub const POPUP_SPACING: f32 = 2.0;
pub const POPUP_MIN_W: f32 = 300.0;
pub const POPUP_MAX_W: f32 = 500.0;
pub const POPUP_MAX_H: f32 = 200.0;
pub const POPUP_DETAIL: f32 = 30.0;
pub const POPUP_RADIUS: f32 = 8.0;
pub const POPUP_LEFT: f32 = 24.0;

/// The popup's frame and the first row shown, for drawing and hit tests: below the caret, or
/// above it (2 points up) when it would run past `bounds`' bottom; nudged into `bounds`
/// horizontally. `widest` is the widest row's width in pixels.
pub fn composer_popup_frame(caret: (f32, f32, f32), bounds: Rect, rows: usize, selected: Option<usize>, detail: bool, widest: f32, scale: f32) -> (Rect, usize) {
    let pitch = (POPUP_ROW + POPUP_SPACING) * scale;
    let strip = if detail { POPUP_DETAIL * scale } else { 0.0 };
    let max_rows = (((POPUP_MAX_H * scale - strip) / pitch).floor() as usize).max(1);
    let shown = rows.clamp(1, max_rows);
    let h = shown as f32 * pitch + POPUP_SPACING * scale + strip;
    let w = widest.clamp(POPUP_MIN_W * scale, POPUP_MAX_W * scale);
    let (x, top, bottom) = caret;
    let mut y = bottom;
    if y + h > bounds.y + bounds.h {
        y = top - 2.0 * scale - h;
    }
    let x = (x - POPUP_LEFT * scale).min(bounds.x + bounds.w - w).max(bounds.x);
    let first = selected.map_or(0, |s| s.saturating_sub(shown - 1)).min(rows.saturating_sub(shown));
    (Rect { x, y, w, h }, first)
}

/// Draws the popup (`ComposerPopupDraw`) as a popup box; returns its frame.
pub fn composer_popup(frame: &mut Frame, d: &ComposerPopupDraw, cell: (f32, f32)) -> Rect {
    let scale = d.scale;
    let n = if d.placeholder.is_some() { 1 } else { d.rows.len() };
    let widest = d.rows.iter().map(|(t, _, _)| (t.chars().count() as f32 + 3.0) * cell.0).fold(0.0, f32::max);
    let (r, first) = composer_popup_frame(d.caret, d.bounds, n, d.selected, d.detail.is_some(), widest, scale);
    let (bg, text) = if d.dark { (FIND_BAR, TAB_TEXT) } else { (rgb(0xff, 0xff, 0xff), BELT_TEXT_LIGHT) };
    cut_out(frame, r, cell.1);
    rounded_box(&mut frame.popups, r, POPUP_RADIUS * scale, rgba(DIVIDER, 1.0));
    let inner = Rect { x: r.x + 1.0, y: r.y + 1.0, w: r.w - 2.0, h: r.h - 2.0 };
    rounded_box(&mut frame.popups, inner, (POPUP_RADIUS * scale - 1.0).max(0.0), rgba(bg, 1.0));
    let pitch = (POPUP_ROW + POPUP_SPACING) * scale;
    let row_h = POPUP_ROW * scale;
    let text_y = |ry: f32| ry + ((row_h - cell.1) / 2.0).max(0.0);
    if let Some(p) = d.placeholder {
        let ry = r.y + POPUP_SPACING * scale;
        frame.rows.push(TextRow { x: r.x + 8.0 * scale, y: text_y(ry), spans: vec![plain_span(p.to_string(), TAB_TEXT_DIM, false)].into(), clip: inner, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        return r;
    }
    let strip = if d.detail.is_some() { POPUP_DETAIL * scale } else { 0.0 };
    let list = Rect { h: (inner.h - strip).max(0.0), ..inner };
    for (k, (t, bold, glyph)) in d.rows.iter().enumerate().skip(first) {
        let ry = r.y + POPUP_SPACING * scale + (k - first) as f32 * pitch;
        if ry + row_h > list.y + list.h + 0.5 {
            break;
        }
        let on = d.selected == Some(k);
        let color = if on { rgb(0xff, 0xff, 0xff) } else { text };
        if on {
            let sel = Rect { x: r.x + 4.0 * scale, y: ry, w: r.w - 8.0 * scale, h: row_h };
            rounded_box(&mut frame.popups, sel, 4.0 * scale, rgba(LIST_SELECTED, 1.0));
        }
        let icon = Span { text: glyph.to_string(), color, bold: false, italic: false, alt_font: false, icon: true, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        frame.rows.push(TextRow { x: r.x + 8.0 * scale, y: text_y(ry), spans: vec![icon].into(), clip: list, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        let mut spans = Vec::new();
        match bold.clone().filter(|b| b.end <= t.len() && t.is_char_boundary(b.end)) {
            Some(b) => {
                spans.push(plain_span(t[..b.end].to_string(), color, true));
                spans.push(plain_span(t[b.end..].to_string(), color, false));
            }
            None => spans.push(plain_span(t.clone(), color, false)),
        }
        spans.retain(|s| !s.text.is_empty());
        frame.rows.push(TextRow { x: r.x + 8.0 * scale + 2.0 * cell.0, y: text_y(ry), spans: spans.into(), clip: list, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    if let Some(detail) = d.detail {
        let sy = r.y + r.h - strip;
        frame.popups.push(Quad { rect: Rect { x: inner.x, y: sy, w: inner.w, h: 1.0 }, color: rgba(DIVIDER, 1.0) });
        frame.rows.push(TextRow { x: r.x + 8.0 * scale, y: sy + ((strip - cell.1) / 2.0).max(0.0), spans: vec![plain_span(detail.to_string(), TAB_TEXT_DIM, false)].into(), clip: inner, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    r
}

/// What Codecierge shows (`CG:641-1115`): its label's lines, centered (x, y, text), a button
/// (its rectangle, label, label width) dimmed when disabled, and for the goal and suggestion
/// views the rest of the view. Onboarding has the lines and the button (Get Started or Reveal
/// Setting); the goal view the prompt as the lines, Start as the button and `goal`; the
/// suggestion view End Task as the button and `run`.
pub struct CodeciergeDraw<'a> {
    pub lines: &'a [(f32, f32, String)],
    pub clip: Rect,
    pub button: Rect,
    pub label: &'a str,
    pub label_w: f32,
    pub enabled: bool,
    pub dark: bool,
    pub goal: Option<GoalDraw<'a>>,
    pub run: Option<RunDraw<'a>>,
}

/// A text field of Codecierge: the editor's frame, text, selection and caret (the Notes
/// editor's drawing, no mode control), and the placeholder shown while it is empty (x, y, text).
pub struct FieldDraw<'a> {
    pub edit: NoteDraw<'a>,
    pub placeholder: Option<(f32, f32, &'a str)>,
}

/// The goal view's field and its checkbox: the box, whether it is ticked and enabled, and the
/// label's origin and text.
pub struct GoalDraw<'a> {
    pub field: FieldDraw<'a>,
    pub check: Rect,
    pub checked: bool,
    pub check_enabled: bool,
    pub check_label: (f32, f32, &'a str),
}

/// The suggestion view: the goal line (x, y, text) and the busy spinner's box before it, the
/// transcript (the laid-out markdown, its origin, the room it shows in and the shaded band's
/// left and width), the reply field, and the send button (its box and whether it is enabled).
pub struct RunDraw<'a> {
    pub goal: (f32, f32, &'a str),
    pub spinner: Option<(Rect, u32)>,
    pub lines: &'a [crate::porthole::render::VisualLine],
    pub origin: (f32, f32),
    pub room: Rect,
    pub band: (f32, f32),
    pub busy: bool,
    pub thumb: Option<Rect>,
    pub reply: FieldDraw<'a>,
    pub send: Rect,
    pub send_enabled: bool,
}

/// Codecierge's text color and field background for the theme (the markdown palette's).
pub fn codecierge_colors(dark: bool) -> (Rgb, Rgb) {
    if dark { (TAB_TEXT, FIELD_BG_DARK) } else { (BELT_TEXT_LIGHT, FIELD_BG_LIGHT) }
}

/// The Segoe Fluent Icons Send glyph (the reply's button).
pub const SEND_GLYPH: &str = "\u{E724}";
/// The Segoe Fluent Icons check mark (the ticked box).
const CHECK_GLYPH: &str = "\u{E73E}";

fn codecierge_field(frame: &mut Frame, f: &FieldDraw, cell: (f32, f32), text_scale: f32, scale: f32) {
    note_editor(frame, &f.edit, cell, text_scale, scale);
    if let Some((x, y, t)) = f.placeholder {
        let dim = if f.edit.dark { TAB_TEXT_DIM } else { LIST_DISABLED_LIGHT };
        frame.rows.push(TextRow { x, y, spans: vec![list_span(t.to_string(), dim, false, 0)].into(), clip: f.edit.clip, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
}

/// Codecierge's views, in the prose font at `text_scale`.
pub fn codecierge(frame: &mut Frame, d: &CodeciergeDraw, cell: (f32, f32), text_scale: f32, scale: f32) {
    let (text, disabled, field_bg) = if d.dark { (TAB_TEXT, LIST_DISABLED_DARK, FIELD_BG_DARK) } else { (BELT_TEXT_LIGHT, LIST_DISABLED_LIGHT, FIELD_BG_LIGHT) };
    let line_h = cell.1 * text_scale;
    for (x, y, line) in d.lines {
        frame.rows.push(TextRow { x: *x, y: *y, spans: vec![list_span(line.clone(), text, false, 1)].into(), clip: d.clip, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    if let Some(g) = &d.goal {
        codecierge_field(frame, &g.field, cell, text_scale, scale);
        let edge = rgba(DIVIDER, if d.dark { 1.0 } else { 0.4 });
        frame.quads.push(Quad { rect: g.check, color: rgba(field_bg, 1.0) });
        frame_lines(&mut frame.quads, g.check, if g.check_enabled { edge } else { rgba(disabled, 1.0) });
        if g.checked {
            let span = list_span(CHECK_GLYPH.to_string(), if g.check_enabled { text } else { disabled }, false, 2);
            frame.rows.push(TextRow { x: g.check.x + 1.0, y: g.check.y + (g.check.h - line_h) / 2.0, spans: vec![span].into(), clip: g.check, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
        let (x, y, t) = g.check_label;
        frame.rows.push(TextRow { x, y, spans: vec![list_span(t.to_string(), if g.check_enabled { text } else { disabled }, false, 1)].into(), clip: d.clip, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    if let Some(r) = &d.run {
        let (x, y, t) = r.goal;
        frame.rows.push(TextRow { x, y, spans: vec![list_span(t.to_string(), text, false, 1)].into(), clip: d.clip, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        if let Some((b, phase)) = r.spinner {
            // Eight dots round a circle, one lit, turning with `phase`.
            let dot = (b.w / 6.0).max(1.5);
            let radius = (b.w - dot) / 2.0;
            for i in 0..8u32 {
                let a = i as f32 * std::f32::consts::TAU / 8.0;
                let age = (phase + 8 - i) % 8;
                let alpha = 1.0 - age as f32 / 8.0;
                let (cx, cy) = (b.x + b.w / 2.0 + radius * a.sin(), b.y + b.h / 2.0 - radius * a.cos());
                frame.quads.push(Quad { rect: Rect { x: cx - dot / 2.0, y: cy - dot / 2.0, w: dot, h: dot }, color: rgba(text, alpha.max(0.15)) });
            }
        }
        frame.quads.push(Quad { rect: r.room, color: rgba(field_bg, 1.0) });
        frame_lines(&mut frame.quads, r.room, rgba(DIVIDER, if d.dark { 1.0 } else { 0.4 }));
        let start = frame.rows.len();
        doc_lines(frame, r.origin, r.lines, &[], r.room, r.band, field_bg, text);
        // The document was laid out at `text_scale`: its rows are drawn at it.
        for row in &mut frame.rows[start..] {
            row.scale *= text_scale;
        }
        if r.busy {
            // Dimmed to `codecierge::BUSY_ALPHA` of its color over the background.
            for row in &mut frame.rows[start..] {
                for span in row.spans.iter_mut() {
                    span.color = blend(field_bg, span.color, crate::codecierge::BUSY_ALPHA);
                }
            }
        }
        if let Some(t) = r.thumb {
            frame.quads.push(Quad { rect: t, color: rgba(TAB_TEXT_DIM, 0.6) });
        }
        codecierge_field(frame, &r.reply, cell, text_scale, scale);
        let s = r.send;
        let color = if r.send_enabled { text } else { disabled };
        let span = list_span(SEND_GLYPH.to_string(), color, false, 2);
        frame.rows.push(TextRow { x: s.x + (s.w - line_h) / 2.0, y: s.y + (s.h - line_h) / 2.0, spans: vec![span].into(), clip: s, scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    let b = d.button;
    rounded_box(&mut frame.quads, b, 4.0 * scale, rgba(DIVIDER, if d.dark { 1.0 } else { 0.4 }));
    let inner = Rect { x: b.x + 1.0, y: b.y + 1.0, w: (b.w - 2.0).max(0.0), h: (b.h - 2.0).max(0.0) };
    rounded_box(&mut frame.quads, inner, 3.0 * scale, rgba(field_bg, 1.0));
    let color = if d.enabled { text } else { disabled };
    frame.rows.push(TextRow { x: b.x + ((b.w - d.label_w) / 2.0).max(0.0), y: b.y + (b.h - line_h) / 2.0, spans: vec![list_span(d.label.to_string(), color, false, 1)].into(), clip: clip_rect(b, d.clip), scale: text_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
}

/// Make Screenshot's sign at the pane's top right while the pane shows the frozen copy: a
/// small camera (a body, a lens, and a viewfinder).
pub fn camera_sign(frame: &mut Frame, pane: Rect, cell: (f32, f32)) {
    let (w, h) = (cell.0 * 1.6, cell.1 * 0.8);
    let x = pane.x + pane.w - 2.0 * cell.0 - w;
    let y = pane.y + cell.1 / 2.0;
    let c = rgba(TAB_TEXT, 0.9);
    frame.overlay.push(Quad { rect: Rect { x, y: y + h * 0.2, w, h: h * 0.8 }, color: c });
    frame.overlay.push(Quad { rect: Rect { x: x + w * 0.3, y, w: w * 0.3, h: h * 0.25 }, color: c });
    let l = h * 0.4;
    frame.overlay.push(Quad { rect: Rect { x: x + (w - l) / 2.0, y: y + h * 0.4, w: l, h: l }, color: rgba(TAB_BAR, 1.0) });
}

/// Buffer Input's sign at the pane's top right: two bars, as a pause symbol.
pub fn buffering_sign(frame: &mut Frame, pane: Rect, cell: (f32, f32)) {
    let h = cell.1;
    let w = (cell.0 / 3.0).max(2.0);
    let x = pane.x + pane.w - 2.0 * cell.0;
    for dx in [0.0, w * 2.0] {
        frame.overlay.push(Quad { rect: Rect { x: x + dx, y: pane.y + cell.1 / 2.0, w, h }, color: rgba(TAB_TEXT, 0.9) });
    }
}

/// `TV:1743`: the prompt range (OSC 133 A to B) in blue, the command range (B to C) in green and
/// excluded subranges in red.
pub const PROMPT_RANGE_BLUE: Rgb = rgb(0x40, 0x80, 0xff);
pub const PROMPT_RANGE_GREEN: Rgb = rgb(0x40, 0xd0, 0x40);
pub const PROMPT_RANGE_RED: Rgb = rgb(0xff, 0x40, 0x40);

/// DebugShowPromptMarkRangesInLegacyRenderer: a 1-pixel outline per rect (kind 0 prompt, 1 command,
/// 2 excluded), in `frame.overlay`. No text, so it may sit in the overlay.
pub fn prompt_range_outlines(frame: &mut Frame, rects: &[(Rect, u8)]) {
    for (r, kind) in rects {
        let color = rgba([PROMPT_RANGE_BLUE, PROMPT_RANGE_GREEN, PROMPT_RANGE_RED][(*kind).min(2) as usize], 1.0);
        let (w, h) = (r.w.max(1.0), r.h.max(1.0));
        for rect in [
            Rect { x: r.x, y: r.y, w, h: 1.0 },
            Rect { x: r.x, y: r.y + h - 1.0, w, h: 1.0 },
            Rect { x: r.x, y: r.y, w: 1.0, h },
            Rect { x: r.x + w - 1.0, y: r.y, w: 1.0, h },
        ] {
            frame.overlay.push(Quad { rect, color });
        }
    }
}

/// Cell ranges `(kind, (row, col) start, (row, col) end exclusive)`, rows counted from the top of
/// the view (negative or past `rows`: out of view), as one rect per row in view.
pub fn prompt_span_rects(spans: &[(u8, (i32, usize), (i32, usize))], inner: Rect, cell: (f32, f32), cols: usize, rows: usize) -> Vec<(Rect, u8)> {
    let mut out = Vec::new();
    for &(kind, (r0, c0), (r1, c1)) in spans {
        for row in r0.max(0)..=r1.min(rows as i32 - 1) {
            let from = if row == r0 { c0 } else { 0 };
            let to = if row == r1 { c1 } else { cols };
            if to > from {
                out.push((Rect { x: inner.x + from as f32 * cell.0, y: inner.y + row as f32 * cell.1, w: (to - from) as f32 * cell.0, h: cell.1 }, kind));
            }
        }
    }
    out
}

/// The whole-pane flash (a traditional visual bell, RequestAttention=flash): the pane in the
/// default text color at `alpha` (`bell::flash_alpha`; `PTYTextView.m:6505-6507`).
pub fn pane_flash(frame: &mut Frame, pane: Rect, color: Rgb, alpha: f32) {
    frame.overlay.push(Quad { rect: pane, color: rgba(color, alpha.clamp(0.0, 1.0)) });
}

/// The bell indicator's edge on a dark background (`NSColor lightGrayColor`) and on a light one
/// (`darkGrayColor`), `iTermIndicatorsHelper.m:202-203`.
pub const BELL_EDGE_ON_DARK: Rgb = rgb(170, 170, 170);
pub const BELL_EDGE_ON_LIGHT: Rgb = rgb(85, 85, 85);
/// Segoe Fluent Icons "Ringer".
pub const BELL_GLYPH: char = '\u{EA8F}';

/// The centered bell indicator (`iTermIndicatorsHelper.m:141-203`, `:414-429`): a 26 point
/// rounded square (corner radius a sixth of its side) at the pane's center, black with a light
/// gray edge on a dark background and white with a dark gray one on a light background, the bell
/// glyph on it (22 points tall, centered: `cell` is the pane's cell in pixels, so the glyph's
/// size and advance are known), all at `alpha`. A popup box (it holds text): the text under it is cut out.
pub fn bell_indicator(frame: &mut Frame, pane: Rect, dark_background: bool, alpha: f32, scale: f32, cell: (f32, f32)) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    let side = 26.0 * scale;
    let r = Rect { x: pane.x + (pane.w - side) / 2.0, y: pane.y + (pane.h - side) / 2.0, w: side, h: side };
    let (fill, edge, glyph) = if dark_background { (rgb(0, 0, 0), BELL_EDGE_ON_DARK, rgb(0xff, 0xff, 0xff)) } else { (rgb(0xff, 0xff, 0xff), BELL_EDGE_ON_LIGHT, rgb(0, 0, 0)) };
    // The pane rows are measured by the default line height; a tall line only widens the cut.
    cut_out(frame, r, 20.0 * scale);
    rounded_box(&mut frame.popups, r, side / 6.0, rgba(edge, alpha));
    let inner = Rect { x: r.x + 1.0, y: r.y + 1.0, w: r.w - 2.0, h: r.h - 2.0 };
    rounded_box(&mut frame.popups, inner, (side / 6.0 - 1.0).max(0.0), rgba(fill, alpha));
    // The glyph fades by moving toward the fill (text has no alpha).
    let color = blend(fill, glyph, alpha);
    let span = Span { text: BELL_GLYPH.to_string(), color, bold: false, italic: false, alt_font: false, icon: true, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    // Scaled so its line is 22 points tall; the icon font's glyph is its em wide (the line over
    // 1.2, as the key glyph is sized), not one cell, and it is centered by that width.
    let glyph_scale = if cell.1 > 0.0 { 22.0 * scale / cell.1 } else { 1.0 };
    let (gw, gh) = (cell.1 * glyph_scale / 1.2, cell.1 * glyph_scale);
    frame.rows.push(TextRow { x: r.x + (side - gw) / 2.0, y: r.y + (side - gh) / 2.0, spans: vec![span].into(), clip: r, scale: glyph_scale, face: crate::render::DEFAULT_FACE, gain: 1.0 });
}

/// RequestAttention=fireworks: bursts of colored sparks around `center`, `t` from 0 to 1.
pub fn fireworks(frame: &mut Frame, center: (f32, f32), t: f32, cell: (f32, f32)) {
    const COLORS: [Rgb; 5] = [rgb(0xff, 0x55, 0x55), rgb(0xff, 0xd7, 0x00), rgb(0x55, 0xff, 0x55), rgb(0x55, 0xaa, 0xff), rgb(0xff, 0x77, 0xff)];
    let bursts = [(0.0f32, (0.0f32, 0.0f32)), (0.15, (-4.0, -2.0)), (0.3, (5.0, -3.0))];
    for (k, (start, (dx, dy))) in bursts.iter().enumerate() {
        let local = ((t - start) / (1.0 - start)).clamp(0.0, 1.0);
        if t < *start || local >= 1.0 {
            continue;
        }
        let (cx, cy) = (center.0 + dx * cell.0, center.1 + dy * cell.1);
        let radius = local * 6.0 * cell.0;
        let size = (cell.0 / 2.0).max(2.0);
        let alpha = 1.0 - local;
        for i in 0..12 {
            let a = i as f32 / 12.0 * std::f32::consts::TAU;
            let (x, y) = (cx + a.cos() * radius, cy + a.sin() * radius + local * local * cell.1 * 2.0);
            let color = COLORS[(i + k) % COLORS.len()];
            frame.overlay.push(Quad { rect: Rect { x: x - size / 2.0, y: y - size / 2.0, w: size, h: size }, color: rgba(color, alpha) });
        }
    }
}

/// The toast's box.
pub fn toast_rect(text: &str, area: Rect, cell: (f32, f32)) -> Rect {
    let w = (text.chars().count() as f32 + 4.0) * cell.0;
    Rect { x: area.x + ((area.w - w) / 2.0).max(0.0), y: area.y + area.h - 3.0 * cell.1, w: w.min(area.w), h: cell.1 + 12.0 }
}

/// A short message in a box near the bottom center of `area`: dark, or light when the theme is
/// (iTerm2 49ad0c97e; `dark` is `tab_theme::popups_dark`).
pub fn toast(frame: &mut Frame, text: &str, area: Rect, cell: (f32, f32), dark: bool) -> Rect {
    let r = toast_rect(text, area, cell);
    // Text under the box is cut where the box starts, as under the find bar.
    cut_rows_from(frame, r, cell.1);
    let (back, ink) = if dark { (STAMP_BG, TAB_TEXT) } else { (POPUP_LIGHT_BG, LABEL_TEXT) };
    frame.quads.push(Quad { rect: r, color: rgba(back, 1.0) });
    let span = Span { text: text.to_string(), color: ink, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    frame.rows.push(TextRow { x: r.x + 2.0 * cell.0, y: r.y + 6.0, spans: vec![span].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    r
}

/// The characters of the first-selection notice's longest line.
const COMMAND_INFO_COLUMNS: usize = 52;

/// `text` broken at spaces into lines of at most `width` characters.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(l) if l.chars().count() + 1 + word.chars().count() <= width => {
                l.push(' ');
                l.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

/// The command-selection notice (`showCommandSelectionInfo`): `text` wrapped in a dark box at
/// `at`, then `link` on its own line in the link color. Its box goes in `popups` with the text
/// under it cut out; answers the box and the link's rectangle.
pub fn command_info(frame: &mut Frame, text: &str, link: &str, at: (f32, f32), area: Rect, cell: (f32, f32)) -> (Rect, Rect) {
    let lines = wrap_words(text, COMMAND_INFO_COLUMNS);
    let cols = lines.iter().map(|l| l.chars().count()).chain(std::iter::once(link.chars().count())).max().unwrap_or(0);
    let (w, h) = (((cols + 2) as f32 * cell.0).min(area.w), (lines.len() as f32 + 1.0) * cell.1 + 16.0);
    let r = Rect { x: at.0.min(area.x + area.w - w).max(area.x), y: (at.1 + cell.1).min(area.y + area.h - h).max(area.y), w, h };
    cut_out(frame, r, cell.1);
    frame.popups.push(Quad { rect: r, color: rgba(STAMP_BG, 1.0) });
    let span = |text: &str, color: Rgb| Span { text: text.to_string(), color, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    for (i, l) in lines.iter().enumerate() {
        frame.rows.push(TextRow { x: r.x + cell.0, y: r.y + 8.0 + i as f32 * cell.1, spans: vec![span(l, TAB_TEXT)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    let link_rect = Rect { x: r.x + cell.0, y: r.y + 8.0 + lines.len() as f32 * cell.1, w: link.chars().count() as f32 * cell.0, h: cell.1 };
    frame.rows.push(TextRow { x: link_rect.x, y: link_rect.y, spans: vec![span(link, COMMAND_INFO_LINK)].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    frame.popups.push(Quad { rect: Rect { y: link_rect.y + cell.1 - 2.0, h: 1.0, ..link_rect }, color: rgba(COMMAND_INFO_LINK, 1.0) });
    (r, link_rect)
}

/// The error bar's box.
pub fn banner_rect(area: Rect, cell: (f32, f32)) -> Rect {
    Rect { x: area.x, y: area.y + area.h - cell.1 - 8.0, w: area.w, h: cell.1 + 8.0 }
}

/// The error bar's close box: two cells at the right edge of the first line, as the info bar's.
pub fn banner_close(bar: Rect, cell: (f32, f32)) -> Rect {
    Rect { x: bar.x + bar.w - 2.0 * cell.0, y: bar.y, w: 2.0 * cell.0, h: cell.1 + 8.0 }
}

/// The error bar's text cut into lines that fit `area`'s width in cells (at most six, the last
/// ending in U+2026 when more is left), breaking at a space when the line has one. The close
/// box takes the right two cells.
pub fn banner_lines(text: &str, area_w: f32, cell_w: f32) -> Vec<String> {
    const MAX_LINES: usize = 6;
    let cols = ((area_w / cell_w.max(1.0)) as usize).saturating_sub(3).max(1);
    let mut rest: Vec<char> = text.chars().collect();
    let mut lines = Vec::new();
    while !rest.is_empty() {
        if lines.len() == MAX_LINES {
            let last: &mut String = lines.last_mut().unwrap();
            let keep = last.chars().count().saturating_sub(1);
            *last = last.chars().take(keep).collect::<String>() + "\u{2026}";
            break;
        }
        let take = if rest.len() <= cols { rest.len() } else { rest[..cols].iter().rposition(|c| *c == ' ').filter(|i| *i > cols / 2).map_or(cols, |i| i + 1) };
        let line: String = rest.drain(..take).collect();
        lines.push(line.trim_end().to_string());
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// A line-wrapped error bar along the bottom of `area` (one line for a short text). Its box goes in
/// `quads`, so its text (in `rows`) draws on top.
pub fn banner(frame: &mut Frame, text: &str, area: Rect, cell: (f32, f32)) -> Rect {
    let lines = banner_lines(text, area.w, cell.0);
    let extra = (lines.len() - 1) as f32 * cell.1;
    let one = banner_rect(area, cell);
    let r = Rect { x: one.x, y: one.y - extra, w: one.w, h: one.h + extra };
    // The pane's text and strokes under the bar go, as under every surface.
    cut_out(frame, r, cell.1);
    frame.quads.push(Quad { rect: r, color: rgba(BANNER, 1.0) });
    for (i, line) in lines.into_iter().enumerate() {
        let span = Span { text: line, color: rgb(0xff, 0xff, 0xff), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        frame.rows.push(TextRow { x: r.x + cell.0, y: r.y + 4.0 + i as f32 * cell.1, spans: vec![span].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    }
    // The close x, drawn as the info bar's.
    let close = banner_close(r, cell);
    let x = Span { text: "x".into(), color: rgb(0xff, 0xff, 0xff), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    frame.rows.push(TextRow { x: close.x + cell.0 / 2.0, y: r.y + 4.0, spans: vec![x].into(), clip: close, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    r
}

/// The FPS meter (`iTermMetalPerFrameState.m:2531-2552`): `text` right-aligned on row 0 of the
/// pane's text area, one cell per character, magenta on near black. Its box goes in `popups`
/// with the pane's text under it cut out, so the meter replaces that row's cells there.
pub fn fps_meter(frame: &mut Frame, text: &str, pane_inner: Rect, cell: (f32, f32)) -> Option<Rect> {
    let chars = text.chars().count();
    let w = (chars as f32 * cell.0).min(pane_inner.w);
    let r = Rect { x: pane_inner.x + pane_inner.w - w, y: pane_inner.y, w, h: cell.1 };
    if r.w <= 0.0 {
        return None;
    }
    let to_rgb = |c: [f32; 4]| rgb((c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8);
    cut_out(frame, r, cell.1);
    frame.popups.push(Quad { rect: r, color: rgba(to_rgb(crate::perf_stats::FPS_BG), 1.0) });
    let span = Span { text: text.to_string(), color: to_rgb(crate::perf_stats::FPS_FG), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    frame.rows.push(TextRow { x: r.x, y: r.y, spans: vec![span].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    Some(r)
}

/// The hover URL's box in `pane` for a text of `chars` characters: of the bottom left, bottom
/// right, top left and top right corners, the first that covers the least of `anchor`, the
/// link under the pointer (`SessionView.m:1320-1400`). It floats over the pane and takes no
/// room, so the link stays under the pointer.
pub fn url_preview_rect(chars: usize, pane: Rect, anchor: Rect, cell: (f32, f32)) -> Rect {
    const INSET: f32 = 4.0;
    let w = (chars as f32 * cell.0 + 16.0).min((pane.w - 2.0 * INSET).max(0.0));
    let h = cell.1 + 8.0;
    let (left, right) = (pane.x + INSET, pane.x + pane.w - w - INSET);
    let (top, bottom) = (pane.y + INSET, pane.y + pane.h - h - INSET);
    let covered = |x: f32, y: f32| {
        let ow = ((x + w).min(anchor.x + anchor.w) - x.max(anchor.x)).max(0.0);
        let oh = ((y + h).min(anchor.y + anchor.h) - y.max(anchor.y)).max(0.0);
        ow * oh
    };
    let mut best = (left, bottom);
    for (x, y) in [(right, bottom), (left, top), (right, top)] {
        if covered(x, y) < covered(best.0, best.1) {
            best = (x, y);
        }
    }
    Rect { x: best.0, y: best.1, w, h }
}

/// The hover URL in its box (`url_preview_rect`), cut with U+2026 when the pane is narrower
/// than the text. Its box goes in `popups` with the pane's text under it cut out.
pub fn url_preview(frame: &mut Frame, text: &str, pane: Rect, anchor: Rect, cell: (f32, f32)) -> Rect {
    let cols = (((pane.w - 24.0) / cell.0.max(1.0)) as usize).max(1);
    let shown: String = if text.chars().count() > cols { text.chars().take(cols - 1).chain(std::iter::once('\u{2026}')).collect() } else { text.to_string() };
    let r = url_preview_rect(shown.chars().count(), pane, anchor, cell);
    cut_out(frame, r, cell.1);
    frame.popups.push(Quad { rect: r, color: rgba(STAMP_BG, 1.0) });
    let span = Span { text: shown, color: TAB_TEXT, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
    frame.rows.push(TextRow { x: r.x + 8.0, y: r.y + 4.0, spans: vec![span].into(), clip: r, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
    r
}

#[cfg(test)]
mod broadcast_tests {
    use super::*;

    #[test]
    fn url_preview_takes_the_bottom_left_corner() {
        let pane = Rect { x: 10.0, y: 20.0, w: 400.0, h: 300.0 };
        let far = Rect { x: 10.0, y: 40.0, w: 400.0, h: 16.0 };
        let r = url_preview_rect(10, pane, far, (8.0, 16.0));
        assert_eq!(r, Rect { x: 14.0, y: 20.0 + 300.0 - 24.0 - 4.0, w: 96.0, h: 24.0 });
    }

    #[test]
    fn url_preview_leaves_the_link_under_the_pointer_alone() {
        let pane = Rect { x: 10.0, y: 20.0, w: 400.0, h: 300.0 };
        // The link is on the pane's last rows, full width: both bottom corners would cover it.
        let link = Rect { x: 10.0, y: 290.0, w: 400.0, h: 30.0 };
        let r = url_preview_rect(10, pane, link, (8.0, 16.0));
        assert_eq!((r.x, r.y), (14.0, 24.0), "top left");
        // A link on the left of the last row only: the bottom right corner is free.
        let left = Rect { x: 10.0, y: 290.0, w: 150.0, h: 30.0 };
        let r = url_preview_rect(10, pane, left, (8.0, 16.0));
        assert_eq!((r.x + r.w, r.y + r.h), (406.0, 316.0), "bottom right");
    }

    #[test]
    fn url_preview_draws_a_popup_and_cuts_a_long_url() {
        let pane = Rect { x: 0.0, y: 0.0, w: 200.0, h: 300.0 };
        let mut f = Frame::default();
        let r = url_preview(&mut f, &"x".repeat(100), pane, Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 }, (8.0, 16.0));
        assert_eq!(f.popups.len(), 1);
        assert_eq!(f.popups[0].rect, r);
        assert!(f.quads.is_empty(), "a popup box, so the pane's text under it is cut and its own text shows");
        assert!(r.x >= 4.0 && r.x + r.w <= 196.0, "{r:?} stays inside the pane");
        let text = &f.rows[0].spans[0].text;
        assert!(text.ends_with('\u{2026}') && text.chars().count() as f32 * 8.0 + 16.0 <= r.w, "{text}");
    }

    #[test]
    fn fps_meter_sits_right_aligned_on_row_zero() {
        let mut f = Frame::default();
        let pane = Rect { x: 10.0, y: 20.0, w: 400.0, h: 300.0 };
        let text = " [Frame 7: 63 fps] ";
        fps_meter(&mut f, text, pane, (8.0, 16.0));
        let w = text.chars().count() as f32 * 8.0;
        assert_eq!(f.popups.len(), 1);
        assert_eq!(f.popups[0].rect, Rect { x: 410.0 - w, y: 20.0, w, h: 16.0 });
        assert_eq!((f.rows.len(), f.rows[0].spans[0].color), (1, rgb(255, 0, 255)));
    }

    #[test]
    fn stripe_tile_matches_iterm2() {
        let (n, px) = stripe_tile(1.0);
        assert_eq!((n, px.len()), (80, 80 * 80 * 4));
        let at = |x: usize, y: usize| px[(y * 80 + x) * 4..(y * 80 + x) * 4 + 4].to_vec();
        assert_eq!(at(0, 0), vec![255, 0, 0, 64]);
        assert_eq!(at(39, 0), vec![255, 0, 0, 64]);
        assert_eq!(at(40, 0)[3], 0);
        assert_eq!(at(39, 1)[3], 0, "the band edge moves one pixel left per row: a slash");
        assert_eq!(at(79, 1)[3], 64);
        assert_eq!(stripe_tile(2.0).0, 160, "scaled for the display");
    }

    #[test]
    fn session_indicators_follow_iterm2() {
        use IndicatorKind as K;
        let kinds = |f: IndicatorFacts, d: bool| session_indicators(&f, d).into_iter().map(|(_, k)| k).collect::<Vec<_>>();
        assert_eq!(kinds(IndicatorFacts { maximized: true, ..Default::default() }, false), vec![K::Maximized]);
        assert_eq!(kinds(IndicatorFacts { sends: true, receives: true, ..Default::default() }, false), vec![K::Broadcast]);
        assert_eq!(kinds(IndicatorFacts { receives: true, ..Default::default() }, false), vec![K::Receive]);
        let all = IndicatorFacts { maximized: true, sends: true, receives: true, coprocess: true, alert_next: true, copy_mode: true, debug_logging: true, secure_user: true, secure_forced: true, pinned: true, ai_linked: true, ai_streaming: true, show_remembered: true };
        assert_eq!(kinds(all, false), vec![K::Maximized, K::Broadcast, K::Coprocess, K::Alert, K::CopyMode, K::DebugLogging, K::SecureForced, K::SecureUser, K::Pin, K::AiLinked, K::AiStreaming, K::ShowRemembered]);
        assert!(kinds(all, true).is_empty(), "disableTopRightIndicators hides all");
        let glyphs: Vec<char> = session_indicators(&all, false).into_iter().map(|(g, _)| g).collect();
        assert_eq!(glyphs, vec!['\u{E740}', BROADCAST_GLYPH, COPROCESS_GLYPH, '\u{E890}', '\u{E8C8}', DEBUG_LOGGING_GLYPH, SECURE_KEYBOARD_GLYPH, SECURE_KEYBOARD_GLYPH, PIN_GLYPH, AI_LINKED_GLYPH, AI_STREAMING_GLYPH, '\u{EA8F}']);
        assert_eq!(indicators_secure(false, false, false, false, false, true, false, (true, false)).into_iter().map(|(_, k)| k).collect::<Vec<_>>(), vec![K::SecureUser, K::Pin]);
        assert_eq!(indicator_tip(&[(1u8, Rect { x: 0.0, y: 0.0, w: 9.0, h: 9.0 }, K::SecureUser)], 1.0, 1.0), Some(crate::secure_keyboard::USER_HOVER));
        let ids: Vec<&str> = [K::Maximized, K::Broadcast, K::Receive, K::Alert, K::CopyMode, K::DebugLogging, K::Pin, K::AiLinked, K::AiStreaming, K::ShowRemembered].iter().map(|k| k.identifier()).collect();
        assert_eq!(ids, vec!["kiTermIndicatorMaximized", "kItermIndicatorBroadcastInput", "kItermIndicatorBroadcastInputReceiver", "kiTermIndicatorAlert", "kiTermIndicatorCopyMode", "kiTermIndicatorDebugLogging", "kiTermIndicatorPinned", "kiTermIndicatorAIChatLinked", "kiTermIndicatorAIChatStreaming", "kiTermIndicatorShowRememberedAlerts"]);
        assert_eq!(K::Maximized.help_markdown(), "This is a maximized split pane.");
        assert_eq!(K::Alert.help_markdown(), "Will alert on next mark.");
        assert_eq!(K::ShowRemembered.help_markdown(), "Showing alerts with remembered selections. Disable in Termurion > Suppressed Alerts.");
        assert_eq!(plain_markdown(K::CopyMode.help_markdown()), "In copy mode. See documentation for details.");
        assert_eq!(plain_markdown(K::AiLinked.help_markdown()), "AI Chats can view or control this session.\n * Unlink from AI Chat\n * Reveal AI Chat");
        assert_eq!(plain_markdown("a [b] c [d](e"), "a [b] c [d](e", "malformed links stay as written");
        // The terminal corner keeps its presses: only the AI, pin and bug glyphs are Termurion's there.
        assert!(!K::Maximized.terminal_press() && K::Pin.terminal_press());
    }

    #[test]
    fn indicators_keep_iterm2_order() {
        assert_eq!(indicator_glyphs(true, true, true, false, false, false, false), vec![BROADCAST_GLYPH, COPROCESS_GLYPH]);
        assert_eq!(indicator_glyphs(false, true, false, false, false, false, false), vec![RECEIVE_ONLY_GLYPH]);
        assert_eq!(indicator_glyphs(false, false, true, false, false, false, false), vec![COPROCESS_GLYPH]);
        assert!(indicator_glyphs(false, false, false, false, false, false, false).is_empty());
        // The pin follows the coprocess and comes before the AI glyphs (P2).
        assert_eq!(indicator_glyphs(true, false, true, false, false, true, false), vec![BROADCAST_GLYPH, COPROCESS_GLYPH, PIN_GLYPH]);
        assert_eq!(indicator_glyphs(false, false, false, true, true, true, false), vec![PIN_GLYPH, AI_LINKED_GLYPH, AI_STREAMING_GLYPH]);
        let kinds: Vec<IndicatorKind> = indicators(false, false, false, false, false, true, false).into_iter().map(|(_, k)| k).collect();
        assert_eq!(kinds, vec![IndicatorKind::Pin]);
    }

    /// 13u Task 1 fix 1: hovering the pin shows its text; elsewhere nothing.
    #[test]
    fn pin_hover_follows_the_pointer() {
        let pin = Rect { x: 100.0, y: 10.0, w: 12.0, h: 16.0 };
        let hits = [(7u64, Rect { x: 80.0, y: 10.0, w: 12.0, h: 16.0 }, IndicatorKind::AiLinked), (7, pin, IndicatorKind::Pin)];
        assert_eq!(indicator_tip(&hits, 105.0, 15.0), Some("This Hotkey Window is pinned."));
        assert_eq!(indicator_tip(&hits, 99.0, 15.0), None, "left of the pin");
        assert_eq!(indicator_tip(&hits, 105.0, 40.0), None, "below the pin");
        assert_eq!(indicator_tip(&hits, 85.0, 15.0), None, "another glyph has no text");
        assert_eq!(indicator_tip::<u64>(&[], 105.0, 15.0), None);
    }

    #[test]
    fn indicator_glyphs_follow_iterm2() {
        assert_eq!(indicator_glyphs(true, true, true, true, true, false, false), vec![BROADCAST_GLYPH, COPROCESS_GLYPH, AI_LINKED_GLYPH, AI_STREAMING_GLYPH]);
        assert_eq!(indicator_glyphs(false, false, false, true, false, false, false), vec![AI_LINKED_GLYPH]);
        // Debug logging (`IH:389`): the Bug glyph, right after the coprocess one.
        assert_eq!(DEBUG_LOGGING_GLYPH, '\u{EBE8}');
        assert_eq!(indicator_glyphs(true, false, true, false, false, false, true), vec![BROADCAST_GLYPH, COPROCESS_GLYPH, DEBUG_LOGGING_GLYPH]);
        assert_eq!(indicator_glyphs(false, false, false, false, false, true, true), vec![DEBUG_LOGGING_GLYPH, PIN_GLYPH]);
        let bug = [(1u64, Rect { x: 0.0, y: 0.0, w: 10.0, h: 10.0 }, IndicatorKind::DebugLogging)];
        assert_eq!(indicator_tip(&bug, 5.0, 5.0), Some("Debug logging is enabled."));
        assert_eq!(AI_STREAMING_GLYPH, RECEIVE_ONLY_GLYPH, "iTerm2 uses one symbol for both");
        assert_eq!(AI_LINKED_GLYPH, '\u{E8BD}');
        // Each glyph knows what a press on it means; the streaming glyph is told apart from
        // receive-only by its kind, not its character.
        let kinds: Vec<IndicatorKind> = indicators(false, true, true, true, true, false, false).into_iter().map(|(_, k)| k).collect();
        assert_eq!(kinds, vec![IndicatorKind::Receive, IndicatorKind::Coprocess, IndicatorKind::AiLinked, IndicatorKind::AiStreaming]);
        let hits = top_right_indicators(&mut Frame::default(), Rect { x: 0.0, y: 0.0, w: 400.0, h: 100.0 }, &[BROADCAST_GLYPH, AI_LINKED_GLYPH], rgb(1, 2, 3), (8.0, 16.0));
        assert_eq!(hits.len(), 2);
        assert!(hits[0].x > hits[1].x, "right to left from the corner");
        assert!(hits[0].x + hits[0].w <= 400.0);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn spans_print_like_a_vec() {
        let sp = |t: &str| super::Span { text: t.into(), color: crate::palette::rgb(1, 2, 3), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        let v = vec![sp("ab"), sp("cd")];
        assert_eq!(format!("{:#?}", super::Spans::from(v.clone())), format!("{:#?}", v));
        assert_eq!(format!("{:?}", super::Spans::from(v.clone())), format!("{:?}", v));
    }

    #[test]
    fn spinner_step_matches_the_drawn_turn() {
        for ms in [0u128, 499, 500, 3999, 4000] {
            assert_eq!((super::spinner_step(ms) % 8) as f32 / 8.0, ((ms / 500) % 8) as f32 / 8.0);
        }
    }

    #[test]
    fn the_division_line_sits_under_the_menu_bar_when_there_is_one() {
        let mut f = Frame::default();
        division_line(&mut f, 100.0, 24.0, 1.0, rgb(1, 2, 3));
        assert_eq!(f.quads[0].rect.y, 24.0, "directly under a 24 px bar");
        let mut f = Frame::default();
        division_line(&mut f, 100.0, 0.0, 1.0, rgb(1, 2, 3));
        assert_eq!(f.quads[0].rect.y, 0.0, "at the top with no bar");
    }

    /// (quads, rows, digest) of the porthole frame in `doc_lines_draw_as_the_porthole_did`, taken from `porthole` before `doc_lines` was extracted from it (retaken when `TextRow` gained `face`: the digest reads the rows' Debug text, and the 10 quads and 15 rows are unchanged).
    const GOLDEN: (usize, usize, u64) = (10, 15, 10881690239227710009);

    /// The palette the tab bar had before themes: one flat dark bar, a lighter selected tab, the
    /// two greys for text and no lines. The layout tests below draw with it.
    fn legacy() -> crate::tab_theme::TabPalette {
        use crate::tab_theme::{Fill, TabPalette, TabStyle};
        let clear = Fill { color: TAB_BAR, alpha: 0.0 };
        TabPalette {
            style: TabStyle::Dark,
            resolved: TabStyle::Dark,
            bar: TAB_BAR,
            selected: Fill { color: TAB_ACTIVE, alpha: 1.0 },
            unselected: clear,
            margin: clear,
            text_selected: Fill { color: TAB_TEXT, alpha: 1.0 },
            text_unselected: Fill { color: TAB_TEXT_DIM, alpha: 1.0 },
            between: clear,
            edge: clear,
            top: clear,
            top_selected: clear,
            line_inset: (1.0, 2.0),
            dark_edge_gradient: false,
            attached: true,
            font_pt: 11.0,
            dark_controls: true,
            minimal: None,
            colored_outline: 0.5,
            colored_text_prominence: 0.5,
            hdr_white: None,
        }
    }

    /// A colored tab is filled with its color over its whole cell (no bottom strip), the selected
    /// one is outlined by two strokes, and every tab's text follows the brightness of its own fill.
    #[test]
    fn colored_tab_draws_fill_and_outline() {
        use crate::tab_layout::{self, TabInput};
        use crate::tab_theme::{Fill, Inputs, MinimalKnobs, TabStyle, colored_fill, colored_text, over, palette};
        let red = rgb(255, 0, 0);
        let pal = palette(
            TabStyle::Light,
            &Inputs { system_dark: false, system_high_contrast: false, focused: true, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 2 },
        );
        let looks = vec![TabLook { title: "one".into(), number: 1, color: Some(red), ..TabLook::default() }, TabLook { title: "two".into(), number: 2, ..TabLook::default() }];
        let inputs: Vec<TabInput> = looks
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::build(&inputs, 0, 400.0, 0.0, None, &s, &six);
        let area = Rect { x: 0.0, y: 10.0, w: 400.0, h: 24.0 };
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &pal);
        let px = |r: Rect| Rect { x: area.x + r.x, y: area.y + r.y, w: r.w, h: r.h };
        let (first, second) = (px(bar.cells[0].2), px(bar.cells[1].2));
        let fill = colored_fill(red, true, true);
        assert!(f.quads.iter().any(|q| q.rect == first && q.color == rgba(fill, 1.0)), "the fill over the whole cell");
        assert!(!f.quads.iter().any(|q| q.rect.h == 3.0 && q.rect.y == first.y + first.h - 3.0), "no bottom strip");
        let text_color = |t: &str| f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == t)).map(|r| r.spans[0].color);
        assert_eq!(text_color("one"), Some(over(fill, colored_text(fill, true, 0.5))), "the colored tab's text");
        let back = over(pal.bar, pal.unselected);
        let expect = over(back, Fill { color: rgb(0, 0, 0), alpha: 0.5 });
        assert_eq!(text_color("two"), Some(expect), "an uncolored tab's text at the unselected prominence");
        assert!(!f.quads.iter().any(|q| q.rect == second && q.color == rgba(fill, 1.0)));
    }

    /// The selected tab's outline (`YOS:805-839`): two strokes of the width `clamp(strength, 1, 3)`,
    /// the first outset half a point sideways, drawn after the lines and the edge so none covers
    /// it, each ring's corners drawn once; only with a colored tab, only on the selected tab.
    #[test]
    fn selected_outline_follows_iterm2() {
        use crate::tab_layout::{self, TabInput};
        use crate::tab_theme::{Inputs, MinimalKnobs, TabStyle, palette};
        let inputs = |outline: f32| Inputs { system_dark: false, system_high_contrast: false, focused: true, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: outline, colored_text_prominence: 0.5, tabs: 2 };
        let mut looks = vec![TabLook { title: "one".into(), number: 1, color: Some(rgb(255, 0, 0)), ..TabLook::default() }, TabLook { title: "two".into(), number: 2, ..TabLook::default() }];
        let items: Vec<TabInput> = looks
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::build(&items, 1, 400.0, 0.0, None, &s, &six);
        let area = Rect { x: 0.0, y: 10.0, w: 400.0, h: 24.0 };
        let px = |r: Rect| Rect { x: area.x + r.x, y: area.y + r.y, w: r.w, h: r.h };
        let c = px(bar.cells[1].2);
        let draw = |looks: &[TabLook], outline: f32| {
            let mut f = Frame::default();
            tab_bar(&mut f, looks, 1, &bar, area, 1.0, 0.1, 20.0, true, false, &palette(TabStyle::Light, &inputs(outline)));
            f
        };
        // A ring's four bands, each pixel once: the top and bottom in full, the sides between.
        let ring = |o: Rect, i: Rect| {
            [
                Rect { x: o.x, y: o.y, w: o.w, h: i.y - o.y },
                Rect { x: o.x, y: i.y + i.h, w: o.w, h: o.y + o.h - i.y - i.h },
                Rect { x: o.x, y: i.y, w: i.x - o.x, h: i.h },
                Rect { x: i.x + i.w, y: i.y, w: o.x + o.w - i.x - i.w, h: i.h },
            ]
        };
        let inset = |r: Rect, dx: f32, dy: f32| Rect { x: r.x + dx, y: r.y + dy, w: r.w - 2.0 * dx, h: r.h - 2.0 * dy };
        let (white, black) = (|a: f32| rgba(rgb(255, 255, 255), a), |a: f32| rgba(rgb(0, 0, 0), a));
        // Width 1: the outer ring one pixel outside the cell sideways and level with its top and
        // bottom rows, the inner one just inside it. A bright selected tab: white outside, black inside.
        let f = draw(&looks, 0.5);
        for (band, color) in ring(inset(c, -1.0, 0.0), inset(c, 0.0, 1.0)).into_iter().map(|b| (b, white(0.5))).chain(ring(inset(c, 0.0, 1.0), inset(c, 1.0, 2.0)).into_iter().map(|b| (b, black(0.5)))) {
            assert!(f.quads.iter().any(|q| q.rect == band && q.color == color), "{band:?} {color:?}");
        }
        assert_eq!(f.quads.iter().filter(|q| q.color == white(0.5)).count(), 4, "the outer ring is four bands");
        assert_eq!(f.quads.iter().filter(|q| q.color == black(0.5)).count(), 4, "so is the inner one, and no tab but the selected has one");
        // Drawn after the edge line, whose row it shares.
        let at = |f: &Frame, rect: Rect| f.quads.iter().position(|q| q.rect == rect);
        let edge = f.quads.iter().position(|q| q.color == rgba(rgb(230, 230, 230), 1.0)).unwrap();
        assert!(edge < at(&f, Rect { x: c.x - 1.0, y: c.y + c.h - 1.0, w: c.w + 2.0, h: 1.0 }).unwrap(), "the outline covers the edge line");
        // Width 3: strokes three pixels thick (`YOS:829`).
        let f = draw(&looks, 3.0);
        for (band, color) in ring(inset(c, 0.0, 1.0), inset(c, 3.0, 4.0)).into_iter().map(|b| (b, white(1.0))).chain(ring(inset(c, 3.0, 4.0), inset(c, 6.0, 7.0)).into_iter().map(|b| (b, black(1.0)))) {
            assert!(f.quads.iter().any(|q| q.rect == band && q.color == color), "{band:?} {color:?}");
        }
        // Only with a colored tab: none without one.
        looks[0].color = None;
        let f = draw(&looks, 0.5);
        assert!(!f.quads.iter().any(|q| q.color == white(0.5) || q.color == black(0.5)), "no outline without a colored tab");
    }

    /// A side bar's lines: the selected tab's are drawn first, so the unselected tabs' (which
    /// share the top line's place) end on top (`YOS:1290-1300`).
    #[test]
    fn selected_lines_are_drawn_before_the_unselected() {
        use crate::tab_layout::{self, TabInput};
        use crate::tab_position::TabPosition;
        use crate::tab_theme::{Inputs, MinimalKnobs, TabStyle, palette};
        let inputs = Inputs { system_dark: true, system_high_contrast: false, focused: true, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 3 };
        let looks: Vec<TabLook> = (1..=3).map(|n| TabLook { title: format!("t{n}"), number: n, ..TabLook::default() }).collect();
        let items: Vec<TabInput> = looks
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::Bar { position: TabPosition::Left, ..tab_layout::build_vertical(&items, 150.0, 200.0, 0.0, None, &s, &six) };
        let area = Rect { x: 0.0, y: 0.0, w: 150.0, h: 200.0 };
        let mut f = Frame::default();
        tab_bar_vertical(&mut f, &looks, 1, &bar, area, 1.0, 0.1, 20.0, true, false, &palette(TabStyle::Dark, &inputs));
        let top = |color: [f32; 4]| f.quads.iter().position(|q| q.rect.y == 0.0 && q.rect.h == 1.0 && q.color == color);
        let (selected, unselected) = (top(rgba(rgb(255, 255, 255), 0.20)), top(rgba(rgb(0, 0, 0), 1.0)));
        assert!(selected.is_some() && unselected.is_some(), "both top lines are drawn");
        assert!(selected < unselected, "the unselected line covers the selected one");
    }

    /// A top bar draws the Dark style's black top line on the unselected tabs only, and past the
    /// "+" button; the Light style draws none (`YOS:1313-1333`).
    #[test]
    fn top_lines_follow_iterm2() {
        use crate::tab_layout::{self, TabInput};
        use crate::tab_theme::{Inputs, MinimalKnobs, TabStyle, palette};
        let inputs = Inputs { system_dark: true, system_high_contrast: false, focused: true, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 2 };
        let looks = vec![TabLook { title: "one".into(), number: 1, ..TabLook::default() }, TabLook { title: "two".into(), number: 2, ..TabLook::default() }];
        let tabs: Vec<TabInput> = looks
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::build(&tabs, 1, 400.0, 0.0, None, &s, &six);
        let area = Rect { x: 0.0, y: 10.0, w: 400.0, h: 24.0 };
        let draw = |style: TabStyle| {
            let mut f = Frame::default();
            tab_bar(&mut f, &looks, 1, &bar, area, 1.0, 0.1, 20.0, true, false, &palette(style, &inputs));
            f
        };
        let top = |r: Rect| Rect { x: area.x + r.x, y: area.y, w: r.w, h: 1.0 };
        let black = rgba(rgb(0, 0, 0), 1.0);
        let f = draw(TabStyle::Dark);
        assert!(f.quads.iter().any(|q| q.rect == top(bar.cells[0].2) && q.color == black), "the unselected tab's top line");
        assert!(!f.quads.iter().any(|q| q.rect == top(bar.cells[1].2)), "none on the selected tab of a top bar");
        assert!(bar.add.is_some_and(|a| f.quads.iter().any(|q| q.rect.x == area.x + a.x && q.rect.y == area.y && q.rect.h == 1.0 && q.color == black)), "past the add button");
        let f = draw(TabStyle::Light);
        assert!(!f.quads.iter().any(|q| q.rect.y == area.y && q.rect.h == 1.0 && q.rect.w < 400.0), "Light has no top line");
    }

    /// Compact with a Top bar is not attached to the title bar (`PT:10142`): no top line on any
    /// tab, none past the "+", and Dark's bottom line stays solid (its gradient covers the 0.3
    /// divider, `DRK:113-125`) (`YOS:1628-1646`, `YOS:1326`); Minimal and the others stay attached.
    #[test]
    fn unattached_top_bar_follows_iterm2() {
        use crate::tab_layout::{self, TabInput};
        use crate::tab_theme::{Inputs, MinimalKnobs, TabStyle, palette};
        let inputs = Inputs { system_dark: true, system_high_contrast: false, focused: true, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 2 };
        let looks = vec![TabLook { title: "one".into(), number: 1, ..TabLook::default() }, TabLook { title: "two".into(), number: 2, ..TabLook::default() }];
        let tabs: Vec<TabInput> = looks
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::build(&tabs, 1, 400.0, 0.0, None, &s, &six);
        let area = Rect { x: 0.0, y: 10.0, w: 400.0, h: 24.0 };
        let draw = |attached: bool| {
            let mut f = Frame::default();
            let mut pal = palette(TabStyle::Dark, &inputs);
            pal.attached = attached;
            tab_bar(&mut f, &looks, 1, &bar, area, 1.0, 0.1, 20.0, true, false, &pal);
            f
        };
        let top_lines = |f: &Frame| f.quads.iter().filter(|q| q.rect.y == area.y && q.rect.h == 1.0 && q.rect.w < 400.0).count();
        assert!(top_lines(&draw(true)) >= 2, "attached: the unselected tab's line and the run past the add button");
        assert_eq!(top_lines(&draw(false)), 0, "unattached: no top lines at all");
        // The bottom line stays solid: Dark's gradient covers the 0.3 divider (`DRK:113-125`).
        let f = draw(false);
        let bottom = f.quads.iter().find(|q| q.rect.y == area.y + area.h - 1.0 && q.rect.w == 400.0).unwrap();
        assert_eq!(bottom.color, rgba(rgb(0, 0, 0), 1.0));
        // A bar on the bottom draws its lines whatever `attached` says.
        let mut low = bar.clone();
        low.position = crate::tab_position::TabPosition::Bottom;
        let mut f = Frame::default();
        let mut pal = palette(TabStyle::Dark, &inputs);
        pal.attached = false;
        tab_bar(&mut f, &looks, 1, &low, area, 1.0, 0.1, 20.0, true, false, &pal);
        assert!(top_lines(&f) >= 2, "a bottom bar always draws top lines (YOS:1628)");
    }

    fn caption_palette(style: crate::tab_theme::TabStyle, dark: bool) -> crate::tab_theme::TabPalette {
        use crate::tab_theme::{Inputs, MinimalKnobs, palette};
        palette(style, &Inputs { system_dark: dark, system_high_contrast: false, focused: true, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 2 })
    }

    fn caption_button_rects() -> [(crate::caption::Button, Rect); 3] {
        use crate::caption::Button::*;
        [(Minimize, Rect { x: 862.0, y: 0.0, w: 46.0, h: 38.0 }), (Maximize, Rect { x: 908.0, y: 0.0, w: 46.0, h: 38.0 }), (Close, Rect { x: 954.0, y: 0.0, w: 46.0, h: 38.0 })]
    }

    /// The three caption buttons: glyphs in the selected text color, the Windows 11 hover and press
    /// colors, the restore glyph in a maximized window.
    #[test]
    fn caption_buttons_draw() {
        use crate::caption::{Button, CLOSE_GLYPH, MAXIMIZE_GLYPH, MINIMIZE_GLYPH, RESTORE_GLYPH};
        use crate::tab_theme::{TabStyle, over};
        let light = caption_palette(TabStyle::Light, false);
        let rects = caption_button_rects();
        let mut f = Frame::default();
        caption_buttons(&mut f, &rects, None, None, false, &light, 1.0, 0.1, 20.0);
        let glyphs: Vec<(String, Rgb)> = f.rows.iter().map(|r| (r.spans[0].text.clone(), r.spans[0].color)).collect();
        let ink = over(light.bar, light.text_selected);
        assert_eq!(glyphs, vec![(MINIMIZE_GLYPH.to_string(), ink), (MAXIMIZE_GLYPH.to_string(), ink), (CLOSE_GLYPH.to_string(), ink)]);
        assert!(f.rows.iter().all(|r| r.spans[0].icon), "drawn in the icon font");
        assert!(f.quads.is_empty(), "no hover, no fill");
        // A hovered Close: Windows 11's red with a white glyph.
        let mut f = Frame::default();
        caption_buttons(&mut f, &rects, Some(Button::Close), None, false, &light, 1.0, 0.1, 20.0);
        assert_eq!(f.quads.len(), 1);
        assert_eq!((f.quads[0].rect, f.quads[0].color), (rects[2].1, rgba(rgb(0xc4, 0x2b, 0x1c), 1.0)));
        assert_eq!(f.rows.iter().find(|r| r.spans[0].text == CLOSE_GLYPH.to_string()).unwrap().spans[0].color, rgb(255, 255, 255));
        // A hovered Minimize: black at 0.0373 on a light bar, white at 0.0605 on a dark one.
        let mut f = Frame::default();
        caption_buttons(&mut f, &rects, Some(Button::Minimize), None, false, &light, 1.0, 0.1, 20.0);
        assert_eq!((f.quads[0].rect, f.quads[0].color), (rects[0].1, rgba(rgb(0, 0, 0), 0.0373)));
        let dark = caption_palette(TabStyle::Dark, true);
        let mut f = Frame::default();
        caption_buttons(&mut f, &rects, Some(Button::Minimize), None, false, &dark, 1.0, 0.1, 20.0);
        assert_eq!((f.quads[0].rect, f.quads[0].color), (rects[0].1, rgba(rgb(255, 255, 255), 0.0605)));
        // Pressed is a little stronger; a pressed Close is the red at 0.9.
        let mut f = Frame::default();
        caption_buttons(&mut f, &rects, None, Some(Button::Close), false, &light, 1.0, 0.1, 20.0);
        assert_eq!(f.quads[0].color, rgba(rgb(0xc4, 0x2b, 0x1c), 0.9));
        // A maximized window offers Restore.
        let mut f = Frame::default();
        caption_buttons(&mut f, &rects, None, None, true, &light, 1.0, 0.1, 20.0);
        assert!(f.rows.iter().any(|r| r.spans[0].text == RESTORE_GLYPH.to_string()));
        assert!(!f.rows.iter().any(|r| r.spans[0].text == MAXIMIZE_GLYPH.to_string()));
    }

    /// R11: the window switch label draws right-aligned in its rect in the unselected text color;
    /// no text, no row.
    #[test]
    fn caption_shortcut_draws() {
        use crate::tab_theme::{TabStyle, over};
        let pal = caption_palette(TabStyle::Light, false);
        let rect = Rect { x: 792.0, y: 0.0, w: 70.0, h: 38.0 };
        let mut f = Frame::default();
        caption_shortcut(&mut f, "Alt+Win+1", rect, 62.0, &pal, 1.0, 0.1, 20.0);
        assert_eq!(f.rows.len(), 1);
        let row = &f.rows[0];
        assert_eq!(row.spans[0].text, "Alt+Win+1");
        assert_eq!(row.spans[0].color, over(pal.bar, pal.text_unselected));
        assert_eq!(row.x + 62.0, rect.x + rect.w - 4.0, "right-aligned with the padding's half on the right");
        assert!(row.y >= rect.y && row.y < rect.y + rect.h);
        let mut none = Frame::default();
        caption_shortcut(&mut none, "", rect, 0.0, &pal, 1.0, 0.1, 20.0);
        assert!(none.rows.is_empty() && none.quads.is_empty());
    }

    /// The caption text (a window with no tab bar showing) is centered in its rect, in the selected
    /// text color, clipped to it.
    #[test]
    fn caption_title_draws_centered() {
        use crate::tab_theme::{TabStyle, over};
        let pal = caption_palette(TabStyle::Dark, true);
        let rect = Rect { x: 0.0, y: 0.0, w: 862.0, h: 38.0 };
        let mut f = Frame::default();
        caption_title(&mut f, "vim", rect, 100.0, &pal, 1.0, 0.1, 20.0);
        assert_eq!(f.rows.len(), 1);
        assert_eq!((f.rows[0].x, f.rows[0].clip), (381.0, rect));
        assert_eq!(f.rows[0].spans[0].color, over(pal.bar, pal.text_selected));
        // Wider than the room: left-aligned and clipped.
        let mut wide = Frame::default();
        caption_title(&mut wide, "vim", rect, 900.0, &pal, 1.0, 0.1, 20.0);
        assert_eq!(wide.rows[0].x, 0.0);
    }

    /// The window name beside the tabs: left-aligned in its rect at alpha 0.55 over the bar, cut with
    /// an ellipsis to the rect's width.
    #[test]
    fn caption_name_draws_dim_and_truncated() {
        use crate::tab_theme::{Fill, TabStyle, over};
        let pal = caption_palette(TabStyle::Dark, true);
        let rect = Rect { x: 6.0, y: 0.0, w: 50.0, h: 38.0 };
        let mut m = |t: &str| t.chars().count() as f32 * 10.0;
        let mut f = Frame::default();
        caption_name(&mut f, "build-all", rect, &mut m, &pal, 1.0, 0.1, 20.0);
        assert_eq!(f.rows.len(), 1);
        assert_eq!((f.rows[0].x, f.rows[0].clip), (6.0, rect));
        assert_eq!(f.rows[0].spans[0].text, "buil\u{2026}");
        let full = over(pal.bar, pal.text_selected);
        assert_eq!(f.rows[0].spans[0].color, over(pal.bar, Fill { color: full, alpha: crate::caption::NAME_ALPHA }));
        let mut none = Frame::default();
        caption_name(&mut none, "", rect, &mut m, &pal, 1.0, 0.1, 20.0);
        assert!(none.rows.is_empty());
    }

    /// The bar draws with its palette: the material, the unselected fill, no fill for a clear
    /// selected tab, the line between tabs but not after the last, the edge on the content's
    /// side of each bar position, and the two text colors.
    #[test]
    fn tab_bar_uses_palette() {
        use crate::tab_layout::{self, TabInput};
        use crate::tab_position::TabPosition;
        use crate::tab_theme::{Inputs, MinimalKnobs, TabStyle, palette};
        let pal = palette(
            TabStyle::Light,
            &Inputs { system_dark: false, system_high_contrast: false, focused: true, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 2 },
        );
        let looks = vec![TabLook { title: "one".into(), number: 1, ..TabLook::default() }, TabLook { title: "two".into(), number: 2, ..TabLook::default() }];
        let inputs: Vec<TabInput> = looks
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::build(&inputs, 1, 400.0, 0.0, None, &s, &six);
        let area = Rect { x: 0.0, y: 10.0, w: 400.0, h: 24.0 };
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 1, &bar, area, 1.0, 0.1, 20.0, true, false, &pal);
        let (first, second) = (bar.cells[0].2, bar.cells[1].2);
        let px = |r: Rect| Rect { x: area.x + r.x, y: area.y + r.y, w: r.w, h: r.h };
        assert_eq!((f.quads[0].rect, f.quads[0].color), (area, rgba(pal.bar, 1.0)), "the bar's material");
        assert!(f.quads.iter().any(|q| q.rect == px(first) && q.color == rgba(rgb(0, 0, 0), 0.07)), "the unselected tab's fill");
        assert!(!f.quads.iter().any(|q| q.rect == px(second)), "a clear selected tab has no fill quad");
        // `YOS:715-757`: the right line inside every tab but the last, just past the last, and
        // from below the top pixel.
        let line = |r: Rect, x: f32| Rect { x, y: r.y + 1.0, w: 1.0, h: r.h - 1.0 };
        let between = rgba(rgb(0, 0, 0), 0.07);
        assert!(f.quads.iter().any(|q| q.rect == line(px(first), px(first).x + first.w - 1.0) && q.color == between), "a line at the first tab's right");
        assert!(f.quads.iter().any(|q| q.rect == line(px(second), px(second).x + second.w) && q.color == between), "the last tab's line past its cell");
        assert!(!f.quads.iter().any(|q| q.rect == line(px(second), px(second).x + second.w - 1.0) && q.color == between), "none inside the last");
        assert!(!f.quads.iter().any(|q| q.rect.x == px(first).x && q.rect.w == 1.0 && q.color == between), "no left line for a first tab at the edge");
        let edge = rgba(rgb(230, 230, 230), 1.0);
        let edge_rect = |p: TabPosition| {
            let mut f = Frame::default();
            tab_bar(&mut f, &looks, 1, &tab_layout::Bar { position: p, ..bar.clone() }, area, 1.0, 0.1, 20.0, true, false, &pal);
            f.quads.iter().find(|q| q.color == edge).map(|q| q.rect)
        };
        assert_eq!(edge_rect(TabPosition::Top), Some(Rect { y: 33.0, h: 1.0, ..area }), "the bottom of a top bar");
        assert_eq!(edge_rect(TabPosition::Bottom), Some(Rect { h: 1.0, ..area }), "the top of a bottom bar");
        assert_eq!(edge_rect(TabPosition::Left), Some(Rect { x: 399.0, w: 1.0, ..area }), "the inner side of a left bar");
        assert_eq!(edge_rect(TabPosition::Right), Some(Rect { w: 1.0, ..area }), "the inner side of a right bar");
        // The margin past the last tab is drawn in the margin fill.
        let end = px(second).x + second.w;
        assert!(f.quads.iter().any(|q| q.rect.x == end && q.color == rgba(rgb(0, 0, 0), 0.07)), "the margin");
        let text = |t: &str| f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == t)).unwrap().spans[0].color;
        assert_eq!((text("one"), text("two")), (rgb(0, 0, 0), rgb(0, 0, 0)), "black text for a focused window");
        let mut off = Frame::default();
        let unfocused = palette(TabStyle::Light, &Inputs { focused: false, system_dark: false, system_high_contrast: false, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 2 });
        tab_bar(&mut off, &looks, 1, &bar, area, 1.0, 0.1, 20.0, false, false, &unfocused);
        let text = |t: &str| off.rows.iter().find(|r| r.spans.iter().any(|s| s.text == t)).unwrap().spans[0].color;
        assert_eq!((text("one"), text("two")), (rgb(164, 164, 164), rgb(189, 189, 189)), "unfocused: the two greys");
    }

    #[test]
    fn minimal_notch_follows_iterm2() {
        use super::*;
        use crate::tab_position::TabPosition::{Bottom, Left, Right, Top};
        let r = |x: f32, y: f32, w: f32, h: f32| Rect { x, y, w, h };
        let top = r(0.0, 0.0, 400.0, 38.0);
        let tab = r(100.0, 0.0, 100.0, 38.0);
        // A top bar (`MIN:804-875`): the bottom line to the tab's left edge, up it, down the
        // right edge and on along the bottom.
        assert_eq!(minimal_notch(top, tab, Top, false, false), [r(0.0, 37.0, 100.0, 1.0), r(99.0, 0.0, 1.0, 37.0), r(200.0, 0.0, 1.0, 37.0), r(200.0, 37.0, 200.0, 1.0)]);
        // The first tab with the left inset counted as part of it draws no left part.
        let first = r(20.0, 0.0, 100.0, 38.0);
        assert_eq!(minimal_notch(top, first, Top, true, true), [r(120.0, 0.0, 1.0, 37.0), r(120.0, 37.0, 280.0, 1.0)]);
        assert_eq!(minimal_notch(top, first, Top, false, true).len(), 4, "the inset apart from the tab: both parts");
        assert_eq!(minimal_notch(top, first, Top, true, false).len(), 4, "another tab selected: both parts");
        // A first tab at the very edge has no room for a left part.
        assert_eq!(minimal_notch(top, r(0.0, 0.0, 100.0, 38.0), Top, false, true), [r(100.0, 0.0, 1.0, 37.0), r(100.0, 37.0, 300.0, 1.0)]);
        // A bottom bar mirrors it along the top; only its first tab drops the left part, the
        // setting not consulted (`MIN:702-715`).
        let bottom = minimal_notch(top, tab, Bottom, false, false);
        assert_eq!(bottom, [r(0.0, 0.0, 100.0, 1.0), r(99.0, 1.0, 1.0, 37.0), r(200.0, 1.0, 1.0, 37.0), r(200.0, 0.0, 200.0, 1.0)]);
        assert_eq!(minimal_notch(top, first, Bottom, false, true), [r(120.0, 1.0, 1.0, 37.0), r(120.0, 0.0, 280.0, 1.0)]);
        // A side bar (`MIN:600-662`): on the inner edge around the selected row, the lines across
        // the row's first and last pixel rows.
        let side = r(0.0, 0.0, 120.0, 400.0);
        let row = r(0.0, 100.0, 120.0, 40.0);
        assert_eq!(minimal_notch(side, row, Left, false, false), [r(119.0, 0.0, 1.0, 100.0), r(0.0, 100.0, 120.0, 1.0), r(0.0, 139.0, 120.0, 1.0), r(119.0, 140.0, 1.0, 260.0)]);
        assert_eq!(minimal_notch(side, row, Right, false, false), [r(0.0, 0.0, 1.0, 100.0), r(0.0, 100.0, 120.0, 1.0), r(0.0, 139.0, 120.0, 1.0), r(0.0, 140.0, 1.0, 260.0)]);
        // The first row with the top inset joined draws no part above it.
        assert_eq!(minimal_notch(side, r(0.0, 0.0, 120.0, 40.0), Left, true, true), [r(0.0, 39.0, 120.0, 1.0), r(119.0, 40.0, 1.0, 360.0)]);
        assert_eq!(minimal_notch(side, r(0.0, 0.0, 120.0, 40.0), Left, false, true).len(), 3, "no vertical stub above a row at the edge");
    }

    #[test]
    fn minimal_bar_draws_notch_inset_and_underline() {
        use crate::tab_layout::{self, TabInput};
        use crate::tab_position::TabPosition;
        use crate::tab_theme::{Inputs, MinimalKnobs, TabStyle, palette};
        let inputs = |focused: bool, tabs: usize, knobs: MinimalKnobs| Inputs { system_dark: false, system_high_contrast: false, focused, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: knobs, colored_outline: 0.5, colored_text_prominence: 0.5, tabs };
        let pal = palette(TabStyle::Minimal, &inputs(true, 2, MinimalKnobs::default()));
        let mut looks = vec![TabLook { title: "one".into(), number: 1, ..TabLook::default() }, TabLook { title: "two".into(), number: 2, ..TabLook::default() }];
        let items: Vec<TabInput> = looks
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::build(&items, 1, 400.0, 0.0, None, &s, &six);
        let area = Rect { x: 0.0, y: 10.0, w: 400.0, h: 24.0 };
        let px = |r: Rect| Rect { x: area.x + r.x, y: area.y + r.y, w: r.w, h: r.h };
        let (first, second) = (px(bar.cells[0].2), px(bar.cells[1].2));
        let draw = |looks: &[TabLook], pal: &crate::tab_theme::TabPalette, active: usize, bar: &tab_layout::Bar| {
            let mut f = Frame::default();
            tab_bar(&mut f, looks, active, bar, area, 1.0, 0.1, 20.0, true, false, pal);
            f
        };
        let f = draw(&looks, &pal, 1, &bar);
        let outline = rgba(rgb(255, 255, 255), 0.2);
        // The notch: the bottom line before the selected tab and after it, its sides; no line
        // between the tabs and none under the selected one.
        assert!(f.quads.iter().any(|q| q.color == outline && q.rect == Rect { x: area.x, y: area.y + area.h - 1.0, w: second.x - area.x, h: 1.0 }), "the bottom line before the tab");
        assert!(f.quads.iter().any(|q| q.color == outline && q.rect == Rect { x: second.x - 1.0, y: area.y, w: 1.0, h: area.h - 1.0 }), "the tab's left side");
        assert!(!f.quads.iter().any(|q| q.color == outline && q.rect.x >= second.x && q.rect.x < second.x + second.w && q.rect.w > 1.0), "open under the selected tab");
        assert!(f.quads.iter().all(|q| q.color != rgba(rgb(0, 0, 0), 1.0) || q.rect.h != 1.0), "no black edge line");
        // The room before the first tab is drawn as an unselected tab.
        let bar_at = |x: f32| tab_layout::Bar { cells: bar.cells.iter().map(|(i, c, r)| (*i, *c, Rect { x: r.x + x, ..*r })).collect(), ..bar.clone() };
        let shifted = bar_at(30.0);
        let inset = |f: &Frame| f.quads.iter().any(|q| q.rect == Rect { x: area.x, y: area.y, w: 30.0, h: area.h } && q.color == rgba(rgb(13, 13, 13), 1.0));
        assert!(inset(&draw(&looks, &pal, 1, &shifted)), "the left inset in the unselected color");
        // ...or as the selected tab when the first tab is selected and the setting is on.
        let joined = palette(TabStyle::Minimal, &inputs(true, 2, MinimalKnobs { left_inset_is_first_tab: true, ..MinimalKnobs::default() }));
        assert!(!inset(&draw(&looks, &joined, 0, &shifted)), "joined to the selected first tab");
        assert!(inset(&draw(&looks, &joined, 1, &shifted)), "not joined when another tab is selected");
        // A colored tab: its color over the tab at the deselected alpha, and with any colored
        // tab the selected one's two-stroke underline (outer white, inner black on a dark bar).
        looks[0].color = Some(rgb(255, 0, 0));
        let f = draw(&looks, &pal, 1, &bar);
        assert!(f.quads.iter().any(|q| q.rect == first && q.color == rgba(rgb(255, 0, 0), 0.5)), "the deselected colored tab at half alpha");
        let under = |k: f32, w: f32| Rect { x: second.x, y: second.y + second.h - k, w, h: 2.0 };
        assert!(f.quads.iter().any(|q| q.rect == under(2.0, second.w) && q.color == rgba(rgb(255, 255, 255), 0.75)), "the outer underline");
        assert!(f.quads.iter().any(|q| q.rect == under(4.0, second.w) && q.color == rgba(rgb(0, 0, 0), 0.75f32.sqrt())), "the inner underline");
        assert!(!f.quads.iter().any(|q| q.color == rgba(rgb(255, 255, 255), 0.5) || q.color == rgba(rgb(0, 0, 0), 0.5)), "no Regular outline strokes");
        // A bottom bar's notch is on its top edge; one tab in a bottom bar draws none.
        let bottom = draw(&looks, &pal, 1, &tab_layout::Bar { position: TabPosition::Bottom, ..bar.clone() });
        assert!(bottom.quads.iter().any(|q| q.color == outline && q.rect == Rect { x: area.x, y: area.y, w: second.x - area.x, h: 1.0 }), "the top line of a bottom bar");
        let mut one = looks.clone();
        one.truncate(1);
        let single = tab_layout::build(&items[..1], 0, 400.0, 0.0, None, &s, &six);
        let solo = draw(&one, &pal, 0, &tab_layout::Bar { position: TabPosition::Bottom, ..single.clone() });
        assert!(!solo.quads.iter().any(|q| q.color == outline), "one tab in a bottom bar: no outline");
        let solo_top = draw(&one, &pal, 0, &single);
        assert!(solo_top.quads.iter().any(|q| q.color == outline), "one tab in a top bar: the outline");
    }

    /// The setup the overflow notch tests share: three tabs, the Minimal palette, the light-on-dark
    /// outline color.
    fn overflow_setup() -> (Vec<TabLook>, Vec<crate::tab_layout::TabInput>, crate::tab_layout::Settings, crate::tab_theme::TabPalette, crate::tab_theme::Inputs) {
        use crate::tab_theme::{Inputs, MinimalKnobs, TabStyle, palette};
        let inputs = Inputs { system_dark: false, system_high_contrast: false, focused: true, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 3 };
        let looks: Vec<TabLook> = (1..=3).map(|n| TabLook { title: format!("t{n}"), number: n, ..TabLook::default() }).collect();
        let items = looks
            .iter()
            .map(|l| crate::tab_layout::TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = crate::tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        (looks, items, s, palette(TabStyle::Minimal, &inputs), inputs)
    }

    #[test]
    fn minimal_notch_with_the_selected_tab_in_overflow() {
        use crate::tab_layout;
        use crate::tab_position::TabPosition;
        use crate::tab_theme::{Inputs, TabStyle, palette};
        let (looks, items, s, pal, inputs) = overflow_setup();
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        // A real layout: 150 points hold one tab and the buttons' 24-point margin, and the selected
        // third tab is in the overflow menu.
        let fixed = tab_layout::Settings { prefs: tab_layout::Prefs { scrollable: false, ..s.prefs }, ..s.clone() };
        let mut bar = tab_layout::build(&items, 2, 150.0, 0.0, None, &fixed, &six);
        assert_eq!((bar.cells.len(), bar.hidden.clone()), (1, vec![1, 2]), "the layout the notch is drawn for");
        bar.position = TabPosition::Top;
        let area = Rect { x: 0.0, y: 10.0, w: 150.0, h: 24.0 };
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 2, &bar, area, 1.0, 0.1, 20.0, true, true, &pal);
        let outline = rgba(rgb(255, 255, 255), 0.2);
        // The part before the tab runs to the right margin, 24 points wide as `rightMarginFor...`
        // says (`MIN:848-870`), and up its side; nothing after.
        assert!(f.quads.iter().any(|q| q.color == outline && q.rect == Rect { x: 0.0, y: 33.0, w: 126.0, h: 1.0 }), "the bar-side line up to the margin");
        assert!(f.quads.iter().any(|q| q.color == outline && q.rect == Rect { x: 125.0, y: 10.0, w: 1.0, h: 23.0 }), "the side at the margin");
        assert_eq!(f.quads.iter().filter(|q| q.color == outline).count(), 2, "no part after");
        // The end inset is the bar color (the selected tab's), not the tinted unselected one.
        let far = bar.cells[0].2.x + bar.cells[0].2.w;
        assert!(f.quads.iter().any(|q| q.rect == Rect { x: far, y: 10.0, w: 150.0 - far, h: 24.0 } && q.color == rgba(rgb(0, 0, 0), 1.0)), "the end inset in the bar color");
        assert!(!f.quads.iter().any(|q| q.rect.x == far && q.color == rgba(rgb(13, 13, 13), 1.0)), "not the tinted unselected color");
        // A bottom bar mirrors it along its top edge.
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 2, &tab_layout::Bar { position: TabPosition::Bottom, ..bar.clone() }, area, 1.0, 0.1, 20.0, true, true, &pal);
        assert!(f.quads.iter().any(|q| q.color == outline && q.rect == Rect { x: 0.0, y: 10.0, w: 126.0, h: 1.0 }), "the bottom bar's top line up to the margin");
        assert!(f.quads.iter().any(|q| q.color == outline && q.rect == Rect { x: 125.0, y: 11.0, w: 1.0, h: 23.0 }), "the bottom bar's side at the margin");
        assert_eq!(f.quads.iter().filter(|q| q.color == outline).count(), 2, "no part after, in a bottom bar");
        // One tab in all (cells plus the overflow menu are all counted): never a notch when it is
        // the only tab, but a shown selected tab beside a collapsed one is not alone.
        let built = tab_layout::build(&items, 0, 400.0, 0.0, None, &s, &six);
        let mut alone = Frame::default();
        tab_bar(&mut alone, &looks[..1], 0, &tab_layout::Bar { cells: built.cells[..1].to_vec(), hidden: vec![], ..built.clone() }, Rect { w: 400.0, ..area }, 1.0, 0.1, 20.0, true, false, &palette(TabStyle::Minimal, &Inputs { tabs: 1, ..inputs }));
        assert!(alone.quads.iter().any(|q| q.color == outline), "one tab in a top bar: the outline");
        let mut beside = Frame::default();
        tab_bar(&mut beside, &looks, 0, &tab_layout::Bar { cells: built.cells[..1].to_vec(), hidden: vec![], ..built.clone() }, Rect { w: 400.0, ..area }, 1.0, 0.1, 20.0, true, false, &pal);
        assert!(beside.quads.iter().any(|q| q.color == outline), "one shown tab of three: a notch");
    }

    /// A side bar with the selected tab in the overflow menu draws the "above" outline as
    /// `drawOutlineAboveSelectedTabInVerticalTabBar` does with the overflow row as the tab
    /// (`MIN:890-911`, `:932-934`): the inner-edge line down to the overflow row and the line across
    /// it; nothing under it.
    #[test]
    fn minimal_notch_with_the_selected_row_in_overflow() {
        use crate::tab_layout;
        use crate::tab_position::TabPosition;
        let (looks, items, s, pal, _) = overflow_setup();
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let fixed = tab_layout::Settings { prefs: tab_layout::Prefs { scrollable: false, ..s.prefs }, ..s.clone() };
        let mut bar = tab_layout::build_vertical(&items, 120.0, 60.0, 0.0, None, &fixed, &six);
        assert_eq!((bar.cells.len(), bar.hidden.clone()), (1, vec![1, 2]), "one row shows, the rest are in the menu");
        let row = bar.overflow.expect("the overflow row");
        assert_eq!(row.y, 36.0);
        let area = Rect { x: 0.0, y: 10.0, w: 120.0, h: 60.0 };
        let outline = rgba(rgb(255, 255, 255), 0.2);
        for (position, edge_x) in [(TabPosition::Left, 119.0), (TabPosition::Right, 0.0)] {
            bar.position = position;
            let mut f = Frame::default();
            tab_bar_vertical(&mut f, &looks, 2, &bar, area, 1.0, 0.1, 20.0, true, true, &pal);
            let lines: Vec<Rect> = f.quads.iter().filter(|q| q.color == outline).map(|q| q.rect).collect();
            assert_eq!(lines, vec![Rect { x: edge_x, y: 10.0, w: 1.0, h: 36.0 }, Rect { x: 0.0, y: 46.0, w: 120.0, h: 1.0 }], "{position:?}: the edge down to the overflow row and the line across it");
        }
    }

    /// A flashing bar over the sessions: its boxes over theirs at the bar's alpha, its text
    /// blended from the sessions' background, their text behind it cut out only while the
    /// bar is at least half opaque.
    #[test]
    fn lay_over_fades_the_bar() {
        use super::*;
        let pane = Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 };
        let bar = Rect { x: 0.0, y: 0.0, w: 100.0, h: 20.0 };
        let span = |color: Rgb| Span { text: "a".into(), color, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        let base = || {
            let mut f = Frame::default();
            f.quads.push(Quad { rect: pane, color: rgba(rgb(0, 0, 0), 1.0) });
            f.rows.push(TextRow { x: 0.0, y: 0.0, spans: vec![span(rgb(9, 9, 9))].into(), clip: pane, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            // The sessions' overlay: a divider through the bar, an unfocused pane's dim, a
            // beam cursor on the top row, and a link underline below the bar.
            for rect in [
                Rect { x: 50.0, y: 0.0, w: 1.0, h: 100.0 },
                pane,
                Rect { x: 10.0, y: 2.0, w: 2.0, h: 16.0 },
                Rect { x: 0.0, y: 40.0, w: 30.0, h: 1.0 },
            ] {
                f.overlay.push(Quad { rect, color: rgba(rgb(1, 1, 1), 0.5) });
            }
            f
        };
        let layer = || {
            let mut l = Frame::default();
            l.quads.push(Quad { rect: bar, color: rgba(rgb(50, 50, 50), 1.0) });
            l.rows.push(TextRow { x: 4.0, y: 2.0, spans: vec![span(rgb(200, 100, 0))].into(), clip: bar, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
            l
        };
        let mut f = base();
        lay_over(&mut f, layer(), bar, 1.0, rgb(0, 0, 0), 16.0);
        assert_eq!(f.quads.len(), 1, "the sessions' boxes stay put");
        assert_eq!(f.popups, vec![Quad { rect: bar, color: rgba(rgb(50, 50, 50), 1.0) }]);
        assert_eq!(f.rows.len(), 2);
        assert_eq!(f.rows[0].clip.h, 100.0);
        assert_eq!(f.rows[0].clip.w, 0.0, "the session text behind the bar is cut out");
        assert_eq!(f.rows[1].spans[0].color, rgb(200, 100, 0));
        // Nothing the sessions put in the overlay shows over the bar: what crosses it keeps
        // its part outside, what lies inside it goes.
        let overlay: Vec<Rect> = f.overlay.iter().map(|q| q.rect).collect();
        assert_eq!(
            overlay,
            vec![Rect { x: 50.0, y: 20.0, w: 1.0, h: 80.0 }, Rect { x: 0.0, y: 20.0, w: 100.0, h: 80.0 }, Rect { x: 0.0, y: 40.0, w: 30.0, h: 1.0 }]
        );

        let mut f = base();
        lay_over(&mut f, layer(), bar, 0.25, rgb(0, 0, 0), 16.0);
        assert_eq!(f.popups[0].color, rgba(rgb(50, 50, 50), 0.25));
        assert_eq!(f.rows[0].clip, pane, "a mostly clear bar leaves the text behind it");
        assert_eq!(f.overlay.len(), 4, "and the overlay behind it");
        assert_eq!(f.rows[1].spans[0].color, rgb(50, 25, 0));
    }

    /// The toolbelt: its background by theme, the dividers at alpha 0.25, a close glyph per
    /// wrapper, the titles, the hamburger; the empty label only without tools.
    #[test]
    fn toolbelt_draws_wrappers_and_dividers() {
        use super::*;
        use crate::toolbelt::ToolId;
        use crate::toolbelt_layout::{Split, layout};
        let panel = Rect { x: 700.0, y: 0.0, w: 250.0, h: 401.0 };
        let split = Split { tools: vec![ToolId::Profiles, ToolId::Snippets], heights: vec![200.0, 200.0], collapsed: vec![false, false] };
        let l = layout(panel, &split, 1.0);
        let mut f = Frame::default();
        let d = BeltDraw { layout: &l, titles: &["Profiles", "Snippets"], dark: true, title_widths: &[50.0, 55.0], empty: &[], text_scale: 1.0 };
        toolbelt(&mut f, &d, (8.0, 16.0), 1.0);
        assert_eq!(f.quads[0], Quad { rect: panel, color: rgba(rgb(0x25, 0x25, 0x28), 1.0) });
        assert_eq!(f.quads[1].color, rgba(rgb(122, 122, 122), 0.25));
        assert_eq!(f.quads.len(), 2);
        let texts: Vec<&str> = f.rows.iter().map(|r| r.spans[0].text.as_str()).collect();
        assert_eq!(texts, vec!["\u{E711}", "Profiles", "\u{E711}", "Snippets", "\u{E712}"]);
        assert!(f.rows[1].x >= l.wrappers[0].title.x, "a title is centered in its rectangle");

        let empty = Split::default();
        let l = layout(panel, &empty, 1.0);
        let mut f = Frame::default();
        let lines = vec![("No Tools enabled.".to_string(), 100.0)];
        let d = BeltDraw { layout: &l, titles: &[], dark: false, title_widths: &[], empty: &lines, text_scale: 1.0 };
        toolbelt(&mut f, &d, (8.0, 16.0), 1.0);
        assert_eq!(f.quads[0].color, rgba(rgb(0xff, 0xff, 0xff), 1.0));
        assert_eq!(f.rows.last().unwrap().spans[0].text, "No Tools enabled.");
    }

    /// A tool's list: the field with its caret while it has the keyboard, the selection in
    /// 17, 108, 214 behind white text, a tag line smaller, dimmed buttons, the popup's label.
    #[test]
    fn tool_list_draws_field_rows_and_buttons() {
        use super::*;
        use crate::tool_list::{Focus, ListSpec, ToolButton, layout};
        let area = Rect { x: 0.0, y: 0.0, w: 200.0, h: 200.0 };
        let spec = ListSpec { field: true, right: vec![ToolButton::Open], popup_w: 10_000.0, ..ListSpec::default() };
        let l = layout(area, &spec, &[20.0, 34.0], 0.0, 1.0);
        let rows = vec![
            ListRow { text: "\u{2605} Default".into(), ..ListRow::default() },
            ListRow { text: "Work".into(), second: Some("ssh, prod".into()), ..ListRow::default() },
        ];
        let mut f = Frame::default();
        let d = ListDraw { layout: &l, rows: &rows, first: 0, selected: &[1], dark: true, field: Some(("ab", 16.0)), focus: Some(Focus::Field), disabled: &[ToolButton::Open], popup: Some(("New Tab", false)), second_scale: 0.8, drop_y: None, lit: &[] };
        tool_list(&mut f, &d, (8.0, 16.0), 1.0, 1.0);
        let texts: Vec<&str> = f.rows.iter().map(|r| r.spans[0].text.as_str()).collect();
        assert_eq!(texts, vec!["ab", "\u{2605} Default", "Work", "ssh, prod", "\u{E768}", "New Tab", "\u{E70D}"]);
        // The caret sits after the field's text.
        assert!(f.quads.iter().any(|q| q.rect.x == 4.0 + 16.0 && q.rect.w == 1.0));
        // The selected row's background and white text; the tag line is smaller.
        assert!(f.quads.iter().any(|q| q.color == rgba(LIST_SELECTED, 1.0) && q.rect.y == l.rows[1].y));
        assert_eq!(f.rows[2].spans[0].color, rgb(0xff, 0xff, 0xff));
        assert_eq!(f.rows[3].scale, 0.8);
        assert!(f.rows[3].spans[0].prose && f.rows[2].spans[0].toolbelt);
        // Open is dimmed, and so is the popup without a selection.
        assert_eq!(f.rows[4].spans[0].color, LIST_DISABLED_DARK);
        assert_eq!(f.rows[5].spans[0].color, LIST_DISABLED_DARK);

        // Only the rows from `first` on are given; each lands on its own row rectangle.
        let mut f = Frame::default();
        let d = ListDraw { layout: &l, rows: &rows[1..], first: 1, selected: &[1], dark: true, field: None, focus: None, disabled: &[], popup: None, second_scale: 0.8, drop_y: None, lit: &[] };
        tool_list(&mut f, &d, (8.0, 16.0), 1.0, 1.0);
        let work = f.rows.iter().find(|r| r.spans[0].text == "Work").unwrap();
        assert_eq!(work.y, l.rows[1].y + LIST_INSET);
        assert_eq!(work.spans[0].color, rgb(0xff, 0xff, 0xff));
    }

    /// Snippets' rows: a folder's disclosure before its icon, tag chips on the second line in
    /// orange at 0.8 size, and a drag's drop line.
    #[test]
    fn tool_list_draws_folders_chips_and_the_drop_line() {
        use super::*;
        use crate::tool_list::{ListSpec, layout};
        let area = Rect { x: 0.0, y: 0.0, w: 200.0, h: 200.0 };
        let l = layout(area, &ListSpec::default(), &[20.0, 36.0], 0.0, 1.0);
        let rows = vec![
            ListRow { text: "f".into(), icon: Some(('\u{E8B7}', CHIP_BG)), disclosure: Some('\u{E76C}'), ..ListRow::default() },
            ListRow { text: "s".into(), icon: Some(('\u{E8BD}', rgb(94, 159, 208))), depth: 1, chips: vec![(" t ".into(), 12.0), (" u ".into(), 10.0)], ..ListRow::default() },
        ];
        let mut f = Frame::default();
        let d = ListDraw { layout: &l, rows: &rows, first: 0, selected: &[], dark: true, field: None, focus: None, disabled: &[], popup: None, second_scale: 0.8, drop_y: Some(20.0), lit: &[] };
        tool_list(&mut f, &d, (8.0, 16.0), 1.0, 1.0);
        let texts: Vec<&str> = f.rows.iter().map(|r| r.spans[0].text.as_str()).collect();
        assert_eq!(texts, vec!["\u{E76C}", "\u{E8B7}", "f", "\u{E8BD}", "s", " t ", " u "]);
        // The folder's text comes after both glyphs; the child is indented.
        assert!(f.rows[2].x > f.rows[1].x && f.rows[1].x > f.rows[0].x);
        assert_eq!(f.rows[3].x, LIST_INSET + LIST_INDENT);
        // Chips: orange boxes under the text, white text at 0.8, a gap between them.
        let chips: Vec<Rect> = f.quads.iter().filter(|q| q.color == rgba(CHIP_BG, 1.0)).map(|q| q.rect).collect();
        assert_eq!(chips.len(), 2);
        assert_eq!(chips[0].y, l.rows[1].y + LIST_INSET + 16.0);
        assert_eq!(chips[1].x, chips[0].x + 12.0 + CHIP_GAP);
        assert_eq!((f.rows[5].scale, f.rows[5].spans[0].color), (CHIP_SCALE, rgb(0xff, 0xff, 0xff)));
        // The drop line at the second row's top.
        assert!(f.quads.iter().any(|q| q.color == rgba(LIST_SELECTED, 1.0) && q.rect.y == 19.0 && q.rect.w == 200.0));
    }

    /// Session Status' and Captured Output's rows: lead glyphs in their slots, the shortcut
    /// at the right, the status line in its color then the detail indented in the secondary
    /// color, a snoozed row dimmed with a rule above it, and wrapped lines in the text color.
    #[test]
    fn tool_list_draws_status_and_wrapped_rows() {
        use super::*;
        use crate::tool_list::{ListSpec, ToolButton, layout};
        let area = Rect { x: 0.0, y: 0.0, w: 200.0, h: 200.0 };
        let spec = ListSpec { left: vec![ToolButton::Bell], ..ListSpec::default() };
        let l = layout(area, &spec, &[52.0, 36.0], 0.0, 1.0);
        let orange = rgb(0xff, 0xa5, 0x00);
        let lead = vec![(ToolButton::Snooze.glyph(), TAB_TEXT_DIM), (STATUS_DOT, orange)];
        assert_eq!(lead_width(&lead, 2.0), (12.0 + 3.0 + 10.0 + 4.0) * 2.0);
        let rows = vec![
            ListRow { text: "zsh".into(), right: Some(("Win+2".into(), 30.0)), lines: vec!["Working".into(), "detail".into()], lines_indent: 14.0, dim: true, rule_above: true, status_color: Some(orange), lead: lead.clone(), ..ListRow::default() },
            ListRow { text: "-abc".into(), lines: vec!["def".into()], ..ListRow::default() },
        ];
        let mut f = Frame::default();
        let d = ListDraw { layout: &l, rows: &rows, first: 0, selected: &[], dark: true, field: None, focus: None, disabled: &[], popup: None, second_scale: 0.8, drop_y: None, lit: &[ToolButton::Bell] };
        tool_list(&mut f, &d, (8.0, 16.0), 1.0, 1.0);
        let texts: Vec<&str> = f.rows.iter().map(|r| r.spans[0].text.as_str()).collect();
        assert_eq!(texts, vec!["\u{E708}", "\u{EA3B}", "Win+2", "zsh", "Working", "detail", "-abc", "def", "\u{E7ED}"]);
        let name = &f.rows[3];
        assert_eq!(name.x, LIST_INSET + 29.0);
        // Dimmed: the text at half strength over the panel; the lead keeps its color.
        assert_eq!(name.spans[0].color, blend(TAB_TEXT, BELT_BG_DARK, 0.5));
        assert_eq!(f.rows[1].spans[0].color, orange);
        // The shortcut ends at the row's right inset.
        assert_eq!(f.rows[2].x, 200.0 - LIST_INSET - 30.0);
        // The status line under the name at its x, the detail 14 further in, one line apart.
        assert_eq!((f.rows[4].x, f.rows[4].y), (name.x, name.y + 16.0));
        assert_eq!(f.rows[4].spans[0].color, blend(orange, BELT_BG_DARK, 0.5));
        assert_eq!((f.rows[5].x, f.rows[5].y), (name.x + 14.0, name.y + 32.0));
        // The rule along the snoozed row's top.
        assert!(f.quads.iter().any(|q| q.rect.y == l.rows[0].y && q.rect.h == 1.0 && q.rect.w == 200.0));
        // A wrapped label's next line in the text color, right under it.
        assert_eq!((f.rows[7].x, f.rows[7].y, f.rows[7].spans[0].color), (f.rows[6].x, f.rows[6].y + 16.0, TAB_TEXT));
        // A lit button is drawn in the selection color.
        assert_eq!(f.rows[8].spans[0].color, LIST_SELECTED);
        // An empty status line takes no room: the detail moves up.
        let rows = vec![ListRow { text: "a".into(), lines: vec![String::new(), "d".into()], lines_indent: 14.0, status_color: Some(orange), ..ListRow::default() }];
        let mut f = Frame::default();
        let d = ListDraw { layout: &l, rows: &rows, first: 0, selected: &[], dark: true, field: None, focus: None, disabled: &[], popup: None, second_scale: 0.8, drop_y: None, lit: &[] };
        tool_list(&mut f, &d, (8.0, 16.0), 1.0, 1.0);
        let d_row = f.rows.iter().find(|r| r.spans[0].text == "d").unwrap();
        assert_eq!(d_row.y, LIST_INSET + 16.0);
    }

    /// A button face: the corner rows are inset, the middle is full width, and the box
    /// covers exactly its own rows.
    #[test]
    fn the_paste_view_slides_in_clipped_to_its_pane_and_fades_text_with_the_box() {
        use crate::paste_view::{AT_REST, ViewLook};
        let pane = Rect { x: 100.0, y: 200.0, w: 800.0, h: 400.0 };
        let under = rgb(10, 20, 30);
        let draw = |look: ViewLook, old: bool| {
            let mut f = Frame::default();
            paste_view(&mut f, pane, (8.0, 16.0), 1.0, old, "Pasting", 0.5, true, false, None, look, under);
            f
        };
        // Just starting: nothing above the pane's top, and the text is the color behind it.
        let start = draw(ViewLook { alpha: 0.0, rise: 1.0 }, false);
        assert!(start.quads.iter().all(|q| q.rect.y >= pane.y), "clipped at the pane's top");
        assert!(start.rows.iter().all(|r| r.spans.iter().all(|s| s.color == under)), "invisible text at alpha 0");
        // Half way up: the quads that show are cut at the top edge.
        let half = draw(ViewLook { alpha: 0.5, rise: 0.5 }, false);
        assert!(half.quads.iter().all(|q| q.rect.y >= pane.y));
        assert!(!half.quads.is_empty());
        // At rest: the text is its own color, and the new style has a shadow (more quads than old).
        let rest = draw(AT_REST, false);
        assert!(rest.rows.iter().any(|r| r.spans.iter().any(|s| s.color == TAB_TEXT)));
        assert!(rest.quads.len() > draw(AT_REST, true).quads.len(), "the new style has a drop shadow");
    }

    #[test]
    fn the_hint_has_a_drop_shadow_and_its_text_fades_with_the_box() {
        use crate::paste_view::HintLook;
        let target = Rect { x: 300.0, y: 210.0, w: 24.0, h: 20.0 };
        let bounds = Rect { x: 0.0, y: 200.0, w: 800.0, h: 400.0 };
        let under = rgb(10, 20, 30);
        let hint = |alpha: f32| {
            let mut f = Frame::default();
            paste_hint(&mut f, target, bounds, (8.0, 16.0), 1.0, HintLook { alpha, offset: 0.0 }, under);
            f
        };
        let faint = hint(0.2);
        // The text is drawn even while the box is faint, in a color most of the way to what is behind.
        assert!(!faint.rows.is_empty());
        let c = faint.rows[0].spans[0].color;
        assert!(c != under && c != TAB_TEXT, "{c:?}");
        // A shadow: black quads under the box, fading with it.
        assert!(faint.quads.iter().any(|q| q.color[0] == 0.0 && q.color[1] == 0.0 && q.color[3] > 0.0 && q.color[3] < 0.35 * 0.2 + 1e-4));
        assert_eq!(hint(1.0).rows[0].spans[0].color, TAB_TEXT);
    }

    #[test]
    fn rounded_box_trims_corners() {
        use super::*;
        let mut q = Vec::new();
        let r = Rect { x: 10.0, y: 20.0, w: 40.0, h: 16.0 };
        rounded_box(&mut q, r, 4.0, [1.0; 4]);
        let top = q.iter().filter(|q| q.rect.y == 20.0).map(|q| q.rect).collect::<Vec<_>>();
        assert_eq!(top.len(), 1);
        assert!(top[0].x > 10.0 && top[0].x + top[0].w < 50.0, "{top:?}");
        let middle = q.last().unwrap().rect;
        assert_eq!(middle, Rect { x: 10.0, y: 24.0, w: 40.0, h: 8.0 });
        let rows: f32 = q.iter().map(|q| q.rect.h).sum();
        assert_eq!(rows, 16.0);
        let mut square = Vec::new();
        rounded_box(&mut square, r, 0.0, [1.0; 4]);
        assert_eq!(square.len(), 1);
        assert_eq!(square[0].rect, r);
    }

    #[test]
    fn popups_over_text_keep_their_own_text() {
        // Overlay quads draw after all text, so a popup's box must not be one: the terminal
        // text under the box is cut out instead, and the popup's own text shows.
        let mut f = Frame::default();
        let span = Span { text: "terminal".into(), color: LABEL_TEXT, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        let under = Rect { x: 0.0, y: 0.0, w: 400.0, h: 16.0 };
        f.rows.push(TextRow { x: 0.0, y: 0.0, spans: vec![span].into(), clip: under, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        let bounds = Rect { x: 0.0, y: 0.0, w: 400.0, h: 300.0 };
        completion_list(&mut f, &["one".into(), "two".into()], 0, None, (100.0, 0.0), bounds, (8.0, 16.0), false);
        assert!(f.overlay.is_empty());
        let boxes: Vec<Rect> = f.popups.iter().map(|q| q.rect).collect();
        let b = boxes[0];
        // The terminal row is split around the box: left part and right part.
        assert_eq!(f.rows[0].clip, Rect { x: 0.0, y: 0.0, w: b.x, h: 16.0 });
        assert_eq!(f.rows[1].clip, Rect { x: b.x + b.w, y: 0.0, w: 400.0 - b.x - b.w, h: 16.0 });
        assert!(f.rows.iter().any(|r| r.spans[0].text == "one"));
    }

    #[test]
    fn tab_tooltip_stays_in_the_window() {
        let window = Rect { x: 0.0, y: 0.0, w: 400.0, h: 300.0 };
        let cell = (8.0, 16.0);
        // Terminal text under the tip is cut out; the tip is a popup box, not an overlay.
        let mut f = Frame::default();
        let span = plain_span("terminal".into(), LABEL_TEXT, false);
        f.rows.push(TextRow { x: 0.0, y: 40.0, spans: vec![span].into(), clip: Rect { x: 0.0, y: 40.0, w: 400.0, h: 16.0 }, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        tab_tooltip(&mut f, "Name: zsh\nProfile: Default\nCommand: None", (100.0, 40.0), window, cell);
        assert!(f.overlay.is_empty() && f.quads.is_empty());
        let b = f.popups[0].rect;
        assert_eq!((b.x, b.y), (100.0, 40.0));
        assert_eq!(f.rows[0].clip.w, b.x);
        // Three lines, three text rows in the box, one per line.
        let rows: Vec<&TextRow> = f.rows.iter().filter(|r| r.clip == b).collect();
        assert_eq!(rows.iter().map(|r| r.spans[0].text.as_str()).collect::<Vec<_>>(), ["Name: zsh", "Profile: Default", "Command: None"]);
        assert!(rows.windows(2).all(|w| w[1].y == w[0].y + cell.1));
        // The widest line and a cell each side: "Profile: Default" is 16 characters.
        assert_eq!(b.w, 18.0 * cell.0);
        // The rectangle it answers is the box (the offscreen band leaves it alone).
        let mut g = Frame::default();
        assert_eq!(tab_tooltip(&mut g, "Name: zsh", (100.0, 40.0), window, cell), g.popups[0].rect);
        let mut g = Frame::default();
        assert_eq!(fps_meter(&mut g, "60 fps", Rect { x: 0.0, y: 0.0, w: 400.0, h: 100.0 }, cell), Some(g.popups[0].rect));
        assert_eq!(fps_meter(&mut g, "60 fps", Rect { x: 0.0, y: 0.0, w: 0.0, h: 100.0 }, cell), None);
        // A tip that would pass the right edge moves left to fit; past the bottom, up.
        let mut f = Frame::default();
        tab_tooltip(&mut f, "Name: zsh\nProfile: Default\nCommand: None", (390.0, 290.0), window, cell);
        let b = f.popups[0].rect;
        assert_eq!(b.x + b.w, window.w);
        assert!(b.y + b.h <= window.h && b.y >= 0.0);
        // A window too narrow for it keeps its left edge at the window's.
        let mut f = Frame::default();
        tab_tooltip(&mut f, "Name: a very long title indeed", (10.0, 0.0), Rect { w: 100.0, ..window }, cell);
        assert_eq!(f.popups[0].rect.x, 0.0);
    }

    #[test]
    fn popups_cut_only_the_lines_behind_them() {
        // Terminal rows clip to the whole pane: only the lines the box covers lose text.
        let mut f = Frame::default();
        let pane = Rect { x: 0.0, y: 0.0, w: 400.0, h: 160.0 };
        for i in 0..10 {
            let span = Span { text: format!("line {i}"), color: LABEL_TEXT, bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
            f.rows.push(TextRow { x: 0.0, y: i as f32 * 16.0, spans: vec![span].into(), clip: pane, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        }
        completion_list(&mut f, &["one".into(), "two".into()], 0, None, (100.0, 64.0), pane, (8.0, 16.0), false);
        let b = f.popups[0].rect;
        assert!(f.quads.is_empty() && f.overlay.is_empty());
        for row in f.rows.iter().filter(|r| r.spans[0].text.starts_with("line")) {
            let behind = row.y + 16.0 > b.y && row.y < b.y + b.h;
            let keeps_all = row.clip == pane;
            assert_eq!(keeps_all, !behind, "row at {}", row.y);
        }
    }

    #[test]
    fn mark_colors_follow_iterm2() {
        use crate::marks::MarkColor::*;
        let pal = crate::palette::Palette::default();
        assert_eq!(mark_color(Success, &pal, false), rgb(137, 193, 255));
        assert_eq!(mark_color(Other, &pal, false), rgb(219, 216, 109));
        assert_eq!(mark_color(Error, &pal, false), rgb(252, 114, 109));
        assert_eq!(mark_color(Success, &pal, true), pal.ansi[4]);
        assert_eq!(mark_color(Other, &pal, true), pal.ansi[3]);
        assert_eq!(mark_color(Error, &pal, true), pal.ansi[1]);
        assert_eq!(line_mark_color(rgb(255, 0, 0), rgb(0, 0, 0)), rgb(128, 0, 0));
        assert_eq!(line_mark_color(rgb(0, 0, 0), rgb(255, 255, 255)), rgb(128, 128, 128));
    }

    #[test]
    fn line_marks_follow_iterm2() {
        let rect = Rect { x: 8.0, y: 100.0, w: 800.0, h: 400.0 };
        let mut f = Frame::default();
        line_mark(&mut f, rect, 3, (10.0, 20.0), rgb(255, 0, 0), true, 80);
        let q = f.overlay.last().unwrap();
        // round(100 + (3 - 0.5) * 20) = 150, 1 px tall, 65 cells wide from the pane's left.
        assert_eq!((q.rect.x, q.rect.y, q.rect.w, q.rect.h), (8.0, 150.0, 650.0, 1.0));
        assert!(q.color[0] > 0.9 && q.color[1] < 0.01, "{:?}", q.color);
        let mut f = Frame::default();
        line_mark(&mut f, rect, 3, (10.0, 20.0), rgb(255, 0, 0), false, 80);
        assert_eq!(f.overlay.last().unwrap().rect.w, 800.0);
        // Row 0 would sit half a cell above the pane: nothing is drawn.
        let mut f = Frame::default();
        line_mark(&mut f, rect, 0, (10.0, 20.0), rgb(255, 0, 0), false, 80);
        assert!(f.overlay.is_empty());
    }

    #[test]
    fn command_buttons_sit_on_their_row() {
        use crate::cmdbuttons::{self, Button};
        let inner = Rect { x: 10.0, y: 20.0, w: 800.0, h: 480.0 };
        let mut f = Frame::default();
        let cols = cmdbuttons::columns(80);
        let list: Vec<(Button, usize)> = cmdbuttons::buttons(false).into_iter().zip(cols).collect();
        let hits = command_buttons(&mut f, inner, (10.0, 20.0), 4, &list, rgb(200, 200, 200));
        assert_eq!(hits.len(), 6);
        assert_eq!(hits[0].0, Button::Settings);
        assert_eq!((hits[0].1.x, hits[0].1.y, hits[0].1.w, hits[0].1.h), (780.0, 100.0, 20.0, 20.0));
        assert_eq!(hits[1].1.x, 750.0, "3 cells apart");
        assert!(hits.iter().all(|(_, r)| r.x + r.w <= inner.x + inner.w));
        assert_eq!(f.rows.iter().filter(|r| r.spans[0].icon).count(), 6, "an icon glyph each");
        assert!(f.overlay.is_empty(), "no text-bearing box in the overlay");
        let mut g = Frame::default();
        assert!(command_buttons(&mut g, inner, (10.0, 20.0), 40, &list, rgb(1, 1, 1)).is_empty(), "a row outside the pane draws nothing");
    }

    #[test]
    fn line_marks_skip_the_selected_command() {
        // Not drawn inside the region or on the row after it (`TDH:1387-1394`).
        let region = Some((4usize, 6usize));
        assert!(line_mark_hidden(4, region) && line_mark_hidden(6, region) && line_mark_hidden(8, region));
        assert!(!line_mark_hidden(3, region) && !line_mark_hidden(7, region) && !line_mark_hidden(9, region));
        assert!(!line_mark_hidden(5, None));
    }

    /// 13s Task 9 (`TDH:986-1060`): with a command selected the pane's overlay holds the shade over
    /// the rest and the two outline frames; with none it holds neither. The app passes the region
    /// to `line_mark_hidden` in view rows (13m hand-over).
    #[test]
    fn the_selected_command_is_outlined_and_the_rest_shaded() {
        let mut s = Screen::new(10, 10);
        s.feed(b"x");
        let shade = crate::cmdsel::shade_color(rgb(0, 0, 0), 0.25);
        let (lit, plain) = (rgb(10, 20, 30), rgb(0, 0, 0));
        let draw = |hl: &Highlights| {
            let mut f = Frame::default();
            pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(hl), crate::render::DEFAULT_FACE, None);
            f
        };
        let base = draw(&see_through(1.0, false)).overlay.len();
        let hl = Highlights { command_region: Some((3, 5)), shade: Some(shade), outline: [lit, plain], ..see_through(1.0, false) };
        let f = draw(&hl);
        let shaded: Vec<Rect> = f.overlay.iter().filter(|q| q.color == shade).map(|q| q.rect).collect();
        // Cell height 20: the region is y 60 to 120; the shade stops 2 short on each side and takes the pane's 10 columns.
        assert_eq!(shaded, vec![Rect { x: 0.0, y: 0.0, w: 100.0, h: 58.0 }, Rect { x: 0.0, y: 122.0, w: 100.0, h: 78.0 }]);
        assert_eq!(f.overlay.iter().filter(|q| q.color == rgba(lit, 1.0)).count(), 4, "the outer frame");
        assert_eq!(f.overlay.len(), base + 2 + 8);
        // No region, no shade; a region without a shade colour draws nothing either.
        assert_eq!(draw(&Highlights { shade: Some(shade), ..see_through(1.0, false) }).overlay.len(), base);
        assert_eq!(draw(&Highlights { command_region: Some((3, 5)), ..see_through(1.0, false) }).overlay.len(), base);
        // A region scrolled out of view shades the whole pane and outlines nothing.
        let off = draw(&Highlights { command_region: Some((50, 60)), shade: Some(shade), outline: [lit, plain], ..see_through(1.0, false) });
        assert_eq!(off.overlay.iter().filter(|q| q.color == shade).count(), 1);
        assert_eq!(off.overlay.len(), base + 1);
    }

    #[test]
    fn the_command_notice_cuts_its_box_and_marks_the_link() {
        let area = Rect { x: 0.0, y: 0.0, w: 800.0, h: 480.0 };
        let mut f = Frame::default();
        let (r, link) = command_info(&mut f, crate::cmdsel::INFO, crate::cmdsel::DISABLE_LINK, (700.0, 460.0), area, (10.0, 20.0));
        assert!(r.x + r.w <= area.w && r.y + r.h <= area.h, "kept inside the window: {r:?}");
        assert!(link.x >= r.x && link.x + link.w <= r.x + r.w && link.y + link.h <= r.y + r.h, "the link sits inside the box");
        assert_eq!(link.w, crate::cmdsel::DISABLE_LINK.chars().count() as f32 * 10.0);
        assert!(f.popups.iter().any(|q| q.rect == r), "the box goes in popups");
        let text: String = f.rows.iter().flat_map(|row| row.spans.iter().map(|s| s.text.clone())).collect::<Vec<_>>().join(" ");
        assert!(text.contains("restricts Find, Filter, and Select All") && text.ends_with(crate::cmdsel::DISABLE_LINK));
    }

    /// Review fix I1: the old bar's xib points are scaled by the window's DPI scale, so the typed
    /// text fits its field at 200%, and the buttons sit inside the box.
    #[test]
    fn the_old_find_bar_scales_the_xibs_points() {
        let area = Rect { x: 0.0, y: 0.0, w: 1200.0, h: 600.0 };
        let bar = FindBar { query: "abc", count: "2/5", mode: "Smart Case", error: false, notice: None, progress: None, selection: rgb(0, 0, 0) };
        let cell = (16.0, 34.0);
        let mut f = Frame::default();
        let o = find_bar_old(&mut f, &bar, area, cell, 2.0);
        let field = f.quads[f.quads.len() - 1].rect;
        assert_eq!((field.w, field.h), (412.0, 38.0));
        assert!(cell.1 <= field.h, "the text row fits inside the field");
        let bx = f.quads.iter().find(|q| q.rect.w == 576.0).expect("the 288 pt box at 2x").rect;
        assert_eq!(bx.h, 56.0);
        for r in [o.previous, o.next, o.close] {
            assert!(r.x >= bx.x && r.x + r.w <= bx.x + bx.w && r.y >= bx.y && r.y + r.h <= bx.y + bx.h, "{r:?} inside the box");
        }
        assert!(o.previous.x + o.previous.w <= o.next.x + 0.01 && o.next.x + o.next.w <= o.close.x + 0.01 + 4.0);
        let mut one = Frame::default();
        let o1 = find_bar_old(&mut one, &bar, area, (8.0, 17.0), 1.0);
        assert_eq!(o1.previous.w, 19.0);
    }

    #[test]
    fn the_find_bar_shows_its_notice() {
        let area = Rect { x: 0.0, y: 0.0, w: 800.0, h: 480.0 };
        let mut plain = Frame::default();
        find_bar(&mut plain, &FindBar { query: "abc", count: "2/5", mode: "Smart Case", error: false, notice: None, progress: None, selection: rgb(0, 0, 0) }, area, (10.0, 20.0));
        let mut noted = Frame::default();
        find_bar(&mut noted, &FindBar { query: "abc", count: "2/5", mode: "Smart Case", error: false, notice: Some(crate::cmdsel::NOTICE), progress: None, selection: rgb(0, 0, 0) }, area, (10.0, 20.0));
        let (a, b) = (plain.quads.last().unwrap().rect, noted.quads.last().unwrap().rect);
        assert_eq!(b.h, a.h + 20.0, "one line taller");
        assert!(noted.rows.iter().any(|r| r.spans.iter().any(|s| s.text == crate::cmdsel::NOTICE)));
        assert!(!plain.rows.iter().any(|r| r.spans.iter().any(|s| s.text == crate::cmdsel::NOTICE)));
    }

    /// `TV:1743`: blue prompt, green command, red excluded ranges, each a 1-pixel outline of four
    /// overlay quads (Termurion records no excluded range, so the red kind is only drawn when given).
    #[test]
    #[allow(clippy::assertions_on_constants)] // the test pins a constant's value on purpose
    fn prompt_outlines_follow_iterm2() {
        let mut f = Frame::default();
        let r = |x| Rect { x, y: 10.0, w: 40.0, h: 16.0 };
        prompt_range_outlines(&mut f, &[(r(0.0), 0), (r(50.0), 1), (r(100.0), 2)]);
        assert_eq!(f.overlay.len(), 12);
        assert!(f.quads.is_empty() && f.rows.is_empty(), "outlines only, no text");
        let colors: Vec<[f32; 4]> = f.overlay.chunks(4).map(|c| c[0].color).collect();
        assert_eq!(colors, [rgba(PROMPT_RANGE_BLUE, 1.0), rgba(PROMPT_RANGE_GREEN, 1.0), rgba(PROMPT_RANGE_RED, 1.0)]);
        assert!(PROMPT_RANGE_BLUE.b > PROMPT_RANGE_BLUE.r && PROMPT_RANGE_GREEN.g > PROMPT_RANGE_GREEN.r && PROMPT_RANGE_RED.r > PROMPT_RANGE_RED.g);
        let first = &f.overlay[..4];
        assert!(first.iter().all(|q| q.rect.w == 1.0 || q.rect.h == 1.0), "1 pixel lines");
        let (x0, x1) = (first.iter().map(|q| q.rect.x).fold(f32::MAX, f32::min), first.iter().map(|q| q.rect.x + q.rect.w).fold(0.0, f32::max));
        assert_eq!((x0, x1), (0.0, 40.0), "inside the rect");
    }

    /// A range of cells over several rows is one rect per row, clipped to the rows in view.
    #[test]
    fn prompt_spans_become_row_rects() {
        let inner = Rect { x: 10.0, y: 20.0, w: 100.0, h: 80.0 };
        let cell = (10.0, 16.0);
        let one = prompt_span_rects(&[(0, (1, 2), (1, 7))], inner, cell, 10, 5);
        assert_eq!(one, vec![(Rect { x: 30.0, y: 36.0, w: 50.0, h: 16.0 }, 0)]);
        let many = prompt_span_rects(&[(1, (-3, 8), (1, 3))], inner, cell, 10, 5);
        assert_eq!(many.len(), 2, "only rows 0 and 1 are in view: {many:?}");
        assert_eq!(many[0].0, Rect { x: 10.0, y: 20.0, w: 100.0, h: 16.0 });
        assert_eq!(many[1].0, Rect { x: 10.0, y: 36.0, w: 30.0, h: 16.0 });
        assert!(prompt_span_rects(&[(0, (9, 0), (9, 4))], inner, cell, 10, 5).is_empty(), "below the view");
    }

    #[test]
    fn mark_bars_sit_in_the_left_padding() {
        let mut f = Frame::default();
        let inner = Rect { x: 10.0, y: 20.0, w: 100.0, h: 100.0 };
        mark_bars(&mut f, &[(2, crate::marks::MarkColor::Error)], inner, 16.0, 4.0, &crate::palette::Palette::default(), false);
        let q = f.overlay.last().unwrap();
        assert!(q.rect.x >= 6.0 && q.rect.x + q.rect.w <= 10.0, "{:?}", q.rect);
        assert_eq!((q.rect.y, q.rect.h), (52.0, 16.0));
        assert!(q.color[0] > 0.9 && q.color[1] < 0.5);
    }

    use super::*;
    use alacritty_terminal::index::{Column, Line, Point, Side};
    use alacritty_terminal::selection::{Selection, SelectionType};

    const CELL: (f32, f32) = (10.0, 20.0);
    const RECT: Rect = Rect { x: 0.0, y: 0.0, w: 800.0, h: 480.0 };

    fn screen(bytes: &[u8]) -> Screen {
        let mut s = Screen::new(80, 24);
        s.feed(bytes);
        s
    }

    fn row_text(f: &Frame, i: usize) -> String {
        f.rows[i].spans.iter().map(|s| s.text.as_str()).collect::<String>()
    }

    #[test]
    fn ligature_runs_split_the_row_as_iterm2() {
        use crate::fonts::LigatureRules;
        let s = screen(b"a->b");
        let on = DrawPrefs { ligatures: LigatureRules { ascii: true, non_ascii: false, prefer_speed: true, level: 2 }, ..DrawPrefs::default() };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &on, None, crate::render::DEFAULT_FACE, None);
        let spans: Vec<(&str, u8)> = f.rows[0].spans.iter().map(|s| (s.text.trim_end(), s.ligatures)).collect();
        assert_eq!(spans, vec![("a", 0), ("->", 2), ("b", 0)], "letters take the fast path, punctuation runs ligate");
        // Without preferring speed the whole row is one span at the font's level.
        let full = DrawPrefs { ligatures: LigatureRules { prefer_speed: false, ..on.ligatures }, ..on };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &full, None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f.rows[0].spans.iter().map(|s| (s.text.trim_end(), s.ligatures)).collect::<Vec<_>>(), vec![("a->b", 2)]);
        // The stock profile draws no ligatures (R3).
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        assert!(f.rows[0].spans.iter().all(|s| s.ligatures == 0), "{:?}", f.rows[0].spans);
    }

    #[test]
    fn ligature_runs_break_at_colors_the_cursor_and_the_selection() {
        use crate::fonts::LigatureRules;
        let on = DrawPrefs { ligatures: LigatureRules { ascii: true, non_ascii: false, prefer_speed: false, level: 2 }, ..DrawPrefs::default() };
        let rows = |bytes: &[u8], look: &CursorLook| {
            let s = screen(bytes);
            let mut f = Frame::default();
            pane_with(&mut f, &s, RECT, CELL, true, look, &on, None, crate::render::DEFAULT_FACE, None);
            f.rows.iter().map(|r| (r.x, r.spans.iter().map(|s| (s.text.trim_end().to_string(), s.ligatures)).collect::<Vec<_>>())).collect::<Vec<_>>()
        };
        // A color change inside a ligature splits its span.
        let r = rows(b"-\x1b[31m>\x1b[0m", &CursorLook::shown(false));
        assert_eq!(r.iter().map(|(_, s)| s.len()).sum::<usize>(), 2, "{r:?}");
        // 31f52b277: a block cursor keeps the ligature whole and recolors only the cursor cell
        // via a clipped copy, leaving the span unbroken.
        let s = screen(b"->=\x1b[1D");
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true), &on, None, crate::render::DEFAULT_FACE, None);
        assert!(f.rows.iter().any(|r| r.clip.x == 0.0 && r.clip.w == 20.0 && r.spans.iter().any(|sp| sp.text.trim_end() == "->=" && sp.ligatures == 2)), "{:?}", f.rows);
        assert!(f.rows.iter().any(|r| r.clip.x == 20.0 && r.clip.w == 10.0 && r.spans.iter().any(|sp| sp.text.trim_end() == "->=" && sp.color == s.palette.cursor_text)), "{:?}", f.rows);
        // A bar or an underline cursor leaves the ligature whole in a single row.
        for shape in [&b"\x1b[6 q"[..], b"\x1b[4 q"] {
            let bytes = [&b"->="[..], shape, b"\x1b[1D"].concat();
            let r = rows(&bytes, &CursorLook::shown(true));
            assert_eq!(r.iter().map(|(_, s)| s.len()).sum::<usize>(), 1, "a non-block cursor does not split the ligature: {r:?}");
        }
    }

    #[test]
    fn a_block_cursor_keeps_a_ligature_whole() {
        use crate::fonts::LigatureRules;
        let on = DrawPrefs { ligatures: LigatureRules { ascii: true, non_ascii: false, prefer_speed: false, level: 2 }, ..DrawPrefs::default() };
        let s = screen(b"--\x1b[1D");
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true), &on, None, crate::render::DEFAULT_FACE, None);
        // Both "-" cells remain one whole "--" ligature span, with the normal color on cell 0
        // and the cursor-text color clipped strictly to the cursor cell (10..20).
        let normal_left = f.rows.iter().find(|r| r.clip.x == 0.0 && r.clip.w == 10.0 && r.spans.iter().any(|sp| sp.text.trim_end() == "--" && sp.color == s.palette.fg && sp.ligatures == 2));
        assert!(normal_left.is_some(), "left half of '--' keeps normal fg and whole span: {:?}", f.rows);
        let cursor_right = f.rows.iter().find(|r| r.clip.x == 10.0 && r.clip.w == 10.0 && r.spans.iter().any(|sp| sp.text.trim_end() == "--" && sp.color == s.palette.cursor_text && sp.ligatures == 2));
        assert!(cursor_right.is_some(), "cursor cell of '--' draws inverted whole span clipped to cursor cell: {:?}", f.rows);
        assert!(f.quads.iter().any(|q| q.color == rgba(s.palette.cursor, 1.0) && q.rect == Rect { x: 10.0, y: 0.0, w: 10.0, h: 20.0 }));

        // Sliding block cursor halfway across columns 0 and 1: box and inverted clip move together.
        let mut slide = CursorLook::shown(true);
        slide.offset = (-5.0, 0.0);
        let mut sf = Frame::default();
        pane_with(&mut sf, &s, RECT, CELL, true, &slide, &on, None, crate::render::DEFAULT_FACE, None);
        assert!(sf.quads.iter().any(|q| q.color == rgba(s.palette.cursor, 1.0) && q.rect == Rect { x: 5.0, y: 0.0, w: 10.0, h: 20.0 }), "{:?}", sf.quads);
        assert!(sf.rows.iter().any(|r| r.clip.x == 5.0 && r.clip.w == 10.0 && r.spans.iter().any(|sp| sp.text.trim_end() == "--" && sp.color == s.palette.cursor_text)), "{:?}", sf.rows);
        assert!(sf.rows.iter().any(|r| r.clip.x == 0.0 && r.clip.w == 5.0 && r.spans.iter().any(|sp| sp.text.trim_end() == "--" && sp.color == s.palette.fg)), "{:?}", sf.rows);
    }

    #[test]
    fn disabled_ligatures_stay_off_when_not_preferring_speed() {
        use crate::fonts::LigatureRules;
        let off = DrawPrefs { ligatures: LigatureRules { ascii: false, non_ascii: false, prefer_speed: false, level: 2 }, ..DrawPrefs::default() };
        let s = screen(b"fi");
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &off, None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f.rows.len(), 1);
        assert_eq!(f.rows[0].spans.len(), 1);
        assert_eq!(f.rows[0].spans[0].text.trim_end(), "fi");
        assert_eq!(f.rows[0].spans[0].ligatures, 0);
    }

    #[test]
    fn non_ascii_ligatures_group_narrow_cells_as_iterm2() {
        use crate::fonts::LigatureRules;
        let rules = |non_ascii| DrawPrefs { ligatures: LigatureRules { ascii: false, non_ascii, prefer_speed: true, level: 2 }, ..DrawPrefs::default() };
        let pieces = |bytes: &[u8], prefs: &DrawPrefs| {
            let s = screen(bytes);
            let mut f = Frame::default();
            pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), prefs, None, crate::render::DEFAULT_FACE, None);
            f.rows.iter().map(|r| (r.x, r.spans.iter().map(|s| (s.text.trim_end().to_string(), s.ligatures)).collect::<Vec<_>>())).collect::<Vec<_>>()
        };
        let text = "\u{e0b0}\u{e0b1}\u{e0b2}".as_bytes();
        // Off (the stock profile): one piece per cell, level 0.
        assert_eq!(pieces(text, &rules(false)).len(), 3);
        // On: the three one-column cells share a piece at level 2 (a Nerd Font sequence can join).
        let on = pieces(text, &rules(true));
        assert_eq!(on, vec![(0.0, vec![("\u{e0b0}\u{e0b1}\u{e0b2}".to_string(), 2)])]);
        // A wide character keeps its own piece, and so does a bidi control.
        let wide = pieces("\u{e0b0}\u{4e2d}\u{e0b1}".as_bytes(), &rules(true));
        assert_eq!(wide.len(), 3, "{wide:?}");
        // The control rides in its base cell as a zero-width mark: that cell never groups.
        let bidi = pieces("\u{e0b0}\u{200f}\u{e0b1}".as_bytes(), &rules(true));
        assert_eq!(bidi, vec![(0.0, vec![("\u{e0b0}\u{200f}".to_string(), 2)]), (10.0, vec![("\u{e0b1}".to_string(), 2)])]);
    }

    /// S2 (13n x 13o): a cell the terminal made wide groups with nothing, even when
    /// unicode-width calls its text one column (an ambiguous character under Ambiguous Double
    /// Width, a lone regional indicator).
    #[test]
    fn ligature_groups_skip_wide_cells() {
        use crate::fonts::LigatureRules;
        let prefs = DrawPrefs { ligatures: LigatureRules { ascii: false, non_ascii: true, prefer_speed: true, level: 2 }, ..DrawPrefs::default() };
        let pieces = |s: &Screen| {
            let mut f = Frame::default();
            pane_with(&mut f, s, RECT, CELL, false, &CursorLook::shown(false), &prefs, None, crate::render::DEFAULT_FACE, None);
            f.rows.iter().map(|r| (r.x, r.spans.iter().map(|s| s.text.trim_end().to_string()).collect::<String>())).collect::<Vec<_>>()
        };
        // Two narrow Thai letters group (the control case).
        assert_eq!(pieces(&screen("\u{e01}\u{e02}".as_bytes())), vec![(0.0, "\u{e01}\u{e02}".to_string())]);
        let ambiguous = crate::screen::Look { ambiguous_wide: true, ..crate::screen::Look::default() };
        let mut s = Screen::with_look(80, 24, crate::palette::Palette::default(), ambiguous);
        s.feed("\u{e01}\u{a7}\u{e02}".as_bytes());
        assert_eq!(pieces(&s), vec![(0.0, "\u{e01}".to_string()), (10.0, "\u{a7}".to_string()), (30.0, "\u{e02}".to_string())]);
        let flag = screen("\u{e01}\u{1f1e6}\u{e02}".as_bytes());
        assert_eq!(pieces(&flag), vec![(0.0, "\u{e01}".to_string()), (10.0, "\u{1f1e6}".to_string()), (30.0, "\u{e02}".to_string())]);
    }

    /// S3 (13n x 13o): U+200B in a cell of its own draws as a space, so the ASCII run around it
    /// stays one piece and every later character keeps its column.
    #[test]
    fn zwsp_cell_keeps_columns() {
        let s = screen("a\u{200B}b".as_bytes());
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        let rows: Vec<(f32, String)> = f.rows.iter().map(|r| (r.x, r.spans.iter().map(|s| s.text.trim_end().to_string()).collect())).collect();
        assert_eq!(rows, vec![(0.0, "a b".to_string())]);
    }

    fn normal_screen(text: &str, form: crate::encoding::Form) -> Screen {
        let mut s = Screen::with_look(80, 24, crate::palette::Palette::default(), crate::screen::Look { normalization: form, ..crate::screen::Look::default() });
        s.feed(text.as_bytes());
        s
    }

    /// Unicode Normalization (13o Task 8): the span text is the cell's text in the profile's
    /// form (S1: before the ligature, box and font decisions that read it).
    #[test]
    fn normalization_form_reaches_the_drawn_text() {
        use crate::encoding::Form;
        let draw = |s: &Screen| {
            let mut f = Frame::default();
            pane_with(&mut f, s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
            f.rows.iter().map(|r| (r.x, r.spans.iter().map(|s| s.text.trim_end().to_string()).collect::<String>())).collect::<Vec<_>>()
        };
        assert_eq!(draw(&normal_screen("e\u{301}x", Form::Nfc)), vec![(0.0, "\u{e9}".to_string()), (10.0, "x".to_string())]);
        assert_eq!(draw(&normal_screen("\u{e9}x", Form::Nfd)), vec![(0.0, "e\u{301}".to_string()), (10.0, "x".to_string())]);
        assert_eq!(draw(&normal_screen("e\u{301}x", Form::None)), vec![(0.0, "e\u{301}".to_string()), (10.0, "x".to_string())]);
    }

    /// S12 (13o x 13p): the offscreen band's text is in the profile's normalization form, like
    /// the pane's own rows.
    #[test]
    fn offscreen_band_normalizes() {
        use crate::encoding::Form;
        let band = |s: &Screen| {
            let mut f = Frame::default();
            offscreen_band(&mut f, s, RECT, (0.0, 0.0), CELL, 0, ([0.0; 4], [1.0; 4]), crate::render::DEFAULT_FACE, &[]);
            f.rows.iter().map(|r| r.spans.iter().map(|s| s.text.as_str()).collect::<String>()).collect::<Vec<_>>()
        };
        assert_eq!(band(&normal_screen("\u{e9}x", Form::Nfd)), vec!["e\u{301}".to_string(), "x".to_string()]);
        assert_eq!(band(&normal_screen("e\u{301}x", Form::Nfc)), vec!["\u{e9}".to_string(), "x".to_string()]);
        assert_eq!(band(&normal_screen("e\u{301}x", Form::None)), vec!["e\u{301}".to_string(), "x".to_string()]);
    }

    /// 13m bidi and 13j cells: the display order, the cells and the columns of a row are the
    /// same with or without normalization; only the cell text differs.
    #[test]
    fn normalization_keeps_bidi_order_and_columns() {
        use crate::encoding::Form;
        let text = "e\u{301}b \u{5d0}\u{5d1}";
        let xs = |form| {
            let s = normal_screen(text, form);
            let mut f = Frame::default();
            pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
            (piece_x(&f, '\u{5d0}'), piece_x(&f, '\u{5d1}'), piece_x(&f, 'b'), s.visual_col(0, 3), s.visual_col(0, 4))
        };
        assert_eq!(xs(Form::Nfc), xs(Form::None));
        assert_eq!(xs(Form::Nfc).0, Some(40.0));
    }

    fn table_prefs(non_ascii: bool, extra: &[crate::font_table::Entry]) -> DrawPrefs {
        use crate::font_table::{Config, Entry};
        let mut entries = vec![
            Entry { start: 0x41, count: 26, destination: Some(0x10000), font_name: "Consolas".into(), point_size: None },
            Entry { start: 0xE000, count: 0x100, destination: None, font_name: "Symbols".into(), point_size: Some(9.0) },
        ];
        entries.extend_from_slice(extra);
        DrawPrefs {
            ligatures: crate::fonts::LigatureRules { ascii: false, non_ascii, prefer_speed: true, level: 2 },
            table: Some(std::sync::Arc::new(Config::with_entries(entries))),
            ..DrawPrefs::default()
        }
    }

    /// The pieces of a screen as (x, [(text, font)]).
    fn table_pieces(text: &str, prefs: &DrawPrefs) -> Vec<(f32, Vec<(String, u16)>)> {
        let s = screen(text.as_bytes());
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), prefs, None, crate::render::DEFAULT_FACE, None);
        f.rows.iter().map(|r| (r.x, r.spans.iter().map(|s| (s.text.trim_end().to_string(), s.font)).collect())).collect()
    }

    /// Special Font Config (Task 9): a table range is its own piece in its own font, the code
    /// points an entry remaps are the ones drawn, and a range boundary ends a piece even when
    /// Non-ASCII Ligatures groups the neighbors (a font cannot join across fonts, P7).
    #[test]
    fn table_ranges_split_pieces_and_remap() {
        // Entries sort by the code points the program sends: 1 is the 0xE000 range, 2 sends 0x10000.. and draws 0x41.. of Consolas.
        let off = table_prefs(false, &[]);
        let p = table_pieces("a\u{10000}\u{10005}b\u{e0b0}\u{e0b1}c\u{3a9}", &off);
        assert_eq!(
            p,
            vec![
                (0.0, vec![("a".to_string(), 0)]),
                (10.0, vec![("A".to_string(), 2)]),
                (20.0, vec![("F".to_string(), 2)]),
                (30.0, vec![("b".to_string(), 0)]),
                (40.0, vec![("\u{e0b0}".to_string(), 1)]),
                (50.0, vec![("\u{e0b1}".to_string(), 1)]),
                (60.0, vec![("c".to_string(), 0)]),
                (70.0, vec![("\u{3a9}".to_string(), 0)]),
            ],
            "{p:?}"
        );
        // Grouping on: neighbors of one entry share a piece, neighbors of two entries never do.
        let on = table_prefs(true, &[]);
        let p = table_pieces("\u{10000}\u{10005}\u{e0b0}\u{e0b1}\u{3a9}", &on);
        assert_eq!(
            p,
            vec![(0.0, vec![("AF".to_string(), 2)]), (20.0, vec![("\u{e0b0}\u{e0b1}".to_string(), 1)]), (40.0, vec![("\u{3a9}".to_string(), 0)])],
            "{p:?}"
        );
        let edge = table_pieces("\u{10019}\u{e000}", &on);
        assert_eq!(edge, vec![(0.0, vec![("Z".to_string(), 2)]), (10.0, vec![("\u{e000}".to_string(), 1)])], "{edge:?}");
        // No table: every character is as it was.
        let none = table_pieces("\u{10000}\u{e0b0}", &DrawPrefs::default());
        assert!(none.iter().all(|(_, spans)| spans.iter().all(|(_, font)| *font == 0)), "{none:?}");
        assert_eq!(none[0].1[0].0, "\u{10000}");
        // A combining mark rides on the remapped base.
        let combined = table_pieces("\u{10000}\u{301}", &off);
        assert_eq!(combined, vec![(0.0, vec![("A\u{301}".to_string(), 2)])], "{combined:?}");
        // A cell the table sends to a code point that is not a character draws as it was sent.
        let bad = crate::font_table::Entry { start: 0xD7FF, count: 3, destination: Some(0x20000), font_name: "Consolas".into(), point_size: None };
        let odd = table_pieces("\u{20001}", &table_prefs(false, &[bad]));
        assert_eq!(odd.len(), 1, "{odd:?}");
    }

    /// Powerline and box glyphs Termurion draws never go through the table (the preflight's T7 to
    /// T9 seam): the glyph is chosen from the character, the table only picks text fonts.
    #[test]
    fn table_never_overrides_drawn_glyphs() {
        let on = DrawPrefs { powerline: true, ..table_prefs(false, &[]) };
        let draw = |text: &str, prefs: &DrawPrefs| {
            let s = screen(text.as_bytes());
            let mut f = Frame::default();
            pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), prefs, None, crate::render::DEFAULT_FACE, None);
            f
        };
        let f = draw("\u{e0b0}", &on);
        assert_eq!((f.glyphs.len(), f.rows.len()), (1, 0), "the Powerline arrow is Termurion's");
        // With Draw Powerline Glyphs off the character is text, in the table's font.
        let f = draw("\u{e0b0}", &table_prefs(false, &[]));
        assert_eq!((f.glyphs.len(), f.rows.len()), (0, 1));
        assert_eq!(f.rows[0].spans[0].font, 1);
        // A box character inside a range stays a glyph.
        let boxes = crate::font_table::Entry { start: 0x2500, count: 0x80, destination: None, font_name: "Consolas".into(), point_size: None };
        let f = draw("\u{2500}", &table_prefs(false, std::slice::from_ref(&boxes)));
        assert_eq!((f.glyphs.len(), f.rows.len()), (1, 0));
        // With the font drawing boxes (DisableCustomBoxDrawing) it is text in the table's font.
        let f = draw("\u{2500}", &DrawPrefs { custom_boxes: false, ..table_prefs(false, &[boxes]) });
        assert_eq!((f.glyphs.len(), f.rows.len()), (0, 1));
        assert!(f.rows[0].spans[0].font >= 1);
    }

    /// What is drawn is the table's code point; what the screen holds, and so what is selected and
    /// copied, is what the program sent (S9).
    #[test]
    fn copy_ignores_the_table_remap() {
        let s = screen("\u{10000}\u{10005}".as_bytes());
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &table_prefs(false, &[]), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f.rows.iter().map(|r| r.spans[0].text.clone()).collect::<Vec<_>>(), vec!["A", "F"]);
        assert_eq!(s.line_text(0).trim_end(), "\u{10000}\u{10005}");
    }

    fn box_glyph(x: f32, y: f32, w: f32) -> CellGlyph {
        CellGlyph { c: '\u{2500}', rect: Rect { x, y, w, h: 20.0 }, color: rgb(1, 2, 3), face: 0, clip: RECT }
    }

    /// What of each glyph shows: its cell clipped to its clip, sorted left to right.
    fn shown(f: &Frame) -> Vec<(f32, f32, f32, f32)> {
        let mut v: Vec<(f32, f32, f32, f32)> = f
            .glyphs
            .iter()
            .map(|g| {
                let (x0, x1) = (g.rect.x.max(g.clip.x), (g.rect.x + g.rect.w).min(g.clip.x + g.clip.w));
                let (y0, y1) = (g.rect.y.max(g.clip.y), (g.rect.y + g.rect.h).min(g.clip.y + g.clip.h));
                (x0, y0, x1 - x0, y1 - y0)
            })
            .collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v
    }

    /// Review Focus 4: Termurion draws the box and block characters (a glyph each, out of the text),
    /// unless `DisableCustomBoxDrawing` leaves them to the font.
    #[test]
    fn box_drawing_switch_follows_iterm2() {
        let s = screen("\u{2500}\u{2500}a".as_bytes());
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f.glyphs.len(), 2, "{:?}", f.glyphs);
        assert_eq!(f.glyphs[0].rect, Rect { x: 0.0, y: 0.0, w: 10.0, h: 20.0 });
        assert_eq!(f.glyphs[1].rect, Rect { x: 10.0, y: 0.0, w: 10.0, h: 20.0 });
        assert_eq!((f.glyphs[0].c, f.glyphs[0].color, f.glyphs[0].clip, f.glyphs[0].face), ('\u{2500}', s.palette.fg, RECT, crate::render::DEFAULT_FACE));
        assert_eq!(f.rows.len(), 1, "only the letter is text");
        assert_eq!((row_text(&f, 0).trim_end(), f.rows[0].x), ("a", 20.0));
        // With the switch on the font draws all three.
        let off = DrawPrefs { custom_boxes: false, ..DrawPrefs::default() };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &off, None, crate::render::DEFAULT_FACE, None);
        assert!(f.glyphs.is_empty());
        assert_eq!((0..f.rows.len()).map(|i| row_text(&f, i).trim_end().to_string()).collect::<String>(), "\u{2500}\u{2500}a");
    }

    #[test]
    fn a_box_cell_ends_the_text_piece_around_it() {
        let s = screen("ab\u{2502}cd".as_bytes());
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!((0..f.rows.len()).map(|i| (f.rows[i].x, row_text(&f, i).trim_end().to_string())).collect::<Vec<_>>(), vec![(0.0, "ab".to_string()), (30.0, "cd".to_string())]);
        assert_eq!(f.glyphs.len(), 1);
        assert_eq!(f.glyphs[0].rect.x, 20.0);
        // The glyph takes the cell's own color.
        let s = screen("\x1b[31m\u{2588}".as_bytes());
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f.glyphs[0].color, s.palette.ansi[1]);
    }

    /// B1(a): a popup over box glyphs cuts them like text: whole, partly, or in two.
    #[test]
    fn glyphs_are_cut_under_popups() {
        let mut f = Frame::default();
        f.glyphs = vec![box_glyph(0.0, 0.0, 10.0), box_glyph(10.0, 0.0, 10.0), box_glyph(20.0, 0.0, 10.0), box_glyph(40.0, 0.0, 10.0), box_glyph(100.0, 0.0, 60.0), box_glyph(0.0, 60.0, 10.0)];
        // A popup from x 15 to 45 over the first row, and one from x 120 to 140 inside the wide glyph.
        cut_out(&mut f, Rect { x: 15.0, y: 0.0, w: 30.0, h: 20.0 }, 20.0);
        cut_out(&mut f, Rect { x: 120.0, y: 0.0, w: 20.0, h: 20.0 }, 20.0);
        assert_eq!(
            shown(&f),
            vec![(0.0, 0.0, 10.0, 20.0), (0.0, 60.0, 10.0, 20.0), (10.0, 0.0, 5.0, 20.0), (45.0, 0.0, 5.0, 20.0), (100.0, 0.0, 20.0, 20.0), (140.0, 0.0, 20.0, 20.0)],
            "the third cell is gone, the second and fourth lose their covered part, the wide one splits"
        );
        // Every piece keeps its cell, so its mask stays the same.
        assert!(f.glyphs.iter().filter(|g| g.rect.w == 60.0).count() == 2);
        // A box drawn over rows (find bar, toast) cuts everything from its left edge on, in the rows it touches.
        let mut f = Frame::default();
        f.glyphs = vec![box_glyph(0.0, 0.0, 10.0), box_glyph(30.0, 0.0, 10.0), box_glyph(30.0, 60.0, 10.0), box_glyph(5.0, 20.0, 10.0)];
        cut_rows_from(&mut f, Rect { x: 20.0, y: 0.0, w: 50.0, h: 30.0 }, 20.0);
        assert_eq!(shown(&f), vec![(0.0, 0.0, 10.0, 20.0), (5.0, 20.0, 10.0, 20.0), (30.0, 60.0, 10.0, 20.0)]);
    }

    /// B1(a), task 6 review: a timestamp label cuts the box glyphs under it as it cuts text, in both
    /// modes (right-aligned over the text, and the Adjacent block).
    #[test]
    fn timestamps_cut_box_glyphs() {
        // Row 3 is y 60; the label block is 100 px wide at the right edge of RECT (800 px).
        let glyphs = || vec![box_glyph(100.0, 60.0, 10.0), box_glyph(695.0, 60.0, 10.0), box_glyph(750.0, 60.0, 10.0), box_glyph(750.0, 0.0, 10.0)];
        let mut f = Frame::default();
        f.glyphs = glyphs();
        timestamps(&mut f, &[(3, "12:00:00".to_string())], RECT, CELL, None, STAMP_COLORS);
        assert_eq!(shown(&f), vec![(100.0, 60.0, 10.0, 20.0), (695.0, 60.0, 5.0, 20.0), (750.0, 0.0, 10.0, 20.0)], "the label's block covers the glyphs under it, nothing else");
        // Adjacent: the block starts at the same x on every labelled row and covers what is under it.
        let col = Rect { x: 700.0, y: 0.0, w: 100.0, h: 200.0 };
        let mut f = Frame::default();
        f.glyphs = glyphs();
        // A block wider than the column extends left over the text, which stops where it starts.
        timestamps(&mut f, &[(3, "2026-10-05 12:00:00 CDT".to_string())], Rect { x: 0.0, y: 0.0, w: 700.0, h: 200.0 }, CELL, Some(col), STAMP_COLORS);
        let x = f.quads.iter().find(|q| q.rect.y == 60.0).map(|q| q.rect.x).expect("the label block");
        assert!(x < 695.0, "the block is wider than the column: {x}");
        let seen = shown(&f);
        assert!(seen.iter().all(|g| g.1 != 60.0 || g.0 + g.2 <= x), "no glyph shows under the block at x {x}: {seen:?}");
        assert!(seen.contains(&(100.0, 60.0, 10.0, 20.0)) && seen.contains(&(750.0, 0.0, 10.0, 20.0)));
        assert!(!seen.iter().any(|g| g.0 == 695.0 && g.1 == 60.0 && g.2 == 10.0), "the glyph at 695 is cut: {seen:?}");
    }

    /// B1(a), task 6 review: the announcement bar hides the box glyphs under it as it hides text.
    #[test]
    fn info_bar_cuts_box_glyphs() {
        let bar = crate::infobar::Bar { id: "x".into(), text: "hi".into(), buttons: vec!["_Yes".into()], important: true };
        let l = crate::infobar::layout(&bar, RECT, CELL);
        let mut f = Frame::default();
        f.glyphs = vec![box_glyph(l.bar.x + 20.0, l.bar.y, 10.0), box_glyph(l.bar.x + 20.0, l.bar.y + l.bar.h + 40.0, 10.0)];
        info_bar(&mut f, &bar, &l, CELL);
        assert_eq!(shown(&f), vec![(l.bar.x + 20.0, l.bar.y + l.bar.h + 40.0, 10.0, 20.0)], "the glyph under the bar is gone, the one below stays");
    }

    /// `clear` then output and a zsh prompt with the CSI 3 J bar up: the bar is a cell plus 8 px
    /// tall and the text starts 2 px down, so it covers the top 6 px of the prompt row. The rest of
    /// that row still shows (it hid the whole prompt while its cursor stayed).
    #[test]
    fn info_bar_keeps_the_row_it_only_partly_covers() {
        let s = screen(b"old\r\n\x1b[H\x1b[2J\x1b[4mUNDER\x1b[0m \x1b[9mSTRIKE\x1b[0m done\r\nadmin@vm ~ % ");
        let bar = crate::infobar::Bar { id: "x".into(), text: "hi".into(), buttons: vec!["_Yes".into()], important: false };
        let l = crate::infobar::layout(&bar, RECT, CELL);
        let text = Rect { y: RECT.y + 2.0, h: RECT.h - 4.0, ..RECT };
        let mut f = Frame::default();
        pane(&mut f, &s, text, CELL, true, &CursorLook::shown(false));
        info_bar(&mut f, &bar, &l, CELL);
        let shown = |needle: &str| f.rows.iter().filter(|r| r.spans.iter().any(|s| s.text.contains(needle))).map(|r| r.clip).find(|c| c.w > 0.0 && c.h > 0.0);
        let bottom = l.bar.y + l.bar.h;
        let prompt = shown("admin@vm").expect("the prompt row shows below the bar");
        assert!(prompt.y >= bottom, "its text is cut at the bar's bottom, not drawn under it: {prompt:?}");
        assert!(shown("UNDER").is_none(), "the row wholly under the bar stays hidden");
    }

    #[test]
    fn lay_over_clips_glyphs() {
        let mut f = Frame::default();
        f.glyphs = vec![box_glyph(0.0, 0.0, 10.0), box_glyph(0.0, 40.0, 10.0)];
        let mut layer = Frame::default();
        layer.glyphs = vec![box_glyph(0.0, 0.0, 10.0)];
        let area = Rect { x: 0.0, y: 0.0, w: 100.0, h: 20.0 };
        let under = rgb(0, 0, 0);
        let mut over = f.clone();
        lay_over(&mut over, layer.clone(), area, 0.25, under, 20.0);
        assert_eq!(over.glyphs.len(), 3, "a faint bar leaves the sessions' glyphs");
        let mut over = f;
        lay_over(&mut over, layer, area, 1.0, under, 20.0);
        assert_eq!(over.glyphs.len(), 2, "an opaque bar hides the glyph behind it and brings its own");
        assert!(over.glyphs.iter().any(|g| g.rect.y == 40.0));
        assert!(over.glyphs.iter().any(|g| g.rect.y == 0.0 && g.color == rgb(1, 2, 3)), "full alpha keeps the layer's color");
    }

    /// Task 5 fix 1: Thin Strokes on dark backgrounds is decided per cell, as iTerm2 does (the
    /// cell's background against its text, `iTermTextDrawingHelper.m:3045`), not once per pane.
    #[test]
    fn thin_strokes_follow_each_cells_colors() {
        use crate::fonts::{MaskMode, MaskRules};
        let prefs = DrawPrefs { masks: MaskRules { thin: 2, retina: false, ..MaskRules::STOCK }, ..DrawPrefs::default() };
        let thin = MaskMode::Thin.code();
        let mask_of = |s: &Screen, text: &str| {
            let mut f = Frame::default();
            pane_with(&mut f, s, RECT, CELL, false, &CursorLook::shown(false), &prefs, None, crate::render::DEFAULT_FACE, None);
            f.rows.iter().flat_map(|r| r.spans.iter()).find(|sp| sp.text.trim_end() == text).map(|sp| sp.mask).unwrap_or(255)
        };
        // A dark pane: its own text is lighter than its background, so it thins; black text on a
        // white cell is darker than its cell, so it does not.
        let dark = screen(b"a\x1b[30;47mb");
        assert_eq!((mask_of(&dark, "a"), mask_of(&dark, "b")), (thin, MaskMode::Smooth.code()));
        // A light pane: dark text on light does not thin; white text on a blue cell does.
        let mut light = screen(b"a\x1b[97;44mb");
        light.palette.bg = rgb(255, 255, 255);
        light.palette.fg = rgb(0, 0, 0);
        assert_eq!((mask_of(&light, "a"), mask_of(&light, "b")), (MaskMode::Smooth.code(), thin));
    }

    #[test]
    fn a_red_background_makes_a_quad() {
        let s = screen(b"\x1b[41mX");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        let red = rgba(s.palette.ansi[1], 1.0);
        assert!(f.quads.iter().any(|q| q.color == red && q.rect == Rect { x: 0.0, y: 0.0, w: 10.0, h: 20.0 }), "{:?}", f.quads);
    }

    #[test]
    fn rows_carry_the_text() {
        let s = screen(b"hello\r\nworld");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        assert_eq!(row_text(&f, 0).trim_end(), "hello");
        assert_eq!(row_text(&f, 1).trim_end(), "world");
        assert_eq!((f.rows[1].x, f.rows[1].y), (0.0, 20.0));
    }

    #[test]
    fn a_tab_draws_as_a_blank_cell() {
        // `ls` on macOS lines its columns up with tabs.
        let s = screen(b"a\tb");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        assert_eq!(row_text(&f, 0).trim_end(), "a       b");
    }

    #[test]
    fn focused_block_cursor_is_a_quad() {
        let s = screen(b"ab");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        let cursor = rgba(s.palette.cursor, 1.0);
        assert!(f.quads.iter().any(|q| q.color == cursor && q.rect.x == 20.0 && q.rect.y == 0.0));
    }

    #[test]
    fn unfocused_pane_is_dimmed_and_cursor_hollow() {
        let s = screen(b"ab");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(true));
        assert!(f.overlay.iter().any(|q| q.rect == RECT));
        assert!(!f.quads.iter().any(|q| q.color == rgba(s.palette.cursor, 1.0)));
    }

    #[test]
    fn hidden_when_unfocused_follows_iterm2() {
        let s = screen(b"ab");
        let cursor = rgba(s.palette.cursor, 1.0);
        let hide = CursorLook { hide_unfocused: true, ..CursorLook::shown(true) };
        // Unfocused with the key on: no box and no hollow edges.
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &hide);
        assert!(!f.quads.iter().any(|q| q.color == cursor));
        assert!(!f.overlay.iter().any(|q| q.color == cursor));
        // Focused: the block quad is there.
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &hide);
        assert!(f.quads.iter().any(|q| q.color == cursor && q.rect.x == 20.0));
        // Key off and unfocused: the four hollow edges, as before.
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(true));
        assert_eq!(f.overlay.iter().filter(|q| q.color == cursor).count(), 4);
    }

    fn see_through(bg_alpha: f32, opaque_colors: bool) -> Highlights<'static> {
        Highlights { matches: &[], color: rgb(0, 0, 0), hover: None, link: rgb(0, 0, 0), labels: &[], notes: &[], dim: crate::dim::Dim::LEGACY, key_cursor: false, bg_alpha, opaque_colors, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(0, 0, 0); 2] }
    }

    /// "X" on red, then a selected "a", then a plain "b".
    fn red_selected_default() -> Screen {
        let mut s = screen(b"\x1b[41mX\x1b[0mab");
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(1)), Side::Left);
        sel.update(Point::new(Line(0), Column(1)), Side::Right);
        s.term_mut().selection = Some(sel);
        s
    }

    fn quad_alpha_at(f: &Frame, x: f32, y: f32) -> Vec<f32> {
        f.quads.iter().filter(|q| q.rect.contains(x, y)).map(|q| q.color[3]).collect()
    }

    #[test]
    fn a_pane_draws_every_row_in_its_face() {
        // The pane's text rows, a find label and a note all take the face `pane_with` is given.
        let mut s = Screen::new(10, 3);
        s.feed(b"hello \xe4\xb8\xad world");
        let mut f = Frame::default();
        let hl = Highlights { matches: &[], color: rgb(255, 255, 0), hover: None, link: rgb(0, 0, 255), labels: &[(crate::find::Pos { row: 0, col: 1 }, "a".to_string())], notes: &[], dim: crate::dim::Dim::LEGACY, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(0, 0, 0); 2] };
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true), &DrawPrefs::default(), Some(&hl), 7, None);
        assert!(f.rows.len() >= 3, "{:?}", f.rows);
        assert!(f.rows.iter().all(|r| r.face == 7), "{:?}", f.rows.iter().map(|r| r.face).collect::<Vec<_>>());
        let mut g = Frame::default();
        pane(&mut g, &s, RECT, CELL, true, &CursorLook::shown(true));
        assert!(!g.rows.is_empty() && g.rows.iter().all(|r| r.face == crate::render::DEFAULT_FACE), "pane() is the default face");
    }

    #[test]
    fn cell_backgrounds_take_the_alpha() {
        let s = red_selected_default();
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), Some(&see_through(0.7, false)), crate::render::DEFAULT_FACE, None);
        assert_eq!(quad_alpha_at(&f, 5.0, 10.0), vec![0.7], "{:?}", f.quads);
        assert_eq!(quad_alpha_at(&f, 15.0, 10.0), vec![0.7], "{:?}", f.quads);
    }

    #[test]
    fn opaque_colors_keep_cells_solid() {
        let s = red_selected_default();
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), Some(&see_through(0.7, true)), crate::render::DEFAULT_FACE, None);
        assert_eq!(quad_alpha_at(&f, 5.0, 10.0), vec![1.0], "{:?}", f.quads);
        assert_eq!(quad_alpha_at(&f, 15.0, 10.0), vec![1.0], "{:?}", f.quads);
        assert_eq!(quad_alpha_at(&f, 25.0, 10.0), vec![0.7], "{:?}", f.quads);
    }

    #[test]
    fn cursor_stays_opaque() {
        let s = screen(b"");
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true), &DrawPrefs::default(), Some(&see_through(0.5, false)), crate::render::DEFAULT_FACE, None);
        let top = f.quads.iter().rev().find(|q| q.rect.contains(5.0, 10.0)).unwrap();
        assert_eq!(top.color, rgba(s.palette.cursor, 1.0), "{:?}", f.quads);
    }

    #[test]
    fn block_cursor_in_a_see_through_pane_keeps_the_cell_background_alpha() {
        let s = screen(b"");
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true), &DrawPrefs::default(), Some(&see_through(0.5, false)), crate::render::DEFAULT_FACE, None);
        assert_eq!(quad_alpha_at(&f, 5.0, 10.0), vec![0.5, 1.0], "{:?}", f.quads);
    }

    #[test]
    fn block_cursor_is_spacing_free() {
        // A line 4 taller than the font's cell: the box is centered and the text takes cursor_text.
        let s = screen(b"ab\x1b[1;2H");
        let mut f = Frame::default();
        let mut look = CursorLook::shown(true);
        look.geometry.base_cell = (20.0, 16.0);
        pane(&mut f, &s, RECT, CELL, true, &look);
        let cursor = rgba(s.palette.cursor, 1.0);
        assert!(f.quads.iter().any(|q| q.color == cursor && q.rect == Rect { x: 10.0, y: 2.0, w: 10.0, h: 16.0 }), "{:?}", &f.quads[..3]);
        let b = f.rows[0].spans.iter().find(|sp| sp.text == "b").unwrap();
        assert_eq!(b.color, s.palette.cursor_text, "the text takes cursor_text");
    }

    #[test]
    fn ime_composition_draws_over_the_grid() {
        use crate::ime::{Drawn, Piece};
        let s = screen(b"hello");
        let cell = (20.0, 20.0);
        let yellow = rgb(255, 255, 0);
        let mut look = CursorLook::shown(true);
        look.geometry.base_cell = (20.0, 20.0);
        look.ime = Some(Drawn { pieces: vec![Piece { row: 0, col: 5, text: "ab".to_string(), cells: 2 }], caret: (0, 7), caret_color: yellow });
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, cell, true, &look);
        let bg = rgba(s.palette.bg, 1.0);
        assert!(f.popups.iter().any(|q| q.color == bg && q.rect == Rect { x: 100.0, y: 0.0, w: 40.0, h: 20.0 }), "{:?}", f.popups);
        let row = f.rows.iter().find(|r| r.spans.iter().any(|sp| sp.text == "ab")).expect("composition text");
        assert_eq!((row.x, row.y), (100.0, 0.0));
        assert_eq!(row.spans[0].color, s.palette.fg);
        assert!(f.overlay.iter().any(|q| q.rect == Rect { x: 100.0, y: 19.0, w: 40.0, h: 1.0 } && q.color == rgba(s.palette.fg, 1.0)), "underline: {:?}", f.overlay);
        assert!(f.overlay.iter().any(|q| q.rect.x == 140.0 && q.rect.w == 2.0 && q.color == rgba(yellow, 1.0)), "caret: {:?}", f.overlay);
        // The grid's cell under the cursor is not a cursor quad: the terminal cursor is hidden.
        let cursor = rgba(s.palette.cursor, 1.0);
        assert!(!f.quads.iter().chain(&f.overlay).any(|q| q.color == cursor), "no terminal cursor");
    }

    #[test]
    fn ime_cell_survives_a_hidden_cursor_and_a_scrolled_view() {
        // A program that hid the cursor: the composition is still at its cell.
        assert_eq!(ime_cell(&screen(b"ab\x1b[?25l")), (0, 2));
        // Scrolled back so the cursor is off the view: the bottom-left of the visible grid.
        let mut s = screen(&b"x\r\n".repeat(60));
        s.term_mut().scroll_display(alacritty_terminal::grid::Scroll::Delta(10));
        assert_eq!(ime_cell(&s), (23, 0));
    }

    #[test]
    fn smooth_blink_fades_the_cursor() {
        // A block at alpha 0.5: the quad is half opaque and the text is halfway to cursor_text.
        let s = screen(b"ab\x1b[1;2H");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook { alpha: 0.5, ..CursorLook::shown(true) });
        assert!(f.quads.iter().any(|q| q.color == rgba(s.palette.cursor, 0.5) && q.rect.x == 10.0), "{:?}", f.quads);
        let b = f.rows[0].spans.iter().find(|sp| sp.text == "b").unwrap();
        assert_eq!(b.color, blend(s.palette.fg, s.palette.cursor_text, 0.5));
        // A beam at alpha 0.5 is a half opaque quad.
        let s = screen(b"ab\x1b[6 q\x1b[1;2H");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook { alpha: 0.5, ..CursorLook::shown(true) });
        assert!(f.overlay.iter().any(|q| q.color == rgba(s.palette.cursor, 0.5)), "{:?}", f.overlay);
        // At 0.001 and below iTerm2 draws no cursor: no quad, and the text keeps its own color.
        let s = screen(b"ab\x1b[1;2H");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook { alpha: 0.0005, ..CursorLook::shown(true) });
        let c = rgba(s.palette.cursor, 1.0)[..3].to_vec();
        assert!(!f.quads.iter().chain(f.overlay.iter()).any(|q| q.color[..3] == c[..]), "{:?}", f.quads);
        assert!(f.rows[0].spans.iter().all(|sp| sp.color == s.palette.fg), "{:?}", f.rows[0].spans);
    }

    #[test]
    fn smart_cursor_draws_its_colors() {
        // White on black, every neighbor black: the box is the text color, the text the background.
        let setup: &[u8] = b"\x1b[38;2;255;255;255m\x1b[48;2;0;0;0m\x1b[2J\x1b[Hab\x1b[1;2H";
        let mut s = screen(setup);
        s.palette.cursor = rgb(255, 0, 0);
        s.palette.cursor_text = rgb(0, 0, 255);
        let smart = CursorLook { smart: Some((0.5, 0.75)), ..CursorLook::shown(true) };
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &smart);
        assert!(f.quads.iter().any(|q| q.color == rgba(rgb(255, 255, 255), 1.0) && q.rect.x == 10.0), "{:?}", f.quads);
        let b = f.rows[0].spans.iter().find(|sp| sp.text == "b").unwrap();
        assert_eq!(b.color, rgb(0, 0, 0));
        // Unfocused: the hollow edges use the profile's cursor color.
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &smart);
        let cc = rgba(s.palette.cursor, 1.0);
        assert!(f.overlay.iter().any(|q| q.color == cc), "{:?}", f.overlay);
        assert!(!f.overlay.iter().any(|q| q.color == rgba(rgb(255, 255, 255), 1.0)), "{:?}", f.overlay);
        // A beam ignores smart colors.
        let mut s = screen(b"\x1b[38;2;255;255;255m\x1b[48;2;0;0;0m\x1b[2J\x1b[Hab\x1b[6 q\x1b[1;2H");
        s.palette.cursor = rgb(255, 0, 0);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &smart);
        assert!(f.overlay.iter().any(|q| q.color == rgba(s.palette.cursor, 1.0)), "{:?}", f.overlay);
        // A neighbor as bright as the text pushes the box to black (the farthest gray); the text keeps the cell background (0.9 from black, past 0.75).
        let s = screen(b"\x1b[38;2;255;255;255m\x1b[48;2;230;230;230m\x1b[2J\x1b[Hab\x1b[1;2H");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &smart);
        assert!(f.quads.iter().any(|q| q.color == rgba(rgb(0, 0, 0), 1.0) && q.rect.x == 10.0), "{:?}", f.quads);
        let b = f.rows[0].spans.iter().find(|sp| sp.text == "b").unwrap();
        assert_eq!(b.color, rgb(230, 230, 230));
    }

    fn with_min_contrast(s: &mut Screen, min: f32) {
        s.palette.min_contrast = min;
    }

    fn span_color(f: &Frame, text: &str) -> Option<Rgb> {
        f.rows.iter().flat_map(|r| r.spans.iter()).find(|sp| sp.text.contains(text)).map(|sp| sp.color)
    }

    #[test]
    fn blink_follows_the_profile() {
        // A blinking "a" on red, then a plain "b".
        let mut s = screen(b"\x1b[41;5ma\x1b[0mb");
        let draw = |s: &Screen, on: bool| {
            let mut f = Frame::default();
            let hl = Highlights { text_blink_on: on, ..see_through(1.0, false) };
            pane_with(&mut f, s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
            f
        };
        let red = rgba(s.palette.ansi[1], 1.0);
        // Not allowed: the off phase hides nothing.
        let f = draw(&s, false);
        assert_eq!(row_text(&f, 0).trim_end(), "ab");
        // Allowed and off: the glyph is gone, the background and the neighbor stay.
        s.blink_allowed = true;
        let f = draw(&s, false);
        assert_eq!(row_text(&f, 0).trim_end(), " b", "{:?}", f.rows);
        assert!(f.quads.iter().any(|q| q.color == red && q.rect.x == 0.0), "background still draws");
        // Allowed and on: drawn.
        let f = draw(&s, true);
        assert_eq!(row_text(&f, 0).trim_end(), "ab");
        // No highlights (previews, screenshots): drawn.
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(row_text(&f, 0).trim_end(), "ab");
    }

    /// Phase B (13l's ruling, from `iTermMetalPerFrameState.m`): a blinking cell in its off phase
    /// draws no underline and no strikethrough either; its neighbors keep theirs.
    #[test]
    fn blink_off_draws_no_underline_or_strike() {
        let mut s = screen(b"\x1b[4;9;5ma\x1b[0;4mb");
        s.blink_allowed = true;
        let draw = |s: &Screen, on: bool| {
            let mut f = Frame::default();
            let hl = Highlights { text_blink_on: on, ..see_through(1.0, false) };
            pane_with(&mut f, s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
            f
        };
        let at = |qs: &[Quad], x: f32| qs.iter().any(|q| q.rect.x >= x && q.rect.x < x + 10.0);
        let f = draw(&s, false);
        assert!(!at(&f.underlines, 0.0), "no underline under the hidden glyph {:?}", f.underlines);
        assert!(!at(&f.strikes, 0.0), "no strikethrough through it {:?}", f.strikes);
        assert!(at(&f.underlines, 10.0), "the neighbor keeps its underline");
        let f = draw(&s, true);
        assert!(at(&f.underlines, 0.0) && at(&f.strikes, 0.0), "on phase draws both");
        // Not allowed: the off phase hides nothing, so the runs stay.
        s.blink_allowed = false;
        let f = draw(&s, false);
        assert!(at(&f.underlines, 0.0) && at(&f.strikes, 0.0));
    }

    /// Phase B (preflight T2 -> T7): a line-style mark takes the pane's text rect, so it stops
    /// at the text's last column and never runs under the scrollbar strip or the stamp column.
    #[test]
    fn line_marks_stay_in_the_text_rect() {
        let text = Rect { x: 5.0, y: 2.0, w: 800.0 - 10.0 - 15.0, h: 480.0 };
        let mut f = Frame::default();
        line_mark(&mut f, text, 3, CELL, rgb(1, 2, 3), false, 77);
        let q = f.overlay[0].rect;
        assert_eq!((q.x, q.y, q.h), (5.0, (2.0 + 2.5 * 20.0f32).round(), 1.0));
        assert!(q.x + q.w <= text.x + text.w, "{q:?} ends inside the text rect");
        assert_eq!(q.w, 770.0);
    }

    /// Phase B: underline, strikethrough and OSC 8 runs on a right-to-left row sit under the
    /// cells where they draw (the display order), and a logical run that is not contiguous on
    /// screen is several runs.
    #[test]
    fn underline_runs_follow_the_display_order() {
        let xs = |qs: &[Quad]| -> Vec<(f32, f32)> { qs.iter().map(|q| (q.rect.x, q.rect.x + q.rect.w)).collect() };
        let draw = |bytes: &str| {
            let s = screen(bytes.as_bytes());
            let mut f = Frame::default();
            pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
            f
        };
        // Underline only the aleph of aleph bet gimel. A hebrew row draws gimel bet aleph from
        // the left, so the aleph is the third cell: x 20..30, never 0..10.
        let f = draw("\x1b[4m\u{5d0}\x1b[0m\u{5d1}\u{5d2}");
        assert_eq!(xs(&f.underlines), vec![(20.0, 30.0)], "the aleph draws third");
        // Strike only the bet: the middle cell either way, so a strike on the gimel pins order too.
        let f = draw("\u{5d0}\u{5d1}\x1b[9m\u{5d2}");
        assert_eq!(xs(&f.strikes), vec![(0.0, 10.0)], "the gimel draws first");
        // An OSC 8 link over the aleph only of "ab " + aleph bet: the aleph draws at column 4.
        let f = draw("ab \x1b]8;;http://x\x07\u{5d0}\x1b]8;;\x07\u{5d1}");
        let u = xs(&f.underlines);
        assert!(!u.is_empty() && u.iter().all(|&(a, b)| a >= 40.0 && b <= 50.0), "the link is a dash under column 4 only: {u:?}");
        // A pair that crosses a direction change: a, aleph, bet, b with the underline on logical
        // cells 0 and 1 (a and aleph). Display order is a, bet, aleph, b: columns 0 and 2, two runs.
        let f = draw("\x1b[4ma\u{5d0}\x1b[0m\u{5d1}b");
        assert_eq!(xs(&f.underlines), vec![(0.0, 10.0), (20.0, 30.0)], "two runs, not one");
    }

    /// The x of the first text piece holding `ch`.
    fn piece_x(f: &Frame, ch: char) -> Option<f32> {
        f.rows.iter().find(|r| r.spans.iter().any(|sp| sp.text.contains(ch))).map(|r| r.x)
    }

    #[test]
    fn bidi_rows_draw_in_display_order() {
        let mut s = screen("ab \u{5d0}\u{5d1}".as_bytes());
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
        assert_eq!(piece_x(&f, '\u{5d1}'), Some(30.0), "bet is drawn at column 3");
        assert_eq!(piece_x(&f, '\u{5d0}'), Some(40.0), "aleph at column 4");
        // Bidi off: logical order.
        s.bidi_rules.enabled = false;
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
        assert_eq!(piece_x(&f, '\u{5d0}'), Some(30.0));
        assert_eq!(piece_x(&f, '\u{5d1}'), Some(40.0));
    }

    #[test]
    fn bidi_mirrors_brackets_and_moves_the_row_together() {
        // aleph ( bet ) on a red background from column 1: the colors travel with their cells,
        // and the brackets are drawn as their counterparts.
        let s = screen("\u{5d0}\x1b[41m(\u{5d1})\x1b[0m".as_bytes());
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
        // Logical: aleph(0) ( (1) bet(2) ) (3). All right to left: ) bet ( aleph, so the
        // logical ")" draws mirrored as "(" at column 0 and "(" as ")" at column 2.
        let at = |col: f32| f.rows.iter().find(|r| r.x == col * 10.0).map(|r| r.spans.iter().map(|sp| sp.text.as_str()).collect::<String>());
        assert_eq!(at(0.0).as_deref(), Some("("), "{:?}", f.rows);
        assert_eq!(at(1.0).as_deref(), Some("\u{5d1}"));
        assert_eq!(at(2.0).as_deref(), Some(")"));
        assert_eq!(at(3.0).as_deref(), Some("\u{5d0}"));
        // The red background of logical cells 1..=3 now covers visual columns 0..=2.
        let red = rgba(s.palette.ansi[1], 1.0);
        assert!(f.quads.iter().any(|q| q.color == red && q.rect.x == 0.0 && q.rect.w == 30.0), "{:?}", f.quads);
    }

    #[test]
    fn bidi_cursor_and_hover_follow_the_display_order() {
        // The cursor sits on the aleph (logical column 3), which draws at column 4.
        let s = screen("ab \u{5d0}\u{5d1}\x1b[1;4H".as_bytes());
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        let cursor = rgba(s.palette.cursor, 1.0);
        let box_quad = f.quads.iter().find(|q| q.color == cursor).expect("the block cursor");
        assert_eq!(box_quad.rect.x, 40.0);
        // Its text is the aleph, in the cursor text color, at the same cell.
        let at = f.rows.iter().find(|r| r.x == 40.0).unwrap();
        assert_eq!(at.spans[0].text, "\u{5d0}");
        assert_eq!(at.spans[0].color, s.palette.cursor_text);
    }

    /// P9: an explicit override riding on an Arabic cell never reaches the shaper, which would
    /// run its own bidi over the joined piece and honor it.
    #[test]
    fn arabic_runs_drop_explicit_controls() {
        let piece_text = |bytes: &str| {
            let s = screen(bytes.as_bytes());
            let mut f = Frame::default();
            pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
            let piece = f.rows.iter().find(|r| r.spans.iter().any(|sp| sp.text.contains('\u{633}'))).unwrap();
            piece.spans.iter().map(|sp| sp.text.as_str()).collect::<String>()
        };
        let plain = piece_text("x \u{633}\u{644}\u{627}\u{645}");
        for ctl in ['\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}'] {
            assert_eq!(piece_text(&format!("x \u{633}{ctl}\u{644}\u{627}\u{645}")), plain, "{ctl:?} must not reach the shaper");
        }
    }

    #[test]
    fn arabic_runs_are_one_piece() {
        // Each letter alone would lose its joining forms (P8): the run is one piece, in
        // logical order, at its visual start.
        let s = screen("x \u{633}\u{644}\u{627}\u{645}".as_bytes());
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
        let piece = f.rows.iter().find(|r| r.spans.iter().any(|sp| sp.text.contains('\u{633}'))).unwrap();
        let text: String = piece.spans.iter().map(|sp| sp.text.as_str()).collect();
        assert_eq!(text, "\u{633}\u{644}\u{627}\u{645}");
        assert_eq!(piece.x, 20.0);
    }

    /// Seam S2 (13m x 13n): a box line Termurion draws takes the cell's color AFTER minimum
    /// contrast, as text does; a block character is exempt (`contrastIneligible`,
    /// `iTermAttributedStringBuilder.m:755`) and keeps its own color.
    #[test]
    fn box_glyph_follows_minimum_contrast() {
        // Gray box line and gray full block on the same gray.
        let gray = rgb(100, 100, 100);
        let mut s = screen("\x1b[38;2;100;100;100m\x1b[48;2;100;100;100m\u{2500}\u{2588}".as_bytes());
        with_min_contrast(&mut s, 0.5);
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        let color = |c: char| f.glyphs.iter().find(|g| g.c == c).map(|g| g.color);
        let adjusted = crate::contrast::apply(gray, gray, 0.5);
        assert_ne!(adjusted, gray, "the rule moves gray on gray");
        assert_eq!(color('\u{2500}'), Some(adjusted), "{:?}", f.glyphs);
        assert_eq!(color('\u{2588}'), Some(gray), "a block keeps its color");
    }

    /// Seam S4 (13m x 13n): a box glyph on a right-to-left row draws at its VISUAL column, with
    /// the row's display order, right justification included.
    #[test]
    fn box_glyphs_follow_the_display_order() {
        // ab, space, aleph, box line, bet, gimel: the right-to-left run 3..=6 reverses, so the
        // box line (logical 4) draws at column 5.
        let s = screen("ab \u{5d0}\u{2502}\u{5d1}\u{5d2}".as_bytes());
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
        assert_eq!(s.visual_col(0, 4), 5);
        assert_eq!(f.glyphs.iter().map(|g| (g.c, g.rect.x)).collect::<Vec<_>>(), vec![('\u{2502}', 50.0)]);
        // A right-to-left paragraph sits at the right edge; its box glyph moves with it.
        let mut s2 = screen("\u{5d0}\u{2502}\u{5d1}".as_bytes());
        s2.bidi_rules.detect_direction = true;
        s2.bidi_rules.right_justify = true;
        let visual = s2.visual_col(0, 1);
        assert!(visual > 2, "right-justified: {visual}");
        let mut f = Frame::default();
        pane(&mut f, &s2, RECT, CELL, false, &CursorLook::shown(false));
        assert_eq!(f.glyphs.iter().map(|g| g.rect.x).collect::<Vec<_>>(), vec![visual as f32 * CELL.0]);
    }

    /// Task 7: a wide Powerline symbol is one glyph two cells wide; the grid keeps one cell.
    #[test]
    fn powerline_glyphs_follow_iterm2() {
        let on = DrawPrefs { powerline: true, powerline_wide: true, powerline_extended: true, ..DrawPrefs::default() };
        let draw = |s: &Screen, prefs: &DrawPrefs| {
            let mut f = Frame::default();
            pane_with(&mut f, s, RECT, CELL, false, &CursorLook::shown(false), prefs, None, crate::render::DEFAULT_FACE, None);
            f
        };
        let s = screen("\u{E0B8}x".as_bytes());
        let f = draw(&s, &on);
        assert_eq!(f.glyphs.iter().map(|g| (g.c, g.rect.x, g.rect.w)).collect::<Vec<_>>(), vec![('\u{E0B8}', 0.0, 2.0 * CELL.0)], "two cells wide at column 0");
        assert_eq!(f.rows.iter().map(|r| (r.x, r.spans.iter().map(|s| s.text.as_str()).collect::<String>().trim_end().to_string())).collect::<Vec<_>>(), vec![(CELL.0, "x".to_string())], "x stays at column 1");
        // The wide key off: one cell. The profile switch off: no glyph, the font draws it.
        let narrow = draw(&s, &DrawPrefs { powerline_wide: false, ..on.clone() });
        assert_eq!(narrow.glyphs.iter().map(|g| g.rect.w).collect::<Vec<_>>(), vec![CELL.0]);
        assert!(draw(&s, &DrawPrefs { powerline: false, ..on.clone() }).glyphs.is_empty());
        // An extended symbol only with the extended key; a core one always.
        let s2 = screen("\u{E0C0}\u{E0B0}".as_bytes());
        assert_eq!(draw(&s2, &on).glyphs.len(), 2);
        let core_only = draw(&s2, &DrawPrefs { powerline_extended: false, ..on.clone() });
        assert_eq!(core_only.glyphs.iter().map(|g| g.c).collect::<Vec<_>>(), vec!['\u{E0B0}']);
        // The symbol takes the cell's color and ends the text piece around it.
        let s3 = screen("a\u{E0B0}b".as_bytes());
        let f = draw(&s3, &on);
        assert_eq!(f.glyphs.len(), 1);
        assert_eq!(f.rows.len(), 2, "a and b are separate pieces");
    }

    /// Seam S4 (13m x 13n), Task 7: a wide Powerline glyph on a right-to-left row sits at the
    /// visual column of its cell, two cells wide, and the grid width is unchanged.
    #[test]
    fn powerline_wide_in_rtl_row() {
        let on = DrawPrefs { powerline: true, ..DrawPrefs::default() };
        // A right-to-left paragraph of aleph, bet, the symbol and x: the symbol and x are one
        // left-to-right run to the left of the Hebrew, so the symbol (logical 2) is not at column 2.
        let mut s = screen("\u{5d0}\u{5d1}\u{E0B8}x".as_bytes());
        s.bidi_rules.detect_direction = true;
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &on, None, crate::render::DEFAULT_FACE, None);
        let visual = s.visual_col(0, 2);
        assert_ne!(visual, 2, "the display order moved the symbol");
        assert_eq!(f.glyphs.iter().map(|g| (g.c, g.rect.x, g.rect.w)).collect::<Vec<_>>(), vec![('\u{E0B8}', visual as f32 * CELL.0, 2.0 * CELL.0)]);
        // A right-to-left paragraph sits at the right edge; the glyph moves with it.
        let mut s2 = screen("\u{5d0}\u{E0B8}\u{5d1}".as_bytes());
        s2.bidi_rules.detect_direction = true;
        s2.bidi_rules.right_justify = true;
        let visual = s2.visual_col(0, 1);
        assert!(visual > 2, "right-justified: {visual}");
        let mut f = Frame::default();
        pane_with(&mut f, &s2, RECT, CELL, false, &CursorLook::shown(false), &on, None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f.glyphs.iter().map(|g| (g.rect.x, g.rect.w)).collect::<Vec<_>>(), vec![(visual as f32 * CELL.0, 2.0 * CELL.0)]);
    }

    /// Seam S7 (13m x 13n): a blinking box line blinks with the text, and a cell under a label
    /// draws no box glyph.
    #[test]
    fn blinking_box_glyph_follows_the_phase() {
        let mut s = screen("\x1b[5m\u{2500}\x1b[0m\u{2502}".as_bytes());
        s.blink_allowed = true;
        let draw = |hl: &Highlights| {
            let mut f = Frame::default();
            pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), Some(hl), crate::render::DEFAULT_FACE, None);
            f.glyphs.iter().map(|g| (g.c, g.rect.x)).collect::<Vec<_>>()
        };
        assert_eq!(draw(&Highlights { text_blink_on: true, ..see_through(1.0, false) }), vec![('\u{2500}', 0.0), ('\u{2502}', 10.0)]);
        assert_eq!(draw(&Highlights { text_blink_on: false, ..see_through(1.0, false) }), vec![('\u{2502}', 10.0)], "the off phase hides the blinking one only");
        let labels = [(crate::find::Pos { row: 0, col: 1 }, "x".to_string())];
        assert_eq!(draw(&Highlights { labels: &labels, ..see_through(1.0, false) }), vec![('\u{2500}', 0.0)], "a label hides the glyph under it");
    }

    #[test]
    fn contrast_applies_per_cell() {
        // Gray on the same gray: unreadable until minimum contrast moves it.
        let mut s = screen(b"\x1b[38;2;100;100;100m\x1b[48;2;100;100;100mab");
        with_min_contrast(&mut s, 0.5);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
        let c = span_color(&f, "ab").unwrap();
        assert!(c.r > 200, "dark gray on itself goes toward white: {c:?}");
        assert_eq!(c, crate::contrast::apply(rgb(100, 100, 100), rgb(100, 100, 100), 0.5));
        // On a light background the text goes dark.
        let mut s = screen(b"\x1b[38;2;250;250;250m\x1b[48;2;250;250;250mab");
        with_min_contrast(&mut s, 0.5);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
        let c = span_color(&f, "ab").unwrap();
        assert!(c.r < 130 && c.r > 115, "{c:?}");
        // Zero keeps the palette color.
        let mut s = screen(b"\x1b[38;2;128;128;128m\x1b[48;2;128;128;128mab");
        with_min_contrast(&mut s, 0.0);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
        assert_eq!(span_color(&f, "ab"), Some(rgb(128, 128, 128)));
        // 13l seam S1: a default-colored underline follows the adjusted text color; an SGR 58
        // color is left alone.
        let mut s = screen(b"\x1b[4;38;2;100;100;100m\x1b[48;2;100;100;100ma\x1b[58;2;0;255;0mb");
        with_min_contrast(&mut s, 0.5);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
        let adjusted = crate::contrast::apply(rgb(100, 100, 100), rgb(100, 100, 100), 0.5);
        let ul = |x: f32| f.underlines.iter().find(|q| q.rect.x == x).map(|q| q.color);
        assert_eq!(ul(0.0), Some(rgba(adjusted, 1.0)), "follows the adjusted fg");
        assert_eq!(ul(10.0), Some(rgba(rgb(0, 255, 0), 1.0)), "SGR 58 does not");
    }

    fn sub_at(r1: usize, c1: usize, r2: usize, c2: usize) -> crate::seltext::Sub {
        let at = |row, col| crate::find::Pos { row, col };
        crate::seltext::Sub { start: at(r1, c1), end: at(r2, c2), mode: crate::seltext::Mode::Character, window: None, connected: false }
    }

    /// Review Focus 4: each selection draws, as the live one does.
    #[test]
    fn every_selection_is_drawn() {
        let mut s = screen(b"aaaa\r\nbbbb\r\ncccc");
        s.palette.selection = rgb(10, 20, 30);
        let subs = [sub_at(0, 1, 0, 2), sub_at(2, 0, 2, 1)];
        let hl = Highlights { selections: &subs, ..see_through(1.0, false) };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        let mut drawn: Vec<(f32, f32, f32)> = f.quads.iter().filter(|q| q.color == rgba(rgb(10, 20, 30), 1.0)).map(|q| (q.rect.x, q.rect.y, q.rect.w)).collect();
        drawn.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(drawn, vec![(0.0, 40.0, 20.0), (10.0, 0.0, 20.0)], "rows 0 and 2 only, row 1 untouched: {:?}", f.quads);
    }

    /// Cells selected twice are not selected (`iTermSelection.m:1278-1300`), as a copy has them.
    #[test]
    fn overlapping_selections_toggle_the_highlight() {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let mut s = screen(b"aaaaaaaa\r\nbbbbbbbb");
        s.palette.selection = rgb(10, 20, 30);
        let at = |col| Point::new(Line(0), Column(col));
        let mut live = Selection::new(SelectionType::Simple, at(2), Side::Left);
        live.update(at(5), Side::Right);
        s.set_selection(Some(live), crate::seltext::Mode::Character);
        // Row 0: an extra over the live one. Row 1: two extras over each other.
        let subs = [sub_at(0, 4, 0, 6), sub_at(1, 0, 1, 3), sub_at(1, 2, 1, 5)];
        let hl = Highlights { selections: &subs, ..see_through(1.0, false) };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        let mut drawn: Vec<(f32, f32, f32)> = f.quads.iter().filter(|q| q.color == rgba(rgb(10, 20, 30), 1.0)).map(|q| (q.rect.y, q.rect.x, q.rect.w)).collect();
        drawn.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(drawn, vec![(0.0, 20.0, 20.0), (0.0, 60.0, 10.0), (20.0, 0.0, 20.0), (20.0, 40.0, 20.0)]);
    }

    #[test]
    fn sub_contains_follows_the_mode_and_window() {
        let mut b = sub_at(0, 1, 2, 2);
        b.mode = crate::seltext::Mode::Box;
        assert!(sub_contains(&b, 1, 2, 10) && sub_contains(&b, 1, 1, 10));
        assert!(!sub_contains(&b, 1, 0, 10) && !sub_contains(&b, 1, 3, 10) && !sub_contains(&b, 3, 1, 10));
        let mut w = sub_at(0, 5, 1, 1);
        w.window = Some((0, 6));
        assert!(sub_contains(&w, 0, 6, 10) && sub_contains(&w, 0, 5, 10) && sub_contains(&w, 1, 0, 10));
        assert!(!sub_contains(&w, 0, 7, 10) && !sub_contains(&w, 0, 4, 10) && !sub_contains(&w, 1, 2, 10));
        // A plain run: partial first and last rows, whole rows between.
        let r = sub_at(0, 8, 2, 1);
        assert!(sub_contains(&r, 0, 9, 10) && sub_contains(&r, 1, 0, 10) && sub_contains(&r, 2, 1, 10));
        assert!(!sub_contains(&r, 0, 7, 10) && !sub_contains(&r, 2, 2, 10));
    }

    /// 13m Task 1: an extra over text the color of the selection is adjusted like the live one.
    #[test]
    fn extra_selections_adjust_against_the_selection_color() {
        let mut s = screen(b"\x1b[38;2;100;100;100mhello");
        s.palette.selection = rgb(100, 100, 100);
        s.palette.selected_text = None;
        with_min_contrast(&mut s, 0.5);
        let subs = [sub_at(0, 0, 0, 1)];
        let hl = Highlights { selections: &subs, ..see_through(1.0, false) };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        let sel_text = span_color(&f, "he").unwrap();
        assert_eq!(sel_text, crate::contrast::apply(rgb(100, 100, 100), rgb(100, 100, 100), 0.5));
    }

    /// 13m Task 6: an extra over logical column 3 of a right-to-left row shades visual column 4.
    #[test]
    fn extra_selection_follows_the_display_order() {
        let mut s = screen("ab \u{5d0}\u{5d1}".as_bytes());
        s.palette.selection = rgb(10, 20, 30);
        let subs = [sub_at(0, 3, 0, 3)];
        let hl = Highlights { selections: &subs, ..see_through(1.0, false) };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        let drawn: Vec<(f32, f32)> = f.quads.iter().filter(|q| q.color == rgba(rgb(10, 20, 30), 1.0)).map(|q| (q.rect.x, q.rect.w)).collect();
        assert_eq!(drawn, vec![(40.0, 10.0)], "{:?}", f.quads);
    }

    #[test]
    fn extra_selection_is_boosted_like_the_live_one() {
        let mut s = screen(b"hello ab");
        s.palette.bg = rgb(0, 0, 0);
        s.palette.selection = rgb(200, 100, 0);
        s.palette.selected_text = Some(rgb(100, 200, 100));
        let subs = [sub_at(0, 0, 0, 1)];
        let hl = Highlights { selections: &subs, ..see_through(1.0, false) };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook { boost: 0.5, ..CursorLook::shown(false) }, &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        assert!(f.quads.iter().any(|q| q.color == rgba(rgb(100, 50, 0), 1.0) && q.rect.x == 0.0), "selection background halfway to black: {:?}", f.quads);
        assert_eq!(span_color(&f, "he"), Some(rgb(50, 100, 50)), "selected text is muted");
    }

    #[test]
    fn selected_cells_contrast_against_the_selection_color() {
        let mut s = screen(b"\x1b[38;2;100;100;100mhello");
        s.palette.selection = rgb(100, 100, 100);
        s.palette.selected_text = None;
        with_min_contrast(&mut s, 0.5);
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(0)), Side::Left);
        sel.update(Point::new(Line(0), Column(1)), Side::Right);
        s.term_mut().selection = Some(sel);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false));
        let sel_text = span_color(&f, "he").unwrap();
        assert_ne!(sel_text, rgb(100, 100, 100), "selected text is adjusted against the selection color");
        assert_eq!(sel_text, crate::contrast::apply(rgb(100, 100, 100), rgb(100, 100, 100), 0.5));
    }

    /// 13m final 3: a cell both find-matched (or hovered) and selected adjusts its text against
    /// the selection color that draws, not against the match color.
    #[test]
    fn a_matched_selected_cell_contrasts_against_the_selection() {
        let mut s = screen(b"hello");
        s.palette.selection = rgb(0, 0, 0);
        s.palette.selected_text = None;
        with_min_contrast(&mut s, 1.0);
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(0)), Side::Left);
        sel.update(Point::new(Line(0), Column(0)), Side::Right);
        s.term_mut().selection = Some(sel);
        // A white match color makes the match text black; against the black selection that is
        // unreadable until it is adjusted against the selection.
        let m = [crate::find::Match { start: crate::find::Pos { row: 0, col: 0 }, end: crate::find::Pos { row: 0, col: 0 } }];
        let hl = Highlights { matches: &m, color: rgb(255, 255, 255), ..see_through(1.0, false) };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        let c = span_color(&f, "h").unwrap();
        assert_ne!(c, rgb(0, 0, 0), "black text on the black selection");
        assert_eq!(c, crate::contrast::apply(rgb(0, 0, 0), rgb(0, 0, 0), 1.0));
        // A hovered link over the selection does the same.
        let hl = Highlights { hover: Some(crate::find::Match { start: crate::find::Pos { row: 0, col: 0 }, end: crate::find::Pos { row: 0, col: 0 } }), link: rgb(0, 0, 0), ..see_through(1.0, false) };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        assert_eq!(span_color(&f, "h"), Some(crate::contrast::apply(rgb(0, 0, 0), rgb(0, 0, 0), 1.0)));
    }

    /// An explicit Selected Text Color is adjusted against the selection color too.
    #[test]
    fn an_explicit_selected_text_color_is_adjusted() {
        let mut s = screen(b"hello");
        s.palette.selection = rgb(100, 100, 100);
        s.palette.selected_text = Some(rgb(100, 100, 100));
        with_min_contrast(&mut s, 0.5);
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(0)), Side::Left);
        sel.update(Point::new(Line(0), Column(1)), Side::Right);
        s.term_mut().selection = Some(sel);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false));
        assert_eq!(span_color(&f, "he"), Some(crate::contrast::apply(rgb(100, 100, 100), rgb(100, 100, 100), 0.5)));
    }

    /// A hidden (SGR 8) cell keeps its color whatever the minimum contrast.
    #[test]
    fn hidden_cells_are_exempt_from_contrast() {
        let mut s = screen(b"\x1b[8;38;2;128;128;128m\x1b[48;2;128;128;128mab");
        with_min_contrast(&mut s, 1.0);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
        assert!(f.rows.iter().flat_map(|r| r.spans.iter()).all(|sp| sp.color == rgb(128, 128, 128) || sp.text.trim().is_empty()), "{:?}", f.rows);
    }

    #[test]
    fn contrast_runs_before_mute() {
        let mut s = screen(b"\x1b[38;2;128;128;128m\x1b[48;2;128;128;128mab");
        s.palette.bg = rgb(0, 0, 0);
        with_min_contrast(&mut s, 0.5);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook { boost: 0.5, ..CursorLook::shown(false) });
        let raw = crate::contrast::apply(rgb(128, 128, 128), rgb(128, 128, 128), 0.5);
        let want = crate::cursor_look::mute(raw, s.palette.bg, 0.5);
        assert_eq!(span_color(&f, "ab"), Some(want));
        let wrong = crate::contrast::apply(crate::cursor_look::mute(rgb(128, 128, 128), s.palette.bg, 0.5), crate::cursor_look::mute(rgb(128, 128, 128), s.palette.bg, 0.5), 0.5);
        assert_ne!(want, wrong);
    }

    #[test]
    fn cursor_text_is_not_adjusted() {
        let mut s = screen(b"ab\x1b[1;1H");
        s.palette.cursor = rgb(200, 200, 200);
        s.palette.cursor_text = rgb(200, 200, 200);
        with_min_contrast(&mut s, 1.0);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        assert_eq!(span_color(&f, "a"), Some(rgb(200, 200, 200)));
    }

    #[test]
    fn blocks_keep_their_color() {
        let mut s = screen(b"\x1b[38;2;128;128;128m\x1b[48;2;128;128;128m\xe2\x96\x88\xe2\x94\x80");
        with_min_contrast(&mut s, 1.0);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
        // Both are drawn by Termurion (13n), so their colors are the glyphs'.
        let block = f.glyphs.iter().find(|g| g.c == '\u{2588}').unwrap();
        assert_eq!(block.color, rgb(128, 128, 128), "a block character keeps its foreground");
        let line = f.glyphs.iter().find(|g| g.c == '\u{2500}').unwrap();
        assert_ne!(line.color, rgb(128, 128, 128), "a box line is adjusted");
    }

    #[test]
    fn boost_mutes_all_but_the_cursor() {
        // White on black text, a red cell, Boost 0.5: everything but the cursor is halfway to black.
        let mut s = screen(b"\x1b[38;2;255;255;255m\x1b[48;2;0;0;0m\x1b[2J\x1b[H\x1b[48;2;200;0;0mc\x1b[48;2;0;0;0mab\x1b[1;3H");
        s.palette.bg = rgb(0, 0, 0);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook { boost: 0.5, ..CursorLook::shown(true) });
        let a = f.rows[0].spans.iter().find(|sp| sp.text.contains('a')).unwrap();
        assert_eq!(a.color, rgb(128, 128, 128));
        let b = f.rows[0].spans.iter().find(|sp| sp.text == "b").unwrap();
        assert_eq!(b.color, s.palette.cursor_text, "the cursor's text keeps its color");
        assert!(f.quads.iter().any(|q| q.color == rgba(rgb(100, 0, 0), 1.0) && q.rect.x == 0.0), "{:?}", f.quads);
        assert!(f.quads.iter().any(|q| q.color == rgba(s.palette.cursor, 1.0) && q.rect.x == 20.0), "the cursor is not muted");
        // Boost 0 leaves the text alone.
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        let a = f.rows[0].spans.iter().find(|sp| sp.text.contains('a')).unwrap();
        assert_eq!(a.color, rgb(255, 255, 255));
    }

    #[test]
    fn boost_mutes_the_selection_and_find_matches() {
        // iTerm2 runs the selection and match backgrounds and the text through the muting too
        // (`iTermMetalPerFrameState.m:2191`, `iTermColorMap.m:327-350`, `:514-525`).
        let mut s = screen(b"hello ab");
        s.palette.bg = rgb(0, 0, 0);
        s.palette.selection = rgb(200, 100, 0);
        s.palette.selected_text = Some(rgb(100, 200, 100));
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(0)), Side::Left);
        sel.update(Point::new(Line(0), Column(1)), Side::Right);
        s.term_mut().selection = Some(sel);
        let m = crate::find::find_all(&s, "ab").unwrap();
        let mut f = Frame::default();
        let yellow = rgb(200, 200, 0);
        let hl = Highlights { matches: &m, color: yellow, hover: None, link: yellow, labels: &[], notes: &[], dim: crate::dim::Dim::LEGACY, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(0, 0, 0); 2] };
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook { boost: 0.5, ..CursorLook::shown(false) }, &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        let quad = |c: Rgb, x: f32| f.quads.iter().any(|q| q.color == rgba(c, 1.0) && q.rect.x == x);
        assert!(quad(rgb(100, 50, 0), 0.0), "selection background halfway to black: {:?}", f.quads);
        assert!(quad(rgb(100, 100, 0), 60.0), "match background halfway to black: {:?}", f.quads);
        let text = |t: &str| f.rows[0].spans.iter().find(|sp| sp.text.contains(t)).map(|sp| sp.color);
        assert_eq!(text("he"), Some(rgb(50, 100, 50)), "selected text is muted");
        // The match's own text color (black on this light yellow) is muted toward black too.
        assert_eq!(text("ab"), Some(crate::cursor_look::mute(match_text(yellow), s.palette.bg, 0.5)));
    }

    #[test]
    fn selected_text_without_a_color_is_muted_once() {
        let mut s = screen(b"hello");
        s.palette.bg = rgb(0, 0, 0);
        s.palette.fg = rgb(200, 100, 0);
        s.palette.selected_text = None;
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(0)), Side::Left);
        sel.update(Point::new(Line(0), Column(1)), Side::Right);
        s.term_mut().selection = Some(sel);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook { boost: 0.5, ..CursorLook::shown(false) });
        let text = f.rows[0].spans.iter().find(|sp| sp.text.contains("he")).map(|sp| sp.color);
        assert_eq!(text, Some(rgb(100, 50, 0)), "halfway to black once, not twice");
    }

    #[test]
    fn a_sliding_cursor_is_drawn_at_its_offset() {
        // The real cursor, its shadow and its outline all move with the slide (`CSA:130-155`).
        for (shape, code) in [(CursorShape::Underline, "4"), (CursorShape::Beam, "6")] {
            let s = screen(format!("ab\x1b[{code} q\x1b[1;2H").as_bytes());
            let rest = CursorLook { shadow: true, outline: true, ..CursorLook::shown(true) };
            let slid = CursorLook { offset: (-6.0, 1.5), ..rest.clone() };
            let solid = crate::cursor_look::cursor_rect(&rest.geometry, shape, (0.0, 0.0), CELL, 0, 1, false);
            let (mut a, mut b) = (Frame::default(), Frame::default());
            pane(&mut a, &s, RECT, CELL, true, &rest);
            pane(&mut b, &s, RECT, CELL, true, &slid);
            let color = rgba(s.palette.cursor, 1.0);
            let at = |f: &Frame| f.overlay.iter().find(|q| q.color == color).map(|q| q.rect);
            assert_eq!(at(&a), Some(solid));
            assert_eq!(at(&b), Some(Rect { x: solid.x - 6.0, y: solid.y + 1.5, ..solid }));
            assert_eq!(a.overlay.len(), b.overlay.len());
            for (qa, qb) in a.overlay.iter().zip(&b.overlay) {
                assert_eq!((qb.rect.x, qb.rect.y), (qa.rect.x - 6.0, qa.rect.y + 1.5), "{:?} vs {:?}", qa, qb);
            }
        }
    }

    #[test]
    fn a_smear_is_drawn_in_the_cursor_color() {
        let s = screen(b"ab");
        let hex = [(20.0, 20.0), (60.0, 20.0), (60.0, 20.0), (60.0, 40.0), (20.0, 40.0), (20.0, 40.0)];
        let look = CursorLook { smear: Some(hex), ..CursorLook::shown(true) };
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &look);
        let color = rgba(s.palette.cursor, 1.0);
        let area: f32 = f.overlay.iter().filter(|q| q.color == color && q.rect.w > 20.0).map(|q| q.rect.w * q.rect.h).sum();
        assert_eq!(area, 800.0, "the 40 by 20 hexagon is filled");
        let mut none = Frame::default();
        pane(&mut none, &s, RECT, CELL, true, &CursorLook::shown(true));
        assert!(f.overlay.len() > none.overlay.len());
    }

    fn hdr_prefs(text: Option<f32>, cursor: Option<f32>, headroom: f32) -> DrawPrefs {
        DrawPrefs { hdr: crate::hdr::PaneHdr { headroom, text, cursor }, ..DrawPrefs::default() }
    }

    fn pane_hdr_in(f: &mut Frame, s: &Screen, rect: Rect, focused: bool, draw: &DrawPrefs) {
        pane_with(f, s, rect, CELL, focused, &CursorLook::shown(true), draw, None, crate::render::DEFAULT_FACE, None);
    }

    /// iTerm2 boosts only the focused pane's text, and only on a surface with headroom.
    #[test]
    fn hdr_text_row_gain_only_in_focused_pane() {
        let s = screen(b"hello");
        let draw = hdr_prefs(Some(3.0), None, 4.0);
        let (left, right) = (Rect { w: 400.0, ..RECT }, Rect { x: 400.0, w: 400.0, ..RECT });
        let mut f = Frame::default();
        pane_hdr_in(&mut f, &s, left, true, &draw);
        pane_hdr_in(&mut f, &s, right, false, &draw);
        let (focused, other): (Vec<_>, Vec<_>) = f.rows.iter().partition(|r| r.x < 400.0);
        assert!(!focused.is_empty() && !other.is_empty());
        assert!(focused.iter().all(|r| r.gain == 3.0 && r.spans.iter().all(|s| s.hdr)), "{focused:?}");
        assert!(other.iter().all(|r| r.gain == 1.0 && r.spans.iter().all(|s| !s.hdr)), "{other:?}");
        // The gain follows the display: a request above the headroom is capped by it.
        let mut f = Frame::default();
        pane_hdr_in(&mut f, &s, RECT, true, &hdr_prefs(Some(8.0), None, 2.0));
        assert!(f.rows.iter().all(|r| r.gain == 2.0));
    }

    #[test]
    fn hdr_text_gain_one_on_sdr_surface() {
        let s = screen(b"hello");
        let mut f = Frame::default();
        pane_hdr_in(&mut f, &s, RECT, true, &hdr_prefs(Some(3.0), Some(16.0), 1.0));
        assert!(!f.rows.is_empty());
        assert!(f.rows.iter().all(|r| r.gain == 1.0 && r.spans.iter().all(|s| !s.hdr)));
    }

    /// A cell on a light background keeps its plain color inside a dark profile.
    #[test]
    fn hdr_span_flag_off_over_light_cell_background() {
        let s = screen(b"\x1b[48;2;255;255;255m\x1b[30mW\x1b[0mdark");
        let mut f = Frame::default();
        pane_hdr_in(&mut f, &s, RECT, true, &hdr_prefs(Some(3.0), None, 4.0));
        let spans: Vec<&Span> = f.rows.iter().flat_map(|r| r.spans.iter()).collect();
        let w = spans.iter().find(|s| s.text == "W").expect("the white cell is a span of its own");
        assert!(!w.hdr);
        assert!(spans.iter().any(|s| s.text.starts_with("dark") && s.hdr));
        // A light profile background boosts nothing at all.
        let mut light = screen(b"text");
        light.palette.bg = rgb(255, 255, 255);
        let mut g = Frame::default();
        pane_hdr_in(&mut g, &light, RECT, true, &hdr_prefs(Some(3.0), None, 4.0));
        assert!(g.rows.iter().all(|r| r.gain == 1.0 && r.spans.iter().all(|s| !s.hdr)));
    }

    /// A focused cursor fills at the requested brightness, bounded by the display's headroom.
    /// Scene quads are linear, so the fill is the linear value.
    #[test]
    fn hdr_cursor_fills_above_one() {
        let s = screen(b"ab");
        let mut f = Frame::default();
        pane_hdr_in(&mut f, &s, RECT, true, &hdr_prefs(None, Some(16.0), 4.0));
        let want = crate::hdr::cursor_linear(16.0, 4.0);
        assert_eq!(want, 4.0);
        assert!(f.quads.iter().any(|q| q.color == [want, want, want, 1.0]), "the block cursor fill");
        // An SDR surface, or the setting off, leaves the profile's color.
        for draw in [hdr_prefs(None, Some(16.0), 1.0), hdr_prefs(Some(3.0), None, 4.0)] {
            let mut g = Frame::default();
            pane_hdr_in(&mut g, &s, RECT, true, &draw);
            assert!(g.quads.iter().any(|q| q.color == rgba(s.palette.cursor, 1.0)), "{draw:?}");
            assert!(!g.quads.iter().any(|q| q.color[0] > 1.0));
        }
        // Over a light background nothing goes HDR.
        let mut light = screen(b"ab");
        light.palette.bg = rgb(255, 255, 255);
        let mut g = Frame::default();
        pane_hdr_in(&mut g, &light, RECT, true, &hdr_prefs(None, Some(16.0), 4.0));
        assert!(!g.quads.iter().any(|q| q.color[0] > 1.0));
    }

    /// Every cursor goes HDR white but an unfocused box, which is an outline in the profile's color.
    #[test]
    fn unfocused_box_cursor_keeps_profile_color_under_hdr() {
        let draw = hdr_prefs(None, Some(16.0), 4.0);
        let s = screen(b"ab");
        let mut f = Frame::default();
        pane_hdr_in(&mut f, &s, RECT, false, &draw);
        let profile = rgba(s.palette.cursor, 1.0);
        assert_eq!(f.overlay.iter().filter(|q| q.color == profile).count(), 4, "the four edges of the hollow box");
        assert!(!f.overlay.iter().chain(&f.quads).any(|q| q.color[0] > 1.0));
        // A beam is forced white even unfocused.
        let beam = screen(b"\x1b[6 qab");
        let mut g = Frame::default();
        pane_hdr_in(&mut g, &beam, RECT, false, &draw);
        assert!(g.overlay.iter().any(|q| q.color == [4.0, 4.0, 4.0, 1.0]), "{:?}", g.overlay);
    }

    /// AllowHDR brightens the selected tab's outline white on a wide window, and nothing else.
    #[test]
    fn allow_hdr_brightens_selected_tab_outline() {
        use crate::tab_layout::{self, TabInput};
        use crate::tab_theme::{Inputs, MinimalKnobs, TabStyle, hdr_outline_white, palette};
        let inputs = Inputs { system_dark: false, system_high_contrast: false, focused: true, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 2 };
        let looks = vec![TabLook { title: "one".into(), number: 1, color: Some(rgb(255, 0, 0)), ..TabLook::default() }, TabLook { title: "two".into(), number: 2, ..TabLook::default() }];
        let items: Vec<TabInput> = looks
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::build(&items, 1, 400.0, 0.0, None, &s, &six);
        let area = Rect { x: 0.0, y: 10.0, w: 400.0, h: 24.0 };
        let draw = |white: Option<f32>| {
            let mut f = Frame::default();
            let mut pal = palette(TabStyle::Light, &inputs);
            pal.hdr_white = white;
            tab_bar(&mut f, &looks, 1, &bar, area, 1.0, 0.1, 20.0, true, false, &pal);
            f
        };
        let plain = draw(None);
        let white = |a: f32| rgba(rgb(255, 255, 255), a);
        assert_eq!(plain.quads.iter().filter(|q| q.color == white(0.5)).count(), 4, "today's outer ring");
        // AllowHDR on, wide window with headroom 2: the white is 2.0, the black ring stays.
        let wide = draw(hdr_outline_white(true, 2.0));
        assert_eq!(wide.quads.iter().filter(|q| q.color == [2.0, 2.0, 2.0, 0.5]).count(), 4);
        assert_eq!(wide.quads.iter().filter(|q| q.color == white(0.5)).count(), 0);
        assert_eq!(wide.quads.len(), plain.quads.len());
        // AllowHDR off, or an SDR surface: the frame is today's.
        assert_eq!(hdr_outline_white(false, 2.0), None);
        assert_eq!(hdr_outline_white(true, 1.0), None);
        assert_eq!(draw(hdr_outline_white(false, 2.0)), plain);
        assert_eq!(draw(hdr_outline_white(true, 1.0)), plain);
    }

    /// A frame built with no HDR state at all (default prefs, default `FrameHdr`) is plain: no gain,
    /// no HDR spans, nothing above 1, and it prints as it always did. The golden pane-frame
    /// fixtures pin the same text. HDR settings on a surface without headroom add nothing to it.
    #[test]
    fn sdr_frame_is_unchanged() {
        let s = screen(b"hello \x1b[31mred\x1b[0m");
        let mut plain = Frame::default();
        pane_with(&mut plain, &s, RECT, CELL, true, &CursorLook::shown(true), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(plain.hdr, crate::hdr::FrameHdr::default());
        assert!(!plain.rows.is_empty());
        assert!(plain.rows.iter().all(|r| r.gain == 1.0 && r.spans.iter().all(|s| !s.hdr)));
        assert!(!plain.quads.iter().chain(&plain.overlay).any(|q| q.color[0] > 1.0 || q.color[1] > 1.0 || q.color[2] > 1.0));
        let text = format!("{plain:?}");
        assert!(!text.contains("hdr") && !text.contains("gain") && !text.contains("flags"), "an SDR frame prints as before");
        let mut with_settings = Frame::default();
        pane_hdr_in(&mut with_settings, &s, RECT, true, &hdr_prefs(Some(3.0), Some(16.0), 1.0));
        assert_eq!(with_settings, plain);
    }

    /// The cell under an HDR cursor box is not boosted (the box is HDR white); its neighbors are.
    #[test]
    fn a_cell_under_the_hdr_cursor_is_not_boosted() {
        let s = screen(b"ab\x1b[D");
        let mut f = Frame::default();
        pane_hdr_in(&mut f, &s, RECT, true, &hdr_prefs(Some(3.0), Some(16.0), 4.0));
        let spans: Vec<&Span> = f.rows.iter().flat_map(|r| r.spans.iter()).collect();
        assert!(spans.iter().any(|s| s.text == "a" && s.hdr), "{spans:?}");
        assert!(spans.iter().any(|s| s.text == "b" && !s.hdr), "{spans:?}");
        // Without the HDR cursor the cell keeps the boost.
        let mut g = Frame::default();
        pane_hdr_in(&mut g, &s, RECT, true, &hdr_prefs(Some(3.0), None, 4.0));
        assert!(g.rows.iter().flat_map(|r| r.spans.iter()).all(|s| s.hdr));
    }

    #[test]
    fn polygon_fill_covers_the_shape() {
        let area = |q: &[Quad]| q.iter().map(|q| q.rect.w * q.rect.h).sum::<f32>();
        let mut q = Vec::new();
        fill_polygon(&mut q, &[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], [1.0; 4]);
        assert_eq!(area(&q), 100.0);
        assert!(q.iter().all(|q| q.rect.x >= 0.0 && q.rect.y >= 0.0 && q.rect.x + q.rect.w <= 10.0 && q.rect.y + q.rect.h <= 10.0 && q.color == [1.0; 4]));
        let mut t = Vec::new();
        fill_polygon(&mut t, &[(0.0, 0.0), (10.0, 10.0), (0.0, 10.0)], [1.0; 4]);
        assert!((area(&t) - 50.0).abs() <= 5.0, "{}", area(&t));
        let mut e = Vec::new();
        fill_polygon(&mut e, &[], [1.0; 4]);
        fill_polygon(&mut e, &[(0.0, 0.0), (10.0, 10.0)], [1.0; 4]);
        assert!(e.is_empty());
    }

    #[test]
    fn shadow_and_outline_are_drawn_after_the_cursor() {
        let s = screen(b"ab\x1b[4 q\x1b[1;2H");
        let look = CursorLook { shadow: true, outline: true, ..CursorLook::shown(true) };
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &look);
        let solid = crate::cursor_look::cursor_rect(&look.geometry, CursorShape::Underline, (0.0, 0.0), CELL, 0, 1, false);
        let pos = |c: [f32; 4]| f.overlay.iter().position(|q| q.color == c);
        let cursor = pos(rgba(s.palette.cursor, 1.0)).expect("the underline");
        let shadow_color = if crate::cursor_look::brightness(s.palette.cursor) < 0.5 { [1.0, 1.0, 1.0, 0.5] } else { [0.0, 0.0, 0.0, 0.5] };
        let shadow = pos(shadow_color).expect("the shadow");
        assert!(shadow > cursor);
        assert_eq!(f.overlay[shadow].rect, Rect { x: solid.x, y: solid.y - 1.0, w: solid.w, h: 1.0 });
        let outline: Vec<_> = f.overlay.iter().skip(shadow + 1).filter(|q| q.color == rgba(s.palette.bg, 0.75)).collect();
        assert_eq!(outline.len(), 4, "{:?}", f.overlay);
        // The shadow fades with the smooth blink.
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook { alpha: 0.5, ..look.clone() });
        assert!(f.overlay.iter().any(|q| q.color == [shadow_color[0], shadow_color[1], shadow_color[2], 0.25]), "{:?}", f.overlay);
        // A focused block has neither, and neither has an unfocused hollow box.
        for focus in [true, false] {
            let s = screen(b"ab\x1b[2 q\x1b[1;2H");
            let mut f = Frame::default();
            pane(&mut f, &s, RECT, CELL, focus, &look);
            assert!(!f.overlay.iter().any(|q| q.color == rgba(s.palette.bg, 0.75) || q.color[3] == 0.5), "{:?}", f.overlay);
        }
    }

    #[test]
    fn block_cursor_leaves_the_cell_background_alone() {
        let s = screen(b"\x1b[41ma\x1b[1D");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        let red = rgba(s.palette.ansi[1], 1.0);
        let at = |c| f.quads.iter().position(|q| q.color == c && q.rect.contains(5.0, 10.0));
        assert!(at(red) < at(rgba(s.palette.cursor, 1.0)), "the red run first, the cursor over it: {:?}", f.quads.iter().take(3).collect::<Vec<_>>());
    }

    #[test]
    fn underline_cursor_is_two_points_high() {
        let s = screen(b"ab\x1b[4 q");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        let u = f.overlay.iter().find(|q| q.color == rgba(s.palette.cursor, 1.0)).unwrap();
        assert_eq!(u.rect, Rect { x: 20.0, y: 18.0, w: 10.0, h: 2.0 });
    }

    #[test]
    fn a_hidden_cursor_has_nothing_to_blink() {
        let blinking = |bytes: &[u8]| {
            let mut s = Screen::with_look(80, 24, crate::palette::Palette::default(), crate::screen::Look { cursor_blink: true, ..Default::default() });
            s.feed(bytes);
            s
        };
        assert!(cursor_blinks_shown(&blinking(b"ab")), "a blinking cursor, shown");
        assert!(!cursor_blinks_shown(&blinking(b"ab\x1b[?25l")), "hidden by the program");
        let mut s = blinking(&b"x\r\n".repeat(60));
        assert!(cursor_blinks_shown(&s));
        s.term_mut().scroll_display(alacritty_terminal::grid::Scroll::Delta(10));
        assert!(!cursor_blinks_shown(&s), "scrolled off the view");
    }

    #[test]
    fn fill_polygon_ignores_what_cannot_be_drawn() {
        assert_eq!(polygon_band(&[(0.0, 0.0), (10.0, f32::NAN), (5.0, 10.0)]), None);
        assert_eq!(polygon_band(&[(0.0, f32::INFINITY), (10.0, 0.0), (5.0, 10.0)]), None);
        assert_eq!(polygon_band(&[(f32::NAN, 0.0), (10.0, 0.0), (5.0, 10.0)]), None);
        assert_eq!(polygon_band(&[(0.0, 0.0), (10.0, 1.0e9), (5.0, 10.0)]), None);
        assert_eq!(polygon_band(&[(0.0, 0.5), (10.0, 0.0), (5.0, 10.0)]), Some((0.0, 10.0)));
        // A sane triangle still fills.
        let mut q = Vec::new();
        fill_polygon(&mut q, &[(0.0, 0.0), (10.0, 0.0), (5.0, 10.0)], [1.0; 4]);
        assert!(!q.is_empty());
    }

    #[test]
    fn cursor_cell_reports_wide() {
        assert_eq!(cursor_cell(&screen(b"ab")), Some((0, 2, false)));
        assert_eq!(cursor_cell(&screen("\u{65e5}\x1b[1G".as_bytes())), Some((0, 0, true)));
        assert_eq!(cursor_cell(&screen(b"\x1b[?25l")), None);
    }

    #[test]
    fn beam_cursor_is_one_point_wide() {
        let s = screen(b"ab\x1b[6 q");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        let beam = f.overlay.iter().find(|q| q.color == rgba(s.palette.cursor, 1.0)).unwrap();
        assert_eq!(beam.rect, Rect { x: 20.0, y: 0.0, w: 1.0, h: 20.0 });
    }

    #[test]
    fn default_background_is_not_a_cell_quad() {
        let s = screen(b"abc");
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), Some(&see_through(1.0, false)), crate::render::DEFAULT_FACE, None);
        assert!(f.quads.is_empty(), "{:?}", f.quads);
    }

    /// B1: `margin_fill` is the only margin painter, one layer per pixel: a 0.7 pane's margins
    /// compose to 0.7, never to 0.91.
    #[test]
    fn margin_fill_one_layer_in_a_see_through_pane() {
        let outer = Rect { x: 0.0, y: 0.0, w: 820.0, h: 500.0 };
        let inner = Rect { x: 10.0, y: 10.0, w: 800.0, h: 480.0 };
        let (bg, red) = (rgb(0, 0, 0), rgb(255, 0, 0));
        let mut fill = crate::margins::fill(&[(None, None); 24], bg, true, true);
        fill.rows[2] = (red, bg);
        let mut f = Frame::default();
        margin_fill_alpha(&mut f, outer, inner, 20.0, &fill, bg, 0.7, false, false);
        let a = |x: f32, y: f32| crate::transparency::composite(&f.quads, x, y)[3];
        for (x, y) in [(3.0, 3.0), (815.0, 495.0), (3.0, 100.0), (815.0, 100.0), (3.0, 55.0), (409.0, 3.0)] {
            assert!((a(x, y) - 0.7).abs() < 1e-4, "({x},{y}) {}", a(x, y));
        }
        assert!(a(400.0, 200.0) == 0.0, "the grid is not a margin");
        let area: f32 = f.quads.iter().map(|q| q.rect.w * q.rect.h).sum();
        assert_eq!(area, 820.0 * 500.0 - 800.0 * 480.0, "no pixel is covered twice");
        // A non-default side color is opaque only with Only The Default BG Color Uses Transparency.
        let mut g = Frame::default();
        margin_fill_alpha(&mut g, outer, inner, 20.0, &fill, bg, 0.7, true, false);
        assert!((crate::transparency::composite(&g.quads, 3.0, 55.0)[3] - 1.0).abs() < 1e-4);
        assert!((crate::transparency::composite(&g.quads, 815.0, 55.0)[3] - 0.7).abs() < 1e-4);
    }

    /// In an opaque window a strip the clear color already shows is not drawn; other colors are.
    #[test]
    fn margin_fill_opaque_window_skips_clear_colored_strips() {
        let outer = Rect { x: 0.0, y: 0.0, w: 820.0, h: 500.0 };
        let inner = Rect { x: 10.0, y: 10.0, w: 800.0, h: 480.0 };
        let (bg, red) = (rgb(10, 20, 30), rgb(255, 0, 0));
        let mut f = Frame { clear: rgba(bg, 1.0), ..Default::default() };
        margin_fill(&mut f, outer, inner, 20.0, &crate::margins::fill(&[(None, None); 24], bg, true, true), None);
        assert!(f.quads.is_empty(), "{:?}", f.quads);
        let mut fill = crate::margins::fill(&[(None, None); 24], bg, true, true);
        fill.rows[1] = (red, bg);
        fill.rows[2] = (red, bg);
        margin_fill(&mut f, outer, inner, 20.0, &fill, None);
        assert_eq!(f.quads, vec![Quad { rect: Rect { x: 0.0, y: 30.0, w: 10.0, h: 40.0 }, color: rgba(red, 1.0) }], "two red rows join into one strip");
        // Another pane's color over the window's clear color is drawn everywhere.
        let mut g = Frame { clear: rgba(red, 1.0), ..Default::default() };
        margin_fill(&mut g, outer, inner, 20.0, &crate::margins::fill(&[(None, None); 24], bg, true, true), None);
        let area: f32 = g.quads.iter().map(|q| q.rect.w * q.rect.h).sum();
        assert_eq!(area, 820.0 * 500.0 - 800.0 * 480.0);
    }

    /// A pane with a background image: its veil already shows the pane's color in the margins,
    /// so an opaque strip of that color would hide the image there. Other colors still draw.
    #[test]
    fn margin_fill_keeps_a_background_image_visible() {
        let outer = Rect { x: 0.0, y: 0.0, w: 820.0, h: 500.0 };
        let inner = Rect { x: 10.0, y: 10.0, w: 800.0, h: 480.0 };
        let (bg, red) = (rgb(10, 20, 30), rgb(255, 0, 0));
        let mut f = Frame { clear: rgba(red, 1.0), ..Default::default() };
        let mut fill = crate::margins::fill(&[(None, None); 24], bg, true, true);
        margin_fill(&mut f, outer, inner, 20.0, &fill, Some(bg));
        assert!(f.quads.is_empty(), "the veil shows the image: {:?}", f.quads);
        fill.rows[1] = (red, bg);
        margin_fill(&mut f, outer, inner, 20.0, &fill, Some(bg));
        assert_eq!(f.quads.len(), 0, "red equals the clear color here, so nothing either");
        let mut g = Frame { clear: rgba(rgb(1, 1, 1), 1.0), ..Default::default() };
        margin_fill(&mut g, outer, inner, 20.0, &fill, Some(bg));
        assert_eq!(g.quads, vec![Quad { rect: Rect { x: 0.0, y: 30.0, w: 10.0, h: 20.0 }, color: rgba(red, 1.0) }], "a row's own edge color still draws over the image");
        let mut h = Frame { clear: rgba(rgb(1, 1, 1), 1.0), ..Default::default() };
        margin_fill(&mut h, outer, inner, 20.0, &fill, None);
        assert!(h.quads.len() > 1, "without an image the pane color is drawn");
        let mut a = Frame::default();
        margin_fill_alpha(&mut a, outer, inner, 20.0, &fill, bg, 0.7, false, true);
        assert_eq!(a.quads.len(), 1, "see-through: the pane-colored strips are skipped too");
    }

    #[test]
    fn composited_pixel_alpha_follows_iterm2() {
        let s = red_selected_default();
        let pane = Rect { x: 0.0, y: 0.0, w: 820.0, h: 500.0 };
        let grid = Rect { x: 10.0, y: 10.0, w: 800.0, h: 480.0 };
        let bg = s.palette.bg;
        let build = |opaque: bool| {
            let mut f = Frame::default();
            margin_fill_alpha(&mut f, pane, grid, CELL.1, &crate::margins::fill(&[], bg, false, false), bg, 0.7, false, false);
            pane_with(&mut f, &s, grid, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), Some(&see_through(0.7, opaque)), crate::render::DEFAULT_FACE, None);
            f
        };
        let a = |f: &Frame, x: f32, y: f32| crate::transparency::composite(&f.quads, x, y)[3];
        let f = build(false);
        for (x, y) in [(15.0, 20.0), (25.0, 20.0), (35.0, 20.0), (3.0, 3.0), (815.0, 495.0)] {
            assert!((a(&f, x, y) - 0.7).abs() < 1e-4, "({x},{y}) {}", a(&f, x, y));
        }
        let f = build(true);
        assert!((a(&f, 15.0, 20.0) - 1.0).abs() < 1e-4);
        assert!((a(&f, 25.0, 20.0) - 1.0).abs() < 1e-4);
        assert!((a(&f, 35.0, 20.0) - 0.7).abs() < 1e-4);
        assert!((a(&f, 3.0, 3.0) - 0.7).abs() < 1e-4);
    }

    #[test]
    fn selection_uses_selection_colors() {
        let mut s = screen(b"hello");
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(0)), Side::Left);
        sel.update(Point::new(Line(0), Column(1)), Side::Right);
        s.term_mut().selection = Some(sel);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        let sel = rgba(s.palette.selection, 1.0);
        assert!(f.quads.iter().any(|q| q.color == sel && q.rect == Rect { x: 0.0, y: 0.0, w: 20.0, h: 20.0 }), "{:?}", f.quads);
    }

    #[test]
    fn wide_char_spacer_is_skipped() {
        let s = screen("\u{4e2d}x".as_bytes());
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        let all: String = f.rows.iter().flat_map(|r| r.spans.iter().map(|s| s.text.as_str())).collect();
        assert!(all.starts_with("\u{4e2d}x"), "{all:?}");
    }

    #[test]
    fn non_ascii_text_is_placed_on_its_own_cell() {
        // Fallback fonts are not monospace, so a wide or non-ASCII glyph gets its own
        // row piece at its cell's x, and the text after it starts at its own cell too.
        let s = screen("a\u{4e2d}x".as_bytes());
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        let at = |text: &str| f.rows.iter().find(|r| r.spans.iter().any(|s| s.text.trim_end() == text)).map(|r| r.x);
        assert_eq!(at("\u{4e2d}"), Some(10.0), "{:?}", f.rows);
        assert_eq!(at("x"), Some(30.0), "{:?}", f.rows);
    }

    #[test]
    fn the_cursor_blinks_off() {
        let s = screen(b"ab");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false));
        assert!(!f.quads.iter().any(|q| q.color == rgba(s.palette.cursor, 1.0)));
    }

    #[test]
    fn non_ascii_pieces_use_the_alternate_font() {
        let s = screen("a\u{4e2d}".as_bytes());
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true));
        let wide = f.rows.iter().flat_map(|r| r.spans.iter()).find(|sp| sp.text == "\u{4e2d}").unwrap();
        assert!(wide.alt_font);
        let a = f.rows.iter().flat_map(|r| r.spans.iter()).find(|sp| sp.text == "a").unwrap();
        assert!(!a.alt_font);
    }

    #[test]
    fn block_rows_get_a_gutter_bar() {
        let inner = Rect { x: 10.0, y: 0.0, w: 100.0, h: 64.0 };
        let (fg, red) = (rgb(200, 200, 200), rgb(255, 0, 0));
        let mut f = Frame::default();
        block_bars(&mut f, &[(1, false, false)], inner, 16.0, 6.0, fg, red);
        assert_eq!(f.overlay, vec![Quad { rect: Rect { x: 5.0, y: 16.0, w: 4.0, h: 16.0 }, color: rgba(fg, 1.0) }], "filled, in the padding");
        let mut f = Frame::default();
        block_bars(&mut f, &[(2, true, false)], inner, 16.0, 6.0, fg, red);
        assert_eq!(f.overlay.len(), 4, "an outline when folded");
        let mut f = Frame::default();
        block_bars(&mut f, &[(0, false, true)], inner, 16.0, 6.0, fg, red);
        assert_eq!(f.overlay[0].color, rgba(red, 1.0), "red when hovered");
    }

    #[test]
    fn badge_behind_text() {
        let (fg, bg) = (rgb(255, 0, 0), rgb(0, 0, 0));
        let mut f = Frame::default();
        let l = crate::badge::BadgeLayout { size: 30.0, lines: vec!["hi".into()], widths: vec![40.0], rect: Rect { x: 50.0, y: 10.0, w: 40.0, h: 36.0 } };
        badge(&mut f, Rect { x: 0.0, y: 0.0, w: 200.0, h: 100.0 }, &l, fg, 0.5, bg, 15.0);
        assert_eq!(f.rows.len(), 5, "four outline copies and the fill");
        assert!(f.rows[..4].iter().all(|r| r.spans[0].color == bg), "the outline in the background color first");
        assert_eq!(f.rows[4].spans[0].color, rgb(128, 0, 0), "the fill at the badge color's alpha over the background");
        assert!(f.rows.iter().all(|r| r.spans[0].badge && r.scale == 2.0));
    }

    #[test]
    fn porthole_chrome_and_clip() {
        use crate::porthole::render::{Face, Run, VisualLine};
        let (fg, bg) = (rgb(200, 200, 200), rgb(0, 0, 0));
        let run = |t: &str, face| Run { text: t.into(), color: fg, bold: false, italic: false, underline: t == "link", strike: false, face, link: None, image: None };
        let line = |y: f32, runs: Vec<Run>, scale: f32| VisualLine { spans: runs.iter().enumerate().map(|(i, _)| (i as f32 * 40.0, 40.0)).collect(), runs, x: 10.0, y, h: 20.0 * scale, scale, code_bg: false, rule: false, block: 0, quote_depth: 0, quote_x: 0.0, quote_step: 16.0, table_bg: false, table_rule: false, positioned: false };
        let lines = vec![line(0.0, vec![run("Title", Face::Prose)], 2.0), line(40.0, vec![run("code", Face::Code), run("link", Face::Prose)], 1.0)];
        let rect = Rect { x: 0.0, y: -40.0, w: 200.0, h: 200.0 };
        let clip = Rect { x: 0.0, y: 0.0, w: 200.0, h: 100.0 };
        let mut f = Frame::default();
        let chrome = PortholeChrome { fg, bg, language: "Markdown", wide: false, scroll_x: 0.0 };
        let c = porthole(&mut f, rect, clip, &lines, &[], &chrome, (10.0, 20.0));
        assert_eq!(f.quads[0].rect, clip, "the background, cut to the pane");
        assert_eq!(f.quads[0].color, rgba(rgb(26, 26, 26), 1.0), "20% toward grey");
        assert!(f.quads.iter().all(|q| q.rect.y >= clip.y && q.rect.y + q.rect.h <= clip.y + clip.h), "nothing outside the pane");
        let title = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "Title")).expect("the title");
        assert!(title.spans[0].prose && title.scale == 2.0);
        assert_eq!(title.x, 8.0 + 10.0, "margin plus the line's indent");
        assert!(title.clip.y >= clip.y && title.clip.y + title.clip.h <= clip.y + clip.h);
        let code = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "code")).unwrap();
        assert!(!code.spans[0].prose);
        assert!(f.quads.iter().any(|q| q.rect.h == 1.0 && q.rect.w == 40.0), "the link is underlined");
        assert!(c.close.x + c.close.w <= rect.x + rect.w - 2.0 && c.language.x + c.language.w <= c.close.x && c.wide.x + c.wide.w <= c.language.x, "close, then the language, then Wide, right to left");

        // Blockquote bars, table header shading/rule, strikethrough, and image placeholder pills.
        let mut qf = Frame::default();
        let img_run = Run { image: Some(crate::porthole::render::ImageRef { source: "a.png".into(), alt: "a".into() }), ..run("[Image: a]", Face::Prose) };
        let strike_run = Run { strike: true, ..run("del", Face::Prose) };
        let qlines = vec![
            VisualLine { quote_depth: 2, quote_x: 0.0, quote_step: 16.0, ..line(0.0, vec![strike_run], 1.0) },
            VisualLine { table_bg: true, table_rule: true, positioned: true, spans: vec![(0.0, 40.0), (50.0, 40.0)], runs: vec![run("H1", Face::Prose), img_run], x: 10.0, y: 20.0, h: 20.0, scale: 1.0, code_bg: false, rule: false, block: 1, quote_depth: 0, quote_x: 0.0, quote_step: 16.0 },
        ];
        doc_lines(&mut qf, (0.0, 0.0), &qlines, &[], clip, (0.0, 200.0), bg, fg);
        assert_eq!(qf.quads.iter().filter(|q| q.rect.w == 3.0 && q.rect.h == 20.0).count(), 2, "two nested blockquote bars");
        assert!(!qf.strikes.is_empty(), "strikethrough emitted");
        assert!(qf.quads.iter().any(|q| q.rect.y == 39.0 && q.rect.h == 1.0), "table header separator rule");
        assert!(qf.rows.iter().filter(|r| r.y == 20.0).count() == 2, "positioned table cells emit per-cell TextRows");
    }

    #[test]
    fn inline_buttons_draw_faint_when_inert() {
        let (bg, fg) = (rgb(0, 0, 0), rgb(200, 100, 0));
        let r = Rect { x: 20.0, y: 16.0, w: 16.0, h: 16.0 };
        let mut f = Frame::default();
        inline_buttons(&mut f, &[(r, ButtonFace::Icon('\u{E768}'), true)], bg, fg);
        assert_eq!(f.rows.len(), 1, "the icon is text");
        assert!(f.rows[0].spans[0].icon, "in the icon font");
        assert_eq!(f.rows[0].spans[0].color, fg);
        let mut f = Frame::default();
        inline_buttons(&mut f, &[(r, ButtonFace::Icon('\u{E768}'), false)], bg, fg);
        assert_eq!(f.rows[0].spans[0].color, rgb(80, 40, 0), "40% toward the background");
        let mut f = Frame::default();
        inline_buttons(&mut f, &[(r, ButtonFace::Copy, true)], bg, fg);
        assert!(f.quads.len() > 1 && f.rows.is_empty(), "copy is drawn with quads");
        let mut f = Frame::default();
        inline_buttons(&mut f, &[(r, ButtonFace::Blank, true)], bg, fg);
        assert!(f.quads.is_empty() && f.rows.is_empty(), "an unknown icon draws nothing");
    }

    #[test]
    fn background_image_under_cells() {
        let img = crate::bgimage::Loaded { path: "x.png".into(), key: 7, size: (2, 2), rgba: std::sync::Arc::new(vec![255; 16]) };
        let pane = Rect { x: 0.0, y: 0.0, w: 80.0, h: 32.0 };
        let pieces = crate::bgimage::quads(crate::bgimage::Mode::Stretch, img.size, pane, pane);
        let s = screen(b"a\x1b[41mb\x1b[0m");
        let mut f = Frame::default();
        background(&mut f, pane, &pieces, &img, s.palette.bg, 0.25);
        pane_with(&mut f, &s, pane, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f.backgrounds.len(), 1);
        assert_eq!((f.backgrounds[0].key, f.backgrounds[0].repeat), ((7, 0), false));
        assert_eq!(f.quads[0], Quad { rect: pane, color: rgba(s.palette.bg, 0.75) }, "the default background veils the image");
        let red = s.palette.ansi[1];
        assert!(f.quads.iter().any(|q| q.color == rgba(red, 1.0)), "a colored cell covers the image");
        assert_eq!(f.quads.len(), 2, "the default cell draws no background");
    }

    #[test]
    fn vertical_tab_bar_draws_rows() {
        use crate::tab_layout::{self, TabInput};
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let looks = vec![
            TabLook { title: "one".into(), number: 1, ..TabLook::default() },
            TabLook { title: "two".into(), number: 2, ..TabLook::default() },
            TabLook { title: "a title far too long for the side bar".into(), number: 3, ..TabLook::default() },
        ];
        let inputs: Vec<TabInput> = looks.iter().map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() }).collect();
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let area = Rect { x: 0.0, y: 0.0, w: 150.0, h: 100.0 };
        let bar = tab_layout::build_vertical(&inputs, 150.0, 100.0, 0.0, None, &s, &six);
        let mut f = Frame::default();
        let (rects, chips) = tab_bar_vertical(&mut f, &looks, 1, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
        let row = |y: f32| Rect { x: 0.0, y, w: 150.0, h: 24.0 };
        assert_eq!(rects, vec![row(0.0), row(24.0), row(48.0)]);
        assert!(chips.is_empty());
        assert!(f.quads.iter().any(|q| q.rect == area && q.color == rgba(TAB_BAR, 1.0)), "the bar's background");
        assert!(f.quads.iter().any(|q| q.rect == rects[1] && q.color == rgba(TAB_ACTIVE, 1.0)), "the active row's fill");
        assert!(!f.quads.iter().any(|q| q.rect == rects[0] && q.color == rgba(TAB_ACTIVE, 1.0)));
        // The long title stays on one line, cut to its label with an ellipsis.
        let long: Vec<&TextRow> = f.rows.iter().filter(|r| r.y >= 48.0 && r.spans.iter().any(|s| s.text.contains('\u{2026}'))).collect();
        assert_eq!(long.len(), 1, "one line");
        let text: String = long[0].spans.iter().map(|s| s.text.as_str()).collect();
        assert!(text.starts_with("a tit"), "{text}");
        let short = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "two")).expect("a title that fits");
        assert!(rects[1].contains(short.x, short.y));
        // A row is a tab: its number, in the prose font at the tab label size.
        let number = &bar.texts[1].counter;
        assert!(!number.is_empty());
        let n = f.rows.iter().find(|r| r.spans.iter().any(|s| &s.text == number)).expect("the number");
        assert!(rects[1].contains(n.x, n.y + 1.0) && n.scale == s.font * 0.1);

        // Scrolled 30: the first row is wholly above the bar (a zero-size rect); the second
        // shows its bottom 18 pixels, its text cut to the bar.
        let bar = tab_layout::build_vertical(&inputs, 150.0, 100.0, 30.0, None, &s, &six);
        let mut f = Frame::default();
        let (rects, _) = tab_bar_vertical(&mut f, &looks, 1, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
        assert_eq!(rects[0], Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 });
        assert_eq!(rects[1], row(-6.0));
        assert_eq!(rects[2], row(18.0));
        let two = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "two")).expect("the second title");
        assert_eq!(two.clip, Rect { x: 0.0, y: 0.0, w: 150.0, h: 18.0 });
        assert!(f.quads.iter().all(|q| q.rect.y >= 0.0), "the quads are cut to the bar");

        // Not scrollable and too many rows: the overflow button in the bottom row.
        let fixed = tab_layout::Settings { prefs: tab_layout::Prefs { scrollable: false, ..s.prefs }, ..s.clone() };
        let bar = tab_layout::build_vertical(&inputs, 150.0, 60.0, 0.0, None, &fixed, &six);
        let mut f = Frame::default();
        let (rects, _) = tab_bar_vertical(&mut f, &looks, 1, &bar, Rect { h: 60.0, ..area }, 1.0, 0.1, 20.0, true, false, &legacy());
        assert_eq!(rects[0], row(0.0));
        assert_eq!((rects[1].h, rects[2].h), (0.0, 0.0), "in the overflow menu");
        assert!(f.rows.iter().any(|r| r.y >= 36.0 && r.spans.iter().any(|s| s.icon && s.text == TAB_OVERFLOW_GLYPH.to_string())), "the button");
    }

    #[test]
    fn vertical_tab_bar_search_and_sections_render() {
        use crate::tab_bar_order::{OrderSection, SEARCH_HIGHLIGHT_BG_SRGB, SEARCH_HIGHLIGHT_FG, SEARCH_PLACEHOLDER, OrderMode, TabGroupBy};
        use crate::tab_layout::{self, TabInput, VerticalOptions};
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let looks = vec![
            TabLook { title: "alpha build".into(), number: 1, ..TabLook::default() },
            TabLook { title: "beta test".into(), number: 2, ..TabLook::default() },
        ];
        let inputs: Vec<TabInput> = looks
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let sections = vec![OrderSection { identifier: "__section_working".into(), name: "Working".into(), detail: None, tool_tip: None }];
        let area = Rect { x: 0.0, y: 0.0, w: 260.0, h: 160.0 };

        // Empty query shows placeholder and order button.
        let empty_opts = VerticalOptions {
            top_band: tab_layout::TOP_ACCESSORY_BAND_HEIGHT,
            search_query: "",
            order_mode: OrderMode::default(),
            display_order: &[0, 1],
            tab_sections: &[],
            sections: &[],
        };
        let bar = tab_layout::build_vertical_with(&inputs, 260.0, 160.0, 0.0, None, &s, &empty_opts, &six);
        let mut f = Frame::default();
        tab_bar_vertical(&mut f, &looks, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
        assert!(f.rows.iter().any(|r| r.spans.iter().any(|sp| sp.text == SEARCH_PLACEHOLDER)));
        assert!(f.rows.iter().any(|r| r.spans.iter().any(|sp| sp.icon && sp.text == "\u{E8CB}")));
        assert!(f.rows.iter().any(|r| r.spans.iter().any(|sp| sp.icon && sp.text == "\u{E8FD}")), "the group button beside the sort button");

        // Sorted with search highlights draws srgb(1, 0.9, 0.2) + black text + section heading + 12pt guide line.
        let sorted_opts = VerticalOptions {
            top_band: tab_layout::TOP_ACCESSORY_BAND_HEIGHT,
            search_query: "build",
            order_mode: OrderMode { group: TabGroupBy::Status, ..OrderMode::default() },
            display_order: &[0, 1],
            tab_sections: &[Some(0), Some(0)],
            sections: &sections,
        };
        let bar = tab_layout::build_vertical_with(&inputs, 260.0, 160.0, 0.0, None, &s, &sorted_opts, &six);
        let mut f = Frame::default();
        tab_bar_vertical(&mut f, &looks, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
        assert!(f.quads.iter().any(|q| q.color == SEARCH_HIGHLIGHT_BG_SRGB));
        assert!(f.rows.iter().any(|r| r.spans.iter().any(|sp| sp.text == "build" && sp.color == SEARCH_HIGHLIGHT_FG)));
        assert!(f.rows.iter().any(|r| r.spans.iter().any(|sp| sp.text == "Working")));
        assert!(f.quads.iter().any(|q| q.rect.x == 12.0 && q.rect.w == 1.0 && q.rect.h > 0.0), "12pt guide line");
    }

    #[test]
    fn group_run_follows_iterm2() {
        use crate::tab_layout::{self, ChipInput, TabInput};
        assert_eq!(collapsed_label("Build", 3), "Build  3");
        assert_eq!(collapsed_label("", 3), "3");
        assert_eq!(chip_width(40.0, false), 66.0);
        assert_eq!(chip_width(40.0, true), 74.0);
        assert_eq!(contrasting(rgb(0, 122, 255)), rgb(0xff, 0xff, 0xff), "luma 0.40");
        assert_eq!(contrasting(rgb(255, 149, 0)), rgb(0, 0, 0), "luma 0.64");

        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let orange = rgb(255, 149, 0);
        let looks = |collapsed: bool| -> Vec<TabLook> {
            ["a", "b", "c"]
                .iter()
                .enumerate()
                .map(|(i, t)| TabLook { title: t.to_string(), number: i + 1, group: (i < 2).then(|| ("g".to_string(), orange)), hidden: collapsed && i < 2, ..TabLook::default() })
                .collect()
        };
        let inputs = |collapsed: bool| -> Vec<TabInput> {
            looks(collapsed)
                .iter()
                .enumerate()
                .map(|(i, l)| TabInput {
                    title: l.title.clone(),
                    subtitle: String::new(),
                    icon: false,
                    processing: false,
                    number: l.number,
                    pinned: false,
                    group: (i < 2).then(|| ChipInput { id: "g".into(), name: "g".into(), color: orange, collapsed, count: 2, first: i == 0, parent: None, attention: None }),
                    hidden: l.hidden,
                    graphic: false,
                    letter: String::new(),
                })
                .collect()
        };
        let area = Rect { x: 0.0, y: 0.0, w: 600.0, h: 24.0 };
        let bar = tab_layout::build(&inputs(false), 2, 600.0, 0.0, None, &s, &six);
        let mut f = Frame::default();
        tab_bar(&mut f, &looks(false), 2, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
        let chip = bar.chips[0].1;
        let (t0, t1) = (bar.cells[0].2, bar.cells[1].2);
        let has = |f: &Frame, rect: Rect| f.quads.iter().any(|q| q.rect == rect && q.color == rgba(orange, 1.0));
        // The chip before tab 0 is solid group color, the bottom row left to the divider.
        assert_eq!(chip.x + chip.w, t0.x);
        assert!(has(&f, Rect { x: chip.x, y: 0.0, w: t0.x - chip.x, h: 23.0 }), "the name block");
        // A 1-pixel outline around the chip and both tabs: outset 1 cut to the bar at the top,
        // the bottom row left to the divider.
        let b = Rect { x: chip.x, y: 0.0, w: t1.x + t1.w - chip.x, h: 23.0 };
        for edge in [Rect { h: 1.0, ..b }, Rect { y: 22.0, h: 1.0, ..b }, Rect { w: 1.0, ..b }, Rect { x: b.x + b.w - 1.0, w: 1.0, ..b }] {
            assert!(has(&f, edge), "{edge:?}");
        }
        let name = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "g")).expect("the name");
        assert!(name.spans[0].bold && name.spans[0].color == rgb(0, 0, 0), "bold, black on orange");
        assert_eq!(name.x, chip.x + GROUP_NAME_PAD);
        assert_eq!(name.scale, GROUP_NAME_PT * 0.1);
        // The side bar returns the chip with its group id.
        let side = Rect { x: 0.0, y: 0.0, w: 150.0, h: 200.0 };
        let vbar = tab_layout::build_vertical(&inputs(false), 150.0, 200.0, 0.0, None, &s, &six);
        let (rects, chips) = tab_bar_vertical(&mut Frame::default(), &looks(false), 2, &vbar, side, 1.0, 0.1, 20.0, true, false, &legacy());
        assert_eq!(chips, vec![(Rect { x: 0.0, y: 0.0, w: 150.0, h: 24.0 }, "g".to_string())]);
        assert_eq!(rects[0].y, 24.0, "the run's first tab is under its chip");

        // Collapsed: both tabs hidden, the chip drawn with "g  2" and the chevron.
        let bar = tab_layout::build(&inputs(true), 2, 600.0, 0.0, None, &s, &six);
        let mut f = Frame::default();
        tab_bar(&mut f, &looks(true), 2, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
        let chip = bar.chips[0].1;
        assert!(has(&f, Rect { x: chip.x, y: 0.0, w: chip.w, h: 23.0 }), "the collapsed block");
        assert!(f.rows.iter().any(|r| r.spans.iter().any(|s| s.text == "g  2" && s.bold)), "the label");
        let chevron = f.rows.iter().find(|r| r.spans.iter().any(|s| s.icon && s.text == GROUP_CHEVRON_GLYPH.to_string())).expect("the chevron");
        assert!(chevron.x > chip.x + chip.w - GROUP_NAME_PAD - GROUP_CHEVRON && chevron.x < chip.x + chip.w - GROUP_NAME_PAD);
        assert!(!f.rows.iter().any(|r| r.spans.iter().any(|s| s.text == "a" || s.text == "b")), "the members are not drawn");
        // No drag over it: no accent frame. A dragged tab poised to join it: a 2-point frame 1
        // point outside the block, in the accent color, cut to the bar (`YS:1497-1504`).
        let accent = |f: &Frame| f.quads.iter().filter(|q| q.color == rgba(LIST_SELECTED, 1.0)).map(|q| q.rect).collect::<Vec<_>>();
        assert!(accent(&f).is_empty());
        let joining = tab_layout::Bar { join: Some("g".into()), ..bar.clone() };
        let mut f = Frame::default();
        tab_bar(&mut f, &looks(true), 2, &joining, area, 1.0, 0.1, 20.0, true, false, &legacy());
        let frame = accent(&f);
        assert_eq!(frame.len(), 4, "{frame:?}");
        assert!(frame.contains(&Rect { x: chip.x + chip.w - 1.0, y: 0.0, w: 2.0, h: 24.0 }), "the right edge: {frame:?}");
        assert!(frame.contains(&Rect { x: 0.0, y: 22.0, w: chip.w + 1.0, h: 2.0 }), "the bottom edge: {frame:?}");
        // Another group's id frames nothing; an expanded group is never a join target.
        let other = tab_layout::Bar { join: Some("h".into()), ..bar.clone() };
        let mut f = Frame::default();
        tab_bar(&mut f, &looks(true), 2, &other, area, 1.0, 0.1, 20.0, true, false, &legacy());
        assert!(accent(&f).is_empty());
        let expanded = tab_layout::Bar { join: Some("g".into()), ..tab_layout::build(&inputs(false), 2, 600.0, 0.0, None, &s, &six) };
        let mut f = Frame::default();
        tab_bar(&mut f, &looks(false), 2, &expanded, area, 1.0, 0.1, 20.0, true, false, &legacy());
        assert!(accent(&f).is_empty());
        let vbar = tab_layout::build_vertical(&inputs(true), 150.0, 200.0, 0.0, None, &s, &six);
        let (rects, chips) = tab_bar_vertical(&mut Frame::default(), &looks(true), 2, &vbar, side, 1.0, 0.1, 20.0, true, false, &legacy());
        let zero = Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };
        assert_eq!((rects[0], rects[1]), (zero, zero), "hidden tabs are zero-size");
        assert_eq!(rects[2].y, 24.0);
        assert_eq!(chips.len(), 1);
    }

    #[test]
    fn snoozed_moon_and_collapsed_chip_attention_draw() {
        use crate::tab_layout::{self, ChipInput, TabInput};
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let pal = crate::tab_theme::palette(crate::tab_theme::TabStyle::Dark, &crate::tab_theme::Inputs { system_dark: true, system_high_contrast: false, focused: true, light_darkness: 0.0, dark_darkness: 0.0, high_visibility: false, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: crate::tab_theme::MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 3 });
        let orange = rgb(255, 140, 0);
        let green = rgb(0, 220, 90);
        let area = Rect { x: 0.0, y: 0.0, w: 600.0, h: 24.0 };

        // Snoozed tab draws SNOOZED_GLYPH at 0.6 alpha instead of the status dot quad.
        let looks = vec![
            TabLook { title: "one".into(), dot: Some(green), snoozed: true, number: 1, ..TabLook::default() },
            TabLook { title: "two".into(), group: Some(("g".into(), orange)), hidden: true, number: 2, ..TabLook::default() },
            TabLook { title: "three".into(), group: Some(("g".into(), orange)), hidden: true, number: 3, ..TabLook::default() },
        ];
        let inputs = vec![
            TabInput { title: "one".into(), subtitle: String::new(), icon: true, processing: false, number: 1, pinned: false, hidden: false, group: None, graphic: false, letter: String::new() },
            TabInput { title: "two".into(), subtitle: String::new(), icon: false, processing: false, number: 2, pinned: false, hidden: true, group: Some(ChipInput { id: "g".into(), name: "g".into(), color: orange, collapsed: true, count: 2, first: true, parent: None, attention: Some(ChipAttention::Status(green)) }), graphic: false, letter: String::new() },
            TabInput { title: "three".into(), subtitle: String::new(), icon: false, processing: false, number: 3, pinned: false, hidden: true, group: Some(ChipInput { id: "g".into(), name: "g".into(), color: orange, collapsed: true, count: 2, first: false, parent: None, attention: None }), graphic: false, letter: String::new() },
        ];
        let bar = tab_layout::build(&inputs, 0, 600.0, 0.0, None, &s, &six);
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &pal);
        let moon = f.rows.iter().find(|r| r.spans.iter().any(|sp| sp.icon && sp.text == SNOOZED_GLYPH.to_string())).expect("snoozed moon glyph");
        let cell_bg = crate::tab_theme::over(pal.bar, pal.selected);
        assert_eq!(moon.spans[0].color, blend(cell_bg, green, SNOOZED_ALPHA));
        // Collapsed chip draws the status dot with its 1pt halo.
        assert!(f.quads.iter().any(|q| q.color == rgba(green, 1.0) && q.rect.w == TAB_DOT_PT), "collapsed chip status dot");
        assert!(f.quads.iter().any(|q| q.color == rgba(pal.bar, 1.0) && q.rect.w == TAB_DOT_PT + 2.0), "collapsed chip halo");
    }

    #[test]
    fn tab_bar_draws_the_layout() {
        use crate::tab_layout::{self, TabInput};
        assert_eq!(tab_icon(true, true, true, true, true), None, "a status dot wins, and draws itself");
        assert_eq!(tab_icon(false, true, true, true, true), Some(TabIcon::Dead));
        assert_eq!(tab_icon(false, false, true, true, true), Some(TabIcon::Bell));
        assert_eq!(tab_icon(false, false, false, true, true), Some(TabIcon::NewOutput));
        assert_eq!(tab_icon(false, false, false, false, true), Some(TabIcon::Idle));
        assert_eq!(tab_icon(false, false, false, false, false), None);

        let green = rgb(0, 0xff, 0);
        let looks = vec![
            TabLook { title: "shell".into(), dot: Some(green), processing: true, number: 1, ..TabLook::default() },
            TabLook { title: "two".into(), icon: Some(TabIcon::Bell), number: 2, ..TabLook::default() },
        ];
        let inputs: Vec<TabInput> = looks
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: l.subtitle.clone(), icon: l.dot.is_some() || l.icon.is_some(), processing: l.processing, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        // Tab 0 hovered, tab 1 active; 2 pixels a point, the bar 10 pixels down.
        let bar = tab_layout::build(&inputs, 1, 400.0, 0.0, Some(0), &s, &six);
        let area = Rect { x: 0.0, y: 10.0, w: 800.0, h: 48.0 };
        let px = |r: Rect| Rect { x: area.x + r.x * 2.0, y: area.y + r.y * 2.0, w: r.w * 2.0, h: r.h * 2.0 };
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 1, &bar, area, 2.0, 0.1, 20.0, true, false, &legacy());

        assert!(f.quads.iter().any(|q| q.rect == px(bar.cells[1].2) && q.color == rgba(TAB_ACTIVE, 1.0)), "the active tab's background");
        let glyph = |c: char| f.rows.iter().filter(move |r| r.spans.iter().any(|s| s.icon && s.text == c.to_string()));
        let tab0 = px(bar.cells[0].2);
        let inside = |r: Rect, outer: Rect| r.x >= outer.x && r.x + r.w <= outer.x + outer.w && r.y >= outer.y && r.y + r.h <= outer.y + outer.h;
        let closes: Vec<&TextRow> = glyph(TAB_CLOSE_GLYPH).collect();
        assert_eq!(closes.len(), 1, "only the hovered tab's close button");
        assert!(tab0.contains(closes[0].x, closes[0].y + 1.0));

        // "two" (18 points, 36 pixels) centered in its label.
        let label = px(bar.cells[1].1.label);
        let two = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "two")).expect("the title");
        assert!(two.spans[0].prose);
        assert_eq!(two.x, label.x + (label.w - 36.0) / 2.0);
        assert_eq!(two.scale, 11.0 * 0.1, "11 points");
        // Its line (20 x 1.1 pixels) centered in the bar.
        assert_eq!(two.y, area.y + ((48.0 - 22.0_f32) / 2.0).floor());

        // The number centered in its box, iTerm2's floor.
        let counter = px(bar.cells[0].1.counter.unwrap());
        let win1 = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == crate::platform::by_cmd("Ctrl+Shift+1", "\u{2318}1"))).expect("the number");
        // 12 pixels a character: 12 characters, or the 2 of Cmd+1 on macOS.
        let text_w = if crate::platform::keys::CMD_IS_A_KEY { 24.0 } else { 144.0 };
        assert_eq!(win1.x, counter.x + ((counter.w - text_w) / 2.0).floor());

        // The status dot is the tab's icon, in the icon rect.
        let icon = px(bar.cells[0].1.icon.unwrap());
        assert!(f.quads.iter().any(|q| q.color == rgba(green, 1.0) && inside(q.rect, icon)), "the dot");
        // The bell of the other tab, in its icon rect.
        let bell = glyph('\u{EA8F}').next().expect("the bell");
        assert!(px(bar.cells[1].1.icon.unwrap()).contains(bell.x + 1.0, bell.y + 1.0));

        // The spinner, in the indicator rect of the processing tab only.
        let spin = px(bar.cells[0].1.indicator.unwrap());
        let arcs: Vec<&Quad> = f.quads.iter().filter(|q| inside(q.rect, spin)).collect();
        assert!(arcs.len() >= 6, "{arcs:?}");
        assert!(bar.cells[1].1.indicator.is_none());

        // HTML: an underlined run gets a one-pixel line under it.
        let html = tab_layout::Settings { html: true, ..s.clone() };
        let ul = vec![TabLook { title: "<u>ab</u>".into(), ..TabLook::default() }, TabLook::default()];
        let uin: Vec<TabInput> = ul.iter().map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: 0, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() }).collect();
        let bar = tab_layout::build(&uin, 0, 400.0, 0.0, None, &html, &six);
        let mut f = Frame::default();
        tab_bar(&mut f, &ul, 0, &bar, area, 2.0, 0.1, 20.0, true, false, &legacy());
        let ab = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "ab")).expect("the run");
        assert!(f.quads.iter().any(|q| q.rect.h == 1.0 && q.rect.w == 24.0 && q.rect.x == ab.x), "{:?}", f.quads);

        // A subtitle line on a tall bar: the title 5 points up, the subtitle under it at 9 points.
        let tall = tab_layout::Settings { height: 28.0, ..s.clone() };
        let st = vec![TabLook { title: "t".into(), subtitle: "sub".into(), ..TabLook::default() }, TabLook::default()];
        let sin: Vec<TabInput> = st.iter().map(|l| TabInput { title: l.title.clone(), subtitle: l.subtitle.clone(), icon: false, processing: false, number: 0, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() }).collect();
        let bar = tab_layout::build(&sin, 0, 400.0, 0.0, None, &tall, &six);
        let area = Rect { x: 0.0, y: 0.0, w: 800.0, h: 56.0 };
        let mut f = Frame::default();
        tab_bar(&mut f, &st, 0, &bar, area, 2.0, 0.1, 20.0, true, false, &legacy());
        let t = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "t")).unwrap();
        let sub = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "sub")).unwrap();
        assert_eq!(t.y, ((56.0 - 22.0_f32) / 2.0).floor() - 10.0);
        assert_eq!(sub.scale, 9.0 * 0.1);
        assert_eq!(sub.y, ((56.0 - 18.0_f32) / 2.0).floor() - 10.0 + 22.0 - 4.0);
    }

    #[test]
    fn tab_bar_cuts_tabs_at_the_pinned_add_button() {
        use crate::tab_layout::{self, TabInput};
        let base = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let s = tab_layout::Settings { prefs: tab_layout::Prefs { stretch: false, scrollable: true, ..base.prefs }, ..base };
        let looks: Vec<TabLook> = (1..=10).map(|i| TabLook { title: format!("tab{i}"), number: i, ..TabLook::default() }).collect();
        let inputs: Vec<TabInput> = looks.iter().map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() }).collect();
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        // 120-point tabs scrolled by 100: tab 5 runs from 500 to 620, past the "+" at 576.
        let bar = tab_layout::build(&inputs, 5, 600.0, 100.0, None, &s, &six);
        assert_eq!(bar.cells[5].2.x, 500.0);
        let area = Rect { x: 0.0, y: 0.0, w: 600.0, h: 24.0 };
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 5, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
        let add = bar.add.unwrap();
        assert_eq!(add.x, 576.0);
        let active = f.quads.iter().find(|q| q.color == rgba(TAB_ACTIVE, 1.0)).expect("the active tab");
        assert_eq!(active.rect, Rect { x: 500.0, y: 0.0, w: 76.0, h: 24.0 }, "cut at the pinned +");
        let plus = TAB_ADD_GLYPH.to_string();
        for r in f.rows.iter().filter(|r| r.spans.iter().all(|s| s.text != plus)) {
            assert!(r.clip.x + r.clip.w <= 576.0, "{r:?}");
            assert!(r.clip.x >= 0.0, "{r:?}");
        }
        let drawn = f.rows.iter().find(|r| r.spans.iter().any(|s| s.icon && s.text == plus)).expect("the + is drawn");
        assert!(add.contains(drawn.x + 1.0, drawn.y + 1.0));
    }

    #[test]
    fn tab_overflow_button_is_a_double_chevron() {
        use crate::tab_layout::{self, TabInput};
        let base = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let s = tab_layout::Settings { prefs: tab_layout::Prefs { scrollable: false, ..base.prefs }, ..base };
        let looks: Vec<TabLook> = (1..=10).map(|i| TabLook { title: format!("tab{i}"), number: i, ..TabLook::default() }).collect();
        let inputs: Vec<TabInput> = looks.iter().map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() }).collect();
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::build(&inputs, 0, 400.0, 0.0, None, &s, &six);
        let overflow = bar.overflow.expect("tabs overflow");
        let area = Rect { x: 0.0, y: 0.0, w: 400.0, h: 24.0 };
        // iTerm2's `overflowImage` is a right-pointing double chevron, gray; `overflowImagePressed`
        // while its menu is open is the same in the text color (`PSMOverflowPopUpButton`).
        for (down, color) in [(false, TAB_TEXT_DIM), (true, TAB_TEXT)] {
            let mut f = Frame::default();
            tab_bar(&mut f, &looks, 0, &bar, area, 1.0, 0.1, 20.0, true, down, &legacy());
            let chevrons: Vec<&TextRow> = f.rows.iter().filter(|r| r.spans.iter().any(|s| s.icon && s.text == TAB_OVERFLOW_GLYPH.to_string())).collect();
            assert_eq!(chevrons.len(), 2, "two chevrons");
            assert!(chevrons[0].x < chevrons[1].x);
            assert!(chevrons.iter().all(|r| r.spans[0].color == color && overflow.contains(r.x + 1.0, r.y + 1.0)));
            // Centered in the button: the pair's middle is the button's middle.
            let mid = (chevrons[0].x + chevrons[1].x + TAB_GLYPH_PT) / 2.0;
            assert!((mid - (overflow.x + overflow.w / 2.0)).abs() <= 1.0, "{mid} in {overflow:?}");
        }
    }

    #[test]
    fn tab_close_button_dims_in_an_inactive_window() {
        use crate::tab_layout::{self, TabInput};
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let looks = vec![TabLook { title: "a".into(), number: 1, ..TabLook::default() }, TabLook { title: "b".into(), number: 2, ..TabLook::default() }];
        let inputs: Vec<TabInput> = looks.iter().map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() }).collect();
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        // Tab 1 hovered and not active: its close button over the bar's color.
        let bar = tab_layout::build(&inputs, 0, 400.0, 0.0, Some(1), &s, &six);
        let area = Rect { x: 0.0, y: 0.0, w: 400.0, h: 24.0 };
        let close_color = |key: bool| {
            let mut f = Frame::default();
            tab_bar(&mut f, &looks, 0, &bar, area, 1.0, 0.1, 20.0, key, false, &legacy());
            let row = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == TAB_CLOSE_GLYPH.to_string())).expect("the close button");
            row.spans[0].color
        };
        assert_eq!(close_color(true), TAB_TEXT_DIM, "full alpha in the key window");
        assert_eq!(close_color(false), blend(TAB_BAR, TAB_TEXT_DIM, 0.5), "half alpha otherwise (YS drawInteriorWithTabCell:)");
        // Held down, a shade shows behind the glyph in its box.
        let close = bar.cells[1].1.close.unwrap();
        let shade = rgba(blend(TAB_BAR, TAB_TEXT_DIM, TAB_CLOSE_PRESSED), 1.0);
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
        assert!(!f.quads.iter().any(|q| q.color == shade), "not held");
        let held: Vec<TabLook> = looks.iter().cloned().enumerate().map(|(i, l)| TabLook { close_pressed: i == 1, ..l }).collect();
        let mut f = Frame::default();
        tab_bar(&mut f, &held, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
        assert!(f.quads.iter().any(|q| q.color == shade && q.rect == close), "{:?}", f.quads);
    }

    #[test]
    fn pinned_look_follows_iterm2() {
        use crate::tab_layout::{self, TabInput};
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let looks = vec![TabLook { title: "vim".into(), number: 1, pinned: true, ..TabLook::default() }, TabLook { title: "two".into(), number: 2, ..TabLook::default() }];
        let inputs: Vec<TabInput> = looks.iter().map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: l.pinned, group: None, hidden: false, graphic: false, letter: String::new() }).collect();
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        // Hovered, the pinned tab still has no close button.
        let bar = tab_layout::build(&inputs, 1, 400.0, 0.0, Some(0), &s, &six);
        let cell = bar.cells[0].2;
        assert_eq!(cell.w, PINNED_TAB_WIDTH);
        let area = Rect { x: 0.0, y: 0.0, w: 400.0, h: 24.0 };
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 1, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
        let in_cell = |r: &&TextRow| cell.contains(r.x, r.y + 1.0);
        let pins: Vec<&TextRow> = f.rows.iter().filter(|r| r.spans.iter().any(|s| s.icon && s.text == PIN_GLYPH.to_string())).collect();
        assert_eq!(pins.len(), 1, "one pin");
        assert_eq!(pins[0].x, cell.x + 6.0, "at the cell's left margin");
        let texts: Vec<String> = f.rows.iter().filter(in_cell).filter(|r| r.spans.iter().all(|s| !s.icon)).map(|r| r.spans.iter().map(|s| s.text.as_str()).collect()).collect();
        assert_eq!(texts, vec!["v".to_string()], "only the first character");
        assert!(!f.rows.iter().filter(in_cell).any(|r| r.spans.iter().any(|s| s.text == TAB_CLOSE_GLYPH.to_string())), "no close button");
        // The pin at iTerm2's alpha 0.6 in a key window, 0.3 otherwise.
        assert_eq!(pins[0].spans[0].color, blend(TAB_BAR, TAB_TEXT_DIM, 0.6));
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 1, &bar, area, 1.0, 0.1, 20.0, false, false, &legacy());
        let pin = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == PIN_GLYPH.to_string())).unwrap();
        assert_eq!(pin.spans[0].color, blend(TAB_BAR, TAB_TEXT_DIM, 0.3));

        // A side bar: the pin, then the whole title.
        let mut f = Frame::default();
        let side = Rect { x: 0.0, y: 0.0, w: 150.0, h: 100.0 };
        let vbar = tab_layout::build_vertical(&inputs, 150.0, 100.0, 0.0, None, &s, &six);
        let (rects, _) = tab_bar_vertical(&mut f, &looks, 1, &vbar, side, 1.0, 0.1, 20.0, true, false, &legacy());
        let pin = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == PIN_GLYPH.to_string())).expect("the pin");
        assert_eq!(pin.x, rects[0].x + 6.0);
        let vim = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "vim")).expect("the whole title");
        assert!(rects[0].contains(vim.x, vim.y) && vim.x >= rects[0].x + 6.0 + 16.0 + 4.0);

        // With an icon: the icon, and neither the pin nor the title (`YS:916`, `YS:1000`).
        let letter = TabImage::Letter { letter: "V".into(), color: rgb(0xf7, 0x7b, 0x87) };
        let iconed: Vec<TabLook> = looks.iter().cloned().enumerate().map(|(i, l)| TabLook { icon_image: (i == 0).then(|| letter.clone()), ..l }).collect();
        let bar = tab_layout::build(&icon_inputs(&iconed), 1, 400.0, 0.0, None, &s, &six);
        let cell = bar.cells[0].2;
        let mut f = Frame::default();
        tab_bar(&mut f, &iconed, 1, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
        assert!(!f.rows.iter().any(|r| r.spans.iter().any(|s| s.text == PIN_GLYPH.to_string())), "no pin");
        let texts: Vec<String> = f.rows.iter().filter(|r| cell.contains(r.x, r.y + 1.0)).map(|r| r.spans.iter().map(|s| s.text.as_str()).collect()).collect();
        assert_eq!(texts, vec!["V".to_string()], "the icon's letter only, no title");
    }

    /// The tab bar inputs for looks, as `App::tab_inputs` makes them (no groups).
    fn icon_inputs(looks: &[TabLook]) -> Vec<crate::tab_layout::TabInput> {
        looks
            .iter()
            .map(|l| crate::tab_layout::TabInput {
                title: l.title.clone(),
                subtitle: String::new(),
                icon: false,
                processing: false,
                number: l.number,
                pinned: l.pinned,
                group: None,
                hidden: false,
                graphic: l.icon_image.is_some(),
                letter: match &l.icon_image {
                    Some(TabImage::Letter { letter, .. }) => letter.clone(),
                    _ => String::new(),
                },
            })
            .collect()
    }

    #[test]
    fn tab_icon_draws() {
        use crate::tab_layout;
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let c = rgb(0xf7, 0x7b, 0x87);
        let pixels = std::sync::Arc::new(vec![9u8; 16]);
        let picture = TabImage::Picture { key: 42, pixels: pixels.clone(), size: (2, 2) };
        let looks = vec![
            TabLook { title: "vim".into(), number: 1, icon_image: Some(TabImage::Letter { letter: "V".into(), color: c }), ..TabLook::default() },
            TabLook { title: "git".into(), number: 2, icon_image: Some(picture.clone()), ..TabLook::default() },
        ];
        let bar = tab_layout::build(&icon_inputs(&looks), 1, 400.0, 0.0, None, &s, &six);
        let (c0, c1) = (bar.cells[0].2, bar.cells[1].2);
        let area = Rect { x: 0.0, y: 0.0, w: 400.0, h: 24.0 };
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 1, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
        // The letter: a circle 1 point inside the 16-point box 6 points in (radius half its
        // side), the letter bold in the bar's color centered on it.
        let circle = Rect { x: c0.x + 7.0, y: 5.0, w: 14.0, h: 14.0 };
        let dots: Vec<Rect> = f.quads.iter().filter(|q| q.color == rgba(c, 1.0)).map(|q| q.rect).collect();
        let mut expect = Vec::new();
        rounded_box(&mut expect, circle, 7.0, rgba(c, 1.0));
        assert_eq!(dots, expect.iter().map(|q| q.rect).collect::<Vec<_>>());
        assert_eq!(dots[0], Rect { x: circle.x + 4.0, y: circle.y, w: 6.0, h: 1.0 }, "round at the top");
        let v = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "V")).expect("the letter");
        assert!(v.spans[0].bold && v.spans[0].color == TAB_BAR);
        assert_eq!(v.x, circle.x + (14.0 - 6.0) / 2.0, "centered");
        assert_eq!(v.scale, LETTER_PT * 0.1);
        // The picture: one image, 16 points square, 6 points in and centered down.
        assert_eq!(f.images.len(), 1);
        assert_eq!(f.images[0], ImageQuad { rect: Rect { x: c1.x + 6.0, y: 4.0, w: 16.0, h: 16.0 }, uv: [0.0, 0.0, 1.0, 1.0], key: (42, 0), pixels: pixels.clone(), size: (2, 2), repeat: false });
        let title = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "git")).expect("the title");
        assert!(title.x > c1.x + 6.0 + 16.0, "a short title stays centered, clear of the icon");
        // At 2 pixels a point the picture is 32 pixels square.
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 1, &bar, Rect { x: 0.0, y: 0.0, w: 800.0, h: 48.0 }, 2.0, 0.2, 40.0, true, false, &legacy());
        assert_eq!(f.images[0].rect, Rect { x: 2.0 * c1.x + 12.0, y: 8.0, w: 32.0, h: 32.0 });

        // A long title is truncated after the icon's room, 16 + 4 + 2 (`YS:1117`), not the
        // close button's 16 + 4.
        let long = "a title far too long for any tab in this bar at all, truly".to_string();
        let title_x = |image: Option<TabImage>| {
            let looks = vec![TabLook { title: long.clone(), number: 1, icon_image: image, ..TabLook::default() }, TabLook { title: "b".into(), number: 2, ..TabLook::default() }];
            let bar = tab_layout::build(&icon_inputs(&looks), 1, 400.0, 0.0, None, &s, &six);
            let mut f = Frame::default();
            tab_bar(&mut f, &looks, 1, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
            let row = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text.starts_with("a title"))).expect("the title");
            row.x - bar.cells[0].2.x
        };
        assert_eq!(title_x(None), 6.0 + 20.0);
        assert_eq!(title_x(Some(picture.clone())), 6.0 + 22.0);

        // Hovered, the close button shows and the icon fades out (alpha 1 less the close
        // button's); in a window that is not key the close button is half and so is the icon.
        let hover = tab_layout::build(&icon_inputs(&looks), 1, 400.0, 0.0, Some(1), &s, &six);
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 1, &hover, area, 1.0, 0.1, 20.0, true, false, &legacy());
        assert!(f.images.is_empty());
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 1, &hover, area, 1.0, 0.1, 20.0, false, false, &legacy());
        assert_eq!(f.images[0].key, (42, 127));
        assert_eq!(f.images[0].pixels[3], 5, "alpha 9 at half");

        // A side bar's label starts after the icon.
        let side = Rect { x: 0.0, y: 0.0, w: 150.0, h: 100.0 };
        let vbar = tab_layout::build_vertical(&icon_inputs(&looks), 150.0, 100.0, 0.0, None, &s, &six);
        let mut f = Frame::default();
        let (rects, _) = tab_bar_vertical(&mut f, &looks, 1, &vbar, side, 1.0, 0.1, 20.0, true, false, &legacy());
        assert_eq!(f.images[0].rect, Rect { x: rects[1].x + 6.0, y: rects[1].y + 4.0, w: 16.0, h: 16.0 });
        assert!(vbar.cells.iter().all(|(_, l, r)| l.label.x >= r.x + 26.0));
    }

    #[test]
    fn dragged_tab_has_its_own_background() {
        use crate::tab_layout::{self, TabInput};
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let looks = vec![TabLook { title: "a".into(), number: 1, ..TabLook::default() }, TabLook { title: "b".into(), number: 2, ..TabLook::default() }];
        let inputs: Vec<TabInput> = looks.iter().map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() }).collect();
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::build(&inputs, 0, 400.0, 0.0, None, &s, &six);
        let area = Rect { x: 0.0, y: 0.0, w: 400.0, h: 24.0 };
        let cell = bar.cells[1].2;
        let back = |looks: &[TabLook]| {
            let mut f = Frame::default();
            tab_bar(&mut f, looks, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &legacy());
            f.quads.iter().any(|q| q.rect == cell && q.color == rgba(TAB_BAR, 1.0))
        };
        assert!(!back(&looks), "an inactive tab draws on the bar");
        let dragged: Vec<TabLook> = looks.iter().cloned().enumerate().map(|(i, l)| TabLook { dragged: i == 1, ..l }).collect();
        assert!(back(&dragged), "a dragged tab covers the tabs it passes");
    }

    #[test]
    fn match_highlights_use_the_match_color() {
        let s = screen(b"xx ab ab");
        let m = crate::find::find_all(&s, "ab").unwrap();
        let mut f = Frame::default();
        let yellow = rgb(0xff, 0xff, 0x00);
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(&Highlights { matches: &m, color: yellow, hover: None, link: yellow, labels: &[], notes: &[], dim: crate::dim::Dim::LEGACY, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(0, 0, 0); 2] }), crate::render::DEFAULT_FACE, None);
        let y = rgba(yellow, 1.0);
        assert!(f.quads.iter().any(|q| q.color == y && q.rect == Rect { x: 30.0, y: 0.0, w: 20.0, h: 20.0 }), "{:?}", f.quads);
        assert!(f.quads.iter().any(|q| q.color == y && q.rect == Rect { x: 60.0, y: 0.0, w: 20.0, h: 20.0 }));
        // Text on a yellow match is black.
        let ab = f.rows.iter().flat_map(|r| r.spans.iter()).find(|sp| sp.text.starts_with("ab")).unwrap();
        assert_eq!(ab.color, rgb(0, 0, 0));
    }

    #[test]
    fn the_find_bar_covers_the_text_under_it() {
        let s = screen(b"a long line of text that runs under the find bar");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false));
        let bar = FindBar { query: "abc", count: "2/5", mode: "Smart Case", error: false, notice: None, progress: None, selection: rgb(0, 0, 0) };
        let mode = find_bar(&mut f, &bar, RECT, CELL);
        let texts: Vec<String> = f.rows.iter().map(|r| r.spans.iter().map(|s| s.text.as_str()).collect()).collect();
        assert!(texts.iter().any(|t| t.contains("abc") && t.contains("2/5")), "{texts:?}");
        assert!(texts.iter().any(|t| t.contains("Smart Case")), "{texts:?}");
        let boxed = f.quads.last().unwrap().rect;
        assert_eq!(boxed.x + boxed.w, RECT.x + RECT.w);
        assert!(mode.x >= boxed.x && mode.x + mode.w <= boxed.x + boxed.w && mode.y == boxed.y);
        // The pane's first row stops where the bar starts.
        assert!(f.rows[0].clip.x + f.rows[0].clip.w <= boxed.x);
    }

    #[test]
    fn links_draw_a_dashed_underline() {
        // iTerm2's 4 on, 3 off dashes at the underline position (R3), only with UnderlineHyperlinks.
        let s = screen(b"\x1b]8;;https://x/\x1b\\ab\x1b]8;;\x1b\\ c");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false));
        let under: Vec<(f32, f32, f32)> = f.underlines.iter().map(|q| (q.rect.x, q.rect.w, q.rect.y)).collect();
        assert_eq!(under, vec![(0.0, 4.0, 19.0), (7.0, 4.0, 19.0), (14.0, 4.0, 19.0)]);
        assert!(f.underlines.iter().all(|q| q.rect.h == 1.0));
        assert!(f.overlay.is_empty(), "the old overlay dashes are gone");
        let mut off = Frame::default();
        pane_with(&mut off, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs { underline_hyperlinks: false, ..DrawPrefs::default() }, None, crate::render::DEFAULT_FACE, None);
        assert!(off.underlines.is_empty());
    }

    #[test]
    fn sgr_underlines_and_strikethrough_draw() {
        let s = screen(b"\x1b[4mab\x1b[0m \x1b[9mcd\x1b[0m\x1b[4:3mx");
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false));
        let fg = rgba(s.palette.fg, 1.0);
        // "ab": one merged solid line; "cd": a struck line at the baseline less half the x-height; "x": two curly lines.
        assert!(f.underlines.contains(&Quad { rect: Rect { x: 0.0, y: 19.0, w: 20.0, h: 1.0 }, color: fg }), "{:?}", f.underlines);
        assert!(f.strikes.contains(&Quad { rect: Rect { x: 30.0, y: 15.0, w: 20.0, h: 1.0 }, color: fg }), "{:?}", f.strikes);
        assert!(f.underlines.iter().all(|q| q.rect.y != 15.0 || q.rect.x < 30.0 || q.rect.x >= 50.0), "strikethrough is not an underline");
        let curly: Vec<&Quad> = f.underlines.iter().filter(|q| q.rect.x >= 50.0).collect();
        assert!(!curly.is_empty() && curly.iter().all(|q| q.rect.h == 1.0 && q.rect.w <= 3.0), "{curly:?}");
        assert!(curly.iter().any(|q| q.rect.y == 19.0) && curly.iter().any(|q| q.rect.y == 18.0));
    }

    #[test]
    fn overline_draws_a_line_at_cell_top() {
        let s = screen("\x1b[53mab\x1b[0mc\x1b[53;58:2::255:0:0m\u{4e16}\x1b[0m\r\n\x1b[53mx".as_bytes());
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false));
        let fg = rgba(s.palette.fg, 1.0);
        let red = rgba(rgb(255, 0, 0), 1.0);
        assert!(f.strikes.contains(&Quad { rect: Rect { x: 0.0, y: 0.0, w: 20.0, h: 1.0 }, color: fg }), "{:?}", f.strikes);
        assert!(f.strikes.iter().all(|q| q.rect.y != 0.0 || q.rect.x < 20.0 || q.rect.x >= 30.0), "plain cell c has no overline: {:?}", f.strikes);
        assert!(f.strikes.contains(&Quad { rect: Rect { x: 30.0, y: 0.0, w: 20.0, h: 1.0 }, color: red }), "wide char + spacer draws continuous red overline: {:?}", f.strikes);
        assert!(f.strikes.contains(&Quad { rect: Rect { x: 0.0, y: CELL.1, w: 10.0, h: 1.0 }, color: fg }), "row 1 overline at row top: {:?}", f.strikes);
    }

    #[test]
    fn underline_colors_follow_iterm2() {
        let mut s = screen(b"\x1b[4;58:2::255:0:0ma\x1b[0;4mb\x1b[0;4;58;5;2mc\x1b[59md");
        let red = rgba(rgb(255, 0, 0), 1.0);
        let find = |f: &Frame, x: f32| f.underlines.iter().find(|q| q.rect.x == x).map(|q| q.color);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false));
        assert_eq!(find(&f, 0.0), Some(red), "SGR 58 wins");
        assert_eq!(find(&f, 10.0), Some(rgba(s.palette.fg, 1.0)), "else the text color");
        assert_eq!(find(&f, 20.0), Some(rgba(s.palette.ansi[2], 1.0)), "indexed SGR 58");
        // The profile's Underline Color replaces the text color, never an SGR 58 color.
        let green = rgb(0, 255, 0);
        s.palette.underline_color = Some(green);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false));
        assert_eq!(find(&f, 0.0), Some(red));
        assert_eq!(find(&f, 10.0), Some(rgba(green, 1.0)));
        // The default color is the cell's final text color: a selected cell's.
        let runs = underline_runs(&[CellLook { ul: Some(Ul { style: crate::underline::Style::Single, strike: false, overline: false, sgr: None }), text: "a".into(), fg: rgb(1, 2, 3), bg: rgb(0, 0, 0), bold: false, italic: false, selected: false, level: 0, mask: 0, wide: false, joins: false, table: None }], None);
        assert_eq!(runs[0].color, rgb(1, 2, 3));
    }

    /// 13n final review 1: a zoomed pane's rows are taller than the chrome's line, so a popup cuts
    /// a row by that row's own height (a row whose top is a default line above the popup still
    /// reaches into it), and a smaller-font pane's row that ends above the popup is left alone.
    #[test]
    fn popups_cut_pane_rows_by_their_own_height() {
        let mut s = Screen::new(10, 4);
        s.feed(b"line0\r\nline1\r\nline2");
        let rows_at = |f: &Frame, y: f32| f.rows.iter().filter(|r| r.y == y).map(|r| (r.clip.x, r.clip.w)).collect::<Vec<_>>();
        // Whether a piece of the row at `y` draws in the popup's columns.
        let reaches = |f: &Frame, y: f32, p: Rect| rows_at(f, y).iter().any(|&(x, w)| x < p.x + p.w && x + w > p.x);
        // A 2x pane: rows 40 tall. Row 1 spans y 40..80; the popup starts at y 70 (30 px below its top).
        let popup = Rect { x: 0.0, y: 70.0, w: 50.0, h: 20.0 };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, (10.0, 40.0), false, &CursorLook::shown(false), &DrawPrefs::default(), None, 7, None);
        assert!(!rows_at(&f, 40.0).is_empty());
        let mut g = f.clone();
        cut_out(&mut g, popup, 20.0);
        assert!(!reaches(&g, 40.0, popup), "row 1 (y 40..80) reaches the popup at y 70 and is cut: {:?}", rows_at(&g, 40.0));
        let mut g = f.clone();
        cut_rows_from(&mut g, popup, 20.0);
        assert!(!reaches(&g, 40.0, popup), "cut_rows_from by the row's height too: {:?}", rows_at(&g, 40.0));
        // A small-font pane: rows 10 tall. Row 1 is y 10..20, ending above the popup at y 70 (a 20 px chrome line would not reach either) and row 6 (y 60..70) just ends at the popup.
        let mut small = Screen::new(10, 8);
        small.feed(b"a\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng");
        let mut f = Frame::default();
        pane_with(&mut f, &small, RECT, (5.0, 10.0), false, &CursorLook::shown(false), &DrawPrefs::default(), None, 7, None);
        let before = rows_at(&f, 60.0);
        let mut g = f.clone();
        cut_out(&mut g, Rect { x: 0.0, y: 75.0, w: 50.0, h: 20.0 }, 20.0);
        assert_eq!(rows_at(&g, 60.0), before, "the row at y 60..70 ends above the popup: left whole");
    }

    /// iTerm2 49ad0c97e: in the dark look the chosen row's fill keeps the ink readable (it was white
    /// under light gray text), and in the light look too.
    #[test]
    fn a_dark_completion_list_keeps_its_chosen_row_readable() {
        // Relative luminance of a linear color, and the contrast ratio of two.
        let lum = |c: [f32; 4]| f64::from(c[0]) * 0.2126 + f64::from(c[1]) * 0.7152 + f64::from(c[2]) * 0.0722;
        let ratio = |a: [f32; 4], b: [f32; 4]| {
            let (x, y) = (lum(a), lum(b));
            (x.max(y) + 0.05) / (x.min(y) + 0.05)
        };
        let area = Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };
        for dark in [true, false] {
            let mut f = Frame::default();
            let rows: Vec<String> = vec!["alpha".into(), "beta".into()];
            let r = completion_list(&mut f, &rows, 1, None, (10.0, 20.0), area, (8.0, 16.0), dark).expect("drawn");
            // The chosen row's fill is the popup quad inside the box, not the box itself.
            let fill = f.popups.iter().find(|q| q.rect != r && q.rect.x >= r.x && q.rect.y > r.y).expect("a chosen row").color;
            let ink = rgba(f.rows.iter().flat_map(|t| t.spans.iter()).find(|s| s.text == "beta").expect("the row's text").color, 1.0);
            assert!(ratio(fill, ink) >= 4.5, "dark={dark}: {ink:?} on {fill:?} is {}", ratio(fill, ink));
        }
    }

    /// 13m Task 7: a popup, a toast or a find bar over a pane's right edge lies over the
    /// scrollbar, not under it: whatever cuts the text cuts the bar and its ticks.
    #[test]
    fn popups_lie_over_the_scrollbar() {
        use crate::scrollbar::{Series, Style, geometry};
        let pane = Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };
        let g = geometry(pane, Style::Legacy, 1.0, 100, 50, 0).unwrap();
        let hits = |f: &Frame, r: Rect| f.scrollbars.iter().any(|q| q.rect.x < r.x + r.w && q.rect.x + q.rect.w > r.x && q.rect.y < r.y + r.h && q.rect.y + q.rect.h > r.y);
        let fresh = || {
            let mut f = Frame::default();
            scrollbar(&mut f, &g, Style::Legacy, false, false);
            scrollbar_ticks(&mut f, g.minimap(false, 1.0), &[(Series::Search, vec![10, 40])], 150, 1.0);
            f
        };
        let over = Rect { x: 700.0, y: 100.0, w: 100.0, h: 300.0 };
        let mut f = fresh();
        assert!(hits(&f, over), "the bar is there before the popup");
        assert!(f.overlay.is_empty() && f.quads.is_empty(), "the bar is its own layer");
        cut_out(&mut f, over, CELL.1);
        assert!(!hits(&f, over), "cut_out trims the bar and its ticks");
        assert!(hits(&f, Rect { x: 780.0, y: 0.0, w: 20.0, h: 90.0 }), "the part above the popup stays");
        let mut f = fresh();
        cut_rows_from(&mut f, over, CELL.1);
        assert!(!hits(&f, over), "so does every surface that cuts rows");
        // The renderer draws the layer (after the strokes, before the overlay): wired, not dropped.
        assert!(include_str!("render.rs").contains("frame.scrollbars"));
    }

    #[test]
    fn underlines_are_cut_out_under_popups() {
        let mut f = Frame::default();
        let q = |x: f32, w: f32| Quad { rect: Rect { x, y: 19.0, w, h: 1.0 }, color: [1.0; 4] };
        f.underlines = vec![q(0.0, 100.0), q(200.0, 10.0)];
        cut_out(&mut f, Rect { x: 40.0, y: 0.0, w: 20.0, h: 40.0 }, 20.0);
        let xs: Vec<(f32, f32)> = f.underlines.iter().map(|q| (q.rect.x, q.rect.w)).collect();
        assert_eq!(xs, vec![(0.0, 40.0), (60.0, 40.0), (200.0, 10.0)]);
    }

    /// One rule for every Termurion surface drawn over pane rows: where it cuts the text it cuts the
    /// underline and strikethrough strokes too, or a program's SGR 4 or 9 line would draw through it.
    #[test]
    fn surfaces_over_rows_cut_the_strokes_too() {
        let line = format!("\x1b[4;9m{}\x1b[0m\r\n", "x".repeat(80)).repeat(23);
        let s = screen(line.as_bytes());
        let hits = |f: &Frame, r: Rect| f.underlines.iter().chain(&f.strikes).any(|q| q.rect.x < r.x + r.w && q.rect.x + q.rect.w > r.x && q.rect.y < r.y + r.h && q.rect.y + q.rect.h > r.y);
        let fresh = || {
            let mut f = Frame::default();
            pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false));
            assert!(hits(&f, RECT), "the strokes are there before the surface");
            f
        };
        let mut f = fresh();
        let r = toast(&mut f, "saved", RECT, CELL, true);
        assert!(!hits(&f, r), "toast {r:?}");
        let mut f = fresh();
        let r = banner(&mut f, "oops", RECT, CELL);
        assert!(!hits(&f, r), "banner {r:?}");
        let mut f = fresh();
        let bar = FindBar { query: "abc", count: "2/5", mode: "Smart Case", error: false, notice: None, progress: None, selection: rgb(0, 0, 0) };
        let mode = find_bar(&mut f, &bar, RECT, CELL);
        let r = Rect { x: mode.x, y: 0.0, w: 10.0, h: CELL.1 };
        assert!(!hits(&f, r), "find bar {r:?}");
        let mut f = fresh();
        let ib = crate::infobar::Bar { id: "x".into(), text: "hi".into(), buttons: vec!["_Yes".into()], important: true };
        let l = crate::infobar::layout(&ib, RECT, CELL);
        let r = info_bar(&mut f, &ib, &l, CELL);
        assert!(!hits(&f, r), "info bar {r:?}");
        let mut f = fresh();
        timestamps(&mut f, &[(3, "12:00:00".to_string())], RECT, CELL, None, STAMP_COLORS);
        let r = Rect { x: 800.0 - 100.0, y: 60.0, w: 100.0, h: CELL.1 };
        assert!(!hits(&f, r), "timestamp {r:?}");
    }

    /// A row of underlined and struck SPACES pushes no text row, so a cut that follows the text
    /// rows alone leaves its strokes through the toast and the find bar: they cut by their rect.
    #[test]
    fn toast_and_find_bar_cut_strokes_on_blank_rows() {
        let line = format!("\x1b[4;9m{}\x1b[0m\r\n", " ".repeat(80)).repeat(23);
        let s = screen(line.as_bytes());
        let hits = |f: &Frame, r: Rect| f.underlines.iter().chain(&f.strikes).any(|q| q.rect.x < r.x + r.w && q.rect.x + q.rect.w > r.x && q.rect.y < r.y + r.h && q.rect.y + q.rect.h > r.y);
        let fresh = || {
            let mut f = Frame::default();
            pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false));
            assert!(f.rows.iter().all(|r| r.spans.iter().all(|sp| sp.text.trim().is_empty())), "no row has visible text");
            assert!(hits(&f, RECT), "the strokes are there before the surface");
            f
        };
        let mut f = fresh();
        let r = toast(&mut f, "saved", RECT, CELL, true);
        assert!(!hits(&f, r), "toast {r:?}");
        let mut f = fresh();
        let bar = FindBar { query: "abc", count: "2/5", mode: "Smart Case", error: false, notice: None, progress: None, selection: rgb(0, 0, 0) };
        let mode = find_bar(&mut f, &bar, RECT, CELL);
        assert!(!hits(&f, Rect { x: mode.x, y: 0.0, w: 10.0, h: CELL.1 }), "find bar");
    }

    #[test]
    fn draw_prefs_come_from_the_globals() {
        let mut g = crate::globals::Globals::empty(std::path::Path::new("none.toml"));
        let m = crate::underline::Metrics { underline_offset: 2.0, thickness: 1.0, x_height: 8.0, baseline: 16.0 };
        let on = DrawPrefs::from_globals(&g, m, 2.0);
        assert!(on.underline_hyperlinks && !on.solid_underlines, "iTerm2's defaults");
        assert_eq!((on.metrics, on.scale), (m, 2.0));
        g.set("UnderlineHyperlinks", toml::Value::Boolean(false));
        g.set("SolidUnderlines", toml::Value::Boolean(true));
        let off = DrawPrefs::from_globals(&g, m, 1.0);
        assert!(!off.underline_hyperlinks && off.solid_underlines);
    }

    #[test]
    fn reuse_rows_follows_its_setting() {
        let mut g = crate::globals::Globals::empty(std::path::Path::new("none.toml"));
        let m = crate::underline::Metrics { underline_offset: 2.0, thickness: 1.0, x_height: 8.0, baseline: 16.0 };
        assert!(DrawPrefs::from_globals(&g, m, 1.0).reuse_rows, "on by default");
        g.set("RedrawOnlyChangedRows", toml::Value::Boolean(false));
        assert!(!DrawPrefs::from_globals(&g, m, 1.0).reuse_rows);
        assert!(!DrawPrefs::default().reuse_rows, "the plain default keeps the full path");
    }

    #[test]
    fn strikes_are_trimmed_like_underlines() {
        let q = |x: f32, w: f32| Quad { rect: Rect { x, y: 15.0, w, h: 1.0 }, color: [1.0; 4] };
        let mut f = Frame::default();
        f.strikes = vec![q(0.0, 100.0)];
        cut_out(&mut f, Rect { x: 40.0, y: 0.0, w: 20.0, h: 40.0 }, 20.0);
        let xs: Vec<(f32, f32)> = f.strikes.iter().map(|q| (q.rect.x, q.rect.w)).collect();
        assert_eq!(xs, vec![(0.0, 40.0), (60.0, 40.0)]);
        let mut layer = Frame::default();
        layer.strikes.push(q(0.0, 10.0));
        lay_over(&mut f, layer, Rect { x: 0.0, y: 100.0, w: 10.0, h: 10.0 }, 1.0, rgb(0, 0, 0), 16.0);
        assert_eq!(f.strikes.len(), 3, "the bar's own strike comes");
    }

    #[test]
    fn lay_over_clips_underlines() {
        let bar = Rect { x: 0.0, y: 0.0, w: 100.0, h: 20.0 };
        let mut f = Frame::default();
        f.underlines.push(Quad { rect: Rect { x: 0.0, y: 10.0, w: 50.0, h: 1.0 }, color: [1.0; 4] });
        f.underlines.push(Quad { rect: Rect { x: 0.0, y: 30.0, w: 50.0, h: 1.0 }, color: [1.0; 4] });
        let mut layer = Frame::default();
        layer.underlines.push(Quad { rect: Rect { x: 0.0, y: 15.0, w: 10.0, h: 1.0 }, color: [1.0, 1.0, 1.0, 1.0] });
        lay_over(&mut f, layer, bar, 1.0, rgb(0, 0, 0), 16.0);
        let ys: Vec<f32> = f.underlines.iter().map(|q| q.rect.y).collect();
        assert_eq!(ys, vec![30.0, 15.0], "the sessions' underline under the bar goes, the bar's own comes");
    }

    #[test]
    fn hover_underlines_in_the_link_color() {
        let s = screen(b"see x.rs");
        let mut f = Frame::default();
        let link = rgb(0x06, 0x45, 0xad);
        let hover = crate::find::Match { start: crate::find::Pos { row: 0, col: 4 }, end: crate::find::Pos { row: 0, col: 7 } };
        let hl = Highlights { matches: &[], color: rgb(0xff, 0xff, 0), hover: Some(hover), link, labels: &[], notes: &[], dim: crate::dim::Dim::LEGACY, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(0, 0, 0); 2] };
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        let q = f.overlay.iter().find(|q| q.color == rgba(link, 1.0)).unwrap();
        assert_eq!(q.rect, Rect { x: 40.0, y: CELL.1 - 1.0, w: 40.0, h: 1.0 });
        let x = f.rows.iter().flat_map(|r| r.spans.iter()).find(|sp| sp.text.starts_with("x.rs")).unwrap();
        assert_eq!(x.color, link);
    }

    /// The row "ab " + aleph + bet draws the aleph (logical column 3) at visual column 4 and the
    /// bet (logical 4) at visual column 3. Everything placed by a logical column follows.
    fn hl_with<'a>(matches: &'a [crate::find::Match], labels: &'a [(crate::find::Pos, String)], notes: &'a [(crate::find::Match, Option<String>)]) -> Highlights<'a> {
        Highlights { matches, color: rgb(0xff, 0xff, 0), hover: None, link: rgb(0, 0, 0xff), labels, notes, dim: crate::dim::Dim::LEGACY, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(0, 0, 0); 2] }
    }

    fn at(col: usize) -> crate::find::Pos {
        crate::find::Pos { row: 0, col }
    }

    #[test]
    fn bidi_find_and_selection_follow_the_order() {
        let mut s = screen("ab \u{5d0}\u{5d1}".as_bytes());
        // A find match over logical 3..4 is one run at visual 3..4.
        let m = [crate::find::Match { start: at(3), end: at(4) }];
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl_with(&m, &[], &[])), crate::render::DEFAULT_FACE, None);
        let yellow: Vec<Rect> = f.quads.iter().filter(|q| q.color == rgba(rgb(0xff, 0xff, 0), 1.0)).map(|q| q.rect).collect();
        assert_eq!(yellow, vec![Rect { x: 30.0, y: 0.0, w: 20.0, h: 20.0 }]);
        // A selection of logical column 3 shades visual column 4.
        let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(0), Column(3)), Side::Left);
        sel.update(Point::new(Line(0), Column(3)), Side::Right);
        s.term_mut().selection = Some(sel);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, false, &CursorLook::shown(false));
        let shade: Vec<Rect> = f.quads.iter().filter(|q| q.color == rgba(s.palette.selection, 1.0)).map(|q| q.rect).collect();
        assert_eq!(shade, vec![Rect { x: 40.0, y: 0.0, w: 10.0, h: 20.0 }]);
    }

    #[test]
    fn bidi_labels_notes_and_ime_follow_the_order() {
        let s = screen("ab \u{5d0}\u{5d1}".as_bytes());
        // A two-character label over logical 3..5 sits where its cells are, at visual 3.
        let labels = [(at(3), "12".to_string())];
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl_with(&[], &labels, &[])), crate::render::DEFAULT_FACE, None);
        let tag = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "12")).unwrap();
        assert_eq!(tag.x, 30.0);
        // A one-character label over the aleph sits at its visual column 4.
        let labels = [(at(3), "A".to_string())];
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl_with(&[], &labels, &[])), crate::render::DEFAULT_FACE, None);
        assert_eq!(f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "A")).unwrap().x, 40.0);
        // A note over logical 3 underlines visual 4; over logical 0..3 it is two pieces.
        let notes = [(crate::find::Match { start: at(3), end: at(3) }, None), (crate::find::Match { start: at(0), end: at(3) }, None)];
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl_with(&[], &[], &notes)), crate::render::DEFAULT_FACE, None);
        let y = CELL.1 - 3.0;
        let lines: Vec<(f32, f32)> = f.overlay.iter().filter(|q| q.color == rgba(NOTE, 1.0) && q.rect.y == y).map(|q| (q.rect.x, q.rect.w)).collect();
        assert_eq!(lines, vec![(40.0, 10.0), (0.0, 30.0), (40.0, 10.0)], "{lines:?}");
        // The IME composition over logical 3 draws at visual 4 and its caret at logical 4 is at visual 3.
        use crate::ime::{Drawn, Piece};
        let yellow = rgb(255, 255, 0);
        let mut look = CursorLook::shown(true);
        look.geometry.base_cell = CELL;
        look.ime = Some(Drawn { pieces: vec![Piece { row: 0, col: 3, text: "x".to_string(), cells: 1 }], caret: (0, 4), caret_color: yellow });
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &look);
        let bg = rgba(s.palette.bg, 1.0);
        assert!(f.popups.iter().any(|q| q.color == bg && q.rect.x == 40.0), "{:?}", f.popups);
        assert!(f.overlay.iter().any(|q| q.color == rgba(yellow, 1.0) && q.rect.x == 30.0), "caret: {:?}", f.overlay);
    }

    #[test]
    fn labels_hide_the_text_under_them() {
        let s = screen(b"see https://x.y now");
        let mut f = Frame::default();
        let labels = [(crate::find::Pos { row: 0, col: 4 }, "1".to_string())];
        let hl = Highlights { matches: &[], color: rgb(0xff, 0xff, 0), hover: None, link: rgb(0, 0, 0xff), labels: &labels, notes: &[], dim: crate::dim::Dim::LEGACY, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(0, 0, 0); 2] };
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        let texts: Vec<String> = f.rows.iter().map(|r| r.spans.iter().map(|s| s.text.as_str()).collect()).collect();
        assert!(texts.iter().any(|t| t.starts_with("see  ttps")), "{texts:?}");
        let tag = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "1")).unwrap();
        assert_eq!((tag.x, tag.y), (40.0, 0.0));
        assert!(f.quads.iter().any(|q| q.color == rgba(LABEL_BG, 1.0) && q.rect.x == 40.0));
    }

    #[test]
    fn copy_mode_cursor_is_a_flag() {
        let mut f = Frame::default();
        copy_cursor(&mut f, RECT, CELL, 2, 3, false);
        let white = rgba(rgb(0xff, 0xff, 0xff), 1.0);
        let fills: Vec<Rect> = f.overlay.iter().filter(|q| q.color == white).map(|q| q.rect).collect();
        assert!(fills.len() >= 3, "{fills:?}");
        let cell = Rect { x: 30.0, y: 40.0, w: 10.0, h: 20.0 };
        for r in &fills {
            assert!(r.x >= cell.x && r.x + r.w <= cell.x + cell.w + 0.01, "{r:?}");
            assert!(r.y >= cell.y + cell.h * 2.0 / 3.0 - 0.01 && r.y + r.h <= cell.y + cell.h + 0.01, "{r:?}");
        }
        let mut g = Frame::default();
        copy_cursor(&mut g, RECT, CELL, 2, 3, true);
        assert!(g.overlay.iter().any(|q| q.color == rgba(rgb(0xc1, 0xde, 0xff), 1.0)));
    }

    #[test]
    fn annotated_text_is_underlined_in_yellow() {
        let s = screen(b"see x.rs");
        let mut f = Frame::default();
        let m = crate::find::Match { start: crate::find::Pos { row: 0, col: 4 }, end: crate::find::Pos { row: 0, col: 7 } };
        let notes = [(m, Some("a file".to_string()))];
        let hl = Highlights { matches: &[], color: rgb(0xff, 0xff, 0), hover: None, link: rgb(0, 0, 0xff), labels: &[], notes: &notes, dim: crate::dim::Dim::LEGACY, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(0, 0, 0); 2] };
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        assert!(f.overlay.iter().any(|q| q.color == rgba(NOTE, 1.0) && q.rect == Rect { x: 40.0, y: CELL.1 - 3.0, w: 40.0, h: 1.0 }), "{:?}", f.overlay);
        assert!(f.rows.iter().any(|r| r.spans.iter().any(|s| s.text == "a file")));
    }

    #[test]
    fn cursor_guide_fills_the_cursor_row() {
        let mut f = Frame::default();
        cursor_guide(&mut f, RECT, CELL, 3, [0.5, 0.9, 1.0, 0.25]);
        let q = f.quads.last().unwrap();
        assert_eq!(q.rect, Rect { x: 0.0, y: 60.0, w: 800.0, h: 20.0 });
        assert_eq!(q.color[3], 0.25);
    }

    #[test]
    fn timestamps_sit_at_the_right() {
        let mut f = Frame::default();
        timestamps(&mut f, &[(2, "14:02:09".into())], RECT, CELL, None, STAMP_COLORS);
        let r = f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == "14:02:09")).unwrap();
        assert_eq!((r.x, r.y), (800.0 - 90.0, 40.0));
        assert!(f.quads.iter().any(|q| q.rect.x < 710.0 && q.rect.x + q.rect.w == 800.0 && q.rect.y == 40.0));
        // The profile's foreground on its background at 0.9 alpha, as in every iTerm2 mode.
        assert_eq!(r.spans[0].color, STAMP_COLORS.0);
        assert!(f.quads.iter().all(|q| q.color == rgba(STAMP_COLORS.1, 0.9)));
    }

    /// A light profile: dark text on a white background.
    const STAMP_COLORS: (Rgb, Rgb) = (rgb(0x10, 0x10, 0x10), rgb(0xff, 0xff, 0xff));

    #[test]
    fn adjacent_labels_follow_iterm2() {
        let col = Rect { x: 700.0, y: 0.0, w: 100.0, h: 200.0 };
        let labels: Vec<(usize, String)> = vec![(2, "14:02:09".into()), (3, "14:02:09".into()), (4, "14:02:10".into())];
        let text_row = |y: f32| TextRow { x: 0.0, y, spans: Default::default(), clip: Rect { x: 0.0, y, w: 800.0, h: 20.0 }, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 };
        let mut f = Frame::default();
        f.rows.push(text_row(40.0));
        timestamps(&mut f, &labels, Rect { x: 0.0, y: 0.0, w: 700.0, h: 200.0 }, CELL, Some(col), STAMP_COLORS);
        // No text row is clipped, and nothing is cut out of the text.
        assert_eq!(f.rows[0].clip.w, 800.0);
        let stamp = |t: &str| f.rows.iter().find(|r| r.spans.iter().any(|s| s.text == t));
        // One block, left aligned at the column's right edge less the widest label and a cell.
        let a = stamp("14:02:09").unwrap();
        assert_eq!((a.x, a.y), (710.0, 40.0));
        assert_eq!(stamp("14:02:10").unwrap().x, 710.0);
        // The row right below with the same text is a repeat: two 1 px lines, no text.
        assert_eq!(f.rows.iter().filter(|r| r.spans.iter().any(|s| s.text == "14:02:09")).count(), 1);
        let lines: Vec<_> = f.quads.iter().filter(|q| q.rect.y == 60.0 && q.rect.w == 1.0 && q.rect.h == CELL.1).map(|q| q.rect.x).collect();
        assert_eq!(lines, vec![719.0, 721.0]);
        // Everything stays inside the column.
        assert!(f.rows.iter().skip(1).all(|r| r.clip.x >= col.x && r.clip.x + r.clip.w <= col.x + col.w));
        assert!(f.quads.iter().all(|q| q.rect.x >= col.x && q.rect.x + q.rect.w <= col.x + col.w));
        // Readable on a light profile: its foreground (the repeat lines too) on a 0.9-alpha block
        // of its background behind every row, as iTerm2 draws every mode.
        assert_eq!(a.spans[0].color, STAMP_COLORS.0);
        let fill = |y: f32| f.quads.iter().find(|q| q.rect.y == y && q.color == rgba(STAMP_COLORS.1, 0.9)).map(|q| (q.rect.x, q.rect.x + q.rect.w));
        assert_eq!([fill(40.0), fill(60.0), fill(80.0)], [Some((710.0, 800.0)); 3]);
        assert!(f.quads.iter().filter(|q| q.rect.w == 1.0).all(|q| q.color == rgba(STAMP_COLORS.0, 1.0)));
    }

    /// iTerm2 never cuts a label: a block wider than the column starts further left, over the
    /// text (`x = MAX(0, maxX - w)`), and the text under it stops where it starts.
    #[test]
    fn adjacent_labels_wider_than_the_column_extend_over_the_text() {
        let col = Rect { x: 700.0, y: 0.0, w: 40.0, h: 100.0 };
        let text = Rect { x: 0.0, y: 0.0, w: 700.0, h: 100.0 };
        let text_row = |y: f32| TextRow { x: 0.0, y, spans: Default::default(), clip: Rect { x: 0.0, y, w: 700.0, h: 20.0 }, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 };
        let mut f = Frame::default();
        f.rows.push(text_row(0.0));
        f.rows.push(text_row(20.0));
        timestamps(&mut f, &[(0, "2026 Mar 7 14:02:09".into())], text, CELL, Some(col), STAMP_COLORS);
        // 19 characters and a cell of margin: 200 px, ending at the column's right edge.
        let label = &f.rows[2];
        assert_eq!(label.x, 540.0);
        assert!(label.clip.x <= 540.0 && label.clip.x + label.clip.w == 740.0, "{:?}", label.clip);
        assert_eq!(f.rows[0].clip.w, 540.0, "the text under the label stops where it starts");
        assert_eq!(f.rows[1].clip.w, 700.0, "a row without a label keeps its text");
        assert!(f.quads.iter().any(|q| q.rect == Rect { x: 540.0, y: 0.0, w: 200.0, h: 20.0 } && q.color == rgba(STAMP_COLORS.1, 0.9)));
        // A block wider than the whole pane starts at the text's left edge.
        let mut f = Frame::default();
        timestamps(&mut f, &[(0, "2026 Mar 7 14:02:09".into())], Rect { w: 100.0, ..text }, CELL, Some(Rect { x: 100.0, ..col }), STAMP_COLORS);
        assert_eq!(f.rows[0].x, 0.0);
    }

    /// R-F3c (3d08ff7c9): Find Cursor points at the middle of the cell as a natural-width row
    /// draws it.
    #[test]
    fn find_cursor_centers_on_the_drawn_cell() {
        assert_eq!(cell_middle(None, 3, 10.0), 35.0);
        let geometry = crate::natural_width::ColumnGeometry::new(vec![0.0, 10.0, 14.0, 26.0, 40.0], 10.0).unwrap();
        let layout = crate::natural_width::RowLayout { geometry, words: Vec::new(), blank: vec![false; 4] };
        assert_eq!(cell_middle(Some(&layout), 1, 10.0), 12.0);
        assert_eq!(cell_middle(Some(&layout), 2, 10.0), 20.0);
        assert_eq!(cell_middle(Some(&layout), 5, 10.0), 55.0, "past the table one cell each");
    }

    #[test]
    fn find_cursor_leaves_a_hole() {
        let mut f = Frame::default();
        let area = Rect { x: 0.0, y: 0.0, w: 400.0, h: 300.0 };
        find_cursor(&mut f, area, (200.0, 150.0), 30.0);
        let covers = |x: f32, y: f32| f.overlay.iter().any(|q| x >= q.rect.x && x < q.rect.x + q.rect.w && y >= q.rect.y && y < q.rect.y + q.rect.h);
        assert!(!covers(200.0, 150.0));
        assert!(!covers(220.0, 150.0));
        assert!(covers(5.0, 5.0));
        assert!(covers(240.0, 150.0));
        assert!(covers(200.0, 190.0));
        assert!(f.overlay.iter().all(|q| q.color[3] > 0.5 && q.color[3] < 0.8));
    }

    #[test]
    fn notes_stay_inside_the_pane() {
        let s = Screen::new(10, 4);
        let mut f = Frame::default();
        let m = crate::find::Match { start: crate::find::Pos { row: 0, col: 16 }, end: crate::find::Pos { row: 1_000_000, col: 19 } };
        let notes = [(m, Some("n".to_string()))];
        let rect = Rect { x: 0.0, y: 0.0, w: 100.0, h: 80.0 };
        let hl = Highlights { matches: &[], color: rgb(0xff, 0xff, 0), hover: None, link: rgb(0, 0, 0xff), labels: &[], notes: &notes, dim: crate::dim::Dim::LEGACY, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(0, 0, 0); 2] };
        pane_with(&mut f, &s, rect, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        assert!(f.overlay.iter().all(|q| q.rect.x + q.rect.w <= rect.w + 0.01 && q.rect.y + q.rect.h <= rect.h + 0.01), "{:?}", f.overlay);
        assert!(f.overlay.len() < 50);
    }

    #[test]
    fn tiles_become_textured_quads() {
        let mut s = screen(b"");
        let img = crate::images::Image {
            width_px: 20,
            height_px: 20,
            cols: 2,
            rows: 1,
            frames: vec![crate::images::Frame { rgba: std::sync::Arc::new(vec![9; 20 * 20 * 4]), delay_ms: 0 }],
            broken: false,
            keep_aspect: false,
            uid: 0,
            filename: None,
            paused: None,
        };
        s.place_image(img, true);
        let mut f = Frame::default();
        pane(&mut f, &s, RECT, CELL, true, &CursorLook::shown(false));
        assert_eq!(f.images.len(), 2);
        assert_eq!(f.images[0].rect, Rect { x: 0.0, y: 0.0, w: 10.0, h: 20.0 });
        assert_eq!(f.images[0].uv, [0.0, 0.0, 0.5, 1.0]);
        assert_eq!(f.images[1].uv, [0.5, 0.0, 1.0, 1.0]);
        assert_eq!(f.images[0].size, (20, 20));
    }

    #[test]
    fn kept_shape_letterboxes_the_picture() {
        // A 2:1 picture in a 2x1 cell box of 20x20 px sits in a 20x10 band in the middle.
        let img = crate::images::Image {
            width_px: 20,
            height_px: 10,
            cols: 2,
            rows: 1,
            frames: vec![crate::images::Frame { rgba: std::sync::Arc::new(vec![0; 800]), delay_ms: 0 }],
            broken: false,
            keep_aspect: true,
            uid: 7,
            filename: None,
            paused: None,
        };
        let t = alacritty_terminal::term::cell::Tile { image: 1, x: 1, y: 0 };
        let q = tile_quad(&img, t, Rect { x: 110.0, y: 40.0, w: 10.0, h: 20.0 }, 0).unwrap();
        assert_eq!(q.rect, Rect { x: 110.0, y: 45.0, w: 10.0, h: 10.0 });
        assert_eq!(q.uv, [0.5, 0.0, 1.0, 1.0]);
        assert_eq!(q.key, (7, 0));
    }

    #[test]
    fn animation_frames_follow_the_clock() {
        let f = |d| crate::images::Frame { rgba: std::sync::Arc::new(vec![]), delay_ms: d };
        let frames = [f(100), f(50)];
        assert_eq!(frame_at(&frames, 0), 0);
        assert_eq!(frame_at(&frames, 120), 1);
        assert_eq!(frame_at(&frames, 160), 0);
        assert_eq!(frame_at(&[f(0)], 999), 0);
    }

    #[test]
    fn current_frame_is_drawn() {
        use base64::Engine;
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let send = |s: &mut Screen, keys: &str, px: u8| {
            let data = base64::engine::general_purpose::STANDARD.encode([px; 800]);
            s.feed(format!("\x1b_G{keys},q=2;{data}\x1b\\").as_bytes());
        };
        let rect = Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
        let look = CursorLook::shown(false);
        let mut cache = crate::scene_rows::RowCache::new();
        let mut draw = |s: &mut Screen| {
            s.refresh_kitty_pictures();
            let mut f = Frame::default();
            pane_with(&mut f, s, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, Some(&mut cache));
            cache.end_frame();
            (f.images_over.first().or(f.images.first()).map(|q| (q.pixels[0], q.key)).unwrap(), f)
        };
        for keys in ["a=T,i=1,f=32,s=10,v=20,C=1", "a=T,i=1,f=32,s=10,v=20,U=1,c=1,r=1"] {
            s.feed(b"\x1bc");
            send(&mut s, keys, 255);
            if keys.contains("U=1") {
                s.feed("\x1b[38;2;0;0;1m\u{10EEEE}\u{0305}\u{0305}\x1b[0m".as_bytes());
            }
            let ((first, root_key), _) = draw(&mut s);
            send(&mut s, "a=f,i=1,f=32,s=10,v=20", 7);
            send(&mut s, "a=a,i=1,c=2", 0);
            let ((second, key), f) = draw(&mut s);
            assert_eq!((first, second), (255, 7), "{keys}");
            assert_ne!(key, root_key, "another frame is another texture");
            let mut ids = Vec::new();
            crate::anim_refresh::drawn_in(&f, &mut ids);
            assert_eq!(ids, vec![key.0]);
            // Every frame shown has a key of its own, under the image's one id.
            send(&mut s, "a=a,i=1,c=1", 0);
            let ((back, again), _) = draw(&mut s);
            assert_eq!((back, again.0), (255, key.0));
            assert!(again != key && again != root_key);
        }
    }

    #[test]
    fn animation_wakes_at_the_next_frame() {
        let f = |d| crate::images::Frame { rgba: std::sync::Arc::new(vec![]), delay_ms: d };
        assert_eq!(ms_to_next_frame(&[f(100), f(50)], 30), Some(70));
        assert_eq!(ms_to_next_frame(&[f(100), f(50)], 120), Some(30));
        assert_eq!(ms_to_next_frame(&[f(100)], 30), None);
        assert_eq!(ms_to_next_frame(&[f(0), f(0)], 30), None);
    }

    #[test]
    fn indicators_sit_top_right() {
        let mut f = Frame::default();
        let pane = Rect { x: 100.0, y: 50.0, w: 400.0, h: 300.0 };
        top_right_indicators(&mut f, pane, &[COPROCESS_GLYPH], rgb(1, 2, 3), (8.0, 16.0));
        assert_eq!(f.rows.len(), 1);
        let r = &f.rows[0];
        assert!(r.spans[0].icon && r.spans[0].text == COPROCESS_GLYPH.to_string());
        assert!(r.x > pane.x + pane.w - 40.0 && r.x < pane.x + pane.w && (r.y - pane.y).abs() < 8.0, "{} {}", r.x, r.y);
        let mut none = Frame::default();
        top_right_indicators(&mut none, pane, &[], rgb(1, 2, 3), (8.0, 16.0));
        assert!(none.rows.is_empty());
    }

    #[test]
    fn a_background_window_keeps_a_hollow_cursor() {
        let s = screen(b"ab");
        let hl = Highlights { matches: &[], color: rgb(0, 0, 0), hover: None, link: rgb(0, 0, 0), labels: &[], notes: &[], dim: crate::dim::Dim::NONE, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(0, 0, 0); 2] };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(true), &DrawPrefs::default(), Some(&hl), crate::render::DEFAULT_FACE, None);
        assert!(!f.overlay.iter().any(|q| q.rect == RECT), "the key pane of a background window keeps its brightness");
        assert!(!f.quads.iter().any(|q| q.color == rgba(s.palette.cursor, 1.0)), "its cursor is hollow");
    }

    #[test]
    fn dim_quads_follow_the_dim() {
        let s = screen(b"ab");
        let hl = |dim| Highlights { matches: &[], color: rgb(0, 0, 0), hover: None, link: rgb(0, 0, 0), labels: &[], notes: &[], dim, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(0, 0, 0); 2] };
        let whole = |f: &Frame| f.overlay.iter().any(|q| q.rect == RECT);
        // The render loop lays the gray quad over the whole pane; pane_with draws none with highlights.
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(true), &DrawPrefs::default(), Some(&hl(crate::dim::Dim::NONE)), crate::render::DEFAULT_FACE, None);
        assert!(!whole(&f));
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(true), &DrawPrefs::default(), Some(&hl(crate::dim::Dim { amount: 0.4, only_text: false })), crate::render::DEFAULT_FACE, None);
        assert!(!whole(&f), "the app draws the gray quad, not pane_with");
        // Dim Only Text: no quad, the text itself carries the dimmed color.
        let first = |f: &Frame| f.rows.iter().flat_map(|r| r.spans.iter()).find(|sp| sp.text.contains('a')).map(|sp| sp.color);
        let mut plain = Frame::default();
        pane_with(&mut plain, &s, RECT, CELL, false, &CursorLook::shown(true), &DrawPrefs::default(), Some(&hl(crate::dim::Dim::NONE)), crate::render::DEFAULT_FACE, None);
        let only_text = crate::dim::Dim { amount: 0.4, only_text: true };
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, false, &CursorLook::shown(true), &DrawPrefs::default(), Some(&hl(only_text)), crate::render::DEFAULT_FACE, None);
        assert!(!whole(&f));
        let fg = s.palette.fg;
        assert_eq!(first(&plain), Some(fg));
        assert_eq!(first(&f), Some(crate::dim::text_color(fg, only_text, crate::tab_theme::perceived(s.palette.bg))));
        assert_ne!(first(&f), first(&plain));
        // No highlights and not focused: today's quad (the screenshot path).
        let mut g = Frame::default();
        pane_with(&mut g, &s, RECT, CELL, false, &CursorLook::shown(true), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        assert!(g.overlay.iter().any(|q| q.rect == RECT && q.color == rgba(s.palette.bg, 0.4)));
        let mut g = Frame::default();
        pane_with(&mut g, &s, RECT, CELL, true, &CursorLook::shown(true), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        assert!(!whole(&g));
    }

    #[test]
    fn a_password_prompt_draws_the_key_for_the_cursor() {
        let key = crate::pwm_prompt::KEY_GLYPH.to_string();
        let hl = |key_cursor| Highlights { matches: &[], color: rgb(0, 0, 0), hover: None, link: rgb(0, 0, 0), labels: &[], notes: &[], dim: crate::dim::Dim::LEGACY, key_cursor, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(0, 0, 0); 2] };
        let key_row = |f: &Frame| f.rows.iter().find(|r| r.spans.iter().any(|s| s.icon && s.text == key)).cloned();
        let mut s = screen(b"ab");
        s.palette.bg = rgb(0, 0, 0);
        let mut f = Frame::default();
        pane_with(&mut f, &s, RECT, CELL, true, &CursorLook::shown(true), &DrawPrefs::default(), Some(&hl(true)), crate::render::DEFAULT_FACE, None);
        let row = key_row(&f).expect("the key is drawn");
        assert_eq!((row.clip.x, row.clip.y), (20.0, 0.0), "in the cursor's cell");
        assert_eq!(row.spans[0].color, rgb(0xff, 0xff, 0xff), "light on a dark background");
        assert!(!f.quads.iter().chain(&f.overlay).any(|q| q.color == rgba(s.palette.cursor, 1.0)), "no cursor shape");
        s.palette.bg = rgb(0xff, 0xff, 0xff);
        let mut light = Frame::default();
        pane_with(&mut light, &s, RECT, CELL, true, &CursorLook::shown(true), &DrawPrefs::default(), Some(&hl(true)), crate::render::DEFAULT_FACE, None);
        assert_eq!(key_row(&light).map(|r| r.spans[0].color), Some(rgb(0, 0, 0)), "dark on a light background");
        let mut blink = Frame::default();
        pane_with(&mut blink, &s, RECT, CELL, true, &CursorLook::shown(false), &DrawPrefs::default(), Some(&hl(true)), crate::render::DEFAULT_FACE, None);
        assert!(key_row(&blink).is_none(), "it blinks with the cursor");
        // Over the cell: the character under the cursor is still drawn.
        let on_c = screen(b"abc\x1b[D");
        let mut over = Frame::default();
        pane_with(&mut over, &on_c, RECT, CELL, true, &CursorLook::shown(true), &DrawPrefs::default(), Some(&hl(true)), crate::render::DEFAULT_FACE, None);
        assert!(key_row(&over).is_some_and(|r| r.clip.x == 20.0));
        assert_eq!(row_text(&over, 0).trim_end(), "abc", "the key does not blank the cell");
        let s = screen(b"ab");
        let mut plain = Frame::default();
        pane_with(&mut plain, &s, RECT, CELL, true, &CursorLook::shown(true), &DrawPrefs::default(), Some(&hl(false)), crate::render::DEFAULT_FACE, None);
        assert!(key_row(&plain).is_none());
        assert!(plain.quads.iter().any(|q| q.color == rgba(s.palette.cursor, 1.0)), "the cursor otherwise");
    }
    #[test]
    fn offscreen_band_draws_the_command() {
        let mut s = Screen::new(20, 4);
        s.feed(b"ls -R\r\nnext");
        let mut f = Frame::default();
        let pane = Rect { x: 0.0, y: 0.0, w: 160.0, h: 64.0 };
        pane_with(&mut f, &s, pane, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        let (before, overlay) = (f.rows.len(), f.overlay.len());
        let band = Rect { x: 0.0, y: 0.0, w: 160.0, h: 32.0 };
        let colors = ([0.105, 0.105, 0.105, 0.5], [0.5, 0.5, 0.5, 1.0]);
        offscreen_band(&mut f, &s, band, (0.0, 8.0), CELL, 0, colors, 3, &[]);
        let lin = |c: [f32; 4]| [srgb_to_linear((c[0] * 255.0).round() as u8), srgb_to_linear((c[1] * 255.0).round() as u8), srgb_to_linear((c[2] * 255.0).round() as u8), c[3]];
        assert!(f.popups.iter().any(|q| q.rect == band && q.color == lin(colors.0)), "{:?}", f.popups);
        assert!(f.popups.iter().any(|q| q.rect == Rect { h: 1.0, ..band } && q.color == lin(colors.1)));
        assert!(f.popups.iter().any(|q| q.rect == Rect { y: 31.0, h: 1.0, ..band } && q.color == lin(colors.1)));
        assert!(f.overlay.len() == overlay && f.quads.iter().all(|q| q.rect != band), "the box is a popup");
        let row = f.rows.last().unwrap();
        assert!(f.rows.len() > before);
        assert_eq!(row.spans.iter().map(|s| s.text.as_str()).collect::<String>(), "ls -R");
        assert_eq!((row.clip, row.face, row.y), (band, 3, 8.0));
    }

    #[test]
    fn offscreen_band_covers_row_zero() {
        // Row 0 is underlined, struck and box drawn; nothing of it shows inside the band.
        let mut s = Screen::new(20, 4);
        s.feed("\x1b[4;9m\u{2500}\u{2502}abc\x1b[0m\r\n\x1b[4mxyz".as_bytes());
        let mut f = Frame::default();
        let pane = Rect { x: 0.0, y: 0.0, w: 160.0, h: 64.0 };
        pane_with(&mut f, &s, pane, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        assert!(!f.glyphs.is_empty() && !f.underlines.is_empty() && !f.strikes.is_empty(), "the fixture draws all three");
        let band = Rect { x: 0.0, y: 0.0, w: 160.0, h: 32.0 };
        let under = f.rows.len();
        offscreen_band(&mut f, &s, band, (0.0, 8.0), CELL, 0, ([0.1, 0.1, 0.1, 0.5], [0.5, 0.5, 0.5, 1.0]), crate::render::DEFAULT_FACE, &[]);
        let hit = |r: Rect| r.x < band.x + band.w && r.x + r.w > band.x && r.y < band.y + band.h && r.y + r.h > band.y;
        assert!(f.underlines.iter().chain(&f.strikes).all(|q| !hit(q.rect)), "strokes: {:?}", f.underlines);
        assert!(f.glyphs.iter().all(|g| {
            let c = g.clip;
            !(hit(g.rect) && c.w > 0.0 && c.h > 0.0 && hit(c))
        }), "glyphs: {:?}", f.glyphs);
        assert!(f.rows.iter().enumerate().all(|(i, r)| i >= under || r.clip.w <= 0.0 || !hit(Rect { x: r.clip.x, y: r.y, w: r.clip.w, h: 16.0 })), "rows: {:?}", f.rows.iter().map(|r| (r.y, r.clip, r.spans.iter().map(|s| s.text.clone()).collect::<String>())).collect::<Vec<_>>());
    }

    /// Task 6 review 2: Termurion's surfaces over the pane's top (an info bar, the find bar, an
    /// indicator) keep their own pixels: the band's fill and outlines go around them, its text is
    /// clipped away from them, and what they drew is not cut.
    #[test]
    fn offscreen_band_leaves_later_surfaces_alone() {
        let mut s = Screen::new(20, 4);
        s.feed(b"ls -R\r\nnext");
        let mut f = Frame::default();
        let pane = Rect { x: 0.0, y: 0.0, w: 160.0, h: 64.0 };
        pane_with(&mut f, &s, pane, CELL, false, &CursorLook::shown(false), &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        let info = Rect { x: 0.0, y: 0.0, w: 160.0, h: 12.0 };
        let corner = Rect { x: 120.0, y: 12.0, w: 40.0, h: 20.0 };
        let span = Span { text: "Allow?".into(), color: rgb(255, 255, 255), bold: false, italic: false, alt_font: false, icon: false, prose: true, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        f.rows.push(TextRow { x: 4.0, y: 0.0, spans: vec![span].into(), clip: info, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        let band = Rect { x: 0.0, y: 0.0, w: 160.0, h: 32.0 };
        offscreen_band(&mut f, &s, band, (0.0, 8.0), CELL, 0, ([0.1, 0.1, 0.1, 0.5], [0.5, 0.5, 0.5, 1.0]), crate::render::DEFAULT_FACE, &[info, corner]);
        let touches = |a: Rect, b: Rect| a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y;
        for hole in [info, corner] {
            assert!(f.popups.iter().all(|q| !touches(q.rect, hole)), "box: {:?}", f.popups);
        }
        assert!(f.popups.iter().any(|q| q.rect.w > 0.0), "the band still shows below the info bar");
        let prompt = f.rows.iter().find(|r| r.spans[0].text == "Allow?").expect("the info bar's text survives");
        assert_eq!((prompt.x, prompt.clip), (4.0, info));
        let band_rows: Vec<&TextRow> = f.rows.iter().filter(|r| r.y == 8.0 && r.spans.iter().any(|s| s.text.contains("ls"))).collect();
        assert!(!band_rows.is_empty() && band_rows.iter().all(|r| !touches(r.clip, info) && !touches(r.clip, corner)), "band text clipped away from the surfaces: {:?}", band_rows.iter().map(|r| r.clip).collect::<Vec<_>>());
    }

    #[test]
    fn picker_hits_follow_iterm2() {
        let cell = (10.0, 20.0);
        let (fg, bg) = (rgb(0xee, 0xee, 0xee), rgb(0x10, 0x10, 0x10));
        let pane = Rect { x: 10.0, y: 20.0, w: 400.0, h: 300.0 };
        let mut f = Frame::default();
        let r = session_picker_button(&mut f, pane, "Link this session to AI chat?", fg, bg, cell, 1.0);
        assert!(((r.x + r.w / 2.0) - (pane.x + pane.w / 2.0)).abs() < 1.0, "centered across");
        assert!(((r.y + r.h / 2.0) - (pane.y + pane.h / 2.0)).abs() < 1.0, "centered down");
        let label_w = "Link this session to AI chat?".chars().count() as f32 * cell.0;
        assert!(r.w > label_w, "wider than the label: {} vs {label_w}", r.w);
        assert!(r.w < pane.w, "and narrower than this pane");
        assert!(r.h >= cell.1, "tall enough for a row");
        assert!(f.popups.iter().any(|q| q.rect == r), "the box is a popup, drawn under the text");
        assert!(f.overlay.is_empty(), "nothing goes in the overlay, which draws over text");
        assert_eq!(f.rows.len(), 1, "one label");
        let row = &f.rows[0];
        assert_eq!(row.spans.iter().map(|s| s.text.as_str()).collect::<String>(), "Link this session to AI chat?");
        assert!(row.x >= r.x && row.x + label_w <= r.x + r.w, "the label sits inside its box");
        // A pane narrower than the label: the box never spills over.
        let narrow = Rect { x: 0.0, y: 0.0, w: 120.0, h: 60.0 };
        let mut g = Frame::default();
        let r = session_picker_button(&mut g, narrow, "Link this session to AI chat?", fg, bg, cell, 1.0);
        assert!(r.w <= narrow.w && r.x >= narrow.x && r.x + r.w <= narrow.x + narrow.w, "kept inside the pane");
        assert!(r.h <= narrow.h);
    }

    /// A fixed markdown document laid out with a fixed measure, for the extraction test.
    fn sample_lines() -> Vec<crate::porthole::render::VisualLine> {
        use crate::porthole::{detect::Language, render};
        let md = "# Title\n\nSome *prose* with a [link](https://x.example/a) that wraps over more than one line of the narrow text.\n\n```rust\nfn main() {}\n```\n\n---\n\n- one\n- two\n";
        let doc = render::render(md, &Language::Markdown, &crate::palette::Palette::default(), true);
        let measure = |t: &str, _f: render::Face, s: f32| t.chars().count() as f32 * 8.0 * s;
        render::layout(&doc, 220.0, 16.0, &measure, false).lines
    }

    fn digest(f: &Frame) -> u64 {
        // FNV-1a over the frame's quads and rows.
        // The rows' `face` and the spans' `fake_bold` fields are 13n's; the digest is of the fields
        // the porthole drew before them.
        let text = format!("{:?}{:?}", f.quads, f.rows).replace(", face: 0", "").replace(", fake_bold: false", "").replace(", ligatures: 0", "").replace(", mask: 0", "").replace(", font: 0", "");
        text.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3))
    }

    #[test]
    fn doc_lines_draw_as_the_porthole_did() {
        let lines = sample_lines();
        let rect = Rect { x: 10.0, y: 20.0, w: 260.0, h: 300.0 };
        let chrome = PortholeChrome { fg: rgb(200, 200, 200), bg: rgb(20, 20, 20), language: "Markdown", wide: false, scroll_x: 0.0 };
        let marks = [(Rect { x: 8.0, y: 0.0, w: 40.0, h: 16.0 }, rgb(255, 230, 0), 0.5)];
        let mut whole = Frame::default();
        porthole(&mut whole, rect, rect, &lines, &marks, &chrome, (8.0, 16.0));
        // Before the extraction this exact frame came out of `porthole` alone; its digest was taken
        // from that code and the extraction must keep it.
        assert_eq!((whole.quads.len(), whole.rows.len(), digest(&whole)), GOLDEN, "the porthole's frame changed");
        // The same frame in two steps: the chrome with no lines, then the lines by `doc_lines`.
        let mut parts = Frame::default();
        porthole(&mut parts, rect, rect, &[], &[], &chrome, (8.0, 16.0));
        let inner = Rect { x: rect.x + 4.0, y: rect.y + 4.0 + 16.0, w: rect.w - 8.0, h: rect.h - 8.0 - 16.0 };
        let back = blend(chrome.bg, rgb(128, 128, 128), 0.2);
        doc_lines(&mut parts, (rect.x + PORTHOLE_MARGIN, rect.y + PORTHOLE_MARGIN + 16.0), &lines, &marks, inner, (inner.x, inner.w), back, chrome.fg);
        assert_eq!(parts.quads, whole.quads);
        assert_eq!(parts.rows, whole.rows);
    }

    #[test]
    fn a_float_draws_over_splits() {
        let mut base = Frame::default();
        let tiled_area = Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };
        // Two tiled panes with a divider across x=400 and text spanning the divider.
        base.quads.push(Quad { rect: Rect { x: 0.0, y: 0.0, w: 399.0, h: 600.0 }, color: rgba(rgb(20, 20, 24), 1.0) });
        base.quads.push(Quad { rect: Rect { x: 401.0, y: 0.0, w: 399.0, h: 600.0 }, color: rgba(rgb(20, 20, 24), 1.0) });
        dividers(&mut base, &[Divider { rect: Rect { x: 399.0, y: 0.0, w: 2.0, h: 600.0 }, path: vec![], axis: crate::layout::Axis::Row, parent: tiled_area }], rgb(80, 80, 90));
        let sp = |t: &str| super::Span { text: t.into(), color: rgb(220, 220, 220), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        base.rows.push(TextRow { x: 350.0, y: 120.0, spans: vec![sp("tiled text")].into(), clip: Rect { x: 350.0, y: 120.0, w: 120.0, h: 20.0 }, scale: 1.0, face: 0, gain: 1.0 });

        // Float covers [200..600, 100..400], straddling the divider and tiled text.
        let float_rect = Rect { x: 200.0, y: 100.0, w: 400.0, h: 300.0 };
        let mut float_layer = Frame::default();
        float_layer.quads.push(Quad { rect: float_rect, color: rgba(rgb(30, 32, 40), 1.0) });
        float_layer.rows.push(TextRow { x: 210.0, y: 130.0, spans: vec![sp("float text")].into(), clip: float_rect, scale: 1.0, face: 0, gain: 1.0 });
        draw_float_chrome(&mut float_layer, float_rect, 1.0, rgb(100, 150, 255), 1.0, true);

        lay_float_over(&mut base, float_layer, float_rect, 20.0, 1.0);

        // Tiled text inside float_rect is completely cut out; float text is present.
        assert!(base.rows.iter().all(|r| r.spans.iter().all(|s| s.text != "tiled text") || r.clip.w == 0.0), "tiled row covered by float is clipped away");
        assert!(base.rows.iter().any(|r| r.spans.iter().any(|s| s.text == "float text")), "float row is drawn");
        // Divider quads inside float_rect are cut out, leaving only segments above/below float_rect.
        assert!(base.overlay.iter().all(|q| q.rect.x != 399.0 || q.rect.y + q.rect.h <= float_rect.y || q.rect.y >= float_rect.y + float_rect.h), "divider does not bleed through float");
        // Border and shadow quads exist.
        assert!(base.overlay.iter().any(|q| q.color == rgba(rgb(100, 150, 255), 1.0)), "active float border drawn");
        assert!(base.overlay.iter().any(|q| q.color[0] == 0.0 && q.color[3] > 0.0 && (q.rect.y >= float_rect.y + float_rect.h || q.rect.x + q.rect.w <= float_rect.x || q.rect.x >= float_rect.x + float_rect.w)), "drop shadow drawn outside float");
    }
}

#[cfg(test)]
mod title_bar_tests {
    use super::*;
    use crate::hexcolor::white;
    use crate::pane_title::{self, Look};

    const CELL: (f32, f32) = (8.0, 16.0);

    fn dark_active() -> Look {
        Look { background: white(0.27), background_alpha: 1.0, text: (white(0.8), 1.0), menu: (white(0.8), 0.55), line: Some((white(1.0), 0.25)) }
    }

    /// P11: a see-through Minimal bar's background is the session color at the pane's alpha,
    /// premultiplied like the pane's own margins (`transparency::premultiplied`); the label stays
    /// pre-blended into the solid color.
    #[test]
    fn title_bar_background_carries_its_alpha() {
        let mut b = bar("bash", true);
        b.look.background = crate::palette::rgb(10, 20, 30);
        b.look.background_alpha = 0.6;
        b.look.line = None;
        let mut f = Frame::default();
        pane_title_bar(&mut f, &b, CELL);
        assert_eq!(f.quads[0].color, crate::transparency::premultiplied([10, 20, 30], 0.6));
        let label = f.rows.iter().find(|r| r.spans.iter().all(|s| !s.icon)).unwrap();
        assert_eq!(label.spans[0].color, blend(crate::palette::rgb(10, 20, 30), white(0.8), 1.0));
    }

    fn bar<'a>(text: &'a str, show_label: bool) -> TitleBar<'a> {
        let g = pane_title::geometry(Rect { x: 0.0, y: 0.0, w: 400.0, h: 22.0 }, 1.0, false);
        TitleBar { geometry: g, look: dark_active(), text, show_label, html: false }
    }

    fn texts(f: &Frame) -> Vec<String> {
        f.rows.iter().map(|r| r.spans.iter().map(|s| s.text.as_str()).collect()).collect()
    }

    #[test]
    fn title_bars_draw_as_iterm2() {
        let mut f = Frame::default();
        pane_title_bar(&mut f, &bar("bash", true), CELL);
        assert_eq!(f.quads[0], Quad { rect: Rect { x: 0.0, y: 0.0, w: 400.0, h: 22.0 }, color: rgba(white(0.27), 1.0) });
        assert_eq!(f.quads[1], Quad { rect: Rect { x: 0.0, y: 21.0, w: 400.0, h: 1.0 }, color: rgba(white(1.0), 0.25) });
        assert!(f.overlay.is_empty() && f.popups.is_empty(), "nothing of the title bar goes in the overlay");
        let label: Vec<&TextRow> = f.rows.iter().filter(|r| r.spans.iter().all(|s| !s.icon)).collect();
        assert_eq!(label.len(), 1);
        assert_eq!(label[0].x, 27.0);
        assert_eq!(label[0].spans[0].text, "bash");
        assert_eq!(label[0].spans[0].color, white(0.8));
        let icons: Vec<String> = f.rows.iter().filter(|r| r.spans[0].icon).map(|r| r.spans[0].text.clone()).collect();
        assert_eq!(icons, vec!["\u{E711}".to_string(), "\u{E712}".to_string()]);
        let menu = f.rows.iter().find(|r| r.spans[0].text == "\u{E712}").unwrap();
        assert_eq!(menu.spans[0].color, crate::scene::blend(white(0.27), white(0.8), 0.55), "the menu glyph is pre-blended");
        for r in &f.rows {
            assert!(r.clip.x >= 0.0 && r.clip.x + r.clip.w <= 400.0 && r.clip.y >= 0.0 && r.clip.y + r.clip.h <= 22.0, "rows are clipped to the bar");
        }
        // Vertically centered in the bar above its line.
        assert_eq!(label[0].y, ((21.0 - CELL.1) / 2.0).floor());

        let mut f = Frame::default();
        pane_title_bar(&mut f, &bar("bash", false), CELL);
        assert!(f.rows.iter().all(|r| r.spans[0].icon), "no title row without the label");
        assert_eq!(f.rows.len(), 2);
        // A bar in the title bar: no line in Minimal.
        let mut b = bar("x", true);
        b.look.line = None;
        let mut f = Frame::default();
        pane_title_bar(&mut f, &b, CELL);
        assert_eq!(f.quads.len(), 1);
        // The lock mark.
        let g = pane_title::geometry(Rect { x: 0.0, y: 0.0, w: 400.0, h: 22.0 }, 1.0, true);
        let mut f = Frame::default();
        pane_title_bar(&mut f, &TitleBar { geometry: g, ..bar("x", true) }, CELL);
        assert!(texts(&f).contains(&"\u{E72E}".to_string()));
    }

    #[test]
    fn title_labels_fit_by_display_width() {
        let cells = (346.0f32 / CELL.0) as usize;
        let long = "x".repeat(500);
        let mut f = Frame::default();
        pane_title_bar(&mut f, &bar(&long, true), CELL);
        let label = f.rows.iter().find(|r| !r.spans[0].icon).unwrap().spans[0].text.clone();
        assert_eq!(label.chars().count(), cells, "cut to the label width in cells");
        assert!(label.ends_with('\u{2026}'));
        // Wide CJK: two cells each, never past the width.
        let cjk = "\u{4e2d}".repeat(100);
        let fit = pane_title::fit_label(&cjk, cells);
        assert!(unicode_width::UnicodeWidthStr::width(fit.as_str()) <= cells);
        assert!(fit.ends_with('\u{2026}') && fit.chars().filter(|&c| c == '\u{4e2d}').count() == (cells - 1) / 2);
        // A grapheme cluster (e + combining acute, a flag) is never split.
        let combining = format!("{}e\u{301}", "a".repeat(cells - 2));
        assert_eq!(pane_title::fit_label(&combining, cells), combining, "fits exactly");
        let over = format!("{}e\u{301}zz", "a".repeat(cells - 2));
        assert_eq!(pane_title::fit_label(&over, cells), format!("{}e\u{301}\u{2026}", "a".repeat(cells - 2)), "the accent stays with its letter");
        assert_eq!(pane_title::fit_label(&over, cells - 1), format!("{}\u{2026}", "a".repeat(cells - 2)), "the whole cluster goes, never its accent alone");
        let flags = "\u{1f1fa}\u{1f1f8}".repeat(40);
        let fit = pane_title::fit_label(&flags, 9);
        assert_eq!(fit.chars().filter(|c| ('\u{1f1e6}'..='\u{1f1ff}').contains(c)).count() % 2, 0, "a flag is two indicators or none");
        // Short text is untouched, nothing fits in no room.
        assert_eq!(pane_title::fit_label("bash", cells), "bash");
        assert_eq!(pane_title::fit_label("bash", 0), "");
        assert_eq!(pane_title::fit_label("bash", 1), "\u{2026}");
    }

    /// d89b08f69: with HTML titles on the pane's label wears the tags' styles and colors, as the
    /// tab bar's does, and shows no tag text; with them off the tags are text.
    #[test]
    fn pane_title_bars_render_html_titles() {
        let label = |f: &Frame| f.rows.iter().find(|r| !r.spans[0].icon).map(|r| r.spans.iter().map(|s| (s.text.clone(), s.bold, s.italic, s.color)).collect::<Vec<_>>());
        let mut f = Frame::default();
        pane_title_bar(&mut f, &TitleBar { html: true, ..bar("a<b>b</b><i>c</i><font color=#ff0000>d</font>", true) }, CELL);
        let red = crate::palette::rgb(255, 0, 0);
        let text = white(0.8);
        assert_eq!(
            label(&f).unwrap(),
            vec![("a".to_string(), false, false, text), ("b".to_string(), true, false, text), ("c".to_string(), false, true, text), ("d".to_string(), false, false, red)]
        );
        // Underline is a line under its cells.
        let mut f = Frame::default();
        pane_title_bar(&mut f, &TitleBar { html: true, ..bar("<u>ab</u>", true) }, CELL);
        assert_eq!(f.quads.iter().filter(|q| q.rect.h == 1.0 && q.rect.w == 2.0 * CELL.0).count(), 1);
        // Off: the label is the text as written.
        let mut f = Frame::default();
        pane_title_bar(&mut f, &bar("<b>x</b>", true), CELL);
        assert_eq!(label(&f).unwrap()[0].0, "<b>x</b>");
        // Cut to the room, the style kept to the ellipsis; a hostile title stays inert.
        let cells = (346.0f32 / CELL.0) as usize;
        let long = format!("<b>{}</b>", "x".repeat(500));
        let mut f = Frame::default();
        pane_title_bar(&mut f, &TitleBar { html: true, ..bar(&long, true) }, CELL);
        let spans = label(&f).unwrap();
        assert_eq!(spans.len(), 1);
        assert!(spans[0].1 && spans[0].0.chars().count() == cells && spans[0].0.ends_with('\u{2026}'));
        let mut f = Frame::default();
        pane_title_bar(&mut f, &TitleBar { html: true, ..bar("<b>a\u{202e}b\r\nc</b>", true) }, CELL);
        assert_eq!(label(&f).unwrap()[0].0, "abc");
        // Nothing to show once the room is gone.
        assert!(pane_title::html_label("<b>x</b>", 0).is_empty());
        // A title that fits and holds nothing hidden is the cached runs, not a copy of them.
        let a = pane_title::html_label("<b>fits</b>", 20);
        let b = pane_title::html_label("<b>fits</b>", 20);
        assert!(std::rc::Rc::ptr_eq(&a, &b));
    }

    #[test]
    fn hostile_titles_draw_as_one_inert_line() {
        let hostile = format!("a\u{202e}b\u{202d}c\u{2066}\u{7}\r\nd\u{200b}e{}", "\u{4e2d}".repeat(10_000));
        for text in [hostile.as_str(), "\u{202e}only rtl", "ok\u{202a}"] {
            let mut f = Frame::default();
            pane_title_bar(&mut f, &bar(text, true), CELL);
            for r in &f.rows {
                let t = &r.spans[0].text;
                assert!(t.chars().all(|c| !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200b}'..='\u{200f}')), "{t:?}");
                assert!(unicode_width::UnicodeWidthStr::width(t.as_str()) <= 43 || r.spans[0].icon);
            }
        }
        let mut f = Frame::default();
        pane_title_bar(&mut f, &bar("a\u{202e}b\r\nc", true), CELL);
        assert_eq!(f.rows.iter().find(|r| !r.spans[0].icon).unwrap().spans[0].text, "abc");
    }
}

#[cfg(test)]
mod drawn_overlay_tests {
    use super::*;

    const CELL: (f32, f32) = (8.0, 16.0);
    const AREA: Rect = Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };

    /// The rect a draw returns is the one the hit test reads (13j round 3): one per kind.
    #[test]
    fn toast_hit_rect_is_the_drawn_rect() {
        let mut f = Frame::default();
        assert_eq!(toast(&mut f, "saved", AREA, CELL, true), toast_rect("saved", AREA, CELL));
        assert_eq!(f.quads.last().unwrap().rect, toast_rect("saved", AREA, CELL), "and it is the quad painted");
    }

    #[test]
    fn banner_hit_rect_is_the_drawn_rect() {
        let mut f = Frame::default();
        assert_eq!(banner(&mut f, "oops", AREA, CELL), banner_rect(AREA, CELL));
        assert_eq!(f.quads.last().unwrap().rect, banner_rect(AREA, CELL));
    }

    /// The error bar has a close x on its first line, inside the bar and clear of the text.
    #[test]
    fn the_banner_has_a_close_box_clear_of_its_text() {
        let mut f = Frame::default();
        let r = banner(&mut f, &"word ".repeat(60), AREA, CELL);
        let close = banner_close(r, CELL);
        assert!(close.x + close.w == r.x + r.w && close.y == r.y && close.h == CELL.1 + 8.0 && close.w == 2.0 * CELL.0, "{close:?} in {r:?}");
        assert!(close.contains(r.x + r.w - 1.0, r.y + 1.0) && !close.contains(r.x + 1.0, r.y + 1.0));
        let x = f.rows.last().unwrap();
        assert_eq!(x.spans[0].text, "x");
        assert!(x.x >= close.x && x.x + CELL.0 <= close.x + close.w, "the x sits in its box");
        for lines in banner_lines(&"word ".repeat(60), AREA.w, CELL.0) {
            assert!((lines.chars().count() as f32 + 1.0) * CELL.0 <= close.x - r.x, "text stops before the box: {lines:?}");
        }
    }

    #[test]
    fn a_long_banner_wraps_instead_of_running_off_the_edge() {
        assert_eq!(banner_lines("short", 800.0, 8.0), ["short"]);
        let text = "word ".repeat(60);
        let lines = banner_lines(&text, 400.0, 8.0);
        assert!(lines.len() > 1 && lines.len() <= 6, "{lines:?}");
        assert!(lines.iter().all(|l| l.chars().count() <= 48), "{lines:?}");
        assert!(banner_lines(&"x".repeat(5000), 400.0, 8.0).last().unwrap().ends_with('\u{2026}'));
        let mut f = Frame::default();
        let r = banner(&mut f, &text, AREA, CELL);
        assert!(r.h > banner_rect(AREA, CELL).h && r.y + r.h == AREA.y + AREA.h, "it grows upward from the bottom edge");
    }

    #[test]
    fn completion_hit_rect_is_the_drawn_rect() {
        let rows = vec!["ls".to_string(), "lsof".to_string()];
        let mut f = Frame::default();
        let drawn = completion_list(&mut f, &rows, 0, None, (10.0, 20.0), AREA, CELL, false);
        assert_eq!(drawn, completion_rect(&rows, 0, None, (10.0, 20.0), AREA, CELL).map(|c| c.0));
        assert_eq!(f.popups.first().map(|q| q.rect), drawn, "the box painted");
        assert_eq!(completion_list(&mut f, &[], 0, None, (0.0, 0.0), AREA, CELL, false), None, "nothing drawn, nothing held");
    }

    #[test]
    fn info_bar_hit_rect_is_the_drawn_rect() {
        let bar = crate::infobar::Bar { id: "x".into(), text: "hi".into(), buttons: vec!["_Yes".into()], important: true };
        let l = crate::infobar::layout(&bar, AREA, CELL);
        let mut f = Frame::default();
        assert_eq!(info_bar(&mut f, &bar, &l, CELL), l.bar);
        assert_eq!(f.quads[0].rect, l.bar);
    }

    #[test]
    fn composer_hit_rect_is_the_drawn_rect() {
        let panel = Rect { x: 10.0, y: 400.0, w: 500.0, h: 120.0 };
        let z = Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };
        let d = ComposerDraw { panel, radius: 6.0, alpha: 1.0, bg: rgb(0, 0, 0), under: rgb(0, 0, 0), fg: rgb(255, 255, 255), clip: panel, lines: &[], selection: &[], caret: None, close: z, help: z, ai: None, tip: None, warning: None, tooltip: None, small: 0.8, line_h: 16.0, separator: None, backs: &[] };
        let mut f = Frame::default();
        assert_eq!(composer(&mut f, &d, CELL), Some(panel));
        let faded = ComposerDraw { alpha: 0.0, ..d };
        assert_eq!(composer(&mut f, &faded, CELL), None, "a fully faded composer holds nothing");
    }

    #[test]
    fn composer_popup_hit_rect_is_the_drawn_rect() {
        let rows = vec![("ls".to_string(), None, 'c')];
        let d = ComposerPopupDraw { caret: (20.0, 300.0, 316.0), bounds: AREA, rows: &rows, selected: Some(0), detail: None, placeholder: None, dark: true, scale: 1.0 };
        let mut f = Frame::default();
        let drawn = composer_popup(&mut f, &d, CELL);
        let widest = (2.0 + 3.0) * CELL.0;
        assert_eq!(drawn, composer_popup_frame(d.caret, AREA, 1, Some(0), false, widest, 1.0).0);
    }

    fn bbox(quads: &[Quad]) -> Rect {
        let x0 = quads.iter().map(|q| q.rect.x).fold(f32::MAX, f32::min);
        let y0 = quads.iter().map(|q| q.rect.y).fold(f32::MAX, f32::min);
        let x1 = quads.iter().map(|q| q.rect.x + q.rect.w).fold(f32::MIN, f32::max);
        let y1 = quads.iter().map(|q| q.rect.y + q.rect.h).fold(f32::MIN, f32::max);
        Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }

    #[test]
    fn scrollbar_ticks_draw_outlined_boxes_at_the_minimap_alpha() {
        use crate::scrollbar::{MINIMAP_ALPHA, Series, TICK_HEIGHT, series_colors};
        let track = Rect { x: 100.0, y: 10.0, w: 15.0, h: 203.0 };
        let mut f = Frame::default();
        scrollbar_ticks(&mut f, track, &[(Series::Search, vec![0, 99]), (Series::Error, vec![]), (Series::Manual, vec![50])], 100, 1.0);
        assert!(f.quads.is_empty() && f.rows.is_empty() && f.popups.is_empty(), "ticks hold no text and sit in the overlay");
        assert!(f.scrollbars.iter().all(|q| (q.color[3] - MINIMAP_ALPHA).abs() < 1e-6));
        // Two search ticks and one manual tick: each is four outline edges and one fill.
        assert_eq!(f.scrollbars.len(), 15, "an empty series draws nothing");
        let (outline, fill) = series_colors(Series::Search);
        let first = &f.scrollbars[..5];
        assert_eq!(first.iter().filter(|q| q.color == rgba(outline, MINIMAP_ALPHA)).count(), 4);
        let inner = first.iter().find(|q| q.color == rgba(fill, MINIMAP_ALPHA)).unwrap();
        assert_eq!(inner.rect, Rect { x: 101.0, y: 11.0, w: 13.0, h: TICK_HEIGHT - 2.0 });
        let top = first.iter().map(|q| q.rect.y).fold(f32::MAX, f32::min);
        assert_eq!(top, 10.0, "line 0 sits at the top of the track");
        let none: &[(Series, Vec<usize>)] = &[];
        let mut g = Frame::default();
        scrollbar_ticks(&mut g, track, none, 100, 1.0);
        assert!(g.scrollbars.is_empty());
    }

    #[test]
    fn scrollbar_pieces_scale_with_the_display() {
        use crate::scrollbar::{Series, Style, geometry};
        // 200%: the outline is 2 px and the fill sits 2 px in.
        let track = Rect { x: 100.0, y: 10.0, w: 30.0, h: 406.0 };
        let mut f = Frame::default();
        scrollbar_ticks(&mut f, track, &[(Series::Search, vec![0])], 100, 2.0);
        let top = f.scrollbars.iter().find(|q| q.rect.y == 10.0 && q.rect.h == 2.0).expect("a 2 px top edge");
        assert_eq!(top.rect.w, 30.0);
        let fill = f.scrollbars.last().unwrap();
        assert_eq!(fill.rect, Rect { x: 102.0, y: 12.0, w: 26.0, h: 2.0 });
        // The legacy track's edge line and the knob's top and bottom padding.
        let pane = Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };
        let g = geometry(pane, Style::Legacy, 2.0, 100, 50, 0).unwrap();
        let mut s = Frame::default();
        scrollbar(&mut s, &g, Style::Legacy, false, false);
        assert!(s.scrollbars.iter().any(|q| q.rect.w == 2.0 && q.rect.x == g.track.x && q.rect.h == g.track.h), "a 2 px edge");
        assert!(s.scrollbars.iter().any(|q| q.rect.y >= g.thumb.y + 3.9 && q.rect.y <= g.thumb.y + 4.1), "the knob starts 4 px in");
    }

    #[test]
    fn scrollbar_draws_the_track_and_thumb() {
        use crate::scrollbar::{Style, geometry};
        let pane = Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };
        for dark in [false, true] {
            let g = geometry(pane, Style::Legacy, 1.0, 100, 50, 0).unwrap();
            let mut f = Frame::default();
            scrollbar(&mut f, &g, Style::Legacy, dark, false);
            let track = f.scrollbars[0];
            assert_eq!((track.rect, track.color[3]), (g.track, 1.0), "the legacy track is opaque and fills its strip");
            let thumb = bbox(&f.scrollbars[2..]);
            assert!(thumb.x > g.track.x && thumb.x + thumb.w < g.track.x + g.track.w, "the knob sits inside the track");
            assert_eq!((thumb.y, thumb.h), (g.thumb.y + 2.0, g.thumb.h - 4.0), "the knob follows the thumb");
            assert!(f.scrollbars.iter().all(|q| q.rect.x >= g.track.x - 0.001), "nothing draws left of the strip");
            assert!(f.quads.is_empty() && f.rows.is_empty() && f.popups.is_empty());

            let flat = geometry(pane, Style::Legacy, 1.0, 0, 50, 0).unwrap();
            let mut f = Frame::default();
            scrollbar(&mut f, &flat, Style::Legacy, dark, false);
            assert_eq!(f.scrollbars.len(), 2, "no history: the track and its edge alone");
        }
        let (mut a, mut b) = (Frame::default(), Frame::default());
        let g = geometry(pane, Style::Legacy, 1.0, 100, 50, 0).unwrap();
        scrollbar(&mut a, &g, Style::Legacy, false, false);
        scrollbar(&mut b, &g, Style::Legacy, true, false);
        assert_ne!(a.scrollbars[0].color, b.scrollbars[0].color, "colors follow the theme");
    }

    #[test]
    fn overlay_scrollbar_is_a_thin_thumb_that_widens_on_hover() {
        use crate::scrollbar::{OVERLAY_WIDTH, Style, geometry};
        let pane = Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };
        let g = geometry(pane, Style::Overlay, 1.0, 100, 50, 0).unwrap();
        let (mut calm, mut over) = (Frame::default(), Frame::default());
        scrollbar(&mut calm, &g, Style::Overlay, false, false);
        scrollbar(&mut over, &g, Style::Overlay, false, true);
        let (c, o) = (bbox(&calm.scrollbars), bbox(&over.scrollbars));
        assert_eq!((c.w, o.w), (7.0, OVERLAY_WIDTH));
        assert_eq!((c.x + c.w, o.x + o.w), (800.0, 800.0), "both hug the pane's right edge");
        assert_eq!((c.y, c.h), (g.thumb.y, g.thumb.h));
        assert!(calm.scrollbars.iter().all(|q| q.color[3] < 1.0), "no track, the thumb is translucent");
        let mut dark = Frame::default();
        scrollbar(&mut dark, &g, Style::Overlay, true, false);
        assert_ne!(dark.scrollbars[0].color[..3], calm.scrollbars[0].color[..3]);
        assert!(over.scrollbars[0].color[3] > calm.scrollbars[0].color[3], "hover is stronger");
    }
    /// 13p: the progress gradient is vertical slices of at most 2 pixels in `overlay`, colors
    /// evenly spaced, alpha kept, cut to the clip.
    #[test]
    fn gradient_bar_follows_calayer() {
        let lin = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        let rect = Rect { x: 0.0, y: 4.0, w: 100.0, h: 2.0 };
        let mut f = Frame::default();
        gradient_bar(&mut f, rect, &[[0.0, 0.0, 0.0, 0.5], [1.0, 1.0, 1.0, 0.5]], rect);
        assert!(f.quads.is_empty() && f.popups.is_empty() && f.rows.is_empty());
        assert_eq!(f.overlay.len(), 50);
        let mut x = 0.0;
        for q in &f.overlay {
            assert_eq!((q.rect.x, q.rect.y, q.rect.w, q.rect.h), (x, 4.0, 2.0, 2.0));
            assert_eq!(q.color[3], 0.5);
            x += 2.0;
        }
        assert!(f.overlay[0].color[0] < f.overlay[49].color[0]);
        assert!((f.overlay[0].color[0] - lin(0.01)).abs() < 1e-4, "{:?}", f.overlay[0].color);
        assert!((f.overlay[49].color[0] - lin(0.99)).abs() < 1e-4);
        // Three colors sit at 0, 0.5 and 1: the middle slice is the middle color.
        let mut g = Frame::default();
        gradient_bar(&mut g, rect, &[[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]], rect);
        let mid = g.overlay[24].color;
        assert!(mid[1] > 0.9 && mid[0] < 0.05 && mid[2] < 0.05, "{mid:?}");
        // One color fills flat; a clip cuts the slices; an odd width ends in a short slice.
        let mut h = Frame::default();
        gradient_bar(&mut h, Rect { x: 0.0, y: 0.0, w: 5.0, h: 2.0 }, &[[1.0, 1.0, 1.0, 1.0]], Rect { x: 0.0, y: 0.0, w: 5.0, h: 2.0 });
        assert_eq!(h.overlay.iter().map(|q| q.rect.w).collect::<Vec<_>>(), vec![2.0, 2.0, 1.0]);
        let mut c = Frame::default();
        gradient_bar(&mut c, rect, &[[1.0, 1.0, 1.0, 1.0], [0.0, 0.0, 0.0, 1.0]], Rect { x: 10.0, y: 0.0, w: 20.0, h: 100.0 });
        let spans: Vec<(f32, f32)> = c.overlay.iter().map(|q| (q.rect.x, q.rect.x + q.rect.w)).collect();
        assert_eq!(spans.first().unwrap().0, 10.0);
        assert_eq!(spans.last().unwrap().1, 30.0);
        assert!(c.overlay.iter().all(|q| q.rect.h == 2.0));
        // Nothing to draw for no colors or no width.
        let mut e = Frame::default();
        gradient_bar(&mut e, rect, &[], rect);
        gradient_bar(&mut e, Rect { w: 0.0, ..rect }, &[[1.0; 4]], rect);
        assert!(e.overlay.is_empty());
    }
    /// 13p: each bar state draws as iTerm2 builds it (`PBV:359-535`).
    #[test]
    fn progress_bar_draws_by_state() {
        use crate::progress::{Anim, Progress};
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let rect = Rect { x: 10.0, y: 0.0, w: 100.0, h: 2.0 };
        let look = |p: Progress| {
            let mut a = Anim::default();
            a.update(p, 1.0, t0);
            (p, a, "default".to_string(), true)
        };
        let mut f = Frame::default();
        progress_bar(&mut f, rect, &look(Progress::Stopped), Some(rgb(1, 2, 3)), rect, t0);
        assert!(f.overlay.is_empty(), "a stopped bar draws nothing, not even its background");
        // Determinate: the background, then the gradient from the left to the width.
        let mut f = Frame::default();
        progress_bar(&mut f, rect, &look(Progress::Success(50)), Some(rgb(1, 2, 3)), rect, t0);
        assert_eq!(f.overlay[0], Quad { rect, color: rgba(rgb(1, 2, 3), 1.0) });
        let right = f.overlay[1..].iter().map(|q| q.rect.x + q.rect.w).fold(0.0, f32::max);
        assert_eq!(right, 60.0);
        assert_eq!(f.overlay[1].rect.x, 10.0);
        assert!(f.overlay[1].color[1] > f.overlay[1].color[0], "the dark default is green");
        assert!(f.overlay.iter().all(|q| q.rect.h == 2.0 && q.rect.y == 0.0));
        // Indeterminate: both copies stay inside the bar; the gradient moves with the clock.
        let mut a = Frame::default();
        let mut b = Frame::default();
        let ind = look(Progress::Indeterminate);
        progress_bar(&mut a, rect, &ind, None, rect, t0 + Duration::from_millis(300));
        progress_bar(&mut b, rect, &ind, None, rect, t0 + Duration::from_millis(900));
        assert!(!a.overlay.is_empty() && !b.overlay.is_empty());
        for q in a.overlay.iter().chain(&b.overlay) {
            assert!(q.rect.x >= 10.0 && q.rect.x + q.rect.w <= 110.0, "{:?}", q.rect);
        }
        assert_ne!(a.overlay, b.overlay);
        // Error: base colors at rest, light colors at the top of the pulse.
        let err = look(Progress::Error);
        let (mut rest, mut top) = (Frame::default(), Frame::default());
        progress_bar(&mut rest, rect, &err, None, rect, t0);
        progress_bar(&mut top, rect, &err, None, rect, t0 + Duration::from_millis(800));
        assert_eq!(rest.overlay.len(), top.overlay.len());
        assert!(top.overlay[0].color[1] > rest.overlay[0].color[1], "{:?} {:?}", top.overlay[0].color, rest.overlay[0].color);
        // A clip narrower than the bar cuts it.
        let mut c = Frame::default();
        progress_bar(&mut c, rect, &look(Progress::Success(100)), None, Rect { x: 30.0, y: 0.0, w: 20.0, h: 2.0 }, t0);
        assert!(c.overlay.iter().all(|q| q.rect.x >= 30.0 && q.rect.x + q.rect.w <= 50.0));
        // PausedIndeterminate: a still yellow/amber band fading to 0 at both ends, identical over time.
        let p_ind = look(Progress::PausedIndeterminate);
        let (mut p1, mut p2) = (Frame::default(), Frame::default());
        progress_bar(&mut p1, rect, &p_ind, None, rect, t0);
        progress_bar(&mut p2, rect, &p_ind, None, rect, t0 + Duration::from_secs(5));
        assert!(!p1.overlay.is_empty());
        assert_eq!(p1.overlay, p2.overlay, "paused indeterminate bar stands still");
        assert!(p1.overlay[0].color[3] < p1.overlay[p1.overlay.len() / 2].color[3]);
        assert!(p1.overlay[p1.overlay.len() / 2].color[0] > p1.overlay[p1.overlay.len() / 2].color[2]);
    }

    #[test]
    fn paused_indeterminate_draws_pause_glyph_in_tab() {
        use crate::tab_layout::{self, TabInput};
        use crate::tab_theme::{Inputs, MinimalKnobs, TabStyle, palette};
        let pal = palette(
            TabStyle::Light,
            &Inputs { system_dark: false, system_high_contrast: false, focused: true, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 2 },
        );
        let plain_looks = vec![TabLook { title: "one".into(), number: 1, ..TabLook::default() }, TabLook { title: "two".into(), number: 2, ..TabLook::default() }];
        let paused_looks = vec![TabLook { title: "one".into(), number: 1, ..TabLook::default() }, TabLook { title: "two".into(), number: 2, paused_indicator: true, ..TabLook::default() }];
        let inputs: Vec<TabInput> = paused_looks
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: l.processing || l.paused_indicator, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::build(&inputs, 0, 400.0, 0.0, None, &s, &six);
        let area = Rect { x: 0.0, y: 10.0, w: 400.0, h: 24.0 };
        let (mut plain, mut paused) = (Frame::default(), Frame::default());
        tab_bar(&mut plain, &plain_looks, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &pal);
        tab_bar(&mut paused, &paused_looks, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &pal);
        let ind = bar.cells[1].1.indicator.unwrap();
        let ind_px = Rect { x: area.x + ind.x, y: area.y + ind.y, w: ind.w, h: ind.h };
        let inside = |q: &&Quad| q.rect.x >= ind_px.x && q.rect.x + q.rect.w <= ind_px.x + ind_px.w && q.rect.y >= ind_px.y && q.rect.y + q.rect.h <= ind_px.y + ind_px.h;
        assert_eq!(paused.quads.len() - plain.quads.len(), 14, "12 faint track dots + 2 solid pause bars");
        let extra: Vec<&Quad> = paused.quads.iter().filter(inside).collect();
        assert_eq!(plain.quads.iter().filter(inside).count(), 0);
        assert_eq!(extra.len(), 14, "12 faint track dots + 2 solid pause bars");
        assert_eq!(extra.iter().filter(|q| q.color[3] == 1.0).count(), 2, "two solid pause bars");
    }

    /// 13p: a tab's cell draws its bar 2 points high at its top (`PSMTabBarProgressBarHeight`),
    /// inside the cell; a tab with no progress draws none.
    #[test]
    fn tab_cell_draws_its_progress_bar() {
        use crate::progress::{Anim, Progress};
        use crate::tab_layout::{self, TabInput};
        use crate::tab_theme::{Inputs, MinimalKnobs, TabStyle, palette};
        let pal = palette(
            TabStyle::Light,
            &Inputs { system_dark: false, system_high_contrast: false, focused: true, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 2 },
        );
        let mut anim = Anim::default();
        anim.update(Progress::Success(50), 1.0, std::time::Instant::now());
        let mut looks = vec![TabLook { title: "one".into(), number: 1, ..TabLook::default() }, TabLook { title: "two".into(), number: 2, ..TabLook::default() }];
        let inputs: Vec<TabInput> = looks
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::build(&inputs, 0, 400.0, 0.0, None, &s, &six);
        let area = Rect { x: 0.0, y: 10.0, w: 400.0, h: 24.0 };
        let mut plain = Frame::default();
        tab_bar(&mut plain, &looks, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &pal);
        assert!(plain.overlay.is_empty());
        looks[1].progress = Some((Progress::Success(50), anim, "default".into(), false));
        let mut f = Frame::default();
        tab_bar(&mut f, &looks, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &pal);
        let cell = Rect { x: area.x + bar.cells[1].2.x, y: area.y + bar.cells[1].2.y, w: bar.cells[1].2.w, h: bar.cells[1].2.h };
        assert!(!f.overlay.is_empty());
        for q in &f.overlay {
            assert_eq!((q.rect.y, q.rect.h), (cell.y, TAB_PROGRESS_PT), "{:?}", q.rect);
            assert!(q.rect.x >= cell.x && q.rect.x + q.rect.w <= cell.x + cell.w, "{:?} in {cell:?}", q.rect);
        }
        let right = f.overlay.iter().map(|q| q.rect.x + q.rect.w).fold(0.0, f32::max);
        assert!((right - (cell.x + cell.w / 2.0)).abs() < 0.01, "half the cell: {right} of {cell:?}");
    }

    #[test]
    fn multi_selected_tabs_draw_accent_tint_only_on_non_active_tabs() {
        use crate::tab_layout::{self, TabInput};
        use crate::tab_theme::{Inputs, MinimalKnobs, TabStyle, palette};
        let pal = palette(
            TabStyle::Light,
            &Inputs { system_dark: false, system_high_contrast: false, focused: true, light_darkness: 0.07, dark_darkness: 0.5, high_visibility: true, session_bg: rgb(0, 0, 0), dimming: 0.0, minimal: MinimalKnobs::default(), colored_outline: 0.5, colored_text_prominence: 0.5, tabs: 3 },
        );
        let base: Vec<TabLook> = (1..=3).map(|n| TabLook { title: format!("t{n}"), number: n, ..TabLook::default() }).collect();
        let inputs: Vec<TabInput> = base
            .iter()
            .map(|l| TabInput { title: l.title.clone(), subtitle: String::new(), icon: false, processing: false, number: l.number, pinned: false, group: None, hidden: false, graphic: false, letter: String::new() })
            .collect();
        let s = tab_layout::Settings::from_globals(&crate::globals::Globals::empty(std::path::Path::new("unused.toml")));
        let six = |t: &str, _pt: f32, _bold: bool| t.chars().count() as f32 * 6.0;
        let bar = tab_layout::build(&inputs, 0, 400.0, 0.0, None, &s, &six);
        let area = Rect { x: 0.0, y: 0.0, w: 400.0, h: 24.0 };
        let (ar, ag, ab) = crate::platform::window_style::accent_color().unwrap_or((0x00, 0x67, 0xC0));
        let tint = rgba(rgb(ar, ag, ab), 0.25);

        // Fewer than 2 selected tabs -> no tint quads.
        let mut one = base.clone();
        one[1].multi_selected = true;
        let mut f_one = Frame::default();
        tab_bar(&mut f_one, &one, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &pal);
        assert_eq!(f_one.quads.iter().filter(|q| q.color == tint).count(), 0);

        // Tabs 0 (active) and 1, 2 (non-active) selected -> tint quads for all three selected tabs.
        let mut multi = base.clone();
        for l in &mut multi {
            l.multi_selected = true;
        }
        let mut f_multi = Frame::default();
        tab_bar(&mut f_multi, &multi, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &pal);
        let tinted_rects: Vec<Rect> = f_multi.quads.iter().filter(|q| q.color == tint).map(|q| q.rect).collect();
        assert_eq!(tinted_rects.len(), 3);
        assert_eq!(tinted_rects[0], bar.cells[0].2);
        assert_eq!(tinted_rects[1], bar.cells[1].2);
        assert_eq!(tinted_rects[2], bar.cells[2].2);

        // Active tab left out of the selection (tabs 1 and 2 selected) -> tint only tabs 1 and 2.
        let mut without_active = base;
        without_active[1].multi_selected = true;
        without_active[2].multi_selected = true;
        let mut f_without = Frame::default();
        tab_bar(&mut f_without, &without_active, 0, &bar, area, 1.0, 0.1, 20.0, true, false, &pal);
        let tinted_without: Vec<Rect> = f_without.quads.iter().filter(|q| q.color == tint).map(|q| q.rect).collect();
        assert_eq!(tinted_without, vec![bar.cells[1].2, bar.cells[2].2]);
    }

    #[test]
    fn filler_follows_iterm2() {
        // Black on a dark background: 10% toward white (half rounds up).
        assert_eq!(filler_color(rgb(0, 0, 0), true, false), rgb(26, 26, 26));
        assert_eq!(filler_color(rgb(255, 255, 255), false, false), rgb(230, 230, 230));
        // The key makes it black whatever the background.
        assert_eq!(filler_color(rgb(255, 255, 255), false, true), rgb(0, 0, 0));
        assert_eq!(filler_color(rgb(30, 30, 30), true, true), rgb(0, 0, 0));
        // A mid dark color: 0.9 * 100 + 0.1 * 255 = 115.5 rounds up.
        assert_eq!(filler_color(rgb(100, 100, 100), true, false), rgb(116, 116, 116));
        // Dark is brightness (the largest component) under one half.
        assert!(filler_dark(rgb(127, 0, 0)) && !filler_dark(rgb(128, 0, 0)) && filler_dark(rgb(0, 0, 0)));
    }

    /// `iTermIndicatorsHelper.m:141-203`, `:414-429`: a 26 point rounded square at the pane's
    /// center, black with a light edge on a dark background, white on a light one, the bell
    /// glyph on it; a flash is one quad of the given color at the given alpha.
    #[test]
    fn bell_indicator_follows_iterm2() {
        let pane = Rect { x: 0.0, y: 0.0, w: 200.0, h: 100.0 };
        let bounds = |f: &Frame| {
            let (x0, y0) = f.popups.iter().fold((f32::MAX, f32::MAX), |a, q| (a.0.min(q.rect.x), a.1.min(q.rect.y)));
            let (x1, y1) = f.popups.iter().fold((f32::MIN, f32::MIN), |a, q| (a.0.max(q.rect.x + q.rect.w), a.1.max(q.rect.y + q.rect.h)));
            (x0, y0, x1 - x0, y1 - y0)
        };
        let mut f = Frame::default();
        bell_indicator(&mut f, pane, true, 1.0, 1.0, (9.0, 18.0));
        assert_eq!(bounds(&f), (87.0, 37.0, 26.0, 26.0));
        assert!(f.popups.iter().any(|q| q.color == rgba(rgb(0, 0, 0), 1.0)), "black fill");
        assert!(f.popups.iter().any(|q| q.color == rgba(BELL_EDGE_ON_DARK, 1.0)), "light gray edge");
        assert_eq!(f.rows.len(), 1);
        let row = &f.rows[0];
        assert!(row.spans[0].icon && row.spans[0].text == "\u{EA8F}");
        assert!(row.x >= 87.0 && row.x < 113.0 && row.y >= 37.0 && row.y < 63.0, "the glyph sits on the box");
        // Centered, about 22 points tall (`iTermIndicatorsHelper.m:211`): the glyph cell's center is the box's center.
        // The icon font's glyph is its em wide, the line height over 1.2 (see the key glyph), not one cell.
        let center = |row: &TextRow, cell: (f32, f32), at: (f32, f32)| ((row.x + cell.1 * row.scale / 1.2 / 2.0 - at.0).abs(), (row.y + cell.1 * row.scale / 2.0 - at.1).abs());
        let (dx, dy) = center(row, (9.0, 18.0), (100.0, 50.0));
        assert!(dx <= 1.0 && dy <= 1.0, "glyph centered in the box at 1x: off by ({dx}, {dy})");
        assert!((18.0 * row.scale - 22.0).abs() < 0.5, "the glyph is 22 points tall, not the terminal font's size");
        let mut f = Frame::default();
        bell_indicator(&mut f, pane, false, 0.5, 1.0, (9.0, 18.0));
        assert!(f.popups.iter().any(|q| q.color == rgba(rgb(0xff, 0xff, 0xff), 0.5)), "white fill at the fade's alpha");
        let mut f = Frame::default();
        bell_indicator(&mut f, pane, true, 1.0, 2.0, (18.0, 36.0));
        assert_eq!(bounds(&f), (74.0, 24.0, 52.0, 52.0), "26 points scale with the display");
        let (dx, dy) = center(&f.rows[0], (18.0, 36.0), (100.0, 50.0));
        assert!(dx <= 1.0 && dy <= 1.0, "glyph centered at 2x: off by ({dx}, {dy})");
        assert!((36.0 * f.rows[0].scale - 44.0).abs() < 0.5, "22 points at 2x");
        let mut f = Frame::default();
        pane_flash(&mut f, pane, rgb(10, 20, 30), 0.25);
        assert_eq!(f.overlay.len(), 1);
        assert_eq!(f.overlay[0].color, rgba(rgb(10, 20, 30), 0.25));
        assert_eq!(f.overlay[0].rect, pane);
    }
}

#[cfg(test)]
mod painted_cursor_tests {
    use super::*;

    /// Draws `screen` as a focused pane, with an effect on when `fx`.
    fn frame_of(s: &crate::screen::Screen, fx: bool) -> Frame {
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 800.0, h: 300.0 };
        let draw = DrawPrefs { fx_cursor: fx.then(|| crate::palette::rgb(255, 0, 0)), ..Default::default() };
        let mut frame = Frame::default();
        pane_with(&mut frame, s, rect, (10.0, 20.0), true, &crate::cursor_look::CursorLook::shown(true), &draw, None, crate::render::DEFAULT_FACE, None);
        frame
    }

    /// What the effects get for `screen` with an effect on.
    fn fx_of(s: &crate::screen::Screen) -> FxPane {
        frame_of(s, true).fx.expect("an fx pane")
    }

    /// Whether a quad in the effect's red covers the cell at `x`, `y`.
    fn red_at(f: &Frame, x: f32, y: f32) -> bool {
        f.quads.iter().chain(&f.overlay).any(|q| q.color[0] > 0.99 && q.color[1] < 0.01 && q.rect.x <= x && q.rect.y <= y && q.rect.x + q.rect.w > x && q.rect.y + q.rect.h > y)
    }

    #[test]
    fn the_painted_cell_is_drawn_in_the_effect_color_only_while_an_effect_runs() {
        let s = claude_box(true);
        assert!(red_at(&frame_of(&s, true), 75.0, 230.0), "the shaders find the cursor by its color");
        assert!(!red_at(&frame_of(&s, false), 75.0, 230.0), "no effect: Claude Code's own cell as it drew it");
        assert!(frame_of(&s, false).fx.unwrap().cursor.is_none());
    }

    /// Claude Code's input box as it draws it when it hides the real cursor: the cursor is a
    /// reverse-video cell after the prompt text.
    fn claude_box(hide: bool) -> crate::screen::Screen {
        let line = "\u{2500}".repeat(80);
        let mut s = crate::screen::Screen::new(80, 15);
        let o = format!("\x1b[2J\x1b[11;1H{line}\x1b[12;1H\u{276f} hello\x1b[7m \x1b[0m\x1b[13;1H{line}\x1b[14;3Hstatus{}", if hide { "\x1b[?25l" } else { "" });
        s.feed(o.as_bytes());
        s
    }

    #[test]
    fn a_hidden_cursor_follows_claude_codes_painted_cell() {
        let fx = fx_of(&claude_box(true));
        let c = fx.cursor.expect("the painted cell is the effects' cursor");
        // Row 12, column 8 (1-based): "❯ hello" takes 7 cells.
        assert_eq!((c.rect[0], c.rect[1]), (70.0, 220.0));
        assert!(c.visible);
        assert_eq!(fx.input_box.map(|b| [b.top, b.bottom]), Some([210.0, 250.0]), "the box is found from the painted cell's row");
    }

    #[test]
    fn a_shown_cursor_still_wins() {
        let s = claude_box(false);
        let fx = fx_of(&s);
        let (row, col, _) = cursor_cell(&s).unwrap();
        let c = fx.cursor.unwrap();
        assert_eq!((c.rect[0], c.rect[1]), (col as f32 * 10.0, row as f32 * 20.0));
    }

    #[test]
    fn a_hidden_cursor_outside_a_box_gives_no_cursor() {
        // A full-screen program's reverse-video status line, with no input box around it.
        let mut s = crate::screen::Screen::new(80, 15);
        s.feed(b"\x1b[2J\x1b[15;1H\x1b[7m x \x1b[0m\x1b[3;3H\x1b[7m \x1b[0m\x1b[?25l");
        assert!(fx_of(&s).cursor.is_none());
    }

    #[test]
    fn two_reverse_cells_in_the_box_give_no_cursor() {
        // A selection or a highlighted word: not one painted cursor cell.
        let line = "\u{2500}".repeat(80);
        let mut s = crate::screen::Screen::new(80, 15);
        s.feed(format!("\x1b[2J\x1b[11;1H{line}\x1b[12;1H\u{276f} \x1b[7mhe\x1b[0mllo\x1b[13;1H{line}\x1b[?25l").as_bytes());
        assert!(fx_of(&s).cursor.is_none());
    }

    /// The recorded Codex screen with its real cursor hidden and `n` painted reverse cells
    /// on the input row, from column 8.
    fn codex_painted(n: usize) -> crate::screen::Screen {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents/");
        let text = std::fs::read_to_string(format!("{dir}codex.ansi")).unwrap();
        let rows: Vec<String> = text.trim_end_matches('\n').split('\n').map(|r| format!("\x1b[0m{r}")).collect();
        let mut s = crate::screen::Screen::new(100, 30);
        s.feed(format!("\x1b[2J\x1b[H{}\x1b[27;8H\x1b[48;2;44;44;44;7m{}\x1b[0m\x1b[?25l", rows.join("\r\n"), " ".repeat(n)).as_bytes());
        s
    }

    #[test]
    fn a_hidden_cursor_follows_a_painted_cell_in_a_band() {
        let fx = fx_of(&codex_painted(1));
        let c = fx.cursor.expect("the painted cell is the effects' cursor");
        // Row 27, column 8 (1-based) on a 10 by 20 pixel grid.
        assert_eq!((c.rect[0], c.rect[1]), (70.0, 520.0));
        assert_eq!(fx.input_box.map(|b| b.kind), Some(BoxKind::Band));
    }

    #[test]
    fn two_painted_cells_in_a_band_give_no_cursor() {
        assert!(fx_of(&codex_painted(2)).cursor.is_none());
    }

    #[test]
    fn a_full_width_reverse_row_gives_no_cursor() {
        // tig or htop in mono: a reverse selection bar across the screen, the cursor hidden.
        let mut s = crate::screen::Screen::new(80, 15);
        s.feed(format!("\x1b[2J\x1b[6;1H\x1b[7m{:<80}\x1b[0m\x1b[?25l", "commit 1234").as_bytes());
        assert!(fx_of(&s).cursor.is_none());
    }

    #[test]
    fn a_band_cell_with_another_reverse_cell_on_screen_gives_no_cursor() {
        // The rule is exactly one painted cell outside a line box: a reverse status row
        // elsewhere means no painted cursor.
        let mut s = codex_painted(1);
        s.feed(b"\x1b[2;1H\x1b[7mstatus\x1b[0m");
        assert!(fx_of(&s).cursor.is_none());
    }
}

#[cfg(test)]
pub(crate) mod agent_box_tests {
    use super::*;
    use crate::test_tmp::TempDir;

    /// One recorded agent screen with the cursor where `cursors.txt` says; `swap` edits the capture first.
    fn load(name: &str, swap: Option<(&str, &str)>) -> FxPane {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents/");
        let mut text = std::fs::read_to_string(format!("{dir}{name}.ansi")).unwrap();
        if let Some((a, b)) = swap {
            text = text.replace(a, b);
        }
        let cursors = std::fs::read_to_string(format!("{dir}cursors.txt")).unwrap();
        let line = cursors.lines().find(|l| l.split(' ').next() == Some(name)).unwrap();
        let num = |key: &str| -> usize { line.split(' ').find_map(|w| w.strip_prefix(key)).unwrap().parse().unwrap() };
        let rows: Vec<String> = text.trim_end_matches('\n').split('\n').map(|r| format!("\x1b[0m{r}")).collect();
        let mut s = crate::screen::Screen::new(100, 30);
        s.feed(format!("\x1b[2J\x1b[H{}\x1b[{};{}H", rows.join("\r\n"), num("y=") + 1, num("x=") + 1).as_bytes());
        fx_of(&s)
    }

    /// What the effects get for `screen`: 10 by 20 pixel cells, an effect cursor on.
    fn fx_of(s: &crate::screen::Screen) -> FxPane {
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 1000.0, h: 600.0 };
        let draw = DrawPrefs { fx_cursor: Some(crate::palette::rgb(255, 0, 0)), ..Default::default() };
        let mut frame = Frame::default();
        pane_with(&mut frame, s, rect, (10.0, 20.0), true, &crate::cursor_look::CursorLook::shown(true), &draw, None, crate::render::DEFAULT_FACE, None);
        frame.fx.expect("an fx pane")
    }

    /// 35 recorded tmux layouts of agents (raw client bytes plus the pane table): what the
    /// scene reads from each is pinned in `expected.txt`. `TERMURION_BLESS=1` rewrites it.
    #[test]
    fn tmux_agent_layouts_match_the_recorded_baseline() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tmux-agents/");
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".raw").map(String::from)).collect();
        names.sort();
        assert_eq!(names.len(), 35);
        let mut out = String::new();
        for name in &names {
            let panes = std::fs::read_to_string(format!("{dir}{name}.panes")).unwrap();
            let (mut cols, mut rows) = (0, 0);
            for l in panes.lines() {
                let n: Vec<usize> = l.split(' ').map(|w| w.parse().unwrap()).collect();
                cols = cols.max(n[1] + n[3]);
                rows = rows.max(n[2] + n[4]);
            }
            let mut s = crate::screen::Screen::new(cols, rows + 1);
            s.feed(&std::fs::read(format!("{dir}{name}.raw")).unwrap());
            let r = |v: f32| v.round() as i64;
            let boxed = fx_of(&s).input_box.map(|b| (b.kind, r(b.top), r(b.bottom), r(b.left), r(b.right)));
            out.push_str(&format!("{name} watch={:?} cursor={:?} box={:?}\n", output_watch(&s, &FxRules::default()), effects_cursor(&s, &FxRules::default()), boxed));
        }
        let file = format!("{dir}expected.txt");
        if std::env::var("TERMURION_BLESS").is_ok() {
            std::fs::write(&file, &out).unwrap();
        }
        assert_eq!(out, std::fs::read_to_string(&file).unwrap());
    }

    /// The screens the baseline pins, as the frames `pane_with` draws for them (also the pixel
    /// harness's cases). `big` ones keep a hash only.
    pub(crate) fn baseline_cases() -> Vec<(String, Frame, bool)> {
        baseline_cases_via(None)
    }

    /// `baseline_cases`, drawn through a row cache (with row reuse on) when one is given. The
    /// output reaches each screen through a parse thread, as Parse While Drawing parses a pane
    /// (`parse_thread::test_feed`), unless the test turned that off.
    pub(crate) fn baseline_cases_via(cache: Option<&mut crate::scene_rows::RowCache>) -> Vec<(String, Frame, bool)> {
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        let rect = crate::layout::Rect { x: 4.0, y: 6.0, w: 800.0, h: 480.0 };
        let cell = (10.0, 20.0);
        let face = crate::render::DEFAULT_FACE;
        let hl = || Highlights { matches: &[], color: crate::palette::rgb(255, 255, 0), hover: None, link: crate::palette::rgb(0, 0, 255), labels: &[], notes: &[], dim: crate::dim::Dim::NONE, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [crate::palette::rgb(1, 2, 3), crate::palette::rgb(4, 5, 6)] };
        let cache = std::cell::RefCell::new(cache);
        let draw_of = |s: &crate::screen::Screen, focused: bool, look: &CursorLook, draw: &DrawPrefs, h: Option<&Highlights>| {
            let mut f = Frame::default();
            let mut cache = cache.borrow_mut();
            let draw = DrawPrefs { reuse_rows: cache.is_some(), ..draw.clone() };
            pane_with(&mut f, s, rect, cell, focused, look, &draw, h, face, cache.as_deref_mut());
            f
        };
        let plain = |s: &crate::screen::Screen| draw_of(s, true, &CursorLook::shown(true), &DrawPrefs::default(), None);
        let p = |row: i32, col: usize| Point::new(Line(row), Column(col));
        let mut cases: Vec<(String, Frame, bool)> = Vec::new();

        let mut s = crate::screen::Screen::new(80, 24);
        for n in 0..200 {
            crate::app::parse_thread::test_feed(&mut s, format!("line {n} of the scroll\r\n").as_bytes());
            if n == 100 {
                cases.push(("scroll-chunk-100".into(), plain(&s), true));
            }
        }
        cases.push(("scroll-last".into(), plain(&s), true));
        s.term_mut().scroll_display(alacritty_terminal::grid::Scroll::Delta(7));
        cases.push(("scroll-back-7".into(), plain(&s), true));

        let mut s = crate::screen::Screen::new(30, 6);
        crate::app::parse_thread::test_feed(&mut s, b"first line here\r\nsecond \x1b[1;31mred bold\x1b[0m line\r\nthird\x1b[4m under\x1b[0m\r\nlink \x1b]8;;http://x\x07here\x1b]8;;\x07 ok");
        s.term_mut().selection = Some(Selection::new(SelectionType::Simple, p(0, 3), Side::Left));
        s.term_mut().selection.as_mut().unwrap().update(p(2, 4), Side::Right);
        cases.push(("selection".into(), plain(&s), false));
        s.term_mut().selection = None;
        let matches = [crate::find::Match { start: crate::find::Pos { row: 0, col: 6 }, end: crate::find::Pos { row: 0, col: 9 } }, crate::find::Match { start: crate::find::Pos { row: 1, col: 0 }, end: crate::find::Pos { row: 1, col: 5 } }];
        let hover = crate::find::Match { start: crate::find::Pos { row: 3, col: 5 }, end: crate::find::Pos { row: 3, col: 8 } };
        let h = Highlights { matches: &matches, hover: Some(hover), ..hl() };
        cases.push(("matches-and-hover".into(), draw_of(&s, true, &CursorLook::shown(true), &DrawPrefs::default(), Some(&h)), false));
        let labels = [(crate::find::Pos { row: 2, col: 2 }, "ab".to_string())];
        let notes = [(crate::find::Match { start: crate::find::Pos { row: 0, col: 0 }, end: crate::find::Pos { row: 0, col: 4 } }, Some("a note".to_string())), (crate::find::Match { start: crate::find::Pos { row: 1, col: 7 }, end: crate::find::Pos { row: 2, col: 2 } }, None)];
        let h = Highlights { labels: &labels, notes: &notes, ..hl() };
        cases.push(("label-and-note".into(), draw_of(&s, true, &CursorLook::shown(true), &DrawPrefs::default(), Some(&h)), false));
        let h = Highlights { dim: crate::dim::Dim { amount: 0.5, only_text: true }, ..hl() };
        cases.push(("unfocused-dim-only-text".into(), draw_of(&s, false, &CursorLook::shown(true), &DrawPrefs::default(), Some(&h)), false));
        cases.push(("unfocused-legacy-dim".into(), draw_of(&s, false, &CursorLook::shown(true), &DrawPrefs::default(), None), false));
        let extra = [crate::seltext::Sub { start: crate::find::Pos { row: 1, col: 2 }, end: crate::find::Pos { row: 1, col: 6 }, mode: crate::seltext::Mode::Character, window: None, connected: false }];
        let h = Highlights { selections: &extra, ..hl() };
        cases.push(("extra-selection".into(), draw_of(&s, true, &CursorLook::shown(true), &DrawPrefs::default(), Some(&h)), false));

        let mut s = crate::screen::Screen::new(30, 6);
        crate::app::parse_thread::test_feed(&mut s, b"\x1b[41m  red \x1b[44m blue\x1b[0m\r\n\x1b[42mgreen\x1b[0m cursor\x1b[2;8H");
        let mut look = CursorLook::shown(true);
        look.smart = Some((0.5, 0.5));
        cases.push(("block-cursor-smart".into(), draw_of(&s, true, &look, &DrawPrefs::default(), None), false));
        cases.push(("block-cursor-plain".into(), plain(&s), false));

        let mut s = crate::screen::Screen::new(30, 6);
        crate::app::parse_thread::test_feed(&mut s, b"text above\r\n");
        let img = crate::images::Image { width_px: 20, height_px: 20, cols: 3, rows: 2, frames: vec![crate::images::Frame { rgba: std::sync::Arc::new(vec![9; 20 * 20 * 4]), delay_ms: 0 }], broken: false, keep_aspect: false, uid: 0, filename: None, paused: None };
        s.place_image(img, true);
        crate::app::parse_thread::test_feed(&mut s, b"text below the picture\r\nmore");
        cases.push(("image-with-text-below".into(), plain(&s), true));

        let mut s = crate::screen::Screen::new(30, 4);
        crate::app::parse_thread::test_feed(&mut s, b"\x1b[31mdefault red\x1b[0m\r\n\x1b]4;1;rgb:00/ff/00\x07\x1b[31mnow green\x1b[0m\r\n\x1b[48;5;1mbg one\x1b[0m");
        cases.push(("osc4-palette".into(), plain(&s), false));

        let mut s = crate::screen::Screen::new(30, 5);
        crate::app::parse_thread::test_feed(&mut s, "ascii \u{4e2d}\u{6587}\u{5b57} wide\r\n\u{ff21}\u{ff22}x\u{1f600}y\r\nab \u{5d0}\u{5d1}\u{5d2} cd\r\n\u{627}\u{644}\u{639}\u{631}\u{628}\u{64a}\u{629} end".as_bytes());
        cases.push(("cjk-rtl".into(), plain(&s), false));

        // A pane whose top is half a pixel down (a margin at 125% scale): underlines and strikes
        // still snap to whole device pixels.
        let mut s = crate::screen::Screen::new(30, 6);
        crate::app::parse_thread::test_feed(&mut s, b"\x1b[4munder\x1b[0m line\r\n\x1b[9mstruck\x1b[0m line\r\n\x1b[4;9mboth\x1b[0m\r\n\x1b[4:3mcurly\x1b[0m");
        let mut f = Frame::default();
        pane_with(&mut f, &s, crate::layout::Rect { y: 6.5, ..rect }, cell, true, &CursorLook::shown(true), &DrawPrefs::default(), None, face, None);
        cases.push(("fractional-top".into(), f, false));

        let mut s = crate::screen::Screen::new(30, 6);
        crate::app::parse_thread::test_feed(&mut s, "\u{250c}\u{2500}\u{2500}\u{252c}\u{2500}\u{2510}\r\n\u{2502}ab\u{2502}cd\u{2502}\r\n\u{2514}\u{2500}\u{2500}\u{2534}\u{2500}\u{2518}\r\n\u{e0b0}\u{e0b2}\u{e0b4} \u{2588}\u{2591}\u{2592}".as_bytes());
        cases.push(("box-and-powerline".into(), plain(&s), false));
        let pl = DrawPrefs { powerline: true, ..DrawPrefs::default() };
        cases.push(("box-and-powerline-on".into(), draw_of(&s, true, &CursorLook::shown(true), &pl, None), false));

        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tmux-agents/");
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".raw").map(String::from)).collect();
        names.sort();
        for name in &names {
            let panes = std::fs::read_to_string(format!("{dir}{name}.panes")).unwrap();
            let (mut cols, mut rows) = (0, 0);
            for l in panes.lines() {
                let n: Vec<usize> = l.split(' ').map(|w| w.parse().unwrap()).collect();
                cols = cols.max(n[1] + n[3]);
                rows = rows.max(n[2] + n[4]);
            }
            let mut s = crate::screen::Screen::new(cols, rows + 1);
            crate::app::parse_thread::test_feed(&mut s, &std::fs::read(format!("{dir}{name}.raw")).unwrap());
            cases.push((format!("tmux-{name}"), plain(&s), true));
        }
        cases
    }

    /// What `baseline_cases` draw: the whole `Frame` for each small case, a stable hash of it for
    /// the big ones. `TERMURION_BLESS=1` rewrites the fixtures.
    #[test]
    fn pane_frames_match_the_recorded_baseline() {
        check_the_baseline();
    }

    /// The same frames with Parse While Drawing off: the output is fed on this thread.
    #[test]
    fn pane_frames_match_the_recorded_baseline_without_the_parse_thread() {
        crate::app::parse_thread::feeds_on_thread(false);
        check_the_baseline();
    }

    fn check_the_baseline() {
        // Text of each frame; the picture's id comes from a counter every test shares: zero it.
        let cases: Vec<(String, String, bool)> = baseline_cases()
            .into_iter()
            .map(|(name, f, big)| {
                let shot = format!("{f:#?}");
                if name != "image-with-text-below" {
                    return (name, shot, big);
                }
                let mut lines: Vec<String> = shot.lines().map(String::from).collect();
                for i in 1..lines.len() {
                    if lines[i - 1].trim() == "key: (" {
                        lines[i] = "0,".to_string();
                    }
                }
                (name, lines.join("\n"), big)
            })
            .collect();
        // A hash that never changes between Rust versions (FNV-1a).
        let fnv = |t: &str| t.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
        let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/pane-frames/");
        let bless = std::env::var("TERMURION_BLESS").is_ok();
        let mut hashes = String::new();
        // Float math (the smart color, blends) ends a digit apart on macOS: compare three decimals.
        for (name, text, big) in cases.iter().map(|(n, t, b)| (n, round_decimals(t), *b)) {
            if big {
                hashes.push_str(&format!("{name} len={} fnv={:016x}\n", text.len(), fnv(&text)));
            } else {
                let file = format!("{fixtures}{name}.txt");
                if bless {
                    std::fs::create_dir_all(fixtures).unwrap();
                    std::fs::write(&file, &text).unwrap();
                }
                assert!(text == std::fs::read_to_string(&file).unwrap(), "{name}: the frame differs from {file}");
            }
        }
        let file = format!("{fixtures}hashes.txt");
        if bless {
            std::fs::write(&file, &hashes).unwrap();
        }
        assert_eq!(hashes, std::fs::read_to_string(&file).unwrap());
    }

    /// `text` with every decimal number cut to three places.
    fn round_decimals(text: &str) -> String {
        let b = text.as_bytes();
        let mut out = String::new();
        let mut i = 0;
        while i < b.len() {
            if b[i].is_ascii_digit() && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'.')) {
                let mut j = i;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                if j + 1 < b.len() && b[j] == b'.' && b[j + 1].is_ascii_digit() {
                    let mut k = j + 1;
                    while k < b.len() && b[k].is_ascii_digit() {
                        k += 1;
                    }
                    out.push_str(&format!("{:.3}", text[i..k].parse::<f64>().unwrap()));
                    i = k;
                    continue;
                }
            }
            // Copy a whole character, so multi-byte text stays text.
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    /// What the effects get for `screen` under `rules`.
    fn fx_under(s: &crate::screen::Screen, rules: FxRules) -> FxPane {
        let draw = DrawPrefs { fx_cursor: Some(crate::palette::rgb(255, 0, 0)), fx_rules: Some(std::sync::Arc::new(rules)), ..Default::default() };
        let mut frame = Frame::default();
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 1000.0, h: 600.0 };
        pane_with(&mut frame, s, rect, (10.0, 20.0), true, &crate::cursor_look::CursorLook::shown(true), &draw, None, crate::render::DEFAULT_FACE, None);
        frame.fx.expect("an fx pane")
    }

    /// The effects' input box under Auto detection with the shipped store, as the app wires it:
    /// the picked profile's rules, the union's finder.
    fn auto_box(st: &crate::fx_store::Store, s: &crate::screen::Screen) -> Option<(BoxKind, i64, i64, i64, i64)> {
        let rules = crate::fx_detect::Memory::default().choose(st, s, None).1;
        let draw = DrawPrefs { fx_cursor: Some(crate::palette::rgb(255, 0, 0)), fx_rules: Some(rules), fx_find: Some(st.find_rules()), ..Default::default() };
        let mut frame = Frame::default();
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 1000.0, h: 600.0 };
        pane_with(&mut frame, s, rect, (10.0, 20.0), true, &crate::cursor_look::CursorLook::shown(true), &draw, None, crate::render::DEFAULT_FACE, None);
        let r = |v: f32| v.round() as i64;
        frame.fx.expect("an fx pane").input_box.map(|b| (b.kind, r(b.top), r(b.bottom), r(b.left), r(b.right)))
    }

    fn shipped_store(tag: &str) -> (TempDir, crate::fx_store::Store) {
        let td = TempDir::new(&format!("fx-{tag}"));
        let store = crate::fx_store::Store::open(&td);
        (td, store)
    }

    /// Parity with 1.0.5: Auto with the shipped profiles finds the box the Shell rules found
    /// (`expected.txt`, never re-blessed) on every recorded tmux layout and agent screen.
    #[test]
    fn auto_detection_keeps_the_1_0_5_input_box() {
        let (_td, st) = shipped_store("parity");
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tmux-agents/");
        let expected = std::fs::read_to_string(format!("{dir}expected.txt")).unwrap();
        let mut seen = 0;
        for line in expected.lines() {
            let name = line.split(' ').next().unwrap();
            let want = line.split(" box=").nth(1).unwrap();
            let panes = std::fs::read_to_string(format!("{dir}{name}.panes")).unwrap();
            let (mut cols, mut rows) = (0, 0);
            for l in panes.lines() {
                let n: Vec<usize> = l.split(' ').map(|w| w.parse().unwrap()).collect();
                cols = cols.max(n[1] + n[3]);
                rows = rows.max(n[2] + n[4]);
            }
            let mut s = crate::screen::Screen::new(cols, rows + 1);
            s.feed(&std::fs::read(format!("{dir}{name}.raw")).unwrap());
            assert_eq!(format!("{:?}", auto_box(&st, &s)), want, "{name}");
            seen += 1;
        }
        assert_eq!(seen, 35);
        // The agent screens: Auto equals the Shell rules (what the scene tests above assert for each).
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents/");
        let cursors = std::fs::read_to_string(format!("{dir}cursors.txt")).unwrap();
        for line in cursors.lines() {
            let name = line.split(' ').next().unwrap();
            let num = |key: &str| -> usize { line.split(' ').find_map(|w| w.strip_prefix(key)).unwrap().parse().unwrap() };
            let text = std::fs::read_to_string(format!("{dir}{name}.ansi")).unwrap();
            let rows: Vec<String> = text.trim_end_matches('\n').split('\n').map(|r| format!("\x1b[0m{r}")).collect();
            let mut s = crate::screen::Screen::new(100, 30);
            s.feed(format!("\x1b[2J\x1b[H{}\x1b[{};{}H", rows.join("\r\n"), num("y=") + 1, num("x=") + 1).as_bytes());
            let r = |v: f32| v.round() as i64;
            let shell = fx_of(&s).input_box.map(|b| (b.kind, r(b.top), r(b.bottom), r(b.left), r(b.right)));
            assert!(shell.is_some(), "{name}: the Shell rules find a box");
            assert_eq!(auto_box(&st, &s), shell, "{name}");
        }
    }

    /// Another agent's name on the screen must not take the box away (a Codex pane that talks about Claude Code).
    #[test]
    fn a_mention_of_another_agent_keeps_the_band() {
        let (_td, st) = shipped_store("mention");
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents/");
        let text = std::fs::read_to_string(format!("{dir}codex.ansi")).unwrap().replace("OpenAI Codex", "Ask Claude Code or Hermes about it");
        let rows: Vec<String> = text.trim_end_matches('\n').split('\n').map(|r| format!("\x1b[0m{r}")).collect();
        let mut s = crate::screen::Screen::new(100, 30);
        s.feed(format!("\x1b[2J\x1b[H{}\x1b[27;8H", rows.join("\r\n")).as_bytes());
        let found = auto_box(&st, &s);
        assert_eq!(found.map(|b| b.0), Some(BoxKind::Band), "{found:?}");
        assert_eq!(found, fx_of(&s).input_box.map(|b| (b.kind, b.top.round() as i64, b.bottom.round() as i64, b.left.round() as i64, b.right.round() as i64)));
    }

    #[test]
    fn the_prompt_mark_is_found_from_the_profile() {
        let mut s = crate::screen::Screen::new(80, 20);
        s.feed("\x1b[2J\x1b[10;1H\u{3bb} ".as_bytes());
        assert_eq!(fx_under(&s, FxRules::default()).prompt_mark, None, "the Shell rules know no lambda");
        let mut rules = FxRules::default();
        rules.prompt_marks = vec!['\u{3bb}'];
        assert_eq!(fx_under(&s, rules).prompt_mark, Some([0.0, 180.0, 10.0, 20.0]));
    }

    #[test]
    fn a_wrapped_prompt_marks_the_row_under_the_top_line() {
        let line = "\u{2500}".repeat(80);
        let mut s = crate::screen::Screen::new(80, 20);
        s.feed(format!("\x1b[2J\x1b[8;1H{line}\x1b[9;1H\u{276f} first line of it\x1b[10;1H  second line\x1b[11;1H{line}\x1b[10;14H").as_bytes());
        let fx = fx_under(&s, FxRules::default());
        assert_eq!(fx.prompt_mark, Some([0.0, 160.0, 10.0, 20.0]), "the mark of the first row, not the cursor's");
    }

    /// A 80 by 20 screen with `text` on row 10.
    fn shell_with_text(text: &str) -> crate::screen::Screen {
        let mut s = crate::screen::Screen::new(80, 20);
        s.feed(format!("\x1b[2J\x1b[10;1H{text}").as_bytes());
        s
    }

    #[test]
    fn typed_text_never_moves_or_adds_a_mark() {
        let at = |text: &str| fx_under(&shell_with_text(text), FxRules::default()).prompt_mark;
        assert_eq!(at("$ echo a > b"), None, "a shell's $ is no mark, and the redirect is not one");
        assert_eq!(at("\u{276f} echo a > b"), Some([0.0, 180.0, 10.0, 20.0]), "the first cell stays the mark");
        assert_eq!(at("echo 50% done"), None);
        assert_eq!(at("# a comment"), None);
        assert_eq!(at("\u{276f}x"), None, "a mark needs a blank after it");
        assert_eq!(at("         \u{276f} far"), None, "past 8 cells nothing counts");
    }

    #[test]
    fn every_recorded_screen_gives_the_old_pixel_rules_mark() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents/");
        let cursors = std::fs::read_to_string(format!("{dir}cursors.txt")).unwrap();
        // Each screen with its own shipped profile; the cell is (row, column) or none.
        let want = [("codex", "codex", Some(26)), ("codex-after", "codex", Some(26)), ("opencode", "opencode", None), ("opencode-after", "opencode", None), ("hermes", "hermes", Some(28)), ("hermes-after", "hermes", Some(28)), ("agy", "agy", Some(8))];
        for (name, profile, row) in want {
            let (_, text) = crate::fx_profile::SHIPPED.iter().find(|(f, _)| *f == format!("{profile}.toml")).unwrap();
            let rules = crate::fx_profile::parse(text).unwrap().0;
            let line = cursors.lines().find(|l| l.split(' ').next() == Some(name)).unwrap();
            let num = |key: &str| -> usize { line.split(' ').find_map(|w| w.strip_prefix(key)).unwrap().parse().unwrap() };
            let ansi = std::fs::read_to_string(format!("{dir}{name}.ansi")).unwrap();
            let rows: Vec<String> = ansi.trim_end_matches('\n').split('\n').map(|r| format!("\x1b[0m{r}")).collect();
            let mut s = crate::screen::Screen::new(100, 30);
            s.feed(format!("\x1b[2J\x1b[H{}\x1b[{};{}H", rows.join("\r\n"), num("y=") + 1, num("x=") + 1).as_bytes());
            assert_eq!(fx_under(&s, rules).prompt_mark, row.map(|r| [0.0, r as f32 * 20.0, 10.0, 20.0]), "{name}");
        }
    }

    #[test]
    fn codex_mark_is_its_chevron() {
        let (_, text) = crate::fx_profile::SHIPPED.iter().find(|(f, _)| *f == "codex.toml").unwrap();
        let rules = crate::fx_profile::parse(text).unwrap().0;
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents/");
        let text = std::fs::read_to_string(format!("{dir}codex.ansi")).unwrap();
        let rows: Vec<String> = text.trim_end_matches('\n').split('\n').map(|r| format!("\x1b[0m{r}")).collect();
        let mut s = crate::screen::Screen::new(100, 30);
        s.feed(format!("\x1b[2J\x1b[H{}\x1b[27;8H", rows.join("\r\n")).as_bytes());
        let row = (0..30).find(|&r| s.line_text(r as i32).starts_with('\u{203a}')).expect("the chevron row");
        assert_eq!(fx_under(&s, rules).prompt_mark, Some([0.0, row as f32 * 20.0, 10.0, 20.0]));
    }

    #[test]
    fn a_custom_profile_reads_a_box_shell_rules_do_not() {
        let line = "\u{2550}".repeat(80);
        let mut s = crate::screen::Screen::new(80, 20);
        s.feed(format!("\x1b[2J\x1b[9;1H{line}\x1b[10;1H\u{3bb} \x1b[11;1H{line}\x1b[10;3H").as_bytes());
        assert_eq!(fx_of(&s).input_box, None, "the Shell rules know no double line");
        let mut rules = FxRules::default();
        rules.boxes.line_glyphs = vec!['\u{2550}'];
        let draw = DrawPrefs { fx_cursor: Some(crate::palette::rgb(255, 0, 0)), fx_rules: Some(std::sync::Arc::new(rules)), ..Default::default() };
        let mut frame = Frame::default();
        let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 1000.0, h: 600.0 };
        pane_with(&mut frame, &s, rect, (10.0, 20.0), true, &crate::cursor_look::CursorLook::shown(true), &draw, None, crate::render::DEFAULT_FACE, None);
        let b = frame.fx.expect("an fx pane").input_box.expect("a line box");
        assert_eq!((b.kind, b.top, b.bottom), (BoxKind::Lines, 170.0, 210.0));
    }

    #[test]
    fn a_lower_half_edge_row_counts_only_when_the_rules_name_it() {
        let band = |n: usize| format!("\x1b[{n};1H\x1b[48;2;40;40;40m{}\x1b[0m", " ".repeat(80));
        let edge = format!("\x1b[13;1H\x1b[38;2;40;40;40m{}\x1b[0m", "\u{2584}".repeat(80));
        let mut s = crate::screen::Screen::new(80, 20);
        s.feed(format!("\x1b[2J{}{}{}{edge}\x1b[11;3H", band(10), band(11), band(12)).as_bytes());
        let bottom = |rules: FxRules| {
            let draw = DrawPrefs { fx_cursor: Some(crate::palette::rgb(255, 0, 0)), fx_rules: Some(std::sync::Arc::new(rules)), ..Default::default() };
            let mut frame = Frame::default();
            let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 1000.0, h: 600.0 };
            pane_with(&mut frame, &s, rect, (10.0, 20.0), true, &crate::cursor_look::CursorLook::shown(true), &draw, None, crate::render::DEFAULT_FACE, None);
            frame.fx.expect("an fx pane").input_box.expect("a band").bottom
        };
        assert_eq!(bottom(FxRules::default()), 240.0, "Shell rules know only the upper half block");
        let mut rules = FxRules::default();
        rules.boxes.edge_glyphs = vec!['\u{2580}', '\u{2584}'];
        assert_eq!(bottom(rules), 250.0, "the lower half block joins as a half row");
    }

    fn feed(rows: usize, o: &str) -> FxPane {
        let mut s = crate::screen::Screen::new(80, rows);
        s.feed(o.as_bytes());
        fx_of(&s)
    }

    #[test]
    fn hermes_and_agy_get_a_line_box() {
        for n in ["hermes", "hermes-after", "agy"] {
            assert_eq!(load(n, None).input_box.map(|b| b.kind), Some(BoxKind::Lines), "{n}");
        }
    }

    #[test]
    fn codex_gets_a_band_box_with_the_cursor() {
        let b = load("codex", None).input_box.expect("codex band");
        assert_eq!((b.kind, b.top, b.bottom), (BoxKind::Band, 500.0, 540.0));
        let a = load("codex-after", None).input_box.expect("codex-after band");
        assert_eq!((a.kind, a.top, a.bottom), (BoxKind::Band, 500.0, 540.0), "rows 25-26, not the history band at 12-13");
    }

    #[test]
    fn opencode_gets_a_band_box_with_its_edge() {
        // The start screen's panel is centered; after Enter the box runs along the screen's foot.
        let b = load("opencode", None).input_box.expect("opencode");
        assert_eq!((b.kind, b.left, b.right), (BoxKind::Band, 140.0, 880.0));
        let a = load("opencode-after", None).input_box.expect("opencode-after");
        assert_eq!((a.kind, a.top, a.bottom, a.left, a.right), (BoxKind::Band, 440.0, 530.0, 30.0, 980.0), "rows 22-25 and the middle of the edge row 26");
    }

    #[test]
    fn opencode_band_is_found_on_any_screen_color() {
        for n in ["opencode", "opencode-after"] {
            let plain = load(n, None).input_box;
            assert_eq!(load(n, Some(("48;2;10;10;10", "48;2;60;20;20"))).input_box, plain, "{n}");
            assert!(plain.is_some());
        }
    }

    #[test]
    fn no_box_for_other_screens() {
        let row = |n: usize, bg: &str, text: &str| format!("\x1b[{n};1H\x1b[{bg}m{text:<80}\x1b[0m");
        // vim cursorline: one shaded row.
        assert_eq!(feed(20, &format!("\x1b[2J{}\x1b[10;3H", row(10, "48;2;40;40;40", "line"))).input_box, None);
        // The whole screen one color.
        let all: String = (1..=20).map(|r| row(r, "48;2;10;10;10", "")).collect();
        assert_eq!(feed(20, &format!("{all}\x1b[10;3H")).input_box, None);
        // A 13-row block.
        let block: String = (3..16).map(|r| row(r, "48;2;40;40;40", "")).collect();
        assert_eq!(feed(30, &format!("\x1b[2J{block}\x1b[8;3H")).input_box, None);
        // A shaded tmux status row on the last row.
        assert_eq!(feed(20, &format!("\x1b[2J{}\x1b[20;3H", row(20, "48;2;0;128;0", "status"))).input_box, None);
        // A plain prompt.
        assert_eq!(feed(20, "\x1b[2J\x1b[5;1H$ ").input_box, None);
    }

    #[test]
    fn no_band_for_a_shell_prompt_under_a_colored_row() {
        // A full-width colored row (delta or bat diff output, a banner), then default rows
        // down to the screen foot with the prompt's cursor in them.
        let row = format!("\x1b[16;1H\x1b[48;2;40;80;40m{:<80}\x1b[0m", "+ added line");
        assert_eq!(feed(20, &format!("\x1b[2J{row}\x1b[18;1H$ ls\x1b[19;1Hfile\x1b[20;1H$ ")).input_box, None);
    }

    #[test]
    fn no_band_for_a_vim_window_between_status_lines() {
        // A vim split whose scheme paints every cell one color: a window 3 rows high bounded
        // above and below by status lines with another background, the cursor inside.
        let row = |n: usize, bg: &str, text: &str| format!("\x1b[{n};1H\x1b[{bg}m{text:<80}\x1b[0m");
        let mut o = String::from("\x1b[2J");
        for r in 1..=10 {
            o += &row(r, "48;2;30;30;46", "upper window");
        }
        o += &row(11, "48;2;90;90;120", "upper.txt");
        for r in 12..=14 {
            o += &row(r, "48;2;30;30;46", "lower window");
        }
        o += &row(15, "48;2;90;90;120", "lower.txt");
        o += &row(16, "48;2;30;30;46", "");
        o += "\x1b[13;5H";
        assert_eq!(feed(16, &o).input_box, None);
    }

    /// A recorded tmux window (100 by 30, from a real tmux client) fed whole.
    fn raw(name: &str) -> crate::screen::Screen {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents/");
        let mut s = crate::screen::Screen::new(100, 30);
        s.feed(&std::fs::read(format!("{dir}{name}.raw")).unwrap());
        s
    }

    fn lines_in(s: &crate::screen::Screen) -> Option<InputBox> {
        fx_of(s).input_box
    }

    #[test]
    fn a_box_in_the_left_tmux_pane_stops_at_the_border() {
        let b = lines_in(&raw("tmux-split-left")).expect("a box");
        // Rows 21 and 23 (middles), the pane is columns 0 to 48 of 100, the border at 49.
        assert_eq!((b.kind, b.top, b.bottom, b.left, b.right), (BoxKind::Lines, 430.0, 470.0, 0.0, 490.0));
        assert_eq!(b.uniform_x(), [0.0, 490.0, 0.0, 0.0]);
    }

    #[test]
    fn a_box_in_the_right_tmux_pane_starts_after_the_border() {
        let b = lines_in(&raw("tmux-split-right")).expect("a box");
        assert_eq!((b.kind, b.top, b.bottom, b.left, b.right), (BoxKind::Lines, 430.0, 470.0, 500.0, 1000.0));
        assert_eq!(b.uniform(), [430.0, 470.0, 1.0, 0.0]);
    }

    #[test]
    fn a_box_in_the_middle_of_three_panes() {
        let b = lines_in(&raw("tmux-three")).expect("a box");
        assert_eq!((b.kind, b.top, b.bottom, b.left, b.right), (BoxKind::Lines, 430.0, 470.0, 330.0, 650.0));
    }

    #[test]
    fn a_band_in_a_side_tmux_pane_is_found() {
        let b = lines_in(&raw("tmux-split-band")).expect("a band");
        assert_eq!((b.kind, b.top, b.bottom, b.left, b.right), (BoxKind::Band, 420.0, 480.0, 500.0, 1000.0));
    }

    #[test]
    fn a_painted_cursor_in_a_side_pane_is_found() {
        // Claude hides the real cursor and paints a reverse cell in the box.
        let mut s = crate::screen::Screen::new(100, 30);
        let line = "\u{2500}".repeat(49);
        let mut o = String::from("\x1b[2J");
        for r in 1..=29 {
            o += &format!("\x1b[{r};50H\u{2502}");
        }
        o += &format!("\x1b[20;51H{line}\x1b[21;51H\u{276f} \x1b[7m \x1b[0m\x1b[22;51H{line}\x1b[?25l");
        s.feed(o.as_bytes());
        assert_eq!(painted_cursor(&s, &FxRules::default()), Some((20, 52, false)));
    }

    #[test]
    fn no_box_for_a_shell_under_a_stacked_border() {
        // The border between stacked panes spans the window; the prompt below it is no box.
        assert_eq!(lines_in(&raw("tmux-stacked")), None);
    }

    #[test]
    fn no_box_for_pane_border_titles() {
        // pane-border-status top: title rows above each pane, the cursor on the last row of the
        // first pane, the next pane's title row right under it.
        assert_eq!(lines_in(&raw("tmux-title-row")), None);
    }

    #[test]
    fn no_box_when_the_box_is_in_the_other_pane() {
        assert_eq!(lines_in(&raw("tmux-other-has-box")), None);
    }

    #[test]
    fn border_rows_with_junctions_are_no_box_lines() {
        // Side by side panes whose lower pane edge is a horizontal border: ├ and ┤ at the
        // split, `─` between, and a title-free row above. Not a box.
        let line = "\u{2500}".repeat(49);
        let mut o = String::from("\x1b[2J");
        for r in 1..=29 {
            o += &format!("\x1b[{r};50H\u{2502}");
        }
        o += &format!("\x1b[10;50H\u{251C}\x1b[10;1H{line}\x1b[10;51H{line}\x1b[12;1H{line}\x1b[12;50H\u{253C}\x1b[12;51H{line}\x1b[11;3H");
        assert_eq!(feed(30, &o).input_box, None);
    }

    #[test]
    fn a_full_width_box_keeps_zero_x() {
        let b = load("hermes", None).input_box.expect("hermes");
        assert_eq!((b.left, b.right, b.uniform_x()), (0.0, 0.0, [0.0; 4]));
    }

    /// A full-width box drawn with `tl`, `h`, `tr` corners and `v` sides, `prompt` rows high,
    /// the cursor on its last prompt row.
    fn framed(tl: char, tr: char, bl: char, br: char, prompt: usize) -> Option<InputBox> {
        let inner = "\u{2500}".repeat(78);
        let mut o = format!("\x1b[2J\x1b[5;1H{tl}{inner}{tr}");
        for i in 0..prompt {
            o += &format!("\x1b[{};1H\u{2502} \u{276f}{:<76}\u{2502}", 6 + i, "");
        }
        o += &format!("\x1b[{};1H{bl}{inner}{br}\x1b[{};5H", 6 + prompt, 5 + prompt);
        feed(20, &o).input_box
    }

    #[test]
    fn rounded_and_plain_full_width_boxes_still_match() {
        for (c, name) in [(['\u{256D}', '\u{256E}', '\u{2570}', '\u{256F}'], "rounded"), (['\u{250C}', '\u{2510}', '\u{2514}', '\u{2518}'], "plain")] {
            // One prompt row, and three (the side columns then look like a border).
            let one = framed(c[0], c[1], c[2], c[3], 1).unwrap_or_else(|| panic!("{name} box"));
            assert_eq!((one.kind, one.top, one.bottom, one.left, one.right), (BoxKind::Lines, 90.0, 130.0, 0.0, 0.0), "{name}");
            let three = framed(c[0], c[1], c[2], c[3], 3).unwrap_or_else(|| panic!("{name} tall box"));
            assert_eq!((three.kind, three.top, three.bottom, three.left, three.right), (BoxKind::Lines, 90.0, 170.0, 0.0, 0.0), "{name} tall");
        }
    }

    #[test]
    fn a_quote_in_a_box_rule_is_no_title() {
        let line = "\u{2500}".repeat(80);
        // One quote, and a quote pair ending the rule's text with no line after it.
        for rule in [format!("{}\"{}", "\u{2500}".repeat(40), "\u{2500}".repeat(39)), format!("{} \"hi\" x", "\u{2500}".repeat(70))] {
            let o = format!("\x1b[2J\x1b[5;1H{rule}\x1b[6;1H\u{276f} \x1b[7;1H{line}\x1b[6;3H");
            let b = feed(20, &o).input_box.expect("a line box");
            assert_eq!((b.kind, b.top, b.bottom), (BoxKind::Lines, 90.0, 130.0));
        }
    }

    #[test]
    fn a_quoted_title_inside_a_border_run_is_no_box_line() {
        let line = "\u{2500}".repeat(80);
        let title = format!("{}0 \"shell\"{}", "\u{2500}".repeat(2), "\u{2500}".repeat(69));
        let o = format!("\x1b[2J\x1b[5;1H{title}\x1b[6;1H$ \x1b[7;1H{line}\x1b[6;3H");
        assert_eq!(feed(20, &o).input_box, None);
    }

    #[test]
    fn double_line_junctions_make_a_border_row() {
        let line = "\u{2500}".repeat(49);
        let mut o = String::from("\x1b[2J");
        for r in 1..=29 {
            o += &format!("\x1b[{r};50H\u{2551}");
        }
        o += &format!("\x1b[10;1H{line}\x1b[10;50H\u{2560}\x1b[10;51H{line}\x1b[12;1H{line}\x1b[12;50H\u{256C}\x1b[12;51H{line}\x1b[11;3H");
        assert_eq!(feed(30, &o).input_box, None);
    }

    /// Two Claude Code boxes in tmux panes stacked one over the other (rows 9-11 and 25-27,
    /// a tmux border on row 15), the real cursor hidden.
    fn stacked() -> (crate::screen::Screen, String) {
        let s = crate::screen::Screen::new(80, 30);
        let line = "\u{2500}".repeat(80);
        let o = format!("\x1b[?25l\x1b[2J\x1b[9;1H{line}\x1b[10;1H\u{276f} \x1b[7m \x1b[0m\x1b[11;1H{line}\x1b[15;1H{line}\x1b[25;1H{line}\x1b[26;1H\u{276f} \x1b[7m \x1b[0m\x1b[27;1H{line}");
        (s, o)
    }

    #[test]
    fn stacked_panes_follow_the_pane_tmux_drew_last() {
        // The top pane is busy: its spinner is the last thing drawn, and the bottom box no longer wins.
        let (mut s, o) = stacked();
        s.feed(format!("{o}\x1b[6;1HScurrying").as_bytes());
        assert_eq!(painted_cursor(&s, &FxRules::default()), Some((9, 2, false)));
        s.feed(b"\x1b[28;1Hstatus");
        assert_eq!(painted_cursor(&s, &FxRules::default()), Some((25, 2, false)));
    }

    #[test]
    fn stacked_panes_follow_the_pane_typed_in() {
        let (mut s, o) = stacked();
        s.feed(o.as_bytes());
        // A key's echo lands in the top box; the bottom pane's spinner draws after it.
        // Both arrive in one read: the echo still marks the top pane.
        s.note_typed();
        s.feed(b"\x1b[10;3Hx\x1b[7m \x1b[0m\x1b[23;1HScurrying");
        assert_eq!(painted_cursor(&s, &FxRules::default()), Some((9, 3, false)));
        assert_eq!(fx_of(&s).input_box.map(|b| [b.top, b.bottom]), Some([170.0, 210.0]), "the effects ring the top box");
    }

    /// Three Claude Code panes stacked in tmux, the real cursor hidden. The bottom pane is too
    /// short for its box's bottom line, so its prompt sits on the row above tmux's status bar.
    /// tmux leaves the hidden cursor on the bottom pane's caret, as tmux 3.4 does.
    fn crowded() -> crate::screen::Screen {
        let mut s = crate::screen::Screen::new(80, 30);
        let line = "\u{2500}".repeat(80);
        s.feed(format!("\x1b[?25l\x1b[2J\x1b[7;1H{line}\x1b[8;1H\u{276f} \x1b[7m \x1b[0m\x1b[9;1H{line}\x1b[11;1H{line}\x1b[16;1H{line}\x1b[17;1H\u{276f} \x1b[7m \x1b[0m\x1b[18;1H{line}\x1b[20;1H{line}\x1b[28;1H{line}\x1b[29;1H\u{276f} \x1b[7m \x1b[0m\x1b[30;1H\x1b[42m status \x1b[0m\x1b[29;3H").as_bytes());
        s
    }

    #[test]
    fn a_crowded_bottom_pane_keeps_the_effects() {
        let s = crowded();
        assert_eq!(painted_cursor(&s, &FxRules::default()), Some((28, 2, false)), "the bottom pane, not the one above it");
        assert_eq!(fx_of(&s).cursor.map(|c| (c.rect[0], c.rect[1])), Some((20.0, 560.0)));
    }

    #[test]
    fn a_crowded_middle_pane_keeps_the_effects() {
        // The middle pane is active: tmux left the hidden cursor on its caret.
        let mut s = crowded();
        s.feed(b"\x1b[17;3H");
        assert_eq!(painted_cursor(&s, &FxRules::default()), Some((16, 2, false)));
    }

    #[test]
    fn a_hidden_cursor_on_a_selection_is_not_a_caret() {
        // Two painted cells in the box: a selection, so the cursor's cell alone does not decide.
        let line = "\u{2500}".repeat(80);
        let mut s = crate::screen::Screen::new(80, 15);
        s.feed(format!("\x1b[?25l\x1b[2J\x1b[11;1H{line}\x1b[12;1H\u{276f} \x1b[7mhe\x1b[0mllo\x1b[12;3H").as_bytes());
        assert_eq!(painted_cursor(&s, &FxRules::default()), None);
    }

    #[test]
    fn a_pane_switch_follows_the_cursor_not_the_border() {
        // tmux 3.4's Ctrl+B Down, recorded: the border is the first character after the key, then
        // the cursor goes to the active pane. Typing in the top box came first; the border sits
        // nearer the top box.
        let (mut s, o) = stacked();
        s.feed(o.as_bytes());
        s.note_typed();
        s.feed(b"\x1b[10;3Hx\x1b[7m \x1b[0m\x1b[12;1H");
        assert_eq!(painted_cursor(&s, &FxRules::default()), Some((9, 3, false)));
        s.note_typed();
        s.feed(format!("\x1b[15;1H\x1b[32m{}\x1b[39m\x1b(B\x1b[m\x1b[28;80H", "\u{2500}".repeat(80)).as_bytes());
        assert_eq!(painted_cursor(&s, &FxRules::default()), Some((25, 2, false)), "the bottom pane, where tmux left the cursor");
    }

    #[test]
    fn output_watch_is_the_tmux_pane_around_the_input_box() {
        let (mut s, o) = stacked();
        s.feed(o.as_bytes());
        s.note_typed();
        s.feed(b"\x1b[10;3Hx\x1b[7m \x1b[0m");
        assert_eq!(output_watch(&s, &FxRules::default()), Some((0, 13, 0, 79)), "the top pane: past its box, up to the border");
        s.note_typed();
        s.feed(b"\x1b[26;3Hy\x1b[7m \x1b[0m");
        assert_eq!(output_watch(&s, &FxRules::default()), Some((15, 29, 0, 79)), "the bottom pane: from the border down");
        let mut plain = crate::screen::Screen::new(40, 10);
        plain.feed(b"$ ls");
        assert_eq!(output_watch(&plain, &FxRules::default()), Some((0, 9, 0, 39)), "no split: the whole screen");
    }

    #[test]
    fn output_watch_stops_at_a_side_border() {
        let mut s = crate::screen::Screen::new(100, 30);
        let mut o = String::new();
        for r in 1..=29 {
            o += &format!("\x1b[{r};50H\u{2502}");
        }
        s.feed(format!("{o}\x1b[30;1H\x1b[42m{}\x1b[0m\x1b[5;55H$ ", " ".repeat(100)).as_bytes());
        assert_eq!(output_watch(&s, &FxRules::default()), Some((0, 28, 50, 99)), "the right pane, without tmux's status bar");
    }

    #[test]
    fn another_tmux_pane_neither_holds_back_nor_fires_done() {
        use crate::render_fx::{Signal, Signals};
        let ms = |n: u64| std::time::Duration::from_millis(n);
        let t0 = std::time::Instant::now();
        let (mut s, o) = stacked();
        s.feed(o.as_bytes());
        s.note_typed();
        s.feed(b"\x1b[10;3Hx\x1b[7m \x1b[0m");
        let mut sig = Signals::default();
        sig.enter(t0, &crate::fx_profile::FxRules::default().done);
        s.watch_output(output_watch(&s, &FxRules::default()));
        let feed = |s: &mut crate::screen::Screen, sig: &mut Signals, bytes: &[u8], at: std::time::Instant| {
            s.feed(bytes);
            if s.watched_output() {
                sig.output(at);
            }
            sig.tick(at)
        };
        // The top pane answers for 2 seconds while the bottom pane's spinner runs for 6.
        let mut fired = None;
        for i in 0..60 {
            let at = t0 + ms(i * 100);
            if i < 20 && feed(&mut s, &mut sig, b"\x1b[7;1HScurrying", at) {
                fired.get_or_insert(i);
            }
            if feed(&mut s, &mut sig, b"\x1b[20;1HScurrying\x1b[10;4H", at) {
                fired.get_or_insert(i);
            }
        }
        assert_eq!(fired, Some(31), "done 1.2 s after the top pane went quiet, the bottom pane notwithstanding");
        assert_eq!(sig.current(t0 + ms(3200)), Some(Signal::Done));
        // Enter in the top pane again: only the bottom pane talks, and done never fires.
        let t1 = t0 + ms(10_000);
        sig.enter(t1, &crate::fx_profile::FxRules::default().done);
        s.watch_output(output_watch(&s, &FxRules::default()));
        let fired = (0..60).any(|i| feed(&mut s, &mut sig, b"\x1b[20;1HScurrying\x1b[10;4H", t1 + ms(i * 100)));
        assert!(!fired, "the bottom pane's work is not this pane's answer");
    }

    #[test]
    fn side_by_side_panes_follow_the_pane_typed_in() {
        let mut s = crate::screen::Screen::new(100, 30);
        let line = "\u{2500}".repeat(49);
        let mut o = String::from("\x1b[?25l\x1b[2J");
        for r in 1..=29 {
            o += &format!("\x1b[{r};50H\u{2502}");
        }
        for c in [1, 51] {
            o += &format!("\x1b[20;{c}H{line}\x1b[21;{c}H\u{276f} \x1b[7m \x1b[0m\x1b[22;{c}H{line}");
        }
        s.feed(o.as_bytes());
        s.note_typed();
        s.feed(b"\x1b[21;3H\x1b[7m \x1b[0m");
        s.feed(b"\x1b[24;51Hspinner");
        assert_eq!(painted_cursor(&s, &FxRules::default()), Some((20, 2, false)));
    }

    #[test]
    fn a_mixed_layout_follows_the_pane_typed_in() {
        // One whole-width pane on top, two side by side under it, Claude Code in all three.
        let mut s = crate::screen::Screen::new(100, 30);
        let (full, half) = ("\u{2500}".repeat(100), "\u{2500}".repeat(49));
        let mut o = format!("\x1b[?25l\x1b[2J\x1b[5;1H{full}\x1b[6;1H\u{276f} \x1b[7m \x1b[0m\x1b[7;1H{full}\x1b[10;1H{full}");
        for r in 11..=29 {
            o += &format!("\x1b[{r};50H\u{2502}");
        }
        for c in [1, 51] {
            o += &format!("\x1b[20;{c}H{half}\x1b[21;{c}H\u{276f} \x1b[7m \x1b[0m\x1b[22;{c}H{half}");
        }
        s.feed(o.as_bytes());
        s.note_typed();
        s.feed(b"\x1b[21;53H\x1b[7m \x1b[0m");
        s.feed(b"\x1b[3;1HScurrying");
        assert_eq!(painted_cursor(&s, &FxRules::default()), Some((20, 52, false)), "the bottom right pane");
        s.note_typed();
        s.feed(b"\x1b[6;3H\x1b[7m \x1b[0m");
        assert_eq!(painted_cursor(&s, &FxRules::default()), Some((5, 2, false)), "the top pane");
    }

    #[test]
    fn the_split_pane_pass_looks_at_a_few_cells_only() {
        // Eight reverse cells come before the box's one in reading order: the pass gives up.
        let mut s = crate::screen::Screen::new(100, 30);
        let line = "\u{2500}".repeat(49);
        let mut o = String::from("\x1b[2J");
        for r in 1..=29 {
            o += &format!("\x1b[{r};50H\u{2502}");
        }
        for r in 1..=8 {
            o += &format!("\x1b[{r};1H\x1b[7m \x1b[0m");
        }
        o += &format!("\x1b[20;51H{line}\x1b[21;51H\u{276f} \x1b[7m \x1b[0m\x1b[22;51H{line}\x1b[?25l");
        s.feed(o.as_bytes());
        assert_eq!(painted_cursor(&s, &FxRules::default()), None);
    }

    #[test]
    fn a_line_box_wins_over_a_band() {
        let line = "\u{2500}".repeat(80);
        let shade = |n: usize| format!("\x1b[{n};1H\x1b[48;2;40;40;40m{:<80}\x1b[0m", "");
        let o = format!("\x1b[2J\x1b[5;1H{line}{}{}\x1b[8;1H{line}\x1b[6;3H", shade(6), shade(7));
        let b = feed(20, &o).input_box.expect("a line box");
        assert_eq!((b.kind, b.top, b.bottom), (BoxKind::Lines, 90.0, 150.0));
    }
}


/// A frame built from reused rows must equal a frame built from scratch, for every input.
#[cfg(test)]
mod row_reuse_tests {
    use super::*;
    use crate::find::{Match, Pos};
    use crate::palette::rgb;
    use crate::scene_rows::RowCache;
    use crate::screen::Screen;
    use alacritty_terminal::index::{Column, Line, Point, Side};
    use alacritty_terminal::selection::{Selection, SelectionType};

    /// The highlight data a test turns on, owned so a `Highlights` can borrow it.
    #[derive(Clone, Default)]
    struct Marks {
        matches: Vec<Match>,
        hover: Option<Match>,
        labels: Vec<(Pos, String)>,
        notes: Vec<(Match, Option<String>)>,
        selections: Vec<crate::seltext::Sub>,
        dim: Option<crate::dim::Dim>,
        /// The blinking text's off phase.
        blink_off: bool,
    }

    impl Marks {
        fn highlights(&self) -> Highlights<'_> {
            Highlights {
                matches: &self.matches,
                color: rgb(255, 255, 0),
                hover: self.hover,
                link: rgb(0, 0, 255),
                labels: &self.labels,
                notes: &self.notes,
                dim: self.dim.unwrap_or(crate::dim::Dim::NONE),
                key_cursor: false,
                bg_alpha: 1.0,
                opaque_colors: false,
                text_blink_on: !self.blink_off,
                selections: &self.selections,
                command_region: None,
                shade: None,
                outline: [rgb(1, 2, 3), rgb(4, 5, 6)],
            }
        }
    }

    /// Everything a frame draws with besides the screen.
    #[derive(Clone)]
    struct Cfg {
        rect: Rect,
        cell: (f32, f32),
        face: u16,
        focused: bool,
        look: CursorLook,
        draw: DrawPrefs,
        marks: Option<Marks>,
    }

    impl Cfg {
        fn new() -> Cfg {
            Cfg { rect: Rect { x: 4.0, y: 6.0, w: 800.0, h: 480.0 }, cell: (10.0, 20.0), face: crate::render::DEFAULT_FACE, focused: true, look: CursorLook::shown(true), draw: DrawPrefs::default(), marks: None }
        }
    }

    fn zero_image_ids(shot: String) -> String {
        let mut lines: Vec<String> = shot.lines().map(String::from).collect();
        for i in 1..lines.len() {
            if lines[i - 1].trim() == "key: (" {
                lines[i] = "0,".to_string();
            }
        }
        lines.join("\n")
    }

    #[test]
    fn rows_build_the_same_frames_with_the_scratch() {
        let plain = super::agent_box_tests::baseline_cases();
        let mut cache = RowCache::new();
        // The scratch is cleared and keeps its room, so a second pass reuses it.
        assert!(cache.scratch().is_empty());
        for pass in 0..2 {
            let cached = super::agent_box_tests::baseline_cases_via(Some(&mut cache));
            assert_eq!(plain.len(), cached.len());
            for ((name, a, _), (_, b, _)) in plain.iter().zip(&cached) {
                // Each run of the cases makes a new image and the frame carries its id: zero it.
                let (a, b) = (zero_image_ids(format!("{a:#?}")), zero_image_ids(format!("{b:#?}")));
                assert_eq!(a, b, "{name} on pass {pass}");
            }
        }
        assert!(cache.scratch.capacity() > 0, "the scratch is handed back with its room");
        assert!(cache.scratch().is_empty());
    }

    fn draw(s: &Screen, cfg: &Cfg, reuse: bool, cache: Option<&mut RowCache>) -> Frame {
        let mut f = Frame::default();
        let prefs = DrawPrefs { reuse_rows: reuse, ..cfg.draw.clone() };
        let hl = cfg.marks.as_ref().map(Marks::highlights);
        pane_with(&mut f, s, cfg.rect, cfg.cell, cfg.focused, &cfg.look, &prefs, hl.as_ref(), cfg.face, cache);
        f
    }

    /// Feeds each chunk to a screen, lets `step` change the screen or the drawing setup, then
    /// draws the pane from scratch and again through one lasting row cache (twice, so the second
    /// draw is mostly hits) and demands the frames are equal. Returns the rows the cache served
    /// to the first reused draw of each chunk.
    fn both_ways(cols: usize, lines: usize, script: &[&[u8]], step: impl Fn(&mut Screen, &mut Cfg, usize)) -> Vec<u64> {
        let mut s = Screen::new(cols, lines);
        let mut cfg = Cfg::new();
        let mut cache = RowCache::new();
        let mut served = Vec::new();
        for (i, chunk) in script.iter().enumerate() {
            s.feed(chunk);
            step(&mut s, &mut cfg, i);
            let full = draw(&s, &cfg, false, None);
            let before = cache.hits();
            // The first reused draw goes by the screen's damage, as the app does.
            cache.set_damage(s.take_render_damage());
            let first = draw(&s, &cfg, true, Some(&mut cache));
            served.push(cache.hits() - before);
            cache.end_frame();
            assert!(full == first, "chunk {i}: the first reused frame differs from the full one");
            let second = draw(&s, &cfg, true, Some(&mut cache));
            cache.end_frame();
            assert!(full == second, "chunk {i}: the second reused frame differs from the full one");
        }
        served
    }

    fn p(row: i32, col: usize) -> Point {
        Point::new(Line(row), Column(col))
    }

    const TEXT: &[u8] = b"first line here\r\nsecond \x1b[1;31mred bold\x1b[0m line\r\nthird\x1b[4m under\x1b[0m\r\nlink \x1b]8;;http://x\x07here\x1b]8;;\x07 ok";

    #[test]
    fn scrolled_rows_are_reused_at_their_new_place() {
        let lines: Vec<String> = (0..200).map(|n| format!("line {n} of the scroll\r\n")).collect();
        let script: Vec<&[u8]> = lines.iter().map(|l| l.as_bytes()).collect();
        let served = both_ways(80, 24, &script, |_, _, _| {});
        assert!(*served.last().unwrap() >= 20, "served {:?}", served.last());
    }

    #[test]
    fn blinking_text_follows_the_phase_through_the_cache() {
        let script: Vec<&[u8]> = std::iter::once(&b"plain\r\n\x1b[5mblinks\x1b[0m here\r\nmore plain\r\n\r\n\r\nlast"[..]).chain(std::iter::repeat_n(&b""[..], 5)).collect();
        both_ways(30, 6, &script, |s, cfg, i| {
            s.blink_allowed = true;
            cfg.marks = Some(Marks { blink_off: i % 2 == 1, ..Marks::default() });
        });
    }

    #[test]
    fn a_blink_edge_keeps_rows_without_blinking_text() {
        let mut s = Screen::new(30, 6);
        s.blink_allowed = true;
        s.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix");
        let mut cfg = Cfg::new();
        let mut cache = RowCache::new();
        cfg.marks = Some(Marks::default());
        draw(&s, &cfg, true, Some(&mut cache));
        cache.end_frame();
        cfg.marks = Some(Marks { blink_off: true, ..Marks::default() });
        let before = cache.hits();
        draw(&s, &cfg, true, Some(&mut cache));
        let served = cache.hits() - before;
        // Every row but the cursor's.
        assert!(served >= 5, "served {served}");
    }

    #[test]
    fn highlights_change_the_row() {
        let m = |a: (usize, usize), b: (usize, usize)| Match { start: Pos { row: a.0, col: a.1 }, end: Pos { row: b.0, col: b.1 } };
        let script: Vec<&[u8]> = std::iter::once(TEXT).chain(std::iter::repeat_n(&b""[..], 14)).collect();
        both_ways(30, 6, &script, |s, cfg, i| {
            match i {
                1 => {
                    let mut sel = Selection::new(SelectionType::Simple, p(0, 3), Side::Left);
                    sel.update(p(2, 4), Side::Right);
                    s.term_mut().selection = Some(sel);
                }
                2 => s.term_mut().selection = None,
                3 => cfg.marks = Some(Marks { matches: vec![m((0, 6), (0, 9)), m((1, 0), (1, 5))], ..Marks::default() }),
                4 => cfg.marks = None,
                5 => cfg.marks = Some(Marks { hover: Some(m((3, 5), (3, 8))), ..Marks::default() }),
                6 => cfg.marks = Some(Marks { labels: vec![(Pos { row: 2, col: 2 }, "ab".into())], ..Marks::default() }),
                7 => cfg.marks = Some(Marks { notes: vec![(m((0, 0), (0, 4)), Some("a note".into())), (m((1, 7), (2, 2)), None)], ..Marks::default() }),
                8 => cfg.marks = Some(Marks { dim: Some(crate::dim::Dim { amount: 0.5, only_text: true }), ..Marks::default() }),
                9 => cfg.marks = Some(Marks::default()),
                10 => cfg.focused = false,
                11 => cfg.focused = true,
                12 => cfg.marks = Some(Marks { selections: vec![crate::seltext::Sub { start: Pos { row: 1, col: 2 }, end: Pos { row: 1, col: 6 }, mode: crate::seltext::Mode::Character, window: None, connected: false }], ..Marks::default() }),
                13 => cfg.marks = None,
                _ => {}
            }
        });
    }

    fn damaged_draw(s: &mut Screen, cfg: &Cfg, cache: &mut RowCache) -> Frame {
        cache.set_damage(s.take_render_damage());
        let f = draw(s, cfg, true, Some(cache));
        cache.end_frame();
        f
    }

    #[test]
    fn undamaged_rows_skip_the_compare() {
        let mut s = Screen::new(40, 24);
        let (cfg, mut cache) = (Cfg::new(), RowCache::new());
        let text: String = (0..24).map(|n| format!("\x1b[{};1Hrow number {n}", n + 1)).collect();
        s.feed(text.as_bytes());
        damaged_draw(&mut s, &cfg, &mut cache);
        damaged_draw(&mut s, &cfg, &mut cache);
        s.feed(b"\x1b[6;1Hx");
        let before = cache.compares();
        let f = damaged_draw(&mut s, &cfg, &mut cache);
        let compared = cache.compares() - before;
        // The written row and the row the cursor left (it was never cached).
        assert!(compared <= 2, "compared {compared} rows");
        assert!(f == draw(&s, &cfg, false, None), "the frame equals a full build");
    }

    #[test]
    fn a_screen_swapped_back_shows_its_own_rows() {
        let cfg = Cfg::new();
        let mut cache = RowCache::new();
        let mut own = Screen::new(40, 6);
        own.feed(b"live one\r\nlive two\r\nlive three");
        let mut view = Screen::new(40, 6);
        view.feed(b"view one\r\nview two\r\nview three");
        // As build_frame does: follow the screen, then take its damage.
        let frame = |s: &mut Screen, cache: &mut RowCache| {
            cache.follow(s.render_id());
            damaged_draw(s, &cfg, cache)
        };
        frame(&mut own, &mut cache);
        frame(&mut own, &mut cache);
        frame(&mut view, &mut cache);
        frame(&mut view, &mut cache);
        let back = frame(&mut own, &mut cache);
        assert!(back == draw(&own, &cfg, false, None), "the live rows, not the view's");
    }

    /// A screen of different rows with history above and the prompt on the last row.
    fn listing() -> Screen {
        let mut s = Screen::with_scrollback(40, 8, 100);
        let text: String = (0..20).map(|n| format!("listing row {n}\r\n")).collect();
        s.feed(text.as_bytes());
        s.feed(b"prompt $ ");
        s
    }

    /// Every row kept and clean through the cache, then `edit` outside the parser: the next
    /// frame shows the edited rows, not last frame's.
    fn edit_shows_next_frame(s: &mut Screen, what: &str, edit: impl FnOnce(&mut Screen)) {
        let cfg = Cfg::new();
        let mut cache = RowCache::new();
        damaged_draw(s, &cfg, &mut cache);
        damaged_draw(s, &cfg, &mut cache);
        let before = s.all_text();
        edit(s);
        assert_ne!(s.all_text(), before, "{what}: the edit changed the grid");
        let next = damaged_draw(s, &cfg, &mut cache);
        assert!(next == draw(s, &cfg, false, None), "{what}: the next frame shows the edited rows");
    }

    #[test]
    fn a_spliced_row_shows_next_frame() {
        // Replace Selection and Clear to Start of Selection splice the rows they change.
        edit_shows_next_frame(&mut listing(), "splice", |s| {
            let rows = s.text_rows(&["replaced".to_string()]);
            s.splice_rows(1, 3, rows);
        });
        edit_shows_next_frame(&mut listing(), "splice out", |s| {
            s.splice_rows(0, 2, Vec::new());
        });
    }

    #[test]
    fn a_fold_and_an_unfold_show_next_frame() {
        edit_shows_next_frame(&mut listing(), "fold", |s| {
            s.fold(1, 4).unwrap();
        });
        let mut s = listing();
        let id = s.fold(1, 4).unwrap();
        edit_shows_next_frame(&mut s, "unfold", |s| assert!(s.unfold(id)));
    }

    #[test]
    fn a_porthole_open_close_and_resize_show_next_frame() {
        let open = |s: &mut Screen| s.render_range(1, 3, crate::porthole::store::Source::default(), &|_| 2).unwrap();
        edit_shows_next_frame(&mut listing(), "porthole open", |s| {
            open(s);
        });
        let mut s = listing();
        let id = open(&mut s);
        edit_shows_next_frame(&mut s, "porthole resize", |s| assert!(s.set_porthole_rows(id, 4)));
        let mut s = listing();
        let id = open(&mut s);
        edit_shows_next_frame(&mut s, "porthole close", |s| assert!(s.close_porthole(id)));
    }

    #[test]
    fn a_clear_from_a_mark_shows_next_frame() {
        // Auto Composer Ctrl+L with the prompt on row 0 clears from the top.
        edit_shows_next_frame(&mut listing(), "clear from the top", |s| s.clear_from(0));
        // Clear to Last Mark with its mark in history.
        edit_shows_next_frame(&mut listing(), "clear from history", |s| s.clear_from(-4));
        edit_shows_next_frame(&mut listing(), "clear from a visible row", |s| s.clear_from(3));
    }

    #[test]
    fn term_mut_marks_everything_dirty() {
        let mut s = Screen::new(20, 6);
        s.feed(b"a\r\nb");
        assert_eq!(s.take_render_damage(), crate::screen::RowDamage::Full);
        s.feed(b"c");
        assert!(matches!(s.take_render_damage(), crate::screen::RowDamage::Rows(_)));
        let _ = s.term_mut();
        assert_eq!(s.take_render_damage(), crate::screen::RowDamage::Full);
        assert!(matches!(s.take_render_damage(), crate::screen::RowDamage::Rows(_)));
    }

    #[test]
    fn scrolling_the_view_is_full_damage() {
        let mut s = Screen::new(20, 4);
        let text: String = (0..30).map(|n| format!("line {n}\r\n")).collect();
        s.feed(text.as_bytes());
        s.take_render_damage();
        assert!(matches!(s.take_render_damage(), crate::screen::RowDamage::Rows(_)));
        s.term_mut().scroll_display(alacritty_terminal::grid::Scroll::Delta(2));
        assert_eq!(s.take_render_damage(), crate::screen::RowDamage::Full);
        s.resize(10, 4);
        assert_eq!(s.take_render_damage(), crate::screen::RowDamage::Full);
    }

    #[test]
    fn cursor_rows_are_always_built() {
        let moves: Vec<String> = (1..=6).map(|r| format!("\x1b[{r};{}H", r + 2)).collect();
        let mut script: Vec<&[u8]> = vec![b"\x1b[41m  red \x1b[44m blue\x1b[0m\r\n\x1b[42mgreen\x1b[0m cursor\r\nthree\r\nfour\r\nfive\r\nsix"];
        script.extend(moves.iter().map(|m| m.as_bytes()));
        // Smart color from chunk 4 on, a fading cursor from chunk 6 on.
        both_ways(30, 6, &script, |_, cfg, i| {
            cfg.look.smart = (i >= 4).then_some((0.5, 0.5));
            cfg.look.alpha = if i >= 6 { 0.5 } else { 1.0 };
        });
    }

    #[test]
    fn image_rows_are_always_built() {
        let more: Vec<String> = (0..12).map(|n| format!("text below the picture {n}\r\n")).collect();
        let mut script: Vec<&[u8]> = vec![b"text above\r\n", b""];
        script.extend(more.iter().map(|l| l.as_bytes()));
        both_ways(30, 6, &script, |s, _, i| {
            if i == 1 {
                let img = crate::images::Image { width_px: 20, height_px: 20, cols: 3, rows: 2, frames: vec![crate::images::Frame { rgba: std::sync::Arc::new(vec![9; 20 * 20 * 4]), delay_ms: 0 }], broken: false, keep_aspect: false, uid: 0, filename: None, paused: None };
                s.place_image(img, true);
            }
        });
    }

    #[test]
    fn kitty_diacritics_are_sorted() {
        assert!(KITTY_DIACRITICS.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn placeholders_refresh_when_image_info_arrives() {
        // A row holding placeholder cells before image info arrives must refresh when the image
        // info is added later, with RowCache enabled (`both_ways`).
        let mut px = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..16 {
            px.extend_from_slice(&[0, 200, 100, 255]);
        }
        let ph = "\x1b[38;2;0;0;1m\u{10EEEE}\u{0305}\u{0305}\u{10EEEE}\u{0305}\u{030D}\x1b[0m".as_bytes();
        let script: Vec<&[u8]> = vec![ph, b"", b""];
        let spans = std::cell::RefCell::new(Vec::new());
        both_ways(20, 4, &script, |s, _, i| {
            if i == 1 {
                s.set_cell_px(10, 20);
                s.kitty(format!("a=T,U=1,f=32,s=4,v=4,i=1,c=2,r=1;{}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &px)).as_bytes());
                let mut f = Frame::default();
                pane_with(&mut f, s, Rect { x: 0.0, y: 0.0, w: 200.0, h: 80.0 }, (10.0, 20.0), false, &CursorLook::shown(false), &Default::default(), None, crate::render::DEFAULT_FACE, None);
                *spans.borrow_mut() = f.images.iter().map(|q| (q.rect.x, q.rect.w)).collect();
            }
        });
        assert_eq!(*spans.borrow(), vec![(0.0, 20.0)], "contiguous placeholder cells must batch across cols 0..1 once image info arrives");

        // An inline image Tile whose info is missing draws a brown placeholder, and refreshes to
        // the real image once image info arrives in `images.by_id`.
        let mut s = Screen::new(20, 4);
        s.term_mut().grid_mut()[alacritty_terminal::index::Line(0)][alacritty_terminal::index::Column(0)].set_image(Some(alacritty_terminal::term::cell::Tile { image: 42, x: 0, y: 0 }));
        let mut f1 = Frame::default();
        let mut cache = crate::scene_rows::RowCache::default();
        let rect = Rect { x: 0.0, y: 0.0, w: 200.0, h: 80.0 };
        let look = CursorLook::shown(false);
        pane_with(&mut f1, &s, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, Some(&mut cache));
        assert!(f1.images.is_empty());
        assert!(f1.quads.iter().any(|q| q.color == rgba(rgb(0x99, 0x66, 0x33), 1.0)), "missing image info draws brown placeholder");
        s.images.by_id.insert(42, crate::images::Image { width_px: 10, height_px: 20, cols: 1, rows: 1, frames: vec![crate::images::Frame { rgba: std::sync::Arc::new(vec![9; 10 * 20 * 4]), delay_ms: 0 }], broken: false, keep_aspect: false, uid: 99, filename: None, paused: None });
        let mut f2 = Frame::default();
        pane_with(&mut f2, &s, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, Some(&mut cache));
        assert_eq!(f2.images.len(), 1, "placeholder refreshes to real image once info arrives");
        assert!(!f2.quads.iter().any(|q| q.color == rgba(rgb(0x99, 0x66, 0x33), 1.0)), "brown placeholder is gone");
    }

    #[test]
    fn contiguous_aligned_kitty_placeholders_batch_into_one_quad() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        // 30x40 image placed in a 3x2 grid (30x40 pixels at 10x20 per cell): exact fit, zero padding.
        let px = vec![200u8; 30 * 40 * 4];
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &px);
        let reply = s.kitty(format!("a=T,U=1,f=32,s=30,v=40,i=1,c=3,r=2;{b64}").as_bytes());
        let _ = reply;
        // Write 3x2 grid of contiguous aligned Kitty Unicode placeholders (rows 0..1, cols 0..2).
        s.feed("\x1b[38;2;0;0;1m\u{10EEEE}\u{0305}\u{0305}\u{10EEEE}\u{0305}\u{030D}\u{10EEEE}\u{0305}\u{030E}\r\n\u{10EEEE}\u{030D}\u{0305}\u{10EEEE}\u{030D}\u{030D}\u{10EEEE}\u{030D}\u{030E}\x1b[0m".as_bytes());
        let mut f = Frame::default();
        let rect = Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
        let look = CursorLook::shown(false);
        pane_with(&mut f, &s, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f.images.len(), 1, "3x2 contiguous placeholder grid must batch into 1 quad, got {:?}", f.images.iter().map(|q| q.rect).collect::<Vec<_>>());
        assert_eq!(f.images[0].rect, Rect { x: 0.0, y: 0.0, w: 30.0, h: 40.0 });
        assert_eq!(f.images[0].uv, [0.0, 0.0, 1.0, 1.0]);

        // A non-contiguous gap on row 0 (col 0, space at col 1, col 2) splits into separate quads.
        let mut s_gap = Screen::new(20, 6);
        s_gap.set_cell_px(10, 20);
        s_gap.kitty(format!("a=T,U=1,f=32,s=30,v=40,i=1,c=3,r=2;{b64}").as_bytes());
        s_gap.feed("\x1b[38;2;0;0;1m\u{10EEEE}\u{0305}\u{0305}\x1b[0m \x1b[38;2;0;0;1m\u{10EEEE}\u{0305}\u{030E}\r\n\u{10EEEE}\u{030D}\u{0305}\u{10EEEE}\u{030D}\u{030D}\u{10EEEE}\u{030D}\u{030E}\x1b[0m".as_bytes());
        let mut f_gap = Frame::default();
        pane_with(&mut f_gap, &s_gap, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f_gap.images.len(), 3, "gap on row 0 must split row 0 into 2 quads plus 1 on row 1");
    }

    #[test]
    fn negative_z_draws_under_text() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let px_a: Vec<u8> = [255, 0, 0, 255].repeat(10 * 20);
        let px_b: Vec<u8> = [0, 255, 0, 255].repeat(10 * 20);
        let b64_a = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &px_a);
        let b64_b = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &px_b);

        // Text written before and after a z=-1 image must both survive alongside the image,
        // and z below -1_073_741_824 lands in images_below.
        s.feed(b"AB");
        s.feed(b"\x1b[1;1H");
        s.kitty(format!("a=T,f=32,s=10,v=20,i=1,z=-1,C=1,q=2;{b64_a}").as_bytes());
        s.feed(b"\x1b[2;1H");
        s.kitty(format!("a=T,f=32,s=10,v=20,i=2,z=-1,C=1,q=2;{b64_b}").as_bytes());
        s.kitty(b"a=p,i=1,p=9,z=-1073741825,C=1,q=2");
        s.feed(b"CD");

        let mut f = Frame::default();
        pane_with(&mut f, &s, Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 }, (10.0, 20.0), false, &CursorLook::shown(false), &Default::default(), None, crate::render::DEFAULT_FACE, None);
        let text: String = f.rows.iter().flat_map(|r| r.spans.iter().map(|sp| sp.text.as_str())).collect();
        assert!(text.contains("AB") && text.contains("CD"), "z=-1 images must preserve text on same cells, got {text:?}");
        assert_eq!(f.images.len(), 2, "negative z=-1 images draw in the under-text image layer");
        assert_eq!(f.images_below.len(), 1, "z < i32::MIN/2 draws in images_below");
    }

    #[test]
    fn z_orders_overlapping_images() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let b64 = |rgba: [u8; 4]| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &rgba.repeat(20 * 40));
        // Transmit in order 10, 5, 20.
        s.kitty(format!("a=t,f=32,s=20,v=40,i=10,q=2;{}", b64([10, 0, 0, 255])).as_bytes());
        s.kitty(format!("a=t,f=32,s=20,v=40,i=5,q=2;{}", b64([5, 0, 0, 255])).as_bytes());
        s.kitty(format!("a=t,f=32,s=20,v=40,i=20,q=2;{}", b64([20, 0, 0, 255])).as_bytes());

        // Overlapping negative-z placements at (0,0): i=20 put before i=10, but i=10 was transmitted first.
        s.feed(b"\x1b[1;1H");
        s.kitty(b"a=p,i=20,p=1,c=2,r=2,z=-1,C=1,q=2");
        s.kitty(b"a=p,i=10,p=1,c=2,r=2,z=-1,C=1,q=2");
        s.kitty(b"a=p,i=5,p=1,c=2,r=2,z=-2,C=1,q=2");

        let mut f = Frame::default();
        pane_with(&mut f, &s, Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 }, (10.0, 20.0), false, &CursorLook::shown(false), &Default::default(), None, crate::render::DEFAULT_FACE, None);
        let order: Vec<u8> = f.images.iter().map(|q| q.pixels[0]).collect();
        assert_eq!(order, vec![5, 10, 20], "overlapping images must all draw in (z, image_seq) bottom-to-top order");

        // d=z removes only the matching z-index placements.
        s.kitty(b"a=d,d=z,z=-2,q=2");
        let mut f2 = Frame::default();
        pane_with(&mut f2, &s, Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 }, (10.0, 20.0), false, &CursorLook::shown(false), &Default::default(), None, crate::render::DEFAULT_FACE, None);
        let order2: Vec<u8> = f2.images.iter().map(|q| q.pixels[0]).collect();
        assert_eq!(order2, vec![10, 20]);
    }

    #[test]
    fn x_y_pixel_offsets_shift_the_image() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &[1, 2, 3, 255].repeat(20 * 40));
        s.kitty(format!("a=t,f=32,s=20,v=40,i=1,q=2;{b64}").as_bytes());
        s.feed(b"\x1b[2;2H");
        s.kitty(b"a=p,i=1,p=1,X=4,Y=7,C=1,q=2");
        // Clamped offset (X=99, Y=99 -> 9, 19) on child placement relative to parent at (1,1).
        s.kitty(b"a=p,i=1,p=2,P=1,Q=1,H=2,V=1,X=99,Y=99,q=2");

        let mut f = Frame::default();
        pane_with(&mut f, &s, Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 }, (10.0, 20.0), false, &CursorLook::shown(false), &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f.images_over.len(), 2);
        assert_eq!(f.images_over[0].rect, Rect { x: 14.0, y: 27.0, w: 20.0, h: 40.0 });
        assert_eq!(f.images_over[1].rect, Rect { x: 39.0, y: 59.0, w: 20.0, h: 40.0 });
    }

    #[test]
    fn placeholder_diacritics_parse_per_upstream() {
        use alacritty_terminal::term::cell::Cell;
        // Pos 0 is non-diacritic U+0301 -> row=None (defaults to 0 on run start);
        // pos 1 is U+030D -> col=1; pos 2 is U+0305 -> msb=0.
        let mut c1 = Cell { c: '\u{10EEEE}', fg: alacritty_terminal::vte::ansi::Color::Spec(Rgb { r: 0, g: 0, b: 7 }), ..Cell::default() };
        c1.push_zerowidth('\u{0301}');
        c1.push_zerowidth('\u{030D}');
        c1.push_zerowidth('\u{0305}');
        let mut state = KittyPlaceholderState::default();
        assert_eq!(decode_kitty_placeholder(&c1, &mut state), Some((1, 0, 7, 0)));

        // Non-BMP diacritics: U+10A0F = 283, U+1D244 = 296.
        let mut c2 = Cell { c: '\u{10EEEE}', fg: alacritty_terminal::vte::ansi::Color::Spec(Rgb { r: 0, g: 0, b: 9 }), ..Cell::default() };
        c2.push_zerowidth('\u{10A0F}');
        c2.push_zerowidth('\u{1D244}');
        let mut state2 = KittyPlaceholderState::default();
        assert_eq!(decode_kitty_placeholder(&c2, &mut state2), Some((296, 283, 9, 0)));

        // Bare U+10EEEE starting a run takes row=0, col=0, msb=0, and adjacent cell continues col=1.
        let c3 = Cell { c: '\u{10EEEE}', fg: alacritty_terminal::vte::ansi::Color::Spec(Rgb { r: 0, g: 0, b: 3 }), ..Cell::default() };
        let mut state3 = KittyPlaceholderState::default();
        assert_eq!(decode_kitty_placeholder_at(&c3, 4, &mut state3), Some((0, 0, 3, 0)));
        assert_eq!(decode_kitty_placeholder_at(&c3, 5, &mut state3), Some((1, 0, 3, 0)));

        // Relative placement to U=1 draws from visible placeholder anchor, and disappears without it.
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &[5, 6, 7, 255].repeat(10 * 20));
        s.kitty(format!("a=t,f=32,s=10,v=20,i=1,q=2;{b64}").as_bytes());
        s.kitty(b"a=p,i=1,p=1,U=1,c=1,r=1,q=2");
        s.kitty(b"a=p,i=1,p=2,P=1,Q=1,H=2,V=1,q=2");
        let mut f_no_ph = Frame::default();
        pane_with(&mut f_no_ph, &s, Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 }, (10.0, 20.0), false, &CursorLook::shown(false), &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert!(f_no_ph.images_over.is_empty(), "relative to virtual draws nothing without visible placeholders");
        s.feed("\x1b[2;3H\x1b[38;2;0;0;1m\u{10EEEE}\x1b[0m".as_bytes());
        let mut f_with_ph = Frame::default();
        pane_with(&mut f_with_ph, &s, Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 }, (10.0, 20.0), false, &CursorLook::shown(false), &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f_with_ph.images.len(), 1);
        assert_eq!(f_with_ph.images_over.len(), 1);
        assert_eq!(f_with_ph.images_over[0].rect, Rect { x: 40.0, y: 40.0, w: 10.0, h: 20.0 });
    }

    #[test]
    fn cut_out_clips_images_over() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &[9u8, 8, 7, 255].repeat(40 * 40));
        s.kitty(format!("a=T,f=32,s=40,v=40,i=1,z=0,C=1,q=2;{b64}").as_bytes());
        let mut f = Frame::default();
        pane_with(&mut f, &s, Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 }, (10.0, 20.0), false, &CursorLook::shown(false), &Default::default(), None, crate::render::DEFAULT_FACE, None);
        assert_eq!(f.images_over.len(), 1);
        // Cut a vertical popup strip covering x in 10..30 across the 40x40 image -> split into left & right strips.
        cut_out(&mut f, Rect { x: 10.0, y: 0.0, w: 20.0, h: 40.0 }, 20.0);
        assert_eq!(f.images_over.len(), 2);
        assert_eq!(f.images_over[0].rect, Rect { x: 0.0, y: 0.0, w: 10.0, h: 40.0 });
        assert_eq!(f.images_over[1].rect, Rect { x: 30.0, y: 0.0, w: 10.0, h: 40.0 });
    }

    /// The find bar, the paste view and a toast clear every image layer under their box, as they clear
    /// the text: a default (z=0) kitty picture at the pane's top right must not draw over the bar.
    #[test]
    fn surfaces_over_the_pane_cut_every_image_layer() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(10, 20);
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &[9u8, 8, 7, 255].repeat(200 * 120));
        s.kitty(format!("a=T,f=32,s=200,v=120,i=1,C=1,q=2;{b64}").as_bytes());
        let pane = Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
        let draw = || {
            let mut f = Frame::default();
            pane_with(&mut f, &s, pane, (10.0, 20.0), false, &CursorLook::shown(false), &Default::default(), None, crate::render::DEFAULT_FACE, None);
            assert_eq!(f.images_over.len(), 1, "a z=0 picture is drawn over the text");
            f.images.push(f.images_over[0].clone());
            f.images_below.push(f.images_over[0].clone());
            f
        };
        let covers = |f: &Frame, r: Rect| {
            [&f.images, &f.images_below, &f.images_over]
                .iter()
                .flat_map(|l| l.iter())
                .any(|q| q.rect.x < r.x + r.w && q.rect.x + q.rect.w > r.x && q.rect.y < r.y + r.h && q.rect.y + q.rect.h > r.y)
        };
        let mut f = draw();
        let n = f.quads.len();
        find_bar(&mut f, &FindBar { query: "abc", count: "2/5", mode: "Smart Case", error: false, notice: None, progress: None, selection: rgb(0, 0, 0) }, pane, (10.0, 20.0));
        let bar = f.quads[n].rect;
        assert!(!covers(&f, bar), "an image draws over the find bar");
        assert!(!f.images_over.is_empty(), "the rest of the picture stays");
        let mut f = draw();
        let r = toast(&mut f, "Copied", pane, (10.0, 20.0), true);
        assert!(!covers(&f, r), "an image draws over the toast");
        let mut f = draw();
        let r = Rect { x: 20.0, y: 0.0, w: 80.0, h: 30.0 };
        cut_rows_from(&mut f, r, 20.0);
        assert!(!covers(&f, r), "cut_rows_from leaves an image under the box");
    }

    #[test]
    fn context_change_rebuilds_every_row() {
        // Six different rows, so no row can be served from another row of the same frame.
        let rows: &[u8] = b"one\r\ntwo \x1b[31mred\x1b[0m\r\nthree\r\nfour\r\nfive\r\nsix";
        let script: Vec<&[u8]> = vec![rows, b"", b"", b"", b"", b"", b""];
        let served = both_ways(30, 6, &script, |s, cfg, i| match i {
            // A program's palette change lands on the screen's palette.
            1 => s.palette.ansi[1] = rgb(0, 255, 0),
            2 => cfg.cell = (11.0, 21.0),
            3 => cfg.face = 7,
            4 => cfg.draw.custom_boxes = false,
            5 => cfg.rect.x = 9.0,
            6 => cfg.look.boost = 0.5,
            _ => {}
        });
        assert_eq!(served[0], 0);
        for (i, n) in served.iter().enumerate().skip(1) {
            assert_eq!(*n, 0, "chunk {i} changed the context, so no row may be served");
        }
    }

    #[test]
    fn strokes_snap_the_same_on_a_fractional_pane_top() {
        let script: Vec<&[u8]> = vec![b"\x1b[4munder\x1b[0m line\r\n\x1b[9mstruck\x1b[0m line\r\n\x1b[4;9mboth\x1b[0m\r\n\x1b[4:3mcurly\x1b[0m\r\nplain\r\nlast", b"\r\nmore", b""];
        // Half a pixel, then a quarter, then back to a whole pixel, between frames.
        let served = both_ways(30, 6, &script, |_, cfg, i| cfg.rect.y = [6.5, 6.25, 6.0][i]);
        assert_eq!(served[1], 0, "a row is not reused at another fraction");
    }

    #[test]
    fn a_pane_without_the_setting_never_serves_a_row() {
        let mut s = Screen::new(30, 6);
        s.feed(TEXT);
        let cfg = Cfg::new();
        let mut cache = RowCache::new();
        draw(&s, &cfg, false, Some(&mut cache));
        draw(&s, &cfg, false, Some(&mut cache));
        assert_eq!((cache.hits(), cache.len()), (0, 0));
        draw(&s, &cfg, true, Some(&mut cache));
        draw(&s, &cfg, true, Some(&mut cache));
        assert!(cache.hits() >= 3, "{}", cache.hits());
    }

    #[test]
    fn wide_bidi_and_box_drawing_rows_match() {
        let cjk = "ascii \u{4e2d}\u{6587}\u{5b57} wide\r\n\u{ff21}\u{ff22}x\u{1f600}y\r\nab \u{5d0}\u{5d1}\u{5d2} cd\r\n\u{627}\u{644}\u{639}\u{631}\u{628}\u{64a}\u{629} end";
        both_ways(30, 5, &[cjk.as_bytes(), b"\r\nmore"], |_, _, _| {});
        let boxes = "\u{250c}\u{2500}\u{2500}\u{252c}\u{2500}\u{2510}\r\n\u{2502}ab\u{2502}cd\u{2502}\r\n\u{2514}\u{2500}\u{2500}\u{2534}\u{2500}\u{2518}\r\n\u{e0b0}\u{e0b2}\u{e0b4} \u{2588}\u{2591}\u{2592}";
        both_ways(30, 6, &[boxes.as_bytes(), b"\r\nx"], |_, cfg, i| cfg.draw.powerline = i == 1);
    }

    /// `clear` (ESC[H ESC[2J ESC[3J) on a full screen, then styled output and a zsh prompt: every
    /// step through the cache must equal a full build.
    #[test]
    fn clear_then_output_matches_with_reuse() {
        let fill: String = (0..60).map(|n| format!("old line {n} with text\r\n")).collect();
        let prompt = "admin@Manageds-Virtual-Machine ~ % ";
        let sp = format!("\x1b[7m%\x1b[27m{}\r \r\x1b[K", " ".repeat(79));
        let script: Vec<&[u8]> = vec![
            fill.as_bytes(),
            prompt.as_bytes(),
            b"clear\r\n",
            b"\x1b[H\x1b[2J",
            b"\x1b[3J",
            b"\x1b[4mUNDER\x1b[0m \x1b[9mSTRIKE\x1b[0m done\r\n",
            sp.as_bytes(),
            prompt.as_bytes(),
            b"",
            b"x",
        ];
        both_ways(80, 40, &script, |_, _, _| {});
        // The same, all in one chunk after the fill (one frame sees the whole change).
        let all = format!("\x1b[H\x1b[2J\x1b[3J\x1b[4mUNDER\x1b[0m \x1b[9mSTRIKE\x1b[0m done\r\n{sp}{prompt}");
        both_ways(80, 40, &[fill.as_bytes(), prompt.as_bytes(), all.as_bytes(), b""], |_, _, _| {});
    }

    #[test]
    fn the_tmux_agent_layouts_match_with_reuse() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tmux-agents/");
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".raw").map(String::from)).collect();
        names.sort();
        assert_eq!(names.len(), 35);
        for name in &names {
            let panes = std::fs::read_to_string(format!("{dir}{name}.panes")).unwrap();
            let (mut cols, mut rows) = (0, 0);
            for l in panes.lines() {
                let n: Vec<usize> = l.split(' ').map(|w| w.parse().unwrap()).collect();
                cols = cols.max(n[1] + n[3]);
                rows = rows.max(n[2] + n[4]);
            }
            let raw = std::fs::read(format!("{dir}{name}.raw")).unwrap();
            both_ways(cols, rows + 1, &[&raw], |_, _, _| {});
        }
    }
}

/// The effects stay in the selected split pane (tmux, or Termurion's own panes).
#[cfg(test)]
mod pane_clip_tests {
    use super::*;

    const RECT: crate::layout::Rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };

    fn fx_with(s: &crate::screen::Screen, rect: crate::layout::Rect, fx_clip: Option<[f32; 4]>) -> FxPane {
        let draw = DrawPrefs { fx_cursor: Some(crate::palette::rgb(255, 0, 0)), fx_clip, ..Default::default() };
        let mut frame = Frame::default();
        pane_with(&mut frame, s, rect, (10.0, 20.0), true, &crate::cursor_look::CursorLook::shown(true), &draw, None, crate::render::DEFAULT_FACE, None);
        frame.fx.expect("an fx pane")
    }

    /// An 80x30 screen as tmux leaves it: the alternate screen, `across` by `down` panes, a
    /// shell prompt in each, the cursor in pane (`col`, `row`).
    fn grid(across: usize, down: usize, at: (usize, usize)) -> crate::screen::Screen {
        let mut s = crate::screen::Screen::new(80, 30);
        let (pw, ph) = (80 / across, 30 / down);
        let mut o = String::from("\x1b[?1049h\x1b[2J");
        for r in 0..30 {
            let border_row = r % ph == ph - 1 && r / ph + 1 < down;
            for c in 0..80 {
                let wall = c % pw == pw - 1 && c / pw + 1 < across;
                let g = match (border_row, wall) {
                    (true, true) => Some('\u{253c}'),
                    (true, false) => Some('\u{2500}'),
                    (false, true) => Some('\u{2502}'),
                    _ => None,
                };
                if let Some(g) = g {
                    o += &format!("\x1b[{};{}H{g}", r + 1, c + 1);
                }
            }
        }
        for py in 0..down {
            for px in 0..across {
                o += &format!("\x1b[{};{}H$ ", py * ph + 1, px * pw + 1);
            }
        }
        o += &format!("\x1b[{};{}H", at.1 * ph + 1, at.0 * pw + 3);
        s.feed(o.as_bytes());
        s
    }

    fn holds(c: [f32; 4], x: f32, y: f32) -> bool {
        x >= c[0] && x < c[2] && y >= c[1] && y < c[3]
    }

    /// Every pane's clip holds its own cursor cell, and no cell of another pane.
    fn each_pane_has_its_own(across: usize, down: usize) {
        let (pw, ph) = (80 / across, 30 / down);
        for at in (0..down).flat_map(|y| (0..across).map(move |x| (x, y))) {
            let c = fx_with(&grid(across, down, at), RECT, None).clip.unwrap_or_else(|| panic!("{across}x{down} {at:?}: no clip"));
            for other in (0..down).flat_map(|y| (0..across).map(move |x| (x, y))) {
                // Text cells only: the dividers belong to no pane.
                let (w, h) = (pw - usize::from(other.0 + 1 < across), ph - usize::from(other.1 + 1 < down));
                for (col, row) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1), (2, 0)] {
                    let (x, y) = (((other.0 * pw + col) as f32 + 0.5) * 10.0, ((other.1 * ph + row) as f32 + 0.5) * 20.0);
                    assert_eq!(holds(c, x, y), other == at, "{across}x{down}: cursor in {at:?}, cell {x} {y} of {other:?}, clip {c:?}");
                }
            }
        }
    }

    #[test]
    fn pane_clip_two_side_by_side() {
        each_pane_has_its_own(2, 1);
    }

    #[test]
    fn pane_clip_two_stacked() {
        each_pane_has_its_own(1, 2);
    }

    #[test]
    fn pane_clip_twenty_panes() {
        each_pane_has_its_own(5, 3);
        each_pane_has_its_own(4, 5);
    }

    #[test]
    fn pane_clip_keeps_claude_codes_box_lines_inside_its_pane() {
        let mut s = crate::screen::Screen::new(80, 30);
        let line = "\u{2500}".repeat(80);
        // Two tmux panes, stacked: the border at row 15, Claude's box at rows 9 to 11 above it.
        s.feed(format!("\x1b[?1049h\x1b[2J\x1b[9;1H{line}\x1b[10;1H\u{276f} hi\x1b[11;1H{line}\x1b[15;1H{line}\x1b[16;1H$ \x1b[10;5H").as_bytes());
        let c = fx_with(&s, RECT, None).clip.expect("a split");
        assert!(c[1] <= 0.0 && c[3] >= 14.0 * 20.0 && c[3] <= 15.0 * 20.0, "the box is not the pane: {c:?}");
    }

    #[test]
    fn pane_clip_leaves_a_screen_without_a_split_alone() {
        let line = "\u{2500}".repeat(80);
        // tmux with one pane and its status line.
        let mut s = crate::screen::Screen::new(80, 30);
        s.feed(format!("\x1b[?1049h\x1b[2J\x1b[1;1H$ \x1b[30;1H\x1b[42m{}\x1b[0m\x1b[1;3H", " ".repeat(80)).as_bytes());
        assert_eq!(fx_with(&s, RECT, None).clip, None);
        // No multiplexer: a rule in the output is no border.
        let mut s = crate::screen::Screen::new(80, 30);
        s.feed(format!("\x1b[2J\x1b[5;1H{line}\x1b[8;1H$ ").as_bytes());
        assert_eq!(fx_with(&s, RECT, None).clip, None);
    }

    #[test]
    fn pane_clip_stops_at_the_tmux_status_line() {
        let mut s = grid(2, 1, (1, 0));
        s.feed(format!("\x1b[30;1H\x1b[42m{}\x1b[0m\x1b[1;43H", " ".repeat(80)).as_bytes());
        let c = fx_with(&s, RECT, None).clip.expect("a split");
        assert_eq!((c[0], c[3]), (400.0, 580.0), "{c:?}");
    }

    /// tmux -CC and Termurion's own splits: each pane is its own screen, its rectangle the clip.
    #[test]
    fn pane_clip_is_the_split_panes_rectangle() {
        let mut s = crate::screen::Screen::new(40, 30);
        s.feed(b"$ ");
        let rect = crate::layout::Rect { x: 400.0, y: 0.0, w: 400.0, h: 600.0 };
        assert_eq!(fx_with(&s, rect, Some([400.0, 0.0, 800.0, 600.0])).clip, Some([400.0, 0.0, 800.0, 600.0]));
        // Both at once: tmux inside a Termurion split.
        let c = fx_with(&grid(2, 1, (0, 0)), RECT, Some([0.0, 0.0, 800.0, 500.0])).clip.expect("a split");
        assert_eq!(c, [0.0, 0.0, 390.0, 500.0]);
    }

    /// The 35 recorded tmux layouts of agents, with tmux's own pane table: the clip holds no
    /// cell of another pane, the cursor's cell and the lines of its input box.
    #[test]
    fn pane_clip_matches_tmux_on_the_recorded_layouts() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tmux-agents/");
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".raw").map(String::from)).collect();
        names.sort();
        assert_eq!(names.len(), 35);
        let mut bad = Vec::new();
        for name in &names {
            // index, left, top, width, height, ...
            let panes: Vec<[usize; 4]> = std::fs::read_to_string(format!("{dir}{name}.panes")).unwrap().lines().map(|l| {
                let n: Vec<usize> = l.split(' ').map(|w| w.parse().unwrap()).collect();
                [n[1], n[2], n[3], n[4]]
            }).collect();
            let cols = panes.iter().map(|p| p[0] + p[2]).max().unwrap();
            let rows = panes.iter().map(|p| p[1] + p[3]).max().unwrap();
            let mut s = crate::screen::Screen::new(cols, rows + 1);
            s.feed(&std::fs::read(format!("{dir}{name}.raw")).unwrap());
            let fx = fx_with(&s, RECT, None);
            let (row, col, _) = effects_cursor(&s, &FxRules::default()).expect("a cursor");
            let own = *panes.iter().find(|p| col >= p[0] && col < p[0] + p[2] && row >= p[1] && row < p[1] + p[3]).expect("the cursor's pane");
            let Some(clip) = fx.clip else {
                bad.push(format!("{name}: no clip"));
                continue;
            };
            let at = |c: usize, r: usize| holds(clip, (c as f32 + 0.5) * 10.0, (r as f32 + 0.5) * 20.0);
            for other in panes.iter().filter(|&&p| p != own) {
                if (other[1]..other[1] + other[3]).any(|r| (other[0]..other[0] + other[2]).any(|c| at(c, r))) {
                    bad.push(format!("{name}: clip {clip:?} reaches pane {other:?}, cursor's is {own:?}"));
                }
            }
            if !at(col, row) {
                bad.push(format!("{name}: the cursor is outside {clip:?}"));
            }
            // A line's value is its row's middle.
            if let Some(b) = fx.input_box.filter(|b| b.kind == BoxKind::Lines)
                && !(b.top >= clip[1] && b.bottom < clip[3])
            {
                bad.push(format!("{name}: box lines {} {} outside {clip:?}", b.top, b.bottom));
            }
            let whole = (own[1]..own[1] + own[3]).all(|r| at(own[0], r) && at(own[0] + own[2] - 1, r));
            if !whole {
                eprintln!("{name}: clip {clip:?} is inside pane {own:?} (a rule in its output)");
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// Real tmux 3.4 client output with titled borders (`pane-border-status`), with tmux's pane
    /// table: the clip holds all of the cursor's pane and no cell of another.
    #[test]
    fn pane_clip_stops_at_titled_tmux_borders() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tmux-titled/");
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".raw").map(String::from)).collect();
        names.sort();
        assert_eq!(names.len(), 24);
        let mut bad = Vec::new();
        for name in &names {
            // index, left, top, width, height, active
            let panes: Vec<Vec<usize>> = std::fs::read_to_string(format!("{dir}{name}.panes")).unwrap().lines().map(|l| l.split(' ').map(|w| w.parse().unwrap()).collect()).collect();
            let own = panes.iter().find(|p| p[5] == 1).expect("an active pane");
            let mut s = crate::screen::Screen::new(80, 30);
            s.feed(&std::fs::read(format!("{dir}{name}.raw")).unwrap());
            assert_eq!(cursor_cell(&s).map(|(r, c, _)| (r, c)), Some((own[2], own[1] + 2)), "{name}: tmux's cursor, after the prompt");
            let Some(clip) = fx_with(&s, RECT, None).clip else {
                bad.push(format!("{name}: no clip"));
                continue;
            };
            let at = |c: usize, r: usize| holds(clip, (c as f32 + 0.5) * 10.0, (r as f32 + 0.5) * 20.0);
            for p in &panes {
                let cells = (p[2]..p[2] + p[4]).flat_map(|r| (p[1]..p[1] + p[3]).map(move |c| (c, r)));
                let inside = cells.filter(|&(c, r)| at(c, r)).count();
                let want = if p[5] == 1 { p[3] * p[4] } else { 0 };
                if inside != want {
                    bad.push(format!("{name}: {inside} cells of pane {} in {clip:?}, want {want}", p[0]));
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// A pane two rows high between two borders is no input box: its borders join a junction.
    #[test]
    fn pane_clip_keeps_a_short_side_pane_to_its_borders() {
        let mut s = crate::screen::Screen::new(80, 30);
        let line = "\u{2500}".repeat(39);
        let walls: String = (1..=30).map(|r| format!("\x1b[{r};40H\u{2502}")).collect();
        s.feed(format!("\x1b[?1049h\x1b[2J{walls}\x1b[11;1H{line}\u{2524}\x1b[14;1H{line}\u{2524}\x1b[13;1Houtput\x1b[12;1H$ ").as_bytes());
        let c = fx_with(&s, RECT, None).clip.expect("a split");
        assert_eq!((c[1], c[3]), (200.0, 280.0), "{c:?}");
    }

    /// A full-screen program's own rules are no tmux borders: a frame's rule joins the frame at
    /// the screen's edges, and a captioned rule has no titled first or last row to go with it.
    #[test]
    fn pane_clip_ignores_a_programs_own_rules() {
        let line = "\u{2500}".repeat(78);
        let framed = format!("\x1b[1;1H\u{250c}{line}\u{2510}\x1b[10;1H\u{251c}{line}\u{2524}\x1b[30;1H\u{2514}{line}\u{2518}\x1b[5;3H");
        let captioned = format!("\x1b[10;1H\u{2500}\u{2500} Section {}\x1b[5;3H", "\u{2500}".repeat(69));
        for o in [framed, captioned] {
            let mut s = crate::screen::Screen::new(80, 30);
            s.feed(format!("\x1b[?1049h\x1b[2J{o}").as_bytes());
            assert_eq!(fx_with(&s, RECT, None).clip, None, "{o:?}");
        }
    }

    /// R-T13a: under a program known not to be a multiplexer (vim, less), a bare rule across the
    /// whole alternate screen is its own, not a stacked tmux border.
    #[test]
    fn pane_clip_ignores_a_bare_rule_under_a_known_program() {
        let line = "\u{2500}".repeat(80);
        let mut s = crate::screen::Screen::new(80, 30);
        s.feed(format!("\x1b[?1049h\x1b[2J\x1b[10;1H{line}\x1b[5;3H").as_bytes());
        let with = |mux_maybe| {
            let draw = DrawPrefs { fx_cursor: Some(crate::palette::rgb(255, 0, 0)), mux_maybe, ..Default::default() };
            let mut frame = Frame::default();
            pane_with(&mut frame, &s, RECT, (10.0, 20.0), true, &crate::cursor_look::CursorLook::shown(true), &draw, None, crate::render::DEFAULT_FACE, None);
            frame.fx.expect("an fx pane").clip
        };
        assert!(with(true).is_some(), "under tmux or ssh it still reads as a border");
        assert_eq!(with(false), None);
        // Review M4: vim's vertical split, a column of lines from the top to the status line.
        let mut v = crate::screen::Screen::new(80, 30);
        let mut o = String::from("\x1b[?1049h\x1b[2J");
        for r in 1..=30 {
            o += &format!("\x1b[{r};41H\u{2502}");
        }
        o += "\x1b[5;3H";
        v.feed(o.as_bytes());
        let draw = |mux_maybe| {
            let draw = DrawPrefs { fx_cursor: Some(crate::palette::rgb(255, 0, 0)), mux_maybe, ..Default::default() };
            let mut frame = Frame::default();
            pane_with(&mut frame, &v, RECT, (10.0, 20.0), true, &crate::cursor_look::CursorLook::shown(true), &draw, None, crate::render::DEFAULT_FACE, None);
            frame.fx.expect("an fx pane").clip
        };
        assert!(draw(true).is_some(), "under tmux a divider is a pane wall");
        assert_eq!(draw(false), None, "under vim it is vim's own split");
    }

    /// Hours into a run the clock's f32 steps are coarse: the wait after a jump is still past.
    #[test]
    fn pane_clip_switch_is_past_the_jump_settle_after_days() {
        for time in [40_000.0f32, 100_000.0, 200_000.0] {
            let mut u = crate::render_fx::Uniforms { time, time_cursor_change: time, resolution: [800.0, 600.0, 1.0], ..Default::default() };
            u.pane_clip = [0.0, 0.0, 390.0, 600.0];
            (u.current_cursor, u.previous_cursor) = ([420.0, 20.0, 10.0, 20.0], [20.0, 20.0, 10.0, 20.0]);
            u.enter_pane(Some([400.0, 0.0, 800.0, 600.0]));
            assert!(u.time - u.time_cursor_change >= 0.12, "at {time} s: {}", u.time - u.time_cursor_change);
        }
    }

    /// The uniforms after the cursor lands in `to` having been in `from`, as `fx_ui` fills them.
    fn switched(from: &FxPane, to: &FxPane, clock: &mut crate::render_fx::Clock, u: &mut crate::render_fx::Uniforms) {
        let t0 = std::time::Instant::now();
        for (i, p) in [from, from, to].into_iter().enumerate() {
            clock.frame(u, t0 + std::time::Duration::from_millis(500 * i as u64), (800, 600), p.cursor, true);
            u.enter_pane(p.clip);
        }
    }

    #[test]
    fn pane_clip_switch_strikes_from_the_new_cursor_at_once() {
        let pairs = [(2, 1, (0, 0), (1, 0)), (2, 1, (1, 0), (0, 0)), (1, 2, (0, 0), (0, 1)), (1, 2, (0, 1), (0, 0)), (5, 3, (4, 2), (0, 0)), (4, 5, (1, 1), (2, 3))];
        for (across, down, a, b) in pairs {
            let (from, to) = (fx_with(&grid(across, down, a), RECT, None), fx_with(&grid(across, down, b), RECT, None));
            let (mut clock, mut u) = Default::default();
            switched(&from, &to, &mut clock, &mut u);
            let (cur, prv, clip) = (u.current_cursor, u.previous_cursor, to.clip.unwrap());
            assert_eq!(u.pane_clip, clip);
            assert_eq!(prv[1], cur[1], "{a:?} to {b:?}: along the new cursor's row");
            assert!(prv[0] - cur[0] >= 8.0 * cur[2], "{a:?} to {b:?}: a jump back to the cursor, not typing: {prv:?} {cur:?}");
            assert!(u.time - u.time_cursor_change >= 0.12, "{a:?} to {b:?}: past the shaders' jump settle: {} {}", u.time, u.time_cursor_change);
        }
    }

    #[test]
    fn pane_clip_typing_and_jumps_inside_a_pane_are_left_as_they_were() {
        let mut s = grid(2, 1, (1, 0));
        let from = fx_with(&s, RECT, None);
        s.feed(b"abc");
        let to = fx_with(&s, RECT, None);
        let (mut clock, mut u) = Default::default();
        switched(&from, &to, &mut clock, &mut u);
        assert_eq!(u.previous_cursor[0], from.cursor.unwrap().rect[0]);
        assert_eq!(u.time, u.time_cursor_change);
    }
}
