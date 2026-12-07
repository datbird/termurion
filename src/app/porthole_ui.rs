//! Portholes in the window: laying their documents out with the renderer's fonts (cached
//! per width, font, and look), drawing them over their rows, and making them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::Line;

use super::*;
use crate::porthole::detect::Language;
use crate::porthole::render::{self, Face, Layout, Pos};
use crate::porthole::store::{rows_needed, Porthole, Source};
use crate::render::Renderer;
use crate::scene::PORTHOLE_MARGIN;

/// A porthole's layout and what it was made for, and its sideways scroll (Wide).
pub(super) struct PView {
    pub layout: Layout,
    /// The rendered document, kept while its language, look, and theme stay (a width or
    /// font change only lays it out again).
    doc: render::Doc,
    doc_key: (bool, String, String),
    key: (u32, u32, bool, String, bool, String),
    pub scroll_x: f32,
    /// This frame's selection and find marks, from the text's top left.
    pub marks: Vec<(Rect, crate::palette::Rgb, f32)>,
}

/// Which way a porthole selection is copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CopyAs {
    Plain,
    Styles,
    ControlSequences,
}

/// Rectangles over the text between two positions, one per line.
fn span_rects(layout: &Layout, a: Pos, b: Pos, measure: &dyn Fn(&str, Face, f32) -> f32) -> Vec<Rect> {
    if layout.lines.is_empty() {
        return Vec::new();
    }
    let (a, b) = if a <= b { (a, b) } else { (b, a) };
    let mut out = Vec::new();
    for i in a.line..=b.line.min(layout.lines.len().saturating_sub(1)) {
        let l = &layout.lines[i];
        let len = layout.line_text(i).chars().count();
        let from = if i == a.line { a.col } else { 0 };
        let to = if i == b.line { b.col } else { len };
        let x0 = layout.x_of(Pos { line: i, col: from }, measure);
        let x1 = layout.x_of(Pos { line: i, col: to }, measure);
        // An empty line in the middle still shows as selected.
        let w = if x1 > x0 { x1 - x0 } else if i != b.line { 4.0 } else { 0.0 };
        if w > 0.0 {
            out.push(Rect { x: x0, y: l.y, w, h: l.h });
        }
    }
    out
}

/// A drawn porthole: its pane and id, its controls, and its frame.
pub(super) type PortholeHit = (PaneId, u32, scene::PortholeControls, Rect);

/// A porthole's document in a highlight theme.
fn doc_of(p: &Porthole, palette: &crate::palette::Palette, dark: bool, theme: &render::Theme) -> render::Doc {
    let lang = p.detected.language.clone().unwrap_or(Language::Plain);
    render::render_themed(&p.text, &lang, palette, dark, theme)
}

/// A document laid out with the renderer's fonts.
pub(super) fn lay_doc(renderer: &mut Renderer, doc: &render::Doc, wide: bool, width: f32, cell_h: f32) -> Layout {
    lay_doc_in(renderer, crate::render::DEFAULT_FACE, doc, wide, width, cell_h)
}

/// `lay_doc` measured in a pane's face (its cell width and its size for the prose font).
fn lay_doc_in(renderer: &mut Renderer, face: u16, doc: &render::Doc, wide: bool, width: f32, cell_h: f32) -> Layout {
    let r = RefCell::new(renderer);
    let measure = |t: &str, f: Face, s: f32| r.borrow_mut().text_width_in(face, t, f == Face::Prose, s);
    render::layout(doc, width, cell_h, &measure, wide)
}

#[allow(clippy::too_many_arguments)] // a parameter struct would only move the list; callers pass the pieces they already hold
fn lay(renderer: &mut Renderer, face: u16, p: &Porthole, palette: &crate::palette::Palette, dark: bool, theme: &render::Theme, width: f32, cell_h: f32) -> Layout {
    lay_doc_in(renderer, face, &doc_of(p, palette, dark, theme), p.wide, width, cell_h)
}


/// The view row a porthole's frame starts on: where its rows start, or, when rows are gone
/// off the top of the buffer, as many rows higher, so the document's tail stays in place.
fn frame_top(top: i32, found: u32, rows: u32, at_buffer_top: bool) -> i32 {
    if at_buffer_top && found < rows {
        top - (rows - found) as i32
    } else {
        top
    }
}

/// A grid line as a buffer row (counted from the oldest line of scrollback); `top_line` is the oldest.
fn buffer_row(line: i32, top_line: i32) -> usize {
    usize::try_from(line - top_line).unwrap_or(0)
}

/// The width a pane's portholes lay out at.
fn text_width(cols: usize, cell_w: f32) -> f32 {
    (cols as f32 * cell_w - 2.0 * PORTHOLE_MARGIN).max(cell_w)
}

impl App {
    /// Replaces the pane's lines `first..=last` (grid lines of its own screen) with a
    /// porthole. None when nothing was made (the alternate screen, lines gone).
    pub(super) fn make_porthole(&mut self, pane: PaneId, first: i32, last: i32, source: Source) -> Option<u32> {
        let (cell, face) = (self.pane_cell(pane), self.pane_face(pane));
        let gpu = self.gpu.as_mut()?;
        let p = self.panes.get_mut(&pane)?;
        let mut screen = p.own_mut();
        let width = text_width(screen.term().columns(), cell.0);
        let palette = screen.palette.clone();
        let dark = screen.is_dark();
        // Colors do not change the rows, so the built-in theme counts them.
        let theme = render::Theme::builtin(&palette, dark);
        let renderer = RefCell::new(gpu.win.renderer_mut());
        let rows_for = |ph: &Porthole| rows_needed(lay(&mut renderer.borrow_mut(), face, ph, &palette, dark, &theme, width, cell.1).height, cell.1);
        let id = screen.render_range(first, last, source, &rows_for);
        if let Some(ph) = id.and_then(|i| screen.portholes.get_mut(&i)) {
            ph.sized = true;
        }
        drop(screen);
        self.redraw();
        id
    }

    /// Edit > Replace Selection > Render Selection Natively: the selection's whole rows.
    pub(super) fn render_selection(&mut self) {
        let beep = crate::platform::clock::beep;
        let dragging = matches!(self.drag, Drag::Select { .. });
        let wide = self.globals.bool("DefaultWideMode");
        let Some(id) = self.focused_id() else { return beep() };
        let Some(p) = self.panes.get_mut(&id) else { return beep() };
        // A Filter or Zoom view is a copy: nothing there to replace.
        if p.state().live.is_some() {
            return beep();
        }
        let (first, last, overlaps) = {
            let screen = p.screen();
            let term = screen.term();
            let Some(r) = term.selection.as_ref().and_then(|s| s.to_range(term)) else { return beep() };
            let (first, last) = crate::porthole::selection_rows((r.start.line.0, r.start.column.0), (r.end.line.0, r.end.column.0));
            let g = term.grid();
            (first, last, (first..=last).any(|l| g[Line(l)].porthole() != 0))
        };
        if !crate::porthole::selection_can_render(1, dragging, overlaps) {
            return beep();
        }
        p.clear_selection();
        if self.make_porthole(id, first, last, Source { hint: None, filename: None, wide }).is_none() {
            beep();
        }
    }

    fn porthole_key(&self, pane: PaneId, s: &crate::screen::Screen, p: &Porthole) -> (u32, u32, bool, String, bool, String) {
        let cell = self.pane_cell(pane);
        let lang = p.detected.language.as_ref().map_or("Plain text".to_string(), |l| l.name());
        (text_width(s.term().columns(), cell.0).to_bits(), cell.1.to_bits(), s.is_dark(), lang, p.wide, self.css_setting(s.is_dark()))
    }

    /// The highlight theme file set for a dark or light background ("" for the template).
    fn css_setting(&self, dark: bool) -> String {
        self.globals.string(if dark { "NativeRenderingCSSDark" } else { "NativeRenderingCSSLight" })
    }

    /// Lays out the portholes in view whose width, font, or look changed.
    pub(super) fn prepare_portholes(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let panes: Vec<(PaneId, Rect)> = self.visible(tab);
        let mut keep: HashSet<(PaneId, u32)> = HashSet::new();
        let mut resize: Vec<(PaneId, u32, u32)> = Vec::new();
        // Each theme file is read once per pass.
        let mut themes: HashMap<(String, String), render::Theme> = HashMap::new();
        for &(pane, _) in &panes {
            let Some(p) = self.panes.get(&pane) else { continue };
            let s = p.screen();
            let (cell, face) = (self.pane_cell(pane), self.pane_faces.face(pane).unwrap_or(crate::render::DEFAULT_FACE));
            for (pid, ph) in &s.portholes {
                keep.insert((pane, *pid));
                let key = self.porthole_key(pane, &s, ph);
                let old = self.porthole_views.get(&(pane, *pid));
                if old.is_some_and(|v| v.key == key) {
                    continue;
                }
                let doc_key = (key.2, key.3.clone(), key.5.clone());
                let doc = match old.filter(|v| v.doc_key == doc_key) {
                    Some(v) => v.doc.clone(),
                    None => {
                        let look = format!("{}{:?}{:?}", key.2, s.palette.fg, s.palette.ansi);
                        let theme = themes.entry((key.5.clone(), look)).or_insert_with(|| {
                            let (t, error) = render::load_theme(&key.5, &s.palette, s.is_dark());
                            if let Some(e) = error {
                                self.banners.set("porthole-css", e);
                            }
                            t
                        });
                        doc_of(ph, &s.palette, s.is_dark(), theme)
                    }
                };
                let Some(gpu) = self.gpu.as_mut() else { return };
                let layout = lay_doc_in(gpu.win.renderer_mut(), face, &doc, ph.wide, text_width(s.term().columns(), cell.0), cell.1);
                // The terminal estimated this one's rows; the window's fonts decide once.
                if !ph.sized {
                    resize.push((pane, *pid, rows_needed(layout.height, cell.1)));
                }
                let scroll_x = self.porthole_views.get(&(pane, *pid)).map_or(0.0, |v| v.scroll_x);
                self.porthole_views.insert((pane, *pid), PView { layout, doc, doc_key, key, scroll_x, marks: Vec::new() });
            }
        }
        self.porthole_marks(&panes);
        for (pane, pid, rows) in resize {
            if let Some(p) = self.panes.get_mut(&pane) {
                let mut s = p.screen();
                // Refused while the alternate screen is up: try again after.
                if s.set_porthole_rows(pid, rows)
                    && let Some(ph) = s.portholes.get_mut(&pid) {
                        ph.sized = true;
                    }
            }
        }
        self.porthole_views.retain(|k, _| keep.contains(k) || self.panes.get(&k.0).is_some_and(|p| p.screen().portholes.contains_key(&k.1)));
    }

    /// This frame's marks, for the lines in view only: the selection in its porthole, and
    /// find matches while the find bar is open.
    fn porthole_marks(&mut self, panes: &[(PaneId, Rect)]) {
        let mode = self.find_mode();
        for v in self.porthole_views.values_mut() {
            v.marks.clear();
        }
        let queries: HashMap<PaneId, regex::Regex> = self
            .finds
            .iter()
            .filter(|(_, f)| f.open && !f.query.is_empty())
            .filter_map(|(id, f)| regex::Regex::new(&crate::find::pattern(&f.query, mode)).ok().map(|re| (*id, re)))
            .collect();
        // With a command selected, Find looks only in its rows, and a porthole outside them is not
        // searched or marked (iTerm2 3a184589a). Asked once per pane that searches.
        let regions: HashMap<PaneId, Option<(usize, usize)>> = queries.keys().map(|id| (*id, self.panes.get_mut(id).and_then(|p| p.search_region()))).collect();
        let mut work: Vec<(PaneId, u32, usize, std::ops::Range<usize>)> = Vec::new();
        for &(pane, rect) in panes {
            let cell = self.pane_cell(pane);
            for (pid, frame, inner, row) in self.porthole_frames(pane, rect, cell) {
                let Some(v) = self.porthole_views.get(&(pane, pid)) else { continue };
                let content_y = frame.y + PORTHOLE_MARGIN + cell.1;
                work.push((pane, pid, row, v.layout.visible_range(inner.y - content_y, inner.y + inner.h - content_y)));
            }
        }
        let faces: HashMap<PaneId, u16> = panes.iter().map(|(p, _)| (*p, self.pane_faces.face(*p).unwrap_or(crate::render::DEFAULT_FACE))).collect();
        let Some(gpu) = self.gpu.as_mut() else { return };
        let r = RefCell::new(gpu.win.renderer_mut());
        for (pane, pid, row, range) in work {
            let face = faces.get(&pane).copied().unwrap_or(crate::render::DEFAULT_FACE);
            let measure = |t: &str, f: Face, s: f32| r.borrow_mut().text_width_in(face, t, f == Face::Prose, s);
            let (Some(p), Some(view)) = (self.panes.get(&pane), self.porthole_views.get_mut(&(pane, pid))) else { continue };
            if range.is_empty() {
                continue;
            }
            if let Some(re) = queries.get(&pane).filter(|_| crate::find::row_in_region(Some(row), regions.get(&pane).copied().flatten())) {
                for (a, b) in view.layout.find_in(re, range.clone()) {
                    view.marks.extend(span_rects(&view.layout, a, b, &measure).into_iter().map(|m| (m, crate::palette::rgb(255, 255, 0), 0.8)));
                }
            }
            let (selection, selected) = {
                let screen = p.screen();
                (screen.porthole_selection.filter(|s| s.0 == pid), screen.palette.selection)
            };
            if let Some((_, a, b)) = selection {
                // Only the selected lines in view.
                let (a, b) = if a <= b { (a, b) } else { (b, a) };
                let (from, to) = (a.line.max(range.start), b.line.min(range.end - 1));
                if from <= to {
                    let a = if from == a.line { a } else { Pos { line: from, col: 0 } };
                    let b = if to == b.line { b } else { Pos { line: to, col: view.layout.line_text(to).chars().count() } };
                    let rects = span_rects(&view.layout, a, b, &measure);
                    view.marks.extend(rects.into_iter().map(|m| (m, selected, 1.0)));
                }
            }
        }
    }

    /// Where a point is in a porthole's text, held to its first and last lines.
    fn porthole_pos(&mut self, pane: PaneId, pid: u32, frame: Rect, x: f32, y: f32) -> Option<Pos> {
        let (cell, face) = (self.pane_cell(pane), self.pane_faces.face(pane).unwrap_or(crate::render::DEFAULT_FACE));
        let view = self.porthole_views.get(&(pane, pid))?;
        let gpu = self.gpu.as_mut()?;
        let r = RefCell::new(gpu.win.renderer_mut());
        let measure = |t: &str, f: Face, s: f32| r.borrow_mut().text_width_in(face, t, f == Face::Prose, s);
        let (ox, oy) = (frame.x + PORTHOLE_MARGIN - view.scroll_x, frame.y + PORTHOLE_MARGIN + cell.1);
        let last = view.layout.lines.len().checked_sub(1)?;
        if y < oy {
            return Some(Pos { line: 0, col: 0 });
        }
        Some(view.layout.position(x - ox, y - oy, &measure).unwrap_or(Pos { line: last, col: view.layout.line_text(last).chars().count() }))
    }

    /// A press on a porthole: its controls, or the start of a selection (or a link click).
    pub(super) fn porthole_press(&mut self, x: f32, y: f32) -> bool {
        let Some(&(pane, pid, c, frame)) = self.porthole_hits.iter().find(|h| h.3.contains(x, y)) else { return false };
        if c.close.contains(x, y) {
            if let Some(p) = self.panes.get_mut(&pane) {
                p.screen().close_porthole(pid);
            }
            self.porthole_views.remove(&(pane, pid));
            self.redraw();
            return true;
        }
        if c.language.contains(x, y) {
            self.show_language_list(pane, pid);
            return true;
        }
        if c.wide.contains(x, y) {
            if let Some(p) = self.panes.get_mut(&pane) && let Some(ph) = p.screen().portholes.get_mut(&pid) {
                ph.wide = !ph.wide;
                ph.sized = false;
            }
            if let Some(v) = self.porthole_views.get_mut(&(pane, pid)) {
                v.scroll_x = 0.0;
            }
            self.drop_porthole_selection(pane, pid);
            self.redraw();
            return true;
        }
        let Some(pos) = self.porthole_pos(pane, pid, frame, x, y) else { return true };
        self.clear_porthole_selections();
        if let Some(p) = self.panes.get_mut(&pane) {
            p.screen().select_in_porthole(pid, pos, pos);
        }
        let cell = self.pane_cell(pane);
        self.porthole_link = self.porthole_views.get(&(pane, pid)).and_then(|v| v.layout.link_at(pos)).map(|l| (pane, pid, l.to_string()));
        self.porthole_image = self.porthole_views.get(&(pane, pid)).and_then(|v| {
            let (img, ix, iy, iw, ih) = v.layout.image_span_at(pos)?;
            let ox = frame.x + PORTHOLE_MARGIN - v.scroll_x;
            let oy = frame.y + PORTHOLE_MARGIN + cell.1;
            Some((pane, pid, img.clone(), Rect { x: ox + ix, y: oy + iy, w: iw, h: ih }))
        });
        self.drag = Drag::Porthole { pane, id: pid, frame };
        self.redraw();
        true
    }

    pub(super) fn porthole_drag(&mut self, pane: PaneId, pid: u32, frame: Rect, x: f32, y: f32) {
        let Some(pos) = self.porthole_pos(pane, pid, frame, x, y) else { return };
        if let Some(p) = self.panes.get_mut(&pane)
            && let Some(sel) = p.screen().porthole_selection.as_mut().filter(|s| s.0 == pid) {
                sel.2 = pos;
            }
        self.redraw();
    }

    /// The button came up: a click with no drag drops the empty selection, or opens a link or image popover.
    pub(super) fn porthole_release(&mut self, pane: PaneId, pid: u32, event_loop: &ActiveEventLoop) {
        let link = self.porthole_link.take();
        let image = self.porthole_image.take();
        let Some(p) = self.panes.get_mut(&pane) else { return };
        let empty = p.screen().porthole_selection.is_none_or(|(_, a, b)| a == b);
        if !empty {
            return self.redraw();
        }
        p.screen().clear_porthole_selection();
        let base = p.screen().portholes.get(&pid).and_then(|ph| ph.base_dir.clone());
        if let Some((_, _, img, rect)) = image.filter(|(ip, iid, _, _)| *ip == pane && *iid == pid) {
            self.open_porthole_image(pane, &img, base.as_deref(), rect, event_loop);
        } else if let Some((_, _, l)) = link.filter(|(lp, lid, _)| *lp == pane && *lid == pid) {
            self.open_porthole_link(pane, &l, base.as_deref());
        }
        self.redraw();
    }

    /// A porthole laid out again: its selection's positions no longer mean the same text.
    fn drop_porthole_selection(&mut self, pane: PaneId, pid: u32) {
        if let Some(p) = self.panes.get_mut(&pane).filter(|p| p.screen().porthole_selection.is_some_and(|s| s.0 == pid)) {
            p.screen().clear_porthole_selection();
        }
    }

    pub(super) fn clear_porthole_selections(&mut self) {
        for p in self.panes.values_mut() {
            p.screen().clear_porthole_selection();
        }
    }

    /// Sideways scrolling in a Wide porthole (a sideways wheel, or Shift with the wheel).
    pub(super) fn porthole_wheel(&mut self, dx: f32, dy: f32) -> bool {
        let (x, y) = self.cursor;
        let Some(&(pane, pid, _, frame)) = self.porthole_hits.iter().find(|h| h.3.contains(x, y)) else { return false };
        let wide = self.panes.get(&pane).is_some_and(|p| p.screen().portholes.get(&pid).is_some_and(|ph| ph.wide));
        let amount = if dx != 0.0 { dx } else if self.mods.shift { dy } else { 0.0 };
        if !wide || amount == 0.0 {
            return false;
        }
        let cw = self.pane_cell(pane).0;
        if let Some(v) = self.porthole_views.get_mut(&(pane, pid)) {
            let max = (v.layout.width - (frame.w - 2.0 * PORTHOLE_MARGIN)).max(0.0);
            v.scroll_x = (v.scroll_x - amount * cw).clamp(0.0, max);
        }
        self.redraw();
        true
    }

    /// Copy, Copy with Styles, or Copy with Control Sequences of a porthole's selection.
    /// False when the pane has none.
    pub(super) fn copy_porthole_selection(&mut self, id: PaneId, how: CopyAs) -> bool {
        let Some(p) = self.panes.get(&id) else { return false };
        let Some((pid, a, b)) = p.screen().porthole_copy_selection() else { return false };
        let Some(view) = self.porthole_views.get(&(id, pid)) else { return false };
        let text = view.layout.text(a, b);
        let rows = view.layout.rows_between(a, b);
        let bg = p.screen().palette.bg;
        let result = match how {
            CopyAs::Plain => self.clipboard.as_mut().map(|cb| cb.set_text(text).map_err(|e| e.to_string())),
            CopyAs::ControlSequences => self.clipboard.as_mut().map(|cb| cb.set_text(crate::porthole::sgr(&rows)).map_err(|e| e.to_string())),
            CopyAs::Styles => {
                let styled: Vec<crate::styled_copy::Row> = rows
                    .iter()
                    .map(|(runs, hard)| crate::styled_copy::Row {
                        runs: runs.iter().map(|r| crate::styled_copy::Run { text: r.text.clone(), fg: r.color, bg, bold: r.bold, italic: r.italic, underline: r.underline, link: r.link.clone(), default_bg: true }).collect(),
                        hard_end: *hard,
                    })
                    .collect();
                let font = self.profile_of(id).map(|pr| pr.font("Normal Font")).unwrap_or(crate::profile::FontSpec { family: "Cascadia Mono".into(), size_pt: 12.0, features: Default::default() });
                let html = crate::styled_copy::cf_html(&crate::styled_copy::html(&styled, &font.family, font.size_pt, bg, crate::styled_copy::StyleOptions::from_globals(&self.globals)));
                let rtf = crate::styled_copy::rtf(&styled, &font.family, font.size_pt, crate::styled_copy::StyleOptions::from_globals(&self.globals));
                Some(crate::platform::clipboard::set(&text, &html, &rtf))
            }
        };
        if let Some(Err(e)) = result {
            self.banners.set("clipboard", format!("Copy failed: {e}"));
        }
        true
    }

    /// The language button: the candidates first, then every other language.
    fn show_language_list(&mut self, pane: PaneId, pid: u32) {
        let Some(mut first) = self.panes.get(&pane).and_then(|p| p.screen().portholes.get(&pid).map(|ph| ph.detected.candidates.clone())) else { return };
        first.sort_by_key(|l| l.name().to_lowercase());
        let rest: Vec<Language> = crate::porthole::detect::languages().into_iter().filter(|l| !first.contains(l)).collect();
        let mut items: Vec<Option<String>> = first.iter().map(|l| Some(l.name())).collect();
        if !first.is_empty() {
            items.push(None);
        }
        items.extend(rest.iter().map(|l| Some(l.name())));
        let mut all = first;
        all.extend(rest);
        self.porthole_languages = Some((pane, pid, all));
        self.show_porthole_languages(&items);
    }

    /// A language picked from the list: the porthole renders again and takes new rows.
    pub(super) fn porthole_language_picked(&mut self, id: &str) -> bool {
        let Some(i) = id.strip_prefix("porthole-lang:").and_then(|i| i.parse::<usize>().ok()) else { return false };
        let Some((pane, pid, list)) = self.porthole_languages.take() else { return true };
        if let (Some(lang), Some(p)) = (list.get(i), self.panes.get_mut(&pane))
            && let Some(ph) = p.screen().portholes.get_mut(&pid) {
                ph.detected.language = Some(lang.clone());
                ph.sized = false;
            }
        self.drop_porthole_selection(pane, pid);
        self.redraw();
        true
    }

    /// Opens a transient egui image preview popover for a clicked local image placeholder.
    fn open_porthole_image(&mut self, pane: PaneId, img: &render::ImageRef, base: Option<&str>, anchor_rect: Rect, event_loop: &ActiveEventLoop) {
        let allow_local = !self.remote_text(pane);
        let decoded = load_porthole_image(&img.source, base, allow_local);
        let dark = self.panes.get(&pane).is_none_or(|p| p.screen().is_dark());
        let back = self.current_window();
        self.enter_pane_window(pane);
        let work = self.monitor_rects().map(|(w, _)| w);
        let scale = f64::from(self.scale());
        self.image_popover = None;
        if let Some(g) = self.gpu.as_ref() {
            let origin = g.window.inner_position().unwrap_or_default();
            let at = (origin.x as f64 + f64::from(anchor_rect.x + anchor_rect.w / 2.0), origin.y as f64 + f64::from(anchor_rect.y));
            match crate::status_popover_ui::ImagePopover::open(event_loop, &g.shared(), decoded, &img.alt, at, work, scale, f64::from(g.win.max_texture_side()), dark) {
                Ok(w) => self.image_popover = Some((pane, w)),
                Err(e) => self.banners.set("window", format!("Could not open the image preview: {e}")),
            }
        }
        if let Some(w) = back {
            self.enter(w);
        }
    }

    /// Events for the porthole image preview popover. False for other windows.
    pub(super) fn image_popover_event(&mut self, window: winit::window::WindowId, event: &winit::event::WindowEvent) -> bool {
        let Some((_, p)) = self.image_popover.as_mut().filter(|(_, p)| p.id() == window) else { return false };
        if !p.event(event) {
            self.image_popover = None;
        }
        true
    }

    /// A link in a rendered document: web and mail links and local files, after asking
    /// (unless asked not to). In a remote pane the document is remote text (P10): only a web or
    /// mail link is asked; a file link may only download, whatever "Always" said.
    fn open_porthole_link(&mut self, pane: PaneId, link: &str, base: Option<&str>) {
        if self.remote_text(pane) {
            match crate::ssh_files::remote_doc_link(link) {
                crate::ssh_files::RemoteDocLink::Ask => {}
                crate::ssh_files::RemoteDocLink::Download(path) => {
                    if !self.secure_copy_text(pane, Some(&path)) {
                        self.banners.set("link", format!("{path} is on the remote host and cannot be downloaded from here."));
                    }
                    return;
                }
                crate::ssh_files::RemoteDocLink::Refuse => return self.banners.set("link", format!("Termurion opens only web and mail links from a remote document, not {link:?}.")),
            }
        }
        let Some(target) = crate::porthole::link_target(link, base) else {
            return self.banners.set("link", format!("Termurion opens web and mail links and local files only, not {link:?}."));
        };
        // The judge before the question: a link it refuses is not asked about (and is judged again at the answer).
        if let crate::porthole::LinkTarget::File(f) = &target
            && crate::localfs::LocalPath::judge(f).is_none() {
                return self.banners.set("link", crate::localfs::refused().to_string());
            }
        let (text, key) = crate::porthole::link_prompt(&target);
        if self.globals.bool(key) {
            return self.open_link_target(pane, &target);
        }
        if self.ask(pane, "porthole-link", &text, &["_Yes", "Always", "_No"], true) {
            self.porthole_link_asks.insert(pane, target);
        }
    }

    fn open_link_target(&mut self, pane: PaneId, target: &crate::porthole::LinkTarget) {
        let t = match target {
            crate::porthole::LinkTarget::Url(u) | crate::porthole::LinkTarget::File(u) => u.clone(),
        };
        // Asked again at the answer: the pane may have started framing since (P10).
        let web = matches!(target, crate::porthole::LinkTarget::Url(u) if crate::semantic::web_link(u));
        if self.remote_text(pane) && !web {
            return self.banners.set("link", format!("Termurion opens only web and mail links from a remote document, not {t:?}."));
        }
        let crate::porthole::LinkTarget::File(_) = target else {
            if let Err(e) = super::semantic_ui::shell_open(&t, false) {
                self.banners.set("link", format!("Could not open {t}: {e}"));
            }
            return;
        };
        // A document's file link is outside text (judge round 5): the judge is the gate, here at
        // the answer, before Explorer or the shell sees it (a mapped drive or a link to a share is refused).
        let Some(file) = crate::localfs::LocalPath::judge(&t) else {
            return self.banners.set("link", crate::localfs::refused().to_string());
        };
        // A program or script a document links to is shown in Explorer, never run.
        if crate::porthole::link_action(target) == crate::porthole::LinkAction::Reveal {
            return self.reveal_in_explorer(&file.path().to_string_lossy());
        }
        if let Err(e) = crate::localfs::open_with_shell(&file, None, false) {
            self.banners.set("link", format!("Could not open {t}: {e}"));
        }
    }

    /// The link bar's answer. False for other bars.
    pub(super) fn porthole_link_bar(&mut self, pane: PaneId, id: &str, button: Option<&str>) -> bool {
        if id != "porthole-link" {
            return false;
        }
        let Some(target) = self.porthole_link_asks.remove(&pane) else { return true };
        match button {
            Some("_Yes") => self.open_link_target(pane, &target),
            Some("Always") => {
                let (_, key) = crate::porthole::link_prompt(&target);
                self.globals.set(key, toml::Value::Boolean(true));
                self.save_globals();
                self.open_link_target(pane, &target);
            }
            _ => {}
        }
        true
    }

    /// The portholes on a pane's rows in view: id, frame, and the pane's text area.
    fn porthole_frames(&self, id: PaneId, rect: Rect, cell: (f32, f32)) -> Vec<(u32, Rect, Rect, usize)> {
        let Some(p) = self.panes.get(&id) else { return Vec::new() };
        let s = p.screen();
        if s.term().mode().contains(alacritty_terminal::term::TermMode::ALT_SCREEN) || s.portholes.is_empty() {
            return Vec::new();
        }
        let g = s.term().grid();
        let off = g.display_offset() as i32;
        let (top_line, lines) = (-(g.history_size() as i32), g.screen_lines() as i32);
        let inner = self.text_rect(id, rect);
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for r in 0..lines {
            let line = r - off;
            let pid = g[Line(line)].porthole();
            if pid == 0 || !seen.insert(pid) {
                continue;
            }
            let Some(ph) = s.portholes.get(&pid) else { continue };
            let mut top = line;
            while top > top_line && g[Line(top - 1)].porthole() == pid {
                top -= 1;
            }
            let mut bottom = line;
            while bottom < lines - 1 && g[Line(bottom + 1)].porthole() == pid {
                bottom += 1;
            }
            let found = (bottom - top + 1) as u32;
            let start = frame_top(top, found, ph.rows, top == top_line);
            let frame = Rect { x: inner.x, y: inner.y + (start + off) as f32 * cell.1 + 4.0, w: inner.w, h: (bottom - start + 1) as f32 * cell.1 - 8.0 };
            // The porthole's first row in buffer numbering, from what this walk already found.
            out.push((pid, frame, inner, buffer_row(top, top_line)));
        }
        out
    }

    /// Draws the portholes on a pane's rows in view. The drawn ones, for clicks.
    pub(super) fn draw_portholes(&self, frame: &mut Frame, id: PaneId, rect: Rect, cell: (f32, f32)) -> Vec<PortholeHit> {
        let Some(p) = self.panes.get(&id) else { return Vec::new() };
        let frames = self.porthole_frames(id, rect, cell);
        let s = p.screen();
        let mut hits = Vec::new();
        for (pid, prect, inner, _) in frames {
            let (Some(ph), Some(view)) = (s.portholes.get(&pid), self.porthole_views.get(&(id, pid))) else { continue };
            let content_y = prect.y + PORTHOLE_MARGIN + cell.1;
            let shown = view.layout.visible(inner.y - content_y, inner.y + inner.h - content_y);
            let name = ph.detected.language.as_ref().map_or("Plain text".to_string(), |l| l.name());
            let chrome = scene::PortholeChrome { fg: s.palette.fg, bg: s.palette.bg, language: &name, wide: ph.wide, scroll_x: view.scroll_x };
            let controls = scene::porthole(frame, prect, inner, shown, &view.marks, &chrome, cell);
            hits.push((id, pid, controls, prect));
        }
        hits
    }
}

/// Loads a local or `data:` Markdown image only when clicked (never called during layout).
pub(super) fn load_porthole_image(source: &str, base_dir: Option<&str>, allow_local: bool) -> Result<crate::images::Decoded, String> {
    use base64::Engine;
    const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
    let unavailable = || format!("Couldn\u{2019}t show \u{201c}{source}\u{201d}. Only images in files on this computer can be shown, and web images are never downloaded.");
    let trimmed = source.trim();
    if trimmed.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
        let Some((header, payload)) = trimmed.split_once(',') else { return Err(unavailable()) };
        if !header.to_ascii_lowercase().ends_with(";base64") || payload.len() > (MAX_IMAGE_BYTES as usize * 4 / 3 + 4) {
            return Err(unavailable());
        }
        let compact: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = base64::engine::general_purpose::STANDARD.decode(&compact).map_err(|_| unavailable())?;
        return crate::images::decode(&bytes).map_err(|_| unavailable());
    }
    if !allow_local {
        return Err(unavailable());
    }
    let decoded = crate::porthole::percent_decode(trimmed);
    let Some(crate::porthole::LinkTarget::File(path)) = crate::porthole::link_target(&decoded, base_dir) else {
        return Err(unavailable());
    };
    let Some(local) = crate::localfs::LocalPath::judge(&path) else {
        return Err(unavailable());
    };
    let Ok(st) = crate::localfs::stat(&local) else {
        return Err(unavailable());
    };
    if st.is_dir || st.len > MAX_IMAGE_BYTES {
        return Err(unavailable());
    }
    let bytes = crate::localfs::read(&local).map_err(|_| unavailable())?;
    crate::images::decode(&bytes).map_err(|_| unavailable())
}

#[cfg(test)]
mod tests {
    /// Perf rule: the frame's find marks take each porthole's row from the walk `porthole_frames` already
    /// makes. They never look a porthole up from the oldest scrollback line (`porthole_rows`), which would
    /// cost O(scrollback) per visible porthole per frame while Find has a query.
    #[test]
    fn find_marks_never_walk_the_scrollback() {
        assert_eq!(super::buffer_row(-7, -10), 3);
        assert_eq!(super::buffer_row(0, 0), 0);
        let src = include_str!("porthole_ui.rs");
        let marks = &src[src.find("fn porthole_marks").unwrap()..];
        let marks = &marks[..marks.find("\n    }\n").unwrap()];
        for banned in ["porthole_rows(", "porthole_buffer_row(", "history_size", "primary_grid"] {
            assert!(!marks.contains(banned), "porthole_marks calls {banned}");
        }
        assert!(marks.contains("for (pid, frame, inner, row) in self.porthole_frames("), "the row comes with the frame");
        // Asked only for a pane whose Find has a query.
        assert!(marks.contains("queries.keys().map("));
        // porthole_frames itself scans only the visible rows (0..lines) and never walks the scrollback.
        let frames = &src[src.find("fn porthole_frames(").unwrap()..];
        let frames = &frames[..frames.find("\n    }\n").unwrap()];
        for banned in ["porthole_rows(", "porthole_buffer_row(", "for r in top_line"] {
            assert!(!frames.contains(banned), "porthole_frames calls {banned}");
        }
        assert!(frames.contains("s.portholes.is_empty()") && frames.contains("for r in 0..lines"), "bounded to visible lines");
    }

    #[test]
    fn a_porthole_cut_at_the_buffer_top_keeps_its_tail_in_place() {
        assert_eq!(super::frame_top(-3, 5, 5, false), -3, "whole: where its rows start");
        assert_eq!(super::frame_top(-3, 2, 5, true), -6, "3 rows gone above: the frame starts 3 rows higher");
        assert_eq!(super::frame_top(-3, 2, 5, false), -3, "rows below the buffer top are never missing");
    }

    #[test]
    fn image_popover_loader_gates_remote_and_local_paths() {
        use base64::Engine;
        let td = crate::test_tmp::TempDir::new("ph-img");
        let dir = td.to_path_buf();
        let img = image::RgbaImage::from_pixel(4, 3, image::Rgba([10, 20, 30, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png_bytes = png.into_inner();
        std::fs::write(dir.join("pic.png"), &png_bytes).unwrap();
        let base = dir.to_string_lossy().to_string();

        // Local session loads relative local image after localfs judgment.
        let ok = super::load_porthole_image("pic.png", Some(&base), true).unwrap();
        assert_eq!((ok.width, ok.height), (4, 3));

        // Remote session refuses local filesystem images, even with valid base_dir.
        assert!(super::load_porthole_image("pic.png", Some(&base), false).is_err());

        // Remote URLs and UNC paths are never fetched or opened.
        assert!(super::load_porthole_image("https://example.com/a.png", Some(&base), true).is_err());
        assert!(super::load_porthole_image("\\\\server\\share\\a.png", Some(&base), true).is_err());

        // Embedded data: URLs decode in memory even when local files are disallowed.
        let data_url = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(&png_bytes));
        let embedded = super::load_porthole_image(&data_url, None, false).unwrap();
        assert_eq!((embedded.width, embedded.height), (4, 3));
    }
}
