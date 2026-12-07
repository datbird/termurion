//! Floating panes: per-tab panes that sit above the tiled layout, with cell-grid frames,
//! z-order, maximize/restore, hide/show, and front-to-back hit testing (`FloatingPaneGeometry.swift`,
//! `FloatingPaneLayout.swift`, `iTermFloatingPaneView.swift`, `PTYTab.m`).

use crate::layout::{PaneId, Rect};

/// Minimum grid a float may take (`FloatingPaneGrid.minimum`).
pub const MIN_COLS: u16 = 10;
pub const MIN_ROWS: u16 = 3;

/// Initial size fraction of the tab container (`FloatingPaneGeometry.initialFraction`).
pub const INITIAL_FRACTION: f32 = 0.8;

/// Visual chrome dimensions in points (`iTermFloatingPaneView.swift`, `FloatingPaneOutlineView`).
pub const OUTLINE_PT: f32 = 1.0;
pub const RESIZE_BAND_PT: f32 = 6.0;
pub const FLUSH_BAND_INSET_PT: f32 = 6.0;
pub const FLUSH_TOP_GRAB_PT: f32 = 2.0;
pub const CORNER_LEN_PT: f32 = RESIZE_BAND_PT * 4.0;
pub const SHADOW_ALPHA: f32 = 0.4;
pub const SHADOW_RADIUS_PT: f32 = 8.0;
pub const SHADOW_OFFSET_Y_PT: f32 = 3.0;

/// FloatingPane.* localized strings (`FloatingPaneBuiltInFunctions.swift`, `iTermFloatingPaneView.swift`).
pub const ERR_NOT_A_FLOAT: &str = "The session is not in a floating pane";
pub const ERR_NO_SUCH_TAB: &str = "No such tab";
pub const ERR_CANNOT_CREATE: &str = "Can\u{2019}t add a floating pane to this tab now";
pub const ERR_NO_SUCH_PROFILE: &str = "No such profile";
pub const ERR_CREATE_FAILED: &str = "Failed to create the floating pane";
pub const ERR_CANNOT_DOCK: &str = "Can\u{2019}t dock this floating pane now";
pub const ERR_INVALID_FRAME: &str = "Invalid frame";
pub const ERR_CANNOT_RESIZE: &str = "Can\u{2019}t move or resize this floating pane now";
pub const HIDE_TITLE_BAR: &str = "Hide Title Bar";
pub const SHOW_TITLE_BAR: &str = "Show Title Bar";

/// Hover help text for the hidden-floats indicator (`iTermIndicatorsHelper.m:414`).
pub fn hidden_indicator_help(count: usize) -> String {
    if count == 1 {
        "1 floating pane is hidden.".to_string()
    } else {
        format!("{count} floating panes are hidden.")
    }
}

/// Cell-grid placement in visual coordinates (top-left origin relative to tab pane area, y down).
/// The grid `(cols, rows)` is canonical; pixel size is derived from cell metrics plus chrome.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellRect {
    pub x: f32,
    pub y: f32,
    pub cols: u16,
    pub rows: u16,
}

impl CellRect {
    pub fn new(x: f32, y: f32, cols: u16, rows: u16) -> Self {
        Self { x, y, cols, rows }
    }
}

/// Converts between a float's canonical grid and its pixel outline frame (`FloatingPaneMetrics`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub cell: (f32, f32),
    pub chrome: (f32, f32),
}

impl Metrics {
    fn cell_w(self) -> f32 {
        self.cell.0.max(1.0)
    }

    fn cell_h(self) -> f32 {
        self.cell.1.max(1.0)
    }

    /// Pixel outline size for `grid`.
    pub fn frame_size(self, cols: u16, rows: u16) -> (f32, f32) {
        (f32::from(cols) * self.cell_w() + self.chrome.0, f32::from(rows) * self.cell_h() + self.chrome.1)
    }

    /// Largest grid whose frame fits in `(w, h)` (not clamped to minimum).
    pub fn grid_fitting(self, w: f32, h: f32) -> (u16, u16) {
        let cols = ((w - self.chrome.0) / self.cell_w()).floor().max(0.0) as u16;
        let rows = ((h - self.chrome.1) / self.cell_h()).floor().max(0.0) as u16;
        (cols, rows)
    }

    /// Minimum pixel outline size (`MIN_COLS` x `MIN_ROWS` plus chrome).
    pub fn minimum_frame_size(self) -> (f32, f32) {
        self.frame_size(MIN_COLS, MIN_ROWS)
    }

    /// Clamps `grid` between `min` and `max` (at least `min` on each axis).
    pub fn clamp_grid(cols: u16, rows: u16, min: (u16, u16), max: (u16, u16)) -> (u16, u16) {
        (cols.clamp(min.0, max.0.max(min.0)), rows.clamp(min.1, max.1.max(min.1)))
    }

    /// Largest grid fitting in `container`, at least `(MIN_COLS, MIN_ROWS)`.
    pub fn maximum_grid(self, container_w: f32, container_h: f32) -> (u16, u16) {
        let fit = self.grid_fitting(container_w, container_h);
        Self::clamp_grid(fit.0, fit.1, (MIN_COLS, MIN_ROWS), fit)
    }

    /// Initial placement for a new float: 80% of container rounded down to whole cells, centered.
    pub fn initial_placement(self, container_w: f32, container_h: f32) -> CellRect {
        let target = (container_w * INITIAL_FRACTION, container_h * INITIAL_FRACTION);
        let fit = self.grid_fitting(target.0, target.1);
        let max_g = self.maximum_grid(container_w, container_h);
        let (cols, rows) = Self::clamp_grid(fit.0, fit.1, (MIN_COLS, MIN_ROWS), max_g);
        let (w, h) = self.frame_size(cols, rows);
        let x = ((container_w - w) / 2.0).floor();
        let y = ((container_h - h) / 2.0).floor();
        let (cx, cy) = clamp_origin(x, y, w, h, container_w, container_h);
        CellRect::new(cx, cy, cols, rows)
    }

    /// Visual outline `Rect` inside `area` for `cell_rect`.
    pub fn rect_in(self, area: Rect, cell_rect: CellRect, maximized: bool) -> Rect {
        if maximized {
            return area;
        }
        let (w, h) = self.frame_size(cell_rect.cols, cell_rect.rows);
        let (cx, cy) = clamp_origin(cell_rect.x, cell_rect.y, w, h, area.w, area.h);
        Rect { x: area.x + cx, y: area.y + cy, w: w.min(area.w).max(0.0), h: h.min(area.h).max(0.0) }
    }
}

/// Moves origin the least distance that puts `(w, h)` inside `container`; an oversize float pins
/// its top-left to `(0, 0)` so its title bar stays reachable (`FloatingPaneGeometry.clamp`).
pub fn clamp_origin(x: f32, y: f32, w: f32, h: f32, container_w: f32, container_h: f32) -> (f32, f32) {
    (x.min(container_w - w).max(0.0), y.min(container_h - h).max(0.0))
}

/// Whether `(x, y, w, h)` touches the container's right and bottom edges (`anchoredEdges`).
pub fn anchored_edges(x: f32, y: f32, w: f32, h: f32, container_w: f32, container_h: f32) -> (bool, bool) {
    let tolerance = 0.5;
    ((x + w - container_w).abs() < tolerance, (y + h - container_h).abs() < tolerance)
}

/// Placement from a saved arrangement, applied once the tab has a nonzero container size.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingRestore {
    pub frame: Rect,
    pub container: (f32, f32),
    pub saved_frame: Option<Rect>,
    pub grid: Option<(u16, u16)>,
}

/// One floating pane inside a tab.
#[derive(Clone, Debug, PartialEq)]
pub struct Float {
    pub pane: PaneId,
    pub frame: CellRect,
    /// Pre-maximize `CellRect` while maximized.
    pub maximized: Option<CellRect>,
    /// Whether the title bar is shown (always true for native floats).
    pub title_bar: bool,
    /// Grid remembered when a small container forced shrinking.
    pub desired_grid: Option<(u16, u16)>,
    /// Origin remembered per axis when clamping pushed the float away from where it was placed.
    pub desired_origin: (Option<f32>, Option<f32>),
    /// Whether the float was placed flush against the right / bottom edges.
    pub anchored: (bool, bool),
    /// Arrangement placement waiting for first container layout.
    pub pending_restore: Option<PendingRestore>,
}

impl Float {
    pub fn new(pane: PaneId, frame: CellRect) -> Self {
        Self {
            pane,
            frame,
            maximized: None,
            title_bar: true,
            desired_grid: None,
            desired_origin: (None, None),
            anchored: (false, false),
            pending_restore: None,
        }
    }

    pub fn is_maximized(&self) -> bool {
        self.maximized.is_some()
    }

    pub fn rect(&self, area: Rect, metrics: Metrics) -> Rect {
        metrics.rect_in(area, self.frame, self.is_maximized())
    }
}

/// Per-tab collection of floating panes, ordered back-to-front (`list[0]` backmost, last frontmost).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Floats {
    pub list: Vec<Float>,
    pub hidden: bool,
}

impl Floats {
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn contains(&self, pane: PaneId) -> bool {
        self.list.iter().any(|f| f.pane == pane)
    }

    pub fn get(&self, pane: PaneId) -> Option<&Float> {
        self.list.iter().find(|f| f.pane == pane)
    }

    pub fn get_mut(&mut self, pane: PaneId) -> Option<&mut Float> {
        self.list.iter_mut().find(|f| f.pane == pane)
    }

    /// Floating pane ids in back-to-front order.
    pub fn panes(&self) -> impl Iterator<Item = PaneId> + '_ {
        self.list.iter().map(|f| f.pane)
    }

    /// Adds `float` at the front and reveals floats if hidden.
    pub fn push(&mut self, float: Float) {
        self.list.push(float);
        self.hidden = false;
    }

    /// Inserts `float` just behind the backmost pane from `in_front` still present, else at the
    /// front (`restoreZOrderOfFloatingPane:`, iTerm2 `6f2d987b3`).
    pub fn insert_preserving_order(&mut self, float: Float, in_front: &[PaneId]) {
        self.hidden = false;
        for front in in_front {
            if let Some(idx) = self.list.iter().position(|f| f.pane == *front) {
                self.list.insert(idx, float);
                return;
            }
        }
        self.list.push(float);
    }

    pub fn remove(&mut self, pane: PaneId) -> Option<Float> {
        let idx = self.list.iter().position(|f| f.pane == pane)?;
        Some(self.list.remove(idx))
    }

    /// Moves `pane` to the front (last index). Returns true if order changed.
    pub fn bring_to_front(&mut self, pane: PaneId) -> bool {
        let Some(idx) = self.list.iter().position(|f| f.pane == pane) else { return false };
        if idx + 1 == self.list.len() {
            return false;
        }
        let item = self.list.remove(idx);
        self.list.push(item);
        true
    }

    /// Moves `pane` to the back (index 0). Returns true if order changed.
    pub fn send_to_back(&mut self, pane: PaneId) -> bool {
        let Some(idx) = self.list.iter().position(|f| f.pane == pane) else { return false };
        if idx == 0 {
            return false;
        }
        let item = self.list.remove(idx);
        self.list.insert(0, item);
        true
    }

    /// Next float to select (`nextFloatingSessionToSelect`): frontmost when a tiled pane is active,
    /// else next in back-to-front order wrapping around; `None` if no other float exists.
    pub fn select_next(&self, current: PaneId) -> Option<PaneId> {
        if self.list.is_empty() {
            return None;
        }
        let next = match self.list.iter().position(|f| f.pane == current) {
            Some(i) => self.list[(i + 1) % self.list.len()].pane,
            None => self.list.last()?.pane,
        };
        (next != current).then_some(next)
    }

    /// Removes `pane` from floats so it can be docked into the tiled layout.
    pub fn dock(&mut self, pane: PaneId) -> Option<Float> {
        self.remove(pane)
    }

    /// Moves `pane` by `(dx, dy)` pixels, clamped to `container`, keeping its grid.
    pub fn move_by(&mut self, pane: PaneId, dx: f32, dy: f32, container: (f32, f32), metrics: Metrics) -> bool {
        let Some(f) = self.get_mut(pane) else { return false };
        if f.is_maximized() {
            return false;
        }
        let (w, h) = metrics.frame_size(f.frame.cols, f.frame.rows);
        let (x, y) = clamp_origin(f.frame.x + dx, f.frame.y + dy, w, h, container.0, container.1);
        let changed = (f.frame.x - x).abs() > f32::EPSILON || (f.frame.y - y).abs() > f32::EPSILON;
        f.frame.x = x;
        f.frame.y = y;
        f.desired_origin = (None, None);
        f.anchored = anchored_edges(x, y, w, h, container.0, container.1);
        changed
    }

    /// Moves `pane` by `(dcols, drows)` cells (`moveFloatingPane:columns:rows:`).
    pub fn move_by_cells(&mut self, pane: PaneId, dcols: i32, drows: i32, container: (f32, f32), metrics: Metrics) -> bool {
        self.move_by(pane, dcols as f32 * metrics.cell_w(), drows as f32 * metrics.cell_h(), container, metrics)
    }

    /// Maximizes `pane` (filling `container` and sending it to back so other floats stay visible)
    /// or restores its saved frame (bringing it to front). Returns `Some(true)` if maximized,
    /// `Some(false)` if restored, `None` if `pane` is not a float (`PTYTab.m:9695-9713`).
    pub fn maximize_toggle(&mut self, pane: PaneId, container: (f32, f32), metrics: Metrics) -> Option<bool> {
        let f = self.get_mut(pane)?;
        if let Some(saved) = f.maximized.take() {
            let max_g = metrics.maximum_grid(container.0, container.1);
            let (cols, rows) = Metrics::clamp_grid(saved.cols, saved.rows, (MIN_COLS, MIN_ROWS), max_g);
            let (w, h) = metrics.frame_size(cols, rows);
            let (x, y) = clamp_origin(saved.x, saved.y, w, h, container.0, container.1);
            f.frame = CellRect::new(x, y, cols, rows);
            f.desired_grid = (cols != saved.cols || rows != saved.rows).then_some((saved.cols, saved.rows));
            f.desired_origin = (None, None);
            f.anchored = anchored_edges(x, y, w, h, container.0, container.1);
            self.bring_to_front(pane);
            Some(false)
        } else {
            f.maximized = Some(f.frame);
            let max_g = metrics.maximum_grid(container.0, container.1);
            f.frame = CellRect::new(0.0, 0.0, max_g.0, max_g.1);
            f.desired_grid = None;
            f.desired_origin = (None, None);
            f.anchored = (false, false);
            self.send_to_back(pane);
            Some(true)
        }
    }

    /// Front-to-back hit test against visible floats. Hidden floats are always skipped.
    pub fn hit_test(&self, x: f32, y: f32, area: Rect, metrics_of: impl Fn(&Float) -> Metrics) -> Option<(PaneId, Rect)> {
        if self.hidden || self.list.is_empty() {
            return None;
        }
        for f in self.list.iter().rev() {
            let r = f.rect(area, metrics_of(f));
            if r.contains(x, y) {
                return Some((f.pane, r));
            }
        }
        None
    }

    /// Re-lays out floats after container size or font/chrome metrics changed (`FloatingPaneLayout.relayout`).
    pub fn relayout(&mut self, old_container: (f32, f32), new_container: (f32, f32), metrics_of: impl Fn(&Float) -> Metrics) {
        if new_container.0 <= 0.0 || new_container.1 <= 0.0 {
            return;
        }
        for f in &mut self.list {
            let m = metrics_of(f);
            let max_g = m.maximum_grid(new_container.0, new_container.1);
            if let Some(pending) = f.pending_restore.take() {
                let scale_pt = |r: Rect| -> (f32, f32) {
                    let sx = if pending.container.0 > 0.0 { new_container.0 / pending.container.0 } else { 1.0 };
                    let sy = if pending.container.1 > 0.0 { new_container.1 / pending.container.1 } else { 1.0 };
                    ((r.x * sx).round(), (r.y * sy).round())
                };
                if let Some(before) = pending.saved_frame {
                    let fit = m.grid_fitting(before.w, before.h);
                    let (cols, rows) = Metrics::clamp_grid(fit.0, fit.1, (MIN_COLS, MIN_ROWS), max_g);
                    let (w, h) = m.frame_size(cols, rows);
                    let (sx, sy) = scale_pt(before);
                    let (cx, cy) = clamp_origin(sx, sy, w, h, new_container.0, new_container.1);
                    f.maximized = Some(CellRect::new(cx, cy, cols, rows));
                    f.frame = CellRect::new(0.0, 0.0, max_g.0, max_g.1);
                    f.desired_origin = (None, None);
                    f.anchored = (false, false);
                } else {
                    let wanted = f.desired_grid.or(pending.grid).unwrap_or((f.frame.cols, f.frame.rows));
                    let (cols, rows) = Metrics::clamp_grid(wanted.0, wanted.1, (MIN_COLS, MIN_ROWS), max_g);
                    let (w, h) = m.frame_size(cols, rows);
                    let (sx, sy) = scale_pt(pending.frame);
                    let (cx, cy) = clamp_origin(sx, sy, w, h, new_container.0, new_container.1);
                    f.frame = CellRect::new(cx, cy, cols, rows);
                    f.desired_grid = (wanted != (cols, rows)).then_some(wanted);
                    f.desired_origin = (None, None);
                    f.anchored = anchored_edges(cx, cy, w, h, new_container.0, new_container.1);
                }
                continue;
            }
            if f.is_maximized() {
                f.frame = CellRect::new(0.0, 0.0, max_g.0, max_g.1);
                continue;
            }
            let start_x = f.desired_origin.0.unwrap_or(f.frame.x);
            let start_y = f.desired_origin.1.unwrap_or(f.frame.y);
            let (old_w, old_h) = m.frame_size(f.frame.cols, f.frame.rows);
            let wanted = f.desired_grid.unwrap_or((f.frame.cols, f.frame.rows));
            let (cols, rows) = Metrics::clamp_grid(wanted.0, wanted.1, (MIN_COLS, MIN_ROWS), max_g);
            let (w, h) = m.frame_size(cols, rows);
            let (right_touch, bottom_touch) = anchored_edges(start_x, start_y, old_w, old_h, old_container.0, old_container.1);
            let touches_right = right_touch && f.anchored.0;
            let touches_bottom = bottom_touch && f.anchored.1;
            let orig_x = if touches_right { new_container.0 - w } else { start_x };
            let orig_y = if touches_bottom { new_container.1 - h } else { start_y };
            let (cx, cy) = clamp_origin(orig_x, orig_y, w, h, new_container.0, new_container.1);
            f.frame = CellRect::new(cx, cy, cols, rows);
            f.desired_grid = (wanted != (cols, rows)).then_some(wanted);
            let dx = if touches_right || (cx - start_x).abs() < 0.01 { None } else { Some(start_x) };
            let dy = if touches_bottom || (cy - start_y).abs() < 0.01 { None } else { Some(start_y) };
            f.desired_origin = (dx, dy);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> Metrics {
        Metrics { cell: (10.0, 20.0), chrome: (22.0, 42.0) }
    }

    fn area() -> Rect {
        Rect { x: 0.0, y: 0.0, w: 1000.0, h: 800.0 }
    }

    #[test]
    fn z_order_moves() {
        let mut floats = Floats::default();
        floats.push(Float::new(1, CellRect::new(10.0, 10.0, 20, 10)));
        floats.push(Float::new(2, CellRect::new(50.0, 50.0, 20, 10)));
        floats.push(Float::new(3, CellRect::new(90.0, 90.0, 20, 10)));
        assert_eq!(floats.panes().collect::<Vec<_>>(), vec![1, 2, 3]);

        // Bring backmost to front.
        assert!(floats.bring_to_front(1));
        assert_eq!(floats.panes().collect::<Vec<_>>(), vec![2, 3, 1]);
        assert!(!floats.bring_to_front(1), "already frontmost");

        // Send frontmost to back.
        assert!(floats.send_to_back(1));
        assert_eq!(floats.panes().collect::<Vec<_>>(), vec![1, 2, 3]);
        assert!(!floats.send_to_back(1), "already backmost");

        // Select next cycles back-to-front, and from tiled selects frontmost.
        assert_eq!(floats.select_next(99), Some(3));
        assert_eq!(floats.select_next(1), Some(2));
        assert_eq!(floats.select_next(2), Some(3));
        assert_eq!(floats.select_next(3), Some(1));

        // Docking removes the float from the list.
        let docked = floats.dock(2).expect("docked");
        assert_eq!(docked.pane, 2);
        assert_eq!(floats.panes().collect::<Vec<_>>(), vec![1, 3]);
    }

    #[test]
    fn maximize_and_restore_keep_the_frame() {
        let m = metrics();
        let container = (1000.0, 800.0);
        let original = CellRect::new(40.0, 60.0, 30, 12);
        let mut floats = Floats::default();
        floats.push(Float::new(1, CellRect::new(10.0, 10.0, 20, 8)));
        floats.push(Float::new(2, original));

        // Maximizing fills container and moves float behind others.
        assert_eq!(floats.maximize_toggle(2, container, m), Some(true));
        let f2 = floats.get(2).unwrap();
        assert!(f2.is_maximized());
        assert_eq!(f2.maximized, Some(original));
        assert_eq!(f2.rect(area(), m), area());
        assert_eq!(floats.panes().collect::<Vec<_>>(), vec![2, 1], "maximized float moves behind other floats");

        // Unmaximizing restores exact frame and brings float back to front.
        assert_eq!(floats.maximize_toggle(2, container, m), Some(false));
        let f2 = floats.get(2).unwrap();
        assert!(!f2.is_maximized());
        assert_eq!(f2.frame, original);
        assert_eq!(floats.panes().collect::<Vec<_>>(), vec![1, 2], "restored float returns to front");
    }

    #[test]
    fn hidden_floats_are_skipped_in_hit_testing() {
        let m = metrics();
        let mut floats = Floats::default();
        floats.push(Float::new(1, CellRect::new(40.0, 40.0, 30, 10)));
        floats.push(Float::new(2, CellRect::new(100.0, 60.0, 30, 10)));

        // Overlap point hits frontmost float 2 first.
        let hit = floats.hit_test(120.0, 80.0, area(), |_| m);
        assert_eq!(hit.map(|(p, _)| p), Some(2));

        // Non-overlapping part of back float hits float 1.
        let hit1 = floats.hit_test(50.0, 50.0, area(), |_| m);
        assert_eq!(hit1.map(|(p, _)| p), Some(1));

        // Hidden floats are skipped completely.
        floats.hidden = true;
        assert_eq!(floats.hit_test(120.0, 80.0, area(), |_| m), None);
        assert_eq!(floats.hit_test(50.0, 50.0, area(), |_| m), None);

        // Unhiding via push or toggle restores hit testing.
        floats.hidden = false;
        assert_eq!(floats.hit_test(120.0, 80.0, area(), |_| m).map(|(p, _)| p), Some(2));
    }

    #[test]
    fn initial_placement_and_clamping_follow_geometry() {
        let m = metrics();
        let p = m.initial_placement(1000.0, 800.0);
        assert_eq!((p.cols, p.rows), (77, 29));
        let (w, h) = m.frame_size(p.cols, p.rows);
        assert!(((p.x + w / 2.0) - 500.0).abs() <= 1.0);
        assert!(((p.y + h / 2.0) - 400.0).abs() <= 1.0);

        // Tiny container clamps to MIN_COLS x MIN_ROWS and pins top-left to (0, 0).
        let tiny = m.initial_placement(30.0, 40.0);
        assert_eq!((tiny.cols, tiny.rows), (MIN_COLS, MIN_ROWS));
        assert_eq!((tiny.x, tiny.y), (0.0, 0.0));
    }

    #[test]
    fn relayout_preserves_right_edge_anchor_and_desired_grid() {
        let m = metrics();
        let mut floats = Floats::default();
        let mut f = Float::new(1, CellRect::new(0.0, 0.0, 40, 10));
        let (w, h) = m.frame_size(40, 10);
        // Place flush against right edge of 1000x800.
        f.frame.x = 1000.0 - w;
        f.frame.y = 50.0;
        f.anchored = (true, false);
        floats.push(f);

        // Shrink container so 40 cols doesn't fit (300px wide -> 27 cols max).
        floats.relayout((1000.0, 800.0), (300.0, 800.0), |_| m);
        let f = floats.get(1).unwrap();
        assert_eq!(f.frame.cols, 27);
        assert_eq!(f.desired_grid, Some((40, 10)));

        // Grow container back to 1200 wide: grid recovers to 40 cols and stays flush right!
        floats.relayout((300.0, 800.0), (1200.0, 800.0), |_| m);
        let f = floats.get(1).unwrap();
        assert_eq!(f.frame.cols, 40);
        assert_eq!(f.desired_grid, None);
        assert!(((f.frame.x + w) - 1200.0).abs() < 0.5, "stays anchored to right edge (x={} w={w})", f.frame.x);
        let _ = h;
    }

    #[test]
    fn floating_pane_strings_match_upstream() {
        assert_eq!(ERR_NOT_A_FLOAT, "The session is not in a floating pane");
        assert_eq!(ERR_NO_SUCH_TAB, "No such tab");
        assert_eq!(ERR_NO_SUCH_PROFILE, "No such profile");
        assert_eq!(ERR_CREATE_FAILED, "Failed to create the floating pane");
        assert_eq!(ERR_INVALID_FRAME, "Invalid frame");
        assert_eq!(HIDE_TITLE_BAR, "Hide Title Bar");
        assert_eq!(SHOW_TITLE_BAR, "Show Title Bar");
        assert_eq!(hidden_indicator_help(3), "3 floating panes are hidden.");
    }
}
