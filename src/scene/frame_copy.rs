//! Parse While Drawing: the frame build holds the parse thread off every pane only while it
//! reads them. A pane's rows are the costly part of that read, so the build copies what they
//! need (`PaneCopy`, under the pane's lock) and leaves the pane's slot in the frame for later
//! (`Frame::defer`). The parse thread is let go, then the rows are built from the copies and
//! put in their slots (`Frame::settle`), so the frame is the one `pane_with` would have built.
//!
//! Anything that changes what the frame already holds (a popup cutting the text under it, a
//! backdrop under every quad) settles first, so it sees the rows where they belong.

use super::*;
use crate::scene_rows::RowCache;
use alacritty_terminal::term::cell::Cell;

/// A pane's visible rows and what its frame reads besides, copied while the pane is locked. The
/// pane keeps it (in its row cache) and refills it each frame: the buffers keep their room, so
/// a steady flood allocates nothing for it.
pub struct PaneCopy {
    rows: Vec<Vec<Cell>>,
    orders: Vec<Option<std::sync::Arc<crate::bidi::Order>>>,
    palette: crate::palette::Palette,
    term_selection: Option<alacritty_terminal::selection::Selection>,
    blink_allowed: bool,
    normalization: crate::encoding::Form,
    read: PaneRead,
    /// The pane's highlights for the frame (`keep_highlights`), when it has any.
    highlights: Option<KeptHighlights>,
    has_highlights: bool,
}

impl Default for PaneCopy {
    fn default() -> Self {
        PaneCopy { rows: Vec::new(), orders: Vec::new(), palette: crate::palette::Palette::default(), term_selection: None, blink_allowed: false, normalization: crate::encoding::Form::None, read: PaneRead::default(), highlights: None, has_highlights: false }
    }
}

/// `dst` becomes a copy of `src`, in the room it already has: `into` copies one item over an
/// old one (a tuple's own `clone_from` would allocate its string again).
fn refill<T: Clone>(dst: &mut Vec<T>, src: &[T], into: impl Fn(&mut T, &T)) {
    dst.truncate(src.len());
    let n = dst.len();
    for (d, s) in dst.iter_mut().zip(src) {
        into(d, s);
    }
    dst.extend_from_slice(&src[n..]);
}

impl PaneCopy {
    /// Copies what `pane_with(frame, screen, rect, cell, focused, look, draw, ..)` reads from
    /// `screen`. `key_cursor` is the highlights' (the key glyph replaces the cursor), and
    /// `fx_wanted` says this pane is the one the render plugins describe.
    #[allow(clippy::too_many_arguments)] // `pane_with`'s own pieces
    pub fn take(&mut self, screen: &Screen, rect: Rect, cell: (f32, f32), focused: bool, look: &CursorLook, draw: &DrawPrefs, key_cursor: bool, fx_wanted: bool) {
        let term = screen.term();
        self.palette.clone_from(&screen.palette);
        if let Some(preset) = draw.fx_cursor {
            self.palette.cursor = term.colors()[alacritty_terminal::vte::ansi::NamedColor::Cursor as usize].unwrap_or(preset);
        }
        self.read = read_pane(screen, &self.palette, rect, cell, focused, look, draw, key_cursor, fx_wanted, &mut self.orders);
        let live = Rows::Live(term.grid(), self.read.display_offset);
        self.rows.resize_with(self.read.lines, Vec::new);
        for (row, cells) in self.rows.iter_mut().enumerate() {
            cells.clear();
            cells.extend_from_slice(live.row(row));
        }
        self.term_selection.clone_from(&term.selection);
        self.blink_allowed = screen.blink_allowed;
        self.normalization = screen.normalization;
    }

    /// Keeps the pane's highlights for the deferred build, in the room the last frame's left.
    pub fn keep_highlights(&mut self, hl: Option<&Highlights>) {
        self.has_highlights = hl.is_some();
        let Some(h) = hl else { return };
        let Highlights { matches, color, hover, link, labels, notes, dim, key_cursor, bg_alpha, opaque_colors, text_blink_on, selections, command_region, shade, outline } = *h;
        let k = self.highlights.get_or_insert_with(|| KeptHighlights { matches: Vec::new(), color, hover, link, labels: Vec::new(), notes: Vec::new(), dim, key_cursor, bg_alpha, opaque_colors, text_blink_on, selections: Vec::new(), command_region, shade, outline });
        refill(&mut k.matches, matches, |d, s| *d = *s);
        refill(&mut k.labels, labels, |d, s| {
            d.0 = s.0;
            d.1.clone_from(&s.1);
        });
        refill(&mut k.notes, notes, |d, s| {
            d.0 = s.0;
            d.1.clone_from(&s.1);
        });
        refill(&mut k.selections, selections, Clone::clone_from);
        (k.color, k.hover, k.link, k.dim, k.key_cursor, k.bg_alpha, k.opaque_colors, k.text_blink_on, k.command_region, k.shade, k.outline) = (color, hover, link, dim, key_cursor, bg_alpha, opaque_colors, text_blink_on, command_region, shade, outline);
    }

    fn kept_highlights(&self) -> Option<Highlights<'_>> {
        self.highlights.as_ref().filter(|_| self.has_highlights).map(KeptHighlights::view)
    }

    fn src(&self) -> Src<'_> {
        Src { rows: Rows::Copy(&self.rows), images: None, kitty: None, alt_kitty: None, term_selection: self.term_selection.as_ref(), blink_allowed: self.blink_allowed, normalization: self.normalization, dropped: 0, primary_abs_base: 0, alt_screen: false }
    }

    /// The room of every buffer, for the test that the copy allocates nothing once warm.
    #[cfg(test)]
    fn room(&self) -> Vec<usize> {
        let mut r = vec![self.rows.capacity(), self.orders.capacity()];
        r.extend(self.rows.iter().map(Vec::capacity));
        if let Some(h) = &self.highlights {
            r.extend([h.matches.capacity(), h.labels.capacity(), h.notes.capacity(), h.selections.capacity()]);
            r.extend(h.labels.iter().map(|(_, l)| l.capacity()));
        }
        r
    }
}

/// Whether a visible cell of `screen` shows an inline image. A copy has no images, so such a
/// pane is drawn at once.
pub fn shows_images(screen: &Screen) -> bool {
    // No picture is stored, so no cell can show one (a flood scans nothing).
    if screen.images.by_id.is_empty()
        && screen.kitty.virtual_placements.is_empty()
        && screen.kitty.direct_placements.is_empty()
        && screen.alt_kitty.virtual_placements.is_empty()
        && screen.alt_kitty.direct_placements.is_empty()
    {
        return false;
    }
    if !screen.active_kitty().direct_placements.is_empty()
        || (!screen.alt_screen() && screen.alt_kitty.direct_placements.iter().any(|p| p.in_primary_history))
    {
        return true;
    }
    let term = screen.term();
    let rows = Rows::Live(term.grid(), term.grid().display_offset() as i32);
    (0..term.screen_lines()).any(|row| rows.row(row).iter().any(|c| c.image().is_some() || c.c == '\u{10EEEE}'))
}

/// `Highlights` that own their lists, so a deferred pane keeps them past the build.
#[derive(Clone, Debug)]
pub struct KeptHighlights {
    matches: Vec<crate::find::Match>,
    color: Rgb,
    hover: Option<crate::find::Match>,
    link: Rgb,
    labels: Vec<(crate::find::Pos, String)>,
    notes: Vec<(crate::find::Match, Option<String>)>,
    dim: crate::dim::Dim,
    key_cursor: bool,
    bg_alpha: f32,
    opaque_colors: bool,
    text_blink_on: bool,
    selections: Vec<crate::seltext::Sub>,
    command_region: Option<(usize, usize)>,
    shade: Option<[f32; 4]>,
    outline: [Rgb; 2],
}

#[cfg(test)]
impl Highlights<'_> {
    /// The same highlights, owning their lists.
    fn keep(&self) -> KeptHighlights {
        let Highlights { matches, color, hover, link, labels, notes, dim, key_cursor, bg_alpha, opaque_colors, text_blink_on, selections, command_region, shade, outline } = *self;
        KeptHighlights { matches: matches.to_vec(), color, hover, link, labels: labels.to_vec(), notes: notes.to_vec(), dim, key_cursor, bg_alpha, opaque_colors, text_blink_on, selections: selections.to_vec(), command_region, shade, outline }
    }
}

impl KeptHighlights {
    fn view(&self) -> Highlights<'_> {
        let KeptHighlights { matches, color, hover, link, labels, notes, dim, key_cursor, bg_alpha, opaque_colors, text_blink_on, selections, command_region, shade, outline } = self;
        Highlights { matches, color: *color, hover: *hover, link: *link, labels, notes, dim: *dim, key_cursor: *key_cursor, bg_alpha: *bg_alpha, opaque_colors: *opaque_colors, text_blink_on: *text_blink_on, selections, command_region: *command_region, shade: *shade, outline: *outline }
    }
}

/// How long each of the frame's lists is: where a deferred pane's part goes.
#[derive(Clone, Copy, Debug, Default)]
struct Lens {
    backgrounds: usize,
    quads: usize,
    images_below: usize,
    images: usize,
    rows: usize,
    glyphs: usize,
    images_over: usize,
    overlay: usize,
    underlines: usize,
    strikes: usize,
    popups: usize,
    scrollbars: usize,
}

/// Runs `$m!(list)` for every list a pane's rows can add to (the frame's draw-ordered lists).
macro_rules! each_list {
    ($m:ident) => {
        $m!(backgrounds);
        $m!(quads);
        $m!(images_below);
        $m!(images);
        $m!(rows);
        $m!(glyphs);
        $m!(images_over);
        $m!(overlay);
        $m!(underlines);
        $m!(strikes);
        $m!(popups);
        $m!(scrollbars);
    };
}

/// One of the frame's draw-ordered lists, for a `Mark`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    Backgrounds,
    Quads,
    ImagesBelow,
    Images,
    Rows,
    Glyphs,
    ImagesOver,
    Overlay,
    Underlines,
    Strikes,
    Popups,
    Scrollbars,
}

/// A place in one of the frame's lists: its length when marked. Deferred rows put in before it
/// later move it (`Frame::at`), so a place kept across a settle still names the same item.
/// Code outside the scene records places only this way (`no_frame_place_is_a_bare_length`).
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    list: List,
    at: usize,
    /// How many panes had been deferred, and how many insertions made, when it was marked.
    defers: u64,
    log: usize,
}

/// Items put into the lists after the fact: a deferred pane's rows at their slot (`seq` is the
/// defer's number), or a backdrop under everything (`seq` None).
struct Insert {
    at: Lens,
    added: Lens,
    seq: Option<u64>,
}

impl Lens {
    fn get(&self, list: List) -> usize {
        match list {
            List::Backgrounds => self.backgrounds,
            List::Quads => self.quads,
            List::ImagesBelow => self.images_below,
            List::Images => self.images,
            List::Rows => self.rows,
            List::Glyphs => self.glyphs,
            List::ImagesOver => self.images_over,
            List::Overlay => self.overlay,
            List::Underlines => self.underlines,
            List::Strikes => self.strikes,
            List::Popups => self.popups,
            List::Scrollbars => self.scrollbars,
        }
    }

    fn of(f: &Frame) -> Lens {
        let mut l = Lens::default();
        macro_rules! len {
            ($v:ident) => {
                l.$v = f.$v.len();
            };
        }
        each_list!(len);
        l
    }
}

/// A pane whose rows the frame builds later from its copy: everything `pane_with` was given.
pub struct Deferred {
    pub id: crate::layout::PaneId,
    pub copy: Box<PaneCopy>,
    /// The pane's row cache, ended for the frame (`RowCache::end_frame`) once the rows are built.
    pub cache: Option<RowCache>,
    rect: Rect,
    cell: (f32, f32),
    focused: bool,
    look: CursorLook,
    draw: DrawPrefs,
    face: u16,
    at: Lens,
    seq: u64,
}

impl Deferred {
    /// `copy` must have been taken with the same `rect`, `cell`, `focused`, `look` and `draw`, and
    /// hold the pane's highlights (`PaneCopy::keep_highlights`).
    #[allow(clippy::too_many_arguments)] // `pane_with`'s own pieces
    pub fn new(id: crate::layout::PaneId, copy: Box<PaneCopy>, cache: Option<RowCache>, rect: Rect, cell: (f32, f32), focused: bool, look: CursorLook, draw: DrawPrefs, face: u16) -> Deferred {
        Deferred { id, copy, cache, rect, cell, focused, look, draw, face, at: Lens::default(), seq: 0 }
    }
}

/// The deferred panes of a frame, and those built since, waiting to give their copies back.
/// Frames compare and clone without them: a frame is compared, kept or drawn only settled.
#[derive(Default)]
pub struct Pending {
    waiting: Vec<Deferred>,
    built: Vec<Deferred>,
    /// Panes deferred so far, and what was put in before marked places.
    defers: u64,
    log: Vec<Insert>,
    /// Whether any `cut_*` or `lay_over` trimmed/reordered vectors after pane drawing.
    cut: bool,
    /// Cursors drawn over a pane on the grid that move to the pane's natural-width columns once
    /// its rows are built (`follow_natural`).
    natural_cursors: Vec<NaturalCursor>,
}

/// Overlay quads drawn for one cell of a pane (the copy-mode cursor) at the grid's x, to move
/// to where the pane's rows draw that column (`NaturalWidthComplexScripts`).
pub struct NaturalCursor {
    pub from: Mark,
    pub to: Mark,
    pub words: std::sync::Arc<crate::natural_width::Words>,
    /// The pane's text origin and cell width, as `build_pane` records its layouts.
    pub origin: (f32, f32),
    pub cw: f32,
    pub row: usize,
    pub col: usize,
}

impl Clone for Pending {
    fn clone(&self) -> Self {
        debug_assert!(self.waiting.is_empty(), "a frame is cloned with rows still to build");
        Pending::default()
    }
}

impl PartialEq for Pending {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Frame {
    /// Leaves `d`'s rows for `settle`: they go where `pane_with` would have put them now.
    pub fn defer(&mut self, mut d: Deferred) {
        d.at = Lens::of(self);
        d.seq = self.pending.defers;
        self.pending.defers += 1;
        self.pending.waiting.push(d);
    }

    /// The place at the end of `list` now (see `Mark`).
    pub fn mark(&self, list: List) -> Mark {
        Mark { list, at: Lens::of(self).get(list), defers: self.pending.defers, log: self.pending.log.len() }
    }

    /// Where `m` is now: moved by what was put in before it since it was marked. Rows deferred
    /// before the mark belong before it, and a backdrop goes under everything; rows deferred
    /// after it belong after it, wherever their slot is (a list that shrank in between settled
    /// first, so only defer order decides).
    pub fn at(&self, m: Mark) -> usize {
        let mut at = m.at;
        for i in &self.pending.log[m.log..] {
            if i.seq.is_none_or(|s| s < m.defers) {
                at += i.added.get(m.list);
            }
        }
        at
    }

    /// Whether no pane before this one has claimed the render plugins' pane (the first pane
    /// drawn does, unless the focused one comes).
    pub fn fx_unclaimed(&self) -> bool {
        self.fx.is_none() && self.pending.waiting.iter().all(|d| d.copy.read.fx.is_none())
    }

    /// Whether every deferred pane has been built.
    pub fn settled(&self) -> bool {
        self.pending.waiting.is_empty()
    }

    /// Whether any `cut_*` or `lay_over` trimmed or reordered frame lists after pane drawing.
    pub fn was_cut(&self) -> bool {
        self.pending.cut
    }

    pub(crate) fn mark_cut(&mut self) {
        self.pending.cut = true;
    }

    /// Builds every deferred pane's rows from its copy, in pane order, into its slot.
    pub fn settle(&mut self) {
        self.settle_rows();
        self.place_natural_cursors();
    }

    /// Moves the overlay quads `c` names to their cell's drawn column once the pane's rows are
    /// built: a deferred pane records its layouts only when it settles.
    pub fn follow_natural(&mut self, c: NaturalCursor) {
        self.pending.natural_cursors.push(c);
    }

    fn place_natural_cursors(&mut self) {
        for c in std::mem::take(&mut self.pending.natural_cursors) {
            let (a, b) = (self.at(c.from), self.at(c.to));
            let Some(l) = c.words.drawn(c.origin, c.cw, c.row) else { continue };
            let dx = l.geometry.x(c.col) - c.col as f32 * c.cw;
            for q in self.overlay.get_mut(a..b).into_iter().flatten() {
                q.rect.x += dx;
            }
        }
    }

    fn settle_rows(&mut self) {
        if self.pending.waiting.is_empty() {
            return;
        }
        let waiting = std::mem::take(&mut self.pending.waiting);
        // Each pane's slot moves down by what the panes before it put in.
        let mut moved = Lens::default();
        for mut d in waiting {
            let end = Lens::of(self);
            let hl = d.copy.kept_highlights();
            let cache = d.cache.as_mut().filter(|_| d.draw.reuse_rows);
            build_pane(self, &d.copy.src(), &d.copy.read, &d.copy.orders, &d.copy.palette, d.rect, d.cell, d.focused, &d.look, &d.draw, hl.as_ref(), d.face, cache);
            if let Some(c) = d.cache.as_mut() {
                c.end_frame();
            }
            let mut insert = Insert { at: Lens::default(), added: Lens::default(), seq: Some(d.seq) };
            macro_rules! place {
                ($v:ident) => {
                    let added = self.$v.len() - end.$v;
                    insert.at.$v = d.at.$v + moved.$v;
                    insert.added.$v = added;
                    self.$v[insert.at.$v..].rotate_right(added);
                    moved.$v += added;
                };
            }
            each_list!(place);
            self.pending.log.push(insert);
            self.pending.built.push(d);
        }
    }

    /// The deferred panes built so far, to give each pane its copy and row cache back.
    pub fn take_built(&mut self) -> Vec<Deferred> {
        std::mem::take(&mut self.pending.built)
    }

    /// Puts `quads` under every quad the frame has (a see-through window's backdrop).
    pub fn prepend_quads(&mut self, mut quads: Vec<Quad>) {
        let n = quads.len();
        quads.append(&mut self.quads);
        self.quads = quads;
        for d in &mut self.pending.waiting {
            d.at.quads += n;
        }
        self.pending.log.push(Insert { at: Lens::default(), added: Lens { quads: n, ..Lens::default() }, seq: None });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::{Match, Pos};
    use alacritty_terminal::index::{Column, Line, Point, Side};
    use alacritty_terminal::selection::{Selection, SelectionType};

    const RECT: Rect = Rect { x: 4.0, y: 6.0, w: 800.0, h: 480.0 };
    const CELL: (f32, f32) = (10.0, 20.0);

    fn hl() -> Highlights<'static> {
        Highlights { matches: &[], color: rgb(255, 255, 0), hover: None, link: rgb(0, 0, 255), labels: &[], notes: &[], dim: crate::dim::Dim::NONE, key_cursor: false, bg_alpha: 1.0, opaque_colors: false, text_blink_on: true, selections: &[], command_region: None, shade: None, outline: [rgb(1, 2, 3), rgb(4, 5, 6)] }
    }

    /// One pane to draw: its screen and what `pane_with` is given.
    struct Case {
        name: &'static str,
        screen: Screen,
        rect: Rect,
        focused: bool,
        look: CursorLook,
        draw: DrawPrefs,
        hl: Option<KeptHighlights>,
    }

    fn case(name: &'static str, screen: Screen) -> Case {
        Case { name, screen, rect: RECT, focused: true, look: CursorLook::shown(true), draw: DrawPrefs::default(), hl: None }
    }

    fn fed(cols: usize, lines: usize, bytes: &[u8]) -> Screen {
        let mut s = Screen::new(cols, lines);
        s.feed(bytes);
        s
    }

    /// Screens and settings that reach every part of `pane_with` a copy can draw.
    fn cases() -> Vec<Case> {
        let p = |row: i32, col: usize| Point::new(Line(row), Column(col));
        let mut out = Vec::new();
        let mut s = Screen::new(80, 24);
        for n in 0..200 {
            s.feed(format!("line {n} of the \x1b[3{}mscroll\x1b[0m\r\n", n % 8).as_bytes());
        }
        out.push(case("scroll", s));
        let mut s = Screen::new(80, 24);
        for n in 0..200 {
            s.feed(format!("line {n}\r\n").as_bytes());
        }
        s.term_mut().scroll_display(alacritty_terminal::grid::Scroll::Delta(7));
        out.push(case("scroll-back-7", s));
        let text = b"first line here\r\nsecond \x1b[1;31mred bold\x1b[0m line\r\nthird\x1b[4m under\x1b[0m\r\nlink \x1b]8;;http://x\x07here\x1b]8;;\x07 ok";
        let mut s = fed(30, 6, text);
        s.term_mut().selection = Some(Selection::new(SelectionType::Simple, p(0, 3), Side::Left));
        s.term_mut().selection.as_mut().unwrap().update(p(2, 4), Side::Right);
        out.push(case("selection", s));
        let matches = [Match { start: Pos { row: 0, col: 6 }, end: Pos { row: 0, col: 9 } }];
        let labels = [(Pos { row: 2, col: 2 }, "ab".to_string())];
        let notes = [(Match { start: Pos { row: 0, col: 0 }, end: Pos { row: 0, col: 4 } }, Some("a note".to_string()))];
        let extra = [crate::seltext::Sub { start: Pos { row: 1, col: 2 }, end: Pos { row: 1, col: 6 }, mode: crate::seltext::Mode::Character, window: None, connected: false }];
        let h = Highlights { matches: &matches, hover: Some(Match { start: Pos { row: 3, col: 5 }, end: Pos { row: 3, col: 8 } }), labels: &labels, notes: &notes, selections: &extra, command_region: Some((1, 2)), shade: Some([0.0, 0.0, 0.0, 0.25]), ..hl() };
        out.push(Case { hl: Some(h.keep()), ..case("highlights", fed(30, 6, text)) });
        let dim = Highlights { dim: crate::dim::Dim { amount: 0.5, only_text: true }, ..hl() };
        out.push(Case { focused: false, hl: Some(dim.keep()), ..case("unfocused-dim", fed(30, 6, text)) });
        out.push(Case { focused: false, ..case("unfocused-legacy-dim", fed(30, 6, text)) });
        out.push(Case { hl: Some(Highlights { key_cursor: true, ..hl() }.keep()), ..case("key-cursor", fed(30, 6, b"Password: ")) });
        let colored = b"\x1b[41m  red \x1b[44m blue\x1b[0m\r\n\x1b[42mgreen\x1b[0m cursor\x1b[2;8H";
        let mut look = CursorLook::shown(true);
        look.smart = Some((0.5, 0.5));
        out.push(Case { look, ..case("smart-cursor", fed(30, 6, colored)) });
        out.push(case("cjk-rtl", fed(30, 5, "ascii \u{4e2d}\u{6587} wide\r\nab \u{5d0}\u{5d1}\u{5d2} cd\r\n\u{627}\u{644}\u{639}\u{631}\u{628} end".as_bytes())));
        out.push(Case { rect: Rect { y: 6.5, ..RECT }, ..case("fractional-top", fed(30, 6, b"\x1b[4munder\x1b[0m line\r\n\x1b[9mstruck\x1b[0m\r\n\x1b[4:3mcurly\x1b[0m")) });
        let boxes = "\u{250c}\u{2500}\u{2510}\r\n\u{2502}a\u{2502}\r\n\u{2514}\u{2500}\u{2518}\r\n\u{e0b0}\u{e0b2} \u{2588}\u{2591}";
        out.push(Case { draw: DrawPrefs { powerline: true, ..DrawPrefs::default() }, ..case("box-and-powerline", fed(30, 6, boxes.as_bytes())) });
        // The render plugins' pane: Claude Code's input box and its painted cursor.
        let claude = "\u{256d}\u{2500}\u{2500}\u{2500}\u{2500}\u{256e}\r\n\u{2502} > hi \u{2502}\r\n\u{2570}\u{2500}\u{2500}\u{2500}\u{2500}\u{256f}\x1b[?25l\x1b[2;6H";
        let fx = DrawPrefs { fx_cursor: Some(rgb(255, 0, 0)), ..DrawPrefs::default() };
        out.push(Case { draw: fx, ..case("effects", fed(30, 6, claude.as_bytes())) });
        out.push(case("blink", fed(30, 4, b"\x1b[5mblinking\x1b[0m text")));
        out
    }

    /// What every case's frame holds besides the pane, before and after it.
    fn around(f: &mut Frame, at: f32) {
        f.quads.push(Quad { rect: Rect { x: at, y: 0.0, w: 3.0, h: 3.0 }, color: [1.0, 0.0, 0.0, 1.0] });
        f.overlay.push(Quad { rect: Rect { x: at, y: 1.0, w: 3.0, h: 3.0 }, color: [0.0, 1.0, 0.0, 1.0] });
        let span = Span { text: format!("chrome {at}"), color: rgb(9, 9, 9), bold: false, italic: false, alt_font: false, icon: false, prose: false, badge: false, toolbelt: false, fake_bold: false, ligatures: 0, mask: 0, font: 0, hdr: false };
        f.rows.push(TextRow { x: at, y: 0.0, spans: vec![span].into(), clip: RECT, scale: 1.0, face: crate::render::DEFAULT_FACE, gain: 1.0 });
        f.underlines.push(Quad { rect: Rect { x: at, y: 2.0, w: 1.0, h: 1.0 }, color: [0.0, 0.0, 1.0, 1.0] });
    }

    fn now(f: &mut Frame, c: &Case, cache: Option<&mut RowCache>) {
        now_in(f, c, cache, crate::render::DEFAULT_FACE);
    }

    fn now_in(f: &mut Frame, c: &Case, cache: Option<&mut RowCache>, face: u16) {
        let hl = c.hl.as_ref().map(KeptHighlights::view);
        pane_with(f, &c.screen, c.rect, CELL, c.focused, &c.look, &c.draw, hl.as_ref(), face, cache);
    }

    fn later(f: &mut Frame, c: &Case, copy: Box<PaneCopy>, cache: Option<RowCache>) {
        later_in(f, c, copy, cache, crate::render::DEFAULT_FACE);
    }

    /// As `build_frame` defers a pane: copy, keep the highlights, defer.
    fn later_in(f: &mut Frame, c: &Case, copy: Box<PaneCopy>, cache: Option<RowCache>, face: u16) {
        let mut copy = copy;
        let key = c.hl.as_ref().is_some_and(|h| h.key_cursor);
        copy.take(&c.screen, c.rect, CELL, c.focused, &c.look, &c.draw, key, c.focused || f.fx_unclaimed());
        copy.keep_highlights(c.hl.as_ref().map(KeptHighlights::view).as_ref());
        f.defer(Deferred::new(1, copy, cache, c.rect, CELL, c.focused, c.look.clone(), c.draw.clone(), face));
    }

    /// A pane built later from its copy lands where `pane_with` would have drawn it: the frames
    /// are equal, field by field and in the baseline's text, with chrome before and after it.
    #[test]
    fn a_deferred_pane_is_the_pane_drawn_at_once() {
        for c in cases() {
            for reuse in [false, true] {
                let draw = DrawPrefs { reuse_rows: reuse, ..c.draw.clone() };
                let c = Case { draw, ..c.clone_case() };
                let mut want = Frame::default();
                around(&mut want, 1.0);
                now(&mut want, &c, reuse.then(RowCache::new).as_mut());
                around(&mut want, 2.0);
                let mut got = Frame::default();
                around(&mut got, 1.0);
                later(&mut got, &c, Box::default(), reuse.then(RowCache::new));
                around(&mut got, 2.0);
                assert!(!got.settled());
                got.settle();
                assert!(got.settled());
                assert_eq!(format!("{got:#?}"), format!("{want:#?}"), "{} (reuse {reuse})", c.name);
                assert!(got == want, "{}", c.name);
                assert_eq!(got.take_built().len(), 1);
            }
        }
    }

    impl Case {
        fn clone_case(&self) -> Case {
            Case { name: self.name, screen: rebuild(self.name), rect: self.rect, focused: self.focused, look: self.look.clone(), draw: self.draw.clone(), hl: self.hl.clone() }
        }
    }

    /// A case's screen again (a `Screen` does not clone).
    fn rebuild(name: &str) -> Screen {
        cases().into_iter().find(|c| c.name == name).unwrap().screen
    }

    /// Several panes deferred in a frame keep their order, the render plugins describe the
    /// focused one (else the first), and a pane drawn at once between them sees the ones before
    /// it built first.
    #[test]
    fn deferred_panes_keep_their_order() {
        let all = cases();
        let pick = |n: &str| all.iter().find(|c| c.name == n).unwrap();
        let (a, b, e) = (pick("unfocused-legacy-dim"), pick("selection"), pick("effects"));
        let a = Case { focused: false, ..a.clone_case() };
        let e2 = Case { focused: false, rect: Rect { x: 400.0, ..RECT }, ..e.clone_case() };
        for order in [[&a, b, &e2], [&e2, &a, b]] {
            let mut want = Frame::default();
            let mut got = Frame::default();
            for (i, c) in order.iter().enumerate() {
                around(&mut want, i as f32);
                now(&mut want, c, None);
                around(&mut got, i as f32);
                if i == 1 {
                    // Drawn at once, as a pane with an image or a composer is.
                    got.settle();
                    now(&mut got, c, None);
                } else {
                    later(&mut got, c, Box::default(), None);
                }
            }
            around(&mut want, 9.0);
            around(&mut got, 9.0);
            got.settle();
            assert_eq!(format!("{got:#?}"), format!("{want:#?}"));
            assert!(want.fx.is_some());
        }
    }

    /// A popup drawn over a deferred pane cuts its text: the rows are built first.
    #[test]
    fn a_cut_over_a_deferred_pane_cuts_its_rows() {
        let c = cases().into_iter().find(|c| c.name == "scroll").unwrap();
        let popup = Rect { x: 50.0, y: 40.0, w: 120.0, h: 60.0 };
        let ops: [fn(&mut Frame, Rect); 4] = [|f, r| cut_out(f, r, 20.0), |f, r| cut_rows_from(f, r, 20.0), cut_quads, cut_glyphs];
        for op in ops {
            let mut want = Frame::default();
            now(&mut want, &c, None);
            around(&mut want, 5.0);
            op(&mut want, popup);
            let mut got = Frame::default();
            later(&mut got, &c, Box::default(), None);
            around(&mut got, 5.0);
            op(&mut got, popup);
            assert!(got.settled(), "the cut built the rows first");
            assert_eq!(format!("{got:#?}"), format!("{want:#?}"));
        }
        // A see-through window's backdrop goes under the rows' quads too.
        let backdrop = vec![Quad { rect: RECT, color: [0.0; 4] }; 3];
        let mut want = Frame::default();
        around(&mut want, 1.0);
        now(&mut want, &c, None);
        want.prepend_quads(backdrop.clone());
        let mut got = Frame::default();
        around(&mut got, 1.0);
        later(&mut got, &c, Box::default(), None);
        got.prepend_quads(backdrop);
        got.settle();
        assert_eq!(format!("{got:#?}"), format!("{want:#?}"));
    }

    /// A flood: 100 frames of new output, each copied the way the frame build copies it, with
    /// highlights (find matches, a label, a note). Once the first frame has sized the buffers,
    /// no copy allocates and no buffer grows.
    #[test]
    fn the_copy_reuses_its_buffers() {
        let mut s = Screen::new(173, 45);
        let mut copy = Box::<PaneCopy>::default();
        let (look, draw) = (CursorLook::shown(true), DrawPrefs::default());
        let matches = [Match { start: Pos { row: 3, col: 1 }, end: Pos { row: 3, col: 4 } }; 3];
        let labels = [(Pos { row: 2, col: 2 }, "ab".to_string())];
        let notes = [(Match { start: Pos { row: 0, col: 0 }, end: Pos { row: 0, col: 4 } }, Some("a note".to_string()))];
        let hl = Highlights { matches: &matches, labels: &labels, notes: &notes, ..hl() };
        let mut room = Vec::new();
        for frame in 0..100 {
            for n in 0..60 {
                s.feed(format!("\x1b[3{}m{frame:03} line {n} of a colored flood that fills most of the row with text\x1b[0m\r\n", n % 8).as_bytes());
            }
            let ((), allocs) = crate::render_fx::counting::count(|| {
                copy.take(&s, RECT, CELL, true, &look, &draw, false, true);
                copy.keep_highlights(Some(&hl));
            });
            if frame == 0 {
                room = copy.room();
                continue;
            }
            assert_eq!(allocs, 0, "frame {frame} allocated");
            assert_eq!(copy.room(), room, "frame {frame} grew a buffer");
        }
    }

    /// The hold: the part of a frame the parse thread waits for is the copy, a small part of the
    /// build. A 240 by 80 pane with every row new (a flood), the fastest of 15 frames each (the
    /// least disturbed by other work): the copy takes under a third of the rows' build. Measured
    /// about a twentieth, debug and release.
    #[test]
    fn the_hold_is_a_small_part_of_the_build() {
        let mut s = Screen::new(240, 80);
        let (look, draw) = (CursorLook::shown(true), DrawPrefs::default());
        let mut copy = Box::<PaneCopy>::default();
        let (mut held, mut built) = (Vec::new(), Vec::new());
        for frame in 0..15 {
            for n in 0..100 {
                s.feed(format!("\x1b[3{}m{frame} row {n} \x1b[1mbold\x1b[0m and plain text, {}\r\n", n % 8, "word ".repeat(40)).as_bytes());
            }
            let mut f = Frame::default();
            let t = std::time::Instant::now();
            copy.take(&s, RECT, CELL, true, &look, &draw, false, true);
            held.push(t.elapsed());
            f.defer(Deferred::new(1, copy, None, RECT, CELL, true, look.clone(), draw.clone(), crate::render::DEFAULT_FACE));
            let t = std::time::Instant::now();
            f.settle();
            built.push(t.elapsed());
            copy = f.take_built().pop().unwrap().copy;
        }
        let (h, b) = (held.iter().min().unwrap(), built.iter().min().unwrap());
        assert!(*h * 3 < *b, "the copy {h:?} is not well below the build {b:?}");
    }

    /// Only changed rows are built again (1.1.7) when they come from the copy: the damage the
    /// pane took under its lock still skips the rows nothing touched.
    #[test]
    fn undamaged_rows_skip_the_compare_from_the_copy() {
        let mut s = Screen::new(40, 24);
        let text: String = (0..24).map(|n| format!("\x1b[{};1Hrow number {n}", n + 1)).collect();
        s.feed(text.as_bytes());
        let (look, draw) = (CursorLook::shown(true), DrawPrefs { reuse_rows: true, ..DrawPrefs::default() });
        let mut cache = RowCache::new();
        let mut copy = Box::<PaneCopy>::default();
        let frame = |s: &mut Screen, cache: RowCache, copy: Box<PaneCopy>| {
            let mut cache = cache;
            cache.set_damage(s.take_render_damage());
            let mut copy = copy;
            copy.take(s, RECT, CELL, true, &look, &draw, false, true);
            let mut f = Frame::default();
            f.defer(Deferred::new(1, copy, Some(cache), RECT, CELL, true, look.clone(), draw.clone(), crate::render::DEFAULT_FACE));
            f.settle();
            let d = f.take_built().pop().unwrap();
            (f, d.cache.unwrap(), d.copy)
        };
        (_, cache, copy) = frame(&mut s, cache, copy);
        (_, cache, copy) = frame(&mut s, cache, copy);
        s.feed(b"\x1b[6;1Hx");
        let before = cache.compares();
        let (f, cache, _) = frame(&mut s, cache, copy);
        let compared = cache.compares() - before;
        // The written row and the row the cursor left (it was never cached).
        assert!(compared <= 2, "compared {compared} rows");
        let mut full = Frame::default();
        pane_with(&mut full, &s, RECT, CELL, true, &look, &DrawPrefs::default(), None, crate::render::DEFAULT_FACE, None);
        assert!(f == full, "the frame equals a full build");
    }

    /// Every function here that changes what a frame already holds (not only adds to it) builds
    /// the deferred rows first, so a new one cannot cut around rows not there yet.
    /// Source text with every run of whitespace squeezed out, so a reformat changes nothing.
    fn squeezed(s: &str) -> String {
        s.split_whitespace().collect()
    }

    /// scene.rs's top-level functions outside its tests, as (name, squeezed body).
    fn scene_fns() -> Vec<(String, String)> {
        let scene = include_str!("../scene.rs");
        let live = scene.split("\n#[cfg(test)]\nmod ").next().unwrap();
        live.split("\npub fn ").skip(1).chain(live.split("\nfn ").skip(1)).map(|f| {
            let body = &f[..f.find("\n}\n").unwrap_or(f.len())];
            (body[..body.find(['(', '<']).unwrap_or(0)].to_string(), squeezed(body))
        }).collect()
    }

    /// Every function here that changes what a frame already holds (not only adds to it) builds
    /// the deferred rows first, so a new one cannot cut around rows not there yet.
    #[test]
    fn whatever_changes_the_frame_settles_first() {
        let changes = ["frame.rows.iter_mut()", "frame.quads.remove(", "frame.quads[k].rect=", "&mutframe.glyphs", "forquadsin[&mutframe.underlines", "frame.overlay=frame.overlay.drain(", "frame.quads="];
        // Functions that only touch what they themselves just added.
        let own = ["codecierge"];
        let bad: Vec<String> = scene_fns().into_iter().filter(|(name, body)| !own.contains(&name.as_str()) && changes.iter().any(|c| body.contains(c)) && !body.contains("frame.settle();")).map(|(n, _)| n).collect();
        assert!(bad.is_empty(), "these change the frame without settling it: {bad:?}");
        // The app's own changes: the backdrop goes through `prepend_quads`.
        let app = include_str!("../app/mod.rs");
        let build = &app[app.find("    fn build_frame(&mut self) -> Frame {").unwrap()..];
        let build = squeezed(&build[..build.find("\n    }\n").unwrap()]);
        assert!(!build.contains("frame.quads=") && build.contains("frame.prepend_quads("));
    }

    /// A place in a frame list is kept only as a `Mark` outside the scene: a bare length taken
    /// before a settle (a cut settles) names another item after it, as the find bar's click
    /// rectangle and a pane's face retag did. In the scene a function that takes a bare length
    /// settles first, unless nothing it calls can settle.
    #[test]
    fn no_frame_place_is_a_bare_length() {
        let lists = ["backgrounds", "quads", "images_below", "images", "rows", "glyphs", "images_over", "overlay", "underlines", "strikes", "popups", "scrollbars"];
        let mut bad = Vec::new();
        // Every drawer: each source file outside the scene and the renderers (which read a
        // settled frame) that takes a `Frame` to draw into. Any name bound to a frame counts.
        let src = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
        let mut files = Vec::new();
        let mut dirs = vec![std::path::PathBuf::from(src)];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).unwrap().filter_map(|e| e.ok()) {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    files.push(p);
                }
            }
        }
        let framed = regex::Regex::new(r"(\w+)\s*:\s*&\s*(?:mut\s+)?(?:crate::)?(?:scene::)?Frame\b|let\s+(?:mut\s+)?(\w+)\s*(?::[^=;]*)?=\s*(?:crate::)?(?:scene::)?Frame\s*(?:::default\(\)|\{)").unwrap();
        let drawers = files.iter().filter(|p| {
            let name = p.file_name().unwrap().to_string_lossy();
            !(name == "scene.rs" || name.starts_with("render") || name.ends_with("tests.rs"))
        });
        let mut seen = 0;
        for path in drawers {
            let text = std::fs::read_to_string(path).unwrap();
            let live = text.split("#[cfg(test)]\nmod ").next().unwrap();
            let mut names: Vec<&str> = framed.captures_iter(live).filter_map(|c| c.get(1).or(c.get(2)).map(|m| m.as_str())).collect();
            names.sort_unstable();
            names.dedup();
            if names.is_empty() {
                continue;
            }
            seen += 1;
            let live = squeezed(live);
            for n in &names {
                if lists.iter().any(|l| live.contains(&format!("{n}.{l}.len()"))) {
                    bad.push(format!("{} ({n})", path.display()));
                }
            }
        }
        assert!(seen >= 30, "the scan found only {seen} drawers");
        // The scene functions that may settle, followed through the calls between them.
        let fns = scene_fns();
        let mut settles: Vec<String> = fns.iter().filter(|(_, b)| b.contains("frame.settle();")).map(|(n, _)| n.clone()).collect();
        loop {
            let more: Vec<String> = fns.iter().filter(|(n, b)| !settles.contains(n) && settles.iter().any(|s| b.contains(&format!("{s}(")))).map(|(n, _)| n.clone()).collect();
            if more.is_empty() {
                break;
            }
            settles.extend(more);
        }
        for (name, body) in &fns {
            let Some(first) = lists.iter().filter_map(|l| body.find(&format!("=frame.{l}.len()"))).min() else { continue };
            let settled_first = body.find("frame.settle();").is_some_and(|s| s < first);
            let settles_after = settles.iter().any(|s| s != name && body[first..].contains(&format!("{s}(")));
            if settles_after && !settled_first {
                bad.push(format!("scene.rs {name}"));
            }
        }
        assert!(bad.is_empty(), "a bare length is kept across a settle in: {bad:?}");
    }

    /// Places kept across a settle still name the same item. The frame build's order with the
    /// parse thread on (panes deferred) and off (every pane at once): a deferred pane A in the
    /// default face, then pane B in its own face (badge, the retag mark, B drawn at once, an info
    /// bar over it, the retag), then deferred panes C and D waiting at the find bar (the click
    /// rectangle is the bar's first quad), pane E waiting at a see-through backdrop, and a popup
    /// over everything. A mark taken at the frame's start and marks taken before the backdrop
    /// span all of it. Both ways give the same quads, the same faces on every row, the same find
    /// bar rectangle and the same items at the marks.
    #[test]
    fn places_kept_across_a_settle_name_the_same_item() {
        let all = cases();
        let pick = |n: &str| all.iter().find(|c| c.name == n).unwrap();
        let a = Case { focused: false, ..pick("scroll").clone_case() };
        let b = Case { focused: false, rect: Rect { x: 400.0, ..RECT }, ..pick("selection").clone_case() };
        let c = Case { rect: Rect { y: 300.0, ..RECT }, ..pick("highlights").clone_case() };
        let face_b = 7;
        let d = Case { focused: false, rect: Rect { x: 400.0, y: 300.0, ..RECT }, ..pick("cjk-rtl").clone_case() };
        let e = Case { focused: false, rect: Rect { y: 600.0, ..RECT }, ..pick("box-and-powerline").clone_case() };
        let build = |threaded: bool, b_deferred: bool| {
            let mut f = Frame::default();
            let start = f.mark(List::Quads);
            around(&mut f, 0.0);
            if threaded { later(&mut f, &a, Box::default(), None) } else { now(&mut f, &a, None) }
            // Pane B: the badge keeps the default face, the rows after the mark take B's.
            around(&mut f, 1.0);
            let rows_from = f.mark(List::Rows);
            if threaded && b_deferred {
                later_in(&mut f, &b, Box::default(), None, face_b);
            } else {
                f.settle();
                now_in(&mut f, &b, None, face_b);
            }
            around(&mut f, 2.0);
            cut_rows_from(&mut f, Rect { x: 600.0, y: 6.0, w: 100.0, h: 40.0 }, 20.0);
            let from = f.at(rows_from);
            for row in f.rows[from..].iter_mut().filter(|r| r.face == crate::render::DEFAULT_FACE) {
                row.face = face_b;
            }
            // Two panes wait at the find bar (C and D), and a mark at the frame's start and one
            // before the backdrop span everything after.
            if threaded { later(&mut f, &c, Box::default(), None) } else { now(&mut f, &c, None) }
            around(&mut f, 3.0);
            if threaded { later(&mut f, &d, Box::default(), None) } else { now(&mut f, &d, None) }
            let bar = FindBar { query: "line", count: "1 of 9", mode: "Case", error: false, notice: None, progress: None, selection: rgb(1, 2, 3) };
            let first_quad = f.mark(List::Quads);
            find_bar(&mut f, &bar, c.rect, CELL);
            let find_rect = f.quads.get(f.at(first_quad)).map(|q| q.rect);
            // E waits at the backdrop, which goes under every quad.
            if threaded { later(&mut f, &e, Box::default(), None) } else { now(&mut f, &e, None) }
            let before_backdrop = f.mark(List::Quads);
            let backdrop_mark_rows = f.mark(List::Rows);
            f.prepend_quads(vec![Quad { rect: RECT, color: [0.0, 0.0, 0.0, 0.5] }; 4]);
            around(&mut f, 4.0);
            cut_out(&mut f, Rect { x: 100.0, y: 100.0, w: 200.0, h: 80.0 }, 20.0);
            f.settle();
            let spans = [f.at(start), f.at(before_backdrop), f.at(backdrop_mark_rows)];
            let named = (f.quads.get(spans[0]).copied(), f.quads.get(spans[1]).copied(), f.rows.get(spans[2]).map(|r| r.x));
            (f, (find_rect, named))
        };
        for b_deferred in [false, true] {
            let (want, want_rect) = build(false, b_deferred);
            let (got, got_rect) = build(true, b_deferred);
            assert_eq!(got_rect.0, want_rect.0, "the find bar's rectangle (B deferred {b_deferred})");
            assert_eq!(got_rect.1, want_rect.1, "the start and backdrop marks (B deferred {b_deferred})");
            assert_eq!(got.quads, want.quads, "the quads (B deferred {b_deferred})");
            let faces = |f: &Frame| f.rows.iter().map(|r| r.face).collect::<Vec<_>>();
            assert_eq!(faces(&got), faces(&want), "each row's face (B deferred {b_deferred})");
            assert_eq!(format!("{got:#?}"), format!("{want:#?}"), "B deferred {b_deferred}");
        }
    }

    /// The app: rows are left for later only while the parse thread runs (Parse While Drawing
    /// off draws every pane at once, as before), and the frame is settled once the thread is let
    /// go, before it is compared or drawn.
    #[test]
    fn the_app_defers_only_under_the_thread() {
        let app = include_str!("../app/mod.rs");
        let build = &app[app.find("    fn build_frame(&mut self) -> Frame {").unwrap()..];
        let build = squeezed(&build[..build.find("\n    }\n").unwrap()]);
        let decide = &build[build.find("letdefer=").expect("the decision")..];
        let decide = &decide[..decide.find(';').unwrap()];
        assert!(decide.contains("self.parse_thread.is_some()"), "{decide}");
        for kept in ["cover.is_none()", "!reduce", "look.ime.is_none()", "!scene::shows_images(&s)"] {
            assert!(decide.contains(kept), "{kept}: {decide}");
        }
        assert!(build.contains("if!defer{frame.settle();}"));
        let render = &app[app.find("    fn render_frame(&mut self, timing: bool) {").unwrap()..];
        let render = squeezed(&render[..render.find("\n    }\n").unwrap()]);
        let (free, settle, same, draw) = (render.find("drop(hold);").unwrap(), render.find("self.settle_rows(&mutframe);").unwrap(), render.find("letsame=").unwrap(), render.find("letdraw=").unwrap());
        assert!(free < settle && settle < same && same < draw);
        // Nothing between letting the thread go and the draw reads a pane's screen.
        for banned in [".screen()", ".state()", ".own()", "caption_text", "publish_caption"] {
            assert!(!render[free..draw].contains(banned), "{banned} after the hold");
        }
    }
}
