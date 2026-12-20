//! Reduce Flicker (iTerm2's temporary double buffer): while a program hides the cursor, the
//! pane keeps showing its last drawn picture for up to `HOLD`, so a half-drawn update is not
//! seen. Pure model; the app keeps the pictures (`Pane.held`) and draws them.

use crate::layout::{PaneId, Rect};
use crate::scene;
use std::time::{Duration, Instant};

/// How long a held picture may last (`kTimeToKeepSavedGrid`, iTermTemporaryDoubleBufferedGridController.m).
pub const HOLD: Duration = Duration::from_millis(200);

/// A pane's last live picture: its slice of the frame.
#[derive(Clone, Debug)]
pub struct Held {
    /// When the picture was drawn.
    pub since: Instant,
    /// The pane's rect and screen when it was drawn: a picture of another geometry or screen
    /// is not shown (iTerm2 resets the saved grid on a resize and on an alt screen switch).
    pub rect: Rect,
    pub alt_screen: bool,
    /// The renderer face and cell the picture was drawn in: a zoom, a font edit or a pane moved
    /// to another window changes them, and the old picture is then not shown.
    pub face: u16,
    pub cell: (f32, f32),
    pub quads: Vec<scene::Quad>,
    pub images_below: Vec<scene::ImageQuad>,
    pub images: Vec<scene::ImageQuad>,
    pub rows: Vec<scene::TextRow>,
    pub overlay: Vec<scene::Quad>,
    /// Underline and strikethrough strokes (they draw after the text, so they are part of the picture).
    pub underlines: Vec<scene::Quad>,
    pub strikes: Vec<scene::Quad>,
    /// Box and block glyphs (they draw with the text, so a hold must keep them).
    pub glyphs: Vec<scene::CellGlyph>,
    pub images_over: Vec<scene::ImageQuad>,
}

/// Where a pane's own part of the frame starts: the place at the end of each list before it
/// draws (places that rows deferred before them move, `scene::Frame::at`).
#[derive(Clone, Copy, Debug)]
pub struct Marks {
    quads: scene::Mark,
    images_below: scene::Mark,
    images: scene::Mark,
    rows: scene::Mark,
    overlay: scene::Mark,
    underlines: scene::Mark,
    strikes: scene::Mark,
    glyphs: scene::Mark,
    images_over: scene::Mark,
}

impl Marks {
    pub fn of(frame: &scene::Frame) -> Marks {
        use scene::List;
        Marks {
            quads: frame.mark(List::Quads),
            images_below: frame.mark(List::ImagesBelow),
            images: frame.mark(List::Images),
            rows: frame.mark(List::Rows),
            overlay: frame.mark(List::Overlay),
            underlines: frame.mark(List::Underlines),
            strikes: frame.mark(List::Strikes),
            glyphs: frame.mark(List::Glyphs),
            images_over: frame.mark(List::ImagesOver),
        }
    }
}

/// The oldest a held picture may be, measured back from the moment the cursor was hidden: the
/// longest frame period (an idle pane draws once a second). A pane in a background tab or a
/// hidden window keeps a picture from its last visit, which must never be shown.
pub const FRESH: Duration = Duration::from_secs(1);

#[allow(clippy::too_many_arguments)]
fn meta_usable(since: Instant, rect: Rect, alt_screen: bool, face: u16, cell: (f32, f32), cur_rect: Rect, cur_alt: bool, cur_face: u16, cur_cell: (f32, f32), hidden_at: Option<Instant>) -> bool {
    rect == cur_rect && alt_screen == cur_alt && face == cur_face && cell == cur_cell && hidden_at.is_some_and(|t| t.saturating_duration_since(since) <= FRESH)
}

/// Lightweight `Copy` bounds of a pane's slice in the frame kept by `SceneCache`, recorded on
/// visible-cursor `EnteringCommand` frames with zero vector allocations.
#[derive(Clone, Copy, Debug)]
pub struct SliceBounds {
    pub build_id: u64,
    pub since: Instant,
    pub rect: Rect,
    pub alt_screen: bool,
    pub face: u16,
    pub cell: (f32, f32),
    pub start: Marks,
    pub end: Marks,
}

impl SliceBounds {
    pub fn usable(&self, rect: Rect, alt_screen: bool, face: u16, cell: (f32, f32), hold_at: Option<Instant>) -> bool {
        meta_usable(self.since, self.rect, self.alt_screen, self.face, self.cell, rect, alt_screen, face, cell, hold_at)
    }

    /// Extracts the pane's `Held` snapshot from the settled `frame`, returning `None` if `frame`
    /// was modified by `cut_*` / `lay_over` after drawing or if indices fall out of range.
    pub fn extract(&self, frame: &scene::Frame) -> Option<Held> {
        if frame.was_cut() {
            return None;
        }
        let span = |from: scene::Mark, to: scene::Mark| frame.at(from)..frame.at(to);
        Some(Held {
            since: self.since,
            rect: self.rect,
            alt_screen: self.alt_screen,
            face: self.face,
            cell: self.cell,
            quads: frame.quads.get(span(self.start.quads, self.end.quads))?.to_vec(),
            images_below: frame.images_below.get(span(self.start.images_below, self.end.images_below))?.to_vec(),
            images: frame.images.get(span(self.start.images, self.end.images))?.to_vec(),
            rows: frame.rows.get(span(self.start.rows, self.end.rows))?.to_vec(),
            overlay: frame.overlay.get(span(self.start.overlay, self.end.overlay))?.to_vec(),
            underlines: frame.underlines.get(span(self.start.underlines, self.end.underlines))?.to_vec(),
            strikes: frame.strikes.get(span(self.start.strikes, self.end.strikes))?.to_vec(),
            glyphs: frame.glyphs.get(span(self.start.glyphs, self.end.glyphs))?.to_vec(),
            images_over: frame.images_over.get(span(self.start.images_over, self.end.images_over))?.to_vec(),
        })
    }
}

impl Held {
    /// The pane's slice of `frame`: everything drawn since `from`.
    pub fn slice(frame: &scene::Frame, from: &Marks, since: Instant, rect: Rect, alt_screen: bool, face: u16, cell: (f32, f32)) -> Held {
        Held {
            since,
            rect,
            alt_screen,
            face,
            cell,
            quads: frame.quads[frame.at(from.quads)..].to_vec(),
            images_below: frame.images_below[frame.at(from.images_below)..].to_vec(),
            images: frame.images[frame.at(from.images)..].to_vec(),
            rows: frame.rows[frame.at(from.rows)..].to_vec(),
            overlay: frame.overlay[frame.at(from.overlay)..].to_vec(),
            underlines: frame.underlines[frame.at(from.underlines)..].to_vec(),
            strikes: frame.strikes[frame.at(from.strikes)..].to_vec(),
            glyphs: frame.glyphs.get(frame.at(from.glyphs)..).map_or_else(Vec::new, <[_]>::to_vec),
            images_over: frame.images_over[frame.at(from.images_over)..].to_vec(),
        }
    }

    /// Draws the held picture into `frame` again.
    pub fn replay(&self, frame: &mut scene::Frame) {
        if self.face != crate::render::DEFAULT_FACE && !frame.face_heights.iter().any(|(f, _)| *f == self.face) {
            frame.face_heights.push((self.face, self.cell.1));
        }
        frame.quads.extend(self.quads.iter().copied());
        frame.images_below.extend(self.images_below.iter().cloned());
        frame.images.extend(self.images.iter().cloned());
        frame.rows.extend(self.rows.iter().cloned());
        frame.overlay.extend(self.overlay.iter().copied());
        frame.underlines.extend(self.underlines.iter().copied());
        frame.strikes.extend(self.strikes.iter().copied());
        frame.glyphs.extend(self.glyphs.iter().cloned());
        frame.images_over.extend(self.images_over.iter().cloned());
    }

    /// Whether this picture may stand in for the pane now: drawn for this rect, screen, face and
    /// cell, and not older than `FRESH` before the cursor was hidden.
    pub fn usable(&self, rect: Rect, alt_screen: bool, face: u16, cell: (f32, f32), hidden_at: Option<Instant>) -> bool {
        meta_usable(self.since, self.rect, self.alt_screen, self.face, self.cell, rect, alt_screen, face, cell, hidden_at)
    }
}

/// Whether the pane shows its held picture now: Reduce Flicker is on, the cursor has been
/// hidden, and less than `HOLD` has passed since.
pub fn holding(enabled: bool, hidden_at: Option<Instant>, now: Instant) -> bool {
    enabled && hidden_at.is_some_and(|t| now.saturating_duration_since(t) < HOLD)
}

/// Whether `ParseWhileDrawing` (`Frame::defer`) stays enabled for this pane: blocked only when
/// `Reduce Flicker` is on or a hold is actively engaged (`hold_at.is_some()`), never while the
/// cursor is visible at a prompt.
pub fn defer_allowed(reduce: bool, hold_at: Option<Instant>) -> bool {
    !reduce && hold_at.is_none()
}

/// Whether the pane records lightweight `Copy` `SliceBounds` on a live visible-cursor frame so
/// `HoldScreenDuringPromptRepaint` can replay the pre-repaint picture if `DECRST 25` arrives.
pub fn should_record_slice(reduce: bool, hold_repaint: bool, alt_screen: bool, entering_command: bool, hold_at: Option<Instant>) -> bool {
    !reduce && hold_repaint && !alt_screen && entering_command && hold_at.is_none()
}

/// The active hold start instant at `now` (from `Reduce Flicker`, else `HoldScreenDuringPromptRepaint`).
pub fn hold_start(reduce: bool, hidden_at: Option<Instant>, hold_repaint: bool, repaint_hold_at: Option<Instant>, now: Instant) -> Option<Instant> {
    if holding(reduce, hidden_at, now) {
        hidden_at
    } else if holding(hold_repaint, repaint_hold_at, now) {
        repaint_hold_at
    } else {
        None
    }
}

/// Ends the holds that are due at `now`; returns those panes, so each one's own window can be
/// asked for a frame (a pane of a parked window is released too).
pub fn release_holds<'a>(panes: impl Iterator<Item = (PaneId, &'a mut Option<Instant>)>, now: Instant) -> Vec<PaneId> {
    let mut out = Vec::new();
    for (id, until) in panes {
        if until.is_some_and(|t| t <= now) {
            *until = None;
            out.push(id);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flicker_hold_follows_iterm2() {
        let t = Instant::now();
        assert!(holding(true, Some(t), t + Duration::from_millis(150)));
        assert!(!holding(true, Some(t), t + Duration::from_millis(200)));
        assert!(!holding(true, Some(t), t + Duration::from_millis(900)));
        assert!(!holding(false, Some(t), t));
        assert!(!holding(true, None, t));
    }

    fn rect(w: f32) -> Rect {
        Rect { x: 0.0, y: 0.0, w, h: 100.0 }
    }

    fn held(since: Instant, r: Rect, alt: bool) -> Held {
        Held { since, rect: r, alt_screen: alt, face: 0, cell: (8.0, 16.0), quads: vec![], images_below: vec![], images: vec![], rows: vec![], overlay: vec![], underlines: vec![], strikes: vec![], glyphs: vec![], images_over: vec![] }
    }

    /// Final review 1: every due hold is released and named, the others stay.
    #[test]
    fn release_holds_names_the_panes_whose_hold_ended() {
        let t = Instant::now();
        let (mut a, mut b, mut c) = (Some(t), Some(t + Duration::from_millis(150)), None);
        let released = release_holds([(1, &mut a), (2, &mut b), (3, &mut c)].into_iter(), t + Duration::from_millis(10));
        assert_eq!(released, vec![1]);
        assert_eq!((a, b.is_some(), c), (None, true, None));
    }

    /// Final review 2: a held picture is shown only for its own geometry and screen, and only
    /// when it is recent at the time the cursor was hidden.
    #[test]
    fn a_held_picture_is_used_only_while_it_still_fits() {
        let t = Instant::now();
        let hidden = Some(t + Duration::from_millis(30));
        let h = held(t, rect(500.0), false);
        let cell = (8.0, 16.0);
        assert!(h.usable(rect(500.0), false, 0, cell, hidden));
        assert!(!h.usable(rect(400.0), false, 0, cell, hidden), "a resize ends the hold");
        assert!(!h.usable(rect(500.0), true, 0, cell, hidden), "an alt screen switch ends the hold");
        let old = held(t, rect(500.0), false);
        assert!(!old.usable(rect(500.0), false, 0, cell, Some(t + FRESH + Duration::from_millis(1))), "a picture from a past visit is not shown");
        assert!(!h.usable(rect(500.0), false, 0, cell, None));
        // 13n final 5: a per-pane zoom (another cell), a font edit or a move to another window
        // (another face) ends the hold too.
        assert!(!h.usable(rect(500.0), false, 0, (16.0, 32.0), hidden), "a zoom ends the hold");
        assert!(!h.usable(rect(500.0), false, 3, cell, hidden), "another face ends the hold");
    }

    /// B1(c): a Reduce Flicker hold keeps the pane's box glyphs, and only its own.
    #[test]
    fn held_slice_keeps_box_glyphs() {
        let g = |x: f32| scene::CellGlyph { c: '\u{2500}', rect: Rect { x, y: 0.0, w: 10.0, h: 20.0 }, color: crate::palette::rgb(1, 2, 3), face: 0, clip: rect(100.0) };
        let mut frame = scene::Frame::default();
        frame.glyphs.push(g(500.0));
        let from = Marks::of(&frame);
        frame.glyphs.push(g(0.0));
        frame.glyphs.push(g(10.0));
        let t = Instant::now();
        let held = Held::slice(&frame, &from, t, rect(100.0), false, 0, (8.0, 16.0));
        assert_eq!(held.glyphs, vec![g(0.0), g(10.0)], "the slice has the pane's glyphs, not the ones drawn before it");
        let mut next = scene::Frame::default();
        held.replay(&mut next);
        assert_eq!(next.glyphs, held.glyphs, "a hold shows the box glyphs again");
    }

    #[test]
    fn prompt_repaint_hold_decisions() {
        let t = Instant::now();
        // `defer` stays enabled when HoldScreenDuringPromptRepaint is true and cursor is visible.
        assert!(defer_allowed(false, None));
        assert!(!defer_allowed(false, Some(t)));
        assert!(!defer_allowed(true, None));

        // Recording Copy SliceBounds replaces per-frame Held::slice cloning on visible-cursor prompts.
        assert!(!should_record_slice(false, true, false, false, None), "outside EnteringCommand stays zero-cost");
        assert!(!should_record_slice(false, true, true, true, None), "alt screen does not record");
        assert!(!should_record_slice(false, false, false, true, None), "setting off does not record");
        assert!(!should_record_slice(false, true, false, true, Some(t)), "already holding does not overwrite slice");
        assert!(!should_record_slice(true, true, false, true, None), "Reduce Flicker uses Held::slice directly");
        assert!(should_record_slice(false, true, false, true, None));

        assert_eq!(hold_start(false, Some(t), true, Some(t), t + Duration::from_millis(50)), Some(t));
        assert_eq!(hold_start(false, Some(t), true, Some(t), t + HOLD), None);
        assert_eq!(hold_start(false, Some(t), false, Some(t), t + Duration::from_millis(50)), None);
        assert_eq!(hold_start(true, Some(t), false, None, t + Duration::from_millis(50)), Some(t));
    }

    #[test]
    fn slice_bounds_extracts_pane_slice_and_rejects_cut_frames() {
        let g = |x: f32| scene::CellGlyph { c: '\u{2500}', rect: Rect { x, y: 0.0, w: 10.0, h: 20.0 }, color: crate::palette::rgb(1, 2, 3), face: 0, clip: rect(100.0) };
        let mut frame = scene::Frame::default();
        frame.glyphs.push(g(10.0));
        let start = Marks::of(&frame);
        frame.glyphs.push(g(20.0));
        frame.glyphs.push(g(30.0));
        let end = Marks::of(&frame);
        frame.glyphs.push(g(40.0));
        let t = Instant::now();
        let bounds = SliceBounds { build_id: 7, since: t, rect: rect(100.0), alt_screen: false, face: 0, cell: (8.0, 16.0), start, end };
        assert!(bounds.usable(rect(100.0), false, 0, (8.0, 16.0), Some(t + Duration::from_millis(20))));
        let extracted = bounds.extract(&frame).expect("valid frame extracts pane slice");
        assert_eq!(extracted.glyphs, vec![g(20.0), g(30.0)]);

        frame.mark_cut();
        assert!(bounds.extract(&frame).is_none(), "cut frame falls back cleanly");
    }
}
